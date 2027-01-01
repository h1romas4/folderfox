//! Folder totals from the fast index: a figure to show while the folder is
//! being walked. A child of `index`.
//!
//! Never more than provisional: a file written in place changes neither the
//! snapshot nor the change layer.

use super::fast_format::Segment;
use super::*;
use std::sync::Arc;

pub struct IndexSizes {
    seg: Arc<Segment>,
    changes: Changes,
    skip: Vec<PathBuf>,
}

impl IndexSizes {
    /// `None` without a fast index that is turned on and recent enough: as
    /// old as a saved total may be.
    pub fn open() -> Option<IndexSizes> {
        if !config().fast {
            return None;
        }
        let file = index_file()?;
        let (idx, changes) = open_snapshot(&file).ok().map(|(idx, layer)| (idx, layer.clone()))?;
        Self::of_snapshot(idx, changes, skip_list())
    }

    pub(super) fn of_snapshot(idx: Snapshot, changes: Changes, skip: Vec<PathBuf>) -> Option<IndexSizes> {
        let Snapshot::Fast(seg) = idx else { return None };
        let age = SystemTime::now().duration_since(UNIX_EPOCH + Duration::from_secs(seg.built)).unwrap_or_default();
        let recent = age < Duration::from_secs(crate::folder_sizes::FORGET_AFTER.into());
        (recent && !changes.overflow).then_some(IndexSizes { seg, changes, skip })
    }

    /// Bytes of the files under `dir`, counted as the walk does (every hard
    /// link, no links followed). `None` when the index does not have all of
    /// it: not indexed, something inside left out, or sizes not read.
    pub fn total(&self, dir: &Path, stop: &AtomicBool) -> Option<u64> {
        if self.skip.iter().any(|s| crate::util::path_starts_with(s, dir) || crate::util::path_starts_with(dir, s)) {
            return None;
        }
        // Paths are only needed to look folders up in the change layer.
        let layered = !self.changes.dirs.is_empty();
        if layered && !self.changes.visible(dir) {
            return None;
        }
        let state = |path: &Path| self.changes.dirs.get(&crate::index_changes::key(&path.to_string_lossy()));
        let top = self.seg.find(dir);
        match state(dir) {
            Some(st) if st.children.is_none() => return None,
            None if !top.is_some_and(|i| self.seg.is_dir(i)) => return None,
            _ => {}
        }
        let mut total = 0u64;
        let mut stack = vec![(dir.to_path_buf(), top)];
        while let Some((path, at)) = stack.pop() {
            if stop.load(Ordering::Relaxed) {
                return None;
            }
            if let Some(st) = layered.then(|| state(&path)).flatten() {
                // Gone, or not readable: the walk counts it as empty.
                for c in st.children.iter().flatten() {
                    if c.is_dir {
                        stack.push((path.join(&c.name), at.and_then(|at| self.seg.child(at, &c.name))));
                    } else {
                        total = total.saturating_add(c.meta?.0);
                    }
                }
                continue;
            }
            // A folder neither listed since nor in the snapshot is unknown.
            for c in self.seg.children(at?) {
                if !self.seg.is_dir(c) {
                    total = total.saturating_add(self.seg.meta(c)?.0);
                } else if layered {
                    stack.push((path.join(self.seg.name(c)), Some(c)));
                } else {
                    stack.push((PathBuf::new(), Some(c)));
                }
            }
        }
        Some(total)
    }
}
