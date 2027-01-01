//! Copy and move through the job queue, as the window starts them.

use std::path::{Path, PathBuf};
#[cfg(unix)]
use std::time::Instant;

use core::prelude::v1::test;

use super::*;
#[cfg(unix)]
use folderfox_core::bench::report;
use folderfox_core::bench::{Dir, big_file, measure_with, small_files};

fn run_job(op: FileOp, source: &Path, dest: &Path) {
    let done = run(op, vec![source.to_path_buf()], Some(dest.to_path_buf()));
    futures::executor::block_on(done).expect("job dropped").expect("job failed");
}

/// The data of the two cases: one big file, and a folder of small files.
fn sources(dir: &Path) -> [(&'static str, PathBuf, u64, usize); 2] {
    let big = dir.join("big.bin");
    big_file(&big, 512 << 20);
    let small = dir.join("small");
    let bytes = small_files(&small, 10_000, 4 << 10);
    [("512m_file", big, 512 << 20, 5), ("10k_files", small, bytes, 5)]
}

#[test]
#[ignore = "benchmark"]
fn bench_copy() {
    let dir = Dir::new("copy");
    for (label, source, bytes, n) in sources(dir.path()) {
        let dest = dir.path().join("out");
        measure_with(
            &format!("copy_job_{label}"),
            n,
            Some(bytes),
            || {
                let _ = std::fs::remove_dir_all(&dest);
                std::fs::create_dir_all(&dest).unwrap();
            },
            |()| run_job(FileOp::Copy, &source, &dest),
        );
        let _ = std::fs::remove_dir_all(&dest);
    }
}

#[cfg(unix)]
#[test]
#[ignore = "benchmark"]
fn bench_move_cross_device() {
    use std::os::unix::fs::MetadataExt as _;
    let dir = Dir::new("move");
    let shm = Path::new("/dev/shm");
    let device = |p: &Path| std::fs::metadata(p).map(|m| m.dev()).ok();
    if device(shm).is_none() || device(shm) == device(dir.path()) {
        println!("\nBENCH-SKIP move_cross_device: /dev/shm is missing or on the same file system");
        return;
    }
    let there = Dir::new_in(shm, "move");
    for (label, source, bytes, n) in sources(dir.path()) {
        let name = source.file_name().unwrap().to_owned();
        let (mut out, mut back) = (Vec::new(), Vec::new());
        for round in 0..=n {
            let start = Instant::now();
            run_job(FileOp::Move, &source, there.path());
            let first = start.elapsed();
            let start = Instant::now();
            run_job(FileOp::Move, &there.path().join(&name), dir.path());
            if round > 0 {
                out.push(first);
                back.push(start.elapsed());
            }
        }
        report(&format!("move_job_disk_to_shm_{label}"), out, Some(bytes));
        report(&format!("move_job_shm_to_disk_{label}"), back, Some(bytes));
    }
}

/// What a move to another file system does before it removes the source.
#[cfg(target_os = "linux")]
#[test]
#[ignore = "benchmark"]
fn bench_move_sync() {
    let dir = Dir::new("movesync");
    let tree = dir.path().join("tree");
    measure_with(
        "move_sync_10k_files",
        5,
        None,
        || {
            let _ = std::fs::remove_dir_all(&tree);
            small_files(&tree, 10_000, 4 << 10)
        },
        |_| mv::bench_sync(&tree),
    );
}
