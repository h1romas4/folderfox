//! Terminal, links, shortcuts, sharing and shell verbs.

use super::*;

/// Opens a terminal in `dir`. `custom` is the user's command from settings:
/// "{dir}" is replaced by the folder, otherwise the folder is appended.
/// Windows: Windows Terminal, else cmd; Linux: $TERMINAL and the usual terminals.
pub fn open_terminal(dir: &Path, custom: Option<&str>) -> Result<(), String> {
    #[cfg(target_os = "macos")]
    if let Some(custom) = custom.map(str::trim).filter(|c| !c.is_empty()) {
        let parts = split_command(custom);
        if parts.first().map(String::as_str) == Some(crate::macos::OPEN)
            && matches!(parts.get(1).map(String::as_str), Some("-a" | "-b"))
            && let Some(app_arg) = parts.get(2)
            && (parts.len() == 3 || (parts.len() == 4 && parts[3] == "{dir}"))
        {
            return crate::macos::open(&[&parts[1], app_arg], &[dir.to_owned()]);
        }
    }
    use std::process::Command;
    #[cfg(not(windows))]
    use std::process::Stdio;
    let spawn = |mut c: Command| -> bool {
        c.current_dir(dir);
        // Null stdio only on unix: a console program on Windows (cmd /K) exits without a stdin.
        #[cfg(not(windows))]
        c.stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null());
        match c.spawn() {
            Ok(mut child) => {
                // Reap the child so it does not stay a zombie.
                std::thread::spawn(move || {
                    let _ = child.wait();
                });
                true
            }
            Err(_) => false,
        }
    };
    if let Some(preset) = custom.and_then(|c| c.strip_prefix("preset:")) {
        // Programs that take the folder from where they are started.
        let mut c = Command::new(preset);
        if preset.to_ascii_lowercase().starts_with("powershell") || preset.to_ascii_lowercase().starts_with("pwsh") {
            c.arg("-NoExit");
        }
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt as _;
            c.creation_flags(0x0000_0010); // CREATE_NEW_CONSOLE
        }
        return if spawn(c) { Ok(()) } else { Err(crate::i18n::trf("не удалось запустить: {}", &[&preset])) };
    }
    if let Some(custom) = custom.map(str::trim).filter(|c| !c.is_empty()) {
        let parts = split_command(custom);
        let dir_s = dir.to_string_lossy().into_owned();
        let has_placeholder = parts.iter().any(|p| p.contains("{dir}"));
        let mut args: Vec<String> = parts.iter().map(|p| p.replace("{dir}", &dir_s)).collect();
        if args.is_empty() {
            return Err(tr("пустая команда терминала").into());
        }
        if !has_placeholder {
            args.push(dir_s);
        }
        let mut c = Command::new(&args[0]);
        c.args(&args[1..]);
        return if spawn(c) {
            Ok(())
        } else {
            Err(crate::i18n::trf("не удалось запустить: {}", &[&args[0]]))
        };
    }
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt as _;
        let mut wt = Command::new("wt.exe");
        wt.arg("-d").arg(dir);
        if spawn(wt) {
            return Ok(());
        }
        let mut cmd = Command::new("cmd.exe");
        cmd.arg("/K").creation_flags(0x0000_0010); // CREATE_NEW_CONSOLE
        if spawn(cmd) { Ok(()) } else { Err(tr("не удалось запустить терминал").into()) }
    }
    #[cfg(target_os = "macos")]
    {
        crate::macos::open_in_terminal(dir)
    }
    #[cfg(all(not(windows), not(target_os = "macos")))]
    {
        let dir_s = dir.to_string_lossy().into_owned();
        let mut candidates: Vec<(String, Vec<String>)> = Vec::new();
        if let Some(t) = std::env::var("TERMINAL").ok().filter(|t| !t.trim().is_empty()) {
            candidates.push((t, vec![]));
        }
        let with = |name: &str, args: &[&str]| {
            let mut v: Vec<String> = args.iter().map(|a| a.to_string()).collect();
            if !args.is_empty() {
                v.push(dir_s.clone());
            }
            (name.to_string(), v)
        };
        candidates.push(with("kitty", &["--directory"]));
        candidates.push(with("foot", &["--working-directory"]));
        candidates.push(with("alacritty", &["--working-directory"]));
        candidates.push(with("wezterm", &["start", "--cwd"]));
        candidates.push(with("ghostty", &["--working-directory"]));
        candidates.push(with("rio", &["--working-dir"]));
        candidates.push(with("konsole", &["--workdir"]));
        candidates.push(with("kgx", &["--working-directory"]));
        candidates.push(with("gnome-terminal", &["--working-directory"]));
        candidates.push(with("ptyxis", &["--new-window", "--working-directory"]));
        candidates.push(with("xfce4-terminal", &["--working-directory"]));
        candidates.push(with("tilix", &["--working-directory"]));
        candidates.push(with("terminator", &["--working-directory"]));
        candidates.push(with("mate-terminal", &["--working-directory"]));
        candidates.push(with("lxterminal", &["--working-directory"]));
        for t in ["x-terminal-emulator", "xterm"] {
            candidates.push((t.into(), vec![]));
        }
        for (term, args) in candidates {
            let mut c = Command::new(&term);
            c.args(&args);
            if spawn(c) {
                return Ok(());
            }
        }
        Err(tr("не найден терминал (задайте его в настройках или $TERMINAL)").into())
    }
}

/// Splits a command line on spaces, honouring double quotes.
pub fn split_command(s: &str) -> Vec<String> {
    let (mut out, mut cur, mut quoted, mut any) = (Vec::new(), String::new(), false, false);
    for ch in s.chars() {
        match ch {
            '"' => {
                quoted = !quoted;
                any = true;
            }
            c if c.is_whitespace() && !quoted => {
                if any || !cur.is_empty() {
                    out.push(std::mem::take(&mut cur));
                    any = false;
                }
            }
            c => cur.push(c),
        }
    }
    if any || !cur.is_empty() {
        out.push(cur);
    }
    out
}

// ---------------------------------------------------------------------- links

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
pub enum LinkKind {
    Symbolic,
    Hard,
    Reflink,
}

/// Link kinds that can be made for these sources in `dest_dir` (hard links
/// and reflinks need the same filesystem and plain files; reflinks also a
/// filesystem that supports them; Windows: symbolic and hard only).
pub fn link_kinds(sources: &[PathBuf], dest_dir: &Path) -> Vec<LinkKind> {
    let mut kinds = vec![LinkKind::Symbolic];
    if sources.is_empty() || !crate::location::Location::parse(dest_dir).is_on_disk() {
        return Vec::new();
    }
    let all_files = sources
        .iter()
        .all(|s| std::fs::symlink_metadata(s).is_ok_and(|m| m.file_type().is_file()));
    if all_files && sources.iter().all(|s| same_device(s, dest_dir)) {
        kinds.push(LinkKind::Hard);
        #[cfg(target_os = "linux")]
        if reflink_fs(dest_dir) {
            kinds.push(LinkKind::Reflink);
        }
    }
    kinds
}

#[cfg(unix)]
fn same_device(a: &Path, b: &Path) -> bool {
    use std::os::unix::fs::MetadataExt;
    match (std::fs::metadata(a), std::fs::metadata(b)) {
        (Ok(a), Ok(b)) => a.dev() == b.dev(),
        _ => false,
    }
}

#[cfg(windows)]
fn same_device(a: &Path, b: &Path) -> bool {
    let root = |p: &Path| p.components().next().map(|c| c.as_os_str().to_string_lossy().to_lowercase());
    root(a).is_some() && root(a) == root(b)
}

/// True when the filesystem at `dir` supports FICLONE (btrfs, xfs, ...).
#[cfg(target_os = "linux")]
fn reflink_fs(dir: &Path) -> bool {
    use std::os::unix::ffi::OsStrExt;
    let Ok(c) = std::ffi::CString::new(dir.as_os_str().as_bytes()) else { return false };
    let mut st: libc::statfs = unsafe { std::mem::zeroed() };
    if unsafe { libc::statfs(c.as_ptr(), &mut st) } != 0 {
        return false;
    }
    const BTRFS: u32 = 0x9123683E;
    const XFS: u32 = 0x58465342;
    const BCACHEFS: u32 = 0xCA451A4E;
    const OCFS2: u32 = 0x7461636f;
    let t = st.f_type as u32;
    t == BTRFS || t == XFS || t == BCACHEFS || t == OCFS2
}

/// Creates a link to every source in `dest_dir`, named like the source, or
/// "name (ссылка)" / "name (ссылка 2)" when that is taken.
pub fn make_links(
    kind: LinkKind,
    sources: Vec<PathBuf>,
    dest_dir: PathBuf,
) -> futures::channel::oneshot::Receiver<Result<(), String>> {
    let (tx, rx) = futures::channel::oneshot::channel();
    std::thread::spawn(move || {
        let _ = tx.send(make_links_sync(kind, &sources, &dest_dir));
    });
    rx
}

fn link_target(dest: &Path, name: &std::ffi::OsStr) -> PathBuf {
    let first = dest.join(name);
    if std::fs::symlink_metadata(&first).is_err() {
        return first;
    }
    let name = name.to_string_lossy();
    let (stem, ext) = match name.rfind('.') {
        Some(i) if i > 0 => (&name[..i], &name[i..]),
        _ => (&name[..], ""),
    };
    (1..)
        .map(|n| {
            let word = tr("ссылка");
            let suffix = if n == 1 { format!(" ({word})") } else { format!(" ({word} {n})") };
            dest.join(format!("{stem}{suffix}{ext}"))
        })
        .find(|p| std::fs::symlink_metadata(p).is_err())
        .unwrap()
}

fn make_links_sync(kind: LinkKind, sources: &[PathBuf], dest_dir: &Path) -> Result<(), String> {
    if !crate::location::Location::parse(dest_dir).is_on_disk() {
        return Err(tr("сюда нельзя создать ссылку: это не папка").into());
    }
    for src in sources {
        let name = src.file_name().ok_or_else(|| tr("неверное имя").to_string())?;
        let target = link_target(dest_dir, name);
        let abs = if src.is_absolute() { src.clone() } else { std::env::current_dir().map(|c| c.join(src)).unwrap_or(src.clone()) };
        let res: std::io::Result<()> = match kind {
            LinkKind::Symbolic => symlink(&abs, &target),
            LinkKind::Hard => std::fs::hard_link(&abs, &target),
            LinkKind::Reflink => reflink(&abs, &target),
        };
        res.map_err(|e| format!("{}: {e}", src.display()))?;
    }
    Ok(())
}

#[cfg(unix)]
fn symlink(src: &Path, dst: &Path) -> std::io::Result<()> {
    std::os::unix::fs::symlink(src, dst)
}

#[cfg(windows)]
fn symlink(src: &Path, dst: &Path) -> std::io::Result<()> {
    if src.is_dir() {
        std::os::windows::fs::symlink_dir(src, dst)
    } else {
        std::os::windows::fs::symlink_file(src, dst)
    }
}

#[cfg(target_os = "linux")]
fn reflink(src: &Path, dst: &Path) -> std::io::Result<()> {
    use std::os::unix::io::AsRawFd;
    let from = std::fs::File::open(src)?;
    let to = std::fs::OpenOptions::new().write(true).create_new(true).open(dst)?;
    // FICLONE = _IOW(0x94, 9, int)
    const FICLONE: libc::c_ulong = 0x4004_9409;
    let rc = unsafe { libc::ioctl(to.as_raw_fd(), FICLONE as _, from.as_raw_fd()) };
    if rc != 0 {
        let err = std::io::Error::last_os_error();
        drop(to);
        let _ = std::fs::remove_file(dst);
        return Err(err);
    }
    if let Ok(m) = std::fs::metadata(src) {
        let _ = std::fs::set_permissions(dst, m.permissions());
    }
    Ok(())
}

#[cfg(not(target_os = "linux"))]
fn reflink(_: &Path, _: &Path) -> std::io::Result<()> {
    Err(std::io::Error::other("reflink is not supported here"))
}

/// Target of a `.lnk` shortcut, if it can be resolved.
pub fn resolve_shortcut(path: &Path) -> Option<PathBuf> {
    imp::resolve_shortcut(path)
}

/// The share window of Windows for one file.
pub fn share(files: &[PathBuf]) -> Result<(), String> {
    match files {
        [one] if one.is_file() => shell_verb(one, "Windows.ModernShare"),
        _ => Err(tr("Окно Windows принимает один файл за раз").to_string()),
    }
}

/// Runs a context menu verb of the shell on `path` ("runas" = run as
/// administrator, "pintostartscreen" = pin to Start). Windows only; blocks
/// until the shell took the request (a UAC prompt is shown by the system).
pub fn shell_verb(path: &Path, verb: &str) -> Result<(), String> {
    imp::shell_verb(path, verb)
}

/// What "Open file location" goes to: the target of a shortcut or link,
/// otherwise the item itself. Returns the folder to open and the name to select.
pub fn location_of(path: &Path) -> Option<(PathBuf, String)> {
    let is_lnk = path.extension().is_some_and(|e| e.eq_ignore_ascii_case("lnk"));
    let target = if cfg!(windows) && is_lnk {
        resolve_shortcut(path)?
    } else if std::fs::symlink_metadata(path).is_ok_and(|m| m.file_type().is_symlink()) {
        let t = std::fs::read_link(path).ok()?;
        if t.is_absolute() { t } else { path.parent()?.join(t) }
    } else {
        path.to_path_buf()
    };
    let parent = target.parent()?.to_path_buf();
    let name = target.file_name()?.to_string_lossy().into_owned();
    Some((parent, name))
}
