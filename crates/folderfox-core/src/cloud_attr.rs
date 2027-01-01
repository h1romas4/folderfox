//! Online-only cloud files on Windows, told by their attributes, so that
//! reading them does not start a download.

#[cfg(windows)]
use std::path::Path;

pub const FILE_ATTRIBUTE_OFFLINE: u32 = 0x0000_1000;
pub const FILE_ATTRIBUTE_RECALL_ON_OPEN: u32 = 0x0004_0000;
pub const FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS: u32 = 0x0040_0000;

/// True when reading file contents would trigger an unwanted cloud download
/// (OneDrive / Proton Drive / iCloud / Dropbox online-only placeholder).
pub fn is_cloud_placeholder(win32_attrs: u32) -> bool {
    win32_attrs
        & (FILE_ATTRIBUTE_OFFLINE | FILE_ATTRIBUTE_RECALL_ON_OPEN | FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS)
        != 0
}

/// Checks via `symlink_metadata` (never triggers recall) whether `path` is an
/// online-only cloud placeholder.
#[cfg(windows)]
pub fn is_placeholder_path(path: &Path) -> bool {
    use std::os::windows::fs::MetadataExt as _;
    std::fs::symlink_metadata(path)
        .map(|m| is_cloud_placeholder(m.file_attributes()))
        .unwrap_or(false)
}
