//! Thumbnails without the cache of the program: the system's (Windows shell,
//! freedesktop) and the ones of the isolated worker.

use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use crate::preview_decode::is_modern_photo;
use crate::preview_kinds::VIDEO_EXTS;
use crate::viewers;

#[derive(Clone)]
pub struct ThumbTask {
    pub generation: Arc<AtomicU64>,
    pub expected: u64,
}

impl ThumbTask {
    pub fn untracked() -> Self {
        Self { generation: Arc::new(AtomicU64::new(0)), expected: 0 }
    }

    pub fn is_stale(&self) -> bool {
        self.generation.load(Ordering::Acquire) != self.expected
    }
}

/// True when `path` has a worker-backed thumbnail fallback on the isolated
/// [`preview_client::THUMB`] slot (vector/document/design formats and modern
/// photo codecs on all platforms).
pub fn has_worker_thumbnail(path: &Path) -> bool {
    let Some(ext) = path.extension().and_then(|e| e.to_str()) else { return false };
    matches!(
        ext.to_ascii_lowercase().as_str(),
        "svg"
            | "svgz"
            | "pdf"
            | "psd"
            | "psb"
            | "fig"
            | "jxl"
            | "avif"
            | "heic"
            | "heif"
            | "jp2"
            | "j2k"
            | "jpx"
            | "jpf"
            | "j2c"
            | "jpc"
    )
}

/// Fallback thumbnail decoder routed to the isolated [`preview_client::THUMB`]
/// worker slot for vector/document/design formats when OS/freedesktop caches
/// do not already have a thumbnail.
pub fn worker_thumbnail(path: &Path, size: u32, task: &ThumbTask) -> Option<Bitmap> {
    if task.is_stale() {
        return None;
    }
    crate::preview_client::with_thumb_abort(task.generation.clone(), task.expected, || {
        if task.is_stale() {
            return None;
        }
        #[cfg(windows)]
        if folderfox_win::syncroots::is_placeholder_path(path) {
            return None;
        }
        if is_modern_photo(path) {
            return crate::preview_client::decode_photo_thumb(path, size).ok().map(|(w, h, px, _)| (w, h, px));
        }
        let ext = path.extension()?.to_string_lossy().to_ascii_lowercase();
        crate::preview_client::with_thumb_slot(|| {
            if task.is_stale() {
                return None;
            }
            match ext.as_str() {
                "svg" | "svgz" => viewers::svg::render(path, size).ok().map(|(b, _)| b),
                "pdf" => viewers::pdf::render_page(path, 0, size).ok(),
                "psd" | "psb" => viewers::psd::load(path).ok().map(|(b, _)| b),
                "fig" => viewers::figma::render(path, size).ok().map(|(b, _)| b),
                "jxl" | "avif" | "heic" | "heif" | "jp2" | "j2k" | "jpx" | "jpf" | "j2c" | "jpc" => {
                    crate::preview_client::decode_photo_thumb(path, size).ok().map(|(w, h, px, _)| (w, h, px))
                }
                _ => None,
            }
        })
    })
}

/// Decodes a modern photo thumbnail in the isolated worker. Falls back to the
/// in-process reader only when the worker itself is unavailable, never on a
/// worker crash/corrupt/limit/timeout.
pub fn modern_photo_thumb(path: &Path, size: u32, task: &ThumbTask) -> Option<(u32, u32, Vec<u8>)> {
    if task.is_stale() {
        return None;
    }
    let decoded = crate::preview_client::with_thumb_abort(task.generation.clone(), task.expected, || {
        crate::preview_client::decode_photo_thumb(path, size)
    });
    match decoded {
        Ok((w, h, px, _)) => Some((w, h, px)),
        Err(crate::preview_client::WorkerError::Unavailable) if !task.is_stale() => {
            viewers::util::thumbnail_path(path, size).ok()
        }
        Err(_) => None,
    }
}

pub fn is_video(path: &Path) -> bool {
    path.extension().is_some_and(|e| VIDEO_EXTS.contains(&e.to_string_lossy().to_lowercase().as_str()))
}

pub type Bitmap = (u32, u32, Vec<u8>);
pub type Reply = futures::channel::oneshot::Sender<Option<Bitmap>>;

#[cfg(windows)]
pub mod imp {
    use crate::i18n::{tr, trf};
    use super::{Bitmap, Reply};
    use std::ffi::c_void;
    use std::path::PathBuf;
    use std::sync::{Mutex, OnceLock, mpsc};
    use windows::Win32::Foundation::SIZE;
    use windows::Win32::Graphics::Gdi::{
        BI_RGB, BITMAP, BITMAPINFO, BITMAPINFOHEADER, CreateCompatibleDC, DIB_RGB_COLORS, DeleteDC,
        DeleteObject, GetDIBits, GetObjectW, HBITMAP, HGDIOBJ,
    };
    use windows::Win32::System::Com::{COINIT_APARTMENTTHREADED, CoInitializeEx};
    use windows::Win32::UI::Shell::{IShellItemImageFactory, SIIGBF_RESIZETOFIT};

    /// One STA thread for thumbnails; thumbnail handlers can be slow.
    static QUEUE: OnceLock<Mutex<mpsc::Sender<(PathBuf, u32, Reply)>>> = OnceLock::new();

    pub fn request(path: PathBuf, size: u32, reply: Reply) {
        let queue = QUEUE.get_or_init(|| {
            let (tx, rx) = mpsc::channel::<(PathBuf, u32, Reply)>();
            let _ = std::thread::Builder::new().name("folderfox-thumbs".into()).spawn(move || {
                unsafe {
                    let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
                }
                for (path, size, reply) in rx {
                    // Skip requests the UI no longer waits for.
                    if reply.is_canceled() {
                        continue;
                    }
                    if folderfox_win::syncroots::is_placeholder_path(&path) {
                        let _ = reply.send(None);
                        continue;
                    }
                    let _ = reply.send(thumbnail(&path, size));
                }
            });
            Mutex::new(tx)
        });
        if let Ok(tx) = queue.lock() {
            let _ = tx.send((path, size, reply));
        }
    }

    /// Video details from the shell property system.
    pub fn media_info(path: &std::path::Path) -> crate::viewers::Info {
        use windows::Win32::Storage::EnhancedStorage::{
            PKEY_Media_Duration, PKEY_Video_EncodingBitrate, PKEY_Video_FrameHeight, PKEY_Video_FrameRate,
            PKEY_Video_FrameWidth, PKEY_Video_TotalBitrate,
        };
        use windows::Win32::UI::Shell::{IShellItem2, SHCreateItemFromIDList};
        let path = path.to_path_buf();
        // A thread of its own: the property handler may be slow and needs COM.
        let run = move || -> crate::viewers::Info {
            let mut info = Vec::new();
            let _com = crate::winutil::ComGuard::sta();
            unsafe {
                let Ok(pidl) = crate::fs::shell_pidl(&path) else { return info };
                let Some(pidl) = crate::winutil::OwnedPidl::from_raw(pidl) else { return info };
                let item: windows::core::Result<IShellItem2> = SHCreateItemFromIDList(pidl.as_ptr());
                let Ok(item) = item else { return info };
                if let Ok(d) = item.GetUInt64(&PKEY_Media_Duration)
                    && d > 0
                {
                    info.push((tr("Длительность").into(), crate::preview_decode::format_duration(d / 10_000_000)));
                }
                if let (Ok(w), Ok(h)) = (item.GetUInt32(&PKEY_Video_FrameWidth), item.GetUInt32(&PKEY_Video_FrameHeight))
                    && w > 0
                    && h > 0
                {
                    info.push((tr("Кадр").into(), format!("{w} × {h}")));
                }
                if let Ok(r) = item.GetUInt32(&PKEY_Video_FrameRate)
                    && r > 0
                {
                    info.push((tr("Частота кадров").into(), trf("{} к/с", &[&crate::fs::decimal(r as f64 / 1000., 2)])));
                }
                if let Ok(b) = item
                    .GetUInt32(&PKEY_Video_TotalBitrate)
                    .or_else(|_| item.GetUInt32(&PKEY_Video_EncodingBitrate))
                    && b > 0
                {
                    info.push((tr("Битрейт").into(), trf("{} кбит/с", &[&(b / 1000)])));
                }
            }
            info
        };
        std::thread::spawn(run).join().unwrap_or_default()
    }

    pub fn thumbnail(path: &std::path::Path, size: u32) -> Option<Bitmap> {
        unsafe {
            use windows::Win32::UI::Shell::SHCreateItemFromIDList;
            let pidl = crate::fs::shell_pidl(path).ok()?;
            let pidl = crate::winutil::OwnedPidl::from_raw(pidl)?;
            let factory: windows::core::Result<IShellItemImageFactory> = SHCreateItemFromIDList(pidl.as_ptr());
            let factory = factory.ok()?;
            let bitmap = factory
                .GetImage(SIZE { cx: size as i32, cy: size as i32 }, SIIGBF_RESIZETOFIT)
                .ok()?;
            let result = to_bgra(bitmap);
            let _ = DeleteObject(HGDIOBJ(bitmap.0));
            result
        }
    }

    /// 32-bit top-down BGRA with straight alpha, as GPUI expects.
    unsafe fn to_bgra(bitmap: HBITMAP) -> Option<Bitmap> {
        unsafe {
            let mut bm = BITMAP::default();
            let got = GetObjectW(
                HGDIOBJ(bitmap.0),
                std::mem::size_of::<BITMAP>() as i32,
                Some(&mut bm as *mut BITMAP as *mut c_void),
            );
            if got == 0 || bm.bmWidth <= 0 || bm.bmHeight <= 0 || bm.bmWidth > 8192 || bm.bmHeight > 8192 {
                return None;
            }
            let (w, h) = (bm.bmWidth, bm.bmHeight);
            let len = (w as usize).checked_mul(h as usize)?.checked_mul(4)?;
            let mut bi = BITMAPINFO {
                bmiHeader: BITMAPINFOHEADER {
                    biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                    biWidth: w,
                    biHeight: -h,
                    biPlanes: 1,
                    biBitCount: 32,
                    biCompression: BI_RGB.0,
                    ..Default::default()
                },
                ..Default::default()
            };
            let mut px = vec![0u8; len];
            let dc = CreateCompatibleDC(None);
            if dc.is_invalid() {
                return None;
            }
            let lines = GetDIBits(dc, bitmap, 0, h as u32, Some(px.as_mut_ptr() as *mut c_void), &mut bi, DIB_RGB_COLORS);
            let _ = DeleteDC(dc);
            if lines == 0 {
                return None;
            }
            if px.as_chunks::<4>().0.iter().all(|p| p[3] == 0) {
                // No alpha channel (photos, video frames): fully opaque.
                px.as_chunks_mut::<4>().0.iter_mut().for_each(|p| p[3] = 255);
            } else {
                // Shell thumbnails carry premultiplied alpha.
                for p in px.as_chunks_mut::<4>().0 {
                    let a = p[3] as u32;
                    if a > 0 && a < 255 {
                        for c in &mut p[..3] {
                            *c = ((*c as u32 * 255 + a / 2) / a).min(255) as u8;
                        }
                    }
                }
            }
            Some((w as u32, h as u32, px))
        }
    }
}

#[cfg(not(windows))]
pub mod imp {
    use super::Reply;
    use std::path::PathBuf;

    /// Thumbnails by the freedesktop standard: the shared cache, else the
    /// installed thumbnailers (ffmpegthumbnailer, totem, evince...).
    pub fn request(path: PathBuf, size: u32, reply: Reply) {
        std::thread::spawn(move || {
            if reply.is_canceled() {
                return;
            }
            let _ = reply.send(crate::viewers::xdg::thumbnail(&path, size));
        });
    }
}
