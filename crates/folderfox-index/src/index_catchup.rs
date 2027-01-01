//! Keeping the index current: what watcher events and the journal mean, and
//! the catch-up of changes nobody reported. A child of `index`.

use super::*;
use crate::index_changes::{Child, Deferred, MAX_ENTRIES};

pub(super) type Listing = (String, PathBuf, i64, Option<Vec<Child>>);

#[derive(Debug, PartialEq)]
pub(super) enum WatchAction {
    /// Events were lost: everything has to be compared again.
    Rescan,
    /// Names appeared or disappeared.
    Names,
    /// File contents changed: only sizes.
    Data,
    Ignore,
}

pub(super) fn classify(ev: &notify::Event) -> WatchAction {
    use notify::EventKind;
    use notify::event::ModifyKind;
    // notify reports overflows as `Other`: check the flag before the kind.
    if ev.need_rescan() {
        return WatchAction::Rescan;
    }
    match ev.kind {
        EventKind::Create(_) | EventKind::Remove(_) | EventKind::Modify(ModifyKind::Name(_)) | EventKind::Any => {
            WatchAction::Names
        }
        EventKind::Modify(ModifyKind::Data(_) | ModifyKind::Any) => WatchAction::Data,
        _ => WatchAction::Ignore,
    }
}

/// Whether the paths of `ev` may be folders renamed into place. Created
/// ones are left to the journal and the sweep: listing each new folder with
/// its contents would be quadratic on big copies.
pub(super) fn renamed_in(ev: &notify::Event) -> bool {
    use notify::event::{ModifyKind, RenameMode};
    matches!(ev.kind, notify::EventKind::Modify(ModifyKind::Name(RenameMode::To | RenameMode::Any)))
}

/// Lists `dirs` again, with the folders in them that `known` does not have.
/// `replaced` folders are listed with everything inside: they may stand where
/// another folder of the same name was. `with_meta`: as in `list_fs`.
pub(super) fn list_changed(
    dirs: Vec<PathBuf>,
    mut replaced: Vec<PathBuf>,
    known: &mut dyn FnMut(&Path, bool) -> HashSet<String>,
    skip: &dyn Fn(&Path) -> bool,
    with_meta: bool,
) -> Vec<Listing> {
    // (folder, ask for the snapshot's children, list everything inside). The
    // stack is popped from the end: replaced folders first, ancestors before
    // what is in them.
    replaced.sort_by(|a, b| b.cmp(a));
    let mut stack: Vec<(PathBuf, bool, bool)> = dirs.into_iter().map(|d| (d, true, false)).collect();
    stack.extend(replaced.into_iter().map(|d| (d, false, true)));
    let mut seen = HashSet::new();
    let mut batch = Vec::new();
    while let Some((d, check_base, all)) = stack.pop() {
        if skip(&d) {
            continue;
        }
        let k = crate::index_changes::key(&d.to_string_lossy());
        if !seen.insert(k.clone()) {
            continue;
        }
        let known = if all { HashSet::new() } else { known(&d, check_base) };
        let (mtime, children) = match crate::index_changes::list_fs(&d, with_meta) {
            Some((m, mut ch)) => {
                ch.retain(|c| !skip(&d.join(&c.name)));
                crate::index_changes::sort_children(&mut ch);
                (m, Some(ch))
            }
            None => (crate::index_changes::GONE, None),
        };
        if let Some(ch) = &children {
            for c in ch.iter().filter(|c| c.is_dir && !known.contains(&crate::index_changes::key(&c.name))) {
                stack.push((d.join(&c.name), false, all));
            }
        }
        batch.push((k, d, mtime, children));
    }
    batch
}

/// The roots to scan again so that an overflowed change layer gets back under
/// half of `max`: those with the most listed entries first.
fn overflow_roots(c: &Changes, roots: &[PathBuf], max: usize) -> Vec<PathBuf> {
    let mut held = vec![0usize; roots.len()];
    for st in c.dirs.values() {
        // The deepest root the folder is in.
        let root = (0..roots.len())
            .filter(|&i| crate::util::path_starts_with(&st.path, &roots[i]))
            .max_by_key(|&i| roots[i].components().count());
        if let Some(i) = root {
            held[i] += st.children.as_ref().map_or(0, Vec::len);
        }
    }
    let mut order: Vec<usize> = (0..roots.len()).filter(|&i| held[i] > 0).collect();
    order.sort_by_key(|&i| std::cmp::Reverse(held[i]));
    let mut left = c.entry_count();
    let mut out = Vec::new();
    for i in order {
        if left <= max / 2 {
            break;
        }
        left = left.saturating_sub(held[i]);
        out.push(roots[i].clone());
    }
    out
}

/// The change layer grew too big: the roots filling it are listed into the
/// index again. The other roots keep their layer, and the index in use stays
/// searchable until the new one is published.
pub(super) fn relieve_overflow() {
    let roots = default_roots();
    let (picked, dropped) = {
        let c = changes();
        (overflow_roots(&c, &roots, MAX_ENTRIES), c.dropped)
    };
    // Refused while another build runs: the next catch-up asks again.
    let _ = if dropped || picked.is_empty() || picked.len() == roots.len() { rebuild_all() } else { rescan_roots(picked) };
}

/// Lookups of a closed folder before it is given up on. A later change in it
/// starts the count again.
const DEFERRED_TRIES: u8 = 10;
/// Closed folders remembered at once.
const DEFERRED_MAX: usize = 1_000;

/// What asking for the path of a journal entry gave.
#[cfg_attr(not(any(windows, test)), allow(dead_code))]
pub(super) enum Lookup {
    Found(PathBuf),
    Gone,
    Unanswered,
}

/// Asks again for the folders `list` holds, then remembers the ones `denied`
/// just now. Returns those that answered, with what had happened to them.
#[cfg_attr(not(any(windows, test)), allow(dead_code))]
pub(super) fn retry_deferred(
    list: &mut Vec<Deferred>,
    denied: Vec<(String, u64, u8)>,
    lookup: impl Fn(&str, u64) -> Lookup,
) -> Vec<(PathBuf, u8)> {
    let mut found = Vec::new();
    list.retain_mut(|d| match lookup(&d.root, d.frn) {
        Lookup::Found(path) => {
            found.push((path, d.kind));
            false
        }
        Lookup::Gone => false,
        Lookup::Unanswered => {
            d.tries += 1;
            d.tries < DEFERRED_TRIES
        }
    });
    for (root, frn, kind) in denied {
        if let Some(d) = list.iter_mut().find(|d| d.frn == frn && d.root == root) {
            d.kind |= kind;
            d.tries = 0;
        } else if list.len() < DEFERRED_MAX {
            list.push(Deferred { root, frn, kind, tries: 0 });
        }
    }
    found
}

/// Saves the journal positions read up to, once their changes are `applied`.
#[cfg_attr(not(any(windows, test)), allow(dead_code))]
pub(super) fn advance_journals(c: &mut Changes, moved: HashMap<String, (u64, i64)>, applied: bool) {
    if !applied {
        return;
    }
    for (root, pos) in moved {
        if c.journals.get(&root) != Some(&pos) {
            c.journals.insert(root, pos);
            c.dirty = true;
        }
    }
}

/// The layer that goes with an index where `dirs` were scanned again.
/// `journals` are the positions of their volumes from before the scan.
pub(super) fn rescanned_layer(
    current: &Changes,
    dirs: &[PathBuf],
    built: u64,
    journals: &HashMap<String, (u64, i64)>,
) -> Changes {
    let mut next = current.clone();
    for dir in dirs {
        next.forget_under(dir);
        // Only volume roots have a position; without a new one the old is
        // dropped, or it would be reported lost again and again.
        let root = dir.to_string_lossy();
        next.deferred.retain(|d| d.root != root);
        if next.journals.remove(root.as_ref()).is_some()
            && let Some(pos) = journals.get(root.as_ref())
        {
            next.journals.insert(root.into_owned(), *pos);
        }
    }
    next.built = built;
    next.dirty = false;
    // What the scanned folders held no longer counts towards the limit.
    next.overflow = next.dropped || next.entry_count() > MAX_ENTRIES;
    next
}

/// What an index past its age needs, `covered` being the drives whose journal
/// tells what changed: `None` = a full rebuild, else the drives to scan.
#[cfg_attr(not(any(windows, test)), allow(dead_code))]
pub(super) fn roots_to_refresh(roots: Vec<PathBuf>, covered: &[PathBuf]) -> Option<Vec<PathBuf>> {
    (!covered.is_empty()).then(|| roots.into_iter().filter(|r| !covered.contains(r)).collect())
}

/// Windows: folders the NTFS journal reports changed since the saved
/// position (read without admin rights). A lost position means a new scan of
/// that drive. Returns the drives the journal accounts for.
#[cfg(windows)]
pub(super) fn catch_up_offline() -> Vec<PathBuf> {
    use folderfox_win::usn::Unresolved;
    let (built, journals, mut deferred) = {
        let c = changes();
        (c.built, c.journals.clone(), c.deferred.clone())
    };
    let denied = std::cell::RefCell::new(Vec::new());
    let (mut dirs, mut replaced, mut grown) = (Vec::new(), Vec::new(), Vec::new());
    let mut moved = HashMap::new();
    let (mut covered, mut lost) = (Vec::new(), Vec::new());
    // A volume with a folder that could not be looked up is read again later.
    let mut partial = Vec::new();
    for (root, (id, next)) in journals {
        let root_path = PathBuf::from(&root);
        match folderfox_win::usn::changed_folders(&root_path, id, next, 200_000) {
            Ok((found, at)) => {
                let failed = std::cell::Cell::new(false);
                let path = |frn: &u64, kind: u8| match folderfox_win::usn::resolve_id(&root_path, *frn) {
                    Ok(path) => path,
                    Err(Unresolved::Denied) => {
                        denied.borrow_mut().push((root.clone(), *frn, kind));
                        None
                    }
                    Err(Unresolved::Failed) => {
                        failed.set(true);
                        None
                    }
                };
                dirs.extend(found.named.iter().filter_map(|f| path(f, Deferred::NAMED)));
                replaced.extend(found.moved_in.iter().filter_map(|f| path(f, Deferred::MOVED_IN)));
                // Only sizes changed in the rest.
                grown.extend(found.all.difference(&found.named).filter_map(|f| path(f, Deferred::GROWN)));
                if failed.get() {
                    partial.push(root);
                } else {
                    moved.insert(root, (id, at));
                    covered.push(root_path);
                }
            }
            Err(folderfox_win::usn::JournalGap::Lost) => lost.push(root_path),
            Err(folderfox_win::usn::JournalGap::Unreadable) => {}
        }
    }
    let lookup = |root: &str, frn: u64| match folderfox_win::usn::resolve_id(Path::new(root), frn) {
        Ok(Some(path)) => Lookup::Found(path),
        Ok(None) => Lookup::Gone,
        Err(_) => Lookup::Unanswered,
    };
    for (path, kind) in retry_deferred(&mut deferred, denied.take(), lookup) {
        if kind & Deferred::NAMED != 0 {
            dirs.push(path.clone());
        }
        if kind & Deferred::MOVED_IN != 0 {
            replaced.push(path.clone());
        }
        if kind & Deferred::GROWN != 0 {
            grown.push(path);
        }
    }
    dirs.sort();
    dirs.dedup();
    let applied = (dirs.is_empty() && replaced.is_empty()) || refresh_dirs(dirs, replaced);
    if !grown.is_empty() {
        crate::folder_sizes::refresh(&grown);
    }
    if !partial.is_empty() {
        crate::debug_log!("index: journal read again next time for {partial:?}");
    }
    // Nothing was applied: no drive is accounted for.
    if !applied {
        covered.clear();
    }
    {
        let mut c = changes();
        // An MFT rebuild may have installed a different journal while we read.
        if c.built != built {
            return covered;
        }
        advance_journals(&mut c, moved, applied);
        if applied && c.deferred != deferred {
            c.deferred = deferred;
            c.dirty = true;
        }
        save_changes(&mut c);
    }
    if !lost.is_empty() {
        covered.extend(lost.iter().cloned());
        let _ = rescan_roots(lost);
    } else if changes().overflow {
        relieve_overflow();
    }
    covered
}

/// Windows: an index past its age. Drives the journal accounts for are left
/// alone (a rebuild would also throw the MFT result away).
#[cfg(windows)]
pub(super) fn refresh_aged(covered: &[PathBuf]) {
    let _ = match roots_to_refresh(default_roots(), covered) {
        None => rebuild_all(),
        Some(rest) if rest.is_empty() => Ok(()),
        Some(rest) => rescan_roots(rest),
    };
}

/// Linux: compares every indexed folder's mtime with the one stored at the
/// build (`dirs.tsv`) or at its last listing, and lists the changed ones.
#[cfg(not(windows))]
pub(super) fn catch_up_offline() -> Vec<PathBuf> {
    use std::io::BufRead as _;
    let Some(list) = index_dir().map(|d| d.join("dirs.tsv")) else { return Vec::new() };
    let Ok(f) = std::fs::File::open(&list) else { return Vec::new() };
    let mut changed = Vec::new();
    let gone = crate::index_changes::GONE;
    // Mtimes of the folders listed since the build, read once.
    let listed: HashMap<String, i64> =
        changes().dirs.iter().map(|(k, st)| (k.clone(), st.mtime)).collect();
    for line in io::BufReader::new(f).lines().map_while(Result::ok) {
        let Some((m, path)) = line.split_once('\t') else { continue };
        let stored = listed.get(&crate::index_changes::key(path)).copied().unwrap_or_else(|| m.parse().unwrap_or(0));
        let path = PathBuf::from(path);
        let now = std::fs::metadata(&path).map(|m| crate::index_changes::mtime_secs(&m)).unwrap_or(gone);
        if now != stored {
            changed.push(path);
        }
    }
    // Folders found since the build are not in the list: check them too.
    let extra: Vec<(PathBuf, i64)> = changes()
        .dirs
        .values()
        .filter(|s| s.children.is_some())
        .map(|s| (s.path.clone(), s.mtime))
        .collect();
    for (path, stored) in extra {
        let now = std::fs::metadata(&path).map(|m| crate::index_changes::mtime_secs(&m)).unwrap_or(gone);
        if now != stored {
            changed.push(path);
        }
    }
    changed.sort();
    changed.dedup();
    if !changed.is_empty() {
        refresh_dirs(changed, Vec::new());
    }
    save_changes(&mut changes());
    let overflow = changes().overflow;
    if overflow {
        relieve_overflow();
    }
    Vec::new()
}

#[cfg(test)]
mod tests {
    use super::*;
    use notify::event::{DataChange, Flag, ModifyKind};
    use notify::{Event, EventKind};

    #[test]
    fn lost_events_ask_for_a_rescan() {
        let lost = Event::new(EventKind::Other).set_flag(Flag::Rescan);
        assert_eq!(classify(&lost), WatchAction::Rescan);
        assert_eq!(classify(&Event::new(EventKind::Other)), WatchAction::Ignore);
        let data = Event::new(EventKind::Modify(ModifyKind::Data(DataChange::Any)));
        assert_eq!(classify(&data), WatchAction::Data);
    }

    #[test]
    fn replaced_folder_is_listed_with_its_contents() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().to_path_buf();
        // `a` was deleted and another folder renamed to `a`.
        std::fs::create_dir_all(root.join("a/sub")).unwrap();
        std::fs::write(root.join("a/sub/new.txt"), b"").unwrap();
        let mut known = |d: &Path, _: bool| {
            let name = if d == root { "a" } else { "sub" };
            HashSet::from([crate::index_changes::key(name)])
        };
        let batch = list_changed(vec![root.clone()], vec![root.join("a")], &mut known, &|_| false, false);
        let dirs: Vec<_> = batch.iter().map(|b| b.1.clone()).collect();
        assert!(dirs.contains(&root.join("a")) && dirs.contains(&root.join("a/sub")), "{dirs:?}");
        // Each folder once, however often it was reported.
        let replaced = vec![root.join("a/sub"), root.join("a"), root.join("a")];
        let batch = list_changed(vec![root.clone(), root.join("a")], replaced, &mut known, &|_| false, false);
        assert_eq!(batch.len(), 3, "{batch:?}");
    }

    #[test]
    fn journal_position_waits_for_the_changes() {
        let mut c = Changes::new(1);
        c.journals.insert("C:\\".into(), (7, 10));
        let moved = HashMap::from([("C:\\".to_string(), (7, 20))]);
        advance_journals(&mut c, moved.clone(), false);
        assert_eq!(c.journals["C:\\"], (7, 10));
        advance_journals(&mut c, moved, true);
        assert_eq!(c.journals["C:\\"], (7, 20));
        assert!(c.dirty);
    }

    #[test]
    fn rescanned_drive_gets_a_new_journal_position() {
        let mut c = Changes::new(1);
        c.journals = HashMap::from([("/c".into(), (7, 10)), ("/d".into(), (8, 10)), ("/e".into(), (9, 10))]);
        let dirs = [PathBuf::from("/c"), PathBuf::from("/e"), PathBuf::from("/c/sub")];
        let now = HashMap::from([("/c".to_string(), (70, 100)), ("/c/sub".to_string(), (70, 100))]);
        let next = rescanned_layer(&c, &dirs, 2, &now);
        assert_eq!(next.built, 2);
        // `/e` has no journal any more; a subfolder never gets one.
        assert_eq!(next.journals, HashMap::from([("/c".into(), (70, 100)), ("/d".into(), (8, 10))]));
    }

    #[test]
    fn overflow_scans_only_the_roots_that_fill_the_layer() {
        let mut c = Changes::new(1);
        let mut put = |dir: &str, n: usize| {
            let children = (0..n).map(|i| Child { name: format!("{i:07}"), is_dir: false, meta: None }).collect();
            c.apply_states(vec![(crate::index_changes::key(dir), dir.into(), 1, Some(children))]);
        };
        put("/c/a", 10);
        put("/d/a", MAX_ENTRIES + 1);
        assert!(c.overflow);
        // Other roots' changes are still recorded while a scan is due.
        let late = Child { name: "late".into(), is_dir: false, meta: None };
        c.apply_states(vec![(crate::index_changes::key("/c/late"), "/c/late".into(), 1, Some(vec![late]))]);
        assert!(!c.dropped);
        let roots: Vec<PathBuf> = ["/c", "/d", "/e"].map(PathBuf::from).to_vec();
        assert_eq!(overflow_roots(&c, &roots, MAX_ENTRIES), [PathBuf::from("/d")]);
        // A root inside another one holds its own folders.
        let nested: Vec<PathBuf> = ["/", "/d"].map(PathBuf::from).to_vec();
        assert_eq!(overflow_roots(&c, &nested, MAX_ENTRIES), [PathBuf::from("/d")]);
        // Once scanned, the layer takes changes again; the rest stays in it.
        let next = rescanned_layer(&c, &[PathBuf::from("/d")], 2, &HashMap::new());
        assert!(!next.overflow);
        assert_eq!((next.len(), next.entry_count()), (2, 11));
        // Not enough scanned: still over the limit.
        assert!(rescanned_layer(&c, &[PathBuf::from("/c")], 2, &HashMap::new()).overflow);
    }

    #[test]
    fn journaled_drives_are_not_rebuilt_by_age() {
        let roots = vec![PathBuf::from("c"), PathBuf::from("d")];
        assert_eq!(roots_to_refresh(roots.clone(), &[]), None);
        assert_eq!(roots_to_refresh(roots.clone(), &roots), Some(vec![]));
        assert_eq!(roots_to_refresh(roots.clone(), &roots[..1]), Some(vec!["d".into()]));
    }

    #[test]
    fn a_closed_folder_is_asked_again_until_it_answers_or_is_given_up() {
        let mut list = Vec::new();
        let unanswered = |_: &str, _: u64| Lookup::Unanswered;
        let denied = vec![("C:\\".to_owned(), 7, Deferred::NAMED), ("C:\\".to_owned(), 7, Deferred::GROWN)];
        assert!(retry_deferred(&mut list, denied, unanswered).is_empty());
        assert_eq!(list.len(), 1);
        // Access comes back with no new journal record.
        let found = retry_deferred(&mut list.clone(), Vec::new(), |_, _| Lookup::Found("C:\\x".into()));
        assert_eq!(found, vec![(PathBuf::from("C:\\x"), Deferred::NAMED | Deferred::GROWN)]);
        // It stays closed: given up after a bounded number of tries.
        retry_deferred(&mut list.clone(), Vec::new(), |_, _| Lookup::Gone);
        for _ in 0..DEFERRED_TRIES {
            assert_eq!(list.len(), 1);
            retry_deferred(&mut list, Vec::new(), unanswered);
        }
        assert!(list.is_empty());
    }
}
