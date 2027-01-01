//! Extract, pack and in-archive copy and delete jobs.

use super::*;

impl folderfox_archive::Observer for Job {
    /// True once cancelled; blocks while the job is paused.
    fn cancelled(&self) -> bool {
        !self.proceed()
    }
    fn set_total(&self, bytes: u64, files: u64) {
        self.total_bytes.store(bytes, Ordering::Relaxed);
        self.total_files.store(files, Ordering::Relaxed);
    }
    fn begin_file(&self, name: &str) {
        *self.current.lock().unwrap_or_else(|e| e.into_inner()) = name.to_string();
    }
    fn bytes(&self, n: u64) {
        self.done_bytes.fetch_add(n, Ordering::Relaxed);
    }
    fn file_done(&self) {
        self.done_files.fetch_add(1, Ordering::Relaxed);
    }
    fn warning(&self, message: &str) {
        self.warnings.lock().unwrap_or_else(|e| e.into_inner()).push(message.to_string());
    }
}

/// How an extraction job ended: the folders made so far, how many conflicting
/// entries were skipped, and on failure the index of the archive that failed.
pub struct ExtractOutcome {
    pub made: Vec<PathBuf>,
    pub skipped: usize,
    pub failed: Option<(usize, String)>,
}

/// Starts unpacking `archives` into `dest` as a job of the progress panel
/// (progress, pause, cancel). Files finished before a cancel stay.
pub(in crate::ops) fn start_extract_job(
    archives: Vec<PathBuf>,
    dest: PathBuf,
    subfolder: bool,
    tidy: bool,
    password: Option<String>,
    done: futures::channel::oneshot::Sender<ExtractOutcome>,
) {
    let mut job = new_job(FileOp::Copy, &[], dest.clone());
    job.kind = JobKind::Extract;
    job.source_label = job_source_label(&archives);
    let job = Arc::new(job);
    add_job(&job);
    let password = password.map(zeroize::Zeroizing::new);
    std::thread::spawn(move || {
        let _guard = FinishGuard(job.clone());
        let mut outcome = ExtractOutcome { made: Vec::new(), skipped: 0, failed: None };
        let disks = involved_disks(&archives, &dest);
        let Some(_slot) = disk_scheduler().acquire(disks, &job) else {
            outcome.failed = Some((0, folderfox_archive::CANCELLED.into()));
            let _ = done.send(outcome);
            return;
        };
        // Totals of all archives first, so the bar does not restart per archive.
        let (mut bytes, mut files) = (0u64, 0u64);
        for arc in &archives {
            if let Some((b, f)) = crate::fs::archive::declared_totals(arc) {
                bytes = bytes.saturating_add(b);
                files += f;
            }
        }
        job.total_bytes.store(bytes, Ordering::Relaxed);
        job.total_files.store(files, Ordering::Relaxed);
        let skipped = std::sync::atomic::AtomicUsize::new(0);
        let job_for_conflict = job.clone();
        let on_conflict = |name: &str, _target: &Path| -> crate::fs::archive::ExtractConflict {
            use crate::fs::archive::ExtractConflict;
            match job_for_conflict.decide(name) {
                // Cancelling while asking (or after "Skip for all") ends the job as cancelled.
                Conflict::Skip if job_for_conflict.cancel.load(Ordering::Relaxed) => ExtractConflict::Cancel,
                Conflict::Skip => {
                    skipped.fetch_add(1, Ordering::Relaxed);
                    job_for_conflict.record_skipped(name.to_string());
                    ExtractConflict::Skip
                }
                Conflict::Replace => ExtractConflict::Replace,
                Conflict::Rename => ExtractConflict::Rename,
            }
        };
        let warnings_before = job.warnings.lock().unwrap_or_else(|e| e.into_inner()).len();
        for (i, arc) in archives.iter().enumerate() {
            let subfolder = subfolder || (tidy && crate::fs::archive::many_tops(arc));
            match crate::fs::archive::extract_all_interactive(
                arc,
                &dest,
                subfolder,
                password.as_deref().map(String::as_str),
                &*job,
                Some(&on_conflict),
            ) {
                Ok(got) => {
                    job.record_result(got.clone());
                    outcome.made.push(got);
                }
                Err(e) => {
                    let e = if folderfox_archive::is_cancelled(&e) {
                        e
                    } else {
                        format!("{}: {e}", crate::fs::display_name(arc))
                    };
                    // A password question is not an error of the job panel.
                    if crate::fs::archive::is_password_error(&e) {
                        // Off the panel; only the operation log still reads it.
                        *job.error.lock().unwrap_or_else(|x| x.into_inner()) = Some(e.clone());
                        JOBS.lock().unwrap_or_else(|x| x.into_inner()).retain(|j| j.id != job.id);
                    } else if !folderfox_archive::is_cancelled(&e) {
                        *job.error.lock().unwrap_or_else(|x| x.into_inner()) = Some(e.clone());
                    }
                    outcome.failed = Some((i, e));
                    break;
                }
            }
        }
        let new_warnings: Vec<String> = {
            let guard = job.warnings.lock().unwrap_or_else(|e| e.into_inner());
            guard.iter().skip(warnings_before).cloned().collect()
        };
        for w in &new_warnings {
            job.record_skipped(w.clone());
        }
        outcome.skipped = skipped.load(Ordering::Relaxed).saturating_add(new_warnings.len());
        let _ = done.send(outcome);
    });
}

/// Starts packing `sources` into the archive `arc` as a job (used for rar,
/// which runs an external program that cancel can kill).
pub(in crate::ops) fn start_pack_job(
    arc: PathBuf,
    sources: Vec<PathBuf>,
    how: crate::fs::archive::Packing,
    done: futures::channel::oneshot::Sender<Result<PathBuf, String>>,
) {
    let dest = arc.parent().map(Path::to_path_buf).unwrap_or_default();
    let mut job = new_job(FileOp::Copy, &[], dest.clone());
    job.kind = JobKind::Pack;
    job.source_label = job_source_label(&sources);
    job.dest_label = job_dest_label(&dest);
    let job = Arc::new(job);
    add_job(&job);
    std::thread::spawn(move || {
        let _guard = FinishGuard(job.clone());
        struct ZeroizePacking(crate::fs::archive::Packing);
        impl Drop for ZeroizePacking {
            fn drop(&mut self) {
                if let Some(mut pw) = self.0.password.take() {
                    zeroize::Zeroize::zeroize(&mut pw);
                }
            }
        }
        let how = ZeroizePacking(how);
        *job.current.lock().unwrap_or_else(|e| e.into_inner()) =
            arc.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        let result = match disk_scheduler().acquire(involved_disks(&sources, &dest), &job) {
            Some(_slot) => crate::fs::archive::create_with(&arc, &sources, &how.0, &*job),
            None => Err(folderfox_archive::CANCELLED.into()),
        };
        drop(how);
        if let Ok(ref created) = result {
            job.record_result(created.clone());
        }
        if let Err(e) = &result
            && !folderfox_archive::is_cancelled(e)
        {
            *job.error.lock().unwrap_or_else(|x| x.into_inner()) = Some(e.clone());
        }
        let _ = done.send(result);
    });
}

/// Starts a copy into or out of an archive, a move out of one, or a delete
/// inside one as a job of the progress panel (bytes, files, pause, cancel);
/// see `ops::run`. Moves and deletes rewrite the archive (zip and tar only).
pub(in crate::ops) fn start_archive_job(
    op: FileOp,
    sources: Vec<PathBuf>,
    dest: PathBuf,
    done: futures::channel::oneshot::Sender<Result<(), String>>,
) {
    let job = Arc::new(new_job(op, &sources, dest.clone()));
    add_job(&job);
    std::thread::spawn(move || {
        let _guard = FinishGuard(job.clone());
        let result = match disk_scheduler().acquire(involved_disks(&sources, &dest), &job) {
            Some(_slot) => run_archive_job(&job, &sources, &dest),
            None => Err(folderfox_archive::CANCELLED.into()),
        };
        let result = result.map_err(|e| {
            if folderfox_archive::is_cancelled(&e) {
                tr("отменено").to_string()
            } else {
                *job.error.lock().unwrap_or_else(|x| x.into_inner()) = Some(e.clone());
                e
            }
        });
        let _ = done.send(result);
    });
}

pub(super) fn run_archive_job(job: &Job, sources: &[PathBuf], dest: &Path) -> Result<(), String> {
    if matches!(job.op, FileOp::Recycle | FileOp::DeletePermanently) {
        return archive_delete(job, sources);
    }
    match crate::fs::archive::split(dest).filter(|_| !dest.is_dir()) {
        Some((arc, inner)) => archive_into(job, sources, &arc, &inner),
        None => archive_out(job, sources, dest),
    }
}

/// Extracts `inner` of `arc` into `dest`, counting bytes the format did not
/// report itself (iso) so the totals of several items stay consistent.
fn extract_counted(
    job: &Job,
    arc: &Path,
    inner: &str,
    dest: &Path,
    password: &mut Option<(PathBuf, zeroize::Zeroizing<String>)>,
) -> Result<PathBuf, String> {
    let before = job.done_bytes.load(Ordering::Relaxed);
    let files_before = job.done_files.load(Ordering::Relaxed);
    if password.as_ref().is_some_and(|(path, _)| path != arc) {
        *password = None;
    }
    let got = loop {
        let secret = password.as_ref().map(|(_, pw)| pw.as_str());
        match crate::fs::archive::extract_observed(arc, inner, dest, secret, job) {
            Ok(path) => break path,
            Err(folderfox_archive::ArchiveError::PasswordRequired) => {
                // Members are copied sequentially. The failed attempt published nothing.
                job.done_bytes.store(before, Ordering::Relaxed);
                job.done_files.store(files_before, Ordering::Relaxed);
                let retry = password.take().is_some();
                *password = Some((arc.to_owned(), job.ask_password(arc, retry)?));
            }
            Err(e) => return Err(e.into()),
        }
    };
    let expected = crate::fs::archive::inner_totals(arc, inner).map_or(0, |t| t.0);
    let counted = job.done_bytes.load(Ordering::Relaxed).saturating_sub(before);
    job.done_bytes.fetch_add(expected.saturating_sub(counted), Ordering::Relaxed);
    Ok(got)
}

/// (archive, entries inside it) groups of `parts`, in order of first use.
fn group_by_archive(parts: &[(PathBuf, String)]) -> Vec<(PathBuf, Vec<String>)> {
    let mut groups: Vec<(PathBuf, Vec<String>)> = Vec::new();
    for (arc, inner) in parts {
        match groups.iter_mut().find(|(a, _)| a == arc) {
            Some((_, v)) => v.push(inner.clone()),
            None => groups.push((arc.clone(), vec![inner.clone()])),
        }
    }
    groups
}

/// Work of rewriting each archive of `groups` without its entries.
fn rewrite_totals(groups: &[(PathBuf, Vec<String>)]) -> (u64, u64) {
    groups.iter().fold((0u64, 0u64), |(b, f), (arc, inners)| {
        let (rb, rf) = crate::fs::archive::remove_totals(arc, inners);
        (b.saturating_add(rb), f + rf)
    })
}

/// Copy out of archives: every source is extracted into the folder `dest`.
/// Taking files out never changes the archive (a move is a copy here too).
pub(super) fn archive_out(job: &Job, sources: &[PathBuf], dest: &Path) -> Result<(), String> {
    let mut parts = Vec::with_capacity(sources.len());
    let (mut bytes, mut files) = (0u64, 0u64);
    for src in sources {
        let (arc, inner) = crate::fs::archive::split(src).ok_or_else(|| tr("не архив").to_string())?;
        if let Some((b, f)) = crate::fs::archive::inner_totals(&arc, &inner) {
            bytes = bytes.saturating_add(b);
            files += f;
        }
        parts.push((arc, inner));
    }
    job.total_bytes.store(bytes, Ordering::Relaxed);
    job.total_files.store(files, Ordering::Relaxed);
    let mut password = None;
    for (arc, inner) in &parts {
        extract_counted(job, arc, inner, dest, &mut password)?;
    }
    Ok(())
}

/// Delete inside archives: the entries are removed by rewriting each archive.
pub(super) fn archive_delete(job: &Job, sources: &[PathBuf]) -> Result<(), String> {
    let mut parts = Vec::with_capacity(sources.len());
    for src in sources {
        parts.push(crate::fs::archive::split(src).ok_or_else(|| tr("не архив").to_string())?);
    }
    let groups = group_by_archive(&parts);
    let (bytes, files) = rewrite_totals(&groups);
    job.total_bytes.store(bytes, Ordering::Relaxed);
    job.total_files.store(files, Ordering::Relaxed);
    for (arc, inners) in groups {
        crate::fs::archive::remove_observed(&arc, &inners, job)?;
    }
    Ok(())
}

/// Next free `stem (2).ext`, `stem (3).ext`... not in `taken` (exact archive
/// member names, which are case-sensitive on every platform). Folders keep dots
/// intact (`v1.0` → `v1.0 (2)`).
pub(super) fn unique_archive_name(
    name: &str,
    is_dir: bool,
    taken: &HashSet<String>,
    suffixes: &mut HashMap<(String, bool), usize>,
) -> String {
    let (stem, ext) = if is_dir {
        (name, "")
    } else {
        match name.rfind('.') {
            Some(i) if i > 0 => (&name[..i], &name[i..]),
            _ => (name, ""),
        }
    };
    // Within one plan, taken only grows. Recheck the first free suffix:
    // Skip and Replace leave it free, and another source may claim it.
    let n = suffixes.entry((name.to_owned(), is_dir)).or_insert(2);
    loop {
        let candidate = format!("{stem} ({n}){ext}");
        if !taken.contains(&candidate) {
            return candidate;
        }
        *n = n.saturating_add(1);
    }
}

fn archive_inner_path(inner: &str, name: &str) -> String {
    let base = inner.trim_matches(['/', '\\']);
    if base.is_empty() {
        name.to_string()
    } else {
        format!("{base}/{name}")
    }
}

/// Copy into the folder `inner` of the writable archive `arc`. Sources inside
/// other archives are unpacked to a staging folder in the user cache first
/// (not /tmp: often in RAM); that work counts as progress too.
fn archive_into(job: &Job, sources: &[PathBuf], arc: &Path, inner: &str) -> Result<(), String> {
    static SEQ: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
    let split_src: Vec<Option<(PathBuf, String)>> =
        sources.iter().map(|s| crate::fs::archive::split(s).filter(|(_, i)| !i.is_empty())).collect();
    let (totals_bytes, totals_files) = archive_into_totals(sources, &split_src);
    job.total_bytes.store(totals_bytes, Ordering::Relaxed);
    job.total_files.store(totals_files, Ordering::Relaxed);
    let mut staging: Option<PathBuf> = None;
    let result = (|| {
        let mut paths = Vec::with_capacity(sources.len());
        let mut password = None;
        for (src, from) in sources.iter().zip(&split_src) {
            match from {
                Some((from, from_inner)) => {
                    let dir = match &staging {
                        Some(d) => d.clone(),
                        None => {
                            let n = SEQ.fetch_add(1, Ordering::Relaxed);
                            let d = dirs::cache_dir()
                                .unwrap_or_else(std::env::temp_dir)
                                .join("FolderFox")
                                .join("staging")
                                .join(format!("{}-{n}", std::process::id()));
                            std::fs::create_dir_all(&d).map_err(|e| e.to_string())?;
                            staging = Some(d.clone());
                            d
                        }
                    };
                    paths.push(extract_counted(job, from, from_inner, &dir, &mut password)?);
                }
                None => paths.push(src.clone()),
            }
        }
        let existing = if arc.exists() {
            crate::fs::archive::list(arc, inner).map_err(|e| e.to_string())?
        } else {
            Vec::new()
        };
        // Archive member paths are exact and case-sensitive even on Windows,
        // so `Readme.txt` and `README.txt` stay distinct and replacing one
        // never deletes the other.
        let mut existing_meta: HashMap<String, (u64, Option<std::time::SystemTime>)> = HashMap::new();
        let mut directories = HashSet::new();
        for entry in existing {
            if entry.is_dir {
                directories.insert(entry.name.clone());
            }
            existing_meta.entry(entry.name).or_insert((entry.size, entry.modified));
        }
        let mut taken: HashSet<String> = existing_meta.keys().cloned().collect();
        let mut suffixes = HashMap::new();
        let mut planned: Vec<Option<(PathBuf, String)>> = Vec::new();
        let mut planned_by_name: HashMap<String, usize> = HashMap::new();
        let mut replaces: Vec<String> = Vec::new();
        let mut replaced_paths: HashSet<String> = HashSet::new();
        let base_dir = inner.trim_matches(['/', '\\']);
        let virtual_path = |name: &str| {
            if base_dir.is_empty() {
                arc.join(name)
            } else {
                arc.join(base_dir).join(name)
            }
        };
        for path in &paths {
            let orig = match path.file_name() {
                Some(name) if !name.is_empty() => name.to_string_lossy().into_owned(),
                _ => return Err(tr("не архив").to_string()),
            };
            if job.cancel.load(Ordering::Relaxed) {
                return Err(folderfox_archive::CANCELLED.into());
            }
            // Archive replacement is file-only. A folder conflict keeps both
            // trees, even under a previous file's Replace All decision.
            let is_dir = path.is_dir();
            if !taken.contains(&orig) || is_dir || directories.contains(&orig) {
                let name = if taken.contains(&orig) {
                    unique_archive_name(&orig, is_dir, &taken, &mut suffixes)
                } else {
                    orig
                };
                if is_dir {
                    directories.insert(name.clone());
                }
                taken.insert(name.clone());
                let ix = planned.len();
                planned.push(Some((path.clone(), name.clone())));
                planned_by_name.insert(name, ix);
                continue;
            }
            let preview_candidate = unique_archive_name(&orig, is_dir, &taken, &mut suffixes);
            let old_meta = existing_meta.get(&orig).copied().or_else(|| {
                planned_by_name
                    .get(&orig)
                    .and_then(|&ix| planned.get(ix))
                    .and_then(|slot| slot.as_ref())
                    .and_then(|(p, _)| std::fs::metadata(p).ok().map(|m| (m.len(), m.modified().ok())))
            });
            let decision = job.decide_with_versions(
                path,
                &virtual_path(&orig),
                old_meta,
                virtual_path(&preview_candidate),
            );
            if job.cancel.load(Ordering::Relaxed) {
                return Err(folderfox_archive::CANCELLED.into());
            }
            match decision {
                Conflict::Skip => job.record_skipped(orig),
                Conflict::Replace => {
                    if existing_meta.contains_key(&orig) {
                        let target = archive_inner_path(inner, &orig);
                        if replaced_paths.insert(target.clone()) {
                            replaces.push(target);
                        }
                    }
                    if let Some(prev) = planned_by_name.remove(&orig)
                        && let Some(slot) = planned.get_mut(prev)
                    {
                        *slot = Some((path.clone(), orig.clone()));
                        planned_by_name.insert(orig, prev);
                    } else {
                        let ix = planned.len();
                        planned.push(Some((path.clone(), orig.clone())));
                        planned_by_name.insert(orig, ix);
                    }
                }
                Conflict::Rename => {
                    let candidate = preview_candidate;
                    taken.insert(candidate.clone());
                    let ix = planned.len();
                    planned.push(Some((path.clone(), candidate.clone())));
                    planned_by_name.insert(candidate, ix);
                }
            }
        }
        let planned: Vec<(PathBuf, String)> = planned.into_iter().flatten().collect();
        if planned.is_empty() {
            return Ok(());
        }
        let _added = crate::fs::archive::add_observed_with_names_and_record(
            job.window,
            arc,
            inner,
            &planned,
            &replaces,
            job,
        )?;
        Ok(())
    })();
    if let Some(d) = staging {
        let _ = std::fs::remove_dir_all(d);
    }
    result
}

/// Work of `archive_into`: files on disk are written once; files taken from
/// another archive are unpacked and then written, so they count twice.
pub(super) fn archive_into_totals(sources: &[PathBuf], split_src: &[Option<(PathBuf, String)>]) -> (u64, u64) {
    let (mut bytes, mut files) = (0u64, 0u64);
    for (src, from) in sources.iter().zip(split_src) {
        let (b, f, times) = match from {
            Some((arc, inner)) => {
                let (b, f) = crate::fs::archive::inner_totals(arc, inner).unwrap_or((0, 0));
                (b, f, 2)
            }
            None => {
                let (b, f) = crate::fs::archive::tree_totals(std::slice::from_ref(src));
                (b, f, 1)
            }
        };
        bytes = bytes.saturating_add(b.saturating_mul(times));
        files += f * times;
    }
    (bytes, files)
}
