//! Plugin packages: signature checks, install, local development builds and removal.

use super::*;

// ---- Packages ----

/// How FolderFox 0.3.2 and older named the plugin in its own release:
/// `folderfox-v0.2.0-plugin-downloader-windows-x64.zip`. Installed ones are
/// still run.
pub(super) fn old_asset(id: &str, version: &str) -> String {
    let os = std::env::consts::OS;
    format!("folderfox-v{version}-plugin-{id}-{os}-x64.zip")
}

/// Installs the newest version of a plugin of the catalogue: from the
/// `plugins` folder next to the program when a package is there (test
/// builds), else the one the list of plugins names.
pub fn install_offer(id: &str, mirror: &str) -> Result<(), String> {
    if let Some(p) = beside(id) {
        let (zip, sig) = read_package(&p)?;
        return install(&zip, &sig, Some(id));
    }
    let index = crate::plugin_updates::fetch(mirror)
        .map_err(|e| trf("Не удалось получить список плагинов: {}", &[&e]))?;
    let release = index.pick(id).ok_or_else(|| tr("Для этой версии FolderFox нет подходящей версии плагина. Обновите FolderFox.").to_string())?;
    let url = crate::plugin_updates::package_url(id, &release.version);
    let (zip, sig) = crate::updater::download_pair(mirror, &url, MAX_PACKAGE)?;
    install(&zip, &sig, Some(id))
}

/// A package of `id` in the `plugins` folder next to the program.
fn beside(id: &str) -> Option<PathBuf> {
    let dir = std::env::current_exe().ok()?.parent()?.join("plugins");
    let start = format!("folderfox-plugin-{id}-v");
    let end = crate::plugin_updates::asset(id, "").split_off(start.len());
    std::fs::read_dir(dir)
        .ok()?
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.file_name().and_then(|n| n.to_str()).is_some_and(|n| n.starts_with(&start) && n.ends_with(&end)))
        .max()
}

/// Installs a package the user picked. It needs our signature like any other.
pub fn install_file(path: &Path) -> Result<(), String> {
    let (zip, sig) = read_package(path)?;
    install(&zip, &sig, None)
}

/// A package on disk and the signature next to it (`<package>.minisig`).
fn read_package(path: &Path) -> Result<(Vec<u8>, String), String> {
    let mut sig = path.as_os_str().to_owned();
    sig.push(".minisig");
    let sig = crate::util::read_limited(Path::new(&sig), 16 * 1024)
        .map_err(|_| tr("Рядом с плагином нет файла подписи (.minisig). Без неё плагин не ставится.").to_string())?;
    Ok((crate::util::read_limited(path, MAX_PACKAGE)?, String::from_utf8_lossy(&sig).into_owned()))
}

pub(super) struct Package {
    manifest: Manifest,
    files: Vec<(String, Vec<u8>)>,
}

/// Checks the signature and reads the package. Nothing of it is looked at
/// before the signature is known to be ours.
pub(super) fn open_package(zip: &[u8], sig: &str, key: &str) -> Result<Package, String> {
    let comment = crate::updater::signed_text(zip, sig, key)
        .map_err(|e| trf("Подпись плагина не подходит, он не установлен: {}", &[&e]))?;
    let files = unpack(zip)?;
    let manifest = files.iter().find(|(n, _)| n == "plugin.json").ok_or("no plugin.json in the package")?;
    let manifest = Manifest::parse(std::str::from_utf8(&manifest.1).map_err(|e| e.to_string())?)?;
    // Another file of a release, renamed, is not a plugin; nor is another
    // plugin or version under this name.
    let (id, version) = (&manifest.id, &manifest.version);
    let signed = match comment.split(' ').collect::<Vec<_>>()[..] {
        ["folderfox-plugin", i, v, name] => i == id && v == version && name == crate::plugin_updates::asset(id, v),
        ["folderfox", v, name] if cfg!(any(windows, target_os = "linux")) => v == version && name == old_asset(id, v),
        _ => false,
    };
    if !signed {
        return Err(trf("Подпись сделана для другого файла: {}", &[&comment]));
    }
    let program = manifest.program_file();
    if !files.iter().any(|(n, _)| *n == program) {
        return Err(format!("{program} is not in the package"));
    }
    Ok(Package { manifest, files })
}

/// Opens a file so that, on Windows, nobody can change or replace it while
/// the handle lives.
fn open_held(path: &Path) -> std::io::Result<std::fs::File> {
    let mut how = std::fs::OpenOptions::new();
    how.read(true);
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt as _;
        how.share_mode(1); // FILE_SHARE_READ
    }
    // Another program may be reading or scanning a fresh file.
    for _ in 0..10 {
        match how.open(path) {
            Err(e) if cfg!(windows) && e.raw_os_error() == Some(32) => std::thread::sleep(Duration::from_millis(100)),
            result => return result,
        }
    }
    how.open(path)
}

/// Compares the folder of a plugin with its signed package: the same files
/// with the same contents and nothing else (a library next to the program
/// would be loaded by it). Keep the handles until the program has started.
pub(super) fn check_files(dir: &Path, key: &str) -> Result<(Manifest, Vec<std::fs::File>), String> {
    let changed = || tr("Файлы плагина изменены или не подписаны. Установите его заново.").to_string();
    let plain = |p: &Path| std::fs::symlink_metadata(p).is_ok_and(|m| m.is_file());
    let real_dir = std::fs::symlink_metadata(dir).is_ok_and(|m| m.is_dir());
    if !real_dir || !plain(&dir.join(PACKAGE)) || !plain(&dir.join(SIGNATURE)) {
        return Err(changed());
    }
    let zip = crate::util::read_limited(&dir.join(PACKAGE), MAX_PACKAGE)?;
    let sig = crate::util::read_limited(&dir.join(SIGNATURE), 16 * 1024)?;
    let package = open_package(&zip, &String::from_utf8_lossy(&sig), key).map_err(|_| changed())?;
    let mut held = Vec::new();
    for (name, data) in &package.files {
        let path = dir.join(name);
        if !plain(&path) {
            return Err(changed());
        }
        let file = open_held(&path).map_err(|e| e.to_string())?;
        let mut now = Vec::with_capacity(data.len() + 1);
        (&file).take(data.len() as u64 + 1).read_to_end(&mut now).map_err(|e| e.to_string())?;
        if now != *data {
            return Err(changed());
        }
        held.push(file);
    }
    for entry in std::fs::read_dir(dir).map_err(|e| e.to_string())? {
        let name = entry.map_err(|e| e.to_string())?.file_name();
        if name != PACKAGE && name != SIGNATURE && !package.files.iter().any(|(n, _)| name == n.as_str()) {
            return Err(changed());
        }
    }
    Ok((package.manifest, held))
}

/// Reads the files of a package. They all lie at its top.
fn unpack(zip: &[u8]) -> Result<Vec<(String, Vec<u8>)>, String> {
    let mut arc = zip::ZipArchive::new(std::io::Cursor::new(zip)).map_err(|e| e.to_string())?;
    if arc.len() > MAX_FILES {
        return Err("too many files in the package".into());
    }
    let mut left = MAX_UNPACKED;
    let mut out: Vec<(String, Vec<u8>)> = Vec::new();
    for i in 0..arc.len() {
        let f = arc.by_index(i).map_err(|e| e.to_string())?;
        let name = f.name().map_err(|e| e.to_string())?.into_owned();
        if !f.is_file() || !folderfox_plugin::plain_name(&name) {
            return Err(format!("unexpected entry in the package: {name}"));
        }
        if out.iter().any(|(n, _)| n.eq_ignore_ascii_case(&name)) {
            return Err(format!("duplicate {name} in the package"));
        }
        let mut data = Vec::new();
        f.take(left + 1).read_to_end(&mut data).map_err(|e| e.to_string())?;
        left = left.checked_sub(data.len() as u64).ok_or("the package is too large")?;
        out.push((name, data));
    }
    Ok(out)
}

pub(super) fn install(zip: &[u8], sig: &str, expected: Option<&str>) -> Result<(), String> {
    let root = root().ok_or("no folder for plugins")?;
    let package = open_package(zip, sig, &crate::updater::plugin_key())?;
    // An old package with a known hole has a good signature too.
    let index = crate::plugin_updates::cached();
    if index.is_some_and(|i| i.revoked(&package.manifest.id, &package.manifest.version)) {
        return Err(tr("Эта версия плагина небезопасна и отозвана. Установите новую.").into());
    }
    let id = install_into(&root, &package, zip, sig, expected)?;
    crate::report::note(format!("plugin {id} installed"));
    reload();
    Ok(())
}

/// Windows error codes returned when a plugin binary is still locked by a
/// browser native-messaging host or antivirus scanner right after `stop()`.
const BUSY_RETRY_DELAYS_MS: &[u64] = &[50, 100, 150, 250, 350, 500, 600];

fn is_busy_raw_error(raw: Option<i32>) -> bool {
    cfg!(windows) && matches!(raw, Some(5 | 32 | 33))
}

fn is_busy_error(e: &std::io::Error) -> bool {
    is_busy_raw_error(e.raw_os_error())
}

fn busy_plugin_err(e: &std::io::Error) -> String {
    if is_busy_error(e) {
        trf("Плагин занят, закройте браузер и повторите: {}", &[e])
    } else {
        e.to_string()
    }
}

pub(super) fn retry_on_busy<T>(
    delays_ms: &[u64],
    is_busy: impl Fn(&std::io::Error) -> bool,
    mut op: impl FnMut() -> std::io::Result<T>,
) -> std::io::Result<T> {
    let mut delays = delays_ms.iter().copied();
    loop {
        match op() {
            Ok(v) => return Ok(v),
            Err(e) if is_busy(&e) => {
                let Some(ms) = delays.next() else { return Err(e) };
                std::thread::sleep(Duration::from_millis(ms));
            }
            Err(e) => return Err(e),
        }
    }
}

fn rename_plugin_dir(from: &Path, to: &Path) -> std::io::Result<()> {
    retry_on_busy(BUSY_RETRY_DELAYS_MS, is_busy_error, || std::fs::rename(from, to))
}

fn remove_plugin_dir(path: &Path) -> std::io::Result<()> {
    retry_on_busy(BUSY_RETRY_DELAYS_MS, is_busy_error, || std::fs::remove_dir_all(path))
}

pub(super) fn install_into(
    root: &Path,
    package: &Package,
    zip: &[u8],
    sig: &str,
    expected: Option<&str>,
) -> Result<String, String> {
    let Package { manifest, files } = package;
    if !fits(manifest) {
        return Err(if manifest.api == API && !manifest.min_app.is_empty() {
            trf("Плагину нужна FolderFox {} или новее.", &[&manifest.min_app])
        } else {
            tr("Плагин сделан для другой версии FolderFox").into()
        });
    }
    if expected.is_some_and(|id| id != manifest.id) || manifest.id == "data" {
        return Err(format!("unexpected plugin: {}", manifest.id));
    }
    let io = |e: std::io::Error| e.to_string();
    let (fresh, old) = (root.join(format!(".new-{}", manifest.id)), root.join(format!(".old-{}", manifest.id)));
    let home = root.join(&manifest.id);
    if old.exists() && !home.exists() {
        let _ = rename_plugin_dir(&old, &home);
    }
    if fresh.exists() {
        remove_plugin_dir(&fresh).map_err(|e| busy_plugin_err(&e))?;
    }
    if old.exists() && home.exists() {
        remove_plugin_dir(&old).map_err(|e| busy_plugin_err(&e))?;
    }
    let mut keep_old_backup = false;
    let made = (|| {
        std::fs::create_dir_all(&fresh).map_err(io)?;
        std::fs::write(fresh.join(PACKAGE), zip).map_err(io)?;
        std::fs::write(fresh.join(SIGNATURE), sig).map_err(io)?;
        for (name, data) in files {
            let path = fresh.join(name);
            std::fs::write(&path, data).map_err(io)?;
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt as _;
                let mode = if *name == manifest.program_file() { 0o755 } else { 0o644 };
                std::fs::set_permissions(&path, std::fs::Permissions::from_mode(mode)).map_err(io)?;
            }
        }
        stop(&manifest.id);
        let had_old = home.exists();
        if had_old {
            rename_plugin_dir(&home, &old).map_err(|e| busy_plugin_err(&e))?;
        }
        if let Err(e) = rename_plugin_dir(&fresh, &home) {
            let err_msg = busy_plugin_err(&e);
            if had_old
                && let Err(rb_err) = rename_plugin_dir(&old, &home)
            {
                keep_old_backup = true;
                return Err(format!("{err_msg}; {rb_err}"));
            }
            return Err(err_msg);
        }
        Ok(())
    })();
    let _ = std::fs::remove_dir_all(&fresh);
    if !keep_old_backup && (made.is_ok() || home.exists()) {
        let _ = std::fs::remove_dir_all(&old);
    }
    made.map(|_| manifest.id.clone())
}

/// Reads the files of a local plugin source: a folder with `plugin.json` and
/// the program, or an unsigned `.zip` with the same layout. Never accepts
/// traversal, absolute paths, symlinks or oversized contents.
fn read_dev_local_files(source: &Path) -> Result<Vec<(String, Vec<u8>)>, String> {
    let meta = std::fs::symlink_metadata(source).map_err(|e| e.to_string())?;
    if meta.is_dir() {
        let mut out: Vec<(String, Vec<u8>)> = Vec::new();
        let mut left = MAX_UNPACKED;
        for entry in std::fs::read_dir(source).map_err(|e| e.to_string())? {
            let entry = entry.map_err(|e| e.to_string())?;
            let name = entry
                .file_name()
                .into_string()
                .map_err(|_| "unexpected entry in the plugin folder".to_string())?;
            if !folderfox_plugin::plain_name(&name) {
                return Err(format!("unexpected entry in the plugin folder: {name}"));
            }
            if out.len() >= MAX_FILES {
                return Err("too many files in the plugin folder".into());
            }
            if out.iter().any(|(n, _)| n.eq_ignore_ascii_case(&name)) {
                return Err(format!("duplicate {name} in the plugin folder"));
            }
            let path = entry.path();
            let kind = std::fs::symlink_metadata(&path).map_err(|e| e.to_string())?;
            if !kind.is_file() {
                return Err(format!("unexpected entry in the plugin folder: {name}"));
            }
            if kind.len() > left {
                return Err("the plugin folder is too large".into());
            }
            let data = crate::util::read_limited(&path, left)?;
            left = left.checked_sub(data.len() as u64).ok_or("the plugin folder is too large")?;
            out.push((name, data));
        }
        return Ok(out);
    }
    if !meta.is_file() {
        return Err("the local plugin is neither a folder nor a zip archive".into());
    }
    let zip = crate::util::read_limited(source, MAX_PACKAGE)?;
    unpack(&zip)
}

/// Reads, parses and validates a local plugin source without installing it.
fn read_dev_local_package(source: &Path) -> Result<(Manifest, Vec<(String, Vec<u8>)>), String> {
    let files = read_dev_local_files(source)?;
    let manifest_bytes = files
        .iter()
        .find(|(n, _)| n == "plugin.json")
        .ok_or_else(|| "no plugin.json in the local plugin".to_string())?;
    if manifest_bytes.1.len() > MAX_LINE {
        return Err("plugin.json is too large".into());
    }
    let manifest =
        Manifest::parse(std::str::from_utf8(&manifest_bytes.1).map_err(|e| e.to_string())?)?;
    let program = manifest.program_file();
    if !files.iter().any(|(n, _)| *n == program) {
        return Err(format!("{program} is not in the local plugin"));
    }
    if manifest.id == "data" {
        return Err(format!("unexpected plugin: {}", manifest.id));
    }
    if !fits(&manifest) {
        return Err(if manifest.api == API && !manifest.min_app.is_empty() {
            trf("Плагину нужна FolderFox {} или новее.", &[&manifest.min_app])
        } else {
            tr("Плагин сделан для другой версии FolderFox").into()
        });
    }
    Ok((manifest, files))
}

/// Validated in-memory snapshot of an unsigned local plugin package, used so
/// the exact bytes/permissions confirmed in the UI are installed without TOCTOU.
pub struct DevLocalPackage {
    pub manifest: Manifest,
    files: Vec<(String, Vec<u8>)>,
}

/// Reads and validates a local plugin source into memory for confirmation and install.
pub fn read_dev_local_staged(source: &Path) -> Result<DevLocalPackage, String> {
    let (manifest, files) = read_dev_local_package(source)?;
    Ok(DevLocalPackage { manifest, files })
}

fn install_dev_local_files_into(
    root: &Path,
    manifest: &Manifest,
    files: &[(String, Vec<u8>)],
) -> Result<(), String> {
    #[cfg(unix)]
    let program = manifest.program_file();
    let home = root.join(&manifest.id);
    let signed_plugin = || {
        std::fs::symlink_metadata(home.join(SIGNATURE)).is_ok()
            || std::fs::symlink_metadata(home.join(PACKAGE)).is_ok()
    };
    if signed_plugin() {
        return Err(tr("Официальный подписанный плагин нельзя заменить неподписанным локальным").into());
    }
    let io = |e: std::io::Error| e.to_string();
    let (fresh, old) = (root.join(format!(".new-{}", manifest.id)), root.join(format!(".old-{}", manifest.id)));
    if old.exists() && !home.exists() {
        let _ = rename_plugin_dir(&old, &home);
    }
    if fresh.exists() {
        remove_plugin_dir(&fresh).map_err(|e| busy_plugin_err(&e))?;
    }
    if old.exists() && home.exists() {
        remove_plugin_dir(&old).map_err(|e| busy_plugin_err(&e))?;
    }
    let mut keep_old_backup = false;
    let made = (|| {
        std::fs::create_dir_all(&fresh).map_err(io)?;
        for (name, data) in files {
            let path = fresh.join(name);
            std::fs::write(&path, data).map_err(io)?;
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt as _;
                let mode = if *name == program { 0o755 } else { 0o644 };
                std::fs::set_permissions(&path, std::fs::Permissions::from_mode(mode)).map_err(io)?;
            }
        }
        std::fs::write(fresh.join(DEV_LOCAL), b"").map_err(io)?;
        if signed_plugin() {
            return Err(tr("Официальный подписанный плагин нельзя заменить неподписанным локальным").into());
        }
        stop(&manifest.id);
        let had_old = home.exists();
        if had_old {
            rename_plugin_dir(&home, &old).map_err(|e| busy_plugin_err(&e))?;
        }
        if let Err(e) = rename_plugin_dir(&fresh, &home) {
            let err_msg = busy_plugin_err(&e);
            if had_old
                && let Err(rb_err) = rename_plugin_dir(&old, &home)
            {
                keep_old_backup = true;
                return Err(format!("{err_msg}; {rb_err}"));
            }
            return Err(err_msg);
        }
        Ok(())
    })();
    let _ = std::fs::remove_dir_all(&fresh);
    if !keep_old_backup && (made.is_ok() || home.exists()) {
        let _ = std::fs::remove_dir_all(&old);
    }
    made
}

/// Installs an unsigned local plugin into `root/<id>` and writes `.dev-local`.
/// Refuses to replace an already-installed signed plugin (`.package.minisig` / `.package.zip`).
#[cfg(test)]
pub fn install_dev_local_into(root: &Path, source: &Path) -> Result<Manifest, String> {
    let (manifest, files) = read_dev_local_package(source)?;
    install_dev_local_files_into(root, &manifest, &files)?;
    Ok(manifest)
}

/// Installs a previously staged local plugin snapshot in Developer Mode.
pub fn install_dev_local_staged(pkg: &DevLocalPackage) -> Result<Manifest, String> {
    if !dev_local_allowed(None) {
        return Err(tr("Локальные плагины выключены в настройках").into());
    }
    let root = root().ok_or("no folder for plugins")?;
    install_dev_local_files_into(&root, &pkg.manifest, &pkg.files)?;
    crate::report::note(format!("plugin {} installed (dev local)", pkg.manifest.id));
    reload();
    Ok(pkg.manifest.clone())
}

/// Removes a plugin with its own files. What it downloaded for the user stays.
pub fn remove(id: &str) -> Result<(), String> {
    let plugin = find(id).ok_or("no such plugin")?;
    stop(id);
    // Lets the plugin undo what it did outside its folder (browser link).
    if let Ok((manifest, _held)) = check_files(&plugin.dir, &crate::updater::plugin_key()) {
        let program = plugin.dir.join(manifest.program_file());
        let mut cmd = Command::new(&program);
        cmd.arg("--uninstall").stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null());
        quiet(&mut cmd);
        if let Ok(mut child) = cmd.spawn() {
            leave(&mut child);
        }
    }
    // Renamed first: a plugin a browser still runs stays whole then.
    let gone = plugin.dir.with_file_name(format!(".old-{id}"));
    let _ = std::fs::remove_dir_all(&gone);
    rename_plugin_dir(&plugin.dir, &gone).map_err(|e| busy_plugin_err(&e))?;
    let _ = remove_plugin_dir(&gone);
    if let Some(data) = data_dir(id) {
        let _ = std::fs::remove_dir_all(data);
    }
    crate::report::note(format!("plugin {id} removed"));
    reload();
    Ok(())
}
