//! Package kinds: names, signature checks, unpacking, install and probing.

use super::*;

/// Folder beside the exe holding the verified package until the next launch.
pub(super) const STAGE_DIR: &str = ".folderfox-update";
/// Files a Windows update may replace; anything else in the package is ignored.
pub(super) const WINDOWS_FILES: &[&str] = &["folderfox.exe", "folderfox-look.exe", "folderfox-preview-worker.exe", "folderfox_dialog.dll"];
/// Files a Linux tar.gz update may replace (bare names, any folder depth).
pub(super) const LINUX_FILES: &[&str] = &["folderfox", "folderfox-look", "folderfox-preview-worker"];
/// Largest package accepted (download and each extracted file).
pub(super) const MAX_PACKAGE: u64 = 256 * 1024 * 1024;
/// The AppImage probe mounts a squashfs, so it gets more time than a plain exe.
const APPIMAGE_PROBE_TIMEOUT: Duration = Duration::from_secs(15);

/// What a release asset looks like for a given install.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PackageKind {
    /// `folderfox-v<ver>-windows-x64.zip`, several files swapped in the exe folder.
    WindowsZip,
    /// `folderfox-v<ver>-linux-x64.tar.gz`, several files swapped in the exe folder.
    LinuxTar,
    /// `folderfox-v<ver>-x86_64.AppImage`, the single AppImage file is replaced.
    AppImage,
}

impl PackageKind {
    /// Files replaced inside the folder of the exe (empty for an AppImage).
    pub(super) fn files(self) -> &'static [&'static str] {
        match self {
            PackageKind::WindowsZip => WINDOWS_FILES,
            PackageKind::LinuxTar => LINUX_FILES,
            PackageKind::AppImage => &[],
        }
    }
}

/// `folderfox-v0.12.0-windows-x64.zip`, `folderfox-v0.12.0-linux-x64.tar.gz` or
/// `folderfox-v0.12.0-x86_64.AppImage`, as CI names them for the running architecture.
pub fn package_asset(kind: PackageKind, version: &str) -> String {
    package_asset_for_arch(kind, version, std::env::consts::ARCH)
}

/// Release asset name for `arch` (`x86_64` or `aarch64`), as CI names them.
pub fn package_asset_for_arch(kind: PackageKind, version: &str, arch: &str) -> String {
    match kind {
        PackageKind::WindowsZip => {
            if arch == "aarch64" {
                format!("folderfox-v{version}-windows-arm64.zip")
            } else {
                format!("folderfox-v{version}-windows-x64.zip")
            }
        }
        PackageKind::LinuxTar => {
            if arch == "aarch64" {
                format!("folderfox-v{version}-linux-arm64.tar.gz")
            } else {
                format!("folderfox-v{version}-linux-x64.tar.gz")
            }
        }
        PackageKind::AppImage => {
            if arch == "aarch64" {
                format!("folderfox-v{version}-aarch64.AppImage")
            } else {
                format!("folderfox-v{version}-x86_64.AppImage")
            }
        }
    }
}

/// The trusted comment CI signs into `<package>.minisig`.
pub fn expected_comment(kind: PackageKind, version: &str) -> String {
    format!("folderfox {version} {}", package_asset(kind, version))
}

pub(super) fn release_key() -> String {
    #[cfg(debug_assertions)]
    if let Some(k) = std::env::var("FOLDERFOX_UPDATE_PUBKEY").ok().filter(|s| !s.trim().is_empty()) {
        return k;
    }
    MINISIGN_PUBLIC_KEY.to_string()
}

/// Verifies a package: signature by `pubkey`, trusted comment bound to
/// `version`, and `version` newer than the running one.
pub fn verify_package(kind: PackageKind, zip: &[u8], sig_text: &str, version: &str, pubkey: &str) -> Result<(), String> {
    check_newer(version)?;
    check_signature(zip, sig_text, &expected_comment(kind, version), pubkey)
}

/// What [`verify_package`] and [`package_entries`] check, over the file in
/// pieces: the downloaded package is not held in memory. Only for staging:
/// [`apply_staged_package`] verifies the very bytes it installs.
pub(super) fn check_package_file(kind: PackageKind, path: &Path, sig_text: &str, version: &str, pubkey: &str) -> Result<(), String> {
    use std::io::{Read as _, Seek as _};
    check_newer(version).map_err(|e| format!("verification failed: {e}"))?;
    let mut file = std::fs::File::open(path).map_err(|e| e.to_string())?;
    check_stream_signature(&mut file, sig_text, &expected_comment(kind, version), pubkey)
        .map_err(|e| format!("verification failed: {e}"))?;
    file.rewind().map_err(|e| e.to_string())?;
    let bad = |e: String| format!("bad package: {e}");
    match kind {
        PackageKind::WindowsZip => zip_entries(std::io::BufReader::new(file), WINDOWS_FILES).map(drop).map_err(bad),
        PackageKind::LinuxTar => tar_entries_from(file, LINUX_FILES, MAX_PACKAGE).map(drop).map_err(bad),
        PackageKind::AppImage => {
            let len = file.metadata().map_err(|e| e.to_string())?.len();
            let mut head = [0u8; 4];
            if len < 4096 || file.read_exact(&mut head).is_err() || &head != b"\x7fELF" {
                return Err(bad("not an AppImage (no ELF header)".into()));
            }
            Ok(())
        }
    }
}

/// [`check_signature`] of data read in pieces.
fn check_stream_signature(data: &mut impl std::io::Read, sig_text: &str, want: &str, pubkey: &str) -> Result<(), String> {
    let pk = minisign_verify::PublicKey::from_base64(pubkey.trim()).map_err(|e| format!("invalid public key: {e}"))?;
    let sig = minisign_verify::Signature::decode(sig_text.trim()).map_err(|e| format!("invalid signature: {e}"))?;
    let mismatch = |e| format!("signature mismatch: {e}");
    let mut verifier = pk.verify_stream(&sig).map_err(mismatch)?;
    let mut buf = vec![0u8; 64 * 1024];
    loop {
        match data.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => verifier.update(&buf[..n]),
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
            Err(e) => return Err(e.to_string()),
        }
    }
    verifier.finalize().map_err(mismatch)?;
    let comment = sig.trusted_comment().trim();
    if comment != want {
        return Err(format!("signed for '{comment}', expected '{want}'"));
    }
    Ok(())
}

fn check_newer(version: &str) -> Result<(), String> {
    if !is_newer_version(current_version(), version) {
        return Err(format!("v{version} is not newer than v{}", current_version()));
    }
    Ok(())
}

/// The key plugins are signed with: the one of the releases. A build made to
/// try plugins out takes its own from `FOLDERFOX_PLUGIN_PUBKEY` when it is
/// compiled; nothing can change it later. Never set it for a release.
pub fn plugin_key() -> String {
    match option_env!("FOLDERFOX_PLUGIN_PUBKEY") {
        Some(key) if !key.is_empty() => key.to_string(),
        _ => release_key(),
    }
}

/// The trusted comment of a good signature of `data`.
pub fn signed_text(data: &[u8], sig_text: &str, pubkey: &str) -> Result<String, String> {
    signed_comment(data, sig_text, pubkey)
}

/// The signature of `data` is ours and was made for `want` (its trusted comment).
fn check_signature(data: &[u8], sig_text: &str, want: &str, pubkey: &str) -> Result<(), String> {
    let comment = signed_comment(data, sig_text, pubkey)?;
    if comment != want {
        return Err(format!("signed for '{comment}', expected '{want}'"));
    }
    Ok(())
}

/// Checks the signature; the trusted comment is covered by it too.
fn signed_comment(data: &[u8], sig_text: &str, pubkey: &str) -> Result<String, String> {
    let pk = minisign_verify::PublicKey::from_base64(pubkey.trim()).map_err(|e| format!("invalid public key: {e}"))?;
    let sig = minisign_verify::Signature::decode(sig_text.trim()).map_err(|e| format!("invalid signature: {e}"))?;
    pk.verify(data, &sig, false).map_err(|e| format!("signature mismatch: {e}"))?;
    Ok(sig.trusted_comment().trim().to_string())
}

/// Downloads `url` and `url.minisig`. The caller checks them.
pub fn download_pair(mirror: &str, url: &str, max_bytes: u64) -> Result<(Vec<u8>, String), String> {
    crate::util::ensure_tls_provider();
    let agent = ureq::Agent::config_builder()
        .timeout_connect(Some(Duration::from_secs(15)))
        .timeout_global(Some(Duration::from_secs(300)))
        .https_only(true)
        .build()
        .new_agent();
    let sig = download_text(&agent, &apply_mirror(mirror, &format!("{url}.minisig")), 16 * 1024)?;
    let data = download_bytes(&agent, &apply_mirror(mirror, url), max_bytes)?;
    Ok((data, sig))
}

/// Reads the package files that this install kind replaces. AppImages have no
/// inner files (the whole blob is the package) and are sanity-checked instead.
pub(super) fn package_entries(kind: PackageKind, data: &[u8]) -> Result<Vec<(&'static str, Vec<u8>)>, String> {
    match kind {
        PackageKind::WindowsZip => zip_entries(std::io::Cursor::new(data), WINDOWS_FILES),
        PackageKind::LinuxTar => tar_entries(data, LINUX_FILES, MAX_PACKAGE),
        PackageKind::AppImage => {
            if data.len() < 4096 || !data.starts_with(b"\x7fELF") {
                return Err("not an AppImage (no ELF header)".into());
            }
            Ok(Vec::new())
        }
    }
}

/// Reads `known` files (by bare file name, any folder inside the zip).
/// `known[0]` is required.
fn zip_entries(zip: impl std::io::Read + std::io::Seek, known: &[&'static str]) -> Result<Vec<(&'static str, Vec<u8>)>, String> {
    use std::io::Read as _;
    let mut arc = zip::ZipArchive::new(zip).map_err(|e| e.to_string())?;
    let mut out = Vec::new();
    for i in 0..arc.len() {
        let mut f = arc.by_index(i).map_err(|e| e.to_string())?;
        if !f.is_file() {
            continue;
        }
        let name = f.name().map_err(|e| e.to_string())?.rsplit(['/', '\\']).next().unwrap_or("").to_string();
        let Some(known) = known.iter().find(|k| k.eq_ignore_ascii_case(&name)) else { continue };
        if out.iter().any(|(n, _)| n == known) {
            return Err(format!("duplicate {name} in package"));
        }
        let mut buf = Vec::new();
        (&mut f).take(MAX_PACKAGE + 1).read_to_end(&mut buf).map_err(|e| e.to_string())?;
        if buf.len() as u64 > MAX_PACKAGE {
            return Err(format!("{name} is too large"));
        }
        out.push((*known, buf));
    }
    if !out.iter().any(|(n, _)| *n == known[0]) {
        return Err(format!("{} missing from package", known[0]));
    }
    Ok(out)
}

/// Reads `known` files (exact bare names, any folder depth) from a `.tar.gz`
/// in memory. Only regular files count: symlinks, hard links, devices and
/// directories are ignored. Each file is limited to `max_file` bytes.
/// `known[0]` is required.
pub(super) fn tar_entries(targz: &[u8], known: &[&'static str], max_file: u64) -> Result<Vec<(&'static str, Vec<u8>)>, String> {
    tar_entries_from(targz, known, max_file)
}

/// [`tar_entries`] of a stream.
fn tar_entries_from(targz: impl std::io::Read, known: &[&'static str], max_file: u64) -> Result<Vec<(&'static str, Vec<u8>)>, String> {
    use std::io::Read as _;
    let gz = flate2::read::GzDecoder::new(targz);
    let mut arc = tar::Archive::new(gz);
    let mut out: Vec<(&'static str, Vec<u8>)> = Vec::new();
    for entry in arc.entries().map_err(|e| e.to_string())? {
        let mut entry = entry.map_err(|e| e.to_string())?;
        if entry.header().entry_type() != tar::EntryType::Regular {
            continue;
        }
        let path = entry.path().map_err(|e| e.to_string())?.into_owned();
        let Some(name) = path.file_name().and_then(|n| n.to_str()) else { continue };
        let Some(known) = known.iter().find(|k| **k == name) else { continue };
        if out.iter().any(|(n, _)| n == known) {
            return Err(format!("duplicate {name} in package"));
        }
        if entry.size() > max_file {
            return Err(format!("{name} is too large"));
        }
        let mut buf = Vec::new();
        (&mut entry).take(max_file + 1).read_to_end(&mut buf).map_err(|e| e.to_string())?;
        if buf.len() as u64 > max_file {
            return Err(format!("{name} is too large"));
        }
        out.push((*known, buf));
    }
    if !out.iter().any(|(n, _)| *n == known[0]) {
        return Err(format!("{} missing from package", known[0]));
    }
    Ok(out)
}

/// Verifies the staged package again (the files on disk may have been swapped
/// since the download) and installs it with an all-or-nothing rollback.
/// `target` is the exe, or the AppImage file for `PackageKind::AppImage`.
pub(super) fn apply_staged_package(kind: PackageKind, target: &Path, version: &str) -> Result<(), String> {
    let dir = target.parent().ok_or("no exe folder")?;
    let stage = dir.join(STAGE_DIR);
    let asset = package_asset(kind, version);
    let data = crate::util::read_limited(&stage.join(&asset), MAX_PACKAGE).map_err(|e| format!("{asset}: {e}"))?;
    let sig = std::fs::read_to_string(stage.join(format!("{asset}.minisig"))).map_err(|e| format!("signature: {e}"))?;
    verify_package(kind, &data, &sig, version, &release_key())?;
    let files = package_entries(kind, &data)?;
    if kind == PackageKind::AppImage {
        return install_appimage(target, &data);
    }
    let targets: Vec<(PathBuf, Vec<u8>)> = files.into_iter().map(|(n, b)| (dir.join(n), b)).collect();
    install_files(&targets, target)
}

/// Replaces an AppImage: writes `<appimage>.new`, probes it, swaps it in
/// (`<appimage>` -> `<appimage>.bak`) and probes the final file; any failure
/// puts the original back. The `.bak` stays until the new version has started
/// cleanly (see `startup_guard`).
pub(super) fn install_appimage(target: &Path, bytes: &[u8]) -> Result<(), String> {
    let new = sidecar_path(target, "new");
    let bak = sidecar_path(target, "bak");
    let fail_new = |e: String| {
        let _ = std::fs::remove_file(&new);
        e
    };
    std::fs::write(&new, bytes).map_err(|e| fail_new(format!("{}: {e}", new.display())))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        std::fs::set_permissions(&new, std::fs::Permissions::from_mode(0o755))
            .map_err(|e| fail_new(format!("{}: {e}", new.display())))?;
    }
    if !probe_binary(&new, APPIMAGE_PROBE_TIMEOUT) {
        return Err(fail_new(tr("новая версия не запустилась").into()));
    }
    let had = target.exists();
    if had {
        let _ = std::fs::remove_file(&bak);
        std::fs::rename(target, &bak).map_err(|e| fail_new(format!("{}: {e}", target.display())))?;
    }
    if let Err(e) = std::fs::rename(&new, target) {
        let mut msg = fail_new(format!("{}: {e}", target.display()));
        if had
            && let Err(re) = std::fs::rename(&bak, target)
        {
            msg = format!("rollback_incomplete: {msg}; {} ({}: {re})", bak.display(), target.display());
        }
        return Err(msg);
    }
    if probe_binary(target, APPIMAGE_PROBE_TIMEOUT) {
        Ok(())
    } else {
        let mut probs = Vec::new();
        if let Err(e) = std::fs::remove_file(target) {
            probs.push(format!("{}: {e}", target.display()));
        }
        if had
            && let Err(e) = std::fs::rename(&bak, target)
        {
            probs.push(format!("{} -> {}: {e}", bak.display(), target.display()));
        }
        if probs.is_empty() {
            Err(tr("новая версия не запустилась").into())
        } else {
            Err(format!("rollback_incomplete: {}; {}", tr("новая версия не запустилась"), probs.join("; ")))
        }
    }
}

/// Writes every file as `<name>.new`, swaps them in (`<name>` -> `<name>.bak`),
/// then probes `exe --verify-update`. Any failure restores every original and
/// reports any backup that could not be restored.
pub(super) fn install_files(files: &[(PathBuf, Vec<u8>)], exe: &Path) -> Result<(), String> {
    for (path, bytes) in files {
        let new = sidecar_path(path, "new");
        if let Err(e) = std::fs::write(&new, bytes) {
            for (p, _) in files {
                let _ = std::fs::remove_file(sidecar_path(p, "new"));
            }
            return Err(format!("{}: {e}", new.display()));
        }
    }
    // (path, had an original that is now at .bak)
    let mut swapped: Vec<(PathBuf, bool)> = Vec::new();
    let rollback = |swapped: &[(PathBuf, bool)]| -> Vec<String> {
        let mut probs = Vec::new();
        for (p, had) in swapped.iter().rev() {
            if let Err(e) = std::fs::remove_file(p)
                && e.kind() != std::io::ErrorKind::NotFound
            {
                probs.push(format!("{}: {e}", p.display()));
            }
            if *had {
                let bak = sidecar_path(p, "bak");
                if let Err(e) = std::fs::rename(&bak, p) {
                    probs.push(format!("{} -> {}: {e}", bak.display(), p.display()));
                }
            }
        }
        for (p, _) in files {
            let _ = std::fs::remove_file(sidecar_path(p, "new"));
        }
        probs
    };
    // Set executable bits on every staged `.new` file before moving any live binary.
    #[cfg(unix)]
    for (path, _) in files {
        use std::os::unix::fs::PermissionsExt as _;
        let new_path = sidecar_path(path, "new");
        if let Err(e) = std::fs::set_permissions(&new_path, std::fs::Permissions::from_mode(0o755)) {
            for (p, _) in files {
                let _ = std::fs::remove_file(sidecar_path(p, "new"));
            }
            return Err(format!("{}: {e}", new_path.display()));
        }
    }
    for (path, _) in files {
        let bak = sidecar_path(path, "bak");
        let had = path.exists();
        if had {
            let _ = std::fs::remove_file(&bak);
            if let Err(e) = std::fs::rename(path, &bak) {
                let probs = rollback(&swapped);
                let msg = format!("{}: {e}", path.display());
                return Err(if probs.is_empty() { msg } else { format!("rollback_incomplete: {msg}; {}", probs.join("; ")) });
            }
        }
        let new_path = sidecar_path(path, "new");
        if let Err(e) = std::fs::rename(&new_path, path) {
            let mut probs = Vec::new();
            if had
                && let Err(re) = std::fs::rename(&bak, path)
            {
                probs.push(format!("{} -> {}: {re}", bak.display(), path.display()));
            }
            probs.extend(rollback(&swapped));
            let msg = format!("{}: {e}", path.display());
            return Err(if probs.is_empty() { msg } else { format!("rollback_incomplete: {msg}; {}", probs.join("; ")) });
        }
        swapped.push((path.clone(), had));
    }
    if probe_binary(exe, Duration::from_secs(5)) {
        Ok(())
    } else {
        let probs = rollback(&swapped);
        let base = tr("новая версия не запустилась (антивирус?)");
        if probs.is_empty() {
            Err(base.into())
        } else {
            Err(format!("rollback_incomplete: {base}; {}", probs.join("; ")))
        }
    }
}

/// Which package this install takes and the file it replaces: the exe, or the
/// AppImage file when running from one (not necessarily updatable, see
/// `self_update_kind`).
pub(super) fn install_target(exe: &Path) -> Option<(PackageKind, PathBuf)> {
    install_target_for(std::env::consts::OS, exe)
}

pub(super) fn install_target_for(os: &str, exe: &Path) -> Option<(PackageKind, PathBuf)> {
    // Applying a Linux tarball, even an already staged one, would break a signed .app.
    match os {
        "windows" => return Some((PackageKind::WindowsZip, exe.to_path_buf())),
        "linux" => {}
        _ => return None,
    }
    let var = |name: &str| std::env::var_os(name).filter(|v| !v.is_empty()).map(PathBuf::from);
    Some(match validated_appimage_path_for(exe, var("APPIMAGE"), var("APPDIR")) {
        Some(image) => (PackageKind::AppImage, image),
        None => (PackageKind::LinuxTar, exe.to_path_buf()),
    })
}

/// The `APPIMAGE` path when this process really runs from that image's mount
/// (`APPDIR`), by the same rules as `install_target`.
pub(super) fn validated_appimage_path_for(exe: &Path, image: Option<PathBuf>, mount: Option<PathBuf>) -> Option<PathBuf> {
    let (kind, target) = linux_install_target(exe, image, mount);
    (kind == PackageKind::AppImage).then_some(target)
}

/// `APPIMAGE` counts only when `exe` runs from the folder that image is mounted
/// at (`APPDIR`). Programs inherit both: in a FolderFox started from another
/// AppImage, such as a terminal, they name that one, and an update would
/// replace it.
pub(super) fn linux_install_target(exe: &Path, image: Option<PathBuf>, mount: Option<PathBuf>) -> (PackageKind, PathBuf) {
    let real = |p: &Path| std::fs::canonicalize(p).unwrap_or_else(|_| p.to_path_buf());
    // Everything runs from "/": it proves nothing.
    let runs_from = |mount: &Path| {
        let mount = real(mount);
        mount.parent().is_some() && real(exe).starts_with(&mount)
    };
    match (image, mount) {
        (Some(image), Some(mount)) if runs_from(&mount) => (PackageKind::AppImage, image),
        _ => (PackageKind::LinuxTar, exe.to_path_buf()),
    }
}

/// Whether an update may replace `target`: a file that is there, by its full
/// path. The AppImage runtime resolves links, so a link was put there by
/// something else.
pub(super) fn is_replaceable(target: &Path) -> bool {
    target.is_absolute() && std::fs::symlink_metadata(target).is_ok_and(|m| m.file_type().is_file())
}

/// System-package locations (`/usr/bin`, ...) belong to the package manager;
/// `/usr/local` is a manual install.
pub(super) fn is_system_path(p: &Path) -> bool {
    p.starts_with("/usr") && !p.starts_with("/usr/local")
}

/// Pure decision behind `self_update_kind`: `writable(dir)` tells whether new
/// files can be created in `dir`, `is_file` whether `target` is a file that may
/// be replaced (see `is_replaceable`).
pub(super) fn updatable(kind: PackageKind, target: &Path, is_file: bool, writable: &dyn Fn(&Path) -> bool) -> bool {
    let Some(dir) = target.parent() else { return false };
    match kind {
        PackageKind::WindowsZip => writable(dir),
        PackageKind::LinuxTar => !is_system_path(target) && writable(dir),
        PackageKind::AppImage => is_file && writable(dir),
    }
}

/// The package kind and target file when this install can replace itself
/// (false in Program Files without elevation, read-only or system folders).
pub(super) fn self_update_kind(exe: &Path) -> Option<(PackageKind, PathBuf)> {
    let (kind, target) = install_target(exe)?;
    let is_file = is_replaceable(&target);
    updatable(kind, &target, is_file, &dir_writable).then_some((kind, target))
}

fn dir_writable(dir: &Path) -> bool {
    let probe = dir.join(format!(".folderfox-write-probe-{}", std::process::id()));
    let ok = std::fs::OpenOptions::new().write(true).create_new(true).open(&probe).is_ok();
    let _ = std::fs::remove_file(&probe);
    ok
}

pub(super) fn sidecar_path(exe: &Path, suffix: &str) -> PathBuf {
    let mut s = exe.as_os_str().to_os_string();
    s.push(".");
    s.push(suffix);
    PathBuf::from(s)
}

fn probe_binary(exe: &Path, timeout: Duration) -> bool {
    let Ok(mut child) = std::process::Command::new(exe)
        .arg("--verify-update")
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
    else {
        return false;
    };
    let start = std::time::Instant::now();
    loop {
        match child.try_wait() {
            Ok(Some(st)) => return st.success(),
            Ok(None) if start.elapsed() < timeout => {
                std::thread::sleep(Duration::from_millis(25));
            }
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                return false;
            }
        }
    }
}
