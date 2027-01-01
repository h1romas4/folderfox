use super::*;
use core::prelude::v1::test;

#[test]
fn copies_from_a_phone_are_sealed_and_edits_kept() {
    use std::time::{Duration, UNIX_EPOCH};
    let base = tempfile::tempdir().unwrap();
    let copy = |keep: u64| {
        let p = new_copy_dir(base.path(), Duration::from_secs(keep)).unwrap().join("a.jpg");
        assert!(!p.exists(), "a folder of its own each time");
        std::fs::write(&p, "photo").unwrap();
        // The time of the phone, whole seconds.
        std::fs::File::options().write(true).open(&p).unwrap().set_modified(UNIX_EPOCH + Duration::from_secs(1000)).unwrap();
        crate::cloud_vfs::seal_copy(&p, &std::fs::metadata(&p).unwrap());
        assert!(std::fs::metadata(&p).unwrap().permissions().readonly());
        p
    };
    let first = copy(0);
    // Saved to in spite of the flag, by way of a new file. On Windows,
    // overwriting a read-only target requires clearing its attribute first.
    #[cfg(windows)]
    {
        let mut perms = std::fs::metadata(&first).unwrap().permissions();
        perms.set_readonly(false);
        let _ = std::fs::set_permissions(&first, perms);
    }
    std::fs::write(first.with_extension("new"), "my edit").unwrap();
    std::fs::rename(first.with_extension("new"), &first).unwrap();
    let second = copy(0);
    let third = copy(60);
    assert!(second.exists(), "a program may be starting with it");
    let fourth = copy(0);
    assert!(!second.exists() && !third.exists() && fourth.exists());
    assert!(!second.parent().unwrap().exists());
    assert_eq!(std::fs::read_to_string(&first).unwrap(), "my edit");
}

#[test]
fn protected_delete_rejects_system_roots() {
    assert!(is_protected_windows_path(r"\\?\C:\", "C:"));
    assert!(is_protected_windows_path(r"\\?\C:\Windows", "C:"));
    assert!(is_protected_windows_path(r"\\?\C:\Windows\", "C:"));
    assert!(is_protected_windows_path(r"\\?\C:\Program Files", "C:"));
    assert!(is_protected_windows_path(r"C:\Users", "C:"));
    assert!(!is_protected_windows_path(r"\\?\C:\Users\dev\work", "C:"));
    #[cfg(not(windows))]
    {
        assert!(is_protected_delete_target(Path::new("/")));
        assert!(is_protected_delete_target(Path::new("/etc")));
        assert!(is_protected_delete_target(Path::new("/usr")));
        assert!(!is_protected_delete_target(Path::new("/tmp/some-user-folder")));
    }
}

#[test]
fn open_failures_make_one_message() {
    assert_eq!(open_failures_message(&[], 3), None);
    let one = [("a.txt".to_string(), "нет программы".to_string())];
    assert!(open_failures_message(&one, 1).unwrap().contains("a.txt"));
    let single_failure = open_failures_message(&one, 3).unwrap();
    assert!(single_failure.contains('1') && single_failure.contains('3') && single_failure.contains("a.txt"));
    let two = [one[0].clone(), ("b.txt".to_string(), "x".to_string())];
    let msg = open_failures_message(&two, 3).unwrap();
    assert!(msg.contains('2') && msg.contains('3') && msg.contains("a.txt") && !msg.contains("b.txt"), "{msg}");
}

#[test]
fn touched_matches_full_tree_scan() {
    let mut sources = vec![PathBuf::from("src/item"), PathBuf::from("src/item"), PathBuf::from("/"), PathBuf::from("../odd")];
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStrExt;
        sources.push(PathBuf::from(std::ffi::OsStr::from_bytes(b"bad\xff")));
    }
    #[cfg(windows)]
    sources.push(PathBuf::from(r"src\D:other"));
    let mut destinations = vec!["", ".", "..", "./a", "a/../b", "/a//./box.zip/in/", "/"];
    #[cfg(windows)]
    destinations.extend([r"C:", r"C:\Root", r"\\server\share", r"\\?\C:\root\..\dest"]);
    #[cfg(not(windows))]
    destinations.push("//root");
    for dest in destinations {
        let d = Path::new(dest);
        let t = Touched::of(FileOp::Move, &sources, Some(d));
        let trees: Vec<_> = sources.iter().filter_map(|s| s.file_name()).map(|n| d.join(n)).collect();
        assert!(t.folders().eq(t.dirs.iter().chain(&trees)));
        let mut panes = vec![d.to_owned(), d.join("other"), PathBuf::from("src"), PathBuf::from("/elsewhere")];
        panes.extend(trees.iter().cloned());
        panes.extend(trees.iter().map(|p| p.join("deep")));
        #[cfg(windows)]
        panes.push(PathBuf::from(r"c:\ROOT\ITEM\deep"));
        for pane in panes {
            let expected = t.dirs.iter().any(|p| crate::util::path_eq(p, &pane))
                || trees.iter().any(|p| crate::util::path_starts_with(&pane, p));
            assert_eq!(t.affects(&pane), expected, "{dest:?} {pane:?}");
        }
    }
}

#[test]
fn finished_operations_name_the_folders_to_read_again() {
    let (src, arc) = (PathBuf::from("/a/src"), PathBuf::from("/a/box.zip/in"));
    let t = Touched::of(FileOp::Copy, &[src.join("x"), src.join("dir")], Some(&arc));
    assert!(t.affects(&arc) && t.affects(&arc.join("dir/deep")));
    assert!(!t.affects(&src), "a copy leaves the source folder alone");
    assert!(!t.affects(Path::new("/a/box.zip")));
    let t = Touched::of(FileOp::Move, &[src.join("x")], Some(Path::new("/b")));
    assert!(t.affects(&src) && t.affects(Path::new("/b")));
    let t = Touched::of(FileOp::DeletePermanently, &[arc.join("x")], None);
    assert!(t.affects(&arc) && !t.affects(&src));
}

#[test]
fn a_failed_operation_is_reported_to_every_window_once() {
    let dir = std::env::temp_dir().join(format!("folderfox-touched-{}", std::process::id()));
    let (mut one, mut two) = (u64::MAX, 0);
    touched_since(&mut one);
    let _ = futures::executor::block_on(run(FileOp::Copy, vec![dir.join("missing")], Some(dir.clone())));
    assert!(touched_since(&mut one).iter().any(|t| t.affects(&dir)));
    assert!(!touched_since(&mut one).iter().any(|t| t.affects(&dir)));
    assert!(touched_since(&mut two).iter().any(|t| t.affects(&dir)));
}

#[cfg(target_os = "linux")]
#[test]
fn clipboard_payloads_cover_all_targets() {
    use crate::clipboard_serve::Payloads;
    let paths = vec![PathBuf::from("/tmp/a b/файл.txt"), PathBuf::from("/x/y")];
    let copy = Payloads::build(&paths, false, false, uri_encode);
    assert_eq!(copy.uri_list, None);
    assert_eq!(
        String::from_utf8(copy.gnome.clone()).unwrap(),
        "copy\nfile:///tmp/a%20b/%D1%84%D0%B0%D0%B9%D0%BB.txt\nfile:///x/y"
    );
    // Plain text: raw paths, one per line, no URI encoding, no trailing newline.
    assert_eq!(String::from_utf8(copy.plain).unwrap(), "/tmp/a b/файл.txt\n/x/y");
    let cut = Payloads::build(&paths, true, true, uri_encode);
    assert!(cut.gnome.starts_with(b"cut\nfile://"));
    assert_eq!(
        String::from_utf8(cut.uri_list.unwrap()).unwrap(),
        "file:///tmp/a%20b/%D1%84%D0%B0%D0%B9%D0%BB.txt\r\nfile:///x/y\r\n"
    );
}

#[cfg(target_os = "linux")]
#[test]
fn clipboard_request_roundtrip() {
    use crate::clipboard_serve::{decode_request, encode_request};
    let paths = vec![PathBuf::from("/tmp/a b/файл.txt"), PathBuf::from("/x\ny")];
    for cut in [false, true] {
        for uri in [false, true] {
            assert_eq!(decode_request(&encode_request(&paths, cut, uri)), Some((paths.clone(), cut, uri)));
        }
    }
    assert_eq!(decode_request(b"bogus\n/a\0"), None);
    assert_eq!(decode_request(b"copy\n"), None);
}

fn tmp(name: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("folderfox-ops-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d
}

fn wait(rx: futures::channel::oneshot::Receiver<Result<(), String>>) -> Result<(), String> {
    futures::executor::block_on(rx).unwrap()
}

#[test]
fn copy_into_same_folder_keeps_both() {
    let d = tmp("copy-same");
    std::fs::write(d.join("a.txt"), "x").unwrap();
    wait(run(FileOp::Copy, vec![d.join("a.txt")], Some(d.clone()))).unwrap();
    assert_eq!(std::fs::read_to_string(d.join("a.txt")).unwrap(), "x");
    assert_eq!(std::fs::read_to_string(d.join("a (копия).txt")).unwrap(), "x");
    let _ = std::fs::remove_dir_all(d);
}

#[test]
fn move_into_same_folder_is_a_no_op() {
    let d = tmp("move-same");
    std::fs::write(d.join("a.txt"), "data").unwrap();
    wait(run(FileOp::Move, vec![d.join("a.txt")], Some(d.clone()))).unwrap();
    assert_eq!(std::fs::read_to_string(d.join("a.txt")).unwrap(), "data");
    let _ = std::fs::remove_dir_all(d);
}

#[test]
fn folder_into_itself_is_refused() {
    let d = tmp("into-self");
    std::fs::create_dir_all(d.join("A/sub")).unwrap();
    std::fs::write(d.join("A/f.txt"), "f").unwrap();
    assert!(wait(run(FileOp::Move, vec![d.join("A")], Some(d.join("A/sub")))).is_err());
    assert!(d.join("A/f.txt").exists());
    let _ = std::fs::remove_dir_all(d);
}

#[test]
fn copies_a_tree() {
    let d = tmp("tree");
    std::fs::create_dir_all(d.join("src/x/y")).unwrap();
    std::fs::write(d.join("src/x/y/f.txt"), "deep").unwrap();
    std::fs::create_dir_all(d.join("dst")).unwrap();
    wait(run(FileOp::Copy, vec![d.join("src")], Some(d.join("dst")))).unwrap();
    assert_eq!(std::fs::read_to_string(d.join("dst/src/x/y/f.txt")).unwrap(), "deep");
    assert!(!d.join("dst/src/x/y/f.txt.folderfox-part").exists());
    let _ = std::fs::remove_dir_all(d);
}

#[test]
fn a_move_that_stops_halfway_keeps_what_it_did_undoable() {
    use crate::history::UndoEntry;
    let d = tmp("partial-move");
    std::fs::create_dir_all(d.join("src")).unwrap();
    std::fs::write(d.join("src/a.txt"), "A").unwrap();
    let sources = vec![d.join("src/a.txt"), d.join("src/gone.txt")];
    let dst = d.join("dst");
    let job = new_job(FileOp::Move, &sources, dst.clone());
    let mut done = queue::Done::default();
    assert!(queue::run_job_undo_into(&job, &sources, &dst, &mut done).is_err());
    let entries = done.entries();
    assert!(
        matches!(entries.as_slice(), [UndoEntry::Move(m)] if m == &vec![(d.join("src/a.txt"), dst.join("a.txt"))]),
        "{entries:?}"
    );
    let _ = std::fs::remove_dir_all(&d);
}

#[cfg(unix)]
#[test]
fn a_copy_that_stops_halfway_keeps_its_copies_undoable() {
    use crate::history::UndoEntry;
    use std::os::unix::fs::PermissionsExt as _;
    let d = tmp("partial-copy");
    std::fs::create_dir_all(d.join("src/box")).unwrap();
    std::fs::write(d.join("src/box/a.txt"), "A").unwrap();
    std::fs::write(d.join("src/b.txt"), "B").unwrap();
    std::fs::set_permissions(d.join("src/b.txt"), std::fs::Permissions::from_mode(0o000)).unwrap();
    if std::fs::File::open(d.join("src/b.txt")).is_ok() {
        return; // root reads everything
    }
    let sources = vec![d.join("src/box"), d.join("src/b.txt")];
    let dst = d.join("dst");
    let job = new_job(FileOp::Copy, &sources, dst.clone());
    let mut done = queue::Done::default();
    assert!(queue::run_job_undo_into(&job, &sources, &dst, &mut done).is_err());
    let entries = done.entries();
    assert!(
        matches!(
            entries.as_slice(),
            [UndoEntry::CopyManifest { files, dirs }]
                if files.len() == 1
                    && files[0].path == dst.join("box/a.txt")
                    && dirs == &vec![dst.join("box")]
        ),
        "{entries:?}"
    );
    let _ = std::fs::remove_dir_all(&d);
}

#[test]
fn a_cancel_at_the_last_conflict_is_no_success() {
    let d = tmp("cancel-last-conflict");
    std::fs::create_dir_all(d.join("src")).unwrap();
    std::fs::create_dir_all(d.join("dst")).unwrap();
    std::fs::write(d.join("src/a.txt"), "new").unwrap();
    std::fs::write(d.join("dst/a.txt"), "old").unwrap();
    let sources = vec![d.join("src/a.txt")];
    let dst = d.join("dst");
    let job = new_job(FileOp::Copy, &sources, dst.clone());
    let result = std::thread::scope(|s| {
        s.spawn(|| {
            // Cancel while the job waits for the answer to its question.
            while job.asking.lock().unwrap().is_none() {
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
            job.request_cancel();
        });
        run_job_undo(&job, &sources, &dst)
    });
    assert!(result.is_err(), "{result:?}");
    assert_eq!(std::fs::read_to_string(dst.join("a.txt")).unwrap(), "old");
    let _ = std::fs::remove_dir_all(&d);
}

#[test]
fn move_across_moves_a_folder_and_refuses_a_taken_name() {
    let d = tmp("move-across");
    std::fs::create_dir_all(d.join("a/box/sub")).unwrap();
    std::fs::write(d.join("a/box/sub/f.txt"), "F").unwrap();
    std::fs::create_dir_all(d.join("b")).unwrap();
    assert_eq!(move_across(&d.join("a/box"), &d.join("b/box")), Ok(()));
    assert_eq!(std::fs::read_to_string(d.join("b/box/sub/f.txt")).unwrap(), "F");
    assert!(!d.join("a/box").exists());
    std::fs::write(d.join("a/x"), "1").unwrap();
    std::fs::write(d.join("b/x"), "2").unwrap();
    assert!(move_across(&d.join("a/x"), &d.join("b/x")).is_err());
    assert_eq!(std::fs::read_to_string(d.join("b/x")).unwrap(), "2");
    // "Keep both" named it "x (2)": its undo moves it back under "x".
    assert_eq!(move_across(&d.join("b/x"), &d.join("a/x (2)")), Ok(()));
    let names_in = |p: &Path| {
        let mut v: Vec<String> = std::fs::read_dir(p).unwrap().flatten().map(|e| e.file_name().to_string_lossy().into_owned()).collect();
        v.sort();
        v
    };
    assert_eq!(std::fs::read_to_string(d.join("a/x (2)")).unwrap(), "2");
    assert_eq!(std::fs::read_to_string(d.join("a/x")).unwrap(), "1");
    assert_eq!(names_in(&d.join("a")), vec!["x", "x (2)"], "no stage folder is left");
    let _ = std::fs::remove_dir_all(&d);
}

fn job_with(op: FileOp, sources: &[PathBuf], dest: &Path, policy: Conflict) -> Job {
    let job = new_job(op, sources, dest.to_path_buf());
    *job.policy.lock().unwrap() = Some(policy);
    job
}

#[test]
fn undo_never_covers_skipped_or_merged_targets() {
    use crate::history::UndoEntry;
    let d = tmp("undo-conflicts");
    std::fs::create_dir_all(d.join("src/box")).unwrap();
    std::fs::create_dir_all(d.join("dst/box")).unwrap();
    std::fs::write(d.join("src/a.txt"), "new").unwrap();
    std::fs::write(d.join("src/b.txt"), "new").unwrap();
    std::fs::write(d.join("src/box/in.txt"), "new").unwrap();
    std::fs::write(d.join("dst/a.txt"), "mine").unwrap();
    std::fs::write(d.join("dst/box/own.txt"), "mine").unwrap();
    let sources = vec![d.join("src/a.txt"), d.join("src/b.txt"), d.join("src/box")];
    let dst = d.join("dst");

    // Skip: the user's a.txt and box/ are not the job's to undo.
    let job = job_with(FileOp::Copy, &sources, &dst, Conflict::Skip);
    let Some(UndoEntry::CopyManifest { files, .. }) = run_job_undo(&job, &sources, &dst).unwrap() else { panic!() };
    let mut got: Vec<PathBuf> = files.into_iter().map(|f| f.path).collect();
    got.sort();
    assert_eq!(got, vec![dst.join("b.txt"), dst.join("box/in.txt")]);
    assert_eq!(std::fs::read_to_string(dst.join("a.txt")).unwrap(), "mine");

    // Keep both: undo trashes the renamed copy, not the original.
    std::fs::remove_file(dst.join("b.txt")).unwrap();
    std::fs::remove_file(dst.join("box/in.txt")).unwrap();
    let job = job_with(FileOp::Copy, &sources[..1], &dst, Conflict::Rename);
    let Some(UndoEntry::CopyManifest { files, .. }) = run_job_undo(&job, &sources[..1], &dst).unwrap() else { panic!() };
    let got: Vec<PathBuf> = files.into_iter().map(|f| f.path).collect();
    assert_eq!(got, vec![dst.join("a (копия).txt")]);

    // Move with keep both: undo brings back the moved copy only; a
    // folder merged into an existing one is not moved back whole.
    let job = job_with(FileOp::Move, &sources, &dst, Conflict::Rename);
    let got = match run_job_undo(&job, &sources, &dst).unwrap() {
        Some(UndoEntry::Move(g)) => g,
        Some(UndoEntry::MoveMerge { moves, created_dirs, .. }) => {
            assert!(!created_dirs.contains(&dst.join("box")), "pre-existing box must not be in created_dirs");
            moves
        }
        other => panic!("unexpected undo entry: {other:?}"),
    };
    assert!(got.contains(&(d.join("src/a.txt"), dst.join("a (копия) (1).txt")))
        || got.contains(&(d.join("src/a.txt"), dst.join("a (копия 2).txt")))
        || got.iter().any(|(s, t)| s == &d.join("src/a.txt") && t != &dst.join("a.txt")), "{got:?}");
    assert!(!got.iter().any(|(_, t)| t == &dst.join("box") || t == &dst.join("a.txt")), "{got:?}");
    assert_eq!(std::fs::read_to_string(dst.join("a.txt")).unwrap(), "mine");
    assert_eq!(std::fs::read_to_string(dst.join("box/own.txt")).unwrap(), "mine");
    let _ = std::fs::remove_dir_all(d);
}

#[test]
fn copy_folder_into_same_parent_duplicates() {
    let d = tmp("copy-folder-same");
    std::fs::create_dir_all(d.join("box/sub")).unwrap();
    std::fs::write(d.join("box/sub/f.txt"), "hi").unwrap();
    wait(run(FileOp::Copy, vec![d.join("box")], Some(d.clone()))).unwrap();
    assert_eq!(std::fs::read_to_string(d.join("box/sub/f.txt")).unwrap(), "hi");
    assert_eq!(std::fs::read_to_string(d.join("box (копия)/sub/f.txt")).unwrap(), "hi");
    assert!(!d.join("box/box").exists());
    let _ = std::fs::remove_dir_all(d);
}

#[cfg(all(not(windows), not(target_os = "macos")))]
mod linux {
    use super::*;
    use core::prelude::v1::test;
    use super::super::freedesktop as imp;

    #[test]
    fn uri_encode_matches_reference_for_every_byte() {
        use std::ffi::OsStr;
        use std::os::unix::ffi::OsStrExt;

        let mut bytes = Vec::new();
        let mut expected = String::from("file://");
        for b in 0..=u8::MAX {
            bytes.push(b);
            if b.is_ascii_alphanumeric() || b"/-_.~".contains(&b) {
                expected.push(b as char);
            } else {
                expected.push_str(&format!("%{b:02X}"));
            }
            assert_eq!(imp::uri_encode(std::path::Path::new(OsStr::from_bytes(&bytes))), expected);
        }
    }

    #[test]
    fn uri_roundtrip() {
        let p = PathBuf::from("/tmp/a b/ф#%1.txt");
        let u = imp::uri_encode(&p);
        assert!(u.starts_with("file:///tmp/a%20b/"));
        assert!(!u.contains(' ') && !u.contains('#'));
        assert_eq!(imp::uri_decode(&u), Some(p));
        assert_eq!(imp::uri_decode("file://localhost/x%2Fy"), Some(PathBuf::from("/x/y")));
        assert_eq!(imp::uri_decode("file://host/x"), None);
        assert_eq!(imp::uri_decode("file:///bad%zz"), None);
        assert_eq!(imp::uri_decode("http://x/y"), None);
    }

    #[test]
    fn parses_clipboard_formats() {
        let (p, cut) = imp::parse_gnome_files("cut\nfile:///a%20b\nfile:///c");
        assert!(cut);
        assert_eq!(p, vec![PathBuf::from("/a b"), PathBuf::from("/c")]);
        let (_, cut) = imp::parse_gnome_files("copy\nfile:///a");
        assert!(!cut);
        assert_eq!(imp::parse_uri_list("# c\r\nfile:///x\r\n\r\nfile:///y\r\n").len(), 2);
        let t = imp::parse_text_paths("/etc\nhello\nfile:///tmp/q%20z\n");
        assert_eq!(t, vec![PathBuf::from("/etc"), PathBuf::from("/tmp/q z")]);
        assert!(imp::parse_text_paths("/definitely/not/here\n/also missing").is_empty());
    }

    #[test]
    fn trash_moves_with_info_and_unique_names() {
        let d = tmp("trash");
        let root = d.join("Trash");
        let uid = unsafe { libc::getuid() };
        for _ in 0..2 {
            std::fs::write(d.join("f x.txt"), "1").unwrap();
            imp::trash_native(&d.join("f x.txt"), &root, uid).unwrap();
            assert!(!d.join("f x.txt").exists());
        }
        assert!(root.join("files/f x.txt").exists());
        assert!(root.join("files/f x (1).txt").exists());
        let info = std::fs::read_to_string(root.join("info/f x.txt.trashinfo")).unwrap();
        assert!(info.starts_with("[Trash Info]\nPath="));
        assert!(info.contains("f%20x.txt\nDeletionDate="));
        let date = info.lines().nth(2).unwrap().trim_start_matches("DeletionDate=");
        assert_eq!(date.len(), 19);
        assert_eq!(&date[10..11], "T");
        let _ = std::fs::remove_dir_all(d);
    }

    #[test]
    fn trash_keeps_symlink_target_and_dirs() {
        let d = tmp("trash-link");
        let root = d.join("Trash");
        std::fs::create_dir_all(d.join("real/sub")).unwrap();
        std::fs::write(d.join("real/sub/f"), "k").unwrap();
        std::os::unix::fs::symlink(d.join("real"), d.join("lnk")).unwrap();
        imp::trash_native(&d.join("lnk"), &root, 0).unwrap();
        assert!(d.join("real/sub/f").exists());
        assert!(std::fs::symlink_metadata(root.join("files/lnk")).unwrap().file_type().is_symlink());
        imp::trash_native(&d.join("real"), &root, 0).unwrap();
        assert!(root.join("files/real/sub/f").exists());
        let _ = std::fs::remove_dir_all(d);
    }
}

#[cfg(unix)]
mod unix {
    use super::*;
    use core::prelude::v1::test;

    #[test]
    fn permanent_delete_does_not_follow_symlinks() {
        let d = tmp("rm-link");
        std::fs::create_dir_all(d.join("real")).unwrap();
        std::fs::write(d.join("real/f"), "k").unwrap();
        std::os::unix::fs::symlink(d.join("real"), d.join("lnk")).unwrap();
        wait(run(FileOp::DeletePermanently, vec![d.join("lnk")], None)).unwrap();
        assert!(std::fs::symlink_metadata(d.join("lnk")).is_err());
        assert!(d.join("real/f").exists());
        let _ = std::fs::remove_dir_all(d);
    }

    #[test]
    fn links() {
        let d = tmp("links");
        std::fs::write(d.join("a.txt"), "x").unwrap();
        let src = vec![d.join("a.txt")];
        let kinds = link_kinds(&src, &d);
        assert!(kinds.contains(&LinkKind::Symbolic) && kinds.contains(&LinkKind::Hard));
        wait(make_links(LinkKind::Symbolic, src.clone(), d.clone())).unwrap();
        assert_eq!(std::fs::read_to_string(d.join("a (ссылка).txt")).unwrap(), "x");
        wait(make_links(LinkKind::Hard, src.clone(), d.clone())).unwrap();
        assert_eq!(std::fs::read_to_string(d.join("a (ссылка 2).txt")).unwrap(), "x");
        // Folders get no hard link.
        std::fs::create_dir(d.join("sub")).unwrap();
        assert_eq!(link_kinds(&[d.join("sub")], &d), vec![LinkKind::Symbolic]);
        let _ = std::fs::remove_dir_all(d);
    }

    #[test]
    fn splits_commands() {
        assert_eq!(split_command(r#"kitty --title "a b" {dir}"#), vec!["kitty", "--title", "a b", "{dir}"]);
    }

    #[test]
    fn streaming_open_batch_does_not_wait_for_slow_cloud_or_long_lived_apps() {
        use futures::channel::oneshot;
        use std::sync::{Arc, Mutex};
        use std::time::Duration;

        let (tx_cloud, rx_cloud) = oneshot::channel::<()>();
        let rx_cloud = Arc::new(Mutex::new(Some(rx_cloud)));
        let (tx_late_fail, rx_late_fail) = oneshot::channel::<Result<(), String>>();
        let rx_late_fail = Arc::new(Mutex::new(Some(rx_late_fail)));
        let (tx_late_ok, rx_late_ok) = oneshot::channel::<Result<(), String>>();
        let rx_late_ok = Arc::new(Mutex::new(Some(rx_late_ok)));
        let (tx_long_lived, rx_long_lived) = oneshot::channel::<Result<(), String>>();
        let rx_long_lived = Arc::new(Mutex::new(Some(rx_long_lived)));

        let paths = vec![
            PathBuf::from("/tmp/fast_fail.txt"),
            PathBuf::from("/tmp/slow_cloud.bin"),
            PathBuf::from("/tmp/long_app.png"),
            PathBuf::from("/tmp/late_ok.txt"),
            PathBuf::from("/tmp/late_fail.txt"),
        ];

        let (batch_tx, batch_rx) = std::sync::mpsc::channel();
        let added = Arc::new(Mutex::new(Vec::new()));
        let added_bg = added.clone();

        let worker = std::thread::spawn(move || {
            futures::executor::block_on(super::run_open_batch(
                paths,
                6,
                Duration::from_millis(80),
                move |p| {
                    let rx_cloud = rx_cloud.clone();
                    let rx_late_fail = rx_late_fail.clone();
                    let rx_late_ok = rx_late_ok.clone();
                    let rx_long_lived = rx_long_lived.clone();
                    async move {
                        match p.file_name().and_then(|s| s.to_str()) {
                            Some("fast_fail.txt") => super::OpenOutcome::Failed("immediate".into()),
                            Some("slow_cloud.bin") => {
                                let rx = rx_cloud.lock().unwrap().take().unwrap();
                                let _ = rx.await;
                                super::OpenOutcome::Done
                            }
                            Some("long_app.png") => super::OpenOutcome::Running {
                                rx: rx_long_lived.lock().unwrap().take().unwrap(),
                                recent: Some(p),
                            },
                            Some("late_ok.txt") => super::OpenOutcome::Running {
                                rx: rx_late_ok.lock().unwrap().take().unwrap(),
                                recent: Some(p),
                            },
                            Some("late_fail.txt") => super::OpenOutcome::Running {
                                rx: rx_late_fail.lock().unwrap().take().unwrap(),
                                recent: Some(p),
                            },
                            _ => super::OpenOutcome::Done,
                        }
                    }
                },
                |d| async move {
                    let (t_tx, t_rx) = oneshot::channel();
                    std::thread::spawn(move || {
                        std::thread::sleep(d);
                        let _ = t_tx.send(());
                    });
                    let _ = t_rx.await;
                },
                move |p| added_bg.lock().unwrap().push(p),
                move |msgs| {
                    let _ = batch_tx.send(msgs);
                },
            ));
        });

        // Deliver one late failure and one late success while BOTH `slow_cloud.bin` download
        // and `long_app.png` remain unfinished.
        tx_late_ok.send(Ok(())).unwrap();
        tx_late_fail.send(Err("late-boom".into())).unwrap();

        // Both the immediate error and the late error must coalesce and arrive promptly,
        // WITHOUT waiting for either the slow cloud download or the long-lived app.
        let batch = batch_rx
            .recv_timeout(Duration::from_secs(2))
            .expect("errors must stream without blocking on slow cloud download");
        assert_eq!(
            batch,
            vec![
                ("fast_fail.txt".into(), "immediate".into()),
                ("late_fail.txt".into(), "late-boom".into()),
            ]
        );
        assert_eq!(*added.lock().unwrap(), vec![PathBuf::from("/tmp/late_ok.txt")]);

        // Verify cumulative failure count when a second batch of failures arrives later.
        let mut failed_so_far = batch.len();
        let first_msg = super::open_failures_message_with_count(&batch, failed_so_far, 10).unwrap();
        assert!(first_msg.contains("2") && first_msg.contains("10"), "{first_msg}");

        // Now release the cloud download and fail the long-lived app later -> second batch.
        tx_cloud.send(()).unwrap();
        tx_long_lived.send(Err("late-2".into())).unwrap();
        let batch2 = batch_rx
            .recv_timeout(Duration::from_secs(2))
            .expect("second failure batch must arrive");
        assert_eq!(batch2, vec![("long_app.png".into(), "late-2".into())]);
        failed_so_far += batch2.len();
        let second_msg = super::open_failures_message_with_count(&batch2, failed_so_far, 10).unwrap();
        assert!(second_msg.contains("3") && second_msg.contains("10"), "{second_msg}");

        worker.join().unwrap();
        assert_eq!(*added.lock().unwrap(), vec![PathBuf::from("/tmp/late_ok.txt")]);
    }
}

#[test]
fn audit7_late_dest() {
    let d = tmp("audit7-late");
    let from = d.join("a");
    let to = d.join("b");
    std::fs::write(&from, "planned").unwrap();
    let j = job_with(FileOp::Copy, std::slice::from_ref(&from), &d, Conflict::Skip);
    j.set_paused(true);
    std::thread::scope(|s| {
        let work = s.spawn(|| queue::copy_file(&j, &from, &to, &mut [0u8; 32]));
        let started = std::time::Instant::now();
        let ready = loop {
            if std::fs::read_dir(&d)
                .unwrap()
                .flatten()
                .any(|e| e.path().extension() == Some("part".as_ref()))
            {
                break true;
            }
            if started.elapsed().as_secs() > 5 {
                break false;
            }
            std::thread::sleep(std::time::Duration::from_millis(2));
        };
        let wrote = std::fs::write(&to, "other");
        j.set_paused(false);
        let r = work.join().unwrap();
        wrote.unwrap();
        assert!(ready);
        assert!(r.is_err(), "late destination must fail with AlreadyExists instead of overwriting");
        assert_eq!(std::fs::read_to_string(&to).unwrap(), "other");
    });
    let _ = std::fs::remove_dir_all(&d);
}

#[test]
fn audit9_merge_replace_undo_must_not_report_full_success_for_empty_source() {
    let _serial = crate::history::TEST_HISTORY.lock().unwrap_or_else(|e| e.into_inner());
    let d = tmp("audit9-replace");
    let from = d.join("src/box");
    let dst = d.join("dst");
    std::fs::create_dir_all(&from).unwrap();
    std::fs::create_dir_all(dst.join("box")).unwrap();
    std::fs::write(from.join("a"), "NEW").unwrap();
    std::fs::write(dst.join("box/a"), "OLD").unwrap();
    let sources = vec![from.clone()];
    let job = job_with(FileOp::Move, &sources, &dst, Conflict::Replace);
    let entry = run_job_undo(&job, &sources, &dst).unwrap().unwrap();
    let earlier = d.join("earlier");
    std::fs::create_dir(&earlier).unwrap();
    crate::history::record(crate::history::UndoEntry::NewFolder(earlier.clone()));
    crate::history::record(entry);
    assert!(crate::history::undo().is_err());
    assert!(!from.exists() && earlier.is_dir());
    assert_eq!(std::fs::read_to_string(dst.join("box/a")).unwrap(), "NEW");
    crate::history::undo().unwrap();
    assert!(!earlier.exists());
    let _ = std::fs::remove_dir_all(&d);
}

#[test]
fn audit9_mixed_merge_undo_redo() {
    let _serial = crate::history::TEST_HISTORY.lock().unwrap_or_else(|e| e.into_inner());
    let d = tmp("audit9-mixed");
    let from = d.join("src/box");
    let dst = d.join("dst");
    std::fs::create_dir_all(from.join("empty")).unwrap();
    std::fs::create_dir_all(dst.join("box")).unwrap();
    std::fs::write(from.join("a"), "NEW").unwrap();
    std::fs::write(from.join("b"), "B").unwrap();
    std::fs::write(dst.join("box/a"), "OLD").unwrap();
    let other = d.join("src/other");
    std::fs::create_dir_all(&other).unwrap();
    std::fs::create_dir_all(dst.join("other")).unwrap();
    std::fs::write(other.join("c"), "C").unwrap();
    std::fs::write(dst.join("other/c"), "OLD").unwrap();
    let sources = vec![from.clone(), other.clone()];
    let job = job_with(FileOp::Move, &sources, &dst, Conflict::Replace);
    let entry = run_job_undo(&job, &sources, &dst).unwrap().unwrap();
    assert!(matches!(entry, crate::history::UndoEntry::Partial { replacements: 2, .. }));
    crate::history::record(entry);
    let msg = crate::history::undo().unwrap().message;
    assert!(!other.exists());
    assert_eq!(std::fs::read_to_string(dst.join("other/c")).unwrap(), "C");
    assert!(msg.contains("частично") || msg.contains("Partially"), "{msg}");
    assert_eq!(std::fs::read_to_string(from.join("b")).unwrap(), "B");
    assert!(from.join("empty").is_dir() && !from.join("a").exists());
    assert_eq!(std::fs::read_to_string(dst.join("box/a")).unwrap(), "NEW");
    crate::history::redo().unwrap();
    assert!(!from.exists() && dst.join("box/empty").is_dir());
    assert_eq!(std::fs::read_to_string(dst.join("box/b")).unwrap(), "B");
    let _ = std::fs::remove_dir_all(&d);
}

#[test]
fn audit8_partial_copy_manifest() {
    use crate::history::UndoEntry;
    let d = tmp("audit8-partial");
    let dst = d.join("dst");
    std::fs::create_dir_all(dst.join("b")).unwrap();
    std::fs::write(d.join("a"), "A").unwrap();
    std::fs::write(d.join("b"), "B").unwrap();
    let sources = vec![d.join("a"), d.join("b")];
    let job = job_with(FileOp::Copy, &sources, &dst, Conflict::Replace);
    let mut done = queue::Done::default();
    let r = queue::run_job_undo_into(&job, &sources, &dst, &mut done);
    assert!(r.is_err() && dst.join("a").is_file());
    std::fs::write(dst.join("a"), "new edit").unwrap();
    let entries = done.entries();
    let guarded = matches!(entries.as_slice(), [UndoEntry::CopyManifest { files, .. }] if files.len() == 1 && !files[0].unchanged_on_disk());
    let _ = std::fs::remove_dir_all(&d);
    assert!(guarded, "partial operation must record version, not only path: {entries:?}");
}

#[test]
fn audit8_empty_merge_undo() {
    let _serial = crate::history::TEST_HISTORY.lock().unwrap_or_else(|e| e.into_inner());
    let d = tmp("audit8-empty");
    let from = d.join("src/box");
    let dst = d.join("dst");
    std::fs::create_dir_all(from.join("empty")).unwrap();
    std::fs::create_dir_all(dst.join("box")).unwrap();
    let sources = vec![from.clone()];
    let job = job_with(FileOp::Move, &sources, &dst, Conflict::Skip);
    let entry = run_job_undo(&job, &sources, &dst).unwrap();
    assert!(!from.exists() && dst.join("box/empty").is_dir());
    let entry = entry.expect("empty directory move must produce undo entry");

    // Undo restores src/box/empty and removes newly created empty dst/box/empty, keeping dst/box.
    crate::history::record(entry);
    crate::history::undo().unwrap();
    assert!(from.join("empty").is_dir(), "undo must restore pruned empty source dir");
    assert!(!dst.join("box/empty").exists(), "undo must remove newly created empty dest dir");
    assert!(dst.join("box").is_dir(), "pre-existing dest dir must stay");

    // Redo moves it back cleanly.
    crate::history::redo().unwrap();
    assert!(!from.exists() && dst.join("box/empty").is_dir(), "redo must replay empty merge");

    // Foreign file placed inside dst/box/empty before undo must NOT be deleted on undo.
    std::fs::write(dst.join("box/empty/keep.txt"), "foreign").unwrap();
    crate::history::undo().unwrap();
    assert!(from.join("empty").is_dir());
    assert_eq!(std::fs::read_to_string(dst.join("box/empty/keep.txt")).unwrap(), "foreign");

    let _ = std::fs::remove_dir_all(&d);
}

#[test]
fn audit7_merge_undo() {
    let _serial = crate::history::TEST_HISTORY.lock().unwrap_or_else(|e| e.into_inner());
    let d = tmp("audit7-merge");
    let from = d.join("src/box");
    let dst = d.join("dst");
    std::fs::create_dir_all(&from).unwrap();
    std::fs::create_dir_all(dst.join("box")).unwrap();
    std::fs::write(from.join("a"), "A").unwrap();
    std::fs::write(dst.join("box/b"), "B").unwrap();
    let src = vec![from.clone()];
    let j = job_with(FileOp::Move, &src, &dst, Conflict::Skip);
    let mut done = queue::Done::default();
    let u = queue::run_job_undo_into(&j, &src, &dst, &mut done).unwrap();
    assert!(dst.join("box/a").exists());
    assert!(dst.join("box/b").exists());
    let entry = u.expect("successful merge Move must record Undo entry");
    crate::history::record(entry);
    let _ = crate::history::undo().expect("undo of merged Move must restore a");
    assert_eq!(std::fs::read_to_string(from.join("a")).unwrap(), "A");
    assert!(!dst.join("box/a").exists());
    assert_eq!(std::fs::read_to_string(dst.join("box/b")).unwrap(), "B");
    let _ = std::fs::remove_dir_all(&d);
}

#[test]
fn copy_manifest_undo_preserves_edited_and_added_files() {
    let _serial = crate::history::TEST_HISTORY.lock().unwrap_or_else(|e| e.into_inner());
    let d = tmp("copy-manifest-undo");
    let src = d.join("src/folder");
    let dst = d.join("dst");
    std::fs::create_dir_all(&src).unwrap();
    std::fs::create_dir_all(&dst).unwrap();
    std::fs::write(src.join("untouched.txt"), b"same").unwrap();
    std::fs::write(src.join("edited.txt"), b"orig").unwrap();

    let sources = vec![src.clone()];
    let j = job_with(FileOp::Copy, &sources, &dst, Conflict::Skip);
    let entry = run_job_undo(&j, &sources, &dst).unwrap().expect("CopyManifest recorded");

    std::fs::write(dst.join("folder/edited.txt"), b"user-edits!").unwrap();
    std::fs::write(dst.join("folder/new_doc.txt"), b"brand-new").unwrap();

    crate::history::record(entry);
    let res = crate::history::undo().expect("undo must succeed while preserving user changes");
    assert!(res.message.contains("сохранены") || res.message.contains("kept"), "{}", res.message);
    assert!(!dst.join("folder/untouched.txt").exists(), "unmodified copy must be trashed");
    assert_eq!(std::fs::read(dst.join("folder/edited.txt")).unwrap(), b"user-edits!");
    assert_eq!(std::fs::read(dst.join("folder/new_doc.txt")).unwrap(), b"brand-new");
    let _ = std::fs::remove_dir_all(&d);
}

#[test]
fn archive_reopen_preserves_edits_in_first_working_copy() {
    let d = tmp("arc-reopen");
    let arc = d.join("sample.zip");
    {
        let f = std::fs::File::create(&arc).unwrap();
        let mut z = zip::ZipWriter::new(f);
        z.start_file("note.txt", zip::write::SimpleFileOptions::default()).unwrap();
        std::io::Write::write_all(&mut z, b"archive-v1").unwrap();
        z.finish().unwrap();
    }
    let virtual_path = arc.join("note.txt");
    let (first, from_arc1) = super::prepare_open_target(&virtual_path).unwrap();
    assert!(from_arc1);
    assert_eq!(std::fs::read(&first).unwrap(), b"archive-v1");

    std::fs::write(&first, b"user-saved-edit").unwrap();

    let (second, from_arc2) = super::prepare_open_target(&virtual_path).unwrap();
    assert!(from_arc2);
    assert_ne!(first, second, "reopening after edit must use a new working copy");
    assert_eq!(std::fs::read(&first).unwrap(), b"user-saved-edit", "previous edits must survive");
    assert_eq!(std::fs::read(&second).unwrap(), b"archive-v1");
    assert_eq!(super::prepare_open_target(&virtual_path).unwrap().0, second);
    let mut z = zip::ZipWriter::new(std::fs::File::create(&arc).unwrap());
    z.start_file("note.txt", zip::write::SimpleFileOptions::default()).unwrap();
    std::io::Write::write_all(&mut z, b"archive-updated").unwrap();
    z.finish().unwrap();
    let (third, _) = super::prepare_open_target(&virtual_path).unwrap();
    assert_ne!(third, second);
    assert_eq!(std::fs::read(&third).unwrap(), b"archive-updated");
    let _ = std::fs::remove_dir_all(&d);
}

#[test]
fn audit7_skipped_dir() {
    let d = tmp("audit7-skip");
    let from = d.join("src/test");
    let dst = d.join("dst");
    std::fs::create_dir_all(from.join("sub")).unwrap();
    std::fs::create_dir_all(&dst).unwrap();
    std::fs::write(dst.join("test"), "mine").unwrap();
    let src = vec![from.clone()];
    let job = job_with(FileOp::Move, &src, &dst, Conflict::Skip);
    let _ = run_job_undo(&job, &src, &dst).unwrap();
    assert!(from.join("sub").exists(), "skipped folder subtree must not be pruned by Move cleanup");
    let _ = std::fs::remove_dir_all(&d);
}

#[test]
fn move_preserves_equal_length_modified_source() {
    let d = tmp("move-src-modified");
    let from = d.join("doc.txt");
    let to = d.join("dst.txt");
    std::fs::write(&from, b"AAAA").unwrap();
    let old_mtime = std::fs::metadata(&from).unwrap().modified().unwrap();
    let j = job_with(FileOp::Move, std::slice::from_ref(&from), &d, Conflict::Replace);
    // Copy AAAA completely, then overwrite `from` in place with equal-length BBBB keeping identical mtime
    // (even within the same filesystem timestamp tick): SHA-256 verification must reject unlinking `from`.
    let same = queue::copy_then_check_source_for_move_test(&j, &from, &to, || {
        std::fs::write(&from, b"BBBB").unwrap();
        let _ = std::fs::File::options().write(true).open(&from).unwrap().set_modified(old_mtime);
    });
    assert!(!same, "source_still_matches must reject equal-length modified source before Move unlink");
    assert_eq!(std::fs::read(&from).unwrap(), b"BBBB", "newer source bytes must survive");
    assert_eq!(std::fs::read(&to).unwrap(), b"AAAA", "copied bytes remain intact at destination");
    let _ = std::fs::remove_dir_all(&d);
}

#[test]
fn a_copy_replaced_by_another_file_is_not_listed_for_undo() {
    let d = tmp("copy-swapped");
    let (from, to, other) = (d.join("doc.txt"), d.join("copy.txt"), d.join("other.txt"));
    // Large enough for the system copy on Windows, which keeps no hash.
    let (ours, theirs) = (vec![b'A'; 2 << 20], vec![b'B'; 2 << 20]);
    std::fs::write(&from, &ours).unwrap();
    let j = job_with(FileOp::Copy, std::slice::from_ref(&from), &d, Conflict::Replace);
    assert!(queue::copy_then_list_for_undo_test(&j, &from, &to, || ()), "an untouched copy can be undone");
    std::fs::remove_file(&to).unwrap();
    let j = job_with(FileOp::Copy, std::slice::from_ref(&from), &d, Conflict::Replace);
    // A sync client puts its own file, same size and time, over the fresh copy.
    let listed = queue::copy_then_list_for_undo_test(&j, &from, &to, || {
        std::fs::write(&other, &theirs).unwrap();
        let mtime = std::fs::metadata(&to).unwrap().modified().unwrap();
        std::fs::File::options().write(true).open(&other).unwrap().set_modified(mtime).unwrap();
        std::fs::rename(&other, &to).unwrap();
    });
    assert!(!listed, "undo must not trash a file FolderFox did not write");
    let _ = std::fs::remove_dir_all(&d);
}

#[cfg(unix)]
#[test]
fn symlink_replace_keeps_old_target_when_link_cannot_be_replaced() {
    let d = tmp("symlink-replace-safe");
    let src = d.join("src_link");
    let dst = d.join("dst");
    std::fs::create_dir_all(&dst).unwrap();
    let existing_dir = dst.join("src_link");
    std::fs::create_dir_all(&existing_dir).unwrap();
    std::fs::write(existing_dir.join("keep.txt"), b"keep").unwrap();
    std::os::unix::fs::symlink("/nonexistent/target", &src).unwrap();

    let srcs = vec![src.clone()];
    let j = job_with(FileOp::Copy, &srcs, &dst, Conflict::Replace);
    let res = run_job_undo(&j, &srcs, &dst);
    assert!(res.is_err());
    assert_eq!(std::fs::read(existing_dir.join("keep.txt")).unwrap(), b"keep");
    let _ = std::fs::remove_dir_all(&d);
}

#[test]
fn disk_queue_serializes_same_disk_and_allows_parallel_other_disks() {
    use std::sync::atomic::Ordering;
    let sched = DiskScheduler::new();
    configure_queue(true, true, 1);
    let j1 = new_job(FileOp::Copy, &[], PathBuf::from("C:\\dest"));
    let j2 = new_job(FileOp::Copy, &[], PathBuf::from("C:\\dest2"));
    let j3 = new_job(FileOp::Copy, &[], PathBuf::from("D:\\dest"));

    let g1 = sched.acquire(vec!["drive:C".into()], &j1).unwrap();
    // Different disk acquires immediately without blocking.
    let g3 = sched.acquire(vec!["drive:D".into()], &j3).unwrap();
    assert!(!j3.queued.load(Ordering::Relaxed));

    // Same disk blocks until g1 is released; cancelling unblocks cleanly.
    j2.cancel.store(true, Ordering::Relaxed);
    assert!(sched.acquire(vec!["drive:C".into()], &j2).is_none());

    drop(g1);
    drop(g3);
    let j2b = new_job(FileOp::Copy, &[], PathBuf::from("C:\\dest2"));
    assert!(sched.acquire(vec!["drive:C".into()], &j2b).is_some());
}

#[test]
fn mtp_space_precheck_handles_known_unknown_and_boundaries() {
    assert!(super::check_mtp_space(0, None).is_ok());
    assert!(super::check_mtp_space(1024, None).is_ok());
    assert!(super::check_mtp_space(0, Some(0)).is_ok());
    assert!(super::check_mtp_space(100, Some(100)).is_ok());
    assert!(super::check_mtp_space(100, Some(101)).is_ok());
    let err = super::check_mtp_space(101, Some(100)).unwrap_err();
    assert!(
        err.contains("Недостаточно места") || err.contains("Not enough space"),
        "unexpected error: {err}"
    );
    assert!(super::check_mtp_space(1, Some(0)).is_err());
}

#[test]
fn mtp_scan_local_source_totals_sums_tree_and_respects_cancel() {
    use std::sync::atomic::AtomicBool;
    let d = tmp("mtp-scan");
    std::fs::create_dir_all(d.join("sub")).unwrap();
    std::fs::write(d.join("a.bin"), vec![0u8; 120]).unwrap();
    std::fs::write(d.join("sub/b.bin"), vec![0u8; 80]).unwrap();

    let cancel = AtomicBool::new(false);
    let sources = vec![d.clone(), PathBuf::from("::{20D04FE0-3AEA-1069-A2D8-08002B30309D}\\phone")];
    let (bytes, files) = super::scan_local_source_totals(&sources, &cancel);
    assert_eq!(bytes, 200);
    assert_eq!(files, 2);

    let cancelled = AtomicBool::new(true);
    let (bytes_c, files_c) = super::scan_local_source_totals(&sources, &cancelled);
    assert_eq!((bytes_c, files_c), (0, 0));

    let _ = std::fs::remove_dir_all(&d);
}

#[test]
fn mtp_map_shell_progress_scales_and_clamps() {
    assert_eq!(super::map_shell_progress(1000, 0, 50), None);
    assert_eq!(super::map_shell_progress(1000, 100, 25), Some((250, 1000)));
    assert_eq!(super::map_shell_progress(1000, 100, 150), Some((1000, 1000)));
    assert_eq!(super::map_shell_progress(0, 500, 125), Some((125, 500)));
    assert_eq!(super::map_shell_progress(0, 500, 999), Some((500, 500)));
}

#[test]
fn mtp_partial_tracker_cleans_only_newly_created_aborted_items() {
    let mut tracker = super::MtpPartialTracker::default();
    // 1. Pre-existing file overwritten and cancelled -> NEVER cleaned up.
    tracker.on_pre_item("existing.jpg", true);
    tracker.on_post_item(false, Some("existing.jpg"));
    assert!(tracker.finish(true).is_empty());

    // 2. Pre-existing file still in-flight when aborted -> NEVER cleaned up.
    tracker.on_pre_item("existing2.jpg", true);
    assert!(tracker.finish(true).is_empty());

    // 3. First new file succeeds, second new file fails with newly_created -> only second cleaned.
    tracker.on_pre_item("done.jpg", false);
    tracker.on_post_item(true, Some("done.jpg"));
    tracker.on_pre_item("partial_fallback.jpg", false);
    tracker.on_post_item(false, Some("partial_created.jpg"));
    assert_eq!(tracker.finish(true), vec!["partial_created.jpg"]);

    // 4. New file still in-flight when UpdateProgress returns E_ABORT -> cleaned up via fallback.
    tracker.on_pre_item("mid_flight.mp4", false);
    assert_eq!(tracker.finish(true), vec!["mid_flight.mp4"]);

    // 5. Normal completion with no errors -> nothing cleaned up.
    tracker.on_pre_item("clean.txt", false);
    tracker.on_post_item(true, Some("clean.txt"));
    assert!(tracker.finish(false).is_empty());
}

#[test]
fn cloud_paths_compare_case_sensitively() {
    let a = std::path::Path::new("cloud://acct/Docs");
    let b = std::path::Path::new("cloud://acct/docs");
    let c = std::path::Path::new("cloud://acct/Docs/sub");
    assert!(crate::cloud_vfs::is_cloud(a) && crate::cloud_vfs::is_cloud(b));
    assert!(super::path_eq_aware(a, a));
    assert!(!super::path_eq_aware(a, b));
    assert!(super::path_starts_with_aware(c, a));
    assert!(!super::path_starts_with_aware(c, b));
}
