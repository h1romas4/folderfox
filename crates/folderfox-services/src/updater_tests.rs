use super::*;

#[test]
fn update_state_identity_separates_installations() {
    let a = install_key(PackageKind::LinuxTar, Path::new("/tmp/folderfox-a/folderfox"));
    let b = install_key(PackageKind::LinuxTar, Path::new("/tmp/folderfox-b/folderfox"));
    let appimage = install_key(PackageKind::AppImage, Path::new("/tmp/folderfox-a/folderfox"));
    assert_ne!(a, b);
    assert_ne!(a, appimage);
    let mut state = UpdateState::default();
    assert!(state_belongs_to(&state, &a), "legacy state without identity is claimable");
    state.install = a.clone();
    assert!(state_belongs_to(&state, &a));
    assert!(!state_belongs_to(&state, &b));
}

#[test]
fn semver_ordering_handles_dev_and_stable() {
    assert!(is_newer_version("0.12.0-dev.10", "0.12.0-dev.11"));
    assert!(is_newer_version("0.12.0-dev.11", "0.12.0"));
    assert!(is_newer_version("0.12.0", "0.12.1"));
    assert!(is_newer_version("0.12.9", "0.13.0"));
    assert!(!is_newer_version("0.12.0-dev.11", "0.12.0-dev.11"));
    assert!(!is_newer_version("0.12.0", "0.12.0-dev.99"));
}

#[test]
fn mirror_url_formatting() {
    assert_eq!(build_api_url(""), RELEASES_API);
    assert_eq!(
        build_api_url("https://mirror.example.com/"),
        format!("https://mirror.example.com/{RELEASES_API}")
    );
    assert_eq!(
        build_api_url("https://mirror.example.com/latest.json"),
        "https://mirror.example.com/latest.json"
    );
}

#[test]
fn signed_app_bundles_are_manual_updates_only() {
    let exe = Path::new("/Applications/FolderFox.app/Contents/MacOS/folderfox");
    assert_eq!(install_target_for("macos", exe), None);
    assert_eq!(install_target_for("windows", exe), Some((PackageKind::WindowsZip, exe.to_owned())));
    #[cfg(target_os = "macos")]
    assert_eq!(self_update_kind(exe), None);
}

#[test]
fn package_names_and_comment_bind_version() {
    let win = package_asset(PackageKind::WindowsZip, "0.12.0");
    let arch = if cfg!(target_arch = "aarch64") { "arm64" } else { "x64" };
    let image_arch = if cfg!(target_arch = "aarch64") { "aarch64" } else { "x86_64" };
    assert_eq!(win, format!("folderfox-v0.12.0-windows-{arch}.zip"));
    assert_eq!(package_asset(PackageKind::LinuxTar, "0.12.0"), format!("folderfox-v0.12.0-linux-{arch}.tar.gz"));
    assert_eq!(package_asset(PackageKind::AppImage, "0.12.0"), format!("folderfox-v0.12.0-{image_arch}.AppImage"));
    assert_eq!(expected_comment(PackageKind::WindowsZip, "0.12.0"), format!("folderfox 0.12.0 {win}"));
    // The comment differs per kind, so a signature for one asset is not valid for another.
    assert_eq!(
        expected_comment(PackageKind::AppImage, "0.12.0"),
        format!("folderfox 0.12.0 folderfox-v0.12.0-{image_arch}.AppImage")
    );
    assert_ne!(
        expected_comment(PackageKind::LinuxTar, "0.12.0"),
        expected_comment(PackageKind::AppImage, "0.12.0")
    );
    assert_ne!(
        expected_comment(PackageKind::LinuxTar, "0.12.0"),
        expected_comment(PackageKind::LinuxTar, "0.12.1")
    );
}

#[test]
fn package_asset_matches_x86_64_and_aarch64() {
    assert_eq!(
        package_asset_for_arch(PackageKind::WindowsZip, "0.12.0", "x86_64"),
        "folderfox-v0.12.0-windows-x64.zip"
    );
    assert_eq!(
        package_asset_for_arch(PackageKind::WindowsZip, "0.12.0", "aarch64"),
        "folderfox-v0.12.0-windows-arm64.zip"
    );
    assert_eq!(
        package_asset_for_arch(PackageKind::LinuxTar, "0.12.0", "x86_64"),
        "folderfox-v0.12.0-linux-x64.tar.gz"
    );
    assert_eq!(
        package_asset_for_arch(PackageKind::LinuxTar, "0.12.0", "aarch64"),
        "folderfox-v0.12.0-linux-arm64.tar.gz"
    );
    assert_eq!(
        package_asset_for_arch(PackageKind::AppImage, "0.12.0", "x86_64"),
        "folderfox-v0.12.0-x86_64.AppImage"
    );
    assert_eq!(
        package_asset_for_arch(PackageKind::AppImage, "0.12.0", "aarch64"),
        "folderfox-v0.12.0-aarch64.AppImage"
    );
}

#[test]
fn package_must_be_newer_and_signed() {
    let k = PackageKind::LinuxTar;
    let older = verify_package(k, b"zip", "x", "0.0.1", MINISIGN_PUBLIC_KEY);
    assert!(older.unwrap_err().contains("not newer"));
    let unsigned = verify_package(k, b"zip", "not a signature", "999.0.0", MINISIGN_PUBLIC_KEY);
    assert!(unsigned.is_err());
}

#[test]
fn release_files_are_found_with_their_size() {
    let release = serde_json::json!({ "assets": [
        { "name": "a.zip.minisig", "browser_download_url": "https://x/s", "size": 310 },
        { "name": "a.zip", "browser_download_url": "https://x/a", "size": 58_000_000u64 },
        { "name": "b.zip", "browser_download_url": "https://x/b" },
    ] });
    assert_eq!(find_asset(&release, "a.zip"), Some(("https://x/a".into(), 58_000_000)));
    assert_eq!(find_asset(&release, "b.zip"), Some(("https://x/b".into(), 0)));
    assert_eq!(find_asset(&release, "c.zip"), None);
    assert_eq!(find_asset(&serde_json::json!({}), "a.zip"), None);
    // No size, or far too much: not even asked for.
    for size in [0, MAX_PACKAGE + 1] {
        assert!(fetch_package("https://x/b", size, Path::new("/nowhere/x")).is_err());
    }
}

#[test]
fn one_check_at_a_time() {
    let turn = Turn::take().unwrap();
    assert_eq!(progress(), Some((0, 0)));
    assert!(Turn::take().is_none());
    drop(turn);
    assert_eq!(progress(), None);
}

#[test]
fn https_only_mirrors() {
    assert_eq!(build_api_url("http://mirror.example.com"), RELEASES_API);
    assert_eq!(apply_mirror("http://mirror.example.com", "https://github.com/x"), "https://github.com/x");
}

fn zip_of(files: &[(&str, &[u8])]) -> Vec<u8> {
    use std::io::Write as _;
    let mut out = std::io::Cursor::new(Vec::new());
    let mut w = zip::ZipWriter::new(&mut out);
    for (name, data) in files {
        w.start_file(*name, zip::write::SimpleFileOptions::default()).unwrap();
        w.write_all(data).unwrap();
    }
    w.finish().unwrap();
    out.into_inner()
}

#[test]
fn package_entries_take_known_files_only() {
    let exe = WINDOWS_FILES[0];
    let z = zip_of(&[(&format!("folderfox-v1-x/{exe}"), b"EXE"), ("folderfox-v1-x/README.md", b"r"), ("evil/../x.dll", b"d")]);
    let e = package_entries(PackageKind::WindowsZip, &z).unwrap();
    assert_eq!(e.len(), 1);
    assert_eq!(e[0], (exe, b"EXE".to_vec()));
    let no_exe = zip_of(&[("README.md", b"r")]);
    assert!(package_entries(PackageKind::WindowsZip, &no_exe).is_err());
}

#[test]
fn failed_probe_restores_every_file() {
    let dir = std::env::temp_dir().join(format!("folderfox-update-test-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let exe = dir.join("folderfox-fake.exe");
    let worker = dir.join("worker-fake.exe");
    std::fs::write(&exe, b"OLD_EXE").unwrap();
    std::fs::write(&worker, b"OLD_WORKER").unwrap();
    // Not runnable: the probe fails and everything must be restored.
    let files = vec![(exe.clone(), b"NEW_EXE".to_vec()), (worker.clone(), b"NEW_WORKER".to_vec())];
    assert!(install_files(&files, &exe).is_err());
    assert_eq!(std::fs::read(&exe).unwrap(), b"OLD_EXE");
    assert_eq!(std::fs::read(&worker).unwrap(), b"OLD_WORKER");
    for p in [&exe, &worker] {
        assert!(!sidecar_path(p, "new").exists() && !sidecar_path(p, "bak").exists());
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// Builds a `.tar.gz` from `(path, kind, data)`; symlinks use `data` as the link target.
fn targz_of(files: &[(&str, tar::EntryType, &[u8])]) -> Vec<u8> {
    let mut tb = tar::Builder::new(Vec::new());
    for (path, ty, data) in files {
        let mut h = tar::Header::new_gnu();
        h.set_entry_type(*ty);
        h.set_mode(0o755);
        if *ty == tar::EntryType::Symlink {
            h.set_size(0);
            tb.append_link(&mut h, path, std::str::from_utf8(data).unwrap()).unwrap();
        } else {
            h.set_size(data.len() as u64);
            tb.append_data(&mut h, path, *data).unwrap();
        }
    }
    let tar_bytes = tb.into_inner().unwrap();
    let mut gz = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
    std::io::Write::write_all(&mut gz, &tar_bytes).unwrap();
    gz.finish().unwrap()
}

const REG: tar::EntryType = tar::EntryType::Regular;

#[test]
fn tar_entries_take_known_files_from_nested_folder_only() {
    let t = targz_of(&[
        ("folderfox-v1-linux-x64/folderfox", REG, b"EXE"),
        ("folderfox-v1-linux-x64/folderfox-look", REG, b"LOOK"),
        ("folderfox-v1-linux-x64/README.md", REG, b"r"),
        ("folderfox-v1-linux-x64/install.sh", REG, b"sh"),
        ("folderfox-v1-linux-x64/folderfox.desktop", REG, b"d"),
        ("a/b/c/folderfox-preview-worker", REG, b"W"),
    ]);
    let e = package_entries(PackageKind::LinuxTar, &t).unwrap();
    assert_eq!(e.len(), 3);
    assert!(e.contains(&("folderfox", b"EXE".to_vec())));
    assert!(e.contains(&("folderfox-look", b"LOOK".to_vec())));
    assert!(e.contains(&("folderfox-preview-worker", b"W".to_vec())));
    // Flat archive works too.
    let flat = targz_of(&[("folderfox", REG, b"EXE")]);
    assert_eq!(package_entries(PackageKind::LinuxTar, &flat).unwrap().len(), 1);
}

#[test]
fn tar_entries_require_main_binary_and_reject_duplicates() {
    let no_exe = targz_of(&[("d/README.md", REG, b"r"), ("d/folderfox-look", REG, b"L")]);
    assert!(package_entries(PackageKind::LinuxTar, &no_exe).unwrap_err().contains("missing"));
    let dup = targz_of(&[("one/folderfox", REG, b"A"), ("two/folderfox", REG, b"B")]);
    assert!(package_entries(PackageKind::LinuxTar, &dup).unwrap_err().contains("duplicate"));
    assert!(package_entries(PackageKind::LinuxTar, b"not a tarball").is_err());
}

#[test]
fn tar_entries_ignore_symlinks_and_non_regular() {
    let t = targz_of(&[
        ("d/folderfox", REG, b"EXE"),
        // A symlink named like a known file must neither count nor be a duplicate.
        ("d/sub/folderfox-look", tar::EntryType::Symlink, b"/etc/passwd"),
        ("d/folderfox-preview-worker", tar::EntryType::Directory, b""),
    ]);
    let e = package_entries(PackageKind::LinuxTar, &t).unwrap();
    assert_eq!(e, vec![("folderfox", b"EXE".to_vec())]);
    // A symlink alone does not satisfy the required main binary.
    let only_link = targz_of(&[("d/folderfox", tar::EntryType::Symlink, b"/bin/sh")]);
    assert!(package_entries(PackageKind::LinuxTar, &only_link).is_err());
}

#[test]
fn tar_entries_reject_oversized_files() {
    let t = targz_of(&[("d/folderfox", REG, b"0123456789abcdef")]);
    assert!(tar_entries(&t, LINUX_FILES, 8).unwrap_err().contains("too large"));
    assert!(tar_entries(&t, LINUX_FILES, 16).is_ok());
    // Oversized files that are not part of the package are skipped, not rejected.
    let t2 = targz_of(&[("d/folderfox", REG, b"EXE"), ("d/big.bin", REG, b"0123456789abcdef")]);
    assert_eq!(tar_entries(&t2, LINUX_FILES, 8).unwrap().len(), 1);
}

#[test]
fn appimage_blob_needs_elf_header() {
    let mut ok = vec![0u8; 8192];
    ok[..4].copy_from_slice(b"\x7fELF");
    assert!(package_entries(PackageKind::AppImage, &ok).unwrap().is_empty());
    assert!(package_entries(PackageKind::AppImage, &vec![0u8; 8192]).is_err());
    assert!(package_entries(PackageKind::AppImage, b"\x7fELF").is_err());
}

#[test]
fn install_kinds_decide_self_update() {
    let yes = |_: &Path| true;
    let no = |_: &Path| false;
    let p = Path::new;
    // Windows: any writable folder.
    assert!(updatable(PackageKind::WindowsZip, p("C:/F/folderfox.exe"), true, &yes));
    assert!(!updatable(PackageKind::WindowsZip, p("C:/Program Files/F/folderfox.exe"), true, &no));
    // Linux tar.gz: writable, not a system package path.
    assert!(updatable(PackageKind::LinuxTar, p("/home/u/folderfox/folderfox"), true, &yes));
    assert!(updatable(PackageKind::LinuxTar, p("/usr/local/bin/folderfox"), true, &yes));
    assert!(!updatable(PackageKind::LinuxTar, p("/usr/bin/folderfox"), true, &yes));
    assert!(!updatable(PackageKind::LinuxTar, p("/opt/folderfox/folderfox"), true, &no));
    // AppImage: needs the file to exist and a writable folder.
    assert!(updatable(PackageKind::AppImage, p("/home/u/Apps/f.AppImage"), true, &yes));
    assert!(!updatable(PackageKind::AppImage, p("/home/u/Apps/f.AppImage"), false, &yes));
    assert!(!updatable(PackageKind::AppImage, p("/opt/f.AppImage"), true, &no));
}

#[test]
fn appimage_variable_of_another_program_is_not_a_target() {
    let dir = tempfile::tempdir().unwrap();
    let base = std::fs::canonicalize(dir.path()).unwrap();
    let (mount, other) = (base.join("mount"), base.join("other"));
    let exe = mount.join("usr/bin/folderfox");
    std::fs::create_dir_all(exe.parent().unwrap()).unwrap();
    std::fs::create_dir_all(&other).unwrap();
    std::fs::write(&exe, b"EXE").unwrap();
    let image = base.join("folderfox.AppImage");
    std::fs::write(&image, b"IMAGE").unwrap();
    let of = |mount: Option<&Path>| linux_install_target(&exe, Some(image.clone()), mount.map(Path::to_path_buf));

    assert_eq!(of(Some(&mount)), (PackageKind::AppImage, image.clone()));
    assert_eq!(validated_appimage_path_for(&exe, Some(image.clone()), Some(mount.clone())), Some(image.clone()));
    // Inherited from another AppImage, or set by hand.
    let own = (PackageKind::LinuxTar, exe.clone());
    assert_eq!(of(Some(&other)), own);
    assert_eq!(validated_appimage_path_for(&exe, Some(image.clone()), Some(other.clone())), None);
    assert_eq!(of(Some(Path::new("/"))), own);
    assert_eq!(of(None), own);
    assert_eq!(linux_install_target(&exe, None, Some(mount.clone())), own);
}

#[test]
fn only_a_plain_file_is_replaced_by_an_update() {
    let dir = tempfile::tempdir().unwrap();
    let image = dir.path().join("folderfox.AppImage");
    assert!(!is_replaceable(&image), "missing");
    std::fs::write(&image, b"IMAGE").unwrap();
    assert!(is_replaceable(&image));
    assert!(!is_replaceable(dir.path()), "a folder");
    assert!(!is_replaceable(Path::new("folderfox.AppImage")), "not a full path");
    #[cfg(unix)]
    {
        let link = dir.path().join("link.AppImage");
        std::os::unix::fs::symlink(&image, &link).unwrap();
        assert!(!is_replaceable(&link), "a link");
    }
}

#[test]
fn rollback_only_touches_folderfox_binaries() {
    let dir = tempfile::tempdir().unwrap();
    let exe = dir.path().join("folderfox");
    let notes = dir.path().join("notes.txt");
    std::fs::write(&exe, b"NEW_EXE").unwrap();
    std::fs::write(sidecar_path(&exe, "bak"), b"OLD_EXE").unwrap();
    std::fs::write(&notes, b"user notes").unwrap();
    std::fs::write(sidecar_path(&notes, "bak"), b"user backup").unwrap();
    let unrelated = dir.path().join("other-program");
    std::fs::write(&unrelated, b"OTHER_NEW").unwrap();
    std::fs::write(sidecar_path(&unrelated, "bak"), b"OTHER_OLD").unwrap();

    let errs = restore_known_backups(PackageKind::LinuxTar, &exe);
    assert!(errs.is_empty(), "{errs:?}");
    assert_eq!(std::fs::read(&exe).unwrap(), b"OLD_EXE");
    assert!(!sidecar_path(&exe, "bak").exists());
    // User files and unrelated `.bak` files are left alone.
    assert_eq!(std::fs::read(&notes).unwrap(), b"user notes");
    assert_eq!(std::fs::read(sidecar_path(&notes, "bak")).unwrap(), b"user backup");
    assert_eq!(std::fs::read(&unrelated).unwrap(), b"OTHER_NEW");
    assert_eq!(std::fs::read(sidecar_path(&unrelated, "bak")).unwrap(), b"OTHER_OLD");
}

#[test]
fn appimage_install_rolls_back_when_probe_fails() {
    let dir = std::env::temp_dir().join(format!("folderfox-appimage-test-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let img = dir.join("folderfox-test.AppImage");
    std::fs::write(&img, b"OLD_IMAGE").unwrap();
    // Garbage is not executable: the probe of `.new` fails, the original stays untouched.
    assert!(install_appimage(&img, b"NEW_IMAGE").is_err());
    assert_eq!(std::fs::read(&img).unwrap(), b"OLD_IMAGE");
    assert!(!sidecar_path(&img, "new").exists() && !sidecar_path(&img, "bak").exists());
    let _ = std::fs::remove_dir_all(&dir);
}

/// No system hands out this process ID.
const DEAD_PID: u32 = 999_999_999;

/// A folder with a swapped-in update to 0.13.0 that nobody confirmed yet.
fn pending_update() -> (tempfile::TempDir, PathBuf, UpdateState) {
    let dir = tempfile::tempdir().unwrap();
    let exe = dir.path().join("folderfox");
    let look = dir.path().join("folderfox-look");
    std::fs::write(&exe, b"NEW_EXE").unwrap();
    std::fs::write(&look, b"NEW_LOOK").unwrap();
    std::fs::write(sidecar_path(&exe, "bak"), b"OLD_EXE").unwrap();
    std::fs::write(sidecar_path(&look, "bak"), b"OLD_LOOK").unwrap();
    std::fs::create_dir_all(dir.path().join(STAGE_DIR)).unwrap();
    let state = UpdateState {
        stage: UpdateStage::PendingVerify,
        to_version: "0.13.0".into(),
        install: "linux-tar|/tmp/folderfox".into(),
        ..Default::default()
    };
    (dir, exe, state)
}

fn launch(exe: &Path, state: &mut UpdateState, args: &[&str], me: u32, alive: &dyn Fn(u32) -> bool) -> PendingVerifyAction {
    let service = is_service_mode(args.first().map(std::ffi::OsStr::new));
    track_pending_verify(PackageKind::LinuxTar, exe, state, true, service, me, alive)
}

#[test]
fn pid_liveness() {
    assert!(is_pid_alive(std::process::id()));
    assert!(!is_pid_alive(DEAD_PID));
    assert!(!is_pid_alive(0));
    assert!(!is_pid_alive(u32::MAX));
    // Ended but not collected yet (a zombie on Unix, an open handle on Windows).
    let mut child = std::process::Command::new(std::env::current_exe().unwrap())
        .arg("--list")
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .unwrap();
    let pid = child.id();
    let start = std::time::Instant::now();
    while is_pid_alive(pid) && start.elapsed() < Duration::from_secs(30) {
        std::thread::sleep(Duration::from_millis(20));
    }
    let ended = !is_pid_alive(pid);
    let _ = child.wait();
    assert!(ended || !cfg!(any(target_os = "linux", windows)));
}

#[test]
fn service_modes_never_attempt_or_roll_back() {
    let (dir, exe, mut state) = pending_update();
    let dead = |_: u32| false;
    for round in 0..3 {
        for mode in SERVICE_MODES {
            assert_eq!(launch(&exe, &mut state, &[mode, "x"], 100 + round, &dead), PendingVerifyAction::Ignore, "{mode}");
            assert!(!state.verify_attempted && state.verify_pid.is_none(), "{mode}");
        }
    }
    // Not even after a window launch that did crash: the next one handles it.
    assert_eq!(launch(&exe, &mut state, &[], 200, &dead), PendingVerifyAction::RecordAttempt);
    assert_eq!(launch(&exe, &mut state, &["--api", "{}"], 201, &dead), PendingVerifyAction::Ignore);
    assert_eq!((state.stage, state.verify_pid), (UpdateStage::PendingVerify, Some(200)));
    assert!(state.failed_version.is_empty());
    assert_eq!(std::fs::read(&exe).unwrap(), b"NEW_EXE");
    assert!(sidecar_path(&exe, "bak").exists() && dir.path().join(STAGE_DIR).exists());

    for window in [None, Some("/home/u"), Some("--no-window"), Some("--new-window"), Some("--wake-plugin=x")] {
        assert!(!is_service_mode(window.map(std::ffi::OsStr::new)), "{window:?}");
    }
}

#[test]
fn live_attempt_is_not_rolled_back() {
    let (_dir, exe, mut state) = pending_update();
    assert_eq!(launch(&exe, &mut state, &[], 300, &is_pid_alive), PendingVerifyAction::RecordAttempt);
    // The first launch is still starting: this test's own process stands in for it.
    state.verify_pid = Some(std::process::id());
    for _ in 0..2 {
        assert_eq!(launch(&exe, &mut state, &[], DEAD_PID, &is_pid_alive), PendingVerifyAction::Ignore);
    }
    assert_eq!((state.stage, state.verify_pid), (UpdateStage::PendingVerify, Some(std::process::id())));
    assert!(state.failed_version.is_empty());
    assert_eq!(std::fs::read(&exe).unwrap(), b"NEW_EXE");
    // An attempt without a process proves nothing: it is made again.
    state.verify_pid = None;
    assert_eq!(launch(&exe, &mut state, &[], 301, &is_pid_alive), PendingVerifyAction::RecordAttempt);
    assert_eq!(state.verify_pid, Some(301));
}

#[test]
fn dead_attempt_restores_backups_and_marks_version_failed() {
    let (dir, exe, mut state) = pending_update();
    state.verify_attempted = true;
    state.verify_pid = Some(DEAD_PID);
    let me = std::process::id();
    assert_eq!(pending_verify_action(&state, false, false, me, &is_pid_alive), PendingVerifyAction::Ignore);
    assert_eq!(main_backup(PackageKind::LinuxTar, &exe), Some(sidecar_path(&exe, "bak")));

    assert_eq!(launch(&exe, &mut state, &[], me, &is_pid_alive), PendingVerifyAction::RollBack);
    assert_eq!(std::fs::read(&exe).unwrap(), b"OLD_EXE");
    assert_eq!(std::fs::read(dir.path().join("folderfox-look")).unwrap(), b"OLD_LOOK");
    assert!(!sidecar_path(&exe, "bak").exists());
    assert!(!dir.path().join(STAGE_DIR).exists());
    assert_eq!(state.stage, UpdateStage::RolledBack);
    assert_eq!(state.failed_version, "0.13.0");
    assert!(!state.verify_attempted && state.verify_pid.is_none());
    assert!(state.rollback_reason.as_deref().unwrap().contains("новая версия не запустилась"));
    assert!(version_failed_before(&state, "0.13.0"));
    assert!(!version_failed_before(&state, "0.13.1"));
}

#[test]
fn reused_own_pid_counts_as_a_dead_attempt() {
    let (_dir, _exe, mut state) = pending_update();
    state.verify_attempted = true;
    state.verify_pid = Some(7);
    assert_eq!(pending_verify_action(&state, true, false, 7, &|_| true), PendingVerifyAction::RollBack);
}

#[test]
fn handed_over_launch_withdraws_only_its_own_attempt() {
    let (_dir, exe, mut state) = pending_update();
    assert_eq!(launch(&exe, &mut state, &[], 400, &|_| false), PendingVerifyAction::RecordAttempt);
    assert!(!withdraw_attempt(&mut state, true, 401));
    assert!(!withdraw_attempt(&mut state, false, 400));
    assert_eq!(state.verify_pid, Some(400));
    assert!(withdraw_attempt(&mut state, true, 400));
    // The next launch starts over instead of rolling back.
    assert_eq!(launch(&exe, &mut state, &[], 402, &|_| false), PendingVerifyAction::RecordAttempt);
}

#[test]
fn state_lock_refuses_a_second_holder_and_is_released_on_drop() {
    let dir = tempfile::tempdir().unwrap();
    let lock = dir.path().join("sub").join("update_state.oslock");
    let guard = acquire_lock_at(&lock, 1).expect("initial lock");
    assert!(acquire_lock_at(&lock, 2).is_none());
    drop(guard);
    // A file left behind, whatever is in it, is not a held lock.
    assert!(lock.exists());
    std::fs::write(&lock, format!("{}", std::process::id())).unwrap();
    assert!(acquire_lock_at(&lock, LOCK_ATTEMPTS).is_some());
}

#[test]
fn state_is_not_changed_without_the_lock() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("update_state.json");
    let held = acquire_lock_at(&path.with_extension("oslock"), 1).unwrap();
    let mut ran = false;
    assert!(with_state_at(&path, 2, |_| ran = true).is_none());
    assert!(!ran && !path.exists());
    drop(held);
    assert!(with_state_at(&path, LOCK_ATTEMPTS, |locked| locked.save()).unwrap().is_ok());
    assert!(path.exists());
}

#[test]
fn concurrent_state_changes_are_not_lost() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("update_state.json");
    std::thread::scope(|scope| {
        for _ in 0..4 {
            scope.spawn(|| {
                for _ in 0..5 {
                    with_state_at(&path, 3000, |locked| {
                        locked.state.last_check_unix += 1;
                        locked.save().unwrap();
                    })
                    .unwrap();
                }
            });
        }
    });
    assert_eq!(with_state_at(&path, LOCK_ATTEMPTS, |locked| locked.state.last_check_unix), Some(20));
}

#[test]
fn update_stage_keeps_the_strings_of_older_versions() {
    for (stage, text) in [
        (UpdateStage::Idle, "idle"),
        (UpdateStage::Staged, "staged"),
        (UpdateStage::PendingVerify, "pending_verify"),
        (UpdateStage::RolledBack, "rolled_back"),
        (UpdateStage::RollbackFailed, "rollback_failed"),
    ] {
        assert_eq!(serde_json::to_value(stage).unwrap(), text);
        assert_eq!(serde_json::from_value::<UpdateStage>(text.into()).unwrap(), stage);
    }
    // An unknown stage does not take the other fields with it.
    for stage in [r#""""#, r#""downloading""#, "null", "7"] {
        let json = format!(r#"{{"stage":{stage},"failed_version":"0.6.2","last_check_unix":5}}"#);
        let state: UpdateState = serde_json::from_str(&json).unwrap();
        assert_eq!((state.stage, state.failed_version.as_str(), state.last_check_unix), (UpdateStage::Idle, "0.6.2", 5));
    }
    assert_eq!(serde_json::from_str::<UpdateState>("{}").unwrap().stage, UpdateStage::Idle);
}

#[test]
fn service_modes_leave_a_staged_package_alone() {
    for mode in SERVICE_MODES {
        let service = is_service_mode(Some(std::ffi::OsStr::new(mode)));
        assert_eq!(startup_work(UpdateStage::Staged, true, service), StartupWork::Nothing, "{mode}");
    }
    assert_eq!(startup_work(UpdateStage::Staged, true, false), StartupWork::Apply);
    assert_eq!(startup_work(UpdateStage::Staged, false, false), StartupWork::Nothing);
    assert_eq!(startup_work(UpdateStage::PendingVerify, true, false), StartupWork::Verify);
    assert_eq!(startup_work(UpdateStage::RollbackFailed, true, false), StartupWork::ShowNotice);
}

#[test]
fn confirmed_start_is_saved_and_never_rolled_back() {
    let (dir, exe, mut state) = pending_update();
    let mine = state.install.clone();
    state.verify_attempted = true;
    state.verify_pid = Some(DEAD_PID);
    let path = dir.path().join("update_state.json");
    crate::util::write_json_atomic(&path, &state, false).unwrap();
    let confirm = |mine: &str| {
        with_state_at(&path, LOCK_ATTEMPTS, |locked| confirm_start(locked, PackageKind::LinuxTar, &exe, mine)).unwrap()
    };

    assert!(!confirm("linux-tar|/another/folderfox"));
    assert!(sidecar_path(&exe, "bak").exists());
    assert!(confirm(&mine));
    assert!(!sidecar_path(&exe, "bak").exists() && !dir.path().join(STAGE_DIR).exists());
    let saved: UpdateState = crate::util::load_json_resilient(&path);
    assert_eq!((saved.stage, saved.verify_attempted, saved.verify_pid), (UpdateStage::Idle, false, None));
    assert_eq!(startup_work(saved.stage, true, false), StartupWork::Nothing);
    assert_eq!(std::fs::read(&exe).unwrap(), b"NEW_EXE");
    assert!(!confirm(&mine), "only once");
}

#[test]
fn backups_stay_when_the_confirmation_cannot_be_saved() {
    let (dir, exe, state) = pending_update();
    let mine = state.install.clone();
    let lock = acquire_lock_at(&dir.path().join("test.oslock"), 1).unwrap();
    // The folder of the state file is a file: saving fails.
    let mut locked = LockedState { state, path: exe.join("update_state.json"), _lock: lock };
    assert!(!confirm_start(&mut locked, PackageKind::LinuxTar, &exe, &mine));
    assert!(sidecar_path(&exe, "bak").exists() && dir.path().join(STAGE_DIR).exists());
}

#[test]
fn a_new_package_waits_for_the_update_before() {
    let staged_by = |install: &str, stage| {
        let mut state = UpdateState { stage, install: install.into(), failed_version: "0.6.2".into(), ..Default::default() };
        claim_for_staging(&mut state, "a").map(|()| (state.install, state.failed_version))
    };
    for stage in [UpdateStage::PendingVerify, UpdateStage::RollbackFailed] {
        assert!(staged_by("a", stage).is_err() && staged_by("b", stage).is_err());
    }
    assert!(staged_by("b", UpdateStage::Staged).is_err());
    for stage in [UpdateStage::Idle, UpdateStage::Staged, UpdateStage::RolledBack] {
        assert_eq!(staged_by("a", stage), Ok(("a".into(), "0.6.2".into())));
    }
    assert_eq!(staged_by("b", UpdateStage::Idle), Ok(("a".into(), String::new())));
}

#[test]
fn stale_failed_files_are_removed_on_startup() {
    let dir = tempfile::tempdir().unwrap();
    let exe = dir.path().join("folderfox");
    let at = |name: String| dir.path().join(name);
    let stale = [
        at(format!("folderfox.failed-{DEAD_PID}")),
        at(format!("folderfox.failed-{}", std::process::id())),
        at(format!("folderfox-look.failed-{DEAD_PID}")),
    ];
    let kept = [
        exe.clone(),
        at("folderfox.bak".into()),
        at("folderfox.failed-".into()),
        at("folderfox.failed-notes".into()),
        at("folderfox.failed-+5".into()),
        at(format!("other.failed-{DEAD_PID}")),
    ];
    for p in stale.iter().chain(&kept) {
        std::fs::write(p, b"x").unwrap();
    }
    remove_failed_leftovers(PackageKind::LinuxTar, &exe);
    assert!(stale.iter().all(|p| !p.exists()), "{stale:?}");
    assert!(kept.iter().all(|p| p.exists()), "{kept:?}");

    let image = at("My.AppImage".into());
    let old = at(format!("My.AppImage.failed-{DEAD_PID}"));
    std::fs::write(&old, b"x").unwrap();
    remove_failed_leftovers(PackageKind::AppImage, &image);
    assert!(!old.exists());
}

#[test]
fn restart_waits_for_all_active_jobs() {
    assert!(restart_guard(false).is_ok());
    assert!(restart_guard(true).unwrap_err().contains("Сначала дождитесь"));
}

#[test]
fn redirect_fallback_parses_tag_and_ignores_build_metadata() {
    assert_eq!(
        parse_tag_from_redirect_location("https://github.com/kitsuneorg/folderfox/releases/tag/v0.5.1").as_deref(),
        Some("v0.5.1")
    );
    assert_eq!(
        parse_tag_from_redirect_location("/kitsuneorg/folderfox/releases/tag/v0.6.0-rc.1?foo=1").as_deref(),
        Some("v0.6.0-rc.1")
    );
    assert_eq!(parse_tag_from_redirect_location("https://github.com/kitsuneorg/folderfox/releases"), None);
    assert_eq!(parse_tag_from_redirect_location("https://github.com/kitsuneorg/folderfox/releases/tag/../../evil"), None);
    assert!(!is_newer_version("0.5.1+build.1", "0.5.1+build.2"));
    assert!(is_newer_version("0.5.0+abc", "0.5.1+def"));
}

#[test]
fn a_staged_file_is_checked_in_pieces() {
    use crate::plugins::tests::{key, sign};
    let (secret, public) = key(2);
    let dir = std::env::temp_dir().join(format!("folderfox-staged-check-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let file = dir.join("package");
    // Longer than one piece.
    let big = vec![7u8; 200 * 1024];
    let exe = WINDOWS_FILES[0];
    for (kind, data) in [
        (PackageKind::WindowsZip, zip_of(&[(exe, &big[..])])),
        (PackageKind::LinuxTar, targz_of(&[(LINUX_FILES[0], tar::EntryType::Regular, &big[..])])),
        (PackageKind::AppImage, [b"\x7fELF".as_slice(), &big].concat()),
    ] {
        std::fs::write(&file, &data).unwrap();
        let sig = sign(&secret, &data, &expected_comment(kind, "999.0.0"));
        check_package_file(kind, &file, &sig, "999.0.0", &public).unwrap();
        let other = sign(&secret, &data, "another file");
        assert!(check_package_file(kind, &file, &other, "999.0.0", &public).is_err());
        let mut changed = data.clone();
        *changed.last_mut().unwrap() ^= 1;
        std::fs::write(&file, &changed).unwrap();
        assert!(check_package_file(kind, &file, &sig, "999.0.0", &public).unwrap_err().contains("signature"));
    }
    let _ = std::fs::remove_dir_all(&dir);
}
