//! One file: version stamps, checked copy, publication and metadata.

use super::*;

/// Captures file identity and version metadata to detect concurrent changes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(in crate::ops) struct FileStamp {
    pub(super) len: u64,
    pub(super) modified: Option<std::time::SystemTime>,
    #[cfg(unix)]
    dev: u64,
    #[cfg(unix)]
    ino: u64,
    #[cfg(unix)]
    ctime: (i64, i64),
    #[cfg(unix)]
    mtime_ns: (i64, i64),
    #[cfg(windows)]
    created: u64,
    #[cfg(windows)]
    written: u64,
}

impl FileStamp {
    pub(in crate::ops) fn of(m: &std::fs::Metadata) -> Self {
        #[cfg(unix)]
        use std::os::unix::fs::MetadataExt as _;
        #[cfg(windows)]
        use std::os::windows::fs::MetadataExt as _;
        Self {
            len: m.len(),
            modified: m.modified().ok(),
            #[cfg(unix)]
            dev: m.dev(),
            #[cfg(unix)]
            ino: m.ino(),
            #[cfg(unix)]
            ctime: (m.ctime(), m.ctime_nsec()),
            #[cfg(unix)]
            mtime_ns: (m.mtime(), m.mtime_nsec()),
            #[cfg(windows)]
            created: m.creation_time(),
            #[cfg(windows)]
            written: m.last_write_time(),
        }
    }

    #[cfg(unix)]
    pub(super) fn from_stat(st: &libc::stat) -> Self {
        let mtime_sec = st.st_mtime as i64;
        let mtime_nsec = st.st_mtime_nsec as i64;
        let nsec = mtime_nsec.clamp(0, 999_999_999) as u32;
        let modified = if mtime_sec >= 0 {
            std::time::UNIX_EPOCH.checked_add(std::time::Duration::new(mtime_sec as u64, nsec))
        } else {
            std::time::UNIX_EPOCH
                .checked_sub(std::time::Duration::from_secs(mtime_sec.unsigned_abs()))
                .and_then(|t| t.checked_add(std::time::Duration::from_nanos(u64::from(nsec))))
        };
        Self {
            len: st.st_size.max(0) as u64,
            modified,
            dev: st.st_dev as u64,
            ino: st.st_ino as u64,
            ctime: (st.st_ctime as i64, st.st_ctime_nsec as i64),
            mtime_ns: (mtime_sec, mtime_nsec),
        }
    }

    /// Checks whether `after_rename` is the same file as `self` after an atomic
    /// publish (`rename`), ignoring fields that the filesystem legitimately
    /// updates on rename: `ctime` on Unix and `creation_time` on Windows (NTFS
    /// file tunneling restores a recently deleted name's creation time).
    pub(super) fn same_published_file(&self, after_rename: &Self) -> bool {
        if self.len != after_rename.len || self.modified != after_rename.modified {
            return false;
        }
        #[cfg(unix)]
        if self.dev != after_rename.dev
            || self.ino != after_rename.ino
            || self.mtime_ns != after_rename.mtime_ns
        {
            return false;
        }
        #[cfg(windows)]
        if self.written != after_rename.written {
            return false;
        }
        true
    }
}

/// The file FolderFox itself wrote, read from the handle it wrote through, so
/// that it is still known apart after it has been published under its name.
#[derive(Clone, Copy)]
struct Written {
    #[cfg(unix)]
    file: (u64, u64),
    #[cfg(windows)]
    file: (u64, [u8; 16]),
    len: u64,
    modified: Option<std::time::SystemTime>,
}

impl Written {
    #[cfg(unix)]
    fn of(file: &std::fs::File) -> Option<Self> {
        use std::os::unix::fs::MetadataExt as _;
        let m = file.metadata().ok()?;
        Some(Self { file: (m.dev(), m.ino()), len: m.len(), modified: m.modified().ok() })
    }

    /// `None` where file ids cannot be trusted; such a copy keeps its hash.
    #[cfg(windows)]
    fn of(file: &std::fs::File) -> Option<Self> {
        let id = folderfox_win::identity::handle_identity(file)?;
        let m = file.metadata().ok()?;
        Some(Self { file: (id.volume, id.id), len: m.len(), modified: m.modified().ok() })
    }

    fn is(&self, copied: &crate::history::CopiedFile) -> bool {
        #[cfg(unix)]
        let file = copied.unix_identity.map(|(dev, ino, ..)| (dev, ino));
        #[cfg(windows)]
        let file = copied.win_identity.map(|id| (id.volume, id.id));
        file == Some(self.file) && copied.len == self.len && copied.modified == self.modified
    }
}

pub(super) struct CopyReceipt {
    written: Option<Written>,
    src_stamp: Option<FileStamp>,
    dst_stamp: Option<FileStamp>,
    pub(super) bytes_copied: u64,
    pub(super) sha256: Option<[u8; 32]>,
}

impl CopyReceipt {
    /// What Undo may remove for this copy, published as `to`. A hashed copy
    /// proves itself by content. One without a hash is listed only while `to`
    /// is still the file that was written: whatever took its place since (a
    /// sync client, another program) is not ours to trash.
    pub(super) fn undo_entry(&self, to: PathBuf) -> Option<crate::history::CopiedFile> {
        let copied = crate::history::CopiedFile::from_disk(to, self.sha256);
        let ours = copied.sha256.is_some() || self.written.is_some_and(|w| w.is(&copied));
        ours.then_some(copied)
    }
}

fn verify_one_side(
    job: &Job,
    path: &Path,
    expected_stamp: Option<&FileStamp>,
    expected_bytes: u64,
    expected_hash: Option<[u8; 32]>,
    buf: &mut [u8],
) -> bool {
    use sha2::Digest as _;
    use std::io::Read as _;
    if !job.proceed() {
        return false;
    }
    let Some(stamp) = expected_stamp else {
        return false;
    };
    let Ok(now_meta) = std::fs::symlink_metadata(path) else {
        return false;
    };
    if !now_meta.is_file() || now_meta.len() != expected_bytes || FileStamp::of(&now_meta) != *stamp {
        return false;
    }
    if let Some(expected_hash) = expected_hash {
        let Ok(mut f) = std::fs::File::open(path) else {
            return false;
        };
        let mut hasher = sha2::Sha256::new();
        let mut total = 0u64;
        loop {
            if !job.proceed() {
                return false;
            }
            match f.read(buf) {
                Ok(0) => break,
                Ok(n) => {
                    hasher.update(&buf[..n]);
                    total = total.saturating_add(n as u64);
                }
                Err(_) => return false,
            }
        }
        if total != expected_bytes || hasher.finalize().as_slice() != expected_hash.as_slice() {
            return false;
        }
    }
    // Re-check path identity after the hash pass so an atomic rename-over during
    // hashing is caught before unlink.
    let Ok(after_meta) = std::fs::symlink_metadata(path) else {
        return false;
    };
    after_meta.is_file() && after_meta.len() == expected_bytes && FileStamp::of(&after_meta) == *stamp
}

/// Verifies that BOTH `from` and the published copy `to` still match the exact
/// identity and contents copied, and that the job was not cancelled, before Move unlinks `from`.
pub(super) fn source_and_copy_still_match(job: &Job, from: &Path, to: &Path, receipt: &CopyReceipt, buf: &mut [u8]) -> bool {
    verify_one_side(job, from, receipt.src_stamp.as_ref(), receipt.bytes_copied, receipt.sha256, buf)
        && verify_one_side(job, to, receipt.dst_stamp.as_ref(), receipt.bytes_copied, receipt.sha256, buf)
        && job.proceed()
        && std::fs::symlink_metadata(from).ok().map(|m| FileStamp::of(&m)) == receipt.src_stamp
        && std::fs::symlink_metadata(to).ok().map(|m| FileStamp::of(&m)) == receipt.dst_stamp
}

/// Copies `from` to `to` without ever replacing an existing `to` (fails with `AlreadyExists`).
#[cfg(test)]
pub(in crate::ops) fn copy_file(job: &Job, from: &Path, to: &Path, buf: &mut [u8]) -> std::io::Result<()> {
    copy_file_checked(job, from, to, buf, None).map(|_| ())
}

/// Whether Undo would take `to` after `swap` ran on the published copy.
#[cfg(test)]
pub(in crate::ops) fn copy_then_list_for_undo_test(job: &Job, from: &Path, to: &Path, swap: impl FnOnce()) -> bool {
    let mut buf = [0u8; 32];
    let receipt = copy_file_checked(job, from, to, &mut buf, None).expect("copy succeeded");
    swap();
    receipt.undo_entry(to.to_path_buf()).is_some_and(|c| c.unchanged_on_disk())
}

#[cfg(test)]
pub(in crate::ops) fn copy_then_check_source_for_move_test(
    job: &Job,
    from: &Path,
    to: &Path,
    mutate_before_unlink: impl FnOnce(),
) -> bool {
    let mut buf = [0u8; 32];
    let receipt = copy_file_checked(job, from, to, &mut buf, None).expect("copy succeeded");
    mutate_before_unlink();
    source_and_copy_still_match(job, from, to, &receipt, &mut buf)
}

pub(super) fn copy_file_checked(
    job: &Job,
    from: &Path,
    to: &Path,
    buf: &mut [u8],
    replace_expected: Option<&FileStamp>,
) -> std::io::Result<CopyReceipt> {
    let seq = PART_SEQ.fetch_add(1, Ordering::Relaxed);
    let pid = std::process::id();
    let part = to.with_file_name(format!(".folderfox-{pid}-{seq}.part"));
    copy_file_via_checked(job, from, to, buf, part, replace_expected)
}

#[cfg(test)]
pub(super) fn copy_file_via(job: &Job, from: &Path, to: &Path, buf: &mut [u8], part: PathBuf) -> std::io::Result<()> {
    copy_file_via_checked(job, from, to, buf, part, None).map(|_| ())
}

#[cfg(target_os = "linux")]
const FICLONE: libc::c_ulong = 0x4004_9409;

#[cfg(target_os = "linux")]
pub(super) const COPY_FILE_RANGE_CHUNK: u64 = 8 << 20;

#[cfg(target_os = "linux")]
pub(super) fn try_ficlone(input: &std::fs::File, output: &std::fs::File) -> std::io::Result<()> {
    use std::os::fd::AsRawFd as _;
    // SAFETY: both descriptors stay valid for the whole ioctl call.
    let rc = unsafe { libc::ioctl(output.as_raw_fd(), FICLONE as libc::Ioctl, input.as_raw_fd()) };
    if rc == 0 { Ok(()) } else { Err(std::io::Error::last_os_error()) }
}

/// Copies in chunks using Linux `copy_file_range` directly (falling back to
/// buffered `read`/`write_all` on EXDEV/ENOSYS/EINVAL/EOPNOTSUPP/EPERM/FIFO),
/// checking `proceed` before each chunk.
#[cfg(target_os = "linux")]
pub(super) fn copy_file_chunks(
    input: &std::fs::File,
    output: &std::fs::File,
    chunk: u64,
    proceed: &dyn Fn() -> bool,
    on_bytes: &mut dyn FnMut(u64),
) -> std::io::Result<()> {
    use std::io::{Read as _, Write as _};
    use std::os::fd::AsRawFd as _;
    let mut use_cfr = true;
    let mut copied_any = false;
    let mut buf: Vec<u8> = Vec::new();
    let copy_buffered = |buf: &mut Vec<u8>, max_chunk: u64| -> std::io::Result<u64> {
        let want = usize::try_from(max_chunk).unwrap_or(256 * 1024).min(256 * 1024);
        // Probe with a small stack buffer first so 0-byte files never allocate 256 KiB.
        if buf.is_empty() {
            let mut probe = [0u8; 4096];
            let first_want = usize::try_from(max_chunk).unwrap_or(probe.len()).min(probe.len());
            let first = loop {
                match (&*input).read(&mut probe[..first_want]) {
                    Ok(k) => break k,
                    Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                    Err(e) => return Err(e),
                }
            };
            if first == 0 {
                return Ok(0);
            }
            (&*output).write_all(&probe[..first])?;
            if (first as u64) >= max_chunk {
                return Ok(first as u64);
            }
            let mut total = first as u64;
            let mut left = max_chunk - total;
            buf.resize(want, 0);
            while left > 0 {
                let n = usize::try_from(left).unwrap_or(want).min(want);
                match (&*input).read(&mut buf[..n]) {
                    Ok(0) => break,
                    Ok(k) => {
                        (&*output).write_all(&buf[..k])?;
                        total += k as u64;
                        left -= k as u64;
                    }
                    Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                    Err(e) => return Err(e),
                }
            }
            return Ok(total);
        }
        if buf.len() < want {
            buf.resize(want, 0);
        }
        let mut total = 0u64;
        let mut left = max_chunk;
        while left > 0 {
            let n = usize::try_from(left).unwrap_or(want).min(want);
            match (&*input).read(&mut buf[..n]) {
                Ok(0) => break,
                Ok(k) => {
                    (&*output).write_all(&buf[..k])?;
                    total += k as u64;
                    left -= k as u64;
                }
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                Err(e) => return Err(e),
            }
        }
        Ok(total)
    };
    loop {
        if !proceed() {
            return Err(std::io::Error::other(tr("отменено")));
        }
        let n = if use_cfr {
            let len = usize::try_from(chunk).unwrap_or(usize::MAX);
            let r = unsafe {
                libc::copy_file_range(
                    input.as_raw_fd(),
                    std::ptr::null_mut(),
                    output.as_raw_fd(),
                    std::ptr::null_mut(),
                    len,
                    0,
                )
            };
            if r > 0 {
                r as u64
            } else if r == 0 && copied_any {
                0
            } else if r == 0 {
                // Some pseudo-filesystems return 0 on the first copy_file_range call.
                use_cfr = false;
                copy_buffered(&mut buf, chunk)?
            } else {
                let err = std::io::Error::last_os_error();
                if matches!(
                    err.raw_os_error(),
                    Some(
                        libc::EXDEV
                            | libc::ENOSYS
                            | libc::EINVAL
                            | libc::EOPNOTSUPP
                            | libc::EPERM
                            | libc::EISDIR
                            | libc::ESPIPE
                    )
                ) {
                    use_cfr = false;
                    copy_buffered(&mut buf, chunk)?
                } else if err.kind() == std::io::ErrorKind::Interrupted {
                    continue;
                } else {
                    return Err(err);
                }
            }
        } else {
            copy_buffered(&mut buf, chunk)?
        };
        if n == 0 {
            return Ok(());
        }
        copied_any = true;
        on_bytes(n);
    }
}

/// Verify the file actually displaced, not just the preceding path lookup.
/// After an exchange the old name of the partial copy can hold user data.
pub(super) fn publish_replacement(
    part: &Path,
    to: &Path,
    expected: &FileStamp,
    #[cfg_attr(not(any(target_os = "linux", target_os = "macos")), allow(unused_variables))] keep_part: &mut bool,
) -> std::io::Result<()> {
    use folderfox_core::fsmove::rename_no_replace;
    use std::io::{Error, ErrorKind};
    let matches = |path: &Path| std::fs::symlink_metadata(path)
        .is_ok_and(|m| m.is_file() && expected.same_published_file(&FileStamp::of(&m)));
    let changed = || Error::new(ErrorKind::AlreadyExists, tr("целевой файл изменился во время копирования"));
    let preserved = |path: &Path, e: Error| {
        Error::other(trf("{}; не удалось восстановить {}: {}", &[&to.display(), &path.display(), &e]))
    };
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    {
        use std::os::unix::ffi::OsStrExt as _;
        let a = std::ffi::CString::new(part.as_os_str().as_bytes())?;
        let b = std::ffi::CString::new(to.as_os_str().as_bytes())?;
        let swap = || exchange_at(libc::AT_FDCWD, &a, &b);
        // Capture our staged copy's identity BEFORE the first exchange so a
        // concurrent replacement of `to` can never pass as our own file on rollback.
        let our_part = FileStamp::of(&std::fs::symlink_metadata(part)?);
        match swap() {
            Ok(()) => {
                *keep_part = true;
                if matches(part) {
                    if let Err(e) = std::fs::remove_file(part) {
                        crate::history::invalidate_replaced(&[to.to_path_buf()]);
                        return Err(step_error(e, tr("Удаление"), part));
                    }
                    return Ok(());
                }
                if let Err(e) = swap() {
                    crate::history::invalidate_replaced(&[to.to_path_buf()]);
                    return Err(preserved(part, e));
                }
                let restored_matches = std::fs::symlink_metadata(part)
                    .ok()
                    .map(|m| FileStamp::of(&m))
                    .is_some_and(|s| our_part.same_published_file(&s));
                if !restored_matches {
                    *keep_part = true;
                    crate::history::invalidate_replaced(&[to.to_path_buf()]);
                    return Err(preserved(part, changed()));
                }
                *keep_part = false;
                return Err(changed());
            }
            Err(e) if matches!(e.raw_os_error(), Some(libc::ENOSYS | libc::EINVAL | libc::ENOTSUP)) => {}
            Err(e) => return Err(e),
        }
    }
    // Filesystems without exchange: never overwrite an arrival during rollback.
    let parent = to.parent().filter(|p| !p.as_os_str().is_empty()).unwrap_or(Path::new("."));
    let dir = tempfile::Builder::new().prefix(".folderfox-replace-").tempdir_in(parent)?;
    let backup = dir.path().join("previous");
    rename_no_replace(to, &backup)?;
    let result = if matches(&backup) { rename_no_replace(part, to) } else { Err(changed()) };
    if result.is_err() && let Err(e) = rename_no_replace(&backup, to) {
        let _ = dir.keep();
        crate::history::invalidate_replaced(&[to.to_path_buf()]);
        return Err(preserved(&backup, e));
    }
    result
}

#[cfg(unix)]
pub(super) fn is_tolerable_metadata_err(e: &std::io::Error) -> bool {
    matches!(
        e.raw_os_error(),
        Some(code)
            if code == libc::ENOTSUP
                || code == libc::EOPNOTSUPP
                || code == libc::EINVAL
                || code == libc::ENOSYS
    )
}

/// Preserves extended attributes and ACLs on macOS via
/// `fcopyfile(..., COPYFILE_XATTR | COPYFILE_ACL)` without copying BSD flags
/// like `uchg` (which would lock the staged `.part` file). Best-effort on Copy;
/// on Move, errors other than unsupported filesystem (`ENOTSUP`/`EOPNOTSUPP`/
/// `EINVAL`/`ENOSYS`) fail closed so the source file is preserved.
#[cfg(target_os = "macos")]
pub(super) fn preserve_file_metadata_fd(
    src: &std::fs::File,
    dst: &std::fs::File,
    strict_move: bool,
) -> std::io::Result<()> {
    use std::os::fd::AsRawFd as _;
    // SAFETY: both descriptors are open for the duration of the call and `state` is NULL.
    let rc = unsafe {
        libc::fcopyfile(
            src.as_raw_fd(),
            dst.as_raw_fd(),
            std::ptr::null_mut(),
            libc::COPYFILE_XATTR | libc::COPYFILE_ACL,
        )
    };
    if rc == 0 {
        return Ok(());
    }
    let err = std::io::Error::last_os_error();
    if !strict_move || is_tolerable_metadata_err(&err) {
        return Ok(());
    }
    Err(err)
}

/// Copies `user.*` extended attributes between open file descriptors on Linux
/// using `flistxattr` / `fgetxattr` / `fsetxattr` (no external crate required).
#[cfg(target_os = "linux")]
fn copy_user_xattrs_linux(src: &std::fs::File, dst: &std::fs::File) -> std::io::Result<()> {
    use std::os::fd::AsRawFd as _;
    const MAX_LIST_BYTES: usize = 64 * 1024;
    const MAX_VAL_BYTES: usize = 64 * 1024;
    let (src_fd, dst_fd) = (src.as_raw_fd(), dst.as_raw_fd());

    let mut list_buf: Vec<u8>;
    let list_len = {
        let mut attempt = 0;
        loop {
            // SAFETY: querying length with NULL buffer and 0 size is defined by flistxattr(2).
            let need = unsafe { libc::flistxattr(src_fd, std::ptr::null_mut(), 0) };
            if need < 0 {
                let err = std::io::Error::last_os_error();
                return if is_tolerable_metadata_err(&err) { Ok(()) } else { Err(err) };
            }
            if need == 0 {
                return Ok(());
            }
            let cap = (need as usize).min(MAX_LIST_BYTES);
            list_buf = vec![0u8; cap];
            // SAFETY: `list_buf` is valid for `cap` writable bytes.
            let got = unsafe { libc::flistxattr(src_fd, list_buf.as_mut_ptr().cast(), cap) };
            if got >= 0 {
                break got as usize;
            }
            let err = std::io::Error::last_os_error();
            if err.raw_os_error() == Some(libc::ERANGE) && attempt < 2 && cap < MAX_LIST_BYTES {
                attempt += 1;
                continue;
            }
            return if is_tolerable_metadata_err(&err) || err.raw_os_error() == Some(libc::ERANGE) {
                Ok(())
            } else {
                Err(err)
            };
        }
    };

    let mut val_buf = Vec::new();
    for raw_name in list_buf[..list_len].split(|&b| b == 0) {
        if !raw_name.starts_with(b"user.") {
            continue;
        }
        let Ok(cname) = std::ffi::CString::new(raw_name) else { continue };
        // SAFETY: `cname` is NUL-terminated; querying value size with NULL buffer.
        let need = unsafe { libc::fgetxattr(src_fd, cname.as_ptr(), std::ptr::null_mut(), 0) };
        if need < 0 {
            let err = std::io::Error::last_os_error();
            if matches!(err.raw_os_error(), Some(libc::ENODATA | libc::ENOENT))
                || is_tolerable_metadata_err(&err)
            {
                continue;
            }
            return Err(err);
        }
        let need = need as usize;
        if need > MAX_VAL_BYTES {
            continue;
        }
        val_buf.resize(need, 0);
        let got = if need == 0 {
            0
        } else {
            // SAFETY: `cname` is NUL-terminated and `val_buf` holds `need` writable bytes.
            let r = unsafe {
                libc::fgetxattr(src_fd, cname.as_ptr(), val_buf.as_mut_ptr().cast(), need)
            };
            if r < 0 {
                let err = std::io::Error::last_os_error();
                if matches!(err.raw_os_error(), Some(libc::ENODATA | libc::ENOENT | libc::ERANGE))
                    || is_tolerable_metadata_err(&err)
                {
                    continue;
                }
                return Err(err);
            }
            r as usize
        };
        // SAFETY: `cname` is NUL-terminated and `val_buf[..got]` is valid for reads.
        let rc = unsafe {
            libc::fsetxattr(dst_fd, cname.as_ptr(), val_buf.as_ptr().cast(), got, 0)
        };
        if rc != 0 {
            let err = std::io::Error::last_os_error();
            if is_tolerable_metadata_err(&err) {
                return Ok(());
            }
            return Err(err);
        }
    }
    Ok(())
}

#[cfg(target_os = "linux")]
pub(super) fn preserve_file_metadata_fd(
    src: &std::fs::File,
    dst: &std::fs::File,
    strict_move: bool,
) -> std::io::Result<()> {
    match copy_user_xattrs_linux(src, dst) {
        Ok(()) => Ok(()),
        Err(_) if !strict_move => Ok(()),
        Err(e) => Err(e),
    }
}

#[cfg(all(unix, not(any(target_os = "macos", target_os = "linux"))))]
pub(super) fn preserve_file_metadata_fd(
    _src: &std::fs::File,
    _dst: &std::fs::File,
    _strict_move: bool,
) -> std::io::Result<()> {
    Ok(())
}

pub(super) fn copy_file_via_checked(
    job: &Job,
    from: &Path,
    to: &Path,
    buf: &mut [u8],
    part: PathBuf,
    replace_expected: Option<&FileStamp>,
) -> std::io::Result<CopyReceipt> {
    use sha2::Digest as _;
    use std::io::{Read as _, Write as _};
    let read = |e| step_error(e, tr("чтение"), from);
    let mut input = std::fs::File::open(from).map_err(read)?;
    let meta = input.metadata().ok();
    let src_stamp = meta.as_ref().map(FileStamp::of);
    let modified = meta.as_ref().and_then(|m| m.modified().ok());
    let write = |e| step_error(e, tr("запись копии"), to);
    // A name collision gives us no ownership of the existing file. Enter
    // the cleanup path only after successfully creating our own copy.
    // Copy (never Move) lets Windows and macOS make the file themselves.
    let native = match job.op {
        FileOp::Copy => super::native::try_copy(job, from, &input, &part).map_err(write)?,
        _ => None,
    };
    // `Some(need_hash)` when the OS already wrote the bytes.
    let (mut output, native) = match native {
        Some(n) => (n.output, Some((n.len, n.need_hash))),
        None => (std::fs::OpenOptions::new().write(true).create_new(true).open(&part).map_err(write)?, None),
    };
    // A read-only target made writable to be replaced: its attribute comes
    // back when the replace fails and the same file is still there.
    #[cfg(windows)]
    let mut unlocked: Option<std::fs::Metadata> = None;
    let mut bytes_copied = 0u64;
    let mut hasher = Some(sha2::Sha256::new());
    // On Linux Copy SHA-256 is only an optional undo-history aid; a fast clone
    // or `copy_file_range` must not read every byte back just to hash it. Move
    // keeps the full hash + sync + verification path below unchanged.
    #[cfg(target_os = "linux")]
    if job.op == FileOp::Copy {
        hasher = None;
    }
    // A native copy keeps a hash only where undo cannot tell the file apart.
    if let Some((len, need_hash)) = native {
        bytes_copied = len;
        if !need_hash {
            hasher = None;
        }
    }
    let mut keep_part = false;
    let mut part_stamp: Option<FileStamp> = None;
    let mut written: Option<Written> = None;
    let result = (|| -> std::io::Result<()> {
        #[cfg(target_os = "linux")]
        let mut copied_fast = false;
        #[cfg(target_os = "linux")]
        if job.op == FileOp::Copy {
            if !job.proceed() {
                return Err(std::io::Error::other(tr("отменено")));
            }
            if try_ficlone(&input, &output).is_ok() {
                let len = output
                    .metadata()
                    .map_or_else(|_| meta.as_ref().map_or(0, |m| m.len()), |m| m.len());
                bytes_copied = len;
                job.done_bytes.fetch_add(len, Ordering::Relaxed);
                copied_fast = true;
            } else {
                copy_file_chunks(
                    &input,
                    &output,
                    COPY_FILE_RANGE_CHUNK,
                    &|| job.proceed(),
                    &mut |n| {
                        bytes_copied = bytes_copied.saturating_add(n);
                        job.done_bytes.fetch_add(n, Ordering::Relaxed);
                    },
                )
                .map_err(write)?;
                copied_fast = true;
            }
        }
        #[cfg(not(target_os = "linux"))]
        let copied_fast = native.is_some();
        // The source is hashed, not the copy: undo must refuse a copy that
        // differs from it.
        if native.is_some() && let Some(h) = hasher.as_mut() {
            loop {
                if !job.proceed() {
                    return Err(std::io::Error::other(tr("отменено")));
                }
                let n = input.read(buf).map_err(read)?;
                if n == 0 {
                    break;
                }
                h.update(&buf[..n]);
            }
        }
        if !copied_fast {
            loop {
                if !job.proceed() {
                    return Err(std::io::Error::other(tr("отменено")));
                }
                let n = input.read(buf).map_err(read)?;
                if n == 0 {
                    break;
                }
                if let Some(h) = hasher.as_mut() {
                    h.update(&buf[..n]);
                }
                output.write_all(&buf[..n]).map_err(write)?;
                bytes_copied = bytes_copied.saturating_add(n as u64);
                job.done_bytes.fetch_add(n as u64, Ordering::Relaxed);
            }
        }
        #[cfg(unix)]
        preserve_file_metadata_fd(&input, &output, job.op == FileOp::Move)
            .map_err(|e| step_error(e, tr("копирование метаданных"), to))?;
        // Cross-device Move unlinks the source right after copy returns: flush to
        // durable storage before deleting the original.
        if job.op == FileOp::Move {
            output.sync_all().map_err(write)?;
        }
        #[cfg(windows)]
        if let Some(motw) = folderfox_archive::read_motw(from) {
            // Write MOTW before restoring mtime so LastWriteTime stays intact.
            folderfox_archive::write_motw(&part, &motw);
        }
        // Both go through the open handle: reopening the copy by path costs
        // extra on Windows, where each open is also scanned by the antivirus.
        if let Some(t) = modified {
            let _ = output.set_modified(t);
        }
        if let Some(m) = &meta {
            let _ = output.set_permissions(m.permissions());
        }
        written = Written::of(&output);
        drop(output);
        // Capture the exact identity of our `.part` file BEFORE publishing it so
        // post-publish verification proves `to` is still our file (not swapped).
        part_stamp = std::fs::symlink_metadata(&part).ok().map(|m| FileStamp::of(&m));
        if let Some(expected) = replace_expected {
            // Explicit Replace: verify target still matches the version the user agreed to replace.
            match std::fs::symlink_metadata(to) {
                Ok(tm) => {
                    if FileStamp::of(&tm) != *expected {
                        return Err(std::io::Error::new(
                            std::io::ErrorKind::AlreadyExists,
                            tr("целевой файл изменился во время копирования"),
                        ));
                    }
                    #[cfg(windows)]
                    {
                        let mut perms = tm.permissions();
                        if perms.readonly() {
                            #[allow(clippy::permissions_set_readonly_false)]
                            perms.set_readonly(false);
                            if std::fs::set_permissions(to, perms).is_ok() {
                                unlocked = Some(tm);
                            }
                        }
                    }
                    publish_replacement(&part, to, expected, &mut keep_part).map_err(|e| {
                        if keep_part {
                            e
                        } else {
                            step_error(e, tr("замена (прежний файл сохранён)"), to)
                        }
                    })?;
                    // Invalidate history immediately on replace (before sync_parent_dir can fail).
                    crate::history::invalidate_replaced(std::slice::from_ref(&to.to_path_buf()));
                    Ok(())
                }
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                    folderfox_core::fsmove::rename_no_replace(&part, to).map_err(|e| {
                        step_error(e, tr("сохранение под своим именем"), to)
                    })
                }
                Err(e) => Err(step_error(e, tr("замена (прежний файл сохранён)"), to)),
            }
        } else {
            // Default: atomic publish without replacing a target that appeared meanwhile.
            folderfox_core::fsmove::rename_no_replace(&part, to).map_err(|e| {
                step_error(e, tr("сохранение под своим именем"), to)
            })
        }
    })();
    if let Err(e) = result {
        #[cfg(windows)]
        if let Some(old) = unlocked {
            relock_if_same(to, &old);
        }
        if keep_part {
            return Err(e);
        }
        // The copy took the source's attributes: Windows refuses to delete a
        // read-only file.
        #[cfg(windows)]
        set_writable(&part);
        // A caller retries after AlreadyExists by copying the file again, so a
        // discarded partial attempt must not keep counting toward progress.
        if e.kind() == std::io::ErrorKind::AlreadyExists && bytes_copied > 0 {
            let _ = job.done_bytes.try_update(Ordering::Relaxed, Ordering::Relaxed, |done| {
                Some(done.saturating_sub(bytes_copied))
            });
        }
        // Said when the partial copy could not be removed either.
        if std::fs::remove_file(&part).is_err() && std::fs::symlink_metadata(&part).is_ok() {
            return Err(std::io::Error::new(e.kind(), format!("{e}; {} {}", tr("неполная копия осталась:"), part.display())));
        }
        return Err(e);
    }
    // Cross-device Move unlinks the source right after `copy_file` returns:
    // sync the destination directory entry before the caller removes the original.
    #[cfg(unix)]
    if job.op == FileOp::Move
        && let Some(parent) = to.parent()
    {
        super::mv::sync_parent_dir(parent).map_err(|e| step_error(e, tr("сохранение под своим именем"), parent))?;
    }
    let dst_stamp = std::fs::symlink_metadata(to).ok().map(|m| FileStamp::of(&m)).filter(|post| {
        part_stamp.as_ref().is_none_or(|pre| pre.same_published_file(post))
    });
    let sha256 = hasher.map(|h| {
        let mut out = [0u8; 32];
        out.copy_from_slice(&h.finalize());
        out
    });
    Ok(CopyReceipt { written, src_stamp, dst_stamp, bytes_copied, sha256 })
}

/// Clears the read-only attribute of `path`, if any.
#[cfg(windows)]
pub(super) fn set_writable(path: &Path) {
    if let Ok(m) = std::fs::symlink_metadata(path) {
        let mut perms = m.permissions();
        if perms.readonly() {
            #[allow(clippy::permissions_set_readonly_false)]
            perms.set_readonly(false);
            let _ = std::fs::set_permissions(path, perms);
        }
    }
}

/// Sets the read-only attribute back on `path` when it is still the file
/// `old` described (same creation time, write time and size): another file
/// put there meanwhile keeps its own attributes.
#[cfg(windows)]
pub(super) fn relock_if_same(path: &Path, old: &std::fs::Metadata) {
    use std::os::windows::fs::MetadataExt as _;
    let Ok(now) = std::fs::symlink_metadata(path) else { return };
    let same = now.creation_time() == old.creation_time()
        && now.last_write_time() == old.last_write_time()
        && now.file_size() == old.file_size();
    if same && !now.permissions().readonly() {
        let mut perms = now.permissions();
        perms.set_readonly(true);
        let _ = std::fs::set_permissions(path, perms);
    }
}

#[cfg(test)]
mod undo_entry_tests {
    use super::CopyReceipt;

    #[test]
    fn a_copy_that_cannot_be_told_apart_needs_a_hash() {
        let dir = tempfile::tempdir().unwrap();
        let to = dir.path().join("copy");
        std::fs::write(&to, b"x").unwrap();
        let mut receipt =
            CopyReceipt { written: None, src_stamp: None, dst_stamp: None, bytes_copied: 1, sha256: None };
        assert!(receipt.undo_entry(to.clone()).is_none(), "nothing proves this file is ours");
        receipt.sha256 = Some([0; 32]);
        assert!(receipt.undo_entry(to).is_some(), "the content hash proves it at undo");
    }
}
