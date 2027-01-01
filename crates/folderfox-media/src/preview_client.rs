//! Client for the out-of-process `folderfox-preview-worker` (`FEN-011`).
//!
//! Launches the worker lazily from the trusted sibling binary next to `folderfox`
//! (never from CWD or `PATH`), performs `Hello`/`HelloAck`, enforces
//! `(generation, request_id)` matching, binds child lifetime to the parent
//! process (Windows Job Object `KILL_ON_JOB_CLOSE`), and kills the child on `Drop`.
//!
//! Robustness model:
//! * Two independent worker slots: `RENDER` (preview pane, heavy work) and
//!   `META` (details columns / properties, light work). A hung render never
//!   blocks metadata.
//! * Every call has a deadline enforced by a watchdog thread that kills the
//!   worker process; the blocked pipe I/O then fails and the slot respawns lazily.
//! * After a crash or timeout the slot refuses to respawn for a growing delay
//!   (1 s doubling up to 30 s, reset on success), and the offending path is
//!   refused for the rest of the session.
//! * Calls carrying a generation are dropped as `Stale` when a newer generation
//!   was requested on the same slot before the call started.
//!
//! All entry points block the calling thread (up to the deadline), so they must
//! be called from background threads only.

use std::collections::HashMap;
use std::fmt;
use std::io::{BufReader, BufWriter};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, LazyLock, Mutex};
use std::thread;
use std::time::{Duration, Instant, SystemTime};

use folderfox_preview_protocol::{
    AudioMeta, CodeSpan, ErrorCode, MAX_PDF_TEXT_BYTES, MAX_PDF_TEXT_V2_BYTES, NativePath, PROTOCOL_MAJOR,
    PROTOCOL_MINOR, PeMeta, Request, Response, SheetData, SheetResult, checked_rgba_len, read_frame,
    validate_pdf_text_v2, write_frame,
};

pub type BgraWithInfo = ((u32, u32, Vec<u8>), Vec<(String, String)>);
/// Decoded modern photo from the isolated worker: `(width, height, bgra, info)`.
pub type WorkerBgra = (u32, u32, Vec<u8>, Vec<(String, String)>);

/// Deadline for cheap calls (page count, cache clear).
const LIGHT_TIMEOUT: Duration = Duration::from_secs(3);
/// Deadline for render / tessellate / open calls.
const HEAVY_TIMEOUT: Duration = Duration::from_secs(20);
/// Deadline for spawn + `Hello`/`HelloAck`.
const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(5);
const BACKOFF_BASE: Duration = Duration::from_secs(1);
const BACKOFF_MAX: Duration = Duration::from_secs(30);

enum CallError {
    /// Worker replied with a clean domain error (still alive and synced).
    Domain(ErrorCode, String),
    /// Worker lacks the requested capability (or could not provide it).
    Unavailable(String),
    /// Pipe / framing / protocol / crash error (must respawn worker).
    Transport(String),
}

/// Why spawning the isolated worker failed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SpawnError {
    /// The worker binary is absent (no trusted sibling, or the OS reports
    /// `NotFound` on spawn): callers may use the legacy in-process reader.
    Unavailable(String),
    /// The binary exists but failed to start or handshake (protocol/version
    /// mismatch, timeout, EOF before `HelloAck`): never fall back in-process.
    Failed(String),
}

enum CallFailure {
    Timeout,
    Stale,
    Poisoned,
    Backoff(Duration),
    SpawnFailed(String),
    Unavailable(String),
    Domain(ErrorCode, String),
    Transport(String),
}

/// Failure of a worker call whose fallback decision depends on the error kind.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WorkerError {
    /// No usable worker (missing binary, spawn failure, capability absent):
    /// callers may fall back to the legacy in-process reader.
    Unavailable,
    /// A newer preview request superseded this one before it started.
    Stale,
    /// Worker crash, transport failure, or a poisoned path.
    Crash,
    /// Worker reported damaged/unsupported data (message from worker).
    Corrupt(String),
    /// Worker reported a size/pixel/frame limit (message from worker).
    LimitExceeded(String),
    /// The worker did not answer in time and was killed.
    Timeout,
    /// Other worker domain error.
    Other(String),
}

impl fmt::Display for WorkerError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Unavailable | Self::Crash | Self::Timeout => {
                f.write_str(crate::i18n::tr("Предпросмотр недоступен для этого файла"))
            }
            Self::Stale => f.write_str(STALE_PREVIEW_MESSAGE),
            Self::Corrupt(m) => {
                if m.is_empty() {
                    f.write_str(&crate::i18n::tr("файл повреждён или не поддерживается"))
                } else {
                    f.write_str(&crate::i18n::say(m))
                }
            }
            Self::LimitExceeded(m) => {
                if m.is_empty() {
                    f.write_str(&crate::i18n::tr("Файл слишком большой для предпросмотра"))
                } else {
                    f.write_str(&crate::i18n::say(m))
                }
            }
            Self::Other(m) => f.write_str(&crate::i18n::say(m)),
        }
    }
}

impl From<WorkerError> for String {
    fn from(error: WorkerError) -> Self {
        error.to_string()
    }
}

/// The worker knows no languages: its rows come with Russian labels. Values
/// are translated only where the worker words them, not where the document does.
fn local_rows(rows: Vec<(String, String)>) -> Vec<(String, String)> {
    const WORDED: [&str; 3] = ["Формат страницы", "Цветовой режим", "Превью"];
    rows.into_iter()
        .map(|(name, value)| {
            let value = if WORDED.contains(&name.as_str()) { crate::i18n::say(&value) } else { value };
            (crate::i18n::label(&name).to_string(), value)
        })
        .collect()
}

/// Why a preview call failed.
#[derive(Debug, Clone, PartialEq, Eq)]
#[allow(dead_code)]
pub enum PreviewError {
    /// The worker did not answer in time and was killed.
    Timeout,
    /// A newer request superseded this one before it started.
    Stale,
    /// This file crashed or hung the worker earlier in the session.
    Poisoned,
    /// The worker restarted too recently; retry after the given delay.
    Backoff(Duration),
    /// The worker answered with an error or died during the call.
    Worker(String),
}

/// Decoded PDF text payload from the preview worker.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PdfTextExtract {
    pub text: String,
    pub truncated: bool,
}

impl fmt::Display for PreviewError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Timeout | Self::Poisoned | Self::Backoff(_) => {
                f.write_str(crate::i18n::tr("Предпросмотр недоступен для этого файла"))
            }
            Self::Stale => f.write_str(STALE_PREVIEW_MESSAGE),
            Self::Worker(m) => f.write_str(&crate::i18n::say(m)),
        }
    }
}

impl From<PreviewError> for String {
    fn from(e: PreviewError) -> Self {
        e.to_string()
    }
}

/// Message produced for [`PreviewError::Stale`].
pub const STALE_PREVIEW_MESSAGE: &str = "stale preview request";

/// True when `message` is a stale-preview error, including when it is the
/// suffix of a wrapped error (`"…: stale preview request"`).
pub fn is_stale_error(message: &str) -> bool {
    message == STALE_PREVIEW_MESSAGE
        || message
            .strip_suffix(STALE_PREVIEW_MESSAGE)
            .is_some_and(|prefix| prefix.ends_with(": "))
}

/// Resolves the trusted sibling `folderfox-preview-worker` binary next to `folderfox`.
pub fn trusted_worker_path() -> Option<PathBuf> {
    let exe = std::env::current_exe().ok()?;
    let bin_name = if cfg!(windows) {
        "folderfox-preview-worker.exe"
    } else {
        "folderfox-preview-worker"
    };
    // Tests name their worker explicitly: a stale binary in the target dir must not win.
    #[cfg(any(test, feature = "test-util"))]
    if let Some(named) = std::env::var_os("FOLDERFOX_PREBUILT_WORKER").map(PathBuf::from)
        && named.is_file()
    {
        return Some(named);
    }
    let sibling = exe.with_file_name(bin_name);
    if sibling.is_file() {
        return Some(sibling);
    }
    #[cfg(any(test, feature = "test-util"))]
    for anc in exe.ancestors().skip(1).take(6) {
        let target_bin = anc.join(bin_name);
        if target_bin.is_file() {
            return Some(target_bin);
        }
    }
    None
}

// ---------------------------------------------------------------------------
// Watchdog
// ---------------------------------------------------------------------------

/// Kills the child process when not disarmed before the deadline.
struct Watchdog {
    done: Arc<(Mutex<bool>, Condvar)>,
    fired: Arc<AtomicBool>,
    handle: Option<thread::JoinHandle<()>>,
}

impl Watchdog {
    fn arm(child: Arc<Mutex<Child>>, timeout: Duration) -> Result<Self, String> {
        let done = Arc::new((Mutex::new(false), Condvar::new()));
        let fired = Arc::new(AtomicBool::new(false));
        let (d, f) = (done.clone(), fired.clone());
        let handle = thread::Builder::new()
            .name("preview-watchdog".into())
            .spawn(move || {
                let (lock, cv) = &*d;
                let guard = lock.lock().unwrap_or_else(|e| e.into_inner());
                let (guard, _) = cv
                    .wait_timeout_while(guard, timeout, |done| !*done)
                    .unwrap_or_else(|e| e.into_inner());
                if !*guard {
                    f.store(true, Ordering::SeqCst);
                    if let Ok(mut c) = child.lock() {
                        let _ = c.kill();
                    }
                }
            })
            .map_err(|e| format!("preview watchdog spawn failed: {e}"))?;
        Ok(Self { done, fired, handle: Some(handle) })
    }

    /// Stops the watchdog; returns `true` when it already killed the child.
    fn disarm(mut self) -> bool {
        {
            let (lock, cv) = &*self.done;
            *lock.lock().unwrap_or_else(|e| e.into_inner()) = true;
            cv.notify_all();
        }
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
        self.fired.load(Ordering::SeqCst)
    }
}

// ---------------------------------------------------------------------------
// Backoff
// ---------------------------------------------------------------------------

/// Restart backoff: 1 s, 2 s, 4 s ... capped at 30 s while failures continue.
#[derive(Debug, Default)]
struct Backoff {
    failures: u32,
    retry_at: Option<Instant>,
}

impl Backoff {
    /// `Err(remaining)` while a respawn is still forbidden.
    fn check(&self, now: Instant) -> Result<(), Duration> {
        match self.retry_at {
            Some(at) if at > now => Err(at - now),
            _ => Ok(()),
        }
    }

    fn fail(&mut self, now: Instant) {
        let delay = BACKOFF_BASE
            .saturating_mul(1u32 << self.failures.min(10))
            .min(BACKOFF_MAX);
        self.failures = self.failures.saturating_add(1);
        self.retry_at = Some(now + delay);
    }

    fn success(&mut self) {
        self.failures = 0;
        self.retry_at = None;
    }
}

// ---------------------------------------------------------------------------
// Client
// ---------------------------------------------------------------------------

#[allow(dead_code)]
pub struct PreviewWorkerClient {
    child: Arc<Mutex<Child>>,
    #[cfg(windows)]
    _job: Option<WinJob>,
    stdin: BufWriter<ChildStdin>,
    stdout: BufReader<ChildStdout>,
    next_id: AtomicU64,
    capabilities: Vec<String>,
}

/// Windows Job Object with `KILL_ON_JOB_CLOSE` so the worker process is
/// automatically terminated by the kernel if FolderFox exits or crashes (`FEN-011.6`).
#[cfg(windows)]
struct WinJob(windows::Win32::Foundation::HANDLE);

// SAFETY: A Windows Job Object kernel HANDLE can be safely closed from any thread.
#[cfg(windows)]
unsafe impl Send for WinJob {}

#[cfg(windows)]
impl WinJob {
    fn attach(child: &Child) -> Option<Self> {
        use std::os::windows::io::AsRawHandle as _;
        use windows::Win32::Foundation::{CloseHandle, HANDLE};
        use windows::Win32::System::JobObjects::{
            AssignProcessToJobObject, CreateJobObjectW, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
            JOB_OBJECT_LIMIT_PROCESS_MEMORY, JOBOBJECT_EXTENDED_LIMIT_INFORMATION,
            JobObjectExtendedLimitInformation, SetInformationJobObject,
        };
        unsafe {
            let job = CreateJobObjectW(None, None).ok()?;
            let mut info = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
            info.BasicLimitInformation.LimitFlags =
                JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE | JOB_OBJECT_LIMIT_PROCESS_MEMORY;
            info.ProcessMemoryLimit = 3usize * 1024 * 1024 * 1024;
            let ok = SetInformationJobObject(
                job,
                JobObjectExtendedLimitInformation,
                &info as *const _ as *const std::ffi::c_void,
                std::mem::size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
            )
            .is_ok();
            let proc_handle = HANDLE(child.as_raw_handle());
            if ok && AssignProcessToJobObject(job, proc_handle).is_ok() {
                Some(Self(job))
            } else {
                let _ = CloseHandle(job);
                None
            }
        }
    }
}

#[cfg(windows)]
impl Drop for WinJob {
    fn drop(&mut self) {
        unsafe {
            let _ = windows::Win32::Foundation::CloseHandle(self.0);
        }
    }
}

/// Unpacks `tri_count` packed triangles (9 little-endian `f32` each) from a
/// worker frame payload. Shared by STEP tessellation and 3D model loading.
fn unpack_triangles(tri_count: usize, payload: &[u8]) -> Result<Vec<[[f32; 3]; 3]>, CallError> {
    let expected = tri_count
        .checked_mul(36)
        .ok_or_else(|| CallError::Transport("triangle byte size overflow".into()))?;
    if payload.len() != expected {
        return Err(CallError::Transport(format!(
            "mesh payload length {} != expected {expected}",
            payload.len()
        )));
    }
    let mut tris = Vec::with_capacity(tri_count.min(payload.len() / 36));
    for chunk in payload.as_chunks::<36>().0 {
        let f = |i: usize| f32::from_le_bytes([chunk[i], chunk[i + 1], chunk[i + 2], chunk[i + 3]]);
        tris.push([[f(0), f(4), f(8)], [f(12), f(16), f(20)], [f(24), f(28), f(32)]]);
    }
    Ok(tris)
}

/// Client-side hard caps for spreadsheet payloads so a compromised worker
/// cannot make the UI allocate unbounded row/cell structures.
fn validate_sheets(sheets: &[SheetData]) -> Result<(), CallError> {
    const MAX_SHEETS: usize = 64;
    const MAX_ROWS: usize = 2000;
    const MAX_COLS: usize = 100;
    const MAX_TOTAL_CELLS: usize = 100_000;
    const MAX_CELL_TEXT_BYTES: usize = 4096;
    if sheets.len() > MAX_SHEETS {
        return Err(CallError::Transport(format!("sheet payload has {} sheets (cap {MAX_SHEETS})", sheets.len())));
    }
    let mut total_cells = 0usize;
    for sheet in sheets {
        if sheet.rows.len() > MAX_ROWS {
            return Err(CallError::Transport(format!(
                "sheet payload has {} rows (cap {MAX_ROWS})",
                sheet.rows.len()
            )));
        }
        for row in &sheet.rows {
            if row.len() > MAX_COLS {
                return Err(CallError::Transport(format!(
                    "sheet payload has {} columns (cap {MAX_COLS})",
                    row.len()
                )));
            }
            total_cells = total_cells
                .checked_add(row.len())
                .ok_or_else(|| CallError::Transport("sheet cell count overflow".into()))?;
            if total_cells > MAX_TOTAL_CELLS {
                return Err(CallError::Transport(format!(
                    "sheet payload has more than {MAX_TOTAL_CELLS} cells"
                )));
            }
            for cell in row {
                if cell.text.len() > MAX_CELL_TEXT_BYTES {
                    return Err(CallError::Transport(format!(
                        "sheet cell text has {} bytes (cap {MAX_CELL_TEXT_BYTES})",
                        cell.text.len()
                    )));
                }
            }
        }
    }
    Ok(())
}

#[allow(dead_code)]
impl PreviewWorkerClient {
    pub fn spawn_trusted() -> Result<Self, SpawnError> {
        let path = trusted_worker_path().ok_or_else(|| {
            SpawnError::Unavailable("folderfox-preview-worker binary not found alongside folderfox".to_string())
        })?;
        Self::spawn_at(&path)
    }

    pub fn spawn_at(worker_exe: &Path) -> Result<Self, SpawnError> {
        Self::spawn_with_env(worker_exe, &[])
    }

    /// Spawns the worker with extra environment variables (tests use this to
    /// switch the worker into its hidden hang/crash modes).
    pub fn spawn_with_env(worker_exe: &Path, envs: &[(&str, &str)]) -> Result<Self, SpawnError> {
        let mut cmd = Command::new(worker_exe);
        cmd.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::null());
        for (k, v) in envs {
            cmd.env(k, v);
        }
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt as _;
            const CREATE_NO_WINDOW: u32 = 0x0800_0000;
            cmd.creation_flags(CREATE_NO_WINDOW);
        }
        let mut child = match cmd.spawn() {
            Ok(child) => child,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                return Err(SpawnError::Unavailable(format!("failed to spawn preview worker: {e}")));
            }
            Err(e) => return Err(SpawnError::Failed(format!("failed to spawn preview worker: {e}"))),
        };
        let (Some(stdin), Some(stdout)) = (child.stdin.take(), child.stdout.take()) else {
            let _ = child.kill();
            let _ = child.wait();
            return Err(SpawnError::Failed("preview worker stdio unavailable".to_string()));
        };
        #[cfg(windows)]
        let job = WinJob::attach(&child);
        let mut client = Self {
            child: Arc::new(Mutex::new(child)),
            #[cfg(windows)]
            _job: job,
            stdin: BufWriter::new(stdin),
            stdout: BufReader::new(stdout),
            next_id: AtomicU64::new(1),
            capabilities: Vec::new(),
        };
        // From here on `Drop` kills the child on any early return.
        let dog = Watchdog::arm(client.child.clone(), HANDSHAKE_TIMEOUT).map_err(SpawnError::Failed)?;
        let hello = client.handshake().map_err(SpawnError::Failed);
        if dog.disarm() {
            return Err(SpawnError::Failed("preview worker handshake timed out".to_string()));
        }
        client.capabilities = hello?;
        Ok(client)
    }

    fn handshake(&mut self) -> Result<Vec<String>, String> {
        write_frame(
            &mut self.stdin,
            &Request::Hello {
                major: PROTOCOL_MAJOR,
                minor: PROTOCOL_MINOR,
                build_id: crate::hooks::hooks().app_version.to_string(),
            },
            &[],
        )
        .map_err(|e| format!("handshake write failed: {e}"))?;
        let (resp, _): (Response, Vec<u8>) = read_frame(&mut self.stdout)
            .map_err(|e| format!("handshake read failed: {e}"))?
            .ok_or_else(|| "preview worker closed before HelloAck".to_string())?;
        match resp {
            Response::HelloAck { major, build_id, capabilities, .. } if major == PROTOCOL_MAJOR => {
                let host = crate::hooks::hooks().app_version;
                if build_id != host {
                    return Err(format!(
                        "preview worker version mismatch: worker={build_id}, host={host}"
                    ));
                }
                Ok(capabilities)
            }
            Response::HelloAck { major, .. } => Err(format!("incompatible worker protocol major {major}")),
            Response::Error { message, .. } => Err(message),
            other => Err(format!("unexpected handshake response: {other:?}")),
        }
    }

    pub fn capabilities(&self) -> &[String] {
        &self.capabilities
    }

    fn has_capability(&self, capability: &str) -> bool {
        self.capabilities.iter().any(|c| c == capability)
    }

    fn next_request_id(&self) -> u64 {
        self.next_id.fetch_add(1, Ordering::Relaxed)
    }

    fn exchange(&mut self, req: &Request) -> Result<(Response, Vec<u8>), CallError> {
        write_frame(&mut self.stdin, req, &[])
            .map_err(|e| CallError::Transport(format!("worker write failed: {e}")))?;
        read_frame(&mut self.stdout)
            .map_err(|e| CallError::Transport(format!("worker read failed: {e}")))?
            .ok_or_else(|| CallError::Transport("preview worker exited unexpectedly".into()))
    }

    fn render_pdf_page_inner(
        &mut self,
        generation: u64,
        path: &Path,
        page_index: u32,
        max_side: u32,
    ) -> Result<(u32, u32, Vec<u8>), CallError> {
        let request_id = self.next_request_id();
        let (resp, payload) = self.exchange(&Request::RenderPdfPage {
            request_id,
            generation,
            path: NativePath::from_path(path),
            page_index,
            max_side,
        })?;
        match resp {
            Response::PdfPageReady { request_id: rid, generation: rgen, width, height, .. } => {
                if rid != request_id || rgen != generation {
                    return Err(CallError::Transport("stale or mismatched worker response".into()));
                }
                let expected = checked_rgba_len(width, height).map_err(CallError::Transport)?;
                if payload.len() != expected {
                    return Err(CallError::Transport(format!(
                        "worker payload length {} != expected {expected}",
                        payload.len()
                    )));
                }
                Ok((width, height, payload))
            }
            Response::Error { code, message, .. } => Err(CallError::Domain(code, message)),
            other => Err(CallError::Transport(format!("unexpected worker response: {other:?}"))),
        }
    }

    fn doc_opened_call(
        &mut self,
        request_id: u64,
        generation: u64,
        req: Request,
    ) -> Result<(usize, Vec<(String, String)>), CallError> {
        let (resp, _) = self.exchange(&req)?;
        match resp {
            Response::DocOpened { request_id: rid, generation: rgen, page_count, info } => {
                if rid != request_id || rgen != generation {
                    return Err(CallError::Transport("stale or mismatched worker response".into()));
                }
                Ok((page_count, local_rows(info)))
            }
            Response::Error { code, message, .. } => Err(CallError::Domain(code, message)),
            other => Err(CallError::Transport(format!("unexpected worker response: {other:?}"))),
        }
    }

    fn pdf_text_inner(&mut self, path: &Path, max_bytes: usize) -> Result<PdfTextExtract, CallError> {
        if self.has_capability("pdf-text:v2") {
            let max_bytes = max_bytes.min(MAX_PDF_TEXT_V2_BYTES);
            let max_u32 = u32::try_from(max_bytes)
                .map_err(|_| CallError::Transport("PDF text byte cap overflows u32".into()))?;
            let (resp, payload) = self.exchange(&Request::ExtractPdfTextV2 {
                path: NativePath::from_path(path),
                max_bytes: max_u32,
            })?;
            match resp {
                Response::PdfTextV2 { byte_len, truncated } => {
                    let text = validate_pdf_text_v2(byte_len, &payload).map_err(CallError::Transport)?;
                    if text.len() > max_bytes {
                        return Err(CallError::Transport(format!(
                            "worker PDF text {} bytes exceeds requested cap {max_bytes}",
                            text.len()
                        )));
                    }
                    Ok(PdfTextExtract { text: text.to_string(), truncated })
                }
                Response::Error { code, message, .. } => Err(CallError::Domain(code, message)),
                other => Err(CallError::Transport(format!("unexpected worker response: {other:?}"))),
            }
        } else {
            let max_bytes = max_bytes.min(MAX_PDF_TEXT_BYTES);
            let (resp, payload) = self.exchange(&Request::PdfText {
                path: NativePath::from_path(path),
                max_bytes,
            })?;
            if !payload.is_empty() {
                return Err(CallError::Transport("unexpected legacy PDF text payload".into()));
            }
            match resp {
                Response::PdfText { text } => {
                    if text.len() > max_bytes {
                        return Err(CallError::Transport(format!(
                            "worker PDF text {} bytes exceeds v1 cap {max_bytes}",
                            text.len()
                        )));
                    }
                    let truncated = max_bytes > 0 && text.len() >= max_bytes;
                    Ok(PdfTextExtract { text, truncated })
                }
                Response::Error { code, message, .. } => Err(CallError::Domain(code, message)),
                other => Err(CallError::Transport(format!("unexpected worker response: {other:?}"))),
            }
        }
    }

    fn pdf_info_inner(&mut self, path: &Path) -> Result<(usize, Vec<(String, String)>), CallError> {
        let rid = self.next_request_id();
        self.doc_opened_call(
            rid,
            1,
            Request::PdfInfo { request_id: rid, generation: 1, path: NativePath::from_path(path) },
        )
    }

    fn doc_open_inner(&mut self, path: &Path) -> Result<(usize, Vec<(String, String)>), CallError> {
        let rid = self.next_request_id();
        self.doc_opened_call(
            rid,
            1,
            Request::DocOpen { request_id: rid, generation: 1, path: NativePath::from_path(path) },
        )
    }

    fn bgra_call(
        &mut self,
        request_id: u64,
        generation: u64,
        req: Request,
    ) -> Result<BgraWithInfo, CallError> {
        let (resp, payload) = self.exchange(&req)?;
        match resp {
            Response::BgraReady { request_id: rid, generation: rgen, width, height, info } => {
                if rid != request_id || rgen != generation {
                    return Err(CallError::Transport("stale or mismatched worker response".into()));
                }
                let expected = checked_rgba_len(width, height).map_err(CallError::Transport)?;
                if payload.len() != expected {
                    return Err(CallError::Transport(format!(
                        "worker payload length {} != expected {expected}",
                        payload.len()
                    )));
                }
                Ok(((width, height, payload), local_rows(info)))
            }
            Response::Error { code, message, .. } => Err(CallError::Domain(code, message)),
            other => Err(CallError::Transport(format!("unexpected worker response: {other:?}"))),
        }
    }

    fn step_tessellate_inner(&mut self, generation: u64, path: &Path) -> Result<Vec<[[f32; 3]; 3]>, CallError> {
        let request_id = self.next_request_id();
        let (resp, payload) = self.exchange(&Request::StepTessellate {
            request_id,
            generation,
            path: NativePath::from_path(path),
        })?;
        match resp {
            Response::StepMeshReady { request_id: rid, generation: rgen, tri_count } => {
                if rid != request_id || rgen != generation {
                    return Err(CallError::Transport("stale or mismatched worker response".into()));
                }
                unpack_triangles(tri_count, &payload)
            }
            Response::Error { code, message, .. } => Err(CallError::Domain(code, message)),
            other => Err(CallError::Transport(format!("unexpected worker response: {other:?}"))),
        }
    }

    fn model3d_load_inner(
        &mut self,
        generation: u64,
        path: &Path,
        ext: &str,
    ) -> Result<Vec<[[f32; 3]; 3]>, CallError> {
        if !self.has_capability("model3d") {
            return Err(CallError::Unavailable("worker lacks model3d capability".into()));
        }
        let request_id = self.next_request_id();
        let (resp, payload) = self.exchange(&Request::Model3dLoad {
            request_id,
            generation,
            path: NativePath::from_path(path),
            ext: ext.to_string(),
        })?;
        match resp {
            Response::StepMeshReady { request_id: rid, generation: rgen, tri_count } => {
                if rid != request_id || rgen != generation {
                    return Err(CallError::Transport("stale or mismatched worker response".into()));
                }
                unpack_triangles(tri_count, &payload)
            }
            Response::Error { code, message, .. } => Err(CallError::Domain(code, message)),
            other => Err(CallError::Transport(format!("unexpected worker response: {other:?}"))),
        }
    }

    fn decode_photo_inner(
        &mut self,
        generation: u64,
        path: &Path,
        max_side: u32,
    ) -> Result<WorkerBgra, CallError> {
        if !self.has_capability("photo") {
            return Err(CallError::Unavailable("worker lacks photo capability".into()));
        }
        let request_id = self.next_request_id();
        let ((width, height, payload), info) = self.bgra_call(
            request_id,
            generation,
            Request::PhotoDecode {
                request_id,
                generation,
                path: NativePath::from_path(path),
                max_side,
            },
        )?;
        Ok((width, height, payload, info))
    }

    fn inspect_audio_inner(
        &mut self,
        path: &Path,
        cover_max_side: u32,
    ) -> Result<(AudioMeta, Option<(u32, u32, Vec<u8>)>), CallError> {
        if !self.has_capability("audio") {
            return Err(CallError::Unavailable("worker lacks audio capability".into()));
        }
        let generation = 1;
        let request_id = self.next_request_id();
        let (resp, payload) = self.exchange(&Request::AudioInspect {
            request_id,
            generation,
            path: NativePath::from_path(path),
            cover_max_side,
        })?;
        match resp {
            Response::AudioReady { request_id: rid, generation: rgen, meta, cover_w, cover_h } => {
                if rid != request_id || rgen != generation {
                    return Err(CallError::Transport("stale or mismatched worker response".into()));
                }
                let cover = if cover_w > 0 && cover_h > 0 {
                    let expected = checked_rgba_len(cover_w, cover_h).map_err(CallError::Transport)?;
                    if payload.len() != expected {
                        return Err(CallError::Transport(format!(
                            "worker payload length {} != expected {expected}",
                            payload.len()
                        )));
                    }
                    Some((cover_w, cover_h, payload))
                } else {
                    if cover_w != 0 || cover_h != 0 || !payload.is_empty() {
                        return Err(CallError::Transport("unexpected audio cover payload".into()));
                    }
                    None
                };
                Ok((meta, cover))
            }
            Response::Error { code, message, .. } => Err(CallError::Domain(code, message)),
            other => Err(CallError::Transport(format!("unexpected worker response: {other:?}"))),
        }
    }

    fn inspect_pe_inner(&mut self, path: &Path) -> Result<PeMeta, CallError> {
        if !self.has_capability("pe") {
            return Err(CallError::Unavailable("worker lacks pe capability".into()));
        }
        let generation = 1;
        let request_id = self.next_request_id();
        let (resp, payload) = self.exchange(&Request::PeInspect {
            request_id,
            generation,
            path: NativePath::from_path(path),
        })?;
        if !payload.is_empty() {
            return Err(CallError::Transport("unexpected PE payload".into()));
        }
        match resp {
            Response::PeReady { request_id: rid, generation: rgen, meta } => {
                if rid != request_id || rgen != generation {
                    return Err(CallError::Transport("stale or mismatched worker response".into()));
                }
                Ok(meta)
            }
            Response::Error { code, message, .. } => Err(CallError::Domain(code, message)),
            other => Err(CallError::Transport(format!("unexpected worker response: {other:?}"))),
        }
    }

    fn read_sheet_inner(
        &mut self,
        generation: u64,
        path: &Path,
        ext: &str,
        decimal_comma: bool,
    ) -> Result<SheetResult, CallError> {
        if !self.has_capability("sheet") {
            return Err(CallError::Unavailable("worker lacks sheet capability".into()));
        }
        let request_id = self.next_request_id();
        let (resp, payload) = self.exchange(&Request::SheetRead {
            request_id,
            generation,
            path: NativePath::from_path(path),
            ext: ext.to_string(),
            decimal_comma,
        })?;
        match resp {
            Response::SheetReady {
                request_id: rid,
                generation: rgen,
                sheet_count,
                total_sheets,
                meta,
            } => {
                if rid != request_id || rgen != generation {
                    return Err(CallError::Transport("stale or mismatched worker response".into()));
                }
                let sheets: Vec<SheetData> = serde_json::from_slice(&payload)
                    .map_err(|e| CallError::Transport(format!("invalid sheet payload: {e}")))?;
                if sheets.len() != sheet_count {
                    return Err(CallError::Transport(format!(
                        "sheet payload count {} != expected {sheet_count}",
                        sheets.len()
                    )));
                }
                validate_sheets(&sheets)?;
                Ok(SheetResult { sheets, total_sheets, meta })
            }
            Response::Error { code, message, .. } => Err(CallError::Domain(code, message)),
            other => Err(CallError::Transport(format!("unexpected worker response: {other:?}"))),
        }
    }

    fn code_highlight_inner(
        &mut self,
        generation: u64,
        text: &str,
        name: &str,
        ext: &str,
        dark: bool,
    ) -> Result<Option<Vec<CodeSpan>>, CallError> {
        let request_id = self.next_request_id();
        let (resp, _) = self.exchange(&Request::CodeHighlight {
            request_id,
            generation,
            text: text.to_string(),
            name: name.to_string(),
            ext: ext.to_string(),
            dark,
        })?;
        match resp {
            Response::CodeSpansReady { request_id: rid, generation: rgen, spans } => {
                if rid != request_id || rgen != generation {
                    return Err(CallError::Transport("stale or mismatched worker response".into()));
                }
                Ok(spans)
            }
            Response::Error { code, message, .. } => Err(CallError::Domain(code, message)),
            other => Err(CallError::Transport(format!("unexpected worker response: {other:?}"))),
        }
    }

    fn ok_call(&mut self, req: Request) -> Result<(), CallError> {
        let (resp, _) = self.exchange(&req)?;
        match resp {
            Response::OkAck => Ok(()),
            Response::Error { code, message, .. } => Err(CallError::Domain(code, message)),
            other => Err(CallError::Transport(format!("unexpected worker response: {other:?}"))),
        }
    }
}

impl Drop for PreviewWorkerClient {
    fn drop(&mut self) {
        // Kill first: a hung worker never reads a `Shutdown` frame and a full
        // pipe could block the write. The worker is stateless, so this is safe.
        if let Ok(mut child) = self.child.lock() {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

// ---------------------------------------------------------------------------
// Slots
// ---------------------------------------------------------------------------

/// Identity of a file when it poisoned the worker: (mtime, size). A rewritten
/// file gets a fresh try instead of staying refused for the whole session.
type PoisonStamp = (Option<SystemTime>, Option<u64>);

fn poison_stamp(path: &Path) -> PoisonStamp {
    match std::fs::metadata(path) {
        Ok(m) => (m.modified().ok(), Some(m.len())),
        Err(_) => (None, None),
    }
}

#[derive(Default)]
struct Health {
    backoff: Backoff,
    /// Paths that crashed or hung the worker, with the stamp they had then.
    poisoned: HashMap<PathBuf, PoisonStamp>,
}

impl Health {
    fn is_poisoned(&mut self, path: &Path) -> bool {
        let Some(stamp) = self.poisoned.get(path).copied() else {
            return false;
        };
        if stamp == poison_stamp(path) {
            true
        } else {
            self.poisoned.remove(path);
            false
        }
    }
}

type Spawner = Box<dyn Fn() -> Result<PreviewWorkerClient, SpawnError> + Send + Sync>;

/// One lazily spawned worker with its own lock, deadline handling and backoff.
struct Slot {
    client: Mutex<Option<PreviewWorkerClient>>,
    health: Mutex<Health>,
    /// Latest interactive render generation per preview scope (`scope_id -> gen`).
    /// Keeping generations per-preview ensures one window or Quick Look never
    /// invalidates an active preview in another window.
    latest_by_scope: Mutex<HashMap<u64, u64>>,
    spawner: Spawner,
}

impl Slot {
    fn new(spawner: Spawner) -> Self {
        Self {
            client: Mutex::new(None),
            health: Mutex::new(Health::default()),
            latest_by_scope: Mutex::new(HashMap::new()),
            spawner,
        }
    }

    fn health(&self) -> std::sync::MutexGuard<'_, Health> {
        self.health.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn register_scope(&self, scope: u64) {
        if scope == 0 {
            return;
        }
        self.latest_by_scope.lock().unwrap_or_else(|e| e.into_inner()).insert(scope, 0);
    }

    fn set_scope_generation(&self, scope: u64, generation: u64) {
        if scope == 0 || generation == 0 {
            return;
        }
        let mut map = self.latest_by_scope.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(entry) = map.get_mut(&scope)
            && generation > *entry
        {
            *entry = generation;
        }
    }

    fn drop_scope(&self, scope: u64) {
        if scope == 0 {
            return;
        }
        self.latest_by_scope.lock().unwrap_or_else(|e| e.into_inner()).remove(&scope);
    }

    fn check_and_advance(&self, scope: u64, generation: u64) -> bool {
        if scope == 0 || generation == 0 {
            return true;
        }
        let mut map = self.latest_by_scope.lock().unwrap_or_else(|e| e.into_inner());
        let Some(entry) = map.get_mut(&scope) else {
            return false;
        };
        if generation < *entry {
            return false;
        }
        if generation > *entry {
            *entry = generation;
        }
        true
    }

    fn is_stale(&self, scope: u64, generation: u64) -> bool {
        if scope == 0 || generation == 0 {
            return false;
        }
        let map = self.latest_by_scope.lock().unwrap_or_else(|e| e.into_inner());
        map.get(&scope).is_none_or(|&latest| generation < latest)
    }

    /// Runs `f` against the slot's worker under `timeout`.
    ///
    /// `scope == 0 || generation == 0` means "never stale". Otherwise the call
    /// fails with `Stale` if a newer generation was requested for the same
    /// `scope` (or `scope` was dropped) before this call got the worker. Calls
    /// on one slot are serialized; a waiting call is bounded by the deadline of
    /// the one in flight.
    fn call_core<T>(
        &self,
        scope: u64,
        generation: u64,
        path: Option<&Path>,
        timeout: Duration,
        f: impl FnOnce(&mut PreviewWorkerClient) -> Result<T, CallError>,
    ) -> Result<T, CallFailure> {
        self.call_core_with_cancel(scope, generation, path, timeout, None, f)
    }

    /// Like [`Self::call_core`], but fails with `Stale` when `cancel` is
    /// already set both at entry and right after acquiring the slot lock, so a
    /// cancelled search worker never queues an extraction behind interactive
    /// preview traffic.
    fn call_core_with_cancel<T>(
        &self,
        scope: u64,
        generation: u64,
        path: Option<&Path>,
        timeout: Duration,
        cancel: Option<&AtomicBool>,
        f: impl FnOnce(&mut PreviewWorkerClient) -> Result<T, CallError>,
    ) -> Result<T, CallFailure> {
        if cancel.is_some_and(|c| c.load(Ordering::Relaxed)) {
            return Err(CallFailure::Stale);
        }
        if !self.check_and_advance(scope, generation) {
            return Err(CallFailure::Stale);
        }
        if let Some(p) = path {
            let mut health = self.health();
            if health.is_poisoned(p) {
                return Err(CallFailure::Poisoned);
            }
        }
        if thumb_aborted() {
            return Err(CallFailure::Stale);
        }
        let mut guard = self.client.lock().unwrap_or_else(|e| e.into_inner());
        if cancel.is_some_and(|c| c.load(Ordering::Relaxed))
            || self.is_stale(scope, generation)
            || thumb_aborted()
        {
            return Err(CallFailure::Stale);
        }
        if guard.is_none() {
            if let Err(wait) = self.health().backoff.check(Instant::now()) {
                return Err(CallFailure::Backoff(wait));
            }
            match (self.spawner)() {
                Ok(c) => *guard = Some(c),
                Err(SpawnError::Unavailable(e)) => {
                    // Missing worker binary: no backoff, so every call keeps
                    // reporting `Unavailable` (never `Backoff`/`Crash`).
                    return Err(CallFailure::Unavailable(e));
                }
                Err(SpawnError::Failed(e)) => {
                    self.health().backoff.fail(Instant::now());
                    return Err(CallFailure::SpawnFailed(e));
                }
            }
        }
        let Some(client) = guard.as_mut() else {
            return Err(CallFailure::SpawnFailed("preview worker unavailable".into()));
        };
        let dog = match Watchdog::arm(client.child.clone(), timeout) {
            Ok(d) => d,
            Err(e) => return Err(CallFailure::SpawnFailed(e)),
        };
        let result = f(client);
        let fired = dog.disarm();
        if fired {
            *guard = None;
            self.record_failure(path);
            return Err(CallFailure::Timeout);
        }
        match result {
            Ok(v) => {
                self.health().backoff.success();
                Ok(v)
            }
            Err(CallError::Domain(code, m)) => {
                self.health().backoff.success();
                Err(CallFailure::Domain(code, m))
            }
            Err(CallError::Unavailable(m)) => {
                self.health().backoff.success();
                Err(CallFailure::Unavailable(m))
            }
            Err(CallError::Transport(m)) => {
                *guard = None;
                self.record_failure(path);
                Err(CallFailure::Transport(m))
            }
        }
    }

    /// Runs `f` against the slot's worker under `timeout`.
    ///
    /// `scope == 0 || generation == 0` means "never stale". Otherwise the call
    /// fails with `Stale` if a newer generation was requested for the same
    /// `scope` (or `scope` was dropped) before this call got the worker. Calls
    /// on one slot are serialized; a waiting call is bounded by the deadline of
    /// the one in flight.
    fn call<T>(
        &self,
        scope: u64,
        generation: u64,
        path: Option<&Path>,
        timeout: Duration,
        f: impl FnOnce(&mut PreviewWorkerClient) -> Result<T, CallError>,
    ) -> Result<T, PreviewError> {
        self.call_with_cancel(scope, generation, path, timeout, None, f)
    }

    /// Like [`Self::call`], with an optional cancellation flag checked before
    /// and after waiting for the slot lock.
    fn call_with_cancel<T>(
        &self,
        scope: u64,
        generation: u64,
        path: Option<&Path>,
        timeout: Duration,
        cancel: Option<&AtomicBool>,
        f: impl FnOnce(&mut PreviewWorkerClient) -> Result<T, CallError>,
    ) -> Result<T, PreviewError> {
        self.call_core_with_cancel(scope, generation, path, timeout, cancel, f)
            .map_err(|e| match e {
                CallFailure::Timeout => PreviewError::Timeout,
                CallFailure::Stale => PreviewError::Stale,
                CallFailure::Poisoned => PreviewError::Poisoned,
                CallFailure::Backoff(d) => PreviewError::Backoff(d),
                CallFailure::SpawnFailed(m)
                | CallFailure::Unavailable(m)
                | CallFailure::Domain(_, m)
                | CallFailure::Transport(m) => PreviewError::Worker(m),
            })
    }

    /// Like [`Self::call`], but preserving the error kind so callers can
    /// fall back to the in-process reader only when the worker is unavailable.
    fn call_worker<T>(
        &self,
        scope: u64,
        generation: u64,
        path: Option<&Path>,
        timeout: Duration,
        f: impl FnOnce(&mut PreviewWorkerClient) -> Result<T, CallError>,
    ) -> Result<T, WorkerError> {
        self.call_core(scope, generation, path, timeout, f).map_err(|e| match e {
            CallFailure::Timeout => WorkerError::Timeout,
            CallFailure::Stale => WorkerError::Stale,
            CallFailure::Poisoned | CallFailure::Backoff(_) => WorkerError::Crash,
            CallFailure::Unavailable(_) => WorkerError::Unavailable,
            CallFailure::SpawnFailed(_) => WorkerError::Crash,
            CallFailure::Domain(ErrorCode::LimitExceeded, m) => WorkerError::LimitExceeded(m),
            CallFailure::Domain(ErrorCode::Corrupt | ErrorCode::NotFound, m) => WorkerError::Corrupt(m),
            CallFailure::Domain(ErrorCode::Cancelled, _) => WorkerError::Stale,
            CallFailure::Domain(ErrorCode::Unsupported, m) => WorkerError::Other(m),
            CallFailure::Domain(
                ErrorCode::InvalidRequest | ErrorCode::Internal | ErrorCode::IncompatibleProtocol,
                m,
            ) => WorkerError::Other(m),
            CallFailure::Transport(_) => WorkerError::Crash,
        })
    }

    fn record_failure(&self, path: Option<&Path>) {
        let mut h = self.health();
        h.backoff.fail(Instant::now());
        if let Some(p) = path {
            h.poisoned.insert(p.to_path_buf(), poison_stamp(p));
        }
    }

    /// Takes the idle worker out of the slot and asks it to exit cleanly.
    /// Safe to call from any thread: a waiting call is allowed to finish first
    /// and the next preview request spawns a fresh worker on demand.
    fn shutdown(&self) {
        let client = {
            let mut guard = self.client.lock().unwrap_or_else(|e| e.into_inner());
            guard.take()
        };
        if let Some(mut client) = client {
            if let Ok(dog) = Watchdog::arm(client.child.clone(), LIGHT_TIMEOUT) {
                let _ = client.exchange(&Request::Shutdown);
                let _ = dog.disarm();
            }
            // Dropping `client` reaps (or kills) the worker if it is still alive.
        }
    }

    /// Best-effort cache clear that never waits for a busy slot.
    fn try_clear(&self, req: Request) {
        let Ok(mut guard) = self.client.try_lock() else {
            return;
        };
        let Some(client) = guard.as_mut() else {
            return;
        };
        let Ok(dog) = Watchdog::arm(client.child.clone(), LIGHT_TIMEOUT) else {
            return;
        };
        let res = client.ok_call(req);
        let fired = dog.disarm();
        if fired || matches!(res, Err(CallError::Transport(_))) {
            *guard = None;
            self.health().backoff.fail(Instant::now());
        }
    }
}

/// Spawns preview workers from a single persistent thread so Linux
/// `PR_SET_PDEATHSIG` only fires when the FolderFox process itself exits,
/// never when a short-lived content-search or pool thread terminates.
fn spawn_from_persistent_thread() -> Result<PreviewWorkerClient, SpawnError> {
    use std::sync::mpsc;
    // A forgotten `hooks::init` stops the caller, not the spawner thread.
    crate::hooks::hooks();
    static SPAWNER_TX: std::sync::OnceLock<mpsc::Sender<mpsc::SyncSender<Result<PreviewWorkerClient, SpawnError>>>> =
        std::sync::OnceLock::new();
    let tx = SPAWNER_TX.get_or_init(|| {
        let (tx, rx) = mpsc::channel::<mpsc::SyncSender<Result<PreviewWorkerClient, SpawnError>>>();
        let _ = std::thread::Builder::new()
            .name("folderfox-worker-spawner".into())
            .spawn(move || {
                while let Ok(reply) = rx.recv() {
                    let _ = reply.send(PreviewWorkerClient::spawn_trusted());
                }
            });
        tx
    });
    let (reply_tx, reply_rx) = mpsc::sync_channel(1);
    tx.send(reply_tx)
        .map_err(|_| SpawnError::Failed("preview worker spawner thread unavailable".to_string()))?;
    reply_rx
        .recv()
        .map_err(|_| SpawnError::Failed("preview worker spawner thread exited".to_string()))?
}

fn trusted_spawner() -> Spawner {
    Box::new(spawn_from_persistent_thread)
}

/// Interactive renders (preview pane and Quick Look).
static RENDER: LazyLock<Slot> = LazyLock::new(|| Slot::new(trusted_spawner()));
/// Dedicated thumbnail renders so grid folders never starve interactive previews.
static THUMB: LazyLock<Slot> = LazyLock::new(|| Slot::new(trusted_spawner()));
/// Lightweight metadata (details columns, properties).
static META: LazyLock<Slot> = LazyLock::new(|| Slot::new(trusted_spawner()));

static NEXT_RENDER_SCOPE: AtomicU64 = AtomicU64::new(1);

thread_local! {
    static ACTIVE_RENDER_SCOPE: std::cell::Cell<(u64, u64)> = const { std::cell::Cell::new((0, 0)) };
    static IN_THUMB_SLOT: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    static THUMB_ABORT: std::cell::RefCell<Option<(Arc<AtomicU64>, u64)>> = const { std::cell::RefCell::new(None) };
}

#[path = "preview_client_api.rs"]
mod api;
pub use api::*;

#[cfg(any(test, feature = "test-util"))]
#[path = "preview_test_worker.rs"]
mod test_worker;

#[cfg(test)]
#[path = "preview_client_tests.rs"]
mod tests;
