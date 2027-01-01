//! Accounts, profiles, host keys and typed SFTP addresses.

use super::*;

/// What the UI needs to know about an account (no secret).
#[derive(Clone, Debug)]
pub struct Account {
    pub id: String,
    pub name: String,
    pub kind: CloudKind,
}

static ACCOUNTS: Mutex<Option<(Instant, Vec<Account>)>> = Mutex::new(None);

/// Plugin VFS accounts use `plugin:<plugin-id>` as their account id.
pub fn plugin_vfs_id(account: &str) -> Option<&str> {
    account.strip_prefix("plugin:")
}

static PLUGIN_PREFS: std::sync::RwLock<Option<crate::plugin_vfs::Prefs>> = std::sync::RwLock::new(None);

/// Stores the plugin preferences that background cloud operations need.
pub fn set_plugin_prefs(prefs: crate::plugin_vfs::Prefs) {
    let mut guard = PLUGIN_PREFS.write().unwrap_or_else(|e| e.into_inner());
    if guard.as_ref() == Some(&prefs) {
        return;
    }
    *guard = Some(prefs);
    drop(guard);
    invalidate_accounts();
}

pub(super) fn plugin_prefs() -> crate::plugin_vfs::Prefs {
    PLUGIN_PREFS.read().unwrap_or_else(|e| e.into_inner()).clone().unwrap_or_default()
}

pub(super) fn plugin_vfs_for(key: &str) -> Option<String> {
    let id = canonical(key);
    plugin_vfs_id(&id).map(str::to_string)
}

fn current_lang() -> &'static str {
    match crate::i18n::language() {
        0 => "ru",
        2 => "de",
        3 => "zh",
        _ => "en",
    }
}

/// Forgets the cached account list (after adding or removing one).
pub fn invalidate_accounts() {
    *ACCOUNTS.lock().unwrap_or_else(|e| e.into_inner()) = None;
}

/// Active plugin VFS accounts (without touching `clouds.json` or the keychain).
pub fn plugin_vfs_accounts() -> Vec<Account> {
    let prefs = plugin_prefs();
    let lang = current_lang();
    let mut seen = HashSet::new();
    crate::plugin_vfs::plugins()
        .accounts(&prefs, lang)
        .into_iter()
        .filter_map(|(plugin, name)| {
            let id = format!("plugin:{plugin}");
            seen.insert(id.clone()).then(|| Account { id, name, kind: CloudKind::WebDav })
        })
        .collect()
}

/// Accounts from `clouds.json` without touching the keychain; cached briefly.
pub fn accounts() -> Vec<Account> {
    let mut g = ACCOUNTS.lock().unwrap_or_else(|e| e.into_inner());
    if let Some((at, list)) = g.as_ref()
        && at.elapsed() < Duration::from_secs(20)
    {
        return list.clone();
    }
    let mut list: Vec<Account> = crate::cloud_store::load_profiles_light()
        .profiles
        .into_iter()
        .map(|p| Account { id: p.id, name: p.name, kind: p.kind })
        .collect();
    list.extend(ADHOC.lock().unwrap_or_else(|e| e.into_inner()).iter().map(|p| Account { id: p.id.clone(), name: p.name.clone(), kind: p.kind }));
    for acc in plugin_vfs_accounts() {
        if !list.iter().any(|a| a.id == acc.id) {
            list.push(acc);
        }
    }
    *g = Some((Instant::now(), list.clone()));
    list
}

pub(super) fn pick<'a>(list: &'a [Account], key: &str) -> Option<&'a Account> {
    list.iter().find(|a| a.id == key).or_else(|| list.iter().find(|a| a.name.eq_ignore_ascii_case(key)))
}

/// The account for an id or a name. Reserved `plugin:` keys never touch
/// `clouds.json` or match ordinary cloud profiles.
pub fn account(key: &str) -> Option<Account> {
    if plugin_vfs_id(key).is_some() {
        return plugin_vfs_accounts().into_iter().find(|a| a.id == key);
    }
    pick(&accounts(), key).cloned()
}

pub(super) fn account_label(key: &str) -> String {
    account(key).map(|a| a.name).unwrap_or_else(|| key.to_string())
}

/// The account id for a typed id or name. Reserved `plugin:` keys stay
/// isolated from ordinary profiles even when the plugin is absent or disabled.
pub fn canonical(key: &str) -> String {
    if plugin_vfs_id(key).is_some() {
        return key.to_string();
    }
    account(key).map(|a| a.id).unwrap_or_else(|| key.to_string())
}

/// Whether the service can do `op` at `path` (the target folder for upload
/// and new folder, the item for delete and rename). No network access.
pub fn allows(path: &Path, op: Op) -> bool {
    let Some((acc, rel)) = parse(path) else { return false };
    if plugin_vfs_id(&canonical(&acc)).is_some() {
        return true;
    }
    account(&acc).is_none_or(|a| folderfox_cloud::supports(a.kind, op, &rel))
}

/// A folder of an Immich account that shows the library by time.
pub fn is_photo_feed(path: &Path) -> bool {
    parse(path).is_some_and(|(acc, rel)| {
        matches!(rel.trim_matches('/'), folderfox_cloud::immich::ALL_PHOTOS | "Recent")
            && account(&acc).is_some_and(|a| a.kind == CloudKind::Immich)
    })
}

/// A folder of an Immich account that holds photos: the feeds, the favourites
/// and every album.
pub fn is_photo_folder(path: &Path) -> bool {
    parse(path).is_some_and(|(acc, rel)| {
        let rel = rel.trim_matches('/');
        (matches!(rel, folderfox_cloud::immich::ALL_PHOTOS | "Recent" | "Favorites") || rel.starts_with("Albums/"))
            && account(&acc).is_some_and(|a| a.kind == CloudKind::Immich)
    })
}

/// Full profile with its secret (reads the keychain: call off the UI thread).
pub(super) fn profile(key: &str) -> Result<CloudProfile, String> {
    if plugin_vfs_id(key).is_some() || plugin_vfs_id(&canonical(key)).is_some() {
        // Plugin VFS accounts never read clouds.json credentials or keychain secrets.
        return Err(tr("Плагин VFS недоступен").into());
    }
    if let Some(p) = adhoc_find(key) {
        return usable(p);
    }
    let all = crate::cloud_store::load_profiles();
    all.profiles
        .iter()
        .find(|p| p.id == key)
        .or_else(|| all.profiles.iter().find(|p| p.name.eq_ignore_ascii_case(key)))
        .cloned()
        .ok_or_else(|| trf("Облако «{}» не найдено", &[&key]))
        .and_then(usable)
}

/// Refuses a profile whose secret could not be read from the keychain (the
/// stored blob must never be sent as a password).
pub fn usable(p: CloudProfile) -> Result<CloudProfile, String> {
    if p.secret.is_empty() && crate::cloud_store::is_locked(&p.id) {
        return Err(trf("Пароль облака «{}» недоступен: хранилище секретов заблокировано", &[&p.name]));
    }
    if p.kind == CloudKind::Sftp {
        init_sftp();
        return apply_ssh_alias(p, &crate::sshconfig::hosts());
    }
    Ok(p)
}

// -------------------------------------------------------------------- sftp

/// Fills an SFTP account's server, port, user and key from a `~/.ssh/config`
/// alias when its server text is one (values typed in the account win), with
/// the servers its ProxyJump names. An alias with a ProxyCommand is refused:
/// connecting to its HostName directly would reach the wrong place or nothing.
pub fn apply_ssh_alias(mut p: CloudProfile, hosts: &[crate::sshconfig::SshHost]) -> Result<CloudProfile, String> {
    let (host, port) = folderfox_cloud::sftp::parse_endpoint(&p.endpoint);
    let explicit_port = p.endpoint.trim().rsplit_once(':').is_some_and(|(_, t)| t.parse::<u16>().is_ok());
    let Some(h) = hosts.iter().find(|h| h.alias.eq_ignore_ascii_case(&host)) else { return Ok(p) };
    p.jumps = jumps(h, hosts, 0)?;
    let port = if explicit_port { port } else { h.port.unwrap_or(22) };
    p.endpoint = format!("{}:{port}", h.hostname);
    if p.username.is_empty() {
        p.username = h.user.clone().unwrap_or_default();
    }
    if p.key_file.is_empty()
        && let Some(f) = &h.identity_file
    {
        p.key_file = key_path(f);
    }
    Ok(p)
}

fn key_path(f: &str) -> String {
    let home = f.strip_prefix("~/").and_then(|rest| Some(dirs::home_dir()?.join(rest).to_string_lossy().into_owned()));
    home.unwrap_or_else(|| f.to_string())
}

/// The servers on the way to `h`, the first one to connect to first.
pub(super) fn jumps(
    h: &crate::sshconfig::SshHost,
    hosts: &[crate::sshconfig::SshHost],
    depth: usize,
) -> Result<Vec<folderfox_cloud::Jump>, String> {
    if !h.needs_proxy {
        return Ok(Vec::new());
    }
    let Some(list) = h.jump.as_ref().filter(|_| depth < 8) else {
        return Err(trf("Для хоста «{}» нужен ProxyCommand — не поддерживается", &[&h.alias]));
    };
    let mut out = Vec::new();
    for (i, hop) in list.split(',').map(str::trim).filter(|s| !s.is_empty()).enumerate() {
        let hop = hop.strip_prefix("ssh://").unwrap_or(hop);
        let (user, server) = hop.rsplit_once('@').unwrap_or(("", hop));
        let (host, port) = folderfox_cloud::sftp::parse_endpoint(server);
        let explicit = server.rsplit_once(':').is_some_and(|(_, t)| t.parse::<u16>().is_ok());
        let alias = hosts.iter().find(|a| a.alias.eq_ignore_ascii_case(&host));
        // The way to the first one may itself lead through others.
        if i == 0
            && let Some(a) = alias
        {
            out = jumps(a, hosts, depth + 1)?;
        }
        let port = if explicit { port } else { alias.and_then(|a| a.port).unwrap_or(22) };
        let name = alias.map_or(host.as_str(), |a| a.hostname.as_str());
        // An IPv6 address needs its brackets back.
        let name = if name.contains(':') { format!("[{name}]") } else { name.to_string() };
        out.push(folderfox_cloud::Jump {
            endpoint: format!("{name}:{port}"),
            username: if user.is_empty() { alias.and_then(|a| a.user.clone()).unwrap_or_default() } else { user.into() },
            key_file: alias.and_then(|a| a.identity_file.as_deref()).map(key_path).unwrap_or_default(),
        });
    }
    Ok(out)
}

/// A question about an unknown SFTP server waiting for the user.
pub struct HostKeyRequest {
    pub query: folderfox_cloud::sftp::HostKeyQuery,
    pub reply: std::sync::mpsc::Sender<bool>,
}

static HOSTKEY: Mutex<Vec<HostKeyRequest>> = Mutex::new(Vec::new());

/// The next pending trust question (the window shows a dialog for it).
pub fn take_hostkey_request() -> Option<HostKeyRequest> {
    let mut g = HOSTKEY.lock().unwrap_or_else(|e| e.into_inner());
    (!g.is_empty()).then(|| g.remove(0))
}

fn init_sftp() {
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| {
        folderfox_cloud::sftp::set_host_key_prompt(|q| {
            let (tx, rx) = std::sync::mpsc::channel();
            HOSTKEY.lock().unwrap_or_else(|e| e.into_inner()).push(HostKeyRequest { query: q.clone(), reply: tx });
            // No answer (no window, dialog dismissed) means no.
            rx.recv_timeout(Duration::from_secs(120)).unwrap_or(false)
        });
    });
}

/// Accounts typed as `sftp://user@host/path` addresses: kept in memory only.
static ADHOC: Mutex<Vec<CloudProfile>> = Mutex::new(Vec::new());

/// The `cloud://` location for a typed `sftp://` address (Windows has no GVfs
/// for it). The login (a password in the address included) lives only in
/// memory; `~/.ssh/config` aliases, keys and the agent apply.
pub fn adhoc_sftp(text: &str) -> Option<PathBuf> {
    let u = folderfox_cloud::sftp::parse_uri(text)?;
    let base = format!("sftp-{}", short_hash(&format!("{}@{}:{}", u.user, u.host, u.port), ""));
    let endpoint = if u.port == 22 { u.host.clone() } else { format!("{}:{}", u.host, u.port) };
    let mut g = ADHOC.lock().unwrap_or_else(|e| e.into_inner());
    // The id comes from user@host:port; a different password for the same
    // address gets its own account (id + counter) instead of reusing one.
    let mut id = base.clone();
    let mut n = 1;
    loop {
        match g.iter().find(|p| p.id == id) {
            Some(p) if p.username == u.user && p.endpoint == endpoint && p.secret == u.password => break,
            Some(_) => {
                n += 1;
                id = format!("{base}-{n}");
            }
            None => {
                let name = if u.user.is_empty() { u.host.clone() } else { format!("{}@{}", u.user, u.host) };
                g.push(CloudProfile {
                    id: id.clone(),
                    name,
                    kind: CloudKind::Sftp,
                    endpoint: endpoint,
                    username: u.user.clone(),
                    secret: u.password.clone(),
                    root_path: String::new(),
                    insecure_tls: false,
                    key_file: String::new(),
                    jumps: Vec::new(),
                });
                break;
            }
        }
    }
    drop(g);
    invalidate_accounts();
    Some(make(&id, &u.path))
}

pub(super) fn adhoc_find(key: &str) -> Option<CloudProfile> {
    ADHOC.lock().unwrap_or_else(|e| e.into_inner()).iter().find(|p| p.id == key).cloned()
}

/// A readable text for an error of the cloud crate.
pub fn describe_err(e: &str) -> String {
    if folderfox_cloud::is_unsupported(e) {
        tr("Облако не поддерживает это действие здесь").into()
    } else if folderfox_cloud::is_cancelled(e) {
        tr("отменено").into()
    } else {
        crate::i18n::say(e)
    }
}

// ---------------------------------------------------------------- changes
