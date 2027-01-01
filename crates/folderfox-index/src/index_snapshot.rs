//! Which index is in use: the compact `index.bin` or a fast segment. Opening,
//! publishing and switching between the two. A child of `index`.
//!
//! Both can be on the disk for a moment: the old one is removed only after
//! the new one is published. The later build time wins then.

use super::fast_format::{NONE, Segment, Tree};
use super::*;
use std::sync::Arc;

pub(super) enum Snapshot {
    Compact(Index),
    Fast(Arc<Segment>),
}

impl Snapshot {
    pub(super) fn built(&self) -> u64 {
        match self {
            Snapshot::Compact(idx) => idx.meta.built,
            Snapshot::Fast(seg) => seg.built,
        }
    }
}

impl Segment {
    /// Direct child folders of `dir`, as `base_child_dirs` gives them.
    pub(super) fn child_dirs(&self, dir: &Path) -> HashSet<String> {
        let list = self.find(dir).map_or(0..0, |i| self.children(i));
        list.filter(|&c| self.is_dir(c)).map(|c| crate::index_changes::key(self.name(c))).collect()
    }
}

/// The index in use next to `file` (`index.bin`). A damaged fast index gives
/// way to a compact one, if that is still there.
pub(super) fn open_live(file: &Path) -> io::Result<Snapshot> {
    let dir = file.parent().unwrap_or(Path::new(""));
    let mut tries = 0;
    loop {
        let fast = fast_format::current(dir);
        let compact = Index::open(file);
        return match (fast, compact) {
            (Ok(Some(seg)), Ok(idx)) if idx.meta.built > seg.built => Ok(Snapshot::Compact(idx)),
            (Ok(Some(seg)), _) => Ok(Snapshot::Fast(seg)),
            (_, Ok(idx)) => Ok(Snapshot::Compact(idx)),
            (Err(e), _) => Err(e),
            // The fast index was published between the two looks.
            (Ok(None), Err(_)) if tries < 2 && fast_format::manifest_exists(dir) => {
                tries += 1;
                continue;
            }
            (Ok(None), Err(e)) => Err(e),
        };
    }
}

/// Build time of the index in use next to `file` (0: none).
pub(super) fn live_built(file: &Path) -> u64 {
    open_live(file).map_or(0, |s| s.built())
}

/// Always later than the index it replaces: other processes notice it.
pub(super) fn next_built(previous: u64) -> io::Result<u64> {
    let now = SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0);
    let built = now.max(previous.saturating_add(1));
    UNIX_EPOCH.checked_add(Duration::from_secs(built)).ok_or_else(|| io::Error::other("invalid index timestamp"))?;
    Ok(built)
}

/// Puts a finished index in use with `publish`, unless another process has
/// replaced the one of time `previous` meanwhile.
pub(super) fn replace_live(
    file: &Path,
    previous: u64,
    built: u64,
    prepare: impl FnOnce(u64, &Changes) -> io::Result<Changes>,
    publish: impl FnOnce(&Changes) -> io::Result<()>,
) -> io::Result<()> {
    let _refresh = REFRESH_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let mut layer = CHANGES.lock().unwrap_or_else(|e| e.into_inner());
    let _publication = lock_publication(file)?;
    if live_built(file) != previous {
        return Err(io::ErrorKind::WouldBlock.into());
    }
    let current = (layer.built != previous).then(|| read_layer(file, previous));
    let next = prepare(built, current.as_ref().unwrap_or(&layer))?;
    publish(&next)?;
    if index_file().as_deref() == Some(file) {
        *layer = next;
    }
    let _ = std::fs::remove_file(staged_changes(file, previous));
    Ok(())
}

/// Writes `tree` as the fast index next to `file`, as `write_index` does.
pub(super) fn write_fast(
    tree: &Tree,
    file: &Path,
    prepare: impl FnOnce(u64, &Changes) -> io::Result<Changes>,
) -> io::Result<()> {
    let dir = file.parent().ok_or_else(|| io::Error::other("no index folder"))?;
    std::fs::create_dir_all(dir)?;
    let tmp = dir.join(format!("fast.part.{}", std::process::id()));
    let _ = std::fs::remove_file(&tmp);
    let previous = live_built(file);
    let built = next_built(previous)?;
    let result = tree
        .write(&tmp, built)
        // Read back before the index in use is given up for it.
        .and_then(|()| Segment::open(&tmp).map(drop))
        .and_then(|()| replace_live(file, previous, built, prepare, |next| publish_fast(file, &tmp, next)));
    if result.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    result
}

/// The changes go first and the manifest last, as in `publish_index`: a
/// reader that sees the new segment finds its layer.
fn publish_fast(file: &Path, tmp: &Path, next: &Changes) -> io::Result<()> {
    let dir = file.parent().ok_or_else(|| io::Error::other("no index folder"))?;
    let staged = staged_changes(file, next.built);
    write_changes(&staged, next)?;
    if let Err(e) = fast_format::publish(dir, tmp, next.built) {
        let _ = std::fs::remove_file(staged);
        return Err(e);
    }
    let _ = std::fs::rename(&staged, file.with_file_name("changes.json"));
    remove_compact(file);
    fast_format::remove_unused(dir);
    Ok(())
}

fn remove_compact(file: &Path) {
    *META_CACHE.lock().unwrap_or_else(|e| e.into_inner()) = None;
    let _ = std::fs::remove_file(file);
}

/// [`walk`] into a tree. `attach`: the entry of the folder `root` is in, when
/// it has one; otherwise `root` becomes a root of the index.
pub(super) fn walk_tree(
    root: &Path,
    skip: &[PathBuf],
    out: &mut Tree,
    attach: Option<u32>,
    dir_times: &mut Vec<(i64, String)>,
    cancel: &AtomicBool,
) {
    walk_with(root, skip, dir_times, cancel, &mut |found| {
        let Some(item) = found.item else {
            let meta = std::fs::metadata(root).ok().map(|m| meta_of(&m));
            return match (attach, root.file_name().and_then(|n| n.to_str())) {
                (Some(parent), Some(name)) => out.push(parent, name, true, meta),
                _ => out.push(NONE, found.path, true, meta),
            };
        };
        out.push(found.parent, found.name, found.is_dir, item.metadata().ok().map(|m| meta_of(&m)))
    });
}

/// `rescan_compact` for the fast index (`None`: there is no index yet).
pub(super) fn rescan_fast(
    file: &Path,
    old: Option<&Segment>,
    dirs: &[PathBuf],
    skip: &[PathBuf],
    cancel: &AtomicBool,
) -> Result<(), String> {
    let Some(texts) = dirs.iter().map(|d| d.to_str()).collect::<Option<Vec<_>>>() else {
        return Err(tr("путь не в UTF-8").into());
    };
    let (mut tree, moved) = old.map(|seg| seg.without(&texts)).unwrap_or_default();
    let previous = old.map_or(0, |seg| seg.built);
    let mut dir_times = Vec::new();
    // Taken before the walk, as in a full build.
    let journals = journal_positions(dirs);
    for dir in dirs {
        let attach = old
            .zip(dir.parent())
            .and_then(|(seg, parent)| seg.find(parent))
            .map(|i| moved[i as usize])
            .filter(|&i| i != NONE);
        walk_tree(dir, skip, &mut tree, attach, &mut dir_times, cancel);
    }
    if cancel.load(Ordering::Relaxed) {
        return Err(tr("отменено").into());
    }
    write_fast(&tree, file, |built, current| {
        if current.built != previous {
            return Err(io::ErrorKind::WouldBlock.into());
        }
        Ok(catchup::rescanned_layer(current, dirs, built, &journals))
    })
    .map_err(|e| e.to_string())?;
    write_dir_times(&file.with_file_name("dirs.tsv"), dirs.first().map(PathBuf::as_path), &dir_times).map_err(|e| e.to_string())
}

// --------------------------------------------------------------- switching

/// The last search used the fast index.
pub(super) static SORTS: AtomicBool = AtomicBool::new(false);
/// A damaged fast index is being built again; tried once until a build works.
pub(super) static REPAIRING: AtomicBool = AtomicBool::new(false);

/// Whether [`search_ordered`] follows the order (as of the last search).
pub fn sorts() -> bool {
    SORTS.load(Ordering::Relaxed)
}

/// Turns the fast format on or off. An index in the other format is built
/// again in the background and stays in use until that is done.
pub fn set_fast(on: bool) -> Result<(), String> {
    let mut c = config();
    if c.fast == on {
        return Ok(());
    }
    if is_building() {
        return Err(tr("индекс уже строится").into());
    }
    c.fast = on;
    save_config(&c)?;
    let result = match index_file() {
        Some(file) if needs_rebuild(&file) => rebuild_all(),
        _ => Ok(()),
    };
    if result.is_err() {
        c.fast = !on;
        save_config(&c)?;
    }
    result
}

/// Whether there is an index, but not one in the wanted format, or its fast
/// segment is damaged. Also clears what an interrupted publication left.
pub(super) fn needs_rebuild(file: &Path) -> bool {
    needs_rebuild_as(file, config().fast)
}

pub(super) fn needs_rebuild_as(file: &Path, fast: bool) -> bool {
    let Some(dir) = file.parent() else { return false };
    let had_fast = fast_format::manifest_exists(dir);
    if !had_fast {
        // Segments Windows did not let go of when the index was dropped.
        if fast_format::has_segments(dir)
            && let Ok(_lock) = lock_publication(file)
        {
            fast_format::remove_unused(dir);
        }
        // Damage to the compact index alone is reported by the search.
        return fast && Index::open(file).is_ok();
    }
    let live = open_live(file);
    if let Ok(_lock) = lock_publication(file)
        && let Ok(live) = &live
        && live_built(file) == live.built()
    {
        match live {
            Snapshot::Fast(_) => {
                remove_compact(file);
                fast_format::remove_unused(dir);
            }
            // Only an older or damaged one: `index.bin` is in use.
            Snapshot::Compact(_) => drop(fast_format::remove(dir)),
        }
    }
    match live {
        Ok(Snapshot::Fast(_)) => !fast,
        Ok(Snapshot::Compact(_)) => fast,
        Err(_) => true,
    }
}

/// Starts building a damaged fast index again; `true` when it is damaged.
pub(super) fn repair_if_damaged(file: &Path) -> bool {
    let damaged = file.parent().is_some_and(|d| {
        fast_format::current(d).is_err_and(|e| e.kind() == io::ErrorKind::InvalidData)
    });
    if damaged && !REPAIRING.swap(true, Ordering::SeqCst) {
        crate::debug_log!("fast index is damaged, building it again");
        if rebuild_all().is_err() {
            REPAIRING.store(false, Ordering::SeqCst);
        }
    }
    damaged
}
