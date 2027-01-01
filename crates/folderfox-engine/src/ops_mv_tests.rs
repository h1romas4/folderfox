use super::*;
use crate::ops::FileOp;
use std::sync::atomic::Ordering;
use std::time::{Duration, SystemTime};

fn tmp(tag: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("folderfox-mv-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d
}

fn names(d: &Path) -> Vec<String> {
    let mut v: Vec<_> = std::fs::read_dir(d).unwrap().flatten().map(|e| e.file_name().to_string_lossy().into_owned()).collect();
    v.sort();
    v
}

/// The stamps of `src` as stage 1 takes them, before the copy.
fn stamps(src: &Path) -> std::collections::HashMap<PathBuf, Stamp> {
    survey(src, &|| false).unwrap().1
}

/// A file with contents and a set time, as `cp -a` leaves its copy.
fn put(path: &Path, data: &[u8], secs: u64) {
    std::fs::write(path, data).unwrap();
    let f = std::fs::File::options().write(true).open(path).unwrap();
    f.set_modified(SystemTime::UNIX_EPOCH + Duration::from_secs(secs)).unwrap();
}

#[test]
fn moves_a_folder_and_counts_it() {
    let d = tmp("a");
    std::fs::create_dir_all(d.join("src/sub/empty")).unwrap();
    std::fs::write(d.join("src/a.txt"), "hello").unwrap();
    std::fs::write(d.join("src/sub/b.txt"), "xy").unwrap();
    std::os::unix::fs::symlink("a.txt", d.join("src/link")).unwrap();
    let job = super::super::queue::new_job(FileOp::Move, &[], d.join("dst"));
    assert_eq!(move_item(&job, &d.join("src"), &d.join("dst")), Ok(Moved::Moved));
    assert!(!d.join("src").exists());
    assert_eq!(std::fs::read_to_string(d.join("dst/sub/b.txt")).unwrap(), "xy");
    assert!(d.join("dst/sub/empty").is_dir());
    assert_eq!(std::fs::read_link(d.join("dst/link")).unwrap(), Path::new("a.txt"));
    assert_eq!(names(&d), vec!["dst"], "no part is left behind");
    let _ = std::fs::remove_dir_all(&d);
}

#[test]
fn moves_a_file() {
    let d = tmp("file");
    put(&d.join("a"), b"A", 1_000_000);
    let job = super::super::queue::new_job(FileOp::Move, &[], d.clone());
    assert_eq!(move_item(&job, &d.join("a"), &d.join("b")), Ok(Moved::Moved));
    assert_eq!(names(&d), vec!["b"]);
    let _ = std::fs::remove_dir_all(&d);
}

#[test]
fn leaves_an_existing_target_alone() {
    let d = tmp("b");
    std::fs::write(d.join("a"), "A").unwrap();
    std::fs::write(d.join("b"), "B").unwrap();
    let job = super::super::queue::new_job(FileOp::Move, &[], d.clone());
    assert_eq!(move_item(&job, &d.join("a"), &d.join("b")), Ok(Moved::NotDone));
    assert_eq!(std::fs::read_to_string(d.join("b")).unwrap(), "B");
    assert!(d.join("a").exists());
    let _ = std::fs::remove_dir_all(&d);
}

#[test]
fn cancel_keeps_the_source() {
    let d = tmp("c");
    std::fs::write(d.join("a"), "A").unwrap();
    let job = super::super::queue::new_job(FileOp::Move, &[], d.clone());
    job.cancel.store(true, Ordering::Relaxed);
    assert!(move_item(&job, &d.join("a"), &d.join("z")).is_err());
    assert_eq!(names(&d), vec!["a"]);
    let _ = std::fs::remove_dir_all(&d);
}

#[test]
fn a_failed_copy_drops_its_part_and_keeps_the_source() {
    // An unreadable file stops cp; nothing of the source is touched.
    let d = tmp("fail");
    std::fs::create_dir_all(d.join("src")).unwrap();
    std::fs::write(d.join("src/ok"), "A").unwrap();
    std::fs::write(d.join("src/locked"), "B").unwrap();
    use std::os::unix::fs::PermissionsExt as _;
    std::fs::set_permissions(d.join("src/locked"), std::fs::Permissions::from_mode(0o000)).unwrap();
    let readable = std::fs::read(d.join("src/locked")).is_ok();
    let job = super::super::queue::new_job(FileOp::Move, &[], d.clone());
    let r = move_item(&job, &d.join("src"), &d.join("dst"));
    std::fs::set_permissions(d.join("src/locked"), std::fs::Permissions::from_mode(0o644)).unwrap();
    // Root reads everything: nothing to check then.
    if !readable {
        assert!(r.is_err(), "{r:?}");
        assert_eq!(names(&d), vec!["src"], "no part, no target");
        assert_eq!(names(&d.join("src")), vec!["locked", "ok"]);
    }
    let _ = std::fs::remove_dir_all(&d);
}

#[test]
fn a_target_that_appeared_meanwhile_is_not_replaced() {
    let d = tmp("f");
    std::fs::write(d.join(".part"), "moved").unwrap();
    std::fs::write(d.join("dst"), "mine").unwrap();
    assert!(rename_noreplace(&d.join(".part"), &d.join("dst")).is_err());
    assert_eq!(std::fs::read_to_string(d.join("dst")).unwrap(), "mine");
    let _ = std::fs::remove_dir_all(&d);
}

#[test]
fn cancellation_keeps_missing_files_when_source_totals_match() {
    // (From a review, moved to the stages.) The copy is at the target;
    // the source lost a (deleted elsewhere) and got c of the same size.
    let d = tmp("same-totals");
    let (src, dst) = (d.join("src"), d.join("dst"));
    for root in [&src, &dst] {
        std::fs::create_dir(root).unwrap();
        put(&root.join("a"), b"alpha", 1_000);
        put(&root.join("b"), b"beta", 1_000);
    }
    let st = stamps(&src);
    std::fs::remove_file(src.join("a")).unwrap();
    put(&src.join("c"), b"gamma", 2_000);
    let r = remove_copied(&src, &dst, &st, &|| false).unwrap_err();
    assert_eq!((r.moved, r.left), (vec![PathBuf::from("b")], 1), "only b moved; the folder holding c stays");
    assert_eq!(std::fs::read(dst.join("a")).unwrap(), b"alpha");
    assert_eq!(std::fs::read(src.join("c")).unwrap(), b"gamma");
    assert_eq!(names(&src), vec!["c"]);
    std::fs::remove_dir_all(d).unwrap();
}

#[test]
fn cancellation_keeps_original_when_log_is_recreated() {
    // (From a review, moved to the stages.) After the copy an
    // application wrote a new app.log of the same size: both stay.
    let d = tmp("log-recreated");
    let (src, dst) = (d.join("src"), d.join("dst"));
    for root in [&src, &dst] {
        std::fs::create_dir(root).unwrap();
        put(&root.join("app.log"), b"older", 1_000);
        put(&root.join("keep.txt"), b"B", 1_000);
    }
    let st = stamps(&src);
    std::fs::remove_file(src.join("app.log")).unwrap();
    put(&src.join("app.log"), b"newer", 3_000);
    assert!(remove_copied(&src, &dst, &st, &|| false).is_err());
    assert_eq!(std::fs::read(src.join("app.log")).unwrap(), b"newer");
    assert_eq!(std::fs::read(dst.join("app.log")).unwrap(), b"older", "the original log survives");
    assert!(!src.join("keep.txt").exists(), "what is unchanged goes");
    std::fs::remove_dir_all(d).unwrap();
}

#[test]
fn cancellation_preserves_the_only_copy_of_an_empty_tree() {
    // (From a review, moved to the stages.) Folders are deleted from the
    // source only, and only once the copy holds them.
    let d = tmp("empty-tree");
    let (src, dst) = (d.join("src"), d.join("dst"));
    std::fs::create_dir_all(src.join("sub")).unwrap();
    std::fs::create_dir_all(dst.join("sub")).unwrap();
    let st = stamps(&src);
    assert_eq!(remove_copied(&src, &dst, &st, &|| false), Ok(()));
    assert!(dst.join("sub").is_dir());
    assert!(!src.exists());
    // A source already gone: nothing to delete, the copy stays.
    assert_eq!(remove_copied(&src, &dst, &st, &|| false), Ok(()));
    assert!(dst.join("sub").is_dir());
    std::fs::remove_dir_all(d).unwrap();
}

#[test]
fn a_stop_during_deleting_keeps_the_rest() {
    let d = tmp("stop");
    let (src, dst) = (d.join("src"), d.join("dst"));
    for root in [&src, &dst] {
        std::fs::create_dir(root).unwrap();
        put(&root.join("a"), b"A", 1_000);
    }
    let st = stamps(&src);
    assert!(remove_copied(&src, &dst, &st, &|| true).is_err());
    assert_eq!(std::fs::read(src.join("a")).unwrap(), b"A");
    assert_eq!(std::fs::read(dst.join("a")).unwrap(), b"A");
    std::fs::remove_dir_all(d).unwrap();
}

#[test]
fn sync_failure_and_erofs_preserve_source_via_production_stage2() {
    assert!(!is_tolerable_dir_sync_err(&std::io::Error::from_raw_os_error(libc::EROFS)));
    assert!(!is_tolerable_dir_sync_err(&std::io::Error::from_raw_os_error(libc::EIO)));
    assert!(is_tolerable_dir_sync_err(&std::io::Error::from_raw_os_error(libc::EINVAL)));
    assert!(is_tolerable_dir_sync_err(&std::io::Error::from_raw_os_error(libc::EOPNOTSUPP)));

    // 1) Tree sync EIO fails via real publish_and_remove_source: cleans part, preserves source, hides target.
    let d = tmp("sync-fail");
    let src = d.join("orig.bin");
    let part = d.join(".part");
    let target = d.join("dst.bin");
    std::fs::write(&src, b"precious").unwrap();
    std::fs::write(&part, b"precious").unwrap();
    let st = stamps(&src);
    let job = super::super::queue::new_job(super::super::FileOp::Move, std::slice::from_ref(&src), d.clone());
    let err = publish_and_remove_source(
        &job,
        &src,
        &part,
        &target,
        &st,
        0,
        8,
        1,
        &|| {},
        &|_| Err(std::io::Error::from_raw_os_error(libc::EIO)),
        &sync_parent_dir,
    );
    assert!(err.is_err());
    assert_eq!(std::fs::read(&src).unwrap(), b"precious", "source must survive tree sync failure");
    assert!(!part.exists(), "staged part must be cleaned up");
    assert!(!target.exists(), "target must not be exposed after tree sync failure");

    // 2) Parent dir sync EROFS fails via real publish_and_remove_source: source MUST NOT be deleted.
    let part2 = d.join(".part2");
    let target2 = d.join("dst2.bin");
    std::fs::write(&part2, b"precious").unwrap();
    let err2 = publish_and_remove_source(
        &job,
        &src,
        &part2,
        &target2,
        &st,
        0,
        8,
        1,
        &|| {},
        &|p| sync_copied_tree(p, &|| job.proceed()),
        &|_| Err(std::io::Error::from_raw_os_error(libc::EROFS)),
    );
    assert!(err2.is_err());
    assert_eq!(std::fs::read(&src).unwrap(), b"precious", "source must survive EROFS parent dir sync failure");

    // 3) Cancellation during sync_copied_tree aborts promptly and preserves source.
    let part3 = d.join(".part3");
    let target3 = d.join("dst3.bin");
    std::fs::write(&part3, b"precious").unwrap();
    job.cancel.store(true, std::sync::atomic::Ordering::Relaxed);
    let err3 = publish_and_remove_source(
        &job,
        &src,
        &part3,
        &target3,
        &st,
        0,
        8,
        1,
        &|| {},
        &|p| sync_copied_tree(p, &|| job.proceed()),
        &sync_parent_dir,
    );
    assert!(err3.is_err());
    assert_eq!(std::fs::read(&src).unwrap(), b"precious", "source must survive cancel during sync");
    assert!(!part3.exists(), "staged part must be cleaned up on cancel");
    assert!(!target3.exists(), "target must not be exposed on cancel");

    // 4) Moving into a symlinked destination directory succeeds via real publish_and_remove_source + sync_parent_dir.
    let real_dst = d.join("real_dst");
    let link_dst = d.join("link_dst");
    std::fs::create_dir(&real_dst).unwrap();
    std::os::unix::fs::symlink(&real_dst, &link_dst).unwrap();
    let src4 = d.join("move_me.bin");
    let part4 = link_dst.join(".part4");
    let target4 = link_dst.join("moved.bin");
    std::fs::write(&src4, b"via-symlink").unwrap();
    std::fs::write(&part4, b"via-symlink").unwrap();
    let st4 = stamps(&src4);
    let job4 = super::super::queue::new_job(super::super::FileOp::Move, std::slice::from_ref(&src4), link_dst.clone());
    let res4 = publish_and_remove_source(
        &job4,
        &src4,
        &part4,
        &target4,
        &st4,
        0,
        11,
        1,
        &|| {},
        &|p| sync_copied_tree(p, &|| job4.proceed()),
        &sync_parent_dir,
    );
    assert!(matches!(res4, Ok(Moved::Moved)), "move into symlinked dir must succeed: {res4:?}");
    assert!(!src4.exists(), "source must be removed after synced move into symlinked dir");
    assert_eq!(std::fs::read(real_dst.join("moved.bin")).unwrap(), b"via-symlink");
    let _ = std::fs::remove_dir_all(&d);
}

#[test]
fn sync_copied_tree_and_preserve_timestamps() {
    let d = tmp("sync-mtime");
    let src = d.join("photo.jpg");
    let part = d.join("copy.jpg");
    std::fs::write(&src, b"jpeg-bytes").unwrap();
    let old = std::time::UNIX_EPOCH + std::time::Duration::from_secs(1_700_000_000);
    std::fs::File::options().write(true).open(&src).unwrap().set_modified(old).unwrap();
    let status = std::process::Command::new("cp")
        .args(["-r", "-P", "--preserve=timestamps", "-T", "--"])
        .arg(&src)
        .arg(&part)
        .status()
        .unwrap();
    assert!(status.success());
    sync_copied_tree(&part, &|| true).unwrap();
    let got = std::fs::metadata(&part).unwrap().modified().unwrap();
    assert_eq!(
        got.duration_since(std::time::UNIX_EPOCH).unwrap().as_secs(),
        1_700_000_000
    );
    let _ = std::fs::remove_dir_all(&d);
}

#[test]
fn a_changed_link_stays() {
    let d = tmp("link");
    let (src, dst) = (d.join("src"), d.join("dst"));
    std::fs::create_dir(&src).unwrap();
    std::fs::create_dir(&dst).unwrap();
    std::os::unix::fs::symlink("one", src.join("l")).unwrap();
    std::os::unix::fs::symlink("two", dst.join("l")).unwrap();
    let st = stamps(&src);
    assert!(remove_copied(&src, &dst, &st, &|| false).is_err());
    assert_eq!(std::fs::read_link(src.join("l")).unwrap(), Path::new("one"));
    std::fs::remove_dir_all(d).unwrap();
}

#[test]
fn same_length_and_timestamp_do_not_prove_same_contents() {
    let d = tmp("same-metadata");
    let (src, dst) = (d.join("src"), d.join("dst"));
    // (Review test, given the stamps stage 1 takes.) Copied as "older"...
    put(&src, b"older", 1_000);
    put(&dst, b"older", 1_000);
    let st = stamps(&src);
    // ...then a restore or sync put a different version with the same
    // length and time in its place.
    std::fs::remove_file(&src).unwrap();
    put(&src, b"newer", 1_000);
    let result = remove_copied(&src, &dst, &st, &|| false);
    assert_eq!(std::fs::read(&src).ok().as_deref(), Some(&b"newer"[..]), "{result:?}");
    assert_eq!(std::fs::read(&dst).unwrap(), b"older");
    assert!(result.is_err());
    std::fs::remove_dir_all(d).unwrap();
}

#[test]
fn cancellation_before_cleanup_keeps_empty_source_folders() {
    let d = tmp("stop-empty");
    let (src, dst) = (d.join("src"), d.join("dst"));
    std::fs::create_dir_all(src.join("sub")).unwrap();
    std::fs::create_dir_all(dst.join("sub")).unwrap();
    let result = remove_copied(&src, &dst, &stamps(&src), &|| true);
    assert!(src.join("sub").is_dir(), "cancelled cleanup still removed directories: {result:?}");
    assert!(dst.join("sub").is_dir());
    assert!(result.is_err());
    std::fs::remove_dir_all(d).unwrap();
}

#[test]
fn a_disappeared_target_cannot_mean_move_completed() {
    let d = tmp("target-gone");
    let (src, dst) = (d.join("src"), d.join("dst"));
    put(&src, b"original", 1_000);
    // The destination volume went away just after publication.
    let result = remove_copied(&src, &dst, &stamps(&src), &|| false);
    assert!(result.is_err(), "reported a completed move with an intact source and no target");
    assert_eq!(std::fs::read(&src).unwrap(), b"original");
    std::fs::remove_dir_all(d).unwrap();
}

#[test]
fn undo_of_partial_move_must_not_trash_the_only_copy() {
    use super::super::queue;
    use std::os::unix::fs::{MetadataExt, PermissionsExt};
    // Exercise the real cross-device branch without touching the user's trash.
    let d = tmp("mixed-undo");
    let shm = Path::new("/dev/shm");
    let Ok(meta) = shm.metadata() else { return };
    if meta.dev() == d.metadata().unwrap().dev() || unsafe { libc::geteuid() } == 0 {
        return;
    }
    let out = shm.join(format!("folderfox-mixed-undo-{}", std::process::id()));
    std::fs::create_dir(&out).unwrap();
    let src = d.join("src");
    let dst = out.join("src");
    std::fs::create_dir_all(src.join("locked")).unwrap();
    put(&src.join("locked/b"), b"B", 1_000);
    put(&src.join("a"), b"A", 1_000);
    let mode = |p: &Path, m| std::fs::set_permissions(p, std::fs::Permissions::from_mode(m)).unwrap();
    mode(&src.join("locked"), 0o555);
    let sources = [src.clone()];
    let job = queue::new_job(FileOp::Move, &sources, out.clone());
    let mut done = queue::Done::default();
    let result = queue::run_job_undo_into(&job, &sources, &out, &mut done);
    mode(&src.join("locked"), 0o755);
    mode(&dst.join("locked"), 0o755);
    let only_at_dst = !src.join("a").exists() && std::fs::read(dst.join("a")).unwrap() == b"A";
    let entries = done.entries();
    let trashes_only_copy = entries.iter().any(|e| match e {
        crate::history::UndoEntry::Copy(paths) => paths.iter().any(|p| dst.join("a").starts_with(p)),
        _ => false,
    });
    let both_b = src.join("locked/b").exists() && dst.join("locked/b").exists();
    std::fs::remove_dir_all(out).unwrap();
    std::fs::remove_dir_all(d).unwrap();
    assert!(result.is_err() && both_b, "expected a partial move: {result:?}");
    assert!(only_at_dst);
    assert!(matches!(entries.as_slice(), [crate::history::UndoEntry::Move(pairs)]
        if pairs == &vec![(src.join("a"), dst.join("a"))]), "unexpected history: {entries:?}");
    assert!(!(only_at_dst && trashes_only_copy), "Undo would trash the only copy of a: {entries:?}");
}

#[test]
fn a_file_written_in_place_stays() {
    // Same inode, same length, time set back: ctime still tells.
    let d = tmp("in-place");
    let (src, dst) = (d.join("src"), d.join("dst"));
    put(&src, b"older", 1_000);
    put(&dst, b"older", 1_000);
    let st = stamps(&src);
    std::thread::sleep(std::time::Duration::from_millis(20));
    put(&src, b"newer", 1_000);
    assert!(remove_copied(&src, &dst, &st, &|| false).is_err());
    assert_eq!(std::fs::read(&src).unwrap(), b"newer");
    std::fs::remove_dir_all(d).unwrap();
}

#[test]
fn destination_rewritten_after_publication_keeps_original() {
    let d = tmp("dst-rewritten");
    let (src, dst) = (d.join("src"), d.join("dst"));
    put(&src, b"alpha", 1_000);
    let before = stamps(&src);
    put(&dst, b"alpha", 1_000);
    // A sync client updates the published file before cleanup reaches it.
    put(&dst, b"bravo", 2_000);
    let result = remove_copied(&src, &dst, &before, &|| false);
    let original = std::fs::read(&src).ok();
    let other = std::fs::read(&dst).unwrap();
    std::fs::remove_dir_all(d).unwrap();
    assert_eq!(original.as_deref(), Some(&b"alpha"[..]), "{result:?}");
    assert_eq!(other, b"bravo");
    assert!(result.is_err());
}

#[test]
fn rapid_rewrite_preserving_mtime_keeps_new_source() {
    let d = tmp("rapid-write");
    let (src, dst) = (d.join("src"), d.join("dst"));
    put(&src, b"older", 1_000);
    let before = stamps(&src);
    let copied = std::fs::read(&src).unwrap();
    // No sleep: ctime can stay the same over successive writes.
    put(&src, b"newer", 1_000);
    let equal = before == stamps(&src);
    put(&dst, &copied, 1_000);
    let result = remove_copied(&src, &dst, &before, &|| false);
    let kept = std::fs::read(&src).ok();
    std::fs::remove_dir_all(d).unwrap();
    assert_eq!(kept.as_deref(), Some(&b"newer"[..]), "equal stamps: {equal}, {result:?}");
    assert!(result.is_err());
}

#[test]
fn moving_two_hard_links_does_not_leave_one_behind() {
    use std::os::unix::fs::MetadataExt;
    let d = tmp("hard-links");
    let shm = Path::new("/dev/shm");
    let out = if shm.metadata().is_ok_and(|m| m.dev() != d.metadata().unwrap().dev()) {
        shm.join(format!("folderfox-hardlinks-{}", std::process::id()))
    } else {
        d.join("out")
    };
    std::fs::create_dir(&out).unwrap();
    let (src, dst) = (d.join("src"), out.join("dst"));
    std::fs::create_dir(&src).unwrap();
    put(&src.join("a"), b"same", 1_000);
    std::fs::hard_link(src.join("a"), src.join("b")).unwrap();
    let job = super::super::queue::new_job(FileOp::Move, &[], out.clone());
    let result = move_item(&job, &src, &dst);
    let remaining = src.exists().then(|| names(&src));
    let linked = dst.join("a").metadata().unwrap().ino() == dst.join("b").metadata().unwrap().ino();
    std::fs::remove_dir_all(out).unwrap();
    std::fs::remove_dir_all(d).unwrap();
    assert_eq!(result, Ok(Moved::Moved), "left behind: {remaining:?}");
    assert!(remaining.is_none() && linked);
}

#[test]
fn unreadable_subtree_is_detected_before_source_deletion() {
    use std::os::unix::fs::PermissionsExt;
    let d = tmp("unreadable-subtree");
    let (src, dst) = (d.join("src"), d.join("dst"));
    for root in [&src, &dst] {
        for sub in ["one", "two"] {
            std::fs::create_dir_all(root.join(sub)).unwrap();
            put(&root.join(sub).join("a"), b"A", 1_000);
        }
    }
    // Stack traversal visits the first directory entry last.
    let last = std::fs::read_dir(&dst).unwrap().next().unwrap().unwrap().path();
    std::fs::set_permissions(&last, std::fs::Permissions::from_mode(0o000)).unwrap();
    let unreadable = std::fs::read_dir(&last).is_err();
    let result = remove_copied(&src, &dst, &stamps(&src), &|| false);
    std::fs::set_permissions(&last, std::fs::Permissions::from_mode(0o755)).unwrap();
    let intact = src.join("one/a").exists() && src.join("two/a").exists();
    std::fs::remove_dir_all(d).unwrap();
    if unreadable {
        assert!(intact, "source deletion started before preflight completed: {result:?}");
        assert!(result.unwrap_err().target_unreadable);
    }
}

fn save_during_comparison(tag: &str, save_source: bool, replace: bool) {
    use std::cell::Cell;
    use std::io::Write as _;
    let d = tmp(tag);
    let (src, dst) = (d.join("src"), d.join("dst"));
    let data = vec![b'A'; 512 * 1024];
    put(&src, &data, 1_000);
    put(&dst, &data, 1_000);
    let before = stamp(&src).unwrap();
    let calls = Cell::new(0);
    let step = remove_if_same(&src, &dst, Some(&before), &mut Default::default(), &|| {
        calls.set(calls.get() + 1);
        // The first 256 KiB have been compared. Model a save during a pause.
        if calls.get() == 2 {
            let edited = if save_source { &src } else { &dst };
            if replace {
                put(&d.join("save"), b"new document", 2_000);
                std::fs::rename(d.join("save"), edited).unwrap();
            } else {
                let mut file = std::fs::OpenOptions::new().write(true).open(edited).unwrap();
                file.write_all(b"B").unwrap();
            }
        }
        false
    });
    let original = std::fs::read(&src).ok();
    let destination = std::fs::read(&dst).unwrap();
    std::fs::remove_dir_all(d).unwrap();
    assert!(calls.get() >= 2, "save did not run");
    assert!(original.is_some(), "source removed despite a save during comparison");
    assert!(matches!(step, Step::Kept));
    if replace {
        assert_eq!(original.unwrap(), b"new document");
    } else {
        assert_eq!(original.unwrap()[0], if save_source { b'B' } else { b'A' });
        assert_eq!(destination[0], if save_source { b'A' } else { b'B' });
    }
}

#[test]
fn in_place_save_to_compared_source_block_keeps_the_edit() {
    save_during_comparison("source-edit", true, false);
}

#[test]
fn in_place_save_to_compared_destination_block_keeps_the_original() {
    save_during_comparison("destination-edit", false, false);
}

#[test]
fn editor_save_during_comparison_keeps_the_new_document() {
    save_during_comparison("editor-save", true, true);
}

#[test]
fn empty_directory_stays_if_destination_disappears_after_walk() {
    let d = tmp("empty-after-walk");
    let (src, dst) = (d.join("src"), d.join("dst"));
    std::fs::create_dir(&src).unwrap();
    std::fs::create_dir(&dst).unwrap();
    let calls = std::cell::Cell::new(0);
    let result = remove_copied(&src, &dst, &stamps(&src), &|| {
        calls.set(calls.get() + 1);
        if calls.get() == 2 {
            std::fs::remove_dir(&dst).unwrap();
        }
        false
    });
    let kept = src.is_dir();
    std::fs::remove_dir_all(d).unwrap();
    assert!(calls.get() >= 2);
    assert!(kept, "removed the last directory after destination went away: {result:?}");
    assert!(result.unwrap_err().target_unreadable);
}

#[test]
fn paused_comparison_allows_an_editor_to_save_from_another_thread() {
    let d = tmp("paused-editor");
    let (src, dst) = (d.join("src"), d.join("dst"));
    let data = vec![b'A'; 512 * 1024];
    put(&src, &data, 1_000);
    put(&dst, &data, 1_000);
    put(&d.join("save"), b"new document", 2_000);
    let before = stamp(&src).unwrap();
    let job = super::super::queue::new_job(FileOp::Move, &[], d.clone());
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::scope(|scope| {
        let worker = scope.spawn(|| {
            let checks = std::cell::Cell::new(0);
            remove_if_same(&src, &dst, Some(&before), &mut Default::default(), &|| {
                checks.set(checks.get() + 1);
                if checks.get() == 2 {
                    job.set_paused(true);
                    tx.send(()).unwrap();
                }
                !job.proceed()
            })
        });
        rx.recv_timeout(Duration::from_secs(5)).unwrap();
        std::thread::sleep(Duration::from_millis(20));
        let paused = !worker.is_finished();
        let saved = std::fs::rename(d.join("save"), &src);
        job.set_paused(false);
        saved.unwrap();
        assert!(paused);
        assert!(matches!(worker.join().unwrap(), Step::Kept));
    });
    assert_eq!(std::fs::read(&src).unwrap(), b"new document");
    assert_eq!(std::fs::read(&dst).unwrap(), data);
    std::fs::remove_dir_all(d).unwrap();
}

#[test]
fn cancellation_after_eof_preserves_both_files() {
    let d = tmp("after-eof");
    let (src, dst) = (d.join("src"), d.join("dst"));
    put(&src, b"", 1_000);
    put(&dst, b"", 1_000);
    let before = stamp(&src).unwrap();
    let calls = std::cell::Cell::new(0);
    let step = remove_if_same(&src, &dst, Some(&before), &mut Default::default(), &|| {
        calls.set(calls.get() + 1);
        // Empty files: the first check precedes EOF, the second is after it.
        calls.get() == 2
    });
    assert!(matches!(step, Step::Stopped));
    assert!(src.is_file() && dst.is_file());
    std::fs::remove_dir_all(d).unwrap();
}

#[test]
fn destination_disappearing_during_comparison_stops_cleanup() {
    let d = tmp("copy-gone-during-read");
    let (src, dst) = (d.join("src"), d.join("dst"));
    let data = vec![b'A'; 512 * 1024];
    put(&src, &data, 1_000);
    put(&dst, &data, 1_000);
    let before = stamp(&src).unwrap();
    let calls = std::cell::Cell::new(0);
    let step = remove_if_same(&src, &dst, Some(&before), &mut Default::default(), &|| {
        calls.set(calls.get() + 1);
        if calls.get() == 2 {
            std::fs::remove_file(&dst).unwrap();
        }
        false
    });
    assert!(matches!(step, Step::CopyGone));
    assert_eq!(std::fs::read(src).unwrap(), data);
    std::fs::remove_dir_all(d).unwrap();
}

#[test]
fn comparison_covers_eof_and_block_boundaries() {
    use std::fs::File;
    let d = tmp("compare-edges");
    let (src, dst) = (d.join("src"), d.join("dst"));
    let compare = || same_contents(&mut File::open(&src).unwrap(), &mut File::open(&dst).unwrap(), &|| false);
    for n in [0, 1, 262143, 262144, 262145, 524288, 524289] {
        let mut data = vec![b'x'; n];
        put(&src, &data, 1_000);
        put(&dst, &data, 1_000);
        assert_eq!(compare(), Some(true));
        data.push(b'y');
        put(&dst, &data, 1_000);
        assert_eq!(compare(), Some(false));
        put(&src, &data, 1_000);
        data[n] = b'z';
        put(&dst, &data, 1_000);
        assert_eq!(compare(), Some(false));
        data.pop();
        put(&dst, &data, 1_000);
        assert_eq!(compare(), Some(false));
    }
    std::fs::remove_dir_all(d).unwrap();
}

#[test]
fn sizes_count_what_is_there() {
    let d = tmp("size");
    std::fs::create_dir_all(d.join("x/y")).unwrap();
    std::fs::write(d.join("x/y/f"), "abc").unwrap();
    assert_eq!(size(&d.join("x")), (3, 1, 2));
    let _ = std::fs::remove_dir_all(&d);
}
