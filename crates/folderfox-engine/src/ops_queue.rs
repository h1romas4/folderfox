//! Per-disk operation queue, `Job` progress state machine, conflict resolution, and copy worker.

use super::*;
use crate::i18n::{tr, trf};

use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex, OnceLock};
use std::time::{Duration, Instant};

/// Global toggles synced from `settings::General`.
pub(super) static FAST_RECYCLE: AtomicBool = AtomicBool::new(true);
static DISK_QUEUE_ENABLED: AtomicBool = AtomicBool::new(true);
static DISK_QUEUE_MAX_PER_DISK: AtomicUsize = AtomicUsize::new(1);

/// Updates fast Recycle Bin and per-disk operation queue parameters from settings.
pub fn configure_queue(fast_recycle: bool, disk_queue_enabled: bool, max_per_disk: usize) {
    FAST_RECYCLE.store(fast_recycle, Ordering::Relaxed);
    DISK_QUEUE_ENABLED.store(disk_queue_enabled, Ordering::Relaxed);
    DISK_QUEUE_MAX_PER_DISK.store(max_per_disk.clamp(1, 16), Ordering::Relaxed);
    disk_scheduler().notify_all();
}

static ACTIVE_BACKGROUND: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

/// RAII guard for non-queue background write work (Undo/Redo, Git writes, etc.)
/// so app quit and updater restart wait for it to finish cleanly.
pub struct ActivityGuard;

impl Drop for ActivityGuard {
    fn drop(&mut self) {
        ACTIVE_BACKGROUND.fetch_sub(1, Ordering::Release);
    }
}

pub fn acquire_activity() -> ActivityGuard {
    ACTIVE_BACKGROUND.fetch_add(1, Ordering::Acquire);
    ActivityGuard
}

pub fn has_background_activity() -> bool {
    ACTIVE_BACKGROUND.load(Ordering::Acquire) > 0
}

/// Returns true if any copy/move job is currently active (running or queued).
pub fn has_active_jobs() -> bool {
    JOBS.lock()
        .unwrap_or_else(|e| e.into_inner())
        .iter()
        .any(|j| !j.finished.load(Ordering::Relaxed))
}

/// Returns true if any unfinished job is paused or waiting for a user
/// decision from the user (which requires a visible window to answer).
pub fn has_waiting_user_job() -> bool {
    JOBS.lock()
        .unwrap_or_else(|e| e.into_inner())
        .iter()
        .any(|j| {
            !j.finished.load(Ordering::Relaxed)
                && (j.paused.load(Ordering::Relaxed)
                    || j.password_request.lock().unwrap_or_else(|e| e.into_inner()).is_some()
                    || j.asking.lock().unwrap_or_else(|e| e.into_inner()).is_some())
        })
}

/// Physical disk / volume / network host identifier used to serialize transfers
/// targeting the same storage device while letting different disks run in parallel.
pub fn disk_key(path: &Path) -> String {
    // One slot per cloud account: its link is the bottleneck.
    if let Some((acc, _)) = crate::cloud_vfs::parse(path) {
        return format!("cloud:{}", crate::cloud_vfs::canonical(&acc));
    }
    #[cfg(windows)]
    {
        let s = path.to_string_lossy().replace('/', "\\");
        let clean = s
            .strip_prefix(r"\\?\UNC\")
            .map(|r| format!(r"\\{r}"))
            .or_else(|| s.strip_prefix(r"\\?\").map(str::to_string))
            .unwrap_or(s);
        let b = clean.as_bytes();
        if b.len() >= 2 && b[0].is_ascii_alphabetic() && b[1] == b':' {
            return format!("drive:{}", (b[0] as char).to_ascii_uppercase());
        }
        if let Some(rest) = clean.strip_prefix(r"\\") {
            let host = rest.split('\\').next().unwrap_or("").to_ascii_lowercase();
            if !host.is_empty() {
                return format!("net:{host}");
            }
        }
        "other".into()
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt as _;
        let mut cur = Some(path);
        while let Some(p) = cur {
            if let Ok(m) = std::fs::metadata(p) {
                return format!("dev:{}", m.dev());
            }
            cur = p.parent();
        }
        "other".into()
    }
}

pub(super) struct DiskScheduler {
    active: Mutex<HashMap<String, usize>>,
    cv: Condvar,
}

impl DiskScheduler {
    pub(super) fn new() -> Self {
        Self { active: Mutex::new(HashMap::new()), cv: Condvar::new() }
    }

    fn notify_all(&self) {
        self.cv.notify_all();
    }

    pub(super) fn acquire<'a>(&'a self, keys: Vec<String>, job: &Job) -> Option<DiskSlotGuard<'a>> {
        if !DISK_QUEUE_ENABLED.load(Ordering::Relaxed) || keys.is_empty() {
            return Some(DiskSlotGuard { sched: self, keys: Vec::new() });
        }
        let mut active = self.active.lock().unwrap_or_else(|e| e.into_inner());
        loop {
            if job.cancel.load(Ordering::Relaxed) {
                job.queued.store(false, Ordering::Relaxed);
                return None;
            }
            if !DISK_QUEUE_ENABLED.load(Ordering::Relaxed) {
                job.queued.store(false, Ordering::Relaxed);
                return Some(DiskSlotGuard { sched: self, keys: Vec::new() });
            }
            let limit = DISK_QUEUE_MAX_PER_DISK.load(Ordering::Relaxed).max(1);
            let can_run = keys.iter().all(|k| active.get(k).copied().unwrap_or(0) < limit);
            if can_run {
                for k in &keys {
                    *active.entry(k.clone()).or_insert(0) += 1;
                }
                job.queued.store(false, Ordering::Relaxed);
                return Some(DiskSlotGuard { sched: self, keys });
            }
            job.queued.store(true, Ordering::Relaxed);
            active = self
                .cv
                .wait_timeout(active, std::time::Duration::from_millis(150))
                .unwrap_or_else(|e| e.into_inner())
                .0;
        }
    }

    fn release(&self, keys: &[String]) {
        if keys.is_empty() {
            return;
        }
        let mut active = self.active.lock().unwrap_or_else(|e| e.into_inner());
        for k in keys {
            if let Some(count) = active.get_mut(k) {
                *count = count.saturating_sub(1);
                if *count == 0 {
                    active.remove(k);
                }
            }
        }
        self.cv.notify_all();
    }
}

pub(super) struct DiskSlotGuard<'a> {
    sched: &'a DiskScheduler,
    keys: Vec<String>,
}

impl Drop for DiskSlotGuard<'_> {
    fn drop(&mut self) {
        self.sched.release(&self.keys);
    }
}

fn disk_scheduler() -> &'static DiskScheduler {
    static SCHED: OnceLock<DiskScheduler> = OnceLock::new();
    SCHED.get_or_init(DiskScheduler::new)
}

pub(super) fn involved_disks(sources: &[PathBuf], dest: &Path) -> Vec<String> {
    let mut keys = Vec::with_capacity(2);
    keys.push(disk_key(dest));
    for s in sources {
        let k = disk_key(s);
        if !keys.contains(&k) {
            keys.push(k);
        }
    }
    keys.sort();
    keys
}

/// What to do with a file that already exists at the target.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Conflict {
    Replace,
    Skip,
    Rename,
}

/// What a job in the progress panel does.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum JobKind {
    /// Copy or move (`Job::op` tells which).
    Transfer,
    Extract,
    Pack,
    /// Delete / move to the trash (`Job::op` tells which), also in the cloud.
    Delete,
    /// Emptying the trash / Recycle Bin.
    EmptyTrash,
    /// Restoring an item from the trash by copying it across devices
    /// (Linux; a Windows restore is a same-drive rename).
    #[cfg_attr(not(target_os = "linux"), allow(dead_code))]
    Restore,
    /// Rotating image files.
    Rotate,
    /// Converting files to another format.
    Convert,
    /// A job of a plugin; `Job::title` says what it is.
    Plugin,
}

/// A running or finished copy/move, shown in the progress panel.
/// Both sides of a conflict: size and time of the new file and of the one
/// already there.
#[derive(Clone)]
pub struct Versions {
    pub from: PathBuf,
    pub to: PathBuf,
    pub new: Option<(u64, Option<std::time::SystemTime>)>,
    pub old: Option<(u64, Option<std::time::SystemTime>)>,
    /// The name "keep both" would give (at the time of asking).
    pub both: PathBuf,
}

/// A duration for the operations panel: milliseconds under a second,
/// tenths of a second under a minute, then minutes and seconds.
pub fn format_elapsed(d: Duration) -> String {
    let ms = d.as_millis();
    if ms < 1000 {
        trf("{} мс", &[&ms])
    } else if d.as_secs() < 60 {
        trf("{} с", &[&format!("{:.1}", d.as_secs_f64())])
    } else {
        let secs = d.as_secs();
        trf("{} м {} с", &[&(secs / 60), &(secs % 60)])
    }
}

struct PasswordRequest {
    name: String,
    retry: bool,
    reply: std::sync::mpsc::Sender<zeroize::Zeroizing<String>>,
}

pub struct Job {
    /// The window that started it ([`folderfox_core::window_id::active_window`] then; 0:
    /// unknown), whose taskbar button shows its progress (Windows).
    #[cfg_attr(not(windows), allow(dead_code))]
    pub window: u64,
    pub id: u64,
    pub kind: JobKind,
    pub op: FileOp,
    pub dest: PathBuf,
    /// Compact source summary for the operation card ("a.txt", "Downloads (3)").
    pub source_label: String,
    /// Destination folder display name; empty for delete/recycle jobs.
    pub dest_label: String,
    pub total_bytes: AtomicU64,
    pub done_bytes: AtomicU64,
    pub total_files: AtomicU64,
    pub done_files: AtomicU64,
    pub queued: AtomicBool,
    pub paused: AtomicBool,
    pub cancel: AtomicBool,
    pub finished: AtomicBool,
    /// When the job was created, for the duration of a finished one.
    pub started_at: Instant,
    pub finished_at: Mutex<Option<Instant>>,
    pub error: Mutex<Option<String>>,
    /// What the user should know although the job went on: "path: what".
    pub warnings: Mutex<Vec<String>>,
    pub current: Mutex<String>,
    /// A move to another drive checks its copy before deleting the source:
    /// on while it does, with the bytes checked of `verify_total`.
    pub verifying: AtomicBool,
    pub verified: AtomicU64,
    pub verify_total: AtomicU64,
    /// What a plugin works on.
    pub title: Mutex<String>,
    /// A file name waiting for a conflict decision, and the answer.
    pub asking: Mutex<Option<String>>,
    password_request: Mutex<Option<PasswordRequest>>,
    pub delete_question: AtomicBool,
    /// The two files of the question, when both are on disk, read by the
    /// job's thread (never the window's: a slow share would stop it).
    pub asking_versions: Mutex<Option<Versions>>,
    answer: Mutex<Option<(Conflict, bool)>>,
    answered: Condvar,
    pause_lock: Mutex<()>,
    pause_cv: Condvar,
    /// Decision applied to all further conflicts of this job.
    pub(super) policy: Mutex<Option<Conflict>>,
    /// What could not be copied or moved at all (links on Windows, pipes).
    pub(super) skipped: Mutex<Vec<PathBuf>>,
    /// Total items skipped due to conflicts or technical constraints (e.g. TAR symlinks).
    pub skipped_count: std::sync::atomic::AtomicUsize,
    /// Capped list of skipped item labels for the finished operation card.
    pub skipped_names: Mutex<Vec<String>>,
    /// Exact output path produced by this job (e.g. created archive, extracted
    /// root, or first transferred target after any conflict rename).
    pub result_path: Mutex<Option<PathBuf>>,
    /// For the speed shown: the last look (when, bytes done) and the speed
    /// then, so that waiting in the queue or a pause does not count.
    pub rate: Mutex<Option<(Instant, u64, f64)>>,
}

impl Job {
    pub(super) fn record_result(&self, path: PathBuf) {
        let mut slot = self.result_path.lock().unwrap_or_else(|e| e.into_inner());
        if slot.is_none() {
            *slot = Some(path);
        }
    }

    pub(super) fn record_skipped(&self, label: String) {
        self.skipped_count.fetch_add(1, Ordering::Relaxed);
        let mut list = self.skipped_names.lock().unwrap_or_else(|e| e.into_inner());
        if list.len() < 50 {
            list.push(label);
        }
    }
    #[cfg(any(windows, all(test, target_os = "linux")))]
    pub(super) fn retry_delete(&self, path: &Path, reason: &str) -> bool {
        let detail = format!("{} — {reason}", path.display());
        self.delete_question.store(true, Ordering::Release);
        let retry = self.decide(&detail) == Conflict::Replace;
        self.delete_question.store(false, Ordering::Release);
        if !retry {
            self.record_skipped(detail);
        }
        retry
    }

    /// How long the job ran: `finished_at - started_at` once it finished.
    pub fn elapsed(&self) -> Option<Duration> {
        let finished = *self.finished_at.lock().unwrap_or_else(|e| e.into_inner());
        finished.map(|at| at.saturating_duration_since(self.started_at))
    }

    /// [`Job::elapsed`] as text for the operations panel.
    pub fn elapsed_text(&self) -> Option<String> {
        self.elapsed().map(format_elapsed)
    }

    /// Answers the pending conflict question.
    pub fn answer(&self, choice: Conflict, for_all: bool) {
        *self.asking.lock().unwrap_or_else(|e| e.into_inner()) = None;
        *self.answer.lock().unwrap_or_else(|e| e.into_inner()) = Some((choice, for_all));
        self.answered.notify_all();
    }

    pub fn password_prompt(&self) -> Option<(String, bool)> {
        self.password_request.lock().unwrap_or_else(|e| e.into_inner())
            .as_ref().map(|r| (r.name.clone(), r.retry))
    }

    pub fn answer_password(&self, password: String) {
        let mut password = zeroize::Zeroizing::new(password);
        if let Some(request) = self.password_request.lock().unwrap_or_else(|e| e.into_inner()).take() {
            let sent = std::mem::take(&mut *password);
            let _ = request.reply.send(zeroize::Zeroizing::new(sent));
        }
    }

    // Independent of the batch conflict policy. No password is kept in the job history.
    fn ask_password(&self, arc: &Path, retry: bool) -> Result<zeroize::Zeroizing<String>, String> {
        let (reply, rx) = std::sync::mpsc::channel();
        {
            let mut pending = self.password_request.lock().unwrap_or_else(|e| e.into_inner());
            if self.cancel.load(Ordering::Relaxed) {
                return Err(folderfox_archive::CANCELLED.into());
            }
            *pending = Some(PasswordRequest { name: crate::fs::display_name(arc), retry, reply });
        }
        rx.recv().map_err(|_| folderfox_archive::CANCELLED.to_string())
    }

    pub fn set_paused(&self, paused: bool) {
        self.paused.store(paused, Ordering::Relaxed);
        if !paused {
            self.pause_cv.notify_all();
        }
    }

    pub fn request_cancel(&self) {
        self.cancel.store(true, Ordering::Relaxed);
        self.password_request.lock().unwrap_or_else(|e| e.into_inner()).take();
        self.answered.notify_all();
        self.pause_cv.notify_all();
        disk_scheduler().notify_all();
    }

    /// [`Job::decide`] for `from` that would land on the existing `to`.
    pub(crate) fn decide_between(&self, from: &Path, to: &Path) -> Conflict {
        let read = |p: &Path| std::fs::metadata(p).ok().map(|m| (m.len(), m.modified().ok()));
        self.decide_with_versions(from, to, read(to), super::imp::unique_name(to))
    }

    pub(crate) fn decide_with_versions(
        &self,
        from: &Path,
        to: &Path,
        old: Option<(u64, Option<std::time::SystemTime>)>,
        both: PathBuf,
    ) -> Conflict {
        if let Some(p) = *self.policy.lock().unwrap_or_else(|e| e.into_inner()) {
            return p;
        }
        let new = std::fs::metadata(from).ok().map(|m| (m.len(), m.modified().ok()));
        self.decide_with_prefetched_versions(from, to, new, old, both)
    }

    /// Like [`Self::decide_with_versions`], but takes pre-fetched source/target
    /// metadata and rename candidate so descriptor-pinned callers perform zero
    /// path-based filesystem I/O.
    pub(crate) fn decide_with_prefetched_versions(
        &self,
        from: &Path,
        to: &Path,
        new: Option<(u64, Option<std::time::SystemTime>)>,
        old: Option<(u64, Option<std::time::SystemTime>)>,
        both: PathBuf,
    ) -> Conflict {
        if let Some(p) = *self.policy.lock().unwrap_or_else(|e| e.into_inner()) {
            return p;
        }
        let versions = Versions {
            from: from.to_path_buf(),
            to: to.to_path_buf(),
            new,
            old,
            both,
        };
        *self.asking_versions.lock().unwrap_or_else(|e| e.into_inner()) = Some(versions);
        let choice = self.decide(&crate::fs::display_name(to));
        *self.asking_versions.lock().unwrap_or_else(|e| e.into_inner()) = None;
        choice
    }

    pub(crate) fn decide(&self, name: &str) -> Conflict {
        if let Some(p) = *self.policy.lock().unwrap_or_else(|e| e.into_inner()) {
            return p;
        }
        // An answer left over from a double click must not decide this one.
        *self.answer.lock().unwrap_or_else(|e| e.into_inner()) = None;
        *self.asking.lock().unwrap_or_else(|e| e.into_inner()) = Some(name.to_string());
        let mut answer = self.answer.lock().unwrap_or_else(|e| e.into_inner());
        loop {
            if let Some((choice, all)) = answer.take() {
                if all {
                    *self.policy.lock().unwrap_or_else(|e| e.into_inner()) = Some(choice);
                }
                return choice;
            }
            if self.cancel.load(Ordering::Relaxed) {
                *self.asking.lock().unwrap_or_else(|e| e.into_inner()) = None;
                return Conflict::Skip;
            }
            answer = self
                .answered
                .wait_timeout(answer, std::time::Duration::from_millis(200))
                .unwrap_or_else(|e| e.into_inner())
                .0;
        }
    }

    /// Waits while paused; false once cancelled.
    pub fn proceed(&self) -> bool {
        if self.paused.load(Ordering::Relaxed) && !self.cancel.load(Ordering::Relaxed) {
            let mut guard = self.pause_lock.lock().unwrap_or_else(|e| e.into_inner());
            while self.paused.load(Ordering::Relaxed) && !self.cancel.load(Ordering::Relaxed) {
                guard = self
                    .pause_cv
                    .wait_timeout(guard, std::time::Duration::from_millis(250))
                    .unwrap_or_else(|e| e.into_inner())
                    .0;
            }
        }
        !self.cancel.load(Ordering::Relaxed)
    }
}

/// All jobs; finished ones are removed by the UI after a moment.
pub static JOBS: Mutex<Vec<Arc<Job>>> = Mutex::new(Vec::new());
static NEXT_JOB: AtomicU64 = AtomicU64::new(1);
static PART_SEQ: AtomicU64 = AtomicU64::new(1);

/// Largest single file that may take part in parallel small-file copy batching.
const PARALLEL_COPY_MAX_SIZE: u64 = 4 * 1024 * 1024;
/// Minimum number of independent new targets before parallel copy workers are used.
const PARALLEL_COPY_MIN_FILES: usize = 8;

#[cfg(test)]
static TEST_PARALLEL_HOOK_LOCK: Mutex<()> = Mutex::new(());
#[cfg(test)]
static TEST_CANCEL_JOB_ID: AtomicU64 = AtomicU64::new(0);
#[cfg(test)]
static TEST_CANCEL_REMAINING: AtomicUsize = AtomicUsize::new(0);
#[cfg(test)]
static TEST_FORCE_PARALLEL_JOB_ID: AtomicU64 = AtomicU64::new(0);
#[cfg(test)]
static TEST_AFTER_COPY: Mutex<Option<(u64, Box<dyn FnMut(&Path) + Send>)>> = Mutex::new(None);

#[cfg(test)]
fn maybe_test_after_copy(job: &Job, to: &Path) {
    let mut g = TEST_AFTER_COPY.lock().unwrap_or_else(|e| e.into_inner());
    if let Some((id, hook)) = g.as_mut()
        && *id == job.id
    {
        hook(to);
    }
}

#[cfg(test)]
fn maybe_test_cancel_after_copy(job: &Job) {
    if TEST_CANCEL_JOB_ID.load(Ordering::Relaxed) != job.id {
        return;
    }
    let mut fired = false;
    let _ = TEST_CANCEL_REMAINING.try_update(Ordering::Relaxed, Ordering::Relaxed, |n| {
        if n == 0 {
            None
        } else {
            if n == 1 {
                fired = true;
            }
            Some(n - 1)
        }
    });
    if fired {
        job.request_cancel();
    }
}

#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
fn parse_rotational_sysfs(raw: &str) -> bool {
    raw.trim() == "1"
}

/// True when any source or destination directory lies on a rotational (HDD)
/// volume. Fails open (`false`) when the device cannot be determined.
#[cfg(target_os = "linux")]
fn has_rotational_drive(files: &[(PathBuf, PathBuf, u64)]) -> bool {
    use std::os::unix::fs::MetadataExt as _;
    // Deduplicate directories before calling `metadata()` so copying thousands
    // of files from one folder performs only a handful of `stat` syscalls.
    let mut dirs = std::collections::HashSet::new();
    for (from, to, _) in files {
        dirs.insert(from.parent().unwrap_or(from.as_path()));
        dirs.insert(to.parent().unwrap_or(to.as_path()));
    }
    let mut devs = std::collections::HashSet::new();
    for dir in dirs {
        if let Ok(meta) = std::fs::metadata(dir) {
            devs.insert(meta.dev());
        }
    }
    devs.into_iter().any(|dev| {
        let major = libc::major(dev as libc::dev_t);
        let minor = libc::minor(dev as libc::dev_t);
        let base = format!("/sys/dev/block/{major}:{minor}");
        let raw = std::fs::read_to_string(format!("{base}/queue/rotational"))
            .or_else(|_| std::fs::read_to_string(format!("{base}/../queue/rotational")));
        raw.is_ok_and(|s| parse_rotational_sysfs(&s))
    })
}

#[cfg(windows)]
fn has_rotational_drive(files: &[(PathBuf, PathBuf, u64)]) -> bool {
    use std::path::{Component, Prefix};
    let mut checked = std::collections::HashSet::new();
    for (from, to, _) in files {
        for path in [from, to] {
            let letter = match path.components().next() {
                Some(Component::Prefix(prefix)) => match prefix.kind() {
                    Prefix::Disk(c) | Prefix::VerbatimDisk(c) => char::from(c.to_ascii_uppercase()),
                    _ => continue,
                },
                _ => continue,
            };
            if !checked.insert(letter) {
                continue;
            }
            if folderfox_win::fastcopy::is_rotational_path(path) {
                return true;
            }
        }
    }
    false
}

#[cfg(not(any(target_os = "linux", windows)))]
fn has_rotational_drive(_files: &[(PathBuf, PathBuf, u64)]) -> bool {
    false
}

/// Number of worker threads safe for copying `files` in parallel.
/// Small batches, network shares and rotational drives always stay sequential.
fn parallel_copy_workers(files: &[(PathBuf, PathBuf, u64)]) -> usize {
    if files.len() < PARALLEL_COPY_MIN_FILES {
        return 1;
    }
    if files.iter().any(|(from, to, _)| crate::fs::is_network(from) || crate::fs::is_network(to)) {
        return 1;
    }
    if has_rotational_drive(files) {
        return 1;
    }
    std::thread::available_parallelism().map_or(2, |n| n.get().clamp(2, 4))
}

pub(super) fn same_path(a: &Path, b: &Path) -> bool {
    crate::util::path_eq(a, b)
        || matches!((std::fs::canonicalize(a), std::fs::canonicalize(b)), (Ok(ca), Ok(cb)) if ca == cb)
}

thread_local! {
    static JOB_WINDOW_OVERRIDE: std::cell::Cell<Option<u64>> = const { std::cell::Cell::new(None) };
}

pub(super) fn with_window<R>(win: u64, f: impl FnOnce() -> R) -> R {
    JOB_WINDOW_OVERRIDE.with(|c| {
        let prev = c.replace(Some(win));
        let out = f();
        c.set(prev);
        out
    })
}

pub(super) fn run_job(job: &Job, sources: &[PathBuf], dest: &Path) -> Result<(), String> {
    if crate::cloud_vfs::involves_cloud(sources, dest) {
        // A mixed Shelf selection can include local -> local items. Run these
        // as one native batch first, including Windows access preflight and
        // window-scoped Undo. Both phases share cancellation and conflict policy.
        if !crate::cloud_vfs::is_cloud(dest) && sources.iter().any(|s| !crate::cloud_vfs::is_cloud(s)) {
            let (remote, local): (Vec<_>, Vec<_>) =
                sources.iter().cloned().partition(|s| crate::cloud_vfs::is_cloud(s));
            run_job(job, &local, dest)?;
            return crate::cloud_vfs::run_transfer(job, &remote, dest);
        }
        return crate::cloud_vfs::run_transfer(job, sources, dest);
    }
    #[cfg(windows)]
    if super::imp::needs_shell_access(job, sources, dest) {
        if !job.proceed() {
            return Err(tr("отменено").into());
        }
        // Shell owns conflicts, cancellation, elevation and undo for this job.
        return super::imp::shell_op(job.op, sources, Some(dest));
    }
    let mut done = Done::default();
    let result = run_job_undo_into(job, sources, dest, &mut done);
    // Invalidate older undo entries whose destinations were replaced by this job.
    crate::history::invalidate_replaced(&done.replaced_targets);
    // Record the first concrete destination path produced by this transfer
    // (including any conflict-renamed name) for the finished operation card.
    if let Some(first_dst) = done.first_result() {
        job.record_result(first_dst);
    }
    // A job that stopped halfway still leaves what it did undoable.
    let entry = match result {
        Ok(entry) => entry,
        Err(e) => {
            for entry in done.entries() {
                record_transfer(job.window, entry);
            }
            return Err(e);
        }
    };
    if let Some(entry) = entry {
        record_transfer(job.window, entry);
    }
    let skipped = std::mem::take(&mut *job.skipped.lock().unwrap_or_else(|e| e.into_inner()));
    match skipped.first() {
        // The rest is done, but a copy that lacks something must say so.
        Some(first) => Err(trf(
            "Ссылки и особые файлы не перенесены: {}. Первый: {}",
            &[&skipped.len() as &dyn std::fmt::Display, &first.display()],
        )),
        None => Ok(()),
    }
}

fn record_transfer(window_id: u64, entry: crate::history::UndoEntry) {
    use crate::history::UndoEntry;
    let inner = match &entry {
        UndoEntry::Partial { reversible: Some(inner), .. } => inner.as_ref(),
        other => other,
    };
    if let UndoEntry::Move(pairs) | UndoEntry::MoveMerge { moves: pairs, .. } = inner {
        folderfox_core::tags::queue_moves(pairs);
    }
    #[cfg(test)]
    let _history_guard = crate::history::TEST_HISTORY.lock().unwrap_or_else(|e| e.into_inner());
    crate::history::record_for_window(window_id, entry);
}

#[path = "ops_queue_jobs.rs"]
mod jobs;
#[path = "ops_queue_archive.rs"]
mod archive;
#[path = "ops_queue_run.rs"]
mod run;
#[path = "ops_queue_relcopy.rs"]
mod relcopy;
#[path = "ops_queue_file.rs"]
mod file;
#[path = "ops_queue_native.rs"]
mod native;
pub use archive::ExtractOutcome;
pub use jobs::{empty_trash_job, finish_plugin_job, plugin_job, run_task_job};
#[cfg(windows)]
pub(crate) use jobs::delete_bin_items;
pub(super) use archive::{start_archive_job, start_extract_job, start_pack_job};
#[cfg(any(windows, test))]
pub(super) use jobs::entry_gone;
pub(super) use jobs::{
    new_job, start_cloud_delete_job, start_delete_job, start_fetch_job, start_job, start_relative_copy_job,
    start_shell_transfer_job,
};
pub(super) use relcopy::relative_copy_parts;
#[cfg(test)]
pub(super) use run::run_job_undo;
pub(super) use run::{Done, run_job_undo_into};
pub(super) use file::FileStamp;
#[cfg(test)]
pub(super) use file::{copy_file, copy_then_check_source_for_move_test, copy_then_list_for_undo_test};
#[cfg(test)]
use archive::*;
use file::*;
use jobs::*;
use relcopy::*;
use run::*;

#[cfg(test)]
#[path = "ops_queue_tests.rs"]
mod tests;
