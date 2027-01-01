//! Adding files to an existing archive.

use super::*;

/// (bytes, files) that adding `sources` (files and folders on disk) writes.
pub fn tree_totals(sources: &[PathBuf]) -> (u64, u64) {
    let mut plan = Vec::new();
    for src in sources {
        // Unreadable items fail later with a proper error; here they count as nothing.
        let skipped = SkipCounts::default();
        let _ = collect(src, "x", &mut plan, 0, &skipped);
    }
    plan.iter()
        .filter(|(_, name)| !name.ends_with('/'))
        .fold((0u64, 0u64), |(b, n), (p, _)| (b.saturating_add(std::fs::metadata(p).map_or(0, |m| m.len())), n + 1))
}

/// How hard new archive entries are compressed.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default, serde::Serialize, serde::Deserialize)]
pub enum Level {
    /// Stored as is (zip "stored", xz preset 0, zstd uncompressed).
    Store,
    Fast,
    #[default]
    Normal,
    Max,
}

impl Level {
    pub const ALL: [Level; 4] = [Level::Store, Level::Fast, Level::Normal, Level::Max];

    pub fn label(self) -> &'static str {
        match self {
            Level::Store => "Без сжатия",
            Level::Fast => "Быстро",
            Level::Normal => "Обычно",
            Level::Max => "Максимум",
        }
    }

    /// The `-m<n>` method of the rar command line (0 store ... 5 best).
    pub(super) fn rar_method(self) -> u32 {
        match self {
            Level::Store => 0,
            Level::Fast => 1,
            Level::Normal => 3,
            Level::Max => 5,
        }
    }

    /// The usual 0-9 scale (deflate, bzip2, xz presets).
    pub(super) fn number(self) -> u32 {
        match self {
            Level::Store => 0,
            Level::Fast => 1,
            Level::Normal => 6,
            Level::Max => 9,
        }
    }
}

/// What goes into an archive: (file on disk, name inside); names ending in '/'
/// are folders. `taken` are the names in use, with the new ones added.
/// Also returns the top-level inner paths actually planned for each source.
pub(super) fn plan_of(
    taken: &mut BTreeSet<String>,
    base: &str,
    sources: &[PathBuf],
) -> Result<(Vec<(PathBuf, String)>, Vec<String>), String> {
    let items: Vec<(PathBuf, String)> = sources
        .iter()
        .map(|s| {
            let name = s.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
            (s.clone(), name)
        })
        .collect();
    plan_of_named(taken, base, &items)
}

/// Like [`plan_of`] with explicit top-level target names. Empty names fall
/// back to the source filename; collisions get a free name.
fn plan_of_named(
    taken: &mut BTreeSet<String>,
    base: &str,
    items: &[(PathBuf, String)],
) -> Result<(Vec<(PathBuf, String)>, Vec<String>), String> {
    let mut plan: Vec<(PathBuf, String)> = Vec::new();
    let mut tops: Vec<String> = Vec::new();
    let skipped = SkipCounts::default();
    for (src, name) in items {
        let name = if name.is_empty() {
            src.file_name().ok_or_else(|| tr("не архив").to_string())?.to_string_lossy().into_owned()
        } else {
            name.clone()
        };
        let target = free_inner(taken, base, &name);
        let first = plan.len();
        collect(src, &target, &mut plan, 0, &skipped)?;
        for (_, n) in &plan[first..] {
            taken.insert(n.trim_end_matches('/').to_string());
        }
        if plan.len() > first {
            tops.push(target);
        }
    }
    if let Some(err) = skipped.pack_error(plan.len()) {
        return Err(err);
    }
    Ok((plan, tops))
}

pub(super) fn add_with(
    arc: &Path,
    inner_dir: &str,
    sources: &[PathBuf],
    level: Level,
    password: Option<&str>,
    obs: &dyn Observer,
    record_window: Option<u64>,
) -> Result<Vec<String>, String> {
    let items: Vec<(PathBuf, String)> = sources
        .iter()
        .map(|s| {
            let name = s.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
            (s.clone(), name)
        })
        .collect();
    add_with_named(arc, inner_dir, &items, &[], level, password, obs, record_window)
}

// Keep short replacement lists allocation-free. Only exact matches use this index.
fn replacement_lookup(paths: &[String]) -> impl Fn(&str) -> bool + '_ {
    let index = (paths.len() > 8)
        .then(|| paths.iter().map(String::as_str).collect::<std::collections::HashSet<_>>());
    move |path| match &index {
        Some(set) => set.contains(path),
        None => paths.iter().any(|r| path == r),
    }
}

/// `add_with` with explicit top-level target names for each source and full
/// archive-relative file paths (`replaces`) eligible for replacement.
pub(super) fn add_with_named(
    arc: &Path,
    inner_dir: &str,
    items: &[(PathBuf, String)],
    replaces: &[String],
    level: Level,
    password: Option<&str>,
    obs: &dyn Observer,
    record_window: Option<u64>,
) -> Result<Vec<String>, String> {
    let kind = kind_of(arc);
    if !writable(arc) {
        return Err(tr("в архив этого формата добавлять нельзя: только zip и tar").into());
    }
    // A link to the archive is followed: the real file is rewritten, the link stays.
    let arc = &resolve_archive(arc);
    let _lock = lock_archive(arc, obs)?;
    let before_stamp = record_window.and_then(|_| crate::history::archive_stamp_of(arc));
    if kind == Kind::Zip
        && password.is_none()
        && arc.exists()
        && folderfox_archive::zip_arc::has_encrypted_entries(arc)?
    {
        return Err(tr("архив защищён паролем").into());
    }
    if items.iter().any(|(s, _)| crate::util::path_starts_with(arc, s)) {
        return Err(tr("нельзя добавить архив в самого себя").into());
    }
    let mut replaces: Vec<String> = replaces.iter().map(|r| clean(r)).filter(|r| !r.is_empty()).collect();
    // A folder may have appeared since the conflict prompt. Recheck under
    // the archive lock. The index includes implied parent directories.
    if !replaces.is_empty() && arc.exists() {
        let current = index(arc)?;
        let folders: BTreeSet<&str> =
            current.iter().filter(|i| i.is_dir).map(|i| i.path.as_str()).collect();
        replaces.retain(|name| !folders.contains(name.as_str()));
    }
    let (tops, effective_replaces) = if kind == Kind::SevenZ {
        add_sevenz(arc, inner_dir, items, &replaces, level, password, obs)?
    } else {
        // A missing archive is a new, empty one (see `create`).
        let is_requested_replace = replacement_lookup(&replaces);
        let existing = if arc.exists() { Some(index(arc)?) } else { None };
        let mut taken: BTreeSet<String> = existing
            .as_ref()
            .map(|items| {
                items.iter().filter(|i| !is_requested_replace(&i.path)).map(|i| i.path.clone()).collect()
            })
            .unwrap_or_default();
        let (plan, tops) = plan_of_named(&mut taken, &clean(inner_dir), items)?;
        // Only drop existing archive entries whose replacement source actually
        // produced entries in `plan` (e.g. a skipped symlink must never wipe
        // out the existing member).
        let planned_tops: BTreeSet<&str> = tops.iter().map(String::as_str).collect();
        let effective_replaces: Vec<String> = replaces
            .iter()
            .filter(|r| planned_tops.contains(r.as_str()))
            .cloned()
            .collect();
        let is_replaced = replacement_lookup(&effective_replaces);
        // A replaced archive is first rewritten without the old entries so the
        // append below leaves exactly one entry per path.
        let filtered = if let Some(existing) = &existing
            && existing.iter().any(|i| is_replaced(&i.path))
        {
            let filter_tmp = part_of(arc, "filter");
            let edit = |raw: &str| {
                let c = clean(raw);
                if safe_archive_rel(&c).is_some() && is_replaced(&c) {
                    folderfox_archive::Edit::Drop
                } else {
                    folderfox_archive::Edit::Keep
                }
            };
            let result = match kind {
                Kind::Zip => {
                    folderfox_archive::zip_arc::rewrite_observed(arc, &filter_tmp, &edit, &CancelOnly(obs))
                }
                Kind::Tar(comp) => folderfox_archive::tar_arc::rewrite_observed(
                    arc,
                    &filter_tmp,
                    &part_of(arc, "filtertar"),
                    comp,
                    level.number(),
                    &edit,
                    &CancelOnly(obs),
                ),
                _ => unreachable!(),
            };
            Some(result?)
        } else {
            None
        };
        let source_arc = filtered.as_deref().unwrap_or(arc);
        let tmp = part_of(arc, "part");
        let result = match kind {
            Kind::Zip => add_zip(source_arc, &tmp, &plan, level, password, obs),
            Kind::Tar(comp) => add_tar(source_arc, &tmp, comp, &plan, level, obs),
            _ => unreachable!(),
        };
        let replaced = replace_archive(arc, result);
        if let Some(path) = filtered {
            let _ = std::fs::remove_file(path);
        }
        replaced?;
        drop(is_replaced);
        (tops, effective_replaces)
    };
    if !effective_replaces.is_empty() {
        crate::history::invalidate_archive_undo(arc);
    }
    let undoable_tops: Vec<String> = tops
        .iter()
        .filter(|t| !effective_replaces.iter().any(|r| is_under(t, r)))
        .cloned()
        .collect();
    if let Some(win_id) = record_window
        && !undoable_tops.is_empty()
    {
        crate::history::record_archive_add(win_id, arc, before_stamp, undoable_tops);
    }
    Ok(tops)
}

/// Observer of a re-created 7z that forwards progress for the newly added
/// entries only; unpacking and re-packing the existing members is not progress
/// of the user's add.
struct AddProgress<'a> {
    inner: &'a dyn Observer,
    new_names: std::collections::HashSet<String>,
    /// Whether each zero-length file callback belongs to a new entry, in the
    /// order `create_observed` emits them (before any non-empty file).
    zero_new: Vec<bool>,
    zero_seen: std::sync::atomic::AtomicUsize,
    zero_started: std::sync::atomic::AtomicBool,
    current_new: std::sync::atomic::AtomicBool,
}

impl Observer for AddProgress<'_> {
    fn cancelled(&self) -> bool {
        self.inner.cancelled()
    }
    fn set_total(&self, bytes: u64, files: u64) {
        self.inner.set_total(bytes, files);
    }
    fn begin_file(&self, name: &str) {
        use std::sync::atomic::Ordering::Relaxed;
        self.zero_started.store(true, Relaxed);
        let is_new = self.new_names.contains(name);
        self.current_new.store(is_new, Relaxed);
        if is_new {
            self.inner.begin_file(name);
        }
    }
    fn bytes(&self, n: u64) {
        if self.current_new.load(std::sync::atomic::Ordering::Relaxed) {
            self.inner.bytes(n);
        }
    }
    fn warning(&self, message: &str) {
        self.inner.warning(message);
    }
    fn file_done(&self) {
        use std::sync::atomic::Ordering::Relaxed;
        if self.zero_started.load(Relaxed) {
            if self.current_new.swap(false, Relaxed) {
                self.inner.file_done();
            }
        } else {
            let i = self.zero_seen.fetch_add(1, Relaxed);
            if self.zero_new.get(i).copied().unwrap_or(false) {
                self.inner.file_done();
            }
        }
    }
}

/// Observer for work whose progress is not reported (unpacking the old
/// members of a 7z before re-packing them); only cancel/pause are honoured.
struct CancelOnly<'a>(&'a dyn Observer);
impl Observer for CancelOnly<'_> {
    fn cancelled(&self) -> bool {
        self.0.cancelled()
    }
}

/// Adds files into a 7z by unpacking the existing members to a hidden folder
/// next to the archive and writing a fresh archive with both old and new
/// entries. 7z has no append operation; the finish goes through
/// `replace_archive`, so a failure or cancel leaves the old archive untouched.
fn add_sevenz(
    arc: &Path,
    inner_dir: &str,
    items: &[(PathBuf, String)],
    replaces: &[String],
    level: Level,
    password: Option<&str>,
    obs: &dyn Observer,
) -> Result<(Vec<String>, Vec<String>), String> {
    if obs.cancelled() {
        return Err(folderfox_archive::CANCELLED.into());
    }
    let raw_existing = if arc.exists() {
        let raw = folderfox_archive::sevenz::list(arc).map_err(archive_err_plain)?;
        let skipped = SkipCounts::default();
        for item in &raw {
            let rel = clean(&item.path);
            if rel.is_empty() || matches!(rel.as_str(), "." | "./") {
                continue;
            }
            if let Some(why) = unsafe_reason(&rel) {
                skipped.note(why);
            }
        }
        if let Some(err) = skipped.unpack_error() {
            return Err(err);
        }
        let items = index(arc).map_err(|e| {
            if is_password_error(&e) { tr("архив защищён паролем").to_string() } else { e }
        })?;
        Some(items)
    } else {
        None
    };
    let is_requested_replace = replacement_lookup(replaces);
    let mut taken: BTreeSet<String> = raw_existing
        .as_ref()
        .map(|items| {
            items
                .iter()
                .filter(|i| !is_requested_replace(&i.path))
                .map(|i| i.path.trim_end_matches('/').to_string())
                .collect()
        })
        .unwrap_or_default();
    let (new_plan, new_tops) = plan_of_named(&mut taken, &clean(inner_dir), items)?;
    let planned_tops: BTreeSet<&str> = new_tops.iter().map(String::as_str).collect();
    let effective_replaces: Vec<String> = replaces
        .iter()
        .filter(|r| planned_tops.contains(r.as_str()))
        .cloned()
        .collect();
    let staging = part_of(arc, "sevenzadd");
    let result = (|| -> Result<(Vec<String>, Vec<String>), String> {
        let is_replaced = replacement_lookup(&effective_replaces);
        let existing = raw_existing.map(|items| {
            items.iter().filter(|i| !is_replaced(&i.path)).cloned().collect::<Vec<Item>>()
        });
        let new_names: std::collections::HashSet<String> =
            new_plan.iter().filter(|(_, n)| !n.ends_with('/')).map(|(_, n)| n.clone()).collect();
        let mut plan: Vec<(PathBuf, String)> = Vec::new();
        if let Some(items) = &existing {
            std::fs::create_dir_all(&staging).map_err(|e| e.to_string())?;
            if obs.cancelled() {
                return Err(folderfox_archive::CANCELLED.into());
            }
            let unpack_skipped = SkipCounts::default();
            let wanted = |raw: &str| {
                let c = clean(raw);
                if is_replaced(&c) {
                    return None;
                }
                if let Some(why) = unsafe_reason(&c) {
                    unpack_skipped.note(why);
                    return None;
                }
                Some(c)
            };
            let place = |p: &str| safe_rel(p).map(|r| staging.join(r));
            unpack_with_password(
                arc,
                &staging,
                &wanted,
                &place,
                MAX_EXTRACT_BYTES,
                password,
                None,
                &CancelOnly(obs),
                None,
            )
            .map_err(archive_err_plain)?;
            if let Some(err) = unpack_skipped.unpack_error() {
                return Err(err);
            }
            for item in items.iter() {
                let rel = item.path.trim_end_matches('/');
                let rel_path = safe_rel(rel).ok_or_else(|| {
                    trf("В 7z-архиве найдено недопустимое имя записи: {}", &[&rel])
                })?;
                let staged = staging.join(rel_path);
                if item.is_dir {
                    std::fs::create_dir_all(&staged).map_err(|e| e.to_string())?;
                    plan.push((staged, format!("{rel}/")));
                } else if staged.is_file() {
                    plan.push((staged, rel.to_string()));
                } else {
                    return Err(trf(
                        "Не удалось сохранить запись «{}» при пересборке 7z-архива",
                        &[&rel],
                    ));
                }
            }
        }
        plan.extend(new_plan);
        let mut zero_new = Vec::new();
        for (src, name) in &plan {
            if name.ends_with('/') {
                continue;
            }
            let len = std::fs::metadata(src).map_err(|e| format!("{}: {e}", src.display()))?.len();
            if len == 0 {
                zero_new.push(new_names.contains(name));
            }
        }
        let progress = AddProgress {
            inner: obs,
            new_names,
            zero_new,
            zero_seen: std::sync::atomic::AtomicUsize::new(0),
            zero_started: std::sync::atomic::AtomicBool::new(false),
            current_new: std::sync::atomic::AtomicBool::new(false),
        };
        let tmp = part_of(arc, "part");
        let packing = folderfox_archive::sevenz::Packing { level: level.number(), dict: None, password };
        let created = folderfox_archive::sevenz::create_observed(&tmp, &plan, packing, &progress)?;
        let verified = folderfox_archive::sevenz::list(&created).map_err(|e| e.to_string()).and_then(|listed| {
            if listed.len() == plan.len() {
                Ok(())
            } else {
                Err(trf(
                    "Пересобранный 7z-архив неполный: записей {}, ожидалось {}",
                    &[&listed.len(), &plan.len()],
                ))
            }
        });
        if let Err(e) = verified {
            let _ = std::fs::remove_file(&created);
            return Err(e);
        }
        replace_archive(arc, Ok(created))?;
        drop(is_replaced);
        Ok((new_tops, effective_replaces))
    })();
    let _ = std::fs::remove_dir_all(&staging);
    result
}
