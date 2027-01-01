//! Repository state, git commands and porcelain parsing for the Git window.

use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use crate::git_data;
use crate::i18n::{tr, trf};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FileChange {
    pub status: char,
    pub path: String,
    pub untracked: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BranchEntry {
    pub name: String,
    pub current: bool,
    pub upstream: String,
}

#[derive(Clone, Debug, Default)]
pub struct RepoSummary {
    pub root: PathBuf,
    pub branch: String,
    pub ahead: u32,
    pub behind: u32,
    pub dirty: usize,
    pub staged: Vec<FileChange>,
    pub unstaged: Vec<FileChange>,
    pub branches: Vec<BranchEntry>,
    pub remotes: Vec<String>,
    pub stash_count: usize,
    pub remote_url: Option<String>,
}

/// Converts a Git remote (`https://...`, `git@host:owner/repo.git`, `ssh://...`)
/// into a clean browser URL with credentials stripped. Returns `None` for local paths.
pub fn normalize_remote_url(raw: &str) -> Option<String> {
    let s = raw.trim();
    if s.is_empty() {
        return None;
    }
    let clean_path = |p: &str| {
        let p = p.trim_start_matches('/').trim_end_matches('/');
        p.strip_suffix(".git").unwrap_or(p).to_string()
    };
    if let Some(rest) = s.strip_prefix("https://").or_else(|| s.strip_prefix("http://")) {
        let scheme = if s.starts_with("http://") { "http" } else { "https" };
        let (host_auth, path) = rest.split_once('/')?;
        let host = host_auth.rsplit_once('@').map(|(_, h)| h).unwrap_or(host_auth);
        let path = clean_path(path);
        if host.is_empty() || path.is_empty() {
            return None;
        }
        return Some(format!("{scheme}://{host}/{path}"));
    }
    if let Some(rest) = s.strip_prefix("ssh://").or_else(|| s.strip_prefix("git://")) {
        let (host_auth, path) = rest.split_once('/')?;
        let host_port = host_auth.rsplit_once('@').map(|(_, h)| h).unwrap_or(host_auth);
        // Strip non-HTTP SSH port (e.g. `gitlab.com:2222` -> `gitlab.com`), keeping IPv6 brackets intact.
        let host = if let Some(after_open) = host_port.strip_prefix('[') {
            after_open
                .split_once(']')
                .map(|(ip, _)| format!("[{ip}]"))
                .unwrap_or_else(|| host_port.to_string())
        } else {
            host_port.split(':').next().unwrap_or(host_port).to_string()
        };
        let path = clean_path(path);
        if host.is_empty() || path.is_empty() {
            return None;
        }
        return Some(format!("https://{host}/{path}"));
    }
    // SCP-like SSH syntax: `git@github.com:owner/repo.git`
    if let Some((left, right)) = s.split_once(':')
        && !left.contains('/')
        && !left.contains('\\')
        && left.len() > 1
    {
        let host = left.rsplit_once('@').map(|(_, h)| h).unwrap_or(left);
        let path = clean_path(right);
        if host.contains('.') && !path.is_empty() {
            return Some(format!("https://{host}/{path}"));
        }
    }
    None
}

pub fn remote_host_label(url: &str) -> &'static str {
    let host = url
        .strip_prefix("https://")
        .or_else(|| url.strip_prefix("http://"))
        .unwrap_or(url)
        .split('/')
        .next()
        .unwrap_or("")
        .to_ascii_lowercase();
    if host.contains("github.com") {
        "GitHub"
    } else if host.contains("gitlab") {
        "GitLab"
    } else if host.contains("bitbucket") {
        "Bitbucket"
    } else if host.contains("codeberg") {
        "Codeberg"
    } else if host.contains("gitea") || host.contains("forgejo") {
        "Gitea"
    } else {
        tr("Репозиторий")
    }
}

/// Local commands (status, diff, log, ...) must not hang the window.
const GIT_LOCAL_TIMEOUT: Duration = Duration::from_secs(30);
/// Network commands (fetch/pull/push) may legitimately take longer.
const GIT_NETWORK_TIMEOUT: Duration = Duration::from_secs(300);

fn git_timeout(args: &[&str]) -> Duration {
    if args.first().is_some_and(|arg| {
        matches!(*arg, "fetch" | "pull" | "push" | "clone" | "ls-remote" | "submodule")
    }) {
        GIT_NETWORK_TIMEOUT
    } else {
        GIT_LOCAL_TIMEOUT
    }
}

type CapturedPipe = (Arc<Mutex<Vec<u8>>>, std::sync::mpsc::Receiver<std::io::Result<()>>);

fn capture_pipe(mut pipe: impl std::io::Read + Send + 'static) -> CapturedPipe {
    let (tx, rx) = std::sync::mpsc::channel();
    let data = Arc::new(Mutex::new(Vec::new()));
    let output = Arc::downgrade(&data);
    std::thread::spawn(move || {
        let mut buf = [0; 16384];
        let result = loop {
            match pipe.read(&mut buf) {
                Ok(0) => break Ok(()),
                Ok(n) => {
                    let Some(out) = output.upgrade() else { return };
                    out.lock().unwrap_or_else(|e| e.into_inner()).extend_from_slice(&buf[..n]);
                }
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                Err(e) => break Err(e),
            }
        };
        let _ = tx.send(result);
    });
    (data, rx)
}

/// Runs `cmd` with captured output. When `timeout` is `Some`, kills the child
/// if it exceeds the limit (used for read-only queries so mutating commands
/// like `add`/`commit`/`checkout` are never aborted mid-write).
pub fn run_git_output(mut cmd: std::process::Command, timeout: Option<Duration>) -> Result<std::process::Output, String> {
    cmd.stdout(Stdio::piped()).stderr(Stdio::piped());
    let mut child = cmd
        .spawn()
        .map_err(|e| trf("git не найден: {}", &[&crate::i18n::say(&e)]))?;
    let stdout_rx = child.stdout.take().map(capture_pipe);
    let stderr_rx = child.stderr.take().map(capture_pipe);
    let started = Instant::now();
    let mut poll = Duration::from_millis(1);
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break Some(status),
            Ok(None) if timeout.is_some_and(|t| started.elapsed() >= t) => {
                let _ = child.kill();
                let _ = child.wait();
                break None;
            }
            Ok(None) => {
                std::thread::sleep(poll);
                poll = (poll * 2).min(Duration::from_millis(10));
            }
            Err(e) => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(format!("{}: {e}", tr("Ошибка")));
            }
        }
    };
    let Some(status) = status else {
        return Err(tr("Команда git превысила время ожидания и была остановлена").to_string());
    };
    // Bound pipe drain too: a background hook child may have inherited stdout/stderr.
    // When git itself exited with success, never turn a lingering hook pipe into a timeout error.
    let recv_pipe = |pipe: Option<CapturedPipe>| -> Result<Vec<u8>, String> {
        let Some((bytes, done)) = pipe else { return Ok(Vec::new()) };
        let left = match timeout {
            Some(t) => t.saturating_sub(started.elapsed()).max(Duration::from_millis(200)),
            None => Duration::from_secs(2),
        };
        match done.recv_timeout(left) {
            Ok(Ok(())) => {}
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) if status.success() => {}
            Ok(Err(e)) => return Err(e.to_string()),
            _ => return Err(tr("Команда git превысила время ожидания и была остановлена").to_string()),
        }
        Ok(std::mem::take(&mut *bytes.lock().unwrap_or_else(|e| e.into_inner())))
    };
    let stdout = recv_pipe(stdout_rx)?;
    let stderr = recv_pipe(stderr_rx)?;
    Ok(std::process::Output { status, stdout, stderr })
}

fn git_output_error(out: &std::process::Output) -> String {
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    if stderr.trim().is_empty() { stdout.into_owned() } else { stderr.into_owned() }
}

pub fn git_run(dir: &Path, args: &[&str], read_only: bool) -> Result<String, String> {
    git_run_prepared(dir, args, read_only, |_| {})
}

/// `prepare` changes the command before it runs: the program uses it to let
/// git ask for a password.
pub fn git_run_prepared(
    dir: &Path,
    args: &[&str],
    read_only: bool,
    prepare: impl FnOnce(&mut std::process::Command),
) -> Result<String, String> {
    // A repo whose own config can run programs (filters, sshCommand, includes)
    // gets no git at all, even from the panel, until the user trusts it.
    if !crate::gitcmd::auto_query_allowed(dir) {
        return Err(tr("Репозиторий не доверенный: его настройки могут запускать программы. Нажмите «Доверять этому репозиторию».").to_string());
    }
    let mut cmd = crate::gitcmd::git(dir);
    prepare(&mut cmd);
    if read_only {
        cmd.arg("--no-optional-locks");
    }
    cmd.args(args);
    let out = run_git_output(cmd, read_only.then(|| git_timeout(args)))?;
    let stdout = String::from_utf8_lossy(&out.stdout).into_owned();
    let stderr = String::from_utf8_lossy(&out.stderr).into_owned();
    if out.status.success() {
        Ok(if stdout.trim().is_empty() { stderr } else { stdout })
    } else {
        Err(git_output_error(&out))
    }
}

fn git_read_bytes(dir: &Path, args: &[&str]) -> Result<Vec<u8>, String> {
    if !crate::gitcmd::auto_query_allowed(dir) {
        return Err(tr("Репозиторий не доверенный: его настройки могут запускать программы. Нажмите «Доверять этому репозиторию».").to_string());
    }
    let mut cmd = crate::gitcmd::git(dir);
    cmd.arg("--no-optional-locks").args(args);
    let out = run_git_output(cmd, Some(git_timeout(args)))?;
    if out.status.success() { Ok(out.stdout) } else { Err(git_output_error(&out)) }
}

/// Parses `git status --porcelain=v1 -z -uall` output into (staged, unstaged).
/// Refuse the listing if its paths cannot be represented by the panel's
/// string-based diff and staging APIs. A lossy path may name a different file.
pub fn parse_porcelain_z(bytes: &[u8]) -> Result<(Vec<FileChange>, Vec<FileChange>), String> {
    let mut staged = Vec::new();
    let mut unstaged = Vec::new();
    let mut fields = bytes.split(|b| *b == 0);
    while let Some(rec) = fields.next() {
        if rec.len() < 4 {
            continue;
        }
        let x = rec[0] as char;
        let y = rec[1] as char;
        let path = std::str::from_utf8(&rec[3..]).map_err(|_| tr("путь не в UTF-8").to_string())?.to_owned();
        if matches!(x, 'R' | 'C') || matches!(y, 'R' | 'C') {
            fields.next(); // consume original path
        }
        if x == '?' && y == '?' {
            unstaged.push(FileChange { status: '?', path, untracked: true });
            continue;
        }
        if x == '!' && y == '!' {
            continue;
        }
        // In conflict: listed apart, since adding it would call it resolved.
        if x == 'U' || y == 'U' || (x == y && matches!(x, 'A' | 'D')) {
            continue;
        }
        if x != ' ' && x != '?' {
            staged.push(FileChange { status: x, path: path.clone(), untracked: false });
        }
        if y != ' ' {
            unstaged.push(FileChange { status: y, path, untracked: false });
        }
    }
    Ok((staged, unstaged))
}

pub fn inspect_repo(dir: &Path) -> Result<Option<RepoSummary>, String> {
    if !dir.ancestors().any(|a| a.join(".git").exists()) {
        return Ok(None);
    }
    let root = match git_read_bytes(dir, &["rev-parse", "--show-toplevel"]) {
        Ok(raw) => {
            let path = std::str::from_utf8(&raw).map_err(|_| tr("путь не в UTF-8").to_string())?;
            PathBuf::from(path.strip_suffix('\n').unwrap_or(path))
        }
        Err(e) if crate::gitcmd::auto_query_allowed(dir) && e == tr("Команда git превысила время ожидания и была остановлена") => {
            return Err(e);
        }
        Err(_) => dir.to_path_buf(),
    };
    let branch = git_run(&root, &["rev-parse", "--abbrev-ref", "HEAD"], true)
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "HEAD".into());

    let mut ahead = 0u32;
    let mut behind = 0u32;
    if branch != "HEAD"
        && let Ok(ab) = git_run(&root, &["rev-list", "--left-right", "--count", "@{u}...HEAD"], true)
    {
        let mut parts = ab.split_whitespace();
        behind = parts.next().and_then(|s| s.parse().ok()).unwrap_or(0);
        ahead = parts.next().and_then(|s| s.parse().ok()).unwrap_or(0);
    }

    // A failing `git status` is an error, never an empty ("clean") listing.
    // An untrusted repository is still summarised so the trust banner shows.
    let trusted = crate::gitcmd::auto_query_allowed(&root);
    let (staged, unstaged) = if trusted {
        let raw = git_read_bytes(&root, &["status", "--porcelain=v1", "-z", "-uall", crate::gitcmd::IGNORE_SUBMODULES])?;
        parse_porcelain_z(&raw)?
    } else {
        (Vec::new(), Vec::new())
    };
    let dirty = staged.len() + unstaged.len();

    let branches = git_run(
        &root,
        &["branch", "--format=%(HEAD)%09%(refname:short)%09%(upstream:short)"],
        true,
    )
    .map(|s| {
        s.lines()
            .filter_map(|l| {
                let mut p = l.split('\t');
                let head = p.next()?.trim() == "*";
                let name = p.next()?.trim().to_string();
                // Made by hand: git would take such a name for an option.
                if name.is_empty() || name.starts_with('-') {
                    return None;
                }
                let upstream = p.next().unwrap_or_default().trim().to_string();
                Some(BranchEntry { name, current: head, upstream })
            })
            .collect::<Vec<_>>()
    })
    .unwrap_or_default();

    let remotes = git_run(&root, &["branch", "-r", "--format=%(refname:short)"], true)
        .map(|s| {
            s.lines()
                .map(str::trim)
                .filter(|l| !l.is_empty() && !l.starts_with('-') && !l.ends_with("/HEAD"))
                .map(String::from)
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();

    let stash_count = git_run(&root, &["stash", "list"], true)
        .map(|s| s.lines().filter(|l| !l.trim().is_empty()).count())
        .unwrap_or(0);

    let remote_url = git_run(&root, &["remote", "get-url", "origin"], true)
        .ok()
        .or_else(|| {
            let first = git_run(&root, &["remote"], true)
                .ok()
                .and_then(|s| s.lines().next().map(|l| l.trim().to_string()))?;
            git_run(&root, &["remote", "get-url", &first], true).ok()
        })
        .and_then(|raw| normalize_remote_url(&raw));

    Ok(Some(RepoSummary {
        root,
        branch,
        ahead,
        behind,
        dirty,
        staged,
        unstaged,
        branches,
        remotes,
        stash_count,
        remote_url,
    }))
}

/// The patch that adds a file git does not know yet.
pub fn new_file_patch(root: &Path, path: &str) -> Result<git_data::Patch, String> {
    const SHOWN: usize = 512 * 1024;
    let mut data = Vec::new();
    use std::io::Read as _;
    let meta = std::fs::symlink_metadata(root.join(path)).map_err(|e| crate::i18n::say(&e))?;
    if !meta.is_file() {
        return Ok(git_data::Patch::default());
    }
    std::fs::File::open(root.join(path))
        .and_then(|f| f.take(SHOWN as u64 + 1).read_to_end(&mut data))
        .map_err(|e| trf("Ошибка чтения: {}", &[&crate::i18n::say(&e)]))?;
    if data.is_empty() {
        return Ok(git_data::Patch::default());
    }
    if data[..data.len().min(8192)].contains(&0) {
        return Err(tr("(бинарный файл)").into());
    }
    let cut = data.len() > SHOWN;
    data.truncate(SHOWN);
    let text = String::from_utf8_lossy(&data);
    let lines: Vec<&str> = text.split_inclusive('\n').collect();
    let mut patch = format!("--- /dev/null\n+++ b/{path}\n@@ -0,0 +1,{} @@\n", lines.len());
    for line in &lines {
        patch.push('+');
        patch.push_str(line);
    }
    if !text.ends_with('\n') {
        patch.push_str("\n\\ No newline at end of file\n");
    }
    Ok(git_data::Patch { data: patch.into_bytes(), cut })
}

#[cfg(test)]
#[path = "repo_tests.rs"]
mod tests;
