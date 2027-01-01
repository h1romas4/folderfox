use core::prelude::v1::test;

use super::*;
use crate::bench::{Dir, big_file, measure};

const SIZES: [(&str, u64, usize); 4] =
    [("4k", 4 << 10, 100), ("64k", 64 << 10, 100), ("1m", 1 << 20, 50), ("100m", 100 << 20, 7)];

#[test]
#[ignore = "benchmark"]
fn bench_hashing() {
    let dir = Dir::new("hash");
    let cancel = AtomicBool::new(false);
    for (label, len, n) in SIZES {
        let file = dir.path().join(label);
        big_file(&file, len);
        measure(&format!("hash_sha256_{label}"), n, Some(len), || sha256_file(&file, &cancel).unwrap());
        // MD5, SHA-256/384/512 and CRC32 in one pass (Properties).
        measure(&format!("hash_all_{label}"), n.min(30), Some(len), || {
            compute_file_hashes(&file, &cancel, &AtomicU64::new(0)).unwrap()
        });
    }
}
