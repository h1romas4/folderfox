//! Tests of the quick jump rows.

use super::*;
use core::prelude::v1::test;

fn file_row(path: &str) -> JumpRow {
    JumpRow {
        path: PathBuf::from(path),
        is_file: true,
        score: None,
        kind: String::new(),
        snippet: String::new(),
        location: String::new(),
    }
}

#[test]
fn group_jump_rows_preserves_first_appearance_order_and_ranking() {
    let rows = vec![
        file_row("/b/one.txt"),
        file_row("/a/first.md"),
        file_row("/c/other.rs"),
        file_row("/b/two.txt"),
        file_row("/a/second.md"),
    ];
    let groups = group_jump_rows(&rows);
    let folders: Vec<String> = groups
        .iter()
        .map(|g| g.folder.to_string_lossy().into_owned())
        .collect();
    assert_eq!(folders, vec!["/b".to_string(), "/a".to_string(), "/c".to_string()]);
    let counts: Vec<usize> = groups.iter().map(|g| g.rows.len()).collect();
    assert_eq!(counts, vec![2, 2, 1]);
    let b_paths: Vec<&str> = groups[0].rows.iter().map(|r| r.path.to_str().unwrap()).collect();
    assert_eq!(b_paths, vec!["/b/one.txt", "/b/two.txt"]);
    let a_paths: Vec<&str> = groups[1].rows.iter().map(|r| r.path.to_str().unwrap()).collect();
    assert_eq!(a_paths, vec!["/a/first.md", "/a/second.md"]);
    assert_eq!(groups[0].folder_label, "/b");
}

#[test]
fn ordered_jump_rows_flattens_in_grouped_visual_order() {
    let rows = vec![
        file_row("/b/one.txt"),
        file_row("/a/first.md"),
        file_row("/b/two.txt"),
    ];
    let ordered = ordered_jump_rows(&rows);
    let paths: Vec<&str> = ordered.iter().map(|r| r.path.to_str().unwrap()).collect();
    assert_eq!(paths, vec!["/b/one.txt", "/b/two.txt", "/a/first.md"]);
}

#[test]
fn group_jump_rows_handles_empty_and_root_paths() {
    assert!(group_jump_rows(&[]).is_empty());

    let root_rows = vec![file_row("/"), file_row("/file.txt")];
    let groups = group_jump_rows(&root_rows);
    assert_eq!(groups.len(), 1);
    assert_eq!(groups[0].folder, PathBuf::from("/"));
    assert_eq!(groups[0].rows.len(), 2);
}
