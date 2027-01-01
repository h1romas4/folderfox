//! Duplicate file search: group by size, then by a hash of the head and tail,
//! then by the BLAKE3 of the whole file. Hashing runs on several threads; the
//! result does not depend on their timing.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc;
use std::time::SystemTime;

use folderfox_core::hash;

use crate::fs;

#[derive(Clone, Debug)]
pub struct DupeGroup {
    pub size: u64,
    pub digest: [u8; 32],
    pub files: Vec<PathBuf>,
}

/// Threads that hash at the same time. A spinning disk gets one: parallel reads
/// make its head travel and are slower than reading in turn.
fn workers_for(root: &Path) -> usize {
    #[cfg(windows)]
    if folderfox_win::fastcopy::is_rotational_path(root) {
        return 1;
    }
    #[cfg(not(windows))]
    let _ = root;
    std::thread::available_parallelism().map_or(2, |n| n.get().clamp(2, 4))
}

/// Hashes `files` on `workers` threads and calls `on_done` on this thread with
/// the number finished so far. Unreadable files are left out. `None` when
/// cancelled.
fn hash_each(
    files: &[(u64, PathBuf)],
    workers: usize,
    cancel: &AtomicBool,
    hash: impl Fn(&Path, u64) -> Option<[u8; 32]> + Sync,
    mut on_done: impl FnMut(u64),
) -> Option<HashMap<(u64, [u8; 32]), Vec<PathBuf>>> {
    let next = AtomicUsize::new(0);
    let mut found: HashMap<(u64, [u8; 32]), Vec<PathBuf>> = HashMap::new();
    std::thread::scope(|scope| {
        let (send, receive) = mpsc::channel();
        for _ in 0..workers.min(files.len()) {
            let send = send.clone();
            let (next, hash) = (&next, &hash);
            scope.spawn(move || {
                while !cancel.load(Ordering::Relaxed) {
                    let Some((size, path)) = files.get(next.fetch_add(1, Ordering::Relaxed)) else {
                        break;
                    };
                    let _ = send.send((*size, hash(path, *size), path));
                }
            });
        }
        drop(send);
        let mut done = 0u64;
        for (size, digest, path) in receive {
            if let Some(digest) = digest {
                found.entry((size, digest)).or_default().push(path.clone());
            }
            done += 1;
            on_done(done);
        }
    });
    (!cancel.load(Ordering::Relaxed)).then_some(found)
}

/// Keeps the files that still share their key with another file.
fn candidates(groups: HashMap<(u64, [u8; 32]), Vec<PathBuf>>) -> Vec<(u64, PathBuf)> {
    groups
        .into_iter()
        .filter(|(_, v)| v.len() >= 2)
        .flat_map(|((size, _), v)| v.into_iter().map(move |p| (size, p)))
        .collect()
}

/// 3-stage duplicate scan under `root`:
/// 1) exact size (> 0, skipping symlinks)
/// 2) fast 4 KiB head + 4 KiB tail pre-hash for large files (> 8 KiB)
/// 3) full BLAKE3 verification
pub fn scan_dupes(
    root: &Path,
    cancel: &AtomicBool,
    mut on_progress: impl FnMut(u8, u64, u64, u64, u64),
) -> Vec<DupeGroup> {
    let mut by_size: HashMap<u64, Vec<PathBuf>> = HashMap::new();
    let mut stack = vec![root.to_path_buf()];
    let mut dirs = 0u64;
    let mut files = 0u64;

    while let Some(dir) = stack.pop() {
        if cancel.load(Ordering::Relaxed) {
            return Vec::new();
        }
        dirs += 1;
        if let Ok(entries) = fs::list_dir(&dir) {
            for e in entries {
                if e.link {
                    continue;
                }
                if e.is_dir {
                    stack.push(dir.join(&e.name));
                } else if e.size > 0 {
                    files += 1;
                    by_size.entry(e.size).or_default().push(dir.join(&e.name));
                    if files.is_multiple_of(256) {
                        on_progress(1, dirs, files, 0, 0);
                    }
                }
            }
        }
    }
    on_progress(1, dirs, files, 0, 0);

    let same_size: Vec<(u64, PathBuf)> = by_size
        .into_iter()
        .filter(|(_, v)| v.len() >= 2)
        .flat_map(|(size, v)| v.into_iter().map(move |p| (size, p)))
        .collect();
    let workers = workers_for(root);

    let total = same_size.len() as u64;
    on_progress(2, dirs, files, total, 0);
    let by_ht = hash_each(
        &same_size,
        workers,
        cancel,
        |p, size| hash::head_tail_hash(p, size).ok(),
        |done| {
            if done.is_multiple_of(32) || done == total {
                on_progress(2, dirs, files, total, done);
            }
        },
    );
    let Some(by_ht) = by_ht else { return Vec::new() };

    let same_ends = candidates(by_ht);
    let total = same_ends.len() as u64;
    on_progress(3, dirs, files, total, 0);
    let by_digest = hash_each(
        &same_ends,
        workers,
        cancel,
        |p, _| hash::blake3_file(p, cancel).ok(),
        |done| {
            if done.is_multiple_of(8) || done == total {
                on_progress(3, dirs, files, total, done);
            }
        },
    );
    let Some(by_digest) = by_digest else { return Vec::new() };

    let mut groups: Vec<DupeGroup> = by_digest
        .into_iter()
        .filter(|(_, v)| v.len() >= 2)
        .map(|((size, digest), mut files)| {
            files.sort_by_cached_key(|p| {
                let mtime = std::fs::symlink_metadata(p)
                    .and_then(|m| m.modified())
                    .unwrap_or(SystemTime::UNIX_EPOCH);
                (mtime, p.clone())
            });
            DupeGroup { size, digest, files }
        })
        .collect();
    groups.sort_by(|a, b| {
        let wa = a.size.saturating_mul((a.files.len() - 1) as u64);
        let wb = b.size.saturating_mul((b.files.len() - 1) as u64);
        wb.cmp(&wa).then_with(|| a.digest.cmp(&b.digest))
    });
    groups
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_true_duplicates_and_rejects_same_size_different_content() {
        let dir = std::env::temp_dir().join(format!("folderfox-dupes-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("sub")).unwrap();

        let payload = vec![b'A'; 4096];
        let mut alt = payload.clone();
        alt[2048] = b'B'; // same size and same head/tail, differs in middle -> caught by Stage 3!

        std::fs::write(dir.join("a.bin"), &payload).unwrap();
        std::fs::write(dir.join("sub/b.bin"), &payload).unwrap();
        std::fs::write(dir.join("c_diff_mid.bin"), &alt).unwrap();
        std::fs::write(dir.join("empty.txt"), b"").unwrap();
        std::fs::write(dir.join("empty2.txt"), b"").unwrap();

        let cancel = AtomicBool::new(false);
        let groups = scan_dupes(&dir, &cancel, |_, _, _, _, _| {});
        let _ = std::fs::remove_dir_all(&dir);

        assert_eq!(groups.len(), 1);
        assert_eq!(groups[0].size, 4096);
        assert_eq!(groups[0].files.len(), 2);
        assert!(groups[0].files.iter().all(|p| !p.ends_with("c_diff_mid.bin")));
    }

    #[test]
    fn large_files_use_head_tail_prehash_and_full_hash() {
        let dir = std::env::temp_dir().join(format!("folderfox-dupes-large-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();

        const SIZE: usize = 64 * 1024;
        let base = vec![b'Q'; SIZE];
        let mut tail_diff = base.clone();
        tail_diff[SIZE - 100] = b'Z'; // inside the last 4 KiB -> rejected by stage 2
        let mut middle_diff = base.clone();
        middle_diff[SIZE / 2] = b'Z'; // outside head/tail -> rejected only by full BLAKE3

        let a = dir.join("a.bin");
        let b = dir.join("b.bin");
        let tail = dir.join("tail_diff.bin");
        let middle = dir.join("middle_diff.bin");
        std::fs::write(&a, &base).unwrap();
        std::fs::write(&b, &base).unwrap();
        std::fs::write(&tail, &tail_diff).unwrap();
        std::fs::write(&middle, &middle_diff).unwrap();

        // Stage 2 fingerprint: equal head and tail survive, tail diff is rejected.
        let ha = hash::head_tail_hash(&a, SIZE as u64).unwrap();
        assert_eq!(ha, hash::head_tail_hash(&b, SIZE as u64).unwrap());
        assert_eq!(ha, hash::head_tail_hash(&middle, SIZE as u64).unwrap());
        assert_ne!(ha, hash::head_tail_hash(&tail, SIZE as u64).unwrap());

        let cancel = AtomicBool::new(false);
        let groups = scan_dupes(&dir, &cancel, |_, _, _, _, _| {});
        let _ = std::fs::remove_dir_all(&dir);

        assert_eq!(groups.len(), 1);
        assert_eq!(groups[0].size, SIZE as u64);
        let mut files = groups[0].files.clone();
        files.sort();
        assert_eq!(files, vec![a, b]);
    }
}

#[cfg(test)]
#[path = "dupes_bench.rs"]
mod bench;
