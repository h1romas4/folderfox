//! The operating system's accent colour (0xRRGGBB), used as the default
//! accent of the interface. Read once and cached: the lookups may start
//! external programs, so they run under a short total time budget.

use std::sync::RwLock;

/// The system accent colour and, where the system names them, its own shades.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Accent {
    pub base: u32,
    /// Windows "SystemAccentColorLight2" (the accent of dark themes).
    pub light2: Option<u32>,
    /// Windows "SystemAccentColorDark1" (the accent of light themes).
    pub dark1: Option<u32>,
}

static CACHE: RwLock<Option<Option<Accent>>> = RwLock::new(None);

/// The OS accent colour as 0xRRGGBB, or `None` when the system gives none.
pub fn system_accent() -> Option<u32> {
    system_palette().map(|a| a.base)
}

/// Read once and cached until `refresh`.
pub fn system_palette() -> Option<Accent> {
    if let Some(known) = *CACHE.read().unwrap_or_else(|e| e.into_inner()) {
        return known;
    }
    let fresh = read_palette();
    *CACHE.write().unwrap_or_else(|e| e.into_inner()) = Some(fresh);
    fresh
}

/// Asks the system again (may run a program: call off the interface thread);
/// true when the answer differs from the cached one.
pub fn refresh() -> bool {
    let fresh = read_palette();
    let old = CACHE.write().unwrap_or_else(|e| e.into_inner()).replace(fresh);
    old.is_some_and(|o| o != fresh)
}

#[cfg(windows)]
fn read_palette() -> Option<Accent> {
    let shades = read_shades();
    let base = read_system_accent().or(shades.map(|s| s.0))?;
    Some(Accent { base, light2: shades.map(|s| s.1), dark1: shades.map(|s| s.2) })
}

#[cfg(not(windows))]
fn read_palette() -> Option<Accent> {
    read_system_accent().map(|base| Accent { base, light2: None, dark1: None })
}

/// `AccentPalette`: eight RGBA entries, from Light3 over the accent to Dark3.
/// Returns (accent, Light2, Dark1).
#[cfg_attr(not(windows), allow(dead_code))]
fn parse_accent_palette(data: &[u8]) -> Option<(u32, u32, u32)> {
    let at = |i: usize| {
        let c = data.get(i * 4..i * 4 + 3)?;
        Some((c[0] as u32) << 16 | (c[1] as u32) << 8 | c[2] as u32)
    };
    Some((at(3)?, at(1)?, at(4)?))
}

#[cfg(windows)]
fn read_shades() -> Option<(u32, u32, u32)> {
    use windows::Win32::Foundation::ERROR_SUCCESS;
    use windows::Win32::System::Registry::{HKEY_CURRENT_USER, RRF_RT_REG_BINARY, RegGetValueW};
    use windows::core::PCWSTR;
    let sub: Vec<u16> = "Software\\Microsoft\\Windows\\CurrentVersion\\Explorer\\Accent\0".encode_utf16().collect();
    let val: Vec<u16> = "AccentPalette\0".encode_utf16().collect();
    let mut data = [0u8; 32];
    let mut len = data.len() as u32;
    // SAFETY: `len` is the size of `data`; the strings end in 0.
    let status = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            PCWSTR(sub.as_ptr()),
            PCWSTR(val.as_ptr()),
            RRF_RT_REG_BINARY,
            None,
            Some(data.as_mut_ptr().cast()),
            Some(&mut len),
        )
    };
    (status == ERROR_SUCCESS).then(|| parse_accent_palette(&data)).flatten()
}

#[cfg(windows)]
fn read_system_accent() -> Option<u32> {
    use windows::Win32::System::Registry::{RRF_RT_REG_DWORD, RegGetValueW};
    use windows::Win32::Foundation::ERROR_SUCCESS;
    use windows::Win32::System::Registry::HKEY_CURRENT_USER;
    use windows::core::PCWSTR;

    fn dword(name: &str) -> Option<u32> {
        let sub: Vec<u16> = "Software\\Microsoft\\Windows\\DWM\0".encode_utf16().collect();
        let val: Vec<u16> = name.encode_utf16().chain(std::iter::once(0)).collect();
        let mut data = 0u32;
        let mut len = 4u32;
        let status = unsafe {
            RegGetValueW(
                HKEY_CURRENT_USER,
                PCWSTR(sub.as_ptr()),
                PCWSTR(val.as_ptr()),
                RRF_RT_REG_DWORD,
                None,
                Some((&mut data as *mut u32).cast()),
                Some(&mut len),
            )
        };
        (status == ERROR_SUCCESS).then_some(data)
    }

    dword("AccentColor").map(abgr_to_rgb).or_else(|| dword("ColorizationColor").map(argb_to_rgb))
}

#[cfg(all(unix, not(target_os = "macos")))]
fn read_system_accent() -> Option<u32> {
    use std::time::{Duration, Instant};
    // Total budget for everything below; the UI thread may wait for it once.
    let deadline = Instant::now() + Duration::from_millis(300);
    // kdeglobals can linger on other desktops (KDE apps installed); trust it
    // only in a KDE session.
    let kde = std::env::var("XDG_CURRENT_DESKTOP").is_ok_and(|d| d.to_ascii_uppercase().contains("KDE"));
    if kde && let Some(c) = kde_accent() {
        return Some(c);
    }
    if let Some(out) = run_with_deadline(
        "gdbus",
        &[
            "call",
            "--session",
            "--dest",
            "org.freedesktop.portal.Desktop",
            "--object-path",
            "/org/freedesktop/portal/desktop",
            "--method",
            "org.freedesktop.portal.Settings.ReadOne",
            "org.freedesktop.appearance",
            "accent-color",
        ],
        deadline,
    ) && let Some(c) = parse_gdbus_accent(&out)
    {
        return Some(c);
    }
    run_with_deadline("gsettings", &["get", "org.gnome.desktop.interface", "accent-color"], deadline)
        .and_then(|out| gnome_accent(&out))
}

#[cfg(target_os = "macos")]
fn read_system_accent() -> Option<u32> {
    use objc2::msg_send;
    use objc2::rc::{Retained, autoreleasepool};
    use objc2::runtime::{AnyClass, AnyObject};

    // Call via objc2 runtime so we do not rely on NSColor/NSColorSpace
    // features that are not declared in Cargo.toml.
    autoreleasepool(|_| {
        let color_cls = AnyClass::get(c"NSColor")?;
        let space_cls = AnyClass::get(c"NSColorSpace")?;
        let accent: Option<Retained<AnyObject>> =
            unsafe { msg_send![color_cls, controlAccentColor] };
        let accent = accent?;
        let srgb_space: Option<Retained<AnyObject>> =
            unsafe { msg_send![space_cls, sRGBColorSpace] };
        let srgb_space = srgb_space?;
        let srgb: Option<Retained<AnyObject>> =
            unsafe { msg_send![&*accent, colorUsingColorSpace: &*srgb_space] };
        let srgb = srgb?;
        let (mut r, mut g, mut b, mut a) = (0.0_f64, 0.0_f64, 0.0_f64, 0.0_f64);
        unsafe {
            let _: () = msg_send![
                &*srgb,
                getRed: &mut r as *mut f64,
                green: &mut g as *mut f64,
                blue: &mut b as *mut f64,
                alpha: &mut a as *mut f64,
            ];
        }
        srgb_to_rgb(r, g, b)
    })
}

#[cfg(not(any(windows, unix)))]
fn read_system_accent() -> Option<u32> {
    None
}

/// Converts finite sRGB channel values (clamped to `0.0..=1.0`) to `0xRRGGBB`.
#[cfg(any(test, target_os = "macos"))]
fn srgb_to_rgb(r: f64, g: f64, b: f64) -> Option<u32> {
    if ![r, g, b].iter().all(|c| c.is_finite()) {
        return None;
    }
    let q = |c: f64| (c.clamp(0.0, 1.0) * 255.0).round() as u32;
    Some((q(r) << 16) | (q(g) << 8) | q(b))
}

/// Whether the OS accessibility setting asks apps to reduce transparency.
#[cfg(target_os = "macos")]
pub fn reduce_transparency() -> bool {
    use objc2::msg_send;
    use objc2::rc::autoreleasepool;
    use objc2_app_kit::NSWorkspace;

    // Call via msg_send! because the NSAccessibility category is not declared
    // directly in Cargo.toml's objc2-app-kit features.
    autoreleasepool(|_| {
        let workspace = NSWorkspace::sharedWorkspace();
        unsafe { msg_send![&*workspace, accessibilityDisplayShouldReduceTransparency] }
    })
}

/// Whether the OS accessibility setting asks apps to reduce transparency.
#[cfg(not(target_os = "macos"))]
pub fn reduce_transparency() -> bool {
    false
}

/// Whether the OS accessibility setting asks apps to reduce motion.
#[cfg(target_os = "macos")]
#[allow(dead_code)]
pub fn reduce_motion() -> bool {
    use objc2::msg_send;
    use objc2::rc::autoreleasepool;
    use objc2_app_kit::NSWorkspace;

    autoreleasepool(|_| {
        let workspace = NSWorkspace::sharedWorkspace();
        unsafe { msg_send![&*workspace, accessibilityDisplayShouldReduceMotion] }
    })
}

/// Whether the OS accessibility setting asks apps to reduce motion.
#[cfg(not(target_os = "macos"))]
#[allow(dead_code)]
pub fn reduce_motion() -> bool {
    false
}

/// Whether macOS Liquid Glass (`NSGlassEffectView`) is available at runtime.
/// Compile-safe on the macOS 15 SDK and deployment target 12.0.
#[cfg(target_os = "macos")]
#[allow(dead_code)]
pub fn liquid_glass_available() -> bool {
    objc2::runtime::AnyClass::get(c"NSGlassEffectView").is_some()
}

#[cfg(all(unix, not(target_os = "macos")))]
fn kde_accent() -> Option<u32> {
    let home = std::env::var_os("XDG_CONFIG_HOME")
        .map(std::path::PathBuf::from)
        .filter(|p| p.is_absolute())
        .or_else(|| std::env::var_os("HOME").map(|h| std::path::PathBuf::from(h).join(".config")))?;
    let text = std::fs::read_to_string(home.join("kdeglobals")).ok()?;
    parse_kdeglobals(&text)
}

/// Runs `prog` (only if it is on PATH) and returns its stdout when it exits
/// successfully before `deadline`; the process is killed otherwise.
#[cfg(all(unix, not(target_os = "macos")))]
fn run_with_deadline(prog: &str, args: &[&str], deadline: std::time::Instant) -> Option<String> {
    use std::io::Read;
    use std::process::{Command, Stdio};
    let found = std::env::var_os("PATH").is_some_and(|p| std::env::split_paths(&p).any(|d| d.is_absolute() && d.join(prog).is_file()));
    if !found {
        return None;
    }
    let mut child = Command::new(prog)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .ok()?;
    loop {
        match child.try_wait() {
            Ok(Some(status)) => {
                if !status.success() {
                    return None;
                }
                let mut out = String::new();
                child.stdout.take()?.read_to_string(&mut out).ok()?;
                return Some(out);
            }
            Ok(None) if std::time::Instant::now() < deadline => std::thread::sleep(std::time::Duration::from_millis(5)),
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                return None;
            }
        }
    }
}

/// Windows `AccentColor` DWORD is 0xAABBGGRR.
#[cfg_attr(not(windows), allow(dead_code))]
fn abgr_to_rgb(v: u32) -> u32 {
    let (r, g, b) = (v & 0xff, (v >> 8) & 0xff, (v >> 16) & 0xff);
    (r << 16) | (g << 8) | b
}

/// Windows `ColorizationColor` DWORD is 0xAARRGGBB.
#[cfg_attr(not(windows), allow(dead_code))]
fn argb_to_rgb(v: u32) -> u32 {
    v & 0x00ff_ffff
}

/// `AccentColor=r,g,b` of the `[General]` section of `kdeglobals`.
#[cfg(any(test, all(unix, not(target_os = "macos"))))]
fn parse_kdeglobals(text: &str) -> Option<u32> {
    let mut in_general = false;
    for line in text.lines() {
        let line = line.trim();
        if line.starts_with('[') {
            in_general = line == "[General]";
        } else if in_general && let Some(v) = line.strip_prefix("AccentColor=") {
            let mut it = v.split(',').map(|p| p.trim().parse::<u8>());
            let (r, g, b) = (it.next()?.ok()?, it.next()?.ok()?, it.next()?.ok()?);
            return Some(((r as u32) << 16) | ((g as u32) << 8) | b as u32);
        }
    }
    None
}

/// Output of the portal call, e.g. `(<(0.2, 0.5, 0.9)>,)`. Components outside
/// 0..=1 mean "no accent set".
#[cfg(any(test, all(unix, not(target_os = "macos"))))]
fn parse_gdbus_accent(out: &str) -> Option<u32> {
    let start = out.find("((").map(|i| i + 2).or_else(|| out.rfind('(').map(|i| i + 1))?;
    let rest = &out[start..];
    let end = rest.find(')')?;
    let vals: Vec<f64> = rest[..end].split(',').map(|p| p.trim().parse::<f64>()).collect::<Result<_, _>>().ok()?;
    let [r, g, b] = vals[..] else { return None };
    if ![r, g, b].iter().all(|c| (0.0..=1.0).contains(c)) {
        return None;
    }
    let q = |c: f64| (c * 255.0).round() as u32;
    Some((q(r) << 16) | (q(g) << 8) | q(b))
}

/// `gsettings get ... accent-color` output, e.g. `'blue'`.
#[cfg(any(test, all(unix, not(target_os = "macos"))))]
fn gnome_accent(out: &str) -> Option<u32> {
    Some(match out.trim().trim_matches('\'') {
        "blue" => 0x3584e4,
        "teal" => 0x2190a4,
        "green" => 0x3a944a,
        "yellow" => 0xc88800,
        "orange" => 0xed5b00,
        "red" => 0xe62d42,
        "pink" => 0xd56199,
        "purple" => 0x9141ac,
        "slate" => 0x6f8396,
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn windows_dwords() {
        // AccentColor is ABGR: R=0x12 G=0x34 B=0x56.
        assert_eq!(abgr_to_rgb(0xff56_3412), 0x123456);
        assert_eq!(argb_to_rgb(0xc412_3456), 0x123456);
    }

    #[test]
    fn accent_palette() {
        let mut data = [0u8; 32];
        data[4..8].copy_from_slice(&[0x60, 0xcd, 0xff, 0]);
        data[12..16].copy_from_slice(&[0x00, 0x78, 0xd4, 0]);
        data[16..20].copy_from_slice(&[0x00, 0x5f, 0xb8, 0]);
        assert_eq!(parse_accent_palette(&data), Some((0x0078d4, 0x60cdff, 0x005fb8)));
        assert_eq!(parse_accent_palette(&data[..12]), None);
    }

    #[test]
    fn kdeglobals() {
        let t = "[Colors:View]\nAccentColor=1,2,3\n[General]\nname=x\nAccentColor=61, 174,233\n";
        assert_eq!(parse_kdeglobals(t), Some(0x3daee9));
        assert_eq!(parse_kdeglobals("[General]\nAccentColor=300,0,0\n"), None);
        assert_eq!(parse_kdeglobals("[General]\nname=x\n"), None);
    }

    #[test]
    fn gdbus() {
        assert_eq!(parse_gdbus_accent("(<(1.0, 0.0, 0.5)>,)\n"), Some(0xff0080));
        assert_eq!(parse_gdbus_accent("(<(-1.0, -1.0, -1.0)>,)"), None);
        assert_eq!(parse_gdbus_accent("garbage"), None);
    }

    #[test]
    fn gnome_names() {
        assert_eq!(gnome_accent("'teal'\n"), Some(0x2190a4));
        assert_eq!(gnome_accent("'unknown'"), None);
    }

    #[test]
    fn macos_srgb_conversion() {
        assert_eq!(srgb_to_rgb(1.0, 0.0, 0.5), Some(0xff0080));
        assert_eq!(srgb_to_rgb(-0.2, 0.5, 1.4), Some(0x0080ff));
        assert_eq!(srgb_to_rgb(f64::NAN, 0.0, 0.0), None);
        assert_eq!(srgb_to_rgb(0.0, f64::INFINITY, 0.0), None);
    }

    #[test]
    fn accessibility_defaults_on_non_macos() {
        #[cfg(not(target_os = "macos"))]
        {
            assert!(!reduce_transparency());
            assert!(!reduce_motion());
        }
    }
}
