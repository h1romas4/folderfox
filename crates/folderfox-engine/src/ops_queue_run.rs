//! The planned copy and move job and the record of what it did.

use super::*;

impl Job {
    fn skip(&self, what: PathBuf) {
        self.record_skipped(crate::fs::display_name(&what));
        self.skipped.lock().unwrap_or_else(|e| e.into_inner()).push(what);
    }
}

/// Neither file, folder nor link: opening a pipe would wait forever.
fn is_special(kind: std::fs::FileType) -> bool {
    !kind.is_file() && !kind.is_dir() && !kind.is_symlink()
}

/// What a job has finished so far, for undo when it stops halfway or finishes:
/// single source of truth for moves, copies, created dirs and replacements,
/// indexed by destination path for O(1) revocation on intra-job replacement.
#[derive(Default, Debug)]
pub(in crate::ops) struct Done {
    moves: Vec<Option<(PathBuf, PathBuf)>>,
    move_by_dst: HashMap<String, usize>,
    pub(super) copied_files: Vec<Option<crate::history::CopiedFile>>,
    copy_by_dst: HashMap<String, usize>,
    pub(in crate::ops) copied_dirs: Vec<PathBuf>,
    moved_dirs: Vec<PathBuf>,
    /// First concrete destination path created or overwritten by this job;
    /// preserved across undo extraction (which drains `moves`/`copied_files`).
    first_output: Option<PathBuf>,
    /// First directory destination ensured/created by this job; preserved
    /// across undo extraction (which drains `copied_dirs`/`moved_dirs`) so
    /// copying or moving an empty directory still records its exact path.
    first_created_dir: Option<PathBuf>,
    replacements: usize,
    replaced_parents: std::collections::HashSet<PathBuf>,
    pub(super) replaced_targets: Vec<PathBuf>,
}

fn with_replacements(entry: Option<crate::history::UndoEntry>, replacements: usize) -> Option<crate::history::UndoEntry> {
    if replacements == 0 {
        return entry;
    }
    Some(crate::history::UndoEntry::Partial { reversible: entry.map(Box::new), replacements })
}

impl Done {
    fn note_output(&mut self, path: &Path) {
        if self.first_output.is_none() {
            self.first_output = Some(path.to_path_buf());
        }
    }

    fn record_move(&mut self, from: PathBuf, to: PathBuf) {
        self.note_output(&to);
        let key = crate::util::path_key(&to);
        let idx = self.moves.len();
        self.moves.push(Some((from, to)));
        self.move_by_dst.insert(key, idx);
    }

    fn record_copy(&mut self, cf: crate::history::CopiedFile) {
        self.note_output(&cf.path);
        let key = crate::util::path_key(&cf.path);
        let idx = self.copied_files.len();
        self.copied_files.push(Some(cf));
        self.copy_by_dst.insert(key, idx);
    }

    fn mark_parent_replaced(&mut self, from: &Path) {
        for parent in from.ancestors().skip(1) {
            if !self.replaced_parents.insert(parent.to_owned()) {
                break;
            }
        }
    }

    /// Notes that `to` was overwritten by `from` and revokes any earlier undo
    /// ownership of `to` within this same job so Undo never moves the new
    /// contents back to an earlier item's source.
    fn replaced(&mut self, from: &Path, to: &Path) {
        self.note_output(to);
        self.replacements += 1;
        self.replaced_targets.push(to.to_owned());
        self.mark_parent_replaced(from);
        let key = crate::util::path_key(to);
        if let Some(idx) = self.move_by_dst.remove(&key)
            && let Some((prev_from, _)) = self.moves[idx].take()
        {
            self.mark_parent_replaced(&prev_from);
        }
        if let Some(idx) = self.copy_by_dst.remove(&key) {
            self.copied_files[idx].take();
        }
    }

    pub(super) fn live_moves(&self) -> impl Iterator<Item = &(PathBuf, PathBuf)> {
        self.moves.iter().flatten()
    }

    pub(super) fn first_result(&self) -> Option<PathBuf> {
        self.first_output
            .clone()
            .or_else(|| self.moves.iter().flatten().map(|(_, to)| to.clone()).next())
            .or_else(|| self.copied_files.iter().flatten().map(|cf| cf.path.clone()).next())
            .or_else(|| self.replaced_targets.first().cloned())
            .or_else(|| self.first_created_dir.clone())
            .or_else(|| self.copied_dirs.first().cloned())
            .or_else(|| self.moved_dirs.first().cloned())
    }

    pub(in crate::ops) fn entries(self) -> Vec<crate::history::UndoEntry> {
        let mut out = Vec::new();
        let copied_files: Vec<_> = self.copied_files.into_iter().flatten().collect();
        let moves: Vec<_> = self.moves.into_iter().flatten().collect();
        if !copied_files.is_empty() || !self.copied_dirs.is_empty() {
            out.push(crate::history::UndoEntry::CopyManifest {
                files: copied_files,
                dirs: self.copied_dirs,
            });
        }
        // Last on the stack: undone first.
        if !self.moved_dirs.is_empty() {
            out.push(crate::history::UndoEntry::MoveMerge {
                moves,
                created_dirs: self.moved_dirs,
                pruned_dirs: Vec::new(),
            });
        } else if !moves.is_empty() {
            out.push(crate::history::UndoEntry::Move(moves));
        }
        if self.replacements > 0 {
            let last = out.pop();
            out.extend(with_replacements(last, self.replacements));
        }
        out
    }
}

pub(super) fn is_link_or_reparse(meta: &std::fs::Metadata) -> bool {
    if meta.file_type().is_symlink() {
        return true;
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt as _;
        const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x0400;
        if meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
            return true;
        }
    }
    false
}

/// Runs the job; returns what undo should reverse.
#[cfg(test)]
pub(in crate::ops) fn run_job_undo(job: &Job, sources: &[PathBuf], dest: &Path) -> Result<Option<crate::history::UndoEntry>, String> {
    run_job_undo_into(job, sources, dest, &mut Done::default())
}

/// [`run_job_undo`], noting in `done` what is finished as it goes.
pub(in crate::ops) fn run_job_undo_into(
    job: &Job,
    sources: &[PathBuf],
    dest: &Path,
    done: &mut Done,
) -> Result<Option<crate::history::UndoEntry>, String> {
    let entry = run_planned_job(job, sources, dest, done)?;
    Ok(with_replacements(entry, done.replacements))
}

pub(super) fn run_planned_job(
    job: &Job,
    sources: &[PathBuf],
    dest: &Path,
    done: &mut Done,
) -> Result<Option<crate::history::UndoEntry>, String> {
    std::fs::create_dir_all(dest).map_err(|e| format!("{}: {e}", dest.display()))?;
    // Plan: every file with its target, and the folders to create.
    let mut files: Vec<(PathBuf, PathBuf, u64)> = Vec::new();
    let mut dirs: Vec<PathBuf> = Vec::new();
    let mut links: Vec<(PathBuf, PathBuf)> = Vec::new();
    // Top-level folders: (source, target, target existed before the job).
    let mut root_dirs: Vec<(PathBuf, PathBuf, bool)> = Vec::new();
    // Exact source directories that entered the plan (so skipped dirs and
    // newly created external empty dirs are never pruned on Move cleanup).
    let mut src_dirs_to_prune: Vec<PathBuf> = Vec::new();
    // Detect multiple sources targeting the same destination root before the
    // first rename: colliding roots must go item-by-item so Undo never moves
    // files from source B back into source A.
    let mut target_counts: HashMap<String, usize> = HashMap::with_capacity(sources.len());
    for src in sources {
        if let Some(name) = src.file_name() {
            let key = crate::util::path_key(&dest.join(name));
            *target_counts.entry(key).or_insert(0) += 1;
        }
    }

    for src in sources {
        if !job.proceed() {
            return Err(tr("отменено").into());
        }
        let name = src.file_name().ok_or(tr("плохое имя"))?;
        let mut target = dest.join(name);
        let colliding = target_counts.get(&crate::util::path_key(&target)).copied().unwrap_or(0) > 1;
        if job.op == FileOp::Move && same_path(src, &target) {
            continue;
        }
        if job.op == FileOp::Move
            && !colliding
            && std::fs::symlink_metadata(&target).is_err()
            && folderfox_core::fsmove::rename_no_replace(src, &target).is_ok()
        {
            // Same volume: a rename is the whole move.
            done.record_move(src.clone(), target);
            continue;
        }
        // Another file system: the system `cp -a` keeps owners, xattrs and
        // ACLs; the source goes only once the copy is whole.
        if job.op == FileOp::Move && !colliding {
            match super::mv::move_item(job, src, &target)? {
                super::mv::Moved::NotDone => {}
                super::mv::Moved::Moved => {
                    done.record_move(src.clone(), target);
                    continue;
                }
                // The whole copy is there, some of the source stayed: undo
                // brings back only what really moved (never a Copy entry:
                // the copy may hold the only version of what moved).
                super::mv::Moved::Partial { moved, why } => {
                    let at = |root: &Path, rel: &Path| if rel.as_os_str().is_empty() { root.to_path_buf() } else { root.join(rel) };
                    for rel in &moved {
                        done.record_move(at(src, rel), at(&target, rel));
                    }
                    return Err(why);
                }
            }
        }
        let meta = std::fs::symlink_metadata(src).map_err(|e| format!("{}: {e}", src.display()))?;
        if meta.file_type().is_symlink() {
            if same_path(src, &target) {
                if job.op == FileOp::Move {
                    continue;
                }
                target = imp::unique_name(&target);
            }
            links.push((src.clone(), target));
        } else if meta.is_dir() {
            let mut root_colliding = colliding;
            if same_path(src, &target) {
                // Copying a folder into its own parent makes "foo (копия)/" instead of writing inside `foo/`.
                target = imp::unique_name(&target);
                let cnt = target_counts.entry(crate::util::path_key(&target)).or_insert(0);
                *cnt += 1;
                if *cnt > 1 {
                    root_colliding = true;
                }
            } else if std::fs::symlink_metadata(&target).is_ok_and(|m| !m.is_dir()) {
                match job.decide_between(src, &target) {
                    Conflict::Skip => {
                        job.record_skipped(crate::fs::display_name(src));
                        continue;
                    }
                    Conflict::Rename => {
                        target = imp::unique_name(&target);
                        let cnt = target_counts.entry(crate::util::path_key(&target)).or_insert(0);
                        *cnt += 1;
                        if *cnt > 1 {
                            root_colliding = true;
                        }
                    }
                    Conflict::Replace => return Err(format!("{}: существует файл с таким именем", target.display())),
                }
            }
            if !root_colliding {
                root_dirs.push((src.clone(), target.clone(), std::fs::symlink_metadata(&target).is_ok()));
            }
            let mut stack = vec![(src.clone(), target)];
            *job.current.lock().unwrap_or_else(|e| e.into_inner()) = tr("подсчёт…").to_string();
            while let Some((from, to)) = stack.pop() {
                // A big tree takes long to list: pause and cancel work here too.
                if !job.proceed() {
                    return Err(tr("отменено").into());
                }
                dirs.push(to.clone());
                src_dirs_to_prune.push(from.clone());
                for (n, item) in std::fs::read_dir(&from).map_err(|e| format!("{}: {e}", from.display()))?.enumerate() {
                    // One folder of a million files: checked inside it too.
                    if n % 1024 == 1023 && !job.proceed() {
                        return Err(tr("отменено").into());
                    }
                    let item = item.map_err(|e| e.to_string())?;
                    let ft = item.file_type().map_err(|e| e.to_string())?;
                    let (f, t) = (item.path(), to.join(item.file_name()));
                    // Links and junctions are not followed (a move would
                    // otherwise empty their targets).
                    if ft.is_symlink() {
                        links.push((f, t));
                    } else if ft.is_dir() {
                        stack.push((f, t));
                    } else if is_special(ft) {
                        job.skip(f);
                    } else {
                        let m = item.metadata().map_err(|e| e.to_string())?;
                        files.push((f, t, m.len()));
                    }
                }
            }
        } else if is_special(meta.file_type()) {
            job.skip(src.clone());
        } else {
            files.push((src.clone(), target, meta.len()));
        }
    }
    // Plus what `mv` already moved whole.
    let (moved_files, moved_bytes) = (job.done_files.load(Ordering::Relaxed), job.done_bytes.load(Ordering::Relaxed));
    job.total_files.store(files.len() as u64 + moved_files, Ordering::Relaxed);
    job.total_bytes.store(files.iter().map(|f| f.2).sum::<u64>() + moved_bytes, Ordering::Relaxed);

    for d in &dirs {
        if !job.proceed() {
            return Err(tr("отменено").into());
        }
        let target_vec = if job.op == FileOp::Copy { &mut done.copied_dirs } else { &mut done.moved_dirs };
        let before = target_vec.len();
        ensure_dir_no_symlink(dest, d, target_vec).map_err(|e| format!("{}: {e}", d.display()))?;
        let created = target_vec.get(before).cloned();
        if done.first_created_dir.is_none() {
            done.first_created_dir = created.or_else(|| Some(d.clone()));
        }
    }
    #[allow(unused_mut)]
    for (from, mut to) in links {
        #[cfg(unix)]
        {
            // Read the link target BEFORE mutating anything at the destination.
            let target = std::fs::read_link(&from).map_err(|e| format!("{}: {e}", from.display()))?;
            let src_stamp = std::fs::symlink_metadata(&from).ok().map(|m| FileStamp::of(&m));
            let mut replace_expected: Option<FileStamp> = None;
            let mut skipped_link = false;
            for attempt in 0..8 {
                if same_path(&from, &to) {
                    if job.op == FileOp::Move {
                        skipped_link = true;
                        break;
                    }
                    to = imp::unique_name(&to);
                    replace_expected = None;
                } else if replace_expected.is_none()
                    && let Ok(tm) = std::fs::symlink_metadata(&to)
                {
                    match job.decide_between(&from, &to) {
                        Conflict::Skip => {
                            job.record_skipped(crate::fs::display_name(&from));
                            skipped_link = true;
                            break;
                        }
                        Conflict::Rename => {
                            to = imp::unique_name(&to);
                            replace_expected = None;
                        }
                        Conflict::Replace => {
                            if tm.is_dir() {
                                return Err(format!("{}: существует папка с таким именем", to.display()));
                            }
                            replace_expected = Some(FileStamp::of(&tm));
                        }
                    }
                }
                let replaced = replace_expected.is_some();
                let seq = PART_SEQ.fetch_add(1, Ordering::Relaxed);
                let part_link = to.with_file_name(format!(".folderfox-{}-{seq}.lnk", std::process::id()));
                std::os::unix::fs::symlink(&target, &part_link)
                    .map_err(|e| format!("{}: {e}", to.display()))?;
                let pub_res = if let Some(expected) = &replace_expected {
                    match std::fs::symlink_metadata(&to) {
                        Ok(now) if FileStamp::of(&now) == *expected => std::fs::rename(&part_link, &to),
                        Ok(_) => Err(std::io::Error::from(std::io::ErrorKind::AlreadyExists)),
                        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                            folderfox_core::fsmove::rename_no_replace(&part_link, &to)
                        }
                        Err(e) => Err(e),
                    }
                } else {
                    folderfox_core::fsmove::rename_no_replace(&part_link, &to)
                };
                match pub_res {
                    Ok(()) => {
                        if replaced {
                            done.replaced(&from, &to);
                        }
                        if job.op == FileOp::Move {
                            let unchanged = src_stamp.as_ref().is_some_and(|s| {
                                std::fs::symlink_metadata(&from).ok().map(|m| FileStamp::of(&m)) == Some(s.clone())
                            });
                            let copy_ok = std::fs::read_link(&to).ok().as_deref() == Some(target.as_path());
                            if !unchanged || !copy_ok || !job.proceed() {
                                if !replaced {
                                    done.record_copy(crate::history::CopiedFile::from_link(to, target));
                                }
                                return Err(crate::i18n::trf(
                                    "«{}» изменился во время переноса: исходник сохранён",
                                    &[&crate::fs::display_name(&from)],
                                ));
                            }
                            if let Err(e) = std::fs::remove_file(&from) {
                                if !replaced {
                                    done.record_copy(crate::history::CopiedFile::from_link(to, target));
                                }
                                return Err(format!("{}: {e}", from.display()));
                            }
                        }
                        if !replaced {
                            if job.op == FileOp::Move {
                                done.record_move(from.clone(), to.clone());
                            } else {
                                done.record_copy(crate::history::CopiedFile::from_link(to, target));
                            }
                        }
                        break;
                    }
                    Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists && attempt < 7 => {
                        let _ = std::fs::remove_file(&part_link);
                        replace_expected = None;
                        continue;
                    }
                    Err(e) => {
                        let _ = std::fs::remove_file(&part_link);
                        return Err(format!("{}: {e}", to.display()));
                    }
                }
            }
            if skipped_link {
                continue;
            }
        }
        // Making a link needs special rights on Windows.
        #[cfg(not(unix))]
        {
            let _ = &to;
            job.skip(from);
        }
    }
    // Copies of small new files can run on a few workers at once. Move stays
    // sequential (source unlink + recovery) and any conflicting/duplicate/self
    // target stays on the sequential path so decisions never race.
    let mut fast_lane: Vec<(PathBuf, PathBuf, u64)> = Vec::new();
    let mut copy_workers = 0usize;
    if job.op == FileOp::Copy {
        #[cfg(test)]
        let force_parallel = TEST_FORCE_PARALLEL_JOB_ID.load(Ordering::Relaxed) == job.id;
        #[cfg(not(test))]
        let force_parallel = false;
        let candidate_workers = if force_parallel {
            std::thread::available_parallelism().map_or(2, |n| n.get().clamp(2, 4))
        } else {
            parallel_copy_workers(&files)
        };
        if candidate_workers > 1 {
            let mut target_counts: std::collections::HashMap<String, usize> =
                std::collections::HashMap::with_capacity(files.len());
            for (_, to, _) in &files {
                *target_counts.entry(crate::util::path_key(to)).or_insert(0) += 1;
            }
            let mut marks: Vec<bool> = Vec::with_capacity(files.len());
            let mut fast_count = 0usize;
            for (from, to, size) in &files {
                if !job.proceed() {
                    return Err(tr("отменено").into());
                }
                let unique_target = target_counts.get(&crate::util::path_key(to)).copied().unwrap_or(0) == 1;
                let fast = *size <= PARALLEL_COPY_MAX_SIZE
                    && !same_path(from, to)
                    && unique_target
                    && matches!(std::fs::symlink_metadata(to), Err(e) if e.kind() == std::io::ErrorKind::NotFound);
                marks.push(fast);
                if fast {
                    fast_count += 1;
                }
            }
            if fast_count >= PARALLEL_COPY_MIN_FILES {
                copy_workers = candidate_workers;
            }
            let mut seq_lane = Vec::new();
            for ((from, to, size), fast) in files.into_iter().zip(marks) {
                if fast && copy_workers > 0 {
                    fast_lane.push((from, to, size));
                } else {
                    seq_lane.push((from, to, size));
                }
            }
            files = seq_lane;
        }
    }
    let mut retry_seq: Vec<(PathBuf, PathBuf, u64)> = Vec::new();
    if copy_workers > 0 && !fast_lane.is_empty() {
        let next_idx = AtomicUsize::new(0);
        let abort = AtomicBool::new(false);
        let completed: Mutex<Vec<crate::history::CopiedFile>> = Mutex::new(Vec::new());
        let retry: Mutex<Vec<(PathBuf, PathBuf, u64)>> = Mutex::new(Vec::new());
        let first_err: Mutex<Option<String>> = Mutex::new(None);
        let thread_count = copy_workers.min(fast_lane.len());
        std::thread::scope(|scope| {
            for _ in 0..thread_count {
                let _ = scope.spawn(|| {
                    let mut buf = vec![0u8; 256 * 1024];
                    loop {
                        if abort.load(Ordering::Relaxed) {
                            break;
                        }
                        let idx = next_idx.fetch_add(1, Ordering::Relaxed);
                        if idx >= fast_lane.len() {
                            break;
                        }
                        let (from, to, size) = &fast_lane[idx];
                        if !job.proceed() {
                            abort.store(true, Ordering::Relaxed);
                            break;
                        }
                        *job.current.lock().unwrap_or_else(|e| e.into_inner()) = crate::fs::display_name(from);
                        match copy_file_checked(job, from, to, &mut buf, None) {
                            Ok(receipt) => {
                                // Snapshot the published file immediately while it is still
                                // freshly copied, so a later edit during the rest of the batch
                                // (or while paused) is detected by Undo and never trashed.
                                let copied = receipt.undo_entry(to.clone());
                                job.done_files.fetch_add(1, Ordering::Relaxed);
                                completed
                                    .lock()
                                    .unwrap_or_else(|e| e.into_inner())
                                    .extend(copied);
                                #[cfg(test)]
                                maybe_test_after_copy(job, to);
                                #[cfg(test)]
                                maybe_test_cancel_after_copy(job);
                            }
                            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
                                retry
                                    .lock()
                                    .unwrap_or_else(|e| e.into_inner())
                                    .push((from.clone(), to.clone(), *size));
                            }
                            Err(e) => {
                                let mut slot = first_err.lock().unwrap_or_else(|e| e.into_inner());
                                if slot.is_none() {
                                    *slot = Some(e.to_string());
                                }
                                abort.store(true, Ordering::Relaxed);
                                break;
                            }
                        }
                    }
                });
            }
        });
        // Every file that landed on disk is recorded for Undo, even when a
        // sibling failed or the cancel arrived mid-batch.
        let completed = completed.into_inner().unwrap_or_else(|e| e.into_inner());
        for copied in completed {
            done.record_copy(copied);
        }
        retry_seq = retry.into_inner().unwrap_or_else(|e| e.into_inner());
        if job.cancel.load(Ordering::Relaxed) {
            return Err(tr("отменено").into());
        }
        if let Some(err) = first_err.into_inner().unwrap_or_else(|e| e.into_inner()) {
            return Err(err);
        }
    }
    if !retry_seq.is_empty() {
        files.extend(retry_seq);
    }
    let mut buf = vec![0u8; 1 << 20];
    for (from, mut to, size) in files {
        if !job.proceed() {
            return Err(tr("отменено").into());
        }
        *job.current.lock().unwrap_or_else(|e| e.into_inner()) = crate::fs::display_name(&from);
        let mut replace_expected: Option<FileStamp> = None;
        let mut skipped_file = false;
        let mut copied: Option<(bool, CopyReceipt)> = None;
        for attempt in 0..8 {
            if same_path(&from, &to) {
                if job.op == FileOp::Move {
                    // Already there.
                    job.done_files.fetch_add(1, Ordering::Relaxed);
                    skipped_file = true;
                    break;
                }
                // A copy onto itself makes "name (копия)".
                to = imp::unique_name(&to);
                replace_expected = None;
            } else if replace_expected.is_none()
                && let Ok(tm) = std::fs::symlink_metadata(&to)
            {
                match job.decide_between(&from, &to) {
                    Conflict::Skip => {
                        job.record_skipped(crate::fs::display_name(&from));
                        job.done_files.fetch_add(1, Ordering::Relaxed);
                        // Not to be written: the bar measures what is.
                        let _ = job.total_bytes.try_update(Ordering::Relaxed, Ordering::Relaxed, |t| Some(t.saturating_sub(size)));
                        skipped_file = true;
                        break;
                    }
                    Conflict::Rename => {
                        to = imp::unique_name(&to);
                        replace_expected = None;
                    }
                    Conflict::Replace => {
                        if tm.is_dir() {
                            return Err(trf(
                                "«{}» — это папка: заменить её файлом нельзя",
                                &[&crate::fs::display_name(&to)],
                            ));
                        }
                        replace_expected = Some(FileStamp::of(&tm));
                    }
                }
            }
            let replaced = replace_expected.is_some();
            // The error names the side and the step itself.
            match copy_file_checked(job, &from, &to, &mut buf, replace_expected.as_ref()) {
                Ok(receipt) => {
                    copied = Some((replaced, receipt));
                    break;
                }
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists && attempt < 7 => {
                    // Target appeared or changed while `.part` was written: re-resolve conflict.
                    replace_expected = None;
                    continue;
                }
                Err(e) => return Err(e.to_string()),
            }
        }
        if skipped_file {
            continue;
        }
        let Some((replaced, receipt)) = copied else {
            return Err(format!("{}: файл постоянно меняется", to.display()));
        };
        if replaced {
            done.replaced(&from, &to);
        }
        if job.op == FileOp::Move {
            // Prove BOTH source and published copy still match the exact identity
            // and contents copied before unlinking the original.
            let both_ok = source_and_copy_still_match(job, &from, &to, &receipt, &mut buf);
            if !both_ok {
                if !replaced
                    && let Some(c) = receipt.undo_entry(to)
                {
                    done.record_copy(c);
                }
                if job.cancel.load(Ordering::Relaxed) {
                    return Err(tr("отменено").into());
                }
                return Err(crate::i18n::trf(
                    "«{}» изменился во время переноса: исходник сохранён",
                    &[&crate::fs::display_name(&from)],
                ));
            }
            if let Err(e) = std::fs::remove_file(&from) {
                #[cfg(windows)]
                let removed = if let Ok(m) = std::fs::symlink_metadata(&from) {
                    let mut perms = m.permissions();
                    if perms.readonly() {
                        #[allow(clippy::permissions_set_readonly_false)]
                        perms.set_readonly(false);
                        let _ = std::fs::set_permissions(&from, perms);
                        if std::fs::remove_file(&from).is_ok() {
                            true
                        } else {
                            relock_if_same(&from, &m);
                            false
                        }
                    } else {
                        false
                    }
                } else {
                    false
                };
                #[cfg(not(windows))]
                let removed = false;
                if !removed {
                    if !replaced
                        && let Some(c) = receipt.undo_entry(to)
                    {
                        done.record_copy(c);
                    }
                    return Err(format!("{}: {e}", from.display()));
                }
            }
        }
        if !replaced {
            if job.op == FileOp::Move {
                done.record_move(from.clone(), to.clone());
            } else if let Some(c) = receipt.undo_entry(to.clone()) {
                done.record_copy(c);
            }
        }
        job.done_files.fetch_add(1, Ordering::Relaxed);
    }
    // Cancelled at the last question: the skip it answered is no success.
    if job.cancel.load(Ordering::Relaxed) {
        return Err(tr("отменено").into());
    }
    // A move removes only the exact source directories that entered the move plan
    // (deepest first), never touching skipped folders or newly created external dirs.
    if job.op == FileOp::Move {
        // Only recreate parents needed by reversible items. A move in another
        // root must not resurrect a folder emptied solely by replacements.
        let mut replacement_only = done.replaced_parents.clone();
        if !replacement_only.is_empty() {
            for (from, _) in done.live_moves() {
                for parent in from.ancestors().skip(1) {
                    replacement_only.remove(parent);
                }
            }
        }
        let mut pruned_src_dirs = Vec::new();
        for dir in src_dirs_to_prune.into_iter().rev() {
            if std::fs::remove_dir(&dir).is_ok() && !replacement_only.contains(&dir) {
                pruned_src_dirs.push(dir);
            }
        }
        pruned_src_dirs.reverse();
        let pruned_set: std::collections::HashSet<String> =
            pruned_src_dirs.iter().map(|p| crate::util::path_key(p)).collect();
        // Collapse a whole folder into one Move entry only when it was newly created,
        // non-colliding, and actually pruned by this job; every other moved item is
        // taken from the authoritative `done` log in O(N * depth).
        let mut collapsed_dsts: std::collections::HashSet<String> = std::collections::HashSet::new();
        let mut collapsed_srcs: std::collections::HashSet<String> = std::collections::HashSet::new();
        let mut undo_moves: Vec<(PathBuf, PathBuf)> = Vec::new();
        for (src, target, existed) in &root_dirs {
            let sk = crate::util::path_key(src);
            if !existed
                && !done.replaced_parents.contains(src)
                && pruned_set.contains(&sk)
                && std::fs::symlink_metadata(src).is_err()
            {
                undo_moves.push((src.clone(), target.clone()));
                collapsed_srcs.insert(sk);
                collapsed_dsts.insert(crate::util::path_key(target));
            }
        }
        let under_any = |p: &Path, set: &std::collections::HashSet<String>| {
            !set.is_empty() && p.ancestors().any(|a| set.contains(&crate::util::path_key(a)))
        };
        for (from, to) in done.moves.iter_mut().filter_map(Option::take) {
            if under_any(&to, &collapsed_dsts) {
                continue;
            }
            undo_moves.push((from, to));
        }
        let extra_created: Vec<PathBuf> = std::mem::take(&mut done.moved_dirs)
            .into_iter()
            .filter(|d| !under_any(d, &collapsed_dsts))
            .collect();
        let extra_pruned: Vec<PathBuf> = pruned_src_dirs
            .into_iter()
            .filter(|d| !under_any(d, &collapsed_srcs))
            .collect();
        if !extra_created.is_empty() || !extra_pruned.is_empty() {
            Ok(Some(crate::history::UndoEntry::MoveMerge {
                moves: undo_moves,
                created_dirs: extra_created,
                pruned_dirs: extra_pruned,
            }))
        } else {
            Ok((!undo_moves.is_empty()).then_some(crate::history::UndoEntry::Move(undo_moves)))
        }
    } else {
        let copied_files: Vec<_> = done.copied_files.iter_mut().filter_map(Option::take).collect();
        let copied_dirs = std::mem::take(&mut done.copied_dirs);
        Ok((!copied_files.is_empty() || !copied_dirs.is_empty()).then_some(
            crate::history::UndoEntry::CopyManifest {
                files: copied_files,
                dirs: copied_dirs,
            },
        ))
    }
}

/// An error of one step, with the file it was about: reading the source,
/// writing the copy, or putting it in place of the target.
pub(super) fn step_error(e: std::io::Error, step: &str, path: &Path) -> std::io::Error {
    std::io::Error::new(e.kind(), format!("{} — {step}: {e}", path.display()))
}
