//! Tests of the configuration schemas.

#[cfg(test)]
mod preview_settings_tests {
    use super::super::{PreviewSettings, load_preview_settings_from};

    #[test]
    fn corrupt_preview_json_is_backed_up_before_defaults() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("preview.json");
        std::fs::write(&file, "{not json").unwrap();
        let loaded = load_preview_settings_from(&file);
        assert_eq!(loaded, PreviewSettings::default());
        assert!(!file.exists(), "broken preview settings must be moved aside");
        let backups = std::fs::read_dir(dir.path())
            .unwrap()
            .flatten()
            .filter(|e| e.file_name().to_string_lossy().starts_with("preview.json.corrupt-"))
            .count();
        assert_eq!(backups, 1);
    }

    #[test]
    fn unreadable_preview_json_is_marked_and_never_overwritten_with_defaults() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("preview.json");
        let original = [0xff, 0xfe, 0x80];
        std::fs::write(&file, original).unwrap();

        let loaded = load_preview_settings_from(&file);
        assert_eq!(loaded, PreviewSettings::default());
        assert!(folderfox_core::config::is_unreadable(&file));
        assert_eq!(std::fs::read(&file).unwrap(), original);
        assert!(crate::util::write_json_atomic(&file, &loaded, false).is_err());
        assert_eq!(std::fs::read(&file).unwrap(), original);
        folderfox_core::config::clear_unreadable(&file);
    }
}

#[cfg(test)]
mod appearance_default_tests {
    use super::super::Appearance;

    #[test]
    fn accent_defaults_to_system_only_when_unset() {
        assert_eq!(Appearance::default().with_defaults(None).accent.as_deref(), Some("system"));
        let raw = r#"{"mode":"dark"}"#;
        let a: Appearance = serde_json::from_str(raw).unwrap();
        assert_eq!(a.with_defaults(Some(raw)).accent.as_deref(), Some("system"));
        // An explicit null ("as in the theme") and an explicit colour are kept.
        let raw = r#"{"accent":null}"#;
        let a: Appearance = serde_json::from_str(raw).unwrap();
        assert_eq!(a.with_defaults(Some(raw)).accent, None);
        let raw = r#"{"accent":"8b5cf6"}"#;
        let a: Appearance = serde_json::from_str(raw).unwrap();
        assert_eq!(a.with_defaults(Some(raw)).accent.as_deref(), Some("8b5cf6"));
    }

    #[test]
    fn settings_schema_unreadable_appearance_is_marked_and_never_overwritten_with_defaults() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("appearance.json");
        let original = [0xff, 0xfe, 0x80];
        std::fs::write(&file, original).unwrap();

        let loaded = super::super::load_appearance_from(&file);
        assert_eq!(loaded.mode, "");
        assert_eq!(loaded.accent.as_deref(), Some("system"));
        assert_eq!(loaded.dark_preset.as_deref(), Some("carbon"));
        assert!(folderfox_core::config::is_unreadable(&file));
        assert_eq!(std::fs::read(&file).unwrap(), original);
        // Saving defaults must not clobber the unreadable file.
        assert!(crate::util::write_json_atomic(&file, &loaded, false).is_err());
        assert_eq!(std::fs::read(&file).unwrap(), original);
        folderfox_core::config::clear_unreadable(&file);
    }

    #[test]
    fn settings_schema_corrupt_appearance_is_backed_up_before_defaults() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("appearance.json");
        std::fs::write(&file, "{not json").unwrap();
        let loaded = super::super::load_appearance_from(&file);
        assert_eq!(loaded.dark_preset.as_deref(), Some("carbon"));
        assert!(!file.exists(), "broken appearance must be moved aside");
        let backups = std::fs::read_dir(dir.path())
            .unwrap()
            .flatten()
            .filter(|e| e.file_name().to_string_lossy().starts_with("appearance.json.corrupt-"))
            .count();
        assert_eq!(backups, 1);
    }

    #[test]
    fn dark_defaults_to_carbon_only_when_unset() {
        // No file: Carbon in dark, light untouched.
        let a = Appearance::default().with_defaults(None);
        assert_eq!(a.preset_of(true), Some("carbon"));
        assert_eq!(a.preset_of(false), None);
        // File without the key.
        let raw = r#"{"mode":"dark"}"#;
        let a: Appearance = serde_json::from_str(raw).unwrap();
        assert_eq!(a.with_defaults(Some(raw)).preset_of(true), Some("carbon"));
        // Explicit null and explicit preset are kept.
        let raw = r#"{"mode":"dark","dark_preset":null}"#;
        let a: Appearance = serde_json::from_str(raw).unwrap();
        assert_eq!(a.with_defaults(Some(raw)).preset_of(true), None);
        let raw = r#"{"dark_preset":"graphite","light_preset":"x"}"#;
        let a: Appearance = serde_json::from_str(raw).unwrap();
        let a = a.with_defaults(Some(raw));
        assert_eq!(a.preset_of(true), Some("graphite"));
        assert_eq!(a.preset_of(false), Some("x"));
    }
}

#[cfg(test)]
mod general_save_tests {
    use super::super::{
        GENERAL_WRITE_LOCK, General, flush_general_save, schedule_general_save, write_general_generation,
    };
    use core::prelude::v1::test;

    static TEST_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

    fn read_editor(path: &std::path::Path) -> String {
        let text = std::fs::read_to_string(path).unwrap();
        serde_json::from_str::<General>(&text).unwrap().editor
    }

    #[test]
    fn general_save_is_debounced_and_coalesces_to_the_latest_value() {
        let _serial = TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("general.json");
        for editor in ["first", "second", "third"] {
            let mut g = General::default();
            g.editor = editor.into();
            schedule_general_save(path.clone(), g);
        }
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        loop {
            if let Ok(text) = std::fs::read_to_string(&path)
                && let Ok(g) = serde_json::from_str::<General>(&text)
                && g.editor == "third"
            {
                break;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "debounced save did not write the latest value"
            );
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        // A later read still sees the last value, not an older queued one.
        std::thread::sleep(std::time::Duration::from_millis(40));
        assert_eq!(read_editor(&path), "third");
    }

    #[test]
    fn flush_general_save_orders_against_older_saves_and_waits_for_the_write_lock() {
        let _serial = TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("general.json");

        // An old job is in flight (its generation is already superseded).
        let mut old = General::default();
        old.editor = "old".into();
        let old_generation = schedule_general_save(path.clone(), old.clone());
        let mut latest = General::default();
        latest.editor = "latest".into();
        schedule_general_save(path.clone(), latest.clone());

        // An older write that still holds the old job must not clobber the flush.
        let _guard = GENERAL_WRITE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let flush_path = path.clone();
        let flusher = std::thread::spawn(move || flush_general_save());
        std::thread::sleep(std::time::Duration::from_millis(40));
        assert!(!flush_path.exists(), "flush must wait for the write lock");
        drop(_guard);
        flusher.join().unwrap();
        assert_eq!(read_editor(&path), "latest");

        // A late older background write is ignored after the newer value is on disk.
        write_general_generation(&path, &old, old_generation);
        assert_eq!(read_editor(&path), "latest");
    }
}

#[cfg(test)]
mod tab_style_tests {
    use super::super::{General, UiConfig};

    #[test]
    fn vertical_tab_style_round_trips() {
        assert_eq!(UiConfig::default().tab_style, "browser");
        let mut general = General::default();
        general.ui.tab_style = "vertical".into();
        let json = serde_json::to_string(&general).unwrap();
        let back: General = serde_json::from_str(&json).unwrap();
        assert_eq!(back.ui.tab_style, "vertical");
        assert_eq!(back, general);

        let ui = UiConfig { tab_style: "vertical".into(), ..UiConfig::default() };
        let ui_back: UiConfig = serde_json::from_str(&serde_json::to_string(&ui).unwrap()).unwrap();
        assert_eq!(ui_back, ui);
    }
}

#[cfg(test)]
mod toolbar_settings_tests {
    use super::super::{General, UiConfig};
    use folderfox_core::toolbar::{ToolbarItem, ToolbarLayout};

    #[test]
    fn missing_toolbar_falls_back_to_default_layout() {
        // Settings files from before the toolbar customization have no key.
        let raw_ui = r#"{"tab_style":"pills","command_bar":false}"#;
        let ui: UiConfig = serde_json::from_str(raw_ui).unwrap();
        assert_eq!(ui.toolbar, ToolbarLayout::default());

        let raw_general = r#"{"search":"auto","ui":{"tab_style":"browser"}}"#;
        let general: General = serde_json::from_str(raw_general).unwrap();
        assert_eq!(general.ui.toolbar, ToolbarLayout::default());

        // A saved layout with a custom button survives a round trip.
        let mut custom = UiConfig::default();
        custom.toolbar.items.push(ToolbarItem::Separator);
        let json = serde_json::to_string(&custom).unwrap();
        let back: UiConfig = serde_json::from_str(&json).unwrap();
        assert_eq!(back.toolbar, custom.toolbar);
    }

    #[test]
    fn old_settings_default_all_home_sections_on() {
        // Older settings files have no home_* keys at all.
        let raw_ui = r#"{"tab_style":"pills","show_sidebar":false}"#;
        let ui: UiConfig = serde_json::from_str(raw_ui).unwrap();
        assert!(ui.home_quick_access);
        assert!(ui.home_pinned);
        assert!(ui.home_clouds);
        assert!(ui.home_recent);
        assert!(ui.home_storage);

        let raw_general = r#"{"search":"auto","ui":{"tab_style":"browser"}}"#;
        let general: General = serde_json::from_str(raw_general).unwrap();
        assert!(general.ui.home_quick_access);
        assert!(general.ui.home_pinned);
        assert!(general.ui.home_clouds);
        assert!(general.ui.home_recent);
        assert!(general.ui.home_storage);

        // Explicitly disabled sections survive a round trip.
        let mut custom = UiConfig::default();
        custom.home_pinned = false;
        custom.home_storage = false;
        let back: UiConfig = serde_json::from_str(&serde_json::to_string(&custom).unwrap()).unwrap();
        assert!(back.home_quick_access && !back.home_pinned && back.home_clouds && back.home_recent && !back.home_storage);
    }

    #[test]
    fn clean_default_profile_and_legacy_removed_fields_ignored() {
        let def = UiConfig::default();
        assert_eq!(def, UiConfig::standard());
        assert!(!def.feat_organizer && !def.feat_dupes && !def.feat_localsend && !def.feat_ftp);

        // Existing user general.json containing removed legacy keys still deserializes cleanly.
        let legacy = r#"{"search":"auto","disk_search":true,"ui":{"layout_version":3,"downloads_tab":false,"feat_speedtest":true,"feat_propcols":true,"feat_organizer":true}}"#;
        let mut parsed: General = serde_json::from_str(legacy).unwrap();
        assert!(parsed.ui.feat_organizer, "existing user switch must be preserved");
        super::super::migrate_general(&mut parsed, true);
        assert_eq!(parsed.ui.layout_version, 4);
        assert!(!parsed.ui.record_downloads, "legacy downloads_tab=false opt-out must preserve history opt-out");
        assert!(parsed.first_run_prompted, "existing configs must not see the first-run prompt");
        assert_eq!(parsed.last_seen_version, "");
        assert!(parsed.show_whats_new);
    }

    #[test]
    fn fresh_default_config_has_unprompted_default_fm_and_missing_keys_are_safe() {
        // A brand-new install has no general.json and keeps `first_run_prompted = false`.
        let mut fresh = General::default();
        assert!(!fresh.first_run_prompted);
        assert!(!super::super::migrate_general(&mut fresh, false));
        assert!(!fresh.first_run_prompted);

        // Older general.json files without the new keys deserialize cleanly;
        // migration marks them as already prompted.
        let legacy = r#"{"search":"auto","auto_update":true}"#;
        let mut parsed: General = serde_json::from_str(legacy).unwrap();
        assert!(parsed.show_whats_new);
        assert_eq!(parsed.last_seen_version, "");
        assert!(!parsed.first_run_prompted);
        assert!(super::super::migrate_general(&mut parsed, true));
        assert!(parsed.first_run_prompted);

        // An explicit saved prompt state round-trips.
        let raw = r#"{"first_run_prompted":true,"show_whats_new":false,"last_seen_version":"0.7.1"}"#;
        let parsed: General = serde_json::from_str(raw).unwrap();
        assert!(parsed.first_run_prompted);
        assert!(!parsed.show_whats_new);
        assert_eq!(parsed.last_seen_version, "0.7.1");
    }

    #[test]
    fn existing_profile_without_general_json_is_detected_and_prompted() {
        assert!(!super::super::profile_had_existing_config(false, false, false));
        // An existing user with session.json or appearance.json but no general.json.
        assert!(super::super::profile_had_existing_config(false, true, false));
        assert!(super::super::profile_had_existing_config(false, false, true));
        assert!(super::super::profile_had_existing_config(true, false, false));

        let mut saved = General::default();
        let had_existing = super::super::profile_had_existing_config(false, true, false);
        assert!(super::super::migrate_general(&mut saved, had_existing));
        assert!(saved.first_run_prompted, "existing profile must not be nagged with first-run prompt");

        // had_existing_config is in-memory only and never serialized.
        saved.had_existing_config = had_existing;
        let json = serde_json::to_string(&saved).unwrap();
        assert!(!json.contains("had_existing_config"));
        let round_trip: General = serde_json::from_str(&json).unwrap();
        assert!(!round_trip.had_existing_config);
    }
}

#[cfg(test)]
mod resilient_config_tests {
    use super::super::{Appearance, General, migrate_appearance_in};
    use crate::design::style::ContrastPolicy;

    #[test]
    fn general_json_recovers_one_bad_field_without_wiping_others() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("general.json");
        std::fs::write(
            &file,
            r#"{"search":"builtin","disk_queue_max_per_disk":"oops","keep_log":false,"ui":{"tab_style":"vertical"}}"#,
        )
        .unwrap();
        let (loaded, recovered) =
            folderfox_core::config::load_json_field_resilient::<General>(&file);
        assert_eq!(loaded.search, "builtin");
        assert!(!loaded.keep_log);
        assert_eq!(loaded.ui.tab_style, "vertical");
        assert_eq!(loaded.disk_queue_max_per_disk, 1);
        assert_eq!(recovered, vec!["disk_queue_max_per_disk".to_string()]);
        assert!(file.exists(), "recoverable general.json must not be moved aside");
        let backups = std::fs::read_dir(dir.path())
            .unwrap()
            .flatten()
            .filter(|e| e.file_name().to_string_lossy().contains(".corrupt-"))
            .count();
        assert_eq!(backups, 0);
    }

    #[test]
    fn legacy_appearance_glass_and_presets_migrate() {
        let raw = r#"{"mode":"dark","dark_preset":"graphite","light_preset":"nord-light","glass":{"on":true}}"#;
        let raw_val: serde_json::Value = serde_json::from_str(raw).unwrap();
        let mut saved: Appearance = serde_json::from_str(raw).unwrap();
        let themes = tempfile::tempdir().unwrap();
        let changed = migrate_appearance_in(&mut saved, Some(&raw_val), Some(themes.path()));
        assert!(changed);
        assert_eq!(saved.dark_preset.as_deref(), Some("user:Графит"));
        assert_eq!(saved.light_preset.as_deref(), Some("user:Nord Light"));
        assert_eq!(saved.glass.contrast_policy, ContrastPolicy::Protect);
        assert!(themes.path().join("migrated-graphite.json").exists());
        assert!(themes.path().join("migrated-nord-light.json").exists());
        let migrated = crate::themes::parse_theme(
            &std::fs::read_to_string(themes.path().join("migrated-graphite.json")).unwrap(),
        )
        .unwrap();
        assert_eq!(migrated.colors, [0x1e1f22, 0x2b2d30, 0xdfe1e5, 0x9ea1a6, 0x393b40, 0x35373b]);
        assert_eq!(migrated.accent, Some(0xe98766));
    }

    #[test]
    fn new_profile_defaults_to_warn_and_explicit_policy_is_kept() {
        let fresh = Appearance::default().with_defaults(None);
        assert_eq!(fresh.glass.contrast_policy, ContrastPolicy::Warn);

        let raw = r#"{"mode":"dark","dark_preset":"carbon","glass":{"on":true,"contrast_policy":"warn"}}"#;
        let raw_val: serde_json::Value = serde_json::from_str(raw).unwrap();
        let mut saved: Appearance = serde_json::from_str(raw).unwrap();
        let dir = tempfile::tempdir().unwrap();
        assert!(!migrate_appearance_in(&mut saved, Some(&raw_val), Some(dir.path())));
        assert_eq!(saved.glass.contrast_policy, ContrastPolicy::Warn);

        let raw_default = r#"{"mode":"dark","dark_preset":"carbon","glass":{"on":false}}"#;
        let raw_default_val: serde_json::Value = serde_json::from_str(raw_default).unwrap();
        let mut saved_default: Appearance = serde_json::from_str(raw_default).unwrap();
        assert!(!migrate_appearance_in(&mut saved_default, Some(&raw_default_val), Some(dir.path())));
        assert_eq!(saved_default.glass.contrast_policy, ContrastPolicy::Warn);
    }

    #[test]
    fn invalid_accent_and_partial_optional_design_recover_without_data_loss() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("appearance.json");
        std::fs::write(
            &file,
            r#"{
                "mode": "dark",
                "accent": 42,
                "dark_preset": "carbon",
                "design": {
                    "layout": {
                        "radius": "broken",
                        "density": "compact",
                        "islands_gap": 8.0
                    },
                    "surface": {
                        "rim": 0.5
                    }
                }
            }"#,
        )
        .unwrap();
        let (loaded, _raw, recovered) = super::super::load_appearance_with_meta(&file);
        assert_eq!(loaded.accent.as_deref(), Some("system"), "invalid accent must restore system default");
        assert!(recovered.contains(&"accent".to_string()));
        assert!(recovered.contains(&"design.layout.radius".to_string()));
        let design = loaded.design.expect("valid sibling fields in Option<DesignSpec> must survive");
        let layout = design.layout.expect("valid layout siblings must survive");
        assert_eq!(layout.density, crate::design::style::Density::Compact);
        assert_eq!(layout.islands_gap, 8.0);
        assert_eq!(design.surface.expect("surface must survive").rim, 0.5);

        // Explicit null accent is still preserved (not treated as invalid).
        let file_null = dir.path().join("appearance-null.json");
        std::fs::write(&file_null, r#"{"mode":"dark","accent":null,"dark_preset":"carbon"}"#).unwrap();
        let (loaded_null, _, recovered_null) = super::super::load_appearance_with_meta(&file_null);
        assert!(recovered_null.is_empty());
        assert_eq!(loaded_null.accent, None);
    }
}

#[cfg(test)]
mod winui_tests {
    // No glob import: `gpui_kit::*` would shadow the `#[test]` the macro emits.
    use super::super::{Appearance, show_appearance};
    use crate::design::resolve::ResolvedDesign;
    use gpui_kit::component::Theme;
    use gpui_kit::{App, px};

    #[gpui_kit::test]
    fn switching_from_winui_to_carbon_leaves_no_residue(cx: &mut gpui_kit::TestAppContext) {
        crate::test_support::init_app(cx);
        cx.update(|cx| {
            let preset = |key: &str| Appearance { mode: "dark".into(), dark_preset: Some(key.into()), ..Default::default() };
            let shown = |key: &str, cx: &mut App| {
                show_appearance(preset(key), None, cx);
                let t = Theme::global(cx);
                (t.colors, t.radius, t.radius_lg, ResolvedDesign::get(cx))
            };
            let before = shown("carbon", cx);
            let winui = shown("winui-dark", cx);
            assert_eq!((winui.1, winui.2), (px(4.), px(8.)));
            assert!(winui.0 != before.0);
            assert!(shown("carbon", cx) == before);
        });
    }
}

#[cfg(test)]
mod set_aside_tests {
    use super::super::{Appearance, apply_appearance, load_appearance_with_meta};
    use crate::design::style::{DesignLayout, DesignSpec, DesignSurface};

    fn own_look() -> Appearance {
        Appearance {
            mode: "dark".into(),
            dark_preset: Some("carbon".into()),
            light_preset: Some("carbon-light".into()),
            accent: Some("system".into()),
            radius: Some(12.),
            design: Some(DesignSpec {
                surface: Some(DesignSurface::default()),
                layout: Some(DesignLayout { radius: 12.0, islands_gap: 4.0, ..Default::default() }),
            }),
            colors: [("dark.bg", "101010"), ("light.bg", "fafafa")].map(|(k, v)| (k.into(), v.into())).into(),
            ..Default::default()
        }
    }

    fn switch(from: &Appearance, dark: Option<&str>, light: Option<&str>) -> Appearance {
        let mut next = from.clone();
        if let Some(key) = dark {
            next.dark_preset = Some(key.into());
        }
        if let Some(key) = light {
            next.light_preset = Some(key.into());
        }
        next.carry_look_from(from);
        next
    }

    /// Changes made while on WinUI.
    fn edited(mut a: Appearance) -> Appearance {
        a.radius = Some(2.);
        a.accent = Some("ff0000".into());
        a.design = Some(DesignSpec { surface: None, layout: Some(DesignLayout::default()) });
        a.colors.insert("dark.fg".into(), "eeeeee".into());
        a
    }

    #[test]
    fn winui_sets_the_own_look_aside_and_carbon_brings_it_back() {
        let original = own_look();
        let winui = switch(&original, Some("winui-dark"), None);
        assert_eq!((&winui.radius, &winui.design, &winui.accent), (&None, &None, &None));
        assert!(!winui.colors.contains_key("dark.bg"), "the designed mode shows no own colours");
        assert!(winui.colors.contains_key("light.bg"), "the other mode keeps its colours");
        assert_eq!(switch(&edited(winui), Some("carbon"), None), original);
    }

    #[test]
    fn both_modes_must_leave_winui_and_tiles_keep_what_is_set_aside() {
        let original = own_look();
        let both = switch(&original, Some("winui-dark"), Some("winui-light"));
        let set_aside = both.set_aside.clone().unwrap();
        assert!(both.colors.is_empty());
        // Entering again from either tile does not overwrite it.
        let again = switch(&edited(both), Some("winui-dark"), Some("winui-light"));
        assert_eq!(again.set_aside, Some(set_aside));
        // Leaving the pair in either mode brings the whole look back.
        assert_eq!(switch(&again, Some("carbon"), None), original);
        assert_eq!(switch(&again, None, Some("carbon-light")), original);
        // Another preset picked for one mode: the other returns to its own.
        let other = switch(&again, Some("dracula"), None);
        assert_eq!((other.preset_of(true), other.preset_of(false)), (Some("dracula"), Some("carbon-light")));
        assert_eq!(other.accent, original.accent);
    }

    #[test]
    fn a_single_winui_mode_leaves_the_other_alone() {
        let original = own_look();
        let one = switch(&original, Some("winui-dark"), None);
        let light = switch(&one, None, Some("dracula"));
        assert_eq!(light.preset_of(true), Some("winui-dark"));
        // Shared settings wait until neither mode is on WinUI.
        let mixed = switch(&edited(light), Some("carbon"), None);
        assert_eq!(mixed.preset_of(false), Some("dracula"));
        assert_eq!((mixed.accent, mixed.radius), (original.accent, original.radius));
    }

    #[test]
    fn nothing_set_aside_means_nothing_is_touched() {
        // A hand-written file already on WinUI: its settings are the user's.
        let mut a = own_look();
        a.dark_preset = Some("winui-dark".into());
        let left = switch(&a, Some("carbon"), None);
        assert_eq!((left.radius, left.design.clone(), left.colors.clone()), (a.radius, a.design.clone(), a.colors.clone()));
    }

    #[gpui_kit::test]
    fn set_aside_look_survives_a_restart(cx: &mut gpui_kit::TestAppContext) {
        crate::test_support::init_app(cx);
        let original = own_look();
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("appearance.json");
        cx.update(|cx| {
            // Older files have no such field.
            std::fs::write(&file, serde_json::to_string(&original).unwrap()).unwrap();
            assert!(!std::fs::read_to_string(&file).unwrap().contains("set_aside"));
            let (loaded, _, recovered) = load_appearance_with_meta(&file);
            assert!(recovered.is_empty());
            assert_eq!(loaded, original);
            cx.set_global(loaded);

            let mut next = original.clone();
            next.dark_preset = Some("winui-dark".into());
            apply_appearance(next, None, cx);
            let shown = cx.global::<Appearance>().clone();
            std::fs::write(&file, serde_json::to_string(&shown).unwrap()).unwrap();
            let (loaded, _, recovered) = load_appearance_with_meta(&file);
            assert!(recovered.is_empty());
            assert_eq!(loaded, shown);
            cx.set_global(loaded);

            let mut back = shown;
            back.dark_preset = Some("carbon".into());
            apply_appearance(back, None, cx);
            assert_eq!(*cx.global::<Appearance>(), original);
        });
    }
}
