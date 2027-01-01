//! Live watching of the indexed folders: watch commands, inotify budget and the watcher thread.

use super::*;

#[cfg_attr(not(any(windows, test)), allow(dead_code))]
#[derive(Debug, PartialEq, Eq)]
pub(super) enum WatchCmdErr {
    ChannelClosed,
    TimedOut,
    Disconnected,
    Watcher(String),
}

#[cfg_attr(not(any(windows, test)), allow(dead_code))]
pub(super) enum WatchCmd {
    Unwatch(PathBuf, std::sync::mpsc::Sender<Result<(), WatchCmdErr>>),
    Watch(PathBuf, std::sync::mpsc::Sender<Result<(), WatchCmdErr>>),
}

#[cfg(windows)]
pub(super) static WATCH_CMD_TX: Mutex<Option<std::sync::mpsc::Sender<WatchCmd>>> = Mutex::new(None);

#[cfg_attr(not(any(windows, test)), allow(dead_code))]
pub(super) fn handle_watch_cmd(watcher: &mut impl notify::Watcher, cmd: WatchCmd) {
    match cmd {
        WatchCmd::Unwatch(root, done) => {
            let res = match watcher.unwatch(&root) {
                Ok(()) => Ok(()),
                // Drive was not watched (e.g. plugged in before startup or already detached):
                // nothing to release, so safe removal must not be blocked.
                Err(e) if matches!(e.kind, notify::ErrorKind::WatchNotFound | notify::ErrorKind::PathNotFound) => Ok(()),
                Err(e) => Err(WatchCmdErr::Watcher(e.to_string())),
            };
            let _ = done.send(res);
        }
        WatchCmd::Watch(root, done) => {
            let res = watcher
                .watch(&root, notify::RecursiveMode::Recursive)
                .map_err(|e| WatchCmdErr::Watcher(e.to_string()));
            let _ = done.send(res);
        }
    }
}

#[cfg_attr(not(any(windows, test)), allow(dead_code))]
pub(super) fn send_watch_cmd(
    tx: &std::sync::mpsc::Sender<WatchCmd>,
    build: impl FnOnce(std::sync::mpsc::Sender<Result<(), WatchCmdErr>>) -> WatchCmd,
    timeout: Duration,
) -> Result<(), WatchCmdErr> {
    let (done_tx, done_rx) = std::sync::mpsc::channel();
    tx.send(build(done_tx)).map_err(|_| WatchCmdErr::ChannelClosed)?;
    match done_rx.recv_timeout(timeout) {
        Ok(res) => res,
        Err(std::sync::mpsc::RecvTimeoutError::Timeout) => Err(WatchCmdErr::TimedOut),
        Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => Err(WatchCmdErr::Disconnected),
    }
}

/// Releases any live `ReadDirectoryChangesW` watch held on `drive` (e.g. on USB safe removal).
/// Returns `true` when the watcher confirmed release (or was not running).
#[cfg(windows)]
pub fn unwatch_drive(drive: char) -> bool {
    let Some(tx) = WATCH_CMD_TX.lock().unwrap_or_else(|e| e.into_inner()).clone() else {
        return true;
    };
    let root = PathBuf::from(format!("{}:\\", drive.to_ascii_uppercase()));
    match send_watch_cmd(&tx, |done| WatchCmd::Unwatch(root.clone(), done), Duration::from_millis(1500)) {
        Ok(()) => true,
        Err(e) => {
            crate::debug_log!("index::unwatch_drive({drive}) failed: {e:?}");
            false
        }
    }
}

/// Re-attaches live `ReadDirectoryChangesW` watching on `drive` after USB reconnect or cancelled eject.
#[cfg(windows)]
pub fn watch_drive(drive: char) {
    let Some(tx) = WATCH_CMD_TX.lock().unwrap_or_else(|e| e.into_inner()).clone() else {
        return;
    };
    let root = PathBuf::from(format!("{}:\\", drive.to_ascii_uppercase()));
    if let Err(e) = send_watch_cmd(&tx, |done| WatchCmd::Watch(root.clone(), done), Duration::from_millis(1500)) {
        crate::debug_log!("index::watch_drive({drive}) failed: {e:?}");
    }
}

/// Folder names left out of the per-directory watch: caches and build
/// output change all the time; the periodic sweep still catches them.
#[cfg(not(any(windows, target_os = "macos")))]
pub(super) const NO_LIVE_WATCH: &[&str] =
    &["node_modules", ".cache", ".cargo", ".rustup", ".npm", ".gradle", ".m2", ".git", "__pycache__", ".venv", "Trash"];

/// Largest watch budget accepted from `FOLDERFOX_MAX_INOTIFY_WATCHES`.
#[cfg(target_os = "linux")]
pub(super) const MAX_INOTIFY_BUDGET: usize = 1_000_000;

/// Linux inotify watch budget: an explicit positive `FOLDERFOX_MAX_INOTIFY_WATCHES`
/// (capped at 1M), else at most a quarter of the system-wide limit, so FolderFox
/// still leaves the rest of the desktop sessions room to watch their folders.
#[cfg(target_os = "linux")]
pub(super) fn inotify_budget_from(env: Option<&str>, max_user_watches: Option<&str>) -> usize {
    if let Some(n) = env.and_then(|s| s.trim().parse::<usize>().ok()).filter(|&n| n > 0) {
        return n.min(MAX_INOTIFY_BUDGET);
    }
    max_user_watches
        .and_then(|s| s.trim().parse::<usize>().ok())
        .map(|max| (max / 4).clamp(512, 65_536))
        .unwrap_or(8192)
}

#[cfg(target_os = "linux")]
pub(super) fn inotify_watch_budget() -> usize {
    let env = std::env::var("FOLDERFOX_MAX_INOTIFY_WATCHES").ok();
    let max_watches = std::fs::read_to_string("/proc/sys/fs/inotify/max_user_watches").ok();
    inotify_budget_from(env.as_deref(), max_watches.as_deref())
}

pub(super) fn queue_change(queue: &Mutex<Vec<PathBuf>>, path: PathBuf) {
    if index_dir().is_some_and(|d| crate::util::path_starts_with(&path, &d)) {
        return;
    }
    if let Ok(mut p) = queue.lock()
        && p.len() < 100_000
    {
        p.push(path);
    }
}

/// Whether changes on disk are being reported right now.
pub fn is_live() -> bool {
    WATCHER_RUNNING.load(Ordering::SeqCst)
}

/// Folders whose contents have no real size (kernel and memory file
/// systems) or would be counted over the network.
pub fn unsized_paths() -> Vec<PathBuf> {
    #[cfg(target_os = "linux")]
    {
        let mut out: Vec<PathBuf> = ["/proc", "/sys", "/dev"].iter().map(PathBuf::from).collect();
        // Files in a tmpfs are real files, only kept in memory.
        out.extend(pruned_mounts(&|fs| fs != "tmpfs" && fs != "ramfs"));
        out
    }
    #[cfg(not(target_os = "linux"))]
    {
        Vec::new()
    }
}

/// Mount points of the `PRUNE_FS` types that `wanted` accepts.
#[cfg(target_os = "linux")]
pub(super) fn pruned_mounts(wanted: &dyn Fn(&str) -> bool) -> Vec<PathBuf> {
    let text = std::fs::read_to_string("/proc/mounts").unwrap_or_default();
    text.lines()
        .filter_map(|line| {
            let mut it = line.split(' ').skip(1);
            let (point, fstype) = (it.next()?, it.next()?);
            (PRUNE_FS.contains(&fstype) && wanted(fstype)).then(|| PathBuf::from(point.replace("\\040", " ")))
        })
        .filter(|p| p != Path::new("/"))
        .collect()
}

/// Starts the live watcher: `ReadDirectoryChangesW` on the fixed drives
/// (Windows), FSEvents on the home folder (macOS), or `inotify` without caches (Linux). Changed
/// folders are listed again in batches; the journal (Windows) and a folder
/// mtime sweep (Linux) catch what changed while FolderFox was closed.
pub fn start_live_watcher() {
    if WATCHER_RUNNING.swap(true, Ordering::SeqCst) {
        return;
    }
    let spawn_reset = FlagReset(&WATCHER_RUNNING);
    let spawned = std::thread::Builder::new().name("folderfox-live-index".into()).spawn(move || {
        let _running = FlagReset(&WATCHER_RUNNING);
        let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        #[cfg(target_os = "linux")]
        use notify::EventKind;
        let (tx, rx) = std::sync::mpsc::channel();
        let Ok(mut watcher) = notify::recommended_watcher(move |res| {
            let _ = tx.send(res);
        }) else {
            return;
        };
        #[cfg(target_os = "linux")]
        let mut watched_inodes: HashMap<PathBuf, (u64, u64)> = HashMap::new();
        #[cfg(target_os = "linux")]
        let mut watched_set: HashSet<(u64, u64)> = HashSet::new();
        #[cfg(target_os = "linux")]
        add_watches(&mut watcher, &mut watched_inodes, &mut watched_set);
        #[cfg(not(target_os = "linux"))]
        add_watches(&mut watcher);
        #[cfg(windows)]
        let watch_cmd_rx = {
            let (utx, urx) = std::sync::mpsc::channel::<WatchCmd>();
            *WATCH_CMD_TX.lock().unwrap_or_else(|e| e.into_inner()) = Some(utx);
            urx
        };
        // What changed while FolderFox was closed.
        SWEEP_DUE.store(false, Ordering::SeqCst);
        let _covered = catch_up_offline();
        #[cfg(windows)]
        if AGE_CHECK.swap(false, Ordering::SeqCst) {
            catchup::refresh_aged(&_covered);
        }
        let mut last_batch = std::time::Instant::now();
        let mut last_save = std::time::Instant::now();
        let mut last_sweep = std::time::Instant::now();
        // Folders where files only grew or shrank: nothing for the search,
        // but their sizes changed.
        let mut grown: HashSet<PathBuf> = HashSet::new();
        let (mut last_sizes, mut last_sizes_save) = (std::time::Instant::now(), std::time::Instant::now());
        loop {
            #[cfg(windows)]
            while let Ok(cmd) = watch_cmd_rx.try_recv() {
                handle_watch_cmd(&mut watcher, cmd);
            }
            match rx.recv_timeout(Duration::from_millis(300)) {
                // No `continue` here: the timed work below must run under
                // any stream of events.
                Ok(Ok(ev)) => 'event: {
                    let action = catchup::classify(&ev);
                    if action == WatchAction::Rescan {
                        SWEEP_DUE.store(true, Ordering::SeqCst);
                    }
                    if action != WatchAction::Names {
                        if action == WatchAction::Data && grown.len() < 10_000 {
                            let own = index_dir();
                            grown.extend(
                                ev.paths
                                    .iter()
                                    .filter_map(|p| p.parent())
                                    .filter(|p| !own.as_ref().is_some_and(|d| crate::util::path_starts_with(p, d)))
                                    .map(Path::to_path_buf),
                            );
                        }
                        break 'event;
                    }
                    #[cfg(target_os = "linux")]
                    if let EventKind::Modify(notify::event::ModifyKind::Name(mode)) = ev.kind {
                        handle_rename_watches(mode, &ev.paths, &mut watcher, &mut watched_inodes, &mut watched_set);
                    }
                    let renamed_in = catchup::renamed_in(&ev);
                    for path in ev.paths {
                        if renamed_in && std::fs::symlink_metadata(&path).is_ok_and(|m| m.is_dir()) {
                            queue_change(&MOVED_IN, path.clone());
                        }
                        #[cfg(target_os = "linux")]
                        if matches!(ev.kind, EventKind::Remove(_))
                            && let Some(ino) = watched_inodes.remove(&path)
                            && watched_set.remove(&ino)
                        {
                            decrement_watched(1);
                        }
                        #[cfg(target_os = "linux")]
                        if matches!(ev.kind, EventKind::Create(_))
                            && std::fs::symlink_metadata(&path).is_ok_and(|m| m.is_dir() && !m.file_type().is_symlink())
                        {
                            watch_tree(&mut watcher, &path, &mut watched_inodes, &mut watched_set);
                        }
                        if let Some(parent) = path.parent() {
                            queue_change(&PENDING, parent.to_path_buf());
                        }
                    }
                }
                Ok(Err(_)) | Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {}
                Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => break,
            }
            if last_batch.elapsed() >= Duration::from_millis(300) {
                last_batch = std::time::Instant::now();
                let mut batch = std::mem::take(&mut *PENDING.lock().unwrap_or_else(|e| e.into_inner()));
                batch.sort();
                batch.dedup();
                let moved = std::mem::take(&mut *MOVED_IN.lock().unwrap_or_else(|e| e.into_inner()));
                if !batch.is_empty() || !moved.is_empty() {
                    refresh_dirs(batch, moved);
                }
            }
            if last_sizes.elapsed() >= Duration::from_secs(5) && !grown.is_empty() {
                last_sizes = std::time::Instant::now();
                crate::folder_sizes::refresh(&grown.drain().collect::<Vec<_>>());
            }
            if last_sizes_save.elapsed() >= Duration::from_secs(600) {
                last_sizes_save = std::time::Instant::now();
                crate::folder_sizes::save();
            }
            if last_save.elapsed() >= Duration::from_secs(10) {
                last_save = std::time::Instant::now();
                save_changes(&mut changes());
            }
            let since = last_sweep.elapsed();
            if since >= SWEEP_EVERY || (since >= SWEEP_GAP && SWEEP_DUE.load(Ordering::SeqCst)) {
                SWEEP_DUE.store(false, Ordering::SeqCst);
                last_sweep = std::time::Instant::now();
                catch_up_offline();
            }
        }
        }));
    });
    if spawned.is_ok() {
        std::mem::forget(spawn_reset);
    }
    // Otherwise `spawn_reset` drops here and clears `WATCHER_RUNNING`.
}

/// How often the journal (Windows) / folder mtimes (Linux) are checked
/// while running: changes the live watch does not see (folders left out of
/// it, other mounts) show up at the latest after this.
#[cfg(windows)]
pub(super) const SWEEP_EVERY: Duration = Duration::from_secs(60);
#[cfg(not(windows))]
pub(super) const SWEEP_EVERY: Duration = Duration::from_secs(30 * 60);

// FSEvents already watches recursively. Registering every directory separately
// would rebuild the stream on each call and exhaust notify's watch limit.
#[cfg(any(windows, target_os = "macos"))]
pub(super) fn add_watches(watcher: &mut notify::RecommendedWatcher) {
    use notify::{RecursiveMode, Watcher as _};
    let mut n = 0;
    for root in default_roots() {
        if watcher.watch(&root, RecursiveMode::Recursive).is_ok() {
            n += 1;
        }
    }
    WATCHED.store(n, Ordering::Relaxed);
}

#[cfg(target_os = "linux")]
pub(super) fn decrement_watched(n: u64) {
    if n == 0 {
        return;
    }
    let _ = WATCHED.try_update(Ordering::Relaxed, Ordering::Relaxed, |v| {
        Some(v.saturating_sub(n))
    });
}

/// Removes `path` and any watched descendants from `watched_inodes`/`watched_set`.
/// Returns `(removed_paths, newly_removed_inodes)` so the caller can drop stale
/// OS watches and adjust `WATCHED`.
#[cfg(target_os = "linux")]
pub(super) fn remove_watched_subtree(
    path: &Path,
    watched_inodes: &mut HashMap<PathBuf, (u64, u64)>,
    watched_set: &mut HashSet<(u64, u64)>,
) -> (Vec<PathBuf>, u64) {
    if !watched_inodes.contains_key(path) {
        return (Vec::new(), 0);
    }
    let keys: Vec<PathBuf> = watched_inodes
        .keys()
        .filter(|p| *p == path || p.starts_with(path))
        .cloned()
        .collect();
    let mut dropped = 0u64;
    for key in &keys {
        if let Some(ino) = watched_inodes.remove(key)
            && watched_set.remove(&ino)
        {
            dropped += 1;
        }
    }
    (keys, dropped)
}

#[cfg(target_os = "linux")]
pub(super) fn path_dev_ino(path: &Path) -> Option<(u64, u64)> {
    use std::os::unix::fs::MetadataExt as _;
    std::fs::symlink_metadata(path).ok().map(|m| (m.dev(), m.ino()))
}

/// Updates `watched_inodes`/`watched_set` for a Linux rename event.
///
/// `notify` removes the OS watch on `IN_MOVED_FROM` and on any replaced entry
/// at `IN_MOVED_TO`, so stale entries (and their descendants) must be cleared
/// before re-watching the destination directory.
#[cfg(target_os = "linux")]
pub(super) fn handle_rename_watches(
    kind: notify::event::RenameMode,
    paths: &[PathBuf],
    watcher: &mut notify::RecommendedWatcher,
    watched_inodes: &mut HashMap<PathBuf, (u64, u64)>,
    watched_set: &mut HashSet<(u64, u64)>,
) {
    use notify::{Watcher as _, event::RenameMode};
    let drop_prefix = |p: &Path,
                       watcher: &mut notify::RecommendedWatcher,
                       watched_inodes: &mut HashMap<PathBuf, (u64, u64)>,
                       watched_set: &mut HashSet<(u64, u64)>| {
        let (removed, dropped) = remove_watched_subtree(p, watched_inodes, watched_set);
        decrement_watched(dropped);
        for old in removed {
            let _ = watcher.unwatch(&old);
        }
    };
    let watch_if_dir = |p: &Path,
                        watcher: &mut notify::RecommendedWatcher,
                        watched_inodes: &mut HashMap<PathBuf, (u64, u64)>,
                        watched_set: &mut HashSet<(u64, u64)>| {
        if !watched_inodes.contains_key(p)
            && std::fs::symlink_metadata(p).is_ok_and(|m| m.is_dir() && !m.file_type().is_symlink())
        {
            watch_tree(watcher, p, watched_inodes, watched_set);
        }
    };
    match kind {
        RenameMode::From => {
            for p in paths {
                drop_prefix(p, watcher, watched_inodes, watched_set);
            }
        }
        RenameMode::To => {
            for p in paths {
                // Clear any stale watch if a rename replaced an existing directory.
                drop_prefix(p, watcher, watched_inodes, watched_set);
                watch_if_dir(p, watcher, watched_inodes, watched_set);
            }
        }
        RenameMode::Both => {
            if let Some(from) = paths.first() {
                drop_prefix(from, watcher, watched_inodes, watched_set);
            }
            if let Some(to) = paths.get(1) {
                let stale = watched_inodes.get(to).is_some_and(|old| path_dev_ino(to).as_ref() != Some(old));
                if stale {
                    drop_prefix(to, watcher, watched_inodes, watched_set);
                }
                watch_if_dir(to, watcher, watched_inodes, watched_set);
            }
        }
        _ => {
            for p in paths {
                drop_prefix(p, watcher, watched_inodes, watched_set);
                watch_if_dir(p, watcher, watched_inodes, watched_set);
            }
        }
    }
}

#[cfg(target_os = "linux")]
pub(super) fn add_watches(
    watcher: &mut notify::RecommendedWatcher,
    watched_inodes: &mut HashMap<PathBuf, (u64, u64)>,
    watched_set: &mut HashSet<(u64, u64)>,
) {
    WATCHED.store(0, Ordering::Relaxed);
    WATCH_LIMIT.store(false, Ordering::Relaxed);
    if let Some(home) = dirs::home_dir() {
        watch_tree(watcher, &home, watched_inodes, watched_set);
    }
}

#[cfg(not(any(windows, target_os = "linux", target_os = "macos")))]
pub(super) fn add_watches(watcher: &mut notify::RecommendedWatcher) {
    WATCHED.store(0, Ordering::Relaxed);
    WATCH_LIMIT.store(false, Ordering::Relaxed);
    if let Some(home) = dirs::home_dir() {
        watch_tree(watcher, &home);
    }
}

/// Watches `root` and the folders under it one by one, leaving out caches.
#[cfg(not(any(windows, target_os = "macos")))]
pub(super) fn watch_tree(
    watcher: &mut notify::RecommendedWatcher,
    root: &Path,
    #[cfg(target_os = "linux")] watched_inodes: &mut HashMap<PathBuf, (u64, u64)>,
    #[cfg(target_os = "linux")] watched_set: &mut HashSet<(u64, u64)>,
) {
    use notify::{RecursiveMode, Watcher as _};
    let excluded = config().excluded;
    if root.file_name().is_some_and(|name| NO_LIVE_WATCH.iter().any(|n| name == *n)) {
        return;
    }
    #[cfg(target_os = "linux")]
    let budget = inotify_watch_budget();
    // BFS so top-level folders across the tree get watches before one deep subtree
    // consumes the entire inotify watch budget.
    let mut queue = std::collections::VecDeque::from([root.to_path_buf()]);
    while let Some(dir) = queue.pop_front() {
        if WATCH_LIMIT.load(Ordering::Relaxed) {
            return;
        }
        #[cfg(target_os = "linux")]
        if WATCHED.load(Ordering::Relaxed) as usize >= budget {
            WATCH_LIMIT.store(true, Ordering::Relaxed);
            return;
        }
        if excluded.iter().any(|e| crate::util::path_starts_with(&dir, e)) {
            continue;
        }
        #[cfg(target_os = "linux")]
        let inode = {
            use std::os::unix::fs::MetadataExt as _;
            std::fs::symlink_metadata(&dir).ok().map(|m| (m.dev(), m.ino()))
        };
        #[cfg(target_os = "linux")]
        if let Some(ino) = inode
            && watched_set.contains(&ino)
        {
            continue;
        }
        match watcher.watch(&dir, RecursiveMode::NonRecursive) {
            Ok(()) => {
                #[cfg(target_os = "linux")]
                let is_new = inode
                    .map(|ino| {
                        let inserted = watched_set.insert(ino);
                        if inserted {
                            watched_inodes.insert(dir.clone(), ino);
                        }
                        inserted
                    })
                    .unwrap_or(true);
                #[cfg(not(target_os = "linux"))]
                let is_new = true;
                if is_new {
                    WATCHED.fetch_add(1, Ordering::Relaxed);
                }
            }
            Err(e) if matches!(e.kind, notify::ErrorKind::MaxFilesWatch) => {
                WATCH_LIMIT.store(true, Ordering::Relaxed);
                return;
            }
            Err(_) => continue,
        }
        let Ok(rd) = std::fs::read_dir(&dir) else { continue };
        for e in rd.flatten() {
            if !e.file_type().is_ok_and(|t| t.is_dir()) {
                continue;
            }
            let name = e.file_name();
            if NO_LIVE_WATCH.iter().any(|n| name == *n) {
                continue;
            }
            queue.push_back(e.path());
        }
    }
}
