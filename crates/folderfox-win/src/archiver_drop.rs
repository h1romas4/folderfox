//! Stage extracted files synchronously before returning from an OLE drop.
use std::fs;
use std::io;
use std::path::{Component, Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, SystemTime};

pub struct ProtectedDrop {
    pub paths: Vec<PathBuf>,
    /// Move into the queued transfer so closing its window cannot remove live files.
    pub guard: DropGuard,
}

#[derive(Clone)]
pub struct DropGuard {
    _dir: Arc<StagingDir>,
}

const LEASE: &str = ".in-use";

struct StagingDir {
    path: PathBuf,
    lease: Option<fs::File>,
}

impl Drop for StagingDir {
    fn drop(&mut self) {
        drop(self.lease.take());
        let _ = fs::remove_dir_all(&self.path);
    }
}

fn matches_root(path: &Path, root: &Path) -> bool {
    let mut parts = path.components();
    for expected in root.components() {
        let Some(actual) = parts.next() else {
            return false;
        };
        #[cfg(windows)]
        if let (Component::Prefix(a), Component::Prefix(b)) = (actual, expected) {
            use std::path::Prefix::{Disk, VerbatimDisk};
            if let (Disk(x) | VerbatimDisk(x), Disk(y) | VerbatimDisk(y)) = (a.kind(), b.kind())
                && x.eq_ignore_ascii_case(&y)
            {
                continue;
            }
        }
        if !actual
            .as_os_str()
            .eq_ignore_ascii_case(expected.as_os_str())
        {
            return false;
        }
    }
    let Some(Component::Normal(first)) = parts.next() else {
        return false;
    };
    let name = first.as_encoded_bytes();
    [b"7z".as_slice(), b"rar$"].iter().any(|prefix| {
        name.get(..prefix.len())
            .is_some_and(|s| s.eq_ignore_ascii_case(prefix))
    }) && parts.all(|part| matches!(part, Component::Normal(_) | Component::CurDir))
}

fn is_link(meta: &fs::Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        use windows::Win32::Storage::FileSystem::FILE_ATTRIBUTE_REPARSE_POINT;
        if meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT.0 != 0 {
            return true;
        }
    }
    meta.is_symlink()
}

fn stage(src: &Path, dst: &Path) -> io::Result<bool> {
    let meta = fs::symlink_metadata(src)?;
    if is_link(&meta) {
        return Ok(false);
    }
    if meta.is_dir() {
        fs::create_dir(dst)?;
        for entry in fs::read_dir(src)? {
            let entry = entry?;
            stage(&entry.path(), &dst.join(entry.file_name()))?;
        }
    } else if meta.is_file() {
        if fs::hard_link(src, dst).is_err() {
            fs::copy(src, dst)?;
        }
    } else {
        return Ok(false);
    }
    Ok(true)
}

fn create_drop_dir(root: &Path) -> io::Result<PathBuf> {
    static SEQ: AtomicU64 = AtomicU64::new(0);
    loop {
        let seq = SEQ.fetch_add(1, Ordering::Relaxed);
        let dir = root.join(format!("folderfox-drop-{}-{seq}", std::process::id()));
        match fs::create_dir(&dir) {
            Ok(()) => return Ok(dir),
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(e),
        }
    }
}

fn cleanup(root: &Path, now: SystemTime) {
    let Ok(entries) = fs::read_dir(root) else {
        return;
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some((pid, seq)) = name
            .to_str()
            .and_then(|s| s.strip_prefix("folderfox-drop-"))
            .and_then(|s| s.split_once('-'))
        else {
            continue;
        };
        if pid.parse::<u32>().is_err() || seq.parse::<u64>().is_err() {
            continue;
        }
        let Ok(meta) = fs::symlink_metadata(entry.path()) else {
            continue;
        };
        if meta.is_dir()
            && !is_link(&meta)
            && meta
                .modified()
                .ok()
                .and_then(|t| now.duration_since(t).ok())
                .is_some_and(|age| age > Duration::from_secs(3600))
        {
            // A transfer can outlive the stale threshold, even in another process.
            let dir = entry.path();
            let lease_path = dir.join(LEASE);
            let lease = match fs::File::open(&lease_path) {
                Ok(file) if file.try_lock().is_ok() => Some(file),
                Err(e) if e.kind() == io::ErrorKind::NotFound => None, // Older versions.
                _ => continue,
            };
            // On Windows an open lease handle blocks removing the directory or
            // the lease file itself, so clear everything else first.
            if let Ok(inner) = fs::read_dir(&dir) {
                for item in inner.flatten() {
                    if item.file_name() == LEASE {
                        continue;
                    }
                    let p = item.path();
                    if item.file_type().is_ok_and(|t| t.is_dir()) {
                        let _ = fs::remove_dir_all(&p);
                    } else {
                        let _ = fs::remove_file(&p);
                    }
                }
            }
            drop(lease);
            let _ = fs::remove_file(&lease_path);
            let _ = fs::remove_dir(&dir);
        }
    }
}

/// Keep unrelated paths in mixed drops intact. On failure discard partial staging.
pub fn protect_archiver_drop(paths: &[PathBuf]) -> Option<ProtectedDrop> {
    protect_in(paths, &std::env::temp_dir())
}

fn protect_in(paths: &[PathBuf], root: &Path) -> Option<ProtectedDrop> {
    if !paths.iter().any(|p| matches_root(p, root)) {
        return None;
    }
    cleanup(root, SystemTime::now());
    let mut dir = StagingDir { path: create_drop_dir(root).ok()?, lease: None };
    let lease = fs::File::create_new(dir.path.join(LEASE)).ok()?;
    lease.try_lock().ok()?;
    dir.lease = Some(lease);
    let paths = stage_paths(paths, root, &dir.path).ok()?;
    Some(ProtectedDrop { paths, guard: DropGuard { _dir: Arc::new(dir) } })
}

fn stage_paths(paths: &[PathBuf], root: &Path, dir: &Path) -> io::Result<Vec<PathBuf>> {
    let mut out = Vec::with_capacity(paths.len());
    let root_len = root.components().count();
    'items: for (index, path) in paths.iter().enumerate() {
        if !matches_root(path, root) {
            out.push(path.clone());
            continue;
        }
        // Check intermediate extraction folders too, before reading their children.
        let mut current = PathBuf::new();
        for (i, part) in path
            .parent()
            .ok_or(io::ErrorKind::InvalidInput)?
            .components()
            .enumerate()
        {
            current.push(part);
            if i >= root_len && is_link(&fs::symlink_metadata(&current)?) {
                continue 'items;
            }
        }
        // Independent slots preserve duplicate basenames from different folders.
        let slot = dir.join(index.to_string());
        fs::create_dir(&slot)?;
        let dst = slot.join(path.file_name().ok_or(io::ErrorKind::InvalidInput)?);
        if stage(path, &dst)? {
            out.push(dst);
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recognizes_only_direct_extraction_folders() {
        let root = Path::new("Temp");
        for path in ["temp/7Za/./dir/file", "TEMP//rAR$123/test"] {
            assert!(matches_root(Path::new(path), root));
        }
        for path in ["Temp2/7z/a", "Temp/sub/7z/a", "Temp/Rar/a", "Temp/7z/../x"] {
            assert!(!matches_root(Path::new(path), root));
        }
    }

    #[test]
    fn survives_immediate_archive_cleanup() {
        let root = create_drop_dir(&std::env::temp_dir()).unwrap();
        let archive = root.join("7z123");
        let folder = archive.join("folder");
        fs::create_dir_all(folder.join("empty")).unwrap();
        fs::write(folder.join("file"), b"contents").unwrap();
        let other = root.join("plain");
        fs::write(&other, b"unchanged").unwrap();
        assert!(protect_in(std::slice::from_ref(&other), &root).is_none());
        #[cfg(unix)]
        std::os::unix::fs::symlink(&other, folder.join("link")).unwrap();
        let drop = protect_in(&[folder, other.clone()], &root).unwrap();
        fs::remove_dir_all(archive).unwrap();
        assert_eq!(fs::read(drop.paths[0].join("file")).unwrap(), b"contents");
        assert!(drop.paths[0].join("empty").is_dir());
        assert!(!drop.paths[0].join("link").exists());
        assert_eq!(drop.paths[1], other);
        let staged = drop.paths[0].clone();
        let queued = drop.guard.clone();
        std::mem::drop(drop);
        cleanup(&root, SystemTime::now() + Duration::from_secs(3610));
        assert!(staged.exists());
        std::mem::drop(queued);
        assert!(!staged.exists());
        assert!(other.exists());
        assert_eq!(fs::read_dir(&root).unwrap().count(), 1);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn keeps_duplicate_names_and_discards_partial_staging() {
        let root = create_drop_dir(&std::env::temp_dir()).unwrap();
        let a = root.join("Rar$1/file");
        let b = root.join("Rar$2/file");
        for (path, data) in [(&a, "one"), (&b, "two")] {
            fs::create_dir(path.parent().unwrap()).unwrap();
            fs::write(path, data).unwrap();
        }
        let drop = protect_in(&[a.clone(), b.clone()], &root).unwrap();
        assert_eq!(fs::read_to_string(&drop.paths[0]).unwrap(), "one");
        assert_eq!(fs::read_to_string(&drop.paths[1]).unwrap(), "two");
        // Cancellation before dispatch releases the entire staging directory.
        std::mem::drop(drop);
        assert_eq!(fs::read_dir(&root).unwrap().count(), 2);
        assert_eq!(fs::read_to_string(&a).unwrap(), "one");
        assert_eq!(fs::read_to_string(&b).unwrap(), "two");
        fs::remove_file(&b).unwrap();
        assert!(protect_in(&[a, b], &root).is_none());
        assert_eq!(fs::read_dir(&root).unwrap().count(), 2);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn stale_cleanup_reclaims_abandoned_and_legacy_staging_only() {
        let root = create_drop_dir(&std::env::temp_dir()).unwrap();
        let abandoned = create_drop_dir(&root).unwrap();
        let legacy = create_drop_dir(&root).unwrap();
        let lease = fs::File::create_new(abandoned.join(LEASE)).unwrap();
        lease.try_lock().unwrap();
        let later = SystemTime::now() + Duration::from_secs(3610);
        cleanup(&root, later);
        assert!(abandoned.is_dir());
        assert!(!legacy.exists());
        // A crash releases the lock but leaves the lease file behind.
        drop(lease);
        cleanup(&root, later);
        assert!(!abandoned.exists());
        fs::remove_dir(root).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn skips_linked_ancestors_and_stale_directory_links() {
        let root = create_drop_dir(&std::env::temp_dir()).unwrap();
        let link = root.join("7z123");
        std::os::unix::fs::symlink(&root, &link).unwrap();
        let stale = root.join("folderfox-drop-123-123");
        std::os::unix::fs::symlink(&root, &stale).unwrap();
        let drop = protect_in(&[link.join("missing")], &root).unwrap();
        assert!(drop.paths.is_empty());
        cleanup(&root, SystemTime::now() + Duration::from_secs(3610));
        assert!(stale.is_symlink());
        fs::remove_dir_all(root).unwrap();
    }
}
