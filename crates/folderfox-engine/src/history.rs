//! Undo / Redo stack for reversible filesystem actions (rename, batch rename,
//! new folder, move, and copy). Conflicts are always checked beforehand so undo
//! never overwrites existing files, and copy undo moves items to Trash/Recycle
//! rather than permanently deleting them.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock, mpsc};

use crate::i18n::{tr, trf};

const MAX_STACK: usize = 50;

#[derive(Clone, Debug)]
pub enum UndoEntry {
    Rename { from: PathBuf, to: PathBuf },
    BatchRename(Vec<(PathBuf, PathBuf)>),
    /// An interrupted rollback. Keep the requested names for the next
    /// inverse, even if some items currently have temporary names.
    BatchRenameBack { pairs: Vec<(PathBuf, PathBuf)>, current: Vec<PathBuf> },
    NewFolder(PathBuf),
    /// A file created from the menu with these contents.
    NewFile { path: PathBuf, bytes: Vec<u8> },
    /// An overwrite has no saved original. Never silently undo an older job.
    Partial { reversible: Option<Box<UndoEntry>>, replacements: usize },
    Move(Vec<(PathBuf, PathBuf)>),
    /// A move whose undo failed halfway: (where it came from, where the
    /// user put it, where it is now). Undo brings it from where it is now;
    /// redo puts it where the user put it, never in the hidden folder.
    MoveBack(Vec<(PathBuf, PathBuf, PathBuf)>),
    /// A folder-merge move that also created destination folders and/or pruned
    /// emptied source folders (including moving empty subdirectories).
    MoveMerge {
        moves: Vec<(PathBuf, PathBuf)>,
        /// Destination directories newly created by the forward move (shallowest first).
        created_dirs: Vec<PathBuf>,
        /// Source directories removed once empty by the forward move (shallowest first).
        pruned_dirs: Vec<PathBuf>,
    },
    /// A MoveMerge whose undo failed halfway: preserves current locations of
    /// moved items alongside both directory lists for retry and redo.
    MoveMergeBack {
        moves: Vec<(PathBuf, PathBuf, PathBuf)>,
        created_dirs: Vec<PathBuf>,
        pruned_dirs: Vec<PathBuf>,
    },
    #[allow(dead_code)]
    Copy(Vec<PathBuf>),
    /// Manifest of files and newly created directories from a Copy job:
    /// Undo only trashes files that are still unchanged and removes only empty dirs.
    CopyManifest {
        files: Vec<CopiedFile>,
        dirs: Vec<PathBuf>,
    },
    /// Renaming an entry inside a writable archive from `from` to `to`.
    ArchiveRename { archive: PathBuf, from: String, to: String },
    /// Top-level entries added into a writable archive; undo removes them again.
    ArchiveAdd { archive: PathBuf, entries: Vec<String> },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CopiedFile {
    pub path: PathBuf,
    pub len: u64,
    pub modified: Option<std::time::SystemTime>,
    pub sha256: Option<[u8; 32]>,
    /// Raw symlink target (`read_link`) when the copied item is a symlink.
    pub link_target: Option<PathBuf>,
    /// `(dev, ino, ctime, ctime_nsec)` on Unix: kernel-updated on any write,
    /// rename-over, or `utimensat` mtime spoof, protecting Undo even when
    /// `sha256` is omitted (e.g. `FICLONE` / `copy_file_range`).
    #[cfg(unix)]
    pub unix_identity: Option<(u64, u64, i64, i64)>,
    /// The Windows counterpart, taken only when there is no `sha256`.
    #[cfg(windows)]
    pub win_identity: Option<folderfox_win::identity::FileIdentity>,
}

/// Where the identity is the only proof (no hash), it must have been recorded
/// and still be the same; an entry with neither is never trashed by undo.
#[cfg(any(windows, test))]
pub(crate) fn identity_allows<T: PartialEq>(hashed: bool, recorded: Option<&T>, now: Option<&T>) -> bool {
    hashed || (recorded.is_some() && recorded == now)
}

impl CopiedFile {
    /// Builds a `CopiedFile` directly from the metadata of an already-open
    /// published file handle without re-reading the path from disk.
    pub fn from_open_file(path: PathBuf, meta: &std::fs::Metadata, sha256: Option<[u8; 32]>) -> Self {
        #[cfg(unix)]
        let unix_identity = {
            use std::os::unix::fs::MetadataExt as _;
            Some((meta.dev(), meta.ino(), meta.ctime(), meta.ctime_nsec()))
        };
        Self {
            path,
            len: meta.len(),
            modified: meta.modified().ok(),
            sha256,
            link_target: None,
            #[cfg(unix)]
            unix_identity,
            #[cfg(windows)]
            win_identity: None,
        }
    }

    pub fn from_disk(path: PathBuf, sha256: Option<[u8; 32]>) -> Self {
        let meta = std::fs::symlink_metadata(&path).ok();
        if meta.as_ref().is_some_and(|m| m.file_type().is_symlink()) {
            let link_target = std::fs::read_link(&path).ok();
            return Self {
                path,
                len: 0,
                modified: None,
                sha256: None,
                link_target,
                #[cfg(unix)]
                unix_identity: None,
                #[cfg(windows)]
                win_identity: None,
            };
        }
        let len = meta.as_ref().map_or(0, |m| m.len());
        let modified = meta.as_ref().and_then(|m| m.modified().ok());
        #[cfg(unix)]
        let unix_identity = meta.as_ref().map(|m| {
            use std::os::unix::fs::MetadataExt as _;
            (m.dev(), m.ino(), m.ctime(), m.ctime_nsec())
        });
        #[cfg(windows)]
        let win_identity = match sha256 {
            Some(_) => None,
            None => folderfox_win::identity::stable_identity(&path),
        };
        Self {
            path,
            len,
            modified,
            sha256,
            link_target: None,
            #[cfg(unix)]
            unix_identity,
            #[cfg(windows)]
            win_identity,
        }
    }

    #[cfg(unix)]
    pub fn from_link(path: PathBuf, target: PathBuf) -> Self {
        Self {
            path,
            len: 0,
            modified: None,
            sha256: None,
            link_target: Some(target),
            #[cfg(unix)]
            unix_identity: None,
            #[cfg(windows)]
            win_identity: None,
        }
    }

    pub fn unchanged_on_disk(&self) -> bool {
        use sha2::Digest as _;
        use std::io::Read as _;
        let Ok(meta) = std::fs::symlink_metadata(&self.path) else {
            return false;
        };
        if let Some(expected_target) = &self.link_target {
            if !meta.file_type().is_symlink() {
                return false;
            }
            return std::fs::read_link(&self.path).ok().as_deref() == Some(expected_target.as_path());
        }
        if meta.file_type().is_symlink() {
            return false;
        }
        if !meta.is_file() || meta.len() != self.len {
            return false;
        }
        if self.modified.is_some() && meta.modified().ok() != self.modified {
            return false;
        }
        #[cfg(unix)]
        if let Some(expected_id) = self.unix_identity {
            use std::os::unix::fs::MetadataExt as _;
            let now_id = (meta.dev(), meta.ino(), meta.ctime(), meta.ctime_nsec());
            if now_id != expected_id {
                return false;
            }
        }
        #[cfg(windows)]
        if self.sha256.is_none() {
            let now = folderfox_win::identity::stable_identity(&self.path);
            if !identity_allows(false, self.win_identity.as_ref(), now.as_ref()) {
                return false;
            }
        }
        if let Some(expected) = self.sha256 {
            let Ok(mut f) = std::fs::File::open(&self.path) else {
                return false;
            };
            let mut hasher = sha2::Sha256::new();
            let mut buf = [0u8; 64 * 1024];
            loop {
                match f.read(&mut buf) {
                    Ok(0) => break,
                    Ok(n) => hasher.update(&buf[..n]),
                    Err(_) => return false,
                }
            }
            if hasher.finalize().as_slice() != expected.as_slice() {
                return false;
            }
        }
        true
    }
}

#[derive(Clone, Debug)]
pub struct UndoResult {
    pub message: String,
    pub affected_dirs: Vec<PathBuf>,
}

static NEXT_ENTRY_ID: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);

fn next_entry_id() -> u64 {
    NEXT_ENTRY_ID.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
}

#[derive(Clone, Debug)]
struct ScopedEntry {
    id: u64,
    window_id: u64,
    entry: UndoEntry,
}

#[derive(Default)]
struct Stacks {
    undo: Vec<ScopedEntry>,
    redo: Vec<ScopedEntry>,
    record_gen: u64,
    /// Per-window monotonic operation counter so activity in Window B never
    /// suppresses Redo creation or Redo retry preservation in Window A.
    window_gens: Option<HashMap<u64, u64>>,
    /// Window IDs already closed/released: late-finishing background ops from a
    /// closed window record under `0` so Ctrl+Z in a new window still sees them.
    closed_windows: Option<std::collections::HashSet<u64>>,
    in_flight: usize,
    in_flight_replaced: Vec<PathBuf>,
}

impl Stacks {
    fn window_gen(&self, window_id: u64) -> u64 {
        if window_id == 0 {
            self.record_gen
        } else {
            self.window_gens.as_ref().and_then(|m| m.get(&window_id).copied()).unwrap_or(0)
        }
    }

    fn resolve_window_id(&self, window_id: u64) -> u64 {
        if window_id != 0
            && self.closed_windows.as_ref().is_some_and(|c| c.contains(&window_id))
        {
            0
        } else {
            window_id
        }
    }

    fn bump_gen(&mut self, window_id: u64) {
        self.record_gen = self.record_gen.wrapping_add(1);
        if window_id != 0 {
            let map = self.window_gens.get_or_insert_with(HashMap::new);
            let slot = map.entry(window_id).or_insert(0);
            *slot = slot.wrapping_add(1);
        }
    }
}

static STACKS: Mutex<Stacks> = Mutex::new(Stacks {
    undo: Vec::new(),
    redo: Vec::new(),
    record_gen: 0,
    window_gens: None,
    closed_windows: None,
    in_flight: 0,
    in_flight_replaced: Vec::new(),
});
/// Serializes actual filesystem undo/redo I/O across threads and windows without blocking `record()`.
static APPLY_LOCK: Mutex<()> = Mutex::new(());

/// `(is_redo, window_id (0 = any window), reply)`
type HistoryJob = (bool, u64, mpsc::SyncSender<Result<UndoResult, String>>);
static WORKER: OnceLock<mpsc::Sender<HistoryJob>> = OnceLock::new();

fn worker_tx() -> &'static mpsc::Sender<HistoryJob> {
    WORKER.get_or_init(|| {
        let (tx, rx) = mpsc::channel::<HistoryJob>();
        let spawned = std::thread::Builder::new()
            .name("folderfox-history".into())
            .spawn(move || {
                while let Ok((is_redo, win_id, reply)) = rx.recv() {
                    let _activity = crate::ops::acquire_activity();
                    let res = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                        if is_redo {
                            redo_for_window(win_id)
                        } else {
                            undo_for_window(win_id)
                        }
                    }))
                    .unwrap_or_else(|payload| {
                        crate::debug_log!("history worker panicked: {}", panic_message(payload));
                        Err(tr("Операция прервана из-за внутренней ошибки").to_string())
                    });
                    // The panes reload on the reply; the sizes follow, as after
                    // any other operation.
                    let changed = res.as_ref().map(|r| r.affected_dirs.clone()).unwrap_or_default();
                    let _ = reply.send(res);
                    crate::folder_sizes::after_operation(&changed, &[]);
                }
            });
        if let Err(e) = spawned {
            // The receiver is dropped with the failed closure, so enqueueing
            // fails cleanly into the unavailable-queue fallback.
            crate::debug_log!("history worker spawn failed: {e}");
        }
        tx
    })
}

fn panic_message(payload: Box<dyn std::any::Any + Send>) -> String {
    if let Some(s) = payload.downcast_ref::<&str>() {
        (*s).to_string()
    } else if let Some(s) = payload.downcast_ref::<String>() {
        s.clone()
    } else {
        "unknown panic".to_string()
    }
}

/// Enqueues an undo operation scoped to `window_id` so Ctrl+Z in Window B
/// never silently undoes a file operation performed in Window A.
pub fn dispatch_undo_for_window(window_id: u64) -> mpsc::Receiver<Result<UndoResult, String>> {
    let (reply_tx, reply_rx) = mpsc::sync_channel(1);
    if worker_tx().send((false, window_id, reply_tx)).is_err() {
        let (fb_tx, fb_rx) = mpsc::sync_channel(1);
        let _ = fb_tx.send(Err(tr("Очередь отмены недоступна").to_string()));
        return fb_rx;
    }
    reply_rx
}

/// Enqueues a redo operation scoped to `window_id`.
pub fn dispatch_redo_for_window(window_id: u64) -> mpsc::Receiver<Result<UndoResult, String>> {
    let (reply_tx, reply_rx) = mpsc::sync_channel(1);
    if worker_tx().send((true, window_id, reply_tx)).is_err() {
        let (fb_tx, fb_rx) = mpsc::sync_channel(1);
        let _ = fb_tx.send(Err(tr("Очередь отмены недоступна").to_string()));
        return fb_rx;
    }
    reply_rx
}

/// Re-homes a closing window's undo/redo entries to the shared scope (`0`) so
/// Ctrl+Z in a newly opened window (e.g. after hiding to tray) can still undo
/// operations performed before the previous window closed.
pub fn release_window(window_id: u64) {
    if window_id == 0 {
        return;
    }
    let mut guard = STACKS.lock().unwrap_or_else(|e| e.into_inner());
    let s = &mut *guard;
    for entry in s.undo.iter_mut().chain(s.redo.iter_mut()) {
        if entry.window_id == window_id {
            entry.window_id = 0;
        }
    }
    if let Some(map) = s.window_gens.as_mut() {
        map.remove(&window_id);
    }
    let closed = s.closed_windows.get_or_insert_with(std::collections::HashSet::new);
    if closed.len() >= 256 {
        closed.clear();
    }
    closed.insert(window_id);
}

fn entry_archive_path(entry: &UndoEntry) -> Option<&Path> {
    match entry {
        UndoEntry::ArchiveAdd { archive, .. } | UndoEntry::ArchiveRename { archive, .. } => Some(archive),
        UndoEntry::Partial { reversible: Some(inner), .. } => entry_archive_path(inner),
        _ => None,
    }
}

fn trim_stack(stack: &mut Vec<ScopedEntry>) {
    if stack.len() > MAX_STACK {
        let extra = stack.len() - MAX_STACK;
        let pruned: Vec<(PathBuf, u64)> = stack
            .drain(..extra)
            .filter_map(|se| entry_archive_path(&se.entry).map(|arc| (archive_key(arc), se.id)))
            .collect();
        if !pruned.is_empty() {
            let mut stamps = archive_stamps().lock().unwrap_or_else(|e| e.into_inner());
            for (key, entry_id) in pruned {
                if let Some(v) = stamps.get_mut(&key) {
                    v.retain(|r| r.entry_id != entry_id);
                    if let Some(first) = v.first_mut() {
                        first.contiguous_with_prev = false;
                    }
                    if v.is_empty() {
                        stamps.remove(&key);
                    }
                }
            }
        }
    }
}

fn pop_for_window(stack: &mut Vec<ScopedEntry>, window_id: u64) -> Option<ScopedEntry> {
    if window_id == 0 {
        return stack.pop();
    }
    let idx = stack
        .iter()
        .rposition(|s| s.window_id == window_id || s.window_id == 0)?;
    Some(stack.remove(idx))
}

/// True if `entry_path` collides with any replaced destination (same path,
/// ancestor, or descendant).
fn path_collides(entry_path: &Path, replaced: &[PathBuf]) -> bool {
    let ek = crate::util::path_key(entry_path);
    replaced.iter().any(|r| {
        let rk = crate::util::path_key(r);
        ek == rk || crate::util::path_starts_with(entry_path, r) || crate::util::path_starts_with(r, entry_path)
    })
}

// Keep the same component comparison in the linear and indexed paths.
#[cfg(windows)]
type ReplacementComponent<'a> = String;
#[cfg(not(windows))]
type ReplacementComponent<'a> = std::path::Component<'a>;

fn replacement_components(path: &Path) -> impl Iterator<Item = ReplacementComponent<'_>> {
    #[cfg(windows)]
    return path.components().map(|c| c.as_os_str().to_string_lossy().to_lowercase());
    #[cfg(not(windows))]
    path.components()
}

enum ReplacedPaths<'a> {
    Linear(&'a [PathBuf]),
    Indexed {
        keys: HashSet<String>,
        edges: HashMap<(usize, ReplacementComponent<'a>), usize>,
        terminal: Vec<bool>,
    },
}

impl<'a> ReplacedPaths<'a> {
    fn new(paths: &'a [PathBuf]) -> Self {
        if paths.len() <= 8 {
            return Self::Linear(paths);
        }
        let mut keys = HashSet::with_capacity(paths.len());
        let mut edges = HashMap::with_capacity(paths.len());
        let mut terminal = vec![false];
        for path in paths {
            keys.insert(crate::util::path_key(path));
            let mut node = 0;
            for component in replacement_components(path) {
                node = *edges.entry((node, component)).or_insert_with(|| {
                    terminal.push(false);
                    terminal.len() - 1
                });
            }
            terminal[node] = true;
        }
        Self::Indexed { keys, edges, terminal }
    }

    fn collides(&self, path: &Path) -> bool {
        match self {
            Self::Linear(paths) => path_collides(path, paths),
            Self::Indexed { keys, edges, terminal } => {
                if keys.contains(&crate::util::path_key(path)) {
                    return true;
                }
                let mut node = 0;
                for component in replacement_components(path) {
                    if terminal[node] {
                        return true;
                    }
                    let Some(&next) = edges.get(&(node, component)) else {
                        return false;
                    };
                    node = next;
                }
                // The entry is itself a prefix of some replacement.
                true
            }
        }
    }
}

fn strip_replaced(entry: UndoEntry, replaced: &ReplacedPaths<'_>) -> Option<UndoEntry> {
    if matches!(replaced, ReplacedPaths::Linear([])) {
        return Some(entry);
    }
    match entry {
        UndoEntry::Rename { ref to, .. } if replaced.collides(to) => None,
        UndoEntry::NewFile { ref path, .. } if replaced.collides(path) => None,
        UndoEntry::BatchRename(mut pairs) => {
            pairs.retain(|(_, to)| !replaced.collides(to));
            (!pairs.is_empty()).then_some(UndoEntry::BatchRename(pairs))
        }
        UndoEntry::BatchRenameBack { pairs, current } => {
            let mut kept_pairs = Vec::with_capacity(pairs.len());
            let mut kept_cur = Vec::with_capacity(current.len());
            for (p, c) in pairs.into_iter().zip(current.into_iter()) {
                if !replaced.collides(&p.1) && !replaced.collides(&c) {
                    kept_pairs.push(p);
                    kept_cur.push(c);
                }
            }
            (!kept_pairs.is_empty()).then_some(UndoEntry::BatchRenameBack { pairs: kept_pairs, current: kept_cur })
        }
        UndoEntry::Move(mut pairs) => {
            pairs.retain(|(_, dst)| !replaced.collides(dst));
            (!pairs.is_empty()).then_some(UndoEntry::Move(pairs))
        }
        UndoEntry::MoveBack(mut triples) => {
            triples.retain(|(_, dst, now)| !replaced.collides(dst) && !replaced.collides(now));
            (!triples.is_empty()).then_some(UndoEntry::MoveBack(triples))
        }
        UndoEntry::MoveMerge { mut moves, created_dirs, pruned_dirs } => {
            moves.retain(|(_, dst)| !replaced.collides(dst));
            (!moves.is_empty() || !created_dirs.is_empty() || !pruned_dirs.is_empty())
                .then_some(UndoEntry::MoveMerge { moves, created_dirs, pruned_dirs })
        }
        UndoEntry::MoveMergeBack { mut moves, created_dirs, pruned_dirs } => {
            moves.retain(|(_, dst, now)| !replaced.collides(dst) && !replaced.collides(now));
            (!moves.is_empty() || !created_dirs.is_empty() || !pruned_dirs.is_empty())
                .then_some(UndoEntry::MoveMergeBack { moves, created_dirs, pruned_dirs })
        }
        UndoEntry::CopyManifest { mut files, dirs } => {
            files.retain(|f| !replaced.collides(&f.path));
            (!files.is_empty() || !dirs.is_empty()).then_some(UndoEntry::CopyManifest { files, dirs })
        }
        UndoEntry::Partial { reversible, replacements } => Some(UndoEntry::Partial {
            reversible: reversible.and_then(|inner| strip_replaced(*inner, replaced).map(Box::new)),
            replacements,
        }),
        other => Some(other),
    }
}

/// Invalidates older undo and redo entries across all windows whose targets
/// were overwritten by a later job so neither Ctrl+Z nor Ctrl+Y can move a
/// newly replaced file from another window back to an earlier path.
pub fn invalidate_replaced(paths: &[PathBuf]) {
    if paths.is_empty() {
        return;
    }
    let replaced = ReplacedPaths::new(paths);
    let mut s = STACKS.lock().unwrap_or_else(|e| e.into_inner());
    let old_undo = std::mem::take(&mut s.undo);
    s.undo = old_undo
        .into_iter()
        .filter_map(|se| {
            strip_replaced(se.entry, &replaced).map(|entry| ScopedEntry {
                id: se.id,
                window_id: se.window_id,
                entry,
            })
        })
        .collect();
    let old_redo = std::mem::take(&mut s.redo);
    s.redo = old_redo
        .into_iter()
        .filter_map(|se| {
            strip_replaced(se.entry, &replaced).map(|entry| ScopedEntry {
                id: se.id,
                window_id: se.window_id,
                entry,
            })
        })
        .collect();
    if s.in_flight > 0 {
        s.in_flight_replaced.extend(paths.iter().cloned());
    }
}

#[path = "history_archive_stamp.rs"]
mod stamps;
pub(crate) use stamps::*;

#[cfg(test)]
pub fn record(entry: UndoEntry) {
    record_for_window(folderfox_core::window_id::active_window(), entry);
}

pub fn record_for_window(window_id: u64, entry: UndoEntry) {
    let id = next_entry_id();
    remember_entry_stamp(id, &entry);
    let mut s = STACKS.lock().unwrap_or_else(|e| e.into_inner());
    let window_id = s.resolve_window_id(window_id);
    s.bump_gen(window_id);
    s.undo.push(ScopedEntry { id, window_id, entry });
    trim_stack(&mut s.undo);
    if window_id == 0 {
        s.redo.clear();
    } else {
        s.redo.retain(|r| r.window_id != window_id && r.window_id != 0);
    }
}

/// A copy of the current undo stack, oldest first, for read-only views such as
/// Folder Time Machine.
pub fn undo_snapshot() -> Vec<UndoEntry> {
    STACKS
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .undo
        .iter()
        .map(|s| s.entry.clone())
        .collect()
}

#[cfg(test)]
pub fn undo() -> Result<UndoResult, String> {
    undo_for_window(0)
}

/// RAII guard ensuring `Stacks::in_flight` and `in_flight_replaced` are always
/// cleaned up even if `apply_inverse_entry` panics during unwind.
struct InFlightGuard {
    active: bool,
}

impl InFlightGuard {
    fn new() -> Self {
        Self { active: true }
    }

    fn finish(mut self, s: &mut Stacks) -> Vec<PathBuf> {
        self.active = false;
        let replaced = std::mem::take(&mut s.in_flight_replaced);
        s.in_flight = s.in_flight.saturating_sub(1);
        replaced
    }
}

impl Drop for InFlightGuard {
    fn drop(&mut self) {
        if self.active {
            let mut s = STACKS.lock().unwrap_or_else(|e| e.into_inner());
            s.in_flight = s.in_flight.saturating_sub(1);
            if s.in_flight == 0 {
                s.in_flight_replaced.clear();
            }
        }
    }
}

pub fn undo_for_window(window_id: u64) -> Result<UndoResult, String> {
    let _apply_guard = APPLY_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let (scoped, global_gen_before, win_gen_before) = {
        let mut s = STACKS.lock().unwrap_or_else(|e| e.into_inner());
        let had_other = window_id != 0 && !s.undo.is_empty();
        let e = pop_for_window(&mut s.undo, window_id).ok_or_else(|| {
            if had_other {
                tr("В этом окне нечего отменять").to_string()
            } else {
                tr("Нечего отменять").to_string()
            }
        })?;
        let win_gen = s.window_gen(e.window_id);
        s.in_flight += 1;
        (e, s.record_gen, win_gen)
    };
    let in_flight_guard = InFlightGuard::new();
    let entry_id = scoped.id;
    let owner_win = scoped.window_id;
    let entry = scoped.entry;
    let mut fixed = None;
    // Consume this marker exactly once. Retrying cannot restore an overwritten file.
    if let UndoEntry::Partial { reversible: None, replacements } = &entry {
        drop(in_flight_guard);
        return Err(trf("Замены нельзя отменить ({}). Файлы оставлены в назначении.", &[replacements]));
    }
    let outcome = apply_inverse_entry(entry_id, &entry, false, &mut fixed);
    let mut s = STACKS.lock().unwrap_or_else(|e| e.into_inner());
    let replaced_during = in_flight_guard.finish(&mut s);
    match outcome {
        Ok((inv, res)) => {
            if let Some(inv) = inv
                && let Some(inv) = strip_replaced(inv, &ReplacedPaths::new(&replaced_during))
            {
                // Only push to redo if no new operation was recorded in THIS window while Undo ran.
                if s.window_gen(owner_win) == win_gen_before {
                    s.redo.push(ScopedEntry { id: next_entry_id(), window_id: owner_win, entry: inv });
                    trim_stack(&mut s.redo);
                }
            }
            Ok(res)
        }
        Err(e) => {
            // Keep failed entry below any newer entries recorded during I/O,
            // stripped of any paths replaced while Undo was running.
            if let Some(reinsert) = strip_replaced(fixed.unwrap_or(entry), &ReplacedPaths::new(&replaced_during)) {
                let added = s.record_gen.wrapping_sub(global_gen_before) as usize;
                let pos = s.undo.len().saturating_sub(added);
                s.undo.insert(pos, ScopedEntry { id: entry_id, window_id: owner_win, entry: reinsert });
                trim_stack(&mut s.undo);
            }
            Err(e)
        }
    }
}

#[cfg(test)]
pub fn redo() -> Result<UndoResult, String> {
    redo_for_window(0)
}

pub fn redo_for_window(window_id: u64) -> Result<UndoResult, String> {
    let _apply_guard = APPLY_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let (scoped, global_gen_before, win_gen_before) = {
        let mut s = STACKS.lock().unwrap_or_else(|e| e.into_inner());
        let had_other = window_id != 0 && !s.redo.is_empty();
        let e = pop_for_window(&mut s.redo, window_id).ok_or_else(|| {
            if had_other {
                tr("В этом окне нечего повторять").to_string()
            } else {
                tr("Нечего повторять").to_string()
            }
        })?;
        let win_gen = s.window_gen(e.window_id);
        s.in_flight += 1;
        (e, s.record_gen, win_gen)
    };
    let in_flight_guard = InFlightGuard::new();
    let entry_id = scoped.id;
    let owner_win = scoped.window_id;
    let entry = scoped.entry;
    let mut fixed = None;
    let outcome = apply_inverse_entry(entry_id, &entry, true, &mut fixed);
    let mut s = STACKS.lock().unwrap_or_else(|e| e.into_inner());
    let replaced_during = in_flight_guard.finish(&mut s);
    match outcome {
        Ok((inv, res)) => {
            if let Some(inv) = inv
                && let Some(inv) = strip_replaced(inv, &ReplacedPaths::new(&replaced_during))
            {
                let added = s.record_gen.wrapping_sub(global_gen_before) as usize;
                let pos = s.undo.len().saturating_sub(added);
                let new_id = next_entry_id();
                remember_entry_stamp(new_id, &inv);
                s.undo.insert(pos, ScopedEntry { id: new_id, window_id: owner_win, entry: inv });
                trim_stack(&mut s.undo);
            }
            Ok(res)
        }
        Err(e) => {
            // Do not resurrect cleared redo if a new operation was recorded in THIS window.
            if s.window_gen(owner_win) == win_gen_before
                && let Some(reinsert) = strip_replaced(fixed.unwrap_or(entry), &ReplacedPaths::new(&replaced_during))
            {
                s.redo.push(ScopedEntry { id: entry_id, window_id: owner_win, entry: reinsert });
                trim_stack(&mut s.redo);
            }
            Err(e)
        }
    }
}

fn collect_dirs(paths: impl Iterator<Item = PathBuf>) -> Vec<PathBuf> {
    let mut seen = HashSet::new();
    let mut dirs = Vec::new();
    for p in paths {
        if let Some(parent) = p.parent() {
            let pb = parent.to_path_buf();
            if seen.insert(pb.clone()) {
                dirs.push(pb);
            }
        }
    }
    dirs
}

/// Folders to refresh after an edit inside `archive`: the archive file and its
/// parent folder on disk, plus the archive-joined paths and parent folders of
/// the touched entries (panes browse an archive by joining its path and inner path).
fn archive_dirs<'a>(archive: &Path, inners: impl IntoIterator<Item = &'a str>) -> Vec<PathBuf> {
    let mut seen = HashSet::new();
    let mut dirs = Vec::new();
    let mut add = |p: PathBuf| {
        if !p.as_os_str().is_empty() && seen.insert(p.clone()) {
            dirs.push(p);
        }
    };
    add(archive.to_path_buf());
    if let Some(parent) = archive.parent() {
        add(parent.to_path_buf());
    }
    for inner in inners {
        let inner = inner.trim_matches('/');
        if inner.is_empty() {
            continue;
        }
        add(archive.join(inner));
        if let Some((parent, _)) = inner.rsplit_once('/')
            && !parent.is_empty()
        {
            add(archive.join(parent));
        }
    }
    dirs
}

/// Track even newly created ancestors so a failed merge can unwind them.
fn recreate_dir(path: &Path, created: &mut Vec<PathBuf>) -> std::io::Result<()> {
    use std::io::ErrorKind;
    if path.as_os_str().is_empty() {
        return Ok(());
    }
    match std::fs::create_dir(path) {
        Ok(()) => created.push(path.to_owned()),
        Err(e) if e.kind() == ErrorKind::AlreadyExists && std::fs::symlink_metadata(path)?.is_dir() => {}
        Err(e) if e.kind() == ErrorKind::NotFound => {
            let Some(parent) = path.parent() else { return Err(e) };
            recreate_dir(parent, created)?;
            std::fs::create_dir(path)?;
            created.push(path.to_owned());
        }
        Err(e) => return Err(e),
    }
    Ok(())
}

/// On failure, fixed holds the retry entry if any items changed location.
#[cfg(test)]
fn apply_inverse(entry: &UndoEntry, is_redo: bool, fixed: &mut Option<UndoEntry>) -> Result<(Option<UndoEntry>, UndoResult), String> {
    apply_inverse_with(0, entry, is_redo, fixed, &relocate)
}

fn apply_inverse_entry(
    entry_id: u64,
    entry: &UndoEntry,
    is_redo: bool,
    fixed: &mut Option<UndoEntry>,
) -> Result<(Option<UndoEntry>, UndoResult), String> {
    apply_inverse_with(entry_id, entry, is_redo, fixed, &relocate)
}

/// [`apply_inverse`] with the way items are moved back (tests force the
/// way across disks).
type Relocate<'a> = &'a dyn Fn(&Path, &Path) -> Result<(), crate::ops::Across>;

fn apply_inverse_with(
    entry_id: u64,
    entry: &UndoEntry,
    is_redo: bool,
    fixed: &mut Option<UndoEntry>,
    relocate: Relocate,
) -> Result<(Option<UndoEntry>, UndoResult), String> {
    match entry {
        UndoEntry::Partial { reversible, replacements } => {
            let Some(inner) = reversible else {
                return Err(trf("Замены нельзя отменить ({}). Файлы оставлены в назначении.", &[replacements]));
            };
            let result = apply_inverse_with(entry_id, inner, is_redo, fixed, relocate);
            if let Some(retry) = fixed.take() {
                *fixed = Some(UndoEntry::Partial {
                    reversible: Some(Box::new(retry)),
                    replacements: *replacements,
                });
            }
            let (inverse, mut res) = result?;
            res.message = trf("Отменено частично. Замены оставлены в назначении ({}). {}", &[replacements, &res.message]);
            Ok((inverse, res))
        }
        UndoEntry::Rename { from, to } => {
            safe_rename(to, from)?;
            folderfox_core::tags::queue_moves(&[(to.clone(), from.clone())]);
            let dirs = collect_dirs([from.clone(), to.clone()].into_iter());
            let msg = if is_redo {
                trf("Повторено переименование: {}", &[&crate::fs::display_name(from)])
            } else {
                trf("Отменено переименование: {}", &[&crate::fs::display_name(from)])
            };
            Ok((Some(UndoEntry::Rename { from: to.clone(), to: from.clone() }), UndoResult { message: msg, affected_dirs: dirs }))
        }
        UndoEntry::BatchRename(pairs) | UndoEntry::BatchRenameBack { pairs, .. } => {
            let reversed: Vec<_> = pairs.iter().map(|(a, b)| (b.clone(), a.clone())).collect();
            let mut moves = reversed.clone();
            if let UndoEntry::BatchRenameBack { current, .. } = entry {
                for ((src, _), path) in moves.iter_mut().zip(current) {
                    src.clone_from(path);
                }
            }
            let mut current: Vec<_> = moves.iter().map(|(src, _)| src.clone()).collect();
            if let Err(e) = rename_pairs(&moves, &mut current) {
                let changed: Vec<_> = moves.iter().zip(&current)
                    .filter(|((src, _), now)| src != *now)
                    .map(|((src, _), now)| (src.clone(), now.clone()))
                    .collect();
                if changed.is_empty() {
                    return Err(e);
                }
                folderfox_core::tags::queue_moves(&changed);
                let paths = changed.iter().map(|(_, p)| p.display().to_string()).collect::<Vec<_>>();
                *fixed = Some(UndoEntry::BatchRenameBack { pairs: pairs.clone(), current });
                return Err(format!("{e}. {} {}", tr("остались временные имена:"), paths.join(", ")));
            }
            folderfox_core::tags::queue_moves(&moves);
            let dirs = collect_dirs(reversed.iter().flat_map(|(a, b)| [a.clone(), b.clone()]));
            let msg = if is_redo {
                trf("Повторено переименование ({})", &[&reversed.len()])
            } else {
                trf("Отменено переименование ({})", &[&reversed.len()])
            };
            Ok((Some(UndoEntry::BatchRename(reversed)), UndoResult { message: msg, affected_dirs: dirs }))
        }
        UndoEntry::NewFolder(path) => {
            if is_redo {
                if std::fs::symlink_metadata(path).is_ok() {
                    return Err(tr("Папка уже существует").to_string());
                }
                std::fs::create_dir(path).map_err(|e| e.to_string())?;
                let dirs = collect_dirs([path.clone()].into_iter());
                Ok((
                    Some(UndoEntry::NewFolder(path.clone())),
                    UndoResult { message: trf("Создана папка: {}", &[&crate::fs::display_name(path)]), affected_dirs: dirs },
                ))
            } else {
                if std::fs::symlink_metadata(path).is_err() {
                    return Err(tr("Папка не найдена").to_string());
                }
                std::fs::remove_dir(path).map_err(|_| tr("Папка не пуста или занята").to_string())?;
                let dirs = collect_dirs([path.clone()].into_iter());
                Ok((
                    Some(UndoEntry::NewFolder(path.clone())),
                    UndoResult { message: trf("Удалена новая папка: {}", &[&crate::fs::display_name(path)]), affected_dirs: dirs },
                ))
            }
        }
        UndoEntry::NewFile { path, bytes } => {
            let name = crate::fs::display_name(path);
            let entry = Some(UndoEntry::NewFile { path: path.clone(), bytes: bytes.clone() });
            let dirs = collect_dirs([path.clone()].into_iter());
            if is_redo {
                crate::new_file::write_new(path, bytes).map_err(|e| e.to_string())?;
                Ok((entry, UndoResult { message: trf("Создан файл: {}", &[&name]), affected_dirs: dirs }))
            } else {
                // Only a file nobody has written to yet is removed.
                match std::fs::metadata(path) {
                    Ok(m) if m.len() != bytes.len() as u64 => return Err(tr("Файл уже изменён").to_string()),
                    Ok(_) => {}
                    Err(_) => return Err(tr("Файл не найден").to_string()),
                }
                match std::fs::read(path) {
                    Ok(now) if now == *bytes => {}
                    Ok(_) => return Err(tr("Файл уже изменён").to_string()),
                    Err(_) => return Err(tr("Файл не найден").to_string()),
                }
                std::fs::remove_file(path).map_err(|e| e.to_string())?;
                Ok((entry, UndoResult { message: trf("Удалён новый файл: {}", &[&name]), affected_dirs: dirs }))
            }
        }
        UndoEntry::Move(pairs) => {
            let triples = pairs.iter().map(|(orig, curr)| (orig.clone(), curr.clone(), curr.clone())).collect();
            move_back(triples, is_redo, fixed, relocate)
        }
        UndoEntry::MoveBack(triples) => move_back(triples.clone(), is_redo, fixed, relocate),
        UndoEntry::MoveMerge { moves, created_dirs, pruned_dirs } => {
            let triples = moves.iter().map(|(orig, curr)| (orig.clone(), curr.clone(), curr.clone())).collect();
            apply_move_merge(triples, created_dirs, pruned_dirs, is_redo, fixed, relocate)
        }
        UndoEntry::MoveMergeBack { moves, created_dirs, pruned_dirs } => {
            apply_move_merge(moves.clone(), created_dirs, pruned_dirs, is_redo, fixed, relocate)
        }
        UndoEntry::ArchiveRename { archive, from, to } => {
            let from_name = from.rsplit('/').next().unwrap_or(from.as_str());
            crate::fs::archive::rename_inner_no_record(archive, to, from_name, &folderfox_archive::NoObserver)?;
            let dirs = archive_dirs(archive, [from.as_str(), to.as_str()]);
            crate::ops::note_changed_dirs(dirs.clone());
            let msg = if is_redo {
                trf("Повторено переименование: {}", &[from])
            } else {
                trf("Отменено переименование: {}", &[from])
            };
            Ok((
                Some(UndoEntry::ArchiveRename { archive: archive.clone(), from: to.clone(), to: from.clone() }),
                UndoResult { message: msg, affected_dirs: dirs },
            ))
        }
        UndoEntry::ArchiveAdd { archive, entries } => {
            // Execute owner + stamp check, entry removal, and stamp pop inside
            // the same per-archive lock so a concurrent add/rename in another
            // window can never slip between validation and archive rewrite.
            crate::fs::archive::remove_observed_checked(
                archive,
                entries,
                &folderfox_archive::NoObserver,
                &|arc| check_archive_unchanged(arc, entry_id),
                &|arc| pop_archive_stamp(arc, entry_id),
            )?;
            let dirs = archive_dirs(archive, entries.iter().map(String::as_str));
            crate::ops::note_changed_dirs(dirs.clone());
            let msg = trf("Удалено: {}", &[&entries.join(", ")]);
            Ok((None, UndoResult { message: msg, affected_dirs: dirs }))
        }
        UndoEntry::Copy(created) => {
            let existing: Vec<PathBuf> = created.iter().filter(|p| std::fs::symlink_metadata(p).is_ok()).cloned().collect();
            if existing.is_empty() {
                return Err(tr("Скопированные файлы не найдены").to_string());
            }
            crate::ops::trash_paths(&existing)?;
            let dirs = collect_dirs(existing.iter().cloned());
            Ok((None, UndoResult { message: trf("Копии отправлены в корзину ({})", &[&existing.len()]), affected_dirs: dirs }))
        }
        UndoEntry::CopyManifest { files, dirs } => {
            let mut to_trash = Vec::new();
            let mut kept_modified = 0usize;
            for f in files {
                if std::fs::symlink_metadata(&f.path).is_err() {
                    continue;
                }
                if f.unchanged_on_disk() {
                    to_trash.push(f.path.clone());
                } else {
                    kept_modified += 1;
                }
            }
            if !to_trash.is_empty() {
                crate::ops::trash_paths(&to_trash)?;
            }
            let mut removed_dirs = 0usize;
            let mut kept_dirs = 0usize;
            for d in dirs.iter().rev() {
                if std::fs::symlink_metadata(d).is_err() {
                    continue;
                }
                if std::fs::remove_dir(d).is_ok() {
                    removed_dirs += 1;
                } else {
                    kept_dirs += 1;
                }
            }
            let removed_total = to_trash.len() + removed_dirs;
            let affected = collect_dirs(to_trash.iter().cloned().chain(dirs.iter().cloned()));
            if removed_total == 0 && kept_modified == 0 && kept_dirs == 0 {
                return Err(tr("Скопированные файлы не найдены").to_string());
            }
            let msg = if kept_modified > 0 || kept_dirs > 0 {
                trf(
                    "Копии отправлены в корзину ({}); изменённые или новые элементы сохранены",
                    &[&removed_total],
                )
            } else {
                trf("Копии отправлены в корзину ({})", &[&removed_total])
            };
            Ok((None, UndoResult { message: msg, affected_dirs: affected }))
        }
    }
}

fn apply_move_merge(
    triples: Vec<(PathBuf, PathBuf, PathBuf)>,
    created_dirs: &[PathBuf],
    pruned_dirs: &[PathBuf],
    is_redo: bool,
    fixed: &mut Option<UndoEntry>,
    relocate: Relocate,
) -> Result<(Option<UndoEntry>, UndoResult), String> {
    // 1. Recreate pruned source directories top-down, tracking newly created ones for Redo.
    let mut recreated = Vec::new();
    for d in pruned_dirs {
        if let Err(e) = recreate_dir(d, &mut recreated) {
            for path in recreated.iter().rev() {
                let _ = std::fs::remove_dir(path);
            }
            return Err(format!("{}: {e}", d.display()));
        }
    }
    // 2. Move files back if any were moved.
    let (inv_moves, mut res) = if !triples.is_empty() {
        let mut inner_fixed = None;
        match move_back(triples, is_redo, &mut inner_fixed, relocate) {
            Ok((inv, res)) => {
                let inv_pairs = match inv {
                    Some(UndoEntry::Move(p)) => p,
                    _ => Vec::new(),
                };
                (inv_pairs, res)
            }
            Err(e) => {
                // Roll back any empty directories we just recreated before returning error.
                for d in recreated.iter().rev() {
                    let _ = std::fs::remove_dir(d);
                }
                if let Some(UndoEntry::MoveBack(places)) = inner_fixed {
                    *fixed = Some(UndoEntry::MoveMergeBack {
                        moves: places,
                        created_dirs: created_dirs.to_vec(),
                        pruned_dirs: pruned_dirs.to_vec(),
                    });
                }
                return Err(e);
            }
        }
    } else {
        let n = created_dirs.len().max(pruned_dirs.len());
        let msg = if is_redo {
            trf("Повторено перемещение ({})", &[&n])
        } else {
            trf("Отменено перемещение ({})", &[&n])
        };
        (Vec::new(), UndoResult { message: msg, affected_dirs: Vec::new() })
    };
    // 3. Remove only newly created destination directories that are STILL empty
    // (deepest first), preserving any foreign/user files inside them.
    let mut pruned_for_redo = Vec::new();
    for d in created_dirs.iter().rev() {
        if std::fs::symlink_metadata(d).is_ok() && std::fs::remove_dir(d).is_ok() {
            pruned_for_redo.push(d.clone());
        }
    }
    pruned_for_redo.reverse();
    let dir_affected = collect_dirs(created_dirs.iter().chain(pruned_dirs.iter()).cloned());
    let mut seen_dirs: HashSet<PathBuf> = res.affected_dirs.iter().cloned().collect();
    for d in dir_affected {
        if seen_dirs.insert(d.clone()) {
            res.affected_dirs.push(d);
        }
    }
    let inv = (!inv_moves.is_empty() || !recreated.is_empty() || !pruned_for_redo.is_empty()).then_some(
        UndoEntry::MoveMerge {
            moves: inv_moves,
            created_dirs: recreated,
            pruned_dirs: pruned_for_redo,
        },
    );
    Ok((inv, res))
}

/// Brings each item from where it is now back to where it came from
/// (`(orig, dest, now)`); the inverse moves it to `dest` again. On an error
/// what moved goes back, and `fixed` gets the entry with the real places.
fn move_back(
    triples: Vec<(PathBuf, PathBuf, PathBuf)>,
    is_redo: bool,
    fixed: &mut Option<UndoEntry>,
    relocate: Relocate,
) -> Result<(Option<UndoEntry>, UndoResult), String> {
    // Check every item first, so a doomed undo changes nothing.
    for (orig, _, now) in &triples {
        if std::fs::symlink_metadata(now).is_err() {
            return Err(trf("Не найден файл: {}", &[&crate::fs::display_name(now)]));
        }
        if std::fs::symlink_metadata(orig).is_ok() && !crate::util::path_eq(now, orig) {
            return Err(trf("Уже существует: {}", &[&crate::fs::display_name(orig)]));
        }
    }
    // (original_index, from, to) as moved during this attempt, and the inverse for redo.
    let mut moved: Vec<(usize, PathBuf, PathBuf)> = Vec::with_capacity(triples.len());
    let mut inverse: Vec<(PathBuf, PathBuf)> = Vec::with_capacity(triples.len());
    for (k, (orig, dest, now)) in triples.iter().enumerate() {
        // Already at `orig` from an earlier partial rollback: keep it there.
        if crate::util::path_eq(now, orig) {
            inverse.push((dest.clone(), orig.clone()));
            continue;
        }
        let result = if orig.parent().is_some_and(|p| std::fs::create_dir_all(p).is_err()) {
            Err(crate::ops::Across { message: trf("Не удалось создать папку для {}", &[&crate::fs::display_name(orig)]), now_at: None })
        } else if std::fs::symlink_metadata(orig).is_ok() && !crate::util::path_eq(now, orig) {
            Err(crate::ops::Across { message: trf("Уже существует: {}", &[&crate::fs::display_name(orig)]), now_at: None })
        } else {
            relocate(now, orig)
        };
        let Err(failed) = result else {
            moved.push((k, now.clone(), orig.clone()));
            inverse.push((dest.clone(), orig.clone()));
            continue;
        };
        // Where each item is now, for the entry kept on the stack.
        let mut places = triples.clone();
        if let Some(at) = &failed.now_at {
            places[k].2 = at.clone();
        }
        // Put back what was already moved in this attempt: the entry stays whole.
        for (idx, back_to, back_from) in moved.iter().rev() {
            if let Err(e) = relocate(back_from, back_to) {
                places[*idx].2 = e.now_at.unwrap_or_else(|| back_from.clone());
            }
        }
        let mut message = trf("Не удалось вернуть {}: {}", &[&crate::fs::display_name(now), &failed.message]);
        if let Some(at) = &failed.now_at {
            message = trf("{}. Сейчас он в {}", &[&message, &at.display()]);
        }
        if places != triples {
            *fixed = Some(UndoEntry::MoveBack(places));
        }
        return Err(message);
    }
    let tag_moves: Vec<(PathBuf, PathBuf)> = moved.iter().map(|(_, a, b)| (a.clone(), b.clone())).collect();
    folderfox_core::tags::queue_moves(&tag_moves);
    let dirs = collect_dirs(tag_moves.iter().chain(&inverse).flat_map(|(a, b)| [a.clone(), b.clone()]));
    let msg = if is_redo {
        trf("Повторено перемещение ({})", &[&inverse.len()])
    } else {
        trf("Отменено перемещение ({})", &[&inverse.len()])
    };
    Ok((Some(UndoEntry::Move(inverse)), UndoResult { message: msg, affected_dirs: dirs }))
}

/// A rename, or across file systems (where a rename fails with CrossesDevices) a real move.
fn relocate(from: &Path, to: &Path) -> Result<(), crate::ops::Across> {
    match folderfox_core::fsmove::rename_no_replace(from, to) {
        Ok(()) => {}
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => return Err(crate::ops::Across { message: trf("Уже существует: {}", &[&crate::fs::display_name(to)]), now_at: None }),
        Err(e) if folderfox_core::fsmove::is_cross_device(&e) => crate::ops::move_across(from, to)?,
        Err(e) => return Err(crate::ops::Across { message: format!("{}: {e}", to.display()), now_at: None }),
    }
    // Brought out of the hidden folder a failed undo left it in: it goes too.
    if let Some(stage) = from.parent()
        && stage.file_name().is_some_and(|n| n.to_string_lossy().starts_with(".folderfox-undo-"))
    {
        let _ = std::fs::remove_dir(stage);
    }
    Ok(())
}

fn safe_rename(from: &Path, to: &Path) -> Result<(), String> {
    if std::fs::symlink_metadata(from).is_err() {
        return Err(trf("Не найден файл: {}", &[&crate::fs::display_name(from)]));
    }
    let same_ci = crate::util::path_eq(from, to) && from != to;
    if same_ci {
        return std::fs::rename(from, to).map_err(|e| e.to_string());
    }
    folderfox_core::fsmove::rename_no_replace(from, to).map_err(|e| {
        if e.kind() == std::io::ErrorKind::AlreadyExists {
            trf("Уже существует: {}", &[&crate::fs::display_name(to)])
        } else {
            e.to_string()
        }
    })
}

/// Renames `[(src, dst)]` cleanly, staging through temp names if a cycle or
/// intermediate collision exists among the set itself.
fn rename_pairs(pairs: &[(PathBuf, PathBuf)], current: &mut [PathBuf]) -> Result<(), String> {
    use folderfox_core::fsmove::rename_no_replace;
    let srcs: HashSet<_> = pairs.iter().map(|(s, _)| crate::util::path_key(s)).collect();
    for (src, dst) in pairs {
        if std::fs::symlink_metadata(src).is_err() {
            return Err(trf("Не найден файл: {}", &[&crate::fs::display_name(src)]));
        }
        let dk = crate::util::path_key(dst);
        let sk = crate::util::path_key(src);
        if dk != sk && !srcs.contains(&dk) && std::fs::symlink_metadata(dst).is_ok() {
            return Err(trf("Уже существует: {}", &[&crate::fs::display_name(dst)]));
        }
    }
    // Reserve all endpoints, including names freed during staging. Other
    // files can appear after validation, so every move must refuse replacement.
    let mut reserved = srcs;
    reserved.extend(pairs.iter().map(|(_, dst)| crate::util::path_key(dst)));
    let pid = std::process::id();
    let mut seq = 0u64;
    let mut staged = Vec::with_capacity(pairs.len());
    let mut done = 0;
    let result = (|| -> std::io::Result<()> {
        for (i, (src, _)) in pairs.iter().enumerate() {
            loop {
                let tmp = src.with_file_name(format!(".folderfox-undo-{pid}-{seq}"));
                seq += 1;
                if reserved.contains(&crate::util::path_key(&tmp)) {
                    continue;
                }
                match rename_no_replace(src, &tmp) {
                    Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
                    other => other?,
                }
                current[i].clone_from(&tmp);
                staged.push(tmp);
                break;
            }
        }
        for (i, (_, dst)) in pairs.iter().enumerate() {
            rename_no_replace(&staged[i], dst)?;
            current[i].clone_from(dst);
            done += 1;
        }
        Ok(())
    })();
    if let Err(e) = result {
        // Only roll back paths we actually moved. A failed rollback must
        // never cause a different file at a temporary path to be moved.
        for i in (0..done).rev() {
            if rename_no_replace(&current[i], &staged[i]).is_ok() {
                current[i].clone_from(&staged[i]);
            }
        }
        for i in 0..staged.len() {
            let src = &pairs[i].0;
            if rename_no_replace(&current[i], src).is_ok() {
                current[i].clone_from(src);
            }
        }
        return Err(e.to_string());
    }
    Ok(())
}

#[cfg(test)]
pub(crate) static TEST_HISTORY: std::sync::Mutex<()> = std::sync::Mutex::new(());

#[cfg(test)]
#[path = "history_tests.rs"]
mod tests;
