//! Unix listing, mounts and drives.

use crate::i18n::tr;
#[cfg(not(target_os = "macos"))]
use crate::i18n::trf;
use super::Entry;
use std::io;
use std::path::{Path, PathBuf};

pub fn list_dir(path: &Path) -> io::Result<Vec<Entry>> {
    let mut out = Vec::new();
    for item in std::fs::read_dir(path)? {
        let Ok(item) = item else { continue };
        let link = item.file_type().is_ok_and(|t| t.is_symlink());
        out.push(make_entry(&item.path(), item.file_name(), link, item.metadata().ok()));
    }
    Ok(out)
}

/// One item, as `list_dir` would list it.
pub fn entry_of(path: &Path) -> Option<Entry> {
    let meta = std::fs::symlink_metadata(path).ok()?;
    let link = meta.file_type().is_symlink();
    Some(make_entry(path, path.file_name()?.to_os_string(), link, Some(meta)))
}

fn make_entry(path: &Path, name: std::ffi::OsString, link: bool, lmeta: Option<std::fs::Metadata>) -> Entry {
    // A name in an old encoding: shown as it can be, opened by its path.
    let odd = name.to_str().is_none().then(|| path.to_path_buf());
    let name = name.to_string_lossy().into_owned();
    // The metadata does not follow links: stat the target of a link (one
    // extra syscall per link) so folders behave as folders.
    let mut meta = lmeta;
    let mut broken = false;
    if link {
        match std::fs::metadata(path) {
            Ok(m) => meta = Some(m),
            Err(_) => broken = true,
        }
    }
    let is_dir = meta.as_ref().is_some_and(|m| m.is_dir());
    let size = meta.as_ref().map_or(0, |m| m.len());
    let modified = meta.and_then(|m| m.modified().ok());
    let hidden = name.starts_with('.');
    let mut entry = Entry::new(name, is_dir, hidden, if is_dir { 0 } else { size }, modified);
    entry.link = link;
    if link {
        entry.broken = broken;
        entry.set_target(std::fs::read_link(path).ok());
    }
    entry.set_full(odd);
    entry
}

/// Network filesystems shown in the "Сеть" section.
const NET_FS: &[&str] = &[
    "nfs", "nfs4", "cifs", "smb3", "smbfs", "fuse.sshfs", "fuse.rclone", "fuse.s3fs", "davfs",
    #[cfg(target_os = "macos")]
    "webdav",
    #[cfg(target_os = "macos")]
    "afpfs",
    "fuse.davfs2", "9p", "afs", "ceph", "glusterfs", "fuse.glusterfs",
];

pub(super) struct Mount {
    pub(super) point: PathBuf,
    pub(super) fstype: String,
    #[cfg(target_os = "macos")]
    pub(super) flags: u32,
}

/// How long a mount-table snapshot is reused for hot paths such as
/// `is_network` (hover, refresh). Short enough to notice a new share.
const MOUNT_TTL: std::time::Duration = std::time::Duration::from_secs(2);
static MOUNT_CACHE: std::sync::Mutex<Option<(std::time::Instant, std::sync::Arc<Vec<Mount>>)>> =
    std::sync::Mutex::new(None);

fn cached_mounts() -> std::sync::Arc<Vec<Mount>> {
    let mut guard = MOUNT_CACHE.lock().unwrap_or_else(|e| e.into_inner());
    if let Some((at, table)) = &*guard
        && at.elapsed() < MOUNT_TTL
    {
        return table.clone();
    }
    let table = std::sync::Arc::new(mounts());
    *guard = Some((std::time::Instant::now(), table.clone()));
    table
}

/// /proc/mounts escapes space, tab, newline and backslash as \NNN octal.
#[cfg(any(test, not(target_os = "macos")))]
pub(super) fn unescape_mount(s: &str) -> std::ffi::OsString {
    use std::os::unix::ffi::OsStringExt;
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'\\' && i + 3 < b.len() && b[i + 1..i + 4].iter().all(|c| (b'0'..=b'7').contains(c)) {
            let v = (b[i + 1] - b'0') as u32 * 64 + (b[i + 2] - b'0') as u32 * 8 + (b[i + 3] - b'0') as u32;
            out.push(v as u8);
            i += 4;
        } else {
            out.push(b[i]);
            i += 1;
        }
    }
    std::ffi::OsString::from_vec(out)
}

#[cfg(not(target_os = "macos"))]
fn mounts() -> Vec<Mount> {
    let Ok(text) = std::fs::read_to_string("/proc/mounts") else { return Vec::new() };
    text.lines()
        .filter_map(|line| {
            let mut it = line.split_whitespace();
            let (_, point, fstype) = (it.next()?, it.next()?, it.next()?);
            Some(Mount { point: PathBuf::from(unescape_mount(point)), fstype: fstype.to_string() })
        })
        .collect()
}

#[cfg(any(target_os = "macos", test))]
pub(super) fn is_macos_volume(point: &Path) -> bool {
    point.parent() == Some(Path::new("/Volumes"))
        && point.file_name().is_some_and(|name| !name.as_encoded_bytes().starts_with(b"."))
}

#[cfg(any(target_os = "macos", test))]
pub(super) fn classify_macos_volume(
    point: &Path,
    flags: u32,
    fstype: &str,
    local_flag: u32,
    rootfs_flag: u32,
) -> super::DriveKind {
    use super::DriveKind;
    if NET_FS.contains(&fstype) || (flags != 0 && flags & local_flag == 0) {
        DriveKind::Network
    } else if point != Path::new("/") && flags & rootfs_flag == 0 && is_macos_volume(point) {
        DriveKind::Removable
    } else {
        DriveKind::Fixed
    }
}

/// MNT_NOWAIT returns the kernel's cached records even for offline
/// shares. Read actual mounts, never directories or symlinks left under
/// /Volumes. Hidden mounts still matter for longest-prefix lookup.
#[cfg(target_os = "macos")]
fn macos_mounts(sidebar: bool) -> Vec<Mount> {
    use std::os::unix::ffi::OsStrExt as _;
    // SAFETY: a null buffer with size zero requests the mount count.
    let n = unsafe { libc::getfsstat(std::ptr::null_mut(), 0, libc::MNT_NOWAIT) };
    if !(1..=16_384).contains(&n) {
        return Vec::new();
    }
    // SAFETY: Darwin statfs contains only integer fields and arrays.
    // Leave room for volumes mounted between the two calls.
    let mut entries = vec![unsafe { std::mem::zeroed::<libc::statfs>() }; n as usize + 8];
    let Ok(bytes) = i32::try_from(std::mem::size_of_val(entries.as_slice())) else { return Vec::new() };
    // SAFETY: entries points to a writable array of exactly `bytes` bytes.
    let filled = unsafe { libc::getfsstat(entries.as_mut_ptr(), bytes, libc::MNT_NOWAIT) };
    entries.iter().take(filled.max(0) as usize).filter_map(|m| {
        let name = m.f_mntonname.map(|c| c as u8);
        let name = std::ffi::CStr::from_bytes_until_nul(&name).ok()?;
        let point = PathBuf::from(std::ffi::OsStr::from_bytes(name.to_bytes()));
        if !point.is_absolute() || (sidebar && (m.f_flags & libc::MNT_DONTBROWSE as u32 != 0 || !is_macos_volume(&point))) {
            return None;
        }
        let kind = m.f_fstypename.map(|c| c as u8);
        let fstype = std::ffi::CStr::from_bytes_until_nul(&kind).ok()?.to_str().ok()?.to_owned();
        Some(Mount { point, fstype, flags: m.f_flags })
    }).collect()
}

#[cfg(target_os = "macos")]
fn mounts() -> Vec<Mount> {
    macos_mounts(false)
}

#[cfg(target_os = "macos")]
pub fn drives() -> Vec<PathBuf> {
    let mut out = vec![PathBuf::from("/")];
    out.extend(macos_mounts(true).into_iter().map(|m| m.point));
    out
}

#[cfg(target_os = "macos")]
pub fn drive_info(path: PathBuf) -> super::DriveInfo {
    use super::DriveKind;
    let label = if path == Path::new("/") { tr("Система").to_string() } else { String::new() };
    let table = cached_mounts();
    let kind = longest_mount(&table, &path).map_or_else(
        || {
            if is_macos_volume(&path) {
                DriveKind::Removable
            } else {
                DriveKind::Fixed
            }
        },
        |m| {
            classify_macos_volume(
                &path,
                m.flags,
                &m.fstype,
                libc::MNT_LOCAL as u32,
                libc::MNT_ROOTFS as u32,
            )
        },
    );
    let space = if kind == DriveKind::Network { None } else { statvfs(&path) };
    let device = is_macos_volume(&path).then(|| path.to_string_lossy().into_owned());
    super::DriveInfo { path, kind, label, space, device, disk: None, mounted: true }
}

fn longest_mount<'a>(table: &'a [Mount], path: &Path) -> Option<&'a Mount> {
    table
        .iter()
        .filter(|m| path.starts_with(&m.point))
        .max_by_key(|m| m.point.as_os_str().len())
}

/// Longest-prefix mount lookup, purely lexical: no stat or canonicalize,
/// so a dead network mount can never block the UI thread.
pub(super) fn in_network(table: &[Mount], path: &Path) -> bool {
    longest_mount(table, path).is_some_and(|m| NET_FS.contains(&m.fstype.as_str()))
}

/// Longest matching mount point from the already-cached mount table:
/// zero per-file `stat`, safe on the UI thread during drag moves.
pub(super) fn mount_point_of(path: &Path) -> Option<String> {
    let table = cached_mounts();
    longest_mount(&table, path).map(|m| m.point.to_string_lossy().into_owned())
}

/// True when the longest matching mount of `path` is a network filesystem.
pub fn is_network(path: &Path) -> bool {
    in_network(&cached_mounts(), path)
}

/// Expected GVfs mount root path (`/run/user/<uid>/gvfs`), pure and zero-I/O.
#[cfg(not(target_os = "macos"))]
pub(super) fn gvfs_root() -> &'static Path {
    static ROOT: std::sync::OnceLock<PathBuf> = std::sync::OnceLock::new();
    ROOT.get_or_init(|| {
        let uid = unsafe { libc::getuid() };
        PathBuf::from(format!("/run/user/{uid}/gvfs"))
    })
    .as_path()
}

/// GVFS (GNOME/GTK) exposes phones, cameras and network shares opened in
/// the desktop as folders under /run/user/<uid>/gvfs.
#[cfg(not(target_os = "macos"))]
pub fn gvfs_dir() -> Option<PathBuf> {
    let dir = gvfs_root().to_path_buf();
    dir.is_dir().then_some(dir)
}

/// Disk filesystems; their mounts outside the system tree are drives
/// (ZFS datasets like /tank, a second disk at /data...).
#[cfg(not(target_os = "macos"))]
const DISK_FS: &[&str] = &[
    "zfs", "btrfs", "ext4", "ext3", "ext2", "xfs", "f2fs", "bcachefs", "ntfs", "ntfs3", "fuseblk", "exfat",
    "vfat", "jfs", "reiserfs", "nilfs2",
];

/// Mount points of the OS itself, not shown as drives.
#[cfg(not(target_os = "macos"))]
fn is_system_mount(p: &str) -> bool {
    const SYSTEM: &[&str] = &[
        "/boot", "/efi", "/usr", "/var", "/etc", "/opt", "/srv", "/tmp", "/proc", "/sys", "/dev", "/run",
        "/snap", "/nix", "/root", "/home/.snapshots", "/.snapshots", "/swap",
    ];
    p == "/"
        || SYSTEM.iter().any(|s| p == *s || p.strip_prefix(s).is_some_and(|rest| rest.starts_with('/')))
            && !p.starts_with("/run/media/")
}

/// "/" plus removable mounts, other local disks (ZFS too), network
/// filesystems and GVFS locations.
#[cfg(not(target_os = "macos"))]
pub fn drives() -> Vec<PathBuf> {
    let mut out = vec![PathBuf::from("/")];
    for m in mounts() {
        let p = m.point.to_string_lossy();
        let removable = ["/media/", "/run/media/", "/mnt/"].iter().any(|r| p.starts_with(r));
        let disk = DISK_FS.contains(&m.fstype.as_str()) && !is_system_mount(&p);
        if (removable || disk || NET_FS.contains(&m.fstype.as_str())) && !out.contains(&m.point) {
            out.push(m.point);
        }
    }
    if let Some(gvfs) = gvfs_dir()
        && let Ok(items) = std::fs::read_dir(gvfs)
    {
        for item in items.flatten() {
            out.push(item.path());
        }
    }
    out
}

/// "mtp:host=Xiaomi_Mi_9_ab12" → (Device, "Xiaomi Mi 9 ab12"), and so on.
#[cfg(not(target_os = "macos"))]
fn gvfs_label(name: &str) -> (super::DriveKind, String) {
    use super::DriveKind::{Device, Network};
    let (scheme, rest) = name.split_once(':').unwrap_or((name, ""));
    let field = |key: &str| {
        rest.split(',').find_map(|kv| kv.strip_prefix(key).map(|v| v.replace('_', " ")))
    };
    let host = field("host=").unwrap_or_default();
    match scheme {
        "mtp" => (Device, if host.is_empty() { tr("MTP-устройство").into() } else { host }),
        "gphoto2" => (Device, trf("Камера {}", &[&host]).trim().to_string()),
        "smb-share" => {
            let server = field("server=").unwrap_or_default();
            let share = field("share=").unwrap_or_default();
            (Network, trf("{} на {}", &[&share, &server]))
        }
        "sftp" => (Network, format!("SFTP {host}")),
        "ftp" | "ftps" => (Network, format!("FTP {host}")),
        "dav" | "davs" => (Network, format!("WebDAV {host}")),
        "afc" => (Device, "iPhone".into()),
        _ => (Network, name.to_string()),
    }
}

#[cfg(not(target_os = "macos"))]
pub fn drive_info(path: PathBuf) -> super::DriveInfo {
    use super::DriveKind;
    let text = path.to_string_lossy().into_owned();
    let in_gvfs = gvfs_dir().is_some_and(|g| path.starts_with(g));
    let (kind, label) = if path == Path::new("/") {
        (DriveKind::Fixed, tr("Система").to_string())
    } else if in_gvfs {
        gvfs_label(&super::display_name(&path))
    } else {
        let fstype = mounts().into_iter().find(|m| m.point == path).map(|m| m.fstype).unwrap_or_default();
        let kind = if NET_FS.contains(&fstype.as_str()) {
            DriveKind::Network
        } else if ["/media/", "/run/media/"].iter().any(|r| text.starts_with(r)) {
            DriveKind::Removable
        } else {
            DriveKind::Fixed
        };
        (kind, String::new())
    };
    // statvfs on a phone over MTP can be slow but works; skip it for none.
    let space = statvfs(&path);
    super::DriveInfo { kind, path, label, space, device: None, disk: None, mounted: true }
}

/// A filesystem block device seen by lsblk.
#[derive(Clone, Debug, PartialEq)]
#[cfg(any(test, not(target_os = "macos")))]
pub struct BlockDev {
    pub path: String,
    pub label: String,
    pub size: u64,
    pub fstype: String,
    pub mounts: Vec<String>,
    pub removable: bool,
    pub model: String,
    /// Whole disk the partition belongs to (for power-off).
    pub disk: String,
}

#[cfg(any(test, not(target_os = "macos")))]
fn json_flag(v: Option<&serde_json::Value>) -> bool {
    match v {
        Some(serde_json::Value::Bool(b)) => *b,
        Some(serde_json::Value::String(s)) => s == "1" || s == "true",
        Some(serde_json::Value::Number(n)) => n.as_u64() == Some(1),
        _ => false,
    }
}

#[cfg(any(test, not(target_os = "macos")))]
fn json_str(v: Option<&serde_json::Value>) -> String {
    v.and_then(|v| v.as_str()).unwrap_or("").trim().to_string()
}

/// Partitions and bare disks with a mountable filesystem from `lsblk -J`
/// output (new `mountpoints` and old `mountpoint` formats). A removable
/// flag is inherited from the parent disk. LUKS containers and other
/// "*_member" or swap signatures are skipped.
#[cfg(any(test, not(target_os = "macos")))]
pub fn parse_lsblk(json: &str) -> Vec<BlockDev> {
    fn walk(node: &serde_json::Value, parent_rm: bool, disk: &str, model: &str, depth: u32, out: &mut Vec<BlockDev>) {
        if depth > 8 {
            return;
        }
        let name = json_str(node.get("name"));
        let mut path = json_str(node.get("path"));
        if path.is_empty() && !name.is_empty() {
            path = format!("/dev/{name}");
        }
        let removable = parent_rm || json_flag(node.get("rm")) || json_flag(node.get("hotplug"));
        let kind = json_str(node.get("type"));
        let own_model = json_str(node.get("model"));
        let model = if own_model.is_empty() { model } else { own_model.as_str() };
        let disk = if disk.is_empty() { path.as_str() } else { disk };
        let children = node.get("children").and_then(|c| c.as_array());
        let fstype = json_str(node.get("fstype"));
        let skip_fs = fstype.is_empty()
            || fstype == "swap"
            || fstype == "crypto_LUKS"
            || fstype.ends_with("_member");
        let leaf_ok = match kind.as_str() {
            "part" | "crypt" => true,
            "disk" => children.is_none_or(|c| c.is_empty()),
            _ => false,
        };
        if leaf_ok && !skip_fs && !path.is_empty() {
            let mut mounts: Vec<String> = node
                .get("mountpoints")
                .and_then(|m| m.as_array())
                .map(|a| a.iter().filter_map(|m| m.as_str().map(str::to_string)).collect())
                .unwrap_or_default();
            let single = json_str(node.get("mountpoint"));
            if !single.is_empty() {
                mounts.push(single);
            }
            mounts.retain(|m| m.starts_with('/'));
            mounts.dedup();
            let size = match node.get("size") {
                Some(serde_json::Value::Number(n)) => n.as_u64().unwrap_or(0),
                Some(serde_json::Value::String(s)) => s.trim().parse().unwrap_or(0),
                _ => 0,
            };
            out.push(BlockDev {
                path: path.clone(),
                label: json_str(node.get("label")),
                size,
                fstype,
                mounts,
                removable,
                model: model.to_string(),
                disk: disk.to_string(),
            });
        }
        for child in children.into_iter().flatten() {
            walk(child, removable, disk, model, depth + 1, out);
        }
    }
    let mut out = Vec::new();
    let Ok(root) = serde_json::from_str::<serde_json::Value>(json) else { return out };
    for node in root.get("blockdevices").and_then(|b| b.as_array()).into_iter().flatten() {
        walk(node, false, "", "", 0, &mut out);
    }
    out
}

/// Runs a command with a time limit; Err carries a readable message.
#[cfg(not(target_os = "macos"))]
fn run_limited(cmd: &str, args: &[&str], secs: u64) -> Result<(bool, String, String), std::io::Error> {
    use std::io::Read;
    use std::process::{Command, Stdio};
    use std::time::{Duration, Instant};
    let mut command = Command::new(cmd);
    command
        .args(args)
        .env("LC_ALL", "C")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = command.spawn()?;
    let mut out = child.stdout.take();
    let mut err = child.stderr.take();
    let out_t = std::thread::spawn(move || {
        let mut s = String::new();
        if let Some(o) = out.as_mut() {
            let _ = o.take(4 << 20).read_to_string(&mut s);
        }
        s
    });
    let err_t = std::thread::spawn(move || {
        let mut s = String::new();
        if let Some(e) = err.as_mut() {
            let _ = e.take(1 << 20).read_to_string(&mut s);
        }
        s
    });
    let started = Instant::now();
    let status = loop {
        if let Some(st) = child.try_wait()? {
            break Some(st);
        }
        if started.elapsed() > Duration::from_secs(secs) {
            let _ = child.kill();
            let _ = child.wait();
            break None;
        }
        std::thread::sleep(Duration::from_millis(25));
    };
    let out = out_t.join().unwrap_or_default();
    let err = err_t.join().unwrap_or_default();
    match status {
        Some(st) => Ok((st.success(), out, err)),
        None => Err(std::io::Error::new(std::io::ErrorKind::TimedOut, tr("Команда не ответила вовремя"))),
    }
}

#[cfg(not(target_os = "macos"))]
fn lsblk() -> Vec<BlockDev> {
    for cols in [
        "NAME,PATH,LABEL,SIZE,FSTYPE,MOUNTPOINTS,RM,HOTPLUG,TYPE,MODEL,PKNAME",
        "NAME,PATH,LABEL,SIZE,FSTYPE,MOUNTPOINT,RM,HOTPLUG,TYPE,MODEL,PKNAME",
    ] {
        if let Ok((true, out, _)) = run_limited("lsblk", &["-J", "-b", "-o", cols], 2) {
            return parse_lsblk(&out);
        }
    }
    Vec::new()
}

/// Mounted drives plus unmounted removable partitions (USB sticks that
/// no automounter picked up), with device names for mount and eject.
#[cfg(not(target_os = "macos"))]
pub fn all_drives() -> Vec<super::DriveInfo> {
    use super::{DriveInfo, DriveKind};
    let blocks = lsblk();
    let mut out: Vec<DriveInfo> = drives().into_iter().map(drive_info).collect();
    for d in &mut out {
        let text = d.path.to_string_lossy().into_owned();
        if let Some(b) = blocks.iter().find(|b| b.mounts.iter().any(|m| Path::new(m) == d.path)) {
            d.device = Some(b.path.clone());
            d.disk = Some(b.disk.clone());
            if b.removable && d.kind == DriveKind::Fixed && !is_system_mount(&text) {
                d.kind = DriveKind::Removable;
            }
        }
    }
    for b in blocks.iter().filter(|b| b.removable && b.mounts.is_empty()) {
        let label = if !b.label.is_empty() {
            b.label.clone()
        } else if !b.model.is_empty() {
            b.model.clone()
        } else {
            trf("Флешка {}", &[&super::format_size(b.size)])
        };
        out.push(DriveInfo {
            kind: DriveKind::Removable,
            path: PathBuf::from(&b.path),
            label,
            space: None,
            device: Some(b.path.clone()),
            disk: Some(b.disk.clone()),
            mounted: false,
        });
    }
    out
}

/// "Mounted /dev/sdb1 at /run/media/u/L" or "...already mounted at `/x'.".
#[cfg(any(test, not(target_os = "macos")))]
pub fn parse_mount_output(text: &str) -> Option<PathBuf> {
    let rest = if let Some((_, r)) = text.split_once("already mounted at") {
        // Between the first backtick and the LAST quote (the path may contain either).
        let r = r.trim();
        let start = r.find('`')? + 1;
        let end = r.rfind('\'').filter(|e| *e >= start)?;
        r[start..end].to_string()
    } else {
        text.lines().find_map(|l| {
            let p = l.trim().strip_prefix("Mounted ")?.split_once(" at ")?.1;
            // One sentence-ending '.' only; a path may legitimately end in dots.
            Some(p.trim().strip_suffix('.').unwrap_or(p.trim()).to_string())
        })?
    };
    rest.starts_with('/').then(|| PathBuf::from(rest))
}

#[cfg(not(target_os = "macos"))]
fn udisks_error(e: std::io::Error) -> String {
    if e.kind() == std::io::ErrorKind::NotFound { tr("нужен пакет udisks2").to_string() } else { e.to_string() }
}

/// Mounts a block device through udisks and returns its mount point.
#[cfg(not(target_os = "macos"))]
pub fn mount_device(dev: &str) -> Result<PathBuf, String> {
    if !dev.starts_with("/dev/") {
        return Err(tr("Неверное устройство").to_string());
    }
    let (ok, out, err) =
        run_limited("udisksctl", &["mount", "-b", dev, "--no-user-interaction"], 15).map_err(udisks_error)?;
    if let Some(p) = parse_mount_output(&out).or_else(|| parse_mount_output(&err)) {
        return Ok(p);
    }
    let err = err.trim();
    if ok {
        Err(tr("Не удалось определить точку монтирования").to_string())
    } else if err.is_empty() {
        Err(tr("Не удалось подключить устройство").to_string())
    } else {
        Err(err.to_string())
    }
}

/// Unmounts a partition, then the other mounted partitions of the same
/// disk, then powers the disk off. Ok(false): unmounted, power stays on.
#[cfg(not(target_os = "macos"))]
pub fn eject_device(dev: &str, disk: Option<&str>) -> Result<bool, String> {
    if !dev.starts_with("/dev/") {
        return Err(tr("Неверное устройство").to_string());
    }
    let unmount = |d: &str| -> Result<(), String> {
        let (ok, _, err) =
            run_limited("udisksctl", &["unmount", "-b", d, "--no-user-interaction"], 15).map_err(udisks_error)?;
        if !ok && !err.contains("not mounted") {
            let err = err.trim();
            return Err(if err.is_empty() { tr("Не удалось отмонтировать").to_string() } else { err.to_string() });
        }
        Ok(())
    };
    unmount(dev)?;
    let Some(disk) = disk.filter(|d| d.starts_with("/dev/")) else { return Ok(false) };
    // Other partitions of the same disk must go too, or the power-off fails.
    for b in lsblk().into_iter().filter(|b| b.disk == disk && b.path != dev && !b.mounts.is_empty()) {
        unmount(&b.path).map_err(|e| crate::i18n::trf("Раздел {} не отмонтирован: {}", &[&b.path, &crate::i18n::say(&e)]))?;
    }
    let powered = matches!(
        run_limited("udisksctl", &["power-off", "-b", disk, "--no-user-interaction"], 15),
        Ok((true, _, _))
    );
    Ok(powered)
}

pub fn list_shell(_: &Path) -> io::Result<Vec<Entry>> {
    Err(io::Error::other(tr("только в Windows")))
}

pub fn devices() -> Vec<(PathBuf, String)> {
    Vec::new()
}

pub fn shell_name(_: &Path) -> Option<String> {
    None
}

pub fn space_of(path: &Path) -> Option<(u64, u64)> {
    statvfs(path)
}

#[cfg(unix)]
fn statvfs(path: &Path) -> Option<(u64, u64)> {
    use std::os::unix::ffi::OsStrExt;
    let c = std::ffi::CString::new(path.as_os_str().as_bytes()).ok()?;
    let mut st: libc::statvfs = unsafe { std::mem::zeroed() };
    if unsafe { libc::statvfs(c.as_ptr(), &mut st) } != 0 {
        return None;
    }
    let block = if st.f_frsize > 0 { st.f_frsize as u64 } else { st.f_bsize as u64 };
    let total = (st.f_blocks as u64).saturating_mul(block);
    (total > 0).then_some(((st.f_bavail as u64).saturating_mul(block), total))
}

#[cfg(not(unix))]
fn statvfs(_: &Path) -> Option<(u64, u64)> {
    None
}
