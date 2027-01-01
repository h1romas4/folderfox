//! Tests split out of `workspace.rs`.

use super::*;

#[cfg(test)]
mod env_expansion_tests {
    use super::{expand_env_vars, is_uri_input};
    use core::prelude::v1::test;

    #[test]
    fn tab_custom_title_trims_and_clears_blank() {
        assert_eq!(super::tab_custom_title("  Work  "), Some("Work".to_string()));
        assert_eq!(super::tab_custom_title("   \t"), None);
        assert_eq!(super::tab_custom_title(""), None);
    }

    #[test]
    fn expands_known_vars_and_keeps_unknown_and_malformed() {
        let name = format!("FOLDERFOX_ENV_TEST_{}", std::process::id());
        let empty = format!("FOLDERFOX_ENV_EMPTY_{}", std::process::id());
        unsafe {
            std::env::set_var(&name, "/tmp/expanded");
            std::env::set_var(&empty, "");
        }
        assert_eq!(expand_env_vars(&format!("%{name}%/file")), "/tmp/expanded/file");
        assert_eq!(expand_env_vars(&format!("%{name}%\\file")), "/tmp/expanded\\file");
        assert_eq!(
            expand_env_vars(&format!("%{name}%/%NOPE_FF%")),
            "/tmp/expanded/%NOPE_FF%"
        );
        assert_eq!(expand_env_vars("%FOLDERFOX_SURELY_MISSING_XYZ%\\a"), "%FOLDERFOX_SURELY_MISSING_XYZ%\\a");
        // Malformed references never panic and stay as typed.
        assert_eq!(expand_env_vars("100% unclosed"), "100% unclosed");
        assert_eq!(expand_env_vars("trail %"), "trail %");
        assert_eq!(expand_env_vars("a %% b"), "a %% b");
        assert_eq!(expand_env_vars("%%"), "%%");
        assert_eq!(expand_env_vars("%%PATH%%"), "%%PATH%%");
        assert_eq!(expand_env_vars("%UNKNOWN"), "%UNKNOWN");
        assert_eq!(expand_env_vars(""), "");
        assert_eq!(expand_env_vars("plain/path"), "plain/path");
        // An empty value disappears; an empty name stays as typed.
        assert_eq!(expand_env_vars(&format!("a%{empty}%b")), "ab");
        // Case-insensitive lookup on Windows.
        #[cfg(windows)]
        assert_eq!(
            expand_env_vars(&format!("%{lower}%/file", lower = name.to_ascii_lowercase())),
            "/tmp/expanded/file"
        );
        #[cfg(unix)]
        assert_eq!(
            expand_env_vars(&format!("%{lower}%/file", lower = name.to_ascii_lowercase())),
            format!("%{}%/file", name.to_ascii_lowercase()),
            "Unix environment names are case-sensitive"
        );
        unsafe {
            std::env::remove_var(&name);
            std::env::remove_var(&empty);
        }
    }

    #[test]
    fn uris_are_recognized_so_percent_stays_typed() {
        for uri in [
            "cloud://nas/%TEMP%",
            "trash:///",
            "disk:///",
            "downloads:///",
            "recent:///",
            "folderfox:home",
            "sftp://user:p%ss@host/%PATH%",
        ] {
            assert!(is_uri_input(uri), "{uri}");
        }
        for local in [r"C:\%USERPROFILE%\x", "/tmp/%HOME%", r"\\server\share\%TEMP%", "~/a/%X%"] {
            assert!(!is_uri_input(local), "{local}");
        }
    }
}

#[cfg(test)]
mod scale_window_tests {
    use super::*;
    use core::prelude::v1::test;

    #[test]
    fn drag_starts_at_visible_size() {
        let w = 800. / 1.25;
        let left = visible_split(0.15, w, SPLITTER_W);
        assert_eq!(left * w, PANE_MIN_W);
        let after = visible_split(left + 46. / 800., w, SPLITTER_W);
        assert!(((after - left) * 800. - 46.).abs() < 0.001);
        assert_eq!(w - visible_split(0.85, w, SPLITTER_W) * w - SPLITTER_W, PANE_MIN_W);
        assert_eq!(visible_split(0.5, 485., SPLITTER_W) * 485., 240.);
        assert_eq!(visible_split(0.5, 900., SPLITTER_W), 0.5);
        let h = visible_bottom_height(280., 332., false, SPLITTER_W);
        assert_eq!(h, 189.);
        assert_eq!(visible_bottom_height(h - 45. / 1.25, 332., false, SPLITTER_W), 153.);
        assert_eq!(visible_bottom_height(280., 332., true, SPLITTER_W), 159.);
    }

    fn b(x: f32, y: f32, w: f32, h: f32) -> Bounds<Pixels> {
        Bounds::new(point(px(x), px(y)), size(px(w), px(h)))
    }

    #[test]
    fn default_size_is_seventy_percent() {
        let s = window_size_for(size(px(2560.), px(1440.)));
        assert_eq!((f32::from(s.width), f32::from(s.height)), (1792., 1008.));
        let s = window_size_for(size(px(1280.), px(720.)));
        assert_eq!((f32::from(s.width), f32::from(s.height)), (900., 600.));
        let s = window_size_for(size(px(800.), px(500.)));
        assert_eq!((f32::from(s.width), f32::from(s.height)), (800., 500.));
    }

    #[test]
    fn saved_bounds_are_clamped() {
        let d = [b(0., 0., 1920., 1080.)];
        assert_eq!(fit_rect(b(100., 100., 800., 600.), &d), b(100., 100., 800., 600.));
        assert_eq!(fit_rect(b(0., 0., 3000., 2000.), &d), b(0., 0., 1920., 1080.));
        // Off-screen: centred on the display.
        assert_eq!(fit_rect(b(5000., 3000., 800., 600.), &d), b(560., 240., 800., 600.));
        // Partly off the right edge: pulled back.
        assert_eq!(fit_rect(b(1500., 100., 800., 600.), &d), b(1120., 100., 800., 600.));
    }

    #[test]
    fn compare_pane_entries_counts_unique_pairs_and_file_dir_collision() {
        use crate::pane::Mark;
        use std::time::{Duration, UNIX_EPOCH};
        let t0 = Some(UNIX_EPOCH + Duration::from_secs(1_000));
        let t1 = Some(UNIX_EPOCH + Duration::from_secs(1_010));
        let mk = |name: &str, is_dir: bool, size: u64, modified| CompareEntry {
            entry_key: name.to_string(),
            name: name.to_string(),
            is_dir,
            size,
            modified,
        };

        // Identical size+mtime and shared subfolder -> 0 top-level differences.
        let same = compare_pane_entries(
            &[mk("same.txt", false, 42, t0), mk("sub", true, 0, t0)],
            &[mk("same.txt", false, 42, t0), mk("sub", true, 0, t1)],
        );
        assert_eq!((same.only_left, same.only_right, same.differing_pairs), (0, 0, 0));
        assert!(same.left_marks.is_empty() && same.right_marks.is_empty());

        // 1 left-only, 1 right-only, 1 newer/older pair (counted ONCE, not twice!),
        // and 1 file-vs-dir collision (marked Differs on both sides, counted ONCE).
        let diff = compare_pane_entries(
            &[
                mk("only_l.txt", false, 1, t0),
                mk("shared.txt", false, 10, t1),
                mk("clash", false, 10, t0),
            ],
            &[
                mk("only_r.txt", false, 2, t0),
                mk("shared.txt", false, 10, t0),
                mk("clash", true, 0, t0),
            ],
        );
        assert_eq!(diff.only_left, 1);
        assert_eq!(diff.only_right, 1);
        assert_eq!(diff.differing_pairs, 2, "each conflicting pair must be counted once");
        assert_eq!(diff.left_marks.get("shared.txt"), Some(&Mark::Newer));
        assert_eq!(diff.right_marks.get("shared.txt"), Some(&Mark::Older));
        assert_eq!(diff.left_marks.get("clash"), Some(&Mark::Differs));
        assert_eq!(diff.right_marks.get("clash"), Some(&Mark::Differs));
    }

    #[test]
    fn region_cycle_and_compact_crumbs_behave_predictably() {
        assert_eq!(cycle_region_index(None, 4, true), Some(0));
        assert_eq!(cycle_region_index(None, 4, false), Some(3));
        assert_eq!(cycle_region_index(Some(3), 4, true), Some(0));
        assert_eq!(cycle_region_index(Some(0), 4, false), Some(3));
        assert_eq!(cycle_region_index(None, 0, true), None);

        let crumbs: Vec<(String, PathBuf)> = ["/", "home", "dev", "work", "folderfox", "src"]
            .into_iter()
            .enumerate()
            .map(|(i, s)| (s.to_string(), PathBuf::from(format!("/p{i}"))))
            .collect();
        let compact = compact_crumbs(&crumbs, 4);
        assert_eq!(compact.len(), 4);
        assert_eq!(compact[0].0, "/");
        assert_eq!(compact[1].0, "…");
        assert_eq!(compact[1].1, PathBuf::from("/p3"));
        assert_eq!(compact[2].0, "folderfox");
        assert_eq!(compact[3].0, "src");
    }

    #[test]
    fn restore_keeps_virtual_and_network_paths() {
        for p in [
            "cloud://nas/Documents",
            "smb://nas/media",
            "trash:///",
            "disk:///home/me",
            "downloads:///",
            "recent:///",
            "folderfox:home",
            r"\\server\share\folder",
            "/mnt/network/dir",
            "/definitely/missing/local/folder",
        ] {
            let path = PathBuf::from(p);
            assert_eq!(super::restore_session_path(path.clone()), path);
        }
    }

    #[test]
    fn virtual_targets_resolve_without_filesystem_checks() {
        crate::engine_hooks::init();
        for p in ["cloud://nas/Documents", "trash:///", "disk:///home/me", "downloads:///", "folderfox:home"] {
            let spec = super::resolve_virtual_target(Path::new(p)).expect(p);
            assert_eq!(spec.left, PathBuf::from(p));
        }
        assert!(super::resolve_virtual_target(Path::new("/definitely/missing/local/folder")).is_none());
        let (ready, local) = super::split_targets(vec![
            PathBuf::from("cloud://nas/Documents"),
            PathBuf::from("/tmp/some-local-folder"),
        ]);
        assert_eq!(ready.len(), 1);
        assert_eq!(local, vec![PathBuf::from("/tmp/some-local-folder")]);
    }
}

#[cfg(test)]
mod hop_tests {
    use super::*;
    use core::prelude::v1::test;
    use std::collections::HashSet;

    #[test]
    fn hop_codes_use_home_row_first_singles_while_short() {
        assert!(generate_hop_codes(0).is_empty());
        assert_eq!(
            generate_hop_codes(9),
            vec!["a", "s", "d", "f", "g", "h", "j", "k", "l"]
        );
        let all = generate_hop_codes(26);
        assert_eq!(all.len(), 26);
        assert!(all.iter().all(|code| code.len() == 1));
        assert_eq!(all.iter().collect::<HashSet<_>>().len(), 26);
    }

    #[test]
    fn hop_codes_are_prefix_free() {
        let codes = generate_hop_codes(36);
        assert_eq!(codes.len(), 36);
        assert!(codes.iter().all(|code| code.len() == 2));
        assert_eq!(codes[0], "aa");
        assert_eq!(codes[1], "as");
        assert_eq!(codes[2], "ad");
        // After all 26 second letters the first letter moves to the next home-row key.
        assert_eq!(codes[26], "sa");

        for count in [1, 5, 9, 10, 26, 27, 36, 60, 200, 676] {
            let codes = generate_hop_codes(count);
            assert_eq!(codes.len(), count);
            assert_eq!(codes.iter().collect::<HashSet<_>>().len(), count, "{count}");
            for i in 0..codes.len() {
                for j in 0..codes.len() {
                    if i != j {
                        assert!(
                            !codes[j].starts_with(&codes[i]),
                            "{count}: {:?} is a prefix of {:?}",
                            codes[i],
                            codes[j]
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn hop_prefix_matching_narrows_and_executes_exact_hint() {
        let codes = generate_hop_codes(36);
        assert_eq!(hop_matches(&codes, "").len(), 36);
        assert_eq!(hop_matches(&codes, "a").len(), 26);
        assert_eq!(hop_matches(&codes, "s").len(), 10);
        assert_eq!(hop_matches(&codes, "aa"), vec![0]);
        assert!(hop_matches(&codes, "zz").is_empty());

        assert_eq!(hop_step(&codes, "", 'a'), HopStep::Narrow("a".into()));
        assert_eq!(hop_step(&codes, "a", 's'), HopStep::Execute(1));
        // After "s" only 10 hints exist in this 36-target set; "sz" is not one.
        assert_eq!(hop_step(&codes, "s", 'z'), HopStep::Ignore);
        assert_eq!(hop_step(&codes, "", 'z'), HopStep::Ignore);
        assert_eq!(hop_step(&codes, "", '1'), HopStep::Ignore);

        // Single-letter codes execute at once when the target list is short.
        let single = generate_hop_codes(9);
        assert_eq!(hop_step(&single, "", 'f'), HopStep::Execute(3));
        assert_eq!(hop_step(&single, "", 'x'), HopStep::Ignore);
    }
}

#[cfg(test)]
mod tab_strip_tests {
    use super::*;
    use core::prelude::v1::test;

    #[test]
    fn tab_strip_shrinks_tabs_and_preserves_window_controls() {
        let wide = tab_strip_layout(px(1200.), 2, false);
        assert!(!wide.overflow);
        assert_eq!(wide.tab, crate::ui::s(220.));
        for pills in [false, true] {
            for (width, count) in [(640., 6), (420., 20), (1120., 15)] {
                let layout = tab_strip_layout(px(width), count, pills);
                assert!(layout.overflow);
                assert!(layout.row + crate::ui::s(60.) <= px(width - 148.));
                assert!(layout.tab >= crate::ui::s(132.));
                assert!(layout.tab <= crate::ui::s(220.));
            }
        }
    }

    #[test]
    fn clipboard_paths_are_parsed_and_detected_as_full_paths() {
        // Unix absolute paths, surrounding whitespace and quotes.
        assert_eq!(parse_clipboard_path("  /tmp/a b  "), Some(PathBuf::from("/tmp/a b")));
        assert_eq!(parse_clipboard_path("\"/home/user/My Docs\""), Some(PathBuf::from("/home/user/My Docs")));
        assert_eq!(parse_clipboard_path("\r\n'/tmp/x'\n"), Some(PathBuf::from("/tmp/x")));
        assert_eq!(parse_clipboard_path("/"), Some(PathBuf::from("/")));

        // file:// URIs, including percent escapes and localhost.
        assert_eq!(parse_clipboard_path("file:///tmp/a%20b"), Some(PathBuf::from("/tmp/a b")));
        assert_eq!(parse_clipboard_path("FILE:///tmp/%D1%84"), Some(PathBuf::from("/tmp/ф")));
        assert_eq!(parse_clipboard_path("file://localhost/tmp/x"), Some(PathBuf::from("/tmp/x")));
        assert_eq!(
            parse_clipboard_path("file:///C:/Users/Me/My%20File.txt"),
            Some(PathBuf::from("C:/Users/Me/My File.txt"))
        );
        assert_eq!(
            parse_clipboard_path("file://server/share/My%20Dir"),
            Some(PathBuf::from(r"\\server\share\My Dir"))
        );

        // Windows drive and UNC paths.
        assert_eq!(parse_clipboard_path(r"C:\Users\Test"), Some(PathBuf::from(r"C:\Users\Test")));
        assert_eq!(parse_clipboard_path(r"d:/work/dir"), Some(PathBuf::from(r"d:/work/dir")));
        assert_eq!(
            parse_clipboard_path(r"\\server\share\dir"),
            Some(PathBuf::from(r"\\server\share\dir"))
        );

        // Cloud and network URIs.
        for uri in [
            "cloud://nas/Docs",
            "sftp://user@host/srv",
            "webdav://host/x",
            "s3://bucket/key",
            "immich://x/y",
            "cloudreve://host/dir",
        ] {
            assert_eq!(parse_clipboard_path(uri), Some(PathBuf::from(uri)), "{uri}");
            assert!(is_full_path_paste(uri), "{uri}");
        }

        // Ordinary text and relative fragments are not full paths.
        for plain in ["", "   ", "hello world", "src/main.rs", "https://example.com/x", "C:relative", "foo: bar"] {
            assert_eq!(parse_clipboard_path(plain), None, "{plain:?}");
            assert!(!is_full_path_paste(plain), "{plain:?}");
        }
        assert_eq!(parse_clipboard_path("/tmp/a\n/tmp/b"), None);

        assert!(is_full_path_paste("/tmp"));
        assert!(is_full_path_paste(r"C:\Windows"));
        assert!(is_full_path_paste(r"\\server\share"));
        assert!(is_full_path_paste("file:///tmp/x"));
        assert!(is_full_path_paste("  \"/tmp/x\"  "));
    }
}

#[cfg(test)]
mod split_drop_tests {
    use super::*;
    use core::prelude::v1::test;

    #[test]
    fn tab_drop_edge_finds_center_edges_and_outside() {
        let bounds = Bounds::new(point(px(100.), px(50.)), size(px(1000.), px(600.)));
        let at = |x: f32, y: f32| point(px(x), px(y));
        assert_eq!(tab_drop_edge(at(600., 350.), bounds), None, "center 56% has no edge");
        assert_eq!(tab_drop_edge(at(150., 350.), bounds), Some(TabDropEdge::Left));
        assert_eq!(tab_drop_edge(at(1050., 350.), bounds), Some(TabDropEdge::Right));
        assert_eq!(tab_drop_edge(at(600., 70.), bounds), Some(TabDropEdge::Top));
        assert_eq!(tab_drop_edge(at(600., 620.), bounds), Some(TabDropEdge::Bottom));
        // Corners choose the closest edge (normalized thresholds differ: 220 px vs 132 px).
        assert_eq!(tab_drop_edge(at(150., 60.), bounds), Some(TabDropEdge::Top));
        assert_eq!(tab_drop_edge(at(1050., 620.), bounds), Some(TabDropEdge::Bottom));
        // Outside the bounds is never a drop edge.
        assert_eq!(tab_drop_edge(at(99., 350.), bounds), None);
        assert_eq!(tab_drop_edge(at(600., 651.), bounds), None);
        assert_eq!(tab_drop_edge(at(50., 10.), bounds), None);
        assert_eq!(tab_drop_edge(at(1300., 900.), bounds), None);
    }

    #[gpui_kit::test]
    fn dropping_a_tab_on_an_edge_splits_and_closes_the_source_tab(cx: &mut gpui_kit::TestAppContext) {
        crate::test_support::init_app(cx);
        cx.update(crate::shelf::init);
        let root = tempfile::tempdir().unwrap();
        let first = root.path().join("first");
        let second = root.path().join("second");
        std::fs::create_dir(&first).unwrap();
        std::fs::create_dir(&second).unwrap();
        let slot: Rc<std::cell::RefCell<Option<Entity<Workspace>>>> = Default::default();
        let (ws_slot, first_path, second_path) = (slot.clone(), first.clone(), second.clone());
        let (_root, vcx) = cx.add_window_view(move |window, cx| {
            let ws = cx.new(|cx| {
                Workspace::build(
                    Some(vec![TabSpec::folder(first_path.clone()), TabSpec::folder(second_path.clone())]),
                    window,
                    cx,
                )
            });
            *ws_slot.borrow_mut() = Some(ws.clone());
            gpui_kit::component::Root::new(ws, window, cx)
        });
        let ws = slot.borrow().clone().unwrap();
        vcx.simulate_resize(size(px(1400.), px(900.)));
        vcx.update(|window, _| window.activate_window());
        vcx.run_until_parked();
        vcx.update(|window, cx| ws.update(cx, |ws, cx| ws.activate(0, window, cx)));
        vcx.run_until_parked();
        assert_eq!(ws.read_with(vcx, |ws, _| ws.tabs.len()), 2);

        vcx.update(|window, cx| {
            ws.update(cx, |ws, cx| ws.drop_tab_to_split(1, 0, TabDropEdge::Right, window, cx));
        });
        vcx.run_until_parked();
        ws.read_with(vcx, |ws, cx| {
            assert_eq!(ws.tabs.len(), 1, "the dragged source tab closes after moving into the split");
            let tab = &ws.tabs[ws.active];
            assert!(tab.layout.is_split(), "dropping on an edge splits the active tab");
            let paths: Vec<PathBuf> = tab.layout.all_panes().iter().map(|p| p.read(cx).path.clone()).collect();
            assert_eq!(paths, vec![first.clone(), second.clone()], "left keeps the active tab, right shows the dragged one");
            assert_eq!(ws.closed_tabs.last().map(|t| t.left.clone()), Some(second.clone()));
        });
    }

    #[gpui_kit::test]
    fn dropping_the_only_tab_on_an_edge_splits_without_closing_it(cx: &mut gpui_kit::TestAppContext) {
        crate::test_support::init_app(cx);
        cx.update(crate::shelf::init);
        let root = tempfile::tempdir().unwrap();
        let only = root.path().join("only");
        std::fs::create_dir(&only).unwrap();
        let slot: Rc<std::cell::RefCell<Option<Entity<Workspace>>>> = Default::default();
        let (ws_slot, only_path) = (slot.clone(), only.clone());
        let (_root, vcx) = cx.add_window_view(move |window, cx| {
            let ws = cx.new(|cx| Workspace::build(Some(vec![TabSpec::folder(only_path.clone())]), window, cx));
            *ws_slot.borrow_mut() = Some(ws.clone());
            gpui_kit::component::Root::new(ws, window, cx)
        });
        let ws = slot.borrow().clone().unwrap();
        vcx.simulate_resize(size(px(1400.), px(900.)));
        vcx.update(|window, _| window.activate_window());
        vcx.run_until_parked();

        vcx.update(|window, cx| {
            ws.update(cx, |ws, cx| ws.drop_tab_to_split(0, 0, TabDropEdge::Bottom, window, cx));
        });
        vcx.run_until_parked();
        ws.read_with(vcx, |ws, cx| {
            assert_eq!(ws.tabs.len(), 1);
            let tab = &ws.tabs[ws.active];
            assert!(tab.layout.is_split());
            let paths: Vec<PathBuf> = tab.layout.all_panes().iter().map(|p| p.read(cx).path.clone()).collect();
            assert_eq!(paths, vec![only.clone(), only.clone()]);
            assert!(ws.closed_tabs.is_empty());
        });
    }

    #[gpui_kit::test]
    fn dragging_an_inactive_tab_to_an_edge_splits_the_previously_active_tab(cx: &mut gpui_kit::TestAppContext) {
        crate::test_support::init_app(cx);
        cx.update(crate::shelf::init);
        let root = tempfile::tempdir().unwrap();
        let first = root.path().join("first");
        let second = root.path().join("second");
        std::fs::create_dir(&first).unwrap();
        std::fs::create_dir(&second).unwrap();
        let slot: Rc<std::cell::RefCell<Option<Entity<Workspace>>>> = Default::default();
        let (ws_slot, first_path, second_path) = (slot.clone(), first.clone(), second.clone());
        let (_root, vcx) = cx.add_window_view(move |window, cx| {
            let ws = cx.new(|cx| {
                Workspace::build(
                    Some(vec![TabSpec::folder(first_path.clone()), TabSpec::folder(second_path.clone())]),
                    window,
                    cx,
                )
            });
            *ws_slot.borrow_mut() = Some(ws.clone());
            gpui_kit::component::Root::new(ws, window, cx)
        });
        let ws = slot.borrow().clone().unwrap();
        vcx.simulate_resize(size(px(1400.), px(900.)));
        vcx.update(|window, cx| {
            window.activate_window();
            ws.update(cx, |ws, cx| ws.activate(0, window, cx));
        });
        vcx.run_until_parked();
        vcx.update(|window, cx| window.draw(cx).clear(cx));
        assert_eq!(ws.read_with(vcx, |ws, _| ws.active), 0, "tab 0 starts active before dragging inactive tab 1");
        let tab = vcx.debug_bounds("tab-1").expect("second tab is drawn");
        let area = vcx.debug_bounds("tab-split-area").expect("pane area is drawn");
        let none = Modifiers::default();
        let start = tab.center();
        // A real press activates tab 2 before the drag starts; the split must
        // still use tab 1 (previously active) and tab 2 (dragged) without
        // duplicating tab 2.
        vcx.simulate_mouse_down(start, MouseButton::Left, none);
        vcx.simulate_mouse_move(point(start.x + px(24.), start.y + px(28.)), MouseButton::Left, none);
        assert!(vcx.update(|_, cx| cx.has_active_drag()), "the tab drag must start");
        let edge = point(area.origin.x + area.size.width - px(18.), area.origin.y + area.size.height * 0.5);
        vcx.simulate_mouse_move(edge, MouseButton::Left, none);
        vcx.simulate_mouse_up(edge, MouseButton::Left, none);
        vcx.run_until_parked();
        ws.read_with(vcx, |ws, cx| {
            assert_eq!(ws.tabs.len(), 1, "the dragged source tab closes after moving into the split");
            let tab = &ws.tabs[ws.active];
            assert!(tab.layout.is_split(), "dropping on an edge splits the previously active tab");
            let paths: Vec<PathBuf> = tab.layout.all_panes().iter().map(|p| p.read(cx).path.clone()).collect();
            assert_eq!(
                paths,
                vec![first.clone(), second.clone()],
                "the previously active tab stays on the left and the dragged tab opens on the right"
            );
            assert_eq!(ws.closed_tabs.last().map(|t| t.left.clone()), Some(second.clone()));
        });
    }
}

#[cfg(test)]
mod onboarding_tests {
    use super::{latest_changelog_section, parse_semver, should_prompt_default_fm, should_show_whats_new};
    use core::prelude::v1::test;

    #[test]
    fn changelog_parser_reads_top_release_and_caps_bullets() {
        let markdown = "# Changelog\n\nIntro.\n\n## [1.2.3] - 2026-01-02\n\n### Fixed\n\n- **First** `item`\n- Second item\n\n## [1.2.2] - 2026-01-01\n\n- Old item\n";
        let (heading, bullets) = latest_changelog_section(markdown).unwrap();
        assert_eq!(heading, "[1.2.3] - 2026-01-02");
        assert_eq!(bullets, vec!["First item".to_string(), "Second item".to_string()]);

        let mut many = String::from("## [9.0.0] - 2026-01-01\n\n");
        for i in 0..20 {
            many.push_str(&format!("- item {i}\n"));
        }
        let (_, bullets) = latest_changelog_section(&many).unwrap();
        assert_eq!(bullets.len(), 12, "release highlights are capped");
        assert_eq!(bullets[0], "item 0");
        assert_eq!(bullets[11], "item 11");
        assert!(latest_changelog_section("# No release heading\n- bullet").is_none());

        let (ru_heading, ru_bullets) = latest_changelog_section(include_str!("../CHANGELOG.ru.md")).unwrap();
        assert!(!ru_heading.is_empty());
        assert!(!ru_bullets.is_empty());
        let (en_heading, en_bullets) = latest_changelog_section(include_str!("../CHANGELOG.md")).unwrap();
        assert!(!en_heading.is_empty());
        assert!(!en_bullets.is_empty());
    }

    #[test]
    fn whats_new_only_shows_after_upgrade_when_enabled() {
        assert_eq!(parse_semver("0.8.0"), Some((0, 8, 0)));
        assert_eq!(parse_semver("v1.2.3-beta.1"), Some((1, 2, 3)));
        assert_eq!(parse_semver("2.3.4+build"), Some((2, 3, 4)));
        assert_eq!(parse_semver("bad"), None);
        assert_eq!(parse_semver("1.2"), None);

        // Brand-new install: empty last_seen and no existing config stays quiet.
        assert!(!should_show_whats_new("", "0.8.0", true, false), "a brand-new install stays quiet");
        // Legacy existing profile upgrading from a version without last_seen_version.
        assert!(should_show_whats_new("", "0.8.0", true, true));
        assert!(!should_show_whats_new("", "0.8.0", false, true), "the setting can turn it off");
        // Upgrades, same version and downgrades.
        assert!(should_show_whats_new("0.7.2", "0.8.0", true, false));
        assert!(should_show_whats_new("0.7.2", "0.8.0", true, true));
        assert!(!should_show_whats_new("0.8.0", "0.8.0", true, true));
        assert!(!should_show_whats_new("0.8.0", "0.7.2", true, true), "a downgrade never shows What's New");
        assert!(!should_show_whats_new("0.7.2", "0.8.0", false, true), "the setting can turn it off");
        assert!(!should_show_whats_new("not-a-version", "0.8.0", true, true));
    }

    #[test]
    fn default_fm_prompt_only_for_new_windows_profiles() {
        assert!(should_prompt_default_fm(false, false, true));
        assert!(!should_prompt_default_fm(true, false, true), "already prompted once");
        assert!(!should_prompt_default_fm(false, true, true), "already the default");
        assert!(!should_prompt_default_fm(false, false, false), "Windows-only opt-in");
    }
}

#[cfg(test)]
mod input_history_tests {
    use super::InputHistory;
    use core::prelude::v1::test;

    #[test]
    fn push_dedups_moves_repeats_to_end_and_caps_entries() {
        let mut h = InputHistory::default();
        h.push("a");
        h.push("b");
        h.push("a");
        assert_eq!(h.entries, ["b", "a"]);
        for i in 0..60 {
            h.push(&format!("v{i}"));
        }
        assert_eq!(h.entries.len(), 50);
        assert_eq!(h.entries.first().map(String::as_str), Some("v10"));
        assert_eq!(h.entries.last().map(String::as_str), Some("v59"));
        h.push("   ");
        assert_eq!(h.entries.len(), 50);
    }

    #[test]
    fn address_glob_query_detects_masks_and_skips_paths_and_uris() {
        use super::is_address_glob_query;
        assert!(is_address_glob_query("*.jpg"));
        assert!(is_address_glob_query("*invoice*"));
        assert!(is_address_glob_query("report_?.pdf"));
        assert!(!is_address_glob_query(""));
        assert!(!is_address_glob_query("plain"));
        assert!(!is_address_glob_query("/tmp/*.jpg"));
        assert!(!is_address_glob_query(r"C:\Photos\*.png"));
        assert!(!is_address_glob_query("https://example.com/?q=1"));
        assert!(!is_address_glob_query("@work*"));
        assert!(!is_address_glob_query(">ls *.rs"));
    }

    #[test]
    fn prev_next_walk_and_restore_the_draft() {
        let mut h = InputHistory::default();
        h.push("one");
        h.push("two");
        h.push("three");
        assert_eq!(h.prev("draft").as_deref(), Some("three"));
        assert_eq!(h.prev("three").as_deref(), Some("two"));
        assert_eq!(h.prev("two").as_deref(), Some("one"));
        assert_eq!(h.prev("one"), None);
        assert_eq!(h.next().as_deref(), Some("two"));
        assert_eq!(h.next().as_deref(), Some("three"));
        assert_eq!(h.next().as_deref(), Some("draft"));
        assert_eq!(h.next(), None);
        // Editing (or reset) starts again from the newest entry with a fresh draft.
        h.reset();
        assert_eq!(h.next(), None);
        assert_eq!(h.prev("new draft").as_deref(), Some("three"));
        assert_eq!(h.next().as_deref(), Some("new draft"));
    }

    #[test]
    fn empty_history_never_navigates() {
        let mut h = InputHistory::default();
        assert_eq!(h.prev("x"), None);
        assert_eq!(h.next(), None);
        h.push("");
        assert!(h.entries.is_empty());
    }
}

#[cfg(test)]
mod embedded_tool_tests {
    use super::{Entity, NewTab, OpenOrganizer, Rc, TabSpec, Workspace};
    use gpui_kit::AppContext as _;

    #[gpui_kit::test]
    fn esc_and_tab_shortcuts_close_embedded_tool_opened_from_keyboard(cx: &mut gpui_kit::TestAppContext) {
        crate::test_support::init_app(cx);
        cx.update(crate::shelf::init);
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().to_path_buf();
        let slot: Rc<std::cell::RefCell<Option<Entity<Workspace>>>> = Default::default();
        let (ws_slot, opened) = (slot.clone(), path.clone());
        let (_root, vcx) = cx.add_window_view(move |window, cx| {
            let ws = cx.new(|cx| Workspace::build(Some(vec![TabSpec::folder(opened)]), window, cx));
            *ws_slot.borrow_mut() = Some(ws.clone());
            gpui_kit::component::Root::new(ws, window, cx)
        });
        let ws = slot.borrow().clone().unwrap();
        vcx.update(|window, _| window.activate_window());
        vcx.run_until_parked();

        // Focus starts on the file pane; opening Organizer from keyboard must move
        // focus onto Workspace so the very first Escape closes it without a click.
        ws.update_in(vcx, |ws, window, cx| ws.on_open_organizer(&OpenOrganizer, window, cx));
        vcx.run_until_parked();
        assert!(ws.read_with(vcx, |ws, _| ws.tool_view.is_some()), "organizer opened embedded");

        vcx.simulate_keystrokes("escape");
        vcx.run_until_parked();
        ws.read_with(vcx, |ws, _| {
            assert!(ws.tool_view.is_none(), "first Escape must close the embedded tool");
        });
        let pane_focused = vcx.update(|window, cx| {
            let pane_fh = ws.read(cx).pane().read(cx).focus_handle();
            pane_fh.is_focused(window)
        });
        assert!(pane_focused, "closing embedded tool must restore focus to the active pane");

        // Opening a new tab via keyboard (`Ctrl+T` / `NewTab`) while an embedded
        // tool is active must close the overlay so the new tab is visible.
        ws.update_in(vcx, |ws, window, cx| ws.on_open_organizer(&OpenOrganizer, window, cx));
        vcx.run_until_parked();
        assert!(ws.read_with(vcx, |ws, _| ws.tool_view.is_some()));
        ws.update_in(vcx, |ws, window, cx| ws.on_new_tab(&NewTab, window, cx));
        vcx.run_until_parked();
        ws.read_with(vcx, |ws, _| {
            assert!(ws.tool_view.is_none(), "NewTab must close embedded tool overlay");
            assert_eq!(ws.tabs.len(), 2);
        });
    }
}

#[core::prelude::v1::test]
fn sibling_dirs_match_stable_sort_across_cutoff() {
    for n in [0, 1, 100, 999, 1000, 1001, 4096] {
        let paths: Vec<_> = (0..n)
            .map(|i| {
                let name = ["Été", "ÉTÉ", "ЛИСА", "лиса", "fox", "FOX"][i % 6];
                PathBuf::from(format!("parent-{i}/{name}"))
            })
            .collect();
        let mut expected = paths.clone();
        expected.sort_by_key(|p| fs::display_name(p).to_lowercase());
        expected.truncate(1000);
        assert_eq!(first_sibling_dirs(paths.into_iter()), expected);
    }
}

#[cfg(all(test, target_os = "linux"))]
mod window_frame_tests {
    use super::{TabSpec, Workspace};
    use gpui_kit::{AppContext as _, Decorations, Tiling, VisualContext as _, point, px, size};

    /// The window root draws the client-side frame; the workspace fills all
    /// of its inside and adds no second frame.
    #[gpui_kit::test]
    fn client_decorated_workspace_has_one_frame(cx: &mut gpui_kit::TestAppContext) {
        crate::test_support::init_app(cx);
        cx.update(crate::shelf::init);
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().to_path_buf();
        let (_root, vcx) = cx.add_window_view(move |window, cx| {
            let ws = cx.new(|cx| Workspace::build(Some(vec![TabSpec::folder(path)]), window, cx));
            gpui_kit::component::Root::new(ws, window, cx)
        });
        let window_size = size(px(1600.), px(900.));
        vcx.simulate_resize(window_size);
        let handle = vcx.window_handle();
        vcx.simulate_window_decorations_change(handle, Decorations::Client { tiling: Tiling::default() });
        vcx.run_until_parked();
        vcx.update(|window, cx| {
            window.refresh();
            window.draw(cx).clear(cx);
        });

        let content = vcx.debug_bounds("workspace-content").expect("workspace is drawn");
        let shadow = vcx.update(|window, _| gpui_kit::component::window_paddings(window));
        assert!(shadow.left > px(0.) && shadow.top > px(0.), "client decorations have a shadow: {shadow:?}");
        // The frame's own border, inside the shadow.
        let border = px(1.);
        assert_eq!(content.origin, point(shadow.left + border, shadow.top + border));
        assert_eq!(
            content.size,
            size(
                window_size.width - shadow.left - shadow.right - border * 2.,
                window_size.height - shadow.top - shadow.bottom - border * 2.,
            )
        );
    }
}
