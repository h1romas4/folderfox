//! Finder integration. Calls may originate from GPUI background executors,
//! so each Foundation/AppKit operation gets its own autorelease pool.

use crate::i18n::{tr, trf};
use objc2::rc::{Retained, autoreleasepool};
use objc2::runtime::ProtocolObject;
use objc2_app_kit::{NSPasteboard, NSPasteboardWriting, NSWorkspace};
use objc2_foundation::{NSArray, NSFileManager, NSString, NSURL, ns_string};
use std::ffi::OsStr;
use std::io::{Read as _, Write as _};
use std::path::{Component, Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{Mutex, Once};
use std::time::{Duration, Instant};

pub const OPEN: &str = "/usr/bin/open";
const DISKUTIL: &str = "/usr/sbin/diskutil";
const MAX_TOOL_OUTPUT: u64 = 64 * 1024;

/// Known macOS terminal apps in preference order when no custom terminal is configured.
/// (Display name, bundle id, candidate `.app` bundle names).
pub const KNOWN_TERMINALS: &[(&str, &str, &[&str])] = &[
    ("Warp", "dev.warp.Warp-Stable", &["Warp.app", "WarpPreview.app"]),
    ("iTerm2", "com.googlecode.iterm2", &["iTerm.app"]),
    ("Ghostty", "com.mitchellh.ghostty", &["Ghostty.app"]),
    ("WezTerm", "com.github.wez.wezterm", &["WezTerm.app"]),
    ("kitty", "net.kovidgoyal.kitty", &["kitty.app"]),
    ("Alacritty", "org.alacritty", &["Alacritty.app"]),
    ("Terminal", "com.apple.Terminal", &["Terminal.app"]),
];

/// Known macOS code/text editors.
/// (Display name, bundle id, candidate `.app` bundle names).
pub const KNOWN_EDITORS: &[(&str, &str, &[&str])] = &[
    ("VS Code", "com.microsoft.VSCode", &["Visual Studio Code.app"]),
    ("Cursor", "com.todesktop.230313mzl4w4u92", &["Cursor.app"]),
    ("Zed", "dev.zed.Zed", &["Zed.app"]),
    ("Sublime Text", "com.sublimetext.4", &["Sublime Text.app"]),
    ("Nova", "com.panic.Nova", &["Nova.app"]),
    ("BBEdit", "com.barebones.bbedit", &["BBEdit.app"]),
    ("TextEdit", "com.apple.TextEdit", &["TextEdit.app"]),
];

fn app_search_dirs() -> Vec<PathBuf> {
    let mut dirs = vec![PathBuf::from("/Applications")];
    if let Some(home) = dirs::home_dir() {
        dirs.push(home.join("Applications"));
    }
    dirs.push(PathBuf::from("/System/Applications"));
    dirs.push(PathBuf::from("/System/Applications/Utilities"));
    dirs
}

fn find_app_bundle(bundle_names: &[&str]) -> Option<PathBuf> {
    let dirs = app_search_dirs();
    for dir in &dirs {
        for name in bundle_names {
            let candidate = dir.join(name);
            if candidate.is_dir() {
                return Some(candidate);
            }
        }
    }
    None
}

/// Installed macOS terminals as `(display_name, app_bundle_path)`.
pub fn installed_terminals() -> Vec<(String, PathBuf)> {
    let mut out = Vec::new();
    for (name, _, bundles) in KNOWN_TERMINALS {
        if let Some(path) = find_app_bundle(bundles) {
            out.push(((*name).to_string(), path));
        }
    }
    out
}

/// Installed macOS editors as `(display_name, app_bundle_path)`.
pub fn installed_editors() -> Vec<(String, PathBuf)> {
    let mut out = Vec::new();
    for (name, _, bundles) in KNOWN_EDITORS {
        if let Some(path) = find_app_bundle(bundles) {
            out.push(((*name).to_string(), path));
        }
    }
    out
}

/// Checks Launch Services for a handler registered to `x-terminal://`, if any.
fn default_terminal_from_ls() -> Option<PathBuf> {
    autoreleasepool(|_| {
        let url = NSURL::URLWithString(ns_string!("x-terminal://"))?;
        let app_url = NSWorkspace::sharedWorkspace().URLForApplicationToOpenURL(&url)?;
        let path = app_url.to_file_path()?;
        (path.is_absolute()
            && path.extension().is_some_and(|ext| ext.eq_ignore_ascii_case("app"))
            && path.is_dir())
        .then_some(path)
    })
}

/// Best installed terminal app bundle: Launch Services `x-terminal://` handler,
/// then Warp / iTerm2 / Ghostty / WezTerm / kitty / Alacritty / Terminal.
pub fn preferred_terminal_app() -> Option<PathBuf> {
    if let Some(path) = default_terminal_from_ls() {
        return Some(path);
    }
    KNOWN_TERMINALS.iter().find_map(|(_, _, bundles)| find_app_bundle(bundles))
}

/// Opens `dir` in the preferred installed macOS terminal.
pub fn open_in_terminal(dir: &Path) -> Result<(), String> {
    if let Some(bundle) = preferred_terminal_app()
        && let Some(bundle_str) = bundle.to_str()
    {
        return open(&["-a", bundle_str], &[dir.to_owned()]);
    }
    open(&["-b", "com.apple.Terminal"], &[dir.to_owned()])
}

/// Ask Launch Services which bundles handle this particular document. Pass
/// the absolute bundle path back to open(1), even for duplicate app names.
pub fn apps_for(path: &Path) -> Vec<crate::apps::DesktopApp> {
    autoreleasepool(|_| {
        let Some(url) = NSURL::from_file_path(path) else {
            return Vec::new();
        };
        let apps = NSWorkspace::sharedWorkspace().URLsForApplicationsToOpenURL(&url);
        apps.iter()
            .filter_map(|url| {
                let path = url.to_file_path()?;
                if !path.is_absolute() || !path.extension()?.eq_ignore_ascii_case("app") {
                    return None;
                }
                Some(crate::apps::DesktopApp {
                    id: path.to_str()?.to_owned(),
                    name: path.file_stem()?.to_str()?.to_owned(),
                    path,
                    exec: String::new(),
                    mime: Vec::new(),
                    terminal: false,
                    icon: String::new(),
                })
            })
            .collect()
    })
}

/// Keep URLs intact and prevent a relative filename like `-a` being parsed
/// as an option by open(1). No shell or lossy string conversion is involved.
pub fn operand(path: &Path) -> PathBuf {
    if path.as_os_str().as_encoded_bytes().starts_with(b"-") {
        Path::new(".").join(path)
    } else {
        path.to_owned()
    }
}

pub fn open(flags: &[&str], paths: &[PathBuf]) -> Result<(), String> {
    let mut child = Command::new(OPEN)
        .args(flags)
        .args(paths.iter().map(|p| operand(p)))
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|e| e.to_string())?;
    // Reap the child off the UI thread so Launch Services never stalls GPUI.
    std::thread::spawn(move || {
        let _ = child.wait();
    });
    Ok(())
}

fn escape_applescript(s: &str) -> String {
    s.replace('\\', "\\\\").replace('"', "\\\"")
}

fn run_command_limited(
    program: &str,
    args: &[&OsStr],
    timeout: Duration,
) -> Result<(bool, String, String), String> {
    let mut child = Command::new(program)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| e.to_string())?;
    let mut out = child.stdout.take().ok_or_else(|| tr("Не удалось открыть вывод процесса").to_string())?;
    let mut err = child.stderr.take().ok_or_else(|| tr("Не удалось открыть поток ошибок процесса").to_string())?;
    let out_reader = std::thread::spawn(move || {
        let mut buf = Vec::new();
        let _ = (&mut out).take(MAX_TOOL_OUTPUT).read_to_end(&mut buf);
        let _ = std::io::copy(&mut out, &mut std::io::sink());
        String::from_utf8_lossy(&buf).into_owned()
    });
    let err_reader = std::thread::spawn(move || {
        let mut buf = Vec::new();
        let _ = (&mut err).take(MAX_TOOL_OUTPUT).read_to_end(&mut buf);
        let _ = std::io::copy(&mut err, &mut std::io::sink());
        String::from_utf8_lossy(&buf).into_owned()
    });
    let start = Instant::now();
    let ok = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status.success(),
            Ok(None) if start.elapsed() < timeout => std::thread::sleep(Duration::from_millis(20)),
            Ok(None) => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(tr("Время ожидания операции истекло").into());
            }
            Err(e) => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(e.to_string());
            }
        }
    };
    let stdout = out_reader.join().unwrap_or_default();
    let stderr = err_reader.join().unwrap_or_default();
    Ok((ok, stdout, stderr))
}

fn validate_volume_path(path: &Path) -> Result<PathBuf, String> {
    let abs = std::path::absolute(path).map_err(|e| e.to_string())?;
    if abs.as_os_str().as_encoded_bytes().contains(&0) {
        return Err(tr("Недопустимый путь").into());
    }
    let mut comps = abs.components();
    let (Some(Component::RootDir), Some(Component::Normal(parent)), Some(Component::Normal(name)), None) =
        (comps.next(), comps.next(), comps.next(), comps.next())
    else {
        return Err(tr("Недопустимый путь").into());
    };
    if !parent.eq_ignore_ascii_case(OsStr::new("Volumes"))
        || name.is_empty()
        || name.as_encoded_bytes().starts_with(b".")
    {
        return Err(tr("Недопустимый путь").into());
    }
    Ok(abs)
}

fn diskutil_error_is_busy(raw: &str) -> bool {
    let lower = raw.to_ascii_lowercase();
    lower.contains("in use")
        || lower.contains("busy")
        || lower.contains("couldn't be unmounted because")
        || lower.contains("at least one volume could not be unmounted")
}

fn parse_diskutil_error(stderr: &str, stdout: &str) -> String {
    let raw = [stderr.trim(), stdout.trim()].into_iter().find(|s| !s.is_empty()).unwrap_or("");
    if diskutil_error_is_busy(raw) {
        return trf("Том занят: {}", &[&raw]);
    }
    if raw.is_empty() {
        tr("Не удалось отмонтировать").into()
    } else {
        raw.to_string()
    }
}

/// Unmounts a mounted volume under `/Volumes/<name>` using `/usr/sbin/diskutil`
/// (no shell). When `eject` is true, runs `diskutil eject` first (since macOS
/// removes the `/Volumes/<name>` path once unmounted) and falls back to
/// `diskutil unmount` on non-busy errors. Returns `Ok(true)` if ejected,
/// `Ok(false)` if only unmounted.
pub fn unmount_volume(path: &Path, eject: bool) -> Result<bool, String> {
    let abs = validate_volume_path(path)?;
    if eject {
        let (ok, stdout, stderr) =
            run_command_limited(DISKUTIL, &[OsStr::new("eject"), abs.as_os_str()], Duration::from_secs(20))?;
        if ok {
            return Ok(true);
        }
        let raw = [stderr.trim(), stdout.trim()].into_iter().find(|s| !s.is_empty()).unwrap_or("");
        if diskutil_error_is_busy(raw) {
            return Err(parse_diskutil_error(&stderr, &stdout));
        }
    }
    let (ok, stdout, stderr) =
        run_command_limited(DISKUTIL, &[OsStr::new("unmount"), abs.as_os_str()], Duration::from_secs(20))?;
    if !ok {
        return Err(parse_diskutil_error(&stderr, &stdout));
    }
    Ok(false)
}

/// One-time-per-session TCC preflight for Desktop, Documents and Downloads.
/// Touches each folder off the UI thread (`read_dir().next()`, ignoring errors)
/// so macOS prompts up front instead of interrupting later file operations.
pub fn preflight_folder_permissions() {
    static ONCE: Once = Once::new();
    ONCE.call_once(|| {
        let Some(home) = dirs::home_dir() else { return };
        let _ = std::thread::Builder::new()
            .name("folderfox-tcc-preflight".into())
            .spawn(move || {
                for folder in ["Desktop", "Documents", "Downloads"] {
                    let _ = std::fs::read_dir(home.join(folder)).ok().and_then(|mut it| it.next());
                }
            });
    });
}

/// Opens macOS System Settings -> Privacy & Security -> Full Disk Access.
pub fn open_privacy_settings() -> Result<(), String> {
    open(&[], &[PathBuf::from("x-apple.systempreferences:com.apple.preference.security?Privacy_AllFiles")])
}

fn rewrite_brew_command(command: &str, brew_path: Option<&Path>) -> String {
    let Some(brew) = brew_path else { return command.to_string() };
    let rest = if command == "brew" {
        ""
    } else if let Some(r) = command.strip_prefix("brew ") {
        r
    } else {
        return command.to_string();
    };
    let quoted = format!("'{}'", brew.to_string_lossy().replace('\'', "'\\''"));
    if rest.is_empty() { quoted } else { format!("{quoted} {rest}") }
}

fn parse_osascript_error(stderr: &str) -> String {
    let raw = stderr.trim();
    if raw.contains("-1743") || raw.to_ascii_lowercase().contains("not authorized to send apple events") {
        return tr("Нет разрешения управлять Терминалом (Настройки → Конфиденциальность → Автоматизация)").into();
    }
    if raw.is_empty() {
        tr("Не удалось запустить команду в Терминале").into()
    } else {
        raw.to_string()
    }
}

/// Open Terminal.app and run a trusted command string (e.g. `brew install ...`).
/// Blocks until `osascript` finishes (up to 30 s) so callers off the UI thread
/// can report TCC `-1743` and other errors.
pub fn run_in_terminal(command: &str) -> Result<(), String> {
    if command.is_empty() || command.contains(['\0', '\r', '\n']) {
        return Err(tr("Недопустимый путь").into());
    }
    let command = rewrite_brew_command(command, crate::util::find_executable("brew").as_deref());
    let script = format!(
        "tell application \"Terminal\"\nactivate\ndo script \"{}\"\nend tell",
        escape_applescript(&command)
    );
    let (ok, _, stderr) = run_command_limited(
        "/usr/bin/osascript",
        &[OsStr::new("-e"), OsStr::new(&script)],
        Duration::from_secs(30),
    )?;
    if !ok {
        return Err(parse_osascript_error(&stderr));
    }
    Ok(())
}

pub fn trash(path: &Path) -> Result<(), String> {
    // Never canonicalize the leaf. Trashing a symlink must leave its target
    // alone. Let Finder's API handle volume selection and name collisions.
    let path = std::path::absolute(path).map_err(|e| e.to_string())?;
    if path.file_name().is_none() {
        return Err(tr("Недопустимый путь").into());
    }
    autoreleasepool(|_| {
        let url =
            NSURL::from_file_path(&path).ok_or_else(|| tr("Недопустимый путь").to_string())?;
        NSFileManager::defaultManager()
            .trashItemAtURL_resultingItemURL_error(&url, None)
            .map_err(|e| e.localizedDescription().to_string())
    })
}

// Finder file URLs always mean copy. A move requires the exact pasteboard
// generation and the entire ordered selection from our own Cut command.
type CutState = Mutex<Option<(isize, Vec<PathBuf>)>>;
static CUT: CutState = Mutex::new(None);
const MAX_PATHS: usize = 100_000;

pub fn clipboard_forget() {
    *CUT.lock().unwrap_or_else(|e| e.into_inner()) = None;
}

pub fn clipboard_set(paths: &[PathBuf], cut: bool) -> Result<(), String> {
    autoreleasepool(|_| write_paths(&NSPasteboard::generalPasteboard(), &CUT, paths, cut))
}

fn write_paths(
    board: &NSPasteboard,
    cut_state: &CutState,
    paths: &[PathBuf],
    cut: bool,
) -> Result<(), String> {
    if paths.is_empty() || paths.len() > MAX_PATHS {
        return Err(tr("Недопустимый путь").into());
    }
    let mut objects: Vec<Retained<ProtocolObject<dyn NSPasteboardWriting>>> =
        Vec::with_capacity(paths.len());
    for path in paths {
        let url = NSURL::from_file_path(path)
            .filter(|_| path.is_absolute())
            .ok_or_else(|| tr("Недопустимый путь").to_string())?;
        objects.push(ProtocolObject::from_retained(url));
    }
    let mut state = cut_state.lock().unwrap_or_else(|e| e.into_inner());
    *state = None;
    let generation = board.clearContents();
    if !board.writeObjects(&NSArray::from_retained_slice(&objects)) {
        return Err(tr("Не удалось записать в буфер обмена").into());
    }
    if cut && generation == board.changeCount() {
        *state = Some((generation, paths.to_vec()));
    }
    Ok(())
}

fn file_path(value: &NSString) -> Option<PathBuf> {
    let url = NSURL::URLWithString(value)?;
    if !url.isFileURL()
        || url
            .host()
            .is_some_and(|h| !h.is_empty() && !h.to_string().eq_ignore_ascii_case("localhost"))
        || url.user().is_some()
        || url.password().is_some()
        || url.port().is_some()
        || url.query().is_some()
        || url.fragment().is_some()
    {
        return None;
    }
    url.to_file_path()
        .filter(|p| p.is_absolute() && p.file_name().is_some())
}

pub fn clipboard_get() -> Option<(Vec<PathBuf>, bool)> {
    autoreleasepool(|_| read_paths(&NSPasteboard::generalPasteboard(), &CUT))
}

fn read_paths(board: &NSPasteboard, cut_state: &CutState) -> Option<(Vec<PathBuf>, bool)> {
    let generation = board.changeCount();
    let items = board.pasteboardItems()?;
    if items.is_empty() || items.len() > MAX_PATHS {
        return None;
    }
    let mut paths = Vec::with_capacity(items.len());
    for item in items.iter() {
        let value = item.stringForType(ns_string!("public.file-url"))?;
        paths.push(file_path(&value)?);
    }
    if board.changeCount() != generation {
        return None;
    }
    let state = cut_state.lock().unwrap_or_else(|e| e.into_inner());
    let cut = state
        .as_ref()
        .is_some_and(|(n, selected)| *n == generation && *selected == paths);
    Some((paths, cut))
}

pub fn paste_content_as_file(dest: &Path) -> Result<Vec<PathBuf>, String> {
    let (data, ext) = autoreleasepool(|_| {
        let board = NSPasteboard::generalPasteboard();
        for (kind, ext) in [
            (ns_string!("public.png"), "png"),
            (ns_string!("public.utf8-plain-text"), "txt"),
        ] {
            if let Some(data) = board.dataForType(kind) {
                if data.is_empty() || data.len() > 128 * 1024 * 1024 {
                    return Err(tr("Не удалось прочитать буфер обмена").to_string());
                }
                return Ok((data.to_vec(), ext));
            }
        }
        Err(tr("В буфере нет файла, изображения или текста").to_string())
    })?;
    let mut file = tempfile::Builder::new()
        .prefix("clipboard_")
        .suffix(&format!(".{ext}"))
        .tempfile_in(dest)
        .map_err(|e| e.to_string())?;
    file.write_all(&data).map_err(|e| e.to_string())?;
    let (_, path) = file.keep().map_err(|e| trf("Ошибка: {}", &[&e]))?;
    Ok(vec![path])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cut_requires_the_same_pasteboard_owner_and_selection() {
        autoreleasepool(|_| {
            // Use a private board and private cut state, never the user's clipboard.
            let board = NSPasteboard::pasteboardWithUniqueName();
            let state = CutState::new(None);
            let paths = vec![PathBuf::from("/tmp/a #1"), PathBuf::from("/tmp/日本語")];
            assert!(write_paths(&board, &state, &[PathBuf::from("relative")], false).is_err());
            write_paths(&board, &state, &paths, true).unwrap();
            assert_eq!(read_paths(&board, &state), Some((paths.clone(), true)));
            let generation = board.changeCount();
            *state.lock().unwrap() = Some((generation, vec![paths[0].clone()]));
            assert_eq!(read_paths(&board, &state), Some((paths.clone(), false)));
            *state.lock().unwrap() = Some((generation, paths.clone()));
            write_paths(&board, &CutState::new(None), &paths, false).unwrap();
            assert_eq!(read_paths(&board, &state), Some((paths, false)));
            board.clearContents();
            assert!(read_paths(&board, &state).is_none());
        });
    }

    #[test]
    fn escapes_applescript_quotes_and_backslashes() {
        assert_eq!(escape_applescript(r#"a\b"c"#), r#"a\\b\"c"#);
    }

    #[test]
    fn validates_volume_paths_and_parses_diskutil_errors() {
        assert!(validate_volume_path(Path::new("/Volumes/Work")).is_ok());
        for bad in ["/", "/Volumes", "/Volumes/.hidden", "/Volumes/Work/sub", "/tmp/Work", "/Users/me"] {
            assert!(validate_volume_path(Path::new(bad)).is_err(), "{bad}");
        }
        assert!(parse_diskutil_error("Volume on disk2s1 couldn't be unmounted because it is in use", "").contains("Том занят"));
    }

    #[test]
    fn rewrites_brew_path_and_parses_tcc_error() {
        assert_eq!(
            rewrite_brew_command("brew install mpv", Some(Path::new("/opt/homebrew/bin/brew"))),
            "'/opt/homebrew/bin/brew' install mpv"
        );
        assert_eq!(rewrite_brew_command("echo hi", Some(Path::new("/opt/homebrew/bin/brew"))), "echo hi");
        assert!(parse_osascript_error("execution error: (-1743)").contains("Автоматизация"));
    }

    #[test]
    fn open_never_treats_a_path_as_an_option() {
        assert_eq!(operand(Path::new("-a")), Path::new("./-a"));
        assert_eq!(
            operand(Path::new("https://example.org/a%20b")),
            Path::new("https://example.org/a%20b")
        );
    }

    #[test]
    fn only_local_file_urls_are_accepted() {
        autoreleasepool(|_| {
            assert_eq!(
                file_path(ns_string!("file:///Users/me/a%20b")),
                Some(PathBuf::from("/Users/me/a b"))
            );
            for value in [
                "file://other/tmp/a",
                "file:///",
                "https://example.org/a",
                "/tmp/b",
                "file:///tmp/x?q",
            ] {
                assert!(file_path(&NSString::from_str(value)).is_none(), "{value}");
            }
        });
    }
}
