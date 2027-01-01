//! Tests of the Linux and macOS copy engine.

use super::super::*;
use core::prelude::v1::test;

fn scratch(tag: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("folderfox-linuxcopy-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d
}

#[cfg(target_os = "linux")]
#[test]
fn copy_file_chunks_copies_in_multiple_chunks() {
    let dir = scratch("chunks");
    let src = dir.join("src.bin");
    let dst = dir.join("dst.bin");
    let data: Vec<u8> = (0..(64 * 1024)).map(|i| (i % 251) as u8).collect();
    std::fs::write(&src, &data).unwrap();
    let input = std::fs::File::open(&src).unwrap();
    let output = std::fs::OpenOptions::new().write(true).create_new(true).open(&dst).unwrap();
    let mut chunks = 0u64;
    let mut copied = 0u64;
    let res = copy_file_chunks(&input, &output, 4096, &|| true, &mut |n| {
        chunks += 1;
        copied += n;
    });
    assert!(res.is_ok(), "{res:?}");
    assert_eq!(copied, data.len() as u64);
    assert!(chunks > 1, "expected chunked copy, got {chunks} call(s)");
    drop((input, output));
    assert_eq!(std::fs::read(&dst).unwrap(), data);
    let _ = std::fs::remove_dir_all(&dir);
}

#[cfg(target_os = "linux")]
#[test]
fn copy_file_chunks_stops_between_chunks_on_cancel() {
    let dir = scratch("cancel");
    let src = dir.join("src.bin");
    let dst = dir.join("dst.bin");
    let data: Vec<u8> = (0..(32 * 1024)).map(|i| (i % 251) as u8).collect();
    std::fs::write(&src, &data).unwrap();
    let input = std::fs::File::open(&src).unwrap();
    let output = std::fs::OpenOptions::new().write(true).create_new(true).open(&dst).unwrap();
    let checks = std::cell::Cell::new(0);
    let proceed = || {
        let n = checks.get() + 1;
        checks.set(n);
        n <= 2
    };
    let mut copied = 0u64;
    let res = copy_file_chunks(&input, &output, 1024, &proceed, &mut |n| copied += n);
    assert!(res.is_err(), "{res:?}");
    assert_eq!(copied, 2 * 1024);
    assert!(copied < data.len() as u64);
    let _ = std::fs::remove_dir_all(&dir);
}

#[cfg(target_os = "linux")]
#[test]
fn copy_file_via_checked_falls_back_for_fifo_source() {
    use std::os::unix::ffi::OsStrExt as _;
    let dir = scratch("fallback");
    let src = dir.join("fifo");
    let dst = dir.join("out.bin");
    let c = std::ffi::CString::new(src.as_os_str().as_bytes()).unwrap();
    assert_eq!(unsafe { libc::mkfifo(c.as_ptr(), 0o600) }, 0);
    let writer = std::thread::spawn({
        let src = src.clone();
        move || {
            let mut w = std::fs::OpenOptions::new().write(true).open(&src).unwrap();
            std::io::Write::write_all(&mut w, b"fallback bytes").unwrap();
        }
    });
    let job = new_job(FileOp::Copy, std::slice::from_ref(&src), dir.clone());
    let mut buf = [0u8; 64];
    let part = dir.join("out.part");
    let receipt = copy_file_via_checked(&job, &src, &dst, &mut buf, part, None).unwrap();
    writer.join().unwrap();
    assert_eq!(std::fs::read(&dst).unwrap(), b"fallback bytes");
    assert_eq!(receipt.bytes_copied, 14);
    assert_eq!(job.done_bytes.load(Ordering::Relaxed), 14);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn copy_empty_dir_records_exact_result_path() {
    let dir = scratch("empty-dir-result");
    let src_parent = dir.join("src");
    let dst_parent = dir.join("dst");
    let empty = src_parent.join("empty_folder");
    std::fs::create_dir_all(&empty).unwrap();
    std::fs::create_dir_all(&dst_parent).unwrap();

    let job = new_job(FileOp::Copy, std::slice::from_ref(&empty), dst_parent.clone());
    let res = run_job(&job, std::slice::from_ref(&empty), &dst_parent);
    assert!(res.is_ok(), "{res:?}");
    let expected = dst_parent.join("empty_folder");
    assert!(expected.is_dir());
    let recorded = job.result_path.lock().unwrap_or_else(|e| e.into_inner()).clone();
    assert_eq!(recorded, Some(expected));
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn relative_copy_rejects_symlink_roots_and_survives_toctou_swap() {
    use std::os::unix::ffi::OsStrExt as _;
    let dir = scratch("relcopy-toctou");
    let real_src = dir.join("real_src");
    let real_dst = dir.join("real_dst");
    let outside = dir.join("outside");
    std::fs::create_dir_all(real_src.join("sub")).unwrap();
    std::fs::create_dir_all(real_dst.join("sub")).unwrap();
    std::fs::create_dir_all(&outside).unwrap();
    std::fs::write(real_src.join("sub/file.txt"), b"payload").unwrap();

    // 0) `FileStamp::from_stat` matches `FileStamp::of` identically.
    let sample = real_src.join("sub/file.txt");
    let meta = std::fs::symlink_metadata(&sample).unwrap();
    let c = std::ffi::CString::new(sample.as_os_str().as_bytes()).unwrap();
    let mut st: libc::stat = unsafe { std::mem::zeroed() };
    assert_eq!(unsafe { libc::fstatat(libc::AT_FDCWD, c.as_ptr(), &mut st, libc::AT_SYMLINK_NOFOLLOW) }, 0);
    assert_eq!(FileStamp::from_stat(&st), FileStamp::of(&meta));

    // 1) Symlinked `dest_root` or `src_root` (even with trailing slash) is rejected.
    let link_dst = dir.join("link_dst");
    let link_src = dir.join("link_src");
    std::os::unix::fs::symlink(&real_dst, &link_dst).unwrap();
    std::os::unix::fs::symlink(&real_src, &link_src).unwrap();
    let job = new_job(FileOp::Copy, &[], link_dst.clone());
    assert!(run_relative_copy(&job, &real_src, &link_dst, "sub/file.txt").is_err());
    assert!(run_relative_copy(&job, &real_src, Path::new(&format!("{}/", link_dst.display())), "sub/file.txt").is_err());
    assert!(run_relative_copy(&job, &link_src, &real_dst, "sub/file.txt").is_err());

    // 2) Live TOCTOU simulation: swap `real_dst/sub` to a symlink pointing at `outside`
    // right before `.part` creation. Because `dest_dir_fd` is pinned, the write stays
    // inside the original moved directory inode and NEVER escapes into `outside/`.
    let moved_sub = dir.join("moved_sub");
    let swap_target = real_dst.join("sub");
    let job2 = new_job(FileOp::Copy, &[], real_dst.clone());
    run_relative_copy_impl(
        &job2,
        &real_src,
        &real_dst,
        "sub/file.txt",
        || {
            std::fs::rename(&swap_target, &moved_sub).unwrap();
            std::os::unix::fs::symlink(&outside, &swap_target).unwrap();
        },
        || {},
    )
    .unwrap();
    assert!(!outside.join("file.txt").exists(), "must never write through swapped symlink");
    assert!(std::fs::read_dir(&outside).unwrap().next().is_none(), "outside dir must stay empty");
    assert_eq!(std::fs::read(moved_sub.join("file.txt")).unwrap(), b"payload");

    // 3a) Pre-check catches concurrent target modification before staging.
    let r_dst = dir.join("replace_dst");
    std::fs::create_dir_all(r_dst.join("sub")).unwrap();
    let target_file = r_dst.join("sub/file.txt");
    std::fs::write(&target_file, b"version A").unwrap();
    let job3a = new_job(FileOp::Copy, &[], r_dst.clone());
    *job3a.policy.lock().unwrap() = Some(Conflict::Replace);
    let err = run_relative_copy_impl(
        &job3a,
        &real_src,
        &r_dst,
        "sub/file.txt",
        || {
            std::fs::write(&target_file, b"concurrent version B").unwrap();
        },
        || {},
    );
    assert!(err.is_err(), "concurrent target change must fail replace");
    assert_eq!(std::fs::read(&target_file).unwrap(), b"concurrent version B");
    assert_eq!(std::fs::read_dir(r_dst.join("sub")).unwrap().count(), 1, "no leftover .part files");

    // 3b) Direct `RENAME_EXCHANGE` rollback: target changes AFTER the pre-check
    // passes and right before `RENAME_EXCHANGE`. The swap detects the displaced
    // mismatch, atomically restores version C, and removes `.part`.
    let job3b = new_job(FileOp::Copy, &[], r_dst.clone());
    *job3b.policy.lock().unwrap() = Some(Conflict::Replace);
    let err = run_relative_copy_impl(
        &job3b,
        &real_src,
        &r_dst,
        "sub/file.txt",
        || {},
        || {
            std::fs::write(&target_file, b"raced version C after precheck").unwrap();
        },
    );
    assert!(err.is_err(), "post-precheck concurrent edit must roll back via RENAME_EXCHANGE");
    assert_eq!(std::fs::read(&target_file).unwrap(), b"raced version C after precheck");
    assert_eq!(std::fs::read_dir(r_dst.join("sub")).unwrap().count(), 1, "no leftover .part files");

    // 3c) Direct `RENAME_EXCHANGE` rollback on symlink swap right before exchange.
    let victim = outside.join("victim.txt");
    std::fs::write(&victim, b"untouched").unwrap();
    let job3c = new_job(FileOp::Copy, &[], r_dst.clone());
    *job3c.policy.lock().unwrap() = Some(Conflict::Replace);
    let err = run_relative_copy_impl(
        &job3c,
        &real_src,
        &r_dst,
        "sub/file.txt",
        || {},
        || {
            std::fs::remove_file(&target_file).unwrap();
            std::os::unix::fs::symlink(&victim, &target_file).unwrap();
        },
    );
    assert!(err.is_err(), "post-precheck symlink swap must roll back via RENAME_EXCHANGE");
    assert!(std::fs::symlink_metadata(&target_file).unwrap().file_type().is_symlink());
    assert_eq!(std::fs::read(&victim).unwrap(), b"untouched");
    assert_eq!(std::fs::read_dir(r_dst.join("sub")).unwrap().count(), 1, "no leftover .part files");
    std::fs::remove_file(&target_file).unwrap();
    std::fs::write(&target_file, b"version D").unwrap();

    // 4) Unmodified target Replace succeeds cleanly with no leftover `.part`.
    let job4 = new_job(FileOp::Copy, &[], r_dst.clone());
    *job4.policy.lock().unwrap() = Some(Conflict::Replace);
    run_relative_copy(&job4, &real_src, &r_dst, "sub/file.txt").unwrap();
    assert_eq!(std::fs::read(&target_file).unwrap(), b"payload");
    let entries: Vec<_> = std::fs::read_dir(r_dst.join("sub")).unwrap().collect();
    assert_eq!(entries.len(), 1, "no leftover .part files after replace");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn replace_file_over_directory_rejects_immediately() {
    let dir = std::env::temp_dir().join(format!("folderfox-replace-dir-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let src = dir.join("src");
    let dst = dir.join("dst");
    std::fs::create_dir_all(&src).unwrap();
    std::fs::create_dir_all(dst.join("item")).unwrap();
    let src_file = src.join("item");
    std::fs::write(&src_file, b"file-data").unwrap();
    let job = new_job(FileOp::Copy, std::slice::from_ref(&src_file), dst.clone());
    *job.policy.lock().unwrap() = Some(Conflict::Replace);
    let err = run_planned_job(&job, std::slice::from_ref(&src_file), &dst, &mut Done::default()).unwrap_err();
    assert!(err.contains("папка"), "expected folder error, got: {err}");
    assert!(dst.join("item").is_dir());
    assert_eq!(std::fs::read_dir(&dst).unwrap().count(), 1, "no leftover .part files");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn copy_directory_over_existing_file_uses_conflict_policy() {
    let dir = std::env::temp_dir().join(format!("folderfox-copydir-file-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let src_dir = dir.join("src").join("docs");
    let dst = dir.join("dst");
    std::fs::create_dir_all(&src_dir).unwrap();
    std::fs::create_dir_all(&dst).unwrap();
    std::fs::write(src_dir.join("a.txt"), b"hello").unwrap();
    std::fs::write(dst.join("docs"), b"existing-file").unwrap();

    // Skip leaves the existing file untouched and skips the directory.
    let job_skip = new_job(FileOp::Copy, std::slice::from_ref(&src_dir), dst.clone());
    *job_skip.policy.lock().unwrap() = Some(Conflict::Skip);
    run_planned_job(&job_skip, std::slice::from_ref(&src_dir), &dst, &mut Done::default()).unwrap();
    assert_eq!(std::fs::read(dst.join("docs")).unwrap(), b"existing-file");
    assert_eq!(job_skip.skipped_count.load(Ordering::Relaxed), 1);

    // Rename copies the directory under a free name while keeping the existing file.
    let job_ren = new_job(FileOp::Copy, std::slice::from_ref(&src_dir), dst.clone());
    *job_ren.policy.lock().unwrap() = Some(Conflict::Rename);
    run_planned_job(&job_ren, std::slice::from_ref(&src_dir), &dst, &mut Done::default()).unwrap();
    assert_eq!(std::fs::read(dst.join("docs")).unwrap(), b"existing-file");
    let copied_dir = std::fs::read_dir(&dst)
        .unwrap()
        .filter_map(Result::ok)
        .find(|e| e.file_type().is_ok_and(|t| t.is_dir()))
        .expect("renamed directory must exist");
    assert_eq!(std::fs::read(copied_dir.path().join("a.txt")).unwrap(), b"hello");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn disk_key_canonicalizes_cloud_account() {
    assert_eq!(
        disk_key(Path::new("cloud://plugin:rclone/remote/a.txt")),
        "cloud:plugin:rclone"
    );
}

#[test]
fn metadata_error_classification_and_linux_xattr_copy() {
    assert!(is_tolerable_metadata_err(&std::io::Error::from_raw_os_error(libc::ENOTSUP)));
    assert!(is_tolerable_metadata_err(&std::io::Error::from_raw_os_error(libc::EINVAL)));
    assert!(is_tolerable_metadata_err(&std::io::Error::from_raw_os_error(libc::ENOSYS)));
    assert!(!is_tolerable_metadata_err(&std::io::Error::from_raw_os_error(libc::EIO)));
    assert!(!is_tolerable_metadata_err(&std::io::Error::from_raw_os_error(libc::ENOSPC)));

    #[cfg(target_os = "linux")]
    {
        let dir = std::env::temp_dir().join(format!("folderfox-xattr-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let src = dir.join("src.txt");
        let dst = dir.join("dst.txt");
        std::fs::write(&src, b"payload").unwrap();
        let f_src = std::fs::OpenOptions::new().read(true).write(true).open(&src).unwrap();
        let name = std::ffi::CString::new("user.folderfox.tag").unwrap();
        let val = b"important";
        let rc = unsafe {
            use std::os::fd::AsRawFd as _;
            libc::fsetxattr(f_src.as_raw_fd(), name.as_ptr(), val.as_ptr().cast(), val.len(), 0)
        };
        drop(f_src);
        if rc == 0 {
            let job = new_job(FileOp::Copy, std::slice::from_ref(&src), dir.clone());
            let mut buf = vec![0u8; 4096];
            let part = dir.join(".part-xattr");
            copy_file_via_checked(&job, &src, &dst, &mut buf, part, None).unwrap();
            let f_dst = std::fs::File::open(&dst).unwrap();
            let mut got = vec![0u8; 64];
            let n = unsafe {
                use std::os::fd::AsRawFd as _;
                libc::fgetxattr(f_dst.as_raw_fd(), name.as_ptr(), got.as_mut_ptr().cast(), got.len())
            };
            assert_eq!(n, val.len() as isize);
            assert_eq!(&got[..val.len()], val);
        }
        let _ = std::fs::remove_dir_all(&dir);
    }
}
