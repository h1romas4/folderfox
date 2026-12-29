//! The Shelf: staging basket for collecting files and folders across different
//! locations before copying, moving, or deleting them together.

use std::collections::HashSet;
use std::path::{Path, PathBuf};

#[cfg(windows)]
type Key = String;
#[cfg(not(windows))]
type Key = PathBuf;

fn owned_key(path: &Path) -> Key {
    #[cfg(windows)]
    {
        path.to_string_lossy().to_ascii_lowercase()
    }
    #[cfg(not(windows))]
    {
        path.to_path_buf()
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Shelf {
    items: Vec<PathBuf>,
    index: HashSet<Key>,
}

impl Shelf {
    pub fn items(&self) -> &[PathBuf] {
        &self.items
    }

    pub fn len(&self) -> usize {
        self.items.len()
    }

    pub fn is_empty(&self) -> bool {
        self.items.is_empty()
    }

    pub fn contains(&self, path: &Path) -> bool {
        #[cfg(windows)]
        {
            self.index.contains(&path_key(path))
        }
        #[cfg(not(windows))]
        {
            self.index.contains(path_key(path))
        }
    }

    /// Adds `path` if not already present. Returns true if inserted.
    pub fn add(&mut self, path: PathBuf) -> bool {
        if !self.index.insert(owned_key(&path)) {
            return false;
        }
        self.items.push(path);
        true
    }

    pub fn add_many(&mut self, paths: impl IntoIterator<Item = PathBuf>) -> usize {
        let paths = paths.into_iter();
        let (lower, _) = paths.size_hint();
        if lower > 0 {
            self.index.reserve(lower);
            self.items.reserve(lower);
        }
        let mut added = 0;
        for p in paths {
            if self.add(p) {
                added += 1;
            }
        }
        added
    }

    /// Remove only paths from the completed move, preserving survivor order.
    pub fn remove_many(&mut self, paths: &[PathBuf]) {
        if paths.len() <= 4 {
            for path in paths {
                self.remove(path);
            }
            return;
        }
        let mut removed = false;
        for path in paths {
            #[cfg(windows)]
            let hit = self.index.remove(&path_key(path));
            #[cfg(not(windows))]
            let hit = self.index.remove(path_key(path));
            if hit {
                removed = true;
            }
        }
        if removed {
            #[cfg(windows)]
            self.items.retain(|p| self.index.contains(&path_key(p)));
            #[cfg(not(windows))]
            self.items.retain(|p| self.index.contains(path_key(p)));
        }
    }

    pub fn remove(&mut self, path: &Path) -> bool {
        #[cfg(windows)]
        let hit = self.index.remove(&path_key(path));
        #[cfg(not(windows))]
        let hit = self.index.remove(path_key(path));
        if !hit {
            return false;
        }
        self.items.retain(|p| !same_path(p, path));
        true
    }

    pub fn clear(&mut self) {
        self.items.clear();
        self.index.clear();
    }
}

// Match same_path, including lossy conversion and ASCII-only folding on Windows.
#[cfg(windows)]
fn path_key(path: &Path) -> String {
    path.to_string_lossy().to_ascii_lowercase()
}

#[cfg(not(windows))]
fn path_key(path: &Path) -> &Path {
    path
}

fn same_path(a: &Path, b: &Path) -> bool {
    if cfg!(windows) {
        a.to_string_lossy()
            .eq_ignore_ascii_case(&b.to_string_lossy())
    } else {
        a == b
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn duplicate_heavy_add_many_preserves_order_and_counts() {
        let mut s = Shelf::default();
        let paths: Vec<PathBuf> = ["/a", "/b", "/a", "/c", "/b", "/d", "/a", "/e"]
            .into_iter()
            .map(PathBuf::from)
            .collect();
        assert_eq!(s.add_many(paths.clone()), 5);
        assert_eq!(s.add_many(paths), 0);
        assert_eq!(s.len(), 5);
        assert_eq!(
            s.items(),
            &[
                PathBuf::from("/a"),
                PathBuf::from("/b"),
                PathBuf::from("/c"),
                PathBuf::from("/d"),
                PathBuf::from("/e"),
            ]
        );
        assert!(s.contains(Path::new("/c")));
        assert!(!s.contains(Path::new("/z")));
    }

    #[test]
    fn shelf_deduplicates_and_preserves_order() {
        let mut s = Shelf::default();
        assert!(s.add(PathBuf::from("/a/1.txt")));
        assert!(!s.add(PathBuf::from("/a/1.txt")));
        assert!(s.add(PathBuf::from("/b/2.txt")));
        assert_eq!(s.len(), 2);
        assert!(s.remove(Path::new("/a/1.txt")));
        assert_eq!(s.items(), &[PathBuf::from("/b/2.txt")]);
    }

    #[test]
    fn move_cleanup_matches_platform_path_equality() {
        let mut shelf = Shelf::default();
        shelf.add_many(["first", "a", "middle", "b", "last"].map(PathBuf::from));
        let moved = ["A", "b/.", "missing", "missing", "other"].map(PathBuf::from);
        let mut expected = shelf.clone();
        for path in &moved {
            expected.remove(path);
        }
        shelf.remove_many(&moved);
        assert_eq!(shelf, expected);
    }

    #[test]
    fn batches_match_individual_operations() {
        let mut paths: Vec<_> = ["a", "A", "a/.", "a/", "é", "É", "a", "old", "tail"]
            .into_iter()
            .map(PathBuf::from)
            .collect();
        #[cfg(unix)]
        {
            use std::os::unix::ffi::OsStringExt;
            for byte in [0xfe, 0xff] {
                paths.push(std::ffi::OsString::from_vec(vec![byte]).into());
            }
        }
        #[cfg(windows)]
        {
            use std::os::windows::ffi::OsStringExt;
            for unit in [0xd800, 0xd801] {
                paths.push(std::ffi::OsString::from_wide(&[unit]).into());
            }
        }
        for n in 0..=paths.len() {
            let mut shelf = Shelf::default();
            shelf.add("old".into());
            let mut expected = shelf.clone();
            for p in &paths[..n] {
                expected.add(p.clone());
            }
            assert_eq!(
                shelf.add_many(paths[..n].iter().cloned()),
                expected.len() - 1
            );
            assert_eq!(shelf, expected);
            shelf.add_many(["later", "last"].map(PathBuf::from));
            expected.add("later".into());
            expected.add("last".into());
            for p in &paths[..n] {
                expected.remove(p);
            }
            shelf.remove_many(&paths[..n]);
            assert_eq!(shelf, expected);
        }
    }
}
