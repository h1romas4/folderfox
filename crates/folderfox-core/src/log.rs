//! The program log: debug lines (`debug_log!`) with the home folder hidden,
//! the lines kept in memory for a problem report, and the causes of errors
//! without names.

use std::collections::VecDeque;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};

static ON: AtomicBool = AtomicBool::new(true);
static LINES: Mutex<VecDeque<String>> = Mutex::new(VecDeque::new());
const MAX_LINES: usize = 400;

/// The "keep a log" setting; off also forgets the lines kept so far.
pub fn set_enabled(on: bool) {
    ON.store(on, Ordering::Relaxed);
    if !on {
        LINES.lock().unwrap_or_else(|e| e.into_inner()).clear();
    }
}

/// Keeps a line in memory for a report. Nothing is written to disk.
pub fn note(line: impl Into<String>) {
    if !ON.load(Ordering::Relaxed) {
        return;
    }
    let line = format!("{} {}", chrono::Local::now().format("%H:%M:%S"), line.into());
    let mut lines = LINES.lock().unwrap_or_else(|e| e.into_inner());
    if lines.len() == MAX_LINES {
        lines.pop_front();
    }
    lines.push_back(line);
}

/// Whether lines are kept.
pub fn enabled() -> bool {
    ON.load(Ordering::Relaxed)
}

/// Every line kept.
pub fn lines() -> Vec<String> {
    LINES.lock().unwrap_or_else(|e| e.into_inner()).iter().cloned().collect()
}

/// The last `n` lines, none when they are locked: for a panic hook, as the
/// panic may have happened while a line was added.
pub fn try_recent(n: usize) -> Vec<String> {
    LINES.try_lock().map(|l| l.iter().rev().take(n).rev().cloned().collect()).unwrap_or_default()
}

/// What an error says without whom it is about. Errors often start with a
/// bare file name ("name: cause"), which nothing tells from other words, so
/// only the program's own texts (unfilled) and system error numbers stay.
pub fn cause(error: &str) -> String {
    let mut out: Vec<String> = Vec::new();
    let mut rest = error;
    loop {
        if let Some(own) = own_text(rest) {
            out.push(own.into());
            break;
        }
        let (part, next) = rest.split_once(": ").map_or((rest, None), |(a, b)| (a, Some(b)));
        out.push(match (own_text(part), os_error(part)) {
            (Some(own), _) => own.into(),
            (None, Some(n)) => format!("os error {n}"),
            _ => "<…>".into(),
        });
        match next {
            Some(n) => rest = n,
            None => break,
        }
    }
    out.join(": ")
}

fn os_error(text: &str) -> Option<i32> {
    text.rsplit_once("(os error ")?.1.split(')').next()?.parse().ok()
}

/// The text of ours that `text` was made from.
fn own_text(text: &str) -> Option<&'static str> {
    // Templates that are nearly all values ("{}: {}") would fit anything.
    let telling = |t: &str| t.chars().filter(|c| c.is_alphabetic()).count() >= 6;
    crate::i18n::templates().filter(|t| telling(t) && fits(t, text)).max_by_key(|t| t.len())
}

fn fits(template: &str, text: &str) -> bool {
    let mut parts = template.split("{}");
    let Some(mut rest) = parts.next().and_then(|first| text.strip_prefix(first)) else { return false };
    let parts: Vec<&str> = parts.collect();
    let Some((last, middle)) = parts.split_last() else { return rest.is_empty() };
    for part in middle {
        let Some(at) = rest.find(part) else { return false };
        rest = &rest[at + part.len()..];
    }
    rest.ends_with(last)
}

/// Every line is kept in memory for a problem report (`report::note`). With
/// FOLDERFOX_DEBUG=1: a line to stderr and, since a Windows release build has
/// no console, also to `%TEMP%\\folderfox-debug.log`.
pub fn debug_enabled() -> bool {
    static ENABLED: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ENABLED.get_or_init(|| std::env::var_os("FOLDERFOX_DEBUG").is_some())
}

/// Replaces the current user's home folder in a log line with `~` (Unix) or
/// `%USERPROFILE%` (Windows) so debug logs carry no personal path.
pub fn redact_home(text: &str) -> String {
    let Some(home) = dirs::home_dir() else { return text.to_string() };
    let home = home.to_string_lossy();
    let home = home.trim_end_matches(['/', '\\']);
    let replacement = if cfg!(windows) { "%USERPROFILE%" } else { "~" };
    redact_home_with(text, home, replacement)
}

fn redact_home_with(text: &str, home: &str, replacement: &str) -> String {
    let mut out = redact_path_prefix(text, home, replacement);
    if home.contains('\\') {
        let escaped = home.replace('\\', "\\\\");
        out = redact_path_prefix(&out, &escaped, replacement);
    }
    out
}

/// Replaces `prefix` when it appears as a whole path prefix (not inside a
/// longer name such as `/home/alice2`). Windows paths match ASCII-insensitively.
fn redact_path_prefix(text: &str, prefix: &str, replacement: &str) -> String {
    if prefix.is_empty() {
        return text.to_string();
    }
    let case_insensitive = cfg!(windows) || prefix.contains('\\');
    let bytes = text.as_bytes();
    let pbytes = prefix.as_bytes();
    let mut out = String::with_capacity(text.len());
    let mut i = 0;
    while i < bytes.len() {
        let matched = if case_insensitive {
            text.get(i..i + prefix.len()).is_some_and(|s| s.eq_ignore_ascii_case(prefix))
        } else {
            bytes[i..].starts_with(pbytes)
        };
        if matched {
            let before = text[..i].chars().next_back();
            let after = text[i + prefix.len()..].chars().next();
            let before_ok = before.is_none_or(|c| !c.is_alphanumeric() && c != '_');
            let after_ok = after.is_none_or(|c| {
                matches!(c, '/' | '\\') || c.is_whitespace() || matches!(c, '"' | '\'' | ')' | ']' | '}' | ',' | ';' | ':')
            });
            if before_ok && after_ok {
                out.push_str(replacement);
                i += prefix.len();
                continue;
            }
        }
        let Some(ch) = text[i..].chars().next() else { break };
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

pub fn write_debug_log(line: std::fmt::Arguments) {
    let line = redact_home(&line.to_string());
    note(line.clone());
    if !debug_enabled() {
        return;
    }
    eprintln!("[folderfox] {line}");
    append_windows_log(&line);
}

/// A Windows release build has no console: the line also goes to the temp log.
pub fn append_windows_log(line: &str) {
    if cfg!(windows) {
        use std::io::Write as _;
        if let Ok(mut f) = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(std::env::temp_dir().join("folderfox-debug.log"))
        {
            let _ = writeln!(f, "{line}");
        }
    }
}

/// `debug_log!("...", args)`: see `write_debug_log`.
#[macro_export]
macro_rules! debug_log {
    ($($arg:tt)*) => { $crate::log::write_debug_log(format_args!($($arg)*)) };
}

#[cfg(test)]
mod tests {
    use super::{redact_home_with, redact_path_prefix};

    #[test]
    fn debug_log_redacts_home_paths() {
        assert_eq!(
            redact_path_prefix("open /home/alice/Documents/report.txt failed", "/home/alice", "~"),
            "open ~/Documents/report.txt failed"
        );
        assert_eq!(redact_path_prefix("at /home/alice", "/home/alice", "~"), "at ~");
        assert_eq!(
            redact_home_with(r"open C:\Users\Alice\Documents\report.txt failed", r"C:\Users\Alice", "%USERPROFILE%"),
            r"open %USERPROFILE%\Documents\report.txt failed"
        );
        // Debug-formatted Windows PathBufs double every backslash.
        assert_eq!(
            redact_home_with(
                r#"open "C:\\Users\\Alice\\Documents\\report.txt" failed"#,
                r"C:\Users\Alice",
                "%USERPROFILE%",
            ),
            r#"open "%USERPROFILE%\\Documents\\report.txt" failed"#
        );
        assert_eq!(
            redact_home_with(r#"at "C:\\Users\\Alice""#, r"C:\Users\Alice", "%USERPROFILE%"),
            r#"at "%USERPROFILE%""#
        );
        // Lowercased Windows paths (e.g. index keys) are also redacted.
        assert_eq!(
            redact_home_with(r"open c:\users\alice\docs\a.txt", r"C:\Users\Alice", "%USERPROFILE%"),
            r"open %USERPROFILE%\docs\a.txt"
        );
        // A longer user name or unrelated folder is left alone.
        assert_eq!(redact_path_prefix("at /home/alice2/x", "/home/alice", "~"), "at /home/alice2/x");
        assert_eq!(redact_path_prefix("at /srv/home/alice/x", "/home/alice", "~"), "at /srv/home/alice/x");
        // URIs contain the home path after slashes and are still redacted.
        assert_eq!(redact_path_prefix("in file:///home/alice/a", "/home/alice", "~"), "in file://~/a");
        // Empty home leaves the line untouched.
        assert_eq!(redact_path_prefix("at /x", "", "~"), "at /x");
    }
}
