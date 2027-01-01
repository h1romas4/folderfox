//! Which FolderFox window is in front: background code (jobs, undo history)
//! attributes its work to it.

use std::sync::atomic::{AtomicU64, Ordering};

static ACTIVE_WINDOW: AtomicU64 = AtomicU64::new(0);

/// The FolderFox window in front (0: none yet), set by each window when it
/// draws as the active one. A job started by the user belongs to it.
pub fn active_window() -> u64 {
    ACTIVE_WINDOW.load(Ordering::Relaxed)
}

pub fn set_active_window(id: u64) {
    ACTIVE_WINDOW.store(id, Ordering::Relaxed);
}
