//! Transfers that involve a plugin file system.

use super::*;

pub(super) enum PSrc {
    Local(PathBuf),
    Plugin { pid: String, acc: String, rel: String },
    Cloud { acc: String, entry: RemoteEntry },
}

pub(super) enum PStep {
    Dir { to: Place, name: String },
    File { from: PSrc, to: Place, name: String, size: u64 },
}

pub(super) struct PluginTf<'a> {
    job: &'a Job,
    merges: LocalMerges,
    moving: bool,
    pub(super) profs: HashMap<String, CloudProfile>,
    pub(super) names: HashMap<(String, String), HashMap<String, bool>>,
    notes: Vec<String>,
    pub(super) skipped: bool,
    local_src_dirs: Vec<PathBuf>,
    plugin_src_dirs: Vec<(String, String)>,
    cloud_src_dirs: Vec<(String, RemoteEntry)>,
    visited: HashSet<(String, String)>,
}

pub(super) fn dest_name(notes: &mut Vec<String>, skipped: &mut bool, name: &str, dest: &Place) -> Option<String> {
    match fix_name(name, matches!(dest, Place::Local(_))) {
        NameFix::Same => Some(name.to_string()),
        NameFix::Changed(n) => {
            notes.push(format!("{name} → {n}"));
            Some(n)
        }
        NameFix::Skip => {
            notes.push(trf("{} (пропущено)", &[&name.escape_debug().to_string()]));
            *skipped = true;
            None
        }
    }
}

impl<'a> PluginTf<'a> {
    pub(super) fn new(job: &'a Job) -> Self {
        Self {
            job,
            merges: LocalMerges::new(job),
            moving: job.op == FileOp::Move,
            profs: HashMap::new(),
            names: HashMap::new(),
            notes: Vec::new(),
            skipped: false,
            local_src_dirs: Vec::new(),
            plugin_src_dirs: Vec::new(),
            cloud_src_dirs: Vec::new(),
            visited: HashSet::new(),
        }
    }

    pub(super) fn prof(&mut self, acc: &str) -> Result<CloudProfile, String> {
        if let Some(p) = self.profs.get(acc) {
            return Ok(p.clone());
        }
        let p = profile(acc)?;
        self.profs.insert(acc.to_string(), p.clone());
        Ok(p)
    }

    pub(super) fn names_for(&mut self, to: &Place) -> Result<&mut HashMap<String, bool>, String> {
        let Place::Remote { acc, rel } = to else {
            return Err(tr("сюда нельзя копировать: это не папка").into());
        };
        let rel = rel.trim_matches('/').to_string();
        let key = (acc.clone(), rel.clone());
        if !self.names.contains_key(&key) {
            let mut map = HashMap::new();
            if let Some(pid) = plugin_vfs_id(acc) {
                let prefs = plugin_prefs();
                let list = crate::plugin_vfs::plugins().list(pid, &rel, &prefs).map_err(|e| describe_err(&e))?;
                for e in list {
                    map.insert(e.name, e.is_dir);
                }
            } else {
                let prof = self.prof(acc)?;
                if (prof.kind != CloudKind::Immich || rel == "Albums")
                    && let Some(list) = folderfox_cloud::list_existing(&prof, &rel).map_err(|e| describe_err(&e))?
                {
                    map.extend(folder_names(list));
                }
            }
            self.names.insert(key.clone(), map);
        }
        match self.names.get_mut(&key) {
            Some(map) => Ok(map),
            None => Err(tr("сюда нельзя копировать: это не папка").into()),
        }
    }

    fn dest_kind(&mut self, to: &Place, name: &str) -> Result<Option<bool>, String> {
        match to {
            Place::Local(dir) => Ok(std::fs::symlink_metadata(dir.join(name)).ok().map(|m| m.is_dir())),
            Place::Remote { acc, .. } => {
                let ci = plugin_vfs_id(acc).is_none()
                    && self.prof(acc).is_ok_and(|p| p.kind == CloudKind::Ftp);
                Ok(folder_kind_for(self.names_for(to)?, name, ci))
            }
        }
    }

    pub(super) fn free_name(&mut self, to: &Place, name: &str) -> Result<String, String> {
        match to {
            Place::Local(dir) => Ok(unique_name(|n| std::fs::symlink_metadata(dir.join(n)).is_ok(), name)),
            Place::Remote { acc, .. } => {
                let ci = plugin_vfs_id(acc).is_none()
                    && self.prof(acc).is_ok_and(|p| p.kind == CloudKind::Ftp);
                let taken = self.names_for(to)?;
                Ok(unique_name(|n| folder_kind_for(taken, n, ci).is_some(), name))
            }
        }
    }

    pub(super) fn ensure_dir(&mut self, to: &Place, name: &str) -> Result<(), String> {
        match to {
            Place::Local(dir) => self.merges.ensure_dir(self.job, dir, name),
            Place::Remote { acc, rel } => {
                match self.dest_kind(to, name)? {
                    Some(true) => return Ok(()),
                    Some(false) => return Err(trf("«{}» уже существует и это не папка", &[&name])),
                    None => {}
                }
                if let Some(pid) = plugin_vfs_id(acc) {
                    let prefs = plugin_prefs();
                    crate::plugin_vfs::plugins().mkdir(pid, rel.trim_matches('/'), name, &prefs)
                        .map_err(|e| format!("{name}: {}", describe_err(&e)))?;
                } else {
                    let prof = self.prof(acc)?;
                    folderfox_cloud::mkdir(&prof, rel, name)
                        .map_err(|e| format!("{name}: {}", describe_err(&e)))?;
                }
                self.names_for(to)?.insert(name.to_string(), true);
                self.names.insert((acc.clone(), join_rel(rel, name)), HashMap::new());
                Ok(())
            }
        }
    }

    pub(super) fn plan_local(&mut self, path: &Path, dest: &Place, steps: &mut Vec<PStep>) -> Result<(), String> {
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
        let Some(name) = dest_name(&mut self.notes, &mut self.skipped, &raw, dest) else { return Ok(()) };
        if meta.is_dir() {
            self.local_src_dirs.push(path.to_path_buf());
            steps.push(PStep::Dir { to: dest.clone(), name: name.clone() });
            let sub = dest.child(&name);
            for item in std::fs::read_dir(path).map_err(|e| format!("{}: {e}", path.display()))? {
                let item = item.map_err(|e| e.to_string())?;
                self.plan_local(&item.path(), &sub, steps)?;
            }
        } else {
            steps.push(PStep::File {
                from: PSrc::Local(path.to_path_buf()),
                to: dest.clone(),
                name,
                size: meta.len(),
            });
        }
        Ok(())
    }

    fn plan_plugin(
        &mut self,
        pid: &str,
        acc: &str,
        rel: &str,
        entry: folderfox_plugin::VfsEntry,
        dest: &Place,
        steps: &mut Vec<PStep>,
        depth: usize,
    ) -> Result<(), String> {
        if !self.job.proceed() {
            return Err(tr("отменено").into());
        }
        let rel = rel.trim_matches('/').to_string();
        if entry.is_dir {
            let key = (acc.to_string(), rel.clone());
            if depth >= 64 || !self.visited.insert(key) {
                if self.notes.len() < 50 {
                    self.notes.push(trf("{} (пропущено)", &[&entry.name.escape_debug().to_string()]));
                }
                self.skipped = true;
                return Ok(());
            }
        }
        if !valid_plugin_entry_name(&entry.name) {
            if self.notes.len() < 50 {
                self.notes.push(trf("{} (пропущено)", &[&entry.name.escape_debug().to_string()]));
            }
            self.skipped = true;
            return Ok(());
        }
        let Some(name) = dest_name(&mut self.notes, &mut self.skipped, &entry.name, dest) else { return Ok(()) };
        if entry.is_dir {
            self.plugin_src_dirs.push((pid.to_string(), rel.clone()));
            steps.push(PStep::Dir { to: dest.clone(), name: name.clone() });
            let sub = dest.child(&name);
            let prefs = plugin_prefs();
            let children = crate::plugin_vfs::plugins().list(pid, &rel, &prefs)
                .map_err(|e| format!("{}: {}", entry.name, describe_err(&e)))?;
            for child in children {
                if !valid_plugin_entry_name(&child.name) {
                    if self.notes.len() < 50 {
                        self.notes.push(trf("{} (пропущено)", &[&child.name.escape_debug().to_string()]));
                    }
                    self.skipped = true;
                    continue;
                }
                let child_rel = join_rel(&rel, &child.name);
                self.plan_plugin(pid, acc, &child_rel, child, &sub, steps, depth + 1)?;
            }
        } else {
            steps.push(PStep::File {
                from: PSrc::Plugin { pid: pid.to_string(), acc: acc.to_string(), rel },
                to: dest.clone(),
                name,
                size: entry.size,
            });
        }
        Ok(())
    }

    fn plan_cloud(
        &mut self,
        acc: &str,
        entry: RemoteEntry,
        dest: &Place,
        steps: &mut Vec<PStep>,
        depth: usize,
    ) -> Result<(), String> {
        if !self.job.proceed() {
            return Err(tr("отменено").into());
        }
        if entry.is_dir {
            let key = (acc.to_string(), entry.rel_path.trim_matches('/').to_string());
            if depth >= 64 || !self.visited.insert(key) {
                if self.notes.len() < 50 {
                    self.notes.push(trf("{} (пропущено)", &[&entry.name.escape_debug().to_string()]));
                }
                self.skipped = true;
                return Ok(());
            }
        }
        let Some(name) = dest_name(&mut self.notes, &mut self.skipped, &entry.name, dest) else { return Ok(()) };
        if entry.is_dir {
            self.cloud_src_dirs.push((acc.to_string(), entry.clone()));
            steps.push(PStep::Dir { to: dest.clone(), name: name.clone() });
            let sub = dest.child(&name);
            let prof = self.prof(acc)?;
            let children = folderfox_cloud::list(&prof, &entry.rel_path)
                .map_err(|e| format!("{}: {}", entry.name, describe_err(&e)))?;
            for child in children {
                self.plan_cloud(acc, child, &sub, steps, depth + 1)?;
            }
        } else {
            let size = entry.size;
            steps.push(PStep::File {
                from: PSrc::Cloud { acc: acc.to_string(), entry },
                to: dest.clone(),
                name,
                size,
            });
        }
        Ok(())
    }

    pub(super) fn do_file(&mut self, from: PSrc, to: &Place, name: &str, size: u64) -> Result<(), String> {
        let job = self.job;
        let prefs = plugin_prefs();
        let mut same_plugin_copy = false;
        if let PSrc::Plugin { pid: spid, acc: sacc, rel: srel } = &from
            && let Place::Remote { acc: dacc, rel: drel } = to
            && plugin_vfs_id(dacc) == Some(spid.as_str())
            && sacc == dacc
            && srel.trim_matches('/') == join_rel(drel, name).as_str()
        {
            if self.moving {
                job.done_files.fetch_add(1, Ordering::Relaxed);
                return Ok(());
            }
            same_plugin_copy = true;
        }
        let same = same_plugin_copy || match (&from, to) {
            (PSrc::Cloud { acc, entry }, Place::Remote { acc: dacc, rel }) if acc == dacc => {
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
        if same {
            target = self.free_name(to, name)?;
        } else if let Some(is_folder) = self.dest_kind(to, name)? {
            match job.decide(name) {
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
        let fail = |e: String| format!("{name}: {}", describe_err(&e));
        let local_before = match &from {
            PSrc::Local(p) if self.moving => Some(local_file_stamp(p).map_err(|e| format!("{}: {e}", p.display()))?),
            _ => None,
        };
        let mut published_local: Option<(PathBuf, LocalFileStamp)> = None;
        let bytes: u64;
        let mut verify_expected: Option<u64> = None;
        let mut bytes_already_counted = false;
        match (&from, to) {
            (PSrc::Local(p), Place::Remote { acc, rel }) => {
                let expected = local_file_stamp(p)
                    .map(|s| s.len)
                    .map_err(|e| format!("{}: {e}", p.display()))?;
                if let Some(pid) = plugin_vfs_id(acc) {
                    crate::plugin_vfs::plugins().upload(pid, p, rel.trim_matches('/'), &target, overwrite, &prefs)
                        .map_err(fail)?;
                } else {
                    let prof = self.prof(acc)?;
                    folderfox_cloud::put_to(&prof, p, rel, dest_id(&prof, rel).as_deref(), &target, overwrite, &progress)
                        .map_err(fail)?;
                    bytes_already_counted = true;
                }
                bytes = expected;
                verify_expected = Some(expected);
            }
            (PSrc::Plugin { pid, rel: srel, .. }, Place::Local(dir)) => {
                let dest_path = dir.join(&target);
                if let Some(parent) = dest_path.parent() {
                    std::fs::create_dir_all(parent).map_err(|e| format!("{}: {e}", parent.display()))?;
                }
                let tmp = dest_path.with_file_name(part_name());
                let got = match crate::plugin_vfs::plugins().download(pid, srel, &tmp, &prefs)
                    .and_then(|()| verify_downloaded_regular_file(&tmp, None))
                {
                    Ok(got) => got,
                    Err(e) => {
                        let _ = std::fs::remove_file(&tmp);
                        return Err(fail(e));
                    }
                };
                let size_ok = if self.moving { got == size } else { size_matches(got, size) };
                if !size_ok {
                    let _ = std::fs::remove_file(&tmp);
                    return Err(trf("«{}»: скачано {} байт вместо {}", &[&target, &got, &size]));
                }
                if self.moving
                    && let Err(e) = std::fs::OpenOptions::new().write(true).open(&tmp).and_then(|f| f.sync_all())
                {
                    let _ = std::fs::remove_file(&tmp);
                    return Err(format!("{}: {e}", target));
                }
                let part_stamp = if self.moving {
                    match local_file_stamp(&tmp) {
                        Ok(stamp) => Some(stamp),
                        Err(e) => {
                            let _ = std::fs::remove_file(&tmp);
                            return Err(format!("{}: {e}", target));
                        }
                    }
                } else {
                    None
                };
                let placed = if overwrite {
                    std::fs::rename(&tmp, &dest_path).map_err(|e| e.to_string())
                } else {
                    folderfox_core::fsmove::rename_no_replace(&tmp, &dest_path).map_err(|e| e.to_string())
                };
                if let Err(e) = placed {
                    let _ = std::fs::remove_file(&tmp);
                    return Err(format!("{}: {e}", target));
                }
                if overwrite {
                    crate::history::invalidate_replaced(std::slice::from_ref(&dest_path));
                } else {
                    self.merges.added(job, &dest_path);
                }
                if self.moving {
                    sync_parent_dir(&dest_path).map_err(|e| format!("{}: {e}", target))?;
                    let dest_stamp =
                        local_file_stamp(&dest_path).map_err(|e| format!("{}: {e}", dest_path.display()))?;
                    if !part_stamp.as_ref().is_some_and(|pre| pre.same_published_file(&dest_stamp)) {
                        return Err(tr("файл изменился сразу после сохранения").into());
                    }
                    published_local = Some((dest_path, dest_stamp));
                }
                bytes = got;
            }
            (PSrc::Plugin { pid: spid, rel: srel, .. }, Place::Remote { acc: dacc, rel: drel }) => {
                let tmp = cache_root().join(".tmp").join(part_name());
                if let Some(parent) = tmp.parent() {
                    std::fs::create_dir_all(parent).map_err(|e| format!("{}: {e}", parent.display()))?;
                }
                let got = match crate::plugin_vfs::plugins().download(spid, srel, &tmp, &prefs)
                    .and_then(|()| verify_downloaded_regular_file(&tmp, None))
                {
                    Ok(got) => got,
                    Err(e) => {
                        let _ = std::fs::remove_file(&tmp);
                        return Err(fail(e));
                    }
                };
                let size_ok = if self.moving { got == size } else { size_matches(got, size) };
                if !size_ok {
                    let _ = std::fs::remove_file(&tmp);
                    return Err(trf("«{}»: скачано {} байт вместо {}", &[&target, &got, &size]));
                }
                bytes = got;
                if let Some(dpid) = plugin_vfs_id(dacc) {
                    let up = crate::plugin_vfs::plugins().upload(dpid, &tmp, drel.trim_matches('/'), &target, overwrite, &prefs);
                    let _ = std::fs::remove_file(&tmp);
                    up.map_err(fail)?;
                    // Both plugin legs skip `JobProgress::bytes`: account for download + upload.
                    job.done_bytes.fetch_add(got.saturating_mul(2), Ordering::Relaxed);
                    bytes_already_counted = true;
                } else {
                    // `vfs_download` does not stream progress; `put_to` streams the upload leg.
                    job.done_bytes.fetch_add(got, Ordering::Relaxed);
                    let prof = self.prof(dacc)?;
                    let up = folderfox_cloud::put_to(
                        &prof,
                        &tmp,
                        drel,
                        dest_id(&prof, drel).as_deref(),
                        &target,
                        overwrite,
                        &progress,
                    );
                    let _ = std::fs::remove_file(&tmp);
                    up.map_err(fail)?;
                    bytes_already_counted = true;
                }
                verify_expected = Some(got);
            }
            (PSrc::Cloud { acc: sacc, entry }, Place::Local(dir)) => {
                let prof = self.prof(sacc)?;
                let dest_path = dir.join(&target);
                let (got, stamp) = download_to(&prof, entry, &dest_path, overwrite, self.moving, None, &progress)
                    .map_err(|e| format!("{name}: {}", describe_err(&e)))?;
                if self.moving {
                    if !overwrite {
                        self.merges.added(job, &dest_path);
                    }
                    published_local = Some((dest_path, stamp));
                }
                bytes = got;
                bytes_already_counted = true;
            }
            (PSrc::Cloud { acc: sacc, entry }, Place::Remote { acc: dacc, rel: drel }) => {
                let prof = self.prof(sacc)?;
                let tmp = cache_root().join(".tmp").join(part_name());
                if let Some(parent) = tmp.parent() {
                    std::fs::create_dir_all(parent).map_err(|e| format!("{}: {e}", parent.display()))?;
                }
                if let Some(dpid) = plugin_vfs_id(dacc) {
                    let dl = download_to(&prof, entry, &tmp, true, false, None, &progress);
                    let got = match dl {
                        Ok((got, _)) => got,
                        Err(e) => {
                            let _ = std::fs::remove_file(&tmp);
                            return Err(fail(e));
                        }
                    };
                    let up = crate::plugin_vfs::plugins().upload(dpid, &tmp, drel.trim_matches('/'), &target, overwrite, &prefs);
                    let _ = std::fs::remove_file(&tmp);
                    up.map_err(fail)?;
                    // `download_to` streamed the download leg; account for the plugin upload leg.
                    job.done_bytes.fetch_add(got, Ordering::Relaxed);
                    bytes = got;
                    bytes_already_counted = true;
                    verify_expected = remote_transfer_expected_size(prof.kind, entry.size, got);
                } else {
                    if self.moving
                        && sacc == dacc
                        && !overwrite
                        && folderfox_cloud::can_move_within(prof.kind)
                    {
                        match folderfox_cloud::move_within(&prof, entry, drel, &target) {
                            Ok(()) => {
                                if let Ok(map) = self.names_for(to) {
                                    map.insert(target.clone(), false);
                                }
                                let _ = job.total_bytes.try_update(Ordering::Relaxed, Ordering::Relaxed, |n| {
                                    Some(n.saturating_sub(entry.size))
                                });
                                job.done_bytes.fetch_add(entry.size, Ordering::Relaxed);
                                job.done_files.fetch_add(1, Ordering::Relaxed);
                                return Ok(());
                            }
                            Err(e) if folderfox_cloud::is_unsupported(&e) => {}
                            Err(e) => return Err(fail(e)),
                        }
                    }
                    let dprof = self.prof(dacc)?;
                    let res = download_to(&prof, entry, &tmp, true, false, None, &progress).and_then(|(got, _)| {
                        folderfox_cloud::put_to(
                            &dprof,
                            &tmp,
                            drel,
                            dest_id(&dprof, drel).as_deref(),
                            &target,
                            overwrite,
                            &progress,
                        )?;
                        Ok(got)
                    });
                    let _ = std::fs::remove_file(&tmp);
                    bytes = res.map_err(fail)?;
                    bytes_already_counted = true;
                    verify_expected = remote_transfer_expected_size(prof.kind, entry.size, bytes);
                }
            }
            (PSrc::Local(_), Place::Local(_)) => return Err(tr("для облака это действие недоступно").into()),
        }
        if matches!(to, Place::Remote { .. }) {
            if let Ok(map) = self.names_for(to) {
                map.insert(target.clone(), false);
            }
        }
        if !bytes_already_counted {
            job.done_bytes.fetch_add(bytes, Ordering::Relaxed);
        }
        job.done_files.fetch_add(1, Ordering::Relaxed);
        if self.moving {
            if !job.proceed() {
                return Err(tr("отменено").into());
            }
            // Verify uploaded size on remote destination before deleting the source.
            if let Place::Remote { acc: dacc, rel: drel } = to {
                if let Some(dpid) = plugin_vfs_id(dacc) {
                    let Some(expected) = verify_expected else {
                        return Err(trf("«{}»: размер исходника неизвестен, исходник сохранён", &[&target]));
                    };
                    let list = crate::plugin_vfs::plugins().list(dpid, drel.trim_matches('/'), &prefs)
                        .map_err(|e| format!("{target}: {}", describe_err(&e)))?;
                    let found = list
                        .iter()
                        .find(|e| !e.is_dir && e.name == target)
                        .map(|e| vfs_remote(drel.trim_matches('/'), e));
                    verify_remote_entry_size(found.as_ref(), &target, expected)?;
                } else {
                    let dprof = self.prof(dacc)?;
                    verify_cloud_upload(&dprof, drel, &target, verify_expected)
                        .map_err(|e| format!("{target}: {e}"))?;
                }
            }
            match &from {
                PSrc::Local(p) => {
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
                PSrc::Plugin { pid, rel, .. } => {
                    if let Some((dest_p, expected)) = &published_local
                        && local_file_stamp(dest_p).ok().as_ref() != Some(expected)
                    {
                        return Err(trf("«{}» изменился после сохранения: исходник в облаке сохранён", &[&name]));
                    }
                    crate::plugin_vfs::plugins().delete(pid, rel.trim_matches('/'), &prefs)
                        .map_err(|e| format!("{name}: {}", describe_err(&e)))?;
                }
                PSrc::Cloud { acc, entry } => {
                    if let Some((dest_p, expected)) = &published_local
                        && local_file_stamp(dest_p).ok().as_ref() != Some(expected)
                    {
                        return Err(trf("«{}» изменился после сохранения: исходник в облаке сохранён", &[&name]));
                    }
                    let prof = self.prof(acc)?;
                    folderfox_cloud::delete(&prof, entry).map_err(|e| format!("{name}: {}", describe_err(&e)))?;
                }
            }
        }
        Ok(())
    }

    pub(super) fn try_server_move(&mut self, acc: &str, rel: &str, dacc: &str, drel: &str) -> Result<bool, String> {
        if acc != dacc || plugin_vfs_id(acc).is_some() {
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
            self.job.done_files.fetch_add(1, Ordering::Relaxed);
            return Ok(true);
        }
        let dest = Place::Remote { acc: dacc.to_string(), rel: drel.to_string() };
        if self.dest_kind(&dest, &name)?.is_some() {
            return Ok(false);
        }
        *self.job.current.lock().unwrap_or_else(|e| e.into_inner()) = name.clone();
        match folderfox_cloud::move_within(&prof, &entry, drel, &name) {
            Ok(()) => {}
            Err(e) if folderfox_cloud::is_unsupported(&e) => return Ok(false),
            Err(e) => return Err(format!("{name}: {}", describe_err(&e))),
        }
        self.names_for(&dest)?.insert(name, entry.is_dir);
        self.job.done_files.fetch_add(1, Ordering::Relaxed);
        Ok(true)
    }

    fn prune_sources(&mut self) -> Result<(), String> {
        for dir in self.local_src_dirs.clone().iter().rev() {
            if !self.job.proceed() {
                return Err(tr("отменено").into());
            }
            let _ = std::fs::remove_dir(dir);
        }
        // VFS plugins expose only recursive `vfs_delete`, not an atomic
        // delete-empty-directory RPC; leave source folders intact rather than
        // risking a TOCTOU deletion of concurrently created files.
        let plugin_dirs = std::mem::take(&mut self.plugin_src_dirs);
        if !plugin_dirs.is_empty() && self.notes.len() < 50 {
            self.notes.push(
                tr("Пустые папки в плагине оставлены (нет безопасного удаления только пустой папки)")
                    .into(),
            );
        }
        let cloud_dirs = std::mem::take(&mut self.cloud_src_dirs);
        let mut dav_noted = false;
        for (acc, entry) in cloud_dirs.into_iter().rev() {
            if !self.job.proceed() {
                return Err(tr("отменено").into());
            }
            let prof = self.prof(&acc)?;
            if prof.kind == CloudKind::Immich {
                continue;
            }
            if !folderfox_cloud::can_prune_empty_dir(prof.kind) {
                if !dav_noted {
                    dav_noted = true;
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

fn transfer_with_plugin_vfs(job: &Job, sources: &[PathBuf], dest: &Path) -> Result<(), String> {
    let mut tf = PluginTf::new(job);
    let to = Place::of(dest);
    let mut steps: Vec<PStep> = Vec::new();
    let mut moved = 0u64;
    let mut rest: Vec<&PathBuf> = Vec::new();
    for s in sources {
        if !job.proceed() {
            return Err(tr("отменено").into());
        }
        if tf.moving
            && let (Place::Remote { acc, rel }, Place::Remote { acc: dacc, rel: drel }) = (Place::of(s), &to)
            && tf.try_server_move(&acc, &rel, dacc, drel)?
        {
            moved += 1;
            continue;
        }
        rest.push(s);
    }
    for s in rest {
        if !job.proceed() {
            return Err(tr("отменено").into());
        }
        match Place::of(s) {
            Place::Local(path) => tf.plan_local(&path, &to, &mut steps)?,
            Place::Remote { acc, rel } => {
                if let Some(pid) = plugin_vfs_id(&acc) {
                    let prefs = plugin_prefs();
                    let rel = crate::plugin_vfs::normalize_remote_path(&rel, false)
                        .map_err(|e| describe_err(&e))?;
                    let (dir, name) = folderfox_cloud::split_rel(&rel);
                    if name.is_empty() {
                        return Err(tr("Это папка").into());
                    }
                    let list = crate::plugin_vfs::plugins().list(pid, dir, &prefs).map_err(|e| describe_err(&e))?;
                    let entry = list
                        .into_iter()
                        .find(|e| e.name == name)
                        .ok_or_else(|| trf("Не найдено: {}", &[&name]))?;
                    let entry_rel = join_rel(dir, &entry.name);
                    tf.plan_plugin(pid, &acc, &entry_rel, entry, &to, &mut steps, 0)?;
                } else {
                    let prof = tf.prof(&acc)?;
                    let entry = resolve_entry(&prof, &rel).map_err(|e| describe_err(&e))?;
                    tf.plan_cloud(&acc, entry, &to, &mut steps, 0)?;
                }
            }
        }
    }
    let (mut bytes, mut files) = (0u64, 0u64);
    for step in &steps {
        if let PStep::File { from, to, size, .. } = step {
            let remote_src = matches!(from, PSrc::Plugin { .. } | PSrc::Cloud { .. });
            let remote_dst = matches!(to, Place::Remote { .. });
            let hops = if remote_src && remote_dst { 2 } else { 1 };
            bytes = bytes.saturating_add(size.saturating_mul(hops));
            files += 1;
        }
    }
    add_transfer_totals(job, bytes, files + moved);
    for step in steps {
        if !job.proceed() {
            return Err(tr("отменено").into());
        }
        match step {
            PStep::Dir { to, name } => tf.ensure_dir(&to, &name)?,
            PStep::File { from, to, name, size } => tf.do_file(from, &to, &name, size)?,
        }
    }
    if tf.moving && !tf.skipped {
        tf.prune_sources()?;
    }
    if tf.notes.is_empty() {
        Ok(())
    } else {
        let shown: Vec<&str> = tf.notes.iter().take(5).map(String::as_str).collect();
        let more = tf.notes.len().saturating_sub(5);
        let tail = if more > 0 { format!(" (+{more})") } else { String::new() };
        Err(trf("Готово, но: {}{}", &[&shown.join("; "), &tail]))
    }
}

/// Copies or moves between local folders and clouds as the job's work.
pub fn run_transfer(job: &Job, sources: &[PathBuf], dest: &Path) -> Result<(), String> {
    let plugin_involved = parse(dest).is_some_and(|(a, _)| plugin_vfs_for(&a).is_some())
        || sources
            .iter()
            .any(|s| parse(s).is_some_and(|(a, _)| plugin_vfs_for(&a).is_some()));
    let result = if plugin_involved {
        transfer_with_plugin_vfs(job, sources, dest)
    } else {
        transfer(job, sources, dest)
    };
    let mut touched = Vec::new();
    for p in sources.iter().map(|p| p.as_path()).chain(std::iter::once(dest)) {
        if let Some((acc, _)) = parse(p) {
            let id = canonical(&acc);
            if !touched.contains(&id) {
                touched.push(id);
            }
        }
    }
    mark_dirty_accounts(&touched);
    result
}

pub(super) fn transfer(job: &Job, sources: &[PathBuf], dest: &Path) -> Result<(), String> {
    let mut ctx = Ctx::new(job);
    let to = Place::of(dest);
    // Plan: every folder to make and file to move, with the total size.
    let mut steps = Vec::new();
    // Inside one account a move is done by the server (rename), not by
    // downloading and uploading; what it cannot do goes the slow way below.
    let mut moved = 0u64;
    let mut rest: Vec<&PathBuf> = Vec::new();
    for s in sources {
        if !job.proceed() {
            return Err(tr("отменено").into());
        }
        if ctx.moving
            && let (Place::Remote { acc, rel }, Place::Remote { acc: dacc, rel: drel }) = (Place::of(s), &to)
            && ctx.try_server_move(&acc, &rel, dacc, drel)?
        {
            moved += 1;
            continue;
        }
        rest.push(s);
    }
    for s in rest {
        if !job.proceed() {
            return Err(tr("отменено").into());
        }
        match Place::of(s) {
            Place::Local(path) => {
                ctx.plan_local(&path, &to, &mut steps)?;
            }
            Place::Remote { acc, rel } => {
                let prof = ctx.prof(&acc)?;
                let entry = resolve_entry(&prof, &rel).map_err(|e| describe_err(&e))?;
                ctx.plan_remote(&acc, entry, &to, &mut steps, 0)?;
            }
        }
    }
    let (mut bytes, mut files) = (0u64, 0u64);
    for step in &steps {
        if let Step::File { from, to, size, .. } = step {
            let hops = if matches!((from, to), (Src::Remote { .. }, Place::Remote { .. })) { 2 } else { 1 };
            bytes = bytes.saturating_add(size.saturating_mul(hops));
            files += 1;
        }
    }
    add_transfer_totals(job, bytes, files + moved);

    for step in &steps {
        if !job.proceed() {
            return Err(tr("отменено").into());
        }
        match step {
            Step::Dir { to, name } => ctx.ensure_dir(to, name)?,
            Step::File { from, to, name, .. } => ctx.do_file(from, to, name)?,
        }
    }
    // A move also removes ONLY the planned source folders that are now empty,
    // deepest-first, without re-walking (so newly added subdirs are untouched)
    // and never calling recursive DELETE on cloud backends.
    if ctx.moving && !ctx.skipped {
        for dir in ctx.planned_local_dirs.iter().rev() {
            if !job.proceed() {
                return Err(tr("отменено").into());
            }
            let _ = std::fs::remove_dir(dir);
        }
        ctx.prune_remote_planned()?;
    }
    if ctx.notes.is_empty() {
        Ok(())
    } else {
        let shown: Vec<&str> = ctx.notes.iter().take(5).map(String::as_str).collect();
        let more = ctx.notes.len().saturating_sub(5);
        let tail = if more > 0 { format!(" (+{more})") } else { String::new() };
        Err(trf("Готово, но: {}{}", &[&shown.join("; "), &tail]))
    }
}
