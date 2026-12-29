//! The Recycle Bin as a folder: `trash:///` is listed, restored from and
//! deleted from like any other place in a tab.

use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant, SystemTime};

use crate::fs::Entry;
use crate::i18n::tr;
use crate::ops::{FileOp, Job, JobKind, run_task_job};

/// The Recycle Bin location.
pub const URI: &str = "trash:///";

/// Indicator cache: whether the bin holds at least one item, refreshed off the
/// UI thread every few seconds.
static NON_EMPTY: AtomicBool = AtomicBool::new(false);
static CHECKING: AtomicBool = AtomicBool::new(false);
/// Bumped by [`reset_non_empty_cache`]; an in-flight probe only commits its
/// result when the generation it started with is still current.
static CACHE_GEN: AtomicU64 = AtomicU64::new(0);
static LAST_CHECK: OnceLock<Mutex<Option<Instant>>> = OnceLock::new();
const NON_EMPTY_RECHECK: Duration = Duration::from_secs(3);

/// Resets `CHECKING` even if the probe panics.
struct CheckingGuard;

impl Drop for CheckingGuard {
    fn drop(&mut self) {
        CHECKING.store(false, Ordering::Release);
    }
}

#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
fn dir_has_entry(dir: &Path) -> bool {
    let Ok(mut rd) = std::fs::read_dir(dir) else { return false };
    rd.next().is_some()
}

#[cfg(target_os = "linux")]
fn probe_non_empty() -> bool {
    crate::linux_ext::trash_roots().iter().any(|root| dir_has_entry(&root.join("files")))
}

#[cfg(windows)]
fn probe_non_empty() -> bool {
    folderfox_win::recycle::summary().items > 0
}

#[cfg(target_os = "macos")]
fn macos_trash_dir() -> Option<PathBuf> {
    dirs::home_dir().map(|h| h.join(".Trash"))
}

#[cfg(any(target_os = "macos", test))]
fn is_macos_ignored_trash_entry(name: &std::ffi::OsStr) -> bool {
    name == ".DS_Store"
}

#[cfg(any(target_os = "macos", test))]
fn macos_dir_has_visible_entry(dir: &Path) -> bool {
    let Ok(rd) = std::fs::read_dir(dir) else { return false };
    rd.flatten().any(|e| !is_macos_ignored_trash_entry(&e.file_name()))
}

#[cfg(target_os = "macos")]
fn probe_non_empty() -> bool {
    macos_trash_dir().is_some_and(|dir| macos_dir_has_visible_entry(&dir))
}

#[cfg(all(not(windows), not(target_os = "linux"), not(target_os = "macos")))]
fn probe_non_empty() -> bool {
    false
}

/// Last known state of the Recycle Bin (never touches the disk).
pub fn cached_non_empty() -> bool {
    NON_EMPTY.load(Ordering::Relaxed)
}

/// Forgets the cached indicator (e.g. after emptying the bin).
pub fn reset_non_empty_cache() {
    CACHE_GEN.fetch_add(1, Ordering::AcqRel);
    NON_EMPTY.store(false, Ordering::Relaxed);
    if let Some(last) = LAST_CHECK.get() {
        *last.lock().unwrap_or_else(|e| e.into_inner()) = None;
    }
}

/// Starts a background check of whether the Recycle Bin is non-empty, at most
/// once every few seconds; never blocks the caller.
pub fn refresh_non_empty_async() {
    let now = Instant::now();
    let last = LAST_CHECK.get_or_init(|| Mutex::new(None));
    {
        let mut guard = last.lock().unwrap_or_else(|e| e.into_inner());
        if guard.is_some_and(|t| now.duration_since(t) < NON_EMPTY_RECHECK) {
            return;
        }
        if CHECKING.load(Ordering::Acquire) {
            return;
        }
        CHECKING.store(true, Ordering::Release);
        *guard = Some(now);
    }
    let generation = CACHE_GEN.load(Ordering::Acquire);
    let spawned = std::thread::Builder::new()
        .name("folderfox-trash-check".into())
        .spawn(move || {
            let _checking = CheckingGuard;
            let non_empty = probe_non_empty();
            if CACHE_GEN.load(Ordering::Acquire) == generation {
                NON_EMPTY.store(non_empty, Ordering::Release);
            }
        });
    if spawned.is_err() {
        CHECKING.store(false, Ordering::Release);
    }
}

pub fn is_trash(path: &Path) -> bool {
    path.to_str().is_some_and(|s| s.strip_prefix("trash:").is_some_and(|rest| rest.chars().all(|c| c == '/')))
}

/// Opens the user's Trash folder in Finder. macOS has no in-app trash
/// management, so this is the safe place to show its contents.
#[cfg(target_os = "macos")]
#[allow(dead_code)]
pub fn open_finder_trash() -> Result<(), String> {
    let home = dirs::home_dir().ok_or_else(|| tr("Недопустимый путь").to_string())?;
    crate::macos::open(&[], &[home.join(".Trash")])
}

type Done = futures::channel::oneshot::Receiver<Result<(), String>>;

/// One deleted item. `stored` is where it lies now.
pub struct Item {
    pub name: String,
    pub stored: PathBuf,
    pub original_dir: String,
    pub size: u64,
    pub is_dir: bool,
    pub deleted: Option<SystemTime>,
    #[cfg(windows)]
    raw: folderfox_win::recycle::BinItem,
    #[cfg(target_os = "linux")]
    raw: crate::linux_ext::TrashItem,
}

/// True for a single valid Windows path component (no separators, `.`/`..`,
/// forbidden characters, control characters or trailing space/dot).
#[cfg_attr(not(windows), allow(dead_code))]
fn valid_restore_component(seg: &str) -> bool {
    !seg.is_empty()
        && seg != "."
        && seg != ".."
        && !seg.chars().any(|c| c.is_control() || matches!(c, '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*'))
        && !seg.ends_with([' ', '.'])
}

/// True for an absolute drive path (`X:\...`) that is safe as a restore
/// target: no `.`/`..` segments, forward slashes or illegal characters.
#[cfg_attr(not(windows), allow(dead_code))]
fn valid_windows_restore_path(path: &str) -> bool {
    let b = path.as_bytes();
    if b.len() < 4 || !b[0].is_ascii_alphabetic() || b[1] != b':' || b[2] != b'\\' {
        return false;
    }
    let rest = &path[3..];
    !rest.is_empty() && rest.split('\\').all(valid_restore_component)
}

/// What a `$I` file of the Windows Recycle Bin says: size, time of deletion
/// (FILETIME) and the full original path.
#[cfg_attr(not(windows), allow(dead_code))]
fn parse_info(bytes: &[u8]) -> Option<(u64, u64, String)> {
    let num = |at: usize| Some(u64::from_le_bytes(bytes.get(at..at + 8)?.try_into().ok()?));
    // Version 1 (Vista to 8) has a fixed 260 character path, version 2 a length.
    let text = match num(0)? {
        1 => bytes.get(24..)?,
        2 => bytes.get(28..)?,
        _ => return None,
    };
    let chars: Vec<u16> =
        text.chunks_exact(2).map(|c| u16::from_le_bytes([c[0], c[1]])).take_while(|c| *c != 0).collect();
    let path = String::from_utf16_lossy(&chars);
    (valid_windows_restore_path(&path)).then_some((num(8)?, num(16)?, path))
}

#[cfg(windows)]
pub fn items() -> Result<Vec<Item>, String> {
    let list = folderfox_win::recycle::list_items()?;
    Ok(list
        .into_iter()
        .map(|mut raw| {
            let mut deleted = None;
            let info = raw
                .bin_path
                .file_name()
                .and_then(|n| n.to_str())
                .and_then(|n| n.strip_prefix("$R"))
                .map(|rest| raw.bin_path.with_file_name(format!("$I{rest}")))
                .and_then(|p| std::fs::read(p).ok());
            if let Some((size, time, path)) = info.as_deref().and_then(parse_info) {
                raw.size = size;
                deleted = crate::fs::filetime_to_system(time);
                // The shell's name may lack the extension (an Explorer option).
                if let Some((dir, name)) = path.rsplit_once('\\') {
                    raw.name = name.to_string();
                    raw.original_dir = if dir.ends_with(':') { format!("{dir}\\") } else { dir.to_string() };
                }
            }
            Item {
                name: raw.name.clone(),
                stored: raw.bin_path.clone(),
                original_dir: raw.original_dir.clone(),
                size: raw.size,
                is_dir: raw.is_dir,
                deleted,
                raw,
            }
        })
        .collect())
}

#[cfg(target_os = "linux")]
pub fn items() -> Result<Vec<Item>, String> {
    Ok(crate::linux_ext::list_trash()?
        .0
        .into_iter()
        .map(|raw| Item {
            name: raw.name.clone(),
            stored: raw.trash_file.clone(),
            original_dir: raw.original_dir.clone(),
            size: raw.size,
            is_dir: raw.is_dir,
            // The info file is written at the moment of deletion.
            deleted: std::fs::metadata(&raw.info_file).and_then(|m| m.modified()).ok(),
            raw,
        })
        .collect())
}

#[cfg(any(target_os = "macos", test))]
struct MacTrashItem {
    name: String,
    stored: PathBuf,
    size: u64,
    is_dir: bool,
    deleted: Option<SystemTime>,
}

#[cfg(any(target_os = "macos", test))]
fn macos_list_entries(dir: &Path) -> Result<Vec<MacTrashItem>, String> {
    let rd = std::fs::read_dir(dir).map_err(|e| e.to_string())?;
    let mut out = Vec::new();
    for entry in rd.flatten() {
        let fname = entry.file_name();
        if is_macos_ignored_trash_entry(&fname) {
            continue;
        }
        let path = entry.path();
        let meta = std::fs::symlink_metadata(&path).ok();
        let is_dir = meta.as_ref().is_some_and(|m| m.is_dir());
        let size = if is_dir { 0 } else { meta.as_ref().map_or(0, |m| m.len()) };
        let deleted = meta.as_ref().and_then(|m| m.modified().ok());
        out.push(MacTrashItem {
            name: fname.to_string_lossy().into_owned(),
            stored: path,
            size,
            is_dir,
            deleted,
        });
    }
    Ok(out)
}

#[cfg(target_os = "macos")]
pub fn items() -> Result<Vec<Item>, String> {
    let dir = macos_trash_dir().ok_or_else(|| tr("Недопустимый путь").to_string())?;
    Ok(macos_list_entries(&dir)?
        .into_iter()
        .map(|raw| Item {
            name: raw.name,
            stored: raw.stored,
            // macOS ~/.Trash does not store .trashinfo original paths.
            original_dir: String::new(),
            size: raw.size,
            is_dir: raw.is_dir,
            deleted: raw.deleted,
        })
        .collect())
}

#[cfg(all(not(windows), not(target_os = "linux"), not(target_os = "macos")))]
pub(crate) fn management_error() -> String {
    std::io::Error::from(std::io::ErrorKind::Unsupported).to_string()
}

#[cfg(all(not(windows), not(target_os = "linux"), not(target_os = "macos")))]
pub fn items() -> Result<Vec<Item>, String> {
    Err(management_error())
}

/// The bin as a listing: names and folders as they were, the date is the date
/// of deletion, the size counts folders too.
pub fn list() -> io::Result<Vec<Entry>> {
    Ok(items().map_err(io::Error::other)?.into_iter().map(entry).collect())
}

fn entry(item: Item) -> Entry {
    let mut e = Entry::new(item.name, item.is_dir, false, item.size, item.deleted);
    e.set_dir(PathBuf::from(item.original_dir));
    e.set_full(Some(item.stored));
    e
}

/// A cheap summary of the Recycle Bin used to notice changes made outside
/// FolderFox: item count, newest deletion time and an order-independent hash
/// of stored names and deletion times.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Signature {
    count: usize,
    newest: Option<SystemTime>,
    names: u64,
}

fn time_key(time: Option<SystemTime>) -> (u64, u32, bool) {
    match time {
        Some(t) => match t.duration_since(std::time::UNIX_EPOCH) {
            Ok(d) => (d.as_secs(), d.subsec_nanos(), false),
            Err(e) => (e.duration().as_secs(), e.duration().subsec_nanos(), true),
        },
        None => (0, 0, false),
    }
}

fn item_hash(name: &str, deleted: Option<SystemTime>) -> u64 {
    use std::hash::{Hash as _, Hasher as _};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    name.hash(&mut h);
    time_key(deleted).hash(&mut h);
    h.finish()
}

fn signature_of_pairs<I>(pairs: I) -> Signature
where
    I: IntoIterator<Item = (String, Option<SystemTime>)>,
{
    let (mut count, mut newest, mut names) = (0usize, None, 0u64);
    for (name, deleted) in pairs {
        count += 1;
        if let Some(t) = deleted {
            newest = Some(newest.map_or(t, |n: SystemTime| n.max(t)));
        }
        names = names.wrapping_add(item_hash(&name, deleted));
    }
    Signature { count, newest, names }
}

/// Signature built from a listing's entries (the same values `signature` reads).
pub fn signature_of_entries(entries: &[Entry]) -> Signature {
    signature_of_pairs(entries.iter().map(|e| {
        let name = e
            .full()
            .and_then(|p| p.file_name())
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| e.name.clone());
        (name, e.modified)
    }))
}

/// Reads the Recycle Bin's signature on a worker thread. Linux scans the
/// FreeDesktop trash folders; Windows uses the shell recycle-bin list.
#[cfg(target_os = "linux")]
pub fn signature() -> Option<Signature> {
    let mut pairs = Vec::new();
    for root in crate::linux_ext::trash_roots() {
        let files = root.join("files");
        let info_dir = root.join("info");
        let Ok(rd) = std::fs::read_dir(&files) else { continue };
        for e in rd.flatten() {
            let fname = e.file_name();
            let name = fname.to_string_lossy().into_owned();
            let info = info_dir.join(format!("{name}.trashinfo"));
            let deleted = std::fs::metadata(&info).and_then(|m| m.modified()).ok();
            pairs.push((name, deleted));
        }
    }
    Some(signature_of_pairs(pairs))
}

#[cfg(windows)]
pub fn signature() -> Option<Signature> {
    let items = items().ok()?;
    Some(signature_of_pairs(items.into_iter().map(|i| {
        let name = i
            .stored
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or(i.name);
        (name, i.deleted)
    })))
}

#[cfg(any(target_os = "macos", test))]
fn macos_signature_dir(dir: &Path) -> Option<Signature> {
    let rd = std::fs::read_dir(dir).ok()?;
    let mut pairs = Vec::new();
    for entry in rd.flatten() {
        let fname = entry.file_name();
        if is_macos_ignored_trash_entry(&fname) {
            continue;
        }
        let deleted = std::fs::symlink_metadata(entry.path()).and_then(|m| m.modified()).ok();
        pairs.push((fname.to_string_lossy().into_owned(), deleted));
    }
    Some(signature_of_pairs(pairs))
}

#[cfg(target_os = "macos")]
pub fn signature() -> Option<Signature> {
    macos_trash_dir().and_then(|dir| macos_signature_dir(&dir))
}

#[cfg(all(not(windows), not(target_os = "linux"), not(target_os = "macos")))]
pub fn signature() -> Option<Signature> {
    None
}

/// The items stored at `paths`; anything that is not in the bin is dropped.
fn find(paths: &[PathBuf]) -> Result<Vec<Item>, String> {
    Ok(items()?.into_iter().filter(|i| paths.contains(&i.stored)).collect())
}

fn step(job: &Job, item: &Item, n: usize) {
    use std::sync::atomic::Ordering::Relaxed;
    *job.current.lock().unwrap_or_else(|e| e.into_inner()) = item.name.clone();
    job.done_files.store(n as u64, Relaxed);
}

/// Puts the items stored at `paths` back where they were, as a job.
pub fn restore(paths: Vec<PathBuf>) -> Done {
    restore_found(move || find(&paths))
}

/// Takes back a deletion: the items that were at `paths` and were deleted
/// after `since`.
pub fn undelete(paths: Vec<PathBuf>, since: SystemTime) -> Done {
    restore_found(move || {
        let found = latest(items()?, &paths, since);
        if found.len() < paths.len() { Err(tr("Не всё нашлось в корзине, ничего не возвращено").into()) } else { Ok(found) }
    })
}

/// For every path its item deleted last, if that was after `since`.
fn latest(items: Vec<Item>, paths: &[PathBuf], since: SystemTime) -> Vec<Item> {
    // Some file systems keep times to two seconds.
    let since = since.checked_sub(std::time::Duration::from_secs(2)).unwrap_or(since);
    let mut items: Vec<Item> = items.into_iter().filter(|i| i.deleted.is_some_and(|d| d >= since)).collect();
    items.sort_by_key(|i| std::cmp::Reverse(i.deleted));
    paths
        .iter()
        .filter_map(|p| {
            let at = items.iter().position(|i| crate::util::path_eq(&Path::new(&i.original_dir).join(&i.name), p))?;
            Some(items.remove(at))
        })
        .collect()
}

fn restore_found(find: impl FnOnce() -> Result<Vec<Item>, String> + Send + 'static) -> Done {
    run_task_job(JobKind::Restore, FileOp::Move, PathBuf::from(URI), move |job| {
        let items = find()?;
        job.total_files.store(items.len() as u64, std::sync::atomic::Ordering::Relaxed);
        let (mut dirs, mut failed) = (Vec::new(), None);
        for (n, item) in items.iter().enumerate() {
            if !job.proceed() {
                break;
            }
            step(job, item, n);
            match restore_one(item) {
                Ok(()) => dirs.push(PathBuf::from(&item.original_dir)),
                Err(e) => failed = Some(format!("{}: {e}", item.name)),
            }
            step(job, item, n + 1);
        }
        crate::ops::note_changed_dirs(dirs);
        failed.map_or(Ok(()), Err)
    })
}

fn restore_one(item: &Item) -> Result<(), String> {
    #[cfg(windows)]
    return folderfox_win::recycle::restore_item(&item.raw);
    #[cfg(target_os = "linux")]
    return crate::linux_ext::restore_trash_item(&item.raw);
    #[cfg(target_os = "macos")]
    {
        let _ = item;
        Err(tr("Восстановление из корзины macOS пока недоступно — откройте в Finder.").to_string())
    }
    #[cfg(all(not(windows), not(target_os = "linux"), not(target_os = "macos")))]
    {
        let _ = item;
        Err(management_error())
    }
}

/// Deletes the items for good, as a job.
pub fn delete(paths: Vec<PathBuf>) -> Done {
    run_task_job(JobKind::Delete, FileOp::DeletePermanently, PathBuf::from(URI), move |job| {
        *job.current.lock().unwrap_or_else(|e| e.into_inner()) = tr("подсчёт…").to_string();
        let items = find(&paths)?;
        let res = delete_items(&items, job);
        crate::ops::note_changed_dirs(vec![PathBuf::from(URI)]);
        res
    })
}

#[cfg(windows)]
fn delete_items(items: &[Item], job: &Job) -> Result<(), String> {
    crate::ops::delete_bin_items(job, items.iter().map(|i| &i.stored))
}

#[cfg(target_os = "linux")]
fn delete_items(items: &[Item], job: &Job) -> Result<(), String> {
    // Files first, so a cancelled run leaves the info of what remains.
    let roots: Vec<PathBuf> = items.iter().map(|i| i.raw.trash_file.clone()).collect();
    let res =
        crate::linux_ext::fast_delete_progress(&roots, &|| !job.proceed(), Some(&job.total_files), Some(&job.done_files));
    // What could not be deleted keeps its info and stays restorable.
    for i in items {
        if std::fs::symlink_metadata(&i.raw.trash_file).is_err_and(|e| e.kind() == std::io::ErrorKind::NotFound) {
            let _ = std::fs::remove_file(&i.raw.info_file);
        }
    }
    res
}

#[cfg(any(target_os = "macos", test))]
fn macos_delete_paths(trash_dir: &Path, paths: &[PathBuf], job: &Job) -> Result<(), String> {
    use std::sync::atomic::Ordering::Relaxed;
    let canon = std::fs::canonicalize(trash_dir).ok();
    job.total_files.store(paths.len() as u64, Relaxed);
    let mut first_err: Option<String> = None;
    for (n, path) in paths.iter().enumerate() {
        if !job.proceed() {
            break;
        }
        let name = path.file_name();
        let inside = path.parent().is_some_and(|p| p == trash_dir || canon.as_deref() == Some(p));
        let valid_name = name.is_some_and(|f| !is_macos_ignored_trash_entry(f) && f != "." && f != "..");
        if !inside || !valid_name {
            first_err.get_or_insert_with(|| format!("{}: {}", path.display(), tr("Недопустимый путь")));
            job.done_files.store((n + 1) as u64, Relaxed);
            continue;
        }
        if let Some(f) = name {
            *job.current.lock().unwrap_or_else(|e| e.into_inner()) = f.to_string_lossy().into_owned();
        }
        let res = match std::fs::symlink_metadata(path) {
            Ok(meta) if meta.file_type().is_dir() && !meta.file_type().is_symlink() => std::fs::remove_dir_all(path),
            Ok(_) => std::fs::remove_file(path),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
            Err(e) => Err(e),
        };
        if let Err(e) = res {
            first_err.get_or_insert_with(|| format!("{}: {e}", path.display()));
        }
        job.done_files.store((n + 1) as u64, Relaxed);
    }
    first_err.map_or(Ok(()), Err)
}

#[cfg(target_os = "macos")]
fn delete_items(items: &[Item], job: &Job) -> Result<(), String> {
    let dir = macos_trash_dir().ok_or_else(|| tr("Недопустимый путь").to_string())?;
    let paths: Vec<PathBuf> = items.iter().map(|i| i.stored.clone()).collect();
    macos_delete_paths(&dir, &paths, job)
}

#[cfg(target_os = "macos")]
pub(crate) fn macos_empty_trash_job(job: &Job) -> Result<(), String> {
    let dir = macos_trash_dir().ok_or_else(|| tr("Недопустимый путь").to_string())?;
    let paths: Vec<PathBuf> = macos_list_entries(&dir)?.into_iter().map(|i| i.stored).collect();
    macos_delete_paths(&dir, &paths, job)
}

#[cfg(all(not(windows), not(target_os = "linux"), not(target_os = "macos")))]
fn delete_items(_: &[Item], _: &Job) -> Result<(), String> {
    Err(management_error())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn macos_trash_helpers_skip_ds_store_and_delete_safely() {
        let dir = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        let trash = dir.path();
        std::fs::write(trash.join(".DS_Store"), b"meta").unwrap();
        assert!(!macos_dir_has_visible_entry(trash));
        assert!(macos_list_entries(trash).unwrap().is_empty());

        let file = trash.join("hello.txt");
        let folder = trash.join("sub");
        let outside_file = outside.path().join("keep.txt");
        std::fs::write(&file, b"abc").unwrap();
        std::fs::create_dir_all(&folder).unwrap();
        std::fs::write(folder.join("inner.txt"), b"123").unwrap();
        std::fs::write(&outside_file, b"safe").unwrap();

        assert!(macos_dir_has_visible_entry(trash));
        let listed = macos_list_entries(trash).unwrap();
        assert_eq!(listed.len(), 2);
        let file_entry = listed.iter().find(|i| i.name == "hello.txt").unwrap();
        assert_eq!(file_entry.stored, file);
        assert_eq!(file_entry.size, 3);
        assert!(!file_entry.is_dir);
        assert!(file_entry.deleted.is_some());
        let dir_entry = listed.iter().find(|i| i.name == "sub").unwrap();
        assert!(dir_entry.is_dir);
        let sig1 = macos_signature_dir(trash).unwrap();
        assert_eq!(sig1.count, 2);

        let job = Job::for_cloud_test(FileOp::DeletePermanently, PathBuf::from(URI));
        let err = macos_delete_paths(trash, &[outside_file.clone()], &job);
        assert!(err.is_err());
        assert!(outside_file.exists(), "must refuse paths outside ~/.Trash");

        let res = macos_delete_paths(trash, &[file.clone(), folder.clone()], &job);
        assert!(res.is_ok(), "{res:?}");
        assert!(!file.exists() && !folder.exists());
        assert!(trash.join(".DS_Store").exists());
        assert!(!macos_dir_has_visible_entry(trash));
    }

    #[test]
    #[allow(clippy::disallowed_methods)]
    fn knows_the_bin() {
        assert!(is_trash(Path::new("trash:///")) && is_trash(Path::new("trash:")));
        assert!(!is_trash(Path::new("trash:///a")) && !is_trash(Path::new("/trash")));
    }

    #[test]
    fn signature_notices_external_changes() {
        let at = |s: u64| SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(s);
        let item = |name: &str, deleted: Option<SystemTime>| {
            let mut e = Entry::new(name.into(), false, false, 1, deleted);
            e.set_full(Some(PathBuf::from("/trash/files").join(name)));
            e
        };
        let base = signature_of_entries(&[item("a", Some(at(10)))]);
        assert_eq!(base, signature_of_entries(&[item("a", Some(at(10)))]));
        assert_ne!(base, signature_of_entries(&[item("a", Some(at(11)))]));
        assert_ne!(base, signature_of_entries(&[item("a", Some(at(10))), item("b", None)]));
        assert_ne!(base, signature_of_entries(&[item("b", Some(at(10)))]));
    }

    #[test]
    fn reads_the_info_file() {
        let path = "C:\\docs\\a.txt";
        let mut v2 = Vec::new();
        v2.extend(2u64.to_le_bytes());
        v2.extend(42u64.to_le_bytes());
        v2.extend(133_000_000_000_000_000u64.to_le_bytes());
        v2.extend((path.len() as u32 + 1).to_le_bytes());
        v2.extend(path.encode_utf16().chain([0]).flat_map(u16::to_le_bytes));
        assert_eq!(parse_info(&v2), Some((42, 133_000_000_000_000_000, path.to_string())));
        assert_eq!(parse_info(&v2[..20]), None);
        assert_eq!(parse_info(&[9; 64]), None);
        // A root-level file is valid too.
        assert!(valid_windows_restore_path("C:\\a.txt"));
        // Paths that could escape the restore folder or name an odd file are refused.
        for bad in [
            "C:\\docs\\..\\evil.txt",
            "C:\\docs\\.\\evil.txt",
            "C:/docs/a.txt",
            "C:docs\\a.txt",
            "\\server\\share\\a.txt",
            "C:\\docs\\a:b",
            "C:\\docs\\a<.txt",
            "C:\\docs\\a ",
            "C:\\docs\\a.",
            "C:\\docs\\\\a",
            "C:\\docs\\a\\",
            "C:\\docs\\a\t",
        ] {
            assert!(!valid_windows_restore_path(bad), "{bad:?}");
            let mut v = Vec::new();
            v.extend(2u64.to_le_bytes());
            v.extend(1u64.to_le_bytes());
            v.extend(2u64.to_le_bytes());
            v.extend((bad.len() as u32 + 1).to_le_bytes());
            v.extend(bad.encode_utf16().chain([0]).flat_map(u16::to_le_bytes));
            assert_eq!(parse_info(&v), None, "{bad:?}");
        }
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn an_undo_takes_the_last_deletion() {
        let at = |s: u64| SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(s);
        let item = |name: &str, stored: &str, deleted: u64| Item {
            name: name.into(),
            stored: stored.into(),
            original_dir: "/docs".into(),
            size: 1,
            is_dir: false,
            deleted: Some(at(deleted)),
            raw: crate::linux_ext::TrashItem {
                name: name.into(),
                trash_file: stored.into(),
                info_file: PathBuf::new(),
                original_dir: "/docs".into(),
                size: 1,
                is_dir: false,
            },
        };
        let items = || vec![item("a", "/t/a", 50), item("a", "/t/a.2", 200), item("b", "/t/b", 50), item("c", "/t/c", 201)];
        let found = |p: &str| latest(items(), &[p.into()], at(100)).into_iter().map(|i| i.stored).collect::<Vec<_>>();
        assert_eq!(found("/docs/a"), [PathBuf::from("/t/a.2")]);
        // An older deletion of the same name is another file.
        assert!(found("/docs/b").is_empty() && found("/other/c").is_empty());
    }

    #[test]
    fn items_with_one_name_stay_apart() {
        let make = |stored: &str| {
            let mut e = Entry::new("a.txt".into(), false, false, 1, None);
            e.set_dir(PathBuf::from("/docs"));
            e.set_full(Some(PathBuf::from(stored)));
            e
        };
        assert_ne!(make("/t/files/a.txt").key(), make("/t/files/a.txt.2").key());
    }

    #[test]
    fn notices_non_empty_trash_roots() {
        let dir = std::env::temp_dir().join(format!("folderfox-trash-probe-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let files = dir.join("files");
        std::fs::create_dir_all(&files).unwrap();
        assert!(!dir_has_entry(&files));
        std::fs::write(files.join("a.txt"), b"x").unwrap();
        assert!(dir_has_entry(&files));
        assert!(!dir_has_entry(&dir.join("missing")));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
