use std::sync::atomic::AtomicBool;

use core::prelude::v1::test;

use super::*;
use folderfox_core::bench::{Dir, measure, text_tree};

/// Empty files are enough for listing: only names and metadata are read.
fn flat(dir: &Path, count: usize) {
    for i in 0..count {
        let file = std::fs::File::create(dir.join(format!("file_{i:06}.txt"))).unwrap();
        if i % 10 == 0 {
            file.set_len(i as u64).unwrap();
        }
    }
}

#[test]
#[ignore = "benchmark"]
fn bench_list_dir() {
    for (label, count, n) in [("10k", 10_000, 20), ("100k", 100_000, 10)] {
        let dir = Dir::new("list");
        flat(dir.path(), count);
        measure(&format!("list_dir_flat_{label}"), n, None, || {
            assert_eq!(list_dir(dir.path()).unwrap().len(), count);
        });
    }
}

#[test]
#[ignore = "benchmark"]
fn bench_tree_walk() {
    let dir = Dir::new("tree");
    let (files, bytes) = text_tree(dir.path());
    let stop = AtomicBool::new(false);
    // No remembered totals: every round reads the whole tree.
    crate::folder_sizes::set_enabled(false);
    measure(&format!("walk_folder_size_{}k_files", files / 1000), 10, None, || {
        assert_eq!(crate::folder_sizes::measure(dir.path(), &stop), Some(bytes));
    });
}
