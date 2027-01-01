//! `folderfox_core::util` plus the search for programs, which the app knows.

use std::path::PathBuf;

pub use folderfox_core::util::*;

/// Searches for an executable file named `name` the way the program does
/// (`hooks::Hooks::find_executable`).
pub fn find_executable(name: &str) -> Option<PathBuf> {
    (crate::hooks::hooks().find_executable)(name)
}
