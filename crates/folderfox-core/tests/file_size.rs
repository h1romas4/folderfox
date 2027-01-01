//! Size guard for the Rust sources of the whole workspace: a file holds at most
//! `HARD` lines. The files that were longer when the guard came are listed in
//! `ALLOW` with their length: they may shrink but not grow, and leave the list
//! once they fit.

use std::path::{Path, PathBuf};

const HARD: usize = 2000;
/// Files above this are only reported (`--nocapture`).
const TARGET: usize = 1500;

/// Path from the workspace root and line count. Two comment lines between the
/// entries: removing one then never touches a neighbour's merge context.
const ALLOW: &[(&str, usize)] = &[];

fn rust_files(root: &Path) -> Vec<(String, usize)> {
    let mut stack: Vec<PathBuf> = vec![root.to_path_buf()];
    let mut out = Vec::new();
    while let Some(dir) = stack.pop() {
        for entry in std::fs::read_dir(&dir).unwrap().flatten() {
            let path = entry.path();
            let name = entry.file_name().to_string_lossy().into_owned();
            if entry.file_type().unwrap().is_dir() {
                if name != "target" && !name.starts_with('.') {
                    stack.push(path);
                }
            } else if path.extension().is_some_and(|x| x == "rs") {
                let lines = std::fs::read(&path).unwrap();
                let lines = String::from_utf8_lossy(&lines).lines().count();
                out.push((path.strip_prefix(root).unwrap().to_string_lossy().replace('\\', "/"), lines));
            }
        }
    }
    out.sort();
    out
}

#[test]
fn rust_files_stay_within_the_size_limit() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let files = rust_files(&root);
    assert!(files.iter().any(|(name, _)| name == "src/main.rs"), "workspace root not found");
    let mut wrong = Vec::new();
    for (name, lines) in &files {
        match ALLOW.iter().find(|(allowed, _)| allowed == name) {
            Some((_, recorded)) if lines > recorded => {
                wrong.push(format!("{name}: {lines} lines, grew past its recorded {recorded}: split it"));
            }
            Some(_) => {}
            None if *lines > HARD => wrong.push(format!("{name}: {lines} lines, the limit is {HARD}: split it")),
            None if *lines > TARGET => println!("{name}: {lines} lines, over the target of {TARGET}"),
            None => {}
        }
    }
    for (allowed, _) in ALLOW {
        if !files.iter().any(|(name, lines)| name == allowed && *lines > HARD) {
            wrong.push(format!("{allowed}: now within {HARD} lines or gone, delete its ALLOW entry"));
        }
    }
    assert!(wrong.is_empty(), "file size guard:\n{}", wrong.join("\n"));
}
