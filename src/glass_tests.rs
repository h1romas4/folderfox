//! Tests of the window materials.

use super::{Glass, PRESETS, TEXT, contrast, grounds, hex3, resolve};
use core::prelude::v1::test;
use crate::design::style::ContrastPolicy;

#[test]
fn winui_mica_only_where_it_works_and_stays_readable() {
    for (mica, transparency, same_mode) in [(false, true, true), (true, false, true), (true, true, false)] {
        assert_eq!(super::mica_surface(mica, transparency, same_mode), None);
    }
    let surface = super::mica_surface(true, true, true).unwrap();
    for (key, dark) in [("winui-dark", true), ("winui-light", false)] {
        let p = crate::themes::preset(key).unwrap();
        let [bg, _, fg, muted, ..] = p.colors.map(|c| super::rgb3(crate::themes::color(c)));
        let look = super::resolve_with_accessibility(
            &Default::default(),
            Some(&surface),
            bg,
            fg,
            muted,
            dark,
            crate::themes::color(p.colors[5]),
            false,
        );
        assert!(look.solid_files && !look.contrast_warning, "{key}: {}", look.min_contrast);
        assert!(look.opacity < 0.95, "{key}: Mica hidden at {}", look.opacity);
    }
}

#[test]
fn design_surface_preserves_custom_blur_and_legacy_metal() {
    use crate::design::style::{DesignSurface, SurfaceMode};
    use gpui_kit::WindowBackgroundAppearance::{Blurred, Transparent};
    let (bg, fg, muted) = (hex3(0x111111), hex3(0xe7e7e7), hex3(0xa1a1aa));
    let selected = crate::themes::color(0xe5714a).opacity(0.18);
    for (blur, expected) in [(true, Blurred), (false, Transparent)] {
        let g = Glass { on: true, preset: "custom".into(), blur, ..Default::default() };
        let surface = DesignSurface { mode: SurfaceMode::Blur, ..Default::default() };
        let look = super::resolve_with(&g, Some(&surface), bg, fg, muted, true, selected);
        assert_eq!(look.behind, expected);
    }
    for preset in ["chrome", "aluminium"] {
        let mut g = Glass { on: true, preset: preset.into(), ..Default::default() };
        let surface = DesignSurface { solid_files: true, ..Default::default() };
        assert!(super::surface_is_active(&g, Some(&surface)));
        let look = super::resolve_with(&g, Some(&surface), bg, fg, muted, true, selected);
        assert!(look.solid_files);
        assert!(!look.sheens.is_empty());
        assert_eq!(look.brushed, preset == "aluminium");
        g.on = false;
        assert!(!super::surface_is_active(&g, Some(&surface)));
    }
}

#[test]
fn explicit_selections_keep_metadata_readable_without_flattening_glass() {
    use crate::themes::color;
    let (bg, fg, muted) = (color(0x1b2431), color(0xf3f4fa), color(0xb5c9d7));
    let g = Glass { on: true, preset: "clear".into(), ..Default::default() };
    for selected in [color(0x1b7056), color(0x6726ab), color(0xffddee)] {
        let (ink, note) = super::selection_ink(bg, selected, fg, muted);
        for c in [ink, note] {
            assert!(contrast(super::rgb3(c), super::rgb3(selected)) >= TEXT);
        }
        let look = resolve(&g, super::rgb3(bg), super::rgb3(fg), super::rgb3(muted), true, selected);
        assert!(look.opacity < 1.);
    }
}

#[test]
fn only_a_different_material_resets_manual_opacity() {
    let g = Glass { on: true, preset: "liquid".into(), opacity: Some(1.), ..Default::default() };
    assert_eq!(g.with_preset("liquid"), g);
    assert_eq!(g.with_preset("clear").opacity, None);
    for legacy in super::LEGACY_PRESETS {
        let old = Glass { preset: legacy.into(), ..Default::default() };
        assert_eq!(old.effective_preset(), legacy);
        assert_eq!(old.with_preset(legacy), old);
    }
    let stored = Glass { preset: "mica".into(), ..g };
    assert_eq!(stored.effective_preset(), "mica");
    assert_eq!(stored.with_preset("mica"), stored);
    if !super::mica_available() {
        let look = resolve(
            &stored,
            hex3(0x111111),
            hex3(0xE7E7E7),
            hex3(0xA1A1AA),
            true,
            crate::themes::color(0xe5714a).opacity(0.18),
        );
        assert_eq!(look.behind, gpui_kit::WindowBackgroundAppearance::Blurred);
    }
}

/// Every preset over every palette, at any opacity, keeps the text
/// readable over a white and a black desktop under the Protect policy.
#[test]
fn text_stays_readable() {
    let palettes = crate::themes::PRESETS
        .iter()
        .map(|p| (p.key, p.dark, p.colors))
        .chain([
            ("stock dark", true, [0x0a0a0a, 0, 0xfafafa, 0xa3a3a3, 0, 0]),
            ("stock light", false, [0xffffff, 0, 0x0a0a0a, 0x737373, 0, 0]),
        ]);
    for (palette, dark, c) in palettes {
        let (bg, fg, muted) = (hex3(c[0]), hex3(c[2]), hex3(c[3]));
        assert!(contrast(fg, bg) >= TEXT, "{palette}");
        for key in PRESETS
            .iter()
            .map(|p| p.0)
            .chain(super::LEGACY_PRESETS)
            .chain(["custom"])
        {
            for opacity in [None, Some(0.), Some(0.6), Some(1.)] {
                let g = Glass {
                    on: true,
                    preset: key.into(),
                    opacity,
                    tint: "ffee00".into(),
                    shine: 1.,
                    contrast_policy: ContrastPolicy::Protect,
                    ..Default::default()
                };
                let selected = crate::themes::color(0xe5714a).opacity(0.18);
                let look = resolve(&g, bg, fg, muted, dark, selected);
                for on in grounds(look.tint, look.tint_bottom, look.opacity, &look.sheens, 1., fg, selected) {
                    let (t, m) = (contrast(fg, on), contrast(look.muted, on));
                    let what = format!("{palette}/{key}/{opacity:?}: {t:.2} {m:.2} at {}", look.opacity);
                    assert!(t >= TEXT && m >= TEXT, "{what}");
                }
                assert!(!look.contrast_warning, "{palette}/{key}/{opacity:?}");
            }
        }
    }
}

#[test]
fn protect_policy_raises_opacity_until_readable() {
    let look = |opacity| {
        let g = Glass {
            on: true,
            preset: "frosted".into(),
            opacity,
            contrast_policy: ContrastPolicy::Protect,
            ..Default::default()
        };
        resolve(
            &g,
            hex3(0x111111),
            hex3(0xE7E7E7),
            hex3(0xA1A1AA),
            true,
            crate::themes::color(0xe5714a).opacity(0.18),
        )
    };
    assert_eq!(look(Some(0.85)).opacity, 0.85);
    // Too thin for the text: raised, but still glass.
    let thin = look(Some(0.3));
    assert!(thin.opacity > 0.5 && thin.opacity < 0.8, "{}", thin.opacity);
    assert_eq!(thin.requested_opacity, 0.3);
    assert!(thin.min_contrast >= TEXT, "{}", thin.min_contrast);
    assert!(!thin.contrast_warning);
    let zero = look(Some(0.));
    assert_eq!(zero.requested_opacity, 0.);
    assert_eq!(zero.opacity, thin.opacity);
}

#[test]
fn warn_policy_never_raises_opacity_and_reports_low_contrast() {
    let g = Glass {
        on: true,
        preset: "frosted".into(),
        opacity: Some(0.2),
        contrast_policy: ContrastPolicy::Warn,
        ..Default::default()
    };
    let look = resolve(
        &g,
        hex3(0x111111),
        hex3(0xE7E7E7),
        hex3(0xA1A1AA),
        true,
        crate::themes::color(0xe5714a).opacity(0.18),
    );
    assert_eq!(look.opacity, 0.2);
    assert_eq!(look.requested_opacity, 0.2);
    assert_eq!(look.contrast_policy, ContrastPolicy::Warn);
    assert!(look.contrast_warning, "thin glass must warn: {}", look.min_contrast);
    assert!(look.min_contrast < TEXT, "{}", look.min_contrast);
    // The slider still responds all the way up to full opacity.
    let solid = Glass { opacity: Some(1.), ..g };
    let solid_look = resolve(
        &solid,
        hex3(0x111111),
        hex3(0xE7E7E7),
        hex3(0xA1A1AA),
        true,
        crate::themes::color(0xe5714a).opacity(0.18),
    );
    assert_eq!(solid_look.opacity, 1.0);
}

#[test]
fn wallpaper_preset_and_surface_use_opaque_backdrop_and_honor_opacity() {
    use crate::design::style::{DesignSurface, SurfaceMode};
    let (bg, fg, muted) = (hex3(0x111111), hex3(0xE7E7E7), hex3(0xA1A1AA));
    let selected = crate::themes::color(0xe5714a).opacity(0.18);
    let g = Glass {
        on: true,
        preset: "wallpaper".into(),
        opacity: Some(0.4),
        contrast_policy: ContrastPolicy::Warn,
        ..Default::default()
    };
    let look = resolve(&g, bg, fg, muted, true, selected);
    assert_eq!(look.behind, gpui_kit::WindowBackgroundAppearance::Opaque);
    assert!(look.use_wallpaper);
    assert_eq!(look.opacity, 0.4);
    assert_eq!(look.requested_opacity, 0.4);

    let default_look = resolve(
        &Glass { opacity: None, ..g.clone() },
        bg,
        fg,
        muted,
        true,
        selected,
    );
    assert_eq!(default_look.behind, gpui_kit::WindowBackgroundAppearance::Opaque);
    assert!(default_look.use_wallpaper);
    assert_eq!(default_look.opacity, 0.72);

    let surface = DesignSurface {
        mode: SurfaceMode::Wallpaper,
        opacity: 0.35,
        tint_top: Some("#102030".into()),
        tint_bottom: None,
        rim: 0.0,
        solid_files: false,
        contrast_policy: ContrastPolicy::Warn,
    };
    let look = super::resolve_with(
        &Glass { on: false, ..Default::default() },
        Some(&surface),
        bg,
        fg,
        muted,
        true,
        selected,
    );
    assert_eq!(look.behind, gpui_kit::WindowBackgroundAppearance::Opaque);
    assert!(look.use_wallpaper);
    assert_eq!(look.opacity, 0.35);
    assert_eq!(look.requested_opacity, 0.35);

    let hc = Glass {
        contrast_policy: ContrastPolicy::HighContrast,
        ..g
    };
    let look = resolve(&hc, bg, fg, muted, true, selected);
    assert_eq!(look.behind, gpui_kit::WindowBackgroundAppearance::Opaque);
    assert!(!look.use_wallpaper);
    assert_eq!(look.opacity, 1.0);
    assert_eq!(look.requested_opacity, 1.0);
    assert_eq!(look.tint, bg);

    let hc_surface = DesignSurface {
        contrast_policy: ContrastPolicy::HighContrast,
        ..surface
    };
    let look = super::resolve_with(
        &Glass { on: false, ..Default::default() },
        Some(&hc_surface),
        bg,
        fg,
        muted,
        true,
        selected,
    );
    assert_eq!(look.behind, gpui_kit::WindowBackgroundAppearance::Opaque);
    assert!(!look.use_wallpaper);
    assert_eq!(look.opacity, 1.0);
    assert_eq!(look.requested_opacity, 1.0);
    assert_eq!(look.tint, bg);
}

#[test]
fn high_contrast_policy_forces_opaque_theme_background() {
    let g = Glass {
        on: true,
        preset: "clear".into(),
        opacity: Some(0.25),
        tint_bottom: Some("ff0000".into()),
        rim: 1.0,
        contrast_policy: ContrastPolicy::HighContrast,
        ..Default::default()
    };
    let (bg, fg) = (hex3(0x111111), hex3(0xE7E7E7));
    let look = resolve(
        &g,
        bg,
        fg,
        hex3(0xA1A1AA),
        true,
        crate::themes::color(0xe5714a).opacity(0.18),
    );
    assert_eq!(look.behind, gpui_kit::WindowBackgroundAppearance::Opaque);
    assert_eq!(look.opacity, 1.0);
    assert_eq!(look.requested_opacity, 1.0);
    assert_eq!(look.contrast_policy, ContrastPolicy::HighContrast);
    assert!(!look.contrast_warning);
    assert_eq!(look.tint, bg);
    assert_eq!(look.tint_bottom, None);
    assert_eq!(look.rim, 0.0);
    assert_eq!(look.sheens.len(), 0);
    assert!((look.min_contrast - contrast(fg, bg)).abs() < 1e-6);
}

#[test]
fn surface_carries_opaque_gradient_rim_and_engine_mode() {
    use crate::design::style::{DesignSurface, SurfaceMode};
    let base = DesignSurface {
        mode: SurfaceMode::Solid,
        opacity: 0.8,
        tint_top: Some("102030".into()),
        tint_bottom: Some("#405060".into()),
        rim: 0.5,
        solid_files: true,
        contrast_policy: ContrastPolicy::Warn,
    };
    let g = Glass { on: false, ..Default::default() };
    let look = super::resolve_with(
        &g,
        Some(&base),
        hex3(0x111111),
        hex3(0xE7E7E7),
        hex3(0xA1A1AA),
        true,
        crate::themes::color(0xe5714a).opacity(0.18),
    );
    assert_eq!(look.behind, gpui_kit::WindowBackgroundAppearance::Opaque);
    assert_eq!(look.opacity, 1.0);
    for (got, want) in look.tint.iter().zip(hex3(0x102030)) {
        assert!((*got - want).abs() < 1e-6, "{got} != {want}");
    }
    assert_eq!(look.tint_bottom, Some(hex3(0x405060)));
    assert_eq!(look.rim, 0.5);
    assert!(look.solid_files);
    let blur = DesignSurface {
        mode: SurfaceMode::Blur,
        ..base.clone()
    };
    let look = super::resolve_with(
        &g,
        Some(&blur),
        hex3(0x111111),
        hex3(0xE7E7E7),
        hex3(0xA1A1AA),
        true,
        crate::themes::color(0xe5714a).opacity(0.18),
    );
    assert_eq!(look.behind, gpui_kit::WindowBackgroundAppearance::Blurred);
    assert_eq!(look.opacity, 0.8);
}

#[test]
fn protect_guards_bright_bottom_gradient_and_warn_allows_zero_opacity() {
    use crate::design::style::{DesignSurface, SurfaceMode};
    let dark_bg = hex3(0x111111);
    let light_fg = hex3(0xF5F5F5);
    let muted = hex3(0xA1A1AA);
    let sel = crate::themes::color(0xe5714a).opacity(0.18);
    let g = Glass { on: true, ..Default::default() };

    // A white bottom tint on dark text must be mitigated by Protect so light
    // text stays legible against BOTH top and bottom gradient stops.
    let bright_bottom = DesignSurface {
        mode: SurfaceMode::Blur,
        opacity: 0.7,
        tint_top: Some("#111111".into()),
        tint_bottom: Some("#ffffff".into()),
        rim: 0.0,
        solid_files: false,
        contrast_policy: ContrastPolicy::Protect,
    };
    let protected = super::resolve_with(&g, Some(&bright_bottom), dark_bg, light_fg, muted, true, sel);
    assert!(
        protected.min_contrast >= TEXT,
        "Protect must ensure contrast >= {TEXT}, got {:.2}",
        protected.min_contrast
    );
    if let Some(b) = protected.tint_bottom {
        assert!(contrast(light_fg, b) >= TEXT, "softened bottom stop must stay readable");
    }

    // Warn preserves 0% opacity verbatim and raises contrast_warning.
    let zero_warn = DesignSurface {
        mode: SurfaceMode::Blur,
        opacity: 0.0,
        tint_top: None,
        tint_bottom: None,
        rim: 0.0,
        solid_files: false,
        contrast_policy: ContrastPolicy::Warn,
    };
    let warned = super::resolve_with(&g, Some(&zero_warn), dark_bg, light_fg, muted, true, sel);
    assert_eq!(warned.opacity, 0.0);
    assert_eq!(warned.requested_opacity, 0.0);
    assert!(warned.contrast_warning);

    // Explicit Solid surface with no tint/rim turns off window glass even if g.on is false.
    let off = DesignSurface {
        mode: SurfaceMode::Solid,
        opacity: 1.0,
        tint_top: None,
        tint_bottom: None,
        rim: 0.0,
        solid_files: false,
        contrast_policy: ContrastPolicy::Warn,
    };
    assert!(!super::surface_is_active(&Glass { on: false, ..Default::default() }, Some(&off)));
}

#[test]
fn reduce_transparency_forces_opaque_and_preserves_blurred() {
    use gpui_kit::WindowBackgroundAppearance::{Blurred, MicaBackdrop, Opaque, Transparent};

    assert_eq!(super::apply_reduce_transparency(Blurred, true), Opaque);
    assert_eq!(super::apply_reduce_transparency(Blurred, false), Blurred);
    assert_eq!(super::apply_reduce_transparency(Transparent, true), Opaque);
    assert_eq!(super::apply_reduce_transparency(Transparent, false), Transparent);
    assert_eq!(super::apply_reduce_transparency(MicaBackdrop, true), Opaque);
    assert_eq!(super::apply_reduce_transparency(MicaBackdrop, false), MicaBackdrop);

    let (bg, fg, muted) = (hex3(0x111111), hex3(0xE7E7E7), hex3(0xA1A1AA));
    let sel = crate::themes::color(0xe5714a).opacity(0.18);
    let g = Glass {
        on: true,
        preset: "frosted".into(),
        opacity: Some(0.55),
        contrast_policy: ContrastPolicy::Warn,
        ..Default::default()
    };
    let reduced = super::resolve_with_accessibility(&g, None, bg, fg, muted, true, sel, true);
    assert_eq!(reduced.behind, Opaque);
    assert_eq!(reduced.opacity, 1.0);
    assert_eq!(reduced.tint, bg);
    assert!(!reduced.contrast_warning);
    assert!(reduced.min_contrast >= TEXT);

    let normal = super::resolve_with_accessibility(&g, None, bg, fg, muted, true, sel, false);
    assert_eq!(normal.behind, Blurred);
    assert_eq!(normal.opacity, 0.55);
}
