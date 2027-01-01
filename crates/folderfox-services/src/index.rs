//! The program's side of the file index (`folderfox_index::index`): what
//! the library cannot know itself.

use std::path::{Path, PathBuf};

pub use folderfox_index::index::*;

/// Hands the library what it needs from the program. Must run before any
/// index work, in the `--mft-build` process too.
pub fn init() {
    set_external_build(crate::mft_build::running);
    #[cfg(windows)]
    set_fixed_drives(fixed_drives);
}

#[cfg(windows)]
fn fixed_drives() -> Vec<PathBuf> {
    crate::fs::all_drives().into_iter().filter(|d| d.kind == crate::fs::DriveKind::Fixed).map(|d| d.path).collect()
}

/// Drives that can be left out of the index one by one: root and caption.
pub fn drives() -> Vec<(PathBuf, String)> {
    crate::fs::all_drives()
        .into_iter()
        .filter(|d| d.kind == crate::fs::DriveKind::Fixed && d.mounted && (cfg!(windows) || d.path != Path::new("/")))
        .map(|d| {
            let root = d.path.display().to_string();
            let label = if d.label.is_empty() || d.label == root { root } else { format!("{} ({root})", d.label) };
            (d.path, label)
        })
        .collect()
}
