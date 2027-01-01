//! Archive rewrite, lock and regression tests.

use super::*;
use super::tests::scratch;

#[test]
fn finds_rar_in_a_path_like_list() {
    let dir = scratch("rarfind");
    let (a, b, c) = (dir.join("a"), dir.join("b"), dir.join("c"));
    for d in [&a, &b, &c] {
        std::fs::create_dir_all(d).unwrap();
    }
    let write_exe = |p: &Path, exec: bool| {
        std::fs::write(p, "#!/bin/sh\n").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            std::fs::set_permissions(p, std::fs::Permissions::from_mode(if exec { 0o755 } else { 0o644 })).unwrap();
        }
        let _ = exec;
    };
    assert_eq!(find_binary_in([a.clone(), b.clone()], &["rar"]), None);
    write_exe(&b.join("rar"), true);
    write_exe(&c.join("rar"), true);
    assert_eq!(find_binary_in([a.clone(), b.clone(), c.clone()], &["rar"]), Some(b.join("rar")));
    // A folder named like the program is not the program.
    std::fs::create_dir_all(a.join("rar")).unwrap();
    assert_eq!(find_binary_in([a.clone(), c.clone()], &["rar"]), Some(c.join("rar")));
    #[cfg(unix)]
    {
        std::fs::remove_file(b.join("rar")).unwrap();
        write_exe(&b.join("rar"), false);
        assert_eq!(find_binary_in([b.clone()], &["rar"]), None, "not executable");
    }
    // Names are tried per folder in order.
    write_exe(&a.join("Rar.exe"), true);
    assert_eq!(find_binary_in([a.clone()], &["Rar.exe", "rar.exe"]), Some(a.join("Rar.exe")));
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn rar_command_line_has_no_shell_and_levels_map() {
    let args = rar_args(Path::new("/o/a.rar"), &[PathBuf::from("/s/x y"), PathBuf::from("/s/-z")], &Packing { level: Level::Max, password: Some("p w".into()), ..Default::default() });
    let args: Vec<String> = args.iter().map(|a| a.to_string_lossy().into_owned()).collect();
    assert_eq!(args[..3], ["a", "-ep1", "-idq"]);
    assert!(args.contains(&"-m5".to_string()) && args.contains(&"-hpp w".to_string()));
    let dashes = args.iter().position(|a| a == "--").unwrap();
    assert_eq!(args[dashes + 1..], ["/o/a.rar", "/s/x y", "/s/-z"]);
    let plain = rar_args(Path::new("a.rar"), &[], &Packing { level: Level::Store, password: Some(String::new()), volume: Some(5_000_000), ..Default::default() });
    assert!(plain.iter().any(|a| a == "-m0") && !plain.iter().any(|a| a.to_string_lossy().starts_with("-hp")));
}

/// Observer that asks to cancel from the `n`-th check on.
struct CancelAfter(std::sync::atomic::AtomicUsize, usize);
impl Observer for CancelAfter {
    fn cancelled(&self) -> bool {
        self.0.fetch_add(1, std::sync::atomic::Ordering::Relaxed) >= self.1
    }
}

fn rewrite_dir(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("folderfox-arc-rw-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn big() -> Vec<u8> {
    (0..200_000u32).map(|i| (i.wrapping_mul(2_654_435_761) >> 13) as u8).collect()
}

/// Content of every file entry (and the folder names) of a readable archive.
pub(super) fn contents(arc: &Path) -> std::collections::BTreeMap<String, Vec<u8>> {
    let mut out = std::collections::BTreeMap::new();
    let dest = arc.with_extension("out");
    let _ = std::fs::remove_dir_all(&dest);
    std::fs::create_dir_all(&dest).unwrap();
    for it in index(arc).unwrap().iter() {
        if it.is_dir {
            out.insert(format!("{}/", it.path), Vec::new());
        } else {
            let got = extract(arc, &it.path, &dest).unwrap();
            out.insert(it.path.clone(), std::fs::read(&got).unwrap());
            std::fs::remove_file(got).unwrap();
        }
    }
    let _ = std::fs::remove_dir_all(&dest);
    out
}

fn no_leftovers(dir: &Path, expected: usize) {
    let n = std::fs::read_dir(dir).unwrap().flatten().filter(|e| e.path().is_file()).count();
    assert_eq!(n, expected, "temp files left in {}", dir.display());
}

#[test]
fn remove_from_zip_and_targz_keeps_the_rest() {
    let dir = rewrite_dir("remove");
    let blob = big();
    let entries: Vec<(&str, &[u8])> = vec![
        ("keep.txt", b"keep me"),
        ("d/", b""),
        ("d/a.txt", b"aaa"),
        ("d/sub/b.txt", b"bbb"),
        ("e/c.bin", &blob),
        ("z.txt", b"zzz"),
    ];
    let zip = dir.join("t.zip");
    folderfox_archive::zip_arc::write_memory_entries(&zip, &entries).unwrap();
    let tgz = dir.join("t.tar.gz");
    let files: Vec<(&str, &[u8])> = entries.iter().filter(|(n, _)| !n.ends_with('/')).cloned().collect();
    folderfox_archive::tar_arc::write_tar_gz_memory(&tgz, &files).unwrap();
    for arc in [&zip, &tgz] {
        let before = contents(arc);
        // A file, a whole folder and a name that is not there.
        remove_observed(arc, &["z.txt".into(), "d".into(), "nope".into()], &NoObserver).unwrap();
        let after = contents(arc);
        let mut want = before.clone();
        want.retain(|k, _| k != "z.txt" && k != "d/" && !k.starts_with("d/"));
        assert_eq!(after, want, "{}", arc.display());
        assert_eq!(after["e/c.bin"], blob);
        assert_eq!(after["keep.txt"], b"keep me");
    }
    // Removing the last entries leaves a valid, empty archive.
    remove_observed(&zip, &["keep.txt".into(), "e".into()], &NoObserver).unwrap();
    assert!(index(&zip).unwrap().is_empty());
    no_leftovers(&dir, 2);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn zip_entries_are_copied_raw() {
    let dir = rewrite_dir("raw");
    let blob = big();
    let zip = dir.join("r.zip");
    folderfox_archive::zip_arc::write_memory_entries(&zip, &[("a.bin", &blob), ("b.txt", b"b")]).unwrap();
    let raw = |p: &Path, name: &str| {
        let mut z = zip::ZipArchive::new(std::fs::File::open(p).unwrap()).unwrap();
        let at = (0..z.len()).find(|&i| z.by_index_raw(i).unwrap().name().unwrap() == name).unwrap();
        let mut e = z.by_index_raw(at).unwrap();
        let mut v = Vec::new();
        io::Read::read_to_end(&mut e, &mut v).unwrap();
        (v, e.crc32(), e.compressed_size())
    };
    let before = raw(&zip, "a.bin");
    remove_observed(&zip, &["b.txt".into()], &NoObserver).unwrap();
    assert_eq!(raw(&zip, "a.bin"), before, "compressed bytes must be copied as they are");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn cancelled_rewrite_leaves_the_archive_untouched() {
    let dir = rewrite_dir("cancel");
    let blob = big();
    let files: Vec<(&str, &[u8])> = vec![("a.txt", b"a"), ("b.bin", &blob), ("c.txt", b"c"), ("d.txt", b"d")];
    let zip = dir.join("c.zip");
    folderfox_archive::zip_arc::write_memory_entries(&zip, &files).unwrap();
    let tgz = dir.join("c.tar.gz");
    folderfox_archive::tar_arc::write_tar_gz_memory(&tgz, &files).unwrap();
    for arc in [&zip, &tgz] {
        let bytes = std::fs::read(arc).unwrap();
        // Cancel at the very start, and part-way through the entries.
        for after in [0usize, 2] {
            let obs = CancelAfter(Default::default(), after);
            let err = remove_observed(arc, &["a.txt".into()], &obs).unwrap_err();
            assert!(folderfox_archive::is_cancelled(&err), "{err}");
            assert_eq!(std::fs::read(arc).unwrap(), bytes, "{}", arc.display());
        }
    }
    no_leftovers(&dir, 2);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn rename_inside_zip_and_targz() {
    let dir = rewrite_dir("rename");
    let files: Vec<(&str, &[u8])> = vec![("top.txt", b"t"), ("d/a.txt", b"a"), ("d/sub/b.txt", b"b"), ("other.txt", b"o")];
    let zip = dir.join("n.zip");
    folderfox_archive::zip_arc::write_memory_entries(&zip, &files).unwrap();
    let tgz = dir.join("n.tar.gz");
    folderfox_archive::tar_arc::write_tar_gz_memory(&tgz, &files).unwrap();
    for arc in [&zip, &tgz] {
        assert_eq!(rename_inner(arc, "d", "e", &NoObserver).unwrap(), "e");
        assert_eq!(rename_inner(arc, "top.txt", "new.txt", &NoObserver).unwrap(), "new.txt");
        let got = contents(arc);
        let names: Vec<&str> = got.keys().map(String::as_str).collect();
        assert_eq!(names, ["e/", "e/a.txt", "e/sub/", "e/sub/b.txt", "new.txt", "other.txt"], "{}", arc.display());
        assert_eq!(got["e/sub/b.txt"], b"b");
        // Taken names and bad names are refused, the archive stays.
        assert!(rename_inner(arc, "new.txt", "other.txt", &NoObserver).is_err());
        assert!(rename_inner(arc, "new.txt", "../x", &NoObserver).is_err());
        assert!(rename_inner(arc, "new.txt", "a/b", &NoObserver).is_err());
        assert_eq!(contents(arc), got);
    }
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn read_only_formats_refuse_changes() {
    let dir = rewrite_dir("ro");
    let gz = dir.join("a.txt.gz");
    std::fs::write(&gz, b"not really gzip").unwrap();
    assert!(!writable(&gz));
    assert_eq!(remove_observed(&gz, &["a.txt".into()], &NoObserver).unwrap_err(), read_only_error());
    assert_eq!(rename_inner(&dir.join("x.rar"), "a", "b", &NoObserver).unwrap_err(), read_only_error());
    assert!(rewritable(&dir.join("x.7z")) && !rewritable(&dir.join("x.7z.001")));
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn remove_from_7z_keeps_the_rest() {
    let dir = rewrite_dir("7z-remove");
    let blob = big();
    std::fs::create_dir_all(dir.join("src/d/sub")).unwrap();
    std::fs::create_dir_all(dir.join("src/e")).unwrap();
    std::fs::write(dir.join("src/keep.txt"), "keep me").unwrap();
    std::fs::write(dir.join("src/z.txt"), "zzz").unwrap();
    std::fs::write(dir.join("src/d/a.txt"), "aaa").unwrap();
    std::fs::write(dir.join("src/d/sub/b.txt"), "bbb").unwrap();
    std::fs::write(dir.join("src/e/c.bin"), &blob).unwrap();
    let arc = dir.join("t.7z");
    let sources = [
        dir.join("src/keep.txt"),
        dir.join("src/z.txt"),
        dir.join("src/d"),
        dir.join("src/e"),
    ];
    create(&arc, &sources, Level::Fast).unwrap();
    let before = contents(&arc);
    remove_observed(&arc, &["z.txt".into(), "d".into(), "nope".into()], &NoObserver).unwrap();
    let after = contents(&arc);
    let mut want = before;
    want.retain(|k, _| k != "z.txt" && k != "d/" && !k.starts_with("d/"));
    assert_eq!(after, want);
    assert_eq!(after["e/c.bin"], blob);
    assert_eq!(after["keep.txt"], b"keep me");
    // Removing what is left leaves a valid, empty archive.
    remove_observed(&arc, &["keep.txt".into(), "e".into()], &NoObserver).unwrap();
    assert!(index(&arc).unwrap().is_empty());
    assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 2); // t.7z and src
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn rename_inside_7z() {
    let dir = rewrite_dir("7z-rename");
    std::fs::create_dir_all(dir.join("src/d/sub")).unwrap();
    std::fs::write(dir.join("src/top.txt"), "t").unwrap();
    std::fs::write(dir.join("src/d/a.txt"), "a").unwrap();
    std::fs::write(dir.join("src/d/sub/b.txt"), "b").unwrap();
    std::fs::write(dir.join("src/other.txt"), "o").unwrap();
    let arc = dir.join("n.7z");
    let sources = [dir.join("src/top.txt"), dir.join("src/d"), dir.join("src/other.txt")];
    create(&arc, &sources, Level::Fast).unwrap();
    assert_eq!(rename_inner(&arc, "d", "e", &NoObserver).unwrap(), "e");
    assert_eq!(rename_inner(&arc, "top.txt", "new.txt", &NoObserver).unwrap(), "new.txt");
    let got = contents(&arc);
    let names: Vec<&str> = got.keys().map(String::as_str).collect();
    assert_eq!(names, ["e/", "e/a.txt", "e/sub/", "e/sub/b.txt", "new.txt", "other.txt"]);
    assert_eq!(got["e/sub/b.txt"], b"b");
    // Taken names and bad names are refused, the archive stays.
    assert!(rename_inner(&arc, "new.txt", "other.txt", &NoObserver).is_err());
    assert!(rename_inner(&arc, "new.txt", "../x", &NoObserver).is_err());
    assert!(rename_inner(&arc, "new.txt", "a/b", &NoObserver).is_err());
    assert_eq!(contents(&arc), got);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn cancelled_or_corrupted_7z_rewrite_leaves_original() {
    let dir = rewrite_dir("7z-cancel");
    std::fs::create_dir_all(dir.join("src")).unwrap();
    let blob = big();
    std::fs::write(dir.join("src/a.txt"), "a").unwrap();
    std::fs::write(dir.join("src/b.bin"), &blob).unwrap();
    std::fs::write(dir.join("src/c.txt"), "c").unwrap();
    std::fs::write(dir.join("src/d.txt"), "d").unwrap();
    let arc = dir.join("c.7z");
    let sources = [
        dir.join("src/a.txt"),
        dir.join("src/b.bin"),
        dir.join("src/c.txt"),
        dir.join("src/d.txt"),
    ];
    create(&arc, &sources, Level::Fast).unwrap();
    let bytes = std::fs::read(&arc).unwrap();
    for after in [0usize, 2, 4] {
        let obs = CancelAfter(Default::default(), after);
        let err = remove_observed(&arc, &["a.txt".into()], &obs).unwrap_err();
        assert!(folderfox_archive::is_cancelled(&err), "{err}");
        assert_eq!(std::fs::read(&arc).unwrap(), bytes);
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 2); // c.7z and src
    }
    // A damaged archive fails before anything is touched.
    std::fs::write(&arc, b"not a 7z archive").unwrap();
    let bad = std::fs::read(&arc).unwrap();
    assert!(remove_observed(&arc, &["a.txt".into()], &NoObserver).is_err());
    assert_eq!(std::fs::read(&arc).unwrap(), bad);
    assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 2);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn encrypted_7z_refuses_rewrite_without_changes() {
    let dir = rewrite_dir("7z-enc-rw");
    let src = dir.join("secret.txt");
    std::fs::write(&src, "hidden").unwrap();
    let arc = dir.join("enc.7z");
    let how = Packing { password: Some("pw".into()), ..Default::default() };
    create_with(&arc, &[src], &how, &NoObserver).unwrap();
    let bytes = std::fs::read(&arc).unwrap();
    let err = remove_observed(&arc, &["secret.txt".into()], &NoObserver).unwrap_err();
    assert!(is_password_error(&err), "{err}");
    assert_eq!(std::fs::read(&arc).unwrap(), bytes);
    assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 2); // enc.7z and secret.txt
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn rewrite_keeps_unsafe_entries_it_never_listed() {
    let dir = rewrite_dir("slip");
    let zip = dir.join("s.zip");
    folderfox_archive::zip_arc::write_memory_entries(
        &zip,
        &[("d/ok.txt", b"ok"), ("d/../../evil.txt", b"evil"), ("other.txt", b"o")],
    )
    .unwrap();
    // The unsafe name is not listed, so it is neither extracted nor removed.
    assert!(index(&zip).unwrap().iter().all(|i| !i.path.contains("..")));
    let out = dir.join("out");
    std::fs::create_dir_all(&out).unwrap();
    let err = extract(&zip, "d", &out).unwrap_err();
    assert!(err.contains("пропущено"), "{err}");
    assert!(!dir.join("evil.txt").exists() && !out.join("evil.txt").exists());
    remove_observed(&zip, &["d".into()], &NoObserver).unwrap();
    let names: Vec<String> = folderfox_archive::zip_arc::list(&zip).unwrap().into_iter().map(|i| i.path).collect();
    assert_eq!(names, ["d/../../evil.txt", "other.txt"]);
    let _ = std::fs::remove_dir_all(&dir);
}

#[cfg(unix)]
#[test]
fn rewrite_keeps_mode_and_symlink() {
    use std::os::unix::fs::PermissionsExt as _;
    let dir = rewrite_dir("mode");
    let real = dir.join("real.zip");
    folderfox_archive::zip_arc::write_memory_entries(&real, &[("a.txt", b"a"), ("b.txt", b"b")]).unwrap();
    std::fs::set_permissions(&real, std::fs::Permissions::from_mode(0o640)).unwrap();
    let link = dir.join("link.zip");
    std::os::unix::fs::symlink(&real, &link).unwrap();
    remove_observed(&link, &["a.txt".into()], &NoObserver).unwrap();
    assert!(std::fs::symlink_metadata(&link).unwrap().file_type().is_symlink());
    assert_eq!(std::fs::metadata(&real).unwrap().permissions().mode() & 0o777, 0o640);
    let names: Vec<String> = folderfox_archive::zip_arc::list(&real).unwrap().into_iter().map(|i| i.path).collect();
    assert_eq!(names, ["b.txt"]);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn two_locks_on_one_archive_serialize() {
    let dir = rewrite_dir("lock");
    let arc = dir.join("l.zip");
    let first = lock_archive(&arc, &NoObserver).unwrap();
    // A second taker is cancelled while it waits.
    let err = lock_archive(&arc, &CancelAfter(Default::default(), 1)).err().unwrap();
    assert!(folderfox_archive::is_cancelled(&err));
    drop(first);
    assert!(lock_archive(&arc, &NoObserver).is_ok());
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn password_word_in_a_file_name_is_not_a_password_error() {
    // Plain error strings naming a password-looking file must not prompt.
    for text in [
        "failed to create directory: /tmp/password/secret.txt",
        "password.txt: permission denied",
        "decrypt failed for /tmp/password.dat",
        "cannot read password archive file",
    ] {
        assert!(!is_password_error(text), "{text}");
    }
    let dir = scratch("password-name");
    let arc = dir.join("names.zip");
    folderfox_archive::zip_arc::write_memory_entries(&arc, &[("a/password/secret.txt", b"x")]).unwrap();
    let out = dir.join("out");
    std::fs::create_dir_all(out.join("a")).unwrap();
    std::fs::write(out.join("a/password"), b"file").unwrap();
    let cb = |_: &str, _: &Path| ExtractConflict::Rename;
    // Existing folder "a" merges; the file where "a/password" belongs fails
    // with its path, which contains the word "password".
    let err = extract_all_interactive(&arc, &out, false, None, &NoObserver, Some(&cb)).unwrap_err();
    assert!(err.contains("password"), "{err}");
    assert!(!is_password_error(&err), "filename must not trigger password: {err}");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn tar_extraction_materializes_hardlinks_and_warns_about_skips() {
    struct Warnings(std::sync::Mutex<Vec<String>>);
    impl Observer for Warnings {
        fn warning(&self, message: &str) {
            self.0.lock().unwrap().push(message.to_string());
        }
    }
    let dir = scratch("tar-links");
    let arc = dir.join("links.tar");
    {
        let mut b = tar::Builder::new(std::fs::File::create(&arc).unwrap());
        let mut h = tar::Header::new_gnu();
        h.set_size(6);
        h.set_mode(0o644);
        h.set_entry_type(tar::EntryType::Regular);
        b.append_data(&mut h, "orig.txt", &b"shared"[..]).unwrap();
        let mut h = tar::Header::new_gnu();
        h.set_size(0);
        h.set_mode(0o644);
        h.set_entry_type(tar::EntryType::Link);
        b.append_link(&mut h, "link.txt", "orig.txt").unwrap();
        let mut h = tar::Header::new_gnu();
        h.set_size(0);
        h.set_mode(0o777);
        h.set_entry_type(tar::EntryType::Symlink);
        b.append_link(&mut h, "sym.txt", "orig.txt").unwrap();
        drop(b.into_inner().unwrap());
    }
    let out = dir.join("out");
    std::fs::create_dir_all(&out).unwrap();
    let obs = Warnings(std::sync::Mutex::new(Vec::new()));
    extract_all_observed(&arc, &out, false, None, &obs).unwrap();
    assert_eq!(std::fs::read(out.join("orig.txt")).unwrap(), b"shared");
    assert_eq!(std::fs::read(out.join("link.txt")).unwrap(), b"shared");
    assert!(!out.join("sym.txt").exists());
    let warnings = obs.0.lock().unwrap();
    assert_eq!(warnings.len(), 1, "{warnings:?}");
    assert!(warnings[0].starts_with("sym.txt: "), "{warnings:?}");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn drop_if_password_error_keeps_preexisting_directory() {
    let dir = scratch("pw-drop");
    let existing = dir.join("existing");
    std::fs::create_dir_all(&existing).unwrap();
    drop_if_password_error(&folderfox_archive::ArchiveError::PasswordRequired, &existing, false);
    assert!(existing.is_dir(), "pre-existing destination must survive");
    let fresh = dir.join("fresh");
    std::fs::create_dir_all(&fresh).unwrap();
    drop_if_password_error(&folderfox_archive::ArchiveError::PasswordRequired, &fresh, true);
    assert!(!fresh.exists(), "folder created by extraction is removed");
    let other = dir.join("other");
    std::fs::create_dir_all(&other).unwrap();
    drop_if_password_error(
        &folderfox_archive::ArchiveError::Other("password.txt: denied".into()),
        &other,
        true,
    );
    assert!(other.is_dir(), "non-password errors never remove anything");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn encrypted_zip_password_error_keeps_preexisting_empty_folder() {
    let dir = scratch("pw-merge");
    let arc = dir.join("secret.zip");
    folderfox_archive::zip_arc::write_aes256_entry(&arc, "a.txt", b"x", "pw").unwrap();
    let out = dir.join("out");
    let existing = out.join("secret");
    std::fs::create_dir_all(&existing).unwrap();
    let cb = |_: &str, _: &Path| ExtractConflict::Rename;
    let err = extract_all_interactive(&arc, &out, true, None, &NoObserver, Some(&cb)).unwrap_err();
    assert!(is_password_error(&err), "{err}");
    assert!(existing.is_dir(), "merged empty folder must survive a password error");
    let err = extract_all(&arc, &out, true).unwrap_err();
    assert!(is_password_error(&err), "{err}");
    assert!(existing.is_dir());
    assert!(!out.join("secret (1)").exists(), "fresh folder for retry is removed");
    let flat = dir.join("flat");
    std::fs::create_dir_all(&flat).unwrap();
    let err = extract_all(&arc, &flat, false).unwrap_err();
    assert!(is_password_error(&err), "{err}");
    assert!(flat.is_dir(), "pre-existing destination folder must survive");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn stale_archive_replace_cannot_remove_a_directory() {
    let dir = scratch("stale-replace-dir");
    let docs = dir.join("docs");
    std::fs::create_dir_all(&docs).unwrap();
    std::fs::write(docs.join("keep.txt"), b"keep").unwrap();
    let file = dir.join("incoming");
    std::fs::write(&file, b"new").unwrap();
    for name in ["t.zip", "t.tar.gz", "t.7z"] {
        let arc = dir.join(name);
        create(&arc, std::slice::from_ref(&docs), Level::Normal).unwrap();
        let added = add_observed_with_names_and_record(
            0,
            &arc,
            "",
            &[(file.clone(), "docs".into())],
            &["docs".into()],
            &NoObserver,
        )
        .unwrap();
        assert_ne!(added[0], "docs");
        let got = contents(&arc);
        assert_eq!(got["docs/keep.txt"], b"keep");
        assert_eq!(got[&added[0]], b"new");
    }
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn add_with_names_replaces_and_renames_without_duplicates() {
    let dir = scratch("named-add");
    let zip = dir.join("t.zip");
    folderfox_archive::zip_arc::write_memory_entries(&zip, &[("readme.txt", b"old")]).unwrap();
    let src = dir.join("readme.txt");
    std::fs::write(&src, b"new").unwrap();

    // Explicit replace: old entry is dropped, new content appended once.
    add_observed_with_names_and_record(
        0,
        &zip,
        "",
        &[(src.clone(), "readme.txt".to_string())],
        &["readme.txt".to_string()],
        &NoObserver,
    )
    .unwrap();
    let names: Vec<String> = folderfox_archive::zip_arc::list(&zip).unwrap().into_iter().map(|i| i.path).collect();
    assert_eq!(names.iter().filter(|n| *n == "readme.txt").count(), 1, "{names:?}");
    let got = contents(&zip);
    assert_eq!(got.get("readme.txt").map(Vec::as_slice), Some(&b"new"[..]));

    // Explicit rename target: original stays, new entry gets the new name.
    add_observed_with_names_and_record(
        0,
        &zip,
        "",
        &[(src.clone(), "readme (2).txt".to_string())],
        &[],
        &NoObserver,
    )
    .unwrap();
    let got = contents(&zip);
    assert_eq!(got.get("readme.txt").map(Vec::as_slice), Some(&b"new"[..]));
    assert_eq!(got.get("readme (2).txt").map(Vec::as_slice), Some(&b"new"[..]));

    // Replace inside an inner folder leaves sibling entries intact.
    let nested = dir.join("nested.zip");
    folderfox_archive::zip_arc::write_memory_entries(
        &nested,
        &[("in/readme.txt", b"old"), ("in/keep.txt", b"k")],
    )
    .unwrap();
    add_observed_with_names_and_record(
        0,
        &nested,
        "in",
        &[(src.clone(), "readme.txt".to_string())],
        &["in/readme.txt".to_string()],
        &NoObserver,
    )
    .unwrap();
    let got = contents(&nested);
    assert_eq!(got.get("in/readme.txt").map(Vec::as_slice), Some(&b"new"[..]));
    assert_eq!(got.get("in/keep.txt").map(Vec::as_slice), Some(&b"k"[..]));
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn archive_cache_is_bounded_by_archives_and_entries() {
    fn entry(path: &str, count: usize) -> CacheEntry {
        let items = (0..count)
            .map(|i| Item {
                path: format!("f{i}"),
                is_dir: false,
                size: 0,
                modified: None,
                encrypted: false,
                compressed: None,
            })
            .collect();
        (PathBuf::from(path), None, 0, Arc::new(items))
    }
    let mut cache = Vec::new();
    for i in 0..10 {
        cache_push_bounded(&mut cache, entry(&format!("a{i}.zip"), 2), 8, 1000);
    }
    assert_eq!(cache.len(), 8);
    assert_eq!(cache[0].0, PathBuf::from("a2.zip"));
    assert_eq!(cache.last().unwrap().0, PathBuf::from("a9.zip"));

    let mut cache = Vec::new();
    for i in 0..4 {
        cache_push_bounded(&mut cache, entry(&format!("b{i}.zip"), 3), 8, 7);
    }
    let total: usize = cache.iter().map(|(_, _, _, idx)| idx.len()).sum();
    assert!(total <= 7, "cached entries {total}");
    assert!(cache.len() <= 2, "cache size {}", cache.len());
    assert_eq!(cache.last().unwrap().0, PathBuf::from("b3.zip"));

    let mut cache = Vec::new();
    cache_push_bounded(&mut cache, entry("small.zip", 2), 8, 7);
    cache_push_bounded(&mut cache, entry("huge.iso", 50), 8, 7);
    assert_eq!(cache.len(), 1, "most recent oversized archive stays cached alone");
    assert_eq!(cache[0].0, PathBuf::from("huge.iso"));
    assert_eq!(CACHE_MAX_ARCHIVES, 8);
    assert_eq!(CACHE_MAX_ENTRIES, 250_000);
}

#[test]
fn free_name_propagates_non_not_found_errors() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("a.txt");
    assert_eq!(free_name(file.clone()).unwrap(), file);
    std::fs::write(&file, b"one").unwrap();
    assert_eq!(free_name(file.clone()).unwrap(), dir.path().join("a.txt (1)"));

    // Probing below a regular file produces a non-NotFound error (ENOTDIR) on Unix,
    // which must be propagated instead of treating the name as free.
    #[cfg(unix)]
    {
        let impossible = file.join("child.txt");
        let err = free_name(impossible).unwrap_err();
        assert_ne!(err.kind(), io::ErrorKind::NotFound);
    }

    #[cfg(unix)]
    if unsafe { libc::geteuid() } != 0 {
        use std::os::unix::fs::PermissionsExt as _;
        let locked = dir.path().join("locked");
        std::fs::create_dir(&locked).unwrap();
        std::fs::write(locked.join("secret.txt"), b"x").unwrap();
        std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o000)).unwrap();
        let res = free_name(locked.join("secret.txt"));
        std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o700)).unwrap();
        assert_eq!(res.unwrap_err().kind(), io::ErrorKind::PermissionDenied);
    }
}
