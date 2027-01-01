//! Listing, extracting and creating archives of 10 000 files.

use core::prelude::v1::test;

use super::*;
use folderfox_core::bench::{Dir, Rng, measure, measure_with, small_files};

const COUNT: usize = 10_000;
const LEN: usize = 4 << 10;

#[test]
#[ignore = "benchmark"]
fn bench_archives() {
    let dir = Dir::new("archive");
    let source = dir.path().join("tree");
    let bytes = small_files(&source, COUNT, LEN);
    let out = dir.path().join("out");
    let fresh = || {
        let _ = std::fs::remove_dir_all(&out);
        std::fs::create_dir_all(&out).unwrap();
    };
    for (label, ext) in [("zip", "zip"), ("tar", "tar"), ("targz", "tar.gz"), ("tarzst", "tar.zst"), ("7z", "7z")] {
        let arc = dir.path().join(format!("a.{ext}"));
        measure_with(
            &format!("archive_create_{label}_10k"),
            3,
            Some(bytes),
            || {
                let _ = std::fs::remove_file(&arc);
            },
            |()| create(&arc, std::slice::from_ref(&source), Level::Normal).unwrap(),
        );
        // The format readers themselves: `list` below would answer from cache.
        let count = || match kind_of(&arc) {
            Kind::Zip => folderfox_archive::zip_arc::list(&arc).unwrap().len(),
            Kind::SevenZ => folderfox_archive::sevenz::list(&arc).unwrap().len(),
            Kind::Tar(comp) => folderfox_archive::tar_arc::list(&arc, comp).unwrap().len(),
            _ => unreachable!("not made here"),
        };
        assert!(count() >= COUNT);
        measure(&format!("archive_list_{label}_10k"), 10, None, count);

        // Names as the archive stores them: under the packed folder.
        let mut rng = Rng::new(3);
        let pick = move || {
            let i = rng.next() as usize % COUNT;
            format!("tree/file_{i:06}.{}", if i.is_multiple_of(2) { "txt" } else { "bin" })
        };
        let mut pick = pick;
        measure_with(
            &format!("archive_extract_one_{label}_10k"),
            10,
            None,
            || {
                fresh();
                pick()
            },
            |name| extract(&arc, &name, &out).unwrap(),
        );
        measure_with(&format!("archive_extract_all_{label}_10k"), 3, Some(bytes), &fresh, |()| {
            extract_all(&arc, &out, true).unwrap()
        });
    }
}

/// A folder of photos or video: 7z has nothing to gain on it.
#[test]
#[ignore = "benchmark"]
fn bench_7z_media() {
    let dir = Dir::new("media");
    let source = dir.path().join("tree");
    std::fs::create_dir_all(&source).unwrap();
    let mut rng = Rng::new(11);
    for i in 0..8 {
        std::fs::write(source.join(format!("photo_{i}.jpg")), rng.bytes(4 << 20)).unwrap();
    }
    let arc = dir.path().join("a.7z");
    measure_with(
        "archive_create_7z_media_32m",
        3,
        Some(32 << 20),
        || {
            let _ = std::fs::remove_file(&arc);
        },
        |()| create(&arc, std::slice::from_ref(&source), Level::Normal).unwrap(),
    );
}

/// Listing a plain TAR of big files: only the headers are needed.
#[test]
#[ignore = "benchmark"]
fn bench_tar_list_large() {
    let dir = Dir::new("tarlarge");
    let source = dir.path().join("tree");
    let bytes = small_files(&source, 64, 4 << 20);
    let arc = dir.path().join("a.tar");
    create(&arc, std::slice::from_ref(&source), Level::Normal).unwrap();
    measure("archive_list_tar_64_files_256m", 10, Some(bytes), || {
        folderfox_archive::tar_arc::list(&arc, folderfox_archive::streams::Comp::Plain).unwrap().len()
    });
}
