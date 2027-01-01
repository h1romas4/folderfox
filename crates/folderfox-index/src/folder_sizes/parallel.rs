//! The walk of [`super::scan`] on several threads. Folders are taken from a
//! shared stack; a folder is stored once all folders inside are, so the totals
//! are the ones the serial walk would store.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex};

use super::{MAX_DEPTH, Reuse, Store, list, lock, now, scan};

/// More threads gain little: the file system locks become the limit.
const MAX_WORKERS: usize = 4;

/// Threads that may list `dir` at once. A spinning or network drive gets one:
/// parallel requests make the head travel or only queue on the wire.
pub(super) fn workers_for(dir: &Path) -> usize {
    if is_slow(dir) {
        return 1;
    }
    std::thread::available_parallelism().map_or(1, |n| n.get().min(MAX_WORKERS))
}

#[cfg(windows)]
fn is_slow(dir: &Path) -> bool {
    folderfox_win::fastcopy::is_slow_path(dir)
}

/// The kernel says so for the block device (virtual disks often claim to spin).
/// Network mounts and file systems without one device (btrfs, ZFS) have no
/// such file; the former are told apart by name in `/proc/mounts`.
#[cfg(target_os = "linux")]
fn is_slow(dir: &Path) -> bool {
    use std::os::unix::fs::MetadataExt as _;
    let Ok(meta) = std::fs::metadata(dir) else { return false };
    let dev = meta.dev();
    let (major, minor) = (libc::major(dev), libc::minor(dev));
    if major == 0 {
        let mounts = std::fs::read_to_string("/proc/mounts").unwrap_or_default();
        return mounted_type(&mounts, dir).is_some_and(is_network_type);
    }
    let device = format!("/sys/dev/block/{major}:{minor}");
    // A partition has no queue of its own: its disk's is one level up.
    ["queue/rotational", "../queue/rotational"]
        .iter()
        .find_map(|f| std::fs::read_to_string(format!("{device}/{f}")).ok())
        .is_some_and(|v| v.trim() == "1")
}

#[cfg(target_os = "linux")]
fn mounted_type<'a>(mounts: &'a str, dir: &Path) -> Option<&'a str> {
    mounts
        .lines()
        .filter_map(|line| {
            let mut it = line.split(' ').skip(1);
            let (point, kind) = (it.next()?, it.next()?);
            let point = point.replace("\\040", " ");
            dir.starts_with(&point).then_some((point.len(), kind))
        })
        // The longest mount point; of equal ones the later mount wins.
        .max_by_key(|&(len, _)| len)
        .map(|(_, kind)| kind)
}

#[cfg(target_os = "linux")]
fn is_network_type(kind: &str) -> bool {
    kind.starts_with("nfs")
        || kind.starts_with("fuse")
        || matches!(kind, "cifs" | "smb3" | "smbfs" | "9p" | "ceph" | "afs" | "ncpfs" | "virtiofs")
}

#[cfg(target_os = "macos")]
fn is_slow(dir: &Path) -> bool {
    use std::os::unix::ffi::OsStrExt as _;
    let Ok(path) = std::ffi::CString::new(dir.as_os_str().as_bytes()) else { return false };
    // SAFETY: `statfs` is plain data, the path is NUL-terminated.
    let mut s: libc::statfs = unsafe { std::mem::zeroed() };
    unsafe { libc::statfs(path.as_ptr(), &mut s) == 0 && s.f_flags & libc::MNT_LOCAL as u32 == 0 }
}

#[cfg(not(any(windows, target_os = "linux", target_os = "macos")))]
fn is_slow(_: &Path) -> bool {
    false
}

/// A listed folder waiting for the folders inside.
struct Node {
    path: PathBuf,
    /// When it was listed.
    at: u32,
    depth: usize,
    total: Mutex<u64>,
    /// Folders inside not finished yet, plus one while they are queued.
    pending: AtomicUsize,
    parent: Option<Arc<Node>>,
}

struct Task {
    path: PathBuf,
    parent: Option<Arc<Node>>,
    depth: usize,
}

#[derive(Default)]
struct Queue {
    tasks: Vec<Task>,
    /// Tasks taken and not finished.
    active: usize,
}

struct Walk<'a> {
    store: &'a Mutex<Store>,
    reuse: Reuse,
    skip: &'a [PathBuf],
    stop: &'a AtomicBool,
    queue: Mutex<Queue>,
    changed: Condvar,
    result: Mutex<Option<u64>>,
}

/// Marks a taken task finished, also when its thread panics: the others must
/// not wait for it forever.
struct Taken<'w, 'a>(&'w Walk<'a>);

impl Drop for Taken<'_, '_> {
    fn drop(&mut self) {
        self.0.queue.lock().unwrap_or_else(|e| e.into_inner()).active -= 1;
        self.0.changed.notify_all();
    }
}

impl Walk<'_> {
    fn take(&self) -> Option<Task> {
        let mut q = self.queue.lock().unwrap_or_else(|e| e.into_inner());
        loop {
            if self.stop.load(Ordering::Relaxed) {
                break;
            }
            if let Some(task) = q.tasks.pop() {
                q.active += 1;
                return Some(task);
            }
            if q.active == 0 {
                break;
            }
            q = self.changed.wait(q).unwrap_or_else(|e| e.into_inner());
        }
        drop(q);
        self.changed.notify_all();
        None
    }

    /// Lists the folder of `task` and queues the folders inside. Returns
    /// whether more than one thread has something to do.
    fn run(&self, task: Task) -> bool {
        // The moment before listing: a later change makes the total look old.
        let at = now();
        let Some((mut total, dirs)) = list(&task.path) else {
            // A folder without access counts as empty.
            self.finished(task.parent, 0);
            return false;
        };
        let mut unknown = Vec::new();
        for (child, mtime) in dirs {
            if self.skip.contains(&child) {
                continue;
            }
            let known = match self.reuse {
                Reuse::Since(t) => lock(self.store).get(&child).filter(|k| k.checked >= t && k.checked > mtime),
                Reuse::Nothing => None,
            };
            match known {
                Some(k) => total = total.saturating_add(k.bytes),
                // Deeper than allowed counts as nothing.
                None if task.depth < MAX_DEPTH => unknown.push(child),
                None => {}
            }
        }
        let node = Node {
            path: task.path,
            at,
            depth: task.depth,
            total: Mutex::new(total),
            pending: AtomicUsize::new(unknown.len() + 1),
            parent: task.parent,
        };
        if unknown.is_empty() {
            self.save(&node, total);
            self.finished(node.parent, total);
            return false;
        }
        let node = Arc::new(node);
        let surplus = {
            let mut q = self.queue.lock().unwrap_or_else(|e| e.into_inner());
            q.tasks.extend(unknown.into_iter().rev().map(|path| Task {
                path,
                parent: Some(node.clone()),
                depth: node.depth + 1,
            }));
            q.tasks.len() > 1
        };
        self.changed.notify_all();
        // Its own share of `pending`: all the folders inside are queued.
        self.finished(Some(node), 0);
        surplus
    }

    fn save(&self, node: &Node, total: u64) {
        if node.depth == 0 {
            lock(self.store).set(&node.path, total, node.at);
            *self.result.lock().unwrap_or_else(|e| e.into_inner()) = Some(total);
        } else {
            lock(self.store).put(&node.path, total, node.at);
        }
    }

    /// Adds `bytes` to `node` and stores it, and the folders above, when
    /// nothing inside is left. `None`: the start folder cannot be listed.
    fn finished(&self, mut node: Option<Arc<Node>>, mut bytes: u64) {
        while let Some(n) = node {
            // Saturating: sizes of sparse files may add up past `u64`.
            {
                let mut total = n.total.lock().unwrap_or_else(|e| e.into_inner());
                *total = total.saturating_add(bytes);
            }
            if n.pending.fetch_sub(1, Ordering::AcqRel) != 1 || self.stop.load(Ordering::Relaxed) {
                return;
            }
            bytes = *n.total.lock().unwrap_or_else(|e| e.into_inner());
            self.save(&n, bytes);
            node = n.parent.clone();
        }
    }

    fn work(&self) {
        while let Some(task) = self.take() {
            let _taken = Taken(self);
            self.run(task);
        }
    }
}

/// [`scan`] of `dir` from the top, on up to `workers` threads.
pub(super) fn scan_on(
    workers: usize,
    store: &Mutex<Store>,
    dir: &Path,
    reuse: Reuse,
    skip: &[PathBuf],
    stop: &AtomicBool,
) -> Option<u64> {
    if workers <= 1 {
        return scan(store, dir, reuse, skip, stop, 0);
    }
    let walk = Walk {
        store,
        reuse,
        skip,
        stop,
        queue: Mutex::new(Queue {
            tasks: vec![Task { path: dir.to_path_buf(), parent: None, depth: 0 }],
            active: 0,
        }),
        changed: Condvar::new(),
        result: Mutex::new(None),
    };
    std::thread::scope(|scope| {
        let mut alone = true;
        while let Some(task) = walk.take() {
            let _taken = Taken(&walk);
            // Small folders are done before a second thread would start.
            if walk.run(task) && std::mem::take(&mut alone) {
                for _ in 1..workers {
                    scope.spawn(|| walk.work());
                }
            }
        }
    });
    walk.result.into_inner().unwrap_or_else(|e| e.into_inner())
}

#[cfg(test)]
#[path = "parallel_tests.rs"]
mod tests;
