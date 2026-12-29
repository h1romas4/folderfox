//! Programs the downloader fetches when it first needs them: yt-dlp,
//! gallery-dl, Deno (yt-dlp runs YouTube's scripts in it) and aria2.
//! Everything comes from the projects' own releases and is checked against
//! the SHA-256 published there, aria2 against a fixed one.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use sha2::Digest as _;

use crate::common::*;
use crate::http;

const MAX: u64 = 200 << 20;
/// Sites change often, so these two are kept fresh.
const CHECK_EVERY: Duration = Duration::from_secs(2 * 24 * 3600);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Tool {
    YtDlp,
    GalleryDl,
    Deno,
    Aria2,
}

#[derive(Default, Serialize, Deserialize)]
struct Stamp {
    version: String,
    /// SHA-256 of the program itself: one changed on disk is fetched again.
    #[serde(default)]
    sha256: String,
    checked: u64,
}

/// What to download: link, SHA-256 and the file inside when it is a zip.
struct Source {
    version: String,
    url: String,
    sha256: String,
    inside: Option<&'static str>,
}

impl Tool {
    pub fn name(self) -> &'static str {
        match self {
            Tool::YtDlp => "yt-dlp",
            Tool::GalleryDl => "gallery-dl",
            Tool::Deno => "deno",
            Tool::Aria2 => "aria2c",
        }
    }

    fn file(self) -> String {
        format!("{}{}", self.name(), std::env::consts::EXE_SUFFIX)
    }

    fn find_source(self, client: &ureq::Agent, ctl: &Ctl) -> Result<Source, Stop> {
        if !can_auto_download(std::env::consts::OS, std::env::consts::ARCH, self) {
            return Err(missing_manual_tool_error(self));
        }
        let windows = cfg!(windows);
        match self {
            Tool::YtDlp => github(client, ctl, "yt-dlp/yt-dlp", if windows { "yt-dlp.exe" } else { "yt-dlp_linux" }, None),
            Tool::Deno if windows => {
                github(client, ctl, "denoland/deno", "deno-x86_64-pc-windows-msvc.zip", Some("deno.exe"))
            }
            Tool::Deno => github(client, ctl, "denoland/deno", "deno-x86_64-unknown-linux-gnu.zip", Some("deno")),
            Tool::GalleryDl => {
                let repo = "https://codeberg.org/api/v1/repos/mikf/gallery-dl/releases/latest";
                let release = json(client, ctl, repo)?;
                let version = release["tag_name"].as_str().unwrap_or("").to_string();
                if version.is_empty() || !version.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b'_')) {
                    return failed("gallery-dl: bad version");
                }
                let file = if windows { "gallery-dl.exe" } else { "gallery-dl.bin" };
                let base = format!("https://codeberg.org/mikf/gallery-dl/releases/download/{version}");
                let sums = http::fetch(client, &format!("{base}/SHA256SUMS"), 64 * 1024, ctl, &|_| {})?;
                let sha256 = sum_of(&String::from_utf8_lossy(&sums), file).ok_or(Stop::Failed("no checksum".into()))?;
                Ok(Source { version, url: format!("{base}/{file}"), sha256, inside: None })
            }
            Tool::Aria2 => Ok(Source {
                version: "1.37.0".into(),
                url: "https://github.com/aria2/aria2/releases/download/release-1.37.0/aria2-1.37.0-win-64bit-build1.zip".into(),
                sha256: "67d015301eef0b612191212d564c5bb0a14b5b9c4796b76454276a4d28d9b288".into(),
                inside: Some("aria2c.exe"),
            }),
        }
    }
}

/// The sum of `file` in a "sha256  name" list.
fn sum_of(list: &str, file: &str) -> Option<String> {
    list.lines().find_map(|l| {
        let (sum, name) = l.split_once(char::is_whitespace)?;
        (name.trim().trim_start_matches('*') == file && sum.len() == 64).then(|| sum.to_lowercase())
    })
}

fn json(client: &ureq::Agent, ctl: &Ctl, url: &str) -> Result<serde_json::Value, Stop> {
    let text = http::fetch(client, url, 4 << 20, ctl, &|_| {})?;
    serde_json::from_slice(&text).map_err(|e| Stop::Failed(e.to_string()))
}

fn github(
    client: &ureq::Agent,
    ctl: &Ctl,
    repo: &str,
    file: &str,
    inside: Option<&'static str>,
) -> Result<Source, Stop> {
    let release = json(client, ctl, &format!("https://api.github.com/repos/{repo}/releases/latest"))?;
    let assets = release["assets"].as_array().cloned().unwrap_or_default();
    let asset = assets.iter().find(|a| a["name"] == file);
    let digest = asset.and_then(|a| a["digest"].as_str()).and_then(|d| d.strip_prefix("sha256:"));
    let url = asset.and_then(|a| a["browser_download_url"].as_str());
    let (Some(url), Some(digest)) = (url, digest) else {
        return failed(format!("{repo}: {}", t("no file with a checksum in the release", "в выпуске нет файла с контрольной суммой")));
    };
    if !url.starts_with(&format!("https://github.com/{repo}/releases/download/")) {
        return failed("unexpected address in the release");
    }
    let version = release["tag_name"].as_str().unwrap_or("").to_string();
    Ok(Source { version, url: url.into(), sha256: digest.to_lowercase(), inside })
}

fn now() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs())
}

/// Whether the pinned release assets below match `(os, arch, tool)`.
/// Every pinned download is x86_64-only; macOS and ARM64 platforms must use
/// a system-installed binary instead of downloading a foreign-architecture one.
fn can_auto_download(os: &str, arch: &str, tool: Tool) -> bool {
    match (os, arch, tool) {
        ("windows", "x86_64", _) => true,
        ("linux", "x86_64", Tool::YtDlp | Tool::GalleryDl | Tool::Deno) => true,
        _ => false,
    }
}

fn missing_manual_tool_error(tool: Tool) -> Stop {
    if cfg!(target_os = "macos") {
        return Stop::Failed(format!("{} is required on PATH on macOS", tool.name()));
    }
    if tool == Tool::Aria2 && !cfg!(windows) {
        let text = t(
            "torrents and FTP need aria2: install the aria2 package",
            "для торрентов и FTP нужен aria2: установите пакет aria2",
        );
        return Stop::Failed(text.into());
    }
    Stop::Failed(format!(
        "{} ({}-{}): {}",
        tool.name(),
        std::env::consts::OS,
        std::env::consts::ARCH,
        t(
            "no automatic download for this architecture; install it on PATH",
            "для этой архитектуры нет автоскачивания; установите программу в PATH",
        )
    ))
}

fn search_dirs(path_env: Option<&std::ffi::OsStr>, include_macos_defaults: bool) -> Vec<PathBuf> {
    let mut dirs: Vec<PathBuf> = path_env
        .map(|p| std::env::split_paths(p).filter(|d| d.is_absolute()).collect())
        .unwrap_or_default();
    if include_macos_defaults {
        for extra in ["/opt/homebrew/bin", "/usr/local/bin"] {
            let p = PathBuf::from(extra);
            if !dirs.contains(&p) {
                dirs.push(p);
            }
        }
    }
    dirs
}

/// Full path of a program in PATH (plus Homebrew prefixes on macOS, where GUI
/// apps inherit a minimal PATH without `/opt/homebrew/bin` or `/usr/local/bin`).
pub fn in_path(name: &str) -> Option<PathBuf> {
    let file = format!("{name}{}", std::env::consts::EXE_SUFFIX);
    let path = std::env::var_os("PATH");
    search_dirs(path.as_deref(), cfg!(target_os = "macos"))
        .into_iter()
        .map(|d| d.join(&file))
        .find(|p| {
            if !p.is_file() {
                return false;
            }
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt as _;
                std::fs::metadata(p).is_ok_and(|m| m.permissions().mode() & 0o111 != 0)
            }
            #[cfg(not(unix))]
            {
                true
            }
        })
}

/// Path of a tool, downloading or refreshing it first. `fresh`: look for a
/// new version even if that was done lately.
pub fn ensure(
    tool: Tool,
    dir: &Path,
    client: &ureq::Agent,
    fresh: bool,
    ctl: &Ctl,
    report: Report,
) -> Result<PathBuf, Stop> {
    if !can_auto_download(std::env::consts::OS, std::env::consts::ARCH, tool) {
        return in_path(tool.name()).ok_or_else(|| missing_manual_tool_error(tool));
    }
    // Two downloads may want the same tool at once.
    static ONE: std::sync::Mutex<()> = std::sync::Mutex::new(());
    let _one = lock(&ONE);
    let (path, stamp_file) = (dir.join(tool.file()), dir.join(format!("{}.json", tool.name())));
    let stamp: Stamp = std::fs::read(&stamp_file).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default();
    let have = !stamp.version.is_empty() && file_sum(&path).is_some_and(|sum| sum == stamp.sha256);
    let recent = now().saturating_sub(stamp.checked) < CHECK_EVERY.as_secs();
    let updates = matches!(tool, Tool::YtDlp | Tool::GalleryDl);
    if have && !fresh && (recent || !updates) {
        return Ok(path);
    }
    let note = format!("{} {}…", t("getting", "скачивается"), tool.name());
    let told = |p: Progress| report(Progress { note: note.clone(), title: String::new(), ..p });
    match refresh(tool, &path, &stamp, have, client, ctl, &told) {
        Ok((version, sha256)) => {
            let json = serde_json::to_vec(&Stamp { version, sha256, checked: now() }).unwrap_or_default();
            write_private(&stamp_file, &json)?;
            Ok(path)
        }
        // The one at hand still works when the check does not.
        Err(Stop::Failed(_)) if have && !fresh => Ok(path),
        Err(stop) => Err(stop),
    }
}

fn file_sum(path: &Path) -> Option<String> {
    let (mut file, mut hash, mut buf) = (std::fs::File::open(path).ok()?, sha2::Sha256::new(), vec![0; 128 * 1024]);
    loop {
        match std::io::Read::read(&mut file, &mut buf) {
            Ok(0) => break,
            Ok(n) => hash.update(&buf[..n]),
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
            Err(_) => return None,
        }
    }
    Some(hash.finalize().iter().map(|b| format!("{b:02x}")).collect())
}

fn refresh(
    tool: Tool,
    path: &Path,
    stamp: &Stamp,
    have: bool,
    client: &ureq::Agent,
    ctl: &Ctl,
    report: Report,
) -> Result<(String, String), Stop> {
    let source = tool.find_source(client, ctl)?;
    if have && source.version == stamp.version {
        return Ok((source.version, stamp.sha256.clone()));
    }
    report(Progress::default());
    let data = http::fetch(client, &source.url, MAX, ctl, report)?;
    let sum: String = sha2::Sha256::digest(&data).iter().map(|b| format!("{b:02x}")).collect();
    if sum != source.sha256 {
        return failed(format!("{}: {}", tool.name(), t("the checksum does not match", "контрольная сумма не совпала")));
    }
    let data = match source.inside {
        Some(file) => from_zip(&data, file)?,
        None => data,
    };
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let sum = sha2::Sha256::digest(&data).iter().map(|b| format!("{b:02x}")).collect();
    let new = path.with_extension("new");
    std::fs::write(&new, &data)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        std::fs::set_permissions(&new, std::fs::Permissions::from_mode(0o755))?;
    }
    if let Err(e) = std::fs::rename(&new, path) {
        // Windows does not replace a running program: the next time then.
        let _ = std::fs::remove_file(&new);
        return Err(e.into());
    }
    Ok((source.version, sum))
}

fn from_zip(data: &[u8], file: &str) -> Result<Vec<u8>, Stop> {
    use std::io::Read as _;
    let mut zip = zip::ZipArchive::new(std::io::Cursor::new(data)).map_err(|e| Stop::Failed(e.to_string()))?;
    for i in 0..zip.len() {
        let f = zip.by_index(i).map_err(|e| Stop::Failed(e.to_string()))?;
        if f.is_file() && f.name().is_ok_and(|n| n.rsplit('/').next() == Some(file)) {
            let mut out = Vec::new();
            f.take(MAX * 2).read_to_end(&mut out)?;
            return Ok(out);
        }
    }
    failed(format!("{file} is not in the archive"))
}

/// A command without a console window, in a process group of its own.
pub fn command(program: &Path) -> Command {
    let mut cmd = Command::new(program);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt as _;
        cmd.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
    }
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt as _;
        cmd.process_group(0);
    }
    cmd
}

/// Ends a program with everything it started: yt-dlp and gallery-dl unpack
/// themselves and work in a second process.
/// The caller must not have reaped the child: its PID pins the group ID
/// even if the group leader has exited while its helpers are still running.
pub fn end(child: &mut std::process::Child) {
    #[cfg(unix)]
    {
        unsafe extern "C" {
            fn killpg(pgrp: std::ffi::c_int, sig: std::ffi::c_int) -> std::ffi::c_int;
        }
        const SIGTERM: i32 = 15;
        const SIGKILL: i32 = 9;
        if let Ok(group) = i32::try_from(child.id())
            && group > 1
        {
            // SAFETY: command() created this group. Do not try_wait between
            // signals: reaping the leader can allow its PID to be reused.
            if unsafe { killpg(group, SIGTERM) } == 0 {
                std::thread::sleep(Duration::from_secs(1));
            }
            // SAFETY: the same unreaped child still owns the group ID.
            unsafe { killpg(group, SIGKILL) };
        }
    }
    #[cfg(windows)]
    {
        use std::process::Stdio;
        if matches!(child.try_wait(), Ok(Some(_))) {
            return;
        }
        let mut kill = command(&system32("taskkill.exe"));
        kill.args(["/T", "/F", "/PID", &child.id().to_string()]);
        let _ = kill.stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).status();
        for _ in 0..20 {
            if matches!(child.try_wait(), Ok(Some(_))) {
                return;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
    }
    let _ = child.kill();
    let _ = child.wait();
}

#[cfg(windows)]
pub fn system32(file: &str) -> PathBuf {
    let root = std::env::var_os("SystemRoot").map_or_else(|| PathBuf::from(r"C:\Windows"), PathBuf::from);
    root.join("System32").join(file)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(target_os = "macos")]
    #[test]
    fn macos_never_refreshes_from_foreign_downloads() {
        let client = http::client("").unwrap();
        let dir = std::env::temp_dir().join(format!("folderfox-path-only-{}", std::process::id()));
        for tool in [Tool::YtDlp, Tool::GalleryDl, Tool::Deno, Tool::Aria2] {
            let found = ensure(tool, &dir, &client, true, &Ctl::default(), &|_| panic!("unexpected download"));
            match in_path(tool.name()) {
                Some(path) => assert_eq!(found.unwrap(), path),
                None => assert!(matches!(found, Err(Stop::Failed(message)) if message.contains("PATH"))),
            }
        }
    }

    #[cfg(unix)]
    #[test]
    fn cancellation_reaches_helpers_that_ignore_term() {
        use std::io::{BufRead, BufReader};
        let mut child = command(Path::new("/bin/sh"))
            .args(["-c", "(trap '' TERM; echo ready; sleep 3; echo survived) & wait"])
            .stdout(std::process::Stdio::piped())
            .spawn()
            .unwrap();
        let mut lines = BufReader::new(child.stdout.take().unwrap()).lines();
        assert_eq!(lines.next().unwrap().unwrap(), "ready");
        end(&mut child);
        assert!(lines.next().is_none());
    }

    #[test]
    fn reads_checksum_lists() {
        let (a, b) = ("a".repeat(64), "B".repeat(64));
        let list = format!("{a}  gallery-dl.bin\n{b} *gallery-dl.exe\nshort  x\n");
        assert_eq!(sum_of(&list, "gallery-dl.exe"), Some("b".repeat(64)));
        assert_eq!(sum_of(&list, "gallery-dl.bin"), Some(a));
        assert_eq!(sum_of(&list, "x"), None);
    }

    #[test]
    fn auto_download_guards_architecture_and_os() {
        for tool in [Tool::YtDlp, Tool::GalleryDl, Tool::Deno, Tool::Aria2] {
            assert!(!can_auto_download("macos", "aarch64", tool));
            assert!(!can_auto_download("macos", "x86_64", tool));
            assert!(!can_auto_download("linux", "aarch64", tool));
            assert!(!can_auto_download("windows", "aarch64", tool));
            assert!(can_auto_download("windows", "x86_64", tool));
            assert_eq!(can_auto_download("linux", "x86_64", tool), tool != Tool::Aria2);
        }
    }

    #[cfg(unix)]
    #[test]
    fn macos_search_dirs_include_homebrew_prefixes() {
        let dirs = search_dirs(Some(std::ffi::OsStr::new("/usr/bin:/bin")), true);
        assert!(dirs.contains(&PathBuf::from("/opt/homebrew/bin")));
        assert!(dirs.contains(&PathBuf::from("/usr/local/bin")));
        let empty = search_dirs(None, true);
        assert_eq!(empty, vec![PathBuf::from("/opt/homebrew/bin"), PathBuf::from("/usr/local/bin")]);
        let linux = search_dirs(Some(std::ffi::OsStr::new("/usr/bin")), false);
        assert_eq!(linux, vec![PathBuf::from("/usr/bin")]);
    }

    #[test]
    #[ignore = "downloads the real programs"]
    fn gets_the_real_tools() {
        let dir = std::env::temp_dir().join(format!("folderfox-tools-{}", std::process::id()));
        let client = http::client("").unwrap();
        for tool in [Tool::YtDlp, Tool::GalleryDl, Tool::Deno] {
            let path = ensure(tool, &dir, &client, false, &Ctl::default(), &|_| {}).unwrap();
            let out = command(&path).arg("--version").output().unwrap();
            assert!(out.status.success(), "{}", tool.name());
        }
        std::fs::remove_dir_all(dir).unwrap();
    }
}
