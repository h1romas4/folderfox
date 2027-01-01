//! Values of the Fluent / Windows 11 look that apply while a WinUI preset is
//! selected. Metrics follow the MIT-licensed WinUI theme resources.

use super::tokens::contrast_ratio;

/// NavigationView item height on the left pane.
pub const NAV_ITEM_HEIGHT: f32 = 36.;
/// ControlCornerRadius and OverlayCornerRadius.
pub const CONTROL_RADIUS: f32 = 4.;
pub const OVERLAY_RADIUS: f32 = 8.;
/// ContentDialogPadding.
pub const DIALOG_PADDING: f32 = 24.;
/// Smoke layer behind dialogs, black at this opacity in both themes.
pub const SMOKE_ALPHA: f32 = 0x4d as f32 / 255.;
/// Control animation durations in milliseconds.
pub const FASTER_MS: u64 = 83;
pub const FAST_MS: u64 = 167;
pub const NORMAL_MS: u64 = 250;

fn mix(a: u32, b: u32, t: f32) -> u32 {
    let channel = |shift: u32| {
        let (x, y) = (((a >> shift) & 0xff) as f32, ((b >> shift) & 0xff) as f32);
        ((x + (y - x) * t).round() as u32) << shift
    };
    channel(16) | channel(8) | channel(0)
}

fn ratio(a: u32, b: u32) -> f32 {
    contrast_ratio(a, b)
}

/// The accent of a theme made from the system accent `base`: Light2 on dark
/// surfaces, Dark1 on light ones (`shade` when the system names it, a mix
/// otherwise), pushed further only while it reads badly on `surfaces`.
pub fn accent(base: u32, shade: Option<u32>, dark: bool, surfaces: &[u32]) -> u32 {
    let (toward, step) = if dark { (0xffffff, 0.4) } else { (0x000000, 0.2) };
    let start = shade.unwrap_or_else(|| mix(base, toward, step));
    (0..=20)
        .map(|i| mix(start, toward, i as f32 / 20.))
        .find(|&c| surfaces.iter().all(|&s| ratio(c, s) >= 4.5))
        .unwrap_or(toward)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn accent_reads_on_both_modes_for_any_system_colour() {
        let dark = [0x282828, 0x202020];
        let light = [0xf9f9f9, 0xf3f3f3];
        for base in [0x0078d4, 0xffb900, 0x000000, 0xffffff, 0xe81123, 0x10893e, 0x2d7d9a] {
            for (is_dark, surfaces) in [(true, dark), (false, light)] {
                let c = accent(base, None, is_dark, &surfaces);
                assert!(surfaces.iter().all(|&s| ratio(c, s) >= 4.5), "{base:06x} {is_dark} {c:06x}");
                let ink = if is_dark { 0x000000 } else { 0xffffff };
                assert!(ratio(c, ink) >= 4.5, "{base:06x} {is_dark} {c:06x}");
            }
        }
        // A readable system shade is used exactly.
        assert_eq!(accent(0x0078d4, Some(0x60cdff), true, &dark), 0x60cdff);
        assert_eq!(accent(0x0078d4, Some(0x005fb8), false, &light), 0x005fb8);
    }
}
