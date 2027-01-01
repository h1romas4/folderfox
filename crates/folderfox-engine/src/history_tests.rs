use super::*;

#[test]
#[cfg(windows)]
fn replacement_prefixes_ignore_case_and_respect_boundaries() {
    for count in [1, 9] {
        let paths = vec![PathBuf::from(r"c:\Users\Me\Docs"); count];
        let replaced = ReplacedPaths::new(&paths);
        assert!(replaced.collides(Path::new("C:/users/ME")));
        assert!(replaced.collides(Path::new("C:/Users/me/DOCS/report")));
        assert!(!replaced.collides(Path::new("C:/Users/me/DOCS2")));
    }
}

#[test]
fn replacement_index_matches_linear_scan() {
    let mut cases: Vec<PathBuf> = [
        "", ".", "./a", "a", "A", "A/b", "a/b", "ab", "a//./b/", "a/b/c",
        "a/../b", "/", "/a", "/a/b", "é", "É/x", "�", "�/x",
        r"C:\docs", r"c:\docs\a", r"C:/DOCS", r"C:docs", r"\\host\share\a",
        r"\\host\share", r"\\?\C:\docs", r"\\?\C:\docs\a",
    ].into_iter().map(PathBuf::from).collect();
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStrExt;
        for bytes in [b"\xff".as_slice(), b"\xfe", b"\xff/x", b"\xfe/x"] {
            cases.push(std::ffi::OsStr::from_bytes(bytes).into());
        }
    }
    #[cfg(windows)]
    {
        use std::os::windows::ffi::OsStringExt;
        cases.push(std::ffi::OsString::from_wide(&[0xd800]).into());
    }
    for target in &cases {
        for n in [0, 1, 8, 9, 32] {
            let mut paths = vec![target.clone(); n];
            if n > 1 {
                paths[0] = "other/branch".into();
            }
            let index = ReplacedPaths::new(&paths);
            for entry in &cases {
                assert_eq!(index.collides(entry), path_collides(entry, &paths),
                    "entry={entry:?}, target={target:?}, n={n}");
            }
        }
    }
}

#[test]
fn audit9_failed_merge_undo_restores_initial_tree() {
    let stamp = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos();
    let d = std::env::temp_dir().join(format!("audit9-merge-{}-{stamp}", std::process::id()));
    std::fs::create_dir(&d).unwrap();
    let first = d.join("new/a");
    let taken = d.join("b");
    std::fs::write(&taken, "keep").unwrap();
    let entry = UndoEntry::MoveMerge {
        moves: Vec::new(),
        created_dirs: Vec::new(),
        pruned_dirs: vec![first.clone(), taken.clone()],
    };
    let res = apply_inverse(&entry, false, &mut None);
    let left_over = first.exists() || d.join("new").exists();
    assert_eq!(std::fs::read_to_string(&taken).unwrap(), "keep");
    let _ = std::fs::remove_dir_all(&d);
    assert!(res.is_err());
    assert!(!left_over, "failed Undo left a newly created source directory");
}

#[test]
fn batch_undo_redo_preserves_occupied_staging_name() {
    let pid = std::process::id();
    let stamp = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos();
    let dir = std::env::temp_dir().join(format!("ff-undo-{pid}-{stamp}"));
    std::fs::create_dir(&dir).unwrap();
    let (a, b, copy) = (dir.join("a"), dir.join("b"), dir.join("kept"));
    let occupied = dir.join(format!(".folderfox-undo-{pid}-0"));
    std::fs::write(&occupied, b"keep").unwrap();
    std::fs::write(&b, b"A").unwrap();
    std::fs::write(&copy, b"B").unwrap();
    let entry = UndoEntry::BatchRename(vec![(a.clone(), b.clone()), (b.clone(), copy.clone())]);
    let (redo, _) = apply_inverse(&entry, false, &mut None).unwrap();
    assert_eq!(std::fs::read(&a).unwrap(), b"A");
    assert_eq!(std::fs::read(&b).unwrap(), b"B");
    assert!(!copy.exists());
    assert_eq!(std::fs::read(&occupied).unwrap(), b"keep");
    apply_inverse(&redo.unwrap(), true, &mut None).unwrap();
    assert!(!a.exists());
    assert_eq!(std::fs::read(&b).unwrap(), b"A");
    assert_eq!(std::fs::read(&copy).unwrap(), b"B");
    assert_eq!(std::fs::read(&occupied).unwrap(), b"keep");
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn failed_batch_undo_rolls_back_and_retry_keeps_redo_names() {
    let stamp = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos();
    let dir = std::env::temp_dir().join(format!("ff-retry-{}-{stamp}", std::process::id()));
    std::fs::create_dir(&dir).unwrap();
    let (a, b) = (dir.join("a"), dir.join("b"));
    let (x, y) = (dir.join("x"), dir.join("y"));
    std::fs::write(&x, b"A").unwrap();
    std::fs::write(&y, b"B").unwrap();
    // A missing parent makes the second placement fail after the first succeeded.
    let bad = UndoEntry::BatchRename(vec![(a.clone(), x.clone()), (dir.join("missing/b"), y.clone())]);
    let mut fixed = None;
    assert!(apply_inverse(&bad, false, &mut fixed).is_err());
    assert!(fixed.is_none());
    assert!(!a.exists());
    assert_eq!(std::fs::read(&x).unwrap(), b"A");
    assert_eq!(std::fs::read(&y).unwrap(), b"B");

    // Simulate an interrupted rollback where x could not be restored.
    let tmp = dir.join("retained");
    std::fs::rename(&x, &tmp).unwrap();
    let retry = UndoEntry::BatchRenameBack {
        pairs: vec![(a.clone(), x.clone()), (b.clone(), y.clone())],
        current: vec![tmp.clone(), y.clone()],
    };
    let (redo, _) = apply_inverse(&retry, false, &mut None).unwrap();
    assert_eq!(std::fs::read(&a).unwrap(), b"A");
    assert_eq!(std::fs::read(&b).unwrap(), b"B");
    apply_inverse(&redo.unwrap(), true, &mut None).unwrap();
    assert_eq!(std::fs::read(&x).unwrap(), b"A");
    assert_eq!(std::fs::read(&y).unwrap(), b"B");
    assert!(!tmp.exists());
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn rename_and_new_folder_undo_redo() {
    // Isolate from concurrent tests by grabbing STACKS lock or just testing apply_inverse directly.
    let dir = std::env::temp_dir().join(format!("folderfox-history-test-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();

    let a = dir.join("a.txt");
    let b = dir.join("b.txt");
    std::fs::write(&a, b"hi").unwrap();
    std::fs::rename(&a, &b).unwrap();

    let (inv, _) = apply_inverse(&UndoEntry::Rename { from: a.clone(), to: b.clone() }, false, &mut None).unwrap();
    assert!(a.exists() && !b.exists());
    let (_, _) = apply_inverse(&inv.unwrap(), true, &mut None).unwrap();
    assert!(!a.exists() && b.exists());

    // New folder undo refuses non-empty folder.
    let nf = dir.join("sub");
    std::fs::create_dir(&nf).unwrap();
    std::fs::write(nf.join("keep.txt"), b"x").unwrap();
    assert!(apply_inverse(&UndoEntry::NewFolder(nf.clone()), false, &mut None).is_err());
    std::fs::remove_file(nf.join("keep.txt")).unwrap();
    let (inv_nf, _) = apply_inverse(&UndoEntry::NewFolder(nf.clone()), false, &mut None).unwrap();
    assert!(!nf.exists());
    let _ = apply_inverse(&inv_nf.unwrap(), true, &mut None).unwrap();
    assert!(nf.exists());

    // Batch rename cycle undo (a <-> b).
    let x = dir.join("x.txt");
    let y = dir.join("y.txt");
    std::fs::write(&x, b"1").unwrap();
    std::fs::write(&y, b"2").unwrap();
    let (inv_b, _) = apply_inverse(
        &UndoEntry::BatchRename(vec![(x.clone(), y.clone()), (y.clone(), x.clone())]),
        false, &mut None)
    .unwrap();
    assert_eq!(std::fs::read(&x).unwrap(), b"2");
    assert_eq!(std::fs::read(&y).unwrap(), b"1");
    let _ = apply_inverse(&inv_b.unwrap(), true, &mut None).unwrap();
    assert_eq!(std::fs::read(&x).unwrap(), b"1");
    assert_eq!(std::fs::read(&y).unwrap(), b"2");

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_failed_undo_remembers_where_the_item_is_now() {
    let d = std::env::temp_dir().join(format!("folderfox-undo-stuck-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(d.join("a")).unwrap();
    std::fs::create_dir_all(d.join("b")).unwrap();
    // "Keep both" moved a/x to b/x (2); its undo must bring it back as a/x.
    std::fs::write(d.join("b/x (2)"), "2").unwrap();
    let entry = UndoEntry::Move(vec![(d.join("a/x"), d.join("b/x (2)"))]);
    crate::ops::FAIL_FINAL_RENAME.with(|f| f.set(true));
    // A rename within one disk does not go through the hidden folder:
    // force the way across.
    let mut fixed = None;
    let r = super::apply_inverse_with(0, &entry, false, &mut fixed, &|from, to| crate::ops::move_across(from, to));
    crate::ops::FAIL_FINAL_RENAME.with(|f| f.set(false));
    let err = r.unwrap_err();
    let Some(UndoEntry::MoveBack(now)) = fixed else { panic!("the entry is fixed: {err}") };
    let at = &now[0].2;
    assert_eq!(now[0].1, d.join("b/x (2)"), "where the user put it is kept");
    assert!(at.to_string_lossy().contains(".folderfox-undo-"), "{at:?}");
    assert_eq!(std::fs::read_to_string(at).unwrap(), "2");
    assert!(err.contains(&at.display().to_string()), "{err}");
    // The next undo finds it there.
    let (redo, _) = super::apply_inverse(&UndoEntry::MoveBack(now), false, &mut None).unwrap();
    assert_eq!(std::fs::read_to_string(d.join("a/x")).unwrap(), "2");
    let mut left: Vec<_> = std::fs::read_dir(d.join("a")).unwrap().flatten().map(|e| e.file_name()).collect();
    left.sort();
    assert_eq!(left, vec![std::ffi::OsString::from("x")], "no hidden folder is left");
    // Redo must use the user's original destination, never the temporary folder.
    super::apply_inverse(&redo.unwrap(), true, &mut None).unwrap();
    assert_eq!(std::fs::read(d.join("b/x (2)")).ok().as_deref(), Some(&b"2"[..]));
    assert!(!d.join("a/x").exists());
    let _ = std::fs::remove_dir_all(&d);
}

#[test]
fn concurrent_undo_is_serialized_on_chain() {
    let _serial = crate::history::TEST_HISTORY.lock().unwrap_or_else(|e| e.into_inner());
    let _test_lock = APPLY_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let d = std::env::temp_dir().join(format!("folderfox-undo-serial-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    let a = d.join("a.txt");
    let b = d.join("b.txt");
    let c = d.join("c.txt");
    std::fs::write(&c, b"payload").unwrap();

    {
        let mut s = STACKS.lock().unwrap_or_else(|e| e.into_inner());
        s.undo.clear();
        s.redo.clear();
        s.undo.push(ScopedEntry { id: next_entry_id(), window_id: 0, entry: UndoEntry::Rename { from: a.clone(), to: b.clone() } });
        s.undo.push(ScopedEntry { id: next_entry_id(), window_id: 0, entry: UndoEntry::Rename { from: b.clone(), to: c.clone() } });
    }
    drop(_test_lock);

    let barrier = std::sync::Arc::new(std::sync::Barrier::new(2));
    let mut handles = Vec::new();
    for _ in 0..2 {
        let b_ref = barrier.clone();
        handles.push(std::thread::spawn(move || {
            b_ref.wait();
            undo()
        }));
    }
    let results: Vec<_> = handles.into_iter().map(|h| h.join().unwrap()).collect();
    assert!(results.iter().all(|r| r.is_ok()), "both undos must succeed in order: {results:?}");
    assert!(a.exists() && !b.exists() && !c.exists());
    assert_eq!(std::fs::read(&a).unwrap(), b"payload");

    // Now verify FIFO dispatch: redo -> redo returns to C deterministically.
    let r1 = dispatch_redo_for_window(0);
    let r2 = dispatch_redo_for_window(0);
    assert!(r1.recv().unwrap().is_ok());
    assert!(r2.recv().unwrap().is_ok());
    assert!(c.exists() && !a.exists() && !b.exists());

    let _ = std::fs::remove_dir_all(&d);
}

#[cfg(unix)]
#[test]
fn copied_symlink_with_changed_target_is_not_trashed() {
    let stamp = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos();
    let d = std::env::temp_dir().join(format!("ff-link-undo-{}-{stamp}", std::process::id()));
    std::fs::create_dir_all(&d).unwrap();
    let link = d.join("l");
    std::os::unix::fs::symlink("target_a", &link).unwrap();
    let cf = CopiedFile::from_link(link.clone(), PathBuf::from("target_a"));
    assert!(cf.unchanged_on_disk());
    // Retarget symlink: must now be treated as changed.
    std::fs::remove_file(&link).unwrap();
    std::os::unix::fs::symlink("target_b", &link).unwrap();
    assert!(!cf.unchanged_on_disk());
    let _ = std::fs::remove_dir_all(&d);
}

#[test]
fn archive_rename_undo_redo_renames_back_and_forward() {
    let stamp = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos();
    let dir = std::env::temp_dir().join(format!("ff-arc-rename-{}-{stamp}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let zip = dir.join("r.zip");
    folderfox_archive::zip_arc::write_memory_entries(&zip, &[("top.txt", b"t"), ("d/a.txt", b"a")]).unwrap();
    let names = || -> Vec<String> {
        let mut v: Vec<String> =
            folderfox_archive::zip_arc::list(&zip).unwrap().into_iter().map(|i| i.path).collect();
        v.sort();
        v
    };

    // Simulate the forward rename of a nested file inside the archive.
    crate::fs::archive::rename_inner_no_record(&zip, "d/a.txt", "b.txt", &folderfox_archive::NoObserver).unwrap();
    assert_eq!(names(), ["d/b.txt", "top.txt"]);
    let entry = UndoEntry::ArchiveRename {
        archive: zip.clone(),
        from: "d/a.txt".into(),
        to: "d/b.txt".into(),
    };
    let (redo, res) = apply_inverse(&entry, false, &mut None).unwrap();
    assert!(res.affected_dirs.iter().any(|p| p == &dir), "{:?}", res.affected_dirs);
    assert_eq!(names(), ["d/a.txt", "top.txt"]);
    let Some(UndoEntry::ArchiveRename { archive, from, to }) = redo else {
        panic!("undo must return the inverse ArchiveRename");
    };
    assert_eq!(archive, zip);
    assert_eq!(from, "d/b.txt");
    assert_eq!(to, "d/a.txt");
    let (back, _) = apply_inverse(&UndoEntry::ArchiveRename { archive, from, to }, true, &mut None).unwrap();
    assert!(back.is_some());
    assert_eq!(names(), ["d/b.txt", "top.txt"]);

    // Folder rename: undo moves the whole subtree back, redo forward again.
    crate::fs::archive::rename_inner_no_record(&zip, "d", "e", &folderfox_archive::NoObserver).unwrap();
    let entry = UndoEntry::ArchiveRename { archive: zip.clone(), from: "d".into(), to: "e".into() };
    let (redo, _) = apply_inverse(&entry, false, &mut None).unwrap();
    assert_eq!(names(), ["d/b.txt", "top.txt"]);
    apply_inverse(&redo.unwrap(), true, &mut None).unwrap();
    assert_eq!(names(), ["e/b.txt", "top.txt"]);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn archive_add_undo_removes_added_entries_and_keeps_existing() {
    let stamp = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos();
    let dir = std::env::temp_dir().join(format!("ff-arc-add-{}-{stamp}", std::process::id()));
    std::fs::create_dir_all(dir.join("folder/sub")).unwrap();
    std::fs::write(dir.join("added.txt"), "new").unwrap();
    std::fs::write(dir.join("folder/sub/inner.txt"), "inside").unwrap();
    let zip = dir.join("add.zip");
    folderfox_archive::zip_arc::write_memory_entries(&zip, &[("keep.txt", b"keep")]).unwrap();
    let sources = [dir.join("added.txt"), dir.join("folder")];
    let entries = crate::fs::archive::add_observed(&zip, "in", &sources, &folderfox_archive::NoObserver).unwrap();
    assert_eq!(entries, ["in/added.txt", "in/folder"]);
    let all_names = || -> Vec<String> {
        let mut v: Vec<String> =
            folderfox_archive::zip_arc::list(&zip).unwrap().into_iter().map(|i| i.path).collect();
        v.sort();
        v
    };
    let before = all_names();
    assert!(before.contains(&"keep.txt".to_string()));
    assert!(before.contains(&"in/added.txt".to_string()));
    assert!(before.contains(&"in/folder/sub/inner.txt".to_string()));
    remember_archive_stamp(&zip);
    let entry = UndoEntry::ArchiveAdd { archive: zip.clone(), entries };
    let (redo, res) = apply_inverse(&entry, false, &mut None).unwrap();
    assert!(redo.is_none(), "archive add has no redo");
    assert!(res.affected_dirs.iter().any(|p| p == &dir), "{:?}", res.affected_dirs);
    assert_eq!(all_names(), ["keep.txt"]);
    let out = dir.join("out");
    std::fs::create_dir_all(&out).unwrap();
    let kept = crate::fs::archive::extract(&zip, "keep.txt", &out).unwrap();
    assert_eq!(std::fs::read_to_string(kept).unwrap(), "keep");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn archive_add_undo_refuses_when_archive_changed_externally() {
    let _serial = crate::history::TEST_HISTORY.lock().unwrap_or_else(|e| e.into_inner());
    let stamp = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos();
    let dir = std::env::temp_dir().join(format!("ff-arc-add-changed-{}-{stamp}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("added.txt"), "new").unwrap();
    let zip = dir.join("add.zip");
    folderfox_archive::zip_arc::write_memory_entries(&zip, &[("keep.txt", b"keep")]).unwrap();
    let entries =
        crate::fs::archive::add_observed(&zip, "in", &[dir.join("added.txt")], &folderfox_archive::NoObserver).unwrap();
    let entry = UndoEntry::ArchiveAdd { archive: zip.clone(), entries };
    record(entry.clone());
    // Isolate this test from the global undo stack.
    STACKS.lock().unwrap_or_else(|e| e.into_inner()).undo.pop();
    // Another program rewrites the archive after the add operation.
    folderfox_archive::zip_arc::write_memory_entries(
        &zip,
        &[("keep.txt", b"keep"), ("in/added.txt", b"new"), ("external.txt", b"changed")],
    )
    .unwrap();
    let err = apply_inverse(&entry, false, &mut None).unwrap_err();
    assert!(err.contains("Архив изменён"), "{err}");
    let mut names: Vec<String> = folderfox_archive::zip_arc::list(&zip)
        .unwrap()
        .into_iter()
        .map(|i| i.path)
        .collect();
    names.sort();
    assert!(names.contains(&"in/added.txt".to_string()), "entries must not be deleted: {names:?}");
    assert!(names.contains(&"external.txt".to_string()), "external edit must survive: {names:?}");
    pop_archive_stamp(&zip, 0);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn invalidate_replaced_strips_older_destination_owners() {
    let _serial = crate::history::TEST_HISTORY.lock().unwrap_or_else(|e| e.into_inner());
    let stamp = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos();
    let d = std::env::temp_dir().join(format!("ff-inv-rep-{}-{stamp}", std::process::id()));
    let (a, dst, keep_src, keep_dst) = (d.join("a/x"), d.join("d/x"), d.join("a/y"), d.join("d/y"));
    {
        let mut s = STACKS.lock().unwrap_or_else(|e| e.into_inner());
        s.undo.clear();
        s.redo.clear();
        s.undo.push(ScopedEntry {
            id: next_entry_id(),
            window_id: 0,
            entry: UndoEntry::Move(vec![(a.clone(), dst.clone()), (keep_src.clone(), keep_dst.clone())]),
        });
    }
    invalidate_replaced(std::slice::from_ref(&dst));
    let s = STACKS.lock().unwrap_or_else(|e| e.into_inner());
    assert_eq!(s.undo.len(), 1);
    match &s.undo[0].entry {
        UndoEntry::Move(pairs) => assert_eq!(pairs, &vec![(keep_src, keep_dst)]),
        other => panic!("unexpected entry: {other:?}"),
    }
}

#[test]
fn undo_updates_the_stored_folder_size() {
    let _serial = crate::history::TEST_HISTORY.lock().unwrap_or_else(|e| e.into_inner());
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("new.txt");
    std::fs::write(&file, b"12345").unwrap();
    let stop = std::sync::atomic::AtomicBool::new(false);
    assert_eq!(crate::folder_sizes::measure(dir.path(), &stop), Some(5));
    record_for_window(303, UndoEntry::NewFile { path: file, bytes: b"12345".to_vec() });
    dispatch_undo_for_window(303).recv().unwrap().unwrap();
    // The sizes are brought up to date after the reply.
    let started = std::time::Instant::now();
    while crate::folder_sizes::known(dir.path()).map(|k| k.0) != Some(0) {
        assert!(started.elapsed().as_secs() < 10, "the stored size stayed old");
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
}

#[test]
fn undo_for_window_isolates_entries_between_windows() {
    let _serial = crate::history::TEST_HISTORY.lock().unwrap_or_else(|e| e.into_inner());
    let dir = tempfile::tempdir().unwrap();
    let a = dir.path().join("a.txt");
    let b = dir.path().join("b.txt");
    std::fs::write(&b, b"window-a").unwrap();
    {
        let mut s = STACKS.lock().unwrap_or_else(|e| e.into_inner());
        s.undo.clear();
        s.redo.clear();
    }
    record_for_window(101, UndoEntry::Rename { from: a.clone(), to: b.clone() });
    // Window 202 must NOT undo Window 101's rename.
    let err = undo_for_window(202).unwrap_err();
    assert!(err.contains("этом окне") || err.contains("this window"), "unexpected err: {err}");
    assert!(b.exists() && !a.exists());
    // Window 101 undoes its own rename cleanly.
    assert!(undo_for_window(101).is_ok());
    assert!(a.exists() && !b.exists());
    // Window 202 cannot redo Window 101's entry either.
    assert!(redo_for_window(202).is_err());
    assert!(redo_for_window(101).is_ok());
    assert!(b.exists() && !a.exists());
}

#[cfg(unix)]
#[test]
fn copied_file_detects_same_size_same_mtime_replacement_without_sha256() {
    let dir = std::env::temp_dir().join(format!("ff-hist-ctime-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let file = dir.join("copy.txt");
    std::fs::write(&file, b"hello!").unwrap();
    let orig_mtime = std::fs::metadata(&file).unwrap().modified().unwrap();
    let snap = CopiedFile::from_disk(file.clone(), None);
    assert!(snap.unchanged_on_disk());
    // Atomic replace with identical length and restored mtime changes inode/ctime.
    let tmp = dir.join("copy.tmp");
    std::fs::write(&tmp, b"WORLD!").unwrap();
    std::fs::File::options().write(true).open(&tmp).unwrap().set_modified(orig_mtime).unwrap();
    std::fs::rename(&tmp, &file).unwrap();
    assert!(!snap.unchanged_on_disk(), "replaced file must not be treated as unchanged");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn archive_add_undo_refuses_when_another_window_added_later() {
    let _guard = TEST_HISTORY.lock().unwrap_or_else(|e| e.into_inner());
    let dir = tempfile::tempdir().unwrap();
    let zip = dir.path().join("shared.zip");
    folderfox_archive::zip_arc::write_memory_entries(&zip, &[("docs/orig.txt", b"from-a")]).unwrap();

    {
        let mut s = STACKS.lock().unwrap_or_else(|e| e.into_inner());
        s.undo.clear();
        s.redo.clear();
        archive_stamps().lock().unwrap_or_else(|e| e.into_inner()).clear();
    }
    // Window A adds `docs`, then Window B adds `docs/new.txt` to the same archive.
    record_for_window(
        101,
        UndoEntry::ArchiveAdd { archive: zip.clone(), entries: vec!["docs".into()] },
    );
    let new_file = dir.path().join("new.txt");
    std::fs::write(&new_file, b"from-b").unwrap();
    let added_b = crate::fs::archive::add_observed(&zip, "docs", &[new_file], &folderfox_archive::NoObserver).unwrap();
    record_for_window(202, UndoEntry::ArchiveAdd { archive: zip.clone(), entries: added_b });

    // Ctrl+Z in Window A must refuse instead of deleting `docs` together with Window B's `new.txt`.
    let err = undo_for_window(101).unwrap_err();
    assert!(err.contains("Архив изменён"), "expected refusal, got: {err}");
    let names: Vec<String> = folderfox_archive::zip_arc::list(&zip)
        .unwrap()
        .into_iter()
        .map(|e| e.path)
        .collect();
    assert!(names.iter().any(|n| n.ends_with("new.txt")), "Window B's file must remain: {names:?}");
}

#[test]
fn invalidate_replaced_strips_redo_stack_across_windows() {
    let _guard = TEST_HISTORY.lock().unwrap_or_else(|e| e.into_inner());
    let dir = tempfile::tempdir().unwrap();
    let a = dir.path().join("a.txt");
    let b = dir.path().join("b.txt");
    std::fs::write(&b, b"original-a").unwrap();
    {
        let mut s = STACKS.lock().unwrap_or_else(|e| e.into_inner());
        s.undo.clear();
        s.redo.clear();
    }
    // Window A moved a -> b, then undid it (file is back at `a`, Redo holds `b -> a` inverse).
    record_for_window(101, UndoEntry::Move(vec![(a.clone(), b.clone())]));
    assert!(undo_for_window(101).is_ok());
    assert!(a.exists() && !b.exists());

    // Window B overwrites `a` with new content and notifies `invalidate_replaced(&[a])`.
    std::fs::write(&a, b"replaced-by-b").unwrap();
    invalidate_replaced(&[a.clone()]);

    // Ctrl+Y in Window A must NOT move Window B's replacement file to `b`.
    assert!(redo_for_window(101).is_err());
    assert_eq!(std::fs::read(&a).unwrap(), b"replaced-by-b");
    assert!(!b.exists());
}

#[test]
fn per_window_record_gen_keeps_other_window_redo_independent() {
    let _guard = TEST_HISTORY.lock().unwrap_or_else(|e| e.into_inner());
    let dir = tempfile::tempdir().unwrap();
    let a1 = dir.path().join("a1.txt");
    let a2 = dir.path().join("a2.txt");
    let b1 = dir.path().join("b1.txt");
    let b2 = dir.path().join("b2.txt");
    std::fs::write(&a2, b"A").unwrap();
    std::fs::write(&b2, b"B").unwrap();
    {
        let mut s = STACKS.lock().unwrap_or_else(|e| e.into_inner());
        s.undo.clear();
        s.redo.clear();
    }
    record_for_window(101, UndoEntry::Rename { from: a1.clone(), to: a2.clone() });
    assert!(undo_for_window(101).is_ok());
    // Window B records an unrelated op; Window A's Redo must remain intact.
    record_for_window(202, UndoEntry::Rename { from: b1, to: b2 });
    assert!(redo_for_window(101).is_ok());
    assert!(a2.exists() && !a1.exists());
}

#[test]
fn archive_add_undo_does_not_restore_trust_across_external_edit() {
    let _guard = TEST_HISTORY.lock().unwrap_or_else(|e| e.into_inner());
    let dir = tempfile::tempdir().unwrap();
    let zip = dir.path().join("cont.zip");
    folderfox_archive::zip_arc::write_memory_entries(&zip, &[("base.txt", b"base")]).unwrap();
    {
        let mut s = STACKS.lock().unwrap_or_else(|e| e.into_inner());
        s.undo.clear();
        s.redo.clear();
        archive_stamps().lock().unwrap_or_else(|e| e.into_inner()).clear();
    }
    // Add #1 (records stamp under archive lock).
    let f1 = dir.path().join("one.txt");
    std::fs::write(&f1, b"1").unwrap();
    let _ = crate::fs::archive::add_observed_and_record(
        101,
        &zip,
        "docs",
        &[f1],
        &folderfox_archive::NoObserver,
    )
    .unwrap();

    // External program modifies the archive (adds docs/external.txt) without history.
    let ext = dir.path().join("external.txt");
    std::fs::write(&ext, b"external-data-longer").unwrap();
    let _ = crate::fs::archive::add_observed(&zip, "docs", &[ext], &folderfox_archive::NoObserver).unwrap();

    // Add #2 observes changed before_stamp -> breaks continuity with Add #1.
    let f2 = dir.path().join("two.txt");
    std::fs::write(&f2, b"2").unwrap();
    let _ = crate::fs::archive::add_observed_and_record(
        101,
        &zip,
        "other",
        &[f2],
        &folderfox_archive::NoObserver,
    )
    .unwrap();

    // Undoing Add #2 succeeds (its own stamp matches).
    assert!(undo_for_window(101).is_ok());
    // Undoing Add #1 MUST still refuse because an external edit happened after Add #1.
    let err = undo_for_window(101).unwrap_err();
    assert!(err.contains("Архив изменён"), "expected refusal for Add #1, got: {err}");
    let names: Vec<String> = folderfox_archive::zip_arc::list(&zip)
        .unwrap()
        .into_iter()
        .map(|e| e.path)
        .collect();
    assert!(names.iter().any(|n| n.ends_with("external.txt")), "external file must survive: {names:?}");
}

#[test]
fn archive_extract_replacement_invalidates_redo_stack() {
    let _guard = TEST_HISTORY.lock().unwrap_or_else(|e| e.into_inner());
    let dir = tempfile::tempdir().unwrap();
    let a = dir.path().join("a.txt");
    let b = dir.path().join("b.txt");
    std::fs::write(&b, b"orig-a").unwrap();
    {
        let mut s = STACKS.lock().unwrap_or_else(|e| e.into_inner());
        s.undo.clear();
        s.redo.clear();
    }
    // Window A moves a -> b, then undoes so `a` is back and Redo holds move a -> b.
    record_for_window(101, UndoEntry::Move(vec![(a.clone(), b.clone())]));
    assert!(undo_for_window(101).is_ok());
    assert!(a.exists() && !b.exists());

    // Another window extracts an archive overwriting `a.txt` with Replace.
    let zip = dir.path().join("pack.zip");
    folderfox_archive::zip_arc::write_memory_entries(&zip, &[("a.txt", b"extracted-replacement")]).unwrap();
    let replace = |_: &str, _: &Path| crate::fs::archive::ExtractConflict::Replace;
    crate::fs::archive::extract_all_interactive(
        &zip,
        dir.path(),
        false,
        None,
        &folderfox_archive::NoObserver,
        Some(&replace),
    )
    .unwrap();

    // Window A's Redo must have been invalidated so Ctrl+Y cannot move the extracted file.
    assert!(redo_for_window(101).is_err());
    assert_eq!(std::fs::read(&a).unwrap(), b"extracted-replacement");
    assert!(!b.exists());
}

#[test]
fn trim_stack_prunes_evicted_archive_stamps() {
    let _guard = TEST_HISTORY.lock().unwrap_or_else(|e| e.into_inner());
    let dir = tempfile::tempdir().unwrap();
    let zip = dir.path().join("trim.zip");
    folderfox_archive::zip_arc::write_memory_entries(&zip, &[("a.txt", b"a")]).unwrap();
    {
        let mut s = STACKS.lock().unwrap_or_else(|e| e.into_inner());
        s.undo.clear();
        s.redo.clear();
    }
    archive_stamps().lock().unwrap_or_else(|e| e.into_inner()).clear();

    let key = archive_key(&zip);
    record_archive_add(202, &zip, archive_stamp_of(&zip), vec!["a.txt".into()]);
    assert!(archive_stamps().lock().unwrap().contains_key(&key));

    for i in 0..MAX_STACK {
        record_for_window(202, UndoEntry::NewFolder(dir.path().join(format!("d{i}"))));
    }
    assert!(
        !archive_stamps().lock().unwrap().contains_key(&key),
        "evicted archive entry's stamp must be pruned from archive_stamps"
    );
}

#[test]
fn a_copy_without_a_hash_needs_a_matching_identity_to_be_undone() {
    let (id, other) = (7u8, 8u8);
    assert!(identity_allows(false, Some(&id), Some(&id)));
    assert!(!identity_allows(false, Some(&id), Some(&other)));
    assert!(!identity_allows(false, Some(&id), None));
    // Neither hash nor identity: nothing proves the file is ours.
    assert!(!identity_allows(false, None::<&u8>, None));
    // With a hash the content check decides.
    assert!(identity_allows(true, None::<&u8>, None));
}
