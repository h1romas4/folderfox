//! `folderfox-services`: what the program does besides files and windows,
//! without any UI: plugins, downloads, updates, optional programs, catalogs,
//! the settings file, the problem report, the single instance and the ties to
//! the system (default file manager, portal, terminals and editors, Everything).
//!
//! What only the program knows is handed in once at startup: `hooks::init`.
//! Almost everything here blocks: never call it on the GPUI UI thread, apart
//! from what only reads a state (`updater::offer`, `downloads::running`...).

pub mod catalog_http;
pub mod defaultfm;
pub mod deps;
pub mod devtools;
pub mod disk_tree;
pub mod download_list;
pub mod downloads;
pub mod everything;
pub mod hooks;
pub mod icon_store;
pub mod index;
pub mod instance;
pub mod lang_store;
pub mod likes_store;
pub mod mft_build;
pub mod player;
pub mod plugin_updates;
pub mod plugins;
#[cfg(target_os = "linux")]
pub mod portal;
pub mod programs;
pub mod report;
pub mod rotate;
pub mod settings_file;
pub mod ui_stall;
pub mod updater;
pub mod util;
pub mod wsl;

#[cfg(test)]
pub(crate) use folderfox_core::bench;
pub(crate) use folderfox_convert::convert;
pub(crate) use folderfox_core::{debug_log, hash, i18n, perf};
#[cfg(target_os = "macos")]
pub(crate) use folderfox_engine::macos;
pub(crate) use folderfox_engine::{cloud_store, cloud_vfs, fs, location, ops, plugin_vfs};
pub(crate) use folderfox_index::index_changes;
pub(crate) use folderfox_media::viewers;
#[cfg(windows)]
pub(crate) use folderfox_win::winutil;

/// Tests of this crate run without the program and its windows.
#[cfg(test)]
fn init_hooks() {
    folderfox_engine::hooks::init(folderfox_engine::hooks::Hooks {
        suspend_watches: |_| Box::new(()),
        plugins: &plugins::Vfs,
    });
    folderfox_media::hooks::init(folderfox_media::hooks::Hooks {
        app_version: env!("CARGO_PKG_VERSION"),
        find_executable: util::find_executable,
    });
}
