//! Operation timing: `FOLDERFOX_PERF_LOG=1` logs how long operations took
//! (`span`). Those lines hold no names, paths or addresses. Also the counter
//! of `list_dir` calls shown by the performance badge of the app.

use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

static LIST_DIRS: AtomicU64 = AtomicU64::new(0);

/// Whether `FOLDERFOX_PERF_LOG` is set.
pub fn log_enabled() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("FOLDERFOX_PERF_LOG").is_some())
}

/// Times an operation until the guard drops and then writes one line:
/// `[perf-op] op=<name> ms=<..> items=<..> bytes=<..> outcome=<..>`.
/// With FOLDERFOX_PERF_LOG unset this is one atomic load and nothing else.
pub fn span(op: &'static str) -> Span {
    Span(log_enabled().then(|| SpanState { op, started: Instant::now(), items: 0, bytes: 0, outcome: "ok" }))
}

/// See `span`.
pub struct Span(Option<SpanState>);

struct SpanState {
    op: &'static str,
    started: Instant,
    items: u64,
    bytes: u64,
    outcome: &'static str,
}

impl Span {
    /// Whether the line will be written: ask before computing a costly count.
    pub fn on(&self) -> bool {
        self.0.is_some()
    }

    pub fn items(&mut self, items: u64) {
        if let Some(s) = &mut self.0 {
            s.items = items;
        }
    }

    pub fn bytes(&mut self, bytes: u64) {
        if let Some(s) = &mut self.0 {
            s.bytes = bytes;
        }
    }

    /// A fixed word only: the line must not carry text from an error.
    pub fn outcome(&mut self, outcome: &'static str) {
        if let Some(s) = &mut self.0 {
            s.outcome = outcome;
        }
    }

    /// "ok" or "error"; the error itself is not logged.
    pub fn result<T, E>(&mut self, result: &Result<T, E>) {
        self.outcome(if result.is_ok() { "ok" } else { "error" });
    }
}

impl Drop for Span {
    fn drop(&mut self) {
        let Some(s) = self.0.take() else { return };
        let outcome = if std::thread::panicking() { "panic" } else { s.outcome };
        write_op(format_args!("{}", op_line(s.op, s.started.elapsed(), s.items, s.bytes, outcome)));
    }
}

fn op_line(op: &str, took: Duration, items: u64, bytes: u64, outcome: &str) -> String {
    let ms = took.as_secs_f64() * 1000.0;
    format!("op={op} ms={ms:.3} items={items} bytes={bytes} outcome={outcome}")
}

/// Writes a line about an operation when the log is on. Kept out of the
/// problem-report buffer on purpose.
pub fn op_event(line: std::fmt::Arguments) {
    if log_enabled() {
        write_op(line);
    }
}

fn write_op(line: std::fmt::Arguments) {
    let line = format!("[perf-op] {line}");
    eprintln!("{line}");
    crate::log::append_windows_log(&line);
}

/// Called by `fs::list_dir`.
pub fn count_list_dir() {
    LIST_DIRS.fetch_add(1, Ordering::Relaxed);
}

/// How many times `count_list_dir` was called.
pub fn list_dir_count() -> u64 {
    LIST_DIRS.load(Ordering::Relaxed)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn operation_line_format() {
        let line = op_line("listing", Duration::from_micros(1500), 3, 42, "ok");
        assert_eq!(line, "op=listing ms=1.500 items=3 bytes=42 outcome=ok");
    }
}
