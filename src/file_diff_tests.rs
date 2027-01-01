use super::*;
use core::prelude::v1::test;

#[test]
fn builds_unified_patch_with_merged_context_and_hunks() {
    let left = "a\nb\nc\n";
    let right = "a\nB\nc\nd\n";
    let (patch, raw, added, removed) = build_patch(left, right, "left.txt", "right.txt");
    assert_eq!((added, removed), (2, 1));
    assert_eq!(
        patch,
        "--- a/left.txt\n+++ b/right.txt\n@@ -1,3 +1,4 @@\n a\n-b\n+B\n c\n+d\n"
    );
    assert_eq!(raw.len(), 2, "two separate changed blocks");
    assert_eq!(
        (raw[0].left_start, raw[0].left_count, raw[0].right_start, raw[0].right_count),
        (1, 1, 1, 1)
    );
    assert_eq!(raw[0].left_block, vec!["b"]);
    assert_eq!(raw[0].right_block, vec!["B"]);
    assert_eq!(
        (raw[1].left_start, raw[1].left_count, raw[1].right_start, raw[1].right_count),
        (3, 0, 3, 1)
    );
    assert_eq!(raw[1].left_block, Vec::<String>::new());
    assert_eq!(raw[1].right_block, vec!["d"]);

    let (files, hunks, added, removed) = parse_text_diff(left, right, "left.txt", "right.txt").unwrap();
    assert_eq!(files.len(), 1);
    assert_eq!(files[0].path().to_string(), "right.txt");
    assert_eq!((added, removed), (2, 1));
    assert_eq!(hunks.len(), 2);
    assert_eq!(hunks[0].annotation.path().to_string(), "right.txt");
    assert_eq!(hunks[0].annotation.line(), 2);
    assert_eq!(hunks[0].annotation.side(), DiffSide::Modified);
}

#[test]
fn large_diff_uses_real_matches_without_downgrade() {
    let count = 1_500usize;
    let left: String = (0..count).map(|i| format!("line {i}\n")).collect();
    let mut right_lines: Vec<String> = (1..count).map(|i| format!("line {i}\n")).collect();
    right_lines.push("line 0\n".to_string());
    let right = right_lines.concat();
    let (files, hunks, added, removed) = parse_text_diff(&left, &right, "left.txt", "right.txt").unwrap();
    assert_eq!(files.len(), 1);
    assert_eq!((added, removed), (1, 1));
    assert_eq!(hunks.len(), 2);
    assert_eq!(hunks[0].left_block, vec!["line 0"]);
    assert!(hunks[0].right_block.is_empty());
    assert_eq!(hunks[1].right_block, vec!["line 0"]);
    assert!(hunks[1].left_block.is_empty());
}

#[test]
fn unified_patch_marks_missing_final_newline() {
    let (patch, raw, added, removed) = build_patch("alpha\nbeta", "alpha\nBETA\n", "left.txt", "right.txt");
    assert_eq!((added, removed), (1, 1));
    assert!(patch.contains("-beta\n\\ No newline at end of file\n+BETA\n"), "{patch}");
    assert!(!patch.contains("+BETA\n\\ No newline"), "{patch}");
    assert_eq!(raw.len(), 1);

    let (files, hunks, _, _) = parse_text_diff("alpha\nbeta", "alpha\nBETA\n", "left.txt", "right.txt").unwrap();
    assert_eq!(files.len(), 1);
    assert_eq!(hunks.len(), 1);
    assert_eq!(hunks[0].left_block, vec!["beta"]);
    assert_eq!(hunks[0].right_block, vec!["BETA"]);

    let (patch, _, _, _) = build_patch("a\nb", "a\nc", "l.txt", "r.txt");
    assert!(patch.contains("-b\n\\ No newline at end of file\n+c\n\\ No newline at end of file\n"), "{patch}");
    assert!(parse_text_diff("a\nb", "a\nc", "l.txt", "r.txt").is_ok());
}

#[test]
fn pixel_diff_counts_exact_difference_percentage() {
    let mut a = image::RgbaImage::from_pixel(2, 2, image::Rgba([10, 20, 30, 255]));
    let mut b = a.clone();
    b.put_pixel(0, 0, image::Rgba([250, 20, 30, 255]));
    let (_, pct) = build_pixel_diff(&a, &b);
    assert!((pct - 25.0).abs() < 0.01, "expected 25%, got {pct}");
    a.put_pixel(0, 0, image::Rgba([250, 20, 30, 255]));
    let (_, pct_same) = build_pixel_diff(&a, &b);
    assert_eq!(pct_same, 0.0);
}

fn hunks_of(left: &str, right: &str) -> Vec<Hunk> {
    parse_text_diff(left, right, "left.txt", "right.txt").unwrap().1
}

#[test]
fn hunk_metadata_tracks_line_ranges() {
    let hunks = hunks_of("one\ntwo\nthree\nfour\n", "one\nTWO\nthree\nfour\nfive\n");
    assert_eq!(hunks.len(), 2);
    let first = &hunks[0];
    assert_eq!(
        (first.left_start, first.left_count, first.right_start, first.right_count),
        (1, 1, 1, 1)
    );
    let second = &hunks[1];
    assert_eq!(
        (second.left_start, second.left_count, second.right_start, second.right_count),
        (4, 0, 4, 1)
    );
}

#[test]
fn apply_hunk_replaces_both_directions() {
    let left = "alpha\nbeta\ngamma\n";
    let right = "alpha\nBETA\ngamma\n";
    let hunks = hunks_of(left, right);
    assert_eq!(hunks.len(), 1);
    assert_eq!(apply_hunk_left_to_right(left, right, &hunks[0]).as_deref(), Some(left));
    assert_eq!(apply_hunk_right_to_left(left, right, &hunks[0]).as_deref(), Some(right));
}

#[test]
fn apply_hunk_handles_insert_and_delete() {
    let left = "a\nc\n";
    let right = "a\nb\nc\n";
    let hunks = hunks_of(left, right);
    assert_eq!(hunks.len(), 1);
    // Left has no "b": copying left to right deletes it, copying right to left inserts it.
    assert_eq!(apply_hunk_left_to_right(left, right, &hunks[0]).as_deref(), Some(left));
    assert_eq!(apply_hunk_right_to_left(left, right, &hunks[0]).as_deref(), Some(right));
}

#[test]
fn apply_hunk_handles_first_and_last_lines() {
    let left = "first\nkeep\nlast\n";
    let right = "FIRST\nkeep\nLAST\n";
    let hunks = hunks_of(left, right);
    assert_eq!(hunks.len(), 2);
    // Hunk at the first line.
    assert_eq!((hunks[0].left_start, hunks[0].right_start), (0, 0));
    let after_first = apply_hunk_left_to_right(left, right, &hunks[0]).unwrap();
    assert_eq!(after_first, "first\nkeep\nLAST\n");
    // Hunk at the last line.
    assert_eq!((hunks[1].left_start, hunks[1].left_count), (2, 1));
    let after_last = apply_hunk_left_to_right(left, right, &hunks[1]).unwrap();
    assert_eq!(after_last, "FIRST\nkeep\nlast\n");
    let last_into_left = apply_hunk_right_to_left(left, right, &hunks[1]).unwrap();
    assert_eq!(last_into_left, "first\nkeep\nLAST\n");
    assert_eq!(
        apply_hunk_to_target("a\nb\n", 3, 0, &["c"]),
        None,
        "out-of-range target start must be rejected"
    );
}

#[test]
fn apply_hunk_preserves_crlf_and_trailing_newline() {
    let left = "new\nkeep\n";
    let right = "old\r\nkeep\r\n";
    let hunks = hunks_of(left, right);
    assert_eq!(hunks.len(), 1);
    let updated = apply_hunk_left_to_right(left, right, &hunks[0]).unwrap();
    assert_eq!(updated, "new\r\nkeep\r\n");

    let right_no_newline = "old\r\nkeep";
    let updated = apply_hunk_left_to_right(left, right_no_newline, &hunks[0]).unwrap();
    assert_eq!(updated, "new\r\nkeep", "trailing-newline absence must be preserved");

    let crlf_left = "x\r\nold\r\ny\r\n";
    let crlf_right = "x\r\nnew\r\ny\r\n";
    let hunks = hunks_of(crlf_left, crlf_right);
    let updated = apply_hunk_right_to_left(crlf_left, crlf_right, &hunks[0]).unwrap();
    assert_eq!(updated, crlf_right);
    assert!(updated.contains("\r\n"));

    // CRLF files compare by line content; the generated patch stays LF.
    let (patch, _, _, _) = build_patch("a\r\nb\r\n", "a\r\nB\r\n", "left.txt", "right.txt");
    assert!(patch.contains("-b\n+B\n"), "{patch}");
    assert!(!patch.contains('\r'), "patch transport must not carry CR");
}

fn expect_for(hunk: &Hunk, left: &str, right: &str) -> HunkExpect {
    HunkExpect {
        left_sha256: Some(sha256_bytes(left.as_bytes())),
        right_sha256: Some(sha256_bytes(right.as_bytes())),
        left_block: hunk.left_block.clone(),
        right_block: hunk.right_block.clone(),
    }
}

#[test]
fn copy_hunk_rejects_file_changed_after_diff() {
    let dir = tempfile::tempdir().unwrap();
    let left_path = dir.path().join("left.txt");
    let right_path = dir.path().join("right.txt");
    let left = "alpha\nbeta\ngamma\n";
    let right = "alpha\nBETA\ngamma\n";
    std::fs::write(&left_path, left).unwrap();
    std::fs::write(&right_path, right).unwrap();
    let hunks = hunks_of(left, right);
    assert_eq!(hunks.len(), 1);
    let expect = expect_for(&hunks[0], left, right);

    // Target file changes underneath before the merge is applied.
    let changed = "completely\ndifferent\ncontents\n";
    std::fs::write(&right_path, changed).unwrap();
    let err = copy_hunk_to_file(&left_path, &right_path, &hunks[0], HunkDirection::LeftToRight, &expect)
        .unwrap_err();
    assert!(err.contains("изменился"), "{err}");
    assert_eq!(std::fs::read_to_string(&right_path).unwrap(), changed);

    // Also reject when only line-order/slice shifted even without hashes.
    std::fs::write(&right_path, right).unwrap();
    let mut no_hashes = expect.clone();
    no_hashes.left_sha256 = None;
    no_hashes.right_sha256 = None;
    std::fs::write(&right_path, "alpha\nCHANGED\ngamma\n").unwrap();
    let err = copy_hunk_to_file(&left_path, &right_path, &hunks[0], HunkDirection::LeftToRight, &no_hashes)
        .unwrap_err();
    assert!(err.contains("изменился"), "{err}");
    assert_eq!(std::fs::read_to_string(&right_path).unwrap(), "alpha\nCHANGED\ngamma\n");
}

#[test]
fn huge_diff_falls_back_to_one_block_instead_of_myers() {
    let left: String = (0..5_000).map(|i| format!("a{i}\n")).collect();
    let right: String = (0..5_000).map(|i| format!("b{i}\n")).collect();
    let (files, hunks, added, removed) = parse_text_diff(&left, &right, "left.txt", "right.txt").unwrap();
    assert_eq!(files.len(), 1);
    assert_eq!((added, removed), (5_000, 5_000));
    assert_eq!(hunks.len(), 1, "unmatched middle becomes one delete/insert block");
    assert_eq!((hunks[0].left_count, hunks[0].right_count), (5_000, 5_000));

    let big_left: String = (0..20_001).map(|i| format!("{i}\n")).collect();
    let big_right: String = (1..20_002).map(|i| format!("{i}\n")).collect();
    let (_, hunks, _, _) = parse_text_diff(&big_left, &big_right, "l.txt", "r.txt").unwrap();
    assert_eq!(hunks.len(), 1);
}

#[test]
fn copy_hunk_writes_target_preserving_crlf_and_missing_newline() {
    crate::engine_hooks::init();
    let dir = tempfile::tempdir().unwrap();
    let left_path = dir.path().join("left.txt");
    let right_path = dir.path().join("right.txt");

    let left = "alpha\nbeta";
    let right = "alpha\r\nBETA";
    std::fs::write(&left_path, left).unwrap();
    std::fs::write(&right_path, right).unwrap();
    let hunks = hunks_of(left, right);
    assert_eq!(hunks.len(), 1);
    let expect = expect_for(&hunks[0], left, right);
    copy_hunk_to_file(&left_path, &right_path, &hunks[0], HunkDirection::LeftToRight, &expect).unwrap();
    assert_eq!(std::fs::read_to_string(&right_path).unwrap(), "alpha\r\nbeta");

    let right_nl = "alpha\r\nBETA\r\n";
    std::fs::write(&right_path, right_nl).unwrap();
    let hunks = hunks_of(left, right_nl);
    assert_eq!(hunks.len(), 1);
    let expect = expect_for(&hunks[0], left, right_nl);
    copy_hunk_to_file(&left_path, &right_path, &hunks[0], HunkDirection::LeftToRight, &expect).unwrap();
    assert_eq!(std::fs::read_to_string(&right_path).unwrap(), "alpha\r\nbeta\r\n");
}
