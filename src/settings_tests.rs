//! Tests of the settings window.

use core::prelude::v1::test;

#[test]
fn winui_button_and_layout_edits_leave_no_residue() {
    use super::{Appearance, appearance_with_layout, winui_appearance};
    use crate::design::resolve::ResolvedDesign;
    use crate::design::style::{Density, SelectionStyle};

    let old = Appearance {
        dark_preset: Some("carbon".into()),
        light_preset: Some("carbon-light".into()),
        accent: Some("system".into()),
        radius: Some(12.),
        colors: [("dark.bg".to_string(), "101010".to_string())].into(),
        ..Default::default()
    };
    let switch = |from: &Appearance, mut next: Appearance| {
        next.carry_look_from(from);
        next
    };
    let winui = switch(&old, winui_appearance(&old));
    assert_eq!((winui.preset_of(true), winui.preset_of(false)), (Some("winui-dark"), Some("winui-light")));
    assert_eq!((&winui.accent, &winui.radius, &winui.design), (&None, &None, &None));
    assert!(winui.colors.is_empty());

    // A studio edit under WinUI keeps the preset's overlay radius without storing it.
    let edited = appearance_with_layout(&winui, true, |l| l.density = Density::Compact);
    let stored = edited.design.as_ref().unwrap().layout.as_ref().unwrap();
    assert_eq!(stored.overlay_radius, None);
    let resolved = ResolvedDesign::from_appearance(&edited, true);
    assert_eq!((resolved.radius, resolved.radius_lg), (4., 8.));
    assert_eq!(resolved.selection_style, SelectionStyle::Indicator);

    // The button from a mixed state resets what was changed on WinUI only.
    let one = switch(&old, Appearance { light_preset: Some("winui-light".into()), ..old.clone() });
    let mixed = appearance_with_layout(&one, true, |l| l.density = Density::Compact);
    let again = switch(&mixed, winui_appearance(&mixed));
    assert_eq!(again.design, None);
    assert_eq!(again.set_aside.as_ref().map(|s| &s.accent), Some(&old.accent));

    let carbon = Appearance {
        dark_preset: Some("carbon".into()),
        light_preset: Some("carbon-light".into()),
        ..edited.clone()
    };
    assert_eq!(switch(&edited, carbon), old);
}

#[test]
fn exported_winui_selection_differs_from_hover() {
    use gpui_kit::component::{Theme, ThemeMode};
    let a = super::Appearance { dark_preset: Some("winui-dark".into()), ..Default::default() };
    let mut t = Theme::default();
    t.mode = ThemeMode::Dark;
    crate::design::theme_bridge::apply_palette(&mut t, &a, None);
    let states = super::effective_states(&t, 0x282828);
    assert_eq!((states.raised, states.danger), (0x2c2c2c, 0xff99a4));
    assert_ne!(states.selection, crate::themes::rgb_u32(t.list_hover));
    assert_ne!(states.selection, 0x282828);
}

#[test]
fn layout_edits_preserve_legacy_radius_and_reset_follows_theme() {
    use super::{Appearance, appearance_with_layout, effective_export_design, set_radius};
    use crate::design::style::{Density, DesignLayout, DesignSpec};

    let legacy = Appearance { radius: Some(10.), ..Default::default() };
    let mut edited = appearance_with_layout(&legacy, true, |layout| layout.density = Density::Compact);
    assert_eq!(edited.radius_override(), Some(10.));
    assert_eq!(effective_export_design(&edited, true).unwrap().layout.unwrap().radius, 10.);
    let theme = |radius| DesignSpec {
        layout: Some(DesignLayout { radius, ..Default::default() }),
        ..Default::default()
    };
    set_radius(&mut edited, None);
    assert_eq!(edited.radius_override(), None);
    for radius in [3., 9.] {
        let resolved = edited.design_over(theme(radius)).layout.unwrap();
        assert_eq!(resolved.radius, radius);
        assert_eq!(resolved.density, Density::Compact);
    }
    // An explicitly selected 6 px must survive a restart and theme switch.
    set_radius(&mut edited, Some(6.));
    let saved = serde_json::to_string(&edited).unwrap();
    let loaded: Appearance = serde_json::from_str(&saved).unwrap();
    assert_eq!(loaded.design_over(theme(9.)).layout.unwrap().radius, 6.);
}

#[test]
fn glass_picker_and_opacity_reset_update_the_effective_surface() {
    use super::{Appearance, reset_glass_opacity, set_glass_tint, with_design_surface};

    let mut appearance = Appearance::default();
    appearance.glass.on = true;
    appearance.glass.preset = "custom".into();
    appearance.glass.opacity = Some(0.25);
    with_design_surface(&mut appearance, true, |surface| surface.rim = 0.4);
    set_glass_tint(&mut appearance, true, "123abc".into());
    reset_glass_opacity(&mut appearance, true);
    let surface = appearance.effective_design(true).surface.unwrap();
    assert_eq!(appearance.glass.tint, "123abc");
    assert_eq!(surface.tint_top.as_deref(), Some("#123abc"));
    assert_eq!(surface.rim, 0.4);
    assert_eq!(appearance.glass.opacity, None);
    assert_eq!(surface.opacity, crate::glass::default_opacity(&appearance.glass, true));
}

#[test]
fn post_import_restart_waits_for_active_jobs() {
    assert_eq!(
        super::restart_blocked_note(true),
        Some("Сначала дождитесь конца файловых операций")
    );
    assert!(super::restart_blocked_note(false).is_none());
}

#[test]
fn changed_settings_ignore_fresh_defaults_and_internal_state() {
    use super::{Appearance, General, PreviewSettings, collect_changed_settings};
    let g = General::default();
    let a = Appearance::default().with_defaults(None);
    let p = PreviewSettings::default();
    assert!(collect_changed_settings(&g, &a, &p).is_empty());

    let mut g = g;
    g.first_run_prompted = true;
    g.last_seen_version = "0.8.0".into();
    g.had_existing_config = true;
    g.update_mirror = "https://mirror.example".into();
    g.ui.layout_version = 1;
    g.menu_rows.insert("more".into(), "hidden".into());
    assert!(
        collect_changed_settings(&g, &a, &p).is_empty(),
        "internal state must never appear as a changed setting"
    );
}

#[test]
fn changed_settings_detect_and_reset_each_group() {
    use super::{Appearance, General, PreviewSettings, collect_changed_settings, reset_changed};
    use crate::design::style::{ContrastPolicy, DesignLayout, DesignSpec};

    let mut g = General::default();
    let mut a = Appearance::default().with_defaults(None);
    let mut p = PreviewSettings::default();

    g.show_hidden = !g.show_hidden;
    g.search = "builtin".into();
    g.ui.show_sidebar = !g.ui.show_sidebar;
    g.ui.tab_style = "pills".into();
    g.ui.feat_tags = !g.ui.feat_tags;
    a.mode = "dark".into();
    a.radius = Some(6.0);
    a.glass.on = true;
    a.glass.contrast_policy = ContrastPolicy::Protect;
    a.design = Some(DesignSpec {
        surface: None,
        layout: Some(DesignLayout {
            radius: 10.0,
            islands_gap: 4.0,
            density: Default::default(),
            border_style: Default::default(),
            selection_style: Default::default(),
            tab_style: Default::default(),
            overlay_radius: None,
        }),
    });
    p.max_mb = 500;
    p.hints = false;

    let list = collect_changed_settings(&g, &a, &p);
    for id in [
        "show_hidden",
        "search",
        "show_sidebar",
        "tab_style",
        "feat_tags",
        "mode",
        "radius",
        "glass.on",
        "glass.contrast_policy",
        "design",
        "max_mb",
        "hints",
    ] {
        assert!(list.iter().any(|s| s.id == id), "missing changed setting {id}");
    }
    for item in &list {
        let (mut g2, mut a2, mut p2) = (g.clone(), a.clone(), p.clone());
        reset_changed(item.reset, &mut g2, &mut a2, &mut p2);
        let after = collect_changed_settings(&g2, &a2, &p2);
        assert!(after.iter().all(|s| s.id != item.id), "{} was not reset", item.id);
        assert_eq!(
            after.len() + 1,
            list.len(),
            "resetting {} changed other settings",
            item.id
        );
    }
}
