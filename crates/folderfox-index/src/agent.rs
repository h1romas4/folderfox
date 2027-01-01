//! The optional background indexer: `folderfox --index-agent`, a process of
//! the same program without a window that keeps the index up to date while
//! FolderFox is closed. Off unless the user turns it on.
//!
//! The index always has one writer. FolderFox holds `app.lock` while it runs;
//! the agent stops as soon as it sees that, and FolderFox starts it again when
//! it quits. There is no other talk between the two.

use std::fs::{File, OpenOptions, TryLockError};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::Ordering;
use std::time::Duration;

use crate::i18n::tr;
use crate::index;

/// The argument that starts the agent.
pub const ARGUMENT: &str = "--index-agent";

/// Held shared by a running FolderFox.
const APP_LOCK: &str = "app.lock";
/// Held by the one running agent.
const AGENT_LOCK: &str = "agent.lock";

/// How long a starting FolderFox waits for the agent to leave.
const HANDOVER: Duration = Duration::from_secs(3);

static APP: Mutex<Option<File>> = Mutex::new(None);

fn open_lock(dir: &Path, name: &str) -> Option<File> {
    std::fs::create_dir_all(dir).ok()?;
    OpenOptions::new().read(true).write(true).create(true).truncate(false).open(dir.join(name)).ok()
}

/// Whether a FolderFox window program holds `dir`.
fn app_runs(dir: &Path) -> bool {
    // The lock is released as soon as the file is dropped again.
    open_lock(dir, APP_LOCK).is_some_and(|f| matches!(f.try_lock(), Err(TryLockError::WouldBlock)))
}

/// FolderFox is running: a background agent gives the index up.
pub fn app_started() {
    let Some(dir) = index::index_dir() else { return };
    let Some(file) = open_lock(&dir, APP_LOCK) else { return };
    // The agent takes this lock only for an instant, to see whether it is free.
    if file.lock_shared().is_ok() {
        *APP.lock().unwrap_or_else(|e| e.into_inner()) = Some(file);
        // A running agent still has changes to write: read them after that.
        match wait_for_agent(&dir, HANDOVER) {
            Handover::NoAgent => {}
            Handover::Left => index::reload_changes(),
            // Start without it, and take up what it writes once it is gone.
            Handover::TimedOut => {
                index::hold_saves();
                when_agent_leaves(dir, index::agent_left_late);
            }
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
enum Handover {
    NoAgent,
    Left,
    TimedOut,
}

/// Waits at most `limit` until no agent holds `dir`.
fn wait_for_agent(dir: &Path, limit: Duration) -> Handover {
    let Some(file) = open_lock(dir, AGENT_LOCK) else { return Handover::NoAgent };
    let start = std::time::Instant::now();
    let mut result = Handover::NoAgent;
    while matches!(file.try_lock(), Err(TryLockError::WouldBlock)) {
        if start.elapsed() >= limit {
            return Handover::TimedOut;
        }
        result = Handover::Left;
        std::thread::sleep(Duration::from_millis(20));
    }
    result
}

/// Calls `then` on another thread after the agent holding `dir` has gone.
fn when_agent_leaves(dir: PathBuf, then: impl FnOnce() + Send + 'static) {
    let spawned = std::thread::Builder::new().name("folderfox-handover".into()).spawn(move || {
        // A lock that cannot be taken must not leave the app holding back.
        if let Some(file) = open_lock(&dir, AGENT_LOCK) {
            let _ = file.lock();
        }
        then();
    });
    if let Err(e) = spawned {
        crate::debug_log!("index handover thread did not start: {e}");
    }
}

/// FolderFox is quitting: hands the index to a new agent when that is wanted.
pub fn app_quitting() {
    let held = APP.lock().unwrap_or_else(|e| e.into_inner()).take();
    if held.is_none() {
        return;
    }
    drop(held);
    if supported() && index::config().agent && index::exists() {
        spawn();
    }
}

fn wanted(dir: &Path) -> bool {
    index::config().agent && index::exists() && !app_runs(dir)
}

/// The agent process: returns when it is not (or no longer) wanted.
pub fn run() {
    let Some(dir) = index::index_dir() else { return };
    if !wanted(&dir) {
        return;
    }
    let Some(only) = open_lock(&dir, AGENT_LOCK) else { return };
    if only.try_lock().is_err() {
        return;
    }
    // Before any thread is started: they inherit it.
    lower_priority();
    index::refresh_if_stale();
    let mut since_check = 0u32;
    loop {
        std::thread::sleep(Duration::from_millis(100));
        since_check += 1;
        // The app is noticed at once, a changed setting within five seconds.
        if app_runs(&dir) || (since_check >= 50 && !wanted(&dir)) {
            break;
        }
        if since_check >= 50 {
            since_check = 0;
        }
    }
    // A build that is under way is dropped; the index on disk stays whole.
    index::CANCEL.store(true, Ordering::SeqCst);
    index::flush();
    drop(only);
}

fn lower_priority() {
    #[cfg(unix)]
    // SAFETY: both calls only change the scheduling of this process.
    unsafe {
        libc::setpriority(libc::PRIO_PROCESS, 0, 19);
        // IOPRIO_WHO_PROCESS, this one, the idle class: the disk is used when
        // nothing else wants it.
        #[cfg(target_os = "linux")]
        libc::syscall(libc::SYS_ioprio_set, 1, 0, 3 << 13);
    }
    #[cfg(windows)]
    folderfox_win::memory::lower_priority();
}

/// Where the agent can be started at sign-in.
pub fn supported() -> bool {
    cfg!(windows) || (cfg!(target_os = "linux") && !Path::new("/.flatpak-info").exists())
}

/// Turns the agent on or off: the setting and the start at sign-in. A running
/// agent notices by itself.
pub fn set_enabled(on: bool) -> Result<(), String> {
    if !supported() {
        return Err(tr("Фоновое обновление индекса здесь не поддерживается").into());
    }
    let mut config = index::config();
    let was = config.agent;
    config.agent = on;
    switch(on, was, autostart, || index::save_config(&config))
}

/// The start at sign-in and the setting change together or not at all.
fn switch(
    on: bool,
    was: bool,
    autostart: impl Fn(bool) -> Result<(), String>,
    save: impl FnOnce() -> Result<(), String>,
) -> Result<(), String> {
    autostart(on)?;
    save().inspect_err(|_| {
        let _ = autostart(was);
    })
}

/// The program to start again: an AppImage runs from a mount that goes away.
fn program() -> Result<PathBuf, String> {
    if cfg!(target_os = "linux")
        && let Some(image) = std::env::var_os("APPIMAGE")
    {
        return Ok(image.into());
    }
    std::env::current_exe().map_err(|e| e.to_string())
}

fn spawn() {
    let Ok(program) = program() else { return };
    let mut command = std::process::Command::new(program);
    command
        .arg(ARGUMENT)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null());
    // Not part of this process group: closing a terminal leaves it running.
    #[cfg(unix)]
    std::os::unix::process::CommandExt::process_group(&mut command, 0);
    #[cfg(windows)]
    {
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        std::os::windows::process::CommandExt::creation_flags(&mut command, CREATE_NO_WINDOW);
    }
    if let Err(e) = command.spawn() {
        crate::debug_log!("index agent did not start: {e}");
    }
}

/// The `Exec` line quoting of the desktop entry specification.
#[cfg(any(target_os = "linux", test))]
fn desktop_entry(program: &str) -> String {
    let mut quoted = String::new();
    for c in program.chars() {
        match c {
            // Read twice: once as a string value, once as a command line.
            '\\' => quoted.push_str("\\\\\\\\"),
            '"' | '`' | '$' => {
                quoted.push_str("\\\\");
                quoted.push(c);
            }
            '%' => quoted.push_str("%%"),
            '\n' | '\r' => {}
            _ => quoted.push(c),
        }
    }
    let test = program.replace('\\', "\\\\").replace(['\n', '\r'], "");
    format!(
        "[Desktop Entry]\nType=Application\nName=FolderFox index\nExec=\"{quoted}\" {ARGUMENT}\n\
         TryExec={test}\nNoDisplay=true\nTerminal=false\n"
    )
}

#[cfg(target_os = "linux")]
fn autostart(on: bool) -> Result<(), String> {
    let dir = dirs::config_dir().ok_or("no config dir")?.join("autostart");
    let file = dir.join("folderfox-index-agent.desktop");
    if !on {
        return match std::fs::remove_file(&file) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e.to_string()),
            _ => Ok(()),
        };
    }
    let program = program()?;
    let program = program.to_str().ok_or_else(|| tr("Путь к программе не в UTF-8"))?;
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    crate::util::write_bytes_atomic(&file, desktop_entry(program).as_bytes(), false).map_err(|e| e.to_string())
}

#[cfg(windows)]
fn autostart(on: bool) -> Result<(), String> {
    const RUN: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";
    const NAME: &str = "FolderFoxIndexAgent";
    if !on {
        return folderfox_win::winutil::reg_delete_value_hkcu(RUN, NAME);
    }
    let command = format!("\"{}\" {ARGUMENT}", program()?.display());
    folderfox_win::winutil::reg_set_value_hkcu(RUN, Some(NAME), &command)
}

#[cfg(not(any(windows, target_os = "linux")))]
fn autostart(_on: bool) -> Result<(), String> {
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_agent_sees_a_running_app() {
        let dir = tempfile::tempdir().unwrap();
        assert!(!app_runs(dir.path()));
        let app = open_lock(dir.path(), APP_LOCK).unwrap();
        app.lock_shared().unwrap();
        assert!(app_runs(dir.path()));
        drop(app);
        assert!(!app_runs(dir.path()));
    }

    #[test]
    fn the_app_waits_for_the_agent_to_leave() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(wait_for_agent(dir.path(), HANDOVER), Handover::NoAgent);
        let agent = open_lock(dir.path(), AGENT_LOCK).unwrap();
        agent.lock().unwrap();
        let leaving = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(200));
            drop(agent);
        });
        let start = std::time::Instant::now();
        assert_eq!(wait_for_agent(dir.path(), HANDOVER), Handover::Left);
        assert!(start.elapsed() >= Duration::from_millis(150) && start.elapsed() < HANDOVER);
        leaving.join().unwrap();
    }

    #[test]
    fn a_slow_agent_is_reported_and_followed_up() {
        let dir = tempfile::tempdir().unwrap();
        let agent = open_lock(dir.path(), AGENT_LOCK).unwrap();
        agent.lock().unwrap();
        assert_eq!(wait_for_agent(dir.path(), Duration::from_millis(60)), Handover::TimedOut);
        let (tx, rx) = std::sync::mpsc::channel();
        when_agent_leaves(dir.path().to_path_buf(), move || {
            let _ = tx.send(());
        });
        assert!(rx.recv_timeout(Duration::from_millis(100)).is_err(), "the agent is still there");
        drop(agent);
        assert!(rx.recv_timeout(HANDOVER).is_ok());
    }

    #[test]
    fn autostart_is_put_back_when_the_setting_is_not_saved() {
        let now = std::cell::Cell::new(false);
        let set = |on| {
            now.set(on);
            Ok(())
        };
        assert!(switch(true, false, set, || Err("disk full".into())).is_err());
        assert!(!now.get());
        assert!(switch(true, false, set, || Ok(())).is_ok());
        assert!(now.get());
    }

    #[test]
    fn a_program_path_is_quoted_in_the_desktop_entry() {
        let entry = desktop_entry("/opt/a \"b\" $c 100%/folderfox");
        assert!(entry.contains(r#"Exec="/opt/a \\"b\\" \\$c 100%%/folderfox" --index-agent"#), "{entry}");
        assert!(entry.contains("TryExec=/opt/a \"b\" $c 100%/folderfox\n"));
    }
}
