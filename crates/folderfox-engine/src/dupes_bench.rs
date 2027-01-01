use core::prelude::v1::test;

use super::*;
use folderfox_core::bench::{Dir, big_file, measure};

/// Every file has one twin, so all of them reach the full hash.
fn pairs(dir: &Path, count: usize, len: u64) {
    for i in 0..count {
        let a = dir.join(format!("a_{len}_{i}"));
        big_file(&a, len + i as u64);
        std::fs::copy(&a, dir.join(format!("b_{len}_{i}"))).unwrap();
    }
}

#[test]
#[ignore = "benchmark"]
fn bench_dupes() {
    for (label, count, len, n) in [("2k_files_16k", 1000, 16 * 1024, 10), ("16_files_32m", 8, 32 << 20, 5)] {
        let dir = Dir::new("dupes");
        pairs(dir.path(), count, len);
        let stop = AtomicBool::new(false);
        measure(&format!("dupes_{label}"), n, None, || {
            assert_eq!(scan_dupes(dir.path(), &stop, |_, _, _, _, _| {}).len(), count);
        });
    }
}
