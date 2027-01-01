//! Fast index build from the NTFS MFT (Windows, needs admin rights).
//!
//! The program starts `folderfox --mft-build <index dir>` through UAC; that
//! process calls [`run`]: it reads the MFT of every fixed NTFS drive (seconds
//! instead of minutes; see `ntfs_scan`, with the journal listing of names as
//! the fallback), walks the other fixed drives normally, writes the index in
//! the format that is on, with the journal positions, and exits. Nothing stays running:
//! afterwards the unprivileged app keeps the index current through its change
//! layer (see `index_changes`).

use std::path::PathBuf;

/// Where a failed elevated build leaves its message.
pub fn error_file() -> Option<PathBuf> {
    crate::index::index_dir().map(|d| d.join("mft_error.txt"))
}

/// Entry point of `folderfox --mft-build <index dir>` (before GPUI starts).
pub fn run(dir: Option<PathBuf>) {
    let Some(dir) = dir else { return };
    // Elevated, writing into a folder the user owns: only a plain folder,
    // reached without links or junctions, is written to.
    if !plain_dir(&dir) {
        return;
    }
    crate::index::set_dir(dir);
    let result = build();
    if let Some(f) = error_file() {
        // Never through a link planted under this name.
        let _ = std::fs::remove_file(&f);
        if let Err(e) = result {
            use std::io::Write as _;
            if let Ok(mut out) = std::fs::OpenOptions::new().write(true).create_new(true).open(&f) {
                let _ = out.write_all(e.as_bytes());
            }
        }
    }
}

/// An absolute folder whose real path is the path itself (no symlink or
/// junction anywhere on the way) and that is not a link itself.
fn plain_dir(dir: &std::path::Path) -> bool {
    if !dir.is_absolute() {
        return false;
    }
    let Ok(meta) = std::fs::symlink_metadata(dir) else { return false };
    if !meta.is_dir() || meta.file_type().is_symlink() {
        return false;
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt as _;
        const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x400;
        if meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
            return false;
        }
    }
    let Ok(real) = std::fs::canonicalize(dir) else { return false };
    let real = real.to_string_lossy().trim_start_matches(r"\\?\").to_string();
    crate::util::path_eq(std::path::Path::new(&real), dir)
}

#[cfg(windows)]
fn build() -> Result<(), String> {
    use std::collections::HashMap;

    let skip = crate::index::skip_list();
    let mut out = crate::index::Built::new(crate::index::config().fast);
    let mut journals = HashMap::new();
    let ntfs = folderfox_win::mft::ntfs_drive_letters();
    let mut walk_roots = Vec::new();
    let mut read = 0usize;
    let mut last_err = None;
    for root in crate::index::default_roots() {
        let letter = root.to_string_lossy().chars().next().map(|c| c.to_ascii_uppercase());
        let Some(letter) = letter.filter(|l| ntfs.contains(l)) else {
            walk_roots.push(root);
            continue;
        };
        let root_text = root.to_string_lossy().into_owned();
        // The journal position is taken before the read: whatever changes
        // during it is replayed afterwards.
        let before = crate::index::journal_positions(std::slice::from_ref(&root));
        // The raw read goes past the file system's cache: what is still only
        // there, from before the journal position, has to reach the disk.
        let raw = folderfox_win::mft::flush_volume(letter)
            .and_then(|()| folderfox_win::mft::open_raw(letter))
            .map_err(|e| format!("{letter}: {e}"))
            .and_then(|mut volume| crate::ntfs_scan::scan(&mut volume));
        match raw {
            Ok(mft) => {
                crate::debug_log!("MFT of {letter}: {:?}", mft.stats());
                out.add_mft(&root_text, &mft, &skip);
                journals.extend(before);
                read += 1;
                continue;
            }
            // Refused by a filter driver, locked, damaged: names only.
            Err(e) => crate::debug_log!("raw MFT read of {letter}: {e}"),
        }
        match folderfox_win::mft::MftVolume::build(letter) {
            Ok(v) => {
                out.add_names(&root_text, &skip, |push| v.for_each_path(push));
                journals.insert(root_text, v.journal());
                read += 1;
            }
            Err(e) => {
                last_err = Some(e);
                walk_roots.push(root);
            }
        }
    }
    if read == 0 {
        return Err(last_err.unwrap_or_else(|| "No NTFS drives found".into()));
    }
    // Journal positions of walked drives are taken before the walk.
    journals.extend(crate::index::journal_positions(&walk_roots));
    out.walk(&walk_roots, &skip);
    out.write(journals)
}

#[cfg(not(windows))]
fn build() -> Result<(), String> {
    Err("NTFS MFT is only available on Windows".into())
}
