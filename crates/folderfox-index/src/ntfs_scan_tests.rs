//! Tests of the MFT reader on synthetic volumes, on damaged ones and, where
//! the NTFS tools are installed, on real images made without root; and its
//! bench.

use super::*;
use folderfox_core::bench;
use std::io::Cursor;

const CLUSTER: usize = 4096;
/// Where the synthetic table starts, in clusters.
const MFT_AT: u64 = 4;
const NT_EPOCH: u64 = 11_644_473_600;

// ------------------------------------------------------------ synthetic

fn resident(kind: u32, value: &[u8]) -> Vec<u8> {
    let len = (24 + value.len()).next_multiple_of(8);
    let mut a = vec![0u8; len];
    a[..4].copy_from_slice(&kind.to_le_bytes());
    a[4..8].copy_from_slice(&(len as u32).to_le_bytes());
    a[16..20].copy_from_slice(&(value.len() as u32).to_le_bytes());
    a[20..22].copy_from_slice(&24u16.to_le_bytes());
    a[24..24 + value.len()].copy_from_slice(value);
    a
}

fn info(mtime: u64) -> Vec<u8> {
    let mut v = vec![0u8; 48];
    v[8..16].copy_from_slice(&((mtime + NT_EPOCH) * 10_000_000).to_le_bytes());
    resident(0x10, &v)
}

fn reference(record: u64, seq: u16) -> u64 {
    record | u64::from(seq) << 48
}

fn file_name(parent: u64, name: &str, namespace: u8) -> Vec<u8> {
    let units: Vec<u16> = name.encode_utf16().collect();
    let mut v = vec![0u8; 66];
    v[..8].copy_from_slice(&parent.to_le_bytes());
    v[64] = units.len() as u8;
    v[65] = namespace;
    v.extend(units.iter().flat_map(|u| u.to_le_bytes()));
    resident(0x30, &v)
}

fn data(size: usize) -> Vec<u8> {
    resident(0x80, &vec![7; size])
}

/// Runs of `(cluster, clusters)`.
fn run_list(runs: &[(u64, u64)]) -> Vec<u8> {
    let mut out = Vec::new();
    let mut last = 0i64;
    for &(at, len) in runs {
        out.push(0x44);
        out.extend((len as u32).to_le_bytes());
        out.extend(((at as i64 - last) as i32).to_le_bytes());
        last = at as i64;
    }
    out.push(0);
    out
}

fn big_data(size: u64, first_cluster: u64, runs: &[(u64, u64)]) -> Vec<u8> {
    let runs = run_list(runs);
    let len = (64 + runs.len()).next_multiple_of(8);
    let mut a = vec![0u8; len];
    a[..4].copy_from_slice(&0x80u32.to_le_bytes());
    a[4..8].copy_from_slice(&(len as u32).to_le_bytes());
    a[8] = 1;
    a[16..24].copy_from_slice(&first_cluster.to_le_bytes());
    a[32..34].copy_from_slice(&64u16.to_le_bytes());
    for at in [40, 48, 56] {
        a[at..at + 8].copy_from_slice(&size.to_le_bytes());
    }
    a[64..64 + runs.len()].copy_from_slice(&runs);
    a
}

fn reparse(tag: u32) -> Vec<u8> {
    let mut v = tag.to_le_bytes().to_vec();
    v.extend([0; 4]);
    resident(0xC0, &v)
}

#[derive(Clone, Default)]
struct Rec {
    seq: u16,
    flags: u16,
    base: u64,
    attrs: Vec<Vec<u8>>,
}

impl Rec {
    fn bytes(&self, size: usize) -> Vec<u8> {
        let strides = size / 512;
        let first = (48 + 2 * (strides + 1)).next_multiple_of(8);
        let mut r = vec![0u8; size];
        r[..4].copy_from_slice(b"FILE");
        r[4..6].copy_from_slice(&48u16.to_le_bytes());
        r[6..8].copy_from_slice(&(strides as u16 + 1).to_le_bytes());
        r[16..18].copy_from_slice(&self.seq.to_le_bytes());
        r[20..22].copy_from_slice(&(first as u16).to_le_bytes());
        r[22..24].copy_from_slice(&self.flags.to_le_bytes());
        r[32..40].copy_from_slice(&self.base.to_le_bytes());
        let mut at = first;
        for a in &self.attrs {
            r[at..at + a.len()].copy_from_slice(a);
            at += a.len();
        }
        r[at..at + 4].copy_from_slice(&u32::MAX.to_le_bytes());
        r[24..28].copy_from_slice(&((at + 8) as u32).to_le_bytes());
        r[48..50].copy_from_slice(&[0x5A, 0xA5]);
        for i in 1..=strides {
            let end = i * 512 - 2;
            let real = [r[end], r[end + 1]];
            r[48 + i * 2..50 + i * 2].copy_from_slice(&real);
            r[end..end + 2].copy_from_slice(&[0x5A, 0xA5]);
        }
        r
    }
}

struct Synth {
    record: usize,
    recs: Vec<Option<Rec>>,
}

impl Synth {
    /// A root folder and NTFS's own records.
    fn new(record: usize) -> Synth {
        let mut s = Synth { record, recs: vec![None; 64] };
        s.put(5, 5, ROOT_FLAGS, 0, vec![info(100), file_name(reference(5, 5), ".", 3)]);
        s.put(11, 11, 3, 0, vec![info(1), file_name(reference(5, 5), "$Extend", 3)]);
        s.put(24, 1, 1, 0, vec![info(1), file_name(reference(11, 11), "$Quota", 3), data(0)]);
        s
    }

    fn put(&mut self, n: usize, seq: u16, flags: u16, base: u64, attrs: Vec<Vec<u8>>) {
        if self.recs.len() <= n {
            self.recs.resize(n + 1, None);
        }
        self.recs[n] = Some(Rec { seq, flags, base, attrs });
    }

    fn dir(&mut self, n: usize, parent: u64, name: &str) {
        self.put(n, 1, 3, 0, vec![info(200), file_name(parent, name, 1)]);
    }

    fn file(&mut self, n: usize, parent: u64, name: &str, size: usize) {
        self.put(n, 1, 1, 0, vec![info(300), file_name(parent, name, 1), data(size)]);
    }

    /// The volume with the table in `parts` runs; runs after the first are
    /// listed in an extension record of record 0.
    fn image(&mut self, parts: usize) -> Vec<u8> {
        let per_cluster = CLUSTER / self.record;
        let clusters = self.recs.len().div_ceil(per_cluster).next_multiple_of(parts).max(parts * 8);
        let each = (clusters / parts) as u64;
        // Each run is followed by a gap, so that the table is in pieces.
        let at = |i: usize| MFT_AT + i as u64 * (each + 2);
        let size = (clusters * CLUSTER) as u64;
        let mut zero = vec![info(1), file_name(reference(5, 5), "$MFT", 3), big_data(size, 0, &[(at(0), each)])];
        if parts > 1 {
            let rest: Vec<_> = (1..parts).map(|i| (at(i), each)).collect();
            self.put(15, 15, 1, reference(0, 1), vec![big_data(0, each, &rest)]);
            zero.push(resident(0x20, &[0; 8]));
        }
        self.put(0, 1, 1, 0, zero);
        let mut table: Vec<u8> = Vec::with_capacity(clusters * CLUSTER);
        for r in &self.recs {
            match r {
                Some(r) => table.extend(r.bytes(self.record)),
                None => table.extend(std::iter::repeat_n(0, self.record)),
            }
        }
        table.resize(clusters * CLUSTER, 0);
        let total = at(parts) as usize + 4;
        let mut img = vec![0u8; total * CLUSTER];
        img[3..11].copy_from_slice(b"NTFS    ");
        img[11..13].copy_from_slice(&512u16.to_le_bytes());
        img[13] = (CLUSTER / 512) as u8;
        img[40..48].copy_from_slice(&((total * CLUSTER / 512) as u64).to_le_bytes());
        img[48..56].copy_from_slice(&MFT_AT.to_le_bytes());
        img[64] = -(self.record.trailing_zeros() as i8) as u8;
        for (i, part) in table.chunks(each as usize * CLUSTER).enumerate() {
            let from = at(i) as usize * CLUSTER;
            img[from..from + part.len()].copy_from_slice(part);
        }
        img
    }
}

const ROOT_FLAGS: u16 = 3;

type Listed = Vec<(String, bool, Meta)>;

fn list(mft: &Mft) -> Listed {
    let mut out = Vec::new();
    mft.for_each("/v/", 0, |_, _, path, is_dir, meta| {
        out.push((path.replace('\\', "/").trim_start_matches("/v/").to_string(), is_dir, meta));
        Some(0)
    });
    out.sort();
    out
}

fn run(img: &[u8]) -> Result<Mft> {
    scan(&mut Cursor::new(img))
}

fn root() -> u64 {
    reference(5, 5)
}

#[test]
fn names_sizes_dates_and_links() {
    for record in [1024, 4096] {
        let mut s = Synth::new(record);
        s.dir(30, root(), "$mine");
        s.file(31, reference(30, 1), "one.txt", 10);
        // A second name in another folder, and the 8.3 alias of the first.
        s.recs[31].as_mut().unwrap().attrs.insert(2, file_name(root(), "two.txt", 0));
        s.recs[31].as_mut().unwrap().attrs.insert(2, file_name(reference(30, 1), "ONE~1.TXT", 2));
        // A junction: a folder by its flag, listed as a link.
        s.put(32, 1, 3, 0, vec![info(400), file_name(root(), "junction", 1), reparse(0xA000_0003)]);
        // No $DATA to be found: the size is unknown, not 0.
        s.put(33, 1, 1, 0, vec![info(500), file_name(root(), "nodata", 1)]);
        s.put(34, 1, 1, 0, vec![info(600), file_name(root(), "sparse", 1), big_data(1 << 40, 0, &[])]);
        let mft = run(&s.image(1)).unwrap();
        assert_eq!(
            list(&mft),
            [
                ("$mine".into(), true, Some((0, 200))),
                ("$mine/one.txt".into(), false, Some((10, 300))),
                ("junction".into(), false, Some((0, 400))),
                ("nodata".into(), false, None),
                ("sparse".into(), false, Some((1 << 40, 600))),
                ("two.txt".into(), false, Some((10, 300))),
            ]
        );
        assert_eq!(mft.root_meta(), Some((0, 100)));
        assert_eq!((mft.stats().damaged, mft.stats().orphans), (0, 0));
    }
}

#[test]
fn extension_records_reused_records_and_stale_parents() {
    let mut s = Synth::new(1024);
    s.dir(30, root(), "d");
    // Everything but the record itself is in extension records, one of them
    // before the base in the table.
    s.put(31, 1, 1, reference(40, 7), vec![file_name(reference(30, 1), "late name", 1)]);
    s.put(40, 7, 1, 0, vec![info(300), resident(0x20, &[0; 8])]);
    s.put(41, 1, 1, reference(40, 7), vec![file_name(root(), "other name", 1), big_data(99, 0, &[])]);
    // A later piece of $DATA does not say the size.
    s.put(42, 1, 1, reference(40, 7), vec![big_data(5, 8, &[])]);
    // Left over from the file that had record 40 before.
    s.put(43, 1, 1, reference(40, 6), vec![file_name(root(), "stale", 1), data(1)]);
    // Its folder's record was reused since: not attached to the new one.
    s.file(44, reference(30, 9), "lost", 1);
    let mft = run(&s.image(1)).unwrap();
    assert_eq!(
        list(&mft),
        [
            ("d".into(), true, Some((0, 200))),
            ("d/late name".into(), false, Some((99, 300))),
            ("other name".into(), false, Some((99, 300))),
        ]
    );
    assert_eq!(mft.stats().orphans, 1);
}

#[test]
fn a_table_in_pieces_is_read_to_the_end() {
    let mut s = Synth::new(1024);
    for n in 30..200 {
        s.file(n, root(), &format!("f{n:03}"), n);
    }
    let img = s.image(3);
    let mft = run(&img).unwrap();
    assert_eq!(list(&mft).len(), 170);
    // A run that cannot be read is an error, never a shorter list.
    assert!(run(&img[..img.len() - 30 * CLUSTER]).is_err());
    // As is a run list that covers less than the table.
    s.recs[15] = None;
    let mut short = s.image(3);
    let at = MFT_AT as usize * CLUSTER + 15 * 1024;
    short[at..at + 1024].fill(0);
    assert!(run(&short).err().unwrap().contains(crate::i18n::tr("MFT прочитана не полностью")));
}

#[test]
fn not_ntfs_and_much_damage_are_refused() {
    assert!(run(&[0; 8192]).is_err());
    assert!(run(&[]).is_err());
    let mut s = Synth::new(1024);
    for n in 30..100 {
        s.file(n, root(), &format!("f{n}"), 1);
    }
    let good = s.image(1);
    let record = |n: usize| MFT_AT as usize * CLUSTER + n * 1024;
    // A torn record is counted and left out...
    let mut img = good.clone();
    img[record(50) + 510] ^= 1;
    let mft = run(&img).unwrap();
    assert_eq!((list(&mft).len(), mft.stats().damaged), (69, 1));
    // ... many of them mean the result is not the volume.
    for n in 40..80 {
        img[record(n) + 510] ^= 1;
    }
    assert!(run(&img).err().unwrap().contains(crate::i18n::tr("MFT прочитана не полностью")));
    // The root folder has to be there.
    let mut img = good;
    img[record(5)..record(6)].fill(0);
    assert!(run(&img).is_err());
}

#[test]
fn corrupted_volumes_never_panic() {
    let mut s = Synth::new(1024);
    s.dir(30, root(), "d");
    for n in 31..90 {
        s.file(n, reference(30, 1), &format!("f{n}"), n % 40);
    }
    s.put(90, 1, 1, reference(31, 1), vec![file_name(root(), "ext", 1), big_data(9, 0, &[(3, 1)])]);
    let good = s.image(2);
    let table = MFT_AT as usize * CLUSTER;
    let mut rng = bench::Rng::new(1);
    let mut parsed = 0;
    for round in 0..6000 {
        let mut img = good.clone();
        for _ in 0..1 + rng.next() % 24 {
            // Mostly headers and attributes of the records in use, sometimes
            // the boot sector or record 0.
            let at = match round % 4 {
                0 => rng.next() as usize % 72,
                1 => table + rng.next() as usize % 1024,
                _ => table + rng.next() as usize % 91 * 1024 + rng.next() as usize % 400,
            };
            match rng.next() % 3 {
                0 => img[at] ^= 1 << (rng.next() % 8),
                1 => img[at] = rng.next() as u8,
                _ => img[at..at + 4].copy_from_slice(&[[0xFF; 4], [0; 4]][rng.next() as usize % 2]),
            }
        }
        if round % 17 == 0 {
            img.truncate(rng.next() as usize % img.len());
        }
        if let Ok(mft) = run(&img) {
            parsed += 1;
            list(&mft);
        }
    }
    // The test must reach past the first checks.
    assert!(parsed > 500, "{parsed}");
    // Random records behind a valid header.
    for _ in 0..3000 {
        let mut img = good.clone();
        let n = 1 + rng.next() as usize % 90;
        let from = table + n * 1024 + 56;
        img[from..from + 400].copy_from_slice(&rng.bytes(400));
        let _ = run(&img).map(|m| list(&m));
    }
}

// ------------------------------------------------------------ real images

#[cfg(target_os = "linux")]
mod real {
    use super::*;
    use std::collections::BTreeSet;
    use std::os::unix::fs::MetadataExt as _;
    use std::path::Path;
    use std::process::{Child, Command, Stdio};

    fn tool(name: &str) -> Option<std::path::PathBuf> {
        ["/usr/sbin", "/usr/bin", "/sbin", "/bin"].iter().map(|d| Path::new(d).join(name)).find(|p| p.is_file())
    }

    /// An image mounted by ntfs-3g as the user (FUSE, no root).
    struct Mounted {
        at: std::path::PathBuf,
        server: Child,
    }

    impl Mounted {
        fn new(image: &Path, at: &Path) -> Option<Mounted> {
            std::fs::create_dir_all(at).unwrap();
            let server = Command::new(tool("ntfs-3g")?)
                .args(["-o", "no_detach,compression"])
                .args([image, at])
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()
                .ok()?;
            let mut m = Mounted { at: at.to_path_buf(), server };
            let wanted = format!(" {} ", at.display());
            for _ in 0..200 {
                if std::fs::read_to_string("/proc/mounts").ok()?.contains(&wanted) {
                    return Some(m);
                }
                if m.server.try_wait().ok()?.is_some() {
                    return None;
                }
                std::thread::sleep(std::time::Duration::from_millis(25));
            }
            None
        }
    }

    impl Drop for Mounted {
        fn drop(&mut self) {
            let unmounted = tool("fusermount3")
                .or_else(|| tool("fusermount"))
                .is_some_and(|f| Command::new(f).arg("-u").arg(&self.at).status().is_ok_and(|s| s.success()));
            if !unmounted {
                let _ = self.server.kill();
            }
            let _ = self.server.wait();
        }
    }

    /// Makes the folder compressed: what is created in it is, too.
    fn compress(dir: &Path) -> bool {
        let path = std::ffi::CString::new(dir.as_os_str().as_encoded_bytes()).unwrap();
        let value = 0x800u32.to_be_bytes();
        // SAFETY: NUL-terminated strings and a buffer of the given length.
        unsafe {
            libc::setxattr(path.as_ptr(), c"system.ntfs_attrib_be".as_ptr(), value.as_ptr().cast(), value.len(), 0) == 0
        }
    }

    fn fill(at: &Path) {
        let dir = |p: &str| std::fs::create_dir_all(at.join(p)).unwrap();
        let file = |p: &str, len: usize| std::fs::write(at.join(p), vec![b'a'; len]).unwrap();
        dir("docs/deep/er/est");
        file("docs/empty", 0);
        file("docs/small", 100);
        file("docs/deep/er/est/big", 3 << 20);
        dir("$mine");
        file("$mine/Ünïcode имя 名前", 5);
        // Enough names to push the attribute list out of the record.
        dir("links/sub");
        file("links/target", 1234);
        for i in 0..400 {
            let folder = if i % 2 == 0 { "links" } else { "links/sub" };
            std::fs::hard_link(at.join("links/target"), at.join(format!("{folder}/another-rather-long-name-{i:04}")))
                .unwrap();
        }
        std::fs::File::create(at.join("docs/sparse")).unwrap().set_len(50 << 20).unwrap();
        dir("packed");
        assert!(compress(&at.join("packed")), "compression");
        file("packed/zeros", 1 << 20);
        // Records given back and taken again.
        dir("churn");
        for i in 0..300 {
            file(&format!("churn/old-{i:03}"), 10);
        }
        for i in 0..300 {
            std::fs::remove_file(at.join(format!("churn/old-{i:03}"))).unwrap();
        }
        dir("churn/again");
        for i in 0..150 {
            file(&format!("churn/again/new-{i:03}"), 700 + i);
        }
    }

    /// What the file system itself says.
    fn oracle(at: &Path, dir: &Path, out: &mut BTreeSet<(String, bool, u64, u32)>) {
        for e in std::fs::read_dir(dir).unwrap() {
            let e = e.unwrap();
            let m = e.metadata().unwrap();
            let name = e.path().strip_prefix(at).unwrap().to_string_lossy().into_owned();
            out.insert((name, m.is_dir(), if m.is_dir() { 0 } else { m.size() }, m.mtime() as u32));
            if m.is_dir() {
                oracle(at, &e.path(), out);
            }
        }
    }

    fn compare(sector: &str, cluster: &str) {
        let tmp = tempfile::tempdir().unwrap();
        let (image, at) = (tmp.path().join("ntfs.img"), tmp.path().join("mnt"));
        std::fs::File::create(&image).unwrap().set_len(128 << 20).unwrap();
        let made = tool("mkntfs").is_some_and(|mk| {
            Command::new(mk)
                .args(["-F", "-Q", "-q", "-s", sector, "-c", cluster])
                .arg(&image)
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status()
                .is_ok_and(|s| s.success())
        });
        let Some(mounted) = made.then(|| Mounted::new(&image, &at)).flatten() else {
            println!("skipped: no mkntfs, or ntfs-3g cannot mount here");
            return;
        };
        fill(&at);
        let mut wanted = BTreeSet::new();
        oracle(&at, &at, &mut wanted);
        drop(mounted);

        let mft = scan(&mut std::fs::File::open(&image).unwrap()).unwrap();
        let found: BTreeSet<_> = list(&mft)
            .into_iter()
            .map(|(path, is_dir, meta)| {
                let (size, mtime) = meta.unwrap_or_else(|| panic!("no size of {path}"));
                (path, is_dir, size, mtime)
            })
            .collect();
        let missing: Vec<_> = wanted.difference(&found).take(10).collect();
        let extra: Vec<_> = found.difference(&wanted).take(10).collect();
        assert!(missing.is_empty() && extra.is_empty(), "missing {missing:?}\nextra {extra:?}");
        assert!(wanted.len() > 550, "{}", wanted.len());
        assert_eq!((mft.stats().damaged, mft.stats().orphans), (0, 0));
    }

    #[test]
    fn a_real_image_matches_the_file_system() {
        compare("512", "4096");
    }

    #[test]
    fn a_real_image_with_4k_records_matches_the_file_system() {
        compare("4096", "4096");
    }
}

// ----------------------------------------------------------------- bench

#[test]
#[ignore = "bench: scripts/bench.sh"]
fn bench_ntfs_scan() {
    let n: usize = std::env::var("FOLDERFOX_BENCH_ENTRIES").ok().and_then(|n| n.parse().ok()).unwrap_or(1_000_000);
    let mut s = Synth::new(1024);
    let mut rng = bench::Rng::new(3);
    let mut folder = root();
    for i in 30..30 + n {
        if i % 20 == 0 {
            s.dir(i, root(), &format!("folder-{i}"));
            folder = reference(i as u64, 1);
        } else {
            s.file(i, folder, &format!("file-{:016x}.dat", rng.next()), 0);
        }
    }
    let img = s.image(1);
    let bytes = (s.recs.len() * 1024) as u64;
    bench::measure(&format!("ntfs_scan_{n}"), 5, Some(bytes), || run(&img).unwrap());
    let mft = run(&img).unwrap();
    bench::measure(&format!("ntfs_list_{n}"), 5, None, || {
        let mut count = 0usize;
        mft.for_each("/v/", 0, |_, _, _, _, _| {
            count += 1;
            Some(0)
        });
        assert_eq!(count, n);
    });
}

/// A small scanned volume for the tests of the index: folders `d` (one file
/// of 10 bytes) and `skipped`, and a file of unknown size.
pub(crate) fn sample() -> Mft {
    let mut s = Synth::new(1024);
    s.dir(30, root(), "d");
    s.file(31, reference(30, 1), "a", 10);
    s.dir(32, root(), "skipped");
    s.file(33, reference(32, 1), "x", 1);
    s.put(34, 1, 1, 0, vec![info(500), file_name(root(), "nodata", 1)]);
    run(&s.image(1)).unwrap()
}
