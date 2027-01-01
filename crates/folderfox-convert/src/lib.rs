//! `folderfox-convert`: "Convert to" without any UI: documents, spreadsheets
//! and pictures (`convert_craft`), audio and video through an installed ffmpeg
//! (`convert`), and the `folderfox convert` command line.
//!
//! ffmpeg is found through `folderfox_media::hooks`, which the program sets.
//! Everything here blocks: never call it on the GPUI UI thread.

pub mod convert;
pub mod convert_craft;

pub(crate) use folderfox_core::i18n;
pub(crate) use folderfox_media::{photo_codecs, util, viewers};

/// Tests of this crate run without the program: ffmpeg comes from `PATH`.
#[cfg(test)]
fn init_hooks() {
    folderfox_media::hooks::init(folderfox_media::hooks::Hooks {
        app_version: env!("CARGO_PKG_VERSION"),
        find_executable: folderfox_core::util::find_on_path,
    });
}

// Ignored benchmarks, see docs/DEVELOPING.md.
#[cfg(test)]
mod convert_craft_bench;
