//! Tests of the preview worker client.

use super::test_worker::worker_path;
use super::*;

fn slot_with_env(envs: &'static [(&'static str, &'static str)]) -> Slot {
    let exe = worker_path();
    Slot::new(Box::new(move || PreviewWorkerClient::spawn_with_env(&exe, envs)))
}

fn info(slot: &Slot, path: &Path, timeout: Duration) -> Result<usize, PreviewError> {
    slot.call(0, 0, Some(path), timeout, |c| c.pdf_info_inner(path).map(|(n, _)| n))
}

#[test]
fn backoff_doubles_caps_and_resets() {
    let t0 = Instant::now();
    let mut b = Backoff::default();
    assert!(b.check(t0).is_ok());
    b.fail(t0);
    assert!(b.check(t0 + Duration::from_millis(900)).is_err());
    assert!(b.check(t0 + Duration::from_millis(1001)).is_ok());
    b.fail(t0);
    assert!(b.check(t0 + Duration::from_millis(1900)).is_err());
    assert!(b.check(t0 + Duration::from_millis(2001)).is_ok());
    for _ in 0..10 {
        b.fail(t0);
    }
    assert!(b.check(t0 + Duration::from_secs(29)).is_err());
    assert!(b.check(t0 + Duration::from_millis(30_001)).is_ok());
    b.success();
    assert!(b.check(t0).is_ok());
    b.fail(t0);
    assert!(b.check(t0 + Duration::from_millis(1001)).is_ok());
}

#[cfg(unix)]
#[test]
fn watchdog_kills_child_at_deadline_and_not_after_disarm() {
    let child = Command::new("sleep").arg("30").spawn().expect("spawn sleep");
    let child = Arc::new(Mutex::new(child));
    let start = Instant::now();
    let dog = Watchdog::arm(child.clone(), Duration::from_millis(200));
    let status = loop {
        let polled = child.lock().unwrap().try_wait().expect("try_wait");
        if let Some(st) = polled {
            break st;
        }
        assert!(start.elapsed() < Duration::from_secs(5), "child was not killed");
        thread::sleep(Duration::from_millis(20));
    };
    assert!(!status.success());
    assert!(dog.unwrap().disarm());

    // Disarming before the deadline must not kill anything.
    let alive = Arc::new(Mutex::new(Command::new("sleep").arg("30").spawn().expect("spawn sleep")));
    let dog = Watchdog::arm(alive.clone(), Duration::from_secs(60)).unwrap();
    assert!(!dog.disarm());
    let mut c = alive.lock().unwrap();
    assert!(c.try_wait().expect("try_wait").is_none());
    let _ = c.kill();
    let _ = c.wait();
}

#[test]
fn hung_worker_times_out_poisons_path_and_backs_off() {
    let slot = slot_with_env(&[("FOLDERFOX_WORKER_TEST_HANG", "1")]);
    let bad = Path::new("/nonexistent/hang-a.pdf");
    let start = Instant::now();
    assert_eq!(info(&slot, bad, Duration::from_millis(500)), Err(PreviewError::Timeout));
    assert!(start.elapsed() < Duration::from_secs(4), "took {:?}", start.elapsed());
    // Same path: refused for the session.
    assert_eq!(info(&slot, bad, Duration::from_millis(500)), Err(PreviewError::Poisoned));
    // Other path right away: backoff.
    let other = Path::new("/nonexistent/hang-b.pdf");
    assert!(matches!(info(&slot, other, Duration::from_millis(500)), Err(PreviewError::Backoff(_))));
    // After the backoff the slot respawns (and hangs again, proving respawn works).
    thread::sleep(Duration::from_millis(1100));
    assert_eq!(info(&slot, other, Duration::from_millis(500)), Err(PreviewError::Timeout));
}

#[test]
fn crashing_worker_poisons_path() {
    let slot = slot_with_env(&[("FOLDERFOX_WORKER_TEST_CRASH", "1")]);
    let p = Path::new("/nonexistent/crash.pdf");
    assert!(matches!(info(&slot, p, Duration::from_secs(5)), Err(PreviewError::Worker(_))));
    assert_eq!(info(&slot, p, Duration::from_secs(5)), Err(PreviewError::Poisoned));
}

#[test]
fn missing_worker_stays_unavailable_on_repeated_calls() {
    let slot = Slot::new(Box::new(|| {
        Err(SpawnError::Unavailable("folderfox-preview-worker binary not found alongside folderfox".into()))
    }));
    for attempt in 0..3 {
        let res = slot.call_worker(0, 0, None, Duration::from_secs(1), |_| Ok::<(), CallError>(()));
        assert_eq!(res, Err(WorkerError::Unavailable), "attempt {attempt}");
    }
    let res = slot.call(0, 0, None, Duration::from_secs(1), |_| Ok::<(), CallError>(()));
    assert!(matches!(res, Err(PreviewError::Worker(_))), "{res:?}");
}

#[test]
fn failed_spawn_or_handshake_is_crash_never_unavailable() {
    let slot = Slot::new(Box::new(|| {
        Err(SpawnError::Failed("preview worker handshake timed out".into()))
    }));
    assert_eq!(
        slot.call_worker(0, 0, None, Duration::from_secs(1), |_| Ok::<(), CallError>(())),
        Err(WorkerError::Crash)
    );
    // Backoff after a hard spawn failure must still report Crash, never Unavailable.
    assert_eq!(
        slot.call_worker(0, 0, None, Duration::from_secs(1), |_| Ok::<(), CallError>(())),
        Err(WorkerError::Crash)
    );
}

#[test]
fn healthy_worker_domain_error_does_not_poison_or_back_off() {
    let slot = slot_with_env(&[]);
    let p = Path::new("/nonexistent/missing.pdf");
    assert!(matches!(info(&slot, p, Duration::from_secs(5)), Err(PreviewError::Worker(_))));
    assert!(matches!(info(&slot, p, Duration::from_secs(5)), Err(PreviewError::Worker(_))));
}

#[test]
fn rewritten_file_stops_being_poisoned() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("broken.pdf");
    std::fs::write(&path, b"first version").unwrap();
    let mut health = Health::default();
    let stamp = poison_stamp(&path);
    health.poisoned.insert(path.clone(), stamp);
    assert!(health.is_poisoned(&path));
    // An unchanged file stays refused.
    assert_eq!(health.poisoned.get(&path), Some(&stamp));

    // Rewriting the file with another size/mtime clears the poison.
    std::fs::write(&path, b"second, longer version").unwrap();
    assert_ne!(poison_stamp(&path), stamp);
    assert!(!health.is_poisoned(&path));
    assert!(health.poisoned.is_empty());
}

#[test]
fn stale_generation_is_dropped_within_same_scope_only() {
    let slot = slot_with_env(&[]);
    slot.register_scope(1);
    slot.register_scope(2);
    assert_eq!(slot.call(1, 5, None, Duration::from_secs(5), |_| Ok(())), Ok(()));
    assert_eq!(slot.call(1, 3, None, Duration::from_secs(5), |_| Ok(())), Err(PreviewError::Stale));
    assert_eq!(slot.call(1, 5, None, Duration::from_secs(5), |_| Ok(())), Ok(()));
    // Another preview scope is unaffected by scope 1's higher generation.
    assert_eq!(slot.call(2, 1, None, Duration::from_secs(5), |_| Ok(())), Ok(()));
    assert_eq!(slot.call(0, 0, None, Duration::from_secs(5), |_| Ok(())), Ok(()));
    slot.drop_scope(1);
    // Late calls for a dropped scope fail as Stale and never recreate the entry.
    assert_eq!(slot.call(1, 6, None, Duration::from_secs(5), |_| Ok(())), Err(PreviewError::Stale));
    assert!(!slot.latest_by_scope.lock().unwrap().contains_key(&1));
    slot.drop_scope(2);
}

#[test]
fn metadata_slot_answers_while_render_slot_is_hung() {
    let render = Arc::new(slot_with_env(&[("FOLDERFOX_WORKER_TEST_HANG", "1")]));
    let meta = slot_with_env(&[]);
    let r = render.clone();
    let hung = thread::spawn(move || info(&r, Path::new("/nonexistent/big.pdf"), Duration::from_secs(2)));
    thread::sleep(Duration::from_millis(300));
    let start = Instant::now();
    let res = info(&meta, Path::new("/nonexistent/meta.pdf"), Duration::from_secs(3));
    assert!(matches!(res, Err(PreviewError::Worker(_))), "{res:?}");
    assert!(start.elapsed() < Duration::from_millis(1500), "meta blocked {:?}", start.elapsed());
    assert_eq!(hung.join().unwrap(), Err(PreviewError::Timeout));
}

#[test]
fn thumb_slot_routes_and_answers_while_render_slot_is_hung() {
    let render = Arc::new(slot_with_env(&[("FOLDERFOX_WORKER_TEST_HANG", "1")]));
    let thumb = Arc::new(slot_with_env(&[]));
    let r = render.clone();
    let hung = thread::spawn(move || info(&r, Path::new("/nonexistent/big.pdf"), Duration::from_secs(2)));
    thread::sleep(Duration::from_millis(300));
    let start = Instant::now();
    let res = with_thumb_slot(|| {
        let (target, routed) = effective_slot(&render, &render, &thumb);
        assert!(routed, "with_thumb_slot must divert RENDER calls to THUMB");
        info(target, Path::new("/nonexistent/thumb.pdf"), Duration::from_secs(3))
    });
    assert!(matches!(res, Err(PreviewError::Worker(_))), "{res:?}");
    assert!(start.elapsed() < Duration::from_millis(1500), "thumb blocked {:?}", start.elapsed());
    assert!(!IN_THUMB_SLOT.with(std::cell::Cell::get), "IN_THUMB_SLOT must reset after return");
    assert_eq!(hung.join().unwrap(), Err(PreviewError::Timeout));
}

#[test]
fn extract_pdf_text_cancellable_returns_immediately_when_cancelled() {
    let cancel = AtomicBool::new(true);
    let start = Instant::now();
    let res = extract_pdf_text_cancellable(Path::new("/nonexistent/cancel.pdf"), 4096, &cancel);
    assert_eq!(res, Err(PreviewError::Stale));
    assert!(start.elapsed() < Duration::from_millis(200), "cancelled call blocked: {:?}", start.elapsed());

    // Use an isolated slot to prove a cancelled call never invokes the spawner,
    // without racing against parallel tests that share the global `META` slot.
    let spawned = Arc::new(AtomicBool::new(false));
    let spawned_flag = spawned.clone();
    let slot = Slot::new(Box::new(move || {
        spawned_flag.store(true, Ordering::SeqCst);
        Err(SpawnError::Unavailable("must not spawn when cancelled".into()))
    }));
    let res: Result<(), PreviewError> = slot.call_with_cancel(
        0,
        0,
        Some(Path::new("/nonexistent/cancel.pdf")),
        LIGHT_TIMEOUT,
        Some(&cancel),
        |_| Ok(()),
    );
    assert_eq!(res, Err(PreviewError::Stale));
    assert!(!spawned.load(Ordering::SeqCst), "cancelled call must not spawn a preview worker");
}
