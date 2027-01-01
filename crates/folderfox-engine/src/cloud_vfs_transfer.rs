//! Native transfer planning and engine.

use super::*;

/// A folder to copy into: local or inside a cloud.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum Place {
    Local(PathBuf),
    Remote { acc: String, rel: String },
}

impl Place {
    pub(super) fn of(p: &Path) -> Place {
        match parse(p) {
            Some((acc, rel)) => Place::Remote { acc: canonical(&acc), rel: rel.trim_matches('/').to_string() },
            None => Place::Local(p.to_path_buf()),
        }
    }

    pub(super) fn child(&self, name: &str) -> Place {
        match self {
            Place::Local(p) => Place::Local(p.join(name)),
            Place::Remote { acc, rel } => Place::Remote { acc: acc.clone(), rel: join_rel(rel, name) },
        }
    }
}

pub(super) fn join_rel(dir: &str, name: &str) -> String {
    let dir = dir.trim_matches('/');
    if dir.is_empty() { name.to_string() } else { format!("{dir}/{name}") }
}

/// True when `dest` is `src` or lies inside it.
pub(super) fn place_inside(dest: &Place, src: &Place) -> bool {
    match (dest, src) {
        (Place::Local(d), Place::Local(s)) => crate::util::path_starts_with(d, s),
        (Place::Remote { acc: da, rel: dr }, Place::Remote { acc: sa, rel: sr }) => {
            da == sa && !sr.is_empty() && (dr == sr || dr.starts_with(&format!("{sr}/")))
        }
        _ => false,
    }
}

/// True when `src` already lives directly in the folder `dest`.
pub(super) fn place_parent_is(src: &Place, dest: &Place) -> bool {
    match (src, dest) {
        (Place::Local(s), Place::Local(d)) => s.parent().is_some_and(|p| crate::util::path_eq(p, d)),
        (Place::Remote { acc: sa, rel: sr }, Place::Remote { acc: da, rel: dr }) => {
            sa == da && folderfox_cloud::split_rel(sr).0 == dr
        }
        _ => false,
    }
}

/// Whether uploading `name` into `dest_rel` would hit the very item at
/// `src_rel` (same account). For FTP (`case_insensitive = true`), paths
/// differing only in case also count as the same item so moving `Docs/a.txt`
/// into `docs` on a case-insensitive server cannot delete the only copy.
pub(super) fn same_remote_for(
    src_acc: &str,
    src_rel: &str,
    dest_acc: &str,
    dest_rel: &str,
    name: &str,
    case_insensitive: bool,
) -> bool {
    if src_acc != dest_acc {
        return false;
    }
    let a = src_rel.trim_matches('/');
    let b = join_rel(dest_rel, name);
    a == b || (case_insensitive && a.to_lowercase() == b.to_lowercase())
}

#[cfg(test)]
pub(super) fn same_remote(src_acc: &str, src_rel: &str, dest_acc: &str, dest_rel: &str, name: &str) -> bool {
    same_remote_for(src_acc, src_rel, dest_acc, dest_rel, name, false)
}

pub(super) enum WithinAccount {
    Complete,
    KeepBoth,
    Transfer,
}

/// Apply the same rules even when a plugin elsewhere in the batch selected
/// the plugin engine. Both callers have already matched canonical account IDs.
pub(super) fn within_account(
    job: &Job,
    prof: &CloudProfile,
    entry: &RemoteEntry,
    rel: &str,
    name: &str,
) -> Result<WithinAccount, String> {
    let same = same_remote_for(&prof.id, &entry.rel_path, &prof.id, rel, name, prof.kind == CloudKind::Ftp);
    if same && job.op == FileOp::Copy {
        return Ok(WithinAccount::KeepBoth);
    }
    if prof.kind == CloudKind::Immich {
        link_immich_photo(job, prof, entry, rel)?;
    } else if same {
        job.done_files.fetch_add(1, Ordering::Relaxed);
    } else {
        return Ok(WithinAccount::Transfer);
    }
    Ok(WithinAccount::Complete)
}

/// An Immich upload can resolve to the original asset. Within one library
/// only change membership, never follow an upload with asset deletion.
fn link_immich_photo(job: &Job, prof: &CloudProfile, entry: &RemoteEntry, rel: &str) -> Result<(), String> {
    let fail = |e: String| format!("{}: {}", entry.name, describe_err(&e));
    *job.current.lock().unwrap_or_else(|e| e.into_inner()) = entry.name.clone();
    // A displayed name may have been sanitized. Compare folders, not filenames,
    // so moving within an album can never remove its own membership.
    if folderfox_cloud::split_rel(&entry.rel_path).0 != rel.trim_matches('/') {
        folderfox_cloud::link_within(prof, entry, rel, dest_id(prof, rel).as_deref()).map_err(fail)?;
        if job.op == FileOp::Move {
            if !job.proceed() {
                return Err(tr("отменено").into());
            }
            folderfox_cloud::unlink_within(prof, entry).map_err(fail)?;
        }
    }
    // The remote-to-remote plan budgeted a download and an upload.
    let _ = job.total_bytes.try_update(Ordering::Relaxed, Ordering::Relaxed, |n| Some(n.saturating_sub(entry.size)));
    job.done_bytes.fetch_add(entry.size, Ordering::Relaxed);
    job.done_files.fetch_add(1, Ordering::Relaxed);
    Ok(())
}

pub(super) fn add_transfer_totals(job: &Job, bytes: u64, files: u64) {
    // A native phase may have already finished in this same job.
    let _ = job.total_bytes.try_update(Ordering::Relaxed, Ordering::Relaxed, |n| Some(n.saturating_add(bytes)));
    job.total_files.fetch_add(files, Ordering::Relaxed);
}

/// A native move may have recorded a whole directory for Undo. Once a
/// download adds a child, undoing that rename would take cloud files with
/// it. Invalidate the ancestor once per merged root, using the new child's
/// exact path so that independent file moves remain reversible.
pub(super) struct LocalMerges(Option<HashSet<PathBuf>>);

impl LocalMerges {
    pub(super) fn new(job: &Job) -> Self {
        // Only the native phase records a destination before cloud planning.
        let native_move = job.op == FileOp::Move && job.result_path.lock().unwrap_or_else(|e| e.into_inner()).is_some();
        Self(native_move.then(HashSet::new))
    }

    pub(super) fn added(&mut self, job: &Job, path: &Path) {
        let Some(roots) = &mut self.0 else { return };
        if path.parent() == Some(job.dest.as_path()) {
            return;
        }
        let Ok(relative) = path.strip_prefix(&job.dest) else { return };
        let Some(root) = relative.iter().next() else { return };
        if !roots.contains(Path::new(root)) {
            crate::history::invalidate_replaced(&[path.to_path_buf()]);
            roots.insert(PathBuf::from(root));
        }
    }

    pub(super) fn ensure_dir(&mut self, job: &Job, dir: &Path, name: &str) -> Result<(), String> {
        let path = dir.join(name);
        match std::fs::symlink_metadata(&path) {
            Ok(m) if m.is_dir() => Ok(()),
            Ok(_) => Err(trf("«{}» уже существует и это не папка", &[&name])),
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                std::fs::create_dir_all(&path).map_err(|e| format!("{}: {e}", path.display()))?;
                self.added(job, &path);
                Ok(())
            }
            Err(e) => Err(format!("{}: {e}", path.display())),
        }
    }
}

/// Remote directory listing as exact name -> is-folder. Remote names are
/// case-sensitive, unlike local Windows names.
pub(super) fn folder_names(entries: impl IntoIterator<Item = RemoteEntry>) -> HashMap<String, bool> {
    entries.into_iter().map(|e| (e.name, e.is_dir)).collect()
}

/// Whether a remote name is present in a folder listing. When `case_insensitive`
/// is true (FTP, where many servers run on Windows/FAT/exFAT), a case-only match
/// is also treated as taken so `RNTO` never silently overwrites another file.
pub(super) fn folder_kind_for(names: &HashMap<String, bool>, name: &str, case_insensitive: bool) -> Option<bool> {
    if let Some(&is_dir) = names.get(name) {
        return Some(is_dir);
    }
    if !case_insensitive {
        return None;
    }

    // Keep one scan: Unicode and ASCII keys can match the same name (e.g. K and K).
    let lower = (!name.is_ascii()).then(|| name.to_lowercase());
    let query = lower.as_deref().unwrap_or(name);
    names.iter().find_map(|(key, &is_dir)| {
        let matches = if key.is_ascii() {
            key.eq_ignore_ascii_case(query)
        } else {
            key.to_lowercase().eq_ignore_ascii_case(query)
        };
        matches.then_some(is_dir)
    })
}

pub(super) enum Src {
    Local(PathBuf),
    Remote { acc: String, entry: RemoteEntry },
}

pub(super) enum Step {
    Dir { to: Place, name: String },
    File { from: Src, to: Place, name: String, size: u64 },
}

pub(super) struct Ctx<'a> {
    job: &'a Job,
    merges: LocalMerges,
    pub(super) moving: bool,
    pub(super) profiles: Option<folderfox_cloud::CloudProfiles>,
    /// Exact remote names with is-folder known to exist in a cloud folder
    /// (remote paths are case-sensitive: `Docs` and `docs` differ).
    pub(super) names: HashMap<(String, String), HashMap<String, bool>>,
    /// Something was left behind: source folders must stay.
    pub(super) skipped: bool,
    /// What the user must be told at the end (renamed, skipped, left).
    pub(super) notes: Vec<String>,
    /// Local directories planned during `plan_local` (pre-order, pruned in reverse).
    pub(super) planned_local_dirs: Vec<PathBuf>,
    /// Remote directories planned during `plan_remote` (pre-order, pruned in reverse).
    planned_remote_dirs: Vec<(String, RemoteEntry)>,
    /// Remote folders already planned, so a link loop cannot plan one twice.
    visited_remote_dirs: HashSet<(String, String)>,
    /// Reported once when a backend cannot safely prune empty folders (WebDAV/Cloudreve).
    dav_prune_noted: bool,
}

impl<'a> Ctx<'a> {
    pub(super) fn new(job: &'a Job) -> Self {
        Self {
            job,
            merges: LocalMerges::new(job),
            moving: job.op == FileOp::Move,
            profiles: None,
            names: HashMap::new(),
            skipped: false,
            notes: Vec::new(),
            planned_local_dirs: Vec::new(),
            planned_remote_dirs: Vec::new(),
            visited_remote_dirs: HashSet::new(),
            dav_prune_noted: false,
        }
    }

    pub(super) fn prof(&mut self, acc: &str) -> Result<CloudProfile, String> {
        if let Some(p) = adhoc_find(acc) {
            return usable(p);
        }
        let all = self.profiles.get_or_insert_with(crate::cloud_store::load_profiles);
        let p = all
            .profiles
            .iter()
            .find(|p| p.id == acc)
            .cloned()
            .ok_or_else(|| trf("Облако «{}» не найдено", &[&acc]))?;
        usable(p)
    }

    /// What a cloud folder holds. A folder that does not exist is empty; any
    /// other failure is an error (it must never read as "no conflicts").
    /// Immich is not listed (it keeps duplicates apart by itself), except the
    /// list of albums.
    pub(super) fn existing(&mut self, acc: &str, rel: &str) -> Result<&mut HashMap<String, bool>, String> {
        let key = (acc.to_string(), rel.to_string());
        if !self.names.contains_key(&key) {
            let prof = self.prof(acc)?;
            let mut map = HashMap::new();
            if (prof.kind != CloudKind::Immich || rel == "Albums")
                && let Some(list) = folderfox_cloud::list_existing(&prof, rel).map_err(|e| describe_err(&e))? {
                    map.extend(folder_names(list));
                }
            self.names.insert(key.clone(), map);
        }
        Ok(self.names.get_mut(&key).expect("just inserted"))
    }

    /// The name to use for `name` at the destination, or `None` to skip the
    /// item. Changes and skips are reported at the end.
    pub(super) fn dest_name(&mut self, name: &str, dest: &Place) -> Option<String> {
        match fix_name(name, matches!(dest, Place::Local(_))) {
            NameFix::Same => Some(name.to_string()),
            NameFix::Changed(n) => {
                self.notes.push(format!("{name} → {n}"));
                Some(n)
            }
            NameFix::Skip => {
                self.notes.push(trf("{} (пропущено)", &[&name.escape_debug().to_string()]));
                self.skipped = true;
                None
            }
        }
    }

    pub(super) fn plan_local(&mut self, path: &Path, dest: &Place, steps: &mut Vec<Step>) -> Result<(), String> {
        if !self.job.proceed() {
            return Err(tr("отменено").into());
        }
        let meta = std::fs::symlink_metadata(path).map_err(|e| format!("{}: {e}", path.display()))?;
        let raw = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        if meta.file_type().is_symlink() {
            if self.notes.len() < 50 {
                self.notes.push(trf("{} (ссылка пропущена)", &[&raw.escape_debug().to_string()]));
            }
            self.skipped = true;
            return Ok(());
        }
        if !meta.is_dir() && !meta.is_file() {
            if self.notes.len() < 50 {
                self.notes.push(trf("{} (спецфайл пропущен)", &[&raw.escape_debug().to_string()]));
            }
            self.skipped = true;
            return Ok(());
        }
        let Some(name) = self.dest_name(&raw, dest) else { return Ok(()) };
        if meta.is_dir() {
            self.planned_local_dirs.push(path.to_path_buf());
            steps.push(Step::Dir { to: dest.clone(), name: name.clone() });
            let sub = dest.child(&name);
            for item in std::fs::read_dir(path).map_err(|e| format!("{}: {e}", path.display()))? {
                let item = item.map_err(|e| e.to_string())?;
                self.plan_local(&item.path(), &sub, steps)?;
            }
        } else {
            steps.push(Step::File { from: Src::Local(path.to_path_buf()), to: dest.clone(), name, size: meta.len() });
        }
        Ok(())
    }

    /// Maximum folder nesting planned from a cloud tree; guards against links
    /// that point back at an ancestor (SFTP servers can report link loops).
    const MAX_REMOTE_DEPTH: usize = 64;

    pub(super) fn plan_remote(
        &mut self,
        acc: &str,
        entry: RemoteEntry,
        dest: &Place,
        steps: &mut Vec<Step>,
        depth: usize,
    ) -> Result<(), String> {
        if !self.job.proceed() {
            return Err(tr("отменено").into());
        }
        if entry.is_dir {
            let key = (acc.to_string(), entry.rel_path.trim_matches('/').to_string());
            if depth >= Self::MAX_REMOTE_DEPTH || !self.visited_remote_dirs.insert(key) {
                if self.notes.len() < 50 {
                    self.notes.push(trf("{} (пропущено)", &[&entry.name.escape_debug().to_string()]));
                }
                self.skipped = true;
                return Ok(());
            }
        }
        let Some(name) = self.dest_name(&entry.name, dest) else { return Ok(()) };
        if entry.is_dir {
            self.planned_remote_dirs.push((acc.to_string(), entry.clone()));
            steps.push(Step::Dir { to: dest.clone(), name: name.clone() });
            let sub = dest.child(&name);
            let prof = self.prof(acc)?;
            let children = folderfox_cloud::list(&prof, &entry.rel_path).map_err(|e| format!("{}: {}", entry.name, describe_err(&e)))?;
            for child in children {
                self.plan_remote(acc, child, &sub, steps, depth + 1)?;
            }
        } else {
            let size = entry.size;
            steps.push(Step::File { from: Src::Remote { acc: acc.to_string(), entry }, to: dest.clone(), name, size });
        }
        Ok(())
    }

    pub(super) fn ensure_dir(&mut self, to: &Place, name: &str) -> Result<(), String> {
        match to {
            Place::Local(dir) => self.merges.ensure_dir(self.job, dir, name),
            Place::Remote { acc, rel } => {
                let ci = self.prof(acc)?.kind == CloudKind::Ftp;
                match folder_kind_for(self.existing(acc, rel)?, name, ci) {
                    Some(true) => return Ok(()),
                    Some(false) => return Err(trf("«{}» уже существует и это не папка", &[&name])),
                    None => {}
                }
                let prof = self.prof(acc)?;
                folderfox_cloud::mkdir(&prof, rel, name).map_err(|e| format!("{name}: {}", describe_err(&e)))?;
                self.existing(acc, rel)?.insert(name.to_string(), true);
                self.names.insert((acc.clone(), join_rel(rel, name)), HashMap::new());
                Ok(())
            }
        }
    }

    /// After a move, checks the uploaded file really is on the server with the expected size.
    /// Non-Immich backends never accept zero for a non-empty source; Immich feeds rely on
    /// `put_to`'s `Created { id }` response and album listings tolerate unextracted EXIF size `0`.
    fn verify_upload(&mut self, acc: &str, rel: &str, name: &str, expected: Option<u64>) -> Result<(), String> {
        let prof = self.prof(acc)?;
        verify_cloud_upload(&prof, rel, name, expected)
    }

    pub(super) fn do_file(&mut self, from: &Src, to: &Place, name: &str) -> Result<(), String> {
        let job = self.job;
        let fail = |e: String| format!("{name}: {}", describe_err(&e));
        // The item itself: a move is a no-op, a copy keeps both.
        let same = match (from, to) {
            (Src::Remote { acc, entry }, Place::Remote { acc: dacc, rel }) if acc == dacc => {
                match within_account(job, &self.prof(acc)?, entry, rel, name)? {
                    WithinAccount::Complete => return Ok(()),
                    WithinAccount::KeepBoth => true,
                    WithinAccount::Transfer => false,
                }
            }
            _ => false,
        };
        let mut target = name.to_string();
        let mut overwrite = false;
        // None: free; Some(is_folder): taken.
        let taken: Option<bool> = match to {
            Place::Local(dir) => std::fs::symlink_metadata(dir.join(name)).ok().map(|m| m.is_dir()),
            Place::Remote { acc, rel } => {
                let ci = self.prof(acc)?.kind == CloudKind::Ftp;
                folder_kind_for(self.existing(acc, rel)?, name, ci)
            }
        };
        if same {
            target = self.free_name(to, name)?;
        } else if let Some(is_folder) = taken {
            match job.decide(name) {
                // A cancel while asked also answers Skip: it is no skip.
                Conflict::Skip if job.cancel.load(Ordering::Relaxed) => return Err(tr("отменено").into()),
                Conflict::Skip => {
                    job.done_files.fetch_add(1, Ordering::Relaxed);
                    self.skipped = true;
                    return Ok(());
                }
                Conflict::Rename => target = self.free_name(to, name)?,
                Conflict::Replace if is_folder => {
                    return Err(trf("«{}» — это папка: заменить её файлом нельзя", &[&name]));
                }
                Conflict::Replace => overwrite = true,
            }
        }
        *job.current.lock().unwrap_or_else(|e| e.into_inner()) = name.to_string();
        let progress = JobProgress(job);
        let mut verify: Option<(String, String, Option<u64>)> = None;
        let mut local_before: Option<LocalFileStamp> = None;
        let mut published_local: Option<(PathBuf, LocalFileStamp)> = None;
        match (from, to) {
            (Src::Local(p), Place::Remote { acc, rel }) => {
                let prof = self.prof(acc)?;
                let before = local_file_stamp(p).map_err(|e| format!("{}: {e}", p.display()))?;
                let len = before.len;
                local_before = Some(before);
                folderfox_cloud::put_to(&prof, p, rel, dest_id(&prof, rel).as_deref(), &target, overwrite, &progress).map_err(fail)?;
                verify = Some((acc.clone(), rel.clone(), Some(len)));
            }
            (Src::Remote { acc, entry }, Place::Local(dir)) => {
                let prof = self.prof(acc)?;
                let dest_path = dir.join(&target);
                let (_got, stamp) = download_to(&prof, entry, &dest_path, overwrite, self.moving, None, &progress).map_err(fail)?;
                if self.moving {
                    if !overwrite {
                        self.merges.added(job, &dest_path);
                    }
                    published_local = Some((dest_path, stamp));
                }
            }
            (Src::Remote { acc, entry }, Place::Remote { acc: dacc, rel }) => {
                let (sprof, dprof) = (self.prof(acc)?, self.prof(dacc)?);
                let tmp = cache_root().join(".tmp").join(part_name());
                let res = download_to(&sprof, entry, &tmp, true, false, None, &progress).and_then(|(got, _)| {
                    folderfox_cloud::put_to(&dprof, &tmp, rel, dest_id(&dprof, rel).as_deref(), &target, overwrite, &progress)?;
                    Ok(got)
                });
                let _ = std::fs::remove_file(&tmp);
                let got = res.map_err(fail)?;
                let expected = remote_transfer_expected_size(sprof.kind, entry.size, got);
                verify = Some((dacc.clone(), rel.clone(), expected));
            }
            (Src::Local(_), Place::Local(_)) => return Err(tr("для облака это действие недоступно").into()),
        }
        if self.moving
            && let Some((acc, rel, len)) = verify
        {
            self.verify_upload(&acc, &rel, &target, len).map_err(|e| format!("{name}: {e}"))?;
        }
        if let Place::Remote { acc, rel } = to {
            self.existing(acc, rel)?.insert(target, false);
        }
        job.done_files.fetch_add(1, Ordering::Relaxed);
        if self.moving {
            if !job.proceed() {
                return Err(tr("отменено").into());
            }
            match from {
                Src::Local(p) => {
                    let unchanged = local_before
                        .as_ref()
                        .is_some_and(|b| local_file_stamp(p).ok().as_ref() == Some(b));
                    if !unchanged {
                        return Err(trf(
                            "«{}» изменился во время переноса: исходник сохранён",
                            &[&crate::fs::display_name(p)],
                        ));
                    }
                    std::fs::remove_file(p).map_err(|e| format!("{}: {e}", p.display()))?;
                }
                Src::Remote { acc, entry } => {
                    if let Some((dest_p, expected)) = &published_local
                        && local_file_stamp(dest_p).ok().as_ref() != Some(expected)
                    {
                        return Err(trf("«{}» изменился после сохранения: исходник в облаке сохранён", &[&name]));
                    }
                    let prof = self.prof(acc)?;
                    folderfox_cloud::delete(&prof, entry).map_err(fail)?;
                }
            }
        }
        Ok(())
    }

    /// Moves one source item inside its account on the server (no data
    /// transfer) when the service can and nothing is in the way. `Ok(false)`:
    /// do it the slow way (copy, then delete), which also handles name
    /// conflicts and merging folders.
    pub(super) fn try_server_move(&mut self, acc: &str, rel: &str, dacc: &str, drel: &str) -> Result<bool, String> {
        if acc != dacc {
            return Ok(false);
        }
        let prof = self.prof(acc)?;
        if !folderfox_cloud::can_move_within(prof.kind) {
            return Ok(false);
        }
        let entry = resolve_entry(&prof, rel).map_err(|e| describe_err(&e))?;
        let name = entry.name.clone();
        if !matches!(fix_name(&name, false), NameFix::Same) {
            return Ok(false);
        }
        let ci = prof.kind == CloudKind::Ftp;
        if same_remote_for(acc, &entry.rel_path, dacc, drel, &name, ci) {
            // Already there: a move is a no-op.
            self.job.done_files.fetch_add(1, Ordering::Relaxed);
            return Ok(true);
        }
        if folder_kind_for(self.existing(dacc, drel)?, &name, ci).is_some() {
            return Ok(false);
        }
        *self.job.current.lock().unwrap_or_else(|e| e.into_inner()) = name.clone();
        match folderfox_cloud::move_within(&prof, &entry, drel, &name) {
            Ok(()) => {}
            Err(e) if folderfox_cloud::is_unsupported(&e) => return Ok(false),
            Err(e) => return Err(format!("{name}: {}", describe_err(&e))),
        }
        self.existing(dacc, drel)?.insert(name.to_string(), entry.is_dir);
        self.job.done_files.fetch_add(1, Ordering::Relaxed);
        Ok(true)
    }

    /// `name`, or the first "name (2)" that is free in `to`.
    pub(super) fn free_name(&mut self, to: &Place, name: &str) -> Result<String, String> {
        Ok(match to {
            Place::Local(dir) => unique_name(|n| std::fs::symlink_metadata(dir.join(n)).is_ok(), name),
            Place::Remote { acc, rel } => {
                let ci = self.prof(acc)?.kind == CloudKind::Ftp;
                let taken = self.existing(acc, rel)?;
                unique_name(|n| folder_kind_for(taken, n, ci).is_some(), name)
            }
        })
    }

    /// Removes planned cloud folders emptied by a move, bottom-up, using ONLY
    /// non-recursive empty-dir deletion (`delete_empty_dir`). Backends whose
    /// DELETE is recursive (WebDAV/Nextcloud/Cloudreve) are never pruned.
    pub(super) fn prune_remote_planned(&mut self) -> Result<(), String> {
        let dirs = std::mem::take(&mut self.planned_remote_dirs);
        for (acc, entry) in dirs.into_iter().rev() {
            if !self.job.proceed() {
                return Err(tr("отменено").into());
            }
            let prof = self.prof(&acc)?;
            if prof.kind == CloudKind::Immich {
                continue;
            }
            if !folderfox_cloud::can_prune_empty_dir(prof.kind) {
                if !self.dav_prune_noted {
                    self.dav_prune_noted = true;
                    self.notes.push(
                        tr("Пустые папки на сервере оставлены (WebDAV не поддерживает безопасное удаление только пустой папки)")
                            .into(),
                    );
                }
                continue;
            }
            if folderfox_cloud::delete_empty_dir(&prof, &entry).is_err() && self.notes.len() < 50 {
                self.notes.push(trf("Папка «{}» не пуста и оставлена", &[&entry.name]));
            }
        }
        Ok(())
    }
}

// --------------------------------------------------------- plugin transfers
