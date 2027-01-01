//! The calls other code makes: render scopes, thumbnail slot and one function per request.

use super::*;

/// Runs a background thumbnail step with a generation guard checked before the
/// `THUMB` worker slot may spawn a process, closing the race with tray shutdown.
pub fn with_thumb_abort<R>(generation: Arc<AtomicU64>, expected: u64, f: impl FnOnce() -> R) -> R {
    struct Reset(Option<(Arc<AtomicU64>, u64)>);
    impl Drop for Reset {
        fn drop(&mut self) {
            let prev = self.0.take();
            THUMB_ABORT.with(|c| *c.borrow_mut() = prev);
        }
    }
    let prev = THUMB_ABORT.with(|c| c.borrow_mut().replace((generation, expected)));
    let _reset = Reset(prev);
    f()
}

pub(super) fn thumb_aborted() -> bool {
    THUMB_ABORT.with(|c| {
        c.borrow()
            .as_ref()
            .is_some_and(|(generation, expected)| generation.load(Ordering::Acquire) != *expected)
    })
}

/// Runs `f` routed to the dedicated [`THUMB`] worker process instead of [`RENDER`],
/// preventing background thumbnail decoding from blocking interactive previews.
pub fn with_thumb_slot<R>(f: impl FnOnce() -> R) -> R {
    struct Reset(bool);
    impl Drop for Reset {
        fn drop(&mut self) {
            IN_THUMB_SLOT.with(|c| c.set(self.0));
        }
    }
    let prev = IN_THUMB_SLOT.with(|c| c.replace(true));
    let _reset = Reset(prev);
    f()
}

/// Allocates and registers a unique render scope ID for one `Preview` instance.
pub fn next_render_scope() -> u64 {
    let scope = NEXT_RENDER_SCOPE.fetch_add(1, Ordering::Relaxed);
    RENDER.register_scope(scope);
    scope
}

/// Advances the interactive render generation for `scope` so queued renders
/// waiting on `RENDER` for an earlier file in the same preview are discarded
/// as `Stale` before IPC, without affecting other windows or Quick Look.
pub fn set_render_generation(scope: u64, generation: u64) {
    RENDER.set_scope_generation(scope, generation);
}

/// Removes `scope` from the render generation table when a `Preview` drops.
pub fn drop_render_scope(scope: u64) {
    RENDER.drop_scope(scope);
}

/// Shuts down every idle preview worker so hiding to the tray releases their
/// RAM. Callers should run this off the UI thread; the next preview request
/// respawns a worker automatically.
pub fn shutdown_all() {
    RENDER.shutdown();
    THUMB.shutdown();
    META.shutdown();
}

/// Runs `f` with `(scope, generation)` bound to the current worker thread so
/// all `RENDER` calls made inside `f` carry that preview's generation.
pub fn with_render_scope<R>(scope: u64, generation: u64, f: impl FnOnce() -> R) -> R {
    struct Reset((u64, u64));
    impl Drop for Reset {
        fn drop(&mut self) {
            ACTIVE_RENDER_SCOPE.with(|c| c.set(self.0));
        }
    }
    let prev = ACTIVE_RENDER_SCOPE.with(|c| c.replace((scope, generation)));
    let _reset = Reset(prev);
    f()
}

/// Generation of the active preview render scope (`0` outside a preview load).
pub fn active_render_generation() -> u64 {
    ACTIVE_RENDER_SCOPE.with(|c| c.get().1)
}

pub(super) fn resolve_worker_generation(generation: u64) -> (u64, u64) {
    let (scope, active) = ACTIVE_RENDER_SCOPE.with(|c| c.get());
    if generation != 0 {
        (scope, generation)
    } else if active != 0 {
        (scope, active)
    } else {
        (0, 0)
    }
}

pub(super) fn effective_slot<'a>(slot: &'a Slot, render: &'a Slot, thumb: &'a Slot) -> (&'a Slot, bool) {
    if std::ptr::eq(slot, render) && IN_THUMB_SLOT.with(std::cell::Cell::get) {
        (thumb, true)
    } else {
        (slot, false)
    }
}

pub(super) fn run<T>(
    slot: &Slot,
    path: Option<&Path>,
    timeout: Duration,
    f: impl FnOnce(&mut PreviewWorkerClient) -> Result<T, CallError>,
) -> Result<T, String> {
    let (target, is_thumb) = effective_slot(slot, &RENDER, &THUMB);
    if is_thumb {
        return run_with_scope(target, 0, 0, path, timeout, f);
    }
    let (scope, generation) = ACTIVE_RENDER_SCOPE.with(std::cell::Cell::get);
    run_with_scope(target, scope, generation, path, timeout, f)
}

/// Like [`run`], with an explicit `(scope, generation)` (`0` = never stale).
pub(super) fn run_with_scope<T>(
    slot: &Slot,
    scope: u64,
    generation: u64,
    path: Option<&Path>,
    timeout: Duration,
    f: impl FnOnce(&mut PreviewWorkerClient) -> Result<T, CallError>,
) -> Result<T, String> {
    slot.call(scope, generation, path, timeout, f).map_err(|e| e.to_string())
}

pub fn pdf_info(path: &Path) -> Result<(usize, Vec<(String, String)>), String> {
    run(&RENDER, Some(path), HEAVY_TIMEOUT, |c| c.pdf_info_inner(path))
}

/// Page count only, on the metadata slot (never blocked by a heavy render).
pub fn pdf_page_count_light(path: &Path) -> Result<usize, String> {
    run_with_scope(&META, 0, 0, Some(path), LIGHT_TIMEOUT, |c| c.pdf_info_inner(path)).map(|(pages, _)| pages)
}

/// Extracts bounded text from a PDF for content search. Uses the metadata
/// slot with a short deadline so preview rendering is never blocked, and
/// returns a stale error without spawning or invoking the worker once
/// `cancel` is set (checked before and after waiting for the metadata slot).
pub fn extract_pdf_text_cancellable(
    path: &Path,
    max_bytes: usize,
    cancel: &AtomicBool,
) -> Result<PdfTextExtract, PreviewError> {
    META.call_with_cancel(0, 0, Some(path), LIGHT_TIMEOUT, Some(cancel), |c| {
        c.pdf_text_inner(path, max_bytes)
    })
}

pub fn pdf_render_page_rgba(path: &Path, page_index: usize, side: u32) -> Result<(u32, u32, Vec<u8>), String> {
    run(&RENDER, Some(path), HEAVY_TIMEOUT, |c| c.render_pdf_page_inner(1, path, page_index as u32, side))
}

pub fn pdf_render_region(
    path: &Path,
    page_index: usize,
    region: [f32; 4],
    out_w: u32,
    out_h: u32,
) -> Result<(u32, u32, Vec<u8>), String> {
    run(&RENDER, Some(path), HEAVY_TIMEOUT, |c| {
        let rid = c.next_request_id();
        c.bgra_call(
            rid,
            1,
            Request::PdfRenderRegion {
                request_id: rid,
                generation: 1,
                path: NativePath::from_path(path),
                page_index: page_index as u32,
                region,
                out_w,
                out_h,
            },
        )
        .map(|(bgra, _)| bgra)
    })
}

pub fn pdf_clear_cache() {
    RENDER.try_clear(Request::PdfClearCache);
    THUMB.try_clear(Request::PdfClearCache);
}

pub fn doc_open(path: &Path) -> Result<(usize, Vec<(String, String)>), String> {
    run(&RENDER, Some(path), HEAVY_TIMEOUT, |c| c.doc_open_inner(path))
}

pub fn doc_render_page(path: &Path, page_index: usize, side: u32) -> Result<(u32, u32, Vec<u8>), String> {
    run(&RENDER, Some(path), HEAVY_TIMEOUT, |c| {
        let rid = c.next_request_id();
        c.bgra_call(
            rid,
            1,
            Request::DocRenderPage {
                request_id: rid,
                generation: 1,
                path: NativePath::from_path(path),
                page_index: page_index as u32,
                side,
            },
        )
        .map(|(bgra, _)| bgra)
    })
}

pub fn doc_clear_cache() {
    RENDER.try_clear(Request::DocClearCache);
    THUMB.try_clear(Request::DocClearCache);
}

pub fn figma_render(path: &Path, side: u32) -> Result<BgraWithInfo, String> {
    run(&RENDER, Some(path), HEAVY_TIMEOUT, |c| {
        let rid = c.next_request_id();
        c.bgra_call(
            rid,
            1,
            Request::FigmaRender {
                request_id: rid,
                generation: 1,
                path: NativePath::from_path(path),
                side,
            },
        )
    })
}

pub fn psd_load(path: &Path) -> Result<BgraWithInfo, String> {
    run(&RENDER, Some(path), HEAVY_TIMEOUT, |c| {
        let rid = c.next_request_id();
        c.bgra_call(rid, 1, Request::PsdLoad { request_id: rid, generation: 1, path: NativePath::from_path(path) })
    })
}

pub fn svg_render(path: &Path, side: u32) -> Result<BgraWithInfo, String> {
    run(&RENDER, Some(path), HEAVY_TIMEOUT, |c| {
        let rid = c.next_request_id();
        c.bgra_call(
            rid,
            1,
            Request::SvgRender { request_id: rid, generation: 1, path: NativePath::from_path(path), side },
        )
    })
}

pub fn svg_render_region(
    path: &Path,
    region: [f32; 4],
    out_w: u32,
    out_h: u32,
) -> Result<(u32, u32, Vec<u8>), String> {
    run(&RENDER, Some(path), HEAVY_TIMEOUT, |c| {
        let rid = c.next_request_id();
        c.bgra_call(
            rid,
            1,
            Request::SvgRenderRegion {
                request_id: rid,
                generation: 1,
                path: NativePath::from_path(path),
                region,
                out_w,
                out_h,
            },
        )
        .map(|(bgra, _)| bgra)
    })
}

pub fn svg_clear_cache() {
    RENDER.try_clear(Request::SvgClearCache);
    THUMB.try_clear(Request::SvgClearCache);
}

/// Spawns an arbitrary preview-worker child command on a persistent thread so
/// Linux `PR_SET_PDEATHSIG` tracks the process lifetime rather than a
/// short-lived calling thread.
pub(super) fn spawn_child_from_persistent_thread(cmd: Command) -> Result<std::process::Child, std::io::Error> {
    use std::sync::mpsc;
    static CHILD_SPAWNER_TX: std::sync::OnceLock<
        mpsc::Sender<(Command, mpsc::SyncSender<std::io::Result<std::process::Child>>)>,
    > = std::sync::OnceLock::new();
    let tx = CHILD_SPAWNER_TX.get_or_init(|| {
        let (tx, rx) = mpsc::channel::<(Command, mpsc::SyncSender<std::io::Result<std::process::Child>>)>();
        let _ = std::thread::Builder::new()
            .name("folderfox-child-spawner".into())
            .spawn(move || {
                while let Ok((mut cmd, reply)) = rx.recv() {
                    let _ = reply.send(cmd.spawn());
                }
            });
        tx
    });
    let (reply_tx, reply_rx) = mpsc::sync_channel(1);
    tx.send((cmd, reply_tx))
        .map_err(|_| std::io::Error::other("preview child spawner thread unavailable"))?;
    reply_rx
        .recv()
        .map_err(|_| std::io::Error::other("preview child spawner thread exited"))?
}

/// The AV1 picture in `obu`, as `av1.rs` of the worker describes it. A
/// process of its own for each: thumbnails do not wait for the preview pane.
pub fn decode_av1(obu: &[u8]) -> Result<Vec<u8>, String> {
    #[cfg(not(any(test, feature = "test-util")))]
    let exe = trusted_worker_path().ok_or_else(|| "folderfox-preview-worker binary not found alongside folderfox".to_string())?;
    #[cfg(any(test, feature = "test-util"))]
    let exe = test_worker::worker_path();
    let mut cmd = Command::new(exe);
    cmd.arg("--av1").stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::null());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt as _;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    let child = spawn_child_from_persistent_thread(cmd)
        .map_err(|e| format!("failed to spawn preview worker: {e}"))?;
    #[cfg(windows)]
    let _job = WinJob::attach(&child);
    crate::viewers::av1_pipe::decode(child, obu, HEAVY_TIMEOUT)
}

pub fn step_tessellate(path: &Path) -> Result<Vec<[[f32; 3]; 3]>, String> {
    run(&RENDER, Some(path), HEAVY_TIMEOUT, |c| c.step_tessellate_inner(1, path))
}

/// Loads an untrusted 3D model in the isolated worker process.
pub fn load_model3d(path: &Path, ext: &str, generation: u64) -> Result<Vec<[[f32; 3]; 3]>, WorkerError> {
    let (scope, generation) = resolve_worker_generation(generation);
    RENDER.call_worker(scope, generation, Some(path), HEAVY_TIMEOUT, |c| {
        c.model3d_load_inner(generation, path, ext)
    })
}

/// Decodes an untrusted modern photo in the isolated worker process.
pub fn decode_photo(path: &Path, max_side: u32, generation: u64) -> Result<WorkerBgra, WorkerError> {
    let (scope, generation) = resolve_worker_generation(generation);
    RENDER.call_worker(scope, generation, Some(path), HEAVY_TIMEOUT, |c| {
        c.decode_photo_inner(generation, path, max_side)
    })
}

/// Decodes a modern photo thumbnail on the dedicated isolated `THUMB` slot.
pub fn decode_photo_thumb(path: &Path, max_side: u32) -> Result<WorkerBgra, WorkerError> {
    THUMB.call_worker(0, 0, Some(path), HEAVY_TIMEOUT, |c| c.decode_photo_inner(1, path, max_side))
}

/// Reads audio tags and optional cover art in the isolated worker on the
/// metadata slot, so a heavy render cannot block it.
pub fn inspect_audio(
    path: &Path,
    cover_max_side: u32,
) -> Result<(AudioMeta, Option<(u32, u32, Vec<u8>)>), WorkerError> {
    META.call_worker(0, 0, Some(path), HEAVY_TIMEOUT, |c| {
        c.inspect_audio_inner(path, cover_max_side)
    })
}

/// Reads PE metadata in the isolated worker on the metadata slot.
pub fn inspect_pe(path: &Path) -> Result<PeMeta, WorkerError> {
    META.call_worker(0, 0, Some(path), LIGHT_TIMEOUT, |c| c.inspect_pe_inner(path))
}

/// Reads a spreadsheet preview (`xlsx`, `xlsm`, `ods`, `xls`) in the isolated
/// worker on the render slot.
pub fn read_sheet(
    path: &Path,
    ext: &str,
    decimal_comma: bool,
    generation: u64,
) -> Result<SheetResult, WorkerError> {
    let (scope, generation) = resolve_worker_generation(generation);
    RENDER.call_worker(scope, generation, Some(path), HEAVY_TIMEOUT, |c| {
        c.read_sheet_inner(generation, path, ext, decimal_comma)
    })
}

pub fn code_highlight(text: &str, name: &str, ext: &str, dark: bool) -> Option<Vec<CodeSpan>> {
    // Highlighting is used by the preview pane and by diff views; it must not
    // be cancelled by `RENDER.latest_gen` from an unrelated preview change.
    run_with_scope(&RENDER, 0, 0, None, HEAVY_TIMEOUT, |c| c.code_highlight_inner(1, text, name, ext, dark))
        .ok()
        .flatten()
}
