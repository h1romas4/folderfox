//! `folderfox-panels`: small windows and lists that need nothing of the main
//! window: tags, the shelf, collections, place names, custom actions, the time
//! machine, organizing, the drive speed test and the copy progress.

pub mod collections_ui;
pub mod custom_actions_ui;
pub mod file_progress;
pub mod organizer;
pub mod place_names;
pub mod shelf;
pub mod speedtest;
pub mod tags;
pub mod time_machine_ui;

pub(crate) use folderfox_core::{i18n, util};
pub(crate) use folderfox_engine::{fs, history, ops};
#[cfg(target_os = "linux")]
pub(crate) use folderfox_engine::linux_ext;
pub(crate) use folderfox_ui::ui;
