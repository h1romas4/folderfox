//! Archive state remembered for undoing "add to archive".

use super::*;

/// Identity of an archive file at the moment entries were added to it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ArchiveStamp {
    len: u64,
    modified: Option<std::time::SystemTime>,
    dev_ino: Option<(u64, u64)>,
}

#[derive(Clone, Debug)]
pub(super) struct ArchiveStampRecord {
    pub(super) entry_id: u64,
    /// `None` marks a non-undoable barrier (e.g. ArchiveRename or broken continuity).
    stamp: Option<ArchiveStamp>,
    /// True only when this add observed the exact `stamp` left by the immediately
    /// preceding ArchiveAdd under the archive lock (proving no external edit occurred
    /// between them). Only then may undoing this add refresh the predecessor's stamp.
    pub(super) contiguous_with_prev: bool,
}

pub(crate) fn archive_stamp_of(path: &Path) -> Option<ArchiveStamp> {
    archive_stamp(path)
}

pub(super) fn archive_stamp(path: &Path) -> Option<ArchiveStamp> {
    let meta = std::fs::metadata(path).ok()?;
    if !meta.is_file() {
        return None;
    }
    #[cfg(unix)]
    let dev_ino = {
        use std::os::unix::fs::MetadataExt as _;
        Some((meta.dev(), meta.ino()))
    };
    #[cfg(not(unix))]
    let dev_ino = None;
    Some(ArchiveStamp { len: meta.len(), modified: meta.modified().ok(), dev_ino })
}

pub(super) fn archive_stamps() -> &'static Mutex<HashMap<PathBuf, Vec<ArchiveStampRecord>>> {
    static STAMPS: OnceLock<Mutex<HashMap<PathBuf, Vec<ArchiveStampRecord>>>> = OnceLock::new();
    STAMPS.get_or_init(|| Mutex::new(HashMap::new()))
}

pub(super) fn archive_key(archive: &Path) -> PathBuf {
    crate::fs::archive::canonical_archive_key(archive)
}

/// Remembers the archive state right after an "add to archive" job, bound to
/// the owning history `entry_id` so Undo refuses both external edits AND later
/// operations performed on the same archive from another window.
///
/// When `before_stamp` is supplied (captured under the per-archive lock),
/// continuity with the prior `ArchiveAdd` is verified: if an external edit
/// modified the archive between two adds, the older add's stamp is permanently
/// invalidated so undoing the newer add can never grant trust to the older one.
pub(super) fn remember_archive_stamp_for(
    archive: &Path,
    entry_id: u64,
    before_stamp: Option<Option<ArchiveStamp>>,
    after_stamp: Option<ArchiveStamp>,
) {
    let key = archive_key(archive);
    let mut stamps = archive_stamps().lock().unwrap_or_else(|e| e.into_inner());
    let entry = stamps.entry(key).or_default();
    let contiguous_with_prev = match (before_stamp, entry.last_mut()) {
        (Some(before), Some(prev)) => {
            if prev.stamp.is_some() && prev.stamp == before {
                true
            } else {
                // External edit broke continuity: older entry can never be safely undone.
                prev.stamp = None;
                false
            }
        }
        _ => false,
    };
    if entry.len() >= MAX_STACK {
        let drop = entry.len() + 1 - MAX_STACK;
        entry.drain(..drop);
    }
    entry.push(ArchiveStampRecord {
        entry_id,
        stamp: after_stamp,
        contiguous_with_prev,
    });
}

#[cfg(test)]
pub(super) fn remember_archive_stamp(archive: &Path) {
    remember_archive_stamp_for(archive, 0, None, archive_stamp(archive));
}

pub(super) fn remember_entry_stamp(entry_id: u64, entry: &UndoEntry) {
    match entry {
        UndoEntry::ArchiveAdd { archive, .. } => {
            remember_archive_stamp_for(archive, entry_id, None, archive_stamp(archive));
        }
        UndoEntry::ArchiveRename { archive, .. } => {
            // Barrier: an earlier ArchiveAdd must not undo across a later rename.
            remember_archive_stamp_for(archive, entry_id, None, None);
        }
        UndoEntry::Partial { reversible: Some(inner), .. } => remember_entry_stamp(entry_id, inner),
        _ => {}
    }
}

/// Invalidates pending `ArchiveAdd` undo stamps for `archive` after a
/// destructive/replacing edit so an earlier `ArchiveAdd` can never roll back
/// across a replacement.
pub(crate) fn invalidate_archive_undo(archive: &Path) {
    let key = archive_key(archive);
    archive_stamps().lock().unwrap_or_else(|e| e.into_inner()).remove(&key);
}

/// Records an `ArchiveAdd` together with its pre-write archive stamp (must be
/// called while holding the per-archive lock so stamp recording and undo checks
/// are strictly serialized).
pub(crate) fn record_archive_add(
    window_id: u64,
    archive: &Path,
    before_stamp: Option<ArchiveStamp>,
    entries: Vec<String>,
) {
    let id = next_entry_id();
    let key = archive_key(archive);
    remember_archive_stamp_for(&key, id, Some(before_stamp), archive_stamp(&key));
    let mut s = STACKS.lock().unwrap_or_else(|e| e.into_inner());
    let window_id = s.resolve_window_id(window_id);
    s.bump_gen(window_id);
    s.undo.push(ScopedEntry {
        id,
        window_id,
        entry: UndoEntry::ArchiveAdd { archive: key, entries },
    });
    trim_stack(&mut s.undo);
    if window_id == 0 {
        s.redo.clear();
    } else {
        s.redo.retain(|r| r.window_id != window_id && r.window_id != 0);
    }
}

pub(super) fn check_archive_unchanged(archive: &Path, entry_id: u64) -> Result<(), String> {
    let key = archive_key(archive);
    let stamps = archive_stamps().lock().unwrap_or_else(|e| e.into_inner());
    let last = stamps.get(&key).and_then(|v| v.last()).cloned();
    let Some(rec) = last else {
        return Err(tr("Не удалось проверить состояние архива: записи не удалены").to_string());
    };
    if entry_id != 0 && rec.entry_id != entry_id {
        return Err(tr("Архив изменён после добавления: отмена остановлена, записи не удалены").to_string());
    }
    if rec.stamp.is_none() || archive_stamp(&key) != rec.stamp {
        return Err(tr("Архив изменён после добавления: отмена остановлена, записи не удалены").to_string());
    }
    Ok(())
}

pub(super) fn pop_archive_stamp(archive: &Path, entry_id: u64) {
    let key = archive_key(archive);
    let mut stamps = archive_stamps().lock().unwrap_or_else(|e| e.into_inner());
    if let Some(v) = stamps.get_mut(&key) {
        let popped = if v.last().is_some_and(|r| entry_id == 0 || r.entry_id == entry_id) {
            v.pop()
        } else {
            None
        };
        if let Some(prev) = v.last_mut() {
            // Only refresh the older ArchiveAdd stamp when we proved continuity
            // (no external edit occurred between the two adds).
            if popped.as_ref().is_some_and(|r| r.contiguous_with_prev) && prev.stamp.is_some() {
                prev.stamp = archive_stamp(&key);
            }
        } else {
            stamps.remove(&key);
        }
    }
}
