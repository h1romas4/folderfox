//! Text search in a tree of small files and in a few large ones.

use std::path::Path;
use std::sync::atomic::AtomicBool;

use core::prelude::v1::test;

use folderfox_core::bench::{Dir, measure, text_tree};

fn search(name: &str, root: &Path, query: &str, bytes: u64) {
    let stop = AtomicBool::new(false);
    let matcher = crate::content_search::Matcher::new(query, false).unwrap();
    let options = crate::content_search::SearchOptions::default();
    measure(name, 10, Some(bytes), || {
        let (tx, _rx) = futures::channel::mpsc::unbounded();
        crate::content_search::search_blocking_with_summary(root, &matcher, &options, &stop, &tx)
    });
}

#[test]
#[ignore = "benchmark"]
fn bench_content_search_walk() {
    let dir = Dir::new("search-tree");
    let (files, bytes) = text_tree(dir.path());
    let k = files / 1000;
    search(&format!("walk_content_search_{k}k_files"), dir.path(), "no-such-word-here", bytes);
    search(&format!("walk_content_search_cyrillic_{k}k_files"), dir.path(), "нет такого", bytes);
}

#[test]
#[ignore = "benchmark"]
fn bench_content_search_large_files() {
    let dir = Dir::new("search-large");
    let text = "the quick brown fox jumps over the lazy dog\n".repeat(200_000);
    for i in 0..8 {
        std::fs::write(dir.path().join(format!("big_{i}.log")), &text).unwrap();
    }
    let bytes = 8 * text.len() as u64;
    search("content_search_8x9mb_ascii", dir.path(), "no-such-word-here", bytes);
    search("content_search_8x9mb_cyrillic", dir.path(), "нет такого", bytes);

    let russian = "съешь же ещё этих мягких французских булок да выпей чаю\n".repeat(80_000);
    let ru = Dir::new("search-large-ru");
    for i in 0..8 {
        std::fs::write(ru.path().join(format!("big_{i}.log")), &russian).unwrap();
    }
    let ru_bytes = 8 * russian.len() as u64;
    search("content_search_ru_text_cyrillic", ru.path(), "нет такого", ru_bytes);
}
