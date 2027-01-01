//! Unpacking: paths, conflicts, budgets and passwords.

use super::*;

/// Path under `target` for an archive path below `inner`, refusing `..` or drive prefixes.
fn out_path(target: &Path, inner: &str, path: &str) -> Option<PathBuf> {
    let rest = if path == inner { "" } else { path.strip_prefix(&format!("{inner}/"))? };
    if rest.is_empty() {
        return Some(target.to_path_buf());
    }
    let rel = safe_archive_rel(rest)?;
    Some(target.join(rel))
}

pub(super) fn free_name(path: PathBuf) -> io::Result<PathBuf> {
    match std::fs::symlink_metadata(&path) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(path),
        Err(e) => return Err(e),
        Ok(_) => {}
    }
    let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    let dir = path.parent().map(Path::to_path_buf).unwrap_or_default();
    const MAX_CANDIDATES: u32 = 100_000;
    for n in 1..=MAX_CANDIDATES {
        let candidate = dir.join(format!("{name} ({n})"));
        match std::fs::symlink_metadata(&candidate) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(candidate),
            Err(e) => return Err(e),
            Ok(_) => {}
        }
    }
    Err(io::Error::new(
        io::ErrorKind::AlreadyExists,
        trf("Не удалось подобрать свободное имя для «{}»", &[&name]),
    ))
}

/// Extracts `inner` (a file or a folder) into the folder `dest`; returns
/// what was created.
pub fn extract(arc: &Path, inner: &str, dest: &Path) -> Result<PathBuf, String> {
    let prefix = format!("{inner}/");
    if let Ok(items) = index(arc) {
        let total = items
            .iter()
            .filter(|i| !i.is_dir && (i.path == inner || i.path.starts_with(&prefix)))
            .fold(0u64, |a, i| a.saturating_add(i.size));
        check_extract_budget(total, dest, MAX_EXTRACT_BYTES)?;
    }
    extract_limited(arc, inner, dest, MAX_EXTRACT_BYTES)
}

/// `extract` that fails once more than `limit` bytes would be written.
pub fn extract_limited(arc: &Path, inner: &str, dest: &Path, limit: u64) -> Result<PathBuf, String> {
    extract_limited_observed(arc, inner, dest, limit, None, &NoObserver).map_err(|e| archive_err_string(e, None))
}

/// Whether unpacking would strew several items over a folder.
pub fn many_tops(arc: &Path) -> bool {
    let Ok(items) = index(arc) else { return false };
    let mut tops = items.iter().filter_map(|i| i.path.split('/').find(|p| !p.is_empty() && *p != "."));
    let first = tops.next();
    tops.any(|t| Some(t) != first)
}

/// (unpacked bytes, file count) of `inner` (a file or a folder) in the archive.
pub fn inner_totals(arc: &Path, inner: &str) -> Option<(u64, u64)> {
    let prefix = format!("{inner}/");
    index(arc).ok().map(|items| {
        items
            .iter()
            .filter(|i| !i.is_dir && (i.path == inner || i.path.starts_with(&prefix)))
            .fold((0u64, 0u64), |(b, n), i| (b.saturating_add(i.size), n + 1))
    })
}

/// `extract` that reports progress to `obs` and stops with
/// `folderfox_archive::CANCELLED` when it asks to; the file being written is removed.
pub fn extract_observed(
    arc: &Path,
    inner: &str,
    dest: &Path,
    password: Option<&str>,
    obs: &dyn Observer,
) -> Result<PathBuf, ArchiveError> {
    if let Some((total, _)) = inner_totals(arc, inner) {
        check_extract_budget(total, dest, MAX_EXTRACT_BYTES)?;
    }
    // A solid 7z stream may have emitted earlier entries before detecting a
    // missing password. Keep retries private so they never merge with an old
    // directory or leave a partial tree under a second name.
    if password.is_none() && kind_of(arc) != Kind::SevenZ {
        return extract_limited_observed(arc, inner, dest, MAX_EXTRACT_BYTES, None, obs);
    }
    if obs.cancelled() {
        return Err(ArchiveError::Cancelled);
    }
    std::fs::create_dir_all(dest)?;
    let staging = tempfile::Builder::new().prefix(".folderfox-unpack-").tempdir_in(dest)?;
    let out = extract_limited_observed(arc, inner, staging.path(), MAX_EXTRACT_BYTES, password, obs)?;
    if obs.cancelled() {
        return Err(ArchiveError::Cancelled);
    }
    let name = out.file_name().ok_or_else(|| ArchiveError::Other(tr("недопустимое имя в архиве").to_string()))?;
    let target = free_name(dest.join(name))?;
    folderfox_core::fsmove::rename_no_replace(&out, &target)?;
    Ok(target)
}

fn extract_limited_observed(
    arc: &Path,
    inner: &str,
    dest: &Path,
    limit: u64,
    password: Option<&str>,
    obs: &dyn Observer,
) -> Result<PathBuf, ArchiveError> {
    let mut span = folderfox_core::perf::span("archive.extract");
    // Totals come from the cached listing, only when the line is wanted.
    if span.on()
        && let Some((bytes, files)) = inner_totals(arc, inner)
    {
        span.items(files);
        span.bytes(bytes);
    }
    let result = extract_inner(arc, inner, dest, limit, password, obs);
    span.result(&result);
    if matches!(result, Err(ArchiveError::Cancelled)) {
        span.outcome("cancelled");
    }
    result
}

fn extract_inner(
    arc: &Path,
    inner: &str,
    dest: &Path,
    limit: u64,
    password: Option<&str>,
    obs: &dyn Observer,
) -> Result<PathBuf, ArchiveError> {
    if obs.cancelled() {
        return Err(ArchiveError::Cancelled);
    }
    match kind_of(arc) {
        Kind::Rar => return folderfox_archive::rar::extract(arc, inner, dest, password, limit, obs),
        Kind::Iso => return folderfox_archive::iso::extract_limited(arc, inner, dest, limit, obs),
        _ => {}
    }
    let motw = folderfox_archive::read_motw(arc);
    let name = inner.rsplit('/').next().unwrap_or(inner);
    let safe_name = safe_archive_rel(name)
        .ok_or_else(|| ArchiveError::Other(tr("недопустимое имя в архиве").to_string()))?;
    let target = free_name(dest.join(safe_name))?;
    if !crate::util::path_starts_with(&target, dest) {
        return Err(ArchiveError::Other(tr("недопустимое имя в архиве").to_string()));
    }
    let skipped = SkipCounts::default();
    let prefix = format!("{inner}/");
    let wanted = |raw: &str| {
        let p = clean(raw);
        if !(p == inner || p.starts_with(&prefix)) {
            return None;
        }
        if let Some(why) = unsafe_reason(&p) {
            skipped.note(why);
            return None;
        }
        Some(p)
    };
    unpack_with_password(
        arc,
        dest,
        &wanted,
        &|p| out_path(&target, inner, p),
        limit,
        password,
        motw.as_deref(),
        obs,
        None,
    )?;
    if let Some(err) = skipped.unpack_error() {
        return Err(ArchiveError::Other(err));
    }
    Ok(target)
}

/// The archive name without its archive extension: "a.tar.gz" → "a".
pub fn stem(arc: &Path) -> String {
    let name = arc.file_name().unwrap_or_default().to_string_lossy().into_owned();
    let lower = name.to_lowercase();
    let cut = [".zip", ".7z", ".zip.001", ".7z.001", ".rar", ".iso", ".udf"]
        .iter()
        .find(|s| lower.ends_with(*s))
        .map(|s| s.len())
        .or_else(|| stream_of(&lower).map(|(s, _, _)| s.len()))
        .unwrap_or(0);
    let stem = &name[..name.len() - cut];
    if folderfox_archive::is_safe_component(stem) {
        stem.to_string()
    } else if folderfox_archive::is_safe_component(&name) {
        name
    } else {
        "archive".into()
    }
}

/// A relative path of plain components only.
pub(super) fn safe_rel(p: &str) -> Option<&Path> {
    safe_archive_rel(p)
}

/// Sentinel prefix returned when an archive needs a password or the given password was wrong.
pub const PASSWORD_REQUIRED_PREFIX: &str = "PASSWORD_REQUIRED:";

/// Returns `true` if `err` indicates an encrypted archive requiring a password (or wrong password).
/// Only the sentinel prefix and the exact localized archive password phrases
/// match: an ordinary failure whose message names a file like `password.txt`
/// must never trigger a password prompt.
pub fn is_password_error(err: &str) -> bool {
    if err.contains(PASSWORD_REQUIRED_PREFIX) {
        return true;
    }
    let phrases = [
        tr("архив защищён паролем"),
        tr("Архив защищён паролем"),
        tr("неверный пароль"),
        tr("Неверный пароль архива"),
    ];
    phrases.contains(&err)
}

/// Localized message for a password error, carrying the sentinel prefix used
/// to ask the user for a password.
fn password_error_text(password: Option<&str>) -> String {
    let what = if password.is_some() { tr("неверный пароль") } else { tr("архив защищён паролем") };
    format!("{PASSWORD_REQUIRED_PREFIX} {what}")
}

/// Converts a typed archive error for the string-based API. Password errors
/// get the sentinel prefix (when `password` is given, "wrong password").
fn archive_err_string(err: ArchiveError, password: Option<&str>) -> String {
    if err.is_password_required() {
        password_error_text(password)
    } else {
        err.to_string()
    }
}

/// Like `archive_err_string` without the sentinel, for operations (add,
/// rewrite) that show the message directly instead of asking for a password.
pub(super) fn archive_err_plain(err: ArchiveError) -> String {
    if err.is_password_required() {
        tr("архив защищён паролем").to_string()
    } else {
        err.to_string()
    }
}

/// Unpacks the whole archive into the folder `dest`. With `subfolder`
/// into a new folder named after the archive, else straight into `dest`;
/// names already taken there get " (1)", " (2)"... Returns the new
/// folder, or `dest`.
#[allow(dead_code)]
pub fn extract_all(arc: &Path, dest: &Path, subfolder: bool) -> Result<PathBuf, String> {
    extract_all_with_password(arc, dest, subfolder, None)
}

/// Default cap on the declared unpacked size of a normal (non-preview) extraction.
pub const MAX_EXTRACT_BYTES: u64 = 50 * 1024 * 1024 * 1024;

/// Fails when the archive declares more unpacked data than `max` bytes or than
/// the destination volume has free, so extraction cannot silently fill a disk.
/// Archives whose index cannot be read are not checked here (the declared size
/// is unknown); their writes stay exclusive and partial files are removed.
pub(super) fn check_extract_budget(total: u64, dest: &Path, max: u64) -> Result<(), String> {
    if total > max {
        return Err(trf(
            "Распакованный размер архива ({}) превышает допустимый предел ({})",
            &[&crate::fs::format_size(total), &crate::fs::format_size(max)],
        ));
    }
    let probe = dest
        .ancestors()
        .find(|a| a.exists())
        .map(Path::to_path_buf)
        .unwrap_or_else(|| dest.to_path_buf());
    if let Some((free, _)) = crate::fs::space_of(&probe)
        && total > free
    {
        return Err(trf(
            "Недостаточно места: нужно {}, свободно {}",
            &[&crate::fs::format_size(total), &crate::fs::format_size(free)],
        ));
    }
    Ok(())
}

/// After a password failure the new folder is empty: remove it so a retry
/// does not land in "name (1)". Only a folder created by this extraction is
/// removed; a pre-existing destination/merge folder is always kept.
pub(super) fn drop_if_password_error(err: &ArchiveError, target: &Path, created: bool) {
    if err.is_password_required() && created {
        let _ = std::fs::remove_dir(target);
    }
}

fn declared_total(arc: &Path) -> Option<u64> {
    declared_totals(arc).map(|(bytes, _)| bytes)
}

/// (unpacked bytes, file count) the archive declares, when its index can be
/// read (an archive with encrypted headers cannot, so progress is unknown).
pub fn declared_totals(arc: &Path) -> Option<(u64, u64)> {
    index(arc).ok().map(|items| {
        items
            .iter()
            .filter(|i| !i.is_dir)
            .fold((0u64, 0u64), |(b, n), i| (b.saturating_add(i.size), n + 1))
    })
}

/// Unpacks the whole archive with an optional password (ZIP AES/ZipCrypto, 7z AES-256, RAR).
pub fn extract_all_with_password(
    arc: &Path,
    dest: &Path,
    subfolder: bool,
    password: Option<&str>,
) -> Result<PathBuf, String> {
    extract_all_observed(arc, dest, subfolder, password, &NoObserver)
}

/// What to do when an extracted target already exists.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ExtractConflict {
    /// Overwrite an existing regular file atomically. Symlinks and folders are
    /// never replaced; they get a free name instead.
    Replace,
    /// Do not extract this entry.
    Skip,
    /// Keep the existing target and extract under a free name (" (1)", ...).
    Rename,
    /// Stop extraction with `folderfox_archive::CANCELLED`.
    Cancel,
}

/// Keep every replacement in insertion order, including duplicate temp paths.
/// The optional index only answers membership queries under the same lock.
#[derive(Default)]
pub(super) struct PendingReplacements {
    entries: Vec<(PathBuf, PathBuf)>,
    pub(super) temps: Option<std::collections::HashSet<PathBuf>>,
}

impl PendingReplacements {
    pub(super) const LINEAR_LIMIT: usize = 8;

    pub(super) fn contains(&self, path: &Path) -> bool {
        match &self.temps {
            Some(temps) => temps.contains(path),
            None => self.entries.iter().any(|(tmp, _)| tmp == path),
        }
    }

    pub(super) fn push(&mut self, entry: (PathBuf, PathBuf)) {
        if let Some(temps) = &mut self.temps {
            temps.insert(entry.0.clone());
        }
        self.entries.push(entry);
        if self.temps.is_none() && self.entries.len() > Self::LINEAR_LIMIT {
            self.temps = Some(self.entries.iter().map(|(tmp, _)| tmp.clone()).collect());
        }
    }

    pub(super) fn take(&mut self) -> Vec<(PathBuf, PathBuf)> {
        std::mem::take(self).entries
    }
}

/// State of an interactive extraction: answers conflicts, remaps entries
/// below renamed folders, and remembers files waiting for their atomic replace.
pub(super) struct ExtractResolver<'a> {
    on_conflict: &'a dyn Fn(&str, &Path) -> ExtractConflict,
    pending: Mutex<PendingReplacements>,
    dirs: Mutex<HashMap<PathBuf, PathBuf>>,
    skipped: Mutex<std::collections::HashSet<PathBuf>>,
    cancelled: std::sync::atomic::AtomicBool,
}

impl<'a> ExtractResolver<'a> {
    pub(super) fn new(on_conflict: &'a dyn Fn(&str, &Path) -> ExtractConflict) -> Self {
        Self {
            on_conflict,
            pending: Mutex::default(),
            dirs: Mutex::new(HashMap::new()),
            skipped: Mutex::new(std::collections::HashSet::new()),
            cancelled: std::sync::atomic::AtomicBool::new(false),
        }
    }

    pub(super) fn is_cancelled(&self) -> bool {
        self.cancelled.load(std::sync::atomic::Ordering::Relaxed)
    }

    /// Maps a logical destination path through renamed/skipped parent folders.
    fn remap(&self, logical: &Path) -> Option<PathBuf> {
        // Hashing every ancestor can be quadratic in depth. Scan small tables
        // and unusually deep paths, and avoid counting depth for empty tables.
        let mut depth = None;
        let mut use_index = |len: usize| {
            len >= 8 && *depth.get_or_insert_with(|| logical.components().take(33).count()) <= 32
        };
        // Absolute paths stop at the root, but an empty prefix matches them too.
        let prefixes = || logical.ancestors().chain(std::iter::once(Path::new("")));
        let skipped = self.skipped.lock().unwrap_or_else(|e| e.into_inner());
        let skip = if use_index(skipped.len()) {
            prefixes().any(|p| skipped.contains(p))
        } else {
            skipped.iter().any(|p| logical.starts_with(p))
        };
        if skip {
            return None;
        }
        drop(skipped);
        let dirs = self.dirs.lock().unwrap_or_else(|e| e.into_inner());
        let best = if use_index(dirs.len()) {
            prefixes().find_map(|p| dirs.get_key_value(p))
        } else {
            dirs.iter()
                .filter(|(from, _)| logical.starts_with(from))
                .max_by_key(|(from, _)| from.components().count())
        };
        match best {
            Some((from, to)) => {
                let rest = logical.strip_prefix(from).unwrap_or_else(|_| Path::new(""));
                if rest.as_os_str().is_empty() {
                    Some(to.clone())
                } else {
                    Some(to.join(rest))
                }
            }
            None => Some(logical.to_path_buf()),
        }
    }

    /// Resolves an existing destination for `logical`; `None` means skip it.
    /// A folder meeting an existing folder is merged into it without asking.
    pub(super) fn resolve(&self, logical: &Path, is_dir: bool) -> Result<Option<PathBuf>, ArchiveError> {
        self.resolve_with(logical, is_dir, true)
    }

    /// `resolve` for the new folder of a format that is unpacked without this
    /// resolver (RAR, ISO): files already there would silently get "name (2)"
    /// copies, so an existing folder is asked about like a file.
    pub(super) fn resolve_unmerged_folder(&self, logical: &Path) -> Result<Option<PathBuf>, ArchiveError> {
        self.resolve_with(logical, true, false)
    }

    fn resolve_with(&self, logical: &Path, is_dir: bool, merge_folders: bool) -> Result<Option<PathBuf>, ArchiveError> {
        if self.is_cancelled() {
            return Err(ArchiveError::Cancelled);
        }
        let Some(actual) = self.remap(logical) else { return Ok(None) };
        // A hidden replacement temp is reserved for its own entry.
        if self.pending.lock().unwrap_or_else(|e| e.into_inner()).contains(&actual) {
            return Ok(Some(actual));
        }
        let meta = match std::fs::symlink_metadata(&actual) {
            Ok(m) => m,
            Err(_) => return Ok(Some(actual)),
        };
        // An extracted folder meeting an existing real folder is a merge, not
        // a conflict; only files (or a folder colliding with a non-folder) ask.
        if merge_folders && is_dir && meta.is_dir() && !meta.file_type().is_symlink() {
            return Ok(Some(actual));
        }
        let choice = (self.on_conflict)(&crate::fs::display_name(&actual), &actual);
        match choice {
            ExtractConflict::Cancel => {
                self.cancelled.store(true, std::sync::atomic::Ordering::Relaxed);
                Err(ArchiveError::Cancelled)
            }
            ExtractConflict::Skip => {
                if is_dir {
                    self.skipped.lock().unwrap_or_else(|e| e.into_inner()).insert(logical.to_path_buf());
                }
                Ok(None)
            }
            ExtractConflict::Rename => {
                let renamed = free_name(actual)?;
                if is_dir {
                    self.dirs.lock().unwrap_or_else(|e| e.into_inner()).insert(logical.to_path_buf(), renamed.clone());
                }
                Ok(Some(renamed))
            }
            ExtractConflict::Replace => {
                // Only an existing regular file may be replaced: a symlink or
                // folder (or a folder entry colliding with a file) is renamed.
                if is_dir || !meta.file_type().is_file() || meta.file_type().is_symlink() {
                    let renamed = free_name(actual)?;
                    if is_dir {
                        self.dirs.lock().unwrap_or_else(|e| e.into_inner()).insert(logical.to_path_buf(), renamed.clone());
                    }
                    Ok(Some(renamed))
                } else {
                    let tmp = hidden_temp_for(&actual);
                    self.pending.lock().unwrap_or_else(|e| e.into_inner()).push((tmp.clone(), actual));
                    Ok(Some(tmp))
                }
            }
        }
    }

    fn cleanup(&self) {
        let mut pending = self.pending.lock().unwrap_or_else(|e| e.into_inner());
        for (tmp, _) in pending.take() {
            let _ = std::fs::remove_file(tmp);
        }
    }

    /// Atomically moves finished replacement temps over their targets. Any
    /// leftover temp is removed on error, so the old files stay untouched.
    pub(super) fn finalize(&self, motw: Option<&[u8]>) -> Result<(), ArchiveError> {
        let pending = self.pending.lock().unwrap_or_else(|e| e.into_inner()).take();
        for (i, (tmp, target)) in pending.iter().enumerate() {
            // Never follow or replace a symlink/folder that appeared meanwhile.
            let target_now = match std::fs::symlink_metadata(target) {
                Ok(m) if m.file_type().is_file() && !m.file_type().is_symlink() => target.clone(),
                Ok(_) => match free_name(target.clone()) {
                    Ok(p) => p,
                    Err(e) => {
                        for (rest, _) in pending.iter().skip(i) {
                            let _ = std::fs::remove_file(rest);
                        }
                        return Err(e.into());
                    }
                },
                Err(e) if e.kind() == io::ErrorKind::NotFound => target.clone(),
                Err(e) => {
                    for (rest, _) in pending.iter().skip(i) {
                        let _ = std::fs::remove_file(rest);
                    }
                    return Err(e.into());
                }
            };
            if let Err(e) = replace_file(tmp, &target_now) {
                let _ = std::fs::remove_file(tmp);
                for (rest, _) in pending.iter().skip(i + 1) {
                    let _ = std::fs::remove_file(rest);
                }
                return Err(ArchiveError::Other(e));
            }
            // Any Undo/Redo entry pointing at the replaced file must be
            // invalidated so Ctrl+Z / Ctrl+Y cannot move the newly extracted file.
            // MOTW was already written onto `tmp` before restoring its mtime,
            // so rewriting it here would clobber LastWriteTime on Windows.
            crate::history::invalidate_replaced(std::slice::from_ref(&target_now));
            let _ = motw;
        }
        Ok(())
    }
}

/// A fresh hidden temp path next to `target`, for an atomic replacement.
fn hidden_temp_for(target: &Path) -> PathBuf {
    let mut tmp = part_of(target, "part");
    while std::fs::symlink_metadata(&tmp).is_ok() {
        tmp = part_of(target, "part");
    }
    tmp
}

/// Atomically renames `from` over `to` (retrying briefly on Windows, where an
/// indexer or antivirus may hold the existing file).
fn replace_file(from: &Path, to: &Path) -> Result<(), String> {
    let mut last = None;
    for attempt in 0..8u32 {
        match std::fs::rename(from, to) {
            Ok(()) => return Ok(()),
            Err(e) if cfg!(windows) && e.kind() == io::ErrorKind::PermissionDenied && attempt < 7 => {
                last = Some(e);
                std::thread::sleep(Duration::from_millis(15));
            }
            Err(e) => return Err(e.to_string()),
        }
    }
    Err(last.map(|e| e.to_string()).unwrap_or_else(|| "rename".into()))
}

/// `extract_all_with_password` that reports progress to `obs` and stops with
/// `folderfox_archive::CANCELLED` when it asks to. Files written completely stay;
/// the one being written is removed.
pub fn extract_all_observed(
    arc: &Path,
    dest: &Path,
    subfolder: bool,
    password: Option<&str>,
    obs: &dyn Observer,
) -> Result<PathBuf, String> {
    extract_all_interactive(arc, dest, subfolder, password, obs, None)
}

/// Like `extract_all_observed`, but asks `on_conflict(name, target)` whenever
/// a target already exists (with `None`: rename to a free name, as before).
pub fn extract_all_interactive(
    arc: &Path,
    dest: &Path,
    subfolder: bool,
    password: Option<&str>,
    obs: &dyn Observer,
    on_conflict: Option<&dyn Fn(&str, &Path) -> ExtractConflict>,
) -> Result<PathBuf, String> {
    let mut span = folderfox_core::perf::span("archive.extract_all");
    if span.on()
        && let Some((bytes, files)) = declared_totals(arc)
    {
        span.items(files);
        span.bytes(bytes);
    }
    let resolver = on_conflict.map(ExtractResolver::new);
    let result = extract_all_with_resolver(arc, dest, subfolder, password, obs, resolver.as_ref());
    if result.is_err()
        && let Some(r) = &resolver
    {
        r.cleanup();
    }
    span.result(&result);
    if matches!(result, Err(ArchiveError::Cancelled)) {
        span.outcome("cancelled");
    }
    result.map_err(|e| archive_err_string(e, password))
}

fn extract_all_with_resolver(
    arc: &Path,
    dest: &Path,
    subfolder: bool,
    password: Option<&str>,
    obs: &dyn Observer,
    resolver: Option<&ExtractResolver<'_>>,
) -> Result<PathBuf, ArchiveError> {
    if obs.cancelled() {
        return Err(ArchiveError::Cancelled);
    }
    if let Some(total) = declared_total(arc) {
        check_extract_budget(total, dest, MAX_EXTRACT_BYTES).map_err(ArchiveError::Other)?;
    }
    match kind_of(arc) {
        Kind::Rar => {
            let base = dest.join(stem(arc));
            let target = if subfolder {
                match resolver {
                    Some(r) => match r.resolve_unmerged_folder(&base)? {
                        Some(p) => p,
                        None => return Ok(base),
                    },
                    None => free_name(base)?,
                }
            } else {
                dest.to_path_buf()
            };
            let existed = std::fs::symlink_metadata(&target).is_ok();
            std::fs::create_dir_all(&target)?;
            let created = !existed;
            if let Err(e) = folderfox_archive::rar::extract(arc, "", &target, password, MAX_EXTRACT_BYTES, obs) {
                drop_if_password_error(&e, &target, created);
                return Err(e);
            }
            if let Some(r) = resolver {
                r.finalize(None)?;
            }
            return Ok(target);
        }
        Kind::Iso => {
            let base = dest.join(stem(arc));
            let target = if subfolder {
                match resolver {
                    Some(r) => match r.resolve_unmerged_folder(&base)? {
                        Some(p) => p,
                        None => return Ok(base),
                    },
                    None => free_name(base)?,
                }
            } else {
                dest.to_path_buf()
            };
            let existed = std::fs::symlink_metadata(&target).is_ok();
            std::fs::create_dir_all(&target)?;
            let created = !existed;
            if let Err(e) = folderfox_archive::iso::extract_limited(arc, "", &target, MAX_EXTRACT_BYTES, obs) {
                drop_if_password_error(&e, &target, created);
                return Err(e);
            }
            if let Some(r) = resolver {
                r.finalize(None)?;
            }
            return Ok(target);
        }
        _ => {}
    }
    let motw = folderfox_archive::read_motw(arc);
    let skip_counts = SkipCounts::default();
    let wanted = |raw: &str| {
        let c = clean(raw);
        // Tar archives often contain a "." / "./" root entry; it carries no
        // data and is not a skipped item.
        if c.is_empty() && matches!(raw.trim_matches('/'), "" | "." | "./") {
            return None;
        }
        if let Some(why) = unsafe_reason(&c) {
            skip_counts.note(why);
            return None;
        }
        Some(c)
    };
    if subfolder {
        // Extract smartly: if every entry in the archive lives under one single
        // top-level folder matching the archive's own name, unwrap it directly
        // into `dest` instead of creating a redundant `foo/foo/...` wrapper.
        let arc_stem = stem(arc);
        let single_root = single_root_dir(arc)
            .filter(|r| crate::util::name_key(r) == crate::util::name_key(&arc_stem));
        let base = dest.join(single_root.as_deref().unwrap_or(&arc_stem));
        let target = match resolver {
            Some(r) => match r.resolve(&base, true)? {
                Some(p) => p,
                None => return Ok(base),
            },
            None => free_name(base)?,
        };
        let existed = std::fs::symlink_metadata(&target).is_ok();
        std::fs::create_dir_all(&target)?;
        let created = !existed;
        let place_smart = |p: &str| -> Option<PathBuf> {
            if let Some(root_name) = single_root.as_deref() {
                // Match `single_root_dir`'s `name_key` normalization so archives
                // containing e.g. `foo/a.txt` and `Foo/b.txt` on Windows never
                // silently drop `Foo/b.txt`.
                let (head, rest) = match p.split_once('/') {
                    Some((h, r)) => (h, r),
                    None => (p, ""),
                };
                if crate::util::name_key(head) != crate::util::name_key(root_name) {
                    return None;
                }
                if rest.is_empty() {
                    return Some(target.clone());
                }
                safe_rel(rest).map(|r| target.join(r))
            } else {
                safe_rel(p).map(|r| target.join(r))
            }
        };
        if let Err(e) = unpack_with_password(
            arc,
            &target,
            &wanted,
            &place_smart,
            MAX_EXTRACT_BYTES,
            password,
            motw.as_deref(),
            obs,
            resolver,
        ) {
            drop_if_password_error(&e, &target, created);
            return Err(e);
        }
        if let Some(err) = skip_counts.unpack_error() {
            return Err(ArchiveError::Other(err));
        }
        if let Some(r) = resolver {
            if r.is_cancelled() {
                return Err(ArchiveError::Cancelled);
            }
            r.finalize(motw.as_deref())?;
        }
        return Ok(target);
    }
    // Each top-level item gets a free name next to the existing files
    // (case-keyed on Windows so "foo.txt" and "FOO.txt" don't collide).
    let mut tops: HashMap<String, PathBuf> = HashMap::new();
    let mut skipped: std::collections::HashSet<String> = std::collections::HashSet::new();
    // If listing encrypted 7z headers fails without password, fall back to direct extraction into dest.
    if let Ok(items) = index(arc) {
        let mut order: Vec<(String, String)> = Vec::new();
        let mut top_is_dir: HashMap<String, bool> = HashMap::new();
        for item in items.iter() {
            let top = item.path.split('/').next().unwrap_or_default();
            if top.is_empty() || safe_rel(top).is_none() {
                continue;
            }
            let key = crate::util::name_key(top);
            if !top_is_dir.contains_key(&key) {
                order.push((key.clone(), top.to_string()));
                top_is_dir.insert(key.clone(), false);
            }
            if item.is_dir || item.path.contains('/') {
                top_is_dir.insert(key, true);
            }
        }
        for (key, top) in &order {
            let is_dir = top_is_dir.get(key).copied().unwrap_or(false);
            let target = dest.join(top);
            if let Some(r) = resolver {
                match r.resolve(&target, is_dir)? {
                    Some(mut place) => {
                        let mut n = 1;
                        while tops.values().any(|v| crate::util::path_eq(v, &place)) {
                            n += 1;
                            place = free_name(dest.join(format!("{top} ({n})")))?;
                        }
                        tops.insert(key.clone(), place);
                    }
                    None => {
                        skipped.insert(key.clone());
                    }
                }
            } else {
                let mut place = free_name(dest.join(top))?;
                // Two tops may not get the same free name ("a (1)" and "a").
                let mut n = 1;
                while tops.values().any(|v| crate::util::path_eq(v, &place)) {
                    n += 1;
                    place = free_name(dest.join(format!("{top} ({n})")))?;
                }
                tops.insert(key.clone(), place);
            }
        }
    }
    let place = |p: &str| {
        let (top, rest) = p.split_once('/').unwrap_or((p, ""));
        let key = crate::util::name_key(top);
        if skipped.contains(&key) {
            return None;
        }
        if let Some(base) = tops.get(&key) {
            if rest.is_empty() { Some(base.clone()) } else { safe_rel(rest).map(|r| base.join(r)) }
        } else {
            safe_rel(p).map(|r| dest.join(r))
        }
    };
    unpack_with_password(
        arc,
        dest,
        &wanted,
        &place,
        MAX_EXTRACT_BYTES,
        password,
        motw.as_deref(),
        obs,
        resolver,
    )?;
    if let Some(err) = skip_counts.unpack_error() {
        return Err(ArchiveError::Other(err));
    }
    if let Some(r) = resolver {
        if r.is_cancelled() {
            return Err(ArchiveError::Cancelled);
        }
        r.finalize(motw.as_deref())?;
    }
    Ok(dest.to_path_buf())
}

/// Returns `Some(name)` when every entry in `arc` resides inside one single
/// top-level directory `name` (so "Extract to folder" can avoid `name/name/`).
fn single_root_dir(arc: &Path) -> Option<String> {
    let items = index(arc).ok()?;
    if items.is_empty() {
        return None;
    }
    let mut root: Option<String> = None;
    let mut has_dir_or_nested = false;
    for item in items.iter() {
        let top = item.path.split('/').next().unwrap_or_default();
        if top.is_empty() || safe_rel(top).is_none() {
            return None;
        }
        if item.is_dir || item.path.contains('/') {
            has_dir_or_nested = true;
        }
        match &root {
            None => root = Some(top.to_string()),
            Some(prev) if crate::util::name_key(prev) == crate::util::name_key(top) => {}
            Some(_) => return None,
        }
    }
    has_dir_or_nested.then_some(root?).filter(|r| !r.is_empty())
}

/// Writes the entries `wanted` accepts (it returns the cleaned path) to
/// where `place` puts them; at most `limit` bytes in all.
/// ZIP archives with >= 8 files and no byte limit unpack in parallel across
/// worker threads inside `folderfox-archive`.
pub(super) fn unpack_with_password(
    arc: &Path,
    root: &Path,
    wanted: &dyn Fn(&str) -> Option<String>,
    place: &dyn Fn(&str) -> Option<PathBuf>,
    limit: u64,
    password: Option<&str>,
    motw: Option<&[u8]>,
    obs: &dyn Observer,
    conflicts: Option<&ExtractResolver<'_>>,
) -> Result<(), ArchiveError> {
    use std::io::{Read as _, Write as _};
    let written = std::cell::Cell::new(0u64);
    let write_meta = |path: &str,
                      is_dir: bool,
                      reader: &mut dyn io::Read,
                      mtime: Option<SystemTime>,
                      unix_mode: Option<u32>|
     -> Result<Option<PathBuf>, ArchiveError> {
        let Some(out) = place(path) else { return Ok(None) };
        if obs.cancelled() {
            return Err(ArchiveError::Cancelled);
        }
        let out = match conflicts {
            Some(r) => match r.resolve(&out, is_dir)? {
                Some(p) => p,
                None => return Ok(None),
            },
            None => out,
        };
        if is_dir {
            folderfox_archive::create_dir_all_no_symlink(root, &out).map_err(ArchiveError::from)?;
            return Ok(None);
        }
        if let Some(dir) = out.parent() {
            folderfox_archive::create_dir_all_no_symlink(root, dir)?;
        }
        // Never truncate an existing file or follow a symlink: take a free name instead.
        let (mut file, actual) = folderfox_archive::create_new_unique(&out)?;
        obs.begin_file(path);
        let left = limit.saturating_sub(written.get());
        let res = (|| -> Result<(), ArchiveError> {
            let n = folderfox_archive::copy_observed(&mut reader.take(left.saturating_add(1)), &mut file, obs)?;
            written.set(written.get().saturating_add(n));
            if n > left {
                return Err(ArchiveError::LimitExceeded(tr("распакованный файл больше допустимого").to_string()));
            }
            file.flush()?;
            if let Some(data) = motw {
                folderfox_archive::write_motw(&actual, data);
            }
            folderfox_archive::apply_entry_metadata(&file, mtime, unix_mode);
            obs.file_done();
            Ok(())
        })();
        if let Err(err) = res {
            drop(file);
            let _ = std::fs::remove_file(&actual);
            return Err(err);
        }
        Ok(Some(actual))
    };
    let write = |path: &str, is_dir: bool, reader: &mut dyn io::Read| write_meta(path, is_dir, reader, None, None);
    let kind = kind_of(arc);
    if kind == Kind::Zip {
        let dir_entries: std::collections::HashSet<String> = if conflicts.is_some() {
            index(arc)
                .map(|items| items.iter().filter(|i| i.is_dir).map(|i| i.path.clone()).collect())
                .unwrap_or_default()
        } else {
            std::collections::HashSet::new()
        };
        let resolved_place = |p: &str| -> Option<PathBuf> {
            let out = place(p)?;
            match conflicts {
                Some(r) => match r.resolve(&out, dir_entries.contains(&clean(p))) {
                    Ok(v) => v,
                    Err(_) => None,
                },
                None => Some(out),
            }
        };
        let zip_res = folderfox_archive::zip_arc::unpack(
            arc,
            root,
            wanted,
            &resolved_place,
            limit,
            password,
            tr("распакованный файл больше допустимого"),
            motw,
            obs,
        );
        if conflicts.is_some_and(ExtractResolver::is_cancelled) {
            return Err(ArchiveError::Cancelled);
        }
        zip_res?;
    } else if kind == Kind::SevenZ {
        folderfox_archive::sevenz::for_each_entry_with_meta(
            arc,
            password,
            |name, is_dir, data, mtime, unix_mode| {
                if let Some(p) = wanted(name) {
                    write_meta(&p, is_dir, data, mtime, unix_mode)?;
                }
                Ok(())
            },
        )?;
    } else if let Kind::Single(comp) = kind {
        let mut reader = open_stream(arc, comp)?;
        let p = single_name(arc);
        if let Some(p) = wanted(&p) {
            write(&p, false, &mut reader)?;
        }
    } else {
        let Kind::Tar(comp) = kind else {
            return Err(ArchiveError::Other(tr("не архив").into()));
        };
        folderfox_archive::tar_arc::extract_entries_with_meta(
            arc,
            comp,
            root,
            &|path| wanted(path).is_some(),
            obs,
            |path, is_dir, data, mtime, unix_mode| match wanted(path) {
                Some(p) => write_meta(&p, is_dir, data, mtime, unix_mode),
                None => Ok(None),
            },
        )?;
    }
    Ok(())
}

// ------------------------------------------------------------- writing

/// Files can be added to zip, 7z and tar archives (plain or gz/bz2/xz/zst).
pub fn writable(arc: &Path) -> bool {
    matches!(kind_of(arc), Kind::Zip | Kind::SevenZ | Kind::Tar(_))
        && !is_split_name(&arc.to_string_lossy().to_lowercase())
}

/// Existing entries can be removed or renamed in zip, 7z and tar archives.
pub fn rewritable(arc: &Path) -> bool {
    matches!(kind_of(arc), Kind::Zip | Kind::SevenZ | Kind::Tar(_))
        && !is_split_name(&arc.to_string_lossy().to_lowercase())
}

/// Suffix check for a writable archive name (zip, 7z or tar), with no
/// filesystem access: used on render paths to mark drop targets.
pub fn writable_name(lower: &str) -> bool {
    !is_split_name(lower)
        && (lower.ends_with(".zip") || lower.ends_with(".7z") || stream_of(lower).is_some_and(|(_, _, tar)| tar))
}
