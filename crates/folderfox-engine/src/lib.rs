//! `folderfox-engine`: file systems and everything that changes files, without
//! any UI: listings (`fs`), archives, the job queue (`ops`), undo (`history`),
//! the Recycle Bin, clouds, network places and `location`.
//!
//! What only the program can do is handed in once at startup: `hooks::init`.
//! Almost everything here blocks: never call it on the GPUI UI thread, apart
//! from what says so itself (`location::Location::parse`).

/// A Tracy zone for the rest of the enclosing block; nothing without `--features profile`.
macro_rules! prof_scope {
    ($name:literal) => {
        #[cfg(feature = "profile")]
        profiling::scope!($name);
    };
}

#[cfg(target_os = "linux")]
pub mod clipboard_serve;
pub mod cloud_store;
pub mod cloud_vfs;
pub mod disk_cleanup;
pub mod dupes;
pub mod fs;
pub mod gvfs;
pub mod history;
pub mod hooks;
#[cfg(target_os = "linux")]
pub mod linux_ext;
pub mod linux_vault;
pub mod location;
#[cfg(target_os = "macos")]
pub mod macos;
#[cfg(any(target_os = "macos", test))]
pub mod macos_vault;
pub mod netcache;
pub mod new_file;
pub mod ops;
pub mod plugin_vfs;
pub mod portable;
pub mod recent_files;
pub mod sshconfig;
pub mod sshfs;
pub mod trash;

pub(crate) use folderfox_core::{debug_log, i18n, util};
pub(crate) use folderfox_index::folder_sizes;
#[cfg(windows)]
pub(crate) use folderfox_win::winutil;
