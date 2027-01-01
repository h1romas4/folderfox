//! Job labels and construction; task, delete, trash, fetch and transfer jobs.

use super::*;

/// Leaf name of `path`, or its full display name for roots.
fn job_path_label(path: &Path) -> String {
    if path.as_os_str().is_empty() {
        return String::new();
    }
    match path.file_name() {
        Some(name) if !name.is_empty() => name.to_string_lossy().into_owned(),
        _ => crate::fs::display_name(path),
    }
}

/// Compact source summary: one file/folder name, shared parent + count, or
/// just the item count when the sources come from different places.
pub(super) fn job_source_label(sources: &[PathBuf]) -> String {
    match sources {
        [] => String::new(),
        [one] => match one.file_name() {
            Some(name) if !name.is_empty() => name.to_string_lossy().into_owned(),
            _ => match one.parent().filter(|p| !p.as_os_str().is_empty()) {
                Some(parent) => job_path_label(parent),
                None => job_path_label(one),
            },
        },
        many => {
            if let Some(parent) = many[0].parent().filter(|p| !p.as_os_str().is_empty())
                && many.iter().all(|p| p.parent() == Some(parent))
            {
                format!("{} ({})", job_path_label(parent), many.len())
            } else {
                crate::i18n::trf("{} эл.", &[&many.len()])
            }
        }
    }
}

pub(super) fn job_dest_label(dest: &Path) -> String {
    if dest.as_os_str().is_empty() {
        String::new()
    } else {
        crate::fs::display_name(dest)
    }
}

pub(in crate::ops) fn new_job(op: FileOp, sources: &[PathBuf], dest: PathBuf) -> Job {
    // A forgotten `hooks::init` stops the caller, not the thread of the job.
    crate::hooks::hooks();
    let window = JOB_WINDOW_OVERRIDE.with(|c| c.get()).unwrap_or_else(folderfox_core::window_id::active_window);
    let source_label = job_source_label(sources);
    let dest_label = if matches!(op, FileOp::Recycle | FileOp::DeletePermanently) {
        String::new()
    } else {
        job_dest_label(&dest)
    };
    Job {
        id: NEXT_JOB.fetch_add(1, Ordering::Relaxed),
        window,
        kind: JobKind::Transfer,
        op,
        dest: dest.clone(),
        source_label,
        dest_label,
        total_bytes: AtomicU64::new(0),
        done_bytes: AtomicU64::new(0),
        total_files: AtomicU64::new(0),
        done_files: AtomicU64::new(0),
        queued: AtomicBool::new(false),
        paused: AtomicBool::new(false),
        cancel: AtomicBool::new(false),
        finished: AtomicBool::new(false),
        started_at: Instant::now(),
        finished_at: Mutex::new(None),
        error: Mutex::new(None),
        warnings: Mutex::new(Vec::new()),
        current: Mutex::new(String::new()),
        verifying: AtomicBool::new(false),
        verified: AtomicU64::new(0),
        verify_total: AtomicU64::new(0),
        title: Mutex::new(String::new()),
        asking: Mutex::new(None),
        password_request: Mutex::new(None),
        delete_question: AtomicBool::new(false),
        asking_versions: Mutex::new(None),
        answer: Mutex::new(None),
        answered: Condvar::new(),
        skipped: Mutex::new(Vec::new()),
        skipped_count: std::sync::atomic::AtomicUsize::new(0),
        skipped_names: Mutex::new(Vec::new()),
        result_path: Mutex::new(None),
        rate: Mutex::new(None),
        pause_lock: Mutex::new(()),
        pause_cv: Condvar::new(),
        // A copy into its own folder makes "name (копия)", as Explorer does.
        policy: Mutex::new(
            (op == FileOp::Copy
                && sources
                    .iter()
                    .any(|s| s.parent().is_some_and(|p| crate::ops::path_eq_aware(p, &dest))))
                .then_some(Conflict::Rename),
        ),
    }
}

/// The name of a job in the operation log.
fn job_op_name(kind: JobKind, op: FileOp) -> &'static str {
    match (kind, op) {
        (JobKind::Extract, _) => "job.extract",
        (JobKind::Pack, _) => "job.pack",
        (JobKind::EmptyTrash, _) => "job.empty_trash",
        (JobKind::Restore, _) => "job.restore",
        (JobKind::Rotate, _) => "job.rotate",
        (JobKind::Convert, _) => "job.convert",
        (JobKind::Plugin, _) => "job.plugin",
        (_, FileOp::Copy) => "job.copy",
        (_, FileOp::Move) => "job.move",
        (_, FileOp::Recycle) => "job.recycle",
        (_, FileOp::DeletePermanently) => "job.delete",
    }
}

/// Lists a new job; the only way into `JOBS`, so each start is logged once.
pub(super) fn add_job(job: &Arc<Job>) {
    folderfox_core::perf::op_event(format_args!("op={} event=start job={}", job_op_name(job.kind, job.op), job.id));
    JOBS.lock().unwrap_or_else(|e| e.into_inner()).push(job.clone());
}

/// The end of a job: time since it was made (waiting in the queue included).
fn log_job_end(job: &Job, panicked: bool) {
    let outcome = if panicked {
        "panic"
    } else if job.cancel.load(Ordering::Relaxed) {
        "cancelled"
    } else if job.error.lock().unwrap_or_else(|e| e.into_inner()).is_some() {
        "error"
    } else {
        "ok"
    };
    folderfox_core::perf::op_event(format_args!(
        "op={} event=end job={} ms={:.3} items={} bytes={} outcome={outcome}",
        job_op_name(job.kind, job.op),
        job.id,
        job.started_at.elapsed().as_secs_f64() * 1000.0,
        job.done_files.load(Ordering::Relaxed),
        job.done_bytes.load(Ordering::Relaxed),
    ));
}

pub(super) struct FinishGuard(pub(super) Arc<Job>);
impl Drop for FinishGuard {
    fn drop(&mut self) {
        if std::thread::panicking() {
            let mut err = self.0.error.lock().unwrap_or_else(|e| e.into_inner());
            if err.is_none() {
                *err = Some(crate::i18n::tr("Операция прервана из-за внутренней ошибки").to_string());
            }
        }
        *self.0.finished_at.lock().unwrap_or_else(|e| e.into_inner()) = Some(Instant::now());
        self.0.finished.store(true, Ordering::Relaxed);
        log_job_end(&self.0, std::thread::panicking());
        // The taskbar button is cleared by the window's own look at the jobs.
    }
}

/// Runs `work` on its own thread as a job of the progress panel and returns
/// the receiver of its outcome. `work` sets the totals, bumps the done
/// counters and calls `Job::proceed()` between steps (pause/cancel); an
/// error it returns is shown on the job, a cancel yields "отменено".
pub fn run_task_job<F>(
    kind: JobKind,
    op: FileOp,
    dest: PathBuf,
    work: F,
) -> futures::channel::oneshot::Receiver<Result<(), String>>
where
    F: FnOnce(&Job) -> Result<(), String> + Send + 'static,
{
    run_task_job_labeled(kind, op, dest, None, None, work)
}

fn run_task_job_labeled<F>(
    kind: JobKind,
    op: FileOp,
    dest: PathBuf,
    source_label: Option<String>,
    dest_label: Option<String>,
    work: F,
) -> futures::channel::oneshot::Receiver<Result<(), String>>
where
    F: FnOnce(&Job) -> Result<(), String> + Send + 'static,
{
    let mut job = new_job(op, &[], dest);
    job.kind = kind;
    if let Some(label) = source_label {
        job.source_label = label;
    }
    if let Some(label) = dest_label {
        job.dest_label = label;
    }
    let job = Arc::new(job);
    add_job(&job);
    let (tx, rx) = futures::channel::oneshot::channel();
    std::thread::spawn(move || {
        let _guard = FinishGuard(job.clone());
        let result = work(&job);
        let result = if job.cancel.load(Ordering::Relaxed) {
            Err(tr("отменено").to_string())
        } else {
            if let Err(e) = &result {
                *job.error.lock().unwrap_or_else(|x| x.into_inner()) = Some(e.clone());
            }
            result
        };
        let _ = tx.send(result);
    });
    rx
}

/// A job of a plugin: it is done elsewhere, only its state is kept here.
pub fn plugin_job(dest: PathBuf) -> Arc<Job> {
    let mut job = new_job(FileOp::Copy, &[], dest);
    job.kind = JobKind::Plugin;
    let job = Arc::new(job);
    add_job(&job);
    job
}

pub fn finish_plugin_job(job: &Arc<Job>, error: Option<String>) {
    *job.error.lock().unwrap_or_else(|e| e.into_inner()) = error;
    drop(FinishGuard(job.clone()));
}

/// Delete or move to the trash as a job (progress by files, pause, cancel).
/// The job is shown against the folder of the first item.
pub(in crate::ops) fn start_delete_job(
    op: FileOp,
    sources: Vec<PathBuf>,
) -> futures::channel::oneshot::Receiver<Result<(), String>> {
    let dest = sources
        .first()
        .and_then(|s| s.parent())
        .map(Path::to_path_buf)
        .unwrap_or_default();
    let source_label = job_source_label(&sources);
    run_task_job_labeled(JobKind::Delete, op, dest.clone(), Some(source_label), Some(String::new()), move |job| {
        if op == FileOp::DeletePermanently
            && let Some(bad) = sources.iter().find(|p| super::is_protected_delete_target(p))
        {
            return Err(crate::i18n::trf(
                "Запрещено безвозвратное удаление системного каталога: {}",
                &[&bad.display()],
            ));
        }
        let Some(_slot) = disk_scheduler().acquire(involved_disks(&sources, &dest), job) else {
            return Err(tr("отменено").into());
        };
        // Release any FolderFox tab/split directory watchers inside `sources` so
        // Windows `MoveFileExW`/`IFileOperation` never fail with ERROR_ACCESS_DENIED,
        // and restore them automatically if the delete is cancelled or fails.
        let _watch_guard = crate::hooks::suspend_watches(&sources);
        super::imp::delete_job(job, op, &sources)
    })
}

/// Deletes cloud items as a job: progress per item, cancel between items.
pub(in crate::ops) fn start_cloud_delete_job(
    sources: Vec<PathBuf>,
) -> futures::channel::oneshot::Receiver<Result<(), String>> {
    let dest = sources.first().and_then(|s| crate::cloud_vfs::parent(s)).unwrap_or_default();
    let source_label = job_source_label(&sources);
    run_task_job_labeled(JobKind::Delete, FileOp::DeletePermanently, dest, Some(source_label), Some(String::new()), move |job| {
        job.total_files.store(sources.len() as u64, Ordering::Relaxed);
        crate::cloud_vfs::delete_paths_with(&sources, &|name| match name {
            Some(n) => {
                *job.current.lock().unwrap_or_else(|e| e.into_inner()) = n.to_string();
                job.proceed()
            }
            None => {
                job.done_files.fetch_add(1, Ordering::Relaxed);
                true
            }
        })
    })
}

/// Empties the trash / Recycle Bin as a job. Linux: counts and deletes the
/// trash folders; Windows: deletes the items FolderFox lists, then lets the
/// shell finish and refresh. The receiver yields once it is done.
pub fn empty_trash_job() -> futures::channel::oneshot::Receiver<Result<(), String>> {
    let dest = {
        #[cfg(target_os = "linux")]
        {
            crate::linux_ext::trash_root().unwrap_or_default()
        }
        #[cfg(not(target_os = "linux"))]
        {
            PathBuf::from(tr("Корзина"))
        }
    };
    run_task_job(JobKind::EmptyTrash, FileOp::DeletePermanently, dest, |job| {
        #[cfg(target_os = "linux")]
        {
            crate::linux_ext::empty_trash_job(job)
        }
        #[cfg(windows)]
        {
            empty_recycle_bin(job)
        }
        #[cfg(target_os = "macos")]
        {
            crate::trash::macos_empty_trash_job(job)
        }
        #[cfg(all(not(windows), not(target_os = "linux"), not(target_os = "macos")))]
        {
            let _ = job;
            Err(crate::trash::management_error())
        }
    })
}

/// Windows: the `$R` item and its `$I` metadata file of a Recycle Bin item,
/// only when the path really is inside a `$Recycle.Bin` folder.
#[cfg(windows)]
pub(crate) fn bin_item_paths(bin_path: &Path) -> Vec<PathBuf> {
    let in_bin = bin_path
        .components()
        .any(|c| c.as_os_str().to_string_lossy().eq_ignore_ascii_case("$Recycle.Bin"));
    let name = bin_path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    match name.strip_prefix("$R") {
        Some(rest) if in_bin => vec![bin_path.to_path_buf(), bin_path.with_file_name(format!("$I{rest}"))],
        _ => Vec::new(),
    }
}

#[cfg(any(windows, test))]
pub(super) fn recycle_empty_confirmed(summary: &Result<(u64, u64), String>) -> bool {
    matches!(summary, Ok((0, 0)))
}

#[cfg(any(windows, test))]
pub(in crate::ops) fn entry_gone(path: &Path) -> bool {
    // A dangling link is still an entry. Access denied is not absence.
    std::fs::symlink_metadata(path).is_err_and(|e| e.kind() == std::io::ErrorKind::NotFound)
}

#[cfg(any(windows, test))]
pub(super) fn remove_bin_info(data: &Path, info: &Path) -> std::io::Result<()> {
    if entry_gone(data) && !entry_gone(info) {
        std::fs::remove_file(info)?;
    }
    Ok(())
}

#[cfg(windows)]
pub(crate) fn delete_bin_items<'a>(job: &Job, paths: impl Iterator<Item = &'a PathBuf>) -> Result<(), String> {
    let mut pairs = Vec::new();
    for path in paths {
        let pair = bin_item_paths(path);
        if let [data, info] = pair.as_slice() {
            pairs.push((data.clone(), info.clone()));
        } else {
            job.record_skipped(format!("{} — {}", path.display(), tr("Неизвестный путь корзины")));
        }
    }
    let roots: Vec<_> = pairs.iter().map(|(data, _)| data.clone()).collect();
    let result = super::imp::delete_job(job, FileOp::DeletePermanently, &roots);
    // Finish metadata cleanup for already deleted entries even on cancellation.
    for (data, info) in pairs {
        while let Err(e) = remove_bin_info(&data, &info) {
            if !job.proceed() || !job.retry_delete(&info, &e.to_string()) {
                break;
            }
        }
    }
    result?;
    if job.skipped_count.load(Ordering::Relaxed) != 0 {
        return Err(tr("В корзине остались файлы").into());
    }
    Ok(())
}

#[cfg(windows)]
fn empty_recycle_bin(job: &Job) -> Result<(), String> {
    *job.current.lock().unwrap_or_else(|e| e.into_inner()) = tr("подсчёт…").to_string();
    let items = folderfox_win::recycle::list_items()?;
    delete_bin_items(job, items.iter().map(|i| &i.bin_path))?;
    if !job.proceed() {
        return Err(tr("отменено").into());
    }
    *job.current.lock().unwrap_or_else(|e| e.into_inner()) = tr("завершение…").to_string();
    // Never empty the entire bin again: it may now contain newly recycled files.
    let after = folderfox_win::recycle::try_summary().map(|s| (s.items, s.bytes));
    if recycle_empty_confirmed(&after) {
        return Ok(());
    }
    after?;
    Err(tr("В корзине остались файлы").into())
}

/// Downloads a cloud file to the cache as a job of the progress panel (so
/// it shows bytes and can be cancelled); `done` gets the local path.
pub(in crate::ops) fn start_fetch_job(path: PathBuf, done: futures::channel::oneshot::Sender<Result<PathBuf, String>>) {
    let dest = path.parent().map(Path::to_path_buf).unwrap_or_else(|| path.clone());
    let source_label = job_source_label(std::slice::from_ref(&path));
    let mut job = new_job(FileOp::Copy, &[], dest);
    job.source_label = source_label;
    let job = Arc::new(job);
    add_job(&job);
    std::thread::spawn(move || {
        let _guard = FinishGuard(job.clone());
        let result = crate::cloud_vfs::run_fetch(&job, &path);
        if let Err(e) = &result
            && e != &tr("отменено")
        {
            *job.error.lock().unwrap_or_else(|x| x.into_inner()) = Some(e.clone());
        }
        let _ = done.send(result);
    });
}

/// Starts a safe relative single-file copy from `src_root/rel_path` into
/// `dest_root/rel_path` inside the disk queue, verifying every path component
/// against symlinks and Windows reparse points inside the worker itself.
pub(in crate::ops) fn start_relative_copy_job(
    win: u64,
    src_root: PathBuf,
    dest_root: PathBuf,
    rel_path: std::ffi::OsString,
    done: futures::channel::oneshot::Sender<Result<(), String>>,
) {
    let display_src = src_root.join(&rel_path);
    let sources = vec![display_src];
    let job = Arc::new(with_window(win, || new_job(FileOp::Copy, &sources, dest_root.clone())));
    add_job(&job);
    std::thread::spawn(move || {
        let _guard = FinishGuard(job.clone());
        let disks = involved_disks(&sources, &dest_root);
        let result = match disk_scheduler().acquire(disks, &job) {
            Some(_slot) => run_relative_copy(&job, &src_root, &dest_root, &rel_path),
            None => Err(tr("отменено").into()),
        };
        if let Err(e) = &result {
            *job.error.lock().unwrap_or_else(|e| e.into_inner()) = Some(e.clone());
        }
        let _ = done.send(result);
    });
}

/// Starts a copy or move on its own thread and returns it right away.
pub(in crate::ops) fn start_job(
    op: FileOp,
    sources: Vec<PathBuf>,
    dest: PathBuf,
    done: futures::channel::oneshot::Sender<Result<(), String>>,
) {
    let job = Arc::new(new_job(op, &sources, dest.clone()));
    add_job(&job);
    std::thread::spawn(move || {
        let _guard = FinishGuard(job.clone());
        let is_cloud = crate::cloud_vfs::is_cloud(&dest) || sources.iter().any(|s| crate::cloud_vfs::is_cloud(s));
        let self_nested = if is_cloud {
            sources.iter().any(|s| dest.starts_with(s))
        } else {
            crate::util::path_inside_any(&dest, &sources)
        };
        if self_nested {
            let msg = tr("нельзя копировать или перемещать папку в саму себя").to_string();
            *job.error.lock().unwrap_or_else(|e| e.into_inner()) = Some(msg.clone());
            let _ = done.send(Err(msg));
            return;
        }
        let disks = involved_disks(&sources, &dest);
        let result = match disk_scheduler().acquire(disks, &job) {
            Some(_slot) => {
                let _watch_guard = if op == FileOp::Move {
                    Some(crate::hooks::suspend_watches(&sources))
                } else {
                    None
                };
                run_job(&job, &sources, &dest)
            }
            None => Err(tr("отменено").into()),
        };
        if let Err(e) = &result {
            *job.error.lock().unwrap_or_else(|e| e.into_inner()) = Some(e.clone());
        }
        let _ = done.send(result);
    });
}

/// Starts a shell/MTP copy or move inside FolderFox's Job panel with live
/// progress, cancellation, and preflight safety checks.
pub(in crate::ops) fn start_shell_transfer_job(
    op: FileOp,
    sources: Vec<PathBuf>,
    dest: PathBuf,
    done: futures::channel::oneshot::Sender<Result<(), String>>,
) {
    let job = Arc::new(new_job(op, &sources, dest.clone()));
    add_job(&job);
    std::thread::spawn(move || {
        let _guard = FinishGuard(job.clone());
        let disks = involved_disks(&sources, &dest);
        let result = match disk_scheduler().acquire(disks, &job) {
            Some(_slot) => {
                let _watch_guard = if op == FileOp::Move {
                    Some(crate::hooks::suspend_watches(&sources))
                } else {
                    None
                };
                super::imp::shell_transfer_job(&job, op, &sources, &dest)
            }
            None => Err(tr("отменено").into()),
        };
        let result = if job.cancel.load(Ordering::Relaxed) {
            Err(tr("отменено").to_string())
        } else {
            if let Err(e) = &result {
                crate::debug_log!("shell transfer {op:?} failed: {e:?}");
                *job.error.lock().unwrap_or_else(|x| x.into_inner()) = Some(e.clone());
            }
            result
        };
        let _ = done.send(result);
    });
}
