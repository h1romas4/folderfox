//! Removing and renaming entries, the per-archive lock.

use super::*;

/// The real file behind an archive path that may be a symlink.
pub(super) fn resolve_archive(arc: &Path) -> PathBuf {
    std::fs::canonicalize(arc).unwrap_or_else(|_| arc.to_path_buf())
}

/// Archives being rewritten right now by this process.
static REWRITING: (Mutex<BTreeSet<PathBuf>>, std::sync::Condvar) = (Mutex::new(BTreeSet::new()), std::sync::Condvar::new());

/// Held while one archive is rewritten, so two jobs on the same archive run
/// one after the other instead of losing each other's changes.
pub(super) struct ArchiveLock(PathBuf);

impl Drop for ArchiveLock {
    fn drop(&mut self) {
        REWRITING.0.lock().unwrap_or_else(|e| e.into_inner()).remove(&self.0);
        REWRITING.1.notify_all();
    }
}

/// Waits for its turn on `arc` (a resolved path); a cancel ends the wait.
pub(super) fn lock_archive(arc: &Path, obs: &dyn Observer) -> Result<ArchiveLock, String> {
    let mut busy = REWRITING.0.lock().unwrap_or_else(|e| e.into_inner());
    while busy.contains(arc) {
        if obs.cancelled() {
            return Err(folderfox_archive::CANCELLED.into());
        }
        busy = REWRITING.1.wait_timeout(busy, Duration::from_millis(100)).unwrap_or_else(|e| e.into_inner()).0;
    }
    busy.insert(arc.to_path_buf());
    Ok(ArchiveLock(arc.to_path_buf()))
}

/// Atomically replaces `arc` with the finished temp file when `result` is Ok
/// (retrying the rename on Windows, where an antivirus or indexer may hold
/// the file for a moment); on any error the temp file is removed and `arc`
/// stays as it was.
pub(super) fn replace_archive(arc: &Path, result: Result<PathBuf, String>) -> Result<(), String> {
    let tmp = result?;
    // The new file keeps the mode of the one it replaces.
    if let Ok(m) = std::fs::metadata(arc) {
        let _ = std::fs::set_permissions(&tmp, m.permissions());
    }
    let renamed = (|| -> Result<(), String> {
        let mut last = None;
        for attempt in 0..8u32 {
            match std::fs::rename(&tmp, arc) {
                Ok(()) => return Ok(()),
                Err(e) if cfg!(windows) && e.kind() == io::ErrorKind::PermissionDenied && attempt < 7 => {
                    last = Some(e);
                    std::thread::sleep(Duration::from_millis(15));
                }
                Err(e) => return Err(e.to_string()),
            }
        }
        Err(last.map(|e| e.to_string()).unwrap_or_else(|| "rename".into()))
    })();
    match renamed {
        Ok(()) => {
            CACHE
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .retain(|(p, _, _, _)| p != arc && std::fs::canonicalize(p).ok().as_deref() != Some(arc));
            Ok(())
        }
        Err(e) => {
            let _ = std::fs::remove_file(&tmp);
            Err(e)
        }
    }
}

// ------------------------------------------------- removing and renaming

/// Message for formats entries cannot be removed from or renamed in.
pub(super) fn read_only_error() -> String {
    tr("архив этого формата открыт только для чтения: изменять его можно только в zip и tar").into()
}

/// True when `c` (a cleaned entry path) is `inner` or lies below it.
pub(super) fn is_under(c: &str, inner: &str) -> bool {
    c == inner || c.strip_prefix(inner).is_some_and(|r| r.starts_with('/'))
}

/// Cleans and checks entries to remove: no empty path (that is the archive itself).
fn clean_inners(inners: &[String]) -> Result<Vec<String>, String> {
    let out: Vec<String> = inners.iter().map(|i| clean(i)).collect();
    if out.iter().any(String::is_empty) {
        return Err(tr("не архив").into());
    }
    Ok(out)
}

/// (unpacked bytes, files) a rewrite of `arc` without `inners` copies along.
pub fn remove_totals(arc: &Path, inners: &[String]) -> (u64, u64) {
    let inners: Vec<String> = inners.iter().map(|i| clean(i)).collect();
    index(arc).map_or((0, 0), |items| {
        // A short linear scan costs less than hashing every path component.
        let selected = (inners.len() > 16).then(|| {
            inners.iter().map(String::as_str).collect::<std::collections::HashSet<_>>()
        });
        let excluded = |path: &str| {
            // Bound prefix hashing for unusually deep archive paths.
            let Some(names) = selected.as_ref().filter(|_| path.len() <= 1024) else {
                return inners.iter().any(|n| is_under(path, n));
            };
            names.contains(path) || path.match_indices('/').any(|(pos, _)| names.contains(&path[..pos]))
        };
        items
            .iter()
            .filter(|i| !i.is_dir && !excluded(&i.path))
            .fold((0u64, 0u64), |(b, n), i| (b.saturating_add(i.size), n + 1))
    })
}

/// Unpacks the members of a 7z archive to a hidden folder next to it, applies
/// `edit` to every entry and packs the result into a new archive. 7z has no
/// in-place editing; cancel or failure leaves the archive untouched and always
/// removes the staging folder and temp file.
fn rewrite_sevenz(
    arc: &Path,
    tmp: &Path,
    edit: &dyn Fn(&str) -> folderfox_archive::Edit,
    obs: &dyn Observer,
) -> Result<PathBuf, String> {
    use std::io::Write as _;
    if obs.cancelled() {
        return Err(folderfox_archive::CANCELLED.into());
    }
    let listed = folderfox_archive::sevenz::list(arc).map_err(archive_err_plain)?;
    if listed.iter().any(|i| i.encrypted) {
        return Err(tr("архив защищён паролем").to_string());
    }
    let total = listed.iter().filter(|i| !i.is_dir).fold(0u64, |a, i| a.saturating_add(i.size));
    if total > MAX_EXTRACT_BYTES {
        return Err(trf(
            "Распакованный размер архива ({}) превышает допустимый предел ({})",
            &[&crate::fs::format_size(total), &crate::fs::format_size(MAX_EXTRACT_BYTES)],
        ));
    }
    let staging = part_of(arc, "sevenzrewrite");
    let result = (|| -> Result<PathBuf, String> {
        std::fs::create_dir_all(&staging).map_err(|e| e.to_string())?;
        if obs.cancelled() {
            return Err(folderfox_archive::CANCELLED.into());
        }
        let mut plan: Vec<(PathBuf, String)> = Vec::new();
        let mut written = 0u64;
        let mut seq = 0u64;
        folderfox_archive::sevenz::for_each_entry(arc, None, |name, is_dir, data| {
            if obs.cancelled() {
                return Err(ArchiveError::Cancelled);
            }
            let target = match edit(name) {
                folderfox_archive::Edit::Drop | folderfox_archive::Edit::DropExtracted => return Ok(()),
                folderfox_archive::Edit::Keep => name.to_string(),
                folderfox_archive::Edit::Rename(name) => name,
            };
            seq += 1;
            let staged = staging.join(format!("e{seq}"));
            if is_dir {
                std::fs::create_dir_all(&staged)?;
                plan.push((staged, format!("{}/", target.trim_end_matches('/'))));
                return Ok(());
            }
            let (mut file, actual) = folderfox_archive::create_new_unique(&staged)?;
            let mut buf = [0u8; 64 * 1024];
            let res = (|| -> Result<(), ArchiveError> {
                loop {
                    if obs.cancelled() {
                        return Err(ArchiveError::Cancelled);
                    }
                    let n = match data.read(&mut buf) {
                        Ok(0) => break,
                        Ok(n) => n,
                        Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                        Err(e) => return Err(ArchiveError::Io(e)),
                    };
                    written = written.saturating_add(n as u64);
                    if written > MAX_EXTRACT_BYTES {
                        return Err(ArchiveError::LimitExceeded(tr("распакованный файл больше допустимого").into()));
                    }
                    file.write_all(&buf[..n])?;
                }
                file.flush()?;
                Ok(())
            })();
            if res.is_err() {
                drop(file);
                let _ = std::fs::remove_file(&actual);
                return res;
            }
            plan.push((actual, target));
            Ok(())
        })
        .map_err(archive_err_plain)?;
        if obs.cancelled() {
            return Err(folderfox_archive::CANCELLED.into());
        }
        let packing = folderfox_archive::sevenz::Packing { level: Level::Normal.number(), dict: None, password: None };
        let created = folderfox_archive::sevenz::create_observed(tmp, &plan, packing, obs)?;
        let listed = folderfox_archive::sevenz::list(&created);
        let ok = listed.as_ref().is_ok_and(|items| items.len() == plan.len());
        if !ok {
            let _ = std::fs::remove_file(&created);
            return Err(match listed {
                Ok(items) => trf(
                    "Пересобранный 7z-архив неполный: записей {}, ожидалось {}",
                    &[&items.len(), &plan.len()],
                ),
                Err(e) => trf("Не удалось проверить пересобранный 7z-архив: {}", &[&e]),
            });
        }
        Ok(created)
    })();
    let _ = std::fs::remove_dir_all(&staging);
    result
}

/// Rewrites `arc` through `edit` into a temp file next to it and replaces
/// the original only when that is complete. Cancel or failure leaves the
/// archive untouched and removes the temp file.
pub(super) fn rewrite(arc: &Path, edit: &dyn Fn(&str) -> folderfox_archive::Edit, obs: &dyn Observer) -> Result<(), String> {
    rewrite_with_hooks(arc, edit, obs, None, None)
}

fn rewrite_with_hooks(
    arc: &Path,
    edit: &dyn Fn(&str) -> folderfox_archive::Edit,
    obs: &dyn Observer,
    before_write: Option<&dyn Fn(&Path) -> Result<(), String>>,
    after_replace: Option<&dyn Fn(&Path)>,
) -> Result<(), String> {
    let kind = kind_of(arc);
    if !rewritable(arc) {
        return Err(read_only_error());
    }
    if obs.cancelled() {
        return Err(folderfox_archive::CANCELLED.into());
    }
    let arc = &resolve_archive(arc);
    let _lock = lock_archive(arc, obs)?;
    if let Some(check) = before_write {
        check(arc)?;
    }
    let tmp = part_of(arc, "part");
    let result = match kind {
        Kind::Zip => folderfox_archive::zip_arc::rewrite_observed(arc, &tmp, edit, obs),
        Kind::Tar(comp) => {
            let plain = part_of(arc, "tar");
            folderfox_archive::tar_arc::rewrite_observed(arc, &tmp, &plain, comp, Level::Normal.number(), edit, obs)
        }
        Kind::SevenZ => rewrite_sevenz(arc, &tmp, edit, obs),
        _ => unreachable!(),
    };
    replace_archive(arc, result)?;
    if let Some(on_done) = after_replace {
        on_done(arc);
    }
    Ok(())
}

/// Removes the entries `inners` (files, and folders with everything in them)
/// from a zip or tar archive by rewriting it; see `remove_totals` for the
/// expected progress totals. Nothing to remove changes nothing.
pub fn remove_observed(arc: &Path, inners: &[String], obs: &dyn Observer) -> Result<(), String> {
    remove_with(arc, inners, obs, folderfox_archive::Edit::Drop)
}

/// Like [`remove_observed`], executing `before_write` and `after_replace`
/// inside the same per-archive lock so Undo stamp verification and removal
/// cannot race with a concurrent add/rename in another window.
pub(crate) fn remove_observed_checked(
    arc: &Path,
    inners: &[String],
    obs: &dyn Observer,
    before_write: &dyn Fn(&Path) -> Result<(), String>,
    after_replace: &dyn Fn(&Path),
) -> Result<(), String> {
    if !rewritable(arc) {
        return Err(read_only_error());
    }
    let inners = clean_inners(inners)?;
    let drop = folderfox_archive::Edit::Drop;
    rewrite_with_hooks(
        arc,
        &|raw| {
            let c = clean(raw);
            if safe_archive_rel(&c).is_some() && inners.iter().any(|n| is_under(&c, n)) {
                drop.clone()
            } else {
                folderfox_archive::Edit::Keep
            }
        },
        obs,
        Some(before_write),
        Some(after_replace),
    )
}

fn remove_with(arc: &Path, inners: &[String], obs: &dyn Observer, drop: folderfox_archive::Edit) -> Result<(), String> {
    if !rewritable(arc) {
        return Err(read_only_error());
    }
    let inners = clean_inners(inners)?;
    if !index(arc)?.iter().any(|i| inners.iter().any(|n| is_under(&i.path, n))) {
        return Ok(());
    }
    rewrite(
        arc,
        &|raw| {
            let c = clean(raw);
            // Entries with unsafe names are not listed, so never extracted or removed.
            if safe_archive_rel(&c).is_some() && inners.iter().any(|n| is_under(&c, n)) {
                drop.clone()
            } else {
                folderfox_archive::Edit::Keep
            }
        },
        obs,
    )
}

/// Renames the entry `inner` (a file, or a folder with everything in it) to
/// `new_name` within its folder. Returns the new path inside the archive.
/// Records an undo entry; use [`rename_inner_no_record`] for undo/redo itself.
#[cfg(test)]
pub fn rename_inner(arc: &Path, inner: &str, new_name: &str, obs: &dyn Observer) -> Result<String, String> {
    rename_inner_for_window(folderfox_core::window_id::active_window(), arc, inner, new_name, obs)
}

/// Like [`rename_inner`], attributing the undo entry to an explicit `window_id`
/// captured before spawning background work and recording it under the archive lock.
pub fn rename_inner_for_window(
    window_id: u64,
    arc: &Path,
    inner: &str,
    new_name: &str,
    obs: &dyn Observer,
) -> Result<String, String> {
    rename_inner_impl(arc, inner, new_name, obs, Some(window_id))
}

/// [`rename_inner`] without recording history (for undo/redo itself).
pub(crate) fn rename_inner_no_record(
    arc: &Path,
    inner: &str,
    new_name: &str,
    obs: &dyn Observer,
) -> Result<String, String> {
    rename_inner_impl(arc, inner, new_name, obs, None)
}

fn rename_inner_impl(
    arc: &Path,
    inner: &str,
    new_name: &str,
    obs: &dyn Observer,
    record_window: Option<u64>,
) -> Result<String, String> {
    if !rewritable(arc) {
        return Err(read_only_error());
    }
    let from = clean(inner);
    if from.is_empty() || new_name.contains(['/', '\\']) || !folderfox_archive::is_safe_component(new_name) {
        return Err(tr("недопустимое имя в архиве").into());
    }
    let to = match from.rfind('/') {
        Some(i) => format!("{}/{new_name}", &from[..i]),
        None => new_name.to_string(),
    };
    if from == to {
        return Ok(to);
    }
    let items = index(arc)?;
    let key = crate::util::name_key;
    if items.iter().any(|i| key(&i.path) == key(&to)) && key(&from) != key(&to) {
        return Err(trf("«{}» уже существует", &[&new_name]));
    }
    let from_rec = from.clone();
    let to_rec = to.clone();
    let after = |resolved: &Path| {
        if let Some(win_id) = record_window {
            #[cfg(test)]
            let _history_guard = crate::history::TEST_HISTORY.lock().unwrap_or_else(|e| e.into_inner());
            crate::history::record_for_window(
                win_id,
                crate::history::UndoEntry::ArchiveRename {
                    archive: resolved.to_path_buf(),
                    from: from_rec.clone(),
                    to: to_rec.clone(),
                },
            );
        }
    };
    rewrite_with_hooks(
        arc,
        &|raw| {
            let c = clean(raw);
            if !is_under(&c, &from) {
                return folderfox_archive::Edit::Keep;
            }
            let mut name = format!("{to}{}", &c[from.len()..]);
            if raw.ends_with('/') {
                name.push('/');
            }
            folderfox_archive::Edit::Rename(name)
        },
        obs,
        None,
        record_window.map(|_| &after as &dyn Fn(&Path)),
    )?;
    Ok(to)
}
