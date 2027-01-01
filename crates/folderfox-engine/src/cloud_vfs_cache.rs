//! Download cache: paths, stamps, pruning and thumbnail sources.

use super::*;

/// Where a cloud file is kept under `base` once downloaded. Names are made
/// safe, and the file name carries a hash of the original path so that two
/// paths that clean up to the same text never share a file.
pub fn cache_path_in(base: &Path, account: &str, rel: &str) -> PathBuf {
    let mut p = base.join(safe_segment(account));
    let segs: Vec<&str> = rel.split('/').filter(|s| !s.is_empty()).collect();
    for (i, seg) in segs.iter().enumerate() {
        let clean = safe_segment(seg);
        if i + 1 < segs.len() {
            p.push(clean);
            continue;
        }
        let (stem, ext) = match clean.rfind('.') {
            Some(d) if d > 0 => (&clean[..d], &clean[d..]),
            _ => (clean.as_str(), ""),
        };
        let stem: String = stem.chars().take(100).collect();
        p.push(format!("{stem}~{}{ext}", short_hash(account, rel)));
    }
    p
}

fn entry_cache_path(base: &Path, account: &str, entry: &RemoteEntry) -> PathBuf {
    let Some(id) = entry.remote_id.as_deref() else {
        return cache_path_in(base, account, &entry.rel_path);
    };
    cache_path_in(&base.join(short_hash(account, id)), account, &entry.rel_path)
}

pub(super) fn cache_root() -> PathBuf {
    dirs::cache_dir()
        .map(|d| d.join("FolderFox").join("cloud"))
        .unwrap_or_else(|| std::env::temp_dir().join("folderfox-cloud"))
}

/// Whether a downloaded copy still matches the server's file.
pub fn cache_is_fresh(cached_len: u64, cached_time: Option<SystemTime>, remote_size: u64, remote_modified: Option<i64>) -> bool {
    if remote_size > 0 && cached_len != remote_size {
        return false;
    }
    match (cached_time.and_then(|t| t.duration_since(UNIX_EPOCH).ok()), remote_modified) {
        (Some(c), Some(r)) => c.as_secs() as i64 >= r,
        _ => false,
    }
}

// ---------------------------------------------------------- opened copies

/// In the name of a copy that was set aside because it was edited.
const EDITS_MARK: &str = ".local-edits-";

fn short_hash_legacy(account: &str, rel: &str) -> String {
    let mut h: u32 = 0x811c9dc5;
    for b in account.bytes().chain(std::iter::once(0)).chain(rel.bytes()) {
        h ^= u32::from(b);
        h = h.wrapping_mul(0x0100_0193);
    }
    format!("{h:08x}")
}

/// The note next to `copy` with the size and time it had when it was made.
pub(super) fn stamp_path(copy: &Path) -> PathBuf {
    let name = copy.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    copy.with_file_name(format!(".{}.stamp", short_hash("", &name)))
}

/// Legacy 0.9.1 (32-bit FNV-1a) stamp path, checked so edited copies from
/// older versions are never mistaken for unedited and pruned.
pub(super) fn legacy_stamp_path(copy: &Path) -> PathBuf {
    let name = copy.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    copy.with_file_name(format!(".{}.stamp", short_hash_legacy("", &name)))
}

fn existing_stamp_path(copy: &Path) -> Option<PathBuf> {
    let cur = stamp_path(copy);
    if cur.exists() {
        return Some(cur);
    }
    let old = legacy_stamp_path(copy);
    old.exists().then_some(old)
}

pub fn is_stamp(name: &str) -> bool {
    let Some(hex) = name.strip_prefix('.').and_then(|s| s.strip_suffix(".stamp")) else {
        return false;
    };
    matches!(hex.len(), 8 | 16) && hex.bytes().all(|b| b.is_ascii_hexdigit())
}

pub(super) fn stamp_of(m: &std::fs::Metadata) -> String {
    let time = m.modified().ok().and_then(|t| t.duration_since(UNIX_EPOCH).ok()).unwrap_or_default();
    format!("{} {}", m.len(), time.as_nanos())
}

/// Switches the read-only state of a file.
pub(super) fn set_read_only(path: &Path, on: bool) -> io::Result<()> {
    let mut perm = std::fs::metadata(path)?.permissions();
    #[cfg(unix)]
    if !on {
        use std::os::unix::fs::PermissionsExt as _;
        // For the owner only, not for everyone as `set_readonly(false)` does.
        perm.set_mode(perm.mode() | 0o200);
        return std::fs::set_permissions(path, perm);
    }
    perm.set_readonly(on);
    std::fs::set_permissions(path, perm)
}

/// Marks a local copy of a file that lives elsewhere (cloud, phone) before a
/// program gets it: read-only, as nothing saved to it goes back, and with a
/// note by which [`copy_edited`] tells later whether it was changed anyway.
/// `made` is how the copy looked when it was known to be unchanged.
pub fn seal_copy(copy: &Path, made: &std::fs::Metadata) {
    // Best effort: without the note or the flag (some file systems have none)
    // the copy still opens, and counts as edited rather than as unchanged.
    let _ = std::fs::write(stamp_path(copy), stamp_of(made));
    let _ = std::fs::remove_file(legacy_stamp_path(copy));
    let _ = set_read_only(copy, true);
}

/// Whether a sealed copy was changed since. When in doubt, it was.
pub fn copy_edited(copy: &Path) -> bool {
    let Ok(m) = std::fs::symlink_metadata(copy) else { return true };
    if !m.is_file() {
        return true;
    }
    let stamp = existing_stamp_path(copy).unwrap_or_else(|| stamp_path(copy));
    match std::fs::read_to_string(stamp) {
        Ok(stamp) => stamp != stamp_of(&m),
        // Made by a version that left no note: it gave the file the time of
        // the server, in whole seconds, which a saving program does not.
        Err(e) if e.kind() == io::ErrorKind::NotFound => {
            m.modified().ok().and_then(|t| t.duration_since(UNIX_EPOCH).ok()).is_none_or(|t| t.subsec_nanos() != 0)
        }
        Err(_) => true,
    }
}

/// Deletes a sealed copy, unless it was edited.
pub fn discard_copy(copy: &Path) -> bool {
    if copy_edited(copy) {
        return false;
    }
    // Windows does not delete read-only files.
    #[cfg(windows)]
    let _ = set_read_only(copy, false);
    let gone = std::fs::remove_file(copy).is_ok();
    if gone {
        let _ = std::fs::remove_file(stamp_path(copy));
        let _ = std::fs::remove_file(legacy_stamp_path(copy));
    } else {
        let _ = set_read_only(copy, true);
    }
    gone
}

/// Renames an edited copy, so that the name is free for a new download.
pub(super) fn set_aside(copy: &Path) -> Result<PathBuf, String> {
    let name = copy.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    let (stem, ext) = match name.rfind('.') {
        Some(d) if d > 0 => name.split_at(d),
        _ => (name.as_str(), ""),
    };
    for n in 1..10_000 {
        let to = copy.with_file_name(format!("{stem}{EDITS_MARK}{n}{ext}"));
        match folderfox_core::fsmove::rename_no_replace(copy, &to) {
            Ok(()) => {
                let _ = set_read_only(&to, false);
                return Ok(to);
            }
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {}
            Err(e) => return Err(format!("{}: {e}", copy.display())),
        }
    }
    Err(trf("{}: слишком много изменённых копий", &[&copy.display()]))
}

/// Puts the finished download `fresh` in the place of the cached copy `dest`
/// and seals it. An edited copy is never replaced: it is set aside and its new
/// path returned, or with `keep_edits` off nothing is done at all.
pub(super) fn publish_copy(fresh: &Path, dest: &Path, keep_edits: bool) -> Result<Option<PathBuf>, String> {
    // A thumbnail and an open may finish the same file at the same time.
    static PUBLISH: Mutex<()> = Mutex::new(());
    let _one = PUBLISH.lock().unwrap_or_else(|e| e.into_inner());
    // Inspect `fresh` before touching `dest` so an early error never leaves
    // `dest` writable or moved aside.
    let made = std::fs::metadata(fresh).map_err(|e| e.to_string())?;
    if !made.is_file() {
        return Err(format!("{}: {}", fresh.display(), tr("это папка, а не файл")));
    }
    let mut kept = None;
    #[cfg(windows)]
    let mut dest_was_read_only = false;
    if std::fs::symlink_metadata(dest).is_ok() {
        if copy_edited(dest) {
            if !keep_edits {
                return Err(trf("{}: файл был изменён локально", &[&dest.display()]));
            }
            kept = Some(set_aside(dest)?);
        } else {
            // Windows does not replace read-only files.
            #[cfg(windows)]
            {
                dest_was_read_only = std::fs::metadata(dest).is_ok_and(|m| m.permissions().readonly());
                let _ = set_read_only(dest, false);
            }
        }
    }
    // Sealed read-only before it gets its name; the stamp is written right
    // after the rename succeeds, so a failed rename leaves the old copy and
    // its existing stamp untouched.
    let _ = set_read_only(fresh, true);
    if let Err(e) = std::fs::rename(fresh, dest) {
        let _ = set_read_only(fresh, false);
        #[cfg(windows)]
        if dest_was_read_only {
            let _ = set_read_only(dest, true);
        }
        return Err(e.to_string());
    }
    let _ = std::fs::write(stamp_path(dest), stamp_of(&made));
    let _ = std::fs::remove_file(legacy_stamp_path(dest));
    crate::history::invalidate_replaced(std::slice::from_ref(&dest.to_path_buf()));
    Ok(kept)
}

/// The cached copy at `dest` if it can be used as it is: like the file on the
/// server and not edited. Sealed again, as older versions left it writable.
pub(super) fn usable_copy(dest: &Path, entry: &RemoteEntry) -> bool {
    let Ok(m) = std::fs::metadata(dest) else { return false };
    if !cache_is_fresh(m.len(), m.modified().ok(), entry.size, entry.modified_unix) || copy_edited(dest) {
        return false;
    }
    seal_copy(dest, &m);
    true
}

/// Downloads `entry` into the cache, see [`publish_copy`].
fn download_to_cache(
    prof: &CloudProfile,
    entry: &RemoteEntry,
    dest: &Path,
    keep_edits: bool,
    limit: Option<u64>,
    progress: &dyn Progress,
) -> Result<Option<PathBuf>, String> {
    let fresh = dest.with_file_name(part_name());
    download_to(prof, entry, &fresh, true, false, limit, progress)?;
    let result = publish_copy(&fresh, dest, keep_edits);
    if result.is_err() {
        let _ = std::fs::remove_file(&fresh);
    }
    result
}

static SEQ: AtomicU64 = AtomicU64::new(1);

pub(super) fn part_name() -> String {
    format!(".folderfox-cloud-{}-{}.part", std::process::id(), SEQ.fetch_add(1, Ordering::Relaxed))
}

#[cfg(unix)]
pub(super) fn is_tolerable_dir_sync_err(e: &io::Error) -> bool {
    // Virtual / FUSE / network filesystems may not support fsync on directories.
    // Never ignore `EROFS`: a volume that remounted read-only must fail closed
    // so Cloud -> Local Move never deletes the cloud original.
    matches!(e.raw_os_error(), Some(libc::EINVAL | libc::EOPNOTSUPP | libc::EBADF))
}

pub(super) fn sync_parent_dir(path: &Path) -> Result<(), String> {
    #[cfg(unix)]
    {
        if let Some(parent) = path.parent() {
            let dir = std::fs::File::open(parent).map_err(|e| e.to_string())?;
            if let Err(e) = dir.sync_all()
                && !is_tolerable_dir_sync_err(&e)
            {
                return Err(e.to_string());
            }
        }
    }
    #[cfg(not(unix))]
    let _ = path;
    Ok(())
}

/// Forwards progress while imposing a hard byte limit on a download.
struct LimitedProgress<'a> {
    inner: &'a dyn Progress,
    limit: u64,
}

impl Progress for LimitedProgress<'_> {
    fn bytes(&self, n: u64) {
        self.inner.bytes(n);
    }
    fn cancelled(&self) -> bool {
        self.inner.cancelled()
    }
    fn max_bytes(&self) -> Option<u64> {
        Some(self.limit)
    }
}

/// Downloads `entry` to `dest` through an exclusively created temporary file
/// next to it. When `durable` is true (used by Move), verifies exact size,
/// fsyncs the file before publication and the parent directory after.
/// `limit` stops an oversized download as soon as it crosses the limit.
pub(super) fn download_to(
    prof: &CloudProfile,
    entry: &RemoteEntry,
    dest: &Path,
    overwrite: bool,
    durable: bool,
    limit: Option<u64>,
    progress: &dyn Progress,
) -> Result<(u64, LocalFileStamp), String> {
    if let Some(dir) = dest.parent() {
        std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
    }
    let part = dest.with_file_name(part_name());
    // `download_with` creates `part` with `create_new` and cleans it up on error
    // only if it actually created it, so we never delete a pre-existing file.
    let limited = limit.map(|limit| LimitedProgress { inner: progress, limit });
    let progress: &dyn Progress = match &limited {
        Some(l) => l,
        None => progress,
    };
    folderfox_cloud::download_with(prof, entry, &part, progress)?;
    let result = (|| {
        let got = std::fs::metadata(&part).map(|m| m.len()).map_err(|e| e.to_string())?;
        if !download_size_ok(prof.kind, got, entry.size, durable) {
            return Err(trf("получено {} байт из {}", &[&got, &entry.size]));
        }
        if let Ok(f) = std::fs::OpenOptions::new().write(true).open(&part) {
            if let Some(t) = entry.modified_unix.filter(|&t| t > 0) {
                let _ = f.set_modified(UNIX_EPOCH + Duration::from_secs(t as u64));
            }
            if durable {
                f.sync_all().map_err(|e| e.to_string())?;
            }
        } else if durable {
            return Err(tr("не удалось открыть временный файл для синхронизации").into());
        }
        let part_stamp = local_file_stamp(&part).map_err(|e| e.to_string())?;
        if overwrite {
            std::fs::rename(&part, dest).map_err(|e| e.to_string())?;
            crate::history::invalidate_replaced(std::slice::from_ref(&dest.to_path_buf()));
        } else {
            folderfox_core::fsmove::rename_no_replace(&part, dest).map_err(|e| e.to_string())?;
        }
        let dest_stamp = local_file_stamp(dest).ok();
        if durable {
            sync_parent_dir(dest)?;
            if !dest_stamp.as_ref().is_some_and(|post| part_stamp.same_published_file(post)) {
                return Err(tr("файл изменился сразу после сохранения").into());
            }
        }
        Ok((got, dest_stamp.unwrap_or(part_stamp)))
    })();
    if result.is_err() {
        let _ = std::fs::remove_file(&part);
    }
    result
}

/// A download is complete when it has the announced size (unknown = 0).
pub fn size_matches(got: u64, announced: u64) -> bool {
    announced == 0 || got == announced
}

/// Checks whether a downloaded byte count satisfies the durability requirement.
/// Non-durable downloads (Copy / cache) treat `announced == 0` as unknown size.
/// Durable downloads (Move) require an exact match, except for Immich where
/// `entry.size == 0` means EXIF size has not been extracted yet (require `got > 0`).
pub(super) fn download_size_ok(kind: CloudKind, got: u64, announced: u64, durable: bool) -> bool {
    if !durable {
        return size_matches(got, announced);
    }
    if announced > 0 {
        got == announced
    } else if kind == CloudKind::Immich {
        got > 0
    } else {
        got == 0
    }
}

/// Expected uploaded byte count when moving from a cloud entry to another remote.
/// Immich may report `announced == 0` before EXIF extraction finishes, in which
/// case a non-empty downloaded payload gives the authoritative byte length.
pub(super) fn remote_transfer_expected_size(src_kind: CloudKind, announced: u64, got: u64) -> Option<u64> {
    if announced == 0 {
        if src_kind == CloudKind::Immich {
            (got > 0).then_some(got)
        } else if got == 0 {
            Some(0)
        } else {
            None
        }
    } else if got == announced {
        Some(got)
    } else {
        None
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct LocalFileStamp {
    pub(super) len: u64,
    modified: Option<SystemTime>,
    #[cfg(unix)]
    ino: u64,
    #[cfg(unix)]
    ctime: (i64, i64),
    #[cfg(windows)]
    written: u64,
}

impl LocalFileStamp {
    pub(super) fn same_published_file(&self, after_rename: &Self) -> bool {
        if self.len != after_rename.len || self.modified != after_rename.modified {
            return false;
        }
        #[cfg(unix)]
        if self.ino != after_rename.ino {
            return false;
        }
        #[cfg(windows)]
        if self.written != after_rename.written {
            return false;
        }
        true
    }
}

pub(super) fn local_file_stamp(path: &Path) -> std::io::Result<LocalFileStamp> {
    #[cfg(unix)]
    use std::os::unix::fs::MetadataExt as _;
    #[cfg(windows)]
    use std::os::windows::fs::MetadataExt as _;
    let m = std::fs::symlink_metadata(path)?;
    Ok(LocalFileStamp {
        len: m.len(),
        modified: m.modified().ok(),
        #[cfg(unix)]
        ino: m.ino(),
        #[cfg(unix)]
        ctime: (m.ctime(), m.ctime_nsec()),
        #[cfg(windows)]
        written: m.last_write_time(),
    })
}

/// Strict upload verification for cloud Move: exact byte match required for
/// standard backends; Immich may still report `size == 0` before EXIF extraction
/// finishes, so `0` is tolerated there while a non-zero mismatch still fails.
pub(super) fn verify_remote_entry_size_for(
    kind: CloudKind,
    found: Option<&RemoteEntry>,
    name: &str,
    expected: u64,
) -> Result<(), String> {
    match found {
        Some(e) if e.size == expected || (kind == CloudKind::Immich && e.size == 0) => Ok(()),
        Some(e) => Err(trf("«{}»: на сервере {} байт вместо {}", &[&name, &e.size, &expected])),
        None => Err(trf("«{}»: загруженный файл не найден на сервере", &[&name])),
    }
}

/// Strict upload verification for non-Immich / plugin Move: exact byte match required
/// (never accepts 0 for non-empty files).
pub(super) fn verify_remote_entry_size(found: Option<&RemoteEntry>, name: &str, expected: u64) -> Result<(), String> {
    verify_remote_entry_size_for(CloudKind::WebDav, found, name, expected)
}

/// Immich virtual feeds (`All photos`, `Recent`, `Favorites`) are paginated and
/// may number duplicate names; `immich::put` already verified HTTP 2xx, JSON
/// `{ "id": ... }`, and exact `Content-Length` framing. Avoid pulling the whole
/// library via `list_complete` for those feeds.
pub(super) fn immich_skip_post_upload_list(rel: &str) -> bool {
    !rel.trim_matches('/').starts_with("Albums/")
}

pub(super) fn verify_cloud_upload(
    prof: &CloudProfile,
    rel: &str,
    name: &str,
    expected: Option<u64>,
) -> Result<(), String> {
    let Some(expected) = expected else {
        return Err(trf("«{}»: размер исходника неизвестен, исходник сохранён", &[&name]));
    };
    if prof.kind == CloudKind::Immich && immich_skip_post_upload_list(rel) {
        return Ok(());
    }
    let list = folderfox_cloud::list_complete(prof, rel).map_err(|e| describe_err(&e))?;
    verify_remote_entry_size_for(
        prof.kind,
        list.iter().find(|e| !e.is_dir && e.name == name),
        name,
        expected,
    )
}

fn plugin_thumbnail_source(key: &str, pid: &str, rel: &str) -> Option<PathBuf> {
    let account = canonical(key);
    let prefs = plugin_prefs();
    let (dir, _) = folderfox_cloud::split_rel(rel.trim_matches('/'));
    let found = plugin_find(pid, rel, &prefs).ok()?;
    if found.is_dir {
        return None;
    }
    let remote = vfs_remote(dir, &found);
    let dest = cache_path_in(&cache_root(), &account, &remote.rel_path);
    if usable_copy(&dest, &remote) {
        return Some(dest);
    }
    if !thumb_size_ok(remote.size) || (dest.exists() && copy_edited(&dest)) {
        return None;
    }
    prune_cache_once();
    let fresh = dest.with_file_name(part_name());
    if let Some(parent) = fresh.parent() {
        std::fs::create_dir_all(parent).ok()?;
    }
    if crate::plugin_vfs::plugins().download(pid, &remote.rel_path, &fresh, &prefs).is_err()
        || verify_downloaded_regular_file(&fresh, Some(THUMB_MAX_BYTES)).is_err()
    {
        let _ = std::fs::remove_file(&fresh);
        return None;
    }
    match publish_copy(&fresh, &dest, false) {
        Ok(_) => Some(dest),
        Err(_) => {
            let _ = std::fs::remove_file(&fresh);
            None
        }
    }
}

fn plugin_fetch(job: &Job, key: &str, pid: &str, rel: &str) -> Result<PathBuf, String> {
    let account = canonical(key);
    let prefs = plugin_prefs();
    let (dir, _name) = folderfox_cloud::split_rel(rel.trim_matches('/'));
    let found = plugin_find(pid, rel, &prefs)?;
    if found.is_dir {
        return Err(tr("Это папка").into());
    }
    let remote = vfs_remote(dir, &found);
    *job.current.lock().unwrap_or_else(|e| e.into_inner()) = found.name.clone();
    job.total_bytes.store(remote.size, Ordering::Relaxed);
    job.total_files.store(1, Ordering::Relaxed);
    let dest = cache_path_in(&cache_root(), &account, &remote.rel_path);
    if usable_copy(&dest, &remote) {
        job.done_bytes.store(remote.size, Ordering::Relaxed);
        return Ok(dest);
    }
    prune_cache_once();
    let fresh = dest.with_file_name(part_name());
    if let Some(parent) = fresh.parent() {
        std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    }
    let got = match crate::plugin_vfs::plugins().download(pid, &remote.rel_path, &fresh, &prefs)
        .and_then(|()| verify_downloaded_regular_file(&fresh, None))
    {
        Ok(got) => got,
        Err(e) => {
            let _ = std::fs::remove_file(&fresh);
            return Err(describe_err(&e));
        }
    };
    if !size_matches(got, remote.size) {
        let _ = std::fs::remove_file(&fresh);
        return Err(trf("«{}»: скачано {} байт вместо {}", &[&found.name, &got, &remote.size]));
    }
    let kept = match publish_copy(&fresh, &dest, true) {
        Ok(kept) => kept,
        Err(e) => {
            let _ = std::fs::remove_file(&fresh);
            return Err(describe_err(&e));
        }
    };
    job.done_bytes.store(got, Ordering::Relaxed);
    job.done_files.fetch_add(1, Ordering::Relaxed);
    if let Some(kept) = kept {
        *job.error.lock().unwrap_or_else(|e| e.into_inner()) =
            Some(trf("Правки «{}» не попали в облако, они сохранены в файле {}", &[&found.name, &kept.display()]));
    }
    Ok(dest)
}

/// Downloads the file at `path` into the cache (unless a fresh copy is there)
/// and returns the local path, a read-only file. A copy the user edited is
/// kept next to it, which the job tells. Sets the job's total and name. Blocks.
pub fn run_fetch(job: &Job, path: &Path) -> Result<PathBuf, String> {
    let (key, rel) = parse(path).ok_or_else(|| tr("Некорректный адрес облака").to_string())?;
    if let Some(pid) = plugin_vfs_for(&key) {
        return plugin_fetch(job, &key, &pid, &rel);
    }
    let prof = profile(&key)?;
    let entry = resolve_entry(&prof, &rel)?;
    if entry.is_dir {
        return Err(tr("Это папка").into());
    }
    *job.current.lock().unwrap_or_else(|e| e.into_inner()) = entry.name.clone();
    job.total_bytes.store(entry.size, Ordering::Relaxed);
    job.total_files.store(1, Ordering::Relaxed);
    let dest = entry_cache_path(&cache_root(), &prof.id, &entry);
    if usable_copy(&dest, &entry) {
        job.done_bytes.store(entry.size, Ordering::Relaxed);
        return Ok(dest);
    }
    prune_cache_once();
    let kept = download_to_cache(&prof, &entry, &dest, true, None, &JobProgress(job)).map_err(|e| describe_err(&e))?;
    job.done_files.fetch_add(1, Ordering::Relaxed);
    if let Some(kept) = kept {
        // The file opens all the same; the message stays in the panel.
        *job.error.lock().unwrap_or_else(|e| e.into_inner()) =
            Some(trf("Правки «{}» не попали в облако, они сохранены в файле {}", &[&entry.name, &kept.display()]));
    }
    Ok(dest)
}

/// Whether a sibling cached copy still owns this `.stamp` note.
fn stamp_has_copy(stamp: &Path) -> bool {
    let Some(dir) = stamp.parent() else { return false };
    let Ok(items) = std::fs::read_dir(dir) else { return false };
    items.flatten().any(|item| {
        let name = item.file_name();
        let name = name.to_string_lossy();
        if is_stamp(&name) || !item.file_type().is_ok_and(|t| t.is_file()) {
            return false;
        }
        let p = item.path();
        stamp_path(&p) == stamp || legacy_stamp_path(&p) == stamp
    })
}

/// Removes cached files not touched for a week (once per run, in the
/// background). Edited copies stay.
fn prune_cache_once() {
    static DONE: AtomicBool = AtomicBool::new(false);
    if DONE.swap(true, Ordering::Relaxed) {
        return;
    }
    std::thread::spawn(|| prune_cache(&cache_root(), Duration::from_secs(7 * 24 * 3600)));
}

pub(super) fn prune_cache(root: &Path, limit: Duration) {
    // Downloads of this run have the time of the server already.
    let running = format!(".folderfox-cloud-{}-", std::process::id());
    fn walk(dir: &Path, limit: Duration, opened: bool, running: &str) {
        let Ok(items) = std::fs::read_dir(dir) else { return };
        let old = |p: &Path| {
            let time = std::fs::symlink_metadata(p).and_then(|m| m.modified()).ok();
            time.and_then(|t| t.elapsed().ok()).is_some_and(|age| age > limit)
        };
        for item in items.flatten() {
            let p = item.path();
            let name = item.file_name().to_string_lossy().into_owned();
            match item.file_type() {
                Ok(t) if t.is_dir() => {
                    // Previews and halves of a transfer: no program gets them.
                    let ours = matches!(name.as_str(), ".thumbs" | ".tmp");
                    walk(&p, limit, opened && !ours, running);
                    let _ = std::fs::remove_dir(&p);
                }
                Ok(_) if !old(&p) || name.starts_with(running) => {}
                Ok(_) if !opened || name.ends_with(".part") => {
                    let _ = std::fs::remove_file(&p);
                }
                // The note goes with its file; an old note whose copy is
                // gone is cleaned up too.
                Ok(_) if is_stamp(&name) => {
                    if old(&p) && !stamp_has_copy(&p) {
                        let _ = std::fs::remove_file(&p);
                    }
                }
                Ok(_) if name.contains(EDITS_MARK) => {}
                // The file has the time of the server, the note that of the
                // last use.
                Ok(_) => {
                    let stamp = existing_stamp_path(&p);
                    if stamp.is_none_or(|s| old(&s)) {
                        discard_copy(&p);
                    }
                }
                Err(_) => {}
            }
        }
    }
    walk(root, limit, true, &running);
}

// -------------------------------------------------------------- thumbnails

/// Files larger than this are never downloaded just to draw a thumbnail.
pub const THUMB_MAX_BYTES: u64 = 20 << 20;
/// At most this many thumbnail downloads run at the same time.
const THUMB_PARALLEL: usize = 6;

/// Whether a file of `size` bytes may be fetched for a thumbnail (an unknown
/// size, 0, is refused: it could be anything).
pub fn thumb_size_ok(size: u64) -> bool {
    size > 0 && size <= THUMB_MAX_BYTES
}

/// A counting gate: `enter` blocks while `limit` holders are inside.
pub(super) struct Gate {
    pub(super) inside: Mutex<usize>,
    freed: std::sync::Condvar,
    limit: usize,
}

pub(super) struct GateGuard<'a>(&'a Gate);

impl Gate {
    pub(super) const fn new(limit: usize) -> Gate {
        Gate { inside: Mutex::new(0), freed: std::sync::Condvar::new(), limit }
    }

    pub(super) fn enter(&self) -> GateGuard<'_> {
        let mut n = self.inside.lock().unwrap_or_else(|e| e.into_inner());
        while *n >= self.limit {
            n = self.freed.wait(n).unwrap_or_else(|e| e.into_inner());
        }
        *n += 1;
        GateGuard(self)
    }
}

impl Drop for GateGuard<'_> {
    fn drop(&mut self) {
        *self.0.inside.lock().unwrap_or_else(|e| e.into_inner()) -= 1;
        self.0.freed.notify_one();
    }
}

static THUMB_GATE: Gate = Gate::new(THUMB_PARALLEL);

/// A local file to draw the thumbnail of the cloud image at `path` from:
/// Immich = the server's small preview, other services = the file itself
/// (only up to [`THUMB_MAX_BYTES`]), kept in the cache cloud files are opened
/// from, so opening it later reuses the copy. None on any failure. Blocks;
/// at most six run at once.
pub fn thumbnail_source(path: &Path) -> Option<PathBuf> {
    let (key, rel) = parse(path)?;
    let _slot = THUMB_GATE.enter();
    if let Some(pid) = plugin_vfs_for(&key) {
        return plugin_thumbnail_source(&key, &pid, &rel);
    }
    let prof = profile(&key).ok()?;
    let entry = resolve_entry(&prof, &rel).ok()?;
    if entry.is_dir {
        return None;
    }
    if prof.kind == CloudKind::Immich {
        let dest = entry_cache_path(&cache_root().join(".thumbs"), &prof.id, &entry);
        if std::fs::metadata(&dest).is_ok_and(|m| m.len() > 0) {
            return Some(dest);
        }
        let part = dest.with_file_name(part_name());
        if let Some(dir) = dest.parent() {
            std::fs::create_dir_all(dir).ok()?;
        }
        let done = folderfox_cloud::download_thumbnail(&prof, &entry, &part).is_ok()
            && std::fs::metadata(&part).is_ok_and(|m| m.len() > 0)
            && std::fs::rename(&part, &dest).is_ok();
        if !done {
            let _ = std::fs::remove_file(&part);
            return None;
        }
        return Some(dest);
    }
    let dest = entry_cache_path(&cache_root(), &prof.id, &entry);
    if usable_copy(&dest, &entry) {
        return Some(dest);
    }
    // No picture is worth moving the user's edits.
    if !thumb_size_ok(entry.size) || (dest.exists() && copy_edited(&dest)) {
        return None;
    }
    prune_cache_once();
    download_to_cache(&prof, &entry, &dest, false, Some(THUMB_MAX_BYTES), &folderfox_cloud::NoProgress).ok()?;
    Some(dest)
}

// ---------------------------------------------------------------- progress
