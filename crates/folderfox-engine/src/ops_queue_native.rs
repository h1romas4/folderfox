//! The OS-native fast copy of an ordinary Copy job (`CopyFile2`, `clonefile`).
//! It only replaces how the `.part` file gets its bytes: conflict handling,
//! metadata and publication stay with the caller. Move never comes here.

use super::*;

/// A complete `.part` file made by the OS.
pub(super) struct NativeCopy {
    pub(super) output: std::fs::File,
    pub(super) len: u64,
    /// Undo cannot rely on the file's identity here: hash the source.
    pub(super) need_hash: bool,
}

/// Smaller files go through the read/write loop on Windows: there the OS copy
/// and the reopening around it cost more than the bytes it moves.
#[cfg(any(windows, test))]
pub(super) const WINDOWS_NATIVE_MIN: u64 = 1 << 20;

#[cfg(any(windows, test))]
pub(super) fn windows_size_eligible(len: u64) -> bool {
    len >= WINDOWS_NATIVE_MIN
}

/// Reparse points (links, cloud placeholders, deduplicated files) keep the
/// read/write loop, and so do EFS files: `CopyFile2` would encrypt the copy or
/// fail, while the loop writes a plain one.
#[cfg(any(windows, test))]
pub(super) fn windows_attributes_eligible(attributes: u32) -> bool {
    const REPARSE_POINT: u32 = 0x0400;
    const ENCRYPTED: u32 = 0x4000;
    attributes & (REPARSE_POINT | ENCRYPTED) == 0
}

/// `CopyFile2` gets verbatim (`\\?\`) paths, which are taken literally: names
/// the plain Win32 calls would normalize must not take that road.
#[cfg(any(windows, test))]
pub(super) fn windows_path_eligible(path: &str) -> bool {
    path.replace('/', "\\")
        .split('\\')
        .all(|part| part != "." && part != ".." && !part.ends_with('.') && !part.ends_with(' '))
}

/// A clone keeps the BSD flags, which the loop does not copy: an immutable
/// clone could not even be published. Only transparent compression is kept.
#[cfg(any(target_os = "macos", test))]
pub(super) fn mac_flags_eligible(flags: u32) -> bool {
    const UF_COMPRESSED: u32 = 0x20;
    flags & !UF_COMPRESSED == 0
}

/// Makes `part` as a native copy of `from`. `Ok(None)`: not supported here,
/// nothing was left behind and the read/write loop must do the work.
#[cfg(windows)]
pub(super) fn try_copy(job: &Job, from: &Path, input: &std::fs::File, part: &Path) -> std::io::Result<Option<NativeCopy>> {
    use std::os::windows::fs::MetadataExt as _;
    const DISK_FULL: [i32; 2] = [39, 112];
    let len = input.metadata()?.len();
    if !windows_size_eligible(len) {
        return Ok(None);
    }
    let eligible = std::fs::symlink_metadata(from).is_ok_and(|m| windows_attributes_eligible(m.file_attributes()))
        && from.to_str().is_some_and(windows_path_eligible)
        && part.to_str().is_some_and(windows_path_eligible);
    if !eligible {
        return Ok(None);
    }
    let reported = AtomicU64::new(0);
    // Blocks while the job is paused; `false` cancels the copy.
    let progress = |total: u64| {
        let total = total.min(len);
        let before = reported.fetch_max(total, Ordering::Relaxed);
        job.done_bytes.fetch_add(total.saturating_sub(before), Ordering::Relaxed);
        job.proceed()
    };
    let forget = || {
        let counted = reported.load(Ordering::Relaxed);
        let _ = job.done_bytes.try_update(Ordering::Relaxed, Ordering::Relaxed, |done| Some(done.saturating_sub(counted)));
    };
    let discard = || {
        super::file::set_writable(part);
        let _ = std::fs::remove_file(part);
        forget();
    };
    // Buffered, as the loop writes: unbuffered runs at the speed of the disk.
    // Pause and cancel are the callback's, so `.part` exists while paused.
    if let Err(e) = folderfox_win::fastcopy::copy_new(from, part, false, &progress) {
        // Someone else's file under our temporary name: not ours to remove.
        if e.kind() == std::io::ErrorKind::AlreadyExists {
            return Err(e);
        }
        discard();
        if !job.proceed() {
            return Err(std::io::Error::other(tr("отменено")));
        }
        if e.raw_os_error().is_some_and(|code| DISK_FULL.contains(&code)) {
            return Err(e);
        }
        return Ok(None);
    }
    // Keep what a copy made by the loop has: no read-only/hidden/system bits
    // here (the caller applies the source's permissions).
    super::file::set_writable(part);
    folderfox_win::identity::clear_hidden_attributes(part);
    let opened = std::fs::OpenOptions::new().write(true).open(part).and_then(|f| Ok((f.metadata()?.len(), f)));
    let Ok((copied, output)) = opened else {
        discard();
        return Ok(None);
    };
    job.done_bytes.fetch_add(copied.saturating_sub(reported.load(Ordering::Relaxed)), Ordering::Relaxed);
    let need_hash = folderfox_win::identity::stable_identity(part).is_none();
    Ok(Some(NativeCopy { output, len: copied, need_hash }))
}

#[cfg(target_os = "macos")]
pub(super) fn try_copy(job: &Job, from: &Path, input: &std::fs::File, part: &Path) -> std::io::Result<Option<NativeCopy>> {
    use std::os::macos::fs::MetadataExt as _;
    if !input.metadata().is_ok_and(|m| m.is_file() && mac_flags_eligible(m.st_flags())) {
        return Ok(None);
    }
    match clone_file(from, part) {
        Ok(()) => {}
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => return Err(e),
        // Another volume, not APFS, and so on; `clonefile` leaves nothing.
        Err(_) => return Ok(None),
    }
    // Read-only is enough for the times and the mode, also on a 0400 clone.
    let opened = std::fs::File::open(part).and_then(|f| Ok((f.metadata()?.len(), f)));
    let Ok((len, output)) = opened else {
        let _ = std::fs::remove_file(part);
        return Ok(None);
    };
    // A clone is instant: pause once `.part` exists, as the loop does.
    if !job.proceed() {
        let _ = std::fs::remove_file(part);
        return Err(std::io::Error::other(tr("отменено")));
    }
    job.done_bytes.fetch_add(len, Ordering::Relaxed);
    Ok(Some(NativeCopy { output, len, need_hash: false }))
}

/// `clonefile(2)`: fails when `to` exists and follows a link at `from`, as
/// opening it for reading does.
#[cfg(target_os = "macos")]
fn clone_file(from: &Path, to: &Path) -> std::io::Result<()> {
    use std::os::unix::ffi::OsStrExt as _;
    // Not in `libc`: the clone belongs to the caller even when run as root.
    const CLONE_NOOWNERCOPY: u32 = 0x0002;
    let from = std::ffi::CString::new(from.as_os_str().as_bytes())?;
    let to = std::ffi::CString::new(to.as_os_str().as_bytes())?;
    // SAFETY: both strings are NUL-terminated and live through the call.
    let rc = unsafe { libc::clonefile(from.as_ptr(), to.as_ptr(), CLONE_NOOWNERCOPY) };
    if rc == 0 { Ok(()) } else { Err(std::io::Error::last_os_error()) }
}

#[cfg(not(any(windows, target_os = "macos")))]
pub(super) fn try_copy(_job: &Job, _from: &Path, _input: &std::fs::File, _part: &Path) -> std::io::Result<Option<NativeCopy>> {
    Ok(None)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn links_and_encrypted_files_stay_on_the_loop() {
        assert!(windows_attributes_eligible(0x20));
        assert!(windows_attributes_eligible(0x01 | 0x02 | 0x800));
        assert!(!windows_attributes_eligible(0x20 | 0x0400));
        assert!(!windows_attributes_eligible(0x20 | 0x4000));
    }

    #[test]
    fn names_that_verbatim_paths_take_literally_stay_on_the_loop() {
        assert!(windows_path_eligible(r"C:\dir\file.txt"));
        assert!(windows_path_eligible(r"\\server\share\.hidden"));
        for path in [r"C:\dir\file.", r"C:\dir \file", r"C:\a\..\b", "C:/a/./b"] {
            assert!(!windows_path_eligible(path), "{path}");
        }
    }

    #[test]
    fn small_files_stay_on_the_loop() {
        assert!(!windows_size_eligible(0));
        assert!(!windows_size_eligible(WINDOWS_NATIVE_MIN - 1));
        assert!(windows_size_eligible(WINDOWS_NATIVE_MIN));
    }

    #[test]
    fn flagged_mac_files_stay_on_the_loop() {
        assert!(mac_flags_eligible(0));
        assert!(mac_flags_eligible(0x20));
        // UF_IMMUTABLE, UF_APPEND, UF_HIDDEN, SF_IMMUTABLE
        for flags in [0x02, 0x04, 0x8000, 0x0002_0000] {
            assert!(!mac_flags_eligible(flags), "{flags:#x}");
        }
    }
}
