//! Folder sizes for the file list: one total per folder, kept between runs.
//!
//! `total(dir) = files in dir + totals of its folders`. A changed folder is
//! therefore brought up to date by listing it alone, and the difference is
//! added to the folders above it. Totals come from scanning a folder the
//! first time it is shown; the index watcher, the NTFS journal and our own
//! operations then report what changed (see `index.rs`, `ops.rs`).
//!
//! Only a hash of the path is stored: 20 bytes per folder.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{LazyLock, Mutex, MutexGuard};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

mod parallel;

const MAGIC: &[u8; 8] = b"FFSIZES1";
/// Totals kept at most (80 MB on disk).
const MAX_TOTALS: usize = 4_000_000;
/// A total not confirmed for this long is dropped at the next start.
pub(crate) const FORGET_AFTER: u32 = 30 * 24 * 3600;
/// How long a total is trusted while changes are reported to us...
const TRUST_WATCHED: u32 = 24 * 3600;
/// ...and while nobody reports them.
const TRUST_UNWATCHED: u32 = 10 * 60;
/// Deeper folders are left out (a loop made by a broken file system).
const MAX_DEPTH: usize = 512;

#[derive(Clone, Copy, Debug, PartialEq)]
struct Total {
    bytes: u64,
    /// When the folder was last listed or scanned (seconds since the epoch).
    checked: u32,
}

#[derive(Default)]
pub struct Store {
    totals: HashMap<u64, Total>,
    dirty: bool,
}

/// FNV-1a over the comparison key of a path (stable between versions).
fn hash(path: &Path) -> u64 {
    crate::index_changes::key(&path.to_string_lossy())
        .bytes()
        .fold(0xcbf2_9ce4_8422_2325, |h, b| (h ^ u64::from(b)).wrapping_mul(0x0100_0000_01b3))
}

fn now() -> u32 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs() as u32)
}

/// Bytes of the files in `dir` and its folders with their mtimes (links are
/// not followed). `None` when it cannot be listed.
fn list(dir: &Path) -> Option<(u64, Vec<(PathBuf, u32)>)> {
    let mut own = 0u64;
    let mut dirs = Vec::new();
    for e in std::fs::read_dir(dir).ok()?.flatten() {
        let Ok(kind) = e.file_type() else { continue };
        if kind.is_symlink() {
            continue;
        }
        let Ok(meta) = e.metadata() else { continue };
        if kind.is_dir() {
            dirs.push((e.path(), crate::index_changes::mtime_secs(&meta).clamp(0, u32::MAX as i64) as u32));
        } else {
            own = own.saturating_add(meta.len());
        }
    }
    Some((own, dirs))
}

/// How a scan treats the totals known already.
#[derive(Clone, Copy, PartialEq)]
enum Reuse {
    /// Those confirmed after this moment and not older than their folder.
    Since(u32),
    Nothing,
}

impl Store {
    fn get(&self, path: &Path) -> Option<Total> {
        self.totals.get(&hash(path)).copied()
    }

    fn put(&mut self, path: &Path, bytes: u64, checked: u32) {
        if self.totals.len() < MAX_TOTALS || self.totals.contains_key(&hash(path)) {
            self.totals.insert(hash(path), Total { bytes, checked });
            self.dirty = true;
        }
    }

    /// Stores the total of `dir` and passes the difference on to the known
    /// folders above it. Returns whether anything changed.
    fn set(&mut self, dir: &Path, bytes: u64, checked: u32) -> bool {
        let old = self.get(dir);
        self.put(dir, bytes, checked);
        // A folder seen for the first time is counted when its parent is listed.
        let Some(old) = old.filter(|o| o.bytes != bytes) else { return old.is_none() };
        let mut up = dir;
        while let Some(parent) = up.parent() {
            if let Some(t) = self.totals.get_mut(&hash(parent)) {
                t.bytes = t.bytes.saturating_sub(old.bytes).saturating_add(bytes);
            }
            up = parent;
        }
        true
    }

    fn to_bytes(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(8 + self.totals.len() * 20);
        out.extend_from_slice(MAGIC);
        for (k, t) in &self.totals {
            out.extend_from_slice(&k.to_le_bytes());
            out.extend_from_slice(&t.bytes.to_le_bytes());
            out.extend_from_slice(&t.checked.to_le_bytes());
        }
        out
    }

    fn from_bytes(b: &[u8], now: u32) -> Option<Self> {
        let body = b.strip_prefix(MAGIC)?;
        let mut totals = HashMap::with_capacity((body.len() / 20).min(MAX_TOTALS));
        for r in body.chunks_exact(20).take(MAX_TOTALS) {
            let checked = u32::from_le_bytes(r[16..20].try_into().ok()?);
            // A time in the future (the clock was moved) proves nothing.
            if checked <= now && now - checked < FORGET_AFTER {
                let key = u64::from_le_bytes(r[..8].try_into().ok()?);
                totals.insert(key, Total { bytes: u64::from_le_bytes(r[8..16].try_into().ok()?), checked });
            }
        }
        Some(Self { totals, dirty: false })
    }
}

/// Total of `dir`, stored together with those of all folders inside. `None`
/// when stopped or not readable; the folders finished by then stay stored.
/// The store is locked only between listings.
fn scan(store: &Mutex<Store>, dir: &Path, reuse: Reuse, skip: &[PathBuf], stop: &AtomicBool, depth: usize) -> Option<u64> {
    if stop.load(Ordering::Relaxed) || depth > MAX_DEPTH {
        return None;
    }
    // The moment before listing: a later change makes the total look old.
    let at = now();
    let (mut total, dirs) = list(dir)?;
    for (child, mtime) in dirs {
        if skip.contains(&child) {
            continue;
        }
        let known = match reuse {
            Reuse::Since(t) => lock(store).get(&child).filter(|k| k.checked >= t && k.checked > mtime),
            Reuse::Nothing => None,
        };
        let bytes = match known {
            Some(k) => k.bytes,
            None => {
                let b = scan(store, &child, reuse, skip, stop, depth + 1);
                if stop.load(Ordering::Relaxed) {
                    return None;
                }
                // A folder without access counts as empty.
                b.unwrap_or(0)
            }
        };
        total = total.saturating_add(bytes);
    }
    if depth == 0 {
        // Read the latest value and propagate the delta under the same lock.
        // Another pane may have finished measuring this folder in the meantime.
        lock(store).set(dir, total, at);
    } else {
        lock(store).put(dir, total, at);
    }
    Some(total)
}

fn lock(store: &Mutex<Store>) -> MutexGuard<'_, Store> {
    store.lock().unwrap_or_else(|e| e.into_inner())
}

/// Scans `dir` and corrects the folders above it.
fn rescan_in(store: &Mutex<Store>, dir: &Path, reuse: Reuse, skip: &[PathBuf], stop: &AtomicBool) -> Option<u64> {
    scan(store, dir, reuse, skip, stop, 0)
}

/// Lists a changed folder again; nothing to do when its total is unknown.
fn refresh_in(store: &Mutex<Store>, dir: &Path, skip: &[PathBuf], stop: &AtomicBool) -> bool {
    let Some(old) = lock(store).get(dir) else { return false };
    if !dir.is_dir() {
        // Its parent is reported too and leaves it out.
        lock(store).totals.remove(&hash(dir));
        return true;
    }
    rescan_in(store, dir, reuse_policy(), skip, stop).is_some_and(|t| t != old.bytes)
}

// ------------------------------------------------------------- the app's store

static STORE: LazyLock<Mutex<Store>> = LazyLock::new(|| Mutex::new(load()));
static ENABLED: AtomicBool = AtomicBool::new(true);
static TRUST_AFTER: AtomicU32 = AtomicU32::new(0);
/// Grows when totals change: panes showing sizes look again.
static REVISION: AtomicU64 = AtomicU64::new(0);
static NEVER: AtomicBool = AtomicBool::new(false);

fn file() -> Option<PathBuf> {
    crate::index::index_dir().map(|d| d.join("sizes.bin"))
}

fn load() -> Store {
    file().and_then(|f| std::fs::read(f).ok()).and_then(|b| Store::from_bytes(&b, now())).unwrap_or_default()
}

/// Whether changes are followed at all (the setting).
pub fn set_enabled(on: bool) {
    if ENABLED.swap(on, Ordering::AcqRel) != on {
        // Measurements made while notifications were disabled may already be
        // stale. No disk reads or full cache traversal on the settings thread.
        TRUST_AFTER.store(now().saturating_add(1), Ordering::Release);
        REVISION.fetch_add(1, Ordering::Relaxed);
    }
}

fn reuse_policy() -> Reuse {
    reuse_since(ENABLED.load(Ordering::Acquire), crate::index::is_live(), now(), TRUST_AFTER.load(Ordering::Acquire))
}

fn reuse_since(enabled: bool, live: bool, now: u32, after: u32) -> Reuse {
    if !enabled {
        return Reuse::Nothing;
    }
    let trust = if live { TRUST_WATCHED } else { TRUST_UNWATCHED };
    Reuse::Since(now.saturating_sub(trust - 1).max(after))
}

pub fn revision() -> u64 {
    REVISION.load(Ordering::Relaxed)
}

/// Saves the totals when they changed.
pub fn save() {
    let bytes = {
        let mut s = lock(&STORE);
        if !std::mem::take(&mut s.dirty) {
            return;
        }
        s.to_bytes()
    };
    if let Some(f) = file() {
        if let Some(d) = f.parent() {
            let _ = std::fs::create_dir_all(d);
        }
        let _ = crate::util::write_bytes_atomic(&f, &bytes, false);
    }
}

/// The stored total and whether it needs no new scan.
pub fn known(dir: &Path) -> Option<(u64, bool)> {
    let t = lock(&STORE).get(dir)?;
    Some((t.bytes, matches!(reuse_policy(), Reuse::Since(since) if t.checked >= since)))
}

/// Scans `dir` for the list. `None` when stopped, or for a folder of the
/// system that has no size (`/proc`).
pub fn measure(dir: &Path, stop: &AtomicBool) -> Option<u64> {
    let skip = crate::index::unsized_paths();
    if skip.iter().any(|s| crate::util::path_starts_with(dir, s)) {
        return None;
    }
    parallel::scan_on(parallel::workers_for(dir), &STORE, dir, reuse_policy(), &skip, stop)
}

/// Sizes for the folders of a listing, sent as `(key, size)`: the stored ones
/// at once, for the unknown ones a provisional figure of the fast index, then
/// the walk of those not fresh. A `None` takes back a provisional figure the
/// walk could not confirm. Stops when `send` returns `false`.
pub fn size_listed(dirs: Vec<(String, PathBuf)>, stop: &AtomicBool, send: impl FnMut(String, Option<u64>) -> bool) {
    let index = std::cell::OnceCell::new();
    let provisional = |dir: &Path| index.get_or_init(crate::index::IndexSizes::open).as_ref()?.total(dir, stop);
    size_with(dirs, stop, known, provisional, |dir| measure(dir, stop), send);
}

/// [`size_listed`] with its sources. Provisional figures are only sent on,
/// never stored: the store holds what walks found.
fn size_with(
    dirs: Vec<(String, PathBuf)>,
    stop: &AtomicBool,
    known: impl Fn(&Path) -> Option<(u64, bool)>,
    provisional: impl Fn(&Path) -> Option<u64>,
    measure: impl Fn(&Path) -> Option<u64>,
    mut send: impl FnMut(String, Option<u64>) -> bool,
) {
    let mut rest = Vec::new();
    for (key, path) in dirs {
        let stored = known(&path);
        if let Some((size, _)) = stored
            && !send(key.clone(), Some(size))
        {
            return;
        }
        if !stored.is_some_and(|(_, fresh)| fresh) {
            rest.push((key, path, stored.is_none()));
        }
    }
    // All stored ones first: looking the others up takes a moment.
    let mut shown = Vec::with_capacity(rest.len());
    for (key, path, unknown) in rest {
        let size = unknown.then(|| provisional(&path)).flatten();
        if let Some(size) = size
            && !send(key.clone(), Some(size))
        {
            return;
        }
        shown.push((key, path, size.is_some()));
    }
    for (key, path, guessed) in shown {
        if stop.load(Ordering::Relaxed) {
            return;
        }
        let size = measure(&path);
        let take_back = size.is_none() && guessed && !stop.load(Ordering::Relaxed);
        if (size.is_some() || take_back) && !send(key, size) {
            return;
        }
    }
}

/// Folders reported changed by the watcher or the journal.
pub fn refresh(dirs: &[PathBuf]) {
    if !ENABLED.load(Ordering::Relaxed) || lock(&STORE).totals.is_empty() {
        return;
    }
    let skip = crate::index::unsized_paths();
    let mut changed = false;
    // Deepest first, so that a parent already finds its folders corrected.
    // Count components once and preserve watcher order at equal depths.
    let mut dirs: Vec<_> = dirs.iter().map(|d| (d.components().count(), d)).collect();
    dirs.sort_by_key(|&(depth, _)| std::cmp::Reverse(depth));
    for (_, d) in dirs {
        changed |= refresh_in(&STORE, d, &skip, &NEVER);
    }
    if changed {
        REVISION.fetch_add(1, Ordering::Relaxed);
    }
}

/// One of our operations ended: `trees` were written (maybe merged into
/// folders that existed), the items of `dirs` changed.
pub fn after_operation(dirs: &[PathBuf], trees: &[PathBuf]) {
    if !ENABLED.load(Ordering::Relaxed) {
        return;
    }
    let skip = crate::index::unsized_paths();
    for t in trees {
        if lock(&STORE).get(t).is_some() && t.is_dir() {
            parallel::scan_on(parallel::workers_for(t), &STORE, t, Reuse::Nothing, &skip, &NEVER);
            REVISION.fetch_add(1, Ordering::Relaxed);
        }
    }
    refresh(dirs);
}

/// Pause between two looks of a pane at changed totals.
pub const LOOK_EVERY: Duration = Duration::from_secs(2);

#[cfg(test)]
mod tests {
    use super::*;
    use core::prelude::v1::test;

    struct Tmp(PathBuf);
    impl Drop for Tmp {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn tree(name: &str) -> Tmp {
        let root = std::env::temp_dir().join(format!("folderfox-sizes-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("a/b")).unwrap();
        std::fs::create_dir_all(root.join("c")).unwrap();
        std::fs::write(root.join("a/one"), [0; 10]).unwrap();
        std::fs::write(root.join("a/b/two"), [0; 100]).unwrap();
        std::fs::write(root.join("c/three"), [0; 1000]).unwrap();
        Tmp(root)
    }

    fn bytes(s: &Mutex<Store>, p: &Path) -> Option<u64> {
        lock(s).get(p).map(|t| t.bytes)
    }

    #[test]
    fn totals_follow_changes_up_the_tree() {
        let t = tree("follow");
        let (root, s) = (&t.0, Mutex::new(Store::default()));
        assert_eq!(rescan_in(&s, root, Reuse::Nothing, &[], &NEVER), Some(1110));
        assert_eq!(bytes(&s, &root.join("a")), Some(110));
        // A file grows deep inside: only its folder is reported.
        std::fs::write(root.join("a/b/two"), [0; 150]).unwrap();
        assert!(refresh_in(&s, &root.join("a/b"), &[], &NEVER));
        assert_eq!(bytes(&s, &root.join("a/b")), Some(150));
        assert_eq!(bytes(&s, &root.join("a")), Some(160));
        assert_eq!(bytes(&s, root), Some(1160));
        // A folder is deleted: its parent is reported.
        std::fs::remove_dir_all(root.join("c")).unwrap();
        refresh_in(&s, root, &[], &NEVER);
        assert_eq!(bytes(&s, root), Some(160));
        // A new folder appears with contents.
        std::fs::create_dir_all(root.join("d/e")).unwrap();
        std::fs::write(root.join("d/e/x"), [0; 5]).unwrap();
        refresh_in(&s, root, &[], &NEVER);
        assert_eq!(bytes(&s, root), Some(165));
        assert_eq!(bytes(&s, &root.join("d")), Some(5));
    }

    #[test]
    fn simultaneous_rescans_apply_one_delta_to_ancestors() {
        let t = tree("concurrent");
        let (root, s) = (&t.0, Mutex::new(Store::default()));
        rescan_in(&s, root, Reuse::Nothing, &[], &NEVER);
        std::fs::write(root.join("a/b/two"), [0; 150]).unwrap();
        let ready = std::sync::Barrier::new(8);
        std::thread::scope(|scope| {
            for _ in 0..8 {
                scope.spawn(|| {
                    ready.wait();
                    assert_eq!(rescan_in(&s, &root.join("a/b"), Reuse::Nothing, &[], &NEVER), Some(150));
                });
            }
        });
        assert_eq!(bytes(&s, &root.join("a")), Some(160));
        assert_eq!(bytes(&s, root), Some(1160));
    }

    #[test]
    fn missed_notifications_invalidate_even_recent_children() {
        let t = tree("disabled");
        let (root, s) = (&t.0, Mutex::new(Store::default()));
        let at = now().saturating_add(10);
        lock(&s).put(&root.join("a"), 1, at);
        assert!(reuse_since(false, true, at, 0) == Reuse::Nothing);
        let resumed = reuse_since(true, true, at + 2, at + 1);
        assert_eq!(rescan_in(&s, root, resumed, &[], &NEVER), Some(1110));
    }

    #[test]
    fn a_folder_made_again_under_the_same_name_is_counted_anew() {
        let t = tree("again");
        let (root, s) = (&t.0, Mutex::new(Store::default()));
        rescan_in(&s, root, Reuse::Nothing, &[], &NEVER);
        std::fs::remove_dir_all(root.join("c")).unwrap();
        std::fs::create_dir(root.join("c")).unwrap();
        std::fs::write(root.join("c/new"), [0; 7]).unwrap();
        refresh_in(&s, root, &[], &NEVER);
        assert_eq!(bytes(&s, root), Some(117));
    }

    #[test]
    fn unknown_folders_and_stopped_scans_change_nothing() {
        let t = tree("stop");
        let (root, s) = (&t.0, Mutex::new(Store::default()));
        assert!(!refresh_in(&s, root, &[], &NEVER));
        assert_eq!(rescan_in(&s, root, Reuse::Nothing, &[], &AtomicBool::new(true)), None);
        assert!(lock(&s).totals.is_empty());
        // Left out paths count as nothing.
        assert_eq!(rescan_in(&s, root, Reuse::Nothing, &[root.join("c")], &NEVER), Some(110));
    }

    #[test]
    fn a_provisional_figure_is_replaced_or_taken_back() {
        let dirs = ["stored", "guessed", "gone", "plain"].map(|n| (n.to_string(), PathBuf::from(n))).to_vec();
        let mut sent = Vec::new();
        size_with(
            dirs,
            &NEVER,
            |d| (d == Path::new("stored")).then_some((1, false)),
            |d| (d != Path::new("plain")).then_some(2),
            |d| (d != Path::new("gone")).then_some(3),
            |key, size| {
                sent.push((key, size));
                true
            },
        );
        let sent: Vec<(&str, Option<u64>)> = sent.iter().map(|(k, s)| (k.as_str(), *s)).collect();
        assert_eq!(sent, [
            ("stored", Some(1)),
            ("guessed", Some(2)),
            ("gone", Some(2)),
            ("stored", Some(3)),
            ("guessed", Some(3)),
            ("gone", None),
            ("plain", Some(3)),
        ]);
    }

    #[test]
    fn file_round_trip_drops_old_totals() {
        let mut s = Store::default();
        let t = 1_000_000_000;
        s.put(Path::new("/x"), 5, t);
        s.put(Path::new("/old"), 6, t - FORGET_AFTER);
        s.put(Path::new("/future"), 7, t + 1);
        let back = Store::from_bytes(&s.to_bytes(), t).unwrap();
        assert_eq!(back.totals.len(), 1);
        assert_eq!(back.get(Path::new("/x")), Some(Total { bytes: 5, checked: t }));
        assert!(Store::from_bytes(b"garbage", t).is_none());
    }
}
