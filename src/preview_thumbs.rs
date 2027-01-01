//! Thumbnail cache and thumbnail loaders, shell thumbnails.

use super::*;

/// Thumbnails for the tile and icon views, keyed by path and mtime. Evicted
/// images are freed across all windows immediately via GPUI `App::drop_image`.
pub struct ThumbCache {
    pub(super) map: std::collections::HashMap<ThumbKey, (Option<Arc<RenderImage>>, u64)>,
    /// Lazy-compacted LRU timestamps `(key, stamp)` for O(1) amortized hits.
    pub(super) order: std::collections::VecDeque<(ThumbKey, u64)>,
    clock: u64,
    /// Monotonic generation bumped by `clear_all()` so in-flight background
    /// thumbnail tasks started earlier abort before spawning work and discard
    /// their results instead of refilling RAM.
    pub(super) generation: Arc<AtomicU64>,
    /// Memory of the pictures in `map`.
    pub(super) bytes: usize,
    /// LIFO waiting queue + O(1) membership set.
    pub(super) queue: std::collections::VecDeque<ThumbKey>,
    queued: std::collections::HashSet<ThumbKey>,
    pub(super) running: std::collections::HashSet<ThumbKey>,
    /// Files without a thumbnail, and when that was found out.
    failed: std::collections::HashMap<ThumbKey, std::time::Instant>,
}

type ThumbKey = (PathBuf, Option<SystemTime>);

/// Last published cache totals for diagnostics (`report.rs`), readable without
/// touching GPUI application state.
static THUMB_MEM_STATS: Mutex<(usize, usize)> = Mutex::new((0, 0));

struct GlobalThumbs(Entity<ThumbCache>);
impl Global for GlobalThumbs {}

/// The cache holds at most this many pictures and this much memory.
const THUMB_CACHE: usize = 600;
const THUMB_MEMORY: usize = 128 << 20;
/// Loading at once; more waiting than this were scrolled past.
const THUMB_RUN: usize = 8;
const THUMB_WAIT: usize = 400;
/// A file without a thumbnail is asked again after this time.
const THUMB_RETRY: std::time::Duration = std::time::Duration::from_secs(60);
const THUMB_FAILED: usize = 5000;

fn thumb_bytes(image: &Option<Arc<RenderImage>>) -> usize {
    image.as_ref().and_then(|i| i.as_bytes(0)).map_or(0, <[u8]>::len)
}

impl ThumbCache {
    pub(super) fn new_empty() -> Self {
        Self {
            map: Default::default(),
            order: Default::default(),
            clock: 0,
            generation: Arc::new(AtomicU64::new(0)),
            bytes: 0,
            queue: Default::default(),
            queued: Default::default(),
            running: Default::default(),
            failed: Default::default(),
        }
    }

    pub fn init(cx: &mut App) {
        let cache = cx.new(|_| Self::new_empty());
        cx.set_global(GlobalThumbs(cache));
    }

    pub fn global(cx: &App) -> Entity<ThumbCache> {
        cx.global::<GlobalThumbs>().0.clone()
    }

    pub fn try_global(cx: &App) -> Option<Entity<ThumbCache>> {
        cx.try_global::<GlobalThumbs>().map(|g| g.0.clone())
    }

    /// Cache-only lookup: returns an already-decoded thumbnail without scheduling work.
    pub fn peek(&self, path: &Path, modified: Option<SystemTime>) -> Option<Arc<RenderImage>> {
        let key = (path.to_path_buf(), modified);
        self.map.get(&key).and_then(|(img, _)| img.clone())
    }

    fn compact_order(&mut self) {
        let map = &self.map;
        self.order.retain(|(k, stamp)| map.get(k).is_some_and(|(_, s)| *s == *stamp));
    }

    /// Pure read-only snapshot of cached thumbnails: `(entry_count, total_bytes)`.
    pub fn stats(&self) -> (usize, usize) {
        (self.map.len(), self.bytes)
    }

    /// Process-wide snapshot of the last known thumbnail cache totals.
    pub fn memory_stats() -> (usize, usize) {
        *THUMB_MEM_STATS.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn publish_stats(&self) {
        let stats = self.stats();
        *THUMB_MEM_STATS.lock().unwrap_or_else(|e| e.into_inner()) = stats;
    }

    /// Drops all cached thumbnail bitmaps and frees their GPU textures across all windows.
    /// Bumps `generation` so any in-flight background decode aborts before spawning
    /// worker work and discards its result cleanly.
    pub fn clear_all(&mut self, cx: &mut Context<Self>) {
        self.generation.fetch_add(1, Ordering::AcqRel);
        for (_, (image, _)) in self.map.drain() {
            if let Some(img) = image {
                cx.drop_image(img, None);
            }
        }
        self.order.clear();
        self.queue.clear();
        self.queued.clear();
        self.running.clear();
        self.failed.clear();
        self.bytes = 0;
        self.publish_stats();
    }

    pub(super) fn enqueue(&mut self, key: ThumbKey) {
        if self.queued.insert(key.clone()) {
            self.queue.push_back(key);
            while self.queue.len() > THUMB_WAIT {
                if let Some(oldest) = self.queue.pop_front() {
                    self.queued.remove(&oldest);
                }
            }
        }
    }

    pub(super) fn touch_hit(&mut self, key: &ThumbKey) -> Option<Option<Arc<RenderImage>>> {
        let (img, stamp_slot) = self.map.get_mut(key)?;
        self.clock = self.clock.wrapping_add(1);
        let stamp = self.clock;
        *stamp_slot = stamp;
        let out = img.clone();
        self.order.push_back((key.clone(), stamp));
        if self.order.len() > self.map.len().saturating_mul(2).saturating_add(64) {
            self.compact_order();
        }
        Some(out)
    }

    /// The thumbnail if loaded; otherwise starts loading it and returns None.
    pub fn get(
        &mut self,
        path: PathBuf,
        modified: Option<SystemTime>,
        cx: &mut Context<Self>,
    ) -> Option<Arc<RenderImage>> {
        let key = (path, modified);
        if let Some(hit) = self.touch_hit(&key) {
            return hit;
        }
        // Else every frame would start the decoder again.
        if self.failed.get(&key).is_some_and(|t| t.elapsed() < THUMB_RETRY) {
            return None;
        }
        if !self.running.contains(&key) {
            self.enqueue(key);
            self.start_next(cx);
        }
        None
    }

    fn start_next(&mut self, cx: &mut Context<Self>) {
        while self.running.len() < THUMB_RUN
            && let Some(key) = self.queue.pop_back()
        {
            self.queued.remove(&key);
            self.running.insert(key.clone());
            let generation = self.generation.clone();
            let task_gen = generation.load(Ordering::Acquire);
            let task = ThumbTask { generation, expected: task_gen };
            cx.spawn(async move |this, cx| {
                if task.is_stale() {
                    return;
                }
                let image = thumbnail_any(key.0.clone(), task.clone()).await;
                // `finish_decode` checks the generation again and drops any stale GPU image.
                let _ = this.update(cx, |c, cx| {
                    c.finish_decode(task_gen, key, image, cx);
                });
            })
            .detach();
        }
    }

    pub(super) fn finish_decode(
        &mut self,
        generation: u64,
        key: ThumbKey,
        image: Option<Arc<RenderImage>>,
        cx: &mut Context<Self>,
    ) {
        if self.generation.load(Ordering::Acquire) != generation {
            // Cache was cleared while this decode was in flight: drop GPU image and do not refill.
            if let Some(img) = image {
                cx.drop_image(img, None);
            }
            return;
        }
        self.running.remove(&key);
        self.start_next(cx);
        // A failed cloud thumbnail is remembered (until evicted or
        // the file changes), else every frame would retry it.
        let failed_cloud = image.is_none() && crate::cloud_vfs::is_cloud(&key.0);
        if image.is_some() || failed_cloud {
            let evicted = self.keep_returning_evicted(key, image);
            for img in evicted {
                cx.drop_image(img, None);
            }
            cx.notify();
        } else {
            if self.failed.len() >= THUMB_FAILED {
                self.failed.clear();
            }
            self.failed.insert(key, std::time::Instant::now());
        }
    }

    pub(super) fn keep_returning_evicted(&mut self, key: ThumbKey, image: Option<Arc<RenderImage>>) -> Vec<Arc<RenderImage>> {
        let mut evicted = Vec::new();
        self.clock = self.clock.wrapping_add(1);
        let stamp = self.clock;
        self.bytes += thumb_bytes(&image);
        if let Some((old, _)) = self.map.insert(key.clone(), (image, stamp)) {
            self.bytes = self.bytes.saturating_sub(thumb_bytes(&old));
            evicted.extend(old);
        }
        self.order.push_back((key, stamp));
        while self.map.len() > 1 && (self.map.len() > THUMB_CACHE || self.bytes > THUMB_MEMORY) {
            let Some((old_key, old_stamp)) = self.order.pop_front() else { break };
            if self.map.get(&old_key).is_some_and(|(_, s)| *s == old_stamp)
                && let Some((img, _)) = self.map.remove(&old_key)
            {
                self.bytes = self.bytes.saturating_sub(thumb_bytes(&img));
                evicted.extend(img);
            }
        }
        if self.order.len() > self.map.len().saturating_mul(2).saturating_add(64) {
            self.compact_order();
        }
        self.publish_stats();
        evicted
    }

}

/// Shell thumbnails on Windows; elsewhere images decoded and scaled here.
async fn thumbnail_any(path: PathBuf, task: ThumbTask) -> Option<Arc<RenderImage>> {
    if task.is_stale() {
        return None;
    }
    if crate::cloud_vfs::is_cloud(&path) {
        return cloud_thumbnail(path, THUMB_SIZE as u32, task).await;
    }
    if is_modern_photo_ext(&path) {
        #[cfg(windows)]
        if folderfox_win::syncroots::is_placeholder_path(&path) {
            return None;
        }
        let (tx, rx) = futures::channel::oneshot::channel();
        let p = path.clone();
        let worker = task.clone();
        std::thread::spawn(move || {
            let decoded = if worker.is_stale() { None } else { modern_photo_thumb(&p, THUMB_SIZE as u32, &worker) };
            let _ = tx.send(decoded);
        });
        let decoded = rx.await.ok().flatten()?;
        if task.is_stale() {
            return None;
        }
        return to_image(decoded);
    }
    if cfg!(windows) {
        // Formats a plain Windows shows as an icon.
        let own = path.extension().is_some_and(|e| crate::photo_codecs::OWN_EXTS.contains(&e.to_string_lossy().to_lowercase().as_str()));
        if !own {
            // A renamed modern photo must still route to the isolated worker
            // before the shell or the in-process decoder sees it. The sniff is
            // blocking I/O, so it runs off this async thread.
            let (tx, rx) = futures::channel::oneshot::channel();
            let p = path.clone();
            let worker = task.clone();
            std::thread::spawn(move || {
                let sniffed = if worker.is_stale() {
                    None
                } else {
                    is_modern_photo(&p).then(|| modern_photo_thumb(&p, THUMB_SIZE as u32, &worker))
                };
                let _ = tx.send(sniffed);
            });
            if let Some(decoded) = rx.await.ok().flatten() {
                if task.is_stale() {
                    return None;
                }
                return to_image(decoded?);
            }
            if task.is_stale() {
                return None;
            }
            if let Some(img) = thumbnail(path.clone(), THUMB_SIZE as u32).await {
                if task.is_stale() {
                    return None;
                }
                return Some(img);
            }
            if task.is_stale() {
                return None;
            }
            let (tx, rx) = futures::channel::oneshot::channel();
            let worker = task.clone();
            std::thread::spawn(move || {
                let decoded = if worker.is_stale() { None } else { worker_thumbnail(&path, THUMB_SIZE as u32, &worker) };
                let _ = tx.send(decoded);
            });
            let decoded = rx.await.ok().flatten()?;
            if task.is_stale() {
                return None;
            }
            return to_image(decoded);
        }
    }
    let (tx, rx) = futures::channel::oneshot::channel();
    let p = path.clone();
    let worker = task.clone();
    std::thread::spawn(move || {
        #[cfg(windows)]
        if folderfox_win::syncroots::is_placeholder_path(&p) {
            let _ = tx.send(None);
            return;
        }
        let decoded = if worker.is_stale() {
            None
        } else if is_modern_photo(&p) {
            modern_photo_thumb(&p, THUMB_SIZE as u32, &worker)
        } else {
            viewers::util::thumbnail_path(&p, THUMB_SIZE as u32).ok()
        };
        let _ = tx.send(decoded);
    });
    match rx.await.ok().flatten() {
        Some(bitmap) => {
            if task.is_stale() {
                return None;
            }
            to_image(bitmap)
        }
        // Videos, PDFs, documents: freedesktop thumbnails first, then isolated THUMB worker fallback.
        None => {
            if task.is_stale() {
                return None;
            }
            match thumbnail(path.clone(), THUMB_SIZE as u32).await {
                Some(img) => {
                    if task.is_stale() {
                        return None;
                    }
                    Some(img)
                }
                None => {
                    if task.is_stale() {
                        return None;
                    }
                    let (tx, rx) = futures::channel::oneshot::channel();
                    let worker = task.clone();
                    std::thread::spawn(move || {
                        let decoded =
                            if worker.is_stale() { None } else { worker_thumbnail(&path, THUMB_SIZE as u32, &worker) };
                        let _ = tx.send(decoded);
                    });
                    let decoded = rx.await.ok().flatten()?;
                    if task.is_stale() {
                        return None;
                    }
                    to_image(decoded)
                }
            }
        }
    }
}

/// A picture of a cloud image: its small preview or the downloaded file,
/// decoded here on every platform (never the shell or freedesktop, which
/// would not understand the address).
pub(super) async fn cloud_thumbnail(path: PathBuf, size: u32, task: ThumbTask) -> Option<Arc<RenderImage>> {
    if task.is_stale() {
        return None;
    }
    let (tx, rx) = futures::channel::oneshot::channel();
    let worker = task.clone();
    std::thread::spawn(move || {
        let decoded = if worker.is_stale() {
            None
        } else {
            crate::cloud_vfs::thumbnail_source(&path).and_then(|local| {
                if worker.is_stale() {
                    return None;
                }
                #[cfg(windows)]
                if folderfox_win::syncroots::is_placeholder_path(&local) {
                    return None;
                }
                if is_modern_photo(&local) {
                    modern_photo_thumb(&local, size, &worker)
                } else {
                    viewers::util::thumbnail_path(&local, size).ok().or_else(|| worker_thumbnail(&local, size, &worker))
                }
            })
        };
        let _ = tx.send(decoded);
    });
    let decoded = rx.await.ok().flatten()?;
    if task.is_stale() {
        return None;
    }
    to_image(decoded)
}

/// The shell's picture of `path`: the icon of a program. Needs a COM thread.
#[cfg(windows)]
pub fn shell_icon(path: &Path, size: u32) -> Option<Bgra> {
    imp::thumbnail(path, size)
}

/// The system's thumbnail (Windows shell, freedesktop cache and
/// thumbnailers on Linux); for videos without one a frame from ffmpeg.
pub(super) async fn thumbnail(path: PathBuf, size: u32) -> Option<Arc<RenderImage>> {
    if crate::cloud_vfs::is_cloud(&path) {
        return None;
    }
    let (tx, rx) = futures::channel::oneshot::channel();
    imp::request(path.clone(), size, tx);
    let bitmap = match rx.await.ok().flatten() {
        Some(b) => Some(b),
        None if is_video(&path) => {
            let (tx, rx) = futures::channel::oneshot::channel();
            std::thread::spawn(move || {
                #[cfg(windows)]
                if folderfox_win::syncroots::is_placeholder_path(&path) {
                    let _ = tx.send(None);
                    return;
                }
                let _ = tx.send(viewers::ffmpeg::frame(&path, size));
            });
            rx.await.ok().flatten()
        }
        None => None,
    };
    to_image(bitmap?)
}
