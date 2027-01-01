//! Comparing two files: metadata, image diff, Myers text diff, patch and hunk apply.

use super::*;

const MAX_TEXT_BYTES: u64 = 2 * 1024 * 1024;
const MAX_IMAGE_SIDE: u32 = 1_200;
pub(super) const DIFF_CONTEXT_LINES: usize = 3;

#[derive(Clone, Debug)]
pub(super) struct FileMeta {
    pub(super) name: String,
    pub(super) size: u64,
    pub(super) sha256: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PatchTag {
    Equal,
    Added,
    Removed,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct TextLine {
    text: String,
    terminated: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum EditOp {
    Equal(usize, usize),
    Delete(usize),
    Insert(usize),
}

#[derive(Clone, Debug)]
struct PatchLine {
    tag: PatchTag,
    left: Option<usize>,
    right: Option<usize>,
}

#[derive(Clone, Debug)]
pub(super) struct RawHunk {
    pub(super) left_start: usize,
    pub(super) left_count: usize,
    pub(super) right_start: usize,
    pub(super) right_count: usize,
    pub(super) left_block: Vec<String>,
    pub(super) right_block: Vec<String>,
    side: DiffSide,
    line: usize,
}

/// One contiguous block of non-equal lines. `left_start`/`right_start` are
/// 0-based line positions in the left and right files; `annotation` is the
/// target line under which the copy buttons are drawn.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Hunk {
    pub(super) left_start: usize,
    pub(super) left_count: usize,
    pub(super) right_start: usize,
    pub(super) right_count: usize,
    pub(super) left_block: Vec<String>,
    pub(super) right_block: Vec<String>,
    pub(super) annotation: DiffLinePosition,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum HunkDirection {
    LeftToRight,
    RightToLeft,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum ImageMode {
    SideBySide,
    Curtain,
    Diff,
}

pub(super) struct ImagePair {
    pub(super) left_img: Arc<RenderImage>,
    pub(super) right_img: Arc<RenderImage>,
    pub(super) diff_img: Arc<RenderImage>,
    pub(super) left_dims: (u32, u32),
    pub(super) right_dims: (u32, u32),
    pub(super) diff_percent: f32,
}

pub(super) enum CompareBody {
    Loading,
    Closed,
    Error(String),
    Images(ImagePair),
    Text {
        files: Vec<DiffFile>,
        hunks: Vec<Hunk>,
        added: usize,
        removed: usize,
    },
    Binary,
}

pub(super) struct CompareResult {
    pub(super) left: FileMeta,
    pub(super) right: FileMeta,
    pub(super) identical: bool,
    pub(super) body: CompareBody,
}

fn is_image_ext(path: &Path) -> bool {
    let Some(ext) = path.extension().and_then(|e| e.to_str()) else {
        return false;
    };
    matches!(
        ext.to_ascii_lowercase().as_str(),
        "png" | "jpg" | "jpeg" | "webp" | "gif" | "bmp" | "ico" | "tif" | "tiff" | "tga" | "qoi" | "pnm" | "svg"
            | "jxl" | "avif" | "heic" | "heif" | "jp2"
    )
}

fn read_meta(path: &Path) -> Result<FileMeta, String> {
    #[cfg(windows)]
    if folderfox_win::syncroots::is_placeholder_path(path) {
        return Err(tr("Файл хранится только в облаке: сначала загрузите его на диск").into());
    }
    let meta = std::fs::metadata(path).map_err(|e| format!("{}: {e}", path.display()))?;
    if !meta.is_file() {
        return Err(format!("{}: {}", path.display(), tr("не является файлом")));
    }
    let sha256 = sha256_hex(path).ok();
    Ok(FileMeta {
        name: crate::fs::display_name(path),
        size: meta.len(),
        sha256,
    })
}

fn sha256_hex(path: &Path) -> std::io::Result<String> {
    use sha2::Digest as _;
    use std::io::Read as _;
    let mut f = std::fs::File::open(path)?;
    let mut hasher = sha2::Sha256::new();
    let mut buf = [0u8; 64 * 1024];
    loop {
        let n = f.read(&mut buf)?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    let digest = hasher.finalize();
    let mut out = String::with_capacity(64);
    for b in digest {
        use std::fmt::Write as _;
        let _ = write!(out, "{b:02x}");
    }
    Ok(out)
}

pub(super) fn sha256_bytes(bytes: &[u8]) -> String {
    use sha2::Digest as _;
    let digest = sha2::Sha256::digest(bytes);
    let mut out = String::with_capacity(64);
    for b in digest {
        use std::fmt::Write as _;
        let _ = write!(out, "{b:02x}");
    }
    out
}

fn decode_image_rgba(path: &Path) -> Result<(image::RgbaImage, (u32, u32)), String> {
    crate::photo_codecs::register();
    if path.extension().and_then(|e| e.to_str()).is_some_and(|e| e.eq_ignore_ascii_case("svg")) {
        let rgba = crate::viewers::svg::picture(path, MAX_IMAGE_SIDE)?;
        let dims = (rgba.width(), rgba.height());
        return Ok((rgba, dims));
    }
    if crate::preview::is_modern_photo_ext(path) || crate::photo_codecs::is_modern_photo_file(path) {
        match crate::preview_client::decode_photo(path, 2048, 0) {
            Ok((w, h, mut px, info)) => {
                let expected = usize::try_from(w)
                    .ok()
                    .and_then(|w| w.checked_mul(h as usize))
                    .and_then(|n| n.checked_mul(4));
                if expected != Some(px.len()) {
                    return Err(tr("файл повреждён или не поддерживается").to_string());
                }
                for p in px.as_chunks_mut::<4>().0 {
                    p.swap(0, 2); // worker BGRA -> RGBA
                }
                let img = image::RgbaImage::from_raw(w, h, px)
                    .ok_or_else(|| tr("файл повреждён или не поддерживается").to_string())?;
                let orig = info
                    .iter()
                    .find_map(|(_, value)| {
                        let (w, h) = value.split_once('×')?;
                        Some((w.trim().parse().ok()?, h.trim().parse().ok()?))
                    })
                    .unwrap_or((w, h));
                let rgba = resize_rgba(img, orig);
                return Ok((rgba, orig));
            }
            Err(crate::preview_client::WorkerError::Unavailable) => {}
            Err(e) => return Err(e.to_string()),
        }
    }
    let (dyn_img, _) = crate::viewers::util::decode_image_path(path)?;
    let orig = (dyn_img.width(), dyn_img.height());
    let resized = resize_dynamic(dyn_img, orig);
    Ok((resized.to_rgba8(), orig))
}

fn resize_dynamic(img: image::DynamicImage, orig: (u32, u32)) -> image::DynamicImage {
    if orig.0 > MAX_IMAGE_SIDE || orig.1 > MAX_IMAGE_SIDE {
        img.resize(MAX_IMAGE_SIDE, MAX_IMAGE_SIDE, image::imageops::FilterType::Triangle)
    } else {
        img
    }
}

fn resize_rgba(img: image::RgbaImage, orig: (u32, u32)) -> image::RgbaImage {
    if orig.0 > MAX_IMAGE_SIDE || orig.1 > MAX_IMAGE_SIDE {
        image::DynamicImage::ImageRgba8(img)
            .resize(MAX_IMAGE_SIDE, MAX_IMAGE_SIDE, image::imageops::FilterType::Triangle)
            .to_rgba8()
    } else {
        img
    }
}

pub(super) fn build_pixel_diff(left: &image::RgbaImage, right: &image::RgbaImage) -> (image::RgbaImage, f32) {
    let w = left.width().max(right.width()).max(1);
    let h = left.height().max(right.height()).max(1);
    let mut out = image::RgbaImage::new(w, h);
    let mut diff_count = 0u64;
    let total = u64::from(w) * u64::from(h);
    for y in 0..h {
        for x in 0..w {
            let lp = if x < left.width() && y < left.height() { Some(*left.get_pixel(x, y)) } else { None };
            let rp = if x < right.width() && y < right.height() { Some(*right.get_pixel(x, y)) } else { None };
            let px = match (lp, rp) {
                (Some(a), Some(b)) => {
                    let dr = a[0].abs_diff(b[0]);
                    let dg = a[1].abs_diff(b[1]);
                    let db = a[2].abs_diff(b[2]);
                    let da = a[3].abs_diff(b[3]);
                    let d = dr.max(dg).max(db).max(da);
                    if d <= 2 {
                        let luma = ((u16::from(a[0]) * 30 + u16::from(a[1]) * 59 + u16::from(a[2]) * 11) / 100) as u8;
                        let dim = luma / 3;
                        image::Rgba([dim, dim, dim, 255])
                    } else {
                        diff_count += 1;
                        let intensity = d.saturating_mul(2).max(150);
                        image::Rgba([229, 113u8.min(255u8.saturating_sub(intensity / 3)), 74, 255])
                    }
                }
                _ => {
                    diff_count += 1;
                    image::Rgba([229, 90, 74, 255])
                }
            };
            out.put_pixel(x, y, px);
        }
    }
    let pct = if total == 0 { 0.0 } else { (diff_count as f64 * 100.0 / total as f64) as f32 };
    (out, pct)
}

/// Splits text into lines with their content (`\r` and `\n` stripped) and
/// whether each line ended with a newline. Like `str::lines`, CRLF and LF
/// produce the same content.
fn split_text_lines(text: &str) -> Vec<TextLine> {
    let mut out = Vec::new();
    for raw in text.split_inclusive('\n') {
        if let Some(rest) = raw.strip_suffix('\n') {
            let line = rest.strip_suffix('\r').unwrap_or(rest);
            out.push(TextLine { text: line.to_string(), terminated: true });
        } else {
            out.push(TextLine { text: raw.to_string(), terminated: false });
        }
    }
    out
}

/// Largest input the Myers diff is attempted on; bigger comparisons use the
/// linear-time block diff instead of risking a quadratic hang.
const MYERS_MAX_LINES: usize = 20_000;
/// Largest edit distance the Myers diff may explore before falling back.
const MYERS_MAX_D: usize = 32_000;

/// Fast fallback diff: equal prefix/suffix, one delete/insert block in between.
fn block_edits(old: &[TextLine], new: &[TextLine]) -> Vec<EditOp> {
    let limit = old.len().min(new.len());
    let mut prefix = 0;
    while prefix < limit && old[prefix] == new[prefix] {
        prefix += 1;
    }
    let mut suffix = 0;
    while suffix < limit - prefix
        && old[old.len() - 1 - suffix] == new[new.len() - 1 - suffix]
    {
        suffix += 1;
    }
    let mut out = Vec::with_capacity(old.len() + new.len());
    for i in 0..prefix {
        out.push(EditOp::Equal(i, i));
    }
    for i in prefix..old.len() - suffix {
        out.push(EditOp::Delete(i));
    }
    for j in prefix..new.len() - suffix {
        out.push(EditOp::Insert(j));
    }
    for k in 0..suffix {
        out.push(EditOp::Equal(old.len() - suffix + k, new.len() - suffix + k));
    }
    out
}

/// Maps a line range of an edit script through Myers' linear-space
/// divide-and-conquer algorithm. Indices are absolute line numbers in `old`
/// and `new`.
fn line_edits(old: &[TextLine], new: &[TextLine]) -> Vec<EditOp> {
    if old.len().max(new.len()) > MYERS_MAX_LINES {
        return block_edits(old, new);
    }
    let max = old.len() + new.len() + 2;
    let mut vf = vec![0usize; 2 * max + 1];
    let mut vb = vec![0usize; 2 * max + 1];
    let mut out = Vec::with_capacity(old.len() + new.len());
    let off = max as isize;
    let mut budget = MYERS_MAX_D;
    if !conquer(
        &mut out,
        old,
        0..old.len(),
        new,
        0..new.len(),
        &mut vf,
        &mut vb,
        off,
        &mut budget,
    ) {
        return block_edits(old, new);
    }
    out
}

fn common_prefix_len(old: &[TextLine], or: Range<usize>, new: &[TextLine], nr: Range<usize>) -> usize {
    let limit = or.len().min(nr.len());
    let mut n = 0;
    while n < limit && old[or.start + n] == new[nr.start + n] {
        n += 1;
    }
    n
}

fn common_suffix_len(old: &[TextLine], or: Range<usize>, new: &[TextLine], nr: Range<usize>) -> usize {
    let limit = or.len().min(nr.len());
    let mut n = 0;
    while n < limit && old[or.end - 1 - n] == new[nr.end - 1 - n] {
        n += 1;
    }
    n
}

fn find_middle_snake(
    old: &[TextLine],
    or: &Range<usize>,
    new: &[TextLine],
    nr: &Range<usize>,
    vf: &mut [usize],
    vb: &mut [usize],
    off: isize,
    budget: &mut usize,
) -> Option<(usize, usize)> {
    let n = or.len();
    let m = nr.len();
    let delta = n as isize - m as isize;
    let odd = delta % 2 != 0;
    vf[(off + 1) as usize] = 0;
    vb[(off + 1) as usize] = 0;
    let full_d_max = (n + m + 1) / 2 + 1;
    let d_max = full_d_max.min(*budget);
    for d in 0..=d_max as isize {
        for k in (-d..=d).rev().step_by(2) {
            let kidx = (off + k) as usize;
            let mut x = if k == -d || (k != d && vf[(off + k - 1) as usize] < vf[(off + k + 1) as usize]) {
                vf[(off + k + 1) as usize]
            } else {
                vf[(off + k - 1) as usize] + 1
            };
            let x0 = x;
            let mut y = (x as isize - k) as usize;
            let y0 = y;
            while x < n && y < m && old[or.start + x] == new[nr.start + y] {
                x += 1;
                y += 1;
            }
            vf[kidx] = x;
            if odd && (k - delta).abs() <= d - 1 && vf[kidx] + vb[(off + (delta - k)) as usize] >= n {
                *budget = budget.saturating_sub(d as usize);
                return Some((x0 + or.start, y0 + nr.start));
            }
        }
        for k in (-d..=d).rev().step_by(2) {
            let kidx = (off + k) as usize;
            let mut x = if k == -d || (k != d && vb[(off + k - 1) as usize] < vb[(off + k + 1) as usize]) {
                vb[(off + k + 1) as usize]
            } else {
                vb[(off + k - 1) as usize] + 1
            };
            let mut y = (x as isize - k) as usize;
            if x < n && y < m {
                while x < n && y < m && old[or.end - 1 - x] == new[nr.end - 1 - y] {
                    x += 1;
                    y += 1;
                }
            }
            vb[kidx] = x;
            if !odd && (k - delta).abs() <= d && vb[kidx] + vf[(off + (delta - k)) as usize] >= n {
                *budget = budget.saturating_sub(d as usize);
                return Some((or.end - x, nr.end - y));
            }
        }
    }
    if d_max < full_d_max {
        return None;
    }
    Some((or.start, nr.start))
}

fn conquer(
    out: &mut Vec<EditOp>,
    old: &[TextLine],
    mut or: Range<usize>,
    new: &[TextLine],
    mut nr: Range<usize>,
    vf: &mut [usize],
    vb: &mut [usize],
    off: isize,
    budget: &mut usize,
) -> bool {
    let prefix = common_prefix_len(old, or.clone(), new, nr.clone());
    for k in 0..prefix {
        out.push(EditOp::Equal(or.start + k, nr.start + k));
    }
    or.start += prefix;
    nr.start += prefix;

    let suffix = common_suffix_len(old, or.clone(), new, nr.clone());
    or.end -= suffix;
    nr.end -= suffix;

    if or.is_empty() && nr.is_empty() {
        // Nothing left between the equal prefix and suffix.
    } else if nr.is_empty() {
        for i in or.clone() {
            out.push(EditOp::Delete(i));
        }
    } else if or.is_empty() {
        for j in nr.clone() {
            out.push(EditOp::Insert(j));
        }
    } else {
        let Some((x, y)) = find_middle_snake(old, &or, new, &nr, vf, vb, off, budget) else {
            return false;
        };
        if (x == or.start && y == nr.start) || (x == or.end && y == nr.end) {
            for i in or.clone() {
                out.push(EditOp::Delete(i));
            }
            for j in nr.clone() {
                out.push(EditOp::Insert(j));
            }
        } else {
            if !conquer(out, old, or.start..x, new, nr.start..y, vf, vb, off, budget) {
                return false;
            }
            if !conquer(out, old, x..or.end, new, y..nr.end, vf, vb, off, budget) {
                return false;
            }
        }
    }

    for k in 0..suffix {
        out.push(EditOp::Equal(or.end + k, nr.end + k));
    }
    true
}

fn patch_lines_from_edits(old: &[TextLine], new: &[TextLine], edits: &[EditOp]) -> (Vec<PatchLine>, Vec<RawHunk>) {
    let mut lines = Vec::with_capacity(old.len() + new.len());
    let mut hunks = Vec::new();
    let (mut left_pos, mut right_pos) = (0usize, 0usize);
    let mut i = 0;
    while i < edits.len() {
        match edits[i] {
            EditOp::Equal(l, r) => {
                lines.push(PatchLine {
                    tag: PatchTag::Equal,
                    left: Some(l),
                    right: Some(r),
                });
                left_pos = l + 1;
                right_pos = r + 1;
                i += 1;
            }
            _ => {
                let (left_start, right_start) = (left_pos, right_pos);
                let (mut dels, mut ins) = (Vec::new(), Vec::new());
                while i < edits.len() {
                    match edits[i] {
                        EditOp::Equal(..) => break,
                        EditOp::Delete(l) => {
                            dels.push(l);
                            left_pos = l + 1;
                        }
                        EditOp::Insert(r) => {
                            ins.push(r);
                            right_pos = r + 1;
                        }
                    }
                    i += 1;
                }
                for &l in &dels {
                    lines.push(PatchLine {
                        tag: PatchTag::Removed,
                        left: Some(l),
                        right: None,
                    });
                }
                for &r in &ins {
                    lines.push(PatchLine {
                        tag: PatchTag::Added,
                        left: None,
                        right: Some(r),
                    });
                }
                let left_block = dels.iter().map(|&l| old[l].text.clone()).collect();
                let right_block = ins.iter().map(|&r| new[r].text.clone()).collect();
                let (side, line) = if !ins.is_empty() {
                    (DiffSide::Modified, right_start + ins.len())
                } else {
                    (DiffSide::Original, left_start + dels.len().max(1))
                };
                hunks.push(RawHunk {
                    left_start,
                    left_count: dels.len(),
                    right_start,
                    right_count: ins.len(),
                    left_block,
                    right_block,
                    side,
                    line,
                });
            }
        }
    }
    (lines, hunks)
}

/// Builds a unified patch with hunks of three context lines and separate
/// metadata for each contiguous changed block (used by the hunk copy action).
pub(super) fn build_patch(
    left_text: &str,
    right_text: &str,
    left_label: &str,
    right_label: &str,
) -> (String, Vec<RawHunk>, usize, usize) {
    let old = split_text_lines(left_text);
    let new = split_text_lines(right_text);
    let edits = line_edits(&old, &new);
    let (lines, raw_hunks) = patch_lines_from_edits(&old, &new, &edits);
    let added = raw_hunks.iter().map(|h| h.right_count).sum();
    let removed = raw_hunks.iter().map(|h| h.left_count).sum();

    let mut patch = format!("--- a/{left_label}\n+++ b/{right_label}\n");
    let mut ranges: Vec<(usize, usize)> = Vec::new();
    let mut i = 0;
    while i < lines.len() {
        if lines[i].tag == PatchTag::Equal {
            i += 1;
            continue;
        }
        let start = i;
        while i < lines.len() && lines[i].tag != PatchTag::Equal {
            i += 1;
        }
        let end = i;
        let mut hs = start;
        let mut context = 0;
        while hs > 0 && lines[hs - 1].tag == PatchTag::Equal && context < DIFF_CONTEXT_LINES {
            hs -= 1;
            context += 1;
        }
        let mut he = end;
        context = 0;
        while he < lines.len() && lines[he].tag == PatchTag::Equal && context < DIFF_CONTEXT_LINES {
            he += 1;
            context += 1;
        }
        if let Some(last) = ranges.last_mut()
            && hs <= last.1
        {
            last.1 = last.1.max(he);
        } else {
            ranges.push((hs, he));
        }
    }

    let mut cursor = 0usize;
    let (mut old_seen, mut new_seen) = (0usize, 0usize);
    for &(start, end) in &ranges {
        while cursor < start {
            match lines[cursor].tag {
                PatchTag::Added => {}
                PatchTag::Removed => old_seen += 1,
                PatchTag::Equal => {
                    old_seen += 1;
                    new_seen += 1;
                }
            }
            cursor += 1;
        }
        let (old_before, new_before) = (old_seen, new_seen);
        let mut old_count = 0usize;
        let mut new_count = 0usize;
        for line in &lines[start..end] {
            match line.tag {
                PatchTag::Added => new_count += 1,
                PatchTag::Removed => old_count += 1,
                PatchTag::Equal => {
                    old_count += 1;
                    new_count += 1;
                }
            }
        }
        let old_start = if old_count == 0 { old_before } else { old_before + 1 };
        let new_start = if new_count == 0 { new_before } else { new_before + 1 };
        patch.push_str(&format!("@@ -{old_start},{old_count} +{new_start},{new_count} @@\n"));
        for line in &lines[start..end] {
            let (tag, text, terminated) = match line.tag {
                PatchTag::Equal | PatchTag::Removed => {
                    let l = line.left.expect("non-added patch line has a left index");
                    (line.tag, old[l].text.as_str(), old[l].terminated)
                }
                PatchTag::Added => {
                    let r = line.right.expect("added patch line has a right index");
                    (line.tag, new[r].text.as_str(), new[r].terminated)
                }
            };
            patch.push(match tag {
                PatchTag::Equal => ' ',
                PatchTag::Removed => '-',
                PatchTag::Added => '+',
            });
            patch.push_str(text);
            patch.push('\n');
            if !terminated {
                patch.push_str("\\ No newline at end of file\n");
            }
        }
    }
    (patch, raw_hunks, added, removed)
}

/// Replaces characters that would break a unified-diff header line while
/// keeping the file name and extension used for language detection.
fn patch_label(name: &str, fallback: &str) -> String {
    let cleaned: String = name
        .chars()
        .map(|c| match c {
            '\n' | '\r' | '\t' | '\0' | '"' => '_',
            other => other,
        })
        .collect();
    if cleaned.is_empty() { fallback.to_string() } else { cleaned }
}

/// Parses the text comparison into diff-component files and hunk metadata.
pub(super) fn parse_text_diff(
    left_text: &str,
    right_text: &str,
    left_label: &str,
    right_label: &str,
) -> Result<(Vec<DiffFile>, Vec<Hunk>, usize, usize), String> {
    let (patch, raw_hunks, added, removed) = build_patch(left_text, right_text, left_label, right_label);
    if raw_hunks.is_empty() {
        return Ok((Vec::new(), Vec::new(), 0, 0));
    }
    let files = DiffFile::parse_with(&patch, DiffParseOptions::default()).map_err(|e| e.to_string())?;
    let path = files
        .first()
        .map(|file| file.path().clone())
        .unwrap_or_else(|| right_label.to_string().into());
    let hunks = raw_hunks
        .into_iter()
        .map(|raw| Hunk {
            left_start: raw.left_start,
            left_count: raw.left_count,
            right_start: raw.right_start,
            right_count: raw.right_count,
            left_block: raw.left_block,
            right_block: raw.right_block,
            annotation: DiffLinePosition::new(path.clone(), raw.side, raw.line),
        })
        .collect();
    Ok((files, hunks, added, removed))
}

/// Line ending used by the target file (first newline decides).
fn detect_eol(text: &str) -> &'static str {
    match text.find('\n') {
        Some(i) if i > 0 && text.as_bytes()[i - 1] == b'\r' => "\r\n",
        _ => "\n",
    }
}

/// Replaces target lines `target_start..target_start + target_count` with
/// `replacement` (lines without endings), keeping the target file's line
/// endings and trailing-newline state. `None` if the range is out of bounds.
pub(super) fn apply_hunk_to_target(
    target_text: &str,
    target_start: usize,
    target_count: usize,
    replacement: &[&str],
) -> Option<String> {
    let target_lines: Vec<&str> = target_text.lines().collect();
    let end = target_start.checked_add(target_count)?;
    if end > target_lines.len() {
        return None;
    }
    let trailing_newline = target_text.ends_with('\n');
    let eol = detect_eol(target_text);
    let mut new_lines: Vec<&str> =
        Vec::with_capacity(target_lines.len() - target_count + replacement.len());
    new_lines.extend_from_slice(&target_lines[..target_start]);
    new_lines.extend_from_slice(replacement);
    new_lines.extend_from_slice(&target_lines[end..]);
    if new_lines.is_empty() {
        return Some(String::new());
    }
    let mut out = new_lines.join(eol);
    if trailing_newline {
        out.push_str(eol);
    }
    Some(out)
}

/// Applies one hunk by copying the left block into the right file.
pub(super) fn apply_hunk_left_to_right(left_text: &str, right_text: &str, hunk: &Hunk) -> Option<String> {
    let left_lines: Vec<&str> = left_text.lines().collect();
    let end = hunk.left_start.checked_add(hunk.left_count)?;
    let block = left_lines.get(hunk.left_start..end)?;
    apply_hunk_to_target(right_text, hunk.right_start, hunk.right_count, block)
}

/// Applies one hunk by copying the right block into the left file.
pub(super) fn apply_hunk_right_to_left(left_text: &str, right_text: &str, hunk: &Hunk) -> Option<String> {
    let right_lines: Vec<&str> = right_text.lines().collect();
    let end = hunk.right_start.checked_add(hunk.right_count)?;
    let block = right_lines.get(hunk.right_start..end)?;
    apply_hunk_to_target(left_text, hunk.left_start, hunk.left_count, block)
}

static TMP_SEQ: AtomicU64 = AtomicU64::new(0);

fn read_text_for_hunk(path: &Path) -> Result<String, String> {
    let meta = std::fs::metadata(path)
        .map_err(|e| trf("Не удалось прочитать файл {}: {}", &[&path.display(), &crate::i18n::say(&e)]))?;
    if meta.len() > MAX_TEXT_BYTES {
        return Err(trf("{}: файл слишком большой для текстового сравнения", &[&path.display()]));
    }
    let bytes = std::fs::read(path)
        .map_err(|e| trf("Не удалось прочитать файл {}: {}", &[&path.display(), &crate::i18n::say(&e)]))?;
    if bytes.iter().take(8192).any(|&b| b == 0) {
        return Err(trf("{}: файл больше не является текстом", &[&path.display()]));
    }
    String::from_utf8(bytes).map_err(|_| trf("{}: файл больше не является текстом", &[&path.display()]))
}

/// Creates a sibling backup of `target` (preferring a hard link, falling back
/// to an exclusive `create_new` copy on filesystems without hard links) so the
/// previous version can be sent to Trash after an atomic replace without ever
/// leaving `target` absent on disk. Fails before overwriting `target` if the
/// backup cannot be created.
fn backup_existing(target: &Path, dir: &Path) -> std::io::Result<Option<PathBuf>> {
    match std::fs::symlink_metadata(target) {
        Ok(_) => {}
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e),
    }
    for _ in 0..1000 {
        let seq = TMP_SEQ.fetch_add(1, Ordering::Relaxed);
        let backup = dir.join(format!(".folderfox-old-{}-{seq}.tmp", std::process::id()));
        match std::fs::hard_link(target, &backup) {
            Ok(()) => return Ok(Some(backup)),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(_) => {
                use std::io::Write as _;
                let mut opts = std::fs::OpenOptions::new();
                opts.write(true).create_new(true);
                #[cfg(unix)]
                {
                    use std::os::unix::fs::OpenOptionsExt as _;
                    opts.custom_flags(libc::O_NOFOLLOW);
                }
                let mut dst = match opts.open(&backup) {
                    Ok(f) => f,
                    Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
                    Err(e) => return Err(e),
                };
                let copy_res = std::fs::File::open(target)
                    .and_then(|mut src| std::io::copy(&mut src, &mut dst))
                    .and_then(|_| dst.flush())
                    .and_then(|()| dst.sync_all());
                drop(dst);
                if let Err(e) = copy_res {
                    let _ = std::fs::remove_file(&backup);
                    return Err(e);
                }
                if let Ok(meta) = std::fs::metadata(target) {
                    let _ = std::fs::set_permissions(&backup, meta.permissions());
                }
                return Ok(Some(backup));
            }
        }
    }
    Err(std::io::Error::new(std::io::ErrorKind::AlreadyExists, "no free backup file"))
}

fn write_text_atomic(target: &Path, text: &str) -> std::io::Result<()> {
    if target.is_symlink() {
        return Err(std::io::Error::new(std::io::ErrorKind::InvalidInput, "cannot replace a symbolic link"));
    }
    let dir = target.parent().filter(|p| !p.as_os_str().is_empty()).unwrap_or_else(|| Path::new("."));
    #[cfg(windows)]
    {
        let backup = backup_existing(target, dir)?;
        if let Err(e) = crate::util::write_bytes_atomic(target, text.as_bytes(), false) {
            if let Some(backup) = backup {
                let _ = std::fs::remove_file(&backup);
            }
            return Err(e);
        }
        if let Some(backup) = backup {
            let _ = crate::ops::trash_paths(std::slice::from_ref(&backup));
        }
        Ok(())
    }
    #[cfg(not(windows))]
    {
        use std::io::Write as _;
        let mut created = None;
        for _ in 0..1000 {
            let seq = TMP_SEQ.fetch_add(1, Ordering::Relaxed);
            let tmp = dir.join(format!(".folderfox-hunk-{}-{seq}.tmp", std::process::id()));
            let mut opts = std::fs::OpenOptions::new();
            opts.write(true).create_new(true);
            #[cfg(unix)]
            {
                use std::os::unix::fs::OpenOptionsExt as _;
                opts.custom_flags(libc::O_NOFOLLOW);
            }
            match opts.open(&tmp) {
                Ok(f) => {
                    created = Some((f, tmp));
                    break;
                }
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
                Err(e) => return Err(e),
            }
        }
        let (mut file, tmp) = created
            .ok_or_else(|| std::io::Error::new(std::io::ErrorKind::AlreadyExists, "no free temp file"))?;
        let write_res = file
            .write_all(text.as_bytes())
            .and_then(|()| file.flush())
            .and_then(|()| file.sync_all());
        drop(file);
        if let Err(e) = write_res {
            let _ = std::fs::remove_file(&tmp);
            return Err(e);
        }
        if let Ok(meta) = std::fs::metadata(target) {
            let _ = std::fs::set_permissions(&tmp, meta.permissions());
        }
        let backup = match backup_existing(target, dir) {
            Ok(b) => b,
            Err(e) => {
                let _ = std::fs::remove_file(&tmp);
                return Err(e);
            }
        };
        if let Err(e) = std::fs::rename(&tmp, target) {
            let _ = std::fs::remove_file(&tmp);
            if let Some(backup) = backup {
                let _ = std::fs::remove_file(&backup);
            }
            return Err(e);
        }
        if let Some(backup) = backup {
            let _ = crate::ops::trash_paths(std::slice::from_ref(&backup));
        }
        Ok(())
    }
}

/// Expected lines and content hashes of the diff snapshot a hunk was computed
/// from, used to detect files changed before a merge is applied.
#[derive(Clone, Debug)]
pub(super) struct HunkExpect {
    pub(super) left_sha256: Option<String>,
    pub(super) right_sha256: Option<String>,
    pub(super) left_block: Vec<String>,
    pub(super) right_block: Vec<String>,
}

fn lines_match(text: &str, start: usize, expected: &[String]) -> bool {
    let lines: Vec<&str> = text.lines().collect();
    let Some(end) = start.checked_add(expected.len()) else { return false };
    if end > lines.len() {
        return false;
    }
    lines[start..end].iter().zip(expected).all(|(line, want)| *line == want.as_str())
}

pub(super) fn copy_hunk_to_file(
    left_path: &Path,
    right_path: &Path,
    hunk: &Hunk,
    direction: HunkDirection,
    expect: &HunkExpect,
) -> Result<(), String> {
    let _activity = crate::ops::acquire_activity();
    let stale = || tr("Файл изменился во время сравнения").to_string();
    let (source_path, target_path) = match direction {
        HunkDirection::LeftToRight => (left_path, right_path),
        HunkDirection::RightToLeft => (right_path, left_path),
    };
    let source_text = read_text_for_hunk(source_path)?;
    let target_text = read_text_for_hunk(target_path)?;
    let (left_text, right_text) = match direction {
        HunkDirection::LeftToRight => (&source_text, &target_text),
        HunkDirection::RightToLeft => (&target_text, &source_text),
    };
    if let Some(want) = &expect.left_sha256
        && sha256_bytes(left_text.as_bytes()) != *want
    {
        return Err(stale());
    }
    if let Some(want) = &expect.right_sha256
        && sha256_bytes(right_text.as_bytes()) != *want
    {
        return Err(stale());
    }
    if !lines_match(left_text, hunk.left_start, &expect.left_block)
        || !lines_match(right_text, hunk.right_start, &expect.right_block)
    {
        return Err(stale());
    }
    let updated = match direction {
        HunkDirection::LeftToRight => apply_hunk_left_to_right(&source_text, &target_text, hunk),
        HunkDirection::RightToLeft => apply_hunk_right_to_left(&target_text, &source_text, hunk),
    }
    .ok_or_else(stale)?;
    write_text_atomic(target_path, &updated).map_err(|e| {
        trf(
            "Не удалось записать файл {}: {}",
            &[&target_path.display(), &crate::i18n::say(&e)],
        )
    })?;
    if let Some(parent) = target_path.parent().filter(|p| !p.as_os_str().is_empty()) {
        crate::ops::note_changed_dirs(vec![parent.to_path_buf()]);
    }
    Ok(())
}

fn try_read_utf8(path: &Path, size: u64) -> Option<String> {
    if size > MAX_TEXT_BYTES {
        return None;
    }
    let bytes = std::fs::read(path).ok()?;
    if bytes.iter().take(8192).any(|&b| b == 0) {
        return None;
    }
    String::from_utf8(bytes).ok()
}

pub(super) fn run_compare(left_path: &Path, right_path: &Path) -> CompareResult {
    let left = match read_meta(left_path) {
        Ok(m) => m,
        Err(e) => {
            return CompareResult {
                left: FileMeta { name: crate::fs::display_name(left_path), size: 0, sha256: None },
                right: FileMeta { name: crate::fs::display_name(right_path), size: 0, sha256: None },
                identical: false,
                body: CompareBody::Error(e),
            };
        }
    };
    let right = match read_meta(right_path) {
        Ok(m) => m,
        Err(e) => {
            return CompareResult {
                left,
                right: FileMeta { name: crate::fs::display_name(right_path), size: 0, sha256: None },
                identical: false,
                body: CompareBody::Error(e),
            };
        }
    };
    let identical = left.size == right.size
        && left.sha256.is_some()
        && left.sha256 == right.sha256;

    if is_image_ext(left_path) && is_image_ext(right_path)
        && let (Ok((l_rgba, left_dims)), Ok((r_rgba, right_dims))) =
            (decode_image_rgba(left_path), decode_image_rgba(right_path))
    {
        let (diff_rgba, diff_percent) = build_pixel_diff(&l_rgba, &r_rgba);
        return CompareResult {
            left,
            right,
            identical,
            body: CompareBody::Images(ImagePair {
                left_img: rgba_to_render_image(l_rgba),
                right_img: rgba_to_render_image(r_rgba),
                diff_img: rgba_to_render_image(diff_rgba),
                left_dims,
                right_dims,
                diff_percent,
            }),
        };
    }

    if let (Some(lt), Some(rt)) = (try_read_utf8(left_path, left.size), try_read_utf8(right_path, right.size)) {
        let left_label = patch_label(&left.name, "left");
        let right_label = patch_label(&right.name, "right");
        let (files, hunks, added, removed) =
            match parse_text_diff(&lt, &rt, &left_label, &right_label) {
                Ok(found) => found,
                Err(e) => return CompareResult { left, right, identical: false, body: CompareBody::Error(e) },
            };
        return CompareResult {
            left,
            right,
            identical,
            body: CompareBody::Text { files, hunks, added, removed },
        };
    }

    CompareResult { left, right, identical, body: CompareBody::Binary }
}
