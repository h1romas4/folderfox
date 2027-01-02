//! Preview and thumbnail cache tests.

mod tests {
    use super::super::*;
    use core::prelude::v1::test;

    #[test]
    fn plugin_cover_is_loaded_only_for_chipstream_playback() {
        let dir = tempfile::tempdir().unwrap();
        let track = dir.path().join("song.vgm");
        image::RgbaImage::from_pixel(1, 1, image::Rgba([1, 2, 3, 255]))
            .save(dir.path().join("cover.png"))
            .unwrap();
        assert!(plugin_preview_cover(&track, Some(folderfox_plugin::PreviewPlayback::Chipstream)).unwrap().is_some());
        assert!(plugin_preview_cover(&track, None).unwrap().is_none());
        assert!(plugin_preview_cover(&track, Some(folderfox_plugin::PreviewPlayback::Unknown)).unwrap().is_none());
    }

    #[gpui_kit::test]
    fn plugin_cover_tracks_available_width_without_vertical_gap(cx: &mut gpui_kit::TestAppContext) {
        crate::test_support::init_app(cx);
        let (_, vcx) = cx.add_window_view(|window, cx| {
            let preview = cx.new(|cx| {
                let mut preview = Preview::new(cx);
                preview.set_content(Content::Text {
                    text: "Track".into(),
                    truncated: false,
                    spans: None,
                    cover: to_image((4, 2, vec![255; 32])),
                });
                preview
            });
            gpui_kit::component::Root::new(preview, window, cx)
        });
        let mut previous_width = 0.;
        for width in [400., 600.] {
            vcx.simulate_resize(size(px(width), px(900.)));
            vcx.run_until_parked();
            vcx.update(|window, cx| window.draw(cx).clear(cx));
            let cover = vcx.debug_bounds("preview-text-cover").expect("cover is drawn");
            let text = vcx.debug_bounds("preview-text").expect("caption is drawn");
            let cover_width = f32::from(cover.size.width);
            let cover_height = f32::from(cover.size.height);
            assert!(cover_width > previous_width + 100.);
            previous_width = cover_width;
            assert!((cover_width / cover_height - 2.).abs() < 0.01);
            let gap = f32::from(text.origin.y - cover.origin.y - cover.size.height);
            assert!((10. ..=14.).contains(&gap), "unexpected gap: {gap}");
        }
    }

    #[gpui_kit::test]
    fn chipstream_cover_keeps_controls_directly_below_it(cx: &mut gpui_kit::TestAppContext) {
        crate::test_support::init_app(cx);
        for (image_width, image_height) in [(4, 2), (2, 4)] {
            let (_, vcx) = cx.add_window_view(move |window, cx| {
                let preview = cx.new(|cx| {
                    let mut preview = Preview::new(cx);
                    preview.set_content(Content::Video(VideoState {
                        player: crate::player::Player::for_preview_test(),
                        audio: true,
                        poster: to_image((image_width, image_height, vec![255; 32])),
                        image: None,
                        caption: Some(("Track".into(), false)),
                        seen: 0,
                        shown_state: ShownControls::default(),
                        frame_box: Default::default(),
                        bar_box: Default::default(),
                        scrubbing: false,
                        volume: 0.,
                    }));
                    preview
                });
                gpui_kit::component::Root::new(preview, window, cx)
            });
            let mut previous_width = 0.;
            for width in [400., 600.] {
                vcx.simulate_resize(size(px(width), px(1400.)));
                vcx.run_until_parked();
                vcx.update(|window, cx| window.draw(cx).clear(cx));
                let cover = vcx.debug_bounds("preview-video-cover").expect("cover is drawn");
                let controls = vcx.debug_bounds("preview-video-controls").expect("controls are drawn");
                let cover_width = f32::from(cover.size.width);
                assert!(cover_width > previous_width + 100.);
                previous_width = cover_width;
                let expected_ratio = image_width as f32 / image_height as f32;
                assert!((cover_width / f32::from(cover.size.height) - expected_ratio).abs() < 0.01);
                let gap = f32::from(controls.origin.y - cover.origin.y - cover.size.height);
                assert!((10. ..=14.).contains(&gap), "unexpected gap: {gap}");
            }
        }
    }

    #[test]
    fn safe_web_url_allows_only_http_and_https() {
        assert!(is_safe_web_url("https://example.com/a"));
        assert!(is_safe_web_url("  HTTP://example.com "));
        assert!(!is_safe_web_url("file:///etc/passwd"));
        assert!(!is_safe_web_url("ms-msdt:/id"));
        assert!(!is_safe_web_url("C:\\Windows\\System32\\cmd.exe"));
        assert!(!is_safe_web_url("javascript:alert(1)"));
        assert!(!is_safe_web_url(""));
        assert!(!is_safe_web_url("привет"));
        assert!(!is_safe_web_url("приветhttps://example.com"));
    }

    #[gpui_kit::test]
    fn locked_view_preserves_zoom_and_pan_across_pictures(cx: &mut gpui_kit::TestAppContext) {
        crate::test_support::init_app(cx);
        let image = to_image((2, 2, vec![255; 16])).expect("valid 2x2 image");
        let preview = cx.new(|cx| Preview::new(cx));
        preview.update(cx, |p, _cx| {
            p.set_content(Content::Picture(image.clone()));
            p.loupe = Loupe {
                scale: 2.5,
                off: (12., -7.),
                drag: Some((point(px(1.), px(1.)), (0., 0.))),
            };
            p.set_preserve_view_state(true);
            p.set_content(Content::Loading);
            assert_eq!(p.loupe.scale, 2.5);
            assert_eq!(p.loupe.off, (12., -7.));
            assert!(p.loupe.drag.is_none());
            p.set_content(Content::Picture(image.clone()));
            assert_eq!(p.loupe.scale, 2.5);
            assert_eq!(p.loupe.off, (12., -7.));
            assert!(p.loupe.drag.is_none());

            // Direct picture-to-picture replacement keeps the locked view too.
            p.loupe = Loupe { scale: 3.25, off: (-4., 9.), drag: None };
            p.set_content(Content::Picture(image.clone()));
            assert_eq!(p.loupe.scale, 3.25);
            assert_eq!(p.loupe.off, (-4., 9.));

            // Turning the lock off returns to the default unzoomed, centered picture.
            p.set_preserve_view_state(false);
            p.set_content(Content::Loading);
            p.set_content(Content::Picture(image.clone()));
            assert_eq!(p.loupe.scale, Loupe::default().scale);
            assert_eq!(p.loupe.off, (0., 0.));
        });
    }

    /// Feeds `states` to the controls of one video in turn, as the poll loop
    /// does while no frame arrives, and counts the redraws asked for after each.
    fn control_redraws(cx: &mut gpui_kit::TestAppContext, states: &[crate::player::State]) -> Vec<usize> {
        let controls = cx.new(|_| ShownControls::default());
        let redraws = Rc::new(std::cell::Cell::new(0));
        let seen = redraws.clone();
        let _watch = cx.update(|cx| cx.observe(&controls, move |_, _| seen.set(seen.get() + 1)));
        states
            .iter()
            .map(|s| {
                redraws.set(0);
                controls.update(cx, |c, cx| {
                    c.follow(s, cx);
                });
                redraws.get()
            })
            .collect()
    }

    #[gpui_kit::test]
    fn late_duration_redraws_paused_video_controls(cx: &mut gpui_kit::TestAppContext) {
        let opened = crate::player::State { paused: true, volume: 70., ..Default::default() };
        let known = crate::player::State { duration: 125., ..opened };
        assert_eq!(
            control_redraws(cx, &[opened, opened, known, known]),
            [1, 0, 1, 0],
            "only the first state and the late duration redraw the controls"
        );
    }

    /// The seek bar works as soon as the duration is above zero, even while
    /// the clock still reads 0:00.
    #[gpui_kit::test]
    fn late_subsecond_duration_redraws_paused_video_controls(cx: &mut gpui_kit::TestAppContext) {
        let opened = crate::player::State { paused: true, volume: 70., ..Default::default() };
        let known = crate::player::State { duration: 0.4, ..opened };
        assert_eq!(control_redraws(cx, &[opened, known, known]), [1, 1, 0]);
    }

    #[test]
    fn selection_splits_highlights() {
        let red = HighlightStyle { color: Some(gpui_kit::rgb(0xff0000).into()), ..Default::default() };
        let bg: Hsla = gpui_kit::rgb(0x0000ff).into();
        let spans = vec![(2..6, red)];
        assert_eq!(with_selection(spans.clone(), None, 10, bg), spans);
        let out = with_selection(spans, Some((8, 4)), 10, bg);
        let ranges: Vec<_> = out.iter().map(|(r, _)| r.clone()).collect();
        assert_eq!(ranges, vec![2..4, 4..6, 6..8]);
        assert_eq!(out[0].1.background_color, None);
        assert_eq!(out[1].1.background_color, Some(bg));
        assert_eq!(out[1].1.color, red.color);
        assert_eq!(out[2].1.color, None);
        assert_eq!(out[2].1.background_color, Some(bg));
    }

    #[test]
    fn find_matches_is_case_insensitive_and_line_aware() {
        let text = "Hello world\nfoo BAR\nbar foo\nпривет Мир";
        let found = find_matches(text, "bar");
        assert_eq!(found.len(), 2);
        assert_eq!(&text[found[0].start..found[0].end], "BAR");
        assert_eq!(found[0].line, 1);
        assert_eq!(found[0].line_start, 12);
        assert_eq!(found[0].line_end, 19);
        assert_eq!(&text[found[1].start..found[1].end], "bar");
        assert_eq!(found[1].line, 2);
        assert_eq!(found[1].line_start, 20);
        assert_eq!(found[1].line_end, 27);

        let cyr = "Привет МИР\nещё мир";
        let found = find_matches(cyr, "мир");
        assert_eq!(found.len(), 2);
        assert_eq!(&cyr[found[0].start..found[0].end], "МИР");
        assert_eq!(found[0].line, 0);
        assert_eq!(&cyr[found[1].start..found[1].end], "мир");
        assert_eq!(found[1].line, 1);

        assert!(find_matches("text", "").is_empty());
        assert!(find_matches("text", "   ").is_empty());
        assert!(find_matches("text", "zzz").is_empty());
    }

    #[test]
    fn find_matches_tracks_ascii_start_lines_across_newlines() {
        let text = "A\nB\r\n\nb\n";
        assert_eq!(
            find_matches(text, "\nB"),
            vec![
                FindMatch { start: 1, end: 3, line: 0, line_start: 0, line_end: 1 },
                FindMatch { start: 5, end: 7, line: 2, line_start: 5, line_end: 5 },
            ]
        );
        assert_eq!(find_matches("K", "k")[0].end, 3);
        assert_eq!(find_matches("K", "K")[0].end, 1);
    }

    #[test]
    fn find_matches_are_non_overlapping() {
        let text = "aaaa";
        let found = find_matches(text, "aa");
        assert_eq!(found.len(), 2);
        assert_eq!((found[0].start, found[0].end), (0, 2));
        assert_eq!((found[1].start, found[1].end), (2, 4));
    }

    #[test]
    fn table_filter_keeps_header_and_counts_data_rows() {
        let rows = vec![
            vec!["Name".to_string(), "City".to_string()],
            vec!["Alice".to_string(), "Paris".to_string()],
            vec!["Bob".to_string(), "London".to_string()],
            vec!["ALINA".to_string(), "paris".to_string()],
        ];
        assert_eq!(visible_sheet_rows(&rows, ""), vec![0, 1, 2, 3]);
        assert_eq!(visible_sheet_rows(&rows, "  paris "), vec![0, 1, 3]);
        // Row 0 stays visible even when only the header contains the query.
        assert_eq!(visible_sheet_rows(&rows, "name"), vec![0]);
        assert_eq!(visible_sheet_rows(&rows, "zzz"), vec![0]);
        assert_eq!(sheet_match_counts(&rows, ""), (3, 3));
        assert_eq!(sheet_match_counts(&rows, "paris"), (2, 3));
        assert_eq!(sheet_match_counts(&rows, "name"), (0, 3));
        assert_eq!(sheet_match_counts(&rows, "zzz"), (0, 3));
    }

    #[test]
    fn file_reader_preserves_tab_delimiters() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("table.tsv");
        std::fs::write(&path, "a\tb\r\n1\t2\r\n").unwrap();
        for ext in ["tsv", "csv"] {
            let (text, truncated) = read_text(&path, ext).unwrap();
            assert!(!truncated);
            let sheet = delimited_sheet("table", &text, sniff_delimiter(&text, ext));
            assert_eq!(sheet.rows, vec![vec!["a", "b"], vec!["1", "2"]]);
        }
        assert_eq!(read_text(&path, "txt").unwrap().0, "a    b\n1    2\n");
    }

    #[test]
    fn delimited_files_become_tables() {
        let sheet = delimited_sheet("t.csv", "id,name,qty\n1,apple,10\n2,\"plum, red\",7\n", ',');
        assert_eq!(
            sheet.rows,
            vec![
                vec!["id", "name", "qty"],
                vec!["1", "apple", "10"],
                vec!["2", "plum, red", "7"],
            ]
        );
        let tsv = delimited_sheet("t.tsv", "a\tb\n1\t2\n", '\t');
        assert_eq!(tsv.rows, vec![vec!["a", "b"], vec!["1", "2"]]);
        assert_eq!(sniff_delimiter("a;b;c\n1;2;3", "csv"), ';');
        assert_eq!(sniff_delimiter("a,b;c", "csv"), ',');
        assert_eq!(sniff_delimiter("anything", "tsv"), '\t');
    }

    #[test]
    fn highlight_overlays_split_and_override_backgrounds() {
        let blue: Hsla = gpui_kit::rgb(0x0000ff).into();
        let red: Hsla = gpui_kit::rgb(0xff0000).into();
        let base = vec![(0..6, HighlightStyle { color: Some(blue), ..Default::default() })];
        let overlays = vec![
            (1..4, HighlightStyle { background_color: Some(blue), ..Default::default() }),
            (2..3, HighlightStyle { background_color: Some(red), ..Default::default() }),
        ];
        let out = with_highlights(base, overlays, 6);
        let ranges: Vec<_> = out.iter().map(|(r, _)| r.clone()).collect();
        assert_eq!(ranges, vec![0..1, 1..2, 2..3, 3..4, 4..6]);
        assert_eq!(out[0].1.background_color, None);
        assert_eq!(out[1].1.background_color, Some(blue));
        assert_eq!(out[2].1.background_color, Some(red));
        assert_eq!(out[3].1.background_color, Some(blue));
        assert_eq!(out[4].1.background_color, None);
        assert_eq!(out[2].1.color, Some(blue));
    }

    #[test]
    fn single_line_name_collapses_line_breaks() {
        assert_eq!(fs::archive::single_line_name("one line"), "one line");
        assert_eq!(fs::archive::single_line_name("a\nb"), "a b");
        assert_eq!(fs::archive::single_line_name("a\r\nb"), "a b");
        assert_eq!(fs::archive::single_line_name("a\n\nb"), "a b");
        assert_eq!(fs::archive::single_line_name("a\tb"), "a b");
        assert_eq!(fs::archive::single_line_name("a  \tb"), "a   b");
        assert_eq!(fs::archive::single_line_name("\r\n"), " ");
        assert_eq!(fs::archive::single_line_name("строка\nвторая"), "строка вторая");
    }

    #[test]
    fn column_names() {
        assert_eq!(column_name(0), "A");
        assert_eq!(column_name(25), "Z");
        assert_eq!(column_name(26), "AA");
        assert_eq!(column_name(701), "ZZ");
        assert_eq!(column_name(702), "AAA");
    }
}

mod thumb_cache_tests {
    use super::super::*;
    use core::prelude::v1::test;

    #[gpui_kit::test]
    fn clear_all_generation_discards_inflight_results_and_queue_is_deduped(cx: &mut gpui_kit::TestAppContext) {
        let img1 = to_image((2, 2, vec![255; 16])).expect("valid 2x2 image");
        let img2 = to_image((2, 2, vec![128; 16])).expect("valid 2x2 image");
        let cache = cx.new(|_| ThumbCache::new_empty());
        let k1 = (PathBuf::from("/tmp/a.png"), None);
        let k2 = (PathBuf::from("/tmp/b.png"), None);

        let old_gen = cache.update(cx, |c, cx| {
            c.enqueue(k1.clone());
            c.enqueue(k1.clone());
            c.enqueue(k2.clone());
            assert_eq!(c.queue.len(), 2);
            let old_gen = c.generation.load(Ordering::Acquire);
            c.running.insert(k1.clone());
            // Real clear_all while k1 is in flight: bumps generation and clears queues.
            c.clear_all(cx);
            old_gen
        });

        // Stale completion passes through real production `finish_decode` and must be discarded.
        cache.update(cx, |c, cx| {
            c.finish_decode(old_gen, k1.clone(), Some(img1), cx);
            assert!(c.map.is_empty(), "stale decode must not refill cleared cache");
            assert_eq!(c.bytes, 0);

            // Current-generation completion populates cache via real `finish_decode` and compacts LRU order.
            let cur_gen = c.generation.load(Ordering::Acquire);
            c.running.insert(k2.clone());
            c.finish_decode(cur_gen, k2.clone(), Some(img2), cx);
            assert!(c.map.contains_key(&k2));
            for _ in 0..300 {
                assert!(c.touch_hit(&k2).is_some());
            }
            assert!(c.order.len() <= 128, "order queue leaked: {}", c.order.len());
        });
    }

    #[gpui_kit::test]
    fn thumb_task_generation_is_shared_with_clear_all(cx: &mut gpui_kit::TestAppContext) {
        let cache = cx.new(|_| ThumbCache::new_empty());
        let (generation, expected) = cache.read_with(cx, |c, _| {
            let expected = c.generation.load(Ordering::Acquire);
            (c.generation.clone(), expected)
        });
        let task = ThumbTask { generation, expected };
        assert!(!task.is_stale());
        cache.update(cx, |c, cx| c.clear_all(cx));
        assert!(task.is_stale());
    }

    struct ThumbHost {
        image: Arc<RenderImage>,
    }

    impl Render for ThumbHost {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            div().size_full().child(img(self.image.clone()).size(px(16.)))
        }
    }

    #[gpui_kit::test]
    fn closing_one_of_two_windows_with_active_thumbnails_keeps_other_healthy(cx: &mut gpui_kit::TestAppContext) {
        let image = to_image((2, 2, vec![255; 16])).expect("valid 2x2 image");
        let cache = cx.new(|_| ThumbCache::new_empty());
        let k = (PathBuf::from("/tmp/multi-win.png"), None);
        cache.update(cx, |c, _| {
            assert!(c.keep_returning_evicted(k.clone(), Some(image.clone())).is_empty());
        });

        let img1 = image.clone();
        let w1 = cx.add_window(|_, _| ThumbHost { image: img1 });
        let img2 = image.clone();
        let w2 = cx.add_window(|_, _| ThumbHost { image: img2 });
        cx.run_until_parked();

        // Close the first window while both windows have active thumbnails.
        let _ = w1.update(cx, |_, window, _| window.remove_window());
        cx.run_until_parked();

        // Clearing the cache drops GPU textures across all remaining windows via App::drop_image.
        let gen_before = cache.read_with(cx, |c, _| c.generation.load(Ordering::Acquire));
        cache.update(cx, |c, cx| c.clear_all(cx));
        let _ = w2.update(cx, |_, window, _| window.refresh());
        cx.run_until_parked();

        cache.read_with(cx, |c, _| {
            assert_eq!(c.generation.load(Ordering::Acquire), gen_before.wrapping_add(1));
            assert!(c.map.is_empty());
            assert_eq!(c.bytes, 0);
        });
    }

    #[gpui_kit::test]
    fn sheet_preview_has_horizontal_scroll_and_accepts_offset(cx: &mut gpui_kit::TestAppContext) {
        use crate::viewers::office::{Doc, Sheet};

        crate::test_support::init_app(cx);
        let sheet = Sheet {
            name: "Wide".into(),
            rows: vec![
                (0..14).map(|i| format!("Header Column {i} with extra text")).collect(),
                (0..14).map(|i| format!("Long cell value #{i} — 0123456789abcdef")).collect(),
                (0..14).map(|i| format!("Row 2 col {i}")).collect(),
            ],
            styles: Vec::new(),
            widths: Vec::new(),
        };

        let preview_slot: std::rc::Rc<std::cell::RefCell<Option<Entity<Preview>>>> = Default::default();
        let slot = preview_slot.clone();
        let win = cx.open_window(size(px(400.), px(300.)), move |window, cx| {
            let preview = cx.new(|cx| {
                let mut p = Preview::new(cx);
                p.content = Content::Document {
                    doc: Doc::Sheets(vec![sheet]),
                    sheet: 0,
                };
                p
            });
            *slot.borrow_mut() = Some(preview.clone());
            gpui_kit::component::Root::new(preview, window, cx)
        });
        let preview = preview_slot.borrow().clone().unwrap();
        let vcx = &mut gpui_kit::VisualTestContext::from_window(win.into(), cx);
        vcx.run_until_parked();

        let (max_x, off_after) = preview.update(vcx, |p, _cx| {
            let max = p.sheet_scroll.max_offset();
            p.sheet_scroll.set_offset(point(-px(120.).min(max.x), px(0.)));
            (max.x, p.sheet_scroll.offset().x)
        });

        assert!(max_x > px(0.), "wide spreadsheet must overflow horizontally, max_x={max_x:?}");
        assert!(off_after < px(0.), "sheet_scroll must accept horizontal offset, got {off_after:?}");
    }

    #[gpui_kit::test]
    fn stream_preview_has_nonzero_list_viewport(cx: &mut gpui_kit::TestAppContext) {
        crate::test_support::init_app(cx);
        let dir = std::env::temp_dir().join(format!("folderfox-stream-test-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        let path = dir.join("big.html");
        let mut body = String::with_capacity(700_000);
        for i in 0..10_000 {
            body.push_str(&format!("<div class=\"msg\">Line {i}: hello folderfox stream preview</div>\n"));
        }
        std::fs::write(&path, &body).unwrap();

        let stream = match viewers::textstream::open(&path, true, 1024) {
            viewers::textstream::Open::Stream(s) => s,
            _ => panic!("expected Open::Stream"),
        };
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        while !stream.is_done() && std::time::Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(stream.lines() >= 10_000);

        struct LookWrap {
            preview: Entity<Preview>,
        }
        impl Render for LookWrap {
            fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
                v_flex()
                    .size_full()
                    .child(div().h(px(34.)).w_full())
                    .child(v_flex().flex_1().min_h_0().w_full().child(self.preview.clone()))
            }
        }

        let preview_slot: std::rc::Rc<std::cell::RefCell<Option<Entity<Preview>>>> = Default::default();
        let slot = preview_slot.clone();
        let win = cx.open_window(size(px(860.), px(600.)), move |window, cx| {
            let preview = cx.new(|cx| {
                let mut p = Preview::new(cx);
                p.quick = true;
                p.show_stream(stream.clone(), cx);
                p
            });
            *slot.borrow_mut() = Some(preview.clone());
            let wrap = cx.new(|_| LookWrap { preview });
            gpui_kit::component::Root::new(wrap, window, cx)
        });
        let preview = preview_slot.borrow().clone().unwrap();
        let vcx = &mut gpui_kit::VisualTestContext::from_window(win.into(), cx);
        vcx.run_until_parked();
        preview.update(vcx, |_, cx| cx.notify());
        vcx.run_until_parked();
        preview.update(vcx, |_, cx| cx.notify());
        vcx.run_until_parked();

        let (item_size, bounds) = preview.read_with(vcx, |p, _cx| match &p.content {
            Content::Stream(v) => {
                let s = v.scroll.0.borrow();
                (s.last_item_size, s.base_handle.bounds())
            }
            _ => panic!("expected Content::Stream"),
        });
        let _ = std::fs::remove_dir_all(&dir);

        let item_size = item_size.expect("uniform_list must have been prepainted");
        assert!(
            item_size.item.height > px(100.) && item_size.item.width > px(100.),
            "stream uniform_list viewport collapsed: item_size={item_size:?}, bounds={bounds:?}"
        );
    }

    #[test]
    fn loupe_placement_grows_sharp_backed_images_without_all_side_borders() {
        let l = Loupe::default();
        // Downscaled preview (1600x900) backed by a larger original inside a 2140x1204 Quick Look box.
        let (left, top, w, h) = placement((1600., 900.), (2140., 1204.), &l, true);
        assert!(w > 2138. && h > 1202., "sharp-backed image must fill viewport, got ({left}, {top}, {w}, {h})");
        assert!(left.abs() < 1.5 && top.abs() < 1.5, "expected no all-side borders, got left={left}, top={top}");

        // Small standalone image (200x150) without a sharper source stays 1:1.
        let (left, top, w, h) = placement((200., 150.), (600., 400.), &l, false);
        assert_eq!((w, h), (200., 150.));
        assert_eq!((left, top), (200., 125.));
    }
}
