//! Loupe math and decoded pictures as GPUI images. The decoding itself is in
//! `folderfox_media::preview_decode`.

use super::*;

/// Whether the system can give a larger thumbnail of `path` than the
/// preview first asks for.
pub(super) fn thumb_grows(path: &Path) -> bool {
    !crate::cloud_vfs::is_cloud(path) && (cfg!(windows) || is_video(path))
}

/// What part of the picture to draw sharp and in how many pixels.
pub(super) type DetailKey = ([f32; 4], (u32, u32));

/// The sharp part over a zoomed picture: the region it covers (fractions of
/// the picture) and its image.
pub(super) struct Detail {
    pub(super) region: [f32; 4],
    pub(super) image: Arc<RenderImage>,
}

/// Base scale that fits `image` inside `bx` like `object-fit: contain`.
/// Small standalone images stay at most 1:1; images backed by a sharper source
/// (downscaled large photos, PDFs, SVGs, shell thumbnails) grow to fill `bx`
/// so they match `LookWindow::fit` and leave no borders on all four sides.
pub(super) fn loupe_fit(image: (f32, f32), bx: (f32, f32), allow_grow: bool) -> f32 {
    let fit = (bx.0 / image.0).min(bx.1 / image.1);
    if allow_grow { fit } else { fit.min(1.) }
}

/// Where the fitted and zoomed picture lies in the loupe box: left, top,
/// width, height in pixels.
pub(super) fn placement(image: (f32, f32), bx: (f32, f32), l: &Loupe, allow_grow: bool) -> (f32, f32, f32, f32) {
    let fit = loupe_fit(image, bx, allow_grow);
    let s = fit * l.scale.max(1.);
    let (w, h) = (image.0 * s, image.1 * s);
    ((bx.0 - w) / 2. + l.off.0, (bx.1 - h) / 2. + l.off.1, w, h)
}

pub(super) fn clamp_loupe_off(off: (f32, f32), image: (f32, f32), bx: (f32, f32), scale: f32, allow_grow: bool) -> (f32, f32) {
    if scale <= 1.001 || bx.0 <= 0. || bx.1 <= 0. || image.0 <= 0. || image.1 <= 0. {
        return (0., 0.);
    }
    let fit = loupe_fit(image, bx, allow_grow);
    let s = fit * scale.max(1.);
    let (w, h) = (image.0 * s, image.1 * s);
    let max_x = ((w - bx.0) / 2.).max(0.);
    let max_y = ((h - bx.1) / 2.).max(0.);
    (off.0.clamp(-max_x, max_x), off.1.clamp(-max_y, max_y))
}

pub(super) fn to_image((w, h, bgra): Bgra) -> Option<Arc<RenderImage>> {
    let buffer = image::RgbaImage::from_raw(w, h, bgra)?;
    Some(Arc::new(RenderImage::new([image::Frame::new(buffer)])))
}

/// One picture from frames with delays, or a single-frame `to_image`.
pub(super) fn frames_to_image(frames: Vec<image::Frame>) -> Option<Arc<RenderImage>> {
    if frames.is_empty() {
        return None;
    }
    Some(Arc::new(RenderImage::new(frames)))
}
