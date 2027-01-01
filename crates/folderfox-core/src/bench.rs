//! Shared helper of the `bench_*` tests: warm-up, N samples, p50 / p95 / min,
//! one `BENCH` line per measurement, and temporary data that removes itself.
//! The page cache is warm: no number here is a cold-cache one.
//! Run them with `scripts/bench.sh`, see docs/DEVELOPING.md.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

/// Times `routine` `n` times after one warm-up round; `setup` is not timed.
/// `bytes` is what one round processes, for the MB/s column.
pub fn measure_with<S, R>(
    name: &str,
    n: usize,
    bytes: Option<u64>,
    mut setup: impl FnMut() -> S,
    mut routine: impl FnMut(S) -> R,
) {
    let mut samples = Vec::with_capacity(n);
    for round in 0..=n {
        let input = setup();
        let start = Instant::now();
        std::hint::black_box(routine(input));
        if round > 0 {
            samples.push(start.elapsed());
        }
    }
    report(name, samples, bytes);
}

pub fn measure<R>(name: &str, n: usize, bytes: Option<u64>, mut routine: impl FnMut() -> R) {
    measure_with(name, n, bytes, || (), |()| routine());
}

/// Prints the line of already taken samples.
pub fn report(name: &str, mut samples: Vec<Duration>, bytes: Option<u64>) {
    assert!(!samples.is_empty(), "{name}: no samples");
    samples.sort();
    let n = samples.len();
    // Nearest rank: with few samples p95 is the slowest one.
    let rank = |p: usize| samples[(n * p).div_ceil(100).clamp(1, n) - 1];
    let (p50, p95, min) = (rank(50), rank(95), samples[0]);
    let us = |d: Duration| d.as_secs_f64() * 1e6;
    let speed = bytes.map_or(String::new(), |b| format!(" mb_s={:.1}", b as f64 / 1e6 / p50.as_secs_f64()));
    println!("\nBENCH {name} p50_us={:.1} p95_us={:.1} min_us={:.1} n={n}{speed}", us(p50), us(p95), us(min));
}

/// A folder of generated data under FOLDERFOX_BENCH_DIR (else the temp
/// folder), removed on drop.
pub struct Dir(PathBuf);

impl Dir {
    pub fn new(tag: &str) -> Self {
        let base = std::env::var_os("FOLDERFOX_BENCH_DIR").map_or_else(std::env::temp_dir, PathBuf::from);
        Self::new_in(&base, tag)
    }

    pub fn new_in(base: &Path, tag: &str) -> Self {
        static SEQ: AtomicU64 = AtomicU64::new(0);
        let seq = SEQ.fetch_add(1, Ordering::Relaxed);
        let path = base.join(format!("folderfox-bench-{tag}-{}-{seq}", std::process::id()));
        let _ = std::fs::remove_dir_all(&path);
        std::fs::create_dir_all(&path).expect("bench folder");
        Self(path)
    }

    pub fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for Dir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// Small deterministic generator (xorshift64*), so runs use the same data.
pub struct Rng(u64);

impl Rng {
    pub fn new(seed: u64) -> Self {
        Self(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1)
    }

    #[allow(clippy::should_implement_trait)]
    pub fn next(&mut self) -> u64 {
        self.0 ^= self.0 >> 12;
        self.0 ^= self.0 << 25;
        self.0 ^= self.0 >> 27;
        self.0.wrapping_mul(0x2545_F491_4F6C_DD1D)
    }

    /// Incompressible bytes.
    pub fn bytes(&mut self, len: usize) -> Vec<u8> {
        let mut out = Vec::with_capacity(len + 8);
        while out.len() < len {
            out.extend_from_slice(&self.next().to_le_bytes());
        }
        out.truncate(len);
        out
    }

    /// Compressible text.
    pub fn text(&mut self, len: usize) -> Vec<u8> {
        const WORDS: [&str; 16] = [
            "folder", "file", "copy", "move", "the", "of", "archive", "preview", "search", "size", "name",
            "quick", "brown", "fox", "report", "2026",
        ];
        let mut out = Vec::with_capacity(len + 16);
        while out.len() < len {
            let r = self.next();
            out.extend_from_slice(WORDS[(r % 16) as usize].as_bytes());
            out.push(if r >> 60 == 0 { b'\n' } else { b' ' });
        }
        out.truncate(len);
        out
    }
}

/// 10 x 10 x 10 folders with 20 small text files each, and a 30-level chain;
/// returns the number of files and bytes.
pub fn text_tree(root: &Path) -> (usize, u64) {
    let mut rng = Rng::new(7);
    let (mut files, mut bytes) = (0usize, 0u64);
    let mut fill = |dir: &Path| {
        std::fs::create_dir_all(dir).unwrap();
        for i in 0..20 {
            let data = rng.text(1024);
            std::fs::write(dir.join(format!("note_{i:02}.txt")), &data).unwrap();
            files += 1;
            bytes += data.len() as u64;
        }
    };
    for a in 0..10 {
        for b in 0..10 {
            for c in 0..10 {
                fill(&root.join(format!("a{a}/b{b}/c{c}")));
            }
        }
    }
    let mut chain = root.join("chain");
    for level in 0..30 {
        chain.push(format!("l{level}"));
        fill(&chain);
    }
    (files, bytes)
}

/// Writes a file of `len` bytes made of 1 MiB blocks, text and random in turn.
pub fn big_file(path: &Path, len: u64) {
    use std::io::Write as _;
    let mut rng = Rng::new(len);
    let mut file = std::fs::File::create(path).expect("bench file");
    let mut left = len;
    let mut block = 0;
    while left > 0 {
        let n = left.min(1 << 20) as usize;
        let data = if block % 2 == 0 { rng.text(n) } else { rng.bytes(n) };
        file.write_all(&data).expect("bench file");
        left -= n as u64;
        block += 1;
    }
}

/// `count` files of `len` bytes in `dir`, text and random in turn; returns the
/// total bytes.
pub fn small_files(dir: &Path, count: usize, len: usize) -> u64 {
    std::fs::create_dir_all(dir).expect("bench folder");
    let mut rng = Rng::new(count as u64);
    for i in 0..count {
        let data = if i % 2 == 0 { rng.text(len) } else { rng.bytes(len) };
        std::fs::write(dir.join(format!("file_{i:06}.{}", if i % 2 == 0 { "txt" } else { "bin" })), data)
            .expect("bench file");
    }
    (count * len) as u64
}
