use core::prelude::v1::test;

use super::*;
use crate::bench::{Dir, measure};

#[test]
#[ignore = "benchmark"]
fn bench_name_search_walk() {
    let dir = Dir::new("search");
    for a in 0..100 {
        let sub = dir.path().join(format!("d{a:03}"));
        std::fs::create_dir(&sub).unwrap();
        for i in 0..200 {
            std::fs::File::create(sub.join(format!("file_{i:03}.txt"))).unwrap();
        }
    }
    measure("search_name_walk_20k_files", 10, None, || {
        let (reply, answer) = futures::channel::oneshot::channel();
        // Matches one name per folder.
        builtin("file_007".into(), dir.path().to_path_buf(), reply);
        let found = futures::executor::block_on(answer).unwrap().unwrap();
        assert_eq!(found.len(), 100);
    });
}
