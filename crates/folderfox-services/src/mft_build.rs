//! The program's side of the NTFS MFT build: the elevated launch and what
//! the settings show. The build itself is `folderfox_index::mft_build`.

use std::sync::Mutex;
use std::time::{Duration, Instant};

pub use folderfox_index::mft_build::run;
use folderfox_index::mft_build::error_file;

/// When the elevated build was started from this app (for the status line).
static STARTED: Mutex<Option<(Instant, u64)>> = Mutex::new(None);
/// A started build is no longer reported after this long.
const WAIT_AT_MOST: Duration = Duration::from_secs(300);

/// Whether an elevated build started from here has not finished yet.
pub fn running() -> bool {
    let mut g = STARTED.lock().unwrap_or_else(|e| e.into_inner());
    let Some((at, built)) = *g else { return false };
    let done = crate::index::status().built.map_or(0, |t| {
        t.duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs())
    }) != built;
    if done || at.elapsed() > WAIT_AT_MOST || last_error().is_some() {
        *g = None;
        // Only the foreground process should keep watching after an
        // elevated MFT build. The helper exits as soon as it publishes.
        if done && crate::index::exists() {
            crate::index::start_live_watcher();
        }
        return false;
    }
    true
}

/// The error of the last elevated build, if it failed.
pub fn last_error() -> Option<String> {
    let text = std::fs::read_to_string(error_file()?).ok()?;
    let t = text.trim();
    (!t.is_empty()).then(|| t.to_string())
}

#[cfg(windows)]
pub fn start_elevated() -> Result<(), String> {
    use crate::i18n::tr;
    use windows::Win32::UI::Shell::ShellExecuteW;
    use windows::Win32::UI::WindowsAndMessaging::SW_HIDE;
    use windows::core::{PCWSTR, w};

    if running() || crate::index::is_building() {
        return Err(tr("индекс уже строится").into());
    }
    let dir = crate::index::index_dir().ok_or("no data dir")?;
    let _ = std::fs::create_dir_all(&dir);
    if let Some(f) = error_file() {
        let _ = std::fs::remove_file(f);
    }
    let exe = std::env::current_exe().map_err(|e| e.to_string())?;
    let wide = |s: &str| s.encode_utf16().chain(std::iter::once(0)).collect::<Vec<u16>>();
    let exe_w = wide(&exe.to_string_lossy());
    let args_w = wide(&format!("--mft-build \"{}\"", dir.to_string_lossy().trim_end_matches('\\')));
    let built = crate::index::status()
        .built
        .map_or(0, |t| t.duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs()));
    let h = unsafe {
        ShellExecuteW(None, w!("runas"), PCWSTR(exe_w.as_ptr()), PCWSTR(args_w.as_ptr()), PCWSTR::null(), SW_HIDE)
    };
    if (h.0 as isize) <= 32 {
        return Err(tr("Не удалось запустить с правами администратора (UAC отменён)").into());
    }
    *STARTED.lock().unwrap_or_else(|e| e.into_inner()) = Some((Instant::now(), built));
    Ok(())
}

#[cfg(not(windows))]
pub fn start_elevated() -> Result<(), String> {
    Err("NTFS MFT is only available on Windows".into())
}

/// What the settings page shows about the MFT build.
#[derive(Clone, Debug, Default)]
pub struct MftState {
    pub running: bool,
    pub error: Option<String>,
}

pub fn state() -> MftState {
    MftState { running: running(), error: last_error() }
}
