use super::{DiffSide, hunk_end, load_file_diff};

#[test]
#[allow(clippy::disallowed_methods)]
fn git_page_uri_roundtrip() {
    let dir = if cfg!(windows) {
        std::path::PathBuf::from(r"C:\work\folderfox")
    } else {
        std::path::PathBuf::from("/tmp/repo")
    };
    let uri = super::page(&dir);
    assert!(super::is_page(&uri));
    assert_eq!(super::target(&uri), Some(dir));
    assert!(super::title(&uri).starts_with("Git: "));
    assert!(!super::is_page(std::path::Path::new("/tmp/repo")));
}

#[test]
fn finds_the_line_under_a_hunk() {
    let end = |h: &str| hunk_end(format!("--- a/f\n+++ b/f\n{h}\n").as_bytes());
    assert_eq!(end("@@ -1,3 +4,5 @@ fn x"), Some((DiffSide::Modified, 8)));
    assert_eq!(end("@@ -1 +1 @@"), Some((DiffSide::Modified, 1)));
    assert_eq!(end("@@ -2,3 +1,0 @@"), Some((DiffSide::Original, 4)));
    assert_eq!(end("no hunk"), None);
}

#[test]
fn a_new_file_is_shown_as_added() {
    let dir = std::env::temp_dir().join(format!("folderfox-newfile-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("a b.txt"), "one\r\ntwo").unwrap();
    std::fs::write(dir.join("bin"), [0u8, 1]).unwrap();
    let view = load_file_diff(&dir, "a b.txt", false, true);
    assert!(view.note.is_none() && view.files.len() == 1 && view.files[0].additions() == 2 && view.hunks.is_empty());
    assert!(load_file_diff(&dir, "bin", false, true).files.is_empty());
    assert!(load_file_diff(&dir, "gone", false, true).note.is_some());
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn cap_windows_for_large_changed_lists() {
    use super::capped_window;
    assert_eq!(capped_window(10_000, 250), (250, 9_750));
    assert_eq!(capped_window(10_000, 500), (500, 9_500));
    assert_eq!(capped_window(3, 250), (3, 0));
    assert_eq!(capped_window(0, 250), (0, 0));
}
