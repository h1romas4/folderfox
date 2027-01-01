//! Tests for `FilePane`.

#[cfg(test)]
mod grid_cache_tests {
    use super::super::*;
    use core::prelude::v1::test;

    #[gpui_kit::test]
    fn navigate_during_async_search_invalidates_grid_cache_and_loads_target(cx: &mut gpui_kit::TestAppContext) {
        cx.executor().allow_parking();
        cx.update(|cx| {
            gpui_kit::init(cx);
            cx.set_global(crate::settings::General::default());
            crate::motion::init(cx);
            crate::place_names::init(cx);
            crate::tags::init(cx);
            crate::prop_chooser::init(cx);
            icons::IconCache::init(cx);
            crate::preview::ThumbCache::init(cx);
        });

        let base = std::env::temp_dir().join(format!("folderfox-pane-nav-{}", std::process::id()));
        let dir_a = base.join("a");
        let dir_b = base.join("b");
        let _ = std::fs::remove_dir_all(&base);
        std::fs::create_dir_all(&dir_a).unwrap();
        std::fs::create_dir_all(&dir_b).unwrap();
        for i in 0..5 {
            std::fs::write(dir_a.join(format!("alpha_{i}.txt")), b"a").unwrap();
        }
        for i in 0..2 {
            std::fs::write(dir_b.join(format!("beta_{i}.txt")), b"b").unwrap();
        }

        let dir_a_init = dir_a.clone();
        let win = cx.add_window(|window, cx| FilePane::new(dir_a_init, window, cx));
        cx.run_until_parked();

        // Populate real grid lines in `dir_a`, then kick off an async search and immediately navigate to `dir_b`.
        let dir_b_nav = dir_b.clone();
        let _ = win.update(cx, |pane, window, cx| {
            assert_eq!(pane.listing.rows.len(), 5);
            pane.build_lines(2);
            assert_eq!(pane.lines.len(), 3, "5 items at 2 cols = 3 grid lines");
            let rev_before = pane.rows_rev;

            pane.search("alpha".into(), window, cx);
            assert!(pane.is_search());
            assert!(pane.lines.is_empty(), "starting search must invalidate grid lines immediately");
            assert_eq!(pane.lines_key, (u64::MAX, 0, 0));
            assert_ne!(pane.rows_rev, rev_before);

            // Navigate away while the async search is still in flight.
            pane.navigate(dir_b_nav, window, cx);
            assert!(!pane.is_search(), "navigating must leave search mode");
            assert!(pane.lines.is_empty(), "navigating must clear cached grid lines immediately");
            assert!(pane.listing.display.is_empty());
        });

        cx.run_until_parked();

        // After `dir_b` finishes loading, no stale `dir_a` search results may appear, and grid lines rebuild for `dir_b`.
        let _ = win.update(cx, |pane, window, cx| {
            assert_eq!(pane.path, dir_b);
            assert!(!pane.is_search());
            assert_eq!(pane.listing.rows.len(), 2);
            pane.build_lines(2);
            assert_eq!(pane.lines.len(), 1, "2 items at 2 cols = 1 grid line");

            // Also verify navigating to the SAME folder exits active search mode.
            pane.search("beta".into(), window, cx);
            assert!(pane.is_search());
            pane.navigate(dir_b.clone(), window, cx);
            assert!(!pane.is_search(), "navigating to current folder must exit search");
        });

        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn audit8_coalesce() {
        let f = |size| Entry::new("edited.txt".into(), false, false, size, None);
        let updates = vec![
            ("edited.txt".into(), Some(f(2))),
            ("edited.txt".into(), None),
        ];
        let r = apply_watch_patch(&[f(1)], updates);
        assert!(r.is_empty(), "deleted file survived queued modify + delete: {r:?}");
        // Two edits for the same name must produce a single entry with the last version.
        let r2 = apply_watch_patch(
            &[f(1)],
            vec![("edited.txt".into(), Some(f(2))), ("edited.txt".into(), Some(f(3)))],
        );
        assert_eq!(r2.len(), 1);
        assert_eq!(r2[0].size, 3);
    }

    #[gpui_kit::test]
    fn audit8_filter_while_patching(cx: &mut gpui_kit::TestAppContext) {
        cx.executor().allow_parking();
        cx.update(|cx| {
            gpui_kit::init(cx);
            cx.set_global(crate::settings::General::default());
            crate::motion::init(cx);
            crate::place_names::init(cx);
            crate::tags::init(cx);
            crate::prop_chooser::init(cx);
            icons::IconCache::init(cx);
            crate::preview::ThumbCache::init(cx);
        });
        let d = std::env::temp_dir().join(format!("audit8-watch-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        let win = cx.add_window(|w, c| FilePane::new(d.clone(), w, c));
        cx.run_until_parked();
        win.update(cx, |pane, _, c| {
            let entries = (0..ASYNC_REBUILD_MIN)
                .map(|i| Entry::new(format!("f{i}.txt"), false, false, 10, None))
                .collect::<Vec<_>>();
            pane.listing.entries = Arc::new(entries);
            pane.listing.rebuild();
            pane.patch_listing(&d, vec![("f3.txt".into(), None)], c);
            assert!(pane.patch_busy);
            pane.set_filter("f1".into(), c);
            // Also toggle sort while the patch is still running.
            pane.sort_by(COL_SIZE, c);
        })
        .unwrap();
        cx.run_until_parked();
        win.update(cx, |pane, _, c| {
            pane.patch_listing(&d, vec![("f5.txt".into(), None)], c);
        })
        .unwrap();
        cx.run_until_parked();
        let state = win
            .update(cx, |pane, _, _| {
                (
                    pane.patch_busy,
                    pane.pending_watch_patch.len(),
                    pane.listing.entries.len(),
                    pane.listing.filter.clone(),
                )
            })
            .unwrap();
        let _ = std::fs::remove_dir_all(&d);
        assert_eq!(state, (false, 0, ASYNC_REBUILD_MIN - 2, "f1".to_string()));
    }

    fn mark(key: &str, row: usize, sel_rev: u64) -> CursorMark {
        CursorMark { key: Some(key.into()), row: Some(row), sel_rev }
    }

    fn goal(cursor: Option<&str>, seen: CursorMark) -> RebuildGoal {
        RebuildGoal { cursor_name: cursor.map(Into::into), seen, ..Default::default() }
    }

    #[test]
    fn rebuild_keeps_a_cursor_moved_meanwhile() {
        // Untouched: the remembered item, also one to select after a rename.
        let mut g = goal(Some("renamed"), mark("old", 3, 1));
        g.fallback_row = Some(3);
        g.settle(mark("old", 3, 1));
        assert_eq!((g.cursor_name.as_deref(), g.fallback_row, g.moved), (Some("renamed"), Some(3), false));
        // Moved: the item under the cursor now, with its row as the fallback.
        g.settle(mark("other", 7, 2));
        assert_eq!((g.cursor_name.as_deref(), g.fallback_row, g.moved), (Some("other"), Some(7), true));
        // Only the selection changed: the cursor stays where it is as well.
        let mut g = goal(Some("renamed"), mark("old", 3, 1));
        g.settle(mark("old", 3, 2));
        assert_eq!((g.cursor_name.as_deref(), g.fallback_row, g.moved), (Some("old"), None, true));
        // No cursor on screen (the folder is just opening): nothing was moved.
        let mut g = goal(Some("child"), CursorMark::default());
        g.settle(CursorMark { sel_rev: 5, ..Default::default() });
        assert_eq!((g.cursor_name.as_deref(), g.moved), (Some("child"), false));
    }

    #[test]
    fn newer_rebuild_takes_over_the_unfinished_one() {
        // A folder is opening; a quiet refresh comes before its first rows.
        let opening = RebuildGoal { select_first: true, reveal: true, fresh: true, ..Default::default() };
        let mut g = RebuildGoal::default();
        g.supersede(opening);
        assert!(g.select_first && g.reveal && g.fresh && !g.moved);
        // The item to select after a rename outlives a sort by another column.
        let mut g = goal(Some("old"), mark("old", 3, 1));
        g.supersede(goal(Some("renamed"), mark("old", 3, 1)));
        assert_eq!(g.cursor_name.as_deref(), Some("renamed"));
        // ... but not a cursor the user has moved since.
        let mut g = goal(Some("other"), mark("other", 7, 2));
        g.supersede(goal(Some("renamed"), mark("old", 3, 1)));
        assert_eq!((g.cursor_name.as_deref(), g.moved), (Some("other"), true));
        // A name the newer rebuild asks for itself wins.
        let mut g = goal(Some("created"), mark("old", 3, 1));
        g.supersede(goal(Some("renamed"), mark("old", 3, 1)));
        assert_eq!(g.cursor_name.as_deref(), Some("created"));
    }

    #[test]
    fn typed_filter_waits_only_in_big_folders() {
        assert_eq!(filter_delay(FILTER_DEBOUNCE_MIN - 1, "a"), None);
        assert_eq!(filter_delay(FILTER_DEBOUNCE_MIN, "a"), Some(FILTER_DEBOUNCE));
        assert_eq!(filter_delay(FILTER_DEBOUNCE_MIN, ""), None, "clearing the filter never waits");
    }

    #[test]
    fn git_status_waits_for_a_pause_but_not_forever() {
        assert_eq!(git_delay(Duration::ZERO), GIT_DEBOUNCE);
        assert_eq!(git_delay(GIT_DEBOUNCE_MAX - Duration::from_millis(100)), Duration::from_millis(100));
        assert_eq!(git_delay(GIT_DEBOUNCE_MAX * 2), Duration::ZERO);
    }

    #[gpui_kit::test]
    fn watcher_burst_reads_the_git_status_once(cx: &mut gpui_kit::TestAppContext) {
        let dir = tempfile::tempdir().unwrap();
        let win = pane_with(3, dir.path(), cx);
        // Not a repository: reading the status clears this mark.
        let stale = HashMap::from([("f0.txt".to_string(), 'M')]);
        let patch = |cx: &mut gpui_kit::TestAppContext| {
            win.update(cx, |pane, _, cx| {
                let changed = Entry::new("f1.txt".into(), false, false, 1, None);
                pane.patch_listing(dir.path(), vec![("f1.txt".into(), Some(changed))], cx);
            })
            .unwrap();
        };
        let wait = |cx: &mut gpui_kit::TestAppContext, time| {
            cx.executor().advance_clock(time);
            cx.run_until_parked();
            win.update(cx, |pane, _, _| (pane.git.is_empty(), pane.git_later.is_some())).unwrap()
        };
        win.update(cx, |pane, _, _| pane.git = stale.clone()).unwrap();
        patch(cx);
        assert_eq!(wait(cx, GIT_DEBOUNCE * 2 / 3), (false, true));
        patch(cx);
        assert_eq!(wait(cx, GIT_DEBOUNCE * 2 / 3), (false, true), "the second change starts the wait again");
        assert_eq!(wait(cx, GIT_DEBOUNCE), (true, false));

        // Changes that never pause do not put it off for good.
        win.update(cx, |pane, _, _| pane.git = stale.clone()).unwrap();
        let step = GIT_DEBOUNCE / 2;
        let steps = (0..100).take_while(|_| {
            patch(cx);
            !wait(cx, step).0
        });
        assert!(step * steps.count() as u32 <= GIT_DEBOUNCE_MAX);

        // Asked for directly, it does not wait and replaces the timer.
        win.update(cx, |pane, _, _| pane.git = stale).unwrap();
        patch(cx);
        win.update(cx, |pane, _, cx| pane.refresh_git(cx)).unwrap();
        assert_eq!(wait(cx, Duration::ZERO), (true, false));
    }

    #[gpui_kit::test]
    fn archive_is_looked_up_on_a_worker_then_opened(cx: &mut gpui_kit::TestAppContext) {
        let dir = tempfile::tempdir().unwrap();
        let zip = dir.path().join("a.zip");
        folderfox_archive::zip_arc::write_aes256_entry(&zip, "inside.txt", b"hello", "secret").unwrap();
        let win = pane_with(0, dir.path(), cx);
        let open = |cx: &mut gpui_kit::TestAppContext| {
            win.update(cx, |pane, window, cx| {
                pane.listing.entries = Arc::new(vec![Entry::new("a.zip".into(), false, false, 1, None)]);
                pane.listing.rebuild();
                pane.open_row(0, window, cx);
                assert_eq!(pane.path, dir.path(), "not on the window's thread");
            })
            .unwrap();
        };
        open(cx);
        cx.run_until_parked();
        assert_eq!(win.update(cx, |pane, _, _| pane.path.clone()).unwrap(), zip);

        // The pane went elsewhere meanwhile: it is not pulled away.
        let other = tempfile::tempdir().unwrap();
        win.update(cx, |pane, window, cx| pane.navigate(dir.path().into(), window, cx)).unwrap();
        cx.run_until_parked();
        open(cx);
        win.update(cx, |pane, window, cx| pane.navigate(other.path().into(), window, cx)).unwrap();
        cx.run_until_parked();
        assert_eq!(win.update(cx, |pane, _, _| pane.path.clone()).unwrap(), other.path());
    }

    #[test]
    fn late_shortcut_target_does_not_pull_the_pane_away() {
        let dir = || Some(PathBuf::from("/target"));
        assert_eq!(shortcut_action(dir(), true, false), ShortcutAction::Enter("/target".into()));
        assert_eq!(shortcut_action(dir(), false, false), ShortcutAction::Ignore);
        assert_eq!(shortcut_action(None, true, true), ShortcutAction::Launch);
        assert_eq!(shortcut_action(None, false, false), ShortcutAction::Launch);
        assert_eq!(shortcut_action(None, false, true), ShortcutAction::Ignore, "a file chooser moved on");
    }

    fn numbered(count: usize) -> Vec<Entry> {
        (0..count).map(|i| Entry::new(format!("f{i}.txt"), false, false, 10, None)).collect()
    }

    /// A pane on an empty folder filled with `count` made-up entries.
    fn pane_with(count: usize, dir: &Path, cx: &mut gpui_kit::TestAppContext) -> WindowHandle<FilePane> {
        crate::test_support::init_app(cx);
        let win = cx.add_window(|w, c| FilePane::new(dir.to_path_buf(), w, c));
        cx.run_until_parked();
        win.update(cx, |pane, _, _| {
            pane.listing.entries = Arc::new(numbered(count));
            pane.listing.rebuild();
        })
        .unwrap();
        win
    }

    #[gpui_kit::test]
    fn selected_local_files_matches_display_order(cx: &mut gpui_kit::TestAppContext) {
        let dir = tempfile::tempdir().unwrap();
        let win = pane_with(0, dir.path(), cx);
        win.update(cx, |pane, _, _| {
            let mut entries = numbered(600);
            entries[1] = Entry::new("..".into(), true, false, 0, None);
            entries[2] = Entry::new("folder".into(), true, false, 0, None);
            entries[599] = Entry::new("f0.txt".into(), false, false, 10, None);
            let l = &mut pane.listing;
            l.view = Arc::new(entries);
            l.rows = (0..600).collect();
            l.rows[3..599].reverse();
            l.row_index = listing::row_index(&l.view, &l.rows);
            for (start, stride) in [(0, 1), (0, 13), (500, 2), (599, 1), (600, 1)] {
                pane.selected = pane.listing.view.iter().skip(start).step_by(stride).map(Entry::key).collect();
                pane.selected.insert("missing".into());
                let expected: Vec<_> = pane.selected_entries().into_iter().filter_map(|e| {
                    let path = pane.entry_path(e);
                    pane.is_comparable_local_file(&path, e.is_dir).then_some(path)
                }).collect();
                for max in [0, 1, 3, 64, 65, usize::MAX] {
                    let count = if max == 0 { expected.len() } else { max.min(expected.len()) };
                    assert_eq!(pane.selected_local_files(max), expected[..count]);
                }
            }
        }).unwrap();
    }

    #[gpui_kit::test]
    fn background_sort_keeps_the_cursor_moved_meanwhile(cx: &mut gpui_kit::TestAppContext) {
        let dir = tempfile::tempdir().unwrap();
        let win = pane_with(ASYNC_REBUILD_MIN, dir.path(), cx);
        win.update(cx, |pane, _, cx| {
            pane.set_cursor(5, false, cx);
            // The name column is sorted already: this turns the order around.
            pane.sort_by(COL_NAME, cx);
            assert!(pane._rebuild_task.is_some(), "sorted on a worker");
            pane.set_cursor(20, false, cx);
        })
        .unwrap();
        cx.run_until_parked();
        win.update(cx, |pane, _, _| {
            assert!(pane._rebuild_task.is_none());
            assert_eq!(pane.cursor_entry().unwrap().name, "f20.txt");
            assert_eq!(pane.cursor, Some(ASYNC_REBUILD_MIN - 21));
            assert_eq!(pane.anchor, pane.cursor);
            assert_eq!(pane.selected, HashSet::from(["f20.txt".to_string()]));
        })
        .unwrap();
    }

    #[gpui_kit::test]
    fn patch_growing_past_the_async_limit_keeps_the_rows_usable(cx: &mut gpui_kit::TestAppContext) {
        for frozen in [false, true] {
            let dir = tempfile::tempdir().unwrap();
            let win = pane_with(ASYNC_REBUILD_MIN - 1, dir.path(), cx);
            win.update(cx, |pane, window, cx| {
                pane.freeze_order = frozen;
                pane.set_cursor(5, false, cx);
                assert!(Arc::ptr_eq(&pane.listing.entries, &pane.listing.view), "the case that used to drop `view`");
                let new = |name: &str| (name.to_string(), Some(Entry::new(name.into(), false, false, 1, None)));
                pane.patch_listing(dir.path(), vec![new("new1.txt"), new("new2.txt")], cx);
                assert_eq!(pane.listing.entries.len(), ASYNC_REBUILD_MIN + 1);
                assert!(pane._rebuild_task.is_some(), "sorted on a worker");

                // Until the worker is done the old rows stay on screen and work.
                assert_eq!(pane.listing.rows.len(), ASYNC_REBUILD_MIN - 1);
                assert!((0..pane.listing.rows.len()).all(|r| pane.listing.entry(r).is_some()));
                assert_eq!(pane.cursor_entry().unwrap().name, "f5.txt");
                pane.on_select_same_ext(&SelectSameExt, window, cx);
                assert_eq!(pane.selected.len(), ASYNC_REBUILD_MIN - 1);
                pane.on_invert_selection(&InvertSelection, window, cx);
                assert!(pane.selected.is_empty());
                pane.on_select_all(&SelectAll, window, cx);
                assert_eq!(pane.selected.len(), ASYNC_REBUILD_MIN - 1);
            })
            .unwrap();
            cx.run_until_parked();
            win.update(cx, |pane, _, _| {
                assert!(pane._rebuild_task.is_none());
                assert_eq!(pane.listing.rows.len(), ASYNC_REBUILD_MIN + 1);
                assert!(pane.listing.row_of("new1.txt").is_some() && pane.listing.row_of("new2.txt").is_some());
                assert_eq!(pane.cursor_entry().unwrap().name, "f5.txt");
            })
            .unwrap();
        }
    }

    #[gpui_kit::test]
    fn stale_row_indices_are_skipped(cx: &mut gpui_kit::TestAppContext) {
        let dir = tempfile::tempdir().unwrap();
        let win = pane_with(3, dir.path(), cx);
        win.update(cx, |pane, window, cx| {
            pane.listing.view = Arc::new(numbered(1));
            assert_eq!(pane.listing.entry(0).unwrap().name, "f0.txt");
            assert!(pane.listing.entry(1).is_none());
            pane.on_select_all(&SelectAll, window, cx);
            assert_eq!(pane.selected, HashSet::from(["f0.txt".to_string()]));
            pane.on_invert_selection(&InvertSelection, window, cx);
            assert!(pane.selected.is_empty());
            pane.cursor = Some(2);
            pane.on_select_same_ext(&SelectSameExt, window, cx);
            assert!(pane.selected.is_empty(), "no item under the cursor, nothing to compare with");
        })
        .unwrap();
    }

    #[gpui_kit::test]
    fn password_retry_extracts_into_the_original_folder(cx: &mut gpui_kit::TestAppContext) {
        crate::test_support::init_app(cx);
        let root = tempfile::tempdir().unwrap();
        let (first, second) = (root.path().join("first"), root.path().join("second"));
        std::fs::create_dir(&first).unwrap();
        std::fs::create_dir(&second).unwrap();
        let zip = first.join("locked.zip");
        folderfox_archive::zip_arc::write_aes256_entry(&zip, "inside.txt", b"hello", "secret").unwrap();

        let slot: Rc<std::cell::RefCell<Option<Entity<FilePane>>>> = Default::default();
        let (pane_slot, opened) = (slot.clone(), first.clone());
        let (_root, vcx) = cx.add_window_view(move |window, cx| {
            let pane = cx.new(|cx| FilePane::new(opened, window, cx));
            *pane_slot.borrow_mut() = Some(pane.clone());
            gpui_kit::component::Root::new(pane, window, cx)
        });
        let pane = slot.borrow().clone().unwrap();
        vcx.run_until_parked();
        // The jobs run on threads of their own.
        let wait = |vcx: &mut gpui_kit::VisualTestContext, done: &dyn Fn(&mut gpui_kit::VisualTestContext) -> bool| {
            for _ in 0..500 {
                vcx.run_until_parked();
                if done(vcx) {
                    return true;
                }
                std::thread::sleep(Duration::from_millis(20));
            }
            false
        };
        let asked = |vcx: &mut gpui_kit::VisualTestContext| vcx.update(|window, cx| window.has_active_dialog(cx));

        // The pane has gone elsewhere by the time the password is asked for.
        vcx.update(|window, cx| {
            pane.update(cx, |p, cx| {
                p.unpack(vec![zip.clone()], false, window, cx);
                p.navigate(second.clone(), window, cx);
            })
        });
        assert!(wait(vcx, &asked), "asks for the password");

        // A wrong password first: the folder must outlive every retry.
        vcx.simulate_input("wrong");
        vcx.simulate_keystrokes("enter");
        assert!(wait(vcx, &asked), "asks again after a wrong password");
        vcx.simulate_input("secret");
        vcx.simulate_keystrokes("enter");
        let out = first.join("inside.txt");
        assert!(wait(vcx, &|_| out.is_file() || second.join("inside.txt").exists()), "extracted");
        assert!(out.is_file(), "into the folder it was started in");
        assert!(!second.join("inside.txt").exists(), "not into the folder open now");
        assert_eq!(pane.read_with(vcx, |p, _| p.path.clone()), second);
    }

    #[gpui_kit::test]
    fn big_read_ahead_listing_is_sorted_on_a_worker(cx: &mut gpui_kit::TestAppContext) {
        let root = tempfile::tempdir().unwrap();
        let big = root.path().join("big");
        std::fs::create_dir(&big).unwrap();
        for name in ["a.txt", "b.txt"] {
            std::fs::write(big.join(name), "x").unwrap();
        }
        let win = pane_with(0, root.path(), cx);
        win.update(cx, |pane, window, cx| {
            read_ahead_put(&big, numbered(ASYNC_REBUILD_MIN));
            pane.navigate(big.clone(), window, cx);
            assert!(pane._rebuild_task.is_some(), "not sorted on the window's thread");
            assert!(pane.listing.rows.is_empty() && pane.first_rows_pending());
        })
        .unwrap();
        cx.run_until_parked();
        win.update(cx, |pane, _, _| {
            // The quiet refresh brought what is on disk; the cursor waits on
            // the first row as in any folder just opened.
            assert_eq!(pane.listing.rows.len(), 2);
            assert_eq!(pane.cursor, Some(0));
            assert!(!pane.first_rows_pending());
        })
        .unwrap();
    }

    #[gpui_kit::test]
    fn typed_filter_is_applied_after_a_pause(cx: &mut gpui_kit::TestAppContext) {
        let dir = tempfile::tempdir().unwrap();
        let win = pane_with(FILTER_DEBOUNCE_MIN, dir.path(), cx);
        win.update(cx, |pane, _, cx| {
            pane.filter_typed("f99".into(), cx);
            assert_eq!(pane.listing.rows.len(), FILTER_DEBOUNCE_MIN, "waits for a pause");
            pane.filter_typed("f999".into(), cx);
        })
        .unwrap();
        cx.executor().advance_clock(FILTER_DEBOUNCE);
        cx.run_until_parked();
        win.update(cx, |pane, _, cx| {
            assert_eq!(pane.listing.rows.len(), 1);
            // Enter does not wait, and neither does clearing the filter.
            pane.filter_typed("f99".into(), cx);
            pane.flush_filter(cx);
            assert_eq!(pane.listing.rows.len(), 11);
            pane.filter_typed(String::new(), cx);
            assert_eq!(pane.listing.rows.len(), FILTER_DEBOUNCE_MIN);
            // A small folder follows every key.
            pane.listing.entries = Arc::new(numbered(20));
            pane.listing.rebuild();
            pane.filter_typed("f19".into(), cx);
            assert_eq!(pane.listing.rows.len(), 1);
        })
        .unwrap();
    }

    #[gpui_kit::test]
    fn drag_hint_belongs_to_the_pane_under_the_mouse(cx: &mut gpui_kit::TestAppContext) {
        let (left_dir, right_dir) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        let left = pane_with(0, left_dir.path(), cx).entity(cx).unwrap().entity_id();
        let right = cx.new(|_| ()).entity_id();
        let files = [right_dir.path().join("a.txt")];
        cx.update(|cx| {
            let target = |cx: &App| cx.try_global::<DragActionHint>().and_then(|h| h.target.clone());
            // The empty area of the left pane; the same folder is also a row
            // of the right pane and a tab: neither may drop the hint.
            show_drag_hint(&files, left_dir.path(), Some(left), false, true, cx);
            leave_pane_drag_hint(right, cx);
            update_drag_hint(&files, left_dir.path(), false, false, true, cx);
            assert_eq!(target(cx).as_deref(), Some(left_dir.path()));
            leave_pane_drag_hint(left, cx);
            assert_eq!(target(cx), None);
            // A tab's hint outlives the pane the drag has left.
            update_drag_hint(&files, left_dir.path(), true, false, true, cx);
            leave_pane_drag_hint(left, cx);
            assert_eq!(target(cx).as_deref(), Some(left_dir.path()));
            update_drag_hint(&files, left_dir.path(), false, false, true, cx);
            assert_eq!(target(cx), None);
        });
    }

    #[gpui_kit::test]
    fn dragging_over_the_empty_area_names_the_folder_and_escape_cancels(cx: &mut gpui_kit::TestAppContext) {
        crate::test_support::init_app(cx);
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().to_path_buf();
        std::fs::create_dir(path.join("sub")).unwrap();
        std::fs::write(path.join("a.txt"), "x").unwrap();
        let slot: Rc<std::cell::RefCell<Option<Entity<FilePane>>>> = Default::default();
        let (pane_slot, opened) = (slot.clone(), path.clone());
        let (_root, vcx) = cx.add_window_view(move |window, cx| {
            let pane = cx.new(|cx| FilePane::new(opened, window, cx));
            *pane_slot.borrow_mut() = Some(pane.clone());
            gpui_kit::component::Root::new(pane, window, cx)
        });
        let pane = slot.borrow().clone().unwrap();
        vcx.run_until_parked();
        pane.update(vcx, |p, cx| p.show_table(cx));
        vcx.run_until_parked();

        // Rows: the folder, then the file.
        let (list, row_h) = pane.read_with(vcx, |p, _| (p.list_geometry().0, p.row_height()));
        let at = |x: f32, line: f32| point(list.origin.x + px(x), list.origin.y + px(row_h * line));
        let none = Modifiers::default();
        let target = |vcx: &mut gpui_kit::VisualTestContext| {
            vcx.update(|_, cx| cx.try_global::<DragActionHint>().and_then(|h| h.target.clone()))
        };
        vcx.simulate_mouse_move(at(50., 1.5), None, none);
        vcx.simulate_mouse_down(at(50., 1.5), MouseButton::Left, none);
        vcx.simulate_mouse_move(at(65., 1.5), MouseButton::Left, none);
        assert!(vcx.update(|_, cx| cx.has_active_drag()), "the name of the file starts a drag");

        vcx.simulate_mouse_move(at(65., 4.5), MouseButton::Left, none);
        assert_eq!(target(vcx), Some(path.clone()), "the empty area is the folder of the pane");
        vcx.simulate_mouse_move(at(65., 0.5), MouseButton::Left, none);
        assert_eq!(target(vcx), Some(path.join("sub")), "a folder under the mouse comes first");
        assert_eq!(pane.read_with(vcx, |p, _| p.spring_target.clone()), Some(path.join("sub")));

        vcx.update(|window, cx| pane.update(cx, |p, cx| p.on_clear_selection(&ClearSelection, window, cx)));
        assert!(!vcx.update(|_, cx| cx.has_active_drag()));
        assert_eq!(target(vcx), None);
        pane.read_with(vcx, |p, _| {
            assert_eq!(p.spring_target, None);
            assert_eq!(p.selected, HashSet::from(["a.txt".to_string()]), "only the drag is cancelled");
        });
        vcx.simulate_mouse_up(at(65., 0.5), MouseButton::Left, none);
        assert!(path.join("a.txt").is_file(), "nothing was dropped");
    }

    #[gpui_kit::test]
    fn audit7_watch(cx: &mut gpui_kit::TestAppContext) {
        cx.executor().allow_parking();
        cx.update(|cx| {
            gpui_kit::init(cx);
            cx.set_global(crate::settings::General::default());
            crate::motion::init(cx);
            crate::place_names::init(cx);
            crate::tags::init(cx);
            crate::prop_chooser::init(cx);
            icons::IconCache::init(cx);
            crate::preview::ThumbCache::init(cx);
        });
        let d = std::env::temp_dir().join(format!("audit7-watch-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        let names = ["note.txt", "Report.DOCX", "Смета.xlsx"];
        for n in names {
            std::fs::write(d.join(n), "original").unwrap();
        }
        let win = cx.add_window(|w, c| FilePane::new(d.clone(), w, c));
        cx.run_until_parked();
        let result = win
            .update(cx, |pane, _, c| {
                assert_eq!(pane.listing.rows.len(), 3);
                let mut observed = Vec::new();
                for n in names {
                    let p = d.join(n);
                    std::fs::write(&p, "edited").unwrap();
                    pane.patch_listing(&d, vec![(n.to_string(), fs::entry_of(&p))], c);
                    let count = |pane: &FilePane| pane.listing.entries.iter().filter(|e| e.name == n).count();
                    let changed = count(pane);
                    std::fs::remove_file(&p).unwrap();
                    pane.patch_listing(&d, vec![(n.to_string(), fs::entry_of(&p))], c);
                    let deleted = count(pane);
                    observed.push((changed, deleted));
                }
                observed
            })
            .unwrap();
        let _ = std::fs::remove_dir_all(&d);
        assert_eq!(result, vec![(1, 0); 3]);
    }

    #[gpui_kit::test]
    fn freeze_order_keeps_rows_and_appends_new_entries(cx: &mut gpui_kit::TestAppContext) {
        cx.executor().allow_parking();
        cx.update(|cx| {
            gpui_kit::init(cx);
            cx.set_global(crate::settings::General::default());
            crate::motion::init(cx);
            crate::place_names::init(cx);
            crate::tags::init(cx);
            crate::prop_chooser::init(cx);
            icons::IconCache::init(cx);
            crate::preview::ThumbCache::init(cx);
        });
        let d = std::env::temp_dir().join(format!("folderfox-freeze-order-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        std::fs::write(d.join("b.txt"), "b").unwrap();
        std::fs::write(d.join("d.txt"), "d").unwrap();
        let win = cx.add_window(|w, c| FilePane::new(d.clone(), w, c));
        cx.run_until_parked();
        let names = |p: &FilePane| {
            p.listing
                .rows
                .iter()
                .filter_map(|&i| p.listing.view.get(i).map(|e| e.name.clone()))
                .collect::<Vec<_>>()
        };
        win.update(cx, |pane, _, c| {
            assert_eq!(names(pane), vec!["b.txt", "d.txt"]);
            pane.toggle_freeze_order(c);
            assert!(pane.is_order_frozen());
            std::fs::write(d.join("a.txt"), "a").unwrap();
            std::fs::write(d.join("c.txt"), "c").unwrap();
            pane.patch_listing(
                &d,
                vec![
                    ("b.txt".into(), fs::entry_of(&d.join("b.txt"))),
                    ("a.txt".into(), fs::entry_of(&d.join("a.txt"))),
                    ("c.txt".into(), fs::entry_of(&d.join("c.txt"))),
                ],
                c,
            );
            let after = names(pane);
            assert_eq!(&after[..2], ["b.txt", "d.txt"], "existing rows keep their order");
            assert!(after[2..].contains(&"a.txt".to_string()) && after[2..].contains(&"c.txt".to_string()));
            pane.toggle_freeze_order(c);
            assert!(!pane.is_order_frozen());
            assert_eq!(names(pane), vec!["a.txt", "b.txt", "c.txt", "d.txt"]);
        })
        .unwrap();
        let _ = std::fs::remove_dir_all(&d);
    }

    #[gpui_kit::test]
    fn first_escape_clears_non_empty_filter_even_with_selection(cx: &mut gpui_kit::TestAppContext) {
        cx.executor().allow_parking();
        cx.update(|cx| {
            gpui_kit::init(cx);
            cx.set_global(crate::settings::General::default());
            crate::motion::init(cx);
            crate::place_names::init(cx);
            crate::tags::init(cx);
            crate::prop_chooser::init(cx);
            icons::IconCache::init(cx);
            crate::preview::ThumbCache::init(cx);
        });
        let d = std::env::temp_dir().join(format!("folderfox-esc-filter-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        std::fs::write(d.join("alpha.txt"), "1").unwrap();
        std::fs::write(d.join("beta.txt"), "2").unwrap();
        let win = cx.add_window(|w, c| FilePane::new(d.clone(), w, c));
        cx.run_until_parked();
        let _ = win.update(cx, |pane, w, c| {
            assert_eq!(pane.listing.rows.len(), 2);
            pane.set_filter("alpha".into(), c);
            assert_eq!(pane.listing.rows.len(), 1);
            // Select the visible matching row, then press Escape once.
            pane.selected.insert("alpha.txt".into());
            pane.on_clear_selection(&ClearSelection, w, c);
            assert!(pane.listing.filter.is_empty(), "first Escape must clear active filter");
            assert_eq!(pane.listing.rows.len(), 2, "all rows must return immediately");
        });
        let _ = std::fs::remove_dir_all(&d);
    }
}

#[cfg(test)]
mod drag_preview_and_details_tests {
    use super::super::*;
    use core::prelude::v1::test;
    use std::rc::Rc;

    #[test]
    fn drag_preview_visual_covers_file_folder_and_multi() {
        let base = Path::new("/tmp/drag-preview-tests");
        let file = Entry::new("photo.png".into(), false, false, 12, None);
        let file_path = base.join("photo.png");
        match DragVisual::from_entry(base, &file, file_path.clone(), 1) {
            DragVisual::Single(item) => {
                assert_eq!(item.path, file_path);
                assert!(matches!(item.fallback, IconName::File));
                assert!(!item.is_dir);
                assert!(item.allow_thumb, "images may show a cached thumbnail");
            }
            _ => panic!("one file should use a single-item visual"),
        }
        let folder = Entry::new("Photos".into(), true, false, 0, None);
        match DragVisual::from_entry(base, &folder, base.join("Photos"), 1) {
            DragVisual::Single(item) => {
                assert!(matches!(item.fallback, IconName::Folder));
                assert!(item.is_dir);
                assert!(!item.allow_thumb, "folders never ask the thumbnail cache");
            }
            _ => panic!("one folder should use a single-item visual"),
        }
        match DragVisual::from_entry(base, &file, file_path, 3) {
            DragVisual::Multiple { first: Some(item), count } => {
                assert_eq!(count, 3);
                assert_eq!(item.path, base.join("photo.png"));
            }
            _ => panic!("several files should use a multiple-item visual with a count"),
        }
        let paths = [PathBuf::from("/x/a.txt"), PathBuf::from("/x/b.txt")];
        match DragVisual::from_paths(&paths, &[false, false]) {
            DragVisual::Multiple { first: Some(item), count: 2 } => {
                assert_eq!(item.path, paths[0]);
                assert!(matches!(item.fallback, IconName::File));
            }
            _ => panic!("several shelf paths should use a multiple-item visual"),
        }
        match DragVisual::from_paths(&[], &[]) {
            DragVisual::Icon(Lucide::Files) => {}
            _ => panic!("an empty shelf drag should fall back to the Files icon"),
        }
    }

    #[test]
    fn details_rows_stretch_only_when_the_name_fills_the_width() {
        assert!(FilePane::details_row_fills_width(None));
        assert!(!FilePane::details_row_fills_width(Some(400.)));
    }

    #[gpui_kit::test]
    fn details_row_drags_from_any_column_and_empty_space_belongs_to_the_pane(
        cx: &mut gpui_kit::TestAppContext,
    ) {
        crate::test_support::init_app(cx);
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().to_path_buf();
        std::fs::write(path.join("a.txt"), "x").unwrap();
        let slot: Rc<std::cell::RefCell<Option<Entity<FilePane>>>> = Default::default();
        let (pane_slot, opened) = (slot.clone(), path.clone());
        let (_root, vcx) = cx.add_window_view(move |window, cx| {
            let pane = cx.new(|cx| FilePane::new(opened, window, cx));
            *pane_slot.borrow_mut() = Some(pane.clone());
            gpui_kit::component::Root::new(pane, window, cx)
        });
        let pane = slot.borrow().clone().unwrap();
        vcx.simulate_resize(size(px(1400.), px(900.)));
        vcx.run_until_parked();
        pane.update(vcx, |p, cx| p.show_table(cx));
        vcx.run_until_parked();
        vcx.run_until_parked();

        let (list, row_h) = pane.read_with(vcx, |p, _| (p.list_geometry().0, p.row_height()));
        let none = Modifiers::default();
        let row_y = list.origin.y + px(row_h * 0.5);

        // A press on the Type column drags the row, not just its name.
        let on_column = point(list.origin.x + px(650.), row_y);
        vcx.simulate_mouse_down(on_column, MouseButton::Left, none);
        vcx.simulate_mouse_move(point(on_column.x + px(18.), on_column.y), MouseButton::Left, none);
        assert!(
            vcx.update(|_, cx| cx.has_active_drag()),
            "dragging any column of a Details row drags the files"
        );
        vcx.simulate_mouse_up(point(on_column.x + px(18.), on_column.y), MouseButton::Left, none);
        vcx.update(|window, cx| cx.stop_active_drag(window));
        vcx.run_until_parked();

        // The empty area past the last column is background: it clears the
        // selection and starts a rubber band instead of selecting the row.
        let beyond_row = point(list.origin.x + px(1000.), row_y);
        vcx.simulate_mouse_down(beyond_row, MouseButton::Left, none);
        pane.read_with(vcx, |p, _| {
            assert!(p.selected.is_empty(), "a press past the last column hits the pane background");
            assert!(p.band.is_some(), "the pane background press arms a band");
        });
        vcx.simulate_mouse_up(beyond_row, MouseButton::Left, none);
        vcx.run_until_parked();
    }

    #[gpui_kit::test]
    fn context_menu_opens_on_row_and_background_without_double_lease(
        cx: &mut gpui_kit::TestAppContext,
    ) {
        crate::test_support::init_app(cx);
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().to_path_buf();
        std::fs::write(path.join("a.txt"), "x").unwrap();
        let slot: Rc<std::cell::RefCell<Option<Entity<FilePane>>>> = Default::default();
        let (pane_slot, opened) = (slot.clone(), path.clone());
        let (_root, vcx) = cx.add_window_view(move |window, cx| {
            let pane = cx.new(|cx| FilePane::new(opened, window, cx));
            *pane_slot.borrow_mut() = Some(pane.clone());
            gpui_kit::component::Root::new(pane, window, cx)
        });
        let pane = slot.borrow().clone().unwrap();
        vcx.simulate_resize(size(px(1100.), px(800.)));
        vcx.run_until_parked();
        pane.update(vcx, |p, cx| p.show_table(cx));
        vcx.run_until_parked();
        vcx.run_until_parked();

        let (list, row_h) = pane.read_with(vcx, |p, _| (p.list_geometry().0, p.row_height()));
        let none = Modifiers::default();

        // Right-click a Details row: the pane is borrowed inside `update_in`
        // when the menu is built, so re-reading the entity would panic.
        let row_at = point(list.origin.x + px(80.), list.origin.y + px(row_h * 0.5));
        vcx.simulate_mouse_down(row_at, MouseButton::Right, none);
        vcx.simulate_mouse_up(row_at, MouseButton::Right, none);
        vcx.run_until_parked();
        vcx.run_until_parked();
        pane.read_with(vcx, |p, _| {
            assert!(p.ctx_menu.is_some(), "right-clicking a row must open the context menu");
            assert_eq!(p.selected_paths(), vec![path.join("a.txt")]);
        });

        // Close the row menu, then right-click the empty background below it.
        pane.update(vcx, |p, cx| {
            p.ctx_menu = None;
            cx.notify();
        });
        vcx.update(|window, cx| {
            window.draw(cx).clear(cx);
        });
        vcx.run_until_parked();
        let empty_at = point(list.origin.x + px(80.), list.origin.y + px(row_h * 4.5));
        vcx.simulate_mouse_down(empty_at, MouseButton::Right, none);
        vcx.simulate_mouse_up(empty_at, MouseButton::Right, none);
        vcx.run_until_parked();
        vcx.run_until_parked();
        pane.read_with(vcx, |p, _| {
            assert!(p.ctx_menu.is_some(), "right-clicking the background must open the context menu");
            assert!(p.selected.is_empty(), "background right-click clears the selection");
        });
    }

    #[gpui_kit::test]
    fn multi_select_drag_from_non_name_column_carries_both_paths(
        cx: &mut gpui_kit::TestAppContext,
    ) {
        crate::test_support::init_app(cx);
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().to_path_buf();
        std::fs::write(path.join("a.txt"), "a").unwrap();
        std::fs::write(path.join("b.txt"), "b").unwrap();
        let slot: Rc<std::cell::RefCell<Option<Entity<FilePane>>>> = Default::default();
        let (pane_slot, opened) = (slot.clone(), path.clone());
        let (_root, vcx) = cx.add_window_view(move |window, cx| {
            let pane = cx.new(|cx| FilePane::new(opened, window, cx));
            *pane_slot.borrow_mut() = Some(pane.clone());
            gpui_kit::component::Root::new(pane, window, cx)
        });
        let pane = slot.borrow().clone().unwrap();
        vcx.simulate_resize(size(px(1400.), px(900.)));
        vcx.run_until_parked();
        pane.update(vcx, |p, cx| p.show_table(cx));
        vcx.run_until_parked();
        vcx.run_until_parked();

        let (list, row_h) = pane.read_with(vcx, |p, _| (p.list_geometry().0, p.row_height()));
        let (row_a, row_b) = pane.read_with(vcx, |p, _| {
            let find = |name: &str| {
                (0..p.listing.rows.len())
                    .find(|&r| p.listing.entry(r).is_some_and(|e| e.name == name))
                    .unwrap_or_else(|| panic!("row {name}"))
            };
            (find("a.txt"), find("b.txt"))
        });
        let row_y = |row: usize| list.origin.y + px(row_h * (row as f32 + 0.5));
        let col_x = list.origin.x + px(650.);

        let ctrl = Modifiers { control: true, ..Modifiers::default() };
        vcx.simulate_click(point(col_x, row_y(row_a)), ctrl);
        vcx.simulate_click(point(col_x, row_y(row_b)), ctrl);
        vcx.run_until_parked();
        let mut want = vec![path.join("a.txt"), path.join("b.txt")];
        want.sort();
        pane.read_with(vcx, |p, _| {
            let mut got = p.selected_paths();
            got.sort();
            assert_eq!(got, want, "Ctrl+click must select both rows");
        });

        let none = Modifiers::default();
        let start = point(col_x, row_y(row_b));
        vcx.simulate_mouse_down(start, MouseButton::Left, none);
        vcx.simulate_mouse_move(point(start.x + px(18.), start.y), MouseButton::Left, none);
        assert!(vcx.update(|_, cx| cx.has_active_drag()), "dragging a selected row starts a drag");
        let mut dragged = last_drag_paths_for_test();
        dragged.sort();
        assert_eq!(dragged, want, "a multi-selection drag must carry every selected path");
        vcx.simulate_mouse_up(point(start.x + px(18.), start.y), MouseButton::Left, none);
        vcx.update(|window, cx| cx.stop_active_drag(window));
        vcx.run_until_parked();
    }
}

#[cfg(test)]
mod wave3_ux_tests {
    use super::super::*;
    use core::prelude::v1::test;

    #[test]
    fn free_folder_and_file_names_number_on_conflict() {
        assert_eq!(free_folder_name("Новая папка", &[]), "Новая папка");
        let existing = vec!["Новая папка".to_string(), "Новая папка (2)".to_string()];
        assert_eq!(free_folder_name("Новая папка", &existing), "Новая папка (3)");
        assert_eq!(free_file_name("Новый файл.txt", &[]), "Новый файл.txt");
        assert_eq!(
            free_file_name("Новый файл.txt", &["Новый файл.txt".to_string()]),
            "Новый файл (2).txt"
        );
        assert_eq!(
            free_file_name("Новый файл.txt", &["Новый файл.txt".to_string(), "Новый файл (2).txt".to_string()]),
            "Новый файл (3).txt"
        );
    }

    #[test]
    fn compressed_size_ratio_formats_in_size_column() {
        assert_eq!(fs::compression_pct(1000, 420), Some(42));
        assert_eq!(fs::compression_pct(0, 420), None);
        assert_eq!(fs::format_compressed_size(1000, 420), "1000 Б (42%)");
        let mut e = Entry::new("a.bin".into(), false, false, 1000, None);
        e.set_compressed_size(Some(420));
        assert_eq!(e.compressed_size(), Some(420));
        assert_eq!(e.size, 1000);
    }

    #[gpui_kit::test]
    fn archive_size_label_shows_compressed_ratio(cx: &mut gpui_kit::TestAppContext) {
        crate::test_support::init_app(cx);
        let dir = tempfile::tempdir().unwrap();
        let win = cx.add_window(|w, c| FilePane::new(dir.path().to_path_buf(), w, c));
        cx.run_until_parked();
        win.update(cx, |pane, _, _| {
            let mut e = Entry::new("a.bin".into(), false, false, 1000, None);
            assert_eq!(pane.size_label(&e), "1000 Б");
            e.set_compressed_size(Some(420));
            assert_eq!(pane.size_label(&e), "1000 Б (42%)");
            let mut zero = Entry::new("empty.bin".into(), false, false, 0, None);
            zero.set_compressed_size(Some(42));
            assert_eq!(pane.size_label(&zero), "0 Б");
            let folder = Entry::new("sub".into(), true, false, 1000, None);
            assert_eq!(pane.size_label(&folder), "");
        })
        .unwrap();
    }

    #[gpui_kit::test]
    fn inline_rename_blur_does_not_steal_focus_and_same_dir_reload_keeps_typing(cx: &mut gpui_kit::TestAppContext) {
        crate::test_support::init_app(cx);
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().to_path_buf();
        let slot: Rc<std::cell::RefCell<Option<Entity<FilePane>>>> = Default::default();
        let other_slot: Rc<std::cell::RefCell<Option<FocusHandle>>> = Default::default();
        let (pane_slot, fh_slot, opened) = (slot.clone(), other_slot.clone(), root.clone());
        let (_root, vcx) = cx.add_window_view(move |window, cx| {
            let pane = cx.new(|cx| FilePane::new(opened, window, cx));
            *pane_slot.borrow_mut() = Some(pane.clone());
            *fh_slot.borrow_mut() = Some(cx.focus_handle());
            gpui_kit::component::Root::new(pane, window, cx)
        });
        let pane = slot.borrow().clone().unwrap();
        let other = other_slot.borrow().clone().unwrap();
        vcx.update(|window, _| window.activate_window());
        vcx.run_until_parked();

        // Create a folder -> inline rename starts and focuses the inline input.
        pane.update_in(vcx, |p, window, cx| p.on_new_folder(&NewFolder, window, cx));
        vcx.run_until_parked();
        let (input, created_name) = pane.read_with(vcx, |p, _| {
            let r = p.inline_rename.as_ref().expect("inline rename started");
            (r.input.clone(), r.original.clone())
        });
        input.update_in(vcx, |s, window, cx| s.set_value("StillTyping", window, cx));

        // Same-folder reload (watcher/network poll/background op) must keep the
        // inline rename open and preserve what the user typed so far.
        pane.update(vcx, |p, cx| p.reload(cx));
        vcx.run_until_parked();
        pane.read_with(vcx, |p, cx| {
            let r = p.inline_rename.as_ref().expect("same-dir reload keeps inline rename");
            assert_eq!(r.input.read(cx).value().as_str(), "StillTyping");
        });

        // Focusing another control triggers Blur -> commits rename WITHOUT
        // stealing focus back to the pane.
        vcx.update(|window, cx| window.focus(&other, cx));
        vcx.run_until_parked();
        let (other_focused, pane_focused) = vcx.update(|window, cx| {
            let pane_fh = pane.read(cx).focus_handle();
            (other.is_focused(window), pane_fh.is_focused(window))
        });
        assert!(other_focused, "Blur commit must keep focus on the newly focused control");
        assert!(!pane_focused, "Blur commit must not steal focus back to the file pane");
        assert!(root.join("StillTyping").is_dir(), "Blur commit renamed the folder");
        assert!(!root.join(&created_name).exists());
    }
}


#[test]
fn frozen_order_matches_stable_owned_key_sort() {
    use super::{Entry, apply_frozen_order};
    use std::collections::HashMap;

    // Size identifies each occurrence even when keys collide.
    let mut entries: Vec<_> = ["new", "a", "b", "a", "hidden", "b", "a", "last"]
        .into_iter()
        .enumerate()
        .map(|(i, name)| Entry::new(name.into(), false, false, i as u64, None))
        .collect();
    entries[6].set_dir("search".into());
    let mut view = vec![Entry::new("..".into(), true, false, 0, None)];
    view.extend(entries[1..7].iter().cloned());
    view.push(Entry::new("removed".into(), false, false, 0, None));

    for rows in [
        vec![],
        vec![0, 7, usize::MAX],
        vec![6, 2, 1, 5, 3, 2],
        vec![0, 3, 7, 2, 99, 1],
        vec![5, 6],
    ] {
        let mut rank = HashMap::new();
        for (pos, &i) in rows.iter().enumerate() {
            if let Some(entry) = view.get(i) {
                rank.entry(entry.key()).or_insert(pos);
            }
        }
        let mut expected = entries.clone();
        expected.sort_by_key(|e| rank.get(&e.key()).copied().unwrap_or(usize::MAX));
        let mut actual = entries.clone();
        apply_frozen_order(&mut actual, &view, &rows);
        let ids = |items: &[Entry]| items.iter().map(|e| e.size).collect::<Vec<_>>();
        assert_eq!(ids(&actual), ids(&expected), "rows {rows:?}");
    }
}
