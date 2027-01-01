//! Cloud VFS and thumbnail tests.

mod tests {
    use super::super::*;

    #[test]
    fn both_engines_link_immich_assets_without_upload_or_delete() {
        let prof = CloudProfile {
            id: "immich-test".into(),
            name: "Photos".into(),
            kind: CloudKind::Immich,
            endpoint: String::new(),
            username: String::new(),
            secret: String::new(),
            root_path: String::new(),
            insecure_tls: false,
            key_file: String::new(),
            jumps: Vec::new(),
        };
        let entry = RemoteEntry {
            name: "a.jpg".into(),
            rel_path: "Recent/a.jpg".into(),
            is_dir: false,
            size: 12,
            modified_unix: None,
            remote_id: Some("asset".into()),
            thumbnail_url: None,
            parent_id: None,
            media: None,
        };
        // Both feeds already contain the asset. Immich link/unlink are local
        // no-ops here. A normal filename conflict would instead skip the file.
        let dest = Place::Remote { acc: prof.id.clone(), rel: "All photos".into() };
        for op in [FileOp::Move, FileOp::Copy] {
            for plugin in [false, true] {
                let job = Job::for_cloud_test(op, make(&prof.id, "All photos"));
                add_transfer_totals(&job, 2 * entry.size, 1);
                let key = (prof.id.clone(), "All photos".to_string());
                let taken = HashMap::from([(entry.name.clone(), false)]);
                if plugin {
                    let mut tf = PluginTf::new(&job);
                    tf.profs.insert(prof.id.clone(), prof.clone());
                    tf.names.insert(key, taken);
                    let src = PSrc::Cloud { acc: prof.id.clone(), entry: entry.clone() };
                    tf.do_file(src, &dest, &entry.name, entry.size).unwrap();
                    assert!(!tf.skipped);
                } else {
                    let mut ctx = Ctx::new(&job);
                    ctx.profiles = Some(folderfox_cloud::CloudProfiles { profiles: vec![prof.clone()] });
                    ctx.names.insert(key, taken);
                    let src = Src::Remote { acc: prof.id.clone(), entry: entry.clone() };
                    ctx.do_file(&src, &dest, &entry.name).unwrap();
                    assert!(!ctx.skipped);
                }
                assert_eq!(job.done_files.load(Ordering::Relaxed), 1);
                assert_eq!(job.done_bytes.load(Ordering::Relaxed), entry.size);
                assert_eq!(job.total_bytes.load(Ordering::Relaxed), entry.size);
            }
        }
    }

    #[test]
    fn cloud_planning_preserves_native_progress_in_mixed_jobs() {
        let job = Job::for_cloud_test(FileOp::Copy, PathBuf::from("out"));
        job.total_files.store(1, Ordering::Relaxed);
        job.total_bytes.store(11, Ordering::Relaxed);
        add_transfer_totals(&job, 40, 2);
        assert_eq!(job.total_files.load(Ordering::Relaxed), 3);
        assert_eq!(job.total_bytes.load(Ordering::Relaxed), 51);
    }

    #[test]
    fn mixed_move_keeps_undo_on_skip_but_never_moves_downloads_back() {
        use crate::history::{TEST_HISTORY, UndoEntry, record_for_window, undo_snapshot};

        let _serial = TEST_HISTORY.lock().unwrap_or_else(|e| e.into_inner());
        let dir = tempfile::tempdir().unwrap();
        let dest = dir.path().join("dest");
        let moved = dest.join("photos");
        std::fs::create_dir_all(&moved).unwrap();
        std::fs::write(moved.join("a.jpg"), b"local").unwrap();
        let job = Job::for_cloud_test(FileOp::Move, dest);
        *job.result_path.lock().unwrap() = Some(moved.clone());
        record_for_window(90302, UndoEntry::Move(vec![(dir.path().join("photos"), moved.clone())]));
        let has_move = || undo_snapshot().iter().any(|e| {
            matches!(e, UndoEntry::Move(pairs) if pairs.iter().any(|(_, target)| target == &moved))
        });
        let mut tf = PluginTf::new(&job);
        let to = Place::Local(moved.clone());
        let src = PSrc::Plugin { pid: "offline".into(), acc: "plugin:offline".into(), rel: "a.jpg".into() };
        tf.do_file(src, &to, "a.jpg", 5).unwrap();
        assert!(tf.skipped && has_move());
        tf.ensure_dir(&to, "cloud-only").unwrap();
        assert!(!has_move());
    }

    #[test]
    fn drop_rules_follow_explorer() {
        // Same account: plain drag moves, Ctrl copies, Shift moves.
        assert_eq!(drop_op(true, false, false), FileOp::Move);
        assert_eq!(drop_op(true, false, true), FileOp::Copy);
        assert_eq!(drop_op(true, true, false), FileOp::Move);
        // Elsewhere: plain drag copies, Shift moves, Ctrl copies.
        assert_eq!(drop_op(false, false, false), FileOp::Copy);
        assert_eq!(drop_op(false, true, false), FileOp::Move);
        assert_eq!(drop_op(false, false, true), FileOp::Copy);
        let c = |p: &str| PathBuf::from(p);
        assert!(drop_is_same_account(&[c("cloud://a/x"), c("cloud://a/y/z")], &c("cloud://a/dir")));
        assert!(!drop_is_same_account(&[c("cloud://a/x"), c("cloud://b/y")], &c("cloud://a/dir")));
        assert!(!drop_is_same_account(&[c("/tmp/x")], &c("cloud://a/dir")));
        assert!(!drop_is_same_account(&[c("cloud://a/x")], &c("/tmp")));
    }

    #[test]
    fn immich_item_is_found_by_id_and_name() {
        let e = |name: &str, id: &str| RemoteEntry {
            name: name.into(),
            rel_path: format!("Recent/{name}"),
            is_dir: false,
            size: 0,
            modified_unix: None,
            remote_id: Some(id.into()),
            thumbnail_url: None,
            parent_id: None,
            media: None,
        };
        let list = vec![e("a.jpg", "1"), e("a (2).jpg", "2")];
        assert_eq!(pick_by_id(&list, "a (2).jpg", "2", None).unwrap().remote_id.as_deref(), Some("2"));
        // The numbering shifted: the same id is under another name now.
        assert!(pick_by_id(&list, "a.jpg", "2", None).is_none());
        assert!(pick_by_id(&list, "a.jpg", "9", None).is_none());
        assert!(pick_by_id(&list, "a (2).jpg", "2", Some("other-album")).is_none());
    }

    #[test]
    fn ssh_alias_fills_the_account() {
        use crate::sshconfig::SshHost;
        let hosts = vec![SshHost {
            alias: "nas".into(),
            hostname: "10.0.0.7".into(),
            user: Some("bob".into()),
            port: Some(2222),
            identity_file: Some("/keys/id".into()),
            has_extra: false,
            needs_proxy: false,
            jump: None,
        }];
        let base = |endpoint: &str, user: &str| CloudProfile {
            id: "a".into(),
            name: "a".into(),
            kind: CloudKind::Sftp,
            endpoint: endpoint.into(),
            username: user.into(),
            secret: String::new(),
            root_path: String::new(),
            insecure_tls: false,
            key_file: String::new(),
            jumps: Vec::new(),
        };
        let p = apply_ssh_alias(base("NAS", ""), &hosts).unwrap();
        assert_eq!((p.endpoint.as_str(), p.username.as_str(), p.key_file.as_str()), ("10.0.0.7:2222", "bob", "/keys/id"));
        // What is typed in the account wins over the config.
        let p = apply_ssh_alias(base("nas:2200", "al"), &hosts).unwrap();
        assert_eq!((p.endpoint.as_str(), p.username.as_str()), ("10.0.0.7:2200", "al"));
        // Not an alias: untouched.
        assert_eq!(apply_ssh_alias(base("other.example", ""), &hosts).unwrap().endpoint, "other.example");
        // A ProxyCommand is refused, not connected to directly.
        let mut proxied = hosts.clone();
        proxied[0].needs_proxy = true;
        assert!(apply_ssh_alias(base("nas", ""), &proxied).unwrap_err().contains("ProxyCommand"));
        // A ProxyJump becomes the servers to go through, aliases resolved.
        proxied[0].jump = Some("al@gate:2200, inner".into());
        let host = |alias: &str, hostname: &str, jump: Option<&str>| SshHost {
            alias: alias.into(),
            hostname: hostname.into(),
            user: Some("carl".into()),
            port: None,
            identity_file: None,
            has_extra: false,
            needs_proxy: jump.is_some(),
            jump: jump.map(str::to_string),
        };
        proxied.push(host("gate", "gate.example", Some("outer.example")));
        proxied.push(host("inner", "fd00::1", None));
        let p = apply_ssh_alias(base("nas", ""), &proxied).unwrap();
        let way: Vec<(&str, &str)> = p.jumps.iter().map(|j| (j.endpoint.as_str(), j.username.as_str())).collect();
        assert_eq!(way, [("outer.example:22", ""), ("gate.example:2200", "al"), ("[fd00::1]:22", "carl")]);
        // Hosts that lead to each other do not hang it.
        proxied[1].jump = Some("gate".into());
        assert!(apply_ssh_alias(base("nas", ""), &proxied).is_err());
    }

    #[test]
    fn typed_sftp_address_becomes_a_cloud_location() {
        let p = adhoc_sftp("sftp://bob@host.example:2222/srv/data").unwrap();
        let (id, rel) = parse(&p).unwrap();
        assert!(id.starts_with("sftp-"));
        assert_eq!(rel, "srv/data");
        assert_eq!(adhoc_find(&id).unwrap().endpoint, "host.example:2222");
        // Same address, same account.
        assert_eq!(parse(&adhoc_sftp("sftp://bob@host.example:2222/x").unwrap()).unwrap().0, id);
        assert!(adhoc_sftp("ftp://h/x").is_none());
        // Another password for the same address is another account, and the
        // id never carries the password.
        let a = parse(&adhoc_sftp("sftp://amy:one@pw.example/x").unwrap()).unwrap().0;
        let b = parse(&adhoc_sftp("sftp://amy:two@pw.example/x").unwrap()).unwrap().0;
        assert_ne!(a, b);
        assert_eq!(adhoc_find(&a).unwrap().secret, "one");
        assert_eq!(adhoc_find(&b).unwrap().secret, "two");
        assert_eq!(parse(&adhoc_sftp("sftp://amy:one@pw.example/y").unwrap()).unwrap().0, a);
    }

    #[test]
    fn paths_roundtrip() {
        let root = root_of("cloud-1");
        assert_eq!(root, PathBuf::from("cloud://cloud-1"));
        assert!(is_cloud(&root) && !is_cloud(Path::new("/home/x")) && !is_cloud(Path::new("smb://nas/x")));
        let p = make("cloud-1", "Docs/My files/a b.txt");
        assert_eq!(p, PathBuf::from("cloud://cloud-1/Docs/My files/a b.txt"));
        assert_eq!(parse(&p), Some(("cloud-1".into(), "Docs/My files/a b.txt".into())));
        assert_eq!(parse(&root), Some(("cloud-1".into(), String::new())));
        assert_eq!(parse(Path::new("cloud://cloud-1/")), Some(("cloud-1".into(), String::new())));
        assert_eq!(parse(Path::new("cloud://")), None);
        assert_eq!(parse(Path::new("/tmp/x")), None);
    }

    #[test]
    fn plugin_vfs_paths_parse_as_cloud_accounts() {
        let p = PathBuf::from("cloud://plugin:rclone/gdrive/docs");
        assert!(is_cloud(&p));
        let (acc, rel) = parse(&p).unwrap();
        assert_eq!((acc.as_str(), rel.as_str()), ("plugin:rclone", "gdrive/docs"));
        assert_eq!(plugin_vfs_id(&acc), Some("rclone"));
        assert_eq!(plugin_vfs_id("cloud-1"), None);
        assert_eq!(parent(&p), Some(PathBuf::from("cloud://plugin:rclone/gdrive")));
        let crumbs = crumbs_with(&p, "Rclone");
        let names: Vec<&str> = crumbs.iter().map(|(n, _)| n.as_str()).collect();
        assert_eq!(names, ["Rclone", "gdrive", "docs"]);
        assert_eq!(crumbs[0].1, PathBuf::from("cloud://plugin:rclone"));
        assert_eq!(crumbs[2].1, p);
        let root = PathBuf::from("cloud://plugin:rclone");
        assert_eq!(parse(&root), Some(("plugin:rclone".into(), String::new())));
        assert_eq!(parent(&root), None);
    }

    #[test]
    fn a_backslash_in_a_name_is_not_a_separator() {
        let file = |rel: &str| RemoteEntry {
            name: folderfox_cloud::split_rel(rel).1.into(),
            rel_path: rel.into(),
            is_dir: false,
            size: 1,
            modified_unix: None,
            remote_id: None,
            thumbnail_url: None,
            parent_id: None,
            media: None,
        };
        // The folder Docs holds the file `a\b`, its folder `a` another file `b`.
        remember("bs", "Docs", &[file("Docs/a\\b")]);
        remember("bs", "Docs/a", &[file("Docs/a/b")]);
        let p = to_entry("bs", &file("Docs/a\\b")).full().unwrap().clone();
        // The way of delete, rename and move: the path of the row back to the item.
        let (acc, rel) = parse(&p).unwrap();
        assert_eq!((acc.as_str(), rel.as_str()), ("bs", "Docs/a\\b"));
        assert_eq!(cached_entry(&acc, &rel).unwrap().rel_path, "Docs/a\\b");
        assert_eq!(Place::of(&p), Place::Remote { acc: "bs".into(), rel: "Docs/a\\b".into() });
        assert_eq!(parent(&p), Some(make("bs", "Docs")));
        assert_eq!(display_name(&p), "a\\b");
        assert_eq!(crumbs_with(&p, "X").len(), 3);
        assert_eq!(join(&make("bs", "Docs"), "a\\b"), p);
    }

    #[test]
    fn join_parent_and_names() {
        let root = root_of("c");
        let docs = join(&root, "Docs");
        assert_eq!(docs, PathBuf::from("cloud://c/Docs"));
        let f = join(&docs, "a.txt");
        assert_eq!(f, PathBuf::from("cloud://c/Docs/a.txt"));
        assert_eq!(parent(&f), Some(docs.clone()));
        assert_eq!(parent(&docs), Some(root.clone()));
        assert_eq!(parent(&root), None);
        assert_eq!(parent(Path::new("/tmp")), None);
    }

    #[test]
    fn breadcrumbs_start_at_the_account() {
        let c = crumbs_with(&make("c", "A/B"), "My cloud");
        let names: Vec<&str> = c.iter().map(|(n, _)| n.as_str()).collect();
        assert_eq!(names, ["My cloud", "A", "B"]);
        assert_eq!(c[0].1, PathBuf::from("cloud://c"));
        assert_eq!(c[2].1, PathBuf::from("cloud://c/A/B"));
        assert_eq!(crumbs_with(&root_of("c"), "X").len(), 1);
    }

    #[test]
    fn account_lookup_by_id_or_name() {
        let list = vec![
            Account { id: "cloud-1".into(), name: "Home NC".into(), kind: CloudKind::Nextcloud },
            Account { id: "cloud-2".into(), name: "Photos".into(), kind: CloudKind::Immich },
        ];
        assert_eq!(pick(&list, "cloud-2").unwrap().name, "Photos");
        assert_eq!(pick(&list, "home nc").unwrap().id, "cloud-1");
        assert!(pick(&list, "nope").is_none());
    }

    #[test]
    fn cache_paths_are_safe_and_distinct() {
        assert_eq!(safe_segment("a:b*c?.txt"), "a_b_c_.txt");
        assert_eq!(safe_segment(".."), "_");
        assert_eq!(safe_segment("name. "), "name");
        assert_eq!(safe_segment(""), "_");
        let base = Path::new("/cache");
        let p = cache_path_in(base, "cloud-1", "Docs/../x/a:b.txt");
        let name = p.file_name().unwrap().to_string_lossy().into_owned();
        assert!(name.starts_with("a_b~") && name.ends_with(".txt"), "{name}");
        assert_eq!(p.parent().unwrap(), Path::new("/cache").join("cloud-1").join("Docs").join("_").join("x"));
        // Two paths that clean up to the same text still get different files.
        let (a, b) = (cache_path_in(base, "c", "d/a:b.txt"), cache_path_in(base, "c", "d/a?b.txt"));
        assert_ne!(a, b);
        assert_eq!(a, cache_path_in(base, "c", "d/a:b.txt"), "stable");
        // Nothing can climb out of the cache folder.
        assert!(cache_path_in(base, "c", "../../etc/passwd").starts_with(base));
    }

    #[test]
    fn cache_freshness() {
        let t = |s: u64| Some(UNIX_EPOCH + Duration::from_secs(s));
        assert!(cache_is_fresh(10, t(200), 10, Some(100)));
        assert!(!cache_is_fresh(10, t(50), 10, Some(100)), "server file is newer");
        assert!(!cache_is_fresh(9, t(200), 10, Some(100)), "size differs");
        assert!(!cache_is_fresh(10, t(200), 10, None), "size alone cannot validate content");
        assert!(!cache_is_fresh(0, None, 0, None), "nothing to compare");
        assert!(cache_is_fresh(5, t(200), 0, Some(100)), "size unknown, date ok");
    }

    /// A finished download of `text` with the server time `secs`.
    fn downloaded(dir: &Path, text: &str, secs: u64) -> PathBuf {
        let p = dir.join(part_name());
        std::fs::write(&p, text).unwrap();
        set_time(&p, UNIX_EPOCH + Duration::from_secs(secs));
        p
    }

    fn set_time(p: &Path, t: SystemTime) {
        std::fs::File::options().write(true).open(p).unwrap().set_modified(t).unwrap();
    }

    /// What a user does who insists on saving to a read-only file.
    fn edit(p: &Path, text: &str) {
        set_read_only(p, false).unwrap();
        std::fs::write(p, text).unwrap();
    }

    fn server_file(size: u64, time: i64) -> RemoteEntry {
        RemoteEntry {
            name: "a.txt".into(),
            rel_path: "a.txt".into(),
            is_dir: false,
            size,
            modified_unix: Some(time),
            remote_id: None,
            thumbnail_url: None,
            parent_id: None,
            media: None,
        }
    }

    #[test]
    fn cached_copies_are_read_only() {
        let d = tempfile::tempdir().unwrap();
        let dest = d.path().join("a~1.txt");
        assert_eq!(publish_copy(&downloaded(d.path(), "one", 1000), &dest, true), Ok(None));
        assert!(std::fs::metadata(&dest).unwrap().permissions().readonly());
        assert!(!copy_edited(&dest) && usable_copy(&dest, &server_file(3, 1000)));
        // A newer file on the server replaces the read-only copy.
        assert!(!usable_copy(&dest, &server_file(4, 2000)));
        assert_eq!(publish_copy(&downloaded(d.path(), "more", 2000), &dest, true), Ok(None));
        assert_eq!(std::fs::read_to_string(&dest).unwrap(), "more");
        assert!(std::fs::metadata(&dest).unwrap().permissions().readonly());
        // A copy an older version left writable is sealed when it is used.
        let old = d.path().join("b~1.txt");
        std::fs::rename(downloaded(d.path(), "old", 1000), &old).unwrap();
        assert!(usable_copy(&old, &server_file(3, 1000)));
        assert!(std::fs::metadata(&old).unwrap().permissions().readonly());
    }

    #[test]
    fn failed_publish_keeps_old_copy_and_stamp() {
        let d = tempfile::tempdir().unwrap();
        let dest = d.path().join("a~1.txt");
        publish_copy(&downloaded(d.path(), "one", 1000), &dest, true).unwrap();
        let old_stamp = std::fs::read_to_string(stamp_path(&dest)).unwrap();
        assert!(!copy_edited(&dest));

        // 1) A directory source is rejected on all platforms (Windows `MoveFileExW`
        // would otherwise allow replacing a file with a directory).
        let fresh_dir = d.path().join("fresh-dir");
        std::fs::create_dir(&fresh_dir).unwrap();
        assert!(publish_copy(&fresh_dir, &dest, true).is_err());
        assert_eq!(std::fs::read_to_string(&dest).unwrap(), "one");
        assert_eq!(std::fs::read_to_string(stamp_path(&dest)).unwrap(), old_stamp);
        assert!(std::fs::metadata(&dest).unwrap().permissions().readonly());

        // 2) An actual `std::fs::rename` failure after preparing `dest` must
        // restore read-only and leave both the old file and its stamp intact.
        let fresh_file = downloaded(d.path(), "two", 2000);
        #[cfg(windows)]
        {
            use std::os::windows::fs::OpenOptionsExt as _;
            const FILE_SHARE_READ: u32 = 0x0000_0001;
            let _lock = std::fs::OpenOptions::new()
                .read(true)
                .share_mode(FILE_SHARE_READ)
                .open(&dest)
                .unwrap();
            assert!(publish_copy(&fresh_file, &dest, true).is_err());
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            if unsafe { libc::geteuid() } != 0 {
                let prev_mode = std::fs::metadata(d.path()).unwrap().permissions().mode();
                std::fs::set_permissions(d.path(), std::fs::Permissions::from_mode(0o555)).unwrap();
                let res = publish_copy(&fresh_file, &dest, true);
                std::fs::set_permissions(d.path(), std::fs::Permissions::from_mode(prev_mode)).unwrap();
                assert!(res.is_err());
            }
        }

        assert_eq!(std::fs::read_to_string(&dest).unwrap(), "one");
        assert_eq!(std::fs::read_to_string(stamp_path(&dest)).unwrap(), old_stamp);
        assert!(std::fs::metadata(&dest).unwrap().permissions().readonly());
        assert!(!copy_edited(&dest), "failed publish must leave the old copy valid");
    }

    #[test]
    fn edited_cached_copies_are_kept() {
        let d = tempfile::tempdir().unwrap();
        let dest = d.path().join("a~1.txt");
        publish_copy(&downloaded(d.path(), "one", 1000), &dest, true).unwrap();
        // The same size and a later time once passed for a fresh copy.
        edit(&dest, "two");
        assert!(copy_edited(&dest) && !usable_copy(&dest, &server_file(3, 1000)));
        // A thumbnail leaves the edits where they are.
        assert!(publish_copy(&downloaded(d.path(), "new", 2000), &dest, false).is_err());
        assert_eq!(std::fs::read_to_string(&dest).unwrap(), "two");
        // Opening moves them out of the way of the new download.
        let kept = publish_copy(&downloaded(d.path(), "new", 2000), &dest, true).unwrap().unwrap();
        assert_eq!(kept, d.path().join("a~1.local-edits-1.txt"));
        assert_eq!(std::fs::read_to_string(&kept).unwrap(), "two");
        assert!(!std::fs::metadata(&kept).unwrap().permissions().readonly());
        assert_eq!(std::fs::read_to_string(&dest).unwrap(), "new");
        // And again, without touching the first ones.
        edit(&dest, "three");
        let second = publish_copy(&downloaded(d.path(), "new", 2000), &dest, true).unwrap().unwrap();
        assert_eq!(std::fs::read_to_string(&second).unwrap(), "three");
        assert_eq!(std::fs::read_to_string(&kept).unwrap(), "two");
        // Edits made before there were notes are known by their time.
        let old = d.path().join("b~1.txt");
        std::fs::write(&old, "mine").unwrap();
        set_time(&old, UNIX_EPOCH + Duration::from_millis(1_000_500));
        assert!(copy_edited(&old));
    }

    #[test]
    fn pruning_the_cache_spares_edited_copies() {
        let d = tempfile::tempdir().unwrap();
        let (root, week) = (d.path(), Duration::from_secs(7 * 24 * 3600));
        let sub = root.join("acc");
        std::fs::create_dir_all(root.join(".thumbs")).unwrap();
        std::fs::create_dir_all(&sub).unwrap();
        let long_ago = SystemTime::now() - week * 3;
        let copy = |name: &str| {
            let dest = sub.join(name);
            publish_copy(&downloaded(&sub, "one", 1000), &dest, true).unwrap();
            set_time(&stamp_path(&dest), long_ago);
            dest
        };
        let (unused, edited, aside, recent) = (copy("u~1.txt"), copy("e~1.txt"), copy("k~1.txt"), copy("r~1.txt"));
        edit(&edited, "two");
        set_time(&edited, long_ago);
        edit(&aside, "three");
        let aside = set_aside(&aside).unwrap();
        // Whole seconds, as some file systems store it.
        set_time(&aside, UNIX_EPOCH + Duration::from_secs(5000));
        assert!(usable_copy(&recent, &server_file(3, 1000)), "used again");
        let thumb = root.join(".thumbs/t.jpg");
        std::fs::write(&thumb, "t").unwrap();
        set_time(&thumb, long_ago);

        prune_cache(root, week);
        assert!(!unused.exists() && !stamp_path(&unused).exists() && !thumb.exists());
        assert_eq!(std::fs::read_to_string(&edited).unwrap(), "two");
        assert_eq!(std::fs::read_to_string(&aside).unwrap(), "three");
        assert!(recent.exists(), "opened a moment ago, though the file itself is old");
    }

    #[test]
    fn remote_folder_names_are_case_sensitive() {
        let entry = |name: &str, is_dir: bool| RemoteEntry {
            name: name.into(),
            rel_path: name.into(),
            is_dir,
            size: 0,
            modified_unix: None,
            remote_id: None,
            thumbnail_url: None,
            parent_id: None,
            media: None,
        };
        let names = folder_names([entry("Docs", true), entry("readme.txt", false)]);
        assert_eq!(folder_kind_for(&names, "Docs", false), Some(true));
        assert_eq!(folder_kind_for(&names, "readme.txt", false), Some(false));
        assert_eq!(folder_kind_for(&names, "docs", false), None, "case-sensitive server names");
        assert_eq!(folder_kind_for(&names, "README.txt", false), None);
        // Free-name lookup must not think `docs` collides with `Docs`.
        let taken = folder_names([entry("Docs", true)]);
        assert_eq!(unique_name(|n| taken.contains_key(n), "docs"), "docs");
        assert_eq!(unique_name(|n| taken.contains_key(n), "Docs"), "Docs (2)");
        let taken = folder_names([entry("A.txt", false)]);
        assert_eq!(unique_name(|n| taken.contains_key(n), "a.txt"), "a.txt");
    }

    #[test]
    fn pruning_removes_old_orphaned_stamps() {
        let d = tempfile::tempdir().unwrap();
        let (root, week) = (d.path(), Duration::from_secs(7 * 24 * 3600));
        let sub = root.join("acc");
        std::fs::create_dir_all(&sub).unwrap();
        let long_ago = SystemTime::now() - week * 3;
        // A stamp whose copy disappeared long ago.
        let orphan = stamp_path(&sub.join("gone~1.txt"));
        std::fs::write(&orphan, "1 100").unwrap();
        set_time(&orphan, long_ago);
        // A recent orphan is still kept until it is old too.
        let recent_orphan = stamp_path(&sub.join("recent~1.txt"));
        std::fs::write(&recent_orphan, "1 100").unwrap();
        // An edited copy keeps its (old) note.
        let edited = sub.join("edited~1.txt");
        publish_copy(&downloaded(&sub, "one", 1000), &edited, true).unwrap();
        edit(&edited, "two");
        let edited_stamp = stamp_path(&edited);
        set_time(&edited_stamp, long_ago);

        prune_cache(root, week);
        assert!(!orphan.exists(), "old orphaned stamp was not removed");
        assert!(recent_orphan.exists(), "recent stamp must stay");
        assert!(edited.exists(), "edited copy must stay");
        assert!(edited_stamp.exists(), "stamp of an existing copy must stay");
    }

    #[test]
    fn legacy_091_stamp_protects_edited_copy_from_pruning() {
        let d = tempfile::tempdir().unwrap();
        let (root, week) = (d.path(), Duration::from_secs(7 * 24 * 3600));
        let sub = root.join("acc");
        std::fs::create_dir_all(&sub).unwrap();
        let copy = sub.join("report~1.txt");
        std::fs::write(&copy, b"original").unwrap();
        let old_secs = SystemTime::now() - week * 3;
        // Truncate to whole seconds, simulating a 0.9.1 server-timestamped copy.
        let whole = UNIX_EPOCH + Duration::from_secs(old_secs.duration_since(UNIX_EPOCH).unwrap().as_secs());
        set_time(&copy, whole);
        let old_stamp = legacy_stamp_path(&copy);
        std::fs::write(&old_stamp, stamp_of(&std::fs::metadata(&copy).unwrap())).unwrap();
        set_time(&old_stamp, whole);

        // Edit the copy while keeping the whole-second mtime.
        std::fs::write(&copy, b"edited-content!").unwrap();
        set_time(&copy, whole);

        assert!(copy_edited(&copy), "edited copy with 0.9.1 stamp must be detected as edited");
        prune_cache(root, week);
        assert!(copy.exists(), "edited 0.9.1 copy must survive pruning");
        assert!(old_stamp.exists(), "0.9.1 stamp of existing copy must survive pruning");
    }

    #[test]
    fn unique_names_skip_taken_ones() {
        let taken = ["a.txt", "a (2).txt", "dir"];
        let t = |n: &str| taken.contains(&n);
        assert_eq!(unique_name(t, "b.txt"), "b.txt");
        assert_eq!(unique_name(t, "a.txt"), "a (3).txt");
        assert_eq!(unique_name(t, "dir"), "dir (2)");
    }

    #[test]
    fn places_extend_by_name() {
        let r = Place::Remote { acc: "c".into(), rel: String::new() };
        assert_eq!(r.child("A"), Place::Remote { acc: "c".into(), rel: "A".into() });
        assert_eq!(r.child("A").child("b"), Place::Remote { acc: "c".into(), rel: "A/b".into() });
        assert_eq!(Place::Local(PathBuf::from("/x")).child("y"), Place::Local(PathBuf::from("/x/y")));
    }

    #[test]
    fn cloud_errors_read_clearly() {
        assert_eq!(describe_err("boom"), "boom");
        assert_eq!(describe_err(folderfox_cloud::CANCELLED), tr("отменено"));
        assert_eq!(describe_err(folderfox_cloud::UNSUPPORTED), tr("Облако не поддерживает это действие здесь"));
    }

    #[test]
    fn precheck_rules() {
        let c = make("c", "Docs");
        let local = PathBuf::from("/tmp/a");
        assert_eq!(precheck(FileOp::DeletePermanently, std::slice::from_ref(&c), None), Ok(true));
        assert!(precheck(FileOp::DeletePermanently, &[c.clone(), local.clone()], None).is_err());
        assert_eq!(precheck(FileOp::Copy, std::slice::from_ref(&local), Some(&c)), Ok(true));
        assert!(precheck(FileOp::Copy, std::slice::from_ref(&c), Some(&make("c", "Docs/Sub"))).is_err(), "into itself");
        assert_eq!(precheck(FileOp::Move, &[make("c", "Docs/a.txt")], Some(&c)), Ok(false), "same folder");
        assert!(precheck(FileOp::Copy, std::slice::from_ref(&local), Some(Path::new(crate::fs::HOME))).is_err());
        assert!(involves_cloud(&[local], &c) && !involves_cloud(&[PathBuf::from("/a")], Path::new("/b")));
    }

    fn remote(acc: &str, rel: &str) -> Place {
        Place::Remote { acc: acc.into(), rel: rel.into() }
    }

    #[test]
    fn places_are_compared_by_account_and_path() {
        assert!(place_inside(&remote("a", "Docs/Sub"), &remote("a", "Docs")));
        assert!(place_inside(&remote("a", "Docs"), &remote("a", "Docs")));
        assert!(!place_inside(&remote("a", "Docs2"), &remote("a", "Docs")), "a prefix of the text is not a parent");
        assert!(!place_inside(&remote("b", "Docs/Sub"), &remote("a", "Docs")), "another account");
        assert!(place_parent_is(&remote("a", "Docs/x.txt"), &remote("a", "Docs")));
        assert!(place_parent_is(&remote("a", "x.txt"), &remote("a", "")));
        assert!(!place_parent_is(&remote("a", "Docs/x.txt"), &remote("a", "Other")));
    }

    #[test]
    fn replacing_the_source_itself_is_recognised() {
        // One of several sources already lies in the destination: uploading it
        // "over" itself, then deleting the source, would lose the file.
        assert!(same_remote("a", "Docs/x.txt", "a", "Docs", "x.txt"));
        assert!(same_remote("a", "/Docs/x.txt/", "a", "Docs/", "x.txt"));
        assert!(same_remote("a", "x.txt", "a", "", "x.txt"));
        assert!(!same_remote("a", "Docs/X.TXT", "a", "Docs/", "x.txt"), "remote paths are case-sensitive");
        assert!(!same_remote("a", "Docs/a.txt", "a", "docs", "a.txt"));
        assert!(!same_remote("a", "Docs/x.txt", "b", "Docs", "x.txt"), "another account");
        assert!(!same_remote("a", "Docs/x.txt", "a", "Other", "x.txt"));
    }

    #[test]
    fn server_names_become_safe_local_names() {
        let fix = |n: &str, local: bool, win: bool| fix_name_for(n, local, win);
        for bad in ["", ".", "..", "a\0b"] {
            assert_eq!(fix(&bad.replace("\\0", "\0"), true, false), NameFix::Skip, "{bad:?}");
        }
        assert_eq!(fix("ok.txt", true, true), NameFix::Same);
        assert_eq!(fix("a/b", true, false), NameFix::Changed("a_b".into()));
        assert_eq!(fix("..\\evil", true, false), NameFix::Changed(".._evil".into()));
        assert_eq!(fix("C:\\x", true, true), NameFix::Changed("C__x".into()));
        assert_eq!(fix("file.txt:stream", true, true), NameFix::Changed("file.txt_stream".into()));
        assert_eq!(fix("a:b", true, false), NameFix::Same, "a colon is fine outside Windows");
        assert_eq!(fix("CON", true, true), NameFix::Changed("_CON".into()));
        assert_eq!(fix("com1.txt", true, true), NameFix::Changed("_com1.txt".into()));
        assert_eq!(fix("COM0", true, true), NameFix::Same);
        assert_eq!(fix("COM¹.txt", true, true), NameFix::Changed("_COM¹.txt".into()));
        assert_eq!(fix("lpt²", true, true), NameFix::Changed("_lpt²".into()));
        assert_eq!(fix("COM¹x", true, true), NameFix::Same);
        assert_eq!(fix("name. ", true, true), NameFix::Changed("name".into()));
        assert_eq!(fix("tab\there", true, false), NameFix::Changed("tab_here".into()));
        // For a server: control characters (FTP command injection) and backslashes go.
        assert_eq!(fix("a\r\nDELE x", false, false), NameFix::Changed("a__DELE x".into()));
        assert_eq!(fix("a:b?", false, true), NameFix::Same);
    }

    #[test]
    fn typed_names_are_validated() {
        for ok in ["a", "My folder", "файл.txt", "a:b"] {
            assert!(valid_name(ok), "{ok}");
        }
        for bad in ["", " ", ".", "..", "a/b", "a\\b", "x\ny", "x\0"] {
            assert!(!valid_name(bad), "{bad:?}");
        }
    }

    #[test]
    fn download_size_check() {
        assert!(size_matches(10, 10) && size_matches(5, 0));
        assert!(!size_matches(9, 10), "a short download is refused");
        let zero = RemoteEntry {
            name: "a.bin".into(),
            rel_path: "a.bin".into(),
            is_dir: false,
            size: 0,
            modified_unix: None,
            remote_id: None,
            media: None,
            parent_id: None,
            thumbnail_url: None,
        };
        assert!(verify_remote_entry_size(Some(&zero), "a.bin", 0).is_ok());
        assert!(
            verify_remote_entry_size(Some(&zero), "a.bin", 128).is_err(),
            "zero server size must not validate a non-empty move"
        );
        assert!(verify_remote_entry_size(None, "a.bin", 0).is_err());
        // Immich may omit EXIF size (0) right after upload or before indexing.
        assert!(verify_remote_entry_size_for(CloudKind::Immich, Some(&zero), "a.bin", 128).is_ok());
        assert!(download_size_ok(CloudKind::Immich, 128, 0, true));
        assert!(!download_size_ok(CloudKind::Immich, 0, 0, true));
        assert!(!download_size_ok(CloudKind::WebDav, 128, 0, true));
        assert!(download_size_ok(CloudKind::WebDav, 128, 0, false));
        assert_eq!(remote_transfer_expected_size(CloudKind::Immich, 0, 128), Some(128));
        assert_eq!(remote_transfer_expected_size(CloudKind::Immich, 0, 0), None);
        assert_eq!(remote_transfer_expected_size(CloudKind::WebDav, 0, 128), None);
        assert!(immich_skip_post_upload_list("All photos"));
        assert!(immich_skip_post_upload_list("Recent"));
        assert!(!immich_skip_post_upload_list("Albums/Trip"));
    }

    #[cfg(unix)]
    #[test]
    fn dir_sync_never_ignores_erofs_or_eio() {
        assert!(is_tolerable_dir_sync_err(&io::Error::from_raw_os_error(libc::EINVAL)));
        assert!(is_tolerable_dir_sync_err(&io::Error::from_raw_os_error(libc::EOPNOTSUPP)));
        assert!(is_tolerable_dir_sync_err(&io::Error::from_raw_os_error(libc::EBADF)));
        assert!(!is_tolerable_dir_sync_err(&io::Error::from_raw_os_error(libc::EROFS)));
        assert!(!is_tolerable_dir_sync_err(&io::Error::from_raw_os_error(libc::EIO)));
        assert!(!is_tolerable_dir_sync_err(&io::Error::from_raw_os_error(libc::ENOSPC)));
    }

    #[test]
    fn plugin_tf_skips_listing_immich_feeds_and_verifies_feed_uploads_without_list() {
        let prof = CloudProfile {
            id: "immich-feed-test".into(),
            name: "Photos".into(),
            kind: CloudKind::Immich,
            endpoint: String::new(),
            username: String::new(),
            secret: String::new(),
            root_path: String::new(),
            insecure_tls: false,
            key_file: String::new(),
            jumps: Vec::new(),
        };
        let job = Job::for_cloud_test(FileOp::Move, make(&prof.id, "All photos"));
        let mut tf = PluginTf::new(&job);
        tf.profs.insert(prof.id.clone(), prof.clone());
        let to = Place::Remote { acc: prof.id.clone(), rel: "All photos".into() };
        assert!(tf.names_for(&to).unwrap().is_empty());
        assert!(verify_cloud_upload(&prof, "All photos", "photo.jpg", Some(4096)).is_ok());
    }

    #[test]
    fn missing_plugin_vfs_prefix_stays_isolated_from_cloud_profiles() {
        assert_eq!(canonical("plugin:nonexistent-vfs"), "plugin:nonexistent-vfs");
        assert!(account("plugin:nonexistent-vfs").is_none());
        assert!(profile("plugin:nonexistent-vfs").is_err());
    }

    #[test]
    fn clipboard_marker_ignores_a_later_copy_elsewhere() {
        let items = vec![make("c", "a.txt"), make("c", "b.txt")];
        clip_set(&items, true);
        assert!(clip_active());
        let marker = clip_marker(&items);
        assert_eq!(clip_take_if(Some(&marker)), Some((items.clone(), true)));
        assert!(clip_active(), "still valid until something else is copied");
        assert_eq!(clip_take_if(Some("something copied in another app")), None);
        assert!(!clip_active());
        clip_set(&items, false);
        assert_eq!(clip_take_if(None), None, "clipboard now holds files or nothing");
    }
}

mod thumb_tests {
    use super::super::*;
    use core::prelude::v1::test;

    #[test]
    fn thumbnail_download_size_limit() {
        assert!(!thumb_size_ok(0));
        assert!(thumb_size_ok(1));
        assert!(thumb_size_ok(THUMB_MAX_BYTES));
        assert!(!thumb_size_ok(THUMB_MAX_BYTES + 1));
    }

    #[test]
    fn gate_never_lets_more_than_the_limit_in() {
        use std::sync::atomic::AtomicUsize;
        static GATE: Gate = Gate::new(2);
        static NOW: AtomicUsize = AtomicUsize::new(0);
        static PEAK: AtomicUsize = AtomicUsize::new(0);
        let threads: Vec<_> = (0..8)
            .map(|_| {
                std::thread::spawn(|| {
                    let _g = GATE.enter();
                    let n = NOW.fetch_add(1, Ordering::SeqCst) + 1;
                    PEAK.fetch_max(n, Ordering::SeqCst);
                    std::thread::sleep(Duration::from_millis(20));
                    NOW.fetch_sub(1, Ordering::SeqCst);
                })
            })
            .collect();
        for t in threads {
            t.join().unwrap();
        }
        assert!(PEAK.load(Ordering::SeqCst) <= 2);
        assert_eq!(*GATE.inside.lock().unwrap(), 0);
    }
}
