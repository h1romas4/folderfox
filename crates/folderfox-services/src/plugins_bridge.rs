//! Runtime bridges: preview, columns and virtual file systems served by plugins.

use super::*;
pub(super) use crate::plugin_vfs::{normalize_remote_path, valid_remote_name};

// ---- Runtime bridges (preview, columns, virtual file systems) ----

/// A preview rendered by a plugin with [`Capability::Preview`].
#[derive(Clone, Debug)]
pub struct PluginPreview {
    pub plugin_name: String,
    pub title: String,
    pub body: String,
    pub properties: Vec<(String, String)>,
    pub playback: Option<folderfox_plugin::PreviewPlayback>,
    pub truncated: bool,
}

pub(super) enum BridgeReply {
    Preview(Result<PluginPreview, String>),
    Columns(Result<BTreeMap<String, BTreeMap<String, String>>, String>),
    VfsList(Result<Vec<VfsEntry>, String>),
    VfsOp(Result<(), String>),
}

static BRIDGE_SEQ: AtomicU64 = AtomicU64::new(1);
pub(super) static BRIDGE_WAITERS: Mutex<BTreeMap<(String, u64, u64), mpsc::Sender<BridgeReply>>> =
    Mutex::new(BTreeMap::new());

pub(super) fn drop_plugin_waiters(plugin_id: &str, serial: u64) {
    lock(&BRIDGE_WAITERS).retain(|(pid, s, _), _| !(pid == plugin_id && *s == serial));
    lock(&SEARCH_WAITERS).retain(|(pid, s, _), _| !(pid == plugin_id && *s == serial));
}

fn next_bridge_id() -> u64 {
    BRIDGE_SEQ.fetch_add(1, Ordering::Relaxed)
}

fn call_bridge<T>(
    plugin_id: &str,
    req_id: u64,
    msg: ToPlugin,
    timeout: Duration,
    prefs: &Prefs,
    map: impl FnOnce(BridgeReply) -> Result<T, String>,
) -> Result<T, String> {
    let (tx, rx) = mpsc::channel();
    let mut registered: Option<(String, u64, u64)> = None;
    let serial = match deliver_with_serial(plugin_id, msg, Some(prefs), |s| {
        if let Some(prev) = registered.take() {
            lock(&BRIDGE_WAITERS).remove(&prev);
        }
        let k = (plugin_id.to_string(), s, req_id);
        lock(&BRIDGE_WAITERS).insert(k.clone(), tx.clone());
        registered = Some(k);
    }) {
        Ok(serial) => serial,
        Err(e) => {
            if let Some(k) = registered.take() {
                lock(&BRIDGE_WAITERS).remove(&k);
            }
            return Err(e);
        }
    };
    drop(tx);
    let key = (plugin_id.to_string(), serial, req_id);
    let deadline = Instant::now() + timeout;
    loop {
        let now = Instant::now();
        if now >= deadline {
            lock(&BRIDGE_WAITERS).remove(&key);
            return Err(tr("Плагин не отвечает").into());
        }
        let slice = (deadline - now).min(Duration::from_millis(50));
        match rx.recv_timeout(slice) {
            Ok(reply) => return map(reply),
            Err(mpsc::RecvTimeoutError::Timeout) => {}
            Err(mpsc::RecvTimeoutError::Disconnected) => {
                lock(&BRIDGE_WAITERS).remove(&key);
                return Err(tr("Плагин не отвечает").into());
            }
        }
    }
}

fn capability_plugin(id: &str, prefs: &Prefs, capability: Capability) -> Result<Installed, String> {
    let plugin = find(id).ok_or_else(|| tr("Плагин не установлен").to_string())?;
    if !prefs_active(Some(prefs), id) {
        return Err(tr("Плагин выключен").into());
    }
    if plugin.dev_local && !dev_local_allowed(Some(prefs)) {
        return Err(tr("Локальные плагины выключены в настройках").into());
    }
    if !plugin.usable_for(prefs) {
        return Err(tr("Плагин не может быть запущен").into());
    }
    if !plugin.manifest.capabilities.contains(&capability) {
        return Err(tr("Плагин не поддерживает эту возможность").into());
    }
    if capability == Capability::Vfs && !plugin.manifest.permissions.contains(&Permission::Vfs) {
        return Err(tr("Плагин не поддерживает эту возможность").into());
    }
    Ok(plugin)
}

fn expect_vfs_list(reply: BridgeReply) -> Result<Vec<VfsEntry>, String> {
    match reply {
        BridgeReply::VfsList(res) => res,
        _ => Err(tr("Плагин не отвечает").into()),
    }
}

fn expect_vfs_op(reply: BridgeReply) -> Result<(), String> {
    match reply {
        BridgeReply::VfsOp(res) => res,
        _ => Err(tr("Плагин не отвечает").into()),
    }
}

/// Text the host accepts from [`FromPlugin::CopyText`].
pub(super) fn safe_copy_text(text: &str) -> bool {
    text.len() <= MAX_COPY_TEXT && !text.contains('\0')
}

/// Path the host accepts from [`FromPlugin::Refresh`].
pub(super) fn safe_refresh_path(path: &Path) -> bool {
    let raw = path.as_os_str();
    if raw.is_empty() {
        return false;
    }
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStrExt as _;
        if raw.as_bytes().contains(&0) {
            return false;
        }
    }
    #[cfg(not(unix))]
    {
        if raw.to_string_lossy().contains('\0') {
            return false;
        }
    }
    true
}

/// Only `https://` URLs with a valid non-empty host, no userinfo (`@`), and
/// no whitespace, control, or shell/HTML metacharacters may be opened.
pub fn is_safe_open_url(url: &str) -> bool {
    if url.len() > MAX_OPEN_URL {
        return false;
    }
    let Some(rest) = url.strip_prefix("https://") else {
        return false;
    };
    if url
        .chars()
        .any(|c| c.is_whitespace() || c.is_control() || matches!(c, '"' | '\'' | '<' | '>' | '`' | '\\'))
    {
        return false;
    }
    let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
    if authority.is_empty() || authority.contains('@') {
        return false;
    }
    let (host, port) = if let Some(after_open) = authority.strip_prefix('[') {
        let Some((ip, tail)) = after_open.split_once(']') else {
            return false;
        };
        if ip.is_empty() || !ip.bytes().all(|b| b.is_ascii_hexdigit() || b == b':' || b == b'.') {
            return false;
        }
        let port = if tail.is_empty() {
            None
        } else if let Some(p) = tail.strip_prefix(':') {
            Some(p)
        } else {
            return false;
        };
        (ip, port)
    } else {
        match authority.rsplit_once(':') {
            Some((h, p)) => (h, Some(p)),
            None => (authority, None),
        }
    };
    if let Some(p) = port {
        if p.is_empty() || p.len() > 5 || !p.bytes().all(|b| b.is_ascii_digit()) {
            return false;
        }
    }
    if host.is_empty() || host.starts_with('.') || host.ends_with('.') || host.contains("..") {
        return false;
    }
    if !authority.starts_with('[')
        && !host
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'.' || b == b'-')
    {
        return false;
    }
    true
}

fn preview_plugin_for(path: &Path, prefs: &Prefs) -> Option<Installed> {
    let ext = path.extension().map(|e| e.to_string_lossy().to_ascii_lowercase());
    list()
        .iter()
        .find(|p| {
            p.usable_for(prefs)
                && prefs.active(&p.manifest.id)
                && p.manifest.capabilities.contains(&Capability::Preview)
                && (p.manifest.preview_ext.is_empty()
                    || ext.as_deref().is_some_and(|ext| {
                        p.manifest.preview_ext.iter().any(|e| e.eq_ignore_ascii_case(ext))
                    }))
        })
        .cloned()
}

/// Whether an active usable plugin provides a preview for `path`.
pub fn has_preview_plugin_for(path: &Path, prefs: &Prefs) -> bool {
    preview_plugin_for(path, prefs).is_some()
}

/// Requests a preview from the first matching preview plugin (5 s timeout).
pub fn request_preview(path: &Path, max_bytes: usize, prefs: &Prefs) -> Option<Result<PluginPreview, String>> {
    let plugin = preview_plugin_for(path, prefs)?;
    let plugin_id = plugin.manifest.id;
    let req_id = next_bridge_id();
    let res = call_bridge(
        &plugin_id,
        req_id,
        ToPlugin::Preview { id: req_id, path: path.to_path_buf(), max_bytes },
        Duration::from_secs(5),
        prefs,
        |reply| match reply {
            BridgeReply::Preview(res) => res,
            _ => Err(tr("Плагин не отвечает").into()),
        },
    );
    Some(res)
}

/// Active usable plugins that declare [`Capability::Columns`] with at least one column.
pub fn column_plugins(prefs: &Prefs) -> Vec<Installed> {
    list()
        .iter()
        .filter(|p| {
            p.usable_for(prefs)
                && prefs.active(&p.manifest.id)
                && p.manifest.capabilities.contains(&Capability::Columns)
                && !p.manifest.columns.is_empty()
        })
        .cloned()
        .collect()
}

/// Extra columns for local `paths` from active usable `Capability::Columns`
/// plugins whose columns are selected in `wanted_canonicals`, keyed by
/// canonical `"plugin:<plugin-id>:<column-id>"`.
pub fn request_columns(
    paths: &[PathBuf],
    wanted_canonicals: &[String],
    prefs: &Prefs,
) -> HashMap<PathBuf, Vec<(String, String)>> {
    let mut out: HashMap<PathBuf, Vec<(String, String)>> = HashMap::new();
    let local_paths: Vec<PathBuf> = paths
        .iter()
        .filter(|p| matches!(crate::location::Location::parse(p), crate::location::Location::Local(_)))
        .cloned()
        .collect();
    if local_paths.is_empty() || wanted_canonicals.is_empty() {
        return out;
    }
    let wanted: BTreeSet<&str> = wanted_canonicals.iter().map(String::as_str).collect();
    let plugins = column_plugins(prefs);
    for plugin in plugins {
        let mut seen_cols: BTreeSet<&str> = BTreeSet::new();
        let unique_cols: Vec<&folderfox_plugin::ColumnDef> = plugin
            .manifest
            .columns
            .iter()
            .filter(|c| {
                let canon = format!("plugin:{}:{}", plugin.manifest.id, c.id);
                wanted.contains(canon.as_str()) && seen_cols.insert(c.id.as_str())
            })
            .collect();
        if unique_cols.is_empty() {
            continue;
        }
        let matching_paths: Vec<PathBuf> = local_paths
            .iter()
            .filter(|p| {
                let ext = p.extension().map(|e| e.to_string_lossy().to_ascii_lowercase());
                unique_cols.iter().any(|c| {
                    c.ext.is_empty()
                        || ext.as_deref().is_some_and(|e| c.ext.iter().any(|x| x.eq_ignore_ascii_case(e)))
                })
            })
            .cloned()
            .collect();
        if matching_paths.is_empty() {
            continue;
        }
        let col_ids: Vec<String> = unique_cols.iter().map(|c| c.id.clone()).collect();
        let req_id = next_bridge_id();
        let rows = match call_bridge(
            &plugin.manifest.id,
            req_id,
            ToPlugin::Columns { id: req_id, paths: matching_paths.clone(), columns: col_ids },
            Duration::from_secs(3),
            prefs,
            |reply| match reply {
                BridgeReply::Columns(res) => res,
                _ => Err(tr("Плагин не отвечает").into()),
            },
        ) {
            Ok(rows) => rows,
            Err(_) => continue,
        };
        for path in &matching_paths {
            let key = path.to_string_lossy();
            let Some(row) = rows.get(key.as_ref()) else { continue };
            let ext = path.extension().map(|e| e.to_string_lossy().to_ascii_lowercase());
            let mut pairs: Vec<(String, String)> = Vec::new();
            for col in &unique_cols {
                let ext_ok = col.ext.is_empty()
                    || ext.as_deref().is_some_and(|e| col.ext.iter().any(|x| x.eq_ignore_ascii_case(e)));
                if ext_ok && let Some(value) = row.get(&col.id) {
                    pairs.push((format!("plugin:{}:{}", plugin.manifest.id, col.id), value.clone()));
                }
            }
            if !pairs.is_empty() {
                out.entry(path.clone()).or_default().extend(pairs);
            }
        }
    }
    out
}

/// Active usable plugins that declare both [`Capability::Vfs`] and [`Permission::Vfs`].
pub fn vfs_plugins(prefs: &Prefs) -> Vec<Installed> {
    list()
        .iter()
        .filter(|p| {
            p.usable_for(prefs)
                && prefs.active(&p.manifest.id)
                && p.manifest.capabilities.contains(&Capability::Vfs)
                && p.manifest.permissions.contains(&Permission::Vfs)
        })
        .cloned()
        .collect()
}

/// Lists a virtual directory (15 s timeout).
pub fn vfs_list(plugin_id: &str, remote_path: &str, prefs: &Prefs) -> Result<Vec<VfsEntry>, String> {
    capability_plugin(plugin_id, prefs, Capability::Vfs)?;
    let remote_path = normalize_remote_path(remote_path, true)?;
    let req_id = next_bridge_id();
    let entries = call_bridge(
        plugin_id,
        req_id,
        ToPlugin::VfsList { id: req_id, remote_path },
        Duration::from_secs(15),
        prefs,
        expect_vfs_list,
    )?;
    Ok(entries.into_iter().filter(|e| valid_remote_name(&e.name)).collect())
}

/// Downloads a virtual file into `local_dest` (60 s timeout).
pub fn vfs_download(
    plugin_id: &str,
    remote_path: &str,
    local_dest: &Path,
    prefs: &Prefs,
) -> Result<(), String> {
    capability_plugin(plugin_id, prefs, Capability::Vfs)?;
    let remote_path = normalize_remote_path(remote_path, false)?;
    let req_id = next_bridge_id();
    call_bridge(
        plugin_id,
        req_id,
        ToPlugin::VfsDownload {
            id: req_id,
            remote_path,
            local_dest: local_dest.to_path_buf(),
        },
        Duration::from_secs(60),
        prefs,
        expect_vfs_op,
    )
}

/// Uploads `local_src` as `name` into `remote_dir` (60 s timeout).
pub fn vfs_upload(
    plugin_id: &str,
    local_src: &Path,
    remote_dir: &str,
    name: &str,
    overwrite: bool,
    prefs: &Prefs,
) -> Result<(), String> {
    capability_plugin(plugin_id, prefs, Capability::Vfs)?;
    let remote_dir = normalize_remote_path(remote_dir, true)?;
    if !valid_remote_name(name) {
        return Err(tr("Недопустимый путь").into());
    }
    let req_id = next_bridge_id();
    call_bridge(
        plugin_id,
        req_id,
        ToPlugin::VfsUpload {
            id: req_id,
            local_src: local_src.to_path_buf(),
            remote_dir,
            name: name.to_string(),
            overwrite,
        },
        Duration::from_secs(60),
        prefs,
        expect_vfs_op,
    )
}

/// Creates a virtual directory (15 s timeout).
pub fn vfs_mkdir(plugin_id: &str, parent_path: &str, name: &str, prefs: &Prefs) -> Result<(), String> {
    capability_plugin(plugin_id, prefs, Capability::Vfs)?;
    let parent_path = normalize_remote_path(parent_path, true)?;
    if !valid_remote_name(name) {
        return Err(tr("Недопустимый путь").into());
    }
    let req_id = next_bridge_id();
    call_bridge(
        plugin_id,
        req_id,
        ToPlugin::VfsMkdir { id: req_id, parent_path, name: name.to_string() },
        Duration::from_secs(15),
        prefs,
        expect_vfs_op,
    )
}

/// Renames a virtual file or folder inside its parent (15 s timeout).
pub fn vfs_rename(
    plugin_id: &str,
    remote_path: &str,
    new_name: &str,
    prefs: &Prefs,
) -> Result<(), String> {
    capability_plugin(plugin_id, prefs, Capability::Vfs)?;
    let remote_path = normalize_remote_path(remote_path, false)?;
    if !valid_remote_name(new_name) {
        return Err(tr("Недопустимый путь").into());
    }
    let req_id = next_bridge_id();
    call_bridge(
        plugin_id,
        req_id,
        ToPlugin::VfsRename {
            id: req_id,
            remote_path,
            new_name: new_name.to_string(),
        },
        Duration::from_secs(15),
        prefs,
        expect_vfs_op,
    )
}

/// Deletes a virtual file or folder, never the root itself (15 s timeout).
pub fn vfs_delete(plugin_id: &str, remote_path: &str, prefs: &Prefs) -> Result<(), String> {
    capability_plugin(plugin_id, prefs, Capability::Vfs)?;
    let remote_path = normalize_remote_path(remote_path, false)?;
    let req_id = next_bridge_id();
    call_bridge(
        plugin_id,
        req_id,
        ToPlugin::VfsDelete { id: req_id, remote_path },
        Duration::from_secs(15),
        prefs,
        expect_vfs_op,
    )
}
