use super::{FileChange, inspect_repo, normalize_remote_url, parse_porcelain_z, run_git_output};

#[test]
fn the_git_window_runs_nothing_from_a_submodule() {
    let trap = crate::gitcmd::submodule_trap::Trap::new();
    let repo = inspect_repo(&trap.repo).unwrap().unwrap();
    assert_eq!(repo.unstaged, vec![FileChange { status: 'M', path: "top".into(), untracked: false }]);
    assert!(repo.staged.is_empty() && !trap.sprung());
}

#[test]
fn a_failing_git_status_is_an_error_not_a_clean_repo() {
    let dir = std::env::temp_dir().join(format!(
        "folderfox-badgit-{}-{}",
        std::process::id(),
        std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    // `.git` exists (so this looks like a repository) but git cannot run status.
    std::fs::write(dir.join(".git"), "gitdir: /nonexistent/folderfox.git\n").unwrap();
    let result = inspect_repo(&dir);
    let _ = std::fs::remove_dir_all(&dir);
    assert!(result.is_err(), "status failure must be an error: {result:?}");
}

#[test]
#[cfg(unix)]
fn successful_read_preserves_output_when_a_descendant_holds_the_pipe() {
    let mut cmd = std::process::Command::new("sh");
    cmd.args(["-c", "printf result; sleep 1 &"]);
    let out = run_git_output(cmd, Some(std::time::Duration::from_millis(300))).unwrap();
    assert_eq!(out.stdout, b"result");
    assert!(out.status.success());
}

#[test]
fn a_hung_git_command_is_killed_after_the_timeout() {
    let cmd = if cfg!(windows) {
        let mut c = std::process::Command::new("ping");
        c.args(["-n", "20", "127.0.0.1"]);
        c
    } else {
        let mut c = std::process::Command::new("sleep");
        c.arg("10");
        c
    };
    let started = std::time::Instant::now();
    let err = run_git_output(cmd, Some(std::time::Duration::from_millis(150))).unwrap_err();
    let elapsed = started.elapsed();
    assert!(!err.is_empty());
    assert!(elapsed < std::time::Duration::from_secs(3), "{elapsed:?}");
}

#[test]
fn normalizes_remote_urls() {
    assert_eq!(
        normalize_remote_url("https://github.com/kitsuneorg/folderfox.git"),
        Some("https://github.com/kitsuneorg/folderfox".into())
    );
    assert_eq!(
        normalize_remote_url("git@github.com:kitsuneorg/folderfox.git"),
        Some("https://github.com/kitsuneorg/folderfox".into())
    );
    assert_eq!(
        normalize_remote_url("ssh://git@gitlab.com:2222/team/app.git"),
        Some("https://gitlab.com/team/app".into())
    );
    assert_eq!(
        normalize_remote_url("https://secret_token@github.com/user/repo.git"),
        Some("https://github.com/user/repo".into())
    );
    assert_eq!(normalize_remote_url("C:\\local\\repo"), None);
}

#[test]
fn refuses_non_utf8_git_paths_before_exposing_actions() {
    assert!(parse_porcelain_z(b"?? a-\xff\0?? a-\xef\xbf\xbd\0").is_err());
    assert!(parse_porcelain_z(b"R  a-\xff\0old\0").is_err());
    let (_, changes) = parse_porcelain_z(b"?? a-\xef\xbf\xbd\0").unwrap();
    assert_eq!(changes[0].path, "a-�");
}

#[test]
fn parses_porcelain_z_changes() {
    let raw = b"M  src/main.rs\0 M src/pane.rs\0MM Cargo.toml\0?? new.txt\0R  new_name.rs\0old_name.rs\0!! target/\0";
    let (staged, unstaged) = parse_porcelain_z(raw).unwrap();
    assert_eq!(parse_porcelain_z(b"UU a\0AA b\0DU c\0UD d\0DD e\0").unwrap(), (vec![], vec![]));
    assert_eq!(staged.len(), 3);
    assert_eq!(staged[0], FileChange { status: 'M', path: "src/main.rs".into(), untracked: false });
    assert_eq!(staged[1], FileChange { status: 'M', path: "Cargo.toml".into(), untracked: false });
    assert_eq!(staged[2], FileChange { status: 'R', path: "new_name.rs".into(), untracked: false });
    assert_eq!(unstaged.len(), 3);
    assert_eq!(unstaged[0], FileChange { status: 'M', path: "src/pane.rs".into(), untracked: false });
    assert_eq!(unstaged[1], FileChange { status: 'M', path: "Cargo.toml".into(), untracked: false });
    assert_eq!(unstaged[2], FileChange { status: '?', path: "new.txt".into(), untracked: true });
}

#[test]
fn parses_worktree_renames_and_intent_to_add() {
    // ` R new\0old\0` is a worktree rename (the old path must be consumed),
    // ` A` is an intent-to-add file from `git add -N`.
    let (staged, unstaged) = parse_porcelain_z(b" R new_name.rs\0old_name.rs\0 A intent.txt\0").unwrap();
    assert!(staged.is_empty(), "staged: {staged:?}");
    assert_eq!(
        unstaged,
        vec![
            FileChange { status: 'R', path: "new_name.rs".into(), untracked: false },
            FileChange { status: 'A', path: "intent.txt".into(), untracked: false },
        ]
    );
    // A copy in the worktree consumes its source the same way.
    let (staged, unstaged) = parse_porcelain_z(b" C copy.rs\0source.rs\0 R moved.rs\0from.rs\0").unwrap();
    assert!(staged.is_empty());
    assert_eq!(
        unstaged,
        vec![
            FileChange { status: 'C', path: "copy.rs".into(), untracked: false },
            FileChange { status: 'R', path: "moved.rs".into(), untracked: false },
        ]
    );
}
