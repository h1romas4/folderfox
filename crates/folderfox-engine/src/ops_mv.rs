//! Moves across file systems on Linux in three stages, with the system
//! `cp -a` for the copy: it keeps owners, permissions, times, extended
//! attributes and ACLs, and uses reflinks and server-side copies where the
//! file systems offer them. Used for an item whose target does not exist
//! yet; conflicts stay with FolderFox's own copy.
//!
//! 1. `cp -a` writes to a hidden part name next to the target. The source is
//!    not touched, so a cancel or an error here only drops the part.
//! 2. The whole part is renamed to the target, never replacing anything that
//!    appeared there meanwhile.
//! 3. The whole copy is read through first (every folder of it must be
//!    readable, or nothing is deleted). Then a source file is deleted only
//!    if it is unchanged since before the copy began (device, inode, ctime,
//!    size, time and mode recorded first; for hard links the change our own
//!    deleting makes is followed) AND its contents equal the copy's at that
//!    moment, read again from both; after the comparison (and any pause in
//!    it) both names are stamped again and must be as before. Folders go only
//!    while their copy is still a folder. A file another program made, replaced or
//!    changed meanwhile, on either side, stays, and the job reports it; the
//!    history then holds only what really moved. A cancel or pause stops
//!    this at once; a copy that goes away midway stops it too. Checking and
//!    deleting by path are still two steps: a write in between is not seen.
//!
//! The job's panel shows progress by the size written, pause stops `cp`
//! (SIGSTOP) and cancel kills it.

use super::Job;
use crate::i18n::tr;
use std::path::{Path, PathBuf};

/// What [`move_item`] did.
#[derive(Debug, PartialEq)]
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
pub enum Moved {
    /// Nothing (not Linux, no `cp`, or the target is taken): the caller
    /// copies on its own.
    NotDone,
    /// Moved: the copy is at the target, the source is gone.
    Moved,
    /// The whole copy is at the target, but some of the source stayed
    /// (changed or new meanwhile, cannot be deleted, cancelled, or the
    /// target could not be read): what was deleted from the source (paths
    /// relative to it, files and links: these really moved) and why.
    Partial { moved: Vec<PathBuf>, why: String },
}

/// What a file of the source was before the copy: if any of it differs
/// after, the file was changed or replaced meanwhile and is not deleted.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
struct Stamp {
    dev: u64,
    ino: u64,
    ctime: (i64, i64),
    mtime: (i64, i64),
    size: u64,
    mode: u32,
}

#[cfg(unix)]
fn stamp(path: &Path) -> Option<Stamp> {
    Some(stamp_of(&std::fs::symlink_metadata(path).ok()?))
}

#[cfg(unix)]
fn stamp_of(m: &std::fs::Metadata) -> Stamp {
    use std::os::unix::fs::MetadataExt as _;
    Stamp {
        dev: m.dev(),
        ino: m.ino(),
        ctime: (m.ctime(), m.ctime_nsec()),
        mtime: (m.mtime(), m.mtime_nsec()),
        size: m.size(),
        mode: m.mode(),
    }
}

#[cfg(not(unix))]
fn stamp(_: &Path) -> Option<Stamp> {
    None
}

/// The stamps of every file and link under `src` (relative paths; the
/// empty path for `src` itself), with the totals; None when `stop` said so.
type Survey = ((u64, u64, u64), std::collections::HashMap<PathBuf, Stamp>);

#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
fn survey(src: &Path, stop: &dyn Fn() -> bool) -> Option<Survey> {
    let mut stamps = std::collections::HashMap::new();
    let (mut bytes, mut files, mut dirs) = (0u64, 0u64, 0u64);
    let mut stack = vec![PathBuf::new()];
    while let Some(rel) = stack.pop() {
        if stop() {
            return None;
        }
        let p = if rel.as_os_str().is_empty() { src.to_path_buf() } else { src.join(&rel) };
        let Ok(meta) = std::fs::symlink_metadata(&p) else { continue };
        if meta.is_dir() {
            dirs += 1;
            if let Ok(rd) = std::fs::read_dir(&p) {
                for (n, e) in rd.flatten().enumerate() {
                    if n % 1024 == 1023 && stop() {
                        return None;
                    }
                    stack.push(rel.join(e.file_name()));
                }
            }
        } else {
            bytes += meta.len();
            files += 1;
            if let Some(st) = stamp(&p) {
                stamps.insert(rel, st);
            }
        }
    }
    Some(((bytes, files, dirs), stamps))
}

/// Bytes, files and folders under `path` (not following links).
#[cfg(all(test, target_os = "linux"))]
fn size(path: &Path) -> (u64, u64, u64) {
    walk(path, &|| false).0
}

/// [`size`], and whether every entry could be read. Stops early (and says
/// not all was read) when `stop` says so; it is asked for every folder and
/// every 1024 entries of one.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
fn walk(path: &Path, stop: &dyn Fn() -> bool) -> ((u64, u64, u64), bool) {
    let mut stack = vec![path.to_path_buf()];
    let (mut bytes, mut files, mut dirs, mut all) = (0u64, 0u64, 0u64, true);
    while let Some(p) = stack.pop() {
        if stop() {
            return ((bytes, files, dirs), false);
        }
        let meta = match std::fs::symlink_metadata(&p) {
            Ok(m) => m,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
            Err(_) => {
                all = false;
                continue;
            }
        };
        if meta.is_dir() {
            dirs += 1;
            match std::fs::read_dir(&p) {
                Ok(rd) => {
                    for (n, e) in rd.enumerate() {
                        if n % 1024 == 1023 && stop() {
                            return ((bytes, files, dirs), false);
                        }
                        match e {
                            Ok(e) => stack.push(e.path()),
                            Err(_) => all = false,
                        }
                    }
                }
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                Err(_) => all = false,
            }
        } else {
            bytes += meta.len();
            files += 1;
        }
    }
    ((bytes, files, dirs), all)
}

/// Removes a part `cp` left (stage 1 failed). It holds only what `cp`
/// wrote, never anything of the source.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
fn drop_part(part: &Path) {
    match std::fs::symlink_metadata(part) {
        Ok(m) if m.is_dir() => {
            // Make read-only copied directories writable so cleanup never leaves orphaned trees.
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt as _;
                let mut stack = vec![part.to_path_buf()];
                while let Some(d) = stack.pop() {
                    if let Ok(dm) = std::fs::symlink_metadata(&d)
                        && dm.is_dir()
                        && !dm.file_type().is_symlink()
                    {
                        let mode = dm.permissions().mode();
                        if mode & 0o700 != 0o700 {
                            let _ = std::fs::set_permissions(&d, std::fs::Permissions::from_mode(mode | 0o700));
                        }
                        if let Ok(rd) = std::fs::read_dir(&d) {
                            for e in rd.flatten() {
                                if e.file_type().is_ok_and(|t| t.is_dir() && !t.is_symlink()) {
                                    stack.push(e.path());
                                }
                            }
                        }
                    }
                }
            }
            let _ = std::fs::remove_dir_all(part);
        }
        Ok(_) => {
            let _ = std::fs::remove_file(part);
        }
        Err(_) => {}
    }
}

/// A sanity check on top of the stamps: the copy is of the same kind, a
/// file of the same size, a link to the same target.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
fn copy_matches(source: &Path, copy: &Path) -> bool {
    let (Ok(s), Ok(c)) = (std::fs::symlink_metadata(source), std::fs::symlink_metadata(copy)) else {
        return false;
    };
    if s.file_type() != c.file_type() {
        return false;
    }
    if s.file_type().is_symlink() {
        return matches!((std::fs::read_link(source), std::fs::read_link(copy)), (Ok(a), Ok(b)) if a == b);
    }
    s.len() == c.len()
}

/// Why stage 3 did not delete all of the source.
#[derive(Debug, PartialEq)]
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
struct Cleanup {
    /// Deleted from the source (relative paths of files and links).
    moved: Vec<PathBuf>,
    /// Items of the source that stayed.
    left: usize,
    /// Stopped by a cancel.
    stopped: bool,
    /// The copy could not be read (gone, unreadable): nothing more deleted.
    target_unreadable: bool,
}

/// What became of one source file in stage 3.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
enum Step {
    Removed,
    Kept,
    CopyGone,
    Stopped,
}

thread_local! {
    /// Bytes compared by [`same_contents`] on this thread (shown as the
    /// "checking the copy" progress of a move).
    static COMPARED: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}

/// Whether the rest of `a` (an open file) holds exactly what `b` holds;
/// None once `stop` says so.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
fn same_contents(a: &mut std::fs::File, b: &mut std::fs::File, stop: &dyn Fn() -> bool) -> Option<bool> {
    use std::io::Read as _;
    let (mut x, mut y) = (vec![0u8; 256 * 1024], vec![0u8; 256 * 1024]);
    loop {
        if stop() {
            return None;
        }
        let n = match a.read(&mut x) {
            Ok(n) => n,
            Err(_) => return Some(false),
        };
        COMPARED.with(|c| c.set(c.get() + n as u64));
        // Fill the same length from b (short reads are allowed).
        let mut got = 0;
        while got < n {
            match b.read(&mut y[got..n]) {
                Ok(0) | Err(_) => return Some(false),
                Ok(k) => got += k,
            }
        }
        if x[..n] != y[..n] {
            return Some(false);
        }
        if n == 0 {
            // a is done: b must be too.
            return Some(matches!(b.read(&mut y[..1]), Ok(0)));
        }
    }
}

/// Deletes the source file `s` if it is still what was stamped before the
/// copy (`current` follows hard links whose other names we deleted) and
/// equals its copy `c`.
#[cfg(unix)]
fn remove_if_same(
    s: &Path,
    c: &Path,
    before: Option<&Stamp>,
    current: &mut std::collections::HashMap<(u64, u64), Stamp>,
    stop: &dyn Fn() -> bool,
) -> Step {
    use std::os::unix::fs::{MetadataExt as _, OpenOptionsExt as _};
    let Some(b) = before else { return Step::Kept };
    let expected = *current.get(&(b.dev, b.ino)).unwrap_or(b);
    let Ok(cm) = std::fs::symlink_metadata(c) else { return Step::CopyGone };
    if stamp(s) != Some(expected) || !copy_matches(s, c) {
        return Step::Kept;
    }
    if !cm.is_file() {
        // A link (its target is compared) or a special file: no contents.
        return if std::fs::remove_file(s).is_ok() { Step::Removed } else { Step::Kept };
    }
    // Compare through an open handle of the very file that was checked.
    let Ok(mut f) = std::fs::OpenOptions::new().read(true).custom_flags(libc::O_NOFOLLOW).open(s) else {
        return Step::Kept;
    };
    if f.metadata().map(|m| stamp_of(&m)).ok() != Some(expected) {
        return Step::Kept;
    }
    let copy_stamp = stamp_of(&cm);
    let Ok(mut other) = std::fs::OpenOptions::new().read(true).custom_flags(libc::O_NOFOLLOW).open(c) else {
        return Step::CopyGone;
    };
    if other.metadata().map(|m| stamp_of(&m)).ok() != Some(copy_stamp) {
        return Step::Kept;
    }
    match same_contents(&mut f, &mut other, stop) {
        None => return Step::Stopped,
        Some(false) => return Step::Kept,
        Some(true) => {}
    }
    // A save during a long read or pause can change an already compared
    // block or replace either path. Recheck both names after the last wait.
    // These checks and the unlink are still separate operations.
    if stop() {
        return Step::Stopped;
    }
    let Some(now) = stamp(c) else { return Step::CopyGone };
    if now != copy_stamp || stamp(s) != Some(expected) {
        return Step::Kept;
    }
    if std::fs::remove_file(s).is_err() {
        return Step::Kept;
    }
    // Our deleting changed the ctime (and link count) of a file with other
    // names: they are expected with the new ctime.
    if let Ok(m) = f.metadata()
        && m.nlink() > 0
    {
        current.insert((b.dev, b.ino), stamp_of(&m));
    }
    Step::Removed
}

#[cfg(not(unix))]
fn remove_if_same(
    _: &Path,
    _: &Path,
    _: Option<&Stamp>,
    _: &mut std::collections::HashMap<(u64, u64), Stamp>,
    _: &dyn Fn() -> bool,
) -> Step {
    Step::Kept
}

/// Stage 3: reads the whole copy first (any unreadable folder: nothing is
/// deleted), then deletes the source files `remove_if_same` allows and,
/// only if nothing went wrong, the folders that became empty. `stop` is
/// asked before every item and while comparing; once it says so nothing
/// more is deleted.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
fn remove_copied(
    src: &Path,
    copy: &Path,
    before: &std::collections::HashMap<PathBuf, Stamp>,
    stop: &dyn Fn() -> bool,
) -> Result<(), Cleanup> {
    let at = |root: &Path, rel: &Path| if rel.as_os_str().is_empty() { root.to_path_buf() } else { root.join(rel) };
    let mut out = Cleanup { moved: Vec::new(), left: 0, stopped: false, target_unreadable: false };
    // The plan: everything in the copy, read through before any deleting.
    let (mut files, mut dirs) = (Vec::new(), Vec::new());
    let mut stack = vec![PathBuf::new()];
    while let Some(rel) = stack.pop() {
        if stop() {
            out.stopped = true;
            return Err(out);
        }
        let c = at(copy, &rel);
        let Ok(cm) = std::fs::symlink_metadata(&c) else {
            out.target_unreadable = true;
            return Err(out);
        };
        if !cm.is_dir() {
            files.push(rel);
            continue;
        }
        let Ok(rd) = std::fs::read_dir(&c) else {
            out.target_unreadable = true;
            return Err(out);
        };
        for (n, e) in rd.enumerate() {
            let Ok(e) = e else {
                out.target_unreadable = true;
                return Err(out);
            };
            if n % 1024 == 1023 && stop() {
                out.stopped = true;
                return Err(out);
            }
            stack.push(rel.join(e.file_name()));
        }
        dirs.push(rel);
    }
    let mut current = std::collections::HashMap::new();
    for rel in files {
        if stop() {
            out.stopped = true;
            break;
        }
        let s = at(src, &rel);
        match remove_if_same(&s, &at(copy, &rel), before.get(&rel), &mut current, stop) {
            Step::Removed => out.moved.push(rel),
            Step::Kept => {
                if std::fs::symlink_metadata(&s).is_ok() {
                    out.left += 1;
                }
            }
            Step::CopyGone => {
                out.target_unreadable = true;
                break;
            }
            Step::Stopped => {
                out.stopped = true;
                break;
            }
        }
    }
    if !out.stopped && !out.target_unreadable {
        // Deepest first; a folder that still holds something stays.
        dirs.sort_by_key(|d| std::cmp::Reverse(d.components().count()));
        for rel in dirs {
            if stop() {
                out.stopped = true;
                break;
            }
            // A directory may disappear after the initial walk.
            if !std::fs::symlink_metadata(at(copy, &rel)).is_ok_and(|m| m.is_dir()) {
                out.target_unreadable = true;
                break;
            }
            let s = at(src, &rel);
            match std::fs::symlink_metadata(&s) {
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                Ok(m) if m.is_dir() && std::fs::remove_dir(&s).is_ok() => {}
                _ => out.left += 1,
            }
        }
    }
    if out.left == 0 && !out.stopped && !out.target_unreadable { Ok(()) } else { Err(out) }
}

/// Moves `src` to the free `target` (see the module). `Err`: nothing is
/// done (stage 1 or 2 failed or was cancelled); the source is as it was.
#[cfg(not(target_os = "linux"))]
pub fn move_item(_: &Job, _: &Path, _: &Path) -> Result<Moved, String> {
    let _ = tr;
    Ok(Moved::NotDone)
}

#[cfg(target_os = "linux")]
fn signal(pid: u32, sig: i32) {
    // SAFETY: plain kill(2) on our own child process.
    unsafe {
        libc::kill(pid as i32, sig);
    }
}

#[cfg(target_os = "linux")]
pub fn move_item(job: &Job, src: &Path, target: &Path) -> Result<Moved, String> {
    use std::sync::atomic::Ordering;

    if job.cancel.load(Ordering::Relaxed) {
        return Err(tr("отменено").into());
    }
    if std::fs::symlink_metadata(target).is_ok() {
        return Ok(Moved::NotDone);
    }
    let Some(dir) = target.parent() else { return Ok(Moved::NotDone) };
    // Keep an absent cp target inside an exclusively created private directory.
    // The guard owns staging through cancellation, retries and final publication.
    let staging = tempfile::Builder::new().prefix(".folderfox-move-").tempdir_in(dir)
        .map_err(|e| format!("{}: {e}", dir.display()))?;
    let part = staging.path().join("data");
    // Pause waits here, cancel stops (`proceed`), also inside a big folder.
    // The stamps tell later what did not change while it was copied.
    let Some((before, stamps)) = survey(src, &|| !job.proceed()) else {
        return Err(tr("отменено").into());
    };
    // And once more right before cp starts.
    if !job.proceed() {
        return Err(tr("отменено").into());
    }
    let (bytes, files, _) = before;
    job.total_bytes.fetch_add(bytes, Ordering::Relaxed);
    job.total_files.fetch_add(files, Ordering::Relaxed);
    let base = job.done_bytes.load(Ordering::Relaxed);
    let undo_totals = || {
        job.total_bytes.fetch_sub(bytes, Ordering::Relaxed);
        job.total_files.fetch_sub(files, Ordering::Relaxed);
        job.done_bytes.store(base, Ordering::Relaxed);
    };
    *job.current.lock().unwrap_or_else(|e| e.into_inner()) = crate::fs::display_name(src);
    // Non-POSIX targets (FAT32/exFAT/NTFS/SMB) reject chown/chmod/xattr preservation in `cp -a`.
    let preserve_all = {
        #[cfg(target_os = "linux")]
        {
            use std::os::unix::ffi::OsStrExt as _;
            let dst_dir = target.parent().unwrap_or(target);
            std::ffi::CString::new(dst_dir.as_os_str().as_bytes()).ok().is_none_or(|cs| {
                let mut st: libc::statfs = unsafe { std::mem::zeroed() };
                if unsafe { libc::statfs(cs.as_ptr(), &mut st) } != 0 {
                    return true;
                }
                !matches!(
                    st.f_type as u64,
                    0x4d44 | 0x2011_bab0 | 0x5346_544e | 0x7366_746e | 0x6573_5546 | 0xfe53_4d42 | 0xff53_4d42
                )
            })
        }
        #[cfg(not(target_os = "linux"))]
        {
            true
        }
    };
    // On non-POSIX targets (FAT32/exFAT/NTFS/SMB), preserve timestamps first and
    // fall back to plain `-r -P -T --` if the mount rejects `utimensat`.
    let primary_args: &[&str] = if preserve_all {
        &["-a", "-T", "--"]
    } else {
        &["-r", "-P", "--preserve=timestamps", "-T", "--"]
    };
    let mut stage1 = run_cp(primary_args, src, &part, job, base, bytes);
    if !preserve_all
        && let Err(Some(ref msg)) = stage1
        && !job.cancel.load(Ordering::Relaxed)
        && (msg.contains("preserving times") || msg.contains("Operation not permitted"))
    {
        drop_part(&part);
        job.done_bytes.store(base, Ordering::Relaxed);
        stage1 = run_cp(&["-r", "-P", "-T", "--"], src, &part, job, base, bytes);
    }
    match stage1 {
        Ok(()) => {}
        Err(None) => {
            undo_totals();
            return Ok(Moved::NotDone);
        }
        Err(Some(msg)) => {
            drop_part(&part);
            undo_totals();
            return Err(msg);
        }
    }
    publish_and_remove_source(
        job,
        src,
        &part,
        target,
        &stamps,
        base,
        bytes,
        files,
        &undo_totals,
        &|p| sync_copied_tree(p, &|| job.proceed()),
        &sync_parent_dir,
    )
}

/// Stage 2 (durable sync + atomic expose) and Stage 3 (verified source removal).
/// Guarantees `src` is left untouched if either tree sync, rename, or parent dir sync fails.
#[cfg(target_os = "linux")]
#[allow(clippy::too_many_arguments)]
fn publish_and_remove_source(
    job: &Job,
    src: &Path,
    part: &Path,
    target: &Path,
    stamps: &std::collections::HashMap<PathBuf, Stamp>,
    base: u64,
    bytes: u64,
    files: u64,
    undo_totals: &dyn Fn(),
    sync_tree: &dyn Fn(&Path) -> std::io::Result<()>,
    sync_parent: &dyn Fn(&Path) -> std::io::Result<()>,
) -> Result<Moved, String> {
    use std::sync::atomic::Ordering;
    if let Err(e) = sync_tree(part) {
        drop_part(part);
        undo_totals();
        if e.kind() == std::io::ErrorKind::Interrupted || job.cancel.load(Ordering::Relaxed) {
            return Err(tr("отменено").into());
        }
        return Err(format!("{}: {e}", target.display()));
    }
    if let Err(e) = rename_noreplace(part, target) {
        drop_part(part);
        undo_totals();
        return Err(format!("{}: {e}", target.display()));
    }
    if let Some(parent) = target.parent()
        && let Err(e) = sync_parent(parent)
    {
        // Keep the original source intact if the target directory entry cannot be synced.
        undo_totals();
        return Err(format!("{}: {e}", target.display()));
    }
    job.done_bytes.store(base + bytes, Ordering::Relaxed);
    job.done_files.fetch_add(files, Ordering::Relaxed);
    // Stage 3: a cancel now only stops the deleting; pause waits. Shown as
    // its own stage, "checking the copy", with the bytes compared.
    *job.current.lock().unwrap_or_else(|e| e.into_inner()) = tr("проверка копии и удаление источника…").to_string();
    COMPARED.with(|c| c.set(0));
    job.verified.store(0, Ordering::Relaxed);
    job.verify_total.store(bytes, Ordering::Relaxed);
    job.verifying.store(true, Ordering::Relaxed);
    let result = remove_copied(src, target, stamps, &|| {
        job.verified.store(COMPARED.with(|c| c.get()), Ordering::Relaxed);
        !job.proceed()
    });
    job.verifying.store(false, Ordering::Relaxed);
    match result {
        Ok(()) => Ok(Moved::Moved),
        Err(c) => {
            let name = crate::fs::display_name(target);
            let why = if c.target_unreadable {
                crate::i18n::trf("«{}» не читается после копирования: источник удаляется не дальше этого места", &[&name])
            } else if c.stopped {
                crate::i18n::trf("отменено: «{}» скопировано полностью, из источника удалена часть", &[&name])
            } else {
                crate::i18n::trf(
                    "Скопировано в «{}», но в источнике осталось объектов: {} (изменены, новые или не удаляются)",
                    &[&name, &c.left],
                )
            };
            Ok(Moved::Partial { moved: c.moved, why })
        }
    }
}

/// Runs `cp <args> <src> <part>` with pause/cancel and progress tracking.
/// Returns `Ok(())` on success, `Err(None)` if `cp` could not spawn, or `Err(Some(msg))` on failure.
#[cfg(target_os = "linux")]
fn run_cp(
    cp_args: &[&str],
    src: &Path,
    part: &Path,
    job: &Job,
    base: u64,
    bytes: u64,
) -> Result<(), Option<String>> {
    use std::io::Read as _;
    use std::process::{Command, Stdio};
    use std::sync::atomic::Ordering;
    use std::time::{Duration, Instant};
    let Ok(mut child) = Command::new("cp")
        .args(cp_args)
        .arg(src)
        .arg(part)
        .env("LC_ALL", "C")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
    else {
        return Err(None);
    };
    let stderr = child.stderr.take().map(|mut e| {
        std::thread::spawn(move || {
            let mut s = String::new();
            let _ = e.read_to_string(&mut s);
            s
        })
    });
    let pid = child.id();
    let mut stopped = false;
    let mut measured = Instant::now();
    let mut measure_every = Duration::from_secs(1);
    // Short naps first: `cp` of a small file ends in milliseconds, and a move
    // runs one `cp` per source.
    let mut nap = Duration::from_millis(1);
    let problem: Option<String> = loop {
        if job.cancel.load(Ordering::Relaxed) {
            if stopped {
                signal(pid, libc::SIGCONT);
            }
            let _ = child.kill();
            let _ = child.wait();
            break Some(tr("отменено").into());
        }
        let paused = job.paused.load(Ordering::Relaxed);
        if paused != stopped {
            signal(pid, if paused { libc::SIGSTOP } else { libc::SIGCONT });
            stopped = paused;
        }
        match child.try_wait() {
            Ok(Some(s)) if s.success() => break None,
            Ok(Some(s)) => break Some(format!("cp: {s}")),
            Ok(None) => {}
            Err(e) => {
                let _ = child.kill();
                let _ = child.wait();
                break Some(e.to_string());
            }
        }
        if !stopped && measured.elapsed() >= measure_every {
            let started = Instant::now();
            let stop = || job.cancel.load(Ordering::Relaxed) || job.paused.load(Ordering::Relaxed);
            let (now, all) = walk(part, &stop);
            if !all && stop() {
                std::thread::sleep(Duration::from_millis(10));
                continue;
            }
            job.done_bytes.store(base + now.0.min(bytes), Ordering::Relaxed);
            // Walking a big copy competes with `cp` for the disk: spend at
            // most about a tenth of the time on it.
            measured = Instant::now();
            measure_every = (started.elapsed() * 10).max(Duration::from_secs(1));
        }
        std::thread::sleep(nap);
        nap = (nap * 2).min(Duration::from_millis(150));
    };
    let err = stderr.and_then(|h| h.join().ok()).unwrap_or_default();
    if let Some(p) = problem {
        let text = err.trim();
        return Err(Some(if p.starts_with("cp:") && !text.is_empty() { text.to_string() } else { p }));
    }
    Ok(())
}

/// Files synced one by one before the rest is flushed together. A small move
/// does not wait for unrelated data of other programs.
#[cfg(target_os = "linux")]
const SYNC_WHOLE_AFTER: u32 = 64;

#[cfg(target_os = "linux")]
fn sync_file_system(on: &std::fs::File) -> std::io::Result<()> {
    use std::os::fd::AsRawFd as _;
    // SAFETY: the descriptor is open for as long as `on` is borrowed.
    if unsafe { libc::syncfs(on.as_raw_fd()) } != 0 {
        return Err(std::io::Error::last_os_error());
    }
    Ok(())
}

/// Flushes a copied file or directory tree to durable storage without following symlinks,
/// honoring pause and cancellation via `proceed`.
#[cfg(target_os = "linux")]
fn sync_copied_tree(root: &Path, proceed: &dyn Fn() -> bool) -> std::io::Result<()> {
    let mut stack = vec![root.to_path_buf()];
    let mut dirs_to_sync = Vec::new();
    // With many files, flushing them one by one costs a journal commit each.
    // Flush the whole file system once first; the `fsync`s below then find
    // nothing left to write and still report each file's own write error.
    let mut files = 0u32;
    while let Some(path) = stack.pop() {
        if !proceed() {
            return Err(std::io::Error::new(std::io::ErrorKind::Interrupted, tr("отменено")));
        }
        let meta = std::fs::symlink_metadata(&path)?;
        if meta.file_type().is_symlink() {
            continue;
        }
        if meta.is_dir() {
            dirs_to_sync.push(path.clone());
            for (n, entry) in std::fs::read_dir(&path)?.enumerate() {
                if n % 64 == 63 && !proceed() {
                    return Err(std::io::Error::new(std::io::ErrorKind::Interrupted, tr("отменено")));
                }
                stack.push(entry?.path());
            }
        } else if meta.is_file() {
            use std::os::unix::fs::OpenOptionsExt as _;
            let f = std::fs::OpenOptions::new().read(true).custom_flags(libc::O_NOFOLLOW).open(&path)?;
            files += 1;
            if files == SYNC_WHOLE_AFTER {
                sync_file_system(&f)?;
            }
            f.sync_all()?;
        }
    }
    for dir in dirs_to_sync.into_iter().rev() {
        if !proceed() {
            return Err(std::io::Error::new(std::io::ErrorKind::Interrupted, tr("отменено")));
        }
        sync_dir_flags(&dir, libc::O_NOFOLLOW | libc::O_DIRECTORY)?;
    }
    Ok(())
}

/// Only virtual/network filesystems that do not implement directory fsync return EINVAL/EOPNOTSUPP.
/// EROFS MUST fail: a volume that remounted read-only on I/O error must never delete the source.
#[cfg(unix)]
pub(crate) fn is_tolerable_dir_sync_err(err: &std::io::Error) -> bool {
    matches!(err.raw_os_error(), Some(libc::EINVAL) | Some(libc::EOPNOTSUPP))
}

#[cfg(unix)]
fn sync_dir_flags(dir: &Path, flags: i32) -> std::io::Result<()> {
    use std::os::unix::fs::OpenOptionsExt as _;
    let f = std::fs::OpenOptions::new().read(true).custom_flags(flags).open(dir)?;
    match f.sync_all() {
        Ok(()) => Ok(()),
        Err(e) if is_tolerable_dir_sync_err(&e) => Ok(()),
        Err(e) => Err(e),
    }
}

/// Syncs a destination parent directory after `rename`. Follows symlinks to directories
/// (unlike copied subtree syncing) because moving into a symlinked directory is valid
/// and `rename` already resolved that symlink.
#[cfg(unix)]
pub(crate) fn sync_parent_dir(dir: &Path) -> std::io::Result<()> {
    sync_dir_flags(dir, libc::O_DIRECTORY)
}

/// rename(2) that fails instead of replacing an existing `to`.
#[cfg(target_os = "linux")]
fn rename_noreplace(from: &Path, to: &Path) -> std::io::Result<()> {
    use std::ffi::CString;
    use std::os::unix::ffi::OsStrExt;
    let f = CString::new(from.as_os_str().as_bytes())?;
    let t = CString::new(to.as_os_str().as_bytes())?;
    // SAFETY: both paths are valid NUL-terminated strings for the call.
    let r = unsafe { libc::renameat2(libc::AT_FDCWD, f.as_ptr(), libc::AT_FDCWD, t.as_ptr(), libc::RENAME_NOREPLACE) };
    if r == 0 {
        return Ok(());
    }
    let e = std::io::Error::last_os_error();
    match e.raw_os_error() {
        // File systems without the flag: check, then a plain rename.
        Some(libc::EINVAL | libc::ENOSYS | libc::EOPNOTSUPP) => {
            if std::fs::symlink_metadata(to).is_ok() {
                return Err(std::io::ErrorKind::AlreadyExists.into());
            }
            std::fs::rename(from, to)
        }
        _ => Err(e),
    }
}

#[cfg(all(test, target_os = "linux"))]
#[path = "ops_mv_tests.rs"]
mod tests;

#[cfg(all(test, target_os = "linux"))]
pub(crate) fn bench_sync(tree: &Path) {
    sync_copied_tree(tree, &|| true).unwrap();
}
