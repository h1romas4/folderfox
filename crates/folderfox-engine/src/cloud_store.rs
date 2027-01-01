//! The account store: `clouds.json`, keychain secrets, locks and removal.

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::time::SystemTime;

use folderfox_cloud::{CloudKind, CloudProfile, CloudProfiles};

use crate::i18n::{tr, trf};
#[cfg(target_os = "linux")]
use crate::linux_vault as platform_vault;
#[cfg(target_os = "macos")]
use crate::macos_vault as platform_vault;

fn profiles_file() -> Option<PathBuf> {
    crate::util::config_dir().map(|d| d.join("clouds.json"))
}

/// Secrets that could not be stored in the system keychain. They live only in
/// memory for the current session and are never written to `clouds.json`.
static SESSION_SECRETS: std::sync::Mutex<Option<HashMap<String, String>>> = std::sync::Mutex::new(None);

fn session_secret_set(id: &str, secret: &str) {
    let mut g = SESSION_SECRETS.lock().unwrap_or_else(|e| e.into_inner());
    g.get_or_insert_with(HashMap::new).insert(id.to_string(), secret.to_string());
    drop(g);
    invalidate_light_cache();
}

fn session_secret_get(id: &str) -> Option<String> {
    let g = SESSION_SECRETS.lock().unwrap_or_else(|e| e.into_inner());
    g.as_ref().and_then(|m| m.get(id).cloned())
}

fn session_secret_clear(id: &str) {
    let mut g = SESSION_SECRETS.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(m) = g.as_mut() {
        m.remove(id);
    }
    drop(g);
    invalidate_light_cache();
}

/// Protects one secret with the platform keychain. `Err` means it must not be
/// written to disk.
fn protect_for_disk(id: &str, secret: &str) -> Result<String, String> {
    if secret.is_empty() {
        return Ok(String::new());
    }
    #[cfg(windows)]
    {
        let _ = id;
        folderfox_win::vault::protect_secret(secret)
    }
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    {
        platform_vault::protect_secret(id, secret)
    }
    #[cfg(not(any(windows, target_os = "linux", target_os = "macos")))]
    {
        let _ = (id, secret);
        Err("no secret storage on this platform".to_string())
    }
}

struct LightCache {
    profiles: CloudProfiles,
    stamp: Option<(Option<SystemTime>, u64)>,
    checked_at: std::time::Instant,
}

struct UnlockedCache {
    path: Option<PathBuf>,
    profiles: CloudProfiles,
    stamp: Option<(Option<SystemTime>, u64)>,
    rev: u64,
    secret_gens: HashMap<String, u64>,
}

static LIGHT_PROFILES_CACHE: std::sync::Mutex<Option<LightCache>> = std::sync::Mutex::new(None);
static UNLOCKED_PROFILES_CACHE: std::sync::Mutex<Option<UnlockedCache>> = std::sync::Mutex::new(None);
static LIGHT_CACHE_GEN: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
static LIGHT_REFRESHING: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

struct ResetRefreshing;

impl Drop for ResetRefreshing {
    fn drop(&mut self) {
        LIGHT_REFRESHING.store(false, std::sync::atomic::Ordering::Release);
    }
}

fn file_stamp(path: &std::path::Path) -> Option<(Option<SystemTime>, u64)> {
    let m = std::fs::metadata(path).ok()?;
    Some((m.modified().ok(), m.len()))
}

pub fn invalidate_light_cache() {
    let mut g = LIGHT_PROFILES_CACHE.lock().unwrap_or_else(|e| e.into_inner());
    LIGHT_CACHE_GEN.fetch_add(1, std::sync::atomic::Ordering::AcqRel);
    *g = None;
    drop(g);
    *UNLOCKED_PROFILES_CACHE.lock().unwrap_or_else(|e| e.into_inner()) = None;
}

fn commit_light_refresh(expected_gen: u64, profiles: CloudProfiles, stamp: Option<(Option<SystemTime>, u64)>) -> bool {
    let mut g = LIGHT_PROFILES_CACHE.lock().unwrap_or_else(|e| e.into_inner());
    if LIGHT_CACHE_GEN.load(std::sync::atomic::Ordering::Acquire) != expected_gen {
        return false;
    }
    *g = Some(LightCache {
        profiles,
        stamp,
        checked_at: std::time::Instant::now(),
    });
    true
}

/// The accounts as stored, without decrypting any secret (cached in RAM;
/// invalidated on `mutate_profiles_blocking` and refreshed off the UI thread
/// when `clouds.json` is modified externally).
pub fn load_profiles_light() -> CloudProfiles {
    let mut g = LIGHT_PROFILES_CACHE.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(cached) = g.as_mut() {
        let out = cached.profiles.clone();
        if cached.checked_at.elapsed() >= std::time::Duration::from_secs(5)
            && !LIGHT_REFRESHING.swap(true, std::sync::atomic::Ordering::AcqRel)
        {
            cached.checked_at = std::time::Instant::now();
            let prev_stamp = cached.stamp;
            let cache_gen = LIGHT_CACHE_GEN.load(std::sync::atomic::Ordering::Acquire);
            drop(g);
            let spawned = std::thread::Builder::new().name("clouds-cache-check".into()).spawn(move || {
                let _reset = ResetRefreshing;
                if let Some(f) = profiles_file() {
                    let cur_stamp = file_stamp(&f);
                    if cur_stamp != prev_stamp {
                        if let Some(reloaded) = load_profiles_read_only_opt(&f) {
                            commit_light_refresh(cache_gen, reloaded, cur_stamp);
                        }
                    }
                }
            });
            if spawned.is_err() {
                LIGHT_REFRESHING.store(false, std::sync::atomic::Ordering::Release);
            }
        }
        return out;
    }
    let file = profiles_file();
    let stamp = file.as_deref().and_then(file_stamp);
    let loaded = file.map(|f| load_profiles_read_only(&f)).unwrap_or_default();
    *g = Some(LightCache {
        profiles: loaded.clone(),
        stamp,
        checked_at: std::time::Instant::now(),
    });
    loaded
}

/// Profiles whose stored secret could not be read from the keychain (their
/// `secret` is empty and must not be mistaken for "no password").
static LOCKED: std::sync::Mutex<Option<std::collections::HashSet<String>>> = std::sync::Mutex::new(None);

pub fn is_locked(id: &str) -> bool {
    LOCKED.lock().unwrap_or_else(|e| e.into_inner()).as_ref().is_some_and(|s| s.contains(id))
}

fn set_locked(id: &str, locked: bool) {
    let mut g = LOCKED.lock().unwrap_or_else(|e| e.into_inner());
    let set = g.get_or_insert_with(Default::default);
    if locked {
        set.insert(id.to_string());
    } else {
        set.remove(id);
    }
}

/// Loads both decrypted profiles and the exact raw on-disk snapshot (plus
/// in-process secret generations) for optimistic conflict detection in `CloudModal`.
pub fn load_profiles_snapshot() -> (CloudProfiles, CloudProfiles, std::collections::HashMap<String, u64>) {
    let cache_gen = LIGHT_CACHE_GEN.load(std::sync::atomic::Ordering::Acquire);
    let raw = profiles_file().map(|f| load_profiles_read_only(&f)).unwrap_or_default();
    let gens = snapshot_secret_gens();
    let (full, _) = unlock_profiles(raw.clone(), Some(cache_gen));
    (full, raw, gens)
}

pub fn load_profiles() -> CloudProfiles {
    let file = profiles_file();
    let stamp = file.as_deref().and_then(file_stamp);
    let cache_gen = LIGHT_CACHE_GEN.load(std::sync::atomic::Ordering::Acquire);
    let secret_gens = snapshot_secret_gens();
    {
        let g = UNLOCKED_PROFILES_CACHE.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(c) = g.as_ref()
            && c.path == file
            && c.stamp == stamp
            && c.rev == cache_gen
            && c.secret_gens == secret_gens
        {
            return c.profiles.clone();
        }
    }
    let raw = match file.as_deref() {
        Some(f) => match load_profiles_read_only_opt(f) {
            Some(p) => p,
            None => {
                // Keep the last valid snapshot on transient read failure instead of caching empty.
                return UNLOCKED_PROFILES_CACHE
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .as_ref()
                    .map(|c| c.profiles.clone())
                    .unwrap_or_default();
            }
        },
        None => CloudProfiles::default(),
    };
    let (unlocked, had_unlock_err) = unlock_profiles(raw, Some(cache_gen));
    // Never cache a snapshot containing transient keychain unlock errors, so a
    // subsequent call after unlocking the keychain retries immediately.
    if !had_unlock_err {
        let mut g = UNLOCKED_PROFILES_CACHE.lock().unwrap_or_else(|e| e.into_inner());
        if LIGHT_CACHE_GEN.load(std::sync::atomic::Ordering::Acquire) == cache_gen {
            *g = Some(UnlockedCache {
                path: file,
                profiles: unlocked.clone(),
                stamp,
                rev: cache_gen,
                secret_gens,
            });
        }
    }
    unlocked
}

// A profile copied from macOS can reach a backend that still accepts
// legacy plaintext. Never use a Keychain reference as the password.
pub(crate) const MACOS_KEYCHAIN_PREFIX: &str = "folderfox-keychain:";

fn unprotect_from_disk(id: &str, stored: &str) -> Result<String, String> {
    if stored.is_empty() {
        return Ok(String::new());
    }
    if !cfg!(target_os = "macos") && stored.starts_with(MACOS_KEYCHAIN_PREFIX) {
        return Err(tr("Неверная ссылка на запись в Связке ключей.").into());
    }
    #[cfg(windows)]
    {
        let _ = id;
        folderfox_win::vault::unprotect_secret(stored)
    }
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    {
        platform_vault::unprotect_secret(id, stored)
    }
    #[cfg(not(any(windows, target_os = "linux", target_os = "macos")))]
    {
        let _ = id;
        Err(std::io::Error::from(std::io::ErrorKind::Unsupported).to_string())
    }
}

fn unlock_profiles(mut profiles: CloudProfiles, expected_gen: Option<u64>) -> (CloudProfiles, bool) {
    let gen_matches = || expected_gen.is_none_or(|g| LIGHT_CACHE_GEN.load(std::sync::atomic::Ordering::Acquire) == g);
    let mut had_err = false;
    // A secret that cannot be unlocked stays empty: the stored blob or
    // reference must never be sent to a server as a password.
    // Session secrets always win over a locked/rejected keychain entry and
    // must not disable `UNLOCKED_PROFILES_CACHE` or flicker `LOCKED`.
    for p in &mut profiles.profiles {
        if let Some(s) = session_secret_get(&p.id) {
            p.secret = s;
            if gen_matches() {
                set_locked(&p.id, false);
            }
            continue;
        }
        match unprotect_from_disk(&p.id, &p.secret) {
            Ok(plain) => {
                p.secret = plain;
                if gen_matches() {
                    set_locked(&p.id, false);
                }
            }
            Err(e) => {
                had_err = true;
                crate::debug_log!("cloud secret unlock failed for {}: {e}", p.id);
                p.secret.clear();
                if gen_matches() {
                    set_locked(&p.id, true);
                }
            }
        }
    }
    (profiles, had_err)
}

/// What to do with the secret of one account when `clouds.json` is written.
#[derive(Debug, PartialEq, Eq)]
enum SecretOnDisk {
    /// The keychain took it: write this token.
    Token(String),
    /// Write again what the file already holds for an unchanged or locked secret.
    Keep(String),
    /// Leave the disk field empty without clearing any in-memory session secret.
    KeepEmpty,
    /// The user changed the password, but the keychain rejected it: keep the
    /// old disk reference, hold the new secret in memory for this session, and
    /// warn the user.
    KeepSessionFallback(String),
    /// Nothing can be written: the secret lasts until the program is closed.
    SessionOnly,
}

/// `stored` is what `clouds.json` holds for the account now. It is dropped only
/// for a new token, never because the keychain did not answer: the password is
/// still in there, and without the reference it could not be found again.
fn secret_on_disk(
    secret: &str,
    stored: Option<&str>,
    password_changed: bool,
    protect: impl FnOnce(&str) -> Result<String, String>,
) -> SecretOnDisk {
    let stored = stored.filter(|s| !s.is_empty());
    // No password in memory or left blank in an edit: keep whatever is on disk
    // without clearing any session-only fallback secret.
    if secret.is_empty() {
        return stored.map_or(SecretOnDisk::KeepEmpty, |s| SecretOnDisk::Keep(s.to_string()));
    }
    // Password was not changed in this edit and a stored reference already
    // exists on disk: keep it without calling `protect`, so a stale window
    // snapshot never overwrites a password updated elsewhere.
    if !password_changed
        && let Some(s) = stored
    {
        return SecretOnDisk::Keep(s.to_string());
    }
    match (protect(secret), stored) {
        (Ok(token), _) => SecretOnDisk::Token(token),
        (Err(_), Some(s)) if password_changed => SecretOnDisk::KeepSessionFallback(s.to_string()),
        (Err(_), Some(s)) => SecretOnDisk::Keep(s.to_string()),
        (Err(_), None) => SecretOnDisk::SessionOnly,
    }
}

enum SessionUpdate {
    Set(String),
    /// Only populate when no newer session fallback secret is already stored,
    /// so a stale window never overwrites a password changed elsewhere.
    SetIfAbsent(String),
    Clear,
}

fn apply_session_updates(session_updates: Vec<(String, SessionUpdate)>) {
    for (id, update) in session_updates {
        match update {
            SessionUpdate::Set(s) => {
                session_secret_set(&id, &s);
                set_locked(&id, false);
            }
            SessionUpdate::SetIfAbsent(s) => {
                if session_secret_get(&id).is_none() {
                    session_secret_set(&id, &s);
                }
                set_locked(&id, false);
            }
            SessionUpdate::Clear => {
                session_secret_clear(&id);
                set_locked(&id, false);
            }
        }
    }
}

/// Picks what to write to disk and which secrets to keep in memory for each
/// profile, calling `protect` for every secret that must be stored in the
/// system keychain. Pure apart from `protect`, so it can be tested with a
/// failing keychain.
fn plan_profile_secrets(
    to_save: &mut CloudProfiles,
    stored: &CloudProfiles,
    changed_secret_ids: &HashSet<String>,
    mut protect: impl FnMut(&str, &str) -> Result<String, String>,
) -> (Vec<(String, SessionUpdate)>, Vec<String>) {
    let mut unsaved = Vec::new();
    let mut session_updates: Vec<(String, SessionUpdate)> = Vec::new();
    for prof in &mut to_save.profiles {
        let old = stored.find(&prof.id).map(|o| o.secret.as_str());
        let changed = changed_secret_ids.contains(&prof.id);
        match secret_on_disk(&prof.secret, old, changed, |secret| protect(&prof.id, secret)) {
            SecretOnDisk::Token(token) => {
                session_updates.push((prof.id.clone(), SessionUpdate::Clear));
                prof.secret = token;
            }
            SecretOnDisk::Keep(old) => {
                if !prof.secret.is_empty() {
                    session_updates.push((prof.id.clone(), SessionUpdate::SetIfAbsent(prof.secret.clone())));
                }
                prof.secret = old;
            }
            SecretOnDisk::KeepEmpty => {
                prof.secret.clear();
            }
            SecretOnDisk::KeepSessionFallback(old) => {
                session_updates.push((prof.id.clone(), SessionUpdate::Set(prof.secret.clone())));
                prof.secret = old;
                unsaved.push(prof.name.clone());
            }
            SecretOnDisk::SessionOnly => {
                session_updates.push((prof.id.clone(), SessionUpdate::Set(prof.secret.clone())));
                prof.secret = String::new();
                unsaved.push(prof.name.clone());
            }
        }
    }
    (session_updates, unsaved)
}

enum ProfileUpdate {
    Insert(CloudProfile),
    Update {
        profile: CloudProfile,
        /// Exact raw on-disk profile snapshot captured when this window loaded
        /// `clouds.json`; required so an edit can never proceed without a baseline.
        expected_disk: CloudProfile,
        /// In-process secret generation for this profile when the window loaded
        /// (detects Linux libsecret rotations where `secret-tool:<id>` is unchanged).
        expected_secret_gen: u64,
    },
    Remove(String),
}

pub struct ProfileMutation {
    pub saved_id: Option<String>,
    pub unsaved: Vec<String>,
    pub removed: Option<CloudProfile>,
}

/// Serializes read-modify-write cycles on `clouds.json` across windows.
static CLOUDS_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
/// Monotonic per-profile generation bumped whenever a password/secret is
/// explicitly replaced, so concurrent windows detect Linux keychain rotations
/// whose `secret-tool:<id>` disk token string does not change.
static SECRET_GENS: std::sync::Mutex<Option<std::collections::HashMap<String, u64>>> =
    std::sync::Mutex::new(None);

fn secret_gen_of(id: &str) -> u64 {
    SECRET_GENS
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .as_ref()
        .and_then(|m| m.get(id).copied())
        .unwrap_or(0)
}

fn bump_secret_gen(id: &str) {
    let mut g = SECRET_GENS.lock().unwrap_or_else(|e| e.into_inner());
    let map = g.get_or_insert_with(std::collections::HashMap::new);
    let entry = map.entry(id.to_string()).or_insert(0);
    *entry = entry.wrapping_add(1);
}

fn snapshot_secret_gens() -> std::collections::HashMap<String, u64> {
    SECRET_GENS
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clone()
        .unwrap_or_default()
}

/// Strict loader for read-modify-write mutations: treats a missing file as
/// empty, but propagates read/parse errors so a corrupt `clouds.json` is never
/// silently wiped or reported as a successful removal.
fn load_profiles_strict(file: &std::path::Path) -> Result<CloudProfiles, String> {
    let bytes = match std::fs::read(file) {
        Ok(b) => b,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(CloudProfiles::default()),
        Err(e) => return Err(e.to_string()),
    };
    serde_json::from_slice(&bytes).map_err(|e| e.to_string())
}

/// Read-only loader for UI/cache callers: never renames or quarantines a
/// corrupt `clouds.json`, so [`load_profiles_strict`] still fails closed on
/// subsequent writes instead of mistaking a quarantined file for an empty list.
fn load_profiles_read_only_opt(file: &std::path::Path) -> Option<CloudProfiles> {
    match load_profiles_strict(file) {
        Ok(p) => Some(p),
        Err(e) => {
            crate::debug_log!("clouds.json read failed (left untouched on disk): {e}");
            None
        }
    }
}

fn load_profiles_read_only(file: &std::path::Path) -> CloudProfiles {
    load_profiles_read_only_opt(file).unwrap_or_default()
}

fn ensure_unique_id(profiles: &CloudProfiles, desired: &str) -> String {
    if profiles.find(desired).is_none() {
        return desired.to_string();
    }
    for n in 1u64.. {
        let candidate = format!("{desired}-{n}");
        if profiles.find(&candidate).is_none() {
            return candidate;
        }
    }
    unreachable!()
}

/// Applies one change to the freshest `clouds.json`: reloads the file under
/// [`CLOUDS_LOCK`], changes only the one profile, and writes it back
/// atomically. Other profiles saved by another window are kept as they are.
/// Secrets of the changed profile go through [`plan_profile_secrets`]; when
/// the keychain fails, the stored reference is kept and the new secret lives
/// only in memory for this session. Returns the final persisted id and the
/// names of profiles whose secret was not saved.
fn mutate_profiles_in(
    file: &std::path::Path,
    update: ProfileUpdate,
    changed_secret_ids: &HashSet<String>,
    protect: impl FnMut(&str, &str) -> Result<String, String>,
) -> Result<ProfileMutation, String> {
    let _guard = CLOUDS_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let stored = load_profiles_strict(file)?;
    let mut profiles = stored.clone();
    let mut removed = None;
    let mut saved_id = None;
    let mut session_updates = Vec::new();
    let mut unsaved = Vec::new();
    let mut changed = true;
    let mut effective_changed = changed_secret_ids.clone();
    let profile_to_save = match update {
        ProfileUpdate::Insert(mut profile) => {
            let unique_id = ensure_unique_id(&stored, &profile.id);
            if unique_id != profile.id {
                if effective_changed.remove(&profile.id) {
                    effective_changed.insert(unique_id.clone());
                }
                profile.id = unique_id;
            }
            saved_id = Some(profile.id.clone());
            Some(profile)
        }
        ProfileUpdate::Update { profile, expected_disk, expected_secret_gen } => {
            let Some(current) = stored.find(&profile.id) else {
                return Err(trf("Облако «{}» не найдено", &[&profile.id]));
            };
            if &expected_disk != current || expected_secret_gen != secret_gen_of(&profile.id) {
                return Err(tr("Профиль был изменён в другом окне. Обновите данные и сохраните снова.").to_string());
            }
            saved_id = Some(profile.id.clone());
            Some(profile)
        }
        ProfileUpdate::Remove(id) => {
            removed = profiles.find(&id).cloned();
            changed = profiles.remove(&id);
            None
        }
    };
    let mut secret_changed_id = None;
    if let Some(profile) = profile_to_save {
        let id = profile.id.clone();
        if effective_changed.contains(&id) {
            secret_changed_id = Some(id.clone());
        }
        let old = stored.find(&id).cloned();
        let mut single = CloudProfiles { profiles: vec![profile] };
        let old_set = CloudProfiles { profiles: old.into_iter().collect() };
        let (updates, names) = plan_profile_secrets(&mut single, &old_set, &effective_changed, protect);
        // `protect` may already have mutated the system keychain (e.g. Linux
        // `secret-tool`) even if the subsequent `clouds.json` write fails;
        // bump the generation now so other windows never miss the rotation.
        if let Some(ref cid) = secret_changed_id
            && names.is_empty()
        {
            bump_secret_gen(cid);
        }
        session_updates = updates;
        unsaved = names;
        let saved = single.profiles.remove(0);
        profiles.upsert(saved);
    }
    if !changed {
        return Ok(ProfileMutation { saved_id, unsaved, removed });
    }
    let written = crate::util::write_json_atomic(file, &profiles, true).map_err(|e| e.to_string());
    // Apply in-memory session updates only after `clouds.json` is written.
    if written.is_ok() {
        apply_session_updates(session_updates);
        if let Some(id) = secret_changed_id
            && !unsaved.is_empty()
        {
            bump_secret_gen(&id);
        }
    }
    invalidate_light_cache();
    crate::cloud_vfs::invalidate_accounts();
    written.map(|()| ProfileMutation { saved_id, unsaved, removed })
}

fn mutate_profiles_blocking(
    update: ProfileUpdate,
    changed_secret_ids: &HashSet<String>,
) -> Result<ProfileMutation, String> {
    let file = profiles_file().ok_or_else(|| tr("нет папки настроек").to_string())?;
    mutate_profiles_in(&file, update, changed_secret_ids, protect_for_disk)
}

pub fn save_profile_blocking(
    profile: &CloudProfile,
    edit_baseline: Option<(CloudProfile, u64)>,
    changed_secret_ids: &HashSet<String>,
) -> Result<ProfileMutation, String> {
    let update = match edit_baseline {
        None => ProfileUpdate::Insert(profile.clone()),
        Some((expected_disk, expected_secret_gen)) => ProfileUpdate::Update {
            profile: profile.clone(),
            expected_disk,
            expected_secret_gen,
        },
    };
    mutate_profiles_blocking(update, changed_secret_ids)
}

/// The original profile plus, for an SFTP profile whose endpoint is a
/// `~/.ssh/config` alias, the resolved profile whose pool entries must also be
/// evicted.
fn evict_targets_for_sftp(p: &CloudProfile, hosts: &[crate::sshconfig::SshHost]) -> Vec<CloudProfile> {
    let mut out = vec![p.clone()];
    if p.kind == CloudKind::Sftp
        && let Ok(resolved) = crate::cloud_vfs::apply_ssh_alias(p.clone(), hosts)
        && (resolved.endpoint != p.endpoint || resolved.username != p.username)
    {
        out.push(resolved);
    }
    out
}

pub fn evict_profile_credentials(p: &CloudProfile) {
    folderfox_cloud::evict_account(p);
    if p.kind == CloudKind::Sftp {
        for target in evict_targets_for_sftp(p, &crate::sshconfig::hosts()).into_iter().skip(1) {
            folderfox_cloud::evict_account(&target);
        }
    }
}

/// Removes a saved cloud/FTP profile and its stored secret. Blocks (keychain +
/// disk); call from a background worker. Returns `Ok(Some(warning))` when the
/// profile was deleted from disk but clearing its Keychain entry failed.
pub fn remove_profile_blocking(id: &str) -> Result<Option<String>, String> {
    let mutation = mutate_profiles_blocking(ProfileUpdate::Remove(id.to_string()), &HashSet::new())?;
    if let Some(old) = mutation.removed {
        // The list goes first: the keychain entry is dropped only once the
        // account is really gone from the file.
        evict_profile_credentials(&old);
        #[cfg(target_os = "linux")]
        crate::linux_vault::clear_secret(id);
        set_locked(id, false);
        session_secret_clear(id);
        #[cfg(target_os = "macos")]
        if let Err(e) = crate::macos_vault::clear_secret(id, &old.secret) {
            return Ok(Some(e));
        }
    }
    Ok(None)
}

#[cfg(test)]
#[path = "cloud_store_tests.rs"]
mod suites;
