use super::*;
use std::io::Write as _;

#[test]
fn the_catalogue_tells_what_the_plugin_says() {
    let manifests = [
        include_str!("../../../plugins/downloader/plugin.json"),
        include_str!("../../../plugins/semantic/plugin.json"),
    ];
    let english = include_str!("../../../i18n/en.tsv");
    for raw in manifests {
        let m = Manifest::parse(raw).unwrap();
        let offer = CATALOG.iter().find(|o| o.id == m.id).unwrap();
        assert!(crate::plugin_updates::app_is(&m.min_app), "{}", m.min_app);
        assert_eq!(m.permissions, offer.permissions);
        assert_eq!((m.name.get("ru"), m.about.get("ru")), (offer.name, offer.about));
        for (ru, en) in [(offer.name, m.name.get("en")), (offer.about, m.about.get("en"))] {
            assert!(english.lines().any(|l| l.split_once('\t') == Some((ru, en))), "{ru}");
        }
    }
}

fn zip_of(files: &[(&str, &[u8])]) -> Vec<u8> {
    let mut w = zip::ZipWriter::new(std::io::Cursor::new(Vec::new()));
    for (name, data) in files {
        w.start_file(*name, zip::write::SimpleFileOptions::default()).unwrap();
        w.write_all(data).unwrap();
    }
    w.finish().unwrap().into_inner()
}

fn manifest(id: &str, api: u32) -> String {
    format!(r#"{{"api":{api},"id":"{id}","version":"1","name":{{"en":"X"}},"about":{{"en":"x"}},"program":"prog"}}"#)
}

/// A key made for the test, as minisign writes it.
pub(crate) fn key(seed: u8) -> (ed25519_dalek::SigningKey, String) {
    use base64::Engine as _;
    let secret = ed25519_dalek::SigningKey::from_bytes(&[seed; 32]);
    let mut public = b"Ed\x01\x02\x03\x04\x05\x06\x07\x08".to_vec();
    public.extend(secret.verifying_key().to_bytes());
    (secret, base64::engine::general_purpose::STANDARD.encode(public))
}

/// What `minisign -S -t <comment>` makes.
pub(crate) fn sign(secret: &ed25519_dalek::SigningKey, data: &[u8], comment: &str) -> String {
    use base64::Engine as _;
    use blake2::Digest as _;
    use ed25519_dalek::Signer as _;
    let b64 = |d: &[u8]| base64::engine::general_purpose::STANDARD.encode(d);
    let sig = secret.sign(&blake2::Blake2b512::digest(data)).to_bytes();
    let mut line = b"ED\x01\x02\x03\x04\x05\x06\x07\x08".to_vec();
    line.extend(sig);
    let all = secret.sign(&[&sig[..], comment.as_bytes()].concat()).to_bytes();
    format!("untrusted comment: x\n{}\ntrusted comment: {comment}\n{}\n", b64(&line), b64(&all))
}

fn temp(name: &str) -> PathBuf {
    let root = std::env::temp_dir().join(format!("folderfox-plugins-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    root
}

fn comment(id: &str) -> String {
    format!("folderfox-plugin {id} 1 {}", crate::plugin_updates::asset(id, "1"))
}

#[test]
fn installs_and_replaces_a_package() {
    let root = temp("install");
    let (secret, public) = key(1);
    let program = format!("prog{}", std::env::consts::EXE_SUFFIX);
    let put = |id: &str, files: &[(&str, &[u8])], expected: Option<&str>| {
        let zip = zip_of(files);
        let sig = sign(&secret, &zip, &comment(id));
        let package = open_package(&zip, &sig, &public)?;
        install_into(&root, &package, &zip, &sig, expected)
    };
    let m = manifest("demo", API);
    let with = |body: &'static [u8]| [("plugin.json", m.as_bytes()), (program.as_str(), body)];
    assert_eq!(put("demo", &with(b"one"), Some("demo")).unwrap(), "demo");
    assert_eq!(put("demo", &with(b"two"), None).unwrap(), "demo");
    assert_eq!(std::fs::read(root.join("demo").join(&program)).unwrap(), b"two");
    assert_eq!(std::fs::read_dir(&root).unwrap().count(), 1);

    // Another plugin than the one asked for, another API, no program, a path.
    let pack = |m: &str| zip_of(&[("plugin.json", m.as_bytes()), (&program, b"x")]);
    let bad = |id: &str, m: &str, expected| {
        let zip = pack(m);
        let sig = sign(&secret, &zip, &comment(id));
        open_package(&zip, &sig, &public).and_then(|p| install_into(&root, &p, &zip, &sig, expected)).is_err()
    };
    assert!(bad("other", &manifest("other", API), Some("demo")));
    assert!(bad("data", &manifest("data", API), None));
    assert!(bad("demo", &manifest("demo", API + 1), None));
    assert!(put("demo", &[("plugin.json", m.as_bytes())], None).is_err());
    assert!(put("demo", &[("plugin.json", m.as_bytes()), (&program, b"x"), ("../evil", b"x")], None).is_err());
    assert_eq!(std::fs::read(root.join("demo").join(&program)).unwrap(), b"two");
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn dev_local_installs_from_folder_and_unsigned_zip() {
    let root = temp("dev-local-root");
    let src = temp("dev-local-folder");
    let program = format!("prog{}", std::env::consts::EXE_SUFFIX);
    let m = manifest("devdemo", API);
    std::fs::create_dir_all(&src).unwrap();
    std::fs::write(src.join("plugin.json"), m.as_bytes()).unwrap();
    std::fs::write(src.join(&program), b"folder").unwrap();

    let installed = install_dev_local_into(&root, &src).unwrap();
    assert_eq!(installed.id, "devdemo");
    let home = root.join("devdemo");
    assert!(home.join(DEV_LOCAL).is_file() && !home.join(SIGNATURE).exists());
    assert!(is_dev_local_dir(&home));
    assert_eq!(std::fs::read(home.join(&program)).unwrap(), b"folder");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        let mode = std::fs::metadata(home.join(&program)).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o755);
    }

    // Reinstall the same id from an unsigned zip, replacing the local copy.
    let zip = zip_of(&[("plugin.json", m.as_bytes()), (program.as_str(), b"zip")]);
    let zip_dir = temp("dev-local-zip");
    std::fs::create_dir_all(&zip_dir).unwrap();
    let zip_path = zip_dir.join("local.zip");
    std::fs::write(&zip_path, zip).unwrap();
    let installed = install_dev_local_into(&root, &zip_path).unwrap();
    assert_eq!(installed.id, "devdemo");
    assert_eq!(std::fs::read(home.join(&program)).unwrap(), b"zip");
    assert!(home.join(DEV_LOCAL).is_file() && !home.join(SIGNATURE).exists());
    assert!(!root.join(".new-devdemo").exists() && !root.join(".old-devdemo").exists());

    // A signature next to the marker makes the folder non-local.
    std::fs::write(home.join(SIGNATURE), b"sig").unwrap();
    assert!(!is_dev_local_dir(&home));

    let _ = std::fs::remove_dir_all(&root);
    let _ = std::fs::remove_dir_all(&src);
    let _ = std::fs::remove_dir_all(&zip_dir);
}

#[test]
fn dev_local_refuses_signed_plugins_and_zip_traversal() {
    let root = temp("dev-local-refuse");
    let program = format!("prog{}", std::env::consts::EXE_SUFFIX);
    let m = manifest("officialdemo", API);

    // An installed signed plugin must never be replaced by a local one.
    let home = root.join("officialdemo");
    std::fs::create_dir_all(&home).unwrap();
    std::fs::write(home.join(SIGNATURE), b"official-signature").unwrap();
    let src = temp("dev-local-src");
    std::fs::create_dir_all(&src).unwrap();
    std::fs::write(src.join("plugin.json"), m.as_bytes()).unwrap();
    std::fs::write(src.join(&program), b"local").unwrap();
    assert!(install_dev_local_into(&root, &src).is_err());
    assert_eq!(std::fs::read(home.join(SIGNATURE)).unwrap(), b"official-signature");
    assert!(!home.join(DEV_LOCAL).exists());
    assert_eq!(std::fs::read_dir(&root).unwrap().count(), 1);

    // Zip entries escaping the plugin folder are rejected.
    let evil_base = temp("dev-local-evil");
    let evil_root = evil_base.join("plugins");
    std::fs::create_dir_all(&evil_root).unwrap();
    let zip = zip_of(&[("plugin.json", m.as_bytes()), (program.as_str(), b"x"), ("../evil", b"x")]);
    let zip_dir = temp("dev-local-evil-zip");
    std::fs::create_dir_all(&zip_dir).unwrap();
    let zip_path = zip_dir.join("evil.zip");
    std::fs::write(&zip_path, zip).unwrap();
    assert!(install_dev_local_into(&evil_root, &zip_path).is_err());
    assert!(!evil_root.join("officialdemo").exists());
    assert!(!evil_base.join("evil").exists());

    let _ = std::fs::remove_dir_all(&root);
    let _ = std::fs::remove_dir_all(&src);
    let _ = std::fs::remove_dir_all(&evil_base);
    let _ = std::fs::remove_dir_all(&zip_dir);
}

#[test]
fn usable_for_requires_developer_mode_for_local_plugins() {
    let mut prefs = Prefs::default();
    assert!(!prefs.allow_unsigned_local);
    let local_manifest = Manifest::parse(&manifest("test-local", API)).unwrap();
    let local = Installed {
        manifest: local_manifest.clone(),
        dir: PathBuf::from("/nonexistent"),
        sound: false,
        dev_local: true,
    };
    assert!(!local.usable_for(&prefs));
    prefs.allow_unsigned_local = true;
    assert!(local.usable_for(&prefs));
    assert!(!local.usable(), "usable() stays signed-only");

    let signed_manifest = Manifest::parse(&manifest("test-signed", API)).unwrap();
    let signed = Installed {
        manifest: signed_manifest.clone(),
        dir: PathBuf::from("/nonexistent"),
        sound: true,
        dev_local: false,
    };
    assert!(signed.usable_for(&Prefs::default()));
    let broken = Installed {
        manifest: signed_manifest,
        dir: PathBuf::from("/nonexistent"),
        sound: false,
        dev_local: false,
    };
    assert!(!broken.usable_for(&prefs));
}

#[test]
fn host_action_and_vfs_validators_are_strict() {
    assert!(is_safe_open_url("https://example.com/path?q=1#frag"));
    assert!(is_safe_open_url("https://[::1]:8443/ok"));
    for bad in [
        "",
        "http://example.com",
        "https://",
        "https:///etc/passwd",
        "https://?x=1",
        "https://#frag",
        "https://user:pass@example.com/x",
        "https://example.com/\"evil\"",
        "https://example.com/<tag>",
        "https://example.com/a\\b",
        "file:///etc/passwd",
        "javascript:alert(1)",
        "ftp://example.com/x",
        "https://example.com/a b",
        "https://example.com/a\nb",
        "https://example.com/a\0b",
    ] {
        assert!(!is_safe_open_url(bad), "{bad}");
    }
    assert!(safe_copy_text("hello"));
    assert!(!safe_copy_text(&"a".repeat(MAX_COPY_TEXT + 1)));
    assert!(!safe_copy_text("a\0b"));
    assert!(safe_refresh_path(Path::new("/tmp")));
    assert!(!safe_refresh_path(Path::new("")));

    assert_eq!(normalize_remote_path("/photos/2026", true).as_deref(), Ok("photos/2026"));
    assert_eq!(normalize_remote_path("", true).as_deref(), Ok(""));
    assert!(normalize_remote_path("", false).is_err());
    assert!(normalize_remote_path(".", false).is_err());
    assert!(normalize_remote_path(".", true).is_err());
    assert!(normalize_remote_path("./", false).is_err());
    assert!(normalize_remote_path("/photos/./2026", true).is_err());
    assert!(normalize_remote_path("/photos//2026", true).is_err());
    assert!(normalize_remote_path("/photos/../secret", true).is_err());
    assert!(normalize_remote_path("/photos\\..\\secret", true).is_err());
    assert!(normalize_remote_path("/photos\0x", true).is_err());
    assert!(valid_remote_name("photo.jpg"));
    assert!(!valid_remote_name(""));
    assert!(!valid_remote_name("."));
    assert!(!valid_remote_name(".."));
    assert!(!valid_remote_name("../evil"));
    assert!(!valid_remote_name("a/b"));
    assert!(!valid_remote_name("a\0b"));

    // Dropping waiters for an older session serial must not affect a newer session.
    let (tx_old, rx_old) = mpsc::channel();
    let (tx_new, rx_new) = mpsc::channel();
    lock(&BRIDGE_WAITERS).insert(("serial-test".into(), 10, 1), tx_old);
    lock(&BRIDGE_WAITERS).insert(("serial-test".into(), 11, 2), tx_new);
    drop_plugin_waiters("serial-test", 10);
    assert!(matches!(rx_old.try_recv(), Err(mpsc::TryRecvError::Disconnected)));
    assert!(matches!(rx_new.try_recv(), Err(mpsc::TryRecvError::Empty)));
    lock(&BRIDGE_WAITERS).remove(&("serial-test".into(), 11, 2));
}

#[test]
fn only_our_signature_opens_a_package() {
    let ((ours, public), (theirs, _)) = (key(1), key(2));
    let program = format!("prog{}", std::env::consts::EXE_SUFFIX);
    let zip = zip_of(&[("plugin.json", manifest("demo", API).as_bytes()), (&program, b"x")]);
    let good = sign(&ours, &zip, &comment("demo"));
    assert!(open_package(&zip, &good, &public).is_ok());
    assert!(open_package(&zip, "", &public).is_err());
    assert!(open_package(&zip, &sign(&theirs, &zip, &comment("demo")), &public).is_err());
    // One more byte; signed as another plugin, version or file of the release.
    assert!(open_package(&[&zip[..], b"x"].concat(), &good, &public).is_err());
    let other = comment("demo").replacen("demo", "other", 1);
    for name in [comment("other"), other, comment("demo").replace(" 1 ", " 2 "), "folderfox 1 folderfox-v1.zip".into()] {
        assert!(open_package(&zip, &sign(&ours, &zip, &name), &public).is_err(), "{name}");
    }
    // The comment cannot be changed under a good signature.
    assert!(open_package(&zip, &good.replace(" demo 1 ", " demo 2 "), &public).is_err());
    // A plugin from the release of FolderFox 0.3.2 and older still opens.
    let legacy = sign(&ours, &zip, &format!("folderfox 1 {}", old_asset("demo", "1")));
    assert_eq!(open_package(&zip, &legacy, &public).is_ok(), cfg!(any(windows, target_os = "linux")));
}

#[test]
fn a_changed_plugin_is_not_run() {
    let root = temp("changed");
    let (secret, public) = key(1);
    let program = format!("prog{}", std::env::consts::EXE_SUFFIX);
    let zip = zip_of(&[("plugin.json", manifest("demo", API).as_bytes()), (&program, b"good")]);
    let sig = sign(&secret, &zip, &comment("demo"));
    let home = root.join("demo");
    let fresh = || {
        let package = open_package(&zip, &sig, &public).unwrap();
        install_into(&root, &package, &zip, &sig, None).unwrap();
        assert!(check_files(&home, &public).is_ok());
    };
    fresh();
    assert!(check_files(&home, &key(2).1).is_err());
    for (name, data) in [(program.as_str(), &b"evil"[..]), (&program, b"good and more"), ("version.dll", b"x")] {
        std::fs::write(home.join(name), data).unwrap();
        assert!(check_files(&home, &public).is_err(), "{name}");
        fresh();
    }
    for name in [PACKAGE, SIGNATURE, program.as_str()] {
        std::fs::remove_file(home.join(name)).unwrap();
        assert!(check_files(&home, &public).is_err(), "{name}");
        fresh();
    }
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn jobs_follow_the_plugin() {
    crate::init_hooks();
    let jobs: Jobs = Arc::default();
    let state = |phase| folderfox_plugin::Job {
        id: "1".into(),
        title: "file.zip".into(),
        phase,
        done: 5,
        total: 10,
        ..Default::default()
    };
    show_job("p", &jobs, state(Phase::Running));
    let job = lock(&jobs)["1"].job.clone();
    assert_eq!((job.done_bytes.load(Ordering::Relaxed), lock(&job.title).as_str()), (5, "file.zip"));
    show_job("p", &jobs, state(Phase::Paused));
    assert!(job.paused.load(Ordering::Relaxed) && lock(&jobs)["1"].paused);
    show_job("p", &jobs, state(Phase::Failed));
    assert!(job.finished.load(Ordering::Relaxed) && lock(&job.error).is_some());
    assert!(lock(&jobs).is_empty());
    // A late repeat of the end makes no new job.
    show_job("p", &jobs, state(Phase::Done));
    assert!(lock(&jobs).is_empty());
    lock(&crate::ops::JOBS).retain(|j| j.id != job.id);
}

#[test]
fn pauses_and_cancels_reach_the_plugin() {
    crate::init_hooks();
    let jobs: Jobs = Arc::default();
    show_job("p", &jobs, folderfox_plugin::Job { id: "1".into(), ..Default::default() });
    let job = lock(&jobs)["1"].job.clone();
    job.set_paused(true);
    job.request_cancel();
    let (tx, rx) = mpsc::channel();
    tx.send(ToPlugin::Wake).unwrap();
    drop(tx);
    let mut out = Vec::new();
    write_loop(&mut out, rx, &jobs, &AtomicBool::new(false), &AtomicU64::new(1));
    let lines: Vec<ToPlugin> =
        String::from_utf8(out).unwrap().lines().map(|l| serde_json::from_str(l).unwrap()).collect();
    assert_eq!(lines[0], ToPlugin::Wake);
    assert!(lines.contains(&ToPlugin::Cancel { job: "1".into() }));
    assert!(lines.contains(&ToPlugin::Pause { job: "1".into(), on: true }));
    lock(&crate::ops::JOBS).retain(|j| j.id != job.id);
}

#[test]
fn recover_old_plugins_restores_backup_when_home_missing() {
    let dir = std::env::temp_dir().join(format!("ff-plug-recover-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let old = dir.join(".old-demo");
    std::fs::create_dir_all(&old).unwrap();
    std::fs::write(old.join("marker.txt"), b"v1").unwrap();
    recover_old_plugins(&dir);
    assert!(!old.exists(), ".old backup must be moved back into place");
    assert_eq!(std::fs::read(dir.join("demo/marker.txt")).unwrap(), b"v1");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn inherited_appimage_is_trusted_only_from_its_mount() {
    let dir = tempfile::tempdir().unwrap();
    let base = std::fs::canonicalize(dir.path()).unwrap();
    let (mount, other) = (base.join("mount"), base.join("other"));
    let exe = mount.join("usr/bin/folderfox");
    std::fs::create_dir_all(exe.parent().unwrap()).unwrap();
    std::fs::create_dir_all(&other).unwrap();
    std::fs::write(&exe, b"EXE").unwrap();
    let image = base.join("folderfox.AppImage");
    std::fs::write(&image, b"IMAGE").unwrap();
    let from = |image: Option<PathBuf>, mount: Option<PathBuf>| {
        own_appimage_from(&exe, image, mount)
    };
    assert_eq!(from(Some(image.clone()), Some(mount.clone())), Some(image.clone()));
    // Inherited from another AppImage or set by hand.
    assert_eq!(from(Some(image.clone()), Some(other)), None);
    assert_eq!(from(Some(image.clone()), Some(PathBuf::from("/"))), None);
    assert_eq!(from(Some(image.clone()), None), None);
    assert_eq!(from(None, Some(mount.clone())), None);
    // Only a regular full-path file counts, never a folder or a link.
    assert_eq!(from(Some(mount.clone()), Some(mount.clone())), None);
    assert_eq!(from(Some(PathBuf::from("relative.AppImage")), Some(mount.clone())), None);
    #[cfg(unix)]
    {
        let link = base.join("link.AppImage");
        std::os::unix::fs::symlink(&image, &link).unwrap();
        assert_eq!(from(Some(link), Some(mount)), None);
    }
}

#[test]
fn retry_on_busy_retries_only_matching_errors() {
    let mut tries = 0;
    let ok = retry_on_busy(
        &[0, 0, 0],
        |e| e.raw_os_error() == Some(32),
        || {
            tries += 1;
            if tries < 3 {
                Err(std::io::Error::from_raw_os_error(32))
            } else {
                Ok("replaced")
            }
        },
    );
    assert_eq!(ok.unwrap(), "replaced");
    assert_eq!(tries, 3);

    let mut tries = 0;
    let err = retry_on_busy(
        &[0, 0, 0],
        |e| e.raw_os_error() == Some(32),
        || {
            tries += 1;
            Err::<(), _>(std::io::Error::from_raw_os_error(2))
        },
    );
    assert_eq!(err.unwrap_err().raw_os_error(), Some(2));
    assert_eq!(tries, 1);

    let mut tries = 0;
    let exhausted = retry_on_busy(
        &[0, 0],
        |e| e.raw_os_error() == Some(32),
        || {
            tries += 1;
            Err::<(), _>(std::io::Error::from_raw_os_error(32))
        },
    );
    assert_eq!(exhausted.unwrap_err().raw_os_error(), Some(32));
    assert_eq!(tries, 3);
}
