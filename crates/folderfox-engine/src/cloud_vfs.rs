//! Cloud accounts (Nextcloud/WebDAV, Immich, Cloudreve, FTP) as folders of the
//! normal file pane.
//!
//! A location is `cloud://<account-id>/<path>` (the account may also be typed
//! by its name). Listings, downloads, uploads, deletes, renames and new
//! folders run through `folderfox-cloud` and always block: call them off the UI
//! thread. Copy/move between a cloud and a local folder (or two clouds) runs
//! as a job of the progress panel (`run_transfer`); opening a file downloads
//! it to a cache folder first (`run_fetch`).
//!
//! Never join cloud paths with `Path::join` (Windows would insert a
//! backslash): use [`join`] / [`make`].

use std::collections::{HashMap, HashSet};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use folderfox_cloud::{CloudKind, CloudProfile, Op, Progress, RemoteEntry};

use crate::fs::Entry;
use crate::i18n::{tr, trf};
use crate::ops::{Conflict, FileOp, Job};

const PREFIX: &str = "cloud://";

// ------------------------------------------------------------------ paths

/// True for a `cloud://` location.
pub fn is_cloud(path: &Path) -> bool {
    path.to_str().is_some_and(|s| s.starts_with(PREFIX))
}

/// `(account, path inside the account)`; the account is an id or a name.
/// Only `/` separates: on a server `\` is an ordinary character of a name, and
/// reading `a\b` as `a/b` would delete or move another file.
pub fn parse(path: &Path) -> Option<(String, String)> {
    let (account, rel) = folderfox_cloud::parse_uri(path.to_str()?)?;
    Some((account.to_string(), rel.to_string()))
}

/// The location of `rel` inside `account` (no trailing slash).
pub fn make(account: &str, rel: &str) -> PathBuf {
    PathBuf::from(folderfox_cloud::make_uri(account, rel).trim_end_matches('/'))
}

/// The start of an account.
pub fn root_of(account: &str) -> PathBuf {
    make(account, "")
}

/// `name` inside the folder `base`.
#[allow(dead_code)]
pub fn join(base: &Path, name: &str) -> PathBuf {
    match parse(base) {
        Some((acc, rel)) => make(&acc, &if rel.is_empty() { name.to_string() } else { format!("{rel}/{name}") }),
        None => base.to_path_buf(),
    }
}

/// The folder above; none for the start of an account.
pub fn parent(path: &Path) -> Option<PathBuf> {
    let (acc, rel) = parse(path)?;
    (!rel.is_empty()).then(|| make(&acc, folderfox_cloud::split_rel(&rel).0))
}

/// Breadcrumb parts: the account label, then every folder level.
pub fn crumbs_with(path: &Path, root_label: &str) -> Vec<(String, PathBuf)> {
    let Some((acc, rel)) = parse(path) else { return Vec::new() };
    let mut out = vec![(root_label.to_string(), root_of(&acc))];
    let mut cur = String::new();
    for seg in rel.split('/').filter(|s| !s.is_empty()) {
        if !cur.is_empty() {
            cur.push('/');
        }
        cur.push_str(seg);
        out.push((seg.to_string(), make(&acc, &cur)));
    }
    out
}

pub fn crumbs(path: &Path) -> Vec<(String, PathBuf)> {
    let label = parse(path).map(|(a, _)| account_label(&a)).unwrap_or_default();
    crumbs_with(path, &label)
}

/// Tab/title text: the account name at the start, else the last segment.
pub fn display_name(path: &Path) -> String {
    match parse(path) {
        Some((acc, rel)) if rel.is_empty() => account_label(&acc),
        Some((_, rel)) => folderfox_cloud::split_rel(&rel).1.to_string(),
        None => String::new(),
    }
}

// --------------------------------------------------------------- accounts

static DIRTY_REV: AtomicU64 = AtomicU64::new(0);
static GLOBAL_DIRTY_REV: AtomicU64 = AtomicU64::new(0);
/// Last dirty revision of each account (canonical account id).
static DIRTY_ACCOUNTS: Mutex<Vec<(String, u64)>> = Mutex::new(Vec::new());

/// Something in one cloud account changed. Only that account's cached
/// listings are dropped; unrelated cloud panes keep their caches.
pub fn mark_dirty_accounts(accounts: &[String]) {
    if accounts.is_empty() {
        mark_dirty();
        return;
    }
    let normalized: Vec<String> = accounts.iter().map(|a| canonical(a)).collect();
    let affected: HashSet<&str> = normalized.iter().map(String::as_str).collect();
    LISTED.lock().unwrap_or_else(|e| e.into_inner())
        .retain(|(k, _, _)| !affected.contains(k.0.as_str()));
    // Keep `SEEN` intact: Immich relies on `seen_id` for ambiguous album names
    // and queued operations; `FRESH` + `resolve_by_id` already handle staleness.
    MEDIA.lock().unwrap_or_else(|e| e.into_inner())
        .retain(|(k, _)| !affected.contains(k.0.as_str()));
    let mut fresh = FRESH.lock().unwrap_or_else(|e| e.into_inner());
    if fresh.as_ref().is_some_and(|(k, _, _)| affected.contains(k.0.as_str())) {
        *fresh = None;
    }
    drop(fresh);
    let rev = DIRTY_REV.fetch_add(1, Ordering::Release) + 1;
    let mut g = DIRTY_ACCOUNTS.lock().unwrap_or_else(|e| e.into_inner());
    g.retain(|(acc, _)| !affected.contains(acc.as_str()));
    for account in normalized {
        g.push((account, rev));
    }
    // Keep the table bounded: old revisions are irrelevant once seen.
    if g.len() > 256 {
        let drop = g.len() - 256;
        g.drain(..drop);
    }
}

/// Something on any cloud changed: every cloud cache is dropped.
pub fn mark_dirty() {
    LISTED.lock().unwrap_or_else(|e| e.into_inner()).clear();
    MEDIA.lock().unwrap_or_else(|e| e.into_inner()).clear();
    *FRESH.lock().unwrap_or_else(|e| e.into_inner()) = None;
    let rev = DIRTY_REV.fetch_add(1, Ordering::Release) + 1;
    GLOBAL_DIRTY_REV.store(rev, Ordering::Release);
    DIRTY_ACCOUNTS.lock().unwrap_or_else(|e| e.into_inner()).clear();
}

/// Monotonic revision bumped by a cloud change. Each window tracks its own
/// seen revision so multiple windows all reload independently.
pub fn dirty_revision() -> u64 {
    DIRTY_REV.load(Ordering::Acquire)
}

/// Revision for one account, so a window can reload only panes of the
/// account that changed.
pub fn dirty_revision_for(account: &str) -> u64 {
    let id = canonical(account);
    let global = GLOBAL_DIRTY_REV.load(Ordering::Acquire);
    let per_account = DIRTY_ACCOUNTS
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .iter()
        .find(|(a, _)| a == &id)
        .map_or(0, |(_, rev)| *rev);
    per_account.max(global)
}

// ---------------------------------------------------------------- listing

type ListedKey = (String, String);
struct Listing {
    entries: Vec<RemoteEntry>,
    index: NameIndex,
}

static LISTED: Mutex<Vec<(ListedKey, Instant, Listing)>> = Mutex::new(Vec::new());
const LISTED_KEEP: usize = 24;
const LISTED_TTL: Duration = Duration::from_secs(120);

/// Remote ids of what the user was shown, per folder (no expiry: it records
/// what a path meant when it was listed). Immich names are numbered by
/// listing, so deletes and renames are checked against these ids.
struct SeenEntry {
    parent_id: Option<String>,
    first: usize,
    remote_id: Option<String>,
}

type NameIndex = std::sync::Arc<HashMap<String, SeenEntry>>;
type SeenDir = (ListedKey, NameIndex);
static SEEN: Mutex<Vec<SeenDir>> = Mutex::new(Vec::new());
const SEEN_KEEP: usize = 64;

fn remember_ids(key: &ListedKey, entries: &[RemoteEntry]) -> NameIndex {
    // Keep the first duplicate for both LISTED and SEEN so cached_entry() and
    // seen_id() always refer to the same item.
    let mut map = HashMap::with_capacity(entries.len());
    for (first, entry) in entries.iter().enumerate() {
        map.entry(entry.name.clone()).or_insert_with(|| SeenEntry {
            first,
            remote_id: entry.remote_id.clone(),
            parent_id: entry.parent_id.clone(),
        });
    }
    let index = std::sync::Arc::new(map);
    let mut g = SEEN.lock().unwrap_or_else(|e| e.into_inner());
    g.retain(|(k, _)| k != key);
    if g.len() >= SEEN_KEEP {
        g.remove(0);
    }
    g.push((key.clone(), index.clone()));
    index
}

/// The remote id the item at `rel` had when its folder was last listed.
fn seen_id(account: &str, rel: &str) -> Option<String> {
    seen_identity(account, rel).map(|pair| pair.0)
}

fn seen_identity(account: &str, rel: &str) -> Option<(String, Option<String>)> {
    let (dir, name) = folderfox_cloud::split_rel(rel);
    let g = SEEN.lock().unwrap_or_else(|e| e.into_inner());
    let (_, map) = g.iter().find(|(k, _)| k.0 == account && k.1 == dir)?;
    let seen = map.get(name)?;
    Some((seen.remote_id.clone()?, seen.parent_id.clone()))
}

/// The id of a destination folder as listed (Immich albums only).
fn dest_id(prof: &CloudProfile, rel: &str) -> Option<String> {
    if prof.kind == CloudKind::Immich { seen_id(&prof.id, rel.trim_matches('/')) } else { None }
}

type Media = std::sync::Arc<HashMap<String, folderfox_cloud::MediaInfo>>;
/// Shapes, lengths and times of the photos in the folders listed last.
static MEDIA: Mutex<Vec<(ListedKey, Media)>> = Mutex::new(Vec::new());
const MEDIA_KEEP: usize = 8;

fn remember_media(key: &ListedKey, entries: &[RemoteEntry]) {
    let map: HashMap<String, _> = entries.iter().filter_map(|e| Some((e.name.clone(), e.media?))).collect();
    if map.is_empty() {
        return;
    }
    let mut g = MEDIA.lock().unwrap_or_else(|e| e.into_inner());
    g.retain(|(k, _)| k != key);
    if g.len() >= MEDIA_KEEP {
        g.remove(0);
    }
    g.push((key.clone(), map.into()));
}

/// What the service told about the photos in the folder `dir`, by name, when
/// it was last listed. No network access.
pub fn media_of(dir: &Path) -> Option<Media> {
    let (acc, rel) = parse(dir)?;
    let rel = rel.trim_matches('/');
    let g = MEDIA.lock().unwrap_or_else(|e| e.into_inner());
    g.iter().find(|(k, _)| k.0 == acc && k.1 == rel).map(|(_, m)| m.clone())
}

/// Whether the service makes small previews itself, also of videos.
pub fn has_previews(path: &Path) -> bool {
    parse(path).and_then(|(acc, _)| account(&acc)).is_some_and(|a| a.kind == CloudKind::Immich)
}

fn remember(account: &str, dir_rel: &str, entries: &[RemoteEntry]) {
    let key = (account.to_string(), dir_rel.trim_matches('/').to_string());
    remember_media(&key, entries);
    let index = remember_ids(&key, entries);
    let mut g = LISTED.lock().unwrap_or_else(|e| e.into_inner());
    g.retain(|(k, _, _)| *k != key);
    if g.len() >= LISTED_KEEP {
        g.remove(0);
    }
    g.push((key, Instant::now(), Listing { entries: entries.to_vec(), index }));
}

fn cached_entry(account: &str, rel: &str) -> Option<RemoteEntry> {
    let (dir, name) = folderfox_cloud::split_rel(rel);
    let g = LISTED.lock().unwrap_or_else(|e| e.into_inner());
    let (_, at, list) = g.iter().find(|(k, _, _)| k.0 == account && k.1 == dir)?;
    if at.elapsed() > LISTED_TTL {
        return None;
    }
    list.entries.get(list.index.get(name)?.first).cloned()
}

/// The item at `rel`, from a recent listing or by listing its folder.
fn resolve_entry(prof: &CloudProfile, rel: &str) -> Result<RemoteEntry, String> {
    if prof.kind == CloudKind::Immich {
        return resolve_by_id(prof, rel);
    }
    if let Some(e) = cached_entry(&prof.id, rel) {
        return Ok(e);
    }
    let (dir, name) = folderfox_cloud::split_rel(rel);
    let list = folderfox_cloud::list(prof, dir)?;
    remember(&prof.id, dir, &list);
    list.into_iter().find(|e| e.name == name).ok_or_else(|| trf("Не найдено: {}", &[&name]))
}

// Share the immutable listing across thumbnail workers. Only the matching
// entry is copied, and its ID/name check runs outside the cache lock.
type FreshListing = Arc<Vec<RemoteEntry>>;
static FRESH: Mutex<Option<(ListedKey, Instant, FreshListing)>> = Mutex::new(None);

/// A listing no older than a few seconds (one read serves a batch of items).
fn fresh_list(prof: &CloudProfile, dir: &str) -> Result<FreshListing, String> {
    let key = (prof.id.clone(), dir.trim_matches('/').to_string());
    if let Some((k, at, list)) = FRESH.lock().unwrap_or_else(|e| e.into_inner()).as_ref()
        && *k == key
        && at.elapsed() < Duration::from_secs(5)
    {
        return Ok(Arc::clone(list));
    }
    let list = Arc::new(folderfox_cloud::list(prof, dir)?);
    *FRESH.lock().unwrap_or_else(|e| e.into_inner()) = Some((key, Instant::now(), Arc::clone(&list)));
    Ok(list)
}

/// Immich: the item the user saw at `rel`, found again by its remote id. An
/// item that was never listed, or that is no longer there under the same
/// name, is refused rather than guessed by name.
fn resolve_by_id(prof: &CloudProfile, rel: &str) -> Result<RemoteEntry, String> {
    let (dir, name) = folderfox_cloud::split_rel(rel);
    let (want, parent) = seen_identity(&prof.id, rel).ok_or_else(|| trf("«{}»: элемент не найден в списке, обновите папку", &[&name]))?;
    let list = fresh_list(prof, dir)?;
    pick_by_id(&list, name, &want, parent.as_deref()).ok_or_else(|| trf("«{}» изменился на сервере, обновите папку", &[&name]))
}

/// The entry with `id`, only if it still carries `name`.
fn pick_by_id(list: &[RemoteEntry], name: &str, id: &str, parent: Option<&str>) -> Option<RemoteEntry> {
    list.iter().find(|e| e.remote_id.as_deref() == Some(id) && e.parent_id.as_deref() == parent && e.name == name).cloned()
}

fn to_entry(account: &str, e: &RemoteEntry) -> Entry {
    let modified = e.modified_unix.filter(|&t| t > 0).map(|t| UNIX_EPOCH + Duration::from_secs(t as u64));
    let mut entry = Entry::new(e.name.clone(), e.is_dir, e.name.starts_with('.'), if e.is_dir { 0 } else { e.size }, modified);
    entry.set_full(Some(make(account, &e.rel_path)));
    entry
}

fn valid_plugin_entry_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 255
        && name != "."
        && name != ".."
        && !name.contains('\0')
        && !name.contains('/')
        && !name.contains('\\')
        && !name.chars().any(char::is_control)
}

/// Ensures a file written by a VFS plugin is a regular file (never a symlink)
/// and obeys an optional size cap.
fn verify_downloaded_regular_file(path: &Path, max_bytes: Option<u64>) -> Result<u64, String> {
    let meta = std::fs::symlink_metadata(path).map_err(|e| e.to_string())?;
    if !meta.is_file() {
        return Err(tr("Плагин вернул недопустимый файл").into());
    }
    if let Some(limit) = max_bytes
        && meta.len() > limit
    {
        return Err(tr("Файл превышает допустимый размер").into());
    }
    Ok(meta.len())
}

/// Lists a cloud folder for the pane. Blocks.
pub fn list(path: &Path) -> io::Result<Vec<Entry>> {
    let (key, rel) = parse(path).ok_or_else(|| io::Error::other(tr("Некорректный адрес облака")))?;
    if let Some(pid) = plugin_vfs_for(&key) {
        let prefs = plugin_prefs();
        let rel = rel.trim_matches('/');
        let entries = crate::plugin_vfs::plugins().list(&pid, rel, &prefs).map_err(|e| io::Error::other(describe_err(&e)))?;
        let account = canonical(&key);
        return Ok(entries
            .iter()
            .filter(|e| valid_plugin_entry_name(&e.name))
            .map(|e| vfs_to_entry(&account, rel, e))
            .collect());
    }
    let prof = profile(&key).map_err(io::Error::other)?;
    let entries = folderfox_cloud::list(&prof, &rel).map_err(|e| io::Error::other(describe_err(&e)))?;
    remember(&prof.id, &rel, &entries);
    Ok(entries.iter().map(|e| to_entry(&prof.id, e)).collect())
}

fn vfs_to_entry(account: &str, dir: &str, e: &folderfox_plugin::VfsEntry) -> Entry {
    let modified = e.modified.filter(|&t| t > 0).map(|t| UNIX_EPOCH + Duration::from_secs(t as u64));
    let rel_path = join_rel(dir, &e.name);
    let mut entry = Entry::new(e.name.clone(), e.is_dir, e.name.starts_with('.'), if e.is_dir { 0 } else { e.size }, modified);
    entry.set_full(Some(make(account, &rel_path)));
    entry
}

fn vfs_remote(dir: &str, e: &folderfox_plugin::VfsEntry) -> RemoteEntry {
    RemoteEntry {
        name: e.name.clone(),
        rel_path: join_rel(dir, &e.name),
        is_dir: e.is_dir,
        size: if e.is_dir { 0 } else { e.size },
        modified_unix: e.modified,
        remote_id: None,
        thumbnail_url: None,
        parent_id: None,
        media: None,
    }
}

fn plugin_find(pid: &str, rel: &str, prefs: &crate::plugin_vfs::Prefs) -> Result<folderfox_plugin::VfsEntry, String> {
    let rel = crate::plugin_vfs::normalize_remote_path(rel, false).map_err(|e| describe_err(&e))?;
    let (dir, name) = folderfox_cloud::split_rel(&rel);
    if name.is_empty() {
        return Err(tr("Это папка").into());
    }
    let list = crate::plugin_vfs::plugins().list(pid, dir, prefs).map_err(|e| describe_err(&e))?;
    list.into_iter().find(|e| e.name == name).ok_or_else(|| trf("Не найдено: {}", &[&name]))
}

// ----------------------------------------------------------------- cache

/// A file name part that is safe on every platform.
pub fn safe_segment(s: &str) -> String {
    let cleaned: String = s
        .chars()
        .map(|c| if c.is_control() || matches!(c, '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*') { '_' } else { c })
        .collect();
    let cleaned = cleaned.trim_end_matches(['.', ' ']).to_string();
    match cleaned.as_str() {
        "" | "." | ".." => "_".to_string(),
        _ => cleaned.chars().take(120).collect(),
    }
}

/// A short stable hash of the original path (FNV-1a 64-bit, 16 hex digits).
fn short_hash(account: &str, rel: &str) -> String {
    let mut h: u64 = 0xcbf29ce484222325;
    for b in account.bytes().chain(std::iter::once(0)).chain(rel.bytes()) {
        h ^= u64::from(b);
        h = h.wrapping_mul(0x0000_0100_0000_01b3);
    }
    format!("{h:016x}")
}

/// Feeds a transfer's bytes to a job and makes pause/cancel reach it.
pub struct JobProgress<'a>(pub &'a Job);

impl Progress for JobProgress<'_> {
    fn bytes(&self, n: u64) {
        self.0.done_bytes.fetch_add(n, Ordering::Relaxed);
    }
    fn cancelled(&self) -> bool {
        !self.0.proceed()
    }
}

// --------------------------------------------------------------- clipboard

/// Cloud items copied or cut inside FolderFox, with the marker text that was
/// put on the system clipboard at the same time.
type Clip = (Vec<PathBuf>, bool, String);
static CLIP: Mutex<Option<Clip>> = Mutex::new(None);

/// The text put on the system clipboard for cloud items (the addresses).
pub fn clip_marker(paths: &[PathBuf]) -> String {
    paths.iter().map(|p| p.to_string_lossy().into_owned()).collect::<Vec<_>>().join("\n")
}

/// Remembers cloud items copied or cut inside FolderFox (the system clipboard
/// cannot carry them); the caller also puts [`clip_marker`] there.
pub fn clip_set(paths: &[PathBuf], cut: bool) {
    *CLIP.lock().unwrap_or_else(|e| e.into_inner()) = Some((paths.to_vec(), cut, clip_marker(paths)));
}

/// True while cloud items wait on the clipboard.
pub fn clip_active() -> bool {
    CLIP.lock().unwrap_or_else(|e| e.into_inner()).is_some()
}

/// The remembered items, if the system clipboard still holds their marker
/// text; otherwise something else was copied meanwhile and they are dropped.
pub fn clip_take_if(system_text: Option<&str>) -> Option<(Vec<PathBuf>, bool)> {
    let mut g = CLIP.lock().unwrap_or_else(|e| e.into_inner());
    match g.as_ref() {
        Some((paths, cut, marker)) if system_text == Some(marker.as_str()) => Some((paths.clone(), *cut)),
        Some(_) => {
            *g = None;
            None
        }
        None => None,
    }
}

pub fn clip_clear() {
    *CLIP.lock().unwrap_or_else(|e| e.into_inner()) = None;
}

// ------------------------------------------------------------ simple actions

/// Deletes items (folders with contents). Blocks; stops at the first error.
/// Progress: `step(Some(name))` runs before an item (false
/// = stop here, reported as cancelled), `step(None)` after it was deleted.
pub fn delete_paths_with(paths: &[PathBuf], step: &dyn Fn(Option<&str>) -> bool) -> Result<(), String> {
    let mut touched = Vec::new();
    let result = (|| {
        // The keychain is read once per account, not once per item.
        let mut profs: HashMap<String, CloudProfile> = HashMap::new();
        for p in paths {
            let (key, rel) = parse(p).ok_or_else(|| tr("Некорректный адрес облака").to_string())?;
            if let Some(pid) = plugin_vfs_for(&key) {
                let account = canonical(&key);
                let name = folderfox_cloud::split_rel(&rel).1.to_string();
                if !step(Some(&name)) {
                    return Err(tr("отменено").to_string());
                }
                let prefs = plugin_prefs();
                crate::plugin_vfs::plugins().delete(&pid, rel.trim_matches('/'), &prefs)
                    .map_err(|e| format!("{name}: {}", describe_err(&e)))?;
                if !touched.contains(&account) {
                    touched.push(account);
                }
                step(None);
                continue;
            }
            if !profs.contains_key(&key) {
                profs.insert(key.clone(), profile(&key)?);
            }
            let prof = profs[&key].clone();
            if !touched.contains(&prof.id) {
                touched.push(prof.id.clone());
            }
            let name = folderfox_cloud::split_rel(&rel).1.to_string();
            if !step(Some(&name)) {
                return Err(tr("отменено").to_string());
            }
            let entry = resolve_entry(&prof, &rel).map_err(|e| format!("{name}: {}", describe_err(&e)))?;
            folderfox_cloud::delete(&prof, &entry).map_err(|e| format!("{name}: {}", describe_err(&e)))?;
            step(None);
        }
        Ok(())
    })();
    mark_dirty_accounts(&touched);
    result
}

/// Renames the item at `path` to `new_name`. Blocks.
pub fn rename_path(path: &Path, new_name: &str) -> Result<(), String> {
    if !valid_name(new_name) {
        return Err(tr("Недопустимое имя").into());
    }
    let (key, rel) = parse(path).ok_or_else(|| tr("Некорректный адрес облака").to_string())?;
    if let Some(pid) = plugin_vfs_for(&key) {
        let account = canonical(&key);
        let prefs = plugin_prefs();
        let result = crate::plugin_vfs::plugins().rename(&pid, rel.trim_matches('/'), new_name, &prefs)
            .map_err(|e| describe_err(&e));
        mark_dirty_accounts(std::slice::from_ref(&account));
        return result;
    }
    let prof = profile(&key)?;
    let result = resolve_entry(&prof, &rel)
        .and_then(|entry| folderfox_cloud::rename(&prof, &entry, new_name))
        .map_err(|e| describe_err(&e));
    mark_dirty_accounts(std::slice::from_ref(&prof.id));
    result
}

/// Creates the folder `name` inside `dir`. Blocks.
pub fn new_folder(dir: &Path, name: &str) -> Result<(), String> {
    if !valid_name(name) {
        return Err(tr("Недопустимое имя").into());
    }
    let (key, rel) = parse(dir).ok_or_else(|| tr("Некорректный адрес облака").to_string())?;
    if let Some(pid) = plugin_vfs_for(&key) {
        let account = canonical(&key);
        let prefs = plugin_prefs();
        let result = crate::plugin_vfs::plugins().mkdir(&pid, rel.trim_matches('/'), name, &prefs)
            .map_err(|e| describe_err(&e));
        mark_dirty_accounts(std::slice::from_ref(&account));
        return result;
    }
    let prof = profile(&key)?;
    let result = folderfox_cloud::mkdir(&prof, &rel, name).map_err(|e| describe_err(&e));
    mark_dirty_accounts(std::slice::from_ref(&prof.id));
    result
}

// --------------------------------------------------------------- transfers

/// True when a copy/move touches a cloud.
pub fn involves_cloud(sources: &[PathBuf], dest: &Path) -> bool {
    is_cloud(dest) || sources.iter().any(|s| is_cloud(s))
}

/// What a plain drop (no modifier) does between `sources` and `dest`
/// where a cloud is involved: moves inside one account, copies between
/// different places.
pub fn drop_is_same_account(sources: &[PathBuf], dest: &Path) -> bool {
    let Place::Remote { acc: dacc, .. } = Place::of(dest) else { return false };
    !sources.is_empty() && sources.iter().all(|s| matches!(Place::of(s), Place::Remote { acc, .. } if acc == dacc))
}

/// Explorer rules for a drop that touches a cloud: Shift moves, Ctrl copies,
/// otherwise a move inside one account and a copy anywhere else.
pub fn drop_op(same_account: bool, shift: bool, ctrl: bool) -> FileOp {
    if shift {
        FileOp::Move
    } else if ctrl || !same_account {
        FileOp::Copy
    } else {
        FileOp::Move
    }
}

/// Checks an operation that involves a cloud before it starts. `Ok(false)`:
/// nothing to do. `dest` is `None` for deletes. Places are compared by their
/// account id and path, so a name typed in place of an id does not fool it.
pub fn precheck(op: FileOp, sources: &[PathBuf], dest: Option<&Path>) -> Result<bool, String> {
    let Some(dest) = dest else {
        return if sources.iter().all(|s| is_cloud(s)) {
            Ok(true)
        } else {
            Err(tr("нельзя удалить вместе облачные и обычные файлы").into())
        };
    };
    if !matches!(op, FileOp::Copy | FileOp::Move) {
        return Err(tr("для облака это действие недоступно").into());
    }
    let bad = |p: &Path| {
        !matches!(
            crate::location::Location::parse(p),
            crate::location::Location::Local(_) | crate::location::Location::Cloud { .. }
        )
    };
    if bad(dest) || sources.iter().any(|s| bad(s)) {
        return Err(tr("сюда нельзя копировать: это не папка").into());
    }
    let dp = Place::of(dest);
    let sps: Vec<Place> = sources.iter().map(|s| Place::of(s)).collect();
    if sps.iter().any(|s| place_inside(&dp, s)) {
        return Err(tr("нельзя копировать или перемещать папку в саму себя").into());
    }
    if op == FileOp::Move && sps.iter().all(|s| place_parent_is(s, &dp)) {
        return Ok(false);
    }
    Ok(true)
}

/// `name`, or `stem (2).ext`, `stem (3).ext`... until `taken` says it is free.
pub fn unique_name(taken: impl Fn(&str) -> bool, name: &str) -> String {
    if !taken(name) {
        return name.to_string();
    }
    let (stem, ext) = match name.rfind('.') {
        Some(i) if i > 0 => (&name[..i], &name[i..]),
        _ => (name, ""),
    };
    (2..).map(|n| format!("{stem} ({n}){ext}")).find(|c| !taken(c)).unwrap_or_else(|| name.to_string())
}

// ------------------------------------------------------------------ names

/// What to do with a name received from a server (or a local file about to
/// go to a server).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum NameFix {
    Same,
    Changed(String),
    Skip,
}

/// Names that Windows reserves for devices.
fn windows_reserved(stem: &str) -> bool {
    let up = stem.to_ascii_uppercase();
    matches!(up.as_str(), "CON" | "PRN" | "AUX" | "NUL")
        || ((up.starts_with("COM") || up.starts_with("LPT"))
            && up.chars().count() == 4
            && up[3..].chars().all(|c| matches!(c, '1'..='9' | '¹' | '²' | '³')))
}

/// Makes a name safe to use as one path segment. `local` names become files
/// on this machine (no separators, no drive or stream syntax on Windows, no
/// reserved device names); names for a server only lose control characters
/// and backslashes. `.`, `..`, empty names and names with NUL are skipped.
pub fn fix_name_for(name: &str, local: bool, windows: bool) -> NameFix {
    if name.is_empty() || name == "." || name == ".." || name.contains('\0') {
        return NameFix::Skip;
    }
    let bad = |c: char| {
        c.is_control()
            || c == '/'
            || c == '\\'
            || (local && windows && matches!(c, ':' | '<' | '>' | '"' | '|' | '?' | '*'))
    };
    let mut out: String = name.chars().map(|c| if bad(c) { '_' } else { c }).collect();
    if local && windows {
        out = out.trim_end_matches(['.', ' ']).to_string();
        let stem = out.split('.').next().unwrap_or("");
        if windows_reserved(stem) {
            out.insert(0, '_');
        }
        if out.is_empty() {
            return NameFix::Skip;
        }
    }
    if out == name { NameFix::Same } else { NameFix::Changed(out) }
}

pub fn fix_name(name: &str, local: bool) -> NameFix {
    fix_name_for(name, local, cfg!(windows))
}

/// A name the user may type for a new or renamed cloud item.
pub fn valid_name(name: &str) -> bool {
    !(name.trim().is_empty() || name == "." || name == ".." || name.chars().any(|c| c.is_control() || c == '/' || c == '\\'))
}

// ------------------------------------------------------------------ places

#[path = "cloud_vfs_accounts.rs"]
mod accounts;
#[path = "cloud_vfs_cache.rs"]
mod cache;
#[path = "cloud_vfs_transfer.rs"]
mod transfer;
#[path = "cloud_vfs_plugin_transfer.rs"]
mod plugin_transfer;
#[cfg(test)]
#[path = "cloud_vfs_tests.rs"]
mod suites;
pub use accounts::{
    HostKeyRequest, account, adhoc_sftp, allows, apply_ssh_alias, describe_err, invalidate_accounts, is_photo_feed,
    is_photo_folder, plugin_vfs_accounts, plugin_vfs_id, set_plugin_prefs, take_hostkey_request,
};
pub use accounts::{canonical, usable};
pub use cache::{run_fetch, size_matches, thumbnail_source};
#[cfg(any(windows, test))]
pub use cache::{discard_copy, is_stamp, seal_copy};
pub use plugin_transfer::run_transfer;
use accounts::*;
use cache::*;
#[cfg(test)]
use plugin_transfer::*;
use transfer::*;
