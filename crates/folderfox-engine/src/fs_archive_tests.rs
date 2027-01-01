//! Archive reading, unpacking and creation tests.

use super::*;
use super::rewrite_tests::contents;

#[test]
fn pending_matches_ordered_scan() {
    let mut pending = PendingReplacements::default();
    for count in [0, 8, 9, 64, 1] {
        let mut expected = Vec::new();
        for i in 0..count {
            let entry = (PathBuf::from(format!("dir/tmp-{}", i % 13)), PathBuf::from(format!("target-{i}")));
            pending.push(entry.clone());
            expected.push(entry);
            for j in 0..15 {
                let path = PathBuf::from(format!("dir/./tmp-{j}"));
                assert_eq!(pending.contains(&path), expected.iter().any(|(tmp, _)| tmp == &path));
            }
            assert!(!pending.contains(&expected[i].1));
        }
        assert_eq!(pending.temps.is_some(), count > PendingReplacements::LINEAR_LIMIT);
        assert_eq!(pending.take(), expected);
        assert!(!pending.contains(Path::new("dir/tmp-0")));
        assert!(pending.temps.is_none());
    }
}

#[test]
fn parallel_zip_extraction_and_aes_password() {
    let dir = std::env::temp_dir().join(format!("folderfox-arc-par-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();

    // 1) Multi-file ZIP (>= 8 files) triggers parallel extraction path.
    let par_zip = dir.join("many.zip");
    let owned: Vec<(String, Vec<u8>)> = (0..16)
        .map(|i| (format!("sub/f{i}.txt"), format!("payload-{i}").into_bytes()))
        .collect();
    let refs: Vec<(&str, &[u8])> = owned.iter().map(|(n, b)| (n.as_str(), b.as_slice())).collect();
    folderfox_archive::zip_arc::write_memory_entries(&par_zip, &refs).unwrap();
    let out_par = extract_all(&par_zip, &dir, true).unwrap();
    for i in 0..16 {
        assert_eq!(
            std::fs::read_to_string(out_par.join(format!("sub/f{i}.txt"))).unwrap(),
            format!("payload-{i}")
        );
    }

    // 2) AES-256 encrypted ZIP fails with password error when empty and succeeds with right password.
    let enc_zip = dir.join("secret.zip");
    folderfox_archive::zip_arc::write_aes256_entry(
        &enc_zip,
        "top_secret.txt",
        b"classified-content",
        "folderfox-pw-42",
    )
    .unwrap();
    let err = extract_all(&enc_zip, &dir, true).unwrap_err();
    assert!(is_password_error(&err), "expected password error, got: {err}");
    let out_enc = extract_all_with_password(&enc_zip, &dir, true, Some("folderfox-pw-42")).unwrap();
    assert_eq!(
        std::fs::read_to_string(out_enc.join("top_secret.txt")).unwrap(),
        "classified-content"
    );

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn adds_into_zip_and_tar_gz() {
    let dir = std::env::temp_dir().join(format!("folderfox-arc-add-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(dir.join("src/sub")).unwrap();
    std::fs::write(dir.join("src/a.txt"), "A").unwrap();
    std::fs::write(dir.join("src/sub/b.txt"), "B").unwrap();
    let zip_path = dir.join("t.zip");
    folderfox_archive::zip_arc::write_memory_entries(&zip_path, &[("x/a.txt", b"old")]).unwrap();
    add(&zip_path, "x", &[dir.join("src/a.txt"), dir.join("src/sub")]).unwrap();
    let names: Vec<String> = index(&zip_path).unwrap().iter().map(|i| i.path.clone()).collect();
    assert!(names.contains(&"x/a.txt".to_string()));
    assert!(names.contains(&"x/a (копия).txt".to_string()));
    assert!(names.contains(&"x/sub/b.txt".to_string()));
    let out = dir.join("out");
    std::fs::create_dir_all(&out).unwrap();
    let got = extract(&zip_path, "x/a (копия).txt", &out).unwrap();
    assert_eq!(std::fs::read_to_string(got).unwrap(), "A");

    let tgz = dir.join("t.tar.gz");
    folderfox_archive::tar_arc::write_tar_gz_file(&tgz, "keep.txt", &dir.join("src/a.txt")).unwrap();
    add(&tgz, "", &[dir.join("src/sub")]).unwrap();
    let names: Vec<String> = index(&tgz).unwrap().iter().map(|i| i.path.clone()).collect();
    assert!(names.contains(&"keep.txt".to_string()) && names.contains(&"sub/b.txt".to_string()));
    for entry in std::fs::read_dir(&dir).unwrap() {
        let name = entry.unwrap().file_name();
        let name = name.to_string_lossy();
        assert!(!(name.starts_with(".t.tar.gz.") && name.ends_with(".tmp")), "leftover {name}");
    }
    // 7z is writable too now (adding re-packs the archive; see `adds_into_7z_and_accepts_drops`).
    assert!(writable(&dir.join("t.7z")));
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn adds_into_7z_and_accepts_drops() {
    let dir = std::env::temp_dir().join(format!("folderfox-arc-add7z-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(dir.join("src/sub")).unwrap();
    std::fs::write(dir.join("src/a.txt"), "A").unwrap();
    std::fs::write(dir.join("src/sub/b.txt"), "B").unwrap();
    let arc = dir.join("t.7z");
    create(&arc, &[dir.join("src/a.txt")], Level::Fast).unwrap();
    assert!(accepts_file_drop(&arc));
    add(&arc, "x", &[dir.join("src/a.txt"), dir.join("src/sub")]).unwrap();
    let names: Vec<String> = index(&arc).unwrap().iter().map(|i| i.path.clone()).collect();
    assert!(names.contains(&"a.txt".to_string()), "{names:?}");
    assert!(names.contains(&"x/sub/b.txt".to_string()), "{names:?}");
    let out = dir.join("out");
    std::fs::create_dir_all(&out).unwrap();
    let got = extract(&arc, "x/sub/b.txt", &out).unwrap();
    assert_eq!(std::fs::read_to_string(got).unwrap(), "B");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn extracts_whole_archives() {
    let dir = std::env::temp_dir().join(format!("folderfox-arc-all-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(dir.join("src/sub")).unwrap();
    std::fs::write(dir.join("src/a.txt"), "A").unwrap();
    std::fs::write(dir.join("src/sub/b.txt"), "B").unwrap();
    let arc = dir.join("pack.tar.gz");
    create(&arc, &[dir.join("src/a.txt"), dir.join("src/sub")], Level::Fast).unwrap();
    assert_eq!(stem(&arc), "pack");

    let out = dir.join("out");
    std::fs::create_dir_all(&out).unwrap();
    let got = extract_all(&arc, &out, true).unwrap();
    assert_eq!(got, out.join("pack"));
    assert_eq!(std::fs::read_to_string(out.join("pack/sub/b.txt")).unwrap(), "B");
    assert_eq!(extract_all(&arc, &out, true).unwrap(), out.join("pack (1)"));

    // Here: a taken name gets a free one, nothing is overwritten.
    std::fs::write(out.join("a.txt"), "mine").unwrap();
    extract_all(&arc, &out, false).unwrap();
    assert_eq!(std::fs::read_to_string(out.join("a.txt")).unwrap(), "mine");
    assert_eq!(std::fs::read_to_string(out.join("a.txt (1)")).unwrap(), "A");
    assert_eq!(std::fs::read_to_string(out.join("sub/b.txt")).unwrap(), "B");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn creates_new_archives() {
    let dir = std::env::temp_dir().join(format!("folderfox-arc-new-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(dir.join("src/sub")).unwrap();
    std::fs::write(dir.join("src/a.txt"), "A").unwrap();
    std::fs::write(dir.join("src/sub/b.txt"), "B").unwrap();
    let sources = [dir.join("src/a.txt"), dir.join("src/sub")];
    for name in ["n.zip", "n.tar", "n.tar.gz", "n.tar.xz", "n.tar.zst", "n.tar.bz2"] {
        let arc = dir.join(name);
        create(&arc, &sources, Level::Max).unwrap();
        let names: Vec<String> = index(&arc).unwrap().iter().map(|i| i.path.clone()).collect();
        assert!(names.contains(&"a.txt".to_string()) && names.contains(&"sub/b.txt".to_string()), "{name}: {names:?}");
        assert!(create(&arc, &sources, Level::Store).is_err(), "{name}: overwrote");
    }
    for (i, level) in Level::ALL.into_iter().enumerate() {
        for ext in ["zip", "7z", "tar.gz", "tar.xz", "tar.bz2", "tar.zst"] {
            let arc = dir.join(format!("l{i}.{ext}"));
            create(&arc, &sources, level).unwrap();
            let out = dir.join(format!("out-l{i}-{ext}"));
            std::fs::create_dir_all(&out).unwrap();
            extract_all(&arc, &out, false).unwrap();
            assert_eq!(std::fs::read_to_string(out.join("sub/b.txt")).unwrap(), "B", "{level:?} {ext}");
        }
    }
    assert!(create(&dir.join("n.gz"), &sources, Level::Normal).is_err());
    assert!(create(&dir.join("src/sub/in.zip"), &[dir.join("src")], Level::Normal).is_err());
    assert!(creatable("A.TGZ") && !creatable("a.txt"));
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn zip_listing_and_extract() {
    let dir = std::env::temp_dir().join(format!("folderfox-zip-test-{}", std::process::id()));
    let _ = std::fs::create_dir_all(&dir);
    let zip_path = dir.join("t.zip");
    folderfox_archive::zip_arc::write_memory_entries(&zip_path, &[("a/b.txt", b"hello"), ("c.txt", b"")]).unwrap();
    let root = list(&zip_path, "").unwrap();
    assert_eq!(root.len(), 2); // "a" (implied folder) and "c.txt"
    assert!(root.iter().any(|e| e.name == "a" && e.is_dir));
    assert_eq!(split(&zip_path.join("a").join("b.txt")).unwrap().1, "a/b.txt");
    let out = extract(&zip_path, "a", &dir).unwrap();
    assert_eq!(std::fs::read_to_string(out.join("b.txt")).unwrap(), "hello");
    let _ = std::fs::remove_dir_all(dir);
}

fn tar_bytes() -> Vec<u8> {
    folderfox_archive::tar_arc::write_tar_bytes(&[("d/one.txt", b"hello tar"), ("two.txt", b"2")]).unwrap()
}

fn compress(comp: Comp, data: &[u8]) -> Vec<u8> {
    folderfox_archive::streams::compress_bytes(data, comp, 1).unwrap()
}

pub(super) fn scratch(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("folderfox-arc-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

#[test]
fn extraction_stem_is_a_normal_component() {
    for name in ["...zip", "..7z", "...tar.gz", "...iso", ".zip", "...rar"] {
        let folder = stem(Path::new(name));
        assert!(matches!(Path::new(&folder).components().next(), Some(Component::Normal(_))));
    }
    assert_eq!(stem(Path::new("work.tar.gz")), "work");
}

#[test]
fn plain_tar_with_gzip_suffix_is_read_without_decompression() {
    let dir = scratch("plain-gzip-name");
    for name in ["backup.tar.gz", "backup.TGZ"] {
        let path = dir.join(name);
        std::fs::write(&path, tar_bytes()).unwrap();
        assert_eq!(kind_of(&path), Kind::Tar(Comp::Plain));
        assert_eq!(list(&path, "").unwrap().len(), 2);
        let got = extract(&path, "two.txt", &dir).unwrap();
        assert_eq!(std::fs::read(got).unwrap(), b"2");
    }
    let empty = dir.join("empty.tar.gz");
    std::fs::write(&empty, [0u8; 1024]).unwrap();
    assert!(list(&empty, "").unwrap().is_empty());
    std::fs::write(&empty, [0u8; 512]).unwrap();
    assert!(!plain_tar_header(&empty));
    let bad = dir.join("damaged.tar.gz");
    let mut bytes = tar_bytes();
    bytes[0] ^= 1;
    std::fs::write(&bad, bytes).unwrap();
    assert!(!plain_tar_header(&bad));
    assert!(list(&bad, "").is_err());
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn compressed_tars_list_and_extract() {
    let dir = scratch("tar");
    let tar = tar_bytes();
    let cases = [
        ("a.tar.zst", Comp::Zst),
        ("b.tzst", Comp::Zst),
        ("c.tar.xz", Comp::Xz),
        ("d.txz", Comp::Xz),
        ("e.tar.bz2", Comp::Bz2),
        ("f.tbz2", Comp::Bz2),
        ("g.tbz", Comp::Bz2),
        ("h.tar.gz", Comp::Gz),
        ("i.tgz", Comp::Gz),
        ("j.tar", Comp::Plain),
        // A tar named like a single stream is still opened as a tar.
        ("k.xz", Comp::Xz),
        ("l.zst", Comp::Zst),
        ("m.gz", Comp::Gz),
        ("n.bz2", Comp::Bz2),
    ];
    for (name, comp) in cases {
        assert!(is_archive_name(name), "{name}");
        let path = dir.join(name);
        std::fs::write(&path, compress(comp, &tar)).unwrap();
        let root = list(&path, "").unwrap();
        assert_eq!(root.len(), 2, "{name}");
        assert!(root.iter().any(|e| e.name == "d" && e.is_dir), "{name}");
        let ov = overview(&path).unwrap();
        assert_eq!((ov.files, ov.bytes), (2, 10), "{name}");
        let out = extract(&path, "d", &dir).unwrap();
        assert_eq!(std::fs::read_to_string(out.join("one.txt")).unwrap(), "hello tar", "{name}");
        std::fs::remove_dir_all(&out).unwrap();
    }
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn single_compressed_files_are_one_file_archives() {
    let dir = scratch("single");
    let text: Vec<u8> = b"just some log text\n".repeat(50);
    for (name, comp) in [("app.log.gz", Comp::Gz), ("app.log.zst", Comp::Zst), ("app.log.xz", Comp::Xz), ("app.log.bz2", Comp::Bz2)] {
        let path = dir.join(name);
        std::fs::write(&path, compress(comp, &text)).unwrap();
        assert_eq!(kind_of(&path), Kind::Single(comp), "{name}");
        let root = list(&path, "").unwrap();
        assert_eq!(root.len(), 1, "{name}");
        assert_eq!(root[0].name, "app.log");
        assert!(!root[0].is_dir);
        if matches!(comp, Comp::Gz | Comp::Xz) {
            assert_eq!(root[0].size, text.len() as u64, "{name}: cheap size");
        }
        assert_eq!(split(&path.join("app.log")).unwrap().1, "app.log");
        let out = extract(&path, "app.log", &dir).unwrap();
        assert_eq!(std::fs::read(&out).unwrap(), text, "{name}");
        std::fs::remove_file(out).unwrap();
    }
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn broken_stream_is_an_error() {
    let dir = scratch("broken");
    let path = dir.join("x.tar.zst");
    std::fs::write(&path, b"not zstd at all").unwrap();
    assert!(list(&path, "").is_err());
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn traversal_and_drive_paths_are_rejected() {
    assert!(safe_archive_rel("../evil.txt").is_none());
    assert!(safe_archive_rel("a/../../evil.txt").is_none());
    assert!(safe_archive_rel("a/\0b.txt").is_none());
    if cfg!(windows) {
        assert!(safe_archive_rel("foo.txt:ads").is_none());
        assert!(safe_archive_rel("dir/CON.txt").is_none());
        assert!(safe_archive_rel("C:evil.txt").is_none());
        assert!(safe_archive_rel("C:/evil.txt").is_none());
    } else {
        // Colon and Windows device names are ordinary Unix file names.
        assert_eq!(safe_archive_rel("log 12:30.txt"), Some(Path::new("log 12:30.txt")));
        assert_eq!(safe_archive_rel("foo.txt:ads"), Some(Path::new("foo.txt:ads")));
        assert_eq!(safe_archive_rel("dir/CON.txt"), Some(Path::new("dir/CON.txt")));
    }
    let dir = scratch("zipslip");
    let zip_path = dir.join("slip.zip");
    let outside = dir.parent().unwrap().join(format!("folderfox-zipslip-{}.txt", std::process::id()));
    let _ = std::fs::remove_file(&outside);
    let evil2 = format!("../{}", outside.file_name().unwrap().to_string_lossy());
    folderfox_archive::zip_arc::write_memory_entries(
        &zip_path,
        &[("../evil.txt", b"pwn"), (evil2.as_str(), b"pwn"), ("safe.txt", b"ok")],
    )
    .unwrap();
    let root = list(&zip_path, "").unwrap();
    assert_eq!(root.len(), 1);
    assert_eq!(root[0].name, "safe.txt");
    let out_dir = dir.join("out");
    std::fs::create_dir_all(&out_dir).unwrap();
    // Extraction must report the rejected entries instead of silent success.
    let err = extract_all(&zip_path, &out_dir, false).unwrap_err();
    assert!(err.contains("пропущено"), "{err}");
    assert!(!outside.exists());
    let _ = std::fs::remove_file(&outside);
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn unpack_reports_depth_skips() {
    let dir = scratch("deep-skip");
    let zip_path = dir.join("deep.zip");
    let deep = format!("{}/file.txt", vec!["a"; folderfox_archive::MAX_ARCHIVE_DEPTH + 2].join("/"));
    folderfox_archive::zip_arc::write_memory_entries(&zip_path, &[(deep.as_str(), b"x"), ("ok.txt", b"ok")]).unwrap();
    let out = dir.join("out");
    std::fs::create_dir_all(&out).unwrap();
    let err = extract_all(&zip_path, &out, false).unwrap_err();
    assert!(err.contains("вложенность"), "{err}");
    assert_eq!(std::fs::read_to_string(out.join("ok.txt")).unwrap(), "ok");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn unpack_extracts_regular_files_and_skips_tar_symlinks() {
    let dir = scratch("tar-skip");
    let arc = dir.join("links.tar");
    {
        let mut b = tar::Builder::new(std::fs::File::create(&arc).unwrap());
        let data = b"payload";
        let mut h = tar::Header::new_gnu();
        h.set_size(data.len() as u64);
        h.set_mode(0o644);
        b.append_data(&mut h, "ok.txt", &data[..]).unwrap();
        let mut h = tar::Header::new_gnu();
        h.set_entry_type(tar::EntryType::Symlink);
        h.set_size(0);
        h.set_mode(0o777);
        b.append_link(&mut h, "link", "ok.txt").unwrap();
        b.into_inner().unwrap();
    }
    let out = dir.join("out");
    std::fs::create_dir_all(&out).unwrap();
    extract_all(&arc, &out, false).unwrap();
    assert_eq!(std::fs::read_to_string(out.join("ok.txt")).unwrap(), "payload");
    assert!(!out.join("link").exists());
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn pack_skips_symlinks_safely_and_rejects_deep_items() {
    let dir = scratch("pack-skip");
    // A source folder with a symlink (e.g. node_modules/.bin) packs its
    // regular files while safely omitting the symlink.
    let src = dir.join("src");
    std::fs::create_dir_all(&src).unwrap();
    std::fs::write(src.join("ok.txt"), "ok").unwrap();
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(src.join("ok.txt"), src.join("link.txt")).unwrap();
        let arc = dir.join("links.zip");
        create(&arc, &[src.clone()], Level::Fast).unwrap();
        let names: Vec<String> = index(&arc).unwrap().iter().map(|i| i.path.clone()).collect();
        assert!(names.iter().any(|n| n.ends_with("ok.txt")), "{names:?}");
        assert!(!names.iter().any(|n| n.ends_with("link.txt")), "{names:?}");
        // Passing ONLY a symlink still refuses to create an empty archive.
        let only_link = dir.join("only-link.zip");
        let err = create(&only_link, &[src.join("link.txt")], Level::Fast).unwrap_err();
        assert!(err.contains("пропущено"), "{err}");
        assert!(!only_link.exists());
    }
    // Depth beyond 64 is reported, not truncated.
    let mut deep = dir.join("deep");
    for i in 0..(folderfox_archive::MAX_ARCHIVE_DEPTH + 2) {
        deep = deep.join(format!("d{i}"));
    }
    std::fs::create_dir_all(&deep).unwrap();
    std::fs::write(deep.join("leaf.txt"), "leaf").unwrap();
    let arc = dir.join("deep.tar");
    let err = create(&arc, &[dir.join("deep")], Level::Fast).unwrap_err();
    assert!(err.contains("вложенность"), "{err}");
    assert!(!arc.exists());
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn colon_names_roundtrip_on_unix_and_7z_add_keeps_them() {
    let dir = scratch("colon-name");
    let src = dir.join("src");
    std::fs::create_dir_all(&src).unwrap();
    let name = if cfg!(windows) { "safe.txt" } else { "log 12:30.txt" };
    std::fs::write(src.join(name), "colons").unwrap();
    for ext in ["zip", "tar.gz", "7z"] {
        let arc = dir.join(format!("c.{ext}"));
        create(&arc, &[src.join(name)], Level::Fast).unwrap();
        let names: Vec<String> = index(&arc).unwrap().iter().map(|i| i.path.clone()).collect();
        assert!(names.contains(&name.to_string()), "{ext}: {names:?}");
        let out = dir.join(format!("out-{ext}"));
        std::fs::create_dir_all(&out).unwrap();
        extract_all(&arc, &out, false).unwrap();
        assert_eq!(std::fs::read_to_string(out.join(name)).unwrap(), "colons", "{ext}");
    }
    // Adding to an existing 7z must keep a colon-named entry.
    let arc = dir.join("c.7z");
    let extra = dir.join("extra.txt");
    std::fs::write(&extra, "extra").unwrap();
    add(&arc, "", &[extra]).unwrap();
    let names: Vec<String> = index(&arc).unwrap().iter().map(|i| i.path.clone()).collect();
    assert!(names.contains(&name.to_string()) && names.contains(&"extra.txt".to_string()), "{names:?}");
    let got = contents(&arc);
    assert_eq!(got.get(name).map(Vec::as_slice), Some(&b"colons"[..]));
    assert_eq!(got.get("extra.txt").map(Vec::as_slice), Some(&b"extra"[..]));
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn adding_to_7z_with_unusual_name_errors_and_keeps_original() {
    let dir = scratch("7z-unsafe-add");
    let good = dir.join("good.txt");
    let weird = dir.join("weird.txt");
    let extra = dir.join("extra.txt");
    std::fs::write(&good, "good").unwrap();
    std::fs::write(&weird, "weird").unwrap();
    std::fs::write(&extra, "extra").unwrap();
    let arc = dir.join("raw.7z");
    let plan = vec![(good.clone(), "good.txt".to_string()), (weird.clone(), "../evil.txt".to_string())];
    let packing = folderfox_archive::sevenz::Packing { level: 1, dict: None, password: None };
    let created = folderfox_archive::sevenz::create_observed(&arc, &plan, packing, &NoObserver).unwrap();
    assert_eq!(created, arc);
    let before = std::fs::read(&arc).unwrap();
    let err = add(&arc, "", &[extra]).unwrap_err();
    assert!(err.contains("пропущено") || err.contains("недопустим"), "{err}");
    assert_eq!(std::fs::read(&arc).unwrap(), before, "original archive must stay untouched");
    let leftovers: Vec<String> =
        std::fs::read_dir(&dir).unwrap().map(|e| e.unwrap().file_name().to_string_lossy().into_owned()).collect();
    assert_eq!(leftovers.len(), 4, "{leftovers:?}");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn extract_budget_rejects_oversize_and_no_space() {
    let d = std::env::temp_dir();
    assert!(check_extract_budget(10, &d, 5).is_err());
    assert!(check_extract_budget(1, &d, MAX_EXTRACT_BYTES).is_ok());
    if let Some((free, _)) = crate::fs::space_of(&d) {
        assert!(check_extract_budget(free.saturating_add(1 << 30), &d, u64::MAX).is_err());
    }
}

#[test]
fn extract_all_keeps_existing_and_dedupes() {
    let dir = std::env::temp_dir().join(format!("folderfox-arc-keep-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let zip_path = dir.join("t.zip");
    folderfox_archive::zip_arc::write_memory_entries(&zip_path, &[("a.txt", b"zip")]).unwrap();
    let out = dir.join("out");
    std::fs::create_dir_all(&out).unwrap();
    std::fs::write(out.join("a.txt"), "old").unwrap();
    extract_all(&zip_path, &out, false).unwrap();
    assert_eq!(std::fs::read_to_string(out.join("a.txt")).unwrap(), "old");
    let files = std::fs::read_dir(&out).unwrap().map(|e| e.unwrap().path()).collect::<Vec<_>>();
    assert_eq!(files.len(), 2);
    let copy = files.iter().find(|p| **p != out.join("a.txt")).unwrap();
    assert_eq!(std::fs::read(copy).unwrap(), b"zip");
    let _ = std::fs::remove_dir_all(&dir);
}

fn single_file_archive(dir: &Path, ext: &str, name: &str, body: &str) -> PathBuf {
    let stamp = name.replace(['.', '/'], "_");
    let src = dir.join(format!("src-{ext}-{stamp}"));
    let _ = std::fs::remove_dir_all(&src);
    std::fs::create_dir_all(&src).unwrap();
    std::fs::write(src.join(name), body).unwrap();
    let arc = dir.join(format!("arc-{ext}-{stamp}.{ext}"));
    create(&arc, &[src.join(name)], Level::Store).unwrap();
    arc
}

#[test]
fn extraction_conflict_replace_overwrites_regular_file_atomically() {
    for ext in ["zip", "tar", "7z"] {
        let dir = scratch(&format!("conflict-replace-{ext}"));
        let arc = single_file_archive(&dir, ext, "a.txt", "new");
        let out = dir.join("out");
        std::fs::create_dir_all(&out).unwrap();
        std::fs::write(out.join("a.txt"), "old").unwrap();
        std::fs::write(out.join("keep.txt"), "keep").unwrap();
        let asked = std::sync::Mutex::new(Vec::new());
        let cb = |name: &str, target: &Path| {
            asked.lock().unwrap().push((name.to_string(), target.to_path_buf()));
            ExtractConflict::Replace
        };
        extract_all_interactive(&arc, &out, false, None, &NoObserver, Some(&cb)).unwrap();
        assert_eq!(std::fs::read_to_string(out.join("a.txt")).unwrap(), "new", "{ext}");
        assert_eq!(std::fs::read_to_string(out.join("keep.txt")).unwrap(), "keep", "{ext}");
        let asked = asked.lock().unwrap();
        assert_eq!(asked.len(), 1, "{ext}");
        assert_eq!(asked[0].1, out.join("a.txt"), "{ext}");
        let names: Vec<String> =
            std::fs::read_dir(&out).unwrap().map(|e| e.unwrap().file_name().to_string_lossy().into_owned()).collect();
        assert_eq!(names.len(), 2, "{ext}: temp left behind: {names:?}");
        assert!(names.iter().all(|n| !n.starts_with('.')), "{ext}: {names:?}");
        let _ = std::fs::remove_dir_all(&dir);
    }
}

#[test]
fn extraction_conflict_skip_leaves_existing_file_untouched() {
    for ext in ["zip", "tar"] {
        let dir = scratch(&format!("conflict-skip-{ext}"));
        let src = dir.join("src");
        std::fs::create_dir_all(&src).unwrap();
        std::fs::write(src.join("a.txt"), "new-a").unwrap();
        std::fs::write(src.join("b.txt"), "new-b").unwrap();
        let arc = dir.join(format!("mix.{ext}"));
        create(&arc, &[src.join("a.txt"), src.join("b.txt")], Level::Store).unwrap();
        let out = dir.join("out");
        std::fs::create_dir_all(&out).unwrap();
        std::fs::write(out.join("a.txt"), "old-a").unwrap();
        let cb = |_name: &str, target: &Path| {
            if target.ends_with("a.txt") { ExtractConflict::Skip } else { ExtractConflict::Rename }
        };
        extract_all_interactive(&arc, &out, false, None, &NoObserver, Some(&cb)).unwrap();
        assert_eq!(std::fs::read_to_string(out.join("a.txt")).unwrap(), "old-a", "{ext}");
        assert_eq!(std::fs::read_to_string(out.join("b.txt")).unwrap(), "new-b", "{ext}");
        assert!(!out.join("a.txt (1)").exists(), "{ext}: skipped entry must not be extracted");
        let _ = std::fs::remove_dir_all(&dir);
    }
}

#[test]
fn extraction_conflict_rename_keeps_existing_and_both() {
    for ext in ["zip", "tar", "7z"] {
        let dir = scratch(&format!("conflict-rename-{ext}"));
        let arc = single_file_archive(&dir, ext, "a.txt", "new");
        let out = dir.join("out");
        std::fs::create_dir_all(&out).unwrap();
        std::fs::write(out.join("a.txt"), "old").unwrap();
        let asked = std::sync::Mutex::new(Vec::new());
        let cb = |name: &str, target: &Path| {
            asked.lock().unwrap().push((name.to_string(), target.to_path_buf()));
            ExtractConflict::Rename
        };
        extract_all_interactive(&arc, &out, false, None, &NoObserver, Some(&cb)).unwrap();
        assert_eq!(std::fs::read_to_string(out.join("a.txt")).unwrap(), "old", "{ext}");
        assert_eq!(std::fs::read_to_string(out.join("a.txt (1)")).unwrap(), "new", "{ext}");
        assert_eq!(asked.lock().unwrap().len(), 1, "{ext}");
        let _ = std::fs::remove_dir_all(&dir);
    }
}

#[test]
fn extraction_conflict_cancel_stops_without_touching_destination() {
    for ext in ["zip", "tar"] {
        let dir = scratch(&format!("conflict-cancel-{ext}"));
        let arc = single_file_archive(&dir, ext, "a.txt", "new");
        let out = dir.join("out");
        std::fs::create_dir_all(&out).unwrap();
        std::fs::write(out.join("a.txt"), "old").unwrap();
        let calls = std::sync::atomic::AtomicUsize::new(0);
        let cb = |_name: &str, _target: &Path| {
            calls.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            ExtractConflict::Cancel
        };
        let err = extract_all_interactive(&arc, &out, false, None, &NoObserver, Some(&cb)).unwrap_err();
        assert!(folderfox_archive::is_cancelled(&err), "{ext}: {err}");
        assert_eq!(calls.load(std::sync::atomic::Ordering::Relaxed), 1, "{ext}");
        assert_eq!(std::fs::read_to_string(out.join("a.txt")).unwrap(), "old", "{ext}");
        assert_eq!(std::fs::read_dir(&out).unwrap().count(), 1, "{ext}");
        let _ = std::fs::remove_dir_all(&dir);
    }
}

#[cfg(unix)]
#[test]
fn extraction_conflict_replace_never_overwrites_symlink_or_directory() {
    use std::os::unix::fs::symlink;
    let dir = scratch("conflict-symlink");
    let out = dir.join("out");
    std::fs::create_dir_all(&out).unwrap();
    let outside = dir.join("outside.txt");
    std::fs::write(&outside, "outside").unwrap();
    let cb = |_name: &str, _target: &Path| ExtractConflict::Replace;

    let link_arc = single_file_archive(&dir, "zip", "a.txt", "new");
    symlink(&outside, out.join("a.txt")).unwrap();
    extract_all_interactive(&link_arc, &out, false, None, &NoObserver, Some(&cb)).unwrap();
    assert_eq!(std::fs::read_to_string(&outside).unwrap(), "outside");
    assert!(
        std::fs::symlink_metadata(out.join("a.txt")).unwrap().file_type().is_symlink(),
        "replace must never follow or overwrite a symlink"
    );
    assert_eq!(std::fs::read_to_string(out.join("a.txt (1)")).unwrap(), "new");

    std::fs::create_dir_all(out.join("b.txt")).unwrap();
    let dir_arc = single_file_archive(&dir, "zip", "b.txt", "bnew");
    extract_all_interactive(&dir_arc, &out, false, None, &NoObserver, Some(&cb)).unwrap();
    assert!(out.join("b.txt").is_dir(), "replace must never replace a directory");
    assert_eq!(std::fs::read_to_string(out.join("b.txt (1)")).unwrap(), "bnew");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn nested_target_conflicts_replace_atomically() {
    for ext in ["zip", "tar"] {
        let dir = scratch(&format!("conflict-nested-{ext}"));
        let arc = single_file_archive(&dir, ext, "nested.txt", "new");
        let out = dir.join("out");
        std::fs::create_dir_all(out.join("sub")).unwrap();
        std::fs::write(out.join("sub/nested.txt"), "old").unwrap();
        let cb = |_name: &str, _target: &Path| ExtractConflict::Replace;
        let resolver = ExtractResolver::new(&cb);
        let wanted = |p: &str| {
            let c = clean(p);
            safe_archive_rel(&c).is_some().then_some(c)
        };
        let place = |p: &str| safe_rel(p).map(|r| out.join("sub").join(r));
        unpack_with_password(
            &arc,
            &out,
            &wanted,
            &place,
            MAX_EXTRACT_BYTES,
            None,
            None,
            &NoObserver,
            Some(&resolver),
        )
        .unwrap();
        resolver.finalize(None).unwrap();
        assert_eq!(std::fs::read_to_string(out.join("sub/nested.txt")).unwrap(), "new", "{ext}");
        assert_eq!(std::fs::read_dir(out.join("sub")).unwrap().count(), 1, "{ext}");
        let _ = std::fs::remove_dir_all(&dir);
    }
}

#[test]
fn extraction_conflict_subfolder_dir_merges_with_existing_folder() {
    let dir = scratch("conflict-subfolder");
    let src = dir.join("src");
    std::fs::create_dir_all(&src).unwrap();
    std::fs::write(src.join("x.txt"), "new").unwrap();
    let arc = dir.join("pack.zip");
    create(&arc, &[src.join("x.txt")], Level::Store).unwrap();
    let out = dir.join("out");
    std::fs::create_dir_all(out.join("pack")).unwrap();
    std::fs::write(out.join("pack/old.txt"), "old").unwrap();
    let asked = std::sync::Mutex::new(0usize);
    let cb = |_name: &str, _target: &Path| {
        *asked.lock().unwrap() += 1;
        ExtractConflict::Skip
    };
    extract_all_interactive(&arc, &out, true, None, &NoObserver, Some(&cb)).unwrap();
    assert_eq!(*asked.lock().unwrap(), 0, "existing folder must not ask");
    assert_eq!(std::fs::read_to_string(out.join("pack/old.txt")).unwrap(), "old");
    assert_eq!(std::fs::read_to_string(out.join("pack/x.txt")).unwrap(), "new");
    assert!(!out.join("pack (1)").exists());
    let _ = std::fs::remove_dir_all(&dir);
}

/// RAR and ISO do not ask about single files, so the folder itself is
/// asked about; the other formats merge into it (see the tests around).
#[test]
fn rar_and_iso_ask_before_an_existing_folder() {
    for ext in ["rar", "iso"] {
        let dir = scratch(&format!("conflict-folder-{ext}"));
        // Never read when the answer stops the extraction first.
        let arc = dir.join(format!("pack.{ext}"));
        std::fs::write(&arc, b"not an archive").unwrap();
        let out = dir.join("out");
        std::fs::create_dir_all(out.join("pack")).unwrap();
        std::fs::write(out.join("pack/old.txt"), "old").unwrap();
        let asked = std::sync::Mutex::new(Vec::new());
        let run = |answer: ExtractConflict| {
            let cb = |_name: &str, target: &Path| {
                asked.lock().unwrap().push(target.to_path_buf());
                answer
            };
            extract_all_interactive(&arc, &out, true, None, &NoObserver, Some(&cb))
        };
        assert_eq!(run(ExtractConflict::Skip).unwrap(), out.join("pack"), "{ext}");
        assert!(folderfox_archive::is_cancelled(&run(ExtractConflict::Cancel).unwrap_err()), "{ext}");
        assert_eq!(*asked.lock().unwrap(), [out.join("pack"), out.join("pack")], "{ext}");
        assert_eq!(std::fs::read_dir(&out).unwrap().count(), 1, "{ext}");
        assert_eq!(std::fs::read_dir(out.join("pack")).unwrap().count(), 1, "{ext}");

        // "Keep both" and "Replace" unpack next to the folder, never into it.
        for answer in [ExtractConflict::Rename, ExtractConflict::Replace] {
            let cb = |_: &str, _: &Path| answer;
            let resolver = ExtractResolver::new(&cb);
            assert_eq!(resolver.resolve_unmerged_folder(&out.join("pack")).unwrap(), Some(out.join("pack (1)")));
            assert_eq!(resolver.resolve(&out.join("pack"), true).unwrap(), Some(out.join("pack (1)")));
        }
        // A free name needs no question.
        let never = |_: &str, _: &Path| -> ExtractConflict { panic!("asked about a free name") };
        let resolver = ExtractResolver::new(&never);
        assert_eq!(resolver.resolve_unmerged_folder(&out.join("new")).unwrap(), Some(out.join("new")));
        assert_eq!(resolver.resolve(&out.join("pack"), true).unwrap(), Some(out.join("pack")));
        let _ = std::fs::remove_dir_all(&dir);
    }
}

#[test]
fn extract_to_folder_merges_existing_dirs_without_conflict() {
    for ext in ["zip", "tar.gz"] {
        let dir = scratch(&format!("extract-folder-merge-{ext}"));
        let src = dir.join("foo");
        std::fs::create_dir_all(&src).unwrap();
        std::fs::write(src.join("a.txt"), "payload").unwrap();
        let arc = dir.join(format!("foo.{ext}"));
        create(&arc, &[src], Level::Store).unwrap();
        let out = dir.join("out");
        std::fs::create_dir_all(out.join("foo")).unwrap();
        std::fs::write(out.join("foo/keep.txt"), "keep").unwrap();
        let asked = std::sync::Mutex::new(Vec::new());
        let cb = |name: &str, target: &Path| {
            asked.lock().unwrap().push((name.to_string(), target.to_path_buf()));
            ExtractConflict::Skip
        };
        extract_all_interactive(&arc, &out, true, None, &NoObserver, Some(&cb)).unwrap();
        assert!(
            asked.lock().unwrap().is_empty(),
            "{ext}: conflicts asked for existing directories: {:?}",
            asked.lock().unwrap()
        );
        assert_eq!(std::fs::read_to_string(out.join("foo/a.txt")).unwrap(), "payload", "{ext}");
        assert_eq!(std::fs::read_to_string(out.join("foo/keep.txt")).unwrap(), "keep", "{ext}");
        let _ = std::fs::remove_dir_all(&dir);
    }
}

#[cfg(unix)]
#[test]
fn extract_here_into_symlinked_destination_root() {
    use std::os::unix::fs::symlink;
    let dir = scratch("symlink-dest-root");
    let real = dir.join("real");
    std::fs::create_dir_all(&real).unwrap();
    let link = dir.join("link");
    symlink(&real, &link).unwrap();

    let zip = dir.join("pack.zip");
    folderfox_archive::zip_arc::write_memory_entries(&zip, &[("sub/a.txt", b"ok")]).unwrap();
    extract_all(&zip, &link, false).unwrap();
    assert_eq!(std::fs::read_to_string(real.join("sub/a.txt")).unwrap(), "ok");

    let src = dir.join("src");
    std::fs::create_dir_all(src.join("sub")).unwrap();
    std::fs::write(src.join("sub/b.txt"), "tar-ok").unwrap();
    let tar = dir.join("pack.tar");
    create(&tar, &[src], Level::Store).unwrap();
    extract_all(&tar, &link, false).unwrap();
    assert_eq!(std::fs::read_to_string(real.join("src/sub/b.txt")).unwrap(), "tar-ok");

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn encrypted_archive_entries_are_marked_in_listing() {
    let dir = scratch("list-encrypted");
    let enc = dir.join("enc.zip");
    folderfox_archive::zip_arc::write_aes256_entry(&enc, "secret.txt", b"hidden", "pw").unwrap();
    let root = list(&enc, "").unwrap();
    let item = root.iter().find(|e| e.name == "secret.txt").unwrap();
    assert!(item.encrypted, "AES ZIP entry must carry the lock flag");
    let plain = dir.join("plain.zip");
    folderfox_archive::zip_arc::write_memory_entries(&plain, &[("plain.txt", b"ok")]).unwrap();
    let root = list(&plain, "").unwrap();
    assert!(root.iter().all(|e| !e.encrypted), "plain ZIP entry must not carry the lock flag");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn create_zip_with_password_roundtrip() {
    let dir = scratch("zip-pw");
    std::fs::create_dir_all(dir.join("src/sub")).unwrap();
    std::fs::write(dir.join("src/a.txt"), "A").unwrap();
    std::fs::write(dir.join("src/sub/b.txt"), "B").unwrap();
    let sources = [dir.join("src/a.txt"), dir.join("src/sub")];
    let arc = dir.join("p.zip");
    let secret = Packing { password: Some("pw-7".into()), ..Default::default() };
    create_with(&arc, &sources, &secret, &NoObserver).unwrap();
    let out = dir.join("o1");
    std::fs::create_dir_all(&out).unwrap();
    assert!(is_password_error(&extract_all(&arc, &out, false).unwrap_err()));
    let err = extract_all_with_password(&arc, &out, false, Some("bad")).unwrap_err();
    assert!(is_password_error(&err), "{err}");
    extract_all_with_password(&arc, &out, false, Some("pw-7")).unwrap();
    assert_eq!(std::fs::read_to_string(out.join("sub/b.txt")).unwrap(), "B");
    // Tar has no encryption: refused, nothing written.
    let tgz = dir.join("p.tar.gz");
    assert!(create_with(&tgz, &sources, &secret, &NoObserver).is_err());
    assert!(!tgz.exists());
    assert!(supports_password("a.ZIP") && !supports_password("a.tar.gz"));
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn adding_to_encrypted_zip_without_password_is_refused() {
    let dir = scratch("zip-add-enc");
    let arc = dir.join("enc.zip");
    folderfox_archive::zip_arc::write_aes256_entry(&arc, "secret.txt", b"hidden", "pw").unwrap();
    let before = std::fs::read(&arc).unwrap();
    let src = dir.join("public.txt");
    std::fs::write(&src, "plain").unwrap();
    let err = add(&arc, "", &[src]).unwrap_err();
    assert!(is_password_error(&err), "{err}");
    assert_eq!(std::fs::read(&arc).unwrap(), before);
    assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 2);
    let _ = std::fs::remove_dir_all(&dir);
}

struct CancelAfterFiles(std::sync::atomic::AtomicUsize, usize);
impl Observer for CancelAfterFiles {
    fn cancelled(&self) -> bool {
        self.0.load(std::sync::atomic::Ordering::Relaxed) >= self.1
    }
    fn file_done(&self) {
        self.0.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    }
}

/// Text that packs, and bytes that do not.
fn pack_samples(dir: &Path) -> Vec<PathBuf> {
    std::fs::create_dir_all(dir.join("src/пусто")).unwrap();
    std::fs::write(dir.join("src/a.txt"), "строка\n".repeat(50_000)).unwrap();
    std::fs::write(dir.join("src/b.txt"), "").unwrap();
    let mut x = 1u64;
    let noise: Vec<u8> = std::iter::repeat_with(|| {
        x = x.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1_442_695_040_888_963_407);
        (x >> 56) as u8
    })
    .take(2_500_000)
    .collect();
    std::fs::write(dir.join("src/n.bin"), noise).unwrap();
    vec![dir.join("src")]
}

fn assert_same(dir: &Path, out: &Path) {
    for f in ["a.txt", "b.txt", "n.bin"] {
        assert!(std::fs::read(dir.join("src").join(f)).unwrap() == std::fs::read(out.join("src").join(f)).unwrap(), "{f}");
    }
    assert!(out.join("src/пусто").is_dir());
}

#[test]
fn sevenz_with_a_dictionary_and_a_password() {
    let dir = scratch("7z-new");
    let sources = pack_samples(&dir);
    let arc = dir.join("a.7z");
    let how = Packing { password: Some("pw".into()), dict: Some(16 << 20), level: Level::Max, volume: None };
    assert_eq!(create_with(&arc, &sources, &how, &NoObserver).unwrap(), arc);
    assert!(list(&arc, "src").unwrap().iter().any(|e| e.name == "a.txt"));
    let out = dir.join("out");
    std::fs::create_dir_all(&out).unwrap();
    for wrong in [None, Some("no")] {
        let err = extract_all_with_password(&arc, &out, false, wrong).unwrap_err();
        assert!(is_password_error(&err), "{err}");
    }
    let out = dir.join("out2");
    std::fs::create_dir_all(&out).unwrap();
    extract_all_with_password(&arc, &out, false, Some("pw")).unwrap();
    assert_same(&dir, &out);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn an_archive_in_parts_is_made_and_read() {
    let dir = scratch("parts");
    let sources = pack_samples(&dir);
    for ext in ["7z", "zip"] {
        let arc = dir.join(format!("a.{ext}"));
        let how = Packing { volume: Some(1 << 20), ..Default::default() };
        let first = create_with(&arc, &sources, &how, &NoObserver).unwrap();
        assert_eq!(first, dir.join(format!("a.{ext}.001")));
        assert!(!arc.exists() && dir.join(format!("a.{ext}.003")).is_file());
        assert!(!writable(&first) && is_archive_name(&format!("a.{ext}.001")));
        if ext == "zip" {
            let items = index(&first).unwrap();
            let files: Vec<_> = items.iter().filter(|i| !i.is_dir).collect();
            assert!(!files.is_empty());
            assert!(
                files.iter().all(|i| i.compressed.is_some()),
                "multi-part zip must report compressed sizes for every file"
            );
        }
        let out = dir.join(format!("out-{ext}"));
        std::fs::create_dir_all(&out).unwrap();
        extract_all(&first, &out, false).unwrap();
        assert_same(&dir, &out);
        // Never over the parts of another archive.
        assert!(create_with(&arc, &sources, &how, &NoObserver).is_err());
    }
    // A small one stays whole; tar has no parts.
    let how = Packing { volume: Some(1 << 30), ..Default::default() };
    assert_eq!(create_with(&dir.join("s.7z"), &sources, &how, &NoObserver).unwrap(), dir.join("s.7z"));
    assert!(create_with(&dir.join("s.tar.gz"), &sources, &how, &NoObserver).is_err());
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_cancelled_7z_leaves_nothing() {
    let dir = scratch("7z-cancel");
    let sources = pack_samples(&dir);
    let err = create_with(&dir.join("c.7z"), &sources, &Packing::default(), &CancelAfterFiles(0.into(), 1)).unwrap_err();
    assert!(folderfox_archive::is_cancelled(&err), "{err}");
    assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 1);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn cancelled_extraction_keeps_finished_files_only() {
    let dir = scratch("cancel");
    std::fs::create_dir_all(dir.join("src")).unwrap();
    for i in 0..5 {
        std::fs::write(dir.join(format!("src/f{i}.txt")), vec![b'x'; 200_000]).unwrap();
    }
    let sources: Vec<PathBuf> = (0..5).map(|i| dir.join(format!("src/f{i}.txt"))).collect();
    for ext in ["tar.gz", "zip"] {
        let arc = dir.join(format!("c.{ext}"));
        create(&arc, &sources, Level::Fast).unwrap();
        let out = dir.join(format!("out-{ext}"));
        std::fs::create_dir_all(&out).unwrap();
        let obs = CancelAfterFiles(0.into(), 2);
        let err = extract_all_observed(&arc, &out, false, None, &obs).unwrap_err();
        assert!(folderfox_archive::is_cancelled(&err), "{ext}: {err}");
        let sizes: Vec<u64> = std::fs::read_dir(&out).unwrap().map(|e| e.unwrap().metadata().unwrap().len()).collect();
        assert_eq!(sizes.len(), 2, "{ext}");
        assert!(sizes.iter().all(|s| *s == 200_000), "{ext}: partial file left");
    }
    let _ = std::fs::remove_dir_all(&dir);
}
