//! Selection restore, watch suspension and name truncation tests.

use super::*;
use core::prelude::v1::test;

#[gpui_kit::test]
fn dropped_multi_selection_restores_and_clears_on_navigate(cx: &mut gpui_kit::TestAppContext) {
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
    let base = std::env::temp_dir().join(format!(
        "folderfox-restore-sel-{}-{}",
        std::process::id(),
        line!()
    ));
    let _ = std::fs::remove_dir_all(&base);
    let dir_a = base.join("a");
    let dir_b = base.join("b");
    std::fs::create_dir_all(&dir_a).unwrap();
    std::fs::create_dir_all(&dir_b).unwrap();
    for name in ["one.txt", "two.txt", "three.txt"] {
        std::fs::write(dir_a.join(name), "x").unwrap();
    }
    std::fs::write(dir_b.join("other.txt"), "x").unwrap();
    let opened = dir_a.clone();
    let win = cx.add_window(|window, cx| FilePane::new(opened, window, cx));
    cx.run_until_parked();

    let _ = win.update(cx, |pane, window, cx| {
        let rows: Vec<usize> = pane
            .listing
            .rows
            .iter()
            .copied()
            .filter(|&r| pane.listing.entry(r).is_some_and(|e| !is_parent_entry(e)))
            .collect();
        assert!(rows.len() >= 2, "test folder must list at least two entries");
        pane.selected = rows
            .iter()
            .take(2)
            .filter_map(|&r| pane.listing.entry(r).map(|e| e.key()))
            .collect();
        pane.refresh_sel_stats();
        assert_eq!(pane.selected.len(), 2);

        // Escape clears a multi-selection and remembers it.
        pane.on_clear_selection(&ClearSelection, window, cx);
        assert!(pane.selected.is_empty());
        assert_eq!(pane.restorable_selection_count(), 2);
        assert!(pane.restore_dropped_selection(cx));
        assert_eq!(pane.selected.len(), 2);
        assert_eq!(pane.restorable_selection_count(), 0);

        // Clicking a single row collapses a multi-selection and remembers it.
        pane.selected = rows
            .iter()
            .take(2)
            .filter_map(|&r| pane.listing.entry(r).map(|e| e.key()))
            .collect();
        pane.refresh_sel_stats();
        pane.set_cursor(rows[0], false, cx);
        assert_eq!(pane.restorable_selection_count(), 2);
        assert!(pane.restore_dropped_selection(cx));
        assert_eq!(pane.selected.len(), 2);

        // Navigating to another folder drops the remembered selection.
        pane.set_cursor(rows[0], false, cx);
        assert_eq!(pane.restorable_selection_count(), 2);
        pane.navigate(dir_b.clone(), window, cx);
    });
    cx.run_until_parked();
    let _ = win.update(cx, |pane, _, _| {
        assert_eq!(pane.restorable_selection_count(), 0);
        assert!(pane.last_dropped_selection.is_none());
    });
    let _ = std::fs::remove_dir_all(&base);
}

#[test]
fn suspend_watches_waits_for_starting_watcher_and_wakes_on_drop() {
    let base = std::env::temp_dir().join(format!(
        "folderfox-watch-starting-{}-{}",
        std::process::id(),
        line!()
    ));
    let _ = std::fs::remove_dir_all(&base);
    std::fs::create_dir_all(&base).unwrap();

    let rewatch = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let (wake_tx, mut wake_rx) = futures::channel::mpsc::channel::<()>(1);
    let (held, guard) = HeldWatcher::begin_starting(base.clone(), rewatch.clone(), wake_tx)
        .expect("not suspended yet");

    let suspender_done = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let suspender_done_t = suspender_done.clone();
    let target = base.clone();
    let handle = std::thread::spawn(move || {
        let susp = suspend_watches_under(&[target]);
        suspender_done_t.store(true, std::sync::atomic::Ordering::Release);
        susp
    });

    // Wait until `suspend_watches_under` transitions our slot from `Starting` to `Suspending`.
    let deadline = std::time::Instant::now() + Duration::from_secs(2);
    loop {
        let is_suspending = matches!(
            *held.slot.0.lock().unwrap_or_else(|e| e.into_inner()),
            WatcherState::Suspending
        );
        if is_suspending {
            break;
        }
        assert!(std::time::Instant::now() < deadline, "suspend did not mark slot Suspending");
        std::thread::sleep(Duration::from_millis(5));
    }
    assert!(
        !suspender_done.load(std::sync::atomic::Ordering::Acquire),
        "suspend_watches_under must block until starting watcher finishes unwatch"
    );

    let mut watcher = notify::recommended_watcher(|_| {}).unwrap();
    use notify::Watcher as _;
    watcher.watch(&base, notify::RecursiveMode::NonRecursive).unwrap();
    let outcome = held.finish_starting(watcher, &base, guard);
    let held = match outcome {
        WatchSetupOutcome::Suspended(h) => h,
        _ => panic!("expected Suspended outcome after concurrent suspend_watches_under"),
    };
    assert!(!held.is_alive());

    let susp = handle.join().unwrap();
    assert!(suspender_done.load(std::sync::atomic::Ordering::Acquire));
    assert!(is_path_suspended(&base));
    assert!(!rewatch.load(std::sync::atomic::Ordering::Acquire));

    drop(susp);
    assert!(!is_path_suspended(&base));
    assert!(rewatch.load(std::sync::atomic::Ordering::Acquire));
    assert!(wake_rx.try_recv().is_ok());

    drop(held);
    let _ = std::fs::remove_dir_all(&base);
}

#[test]
fn app_bundle_detection_matches_macos_bundles() {
    assert!(is_app_bundle(Path::new("/Applications/Safari.app")));
    assert!(is_app_bundle(Path::new("/Users/me/My App.APP")));
    assert!(!is_app_bundle(Path::new("/Applications/Safari")));
    assert!(!is_app_bundle(Path::new("/Applications/archive.app.zip")));
}

#[test]
fn disambiguate_middle_slice_handles_collisions_and_short_names() {
    let a = "Отчёт_по_продажам_за_январь_2026_финал.pdf";
    let b = "Отчёт_по_продажам_за_февраль_2026_финал.pdf";
    let unique = "Уникальный_файл_очень_длинного_названия_2026.pdf";
    let short = "a.txt";
    let out = disambiguate_middle_slice(&[a, short, b, unique], 28);
    assert_eq!(out.len(), 4);
    assert!(out[0].is_some() && out[2].is_some());
    assert_ne!(out[0], out[2]);
    assert!(out[1].is_none());
    assert!(out[3].is_none());
}
