use core::prelude::v1::test;

use folderfox_core::bench::{Dir, measure, text_tree};

use super::*;

static GO: AtomicBool = AtomicBool::new(false);

fn stored(store: &Mutex<Store>) -> Vec<(u64, u64)> {
    let mut all: Vec<_> = lock(store).totals.iter().map(|(k, t)| (*k, t.bytes)).collect();
    all.sort_unstable();
    all
}

fn mixed_tree(root: &Path) {
    for a in 0..6 {
        for b in 0..5 {
            let dir = root.join(format!("a{a}/b{b}"));
            std::fs::create_dir_all(dir.join("empty")).unwrap();
            for f in 0..3 {
                std::fs::write(dir.join(format!("f{f}")), vec![0; a * 100 + b * 10 + f]).unwrap();
            }
        }
    }
    std::fs::create_dir_all(root.join("left/out")).unwrap();
    std::fs::write(root.join("left/out/big"), [0; 4096]).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::{PermissionsExt as _, symlink};
        symlink(root.join("a1"), root.join("a0/link")).unwrap();
        symlink(root, root.join("a0/loop")).unwrap();
        let locked = root.join("locked");
        std::fs::create_dir_all(&locked).unwrap();
        std::fs::write(locked.join("x"), [0; 9]).unwrap();
        std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o0)).unwrap();
    }
}

fn unlock(root: &Path) {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        let _ = std::fs::set_permissions(root.join("locked"), std::fs::Permissions::from_mode(0o700));
    }
    #[cfg(not(unix))]
    let _ = root;
}

#[test]
fn threads_store_what_the_serial_walk_stores() {
    let dir = Dir::new("sizes-equal");
    let root = dir.path();
    mixed_tree(root);
    let skip = [root.join("left")];
    let serial = Mutex::new(Store::default());
    let want = scan_on(1, &serial, root, Reuse::Nothing, &skip, &GO);
    assert!(want.is_some());
    for _ in 0..20 {
        let threads = Mutex::new(Store::default());
        assert_eq!(scan_on(4, &threads, root, Reuse::Nothing, &skip, &GO), want);
        assert_eq!(stored(&threads), stored(&serial));
    }
    // A change deep inside: the parent and the folders above follow alike.
    std::fs::write(root.join("a2/b2/f0"), [0; 10_000]).unwrap();
    let parent = root.join("a2");
    for (store, workers) in [(&serial, 1), (&Mutex::new(Store::default()), 4)] {
        if workers > 1 {
            scan_on(1, store, root, Reuse::Nothing, &skip, &GO);
        }
        scan_on(workers, store, &parent, Reuse::Nothing, &skip, &GO);
        let fresh = Mutex::new(Store::default());
        scan_on(1, &fresh, root, Reuse::Nothing, &skip, &GO);
        assert_eq!(stored(store), stored(&fresh));
        // Known totals are reused, not read again.
        let since = Reuse::Since(0);
        assert_eq!(scan_on(workers, store, root, since, &skip, &GO), scan_on(1, &fresh, root, since, &skip, &GO));
        assert_eq!(stored(store), stored(&fresh));
    }
    unlock(root);
}

#[test]
fn a_stopped_or_unreadable_start_stores_nothing() {
    let dir = Dir::new("sizes-stop");
    mixed_tree(dir.path());
    let store = Mutex::new(Store::default());
    let stop = AtomicBool::new(true);
    assert_eq!(scan_on(4, &store, dir.path(), Reuse::Nothing, &[], &stop), None);
    assert_eq!(scan_on(4, &store, &dir.path().join("absent"), Reuse::Nothing, &[], &GO), None);
    assert!(lock(&store).totals.is_empty());
    unlock(dir.path());
}

#[cfg(target_os = "linux")]
#[test]
fn the_mount_of_a_folder_tells_its_file_system() {
    let mounts = "d / ext4 rw 0 0\nsrv:/x /mnt/my\\040share nfs4 rw 0 0\n";
    assert_eq!(mounted_type(mounts, Path::new("/mnt/my share/a")), Some("nfs4"));
    assert_eq!(mounted_type(mounts, Path::new("/home")), Some("ext4"));
}

#[test]
#[ignore = "benchmark"]
fn bench_size_walk_threads() {
    let dir = Dir::new("sizes-walk");
    let (files, bytes) = text_tree(dir.path());
    let cores = std::thread::available_parallelism().map_or(1, |n| n.get().min(MAX_WORKERS));
    for workers in [1, cores] {
        measure(&format!("size_walk_{}k_files_{workers}_threads", files / 1000), 15, None, || {
            let store = Mutex::new(Store::default());
            assert_eq!(scan_on(workers, &store, dir.path(), Reuse::Nothing, &[], &GO), Some(bytes));
        });
    }
}
