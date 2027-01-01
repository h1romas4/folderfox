//! Tests of the operation queue.

use super::*;

#[test]
fn recycle_empty_requires_successful_zero_counts() {
    assert!(recycle_empty_confirmed(&Ok((0, 0))));
    assert!(!recycle_empty_confirmed(&Ok((1, 0))));
    assert!(!recycle_empty_confirmed(&Ok((0, 1))));
    assert!(!recycle_empty_confirmed(&Err(String::new())));
}

#[test]
fn bin_info_survives_until_data_is_gone() {
    let dir = std::env::temp_dir().join(format!("ff-bin-pair-{}", std::process::id()));
    std::fs::create_dir(&dir).unwrap();
    let data = dir.join("$Rtest");
    let info = dir.join("$Itest");
    std::fs::write(&data, b"data").unwrap();
    std::fs::write(&info, b"info").unwrap();
    remove_bin_info(&data, &info).unwrap();
    assert!(info.exists());
    std::fs::remove_file(&data).unwrap();
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(dir.join("missing"), &data).unwrap();
        remove_bin_info(&data, &info).unwrap();
        assert!(info.exists());
        std::fs::remove_file(&data).unwrap();
    }
    remove_bin_info(&data, &info).unwrap();
    assert!(entry_gone(&info));
    std::fs::remove_dir(dir).unwrap();
}

#[test]
fn relative_copy_checks_components_before_joining() {
    for name in ["", "/a", "a/", "a//b", "a/../b", "a/./b", "a\\b", "a\0b"] {
        assert!(relative_copy_parts(name.as_ref()).is_err(), "{name:?}");
    }
    #[cfg(windows)]
    for name in ["C:/file", "a/C:evil", "folder/CON", "a/b:stream", "a/.. /b"] {
        assert!(relative_copy_parts(name.as_ref()).is_err(), "{name:?}");
    }
}

#[test]
fn replacement_rechecks_displaced_file_and_restores_a_new_arrival() {
    let dir = tempfile::tempdir().unwrap();
    let part = dir.path().join("partial");
    let to = dir.path().join("destination");
    std::fs::write(&part, b"copy").unwrap();
    std::fs::write(&to, b"old").unwrap();
    let stamp = FileStamp::of(&std::fs::metadata(&to).unwrap());
    std::fs::write(&to, b"late edit").unwrap();
    let mut keep = false;
    assert_eq!(publish_replacement(&part, &to, &stamp, &mut keep).unwrap_err().kind(), std::io::ErrorKind::AlreadyExists);
    assert!(!keep);
    assert_eq!(std::fs::read(&to).unwrap(), b"late edit");
    assert_eq!(std::fs::read(&part).unwrap(), b"copy");
    let stamp = FileStamp::of(&std::fs::metadata(&to).unwrap());
    publish_replacement(&part, &to, &stamp, &mut keep).unwrap();
    assert_eq!(std::fs::read(&to).unwrap(), b"copy");
    assert!(!part.exists());
}

#[cfg(test)]
mod mixed_transfer_tests {
    use super::super::*;

    impl Job {
        pub(crate) fn for_cloud_test(op: FileOp, dest: PathBuf) -> Self {
            let job = new_job(op, &[], dest);
            *job.policy.lock().unwrap() = Some(Conflict::Skip);
            job
        }
    }

    #[test]
    fn mixed_batch_uses_native_conflicts_even_if_plugin_planning_fails() {
        // The plugin root is rejected locally, without starting any plugin.
        for op in [FileOp::Copy, FileOp::Move] {
            let dir = tempfile::tempdir().unwrap();
            let src = dir.path().join("photo.jpg");
            let dest = dir.path().join("out");
            std::fs::create_dir(&dest).unwrap();
            std::fs::write(&src, b"local").unwrap();
            let existing = dest.join("photo.jpg");
            std::fs::write(&existing, b"old").unwrap();
            let sources = [crate::cloud_vfs::root_of("plugin:offline"), src.clone()];
            let job = with_window(90301, || new_job(op, &sources, dest.clone()));
            *job.policy.lock().unwrap() = Some(Conflict::Rename);
            assert!(run_job(&job, &sources, &dest).is_err());
            let published = job.result_path.lock().unwrap().clone().unwrap();
            assert_eq!(published.parent(), Some(dest.as_path()));
            assert_ne!(published, existing);
            assert_eq!(std::fs::read(&existing).unwrap(), b"old");
            assert_eq!(std::fs::read(&published).unwrap(), b"local");
            assert_eq!(src.exists(), op == FileOp::Copy);
            assert_eq!(job.done_files.load(Ordering::Relaxed), 1);
            crate::history::invalidate_replaced(&[published]);
        }
    }

    #[test]
    fn mixed_batch_stops_before_cloud_on_native_failure() {
        for account in ["offline", "plugin:offline"] {
            let dir = tempfile::tempdir().unwrap();
            let src = dir.path().join("missing.txt");
            let dest = dir.path().join("out");
            let sources = [crate::cloud_vfs::make(account, "remote.txt"), src.clone()];
            let job = new_job(FileOp::Copy, &sources, dest.clone());
            let err = run_job(&job, &sources, &dest).unwrap_err();
            assert!(err.contains("missing.txt"), "{err}");
            assert_eq!(job.done_files.load(Ordering::Relaxed), 0);
        }
    }
}

#[cfg(test)]
mod archive_job_tests {
    use super::super::*;

    fn copy_with_answers(job: &Job, sources: &[PathBuf], answers: &[&str]) -> (Result<(), String>, Vec<(String, bool)>) {
        std::thread::scope(|scope| {
            let worker = scope.spawn(|| run_archive_job(job, sources, &job.dest));
            let started = Instant::now();
            let mut questions = Vec::new();
            while !worker.is_finished() {
                if started.elapsed() > Duration::from_secs(10) {
                    job.request_cancel();
                    panic!("archive copy did not settle");
                }
                if let Some(question) = job.password_prompt() {
                    let answer = answers.get(questions.len());
                    questions.push(question);
                    match answer {
                        Some(pw) => job.answer_password(pw.to_string()),
                        None => job.request_cancel(),
                    }
                }
                std::thread::sleep(Duration::from_millis(5));
            }
            (worker.join().unwrap(), questions)
        })
    }

    #[test]
    fn encrypted_members_retry_only_the_current_member_and_reuse_the_answer() {
        let dir = tempfile::tempdir().unwrap();
        let out = dir.path().join("out");
        std::fs::create_dir(&out).unwrap();
        std::fs::write(out.join("a.txt"), b"keep").unwrap();
        let files = [dir.path().join("a.txt"), dir.path().join("b.txt")];
        for file in &files {
            std::fs::write(file, b"data").unwrap();
        }
        let zip = dir.path().join("locked.zip");
        let how = crate::fs::archive::Packing { password: Some("example".into()), ..Default::default() };
        crate::fs::archive::create_with(&zip, &files, &how, &folderfox_archive::NoObserver).unwrap();
        let src = [zip.join("a.txt"), zip.join("b.txt")];
        let job = new_job(FileOp::Copy, &src, out.clone());
        *job.policy.lock().unwrap() = Some(Conflict::Skip);
        let (result, questions) = copy_with_answers(&job, &src, &["wrong", "example"]);
        result.unwrap();
        assert_eq!(questions, [("locked.zip".into(), false), ("locked.zip".into(), true)]);
        assert_eq!(totals(&job), (8, 8, 2, 2));
        assert_eq!(std::fs::read(out.join("a.txt")).unwrap(), b"keep");
        assert_eq!(std::fs::read(out.join("a.txt (1)")).unwrap(), b"data");
        assert_eq!(std::fs::read(out.join("b.txt")).unwrap(), b"data");
        assert_eq!(std::fs::read_dir(out).unwrap().count(), 3);
        assert!(job.password_prompt().is_none());
    }

    #[test]
    fn cancelling_archive_password_preserves_the_original_and_publishes_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let out = dir.path().join("out");
        std::fs::create_dir(&out).unwrap();
        let zip = dir.path().join("cancel.zip");
        folderfox_archive::zip_arc::write_aes256_entry(&zip, "note", b"data", "example").unwrap();
        let original = std::fs::read(&zip).unwrap();
        let src = [zip.join("note")];
        let job = new_job(FileOp::Copy, &src, out.clone());
        let (result, questions) = copy_with_answers(&job, &src, &[]);
        assert_eq!(questions, [("cancel.zip".into(), false)]);
        assert_eq!(result.unwrap_err(), folderfox_archive::CANCELLED);
        assert!(job.password_prompt().is_none());
        assert_eq!(std::fs::read(zip).unwrap(), original);
        assert_eq!(std::fs::read_dir(out).unwrap().count(), 0);
    }

    #[test]
    fn archive_suffixes_match_fresh_search() {
        let mut taken: HashSet<String> = ["v1 (2).0", "v1 (4).0", "v1.0 (3)", "a (2).tar.gz"]
            .into_iter().map(String::from).collect();
        let mut suffixes = HashMap::new();
        for round in 0..64 {
            for (name, dir, stem, ext) in [
                ("v1.0", false, "v1", ".0"),
                ("v1.0", true, "v1.0", ""),
                ("V1.0", false, "V1", ".0"),
                (".env", false, ".env", ""),
                ("a.tar.gz", false, "a.tar", ".gz"),
                ("a.", false, "a", "."),
                ("文", true, "文", ""),
                ("文", false, "文", ""),
            ] {
                let expected = (2usize..)
                    .map(|n| format!("{stem} ({n}){ext}"))
                    .find(|candidate| !taken.contains(candidate))
                    .unwrap();
                let preview = unique_archive_name(name, dir, &taken, &mut suffixes);
                assert_eq!(preview, expected);
                // Uncommitted previews simulate Skip and Replace.
                if round % 3 == 2 {
                    assert!(taken.insert(preview));
                }
            }
        }
    }

    fn scratch(tag: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("folderfox-arcjob-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    fn totals(job: &Job) -> (u64, u64, u64, u64) {
        (
            job.done_bytes.load(Ordering::Relaxed),
            job.total_bytes.load(Ordering::Relaxed),
            job.done_files.load(Ordering::Relaxed),
            job.total_files.load(Ordering::Relaxed),
        )
    }

    #[test]
    fn copy_out_of_archive_reports_progress() {
        let dir = scratch("out");
        let zip = dir.join("a.zip");
        folderfox_archive::zip_arc::write_memory_entries(&zip, &[("d/one.txt", b"hello"), ("d/two.txt", b"123"), ("x.txt", b"zz")])
            .unwrap();
        let out = dir.join("out");
        std::fs::create_dir_all(&out).unwrap();
        let src = vec![zip.join("d")];
        let job = new_job(FileOp::Copy, &src, out.clone());
        run_archive_job(&job, &src, &out).unwrap();
        assert_eq!(totals(&job), (8, 8, 2, 2));
        assert_eq!(std::fs::read_to_string(out.join("d/two.txt")).unwrap(), "123");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn copy_into_archive_reports_progress_and_cancels() {
        let dir = scratch("in");
        std::fs::create_dir_all(dir.join("src/sub")).unwrap();
        std::fs::write(dir.join("src/a.txt"), "AAAA").unwrap();
        std::fs::write(dir.join("src/sub/b.txt"), "BB").unwrap();
        let src = vec![dir.join("src/a.txt"), dir.join("src/sub")];
        for name in ["t.zip", "t.tar.gz"] {
            let arc = dir.join(name);
            if name == "t.zip" {
                folderfox_archive::zip_arc::write_memory_entries(&arc, &[("keep.txt", b"k")]).unwrap();
            } else {
                folderfox_archive::tar_arc::write_tar_gz_file(&arc, "keep.txt", &dir.join("src/a.txt")).unwrap();
            }
            let dest = arc.join("in");
            // Cancelled before it starts: the archive is left as it was.
            let job = new_job(FileOp::Copy, &src, dest.clone());
            job.request_cancel();
            let err = run_archive_job(&job, &src, &dest).unwrap_err();
            assert!(folderfox_archive::is_cancelled(&err), "{name}: {err}");
            assert!(crate::fs::archive::list(&arc, "").unwrap().iter().all(|e| e.name == "keep.txt"), "{name}");

            let job = new_job(FileOp::Copy, &src, dest.clone());
            run_archive_job(&job, &src, &dest).unwrap();
            assert_eq!(totals(&job), (6, 6, 2, 2), "{name}");
            let names: Vec<String> =
                crate::fs::archive::list(&arc, "in").unwrap().into_iter().map(|e| e.name).collect();
            assert!(names.contains(&"a.txt".to_string()) && names.contains(&"sub".to_string()), "{name}: {names:?}");
            assert!(crate::fs::archive::list(&arc, "in/sub").unwrap().iter().any(|e| e.name == "b.txt"), "{name}");
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn copy_into_7z_adds_and_counts_new_files() {
        let dir = scratch("in7z");
        std::fs::create_dir_all(dir.join("src/sub")).unwrap();
        std::fs::write(dir.join("src/a.txt"), "AAAA").unwrap();
        std::fs::write(dir.join("src/sub/b.txt"), "BB").unwrap();
        std::fs::write(dir.join("keep.txt"), "k").unwrap();
        let arc = dir.join("t.7z");
        crate::fs::archive::create(&arc, &[dir.join("keep.txt")], crate::fs::archive::Level::Fast).unwrap();
        let src = vec![dir.join("src/a.txt"), dir.join("src/sub")];
        let dest = arc.join("in");
        let job = new_job(FileOp::Copy, &src, dest.clone());
        run_archive_job(&job, &src, &dest).unwrap();
        assert_eq!(totals(&job), (6, 6, 2, 2));
        let names: Vec<String> =
            crate::fs::archive::list(&arc, "in").unwrap().into_iter().map(|e| e.name).collect();
        assert!(names.contains(&"a.txt".to_string()) && names.contains(&"sub".to_string()), "{names:?}");
        assert!(crate::fs::archive::list(&arc, "in/sub").unwrap().iter().any(|e| e.name == "b.txt"));
        assert!(crate::fs::archive::list(&arc, "").unwrap().iter().any(|e| e.name == "keep.txt"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn archive_to_archive_counts_both_phases() {
        let dir = scratch("both");
        let from = dir.join("from.zip");
        folderfox_archive::zip_arc::write_memory_entries(&from, &[("f/x.txt", b"12345")]).unwrap();
        let to = dir.join("to.zip");
        folderfox_archive::zip_arc::write_memory_entries(&to, &[("keep.txt", b"k")]).unwrap();
        let src = vec![from.join("f")];
        let dest = to.join("");
        let job = new_job(FileOp::Copy, &src, dest.clone());
        run_archive_job(&job, &src, &to).unwrap();
        // Unpacked (5) and written (5).
        assert_eq!(totals(&job), (10, 10, 2, 2));
        assert!(crate::fs::archive::list(&to, "").unwrap().iter().any(|e| e.name == "f"));
        let _ = (dest, std::fs::remove_dir_all(&dir));
    }

    fn archive_with_readme(dir: &Path, name: &str) -> PathBuf {
        let zip = dir.join(name);
        folderfox_archive::zip_arc::write_memory_entries(&zip, &[("readme.txt", b"old")]).unwrap();
        zip
    }

    fn readme_source(dir: &Path) -> PathBuf {
        let src = dir.join("src");
        std::fs::create_dir_all(&src).unwrap();
        let file = src.join("readme.txt");
        std::fs::write(&file, b"new").unwrap();
        file
    }

    fn archive_contents(zip: &Path, name: &str) -> Vec<u8> {
        let out = zip.with_file_name(format!("out-{}", name.replace(['(', ')', ' '], "_")));
        let _ = std::fs::remove_dir_all(&out);
        std::fs::create_dir_all(&out).unwrap();
        let got = crate::fs::archive::extract(zip, name, &out).unwrap();
        let data = std::fs::read(&got).unwrap();
        let _ = std::fs::remove_dir_all(&out);
        data
    }

    #[test]
    fn archive_paste_conflict_skip_keeps_archive_untouched() {
        let dir = scratch("paste-skip");
        let src = readme_source(&dir);
        let zip = archive_with_readme(&dir, "skip.zip");
        let before = std::fs::read(&zip).unwrap();
        let job = new_job(FileOp::Copy, std::slice::from_ref(&src), zip.clone());
        *job.policy.lock().unwrap_or_else(|e| e.into_inner()) = Some(Conflict::Skip);
        run_archive_job(&job, std::slice::from_ref(&src), &zip).unwrap();
        assert_eq!(std::fs::read(&zip).unwrap(), before, "skipped paste must not rewrite the archive");
        assert_eq!(job.skipped_count.load(Ordering::Relaxed), 1);
        let skipped = job.skipped_names.lock().unwrap_or_else(|e| e.into_inner()).clone();
        assert_eq!(skipped, vec!["readme.txt".to_string()]);
        assert_eq!(archive_contents(&zip, "readme.txt"), b"old");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn archive_paste_conflict_replace_updates_single_entry() {
        let dir = scratch("paste-replace");
        let src = readme_source(&dir);
        let zip = archive_with_readme(&dir, "replace.zip");
        let job = new_job(FileOp::Copy, std::slice::from_ref(&src), zip.clone());
        *job.policy.lock().unwrap_or_else(|e| e.into_inner()) = Some(Conflict::Replace);
        run_archive_job(&job, std::slice::from_ref(&src), &zip).unwrap();
        assert_eq!(job.skipped_count.load(Ordering::Relaxed), 0);
        let names: Vec<String> =
            folderfox_archive::zip_arc::list(&zip).unwrap().into_iter().map(|i| i.path).collect();
        assert_eq!(names.iter().filter(|n| *n == "readme.txt").count(), 1, "no duplicate zip entries: {names:?}");
        assert_eq!(archive_contents(&zip, "readme.txt"), b"new");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn archive_paste_replace_all_preserves_directories() {
        for (src_dir, dst_dir) in [(true, true), (false, true), (true, false)] {
            let dir = scratch(&format!("paste-dir-{src_dir}-{dst_dir}"));
            let zip = dir.join("test.zip");
            let entries: &[(&str, &[u8])] = if dst_dir {
                &[("docs/a.txt", b"old"), ("docs/only-in-archive.txt", b"keep")]
            } else {
                &[("docs", b"old")]
            };
            folderfox_archive::zip_arc::write_memory_entries(&zip, entries).unwrap();
            let src = dir.join("docs");
            if src_dir {
                std::fs::create_dir(&src).unwrap();
                std::fs::write(src.join("a.txt"), b"new").unwrap();
            } else {
                std::fs::write(&src, b"new").unwrap();
            }
            let job = new_job(FileOp::Copy, std::slice::from_ref(&src), zip.clone());
            *job.policy.lock().unwrap_or_else(|e| e.into_inner()) = Some(Conflict::Replace);
            run_archive_job(&job, &[src], &zip).unwrap();
            for &(name, data) in entries {
                assert_eq!(archive_contents(&zip, name), data, "{name}");
            }
            let added = if src_dir { "docs (2)/a.txt" } else { "docs (2)" };
            assert_eq!(archive_contents(&zip, added), b"new");
            let _ = std::fs::remove_dir_all(&dir);
        }
    }

    #[test]
    fn archive_paste_conflict_rename_keeps_both() {
        let dir = scratch("paste-rename");
        let src = readme_source(&dir);
        let zip = archive_with_readme(&dir, "rename.zip");
        let job = new_job(FileOp::Copy, std::slice::from_ref(&src), zip.clone());
        *job.policy.lock().unwrap_or_else(|e| e.into_inner()) = Some(Conflict::Rename);
        run_archive_job(&job, std::slice::from_ref(&src), &zip).unwrap();
        assert_eq!(job.skipped_count.load(Ordering::Relaxed), 0);
        let names: Vec<String> =
            folderfox_archive::zip_arc::list(&zip).unwrap().into_iter().map(|i| i.path).collect();
        assert!(names.contains(&"readme.txt".to_string()), "{names:?}");
        assert!(names.contains(&"readme (2).txt".to_string()), "{names:?}");
        assert_eq!(archive_contents(&zip, "readme.txt"), b"old");
        assert_eq!(archive_contents(&zip, "readme (2).txt"), b"new");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn archive_paste_replace_preserves_case_distinct_siblings() {
        let dir = scratch("paste-case");
        let zip = dir.join("case.zip");
        folderfox_archive::zip_arc::write_memory_entries(
            &zip,
            &[("Readme.txt", b"old-mixed"), ("README.txt", b"keep-upper")],
        )
        .unwrap();
        let src_dir = dir.join("src");
        std::fs::create_dir_all(&src_dir).unwrap();
        let incoming = src_dir.join("Readme.txt");
        std::fs::write(&incoming, b"new-mixed").unwrap();
        let job = new_job(FileOp::Copy, std::slice::from_ref(&incoming), zip.clone());
        *job.policy.lock().unwrap_or_else(|e| e.into_inner()) = Some(Conflict::Replace);
        run_archive_job(&job, std::slice::from_ref(&incoming), &zip).unwrap();
        let names: Vec<String> =
            folderfox_archive::zip_arc::list(&zip).unwrap().into_iter().map(|i| i.path).collect();
        assert!(names.contains(&"Readme.txt".to_string()), "{names:?}");
        assert!(names.contains(&"README.txt".to_string()), "{names:?}");
        assert_eq!(archive_contents(&zip, "Readme.txt"), b"new-mixed");
        assert_eq!(archive_contents(&zip, "README.txt"), b"keep-upper");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(unix)]
    #[test]
    fn archive_paste_replace_skipped_symlink_keeps_existing_entry() {
        let dir = scratch("paste-symlink");
        let zip = archive_with_readme(&dir, "symlink.zip");
        let src_dir = dir.join("src");
        std::fs::create_dir_all(&src_dir).unwrap();
        let target = dir.join("secret.txt");
        std::fs::write(&target, b"secret").unwrap();
        let link = src_dir.join("readme.txt");
        std::os::unix::fs::symlink(&target, &link).unwrap();
        let normal = src_dir.join("extra.txt");
        std::fs::write(&normal, b"extra").unwrap();
        let sources = vec![link, normal];
        let job = new_job(FileOp::Copy, &sources, zip.clone());
        *job.policy.lock().unwrap_or_else(|e| e.into_inner()) = Some(Conflict::Replace);
        run_archive_job(&job, &sources, &zip).unwrap();
        assert_eq!(archive_contents(&zip, "readme.txt"), b"old", "skipped symlink must never delete existing member");
        assert_eq!(archive_contents(&zip, "extra.txt"), b"extra");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn job_source_and_destination_labels_format_compactly() {
        let dir = scratch("labels");
        let src_a = dir.join("Downloads");
        let src_b = dir.join("Other");
        std::fs::create_dir_all(&src_a).unwrap();
        std::fs::create_dir_all(&src_b).unwrap();
        let dest = dir.join("Backups");
        std::fs::create_dir_all(&dest).unwrap();
        let one = src_a.join("file.txt");
        let two = src_a.join("second.txt");
        let three = src_b.join("third.txt");

        let single = new_job(FileOp::Copy, std::slice::from_ref(&one), dest.clone());
        assert_eq!(single.source_label, "file.txt");
        assert_eq!(single.dest_label, "Backups");

        let same_parent = new_job(FileOp::Copy, &[one.clone(), two.clone()], dest.clone());
        assert_eq!(same_parent.source_label, "Downloads (2)");
        assert_eq!(same_parent.dest_label, "Backups");

        let mixed = new_job(FileOp::Copy, &[one.clone(), three.clone()], dest.clone());
        assert_eq!(mixed.source_label, crate::i18n::trf("{} эл.", &[&2]));
        assert_eq!(mixed.dest_label, "Backups");

        let delete = new_job(FileOp::DeletePermanently, &[one, two], dest);
        assert_eq!(delete.source_label, "Downloads (2)");
        assert_eq!(delete.dest_label, "");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn totals_double_for_archive_sources() {
        let dir = scratch("tot");
        std::fs::write(dir.join("a.txt"), "abc").unwrap();
        let zip = dir.join("a.zip");
        folderfox_archive::zip_arc::write_memory_entries(&zip, &[("q.txt", b"12")]).unwrap();
        let sources = vec![dir.join("a.txt"), zip.join("q.txt")];
        let split: Vec<_> = sources.iter().map(|s| crate::fs::archive::split(s).filter(|(_, i)| !i.is_empty())).collect();
        assert!(split[0].is_none() && split[1].is_some());
        assert_eq!(archive_into_totals(&sources, &split), (3 + 2 * 2, 1 + 2));
        let _ = std::fs::remove_dir_all(&dir);
    }

    fn move_dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("folderfox-arc-mv-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("out")).unwrap();
        dir
    }

    fn inner_names(arc: &Path) -> Vec<String> {
        folderfox_archive::zip_arc::list(arc).unwrap().into_iter().filter(|i| !i.is_dir).map(|i| i.path).collect()
    }

    #[test]
    fn taking_files_out_never_changes_the_archive() {
        let dir = move_dir("tar");
        let tgz = dir.join("m.tar.gz");
        folderfox_archive::tar_arc::write_tar_gz_memory(&tgz, &[("a.txt", b"aaa"), ("d/b.txt", b"bbb"), ("k.txt", b"k")]).unwrap();
        let before = std::fs::read(&tgz).unwrap();
        let out = dir.join("out");
        for op in [FileOp::Copy, FileOp::Move] {
            let moved = [tgz.join("a.txt"), tgz.join("d")];
            let job = new_job(op, &moved, out.join(format!("{op:?}")));
            archive_out(&job, &moved, &out.join(format!("{op:?}"))).unwrap();
            assert_eq!(std::fs::read_to_string(out.join(format!("{op:?}/d/b.txt"))).unwrap(), "bbb");
            assert_eq!(job.total_bytes.load(Ordering::Relaxed), 6);
            assert_eq!(job.total_files.load(Ordering::Relaxed), 2);
        }
        assert_eq!(std::fs::read(&tgz).unwrap(), before, "the archive is untouched");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn cancelled_copy_out_keeps_the_archive_and_delete_inside_works() {
        let dir = move_dir("cancel");
        let zip_path = dir.join("c.zip");
        folderfox_archive::zip_arc::write_memory_entries(&zip_path, &[("a.txt", b"a"), ("b.txt", b"b")]).unwrap();
        let out = dir.join("out");
        let sources = [zip_path.join("a.txt")];
        let job = new_job(FileOp::Move, &sources, out.clone());
        job.cancel.store(true, Ordering::Relaxed);
        assert!(archive_out(&job, &sources, &out).is_err());
        assert_eq!(inner_names(&zip_path), ["a.txt", "b.txt"]);
        let job = new_job(FileOp::DeletePermanently, &sources, zip_path.clone());
        archive_delete(&job, &sources).unwrap();
        assert_eq!(inner_names(&zip_path), ["b.txt"]);
        let _ = std::fs::remove_dir_all(&dir);
    }
}

#[cfg(all(test, target_os = "linux"))]
mod task_job_tests {
    use super::super::*;
    use core::prelude::v1::test;

    fn scratch(tag: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("folderfox-taskjob-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    fn tree(root: &Path) {
        std::fs::create_dir_all(root.join("a")).unwrap();
        std::fs::write(root.join("a/1"), "1").unwrap();
        std::fs::write(root.join("a/2"), "22").unwrap();
        std::fs::write(root.join("b.txt"), "b").unwrap();
    }

    #[test]
    fn delete_retry_skip_all_and_cancel_are_scoped_to_job() {
        for (choice, all) in [(Conflict::Replace, false), (Conflict::Skip, false), (Conflict::Skip, true)] {
            let job = Arc::new(new_job(FileOp::Recycle, &[], PathBuf::new()));
            let worker = job.clone();
            let thread = std::thread::spawn(move || worker.retry_delete(Path::new("one"), "denied"));
            let start = Instant::now();
            while job.asking.lock().unwrap().is_none() {
                assert!(start.elapsed() < Duration::from_secs(5));
                std::thread::yield_now();
            }
            assert!(job.delete_question.load(Ordering::Acquire));
            job.answer(choice, all);
            assert_eq!(thread.join().unwrap(), choice == Conflict::Replace);
            assert!(!job.delete_question.load(Ordering::Acquire));
            assert_eq!(job.skipped_count.load(Ordering::Relaxed), usize::from(choice == Conflict::Skip));
            assert_eq!(*job.policy.lock().unwrap(), all.then_some(Conflict::Skip));
            if all {
                assert!(!job.retry_delete(Path::new("two"), "busy"));
                assert!(job.skipped_names.lock().unwrap()[1].contains("busy"));
            }
        }
        let job = new_job(FileOp::Recycle, &[], PathBuf::new());
        job.request_cancel();
        assert!(!job.retry_delete(Path::new("one"), "busy"));
        assert!(job.asking.lock().unwrap().is_none());
    }

    #[test]
    fn permanent_delete_job_reports_files() {
        let dir = scratch("del");
        tree(&dir.join("t"));
        let src = vec![dir.join("t")];
        let job = new_job(FileOp::DeletePermanently, &src, dir.clone());
        super::super::imp::delete_job(&job, FileOp::DeletePermanently, &src).unwrap();
        // t, t/a, t/a/1, t/a/2, t/b.txt
        assert_eq!(job.total_files.load(Ordering::Relaxed), 5);
        assert_eq!(job.done_files.load(Ordering::Relaxed), 5);
        assert!(!dir.join("t").exists());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn cancelled_delete_job_keeps_files() {
        let dir = scratch("cancel");
        tree(&dir.join("t"));
        let src = vec![dir.join("t")];
        let job = new_job(FileOp::DeletePermanently, &src, dir.clone());
        job.request_cancel();
        assert!(super::super::imp::delete_job(&job, FileOp::DeletePermanently, &src).is_err());
        assert!(dir.join("t/a/2").exists());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn task_job_runs_and_reports_errors() {
        let ok = futures::executor::block_on(run_task_job(JobKind::Delete, FileOp::Recycle, PathBuf::new(), |job| {
            job.total_files.store(1, Ordering::Relaxed);
            Ok(())
        }));
        assert_eq!(ok, Ok(Ok(())));
        let bad = futures::executor::block_on(run_task_job(JobKind::Delete, FileOp::Recycle, PathBuf::new(), |_| {
            Err("boom".into())
        }));
        assert_eq!(bad, Ok(Err("boom".to_string())));
    }

    #[test]
    fn cross_device_move_copies_with_progress_and_removes_source() {
        let dir = scratch("mv");
        tree(&dir.join("src"));
        let old = std::time::UNIX_EPOCH + std::time::Duration::from_secs(1_000_000);
        std::fs::File::options().write(true).open(dir.join("src/a/2")).unwrap().set_modified(old).unwrap();
        let job = new_job(FileOp::Move, &[], dir.clone());
        crate::linux_ext::move_across_devices(&dir.join("src"), &dir.join("dst"), &job).unwrap();
        assert_eq!(std::fs::metadata(dir.join("dst/a/2")).unwrap().modified().unwrap(), old);
        assert_eq!(job.total_bytes.load(Ordering::Relaxed), 4);
        assert_eq!(job.done_bytes.load(Ordering::Relaxed), 4);
        assert_eq!(job.done_files.load(Ordering::Relaxed), 3);
        assert_eq!(std::fs::read_to_string(dir.join("dst/a/2")).unwrap(), "22");
        assert!(!dir.join("src").exists());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(unix)]
    #[test]
    fn pipes_are_left_out_of_a_copy_and_told() {
        let dir = scratch("fifo");
        tree(&dir.join("src"));
        let pipe = dir.join("src/pipe");
        assert!(std::process::Command::new("mkfifo").arg(&pipe).status().unwrap().success());
        let sources = [dir.join("src")];
        let job = new_job(FileOp::Copy, &sources, dir.join("out"));
        let told = run_job(&job, &sources, &dir.join("out")).unwrap_err();
        assert!(told.contains("pipe"), "{told}");
        assert_eq!(std::fs::read_to_string(dir.join("out/src/a/2")).unwrap(), "22");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn cancelled_cross_device_move_keeps_source() {
        let dir = scratch("mvc");
        tree(&dir.join("src"));
        let job = new_job(FileOp::Move, &[], dir.clone());
        job.request_cancel();
        assert!(crate::linux_ext::move_across_devices(&dir.join("src"), &dir.join("dst"), &job).is_err());
        assert!(dir.join("src/a/2").exists());
        assert!(!dir.join("dst").exists());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(unix)]
    #[test]
    fn cross_device_move_does_not_follow_symlink_at_target() {
        let dir = scratch("mvlink");
        tree(&dir.join("src"));
        std::fs::create_dir_all(&dir).unwrap();
        let victim = dir.join("victim");
        std::fs::write(&victim, "keep").unwrap();
        let dst = dir.join("dst");
        std::os::unix::fs::symlink(&victim, &dst).unwrap();
        let job = new_job(FileOp::Move, &[], dir.clone());
        crate::linux_ext::move_across_devices(&dir.join("src"), &dst, &job).unwrap();
        assert_eq!(std::fs::read_to_string(&victim).unwrap(), "keep", "victim was overwritten");
        assert!(std::fs::symlink_metadata(&dst).unwrap().file_type().is_symlink());
        assert_eq!(std::fs::read_to_string(dir.join("dst (2)/a/2")).unwrap(), "22");
        assert!(!dir.join("src").exists());
        let _ = std::fs::remove_dir_all(&dir);
    }
}

#[cfg(test)]
mod parallel_copy_tests {
    use super::super::*;
    use core::prelude::v1::test;

    fn scratch(tag: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!(
            "folderfox-parcopy-{tag}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos()
        ));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    fn write_small_batch(dir: &Path, prefix: &str, count: usize) -> Vec<(PathBuf, Vec<u8>)> {
        let mut out = Vec::new();
        for i in 0..count {
            let path = dir.join(format!("{prefix}{i:02}.txt"));
            let data = format!("{prefix}-{i:02}-{}", "x".repeat((i * 13) % 97)).into_bytes();
            std::fs::write(&path, &data).unwrap();
            out.push((path, data));
        }
        out
    }

    #[test]
    fn parse_rotational_sysfs_handles_expected_values() {
        assert!(parse_rotational_sysfs("1\n"));
        assert!(parse_rotational_sysfs(" 1 "));
        assert!(!parse_rotational_sysfs("0\n"));
        assert!(!parse_rotational_sysfs(""));
        assert!(!parse_rotational_sysfs("abc"));
    }

    #[test]
    fn parallel_copy_workers_stays_sequential_for_small_batches() {
        let small: Vec<(PathBuf, PathBuf, u64)> = (0..PARALLEL_COPY_MIN_FILES - 1)
            .map(|i| {
                (
                    PathBuf::from(format!("/tmp/ff-par-src-{i}")),
                    PathBuf::from(format!("/tmp/ff-par-dst-{i}")),
                    16,
                )
            })
            .collect();
        assert_eq!(parallel_copy_workers(&small), 1);
        assert_eq!(parallel_copy_workers(&[]), 1);
    }

    #[test]
    fn small_batch_copies_are_parallel_and_undoable() {
        let d = scratch("batch24");
        let src = d.join("src");
        let dest = d.join("dst");
        std::fs::create_dir_all(&src).unwrap();
        let batch = write_small_batch(&src, "f", 24);
        let sources: Vec<PathBuf> = batch.iter().map(|(p, _)| p.clone()).collect();
        let expected_bytes: u64 = batch.iter().map(|(_, data)| data.len() as u64).sum();
        let job = new_job(FileOp::Copy, &sources, dest.clone());
        let mut done = Done::default();
        let entry = run_job_undo_into(&job, &sources, &dest, &mut done).unwrap();
        assert_eq!(job.done_files.load(Ordering::Relaxed), 24);
        assert_eq!(job.total_files.load(Ordering::Relaxed), 24);
        assert_eq!(job.done_bytes.load(Ordering::Relaxed), expected_bytes);
        for (src_path, data) in &batch {
            let dst = dest.join(src_path.file_name().unwrap());
            assert_eq!(&std::fs::read(&dst).unwrap(), data);
        }
        match entry {
            Some(crate::history::UndoEntry::CopyManifest { files, .. }) => assert_eq!(files.len(), 24),
            _ => panic!("expected a CopyManifest with every copied file"),
        }
        let leftovers: Vec<String> = std::fs::read_dir(&dest)
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .filter(|n| n.ends_with(".part"))
            .collect();
        assert!(leftovers.is_empty(), "{leftovers:?}");
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn mixed_batch_handles_conflicts_and_duplicate_targets_sequentially() {
        let d = scratch("mixed");
        let src_a = d.join("a");
        let src_b = d.join("b");
        let dest = d.join("dst");
        std::fs::create_dir_all(&src_a).unwrap();
        std::fs::create_dir_all(&src_b).unwrap();
        std::fs::create_dir_all(&dest).unwrap();
        let mut sources = Vec::new();
        let mut expected_contents = Vec::new();
        for i in 0..12 {
            let p = src_a.join(format!("new{i:02}.txt"));
            let data = format!("new-{i:02}");
            std::fs::write(&p, &data).unwrap();
            sources.push(p);
            expected_contents.push(data);
        }
        std::fs::write(dest.join("conflict.txt"), "old").unwrap();
        let conflict_src = src_a.join("conflict.txt");
        std::fs::write(&conflict_src, "new-conflict").unwrap();
        sources.push(conflict_src);
        expected_contents.push("new-conflict".into());
        let dup_a = src_a.join("dup.txt");
        let dup_b = src_b.join("dup.txt");
        std::fs::write(&dup_a, "from-a").unwrap();
        std::fs::write(&dup_b, "from-b").unwrap();
        sources.push(dup_a);
        sources.push(dup_b);
        expected_contents.push("from-a".into());
        expected_contents.push("from-b".into());
        let job = new_job(FileOp::Copy, &sources, dest.clone());
        *job.policy.lock().unwrap_or_else(|e| e.into_inner()) = Some(Conflict::Rename);
        let mut done = Done::default();
        run_job_undo_into(&job, &sources, &dest, &mut done).unwrap();
        assert_eq!(job.done_files.load(Ordering::Relaxed), 15);
        assert_eq!(job.total_files.load(Ordering::Relaxed), 15);
        assert_eq!(std::fs::read_to_string(dest.join("conflict.txt")).unwrap(), "old");
        assert_eq!(std::fs::read_to_string(dest.join("dup.txt")).unwrap(), "from-a");
        let mut actual: Vec<String> = std::fs::read_dir(&dest)
            .unwrap()
            .filter(|e| e.as_ref().unwrap().file_type().unwrap().is_file())
            .map(|e| std::fs::read_to_string(e.unwrap().path()).unwrap())
            .collect();
        expected_contents.push("old".into());
        actual.sort();
        expected_contents.sort();
        assert_eq!(actual, expected_contents);
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn cancel_mid_batch_stops_cleanly_and_records_published_copies() {
        let _hook_lock = TEST_PARALLEL_HOOK_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let d = scratch("cancel");
        let src = d.join("src");
        let dest = d.join("dst");
        std::fs::create_dir_all(&src).unwrap();
        let batch = write_small_batch(&src, "c", 64);
        let sources: Vec<PathBuf> = batch.iter().map(|(p, _)| p.clone()).collect();
        let job = new_job(FileOp::Copy, &sources, dest.clone());
        TEST_FORCE_PARALLEL_JOB_ID.store(job.id, Ordering::Relaxed);
        TEST_CANCEL_JOB_ID.store(job.id, Ordering::Relaxed);
        TEST_CANCEL_REMAINING.store(2, Ordering::Relaxed);
        let mut done = Done::default();
        let result = run_job_undo_into(&job, &sources, &dest, &mut done);
        TEST_FORCE_PARALLEL_JOB_ID.store(0, Ordering::Relaxed);
        TEST_CANCEL_JOB_ID.store(0, Ordering::Relaxed);
        TEST_CANCEL_REMAINING.store(0, Ordering::Relaxed);
        let err = match result {
            Err(e) => e,
            Ok(_) => panic!("expected cancellation"),
        };
        assert_eq!(err, tr("отменено"));
        let copied: Vec<_> = done.copied_files.iter().flatten().cloned().collect();
        assert!(copied.len() >= 2, "expected published copies, got {}", copied.len());
        assert!(copied.len() < 64, "cancel must stop before the whole batch, got {}", copied.len());
        for cf in &copied {
            let name = cf.path.file_name().unwrap().to_string_lossy().into_owned();
            let idx: usize = name.strip_prefix('c').unwrap().strip_suffix(".txt").unwrap().parse().unwrap();
            let (_, data) = &batch[idx];
            assert_eq!(&std::fs::read(&cf.path).unwrap(), data, "{}", cf.path.display());
        }
        let entries: Vec<String> = std::fs::read_dir(&dest)
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        assert_eq!(entries.len(), copied.len(), "only published files should remain: {entries:?}");
        assert!(entries.iter().all(|n| !n.ends_with(".part")));
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn parallel_copy_snapshots_undo_metadata_immediately_after_each_file() {
        let _hook_lock = TEST_PARALLEL_HOOK_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let d = scratch("undo-snapshot");
        let src = d.join("src");
        let dest = d.join("dst");
        std::fs::create_dir_all(&src).unwrap();
        let batch = write_small_batch(&src, "u", 24);
        let sources: Vec<PathBuf> = batch.iter().map(|(p, _)| p.clone()).collect();
        let job = new_job(FileOp::Copy, &sources, dest.clone());
        TEST_FORCE_PARALLEL_JOB_ID.store(job.id, Ordering::Relaxed);
        let mutated_path: Arc<Mutex<Option<PathBuf>>> = Arc::new(Mutex::new(None));
        let mutated_clone = mutated_path.clone();
        *TEST_AFTER_COPY.lock().unwrap_or_else(|e| e.into_inner()) = Some((
            job.id,
            Box::new(move |copied_to: &Path| {
                let mut slot = mutated_clone.lock().unwrap_or_else(|e| e.into_inner());
                if slot.is_none() {
                    // Simulate the user editing a copied file before the rest of
                    // the parallel batch finishes.
                    std::fs::write(copied_to, b"user-edited-after-copy-extra-payload").unwrap();
                    *slot = Some(copied_to.to_path_buf());
                }
            }),
        ));
        let mut done = Done::default();
        let entry = run_job_undo_into(&job, &sources, &dest, &mut done).unwrap();
        TEST_FORCE_PARALLEL_JOB_ID.store(0, Ordering::Relaxed);
        *TEST_AFTER_COPY.lock().unwrap_or_else(|e| e.into_inner()) = None;
        let mutated = mutated_path
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
            .expect("hook must have mutated one file mid-batch");
        let files = match entry {
            Some(crate::history::UndoEntry::CopyManifest { files, .. }) => files,
            _ => panic!("expected CopyManifest"),
        };
        assert_eq!(files.len(), 24);
        let edited_cf = files.iter().find(|f| f.path == mutated).expect("mutated file in manifest");
        assert!(
            !edited_cf.unchanged_on_disk(),
            "Undo must detect a file modified mid-batch instead of trashing it"
        );
        let untouched_ok = files.iter().filter(|f| f.path != mutated).all(|f| f.unchanged_on_disk());
        assert!(untouched_ok, "untouched siblings must still be eligible for Undo");
        let _ = std::fs::remove_dir_all(&d);
    }
}

#[cfg(test)]
mod elapsed_tests {
    use super::super::*;

    #[test]
    fn formats_elapsed_as_ms_seconds_and_minutes() {
        assert_eq!(format_elapsed(Duration::from_millis(0)), "0 мс");
        assert_eq!(format_elapsed(Duration::from_millis(999)), "999 мс");
        assert_eq!(format_elapsed(Duration::from_millis(1000)), "1.0 с");
        assert_eq!(format_elapsed(Duration::from_millis(1540)), "1.5 с");
        assert_eq!(format_elapsed(Duration::from_secs(59)), "59.0 с");
        assert_eq!(format_elapsed(Duration::from_secs(60)), "1 м 0 с");
        assert_eq!(format_elapsed(Duration::from_secs(125)), "2 м 5 с");
    }
}

/// A same-disk move renames without counting bytes: after a cancel the
/// counters cannot tell "nothing changed", which is why the ops center says
/// only "cancelled" when no bytes were counted.
#[cfg(test)]
mod review_803187e {
    use super::super::*;
    use std::time::{Duration, Instant};

    #[test]
    fn cancelled_batch_can_have_a_completed_move_and_zero_bytes() {
        let d = std::env::temp_dir().join(format!("ff-batch-{}-{}", std::process::id(), std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos()));
        let dest = d.join("out");
        std::fs::create_dir_all(&dest).unwrap();
        let files = [d.join("a.txt"), d.join("b.txt")];
        std::fs::write(&files[0], b"moved").unwrap();
        std::fs::write(&files[1], b"source").unwrap();
        std::fs::write(dest.join("b.txt"), b"existing").unwrap();
        let job = new_job(FileOp::Move, &files, dest.clone());
        let mut done = Done::default();
        std::thread::scope(|scope| {
            let worker = scope.spawn(|| run_job_undo_into(&job, &files, &dest, &mut done));
            let started = Instant::now();
            let mut asked = false;
            while started.elapsed() < Duration::from_secs(8) {
                if job.asking.lock().unwrap().is_some() {
                    asked = true;
                    break;
                }
                std::thread::sleep(Duration::from_millis(5));
            }
            job.request_cancel();
            let err = worker.join().unwrap().err().unwrap();
            assert!(asked);
            assert_eq!(err, tr("отменено"));
        });
        assert!(!files[0].exists());
        assert_eq!(std::fs::read(dest.join("a.txt")).unwrap(), b"moved");
        assert_eq!(std::fs::read(&files[1]).unwrap(), b"source");
        assert_eq!(std::fs::read(dest.join("b.txt")).unwrap(), b"existing");
        let bytes = job.done_bytes.load(Ordering::Relaxed);
        assert_eq!(done.live_moves().count(), 1);
        assert_eq!(bytes, 0);
        std::fs::remove_dir_all(d).unwrap();
    }
}

/// A replace Windows refuses (the target is open without delete sharing)
/// leaves the target as it was, read-only included, and no partial copy.
#[cfg(test)]
mod copy_collision_tests {
    use super::super::*;

    #[test]
    fn existing_partial_copy_is_never_cleaned_up() {
        let stamp = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos();
        let d = std::env::temp_dir().join(format!("ff-part-{}-{stamp}", std::process::id()));
        std::fs::create_dir(&d).unwrap();
        let (from, to, part) = (d.join("from"), d.join("to"), d.join("taken.part"));
        std::fs::write(&from, b"source").unwrap();
        std::fs::write(&to, b"original").unwrap();
        std::fs::write(&part, b"previous").unwrap();
        let job = new_job(FileOp::Copy, std::slice::from_ref(&from), d.clone());
        let mut perms = std::fs::metadata(&part).unwrap().permissions();
        for readonly in [false, true] {
            if readonly {
                perms.set_readonly(true);
                std::fs::set_permissions(&part, perms.clone()).unwrap();
            }
            let err = copy_file_via(&job, &from, &to, &mut [0; 32], part.clone()).unwrap_err();
            assert_eq!(err.kind(), std::io::ErrorKind::AlreadyExists);
            assert_eq!(std::fs::read(&part).unwrap(), b"previous");
            assert_eq!(std::fs::metadata(&part).unwrap().permissions().readonly(), readonly);
            assert_eq!(std::fs::read(&to).unwrap(), b"original");
        }
        #[cfg(windows)]
        set_writable(&part);
        std::fs::remove_dir_all(d).unwrap();
    }

    #[test]
    fn retry_after_already_exists_does_not_count_bytes_twice() {
        let stamp = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos();
        let d = std::env::temp_dir().join(format!("ff-retry-{}-{stamp}", std::process::id()));
        std::fs::create_dir_all(&d).unwrap();
        let from = d.join("from.bin");
        let to = d.join("to.bin");
        std::fs::write(&from, b"12345").unwrap();
        std::fs::write(&to, b"old").unwrap();
        let job = new_job(FileOp::Copy, std::slice::from_ref(&from), d.clone());
        job.total_bytes.store(5, Ordering::Relaxed);
        let mut buf = [0u8; 32];
        // First tries hit an existing target and must roll the attempt's bytes back.
        let err = copy_file_checked(&job, &from, &to, &mut buf, None).err().unwrap();
        assert_eq!(err.kind(), std::io::ErrorKind::AlreadyExists);
        assert_eq!(job.done_bytes.load(Ordering::Relaxed), 0, "failed attempt must not count");
        // The retry copies to a free name and counts exactly the file's bytes once.
        let retry = d.join("to (2).bin");
        copy_file_checked(&job, &from, &retry, &mut buf, None).unwrap();
        assert_eq!(job.done_bytes.load(Ordering::Relaxed), 5);
        assert_eq!(std::fs::read(&retry).unwrap(), b"12345");
        std::fs::remove_dir_all(d).unwrap();
    }
}

#[cfg(all(test, windows))]
mod locked_replace_tests {
    use super::super::*;
    use std::os::windows::fs::OpenOptionsExt as _;

    fn read_only(path: &Path) {
        let mut perms = std::fs::metadata(path).unwrap().permissions();
        perms.set_readonly(true);
        std::fs::set_permissions(path, perms).unwrap();
    }

    #[test]
    fn refused_replace_keeps_target_and_leaves_no_part() {
        let d = std::env::temp_dir().join(format!("ff-locked-{}-{}", std::process::id(), std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos()));
        std::fs::create_dir_all(&d).unwrap();
        let (from, to) = (d.join("new.txt"), d.join("old.txt"));
        std::fs::write(&from, b"new").unwrap();
        std::fs::write(&to, b"old").unwrap();
        read_only(&from);
        read_only(&to);
        // FILE_SHARE_READ | FILE_SHARE_WRITE: no FILE_SHARE_DELETE.
        let held = std::fs::OpenOptions::new().read(true).share_mode(3).open(&to).unwrap();
        let job = new_job(FileOp::Copy, std::slice::from_ref(&from), d.clone());
        let mut buf = vec![0u8; 64 * 1024];
        let result = copy_file(&job, &from, &to, &mut buf);
        drop(held);
        let kept = std::fs::read(&to).unwrap();
        let still_ro = std::fs::metadata(&to).unwrap().permissions().readonly();
        let names: Vec<String> = std::fs::read_dir(&d).unwrap().map(|e| e.unwrap().file_name().to_string_lossy().into_owned()).collect();
        for p in [&from, &to] {
            set_writable(p);
        }
        let _ = std::fs::remove_dir_all(&d);
        assert!(result.is_err());
        assert_eq!(kept, b"old");
        assert!(still_ro, "target must stay read-only");
        assert_eq!(names.len(), 2, "{names:?}");
    }
}

#[cfg(all(test, unix))]
mod symlink_dest_tests {
    use super::super::*;

    #[test]
    fn copy_folder_into_symlinked_destination() {
        let d = std::env::temp_dir().join(format!(
            "folderfox-symlink-dest-{}-{}",
            std::process::id(),
            std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos()
        ));
        let real = d.join("real");
        std::fs::create_dir_all(&real).unwrap();
        let link = d.join("link");
        std::os::unix::fs::symlink(&real, &link).unwrap();
        let src = d.join("src");
        std::fs::create_dir_all(src.join("sub")).unwrap();
        std::fs::write(src.join("a.txt"), "A").unwrap();
        std::fs::write(src.join("sub/b.txt"), "B").unwrap();
        let job = new_job(FileOp::Copy, std::slice::from_ref(&src), link.clone());
        run_job(&job, std::slice::from_ref(&src), &link).unwrap();
        assert_eq!(std::fs::read_to_string(real.join("src/sub/b.txt")).unwrap(), "B");

        // A symlink inside the destination is still refused.
        let outside = d.join("outside");
        std::fs::create_dir_all(&outside).unwrap();
        std::os::unix::fs::symlink(&outside, real.join("inner")).unwrap();
        let mut created = Vec::new();
        let err = ensure_dir_no_symlink(&link, &link.join("inner/nested"), &mut created).unwrap_err();
        assert_eq!(err.kind(), std::io::ErrorKind::AlreadyExists);
        assert!(!outside.join("nested").exists());
        // Direct nested creation through the symlinked destination itself works.
        ensure_dir_no_symlink(&link, &link.join("fresh/deep"), &mut created).unwrap();
        assert!(real.join("fresh/deep").is_dir());
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn finish_guard_records_error_on_panic() {
        let job = Arc::new(new_job(FileOp::Copy, &[], PathBuf::from(".")));
        let j = job.clone();
        let res = std::panic::catch_unwind(std::panic::AssertUnwindSafe(move || {
            let _guard = FinishGuard(j);
            panic!("boom");
        }));
        assert!(res.is_err());
        assert!(job.finished.load(Ordering::Relaxed));
        assert!(
            job.error.lock().unwrap().is_some(),
            "a panicking job must record an error instead of looking like success"
        );
    }

    #[test]
    fn activity_guard_tracks_background_writes() {
        let before = ACTIVE_BACKGROUND.load(Ordering::Acquire);
        {
            let _g = acquire_activity();
            assert!(has_background_activity());
            assert_eq!(ACTIVE_BACKGROUND.load(Ordering::Acquire), before + 1);
        }
        assert_eq!(ACTIVE_BACKGROUND.load(Ordering::Acquire), before);
    }
}

#[cfg(all(test, any(target_os = "linux", target_os = "macos")))]
#[path = "ops_queue_unix_copy_tests.rs"]
mod unix_copy_tests;

#[cfg(all(test, windows))]
mod windows_relative_copy_tests {
    use super::super::*;
    use core::prelude::v1::test;

    #[test]
    fn pin_real_dir_blocks_ntfs_rename_while_held() {
        let base = std::env::temp_dir().join(format!("folderfox-winpin-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let sub = base.join("sub");
        let moved = base.join("moved");
        std::fs::create_dir_all(&sub).unwrap();
        let pin = pin_real_dir_windows(&sub).expect("pin directory");
        assert!(
            std::fs::rename(&sub, &moved).is_err(),
            "FILE_LIST_DIRECTORY without FILE_SHARE_DELETE must block NTFS rename"
        );
        drop(pin);
        std::fs::rename(&sub, &moved).expect("rename succeeds after releasing pin");
        let _ = std::fs::remove_dir_all(&base);
    }
}
