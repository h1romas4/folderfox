use super::imp::unique_target;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Mutex;
use std::time::{Duration, Instant};

static CLIPBOARD: Mutex<Option<(Vec<PathBuf>, bool)>> = Mutex::new(None);

// ------------------------------------------------------------ clipboard
// The system clipboard. On Linux, clipboard_set first starts the
// `folderfox --clipboard-serve` helper (src/clipboard_serve.rs), which offers
// gnome-copied-files and plain-text paths at once, like Thunar. The fallback is wl-clipboard (Wayland) or xclip (X11):
// wl-copy/xclip serve one type per call: a copy is text/uri-list, which
// every app reads; a cut is x-special/gnome-copied-files ("cut\n" + URIs),
// the only common type that carries the cut flag. CLIPBOARD is only the
// fallback when no tool works.

/// Starts `folderfox --clipboard-serve`, which owns the clipboard with every
/// target at once (gnome-copied-files, plain paths) until another
/// app copies. True once it reported that it owns the clipboard; the child
/// is then left running detached (reaped by a thread).
#[cfg(target_os = "linux")]
fn spawn_clipboard_helper(paths: &[PathBuf], cut: bool) -> bool {
    use std::os::unix::process::CommandExt;
    let set = |v: &str| std::env::var_os(v).is_some_and(|x| !x.is_empty());
    if !set("WAYLAND_DISPLAY") && !set("DISPLAY") {
        return false;
    }
    let request = crate::clipboard_serve::encode_request(paths, cut, crate::clipboard_serve::offer_uri_list());
    if request.len() > crate::clipboard_serve::MAX_REQUEST_BYTES {
        return false;
    }
    let Ok(exe) = std::env::current_exe() else { return false };
    let Ok(mut child) = Command::new(exe)
        .arg("--clipboard-serve")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .process_group(0)
        .spawn()
    else {
        return false;
    };
    let (w_tx, w_rx) = std::sync::mpsc::sync_channel(1);
    if let Some(mut stdin) = child.stdin.take() {
        std::thread::spawn(move || {
            let ok = stdin.write_all(&request).is_ok() && stdin.flush().is_ok();
            let _ = w_tx.send(ok);
        });
    } else {
        let _ = w_tx.send(false);
    }
    let ack = child
        .stdout
        .take()
        .is_some_and(|out| crate::clipboard_serve::wait_ack(out, Duration::from_secs(3)));
    let wrote = w_rx.recv_timeout(Duration::from_millis(200)).unwrap_or(false);
    let ok = ack && wrote;
    if !ok {
        let _ = child.kill();
    }
    std::thread::spawn(move || {
        let _ = child.wait();
    });
    ok
}

pub fn clipboard_set(paths: &[PathBuf], cut: bool) -> Result<(), String> {
    *CLIPBOARD.lock().unwrap_or_else(|e| e.into_inner()) = Some((paths.to_vec(), cut));
    #[cfg(target_os = "linux")]
    if spawn_clipboard_helper(paths, cut) {
        return Ok(());
    }
    // Fallback: one type per wl-copy/xclip call.
    if let Some(tool) = tool() {
        let uris: Vec<String> = paths.iter().map(|p| uri_encode(p)).collect();
        let (mime, text) = if cut {
            ("x-special/gnome-copied-files", format!("cut\n{}", uris.join("\n")))
        } else {
            ("text/uri-list", format!("{}\r\n", uris.join("\r\n")))
        };
        let cmd = match tool {
            Tool::Wayland => {
                let mut c = Command::new("wl-copy");
                c.args(["--type", mime]);
                c
            }
            Tool::X11 => {
                let mut c = Command::new("xclip");
                c.args(["-selection", "clipboard", "-t", mime, "-i"]);
                c
            }
        };
        // A failure leaves the in-process copy: paste inside FolderFox works.
        let _ = run_timeout(cmd, Some(text.into_bytes()), false, Duration::from_secs(3));
    }
    Ok(())
}

pub fn clipboard_forget() {
    *CLIPBOARD.lock().unwrap_or_else(|e| e.into_inner()) = None;
}

pub fn clipboard_get() -> Option<(Vec<PathBuf>, bool)> {
    let own = CLIPBOARD.lock().unwrap_or_else(|e| e.into_inner()).clone();
    let Some(tool) = tool() else { return own };
    let wl = matches!(tool, Tool::Wayland);
    let list_cmd = if wl {
        let mut c = Command::new("wl-paste");
        c.arg("--list-types");
        c
    } else {
        let mut c = Command::new("xclip");
        c.args(["-selection", "clipboard", "-t", "TARGETS", "-o"]);
        c
    };
    // Tool hung or did not start: our own copy. Nothing copied: nothing to paste.
    let Some((ok, types)) = run_timeout(list_cmd, None, true, Duration::from_secs(2)) else { return own };
    if !ok {
        return None;
    }
    let types = String::from_utf8_lossy(&types).into_owned();
    let has = |t: &str| types.lines().any(|l| l.trim() == t);
    let pick = if has("x-special/gnome-copied-files") {
        "x-special/gnome-copied-files"
    } else if has("text/uri-list") {
        "text/uri-list"
    } else {
        types
            .lines()
            .map(str::trim)
            .find(|l| l.starts_with("text/plain") || *l == "UTF8_STRING" || *l == "STRING")?
    };
    let cmd = if wl {
        let mut c = Command::new("wl-paste");
        c.args(["--no-newline", "--type", pick]);
        c
    } else {
        let mut c = Command::new("xclip");
        c.args(["-selection", "clipboard", "-t", pick, "-o"]);
        c
    };
    let Some((true, data)) = run_timeout(cmd, None, true, Duration::from_secs(2)) else { return own };
    let text = String::from_utf8_lossy(&data).into_owned();
    // Only an explicit gnome header means a cut; uri-list / text never do.
    let (paths, cut) = match pick {
        "x-special/gnome-copied-files" => parse_gnome_files(&text),
        "text/uri-list" => (parse_uri_list(&text), false),
        _ => (parse_text_paths(&text), false),
    };
    if paths.is_empty() {
        return None;
    }
    Some((paths, cut))
}

/// Pastes clipboard PNG image or plain text into `dest` as a new file on Linux (Wayland/X11).
pub fn paste_content_as_file(dest: &Path) -> Result<Vec<PathBuf>, String> {
    let Some(tool) = tool() else {
        return Err("Нет доступа к буферу обмена (установите wl-clipboard или xclip)".into());
    };
    let wl = matches!(tool, Tool::Wayland);
    let list_cmd = if wl {
        let mut c = Command::new("wl-paste");
        c.arg("--list-types");
        c
    } else {
        let mut c = Command::new("xclip");
        c.args(["-selection", "clipboard", "-t", "TARGETS", "-o"]);
        c
    };
    let Some((true, types_raw)) = run_timeout(list_cmd, None, true, Duration::from_secs(2)) else {
        return Err("Буфер обмена пуст".into());
    };
    let types = String::from_utf8_lossy(&types_raw);
    let has = |t: &str| types.lines().any(|l| l.trim() == t);
    let (mime, ext) = if has("image/png") {
        ("image/png", "png")
    } else if has("text/plain;charset=utf-8") {
        ("text/plain;charset=utf-8", "txt")
    } else if has("UTF8_STRING") {
        ("UTF8_STRING", "txt")
    } else if has("text/plain") {
        ("text/plain", "txt")
    } else {
        return Err("В буфере нет файла, изображения или текста".into());
    };
    let read_cmd = if wl {
        let mut c = Command::new("wl-paste");
        c.args(["--no-newline", "--type", mime]);
        c
    } else {
        let mut c = Command::new("xclip");
        c.args(["-selection", "clipboard", "-t", mime, "-o"]);
        c
    };
    let Some((true, data)) = run_timeout(read_cmd, None, true, Duration::from_secs(4)) else {
        return Err("Не удалось прочитать буфер обмена".into());
    };
    if data.is_empty() {
        return Err("Буфер обмена пуст".into());
    }
    let ts = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs());
    let name = format!("clipboard_{ts}.{ext}");
    let target = unique_target(dest, std::ffi::OsStr::new(&name));
    std::fs::write(&target, &data).map_err(|e| e.to_string())?;
    Ok(vec![target])
}

#[derive(Clone, Copy)]
enum Tool {
    Wayland,
    X11,
}

fn in_path(name: &str) -> bool {
    std::env::var_os("PATH").is_some_and(|p| std::env::split_paths(&p).any(|d| d.join(name).is_file()))
}

/// The clipboard tool of this session; PATH is scanned once.
fn tool() -> Option<Tool> {
    static TOOL: std::sync::OnceLock<Option<Tool>> = std::sync::OnceLock::new();
    *TOOL.get_or_init(|| {
        let set = |v: &str| std::env::var_os(v).is_some_and(|x| !x.is_empty());
        if set("WAYLAND_DISPLAY") && in_path("wl-copy") && in_path("wl-paste") {
            Some(Tool::Wayland)
        } else if set("DISPLAY") && in_path("xclip") {
            Some(Tool::X11)
        } else {
            None
        }
    })
}

/// Runs `cmd` with a time limit (killed after it); stdin is fed from
/// `input`, stdout captured (at most 4 MiB) when `capture`. None on
/// spawn failure or timeout; else (success, stdout).
pub(super) fn run_timeout(
    mut cmd: Command,
    input: Option<Vec<u8>>,
    capture: bool,
    limit: Duration,
) -> Option<(bool, Vec<u8>)> {
    cmd.stdin(if input.is_some() { Stdio::piped() } else { Stdio::null() })
        .stdout(if capture { Stdio::piped() } else { Stdio::null() })
        .stderr(Stdio::null());
    let mut child = cmd.spawn().ok()?;
    if let (Some(data), Some(mut stdin)) = (input, child.stdin.take()) {
        std::thread::spawn(move || {
            let _ = stdin.write_all(&data);
        });
    }
    let reader = child.stdout.take().map(|mut out| {
        std::thread::spawn(move || {
            let mut buf = Vec::new();
            let _ = out.by_ref().take(4 << 20).read_to_end(&mut buf);
            buf
        })
    });
    let start = Instant::now();
    let status = loop {
        match child.try_wait() {
            Ok(Some(st)) => break Some(st),
            Ok(None) if start.elapsed() < limit => std::thread::sleep(Duration::from_millis(10)),
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                break None;
            }
        }
    };
    let out = reader.and_then(|h| h.join().ok()).unwrap_or_default();
    status.map(|st| (st.success(), out))
}

/// `file:///a%20b` for an absolute path (everything but unreserved
/// characters and '/' is percent-encoded, byte by byte).
pub(super) fn uri_encode(path: &Path) -> String {
    use std::os::unix::ffi::OsStrExt;
    const HEX: &[u8; 16] = b"0123456789ABCDEF";
    let bytes = path.as_os_str().as_bytes();
    let mut out = String::with_capacity("file://".len() + bytes.len());
    out.push_str("file://");
    for &b in bytes {
        if b.is_ascii_alphanumeric() || matches!(b, b'/' | b'-' | b'_' | b'.' | b'~') {
            out.push(b as char);
        } else {
            out.push('%');
            out.push(HEX[usize::from(b >> 4)] as char);
            out.push(HEX[usize::from(b & 0x0f)] as char);
        }
    }
    out
}

/// The path of a `file://` URI (host empty or "localhost"); None otherwise.
pub(super) fn uri_decode(uri: &str) -> Option<PathBuf> {
    use std::os::unix::ffi::OsStringExt;
    let rest = uri.trim().strip_prefix("file://")?;
    let rest = rest.strip_prefix("localhost").unwrap_or(rest);
    if !rest.starts_with('/') {
        return None;
    }
    let bytes = rest.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' {
            let hex = bytes.get(i + 1..i + 3).and_then(|h| std::str::from_utf8(h).ok());
            out.push(u8::from_str_radix(hex?, 16).ok()?);
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    Some(PathBuf::from(std::ffi::OsString::from_vec(out)))
}

const MAX_PATHS: usize = 100_000;

pub(super) fn parse_uri_list(text: &str) -> Vec<PathBuf> {
    text.lines()
        .map(str::trim)
        .filter(|l| !l.is_empty() && !l.starts_with('#'))
        .take(MAX_PATHS)
        .filter_map(uri_decode)
        .collect()
}

/// "copy\nfile:///a\nfile:///b" or "cut\n...".
pub(super) fn parse_gnome_files(text: &str) -> (Vec<PathBuf>, bool) {
    let mut lines = text.lines();
    let cut = lines.next().is_some_and(|l| l.trim() == "cut");
    let rest: Vec<&str> = lines.collect();
    (parse_uri_list(&rest.join("\n")), cut)
}

/// Plain text: lines that are absolute paths or file:// URIs.
pub(super) fn parse_text_paths(text: &str) -> Vec<PathBuf> {
    text.lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .take(MAX_PATHS)
        .filter_map(|l| {
            if l.starts_with("file://") {
                uri_decode(l)
            } else {
                // Plain text that merely looks like a path must exist.
                l.starts_with('/')
                    .then(|| PathBuf::from(l))
                    .filter(|p| std::fs::symlink_metadata(p).is_ok())
            }
        })
        .collect()
}

// ---------------------------------------------------------------- trash
// freedesktop.org Trash spec 1.0: files/ + info/*.trashinfo.

/// Moves `path` to the trash: own implementation first, `gio trash` when
/// that fails. Never copies across devices.
pub(super) fn trash(path: &Path) -> Result<(), String> {
    match trash_native(path, &home_trash_root(), unsafe { libc::getuid() }) {
        Ok(()) => Ok(()),
        Err(native) => match gio_trash(path) {
            Ok(()) => Ok(()),
            Err(g) => Err(format!("{native} (gio: {g})")),
        },
    }
}

fn gio_trash(path: &Path) -> Result<(), String> {
    let mut c = Command::new("gio");
    c.arg("trash").arg("--").arg(path);
    match run_timeout(c, None, false, Duration::from_secs(20)) {
        Some((true, _)) => Ok(()),
        Some((false, _)) => Err("failed".into()),
        None => Err("not available or timed out".into()),
    }
}

pub(super) fn home_trash_root() -> PathBuf {
    let base = std::env::var_os("XDG_DATA_HOME")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .or_else(|| dirs::home_dir().map(|h| h.join(".local/share")))
        .unwrap_or_else(|| PathBuf::from(format!("/tmp/folderfox-trash-{}", unsafe { libc::getuid() })));
    base.join("Trash")
}

fn make_private_dir(dir: &Path) -> std::io::Result<()> {
    use std::os::unix::fs::DirBuilderExt;
    std::fs::DirBuilder::new().recursive(true).mode(0o700).create(dir)
}

/// Trashes `path` into `home_root` when it is on the same device, else
/// into the trash of its mount's top directory.
pub(super) fn trash_native(path: &Path, home_root: &Path, uid: u32) -> Result<(), String> {
    use std::os::unix::fs::MetadataExt;
    let err = |e: std::io::Error| e.to_string();
    let meta = std::fs::symlink_metadata(path).map_err(err)?;
    // The parent is resolved, the item itself is not (it may be a symlink).
    let abs = match (path.parent().filter(|p| !p.as_os_str().is_empty()), path.file_name()) {
        (Some(parent), Some(name)) => std::fs::canonicalize(parent).map_err(err)?.join(name),
        (None, Some(name)) => std::fs::canonicalize(".").map_err(err)?.join(name),
        _ => return Err("bad path".into()),
    };
    make_private_dir(&home_root.join("files")).map_err(err)?;
    make_private_dir(&home_root.join("info")).map_err(err)?;
    let home_dev = std::fs::metadata(home_root).map_err(err)?.dev();
    if home_dev == meta.dev() {
        return trash_to(home_root, None, &abs, &local_now()).map_err(err);
    }
    // Another mount: its own trash on the top directory of that mount.
    let mut top = abs.parent().map(Path::to_path_buf).unwrap_or_default();
    for anc in abs.ancestors().skip(1) {
        match std::fs::metadata(anc) {
            Ok(m) if m.dev() == meta.dev() => top = anc.to_path_buf(),
            _ => break,
        }
    }
    // Spec 1.0: $topdir/.Trash/$uid when .Trash is a sticky non-symlink
    // dir, else $topdir/.Trash-$uid; every dir must be ours with mode 0700.
    let shared = top.join(".Trash");
    let use_shared = std::fs::symlink_metadata(&shared)
        .is_ok_and(|m| m.is_dir() && !m.file_type().is_symlink() && m.mode() & 0o1000 != 0);
    let root = if use_shared {
        let r = shared.join(uid.to_string());
        match ensure_own_dir(&r, uid) {
            Ok(()) => r,
            Err(_) => {
                let r = top.join(format!(".Trash-{uid}"));
                ensure_own_dir(&r, uid).map_err(err)?;
                r
            }
        }
    } else {
        let r = top.join(format!(".Trash-{uid}"));
        ensure_own_dir(&r, uid).map_err(err)?;
        r
    };
    ensure_own_dir(&root.join("files"), uid).map_err(err)?;
    ensure_own_dir(&root.join("info"), uid).map_err(err)?;
    trash_to(&root, Some(&top), &abs, &local_now()).map_err(err)
}

/// `dir` must be a real directory (not a symlink) owned by `uid` with no
/// group/other access; it is created with mode 0700 (not recursively) when absent.
fn ensure_own_dir(dir: &Path, uid: u32) -> std::io::Result<()> {
    use std::os::unix::fs::{DirBuilderExt, MetadataExt};
    let meta = match std::fs::symlink_metadata(dir) {
        Ok(m) => m,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            match std::fs::DirBuilder::new().mode(0o700).create(dir) {
                Ok(()) => {}
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
                Err(e) => return Err(e),
            }
            std::fs::symlink_metadata(dir)?
        }
        Err(e) => return Err(e),
    };
    let non_posix = {
        #[cfg(target_os = "linux")]
        {
            use std::os::unix::ffi::OsStrExt as _;
            std::ffi::CString::new(dir.as_os_str().as_bytes()).ok().is_some_and(|cs| {
                let mut st: libc::statfs = unsafe { std::mem::zeroed() };
                if unsafe { libc::statfs(cs.as_ptr(), &mut st) } != 0 {
                    return false;
                }
                // FAT32 (MSDOS), exFAT, NTFS/NTFS3, FUSE (ntfs-3g/exfat-fuse), SMB2/CIFS.
                matches!(
                    st.f_type as u64,
                    0x4d44 | 0x2011_bab0 | 0x5346_544e | 0x7366_746e | 0x6573_5546 | 0xfe53_4d42 | 0xff53_4d42
                )
            })
        }
        #[cfg(not(target_os = "linux"))]
        {
            false
        }
    };
    if meta.is_dir() && !meta.file_type().is_symlink() && meta.uid() == uid && (meta.mode() & 0o077 == 0 || non_posix) {
        Ok(())
    } else {
        Err(std::io::Error::other(format!("unsafe trash dir {}", dir.display())))
    }
}

/// Renames without replacing an existing target (AlreadyExists then).
fn rename_noreplace(from: &Path, to: &Path) -> std::io::Result<()> {
    #[cfg(target_os = "linux")]
    {
        use std::os::unix::ffi::OsStrExt;
        let cs = |p: &Path| std::ffi::CString::new(p.as_os_str().as_bytes());
        if let (Ok(f), Ok(t)) = (cs(from), cs(to)) {
            let r = unsafe {
                libc::syscall(
                    libc::SYS_renameat2,
                    libc::AT_FDCWD,
                    f.as_ptr(),
                    libc::AT_FDCWD,
                    t.as_ptr(),
                    libc::RENAME_NOREPLACE,
                )
            };
            if r == 0 {
                return Ok(());
            }
            let e = std::io::Error::last_os_error();
            // Old kernels / filesystems without the flag: re-check, then plain rename.
            if !matches!(e.raw_os_error(), Some(libc::ENOSYS) | Some(libc::EINVAL)) {
                return Err(e);
            }
        }
    }
    if std::fs::symlink_metadata(to).is_ok() {
        return Err(std::io::ErrorKind::AlreadyExists.into());
    }
    std::fs::rename(from, to)
}

/// Reserves a unique name in `root/info`, then renames the item into
/// `root/files`. `top`: the stored path is relative to it.
pub(super) fn trash_to(root: &Path, top: Option<&Path>, abs: &Path, now: &str) -> std::io::Result<()> {
    use std::io::ErrorKind;
    let name = abs.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    let (stem, ext) = match name.rfind('.') {
        Some(i) if i > 0 => (name[..i].to_string(), name[i..].to_string()),
        _ => (name.clone(), String::new()),
    };
    let stored = match top {
        Some(t) => abs.strip_prefix(t).unwrap_or(abs).to_path_buf(),
        None => abs.to_path_buf(),
    };
    let encoded = uri_encode(&stored);
    let content = format!(
        "[Trash Info]\nPath={}\nDeletionDate={now}\n",
        encoded.trim_start_matches("file://")
    );
    for n in 0u32..10_000 {
        let cand = if n == 0 { name.clone() } else { format!("{stem} ({n}){ext}") };
        let info = root.join("info").join(format!("{cand}.trashinfo"));
        let dest = root.join("files").join(&cand);
        if std::fs::symlink_metadata(&dest).is_ok() {
            continue;
        }
        match std::fs::OpenOptions::new().write(true).create_new(true).open(&info) {
            Ok(mut f) => {
                let res = f.write_all(content.as_bytes()).and_then(|()| rename_noreplace(abs, &dest));
                if let Err(e) = &res {
                    let _ = std::fs::remove_file(&info);
                    // The target appeared meanwhile: next name.
                    if e.kind() == ErrorKind::AlreadyExists {
                        continue;
                    }
                }
                return res;
            }
            Err(e) if e.kind() == ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(e),
        }
    }
    Err(std::io::Error::other("no free name in the trash"))
}

fn local_now() -> String {
    chrono::Local::now().format("%Y-%m-%dT%H:%M:%S").to_string()
}
