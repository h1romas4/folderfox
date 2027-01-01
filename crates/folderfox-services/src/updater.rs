//! Background auto-updater with `minisign` signature verification,
//! metered-network & active-copy guards, and automatic rollback.
//!
//! Model (three install kinds, see `PackageKind`):
//! - Windows portable / per-user install in a writable folder: a release
//!   carries `folderfox-v<ver>-windows-x64.zip` (exe, look, preview worker, dialog
//!   DLL) and `<zip>.minisig`.
//! - Linux tar.gz install (exe folder writable, not an AppImage, not under
//!   `/usr` outside `/usr/local`): `folderfox-v<ver>-linux-x64.tar.gz` (a top
//!   folder with `folderfox`, `folderfox-look`, `folderfox-preview-worker`, ...) + `.minisig`.
//! - AppImage whose folder is writable: `folderfox-v<ver>-x86_64.AppImage` +
//!   `.AppImage.minisig`; the whole file is replaced.
//!
//! CI signs every package with the trusted comment `folderfox <ver> <asset>`, so
//! the signature binds version and file name: an old signed package cannot be
//! replayed as a newer one or under another name.
//! - `check_and_stage` downloads both, verifies them with the key compiled into
//!   this binary and stores them in `.folderfox-update/` beside the exe (or beside
//!   the AppImage).
//! - `startup_guard` (next launch, before GPUI) verifies the staged package
//!   again, refuses anything not newer than the running version, extracts the
//!   known files (archives; bare names at any depth, regular files only) as
//!   `<name>.new`, swaps every file (`<name>` -> `<name>.bak`), probes
//!   `<exe> --verify-update` and rolls everything back on failure. An AppImage
//!   is written as `<appimage>.new`, probed, swapped in, probed again and
//!   restored from `<appimage>.bak` if that fails. The `.bak` files and the
//!   stage folder are removed once the new version starts cleanly.
//! - The first window launch after a swap records its PID; when it ends without
//!   reaching `confirm_startup_ok`, the next window launch restores the `.bak`
//!   files and starts the restored version. Service modes (`--api`, `--portal`,
//!   ...) take no part in any of this: they never install a staged package and
//!   never confirm a start.
//! - Every change of `update_state.json` goes through `with_state`, which holds
//!   an OS file lock; without the lock nothing is changed, applied or rolled back.
//! - Where FolderFox cannot replace its own files (Program Files without
//!   elevation, read-only folders, system packages) it only reports the new
//!   version.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use crate::i18n::{tr, trf};

/// Default GitHub Releases API endpoint for FolderFox.
pub const RELEASES_API: &str = "https://api.github.com/repos/kitsuneorg/folderfox/releases/latest";
pub const RELEASES_LATEST_WEB: &str = "https://github.com/kitsuneorg/folderfox/releases/latest";
const RELEASES_DOWNLOAD_BASE: &str = "https://github.com/kitsuneorg/folderfox/releases/download";

/// Embedded minisign public key (base64, `RW...`). Debug builds may override it
/// with `FOLDERFOX_UPDATE_PUBKEY` for testing; release builds always use this one.
pub const MINISIGN_PUBLIC_KEY: &str = "RWTzUEz+clzHnx3b9CKnsQ4gGr85/sAIo6r5DVwxhqW3fja0G9nlKlJ+";

/// Version of the running program (`hooks::Hooks::app_version`).
pub fn current_version() -> &'static str {
    crate::hooks::app_version()
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CheckOutcome {
    UpToDate,
    Staged { version: String },
    AvailableUnsigned { version: String, url: String },
    /// A newer release exists but this install cannot update itself (read-only
    /// folder, AppImage, Linux package): the user installs it from `url`.
    Manual { version: String, url: String },
    /// This version failed to start after a previous update and was rolled
    /// back; it is skipped so the updater never loops on a crashing build.
    FailedBefore { version: String, url: String },
    SkippedBusy,
    SkippedMetered,
    Error(String),
}

/// How far the update of this installation has got.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "snake_case")]
enum UpdateStage {
    #[default]
    Idle,
    /// A verified package waits for the next window launch.
    Staged,
    /// Swapped in, not yet confirmed by `confirm_startup_ok()`.
    PendingVerify,
    RolledBack,
    /// Some `.bak` files could not be put back.
    RollbackFailed,
}

impl<'de> serde::Deserialize<'de> for UpdateStage {
    /// Anything unknown is `Idle`: failing here would discard the whole file.
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let value = serde_json::Value::deserialize(deserializer)?;
        Ok(match value.as_str() {
            Some("staged") => UpdateStage::Staged,
            Some("pending_verify") => UpdateStage::PendingVerify,
            Some("rolled_back") => UpdateStage::RolledBack,
            Some("rollback_failed") => UpdateStage::RollbackFailed,
            _ => UpdateStage::Idle,
        })
    }
}

#[derive(Clone, Debug, Default, serde::Serialize, serde::Deserialize)]
struct UpdateState {
    /// Identity of the installation this state belongs to: canonical target
    /// path plus package kind. Empty in files written by older builds.
    #[serde(default)]
    install: String,
    #[serde(default)]
    stage: UpdateStage,
    #[serde(default)]
    from_version: String,
    #[serde(default)]
    to_version: String,
    #[serde(default)]
    last_check_unix: u64,
    #[serde(default)]
    rollback_reason: Option<String>,
    /// A newer release this install cannot put in place by itself.
    #[serde(default)]
    seen_version: String,
    /// A boot attempt under `pending_verify` was recorded; finding it set
    /// again on the next start means the previous launch crashed before
    /// `confirm_startup_ok()`.
    #[serde(default)]
    verify_attempted: bool,
    /// The process that made this attempt: while it is alive the attempt is
    /// still under way, not crashed.
    #[serde(default)]
    verify_pid: Option<u32>,
    /// A version rolled back after failing to start; skipped when checking.
    #[serde(default)]
    failed_version: String,
}

fn state_file() -> Option<PathBuf> {
    dirs::data_local_dir()
        .or_else(dirs::cache_dir)
        .map(|d| d.join("FolderFox").join("update_state.json"))
}

/// Identifies the installation for the shared `update_state.json`: two copies
/// of FolderFox on one machine must not apply or roll back each other's update.
fn install_key(kind: PackageKind, target: &Path) -> String {
    let kind = match kind {
        PackageKind::WindowsZip => "windows-zip",
        PackageKind::LinuxTar => "linux-tar",
        PackageKind::AppImage => "appimage",
    };
    let resolved = match std::fs::canonicalize(target) {
        Ok(path) => path,
        Err(_) => {
            let dir = target
                .parent()
                .map(|d| std::fs::canonicalize(d).unwrap_or_else(|_| d.to_path_buf()))
                .unwrap_or_default();
            dir.join(target.file_name().unwrap_or_default())
        }
    };
    format!("{kind}|{}", resolved.display())
}

/// A file without an identity was written by an older build: the first
/// installation that reads it may claim it.
fn state_belongs_to(state: &UpdateState, key: &str) -> bool {
    state.install.is_empty() || state.install == key
}

/// First arguments of the modes that pass `startup_guard` but never open the
/// main window, so they never reach `confirm_startup_ok()`.
const SERVICE_MODES: &[&str] = &[
    "--api",
    "--look",
    "--open-with-folder",
    "--pick",
    "--pick-pipe",
    "--portal",
    "--restore-default",
    "--set-default",
];

/// Whether `first_arg` starts a service mode instead of the main window.
fn is_service_mode(first_arg: Option<&std::ffi::OsStr>) -> bool {
    first_arg.and_then(|a| a.to_str()).is_some_and(|a| SERVICE_MODES.contains(&a))
}

/// Whether a process with this ID exists. An unclear answer counts as alive:
/// it only puts a rollback off, while a wrong "dead" would undo a good update.
#[cfg(unix)]
fn is_pid_alive(pid: u32) -> bool {
    // 0 and negative values address process groups.
    let Some(id) = libc::pid_t::try_from(pid).ok().filter(|id| *id > 0) else { return false };
    // SAFETY: signal 0 only checks that the process exists.
    if unsafe { libc::kill(id, 0) } != 0 {
        return std::io::Error::last_os_error().raw_os_error() != Some(libc::ESRCH);
    }
    // A zombie has ended, only its parent has not collected it yet.
    #[cfg(target_os = "linux")]
    if let Ok(stat) = std::fs::read_to_string(format!("/proc/{pid}/stat"))
        && let Some((_, rest)) = stat.rsplit_once(')')
    {
        return !matches!(rest.trim_start().chars().next(), Some('Z' | 'X'));
    }
    true
}

#[cfg(windows)]
fn is_pid_alive(pid: u32) -> bool {
    use windows::Win32::Foundation::{CloseHandle, ERROR_INVALID_PARAMETER, WAIT_OBJECT_0};
    use windows::Win32::System::Threading::{OpenProcess, PROCESS_SYNCHRONIZE, WaitForSingleObject};
    if pid == 0 {
        return false;
    }
    // SAFETY: plain calls; the handle is closed before returning.
    unsafe {
        match OpenProcess(PROCESS_SYNCHRONIZE, false, pid) {
            Ok(process) => {
                // Signaled once the process has ended, even while others hold it open.
                let ended = WaitForSingleObject(process, 0) == WAIT_OBJECT_0;
                let _ = CloseHandle(process);
                !ended
            }
            // No such process; anything else (access denied) means there is one.
            Err(e) => e.code() != ERROR_INVALID_PARAMETER.to_hresult(),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PendingVerifyAction {
    Ignore,
    RecordAttempt,
    RollBack,
}

/// What a launch as process `me` does about an update that has not been
/// confirmed yet.
fn pending_verify_action(
    state: &UpdateState,
    owned: bool,
    service_mode: bool,
    me: u32,
    alive: &dyn Fn(u32) -> bool,
) -> PendingVerifyAction {
    if !owned || service_mode {
        return PendingVerifyAction::Ignore;
    }
    match state.verify_pid.filter(|_| state.verify_attempted) {
        // Another launch is still starting (such as a quick double click).
        Some(pid) if pid != me && alive(pid) => PendingVerifyAction::Ignore,
        // Our own ID was recorded by an earlier process that had it before us.
        Some(_) => PendingVerifyAction::RollBack,
        // No attempt, or nothing that proves it crashed.
        None => PendingVerifyAction::RecordAttempt,
    }
}

/// Applies `pending_verify_action` to `state` and the files of `target`; the
/// caller saves the state unless the action is `Ignore`.
fn track_pending_verify(
    kind: PackageKind,
    target: &Path,
    state: &mut UpdateState,
    owned: bool,
    service_mode: bool,
    me: u32,
    alive: &dyn Fn(u32) -> bool,
) -> PendingVerifyAction {
    let action = pending_verify_action(state, owned, service_mode, me, alive);
    match action {
        PendingVerifyAction::Ignore => {}
        PendingVerifyAction::RecordAttempt => {
            state.verify_attempted = true;
            state.verify_pid = Some(me);
        }
        PendingVerifyAction::RollBack => {
            rollback_failed_start(kind, target, state);
        }
    }
    action
}

fn version_failed_before(state: &UpdateState, version: &str) -> bool {
    !state.failed_version.is_empty() && state.failed_version == version
}

fn current_install_key() -> Option<String> {
    let exe = std::env::current_exe().ok()?;
    let (kind, target) = install_target(&exe)?;
    Some(install_key(kind, &target))
}

fn my_state_owned(state: &UpdateState, mine: Option<&str>) -> bool {
    mine.is_none_or(|key| state_belongs_to(state, key))
}

/// Tries for the state lock, 20 ms apart: about 1 s where a window waits for it.
const LOCK_ATTEMPTS: usize = 50;
/// About 10 s, where nobody waits or giving up would cost a false rollback.
const LOCK_ATTEMPTS_PATIENT: usize = 500;

/// OS lock serializing `update_state.json` changes and the file operations that
/// go with them across processes. The system releases it when its holder ends,
/// however that happens. The file itself stays: unlinking it would let two
/// processes hold locks on two different files of the same name.
struct StateLock(std::fs::File);

impl Drop for StateLock {
    fn drop(&mut self) {
        // Closing is not enough while a child being spawned still shares the file.
        let _ = self.0.unlock();
    }
}

fn acquire_lock_at(lock_path: &Path, max_attempts: usize) -> Option<StateLock> {
    if let Some(parent) = lock_path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let file = std::fs::OpenOptions::new().read(true).write(true).create(true).truncate(false).open(lock_path).ok()?;
    for attempt in 0..max_attempts {
        match file.try_lock() {
            Ok(()) => return Some(StateLock(file)),
            Err(std::fs::TryLockError::WouldBlock) => {
                if attempt + 1 < max_attempts {
                    std::thread::sleep(Duration::from_millis(20));
                }
            }
            Err(std::fs::TryLockError::Error(e)) => {
                crate::debug_log!("updater: cannot lock {}: {e}", lock_path.display());
                return None;
            }
        }
    }
    None
}

/// The update state while its lock is held: the only way to save it.
struct LockedState {
    state: UpdateState,
    path: PathBuf,
    _lock: StateLock,
}

impl LockedState {
    fn save(&self) -> Result<(), String> {
        crate::util::write_json_atomic(&self.path, &self.state, false).map_err(|e| {
            crate::debug_log!("updater: cannot save {}: {e}", self.path.display());
            format!("{}: {e}", self.path.display())
        })
    }
}

/// Runs `change` on the freshly loaded state under the lock, which is released
/// before this returns. `None`: no lock, `change` did not run. `change` saves
/// by itself, since some steps have to be on disk before the next one.
fn with_state<R>(max_attempts: usize, change: impl FnOnce(&mut LockedState) -> R) -> Option<R> {
    with_state_at(&state_file()?, max_attempts, change)
}

fn with_state_at<R>(path: &Path, max_attempts: usize, change: impl FnOnce(&mut LockedState) -> R) -> Option<R> {
    // Not `.lock`: versions up to 0.6.4 create and delete that one, and wait
    // for it whenever it exists.
    let Some(lock) = acquire_lock_at(&path.with_extension("oslock"), max_attempts) else {
        crate::debug_log!("updater: state lock unavailable, nothing changed");
        return None;
    };
    let state = crate::util::load_json_resilient(path);
    Some(change(&mut LockedState { state, path: path.to_path_buf(), _lock: lock }))
}

/// A look at the state without the lock; changes go through `with_state`.
fn load_state() -> UpdateState {
    state_file()
        .map(|p| crate::util::load_json_resilient(&p))
        .unwrap_or_default()
}

fn status_cell() -> &'static Mutex<Option<String>> {
    static STATUS: OnceLock<Mutex<Option<String>>> = OnceLock::new();
    STATUS.get_or_init(|| Mutex::new(None))
}

fn set_status_banner(msg: Option<String>) {
    *status_cell().lock().unwrap_or_else(|e| e.into_inner()) = msg;
}

/// Returns the latest user-visible updater status or rollback notice, if any.
pub fn status_notice() -> Option<String> {
    status_cell().lock().unwrap_or_else(|e| e.into_inner()).clone()
}

/// Starts `target` with the arguments of this process; true when it runs.
fn hand_off_to(target: &Path) -> bool {
    std::process::Command::new(target).args(std::env::args_os().skip(1)).spawn().is_ok()
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum StartupWork {
    Nothing,
    Verify,
    Apply,
    ShowNotice,
}

/// What a launch has to do about the update state it finds.
fn startup_work(stage: UpdateStage, owned: bool, service_mode: bool) -> StartupWork {
    // A service call must neither swap the program nor end before it answered.
    if service_mode || !owned {
        return StartupWork::Nothing;
    }
    match stage {
        UpdateStage::Idle => StartupWork::Nothing,
        UpdateStage::PendingVerify => StartupWork::Verify,
        UpdateStage::Staged => StartupWork::Apply,
        UpdateStage::RolledBack | UpdateStage::RollbackFailed => StartupWork::ShowNotice,
    }
}

/// Runs BEFORE GPUI starts on every process launch.
/// - Handles `--verify-update`: exits immediately with code 0 (proves OS/AV allowed the new binary to execute).
/// - If a verified package is staged, installs it (see the module docs) and
///   rolls every file back if the new exe does not start.
/// - If we are booting right after a successful swap (`pending_verify`), waits
///   for `confirm_startup_ok()` before removing the `.bak` files. When the
///   launch before this one crashed, restores them and starts the old version.
/// - Service modes and launches that cannot get the state lock do none of this.
pub fn startup_guard() {
    let first_arg = std::env::args_os().nth(1);
    if first_arg.as_deref().and_then(|a| a.to_str()) == Some("--verify-update") {
        std::process::exit(0);
    }
    if is_service_mode(first_arg.as_deref()) {
        return;
    }
    let Ok(exe) = std::env::current_exe() else { return };
    let Some((kind, target)) = install_target(&exe) else { return };
    let mine = install_key(kind, &target);
    remove_failed_leftovers(kind, &target);
    let handed_off = with_state(LOCK_ATTEMPTS, |locked| {
        let owned = state_belongs_to(&locked.state, &mine);
        match startup_work(locked.state.stage, owned, false) {
            StartupWork::Nothing => false,
            StartupWork::Verify => verify_pending(locked, kind, &target, &mine),
            StartupWork::Apply => apply_staged(locked, kind, &target, &mine),
            StartupWork::ShowNotice => {
                set_status_banner(locked.state.rollback_reason.clone());
                if locked.state.stage == UpdateStage::RollbackFailed && rollback_resolved(kind, &target) {
                    locked.state.stage = UpdateStage::RolledBack;
                    let _ = locked.save();
                }
                false
            }
        }
    });
    // The lock is released by now: the started version needs it.
    if handed_off == Some(true) {
        std::process::exit(0);
    }
}

/// `startup_guard` for an update that is not confirmed yet; true when the
/// restored version was started and this process has to end.
fn verify_pending(locked: &mut LockedState, kind: PackageKind, target: &Path, mine: &str) -> bool {
    // The updated binary has started, but deleting the `.bak` files waits for
    // `confirm_startup_ok()` after GPUI initializes: if this start fails
    // before that, the backups must stay for a rollback.
    let had_backup = main_backup(kind, target).is_some_and(|bak| bak.exists());
    match track_pending_verify(kind, target, &mut locked.state, true, false, std::process::id(), &is_pid_alive) {
        PendingVerifyAction::Ignore => false,
        PendingVerifyAction::RecordAttempt => {
            let _ = locked.save();
            false
        }
        PendingVerifyAction::RollBack => {
            locked.state.install = mine.to_string();
            let _ = locked.save();
            // This process still runs the version that cannot start: go on
            // in the restored one. Without a backup `target` is unchanged.
            if had_backup && locked.state.stage == UpdateStage::RolledBack && hand_off_to(target) {
                return true;
            }
            set_status_banner(locked.state.rollback_reason.clone());
            false
        }
    }
}

/// `startup_guard` for a staged package; true when the new version was started
/// and this process has to end.
fn apply_staged(locked: &mut LockedState, kind: PackageKind, target: &Path, mine: &str) -> bool {
    // The file may have been swapped since the download.
    if kind == PackageKind::AppImage && !is_replaceable(target) {
        return false;
    }
    // Never replace files under a running FolderFox instance; that instance
    // will apply the staged update on its next restart.
    if another_instance_running() {
        return false;
    }
    let result = apply_staged_package(kind, target, &locked.state.to_version);
    locked.state.install = mine.to_string();
    match result {
        Ok(()) => {
            locked.state.stage = UpdateStage::PendingVerify;
            locked.state.verify_attempted = false;
            locked.state.verify_pid = None;
            // Hand off execution to the new binary with the original arguments,
            // but only when a failed start of it could be noticed.
            if locked.save().is_ok() && hand_off_to(target) {
                return true;
            }
            // Handoff failed: actually roll back from .bak before clearing PendingVerify.
            let restore_errs = restore_known_backups(kind, target);
            if let Some(dir) = target.parent() {
                let _ = std::fs::remove_dir_all(dir.join(STAGE_DIR));
            }
            if restore_errs.is_empty() {
                locked.state.stage = UpdateStage::RolledBack;
                locked.state.rollback_reason = Some(tr("Не удалось перезапустить обновлённый FolderFox").into());
            } else {
                locked.state.stage = UpdateStage::RollbackFailed;
                locked.state.rollback_reason = Some(trf(
                    "Обновление не установлено, откат выполнен не полностью: {}",
                    &[&restore_errs.join("; ")],
                ));
            }
        }
        Err(e) => {
            if let Some(dir) = target.parent() {
                let _ = std::fs::remove_dir_all(dir.join(STAGE_DIR));
            }
            crate::debug_log!("updater: staged package rejected: {e}");
            let incomplete = e.contains("rollback_incomplete:");
            locked.state.stage = if incomplete { UpdateStage::RollbackFailed } else { UpdateStage::RolledBack };
            let clean = e.strip_prefix("rollback_incomplete: ").unwrap_or(&e);
            locked.state.rollback_reason = Some(if incomplete {
                trf("Обновление не установлено, откат выполнен не полностью: {}", &[&crate::i18n::say(clean)])
            } else {
                trf("Обновление не установлено, выполнен откат: {}", &[&crate::i18n::say(clean)])
            });
        }
    }
    let _ = locked.save();
    set_status_banner(locked.state.rollback_reason.clone());
    false
}

/// True when another FolderFox instance answers from the shared instance file.
fn another_instance_running() -> bool {
    let Some(file) = crate::instance::info_file() else { return false };
    let Ok(text) = std::fs::read_to_string(&file) else { return false };
    let Ok(info) = serde_json::from_str::<serde_json::Value>(&text) else { return false };
    let Some(port) = info["port"].as_u64().and_then(|p| u16::try_from(p).ok()) else { return false };
    let addr = std::net::SocketAddr::from((std::net::Ipv4Addr::LOCALHOST, port));
    std::net::TcpStream::connect_timeout(&addr, Duration::from_millis(300)).is_ok()
}

/// Restores one swapped file from `<name>.bak`. When replacing the running
/// executable in place is refused (Windows), renames it aside and retries.
fn restore_one_backup(dst: &Path, bak: &Path) -> Result<(), String> {
    if !bak.exists() {
        return Ok(());
    }
    if let Err(first) = std::fs::rename(bak, dst) {
        let aside = sidecar_path(dst, &format!("failed-{}", std::process::id()));
        if std::fs::rename(dst, &aside).is_err() {
            return Err(format!("{} -> {}: {first}", bak.display(), dst.display()));
        }
        match std::fs::rename(bak, dst) {
            Ok(()) => {
                // The old process may still hold the renamed binary; then a
                // later start removes it (`remove_failed_leftovers`).
                let _ = std::fs::remove_file(&aside);
            }
            Err(e) => {
                let _ = std::fs::rename(&aside, dst);
                return Err(format!("{} -> {}: {e}", bak.display(), dst.display()));
            }
        }
    }
    Ok(())
}

fn rollback_resolved(kind: PackageKind, target: &Path) -> bool {
    let resolved = |p: &Path| p.is_file()
        && std::fs::symlink_metadata(sidecar_path(p, "bak"))
            .is_err_and(|e| e.kind() == std::io::ErrorKind::NotFound);
    match kind {
        PackageKind::AppImage => resolved(target),
        PackageKind::WindowsZip | PackageKind::LinuxTar => target.parent().is_some_and(|dir|
            kind.files().iter().all(|name| resolved(&dir.join(name)))),
    }
}

#[test]
fn rollback_requires_restored_files_and_no_backups() {
    let dir = tempfile::tempdir().unwrap();
    let target = dir.path().join("app");
    let backup = sidecar_path(&target, "bak");
    assert!(!rollback_resolved(PackageKind::AppImage, &target));
    std::fs::write(&target, b"restored").unwrap();
    std::fs::write(&backup, b"backup").unwrap();
    assert!(!rollback_resolved(PackageKind::AppImage, &target));
    std::fs::remove_file(backup).unwrap();
    assert!(rollback_resolved(PackageKind::AppImage, &target));
}

/// Restores only FolderFox's own swapped files from `<name>.bak`. Any other
/// `.bak` file in the folder belongs to the user and is never touched.
fn restore_known_backups(kind: PackageKind, target: &Path) -> Vec<String> {
    let mut errs = Vec::new();
    match kind {
        PackageKind::AppImage => {
            if let Err(e) = restore_one_backup(target, &sidecar_path(target, "bak")) {
                errs.push(e);
            }
        }
        PackageKind::WindowsZip | PackageKind::LinuxTar => {
            let Some(dir) = target.parent() else { return errs };
            for name in kind.files() {
                let dst = dir.join(name);
                if let Err(e) = restore_one_backup(&dst, &sidecar_path(&dst, "bak")) {
                    errs.push(e);
                }
            }
        }
    }
    errs
}

/// The backup of the program itself: the file a rollback has to bring back.
fn main_backup(kind: PackageKind, target: &Path) -> Option<PathBuf> {
    match kind {
        PackageKind::AppImage => Some(sidecar_path(target, "bak")),
        PackageKind::WindowsZip | PackageKind::LinuxTar => {
            Some(sidecar_path(&target.parent()?.join(kind.files().first()?), "bak"))
        }
    }
}

/// Removes `<name>.failed-<pid>` files of earlier rollbacks: Windows keeps the
/// replaced program locked until the process that rolled it back has ended
/// (see `restore_one_backup`). Only FolderFox's own files are looked at.
fn remove_failed_leftovers(kind: PackageKind, target: &Path) {
    let Some(dir) = target.parent() else { return };
    if is_system_path(target) {
        return;
    }
    let image = target.file_name().and_then(|n| n.to_str()).filter(|_| kind == PackageKind::AppImage);
    let names: Vec<&str> = kind.files().iter().copied().chain(image).collect();
    let Ok(entries) = std::fs::read_dir(dir) else { return };
    for entry in entries.flatten() {
        let file = entry.file_name();
        let Some(file) = file.to_str() else { continue };
        let Some(pid) = names
            .iter()
            .find_map(|name| file.strip_prefix(name)?.strip_prefix(".failed-"))
            .filter(|digits| digits.bytes().all(|b| b.is_ascii_digit()))
            .and_then(|digits| digits.parse::<u32>().ok())
        else {
            continue;
        };
        // Its process may be in the middle of the rollback and need it back.
        if (pid == std::process::id() || !is_pid_alive(pid)) && entry.file_type().is_ok_and(|t| t.is_file()) {
            let _ = std::fs::remove_file(entry.path());
        }
    }
}

/// Rolls back an update whose new binary crashed before `confirm_startup_ok`
/// and marks its version as failed so it is not staged again. The reason for
/// the user is left in `state.rollback_reason`.
fn rollback_failed_start(kind: PackageKind, target: &Path, state: &mut UpdateState) {
    let restore_errs = restore_known_backups(kind, target);
    if let Some(dir) = target.parent() {
        let _ = std::fs::remove_dir_all(dir.join(STAGE_DIR));
    }
    let reason = if restore_errs.is_empty() {
        state.stage = UpdateStage::RolledBack;
        trf("Обновление не установлено, выполнен откат: {}", &[&tr("новая версия не запустилась")])
    } else {
        state.stage = UpdateStage::RollbackFailed;
        trf("Обновление не установлено, откат выполнен не полностью: {}", &[&restore_errs.join("; ")])
    };
    if !state.to_version.is_empty() {
        state.failed_version = state.to_version.clone();
    }
    state.verify_attempted = false;
    state.verify_pid = None;
    state.rollback_reason = Some(reason);
}

/// This launch ends on purpose before `confirm_startup_ok()` (a running
/// FolderFox took over its request): its attempt must not look like a crash.
pub fn withdraw_startup_attempt() {
    if !cfg!(any(windows, target_os = "linux")) {
        return;
    }
    let mine = current_install_key();
    // Patient: an attempt left behind looks like a crash to the next launch.
    with_state(LOCK_ATTEMPTS_PATIENT, |locked| {
        let owned = my_state_owned(&locked.state, mine.as_deref());
        if withdraw_attempt(&mut locked.state, owned, std::process::id()) {
            let _ = locked.save();
        }
    });
}

fn withdraw_attempt(state: &mut UpdateState, owned: bool, me: u32) -> bool {
    let ours = owned && state.stage == UpdateStage::PendingVerify && state.verify_attempted && state.verify_pid == Some(me);
    if ours {
        state.verify_attempted = false;
        state.verify_pid = None;
    }
    ours
}

/// Called by the main window's launch after the window opens (or immediately in
/// `--no-window` mode): the updated binary really runs, so the `.bak` backups
/// and the staging folder may be removed.
pub fn confirm_startup_ok() {
    let Ok(exe) = std::env::current_exe() else { return };
    let Some((kind, target)) = install_target(&exe) else { return };
    let mine = install_key(kind, &target);
    let try_confirm = move |attempts| {
        with_state(attempts, |locked| {
            if locked.state.stage != UpdateStage::PendingVerify || !state_belongs_to(&locked.state, &mine) {
                return Ok(false);
            }
            if confirm_start(locked, kind, &target, &mine) {
                Ok(true)
            } else {
                Err(())
            }
        })
    };
    if !matches!(try_confirm(LOCK_ATTEMPTS), Some(Ok(_))) {
        // Unconfirmed, this good start would be rolled back at the next launch.
        std::thread::spawn(move || {
            let _ = try_confirm(LOCK_ATTEMPTS_PATIENT);
        });
    }
}

/// Ends a pending update as successful; true when there was one.
fn confirm_start(locked: &mut LockedState, kind: PackageKind, target: &Path, mine: &str) -> bool {
    if locked.state.stage != UpdateStage::PendingVerify || !state_belongs_to(&locked.state, mine) {
        return false;
    }
    locked.state.stage = UpdateStage::Idle;
    locked.state.verify_attempted = false;
    locked.state.verify_pid = None;
    locked.state.failed_version.clear();
    locked.state.install = mine.to_string();
    locked.state.rollback_reason = None;
    // Saved before the backups go: ending in between must not leave a pending
    // update that the next launch takes for a crashed one.
    if locked.save().is_err() {
        return false;
    }
    if let Some(dir) = target.parent() {
        for name in kind.files() {
            let _ = std::fs::remove_file(sidecar_path(&dir.join(name), "bak"));
        }
        let _ = std::fs::remove_dir_all(dir.join(STAGE_DIR));
    }
    if kind == PackageKind::AppImage {
        let _ = std::fs::remove_file(sidecar_path(target, "bak"));
    }
    let ver = &locked.state.to_version;
    if !ver.is_empty() {
        set_status_banner(Some(trf("FolderFox обновлён до v{}", &[ver])));
    }
    true
}

/// What the window offers: an update ready to start, or a release page.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Offer {
    Ready(String),
    Page(String),
}

static OFFER: Mutex<Option<Offer>> = Mutex::new(None);
static BUSY: AtomicBool = AtomicBool::new(false);
static DONE: AtomicU64 = AtomicU64::new(0);
static TOTAL: AtomicU64 = AtomicU64::new(0);

pub fn offer() -> Option<Offer> {
    OFFER.lock().unwrap_or_else(|e| e.into_inner()).clone()
}

pub fn set_offer(offer: Option<Offer>) {
    *OFFER.lock().unwrap_or_else(|e| e.into_inner()) = offer;
}

/// Bytes loaded and the whole size (0 while the server is still being asked);
/// `None` when no check runs.
pub fn progress() -> Option<(u64, u64)> {
    BUSY.load(Ordering::Relaxed).then(|| (DONE.load(Ordering::Relaxed), TOTAL.load(Ordering::Relaxed)))
}

/// Only one check at a time: both would write to the same folder.
pub struct Turn;

impl Turn {
    pub fn take() -> Option<Turn> {
        (!BUSY.swap(true, Ordering::AcqRel)).then(|| {
            DONE.store(0, Ordering::Relaxed);
            TOTAL.store(0, Ordering::Relaxed);
            Turn
        })
    }
}

impl Drop for Turn {
    fn drop(&mut self) {
        BUSY.store(false, Ordering::Release);
    }
}

fn unix_now() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs())
}

/// When the program looks for an update by itself: once a day.
pub struct Daily {
    mine: Option<String>,
    last_local_check: u64,
}

impl Daily {
    /// Also offers again a newer release found by an earlier run.
    pub fn start() -> Daily {
        let mine = current_install_key();
        let state = load_state();
        let seen = if my_state_owned(&state, mine.as_deref()) { state.seen_version } else { String::new() };
        if !seen.is_empty() && is_newer_version(current_version(), &seen) {
            set_offer(Some(Offer::Page(seen)));
        }
        Daily { mine, last_local_check: 0 }
    }

    /// True once a day; the caller checks then.
    pub fn due(&mut self) -> bool {
        let last = {
            let state = load_state();
            if my_state_owned(&state, self.mine.as_deref()) {
                state.last_check_unix.max(self.last_local_check)
            } else {
                self.last_local_check
            }
        };
        let due = unix_now().saturating_sub(last) >= 24 * 3600;
        if due {
            self.last_local_check = unix_now();
        }
        due
    }
}

/// Puts the result of a check where the window looks for it; `force`: the user
/// asked for the check.
pub fn publish(outcome: &CheckOutcome, force: bool) {
    match outcome {
        CheckOutcome::Staged { version } => set_offer(Some(Offer::Ready(version.clone()))),
        CheckOutcome::AvailableUnsigned { version, .. } | CheckOutcome::Manual { version, .. } => {
            set_offer(Some(Offer::Page(version.clone())));
        }
        CheckOutcome::UpToDate | CheckOutcome::FailedBefore { .. } => set_offer(None),
        _ => {}
    }
    // A failed check nobody asked for is not worth a message.
    if force
        || !matches!(
            outcome,
            CheckOutcome::Error(_)
                | CheckOutcome::FailedBefore { .. }
                | CheckOutcome::SkippedBusy
                | CheckOutcome::SkippedMetered
        )
    {
        set_status_banner(Some(outcome.text()));
    }
}

/// Refuses a restart in the middle of file operations.
pub fn restart_guard(active_jobs: bool) -> Result<(), String> {
    if active_jobs {
        return Err(tr("Сначала дождитесь конца файловых операций").into());
    }
    Ok(())
}

impl CheckOutcome {
    fn text(&self) -> String {
        match self {
            CheckOutcome::UpToDate => trf("Установлена актуальная версия (v{}).", &[&current_version()]),
            CheckOutcome::Staged { version } => {
                trf("Обновление v{} загружено и проверено — применится при следующем запуске", &[version])
            }
            CheckOutcome::AvailableUnsigned { version, .. } => {
                trf("Доступна v{}, но без подписи minisign (автоустановка пропущена).", &[version])
            }
            CheckOutcome::Manual { version, url } => trf(
                "Доступна v{}. Эта установка не может обновиться сама (папка только для чтения или установка из пакета) — скачайте: {}",
                &[version, url],
            ),
            CheckOutcome::FailedBefore { version, url } => trf(
                "Версия v{} откачена после сбоя запуска и пропущена; скачайте вручную: {}",
                &[version, url],
            ),
            CheckOutcome::SkippedBusy => tr("Отложено: выполняется копирование файлов.").into(),
            CheckOutcome::SkippedMetered => tr("Отложено: лимитное подключение к интернету.").into(),
            CheckOutcome::Error(e) => trf("Ошибка проверки обновлений: {}", &[&crate::i18n::say(e)]),
        }
    }
}

/// Checks for an update now and downloads/verifies/stages it if signed.
/// When `force` is `false` (background check), skips if copying or on metered internet.
pub fn check_and_stage(mirror: &str, force: bool) -> CheckOutcome {
    let outcome = look_and_stage(mirror, force);
    // Put off, not done: asked again within the hour.
    if !matches!(outcome, CheckOutcome::SkippedBusy | CheckOutcome::SkippedMetered) {
        let mine = current_install_key();
        with_state(LOCK_ATTEMPTS_PATIENT, |locked| {
            let state = &mut locked.state;
            if !my_state_owned(state, mine.as_deref()) {
                return;
            }
            if let Some(key) = mine.as_deref() {
                state.install = key.to_string();
            }
            state.last_check_unix = unix_now();
            match &outcome {
                CheckOutcome::AvailableUnsigned { version, .. } | CheckOutcome::Manual { version, .. } => {
                    state.seen_version = version.clone();
                }
                CheckOutcome::FailedBefore { .. } | CheckOutcome::Error(_) => {}
                _ => state.seen_version.clear(),
            }
            let _ = locked.save();
        });
    }
    outcome
}

/// Makes `state` the one of installation `mine`, unless another installation
/// has an update under way.
fn claim_state(state: &mut UpdateState, mine: &str) -> Result<(), String> {
    if !state_belongs_to(state, mine) {
        if matches!(state.stage, UpdateStage::Staged | UpdateStage::PendingVerify | UpdateStage::RollbackFailed) {
            return Err("another FolderFox installation has an active pending update".into());
        }
        // Another installation's idle state: start fresh without touching its files.
        *state = UpdateState::default();
    }
    state.install = mine.to_string();
    Ok(())
}

/// `claim_state` for putting a new package in place: refuses while `.bak` files
/// of the update before may still be needed.
fn claim_for_staging(state: &mut UpdateState, mine: &str) -> Result<(), String> {
    claim_state(state, mine)?;
    match state.stage {
        UpdateStage::PendingVerify => Err("the previous update has not been confirmed yet".into()),
        UpdateStage::RollbackFailed => {
            Err("previous update rollback was incomplete; resolve leftover .bak files before updating again".into())
        }
        UpdateStage::Idle | UpdateStage::Staged | UpdateStage::RolledBack => Ok(()),
    }
}

/// `with_state` for the check, where a busy lock is an error like any other.
fn try_with_state<R>(change: impl FnOnce(&mut LockedState) -> Result<R, String>) -> Result<R, String> {
    with_state(LOCK_ATTEMPTS_PATIENT, change).unwrap_or_else(|| Err(tr("занято другой программой").into()))
}

fn look_and_stage(mirror: &str, force: bool) -> CheckOutcome {
    if !force && crate::ops::has_active_jobs() {
        return CheckOutcome::SkippedBusy;
    }
    if !force && is_metered_connection() {
        return CheckOutcome::SkippedMetered;
    }
    crate::util::ensure_tls_provider();
    let api_url = build_api_url(mirror);
    let agent = ureq::Agent::config_builder()
        .https_only(true)
        .timeout_global(Some(Duration::from_secs(15)))
        .build()
        .new_agent();

    let release_info = match fetch_release_via_api(&agent, &api_url) {
        Ok(info) => info,
        Err(ApiFetchErr::RateLimited) => match fetch_release_via_redirect(mirror) {
            Ok(info) => info,
            Err(e) => return CheckOutcome::Error(e),
        },
        Err(ApiFetchErr::Other(e)) => return CheckOutcome::Error(e),
    };

    let remote_ver = release_info.tag.trim_start_matches('v');
    if remote_ver.is_empty() || !is_newer_version(current_version(), remote_ver) {
        return CheckOutcome::UpToDate;
    }
    let html_url = release_info.html_url;

    let Ok(exe) = std::env::current_exe() else {
        return CheckOutcome::Error("cannot locate current executable".into());
    };
    let Some((kind, target)) = self_update_kind(&exe) else {
        return CheckOutcome::Manual { version: remote_ver.to_string(), url: html_url };
    };

    let package = package_asset(kind, remote_ver);
    let (zip_url, size, sig_url) = match release_info.body {
        Some(ref body) => {
            let (Some((zu, sz)), Some((su, _))) =
                (find_asset(body, &package), find_asset(body, &format!("{package}.minisig")))
            else {
                return CheckOutcome::AvailableUnsigned { version: remote_ver.to_string(), url: html_url };
            };
            (zu, sz, su)
        }
        None => {
            let zu = format!("{RELEASES_DOWNLOAD_BASE}/{}/{package}", release_info.tag);
            let su = format!("{zu}.minisig");
            let sz = head_content_length(&agent, &apply_mirror(mirror, &zu)).unwrap_or(0);
            if sz == 0 {
                return CheckOutcome::AvailableUnsigned { version: remote_ver.to_string(), url: html_url };
            }
            (zu, sz, su)
        }
    };
    let Some(dir) = target.parent() else {
        return CheckOutcome::Error("cannot locate install folder".into());
    };
    let stage = dir.join(STAGE_DIR);
    let mine = install_key(kind, &target);
    // The lock is not held while loading, so every step looks at the state anew.
    let known = try_with_state(|locked| {
        let unclaimed = locked.state.install.is_empty();
        claim_state(&mut locked.state, &mine)?;
        if version_failed_before(&locked.state, remote_ver) {
            return Ok(Some(CheckOutcome::FailedBefore { version: remote_ver.to_string(), url: html_url.clone() }));
        }
        // Loaded before and waiting for the restart (checked again then).
        if locked.state.stage == UpdateStage::Staged
            && locked.state.to_version == remote_ver
            && stage.join(&package).is_file()
        {
            if unclaimed {
                locked.save()?;
            }
            return Ok(Some(CheckOutcome::Staged { version: remote_ver.to_string() }));
        }
        Ok(None)
    });
    match known {
        Ok(None) => {}
        Ok(Some(outcome)) => return outcome,
        Err(e) => return CheckOutcome::Error(e),
    }

    // Re-check busy/metered right before downloading the package.
    if !force && crate::ops::has_active_jobs() {
        return CheckOutcome::SkippedBusy;
    }
    if !force && is_metered_connection() {
        return CheckOutcome::SkippedMetered;
    }

    let sig_text = match download_text(&agent, &apply_mirror(mirror, &sig_url), 16 * 1024) {
        Ok(s) => s,
        Err(e) => return CheckOutcome::Error(format!("sig download: {e}")),
    };
    // An older package still waiting there goes away: forget it first, or the
    // next start would miss its files.
    let cleared = try_with_state(|locked| {
        claim_for_staging(&mut locked.state, &mine)?;
        if locked.state.stage == UpdateStage::Staged {
            locked.state.stage = UpdateStage::Idle;
            locked.save()?;
            set_offer(None);
        }
        let _ = std::fs::remove_dir_all(&stage);
        Ok(())
    });
    if let Err(e) = cleared {
        return CheckOutcome::Error(e);
    }
    let staged = std::fs::create_dir_all(&stage)
        .map_err(|e| format!("cannot stage update beside the install: {e}"))
        .and_then(|_| fetch_package(&apply_mirror(mirror, &zip_url), size, &stage.join(&package)))
        .and_then(|_| {
            check_package_file(kind, &stage.join(&package), &sig_text, remote_ver, &release_key())?;
            std::fs::write(stage.join(format!("{package}.minisig")), &sig_text).map_err(|e| e.to_string())
        })
        .and_then(|_| {
            try_with_state(|locked| {
                claim_for_staging(&mut locked.state, &mine)?;
                locked.state.stage = UpdateStage::Staged;
                locked.state.from_version = current_version().into();
                locked.state.to_version = remote_ver.to_string();
                locked.state.rollback_reason = None;
                locked.save()
            })
        });
    if let Err(e) = staged {
        let _ = std::fs::remove_dir_all(&stage);
        return CheckOutcome::Error(e);
    }

    CheckOutcome::Staged { version: remote_ver.to_string() }
}

struct ReleaseInfo {
    tag: String,
    html_url: String,
    body: Option<serde_json::Value>,
}

enum ApiFetchErr {
    RateLimited,
    Other(String),
}

fn fetch_release_via_api(agent: &ureq::Agent, api_url: &str) -> Result<ReleaseInfo, ApiFetchErr> {
    let mut resp = match agent
        .get(api_url)
        .header("User-Agent", &format!("FolderFox/{}", current_version()))
        .header("Accept", "application/vnd.github+json")
        .call()
    {
        Ok(r) => r,
        Err(ureq::Error::StatusCode(403 | 429)) => return Err(ApiFetchErr::RateLimited),
        Err(e) => return Err(ApiFetchErr::Other(e.to_string())),
    };
    let body: serde_json::Value = resp.body_mut().read_json().map_err(|e| ApiFetchErr::Other(e.to_string()))?;
    let tag = body["tag_name"].as_str().unwrap_or("").to_string();
    let html_url = body["html_url"]
        .as_str()
        .unwrap_or("https://github.com/kitsuneorg/folderfox/releases")
        .to_string();
    Ok(ReleaseInfo { tag, html_url, body: Some(body) })
}

/// Fallback when GitHub API returns 403/429 (e.g. shared office/VPN IP):
/// `github.com/.../releases/latest` responds with 302 `Location: .../releases/tag/vX.Y.Z`
/// without consuming GitHub REST API rate-limit quota.
fn fetch_release_via_redirect(mirror: &str) -> Result<ReleaseInfo, String> {
    crate::util::ensure_tls_provider();
    let url = apply_mirror(mirror, RELEASES_LATEST_WEB);
    let agent = ureq::Agent::config_builder()
        .https_only(true)
        .max_redirects(0)
        .http_status_as_error(false)
        .timeout_global(Some(Duration::from_secs(15)))
        .build()
        .new_agent();
    let resp = agent
        .get(&url)
        .header("User-Agent", &format!("FolderFox/{}", current_version()))
        .call()
        .map_err(|e| e.to_string())?;
    let loc = resp
        .headers()
        .get("location")
        .and_then(|v| v.to_str().ok())
        .ok_or_else(|| format!("запасной запрос releases/latest: нет заголовка Location (HTTP {})", resp.status()))?;
    let tag = parse_tag_from_redirect_location(loc)
        .ok_or_else(|| format!("запасной запрос releases/latest: неожиданный Location '{loc}'"))?;
    Ok(ReleaseInfo {
        html_url: format!("https://github.com/kitsuneorg/folderfox/releases/tag/{tag}"),
        tag,
        body: None,
    })
}

/// Extracts the release tag (`v0.5.1`) from a GitHub `/releases/tag/<tag>` redirect URL.
pub(crate) fn parse_tag_from_redirect_location(location: &str) -> Option<String> {
    let (_, tail) = location.split_once("/releases/tag/")?;
    let tag = tail.split(['?', '#', '/']).next()?.trim();
    if tag.is_empty()
        || tag.len() > 64
        || tag == "."
        || tag == ".."
        || tag.contains("..")
        || !tag.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b'_' | b'+'))
    {
        return None;
    }
    Some(tag.to_string())
}

fn head_content_length(agent: &ureq::Agent, url: &str) -> Option<u64> {
    let resp = agent
        .head(url)
        .header("User-Agent", &format!("FolderFox/{}", current_version()))
        .call()
        .ok()?;
    resp.headers()
        .get("content-length")
        .and_then(|v| v.to_str().ok())
        .and_then(|s| s.trim().parse::<u64>().ok())
}

/// Address and size of a release file.
fn find_asset(release: &serde_json::Value, name: &str) -> Option<(String, u64)> {
    let asset = release["assets"].as_array()?.iter().find(|a| a["name"].as_str() == Some(name))?;
    Some((asset["browser_download_url"].as_str()?.to_string(), asset["size"].as_u64().unwrap_or(0)))
}

/// Loads the package into `to`. There is no limit on
/// the whole time, only on silence: a slow line takes as long as it takes.
fn fetch_package(url: &str, size: u64, to: &Path) -> Result<(), String> {
    if size == 0 || size > MAX_PACKAGE {
        return Err(format!("wrong package size in the release: {size}"));
    }
    let never = AtomicBool::new(false);
    TOTAL.store(size, Ordering::Relaxed);
    crate::deps::download(url, to, size, &crate::deps::Watch { cancel: &never, paused: &never, done: &DONE }).map(drop)
}

fn download_text(agent: &ureq::Agent, url: &str, max_bytes: u64) -> Result<String, String> {
    let bytes = download_bytes(agent, url, max_bytes)?;
    String::from_utf8(bytes).map_err(|e| e.to_string())
}

fn download_bytes(agent: &ureq::Agent, url: &str, max_bytes: u64) -> Result<Vec<u8>, String> {
    use std::io::Read as _;
    let mut resp = agent
        .get(url)
        .header("User-Agent", &format!("FolderFox/{}", current_version()))
        .call()
        .map_err(|e| e.to_string())?;
    let mut out = Vec::new();
    resp.body_mut()
        .as_reader()
        .take(max_bytes + 1)
        .read_to_end(&mut out)
        .map_err(|e| e.to_string())?;
    if out.len() as u64 > max_bytes {
        return Err("download exceeds size limit".into());
    }
    Ok(out)
}

pub fn build_api_url(mirror: &str) -> String {
    let m = mirror.trim().trim_end_matches('/');
    // Only https mirrors: the release JSON picks the files to download.
    if m.is_empty() || !m.starts_with("https://") {
        RELEASES_API.to_string()
    } else if m.contains("repos/") || m.ends_with(".json") {
        m.to_string()
    } else {
        format!("{m}/{RELEASES_API}")
    }
}

pub fn apply_mirror(mirror: &str, url: &str) -> String {
    let m = mirror.trim().trim_end_matches('/');
    if m.is_empty() || !m.starts_with("https://") || m.ends_with(".json") || url.starts_with(m) {
        url.to_string()
    } else {
        format!("{m}/{url}")
    }
}

/// Parses `MAJOR.MINOR.PATCH[-dev.N]` for reliable update ordering:
/// `0.12.0-dev.10 < 0.12.0-dev.11 < 0.12.0 < 0.13.0`.
pub fn is_newer_version(current: &str, candidate: &str) -> bool {
    let parse = |s: &str| -> (u32, u32, u32, bool, u32) {
        let s = s.trim().trim_start_matches('v');
        let s = s.split('+').next().unwrap_or(s);
        let (core, pre) = match s.split_once('-') {
            Some((c, p)) => (c, Some(p)),
            None => (s, None),
        };
        let mut nums = core.split('.').map(|n| n.parse::<u32>().unwrap_or(0));
        let maj = nums.next().unwrap_or(0);
        let min = nums.next().unwrap_or(0);
        let pat = nums.next().unwrap_or(0);
        let is_stable = pre.is_none();
        let pre_num = pre
            .and_then(|p| p.rsplit('.').next())
            .and_then(|n| n.parse::<u32>().ok())
            .unwrap_or(0);
        (maj, min, pat, is_stable, pre_num)
    };
    parse(candidate) > parse(current)
}

/// Returns `true` if the OS reports a metered or roaming internet connection.
#[allow(clippy::needless_bool)]
pub fn is_metered_connection() -> bool {
    if std::env::var_os("FOLDERFOX_FORCE_METERED").is_some() {
        return true;
    }
    #[cfg(windows)]
    {
        use windows::Win32::Networking::NetworkListManager::{
            INetworkCostManager, NLM_CONNECTION_COST_APPROACHINGDATALIMIT,
            NLM_CONNECTION_COST_FIXED, NLM_CONNECTION_COST_OVERDATALIMIT,
            NLM_CONNECTION_COST_ROAMING, NLM_CONNECTION_COST_VARIABLE, NetworkListManager,
        };
        use windows::Win32::System::Com::{CLSCTX_ALL, CoCreateInstance};

        let _com = crate::winutil::ComGuard::sta();
        let mgr: Result<INetworkCostManager, _> =
            unsafe { CoCreateInstance(&NetworkListManager, None, CLSCTX_ALL) };
        if let Ok(mgr) = mgr {
            let mut cost = 0u32;
            if unsafe { mgr.GetCost(&mut cost, std::ptr::null()) }.is_ok() {
                let metered_mask = (NLM_CONNECTION_COST_FIXED.0
                    | NLM_CONNECTION_COST_VARIABLE.0
                    | NLM_CONNECTION_COST_OVERDATALIMIT.0
                    | NLM_CONNECTION_COST_ROAMING.0
                    | NLM_CONNECTION_COST_APPROACHINGDATALIMIT.0) as u32;
                return (cost & metered_mask) != 0;
            }
        }
        false
    }
    #[cfg(not(windows))]
    {
        false
    }
}

#[cfg(test)]
#[path = "updater_tests.rs"]
mod tests;

#[path = "updater_package.rs"]
mod package;
pub use package::*;
