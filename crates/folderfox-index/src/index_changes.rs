//! What changed on disk since `index.bin` was built, kept per folder.
//!
//! The index on disk is a snapshot. Instead of patching it, FolderFox keeps
//! the current listing of every folder known to have changed since then
//! (created, deleted or renamed entries inside it). A search reads the
//! snapshot and then:
//! - drops a hit when one of its folders is gone or no longer lists it;
//! - adds the entries of the changed folders that match.
//!
//! Only changed folders take memory, so the layer stays small; it is saved
//! next to the index and survives restarts. Sources of "this folder
//! changed": the live watcher while FolderFox runs, the NTFS USN journal
//! (Windows) and a folder mtime sweep (Linux) for what happened while it
//! was closed. A new or moved-in folder is listed with everything inside it,
//! since the snapshot does not know its contents.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

/// Folders listed above this many entries in total: the layer gives up and
/// asks for a full rebuild instead.
pub const MAX_ENTRIES: usize = 300_000;

/// Comparison key of a path or name: case-insensitive on Windows, where
/// `/` and `\` are the same separator.
pub fn key(s: &str) -> String {
    let t = trimmed_key(s);
    if cfg!(windows) { t.replace('/', "\\").to_lowercase() } else { t.to_string() }
}

fn trimmed_key(s: &str) -> &str {
    if cfg!(windows) {
        s.trim_end_matches(['/', '\\'])
    } else {
        s.trim_end_matches('/')
    }
}

#[cfg(windows)]
use self::key as child_key;
#[cfg(not(windows))]
use self::trimmed_key as child_key;

pub(crate) fn sort_children(children: &mut [Child]) {
    children.sort_by(|a, b| child_key(&a.name).cmp(&child_key(&b.name)));
}

fn path_key(p: &Path) -> String {
    key(&p.to_string_lossy())
}

/// One entry of a changed folder.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Child {
    pub name: String,
    pub is_dir: bool,
    /// Size and modification date (seconds), read only for the fast index.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub meta: Option<(u64, u32)>,
}

/// `DirState::mtime` of a folder that is gone (what the sweep reads for a
/// missing folder, so it is not listed again every time).
#[cfg_attr(windows, allow(dead_code))]
pub const GONE: i64 = -1;

/// The current state of a changed folder.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct DirState {
    pub path: PathBuf,
    /// Modification time when listed (seconds since the epoch, `GONE` when gone).
    pub mtime: i64,
    /// Entries sorted by `key(name)`; `None` when the folder is gone.
    pub children: Option<Vec<Child>>,
}

impl DirState {
    fn has_child(&self, name: &str) -> bool {
        let Some(list) = &self.children else { return false };
        let k = child_key(name);
        list.binary_search_by(|c| child_key(&c.name).cmp(&k)).is_ok()
    }
}

/// Lists a folder: `None` when it does not exist (or is not a folder).
#[cfg(test)]
pub type Lister<'a> = dyn Fn(&Path) -> Option<(i64, Vec<Child>)> + 'a;

/// A folder the journal named but that was closed to us when read.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Deferred {
    /// Volume root (`C:\`) and reference number on it.
    pub root: String,
    pub frn: u64,
    /// What happened to it: [`Deferred::NAMED`], [`Deferred::MOVED_IN`], [`Deferred::GROWN`].
    pub kind: u8,
    pub tries: u8,
}

#[cfg_attr(not(any(windows, test)), allow(dead_code))]
impl Deferred {
    pub const NAMED: u8 = 1;
    pub const MOVED_IN: u8 = 2;
    pub const GROWN: u8 = 4;
}

#[derive(Clone, Default, Serialize, Deserialize)]
pub struct Changes {
    /// Build time (seconds) of the index this layer belongs to.
    pub built: u64,
    pub dirs: HashMap<String, DirState>,
    /// NTFS journal positions by volume root (`C:\`): id and next USN.
    #[serde(default)]
    pub journals: HashMap<String, (u64, i64)>,
    /// Looked up again at the next catch-ups.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub deferred: Vec<Deferred>,
    /// Entries listed in all folders (kept for the size limit).
    #[serde(default)]
    entries: usize,
    /// Too much changed: a full rebuild is due.
    #[serde(default)]
    pub overflow: bool,
    /// Changes were left out: only a full rebuild restores them.
    #[serde(default)]
    pub dropped: bool,
    #[serde(skip)]
    pub dirty: bool,
}

impl Changes {
    pub fn new(built: u64) -> Self {
        Self { built, ..Self::default() }
    }

    pub fn len(&self) -> usize {
        self.dirs.len()
    }

    /// Lists `dir` again and records it. A child folder that is new for this
    /// layer (`base_dirs` = child folders the snapshot has, asked only when
    /// the folder had no state yet) is listed with all its contents.
    /// `skip` leaves folders out (excluded or pruned ones).
    /// Snapshot of known child directory names currently in the layer for `dir`.
    pub fn known_child_dirs(&self, dir: &Path) -> Option<HashSet<String>> {
        let k = path_key(dir);
        self.dirs
            .get(&k)
            .map(|st| st.children.iter().flatten().filter(|c| c.is_dir).map(|c| key(&c.name)).collect())
    }

    /// Applies pre-listed directory states computed outside the lock.
    pub fn apply_states(&mut self, states: Vec<(String, PathBuf, i64, Option<Vec<Child>>)>) {
        for (k, path, mtime, children) in states {
            if self.dropped {
                return;
            }
            if self.dirs.get(&k).is_some_and(|st| st.mtime == mtime && st.children == children) {
                continue;
            }
            let old = self.dirs.get(&k).and_then(|s| s.children.as_ref()).map_or(0, Vec::len);
            let new = children.as_ref().map_or(0, Vec::len);
            self.entries = (self.entries + new).saturating_sub(old);
            self.dirs.insert(k, DirState { path, mtime, children });
            self.dirty = true;
            // Past the limit a rescan is due, but changes are still recorded
            // until twice the limit: other roots are not scanned again.
            self.overflow |= self.entries > MAX_ENTRIES;
            if self.entries > 2 * MAX_ENTRIES {
                self.dropped = true;
                return;
            }
        }
    }

    #[cfg(test)]
    pub fn refresh(
        &mut self,
        dir: &Path,
        list: &Lister,
        base_dirs: &dyn Fn(&Path) -> HashSet<String>,
        skip: &dyn Fn(&Path) -> bool,
    ) {
        let mut stack = vec![(dir.to_path_buf(), true)];
        while let Some((d, check_base)) = stack.pop() {
            if self.overflow {
                return;
            }
            if skip(&d) {
                continue;
            }
            let k = path_key(&d);
            let known: HashSet<String> = match self.dirs.get(&k) {
                Some(st) => st.children.iter().flatten().filter(|c| c.is_dir).map(|c| key(&c.name)).collect(),
                None if check_base => base_dirs(&d),
                // A folder found new: nothing of it is in the snapshot.
                None => HashSet::new(),
            };
            let old = self.dirs.get(&k).and_then(|s| s.children.as_ref()).map_or(0, Vec::len);
            let (mtime, children) = match list(&d) {
                Some((m, mut ch)) => {
                    // Excluded and system entries stay out, as in the snapshot.
                    ch.retain(|c| !skip(&d.join(&c.name)));
                    sort_children(&mut ch);
                    (m, Some(ch))
                }
                None => (GONE, None),
            };
            if let Some(ch) = &children {
                for c in ch.iter().filter(|c| c.is_dir && !known.contains(&key(&c.name))) {
                    stack.push((d.join(&c.name), false));
                }
            }
            if self.dirs.get(&k).is_some_and(|st| st.mtime == mtime && st.children == children) {
                continue;
            }
            let new = children.as_ref().map_or(0, Vec::len);
            self.entries = (self.entries + new).saturating_sub(old);
            self.dirs.insert(k, DirState { path: d, mtime, children });
            self.dirty = true;
            if self.entries > MAX_ENTRIES {
                self.overflow = true;
            }
        }
    }

    /// Whether `path` (a hit from the snapshot) still exists as far as the
    /// changed folders tell.
    pub fn visible(&self, path: &Path) -> bool {
        if self.dirs.is_empty() {
            return true;
        }
        if self.dirs.get(&path_key(path)).is_some_and(|s| s.children.is_none()) {
            return false;
        }
        let mut child = path;
        while let Some(parent) = child.parent() {
            if let Some(st) = self.dirs.get(&path_key(parent)) {
                let Some(name) = child.file_name() else { return true };
                if !st.has_child(&name.to_string_lossy()) {
                    return false;
                }
            }
            child = parent;
        }
        true
    }

    /// Entries of the changed folders that are still visible.
    pub fn entries(&self) -> impl Iterator<Item = (PathBuf, bool)> + '_ {
        self.listed().map(|(path, c)| (path, c.is_dir))
    }

    /// The same entries with everything known about them.
    pub(crate) fn listed(&self) -> impl Iterator<Item = (PathBuf, &Child)> + '_ {
        self.dirs
            .values()
            .filter(move |st| self.visible(&st.path))
            .flat_map(|st| st.children.iter().flatten().map(move |c| (st.path.join(&c.name), c)))
    }

    /// Entries listed in all changed folders.
    pub fn entry_count(&self) -> usize {
        self.entries
    }

    /// Drops the folders at or under `dir` (they were scanned into the snapshot).
    pub fn forget_under(&mut self, dir: &Path) {
        let before = self.dirs.len();
        self.dirs.retain(|_, st| !crate::util::path_starts_with(&st.path, dir));
        if self.dirs.len() != before {
            self.entries = self.dirs.values().map(|s| s.children.as_ref().map_or(0, Vec::len)).sum();
            self.dirty = true;
        }
    }
}

/// Lists `dir` from the file system (names that are not UTF-8 are skipped,
/// as in the index). `with_meta` reads sizes and dates too (the fast index).
pub fn list_fs(dir: &Path, with_meta: bool) -> Option<(i64, Vec<Child>)> {
    let meta = std::fs::metadata(dir).ok()?;
    if !meta.is_dir() {
        return None;
    }
    let rd = std::fs::read_dir(dir).ok()?;
    let mut out = Vec::new();
    for e in rd.flatten() {
        let Ok(name) = e.file_name().into_string() else { continue };
        let is_dir = e.file_type().is_ok_and(|t| t.is_dir());
        let meta = if with_meta { e.metadata().ok().map(|m| crate::index::meta_of(&m)) } else { None };
        out.push(Child { name, is_dir, meta });
    }
    Some((mtime_secs(&meta), out))
}

pub fn mtime_secs(meta: &std::fs::Metadata) -> i64 {
    meta.modified()
        .ok()
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map_or(0, |d| d.as_secs() as i64)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn child_order_and_lookup_match_owned_keys() {
        let names = ["z", "a\\", "A", "a/\\/", "a", "a/b", "İ", "é", "\\/"];
        let mut children: Vec<_> = names.iter().enumerate()
            .map(|(i, name)| Child { name: name.to_string(), is_dir: i % 2 == 0, meta: None })
            .collect();
        let mut expected = children.clone();
        expected.sort_by_key(|c| key(&c.name));
        sort_children(&mut children);
        assert_eq!(children, expected);

        let state = DirState { children: Some(children), ..Default::default() };
        for query in names.into_iter().chain(["", "a\\b", "A/B/", "É", "z\\", "missing"]) {
            let found = expected.iter().any(|c| key(&c.name) == key(query));
            assert_eq!(state.has_child(query), found, "{query:?}");
        }
    }

    fn tmp(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("folderfox-changes-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn new_deleted_and_renamed_entries() {
        let root = tmp("basic");
        std::fs::create_dir_all(root.join("old/inner")).unwrap();
        std::fs::write(root.join("old/inner/a.txt"), b"").unwrap();
        std::fs::write(root.join("gone.txt"), b"").unwrap();
        // The snapshot has `old` (with its contents) and `gone.txt`.
        let r2 = root.clone();
        let base = move |d: &Path| -> HashSet<String> {
            if d == r2 { [key("old")].into() } else { HashSet::new() }
        };
        let mut ch = Changes::new(1);
        assert!(ch.visible(&root.join("gone.txt")));

        std::fs::remove_file(root.join("gone.txt")).unwrap();
        std::fs::rename(root.join("old"), root.join("new")).unwrap();
        std::fs::create_dir_all(root.join("fresh/deep")).unwrap();
        std::fs::write(root.join("fresh/deep/b.txt"), b"").unwrap();
        ch.refresh(&root, &|d: &Path| list_fs(d, false), &base, &|_| false);

        assert!(!ch.visible(&root.join("gone.txt")));
        assert!(!ch.visible(&root.join("old/inner/a.txt")));
        let all: Vec<PathBuf> = ch.entries().map(|e| e.0).collect();
        // The renamed folder and the new one are listed with their contents.
        assert!(all.contains(&root.join("new/inner/a.txt")));
        assert!(all.contains(&root.join("fresh/deep/b.txt")));
        assert!(!all.contains(&root.join("gone.txt")));

        // A folder deleted afterwards hides what was listed inside it.
        std::fs::remove_dir_all(root.join("fresh")).unwrap();
        ch.refresh(&root, &|d: &Path| list_fs(d, false), &base, &|_| false);
        let all: Vec<PathBuf> = ch.entries().map(|e| e.0).collect();
        assert!(!all.contains(&root.join("fresh/deep/b.txt")));
        assert!(!ch.visible(&root.join("fresh/deep/b.txt")));
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn known_folders_are_not_relisted() {
        let root = tmp("known");
        std::fs::create_dir_all(root.join("big/x")).unwrap();
        let r2 = root.clone();
        let base = move |d: &Path| -> HashSet<String> {
            if d == r2 { [key("big")].into() } else { HashSet::new() }
        };
        let mut ch = Changes::new(1);
        std::fs::write(root.join("note.txt"), b"").unwrap();
        ch.refresh(&root, &|d: &Path| list_fs(d, false), &base, &|_| false);
        // Only the root itself: `big` is in the snapshot already.
        assert_eq!(ch.len(), 1);
        assert!(ch.visible(&root.join("big/x")));
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn skipped_children_stay_out_and_same_listing_is_not_dirty() {
        let root = tmp("skip");
        std::fs::create_dir_all(root.join("excluded")).unwrap();
        std::fs::write(root.join("a.txt"), b"").unwrap();
        let ex = root.join("excluded");
        let skip = move |p: &Path| p == ex;
        let mut ch = Changes::new(1);
        ch.refresh(&root, &|d: &Path| list_fs(d, false), &|_| HashSet::new(), &skip);
        let all: Vec<PathBuf> = ch.entries().map(|e| e.0).collect();
        assert!(all.contains(&root.join("a.txt")));
        assert!(!all.contains(&root.join("excluded")));
        ch.dirty = false;
        ch.refresh(&root, &|d: &Path| list_fs(d, false), &|_| HashSet::new(), &skip);
        assert!(!ch.dirty, "nothing changed, nothing to save");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn survives_a_round_trip() {
        let mut ch = Changes::new(7);
        ch.dirs.insert(
            key("/a"),
            DirState { path: "/a".into(), mtime: 3, children: Some(vec![Child { name: "b".into(), is_dir: false, meta: None }]) },
        );
        ch.journals.insert("C:\\".into(), (1, 2));
        let text = serde_json::to_string(&ch).unwrap();
        // What the compact index writes has not changed.
        assert!(!text.contains("meta"));
        let back: Changes = serde_json::from_str(&text).unwrap();
        assert_eq!(back.built, 7);
        assert!(!back.visible(Path::new("/a/c")));
        assert!(back.visible(Path::new("/a/b")));
        assert_eq!(back.journals["C:\\"], (1, 2));
    }
}
