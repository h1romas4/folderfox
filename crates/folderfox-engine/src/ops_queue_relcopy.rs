//! Copy of one relative path below a root, safe against link swaps.

use super::*;

/// Validate the original spelling, before Path::components can normalize
/// repeated separators or dot components. Never decode Unix names as UTF-8.
pub(in crate::ops) fn relative_copy_parts(rel: &std::ffi::OsStr) -> Result<Vec<&std::ffi::OsStr>, String> {
    use std::ffi::OsStr;
    let invalid = || tr("Недопустимый относительный путь").to_string();
    #[cfg(unix)]
    let parts: Vec<_> = {
        use std::os::unix::ffi::OsStrExt as _;
        rel.as_bytes().split(|b| *b == b'/').map(OsStr::from_bytes).collect()
    };
    #[cfg(windows)]
    let parts: Vec<_> = rel.to_str().ok_or_else(invalid)?.split('/').map(OsStr::new).collect();
    for part in &parts {
        let bytes = part.as_encoded_bytes();
        if matches!(bytes, b"" | b"." | b"..") || bytes.contains(&0) || bytes.contains(&b'\\') {
            return Err(invalid());
        }
        #[cfg(windows)]
        if !part.to_str().is_some_and(folderfox_archive::is_safe_component) {
            return Err(invalid());
        }
    }
    Ok(parts)
}

/// Copies a single relative path from `src_root` into `dest_root` inside the
/// worker using descriptor-pinned directory handles (`openat`/`mkdirat`/
/// `fstatat`/atomic rename on Unix; non-delete-shared directory handles opened
/// with `FILE_FLAG_OPEN_REPARSE_POINT` on Windows) so neither roots nor
/// intermediate directories can be swapped for symlinks/junctions (no TOCTOU).
pub(in crate::ops) fn run_relative_copy(
    job: &Job,
    src_root: &Path,
    dest_root: &Path,
    rel_path: impl AsRef<std::ffi::OsStr>,
) -> Result<(), String> {
    run_relative_copy_impl(job, src_root, dest_root, rel_path, || {}, || {})
}

/// Swap two existing names without destroying the displaced file. Both
/// platforms keep the directory handle pinned throughout the operation.
#[cfg(any(target_os = "linux", target_os = "macos"))]
pub(super) fn exchange_at(dir: std::os::fd::RawFd, a: &std::ffi::CStr, b: &std::ffi::CStr) -> std::io::Result<()> {
    // SAFETY: the borrowed names are NUL-terminated and live for the call.
    #[cfg(target_os = "linux")]
    let rc = unsafe {
        libc::syscall(libc::SYS_renameat2, dir, a.as_ptr(), dir, b.as_ptr(), libc::RENAME_EXCHANGE)
    };
    #[cfg(target_os = "macos")]
    let rc = unsafe { libc::renameatx_np(dir, a.as_ptr(), dir, b.as_ptr(), libc::RENAME_SWAP) };
    if rc == 0 { Ok(()) } else { Err(std::io::Error::last_os_error()) }
}

#[cfg(unix)]
pub(super) fn run_relative_copy_impl(
    job: &Job,
    src_root: &Path,
    dest_root: &Path,
    rel_path: impl AsRef<std::ffi::OsStr>,
    before_open_part: impl FnOnce(),
    before_exchange: impl FnOnce(),
) -> Result<(), String> {
    use std::ffi::{CString, OsStr, OsString};
    use std::io::ErrorKind;
    use std::os::fd::{AsRawFd as _, FromRawFd as _, OwnedFd, RawFd};
    use std::os::unix::ffi::OsStrExt as _;
    use std::os::unix::fs::MetadataExt as _;

    fn cstr_from_segment(seg: &OsStr) -> Result<CString, String> {
        CString::new(seg.as_bytes()).map_err(|_| tr("Недопустимый относительный путь").into())
    }

    fn open_dir_nofollow(path: &Path) -> std::io::Result<OwnedFd> {
        // Trim trailing `/` (except filesystem root `/`) so Linux `O_NOFOLLOW`
        // cannot be bypassed on a symlinked root path with a trailing slash.
        let bytes = path.as_os_str().as_bytes();
        let trimmed = if bytes.len() > 1 {
            let end = bytes.iter().rposition(|&b| b != b'/').map_or(1, |i| i + 1);
            &bytes[..end]
        } else {
            bytes
        };
        let c = CString::new(trimmed).map_err(|_| std::io::Error::new(ErrorKind::InvalidInput, "NUL in path"))?;
        let fd = unsafe {
            libc::open(
                c.as_ptr(),
                libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC,
            )
        };
        if fd < 0 {
            Err(std::io::Error::last_os_error())
        } else {
            Ok(unsafe { OwnedFd::from_raw_fd(fd) })
        }
    }

    fn openat_dir_nofollow(parent: RawFd, seg: &CString) -> std::io::Result<OwnedFd> {
        let fd = unsafe {
            libc::openat(
                parent,
                seg.as_ptr(),
                libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC,
            )
        };
        if fd < 0 {
            Err(std::io::Error::last_os_error())
        } else {
            Ok(unsafe { OwnedFd::from_raw_fd(fd) })
        }
    }

    fn fstatat_nofollow(dir_fd: RawFd, name: &CString) -> std::io::Result<libc::stat> {
        let mut st: libc::stat = unsafe { std::mem::zeroed() };
        let rc = unsafe { libc::fstatat(dir_fd, name.as_ptr(), &mut st, libc::AT_SYMLINK_NOFOLLOW) };
        if rc != 0 { Err(std::io::Error::last_os_error()) } else { Ok(st) }
    }

    fn unique_name_in_dir_fd(dir_fd: RawFd, name: &OsStr) -> Result<OsString, String> {
        let path = Path::new(name);
        let stem = path.file_stem().unwrap_or(name);
        for n in 1usize.. {
            let mut candidate = stem.to_os_string();
            candidate.push(crate::i18n::copy_suffix(n));
            if let Some(ext) = path.extension() {
                candidate.push(".");
                candidate.push(ext);
            }
            let c = cstr_from_segment(&candidate)?;
            match fstatat_nofollow(dir_fd, &c) {
                Err(e) if e.kind() == ErrorKind::NotFound => return Ok(candidate),
                Ok(_) => continue,
                Err(e) => return Err(e.to_string()),
            }
        }
        unreachable!()
    }

    fn renameat_no_replace(dir_fd: RawFd, from: &CString, to: &CString) -> std::io::Result<()> {
        #[cfg(any(target_os = "linux", target_os = "macos"))]
        {
            // SAFETY: the caller holds the directory and both names are C strings.
            #[cfg(target_os = "macos")]
            let rc = unsafe { libc::renameatx_np(dir_fd, from.as_ptr(), dir_fd, to.as_ptr(), libc::RENAME_EXCL) };
            #[cfg(target_os = "linux")]
            let rc = unsafe {
                libc::syscall(
                    libc::SYS_renameat2,
                    dir_fd,
                    from.as_ptr(),
                    dir_fd,
                    to.as_ptr(),
                    libc::RENAME_NOREPLACE,
                )
            };
            if rc == 0 {
                return Ok(());
            }
            let err = std::io::Error::last_os_error();
            if err.kind() != ErrorKind::Unsupported
                && !matches!(err.raw_os_error(), Some(libc::ENOSYS | libc::EINVAL))
            {
                return Err(err);
            }
        }
        let rc = unsafe { libc::linkat(dir_fd, from.as_ptr(), dir_fd, to.as_ptr(), 0) };
        if rc != 0 {
            return Err(std::io::Error::last_os_error());
        }
        let _ = unsafe { libc::unlinkat(dir_fd, from.as_ptr(), 0) };
        Ok(())
    }

    let parts = relative_copy_parts(rel_path.as_ref())?;
    let src_root_fd = open_dir_nofollow(src_root)
        .map_err(|_| tr("Исходная папка недоступна или является ссылкой").to_string())?;
    let dest_root_fd = open_dir_nofollow(dest_root)
        .map_err(|_| tr("Целевая папка недоступна или является ссылкой").to_string())?;

    let (parents, file_name) = parts.split_at(parts.len() - 1);
    let file_name = file_name[0];
    let file_c = cstr_from_segment(file_name)?;

    // Walk source parents strictly via `openat(..., O_DIRECTORY | O_NOFOLLOW)`.
    let mut src_dir_fd = src_root_fd;
    let mut src_dir_path = src_root.to_path_buf();
    for part in parents {
        let seg_c = cstr_from_segment(part)?;
        src_dir_path.push(part);
        src_dir_fd = openat_dir_nofollow(src_dir_fd.as_raw_fd(), &seg_c)
            .map_err(|_| tr("Нельзя копировать через символическую ссылку").to_string())?;
    }
    let src_file_path = src_dir_path.join(file_name);

    // Pin source file via `openat(..., O_NOFOLLOW)` right away.
    let src_fd = unsafe {
        libc::openat(
            src_dir_fd.as_raw_fd(),
            file_c.as_ptr(),
            libc::O_RDONLY | libc::O_NOFOLLOW | libc::O_CLOEXEC,
        )
    };
    if src_fd < 0 {
        return Err(tr("Исходный файл недоступен или является ссылкой").into());
    }
    let src_file = unsafe { std::fs::File::from_raw_fd(src_fd) };
    let src_meta = src_file.metadata().map_err(|e| e.to_string())?;
    if !src_meta.is_file() {
        return Err(tr("Исходный файл недоступен или является ссылкой").into());
    }
    job.total_bytes.store(src_meta.len(), Ordering::Relaxed);
    job.total_files.store(1, Ordering::Relaxed);
    *job.current.lock().unwrap_or_else(|e| e.into_inner()) = file_name.to_string_lossy().into_owned();

    // Walk/create destination parents strictly via `openat`/`mkdirat` anchored at `dest_root_fd`.
    let mut dest_dir_fd = dest_root_fd;
    let mut dest_dir_path = dest_root.to_path_buf();
    let mut created_dirs: Vec<PathBuf> = Vec::new();
    for part in parents {
        let seg_c = cstr_from_segment(part)?;
        dest_dir_path.push(part);
        match openat_dir_nofollow(dest_dir_fd.as_raw_fd(), &seg_c) {
            Ok(next) => dest_dir_fd = next,
            Err(e) if e.kind() == ErrorKind::NotFound => {
                let rc = unsafe { libc::mkdirat(dest_dir_fd.as_raw_fd(), seg_c.as_ptr(), 0o777) };
                if rc == 0 {
                    created_dirs.push(dest_dir_path.clone());
                } else {
                    let me = std::io::Error::last_os_error();
                    if me.kind() != ErrorKind::AlreadyExists {
                        return Err(format!("{}: {me}", dest_dir_path.display()));
                    }
                }
                dest_dir_fd = openat_dir_nofollow(dest_dir_fd.as_raw_fd(), &seg_c)
                    .map_err(|_| tr("Нельзя копировать через символическую ссылку").to_string())?;
            }
            Err(e) => {
                if matches!(e.raw_os_error(), Some(libc::ELOOP | libc::ENOTDIR)) {
                    return Err(tr("Нельзя копировать через символическую ссылку").into());
                }
                return Err(format!("{}: {e}", dest_dir_path.display()));
            }
        }
    }

    let mut target_name = file_name.to_os_string();
    let mut target_path = dest_dir_path.join(&target_name);
    let mut replace_expected: Option<FileStamp> = None;
    let mut replaced = false;
    let new_ver = Some((src_meta.len(), src_meta.modified().ok()));
    match fstatat_nofollow(dest_dir_fd.as_raw_fd(), &file_c) {
        Ok(st) => {
            let ftype = st.st_mode & libc::S_IFMT;
            if ftype == libc::S_IFLNK {
                return Err(tr("Нельзя копировать поверх символической ссылки").into());
            }
            if ftype == libc::S_IFDIR {
                return Err(trf("«{}» — это папка: заменить её файлом нельзя", &[&file_name.to_string_lossy()]));
            }
            let old_stamp = FileStamp::from_stat(&st);
            let old_ver = Some((old_stamp.len, old_stamp.modified));
            let rename_candidate = unique_name_in_dir_fd(dest_dir_fd.as_raw_fd(), file_name)?;
            match job.decide_with_prefetched_versions(
                &src_file_path,
                &target_path,
                new_ver,
                old_ver,
                dest_dir_path.join(&rename_candidate),
            ) {
                Conflict::Skip => {
                    job.record_skipped(file_name.to_string_lossy().into_owned());
                    return Ok(());
                }
                Conflict::Rename => {
                    target_name = rename_candidate;
                    target_path = dest_dir_path.join(&target_name);
                }
                Conflict::Replace => {
                    replace_expected = Some(old_stamp);
                    replaced = true;
                }
            }
        }
        Err(e) if e.kind() == ErrorKind::NotFound => {}
        Err(e) => return Err(format!("{}: {e}", target_path.display())),
    }
    before_open_part();
    if !job.proceed() {
        return Err(tr("отменено").into());
    }

    // Stage the copy into an unlinked `O_TMPFILE` inode (Linux) or a `0o600`
    // `.part` file inside pinned `dest_dir_fd`, keeping `output` open until
    // AFTER atomic publish so the staged file cannot be swapped.
    let seq = PART_SEQ.fetch_add(1, Ordering::Relaxed);
    let part_name = format!(".folderfox-{}-{seq}.part", std::process::id());
    let part_c = cstr_from_segment(OsStr::new(&part_name))?;
    let target_c = cstr_from_segment(&target_name)?;

    #[cfg(target_os = "linux")]
    let (output, mut is_tmpfile) = {
        let tmp_fd = unsafe {
            libc::openat(
                dest_dir_fd.as_raw_fd(),
                c".".as_ptr(),
                libc::O_TMPFILE | libc::O_WRONLY | libc::O_CLOEXEC,
                0o600,
            )
        };
        if tmp_fd >= 0 {
            (unsafe { std::fs::File::from_raw_fd(tmp_fd) }, true)
        } else {
            let part_fd = unsafe {
                libc::openat(
                    dest_dir_fd.as_raw_fd(),
                    part_c.as_ptr(),
                    libc::O_WRONLY | libc::O_CREAT | libc::O_EXCL | libc::O_NOFOLLOW | libc::O_CLOEXEC,
                    0o600,
                )
            };
            if part_fd < 0 {
                let e = std::io::Error::last_os_error();
                return Err(step_error(e, tr("запись копии"), &target_path).to_string());
            }
            (unsafe { std::fs::File::from_raw_fd(part_fd) }, false)
        }
    };
    #[cfg(not(target_os = "linux"))]
    let (mut output, is_tmpfile) = {
        let part_fd = unsafe {
            libc::openat(
                dest_dir_fd.as_raw_fd(),
                part_c.as_ptr(),
                libc::O_WRONLY | libc::O_CREAT | libc::O_EXCL | libc::O_NOFOLLOW | libc::O_CLOEXEC,
                0o600,
            )
        };
        if part_fd < 0 {
            let e = std::io::Error::last_os_error();
            return Err(step_error(e, tr("запись копии"), &target_path).to_string());
        }
        (unsafe { std::fs::File::from_raw_fd(part_fd) }, false)
    };
    let mut part_linked = !is_tmpfile;

    let modified = src_meta.modified().ok();
    let mode = (src_meta.mode() & 0o7777) as libc::mode_t;
    let mut bytes_copied = 0u64;

    let publish_res = (|| -> std::io::Result<()> {
        let write = |e| step_error(e, tr("запись копии"), &target_path);
        #[cfg(target_os = "linux")]
        {
            if !job.proceed() {
                return Err(std::io::Error::other(tr("отменено")));
            }
            if try_ficlone(&src_file, &output).is_ok() {
                let len = output.metadata().map_or(src_meta.len(), |m| m.len());
                bytes_copied = len;
                job.done_bytes.fetch_add(len, Ordering::Relaxed);
            } else {
                copy_file_chunks(
                    &src_file,
                    &output,
                    COPY_FILE_RANGE_CHUNK,
                    &|| job.proceed(),
                    &mut |n| {
                        bytes_copied = bytes_copied.saturating_add(n);
                        job.done_bytes.fetch_add(n, Ordering::Relaxed);
                    },
                )
                .map_err(write)?;
            }
        }
        #[cfg(not(target_os = "linux"))]
        {
            use std::io::{Read as _, Write as _};
            let mut src_reader = &src_file;
            let mut buf = vec![0u8; 256 * 1024];
            loop {
                if !job.proceed() {
                    return Err(std::io::Error::other(tr("отменено")));
                }
                let n = src_reader.read(&mut buf).map_err(|e| step_error(e, tr("чтение"), &src_file_path))?;
                if n == 0 {
                    break;
                }
                output.write_all(&buf[..n]).map_err(write)?;
                bytes_copied = bytes_copied.saturating_add(n as u64);
                job.done_bytes.fetch_add(n as u64, Ordering::Relaxed);
            }
        }
        let _ = preserve_file_metadata_fd(&src_file, &output, false);
        if let Some(t) = modified {
            let _ = output.set_modified(t);
        }
        let _ = unsafe { libc::fchmod(output.as_raw_fd(), mode) };
        let stamp = FileStamp::of(&output.metadata().map_err(write)?);

        // Non-replace with `O_TMPFILE`: materialize directly into `target_c`
        // via `linkat` — zero `.part` entry is ever exposed in `dest_dir_fd`.
        #[cfg(target_os = "linux")]
        if is_tmpfile && replace_expected.is_none() {
            let proc_fd = CString::new(format!("/proc/self/fd/{}", output.as_raw_fd()))
                .map_err(|_| std::io::Error::new(ErrorKind::InvalidInput, "NUL in proc fd path"))?;
            let rc = unsafe {
                libc::linkat(
                    libc::AT_FDCWD,
                    proc_fd.as_ptr(),
                    dest_dir_fd.as_raw_fd(),
                    target_c.as_ptr(),
                    libc::AT_SYMLINK_FOLLOW,
                )
            };
            if rc == 0 {
                return Ok(());
            }
            return Err(step_error(
                std::io::Error::last_os_error(),
                tr("сохранение под своим именем"),
                &target_path,
            ));
        }

        // Materialize `O_TMPFILE` into `part_c` just before atomic exchange.
        #[cfg(target_os = "linux")]
        if is_tmpfile {
            let proc_fd = CString::new(format!("/proc/self/fd/{}", output.as_raw_fd()))
                .map_err(|_| std::io::Error::new(ErrorKind::InvalidInput, "NUL in proc fd path"))?;
            let rc = unsafe {
                libc::linkat(
                    libc::AT_FDCWD,
                    proc_fd.as_ptr(),
                    dest_dir_fd.as_raw_fd(),
                    part_c.as_ptr(),
                    libc::AT_SYMLINK_FOLLOW,
                )
            };
            if rc != 0 {
                return Err(step_error(
                    std::io::Error::last_os_error(),
                    tr("запись копии"),
                    &target_path,
                ));
            }
            part_linked = true;
            is_tmpfile = false;
        }

        // Verify `part_c` still points to our exact open `output` inode.
        let part_st = fstatat_nofollow(dest_dir_fd.as_raw_fd(), &part_c).map_err(write)?;
        if !stamp.same_published_file(&FileStamp::from_stat(&part_st)) {
            // `part_c` was swapped to another inode: never unlink the foreign file.
            part_linked = false;
            return Err(std::io::Error::new(
                ErrorKind::AlreadyExists,
                tr("целевой файл изменился во время копирования"),
            ));
        }

        if let Some(expected) = replace_expected.as_ref() {
            // Pre-check full stamp (including `ctime`) before exchange.
            match fstatat_nofollow(dest_dir_fd.as_raw_fd(), &target_c) {
                Ok(tm) => {
                    if (tm.st_mode & libc::S_IFMT) == libc::S_IFLNK {
                        return Err(std::io::Error::new(
                            ErrorKind::AlreadyExists,
                            tr("Нельзя копировать поверх символической ссылки"),
                        ));
                    }
                    if FileStamp::from_stat(&tm) != *expected {
                        return Err(std::io::Error::new(
                            ErrorKind::AlreadyExists,
                            tr("целевой файл изменился во время копирования"),
                        ));
                    }
                }
                Err(e) if e.kind() == ErrorKind::NotFound => {
                    renameat_no_replace(dest_dir_fd.as_raw_fd(), &part_c, &target_c)
                        .map_err(|e| step_error(e, tr("сохранение под своим именем"), &target_path))?;
                    part_linked = false;
                    return Ok(());
                }
                Err(e) => return Err(step_error(e, tr("замена (прежний файл сохранён)"), &target_path)),
            }

            before_exchange();

            // Check the actual displaced file and roll back atomically if it changed.
            #[cfg(any(target_os = "linux", target_os = "macos"))]
            {
                let swap = || exchange_at(dest_dir_fd.as_raw_fd(), &part_c, &target_c);
                let Err(err) = swap() else {
                    let displaced = fstatat_nofollow(dest_dir_fd.as_raw_fd(), &part_c);
                    let published = fstatat_nofollow(dest_dir_fd.as_raw_fd(), &target_c);
                    let displaced_ok = displaced.as_ref().is_ok_and(|st| {
                        (st.st_mode & libc::S_IFMT) != libc::S_IFLNK
                            && expected.same_published_file(&FileStamp::from_stat(st))
                    });
                    let published_ok = published
                        .as_ref()
                        .is_ok_and(|st| stamp.same_published_file(&FileStamp::from_stat(st)));
                    if displaced_ok && published_ok {
                        let rc = unsafe { libc::unlinkat(dest_dir_fd.as_raw_fd(), part_c.as_ptr(), 0) };
                        let unlink_err = (rc != 0).then(std::io::Error::last_os_error);
                        part_linked = false;
                        crate::history::invalidate_replaced(std::slice::from_ref(&target_path));
                        if let Some(e) = unlink_err
                            && fstatat_nofollow(dest_dir_fd.as_raw_fd(), &part_c).is_ok()
                        {
                            let leftover = target_path.parent().unwrap_or(dest_root).join(&part_name);
                            return Err(step_error(e, tr("Удаление"), &leftover));
                        }
                        return Ok(());
                    }
                    // Concurrent modification, symlink swap, or `.part` swap:
                    // atomically exchange the displaced file back to `target_c`.
                    let rollback_err = swap().err();
                    let restored_ok = rollback_err.is_none()
                        && fstatat_nofollow(dest_dir_fd.as_raw_fd(), &part_c)
                            .is_ok_and(|st| stamp.same_published_file(&FileStamp::from_stat(&st)));
                    let msg = if displaced.as_ref().is_ok_and(|st| (st.st_mode & libc::S_IFMT) == libc::S_IFLNK) {
                        tr("Нельзя копировать поверх символической ссылки")
                    } else {
                        tr("целевой файл изменился во время копирования")
                    };
                    if rollback_err.is_some() || !published_ok || !restored_ok {
                        // Never unlink `part_c` if rollback failed (it still holds the
                        // displaced target) or if `part_c` was swapped to a foreign file.
                        // Prior undo/redo entries for `target_path` are no longer safe.
                        part_linked = false;
                        crate::history::invalidate_replaced(std::slice::from_ref(&target_path));
                        let detail = rollback_err.map_or_else(|| msg.to_string(), |e| e.to_string());
                        return Err(std::io::Error::other(trf(
                            "{}; не удалось восстановить {}: {}",
                            &[&target_path.display(), &part_name, &detail],
                        )));
                    }
                    return Err(std::io::Error::new(ErrorKind::AlreadyExists, msg));
                };
                if err.kind() == ErrorKind::NotFound {
                    renameat_no_replace(dest_dir_fd.as_raw_fd(), &part_c, &target_c)
                        .map_err(|e| step_error(e, tr("сохранение под своим именем"), &target_path))?;
                    part_linked = false;
                    return Ok(());
                }
                // Fail closed when exchange is unsupported: never fall
                // back to blind `renameat`, which could clobber a concurrent edit.
                return Err(step_error(err, tr("замена (прежний файл сохранён)"), &target_path));
            }
            #[cfg(not(any(target_os = "linux", target_os = "macos")))]
            {
                let _ = expected;
                return Err(step_error(
                    std::io::Error::new(ErrorKind::Unsupported, "atomic replace exchange unsupported"),
                    tr("замена (прежний файл сохранён)"),
                    &target_path,
                ));
            }
        } else {
            renameat_no_replace(dest_dir_fd.as_raw_fd(), &part_c, &target_c)
                .map_err(|e| step_error(e, tr("сохранение под своим именем"), &target_path))?;
            part_linked = false;
            Ok(())
        }
    })();

    if let Err(e) = publish_res {
        if e.kind() == ErrorKind::AlreadyExists && bytes_copied > 0 {
            let _ = job.done_bytes.try_update(Ordering::Relaxed, Ordering::Relaxed, |done| {
                Some(done.saturating_sub(bytes_copied))
            });
        }
        if part_linked {
            // Only unlink `part_c` if its `(dev, ino)` still matches our open `output` fd
            // (fail closed if metadata cannot be read: never unlink a swapped file).
            let is_ours = output.metadata().ok().is_some_and(|om| {
                fstatat_nofollow(dest_dir_fd.as_raw_fd(), &part_c)
                    .ok()
                    .is_some_and(|st| st.st_dev as u64 == om.dev() && st.st_ino as u64 == om.ino())
            });
            if is_ours {
                let rc = unsafe { libc::unlinkat(dest_dir_fd.as_raw_fd(), part_c.as_ptr(), 0) };
                if rc != 0 && fstatat_nofollow(dest_dir_fd.as_raw_fd(), &part_c).is_ok() {
                    return Err(format!("{e}; {} {part_name}", tr("неполная копия осталась:")));
                }
            }
        }
        return Err(e.to_string());
    }

    job.done_files.fetch_add(1, Ordering::Relaxed);
    if replaced {
        crate::history::invalidate_replaced(std::slice::from_ref(&target_path));
    } else if let Ok(post_meta) = output.metadata() {
        // Build `CopiedFile` directly from our open published `output` fd
        // (zero post-publish path lookup; Undo checks `unix_identity`).
        let copied = crate::history::CopiedFile::from_open_file(target_path, &post_meta, None);
        crate::history::record_for_window(
            job.window,
            crate::history::UndoEntry::CopyManifest {
                files: vec![copied],
                dirs: created_dirs,
            },
        );
    }
    drop(output);
    Ok(())
}

#[cfg(windows)]
pub(super) fn pin_real_dir_windows(path: &Path) -> std::io::Result<std::fs::File> {
    use std::io::ErrorKind;
    use std::os::windows::fs::{MetadataExt as _, OpenOptionsExt as _};
    use windows::Win32::Storage::FileSystem::{
        FILE_ATTRIBUTE_REPARSE_POINT, FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT,
        FILE_LIST_DIRECTORY, FILE_SHARE_READ, FILE_SHARE_WRITE,
    };
    // Strip trailing separators (except drive roots like `C:\`) so
    // `FILE_FLAG_OPEN_REPARSE_POINT` inspects the directory itself rather
    // than traversing a trailing-slash junction.
    let s = path.as_os_str().to_string_lossy();
    let clean = if s.len() > 3 && (s.ends_with('\\') || s.ends_with('/')) {
        let trimmed = s.trim_end_matches(['\\', '/']);
        if !trimmed.is_empty() && !trimmed.ends_with(':') {
            std::borrow::Cow::Owned(PathBuf::from(trimmed))
        } else {
            std::borrow::Cow::Borrowed(path)
        }
    } else {
        std::borrow::Cow::Borrowed(path)
    };
    // `FILE_LIST_DIRECTORY` (non-zero data access) enters NT share-access
    // checking so omitting `FILE_SHARE_DELETE` blocks external rename/delete
    // of this directory and its ancestors while the handle stays open.
    let dir = std::fs::OpenOptions::new()
        .access_mode(FILE_LIST_DIRECTORY.0)
        .share_mode((FILE_SHARE_READ | FILE_SHARE_WRITE).0)
        .custom_flags((FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT).0)
        .open(clean.as_ref())?;
    let meta = dir.metadata()?;
    if !meta.is_dir() || (meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT.0) != 0 {
        return Err(std::io::Error::new(
            ErrorKind::AlreadyExists,
            format!("{}: существует не папка", path.display()),
        ));
    }
    Ok(dir)
}

#[cfg(windows)]
pub(super) fn run_relative_copy_impl(
    job: &Job,
    src_root: &Path,
    dest_root: &Path,
    rel_path: impl AsRef<std::ffi::OsStr>,
    before_open_part: impl FnOnce(),
    _before_exchange: impl FnOnce(),
) -> Result<(), String> {
    use sha2::Digest as _;
    use std::io::{ErrorKind, Read as _, Write as _};
    use std::os::windows::ffi::OsStrExt as _;
    use std::os::windows::fs::{MetadataExt as _, OpenOptionsExt as _};
    use std::os::windows::io::AsRawHandle as _;
    use windows::Win32::Foundation::HANDLE;
    use windows::Win32::Storage::FileSystem::{
        DELETE, FILE_ATTRIBUTE_NORMAL, FILE_ATTRIBUTE_READONLY, FILE_BASIC_INFO,
        FILE_DISPOSITION_INFO, FILE_FLAG_OPEN_REPARSE_POINT, FILE_GENERIC_WRITE,
        FILE_READ_ATTRIBUTES, FILE_READ_DATA, FILE_RENAME_INFO, FILE_RENAME_INFO_0,
        FILE_SHARE_READ, FILE_SHARE_WRITE, FILE_WRITE_ATTRIBUTES, FileBasicInfo,
        FileDispositionInfo, FileRenameInfo, SetFileInformationByHandle,
    };

    fn rename_handle_windows(file: &std::fs::File, new_path: &Path, replace_if_exists: bool) -> std::io::Result<()> {
        let wide: Vec<u16> = new_path.as_os_str().encode_wide().collect();
        let byte_len = u32::try_from(wide.len().saturating_mul(2))
            .map_err(|_| std::io::Error::new(ErrorKind::InvalidInput, "path too long"))?;
        let header_off = std::mem::offset_of!(FILE_RENAME_INFO, FileName);
        let total_bytes = header_off
            .checked_add(byte_len as usize)
            .and_then(|n| n.checked_add(2))
            .ok_or_else(|| std::io::Error::new(ErrorKind::InvalidInput, "path too long"))?;
        let words = total_bytes.div_ceil(std::mem::size_of::<u64>());
        let mut storage = vec![0u64; words];
        let ptr = storage.as_mut_ptr().cast::<u8>();
        unsafe {
            let info = ptr.cast::<FILE_RENAME_INFO>();
            (*info).Anonymous = FILE_RENAME_INFO_0 {
                ReplaceIfExists: u8::from(replace_if_exists),
            };
            (*info).RootDirectory = HANDLE(std::ptr::null_mut());
            (*info).FileNameLength = byte_len;
            let dst = ptr.add(header_off).cast::<u16>();
            std::ptr::copy_nonoverlapping(wide.as_ptr(), dst, wide.len());
            *dst.add(wide.len()) = 0;
            SetFileInformationByHandle(
                HANDLE(file.as_raw_handle()),
                FileRenameInfo,
                ptr.cast(),
                total_bytes as u32,
            )
            .map_err(|e| std::io::Error::from_raw_os_error(e.code().0))
        }
    }

    fn set_delete_on_close_windows(file: &std::fs::File) -> std::io::Result<()> {
        let info = FILE_DISPOSITION_INFO { DeleteFile: 1 };
        unsafe {
            SetFileInformationByHandle(
                HANDLE(file.as_raw_handle()),
                FileDispositionInfo,
                (&raw const info).cast(),
                std::mem::size_of::<FILE_DISPOSITION_INFO>() as u32,
            )
            .map_err(|e| std::io::Error::from_raw_os_error(e.code().0))
        }
    }

    fn set_attributes_handle_windows(file: &std::fs::File, attrs: u32) -> std::io::Result<()> {
        let attrs = if attrs == 0 { FILE_ATTRIBUTE_NORMAL.0 } else { attrs };
        let info = FILE_BASIC_INFO {
            CreationTime: 0,
            LastAccessTime: 0,
            LastWriteTime: 0,
            ChangeTime: 0,
            FileAttributes: attrs,
        };
        unsafe {
            SetFileInformationByHandle(
                HANDLE(file.as_raw_handle()),
                FileBasicInfo,
                (&raw const info).cast(),
                std::mem::size_of::<FILE_BASIC_INFO>() as u32,
            )
            .map_err(|e| std::io::Error::from_raw_os_error(e.code().0))
        }
    }

    let parts = relative_copy_parts(rel_path.as_ref())?;

    let mut pinned_dirs: Vec<std::fs::File> = Vec::new();
    pinned_dirs.push(
        pin_real_dir_windows(src_root)
            .map_err(|_| tr("Исходная папка недоступна или является ссылкой").to_string())?,
    );
    pinned_dirs.push(
        pin_real_dir_windows(dest_root)
            .map_err(|_| tr("Целевая папка недоступна или является ссылкой").to_string())?,
    );

    let (parents, file_name) = parts.split_at(parts.len() - 1);
    let file_name = file_name[0];

    // Pin every source parent directory from `src_root` down to `src_dir`.
    let mut src_dir = src_root.to_path_buf();
    for part in parents {
        src_dir.push(part);
        pinned_dirs.push(
            pin_real_dir_windows(&src_dir)
                .map_err(|_| tr("Нельзя копировать через символическую ссылку").to_string())?,
        );
    }
    let src_file_path = src_dir.join(file_name);
    let mut src_file = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT.0)
        .open(&src_file_path)
        .map_err(|e| e.to_string())?;
    let src_meta = src_file.metadata().map_err(|e| e.to_string())?;
    if is_link_or_reparse(&src_meta) || !src_meta.is_file() {
        return Err(tr("Исходный файл недоступен или является ссылкой").into());
    }
    job.total_bytes.store(src_meta.len(), Ordering::Relaxed);
    job.total_files.store(1, Ordering::Relaxed);
    *job.current.lock().unwrap_or_else(|e| e.into_inner()) = file_name.to_string_lossy().into_owned();

    // Walk/create and pin every destination parent directory without delete sharing.
    let mut dest_dir = dest_root.to_path_buf();
    let mut created_dirs: Vec<PathBuf> = Vec::new();
    for part in parents {
        dest_dir.push(part);
        match pin_real_dir_windows(&dest_dir) {
            Ok(h) => pinned_dirs.push(h),
            Err(e) if e.kind() == ErrorKind::NotFound => {
                match std::fs::create_dir(&dest_dir) {
                    Ok(()) => created_dirs.push(dest_dir.clone()),
                    Err(ce) if ce.kind() == ErrorKind::AlreadyExists => {}
                    Err(ce) => return Err(format!("{}: {ce}", dest_dir.display())),
                }
                pinned_dirs.push(
                    pin_real_dir_windows(&dest_dir)
                        .map_err(|_| tr("Нельзя копировать через символическую ссылку").to_string())?,
                );
            }
            Err(_) => return Err(tr("Нельзя копировать через символическую ссылку").into()),
        }
    }

    let mut target = dest_dir.join(file_name);
    let mut replace_expected: Option<FileStamp> = None;
    let mut replaced = false;
    let new_ver = Some((src_meta.len(), src_meta.modified().ok()));
    match std::fs::symlink_metadata(&target) {
        Ok(meta) => {
            if is_link_or_reparse(&meta) {
                return Err(tr("Нельзя копировать поверх символической ссылки").into());
            }
            if meta.is_dir() {
                return Err(trf("«{}» — это папка: заменить её файлом нельзя", &[&file_name.to_string_lossy()]));
            }
            let old_ver = Some((meta.len(), meta.modified().ok()));
            let rename_candidate = super::imp::unique_name(&target);
            match job.decide_with_prefetched_versions(
                &src_file_path,
                &target,
                new_ver,
                old_ver,
                rename_candidate.clone(),
            ) {
                Conflict::Skip => {
                    job.record_skipped(file_name.to_string_lossy().into_owned());
                    return Ok(());
                }
                Conflict::Rename => {
                    target = rename_candidate;
                }
                Conflict::Replace => {
                    replace_expected = Some(FileStamp::of(&meta));
                    replaced = true;
                }
            }
        }
        Err(e) if e.kind() == ErrorKind::NotFound => {}
        Err(e) => return Err(format!("{}: {e}", target.display())),
    }
    before_open_part();
    if !job.proceed() {
        return Err(tr("отменено").into());
    }

    // Open `.part` exclusively (`share_mode(0)`) with `DELETE` access so it can
    // never be modified/swapped and is published directly by its open handle.
    let seq = PART_SEQ.fetch_add(1, Ordering::Relaxed);
    let part = dest_dir.join(format!(".folderfox-{}-{seq}.part", std::process::id()));
    let write = |e| step_error(e, tr("запись копии"), &target);
    let mut output = std::fs::OpenOptions::new()
        .access_mode((FILE_GENERIC_WRITE | DELETE).0)
        .share_mode(0)
        .create_new(true)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT.0)
        .open(&part)
        .map_err(|e| write(e).to_string())?;
    let modified = src_meta.modified().ok();
    let mut bytes_copied = 0u64;
    let mut hasher = sha2::Sha256::new();
    let mut buf = vec![0u8; 256 * 1024];

    let motw = folderfox_archive::read_motw(&src_file_path);
    let publish_res = (|| -> std::io::Result<()> {
        loop {
            if !job.proceed() {
                return Err(std::io::Error::other(tr("отменено")));
            }
            let n = src_file.read(&mut buf).map_err(|e| step_error(e, tr("чтение"), &src_file_path))?;
            if n == 0 {
                break;
            }
            hasher.update(&buf[..n]);
            output.write_all(&buf[..n]).map_err(write)?;
            bytes_copied = bytes_copied.saturating_add(n as u64);
            job.done_bytes.fetch_add(n as u64, Ordering::Relaxed);
        }
        if let Some(t) = modified {
            let _ = output.set_modified(t);
        }

        if let Some(expected) = replace_expected.as_ref() {
            // Lock `target` against external writes/renames/deletes (`share_mode(FILE_SHARE_READ)`),
            // verify its exact stamp on the locked handle, move it aside by handle,
            // publish `output` by handle, then delete the moved-aside handle on close.
            let target_open = std::fs::OpenOptions::new()
                .access_mode((FILE_READ_DATA | FILE_WRITE_ATTRIBUTES | DELETE).0)
                .share_mode(FILE_SHARE_READ.0)
                .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT.0)
                .open(&target);
            match target_open {
                Ok(target_handle) => {
                    let tm = target_handle
                        .metadata()
                        .map_err(|e| step_error(e, tr("замена (прежний файл сохранён)"), &target))?;
                    if is_link_or_reparse(&tm) {
                        return Err(std::io::Error::new(
                            ErrorKind::AlreadyExists,
                            tr("Нельзя копировать поверх символической ссылки"),
                        ));
                    }
                    if FileStamp::of(&tm) != *expected {
                        return Err(std::io::Error::new(
                            ErrorKind::AlreadyExists,
                            tr("целевой файл изменился во время копирования"),
                        ));
                    }
                    let orig_attrs = tm.file_attributes();
                    let cleared_ro = (orig_attrs & FILE_ATTRIBUTE_READONLY.0) != 0
                        && set_attributes_handle_windows(
                            &target_handle,
                            orig_attrs & !FILE_ATTRIBUTE_READONLY.0,
                        )
                        .is_ok();
                    let bak_seq = PART_SEQ.fetch_add(1, Ordering::Relaxed);
                    let backup = dest_dir.join(format!(".folderfox-{}-{bak_seq}.old", std::process::id()));
                    if let Err(e) = rename_handle_windows(&target_handle, &backup, false) {
                        if cleared_ro {
                            let _ = set_attributes_handle_windows(&target_handle, orig_attrs);
                        }
                        return Err(step_error(e, tr("замена (прежний файл сохранён)"), &target));
                    }
                    if let Err(e) = rename_handle_windows(&output, &target, false) {
                        let restore_res = rename_handle_windows(&target_handle, &target, false);
                        if cleared_ro {
                            let _ = set_attributes_handle_windows(&target_handle, orig_attrs);
                        }
                        if let Err(re) = restore_res {
                            return Err(std::io::Error::new(
                                e.kind(),
                                format!(
                                    "{}; {}: {} ({re})",
                                    step_error(e, tr("замена (прежний файл сохранён)"), &target),
                                    backup.display(),
                                    tr("неполная копия осталась:"),
                                ),
                            ));
                        }
                        return Err(step_error(e, tr("замена (прежний файл сохранён)"), &target));
                    }
                    let _ = set_delete_on_close_windows(&target_handle);
                    drop(target_handle);
                    crate::history::invalidate_replaced(std::slice::from_ref(&target));
                }
                Err(e) if e.kind() == ErrorKind::NotFound => {
                    rename_handle_windows(&output, &target, false)
                        .map_err(|e| step_error(e, tr("сохранение под своим именем"), &target))?;
                }
                Err(e) => return Err(step_error(e, tr("замена (прежний файл сохранён)"), &target)),
            }
        } else {
            rename_handle_windows(&output, &target, false)
                .map_err(|e| step_error(e, tr("сохранение под своим именем"), &target))?;
        }

        Ok(())
    })();

    if let Err(e) = publish_res {
        if e.kind() == ErrorKind::AlreadyExists && bytes_copied > 0 {
            let _ = job.done_bytes.try_update(Ordering::Relaxed, Ordering::Relaxed, |done| {
                Some(done.saturating_sub(bytes_copied))
            });
        }
        let marked = set_delete_on_close_windows(&output).is_ok();
        drop(output);
        if !marked && std::fs::remove_file(&part).is_err() && std::fs::symlink_metadata(&part).is_ok() {
            return Err(format!("{e}; {} {}", tr("неполная копия осталась:"), part.display()));
        }
        return Err(e.to_string());
    }

    job.done_files.fetch_add(1, Ordering::Relaxed);
    let post_meta = match motw {
        Some(motw) => {
            let expected_stamp = output.metadata().ok().map(|m| FileStamp::of(&m));
            drop(output);
            // Hold a handle opened with FILE_READ_DATA + FILE_FLAG_OPEN_REPARSE_POINT
            // and without FILE_SHARE_DELETE so NTFS enforces share-mode locking and
            // `target` cannot be renamed or swapped for a symlink while writing MOTW
            // and restoring metadata.
            let guard = std::fs::OpenOptions::new()
                .access_mode((FILE_READ_DATA | FILE_READ_ATTRIBUTES | FILE_WRITE_ATTRIBUTES).0)
                .share_mode((FILE_SHARE_READ | FILE_SHARE_WRITE).0)
                .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT.0)
                .open(&target)
                .ok();
            if let Some(guard) = guard
                && let Some(expected) = expected_stamp
                && let Ok(gm) = guard.metadata()
                && !is_link_or_reparse(&gm)
                && FileStamp::of(&gm) == expected
            {
                // Write MOTW before restoring mtime, setting READONLY, and capturing
                // the Undo stamp, because adding an NTFS ADS updates LastWriteTime.
                folderfox_archive::write_motw(&target, &motw);
                if let Some(t) = modified {
                    let _ = guard.set_modified(t);
                }
                if src_meta.permissions().readonly()
                    && let Ok(om) = guard.metadata()
                {
                    let _ = set_attributes_handle_windows(&guard, om.file_attributes() | FILE_ATTRIBUTE_READONLY.0);
                }
                guard.metadata().ok()
            } else {
                None
            }
        }
        None => {
            if src_meta.permissions().readonly()
                && let Ok(om) = output.metadata()
            {
                let _ = set_attributes_handle_windows(&output, om.file_attributes() | FILE_ATTRIBUTE_READONLY.0);
            }
            let pm = output.metadata().ok();
            drop(output);
            pm
        }
    };
    if replaced {
        crate::history::invalidate_replaced(std::slice::from_ref(&target));
    } else if let Some(post_meta) = post_meta {
        let mut digest = [0u8; 32];
        digest.copy_from_slice(&hasher.finalize());
        let copied = crate::history::CopiedFile::from_open_file(target.clone(), &post_meta, Some(digest));
        crate::history::record_for_window(
            job.window,
            crate::history::UndoEntry::CopyManifest {
                files: vec![copied],
                dirs: created_dirs,
            },
        );
    }
    drop(pinned_dirs);
    Ok(())
}

/// Creates `dir` (which must be `base` or below it) and any missing ancestors
/// via `create_dir`, refusing to traverse symlinks or junctions *inside*
/// `base`. `base` itself and its ancestors may be symlinks (for example a
/// destination folder that links to another drive). Records only newly
/// created dirs.
pub(super) fn ensure_dir_no_symlink(base: &Path, dir: &Path, created: &mut Vec<PathBuf>) -> std::io::Result<()> {
    use std::io::ErrorKind;
    if dir.as_os_str().is_empty() || dir == base {
        return Ok(());
    }
    let rel = dir.strip_prefix(base).map_err(|_| {
        std::io::Error::new(
            ErrorKind::InvalidInput,
            format!("refusing to create directory outside destination: {}", dir.display()),
        )
    })?;
    std::fs::create_dir_all(base).map_err(|e| std::io::Error::new(e.kind(), format!("{}: {e}", base.display())))?;
    let mut cur = base.to_path_buf();
    for comp in rel.components() {
        let std::path::Component::Normal(seg) = comp else {
            return Err(std::io::Error::new(
                ErrorKind::InvalidInput,
                format!("unsafe path component in {}", dir.display()),
            ));
        };
        cur.push(seg);
        match std::fs::symlink_metadata(&cur) {
            Ok(m) => {
                if is_link_or_reparse(&m) || !m.is_dir() {
                    return Err(std::io::Error::new(
                        ErrorKind::AlreadyExists,
                        format!("{}: существует не папка", cur.display()),
                    ));
                }
            }
            Err(e) if e.kind() == ErrorKind::NotFound => match std::fs::create_dir(&cur) {
                Ok(()) => created.push(cur.clone()),
                Err(ce) if ce.kind() == ErrorKind::AlreadyExists => {
                    let m = std::fs::symlink_metadata(&cur)?;
                    if is_link_or_reparse(&m) || !m.is_dir() {
                        return Err(std::io::Error::new(
                            ErrorKind::AlreadyExists,
                            format!("{}: существует не папка", cur.display()),
                        ));
                    }
                }
                Err(ce) => return Err(ce),
            },
            Err(e) => return Err(e),
        }
    }
    Ok(())
}
