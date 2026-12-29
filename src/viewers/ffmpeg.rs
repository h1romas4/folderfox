//! A video frame through an installed `ffmpeg` (optional: no ffmpeg on PATH
//! means no frame). Runs the tools without a shell, with a time limit.

use std::io::Read as _;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use super::{Bgra, rgba_to_bgra};

const TIMEOUT: Duration = Duration::from_secs(15);
/// Frames bigger than this (PNG bytes) are not decoded.
const MAX_OUTPUT: u64 = 64 * 1024 * 1024;

/// `name` (`.exe` on Windows) in `PATH`.
pub(crate) fn find_tool(name: &str) -> Option<PathBuf> {
    crate::util::find_executable(name)
}

/// Runs `cmd` with stdout captured (at most `limit` bytes) and no window.
/// `None` when it cannot start, times out (the process is killed) or fails.
pub(crate) fn run_captured(cmd: &mut Command, timeout: Duration, limit: u64) -> Option<Vec<u8>> {
    cmd.stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::null());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt as _;
        cmd.creation_flags(0x0800_0000);
    }
    let mut child = cmd.spawn().ok()?;
    let mut out = child.stdout.take()?;
    let reader = std::thread::spawn(move || {
        let mut buf = Vec::new();
        let _ = (&mut out).take(limit).read_to_end(&mut buf);
        // Drain the rest so the child never blocks on a full pipe.
        let _ = std::io::copy(&mut out, &mut std::io::sink());
        buf
    });
    let start = Instant::now();
    let ok = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status.success(),
            Ok(None) if start.elapsed() < timeout => std::thread::sleep(Duration::from_millis(15)),
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                // The reader thread is left to finish on its own: a grandchild
                // may still hold the pipe open.
                return None;
            }
        }
    };
    let buf = reader.join().ok()?;
    ok.then_some(buf)
}

fn duration_secs(ffprobe: &Path, path: &Path) -> Option<f64> {
    let mut cmd = Command::new(ffprobe);
    cmd.args(["-v", "error", "-show_entries", "format=duration", "-of", "csv=p=0"]).arg(path);
    let out = run_captured(&mut cmd, Duration::from_secs(10), 4096)?;
    let d: f64 = String::from_utf8_lossy(&out).trim().parse().ok()?;
    (d.is_finite() && d > 0.).then_some(d)
}

fn grab(ffmpeg: &Path, path: &Path, at: f64, side: u32) -> Option<Bgra> {
    let mut cmd = Command::new(ffmpeg);
    cmd.args(["-v", "error", "-nostdin", "-protocol_whitelist", "file,pipe", "-ss", &format!("{at:.3}"), "-i"])
        .arg(path)
        .args(["-an", "-frames:v", "1", "-vf"])
        .arg(format!("scale={side}:{side}:force_original_aspect_ratio=decrease"))
        .args(["-f", "image2pipe", "-vcodec", "png", "-"]);
    let png = run_captured(&mut cmd, TIMEOUT, MAX_OUTPUT)?;
    if png.is_empty() {
        return None;
    }
    let img = image::load_from_memory_with_format(&png, image::ImageFormat::Png).ok()?;
    Some(rgba_to_bgra(img.to_rgba8()))
}

#[cfg(any(target_os = "macos", test))]
const QL_VIDEO_EXTS: &[&str] = &["mp4", "m4v", "mov", "m2ts", "ts", "3gp"];

#[cfg(any(target_os = "macos", test))]
fn quicklook_supports_ext(path: &Path) -> bool {
    path.extension()
        .and_then(|e| e.to_str())
        .is_some_and(|ext| QL_VIDEO_EXTS.iter().any(|ok| ext.eq_ignore_ascii_case(ok)))
}

#[cfg(any(target_os = "macos", test))]
fn find_png_in_dir(dir: &Path) -> Option<PathBuf> {
    std::fs::read_dir(dir).ok()?.flatten().find_map(|entry| {
        let path = entry.path();
        let is_png = path.extension().and_then(|e| e.to_str()).is_some_and(|e| e.eq_ignore_ascii_case("png"));
        (is_png && entry.file_type().is_ok_and(|ft| ft.is_file())).then_some(path)
    })
}

#[cfg(target_os = "macos")]
fn macos_quicklook_frame(path: &Path, side: u32) -> Option<Bgra> {
    if !quicklook_supports_ext(path) {
        return None;
    }
    let dir = tempfile::tempdir().ok()?;
    let abs = std::path::absolute(path).ok()?;
    let mut cmd = Command::new("/usr/bin/qlmanage");
    cmd.arg("-t").arg("-s").arg(side.to_string()).arg("-o").arg(dir.path()).arg(&abs);
    let _ = run_captured(&mut cmd, TIMEOUT, 64 * 1024)?;
    let png_path = find_png_in_dir(dir.path())?;
    let file = std::fs::File::open(png_path).ok()?;
    let mut buf = Vec::new();
    file.take(MAX_OUTPUT).read_to_end(&mut buf).ok()?;
    if buf.is_empty() {
        return None;
    }
    let img = image::load_from_memory_with_format(&buf, image::ImageFormat::Png).ok()?;
    Some(rgba_to_bgra(img.to_rgba8()))
}

/// A frame at about 10% of the video, fitted to `side` px.
pub fn frame(path: &Path, side: u32) -> Option<Bgra> {
    let side = side.clamp(16, super::DETAIL_SIDE);
    if let Some(ffmpeg) = find_tool("ffmpeg") {
        let at = find_tool("ffprobe").and_then(|p| duration_secs(&p, path)).map(|d| d * 0.1);
        let first = at.unwrap_or(5.);
        if let Some(bgra) =
            grab(&ffmpeg, path, first, side).or_else(|| if first > 0. { grab(&ffmpeg, path, 0., side) } else { None })
        {
            return Some(bgra);
        }
    }
    #[cfg(target_os = "macos")]
    if let Some(bgra) = macos_quicklook_frame(path, side) {
        return Some(bgra);
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn missing_tool_or_file_gives_none() {
        assert!(frame(Path::new("/nonexistent/video.mp4"), 128).is_none());
    }

    #[cfg(unix)]
    #[test]
    fn run_captured_times_out_and_captures() {
        let out = run_captured(Command::new("sh").args(["-c", "printf abc"]), Duration::from_secs(5), 100).unwrap();
        assert_eq!(out, b"abc");
        let t = Instant::now();
        assert!(run_captured(Command::new("sh").args(["-c", "sleep 5"]), Duration::from_millis(200), 100).is_none());
        assert!(t.elapsed() < Duration::from_secs(3));
        assert!(run_captured(Command::new("sh").args(["-c", "exit 3"]), Duration::from_secs(5), 100).is_none());
    }

    #[test]
    fn quicklook_filters_extensions_and_discovers_png() {
        for ok in ["a.mp4", "b.M4V", "c.mov", "d.m2ts", "e.ts", "f.3gp"] {
            assert!(quicklook_supports_ext(Path::new(ok)), "{ok}");
        }
        for bad in ["a.mkv", "b.avi", "c.webm", "d.flv", "e"] {
            assert!(!quicklook_supports_ext(Path::new(bad)), "{bad}");
        }
        let dir = tempfile::tempdir().unwrap();
        assert!(find_png_in_dir(dir.path()).is_none());
        let expected = dir.path().join("clip.mp4.PNG");
        std::fs::write(&expected, b"png").unwrap();
        assert_eq!(find_png_in_dir(dir.path()), Some(expected));
    }
}
