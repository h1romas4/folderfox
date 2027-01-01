//! Streaming cryptographic and integrity hashes (SHA-256, SHA-384, SHA-512,
//! MD5, CRC32) for Properties checksums and the Duplicate File Finder.

use std::io::{Read as _, Seek as _, SeekFrom};
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::SyncSender;

use md5::Digest as _;
use sha2::{Sha256 as CrateSha256, Sha384, Sha512};

/// All checksums computed in a single streaming pass.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FileHashes {
    pub md5: String,
    pub sha256: String,
    pub sha384: String,
    pub sha512: String,
    pub crc32: String,
    pub bytes: u64,
}

/// Streaming SHA-256 backed by `sha2` (uses hardware SHA-NI/ARMv8 accel when available).
pub struct Sha256(CrateSha256);

impl Sha256 {
    pub fn new() -> Self {
        Self(CrateSha256::new())
    }

    pub fn update(&mut self, data: &[u8]) {
        self.0.update(data);
    }

    pub fn finalize(self) -> [u8; 32] {
        self.0.finalize().into()
    }
}

impl Default for Sha256 {
    fn default() -> Self {
        Self::new()
    }
}

/// IEEE 802.3 CRC32, using the CPU's carry-less multiply where it has one.
pub struct Crc32(crc32fast::Hasher);

impl Crc32 {
    pub fn new() -> Self {
        Self(crc32fast::Hasher::new())
    }

    pub fn update(&mut self, data: &[u8]) {
        self.0.update(data);
    }

    pub fn finalize(self) -> u32 {
        self.0.finalize()
    }
}

impl Default for Crc32 {
    fn default() -> Self {
        Self::new()
    }
}

fn hex_lower(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 2);
    for &b in bytes {
        use std::fmt::Write as _;
        let _ = write!(out, "{b:02x}");
    }
    out
}

fn open_local(path: &Path) -> Result<std::fs::File, String> {
    #[cfg(windows)]
    if crate::cloud_attr::is_placeholder_path(path) {
        return Err(crate::i18n::tr("Файл хранится только в облаке: сначала загрузите его на диск").to_string());
    }
    std::fs::File::open(path).map_err(|e| e.to_string())
}

/// Computes MD5, SHA-256, SHA-384, SHA-512 and CRC32 for `path` in one streaming pass.
pub fn compute_file_hashes(path: &Path, cancel: &AtomicBool, progress: &AtomicU64) -> Result<FileHashes, String> {
    let mut span = crate::perf::span("hash.all");
    let result = hash_all(path, cancel, progress);
    span.result(&result);
    if cancel.load(Ordering::Relaxed) {
        span.outcome("cancelled");
    }
    span.items(1);
    span.bytes(progress.load(Ordering::Relaxed));
    result
}

/// Size from which each digest gets its own thread; below it starting them
/// costs more than it saves.
const PARALLEL_FROM: u64 = 1 << 20;
const CHUNK: usize = 256 * 1024;

fn hash_all(path: &Path, cancel: &AtomicBool, progress: &AtomicU64) -> Result<FileHashes, String> {
    let file = open_local(path)?;
    let len = file.metadata().map_err(|e| e.to_string())?.len();
    // Size first: asking for the core count reads cgroup files on Linux.
    if len >= PARALLEL_FROM && std::thread::available_parallelism().is_ok_and(|n| n.get() > 1) {
        hash_parallel(file, cancel, progress)
    } else {
        hash_serial(file, cancel, progress)
    }
}

/// Reads `file` to its end, handing each chunk to `sink`; returns the length.
fn read_chunks(
    mut file: std::fs::File,
    cancel: &AtomicBool,
    progress: &AtomicU64,
    mut sink: impl FnMut(&[u8]),
) -> Result<u64, String> {
    let mut buf = vec![0u8; CHUNK];
    let mut total = 0u64;
    loop {
        if cancel.load(Ordering::Relaxed) {
            return Err("отменено".into());
        }
        let n = file.read(&mut buf).map_err(|e| e.to_string())?;
        if n == 0 {
            return Ok(total);
        }
        sink(&buf[..n]);
        total += n as u64;
        progress.store(total, Ordering::Relaxed);
    }
}

fn hash_serial(file: std::fs::File, cancel: &AtomicBool, progress: &AtomicU64) -> Result<FileHashes, String> {
    let mut md5 = md5::Md5::new();
    let mut sha = Sha256::new();
    let mut sha384 = Sha384::new();
    let mut sha512 = Sha512::new();
    let mut crc = Crc32::new();
    let bytes = read_chunks(file, cancel, progress, |chunk| {
        md5.update(chunk);
        sha.update(chunk);
        sha384.update(chunk);
        sha512.update(chunk);
        crc.update(chunk);
    })?;
    Ok(FileHashes {
        md5: hex_lower(&md5.finalize()),
        sha256: hex_lower(&sha.finalize()),
        sha384: hex_lower(sha384.finalize().as_slice()),
        sha512: hex_lower(sha512.finalize().as_slice()),
        crc32: format!("{:08x}", crc.finalize()),
        bytes,
    })
}

/// Starts a thread feeding the chunks it receives into one digest.
fn digest_thread<'scope, H: Send + 'scope>(
    scope: &'scope std::thread::Scope<'scope, '_>,
    mut hasher: H,
    update: fn(&mut H, &[u8]),
) -> (SyncSender<Arc<[u8]>>, std::thread::ScopedJoinHandle<'scope, H>) {
    // Two chunks of slack, so the slowest digest paces the reader.
    let (tx, rx) = std::sync::mpsc::sync_channel::<Arc<[u8]>>(2);
    let handle = scope.spawn(move || {
        for chunk in rx {
            update(&mut hasher, &chunk);
        }
        hasher
    });
    (tx, handle)
}

fn hash_parallel(file: std::fs::File, cancel: &AtomicBool, progress: &AtomicU64) -> Result<FileHashes, String> {
    fn joined<T>(handle: std::thread::ScopedJoinHandle<'_, T>) -> T {
        handle.join().unwrap_or_else(|panic| std::panic::resume_unwind(panic))
    }
    std::thread::scope(|scope| {
        let (md5_tx, md5) = digest_thread(scope, md5::Md5::new(), |h, d| h.update(d));
        let (sha_tx, sha) = digest_thread(scope, Sha256::new(), Sha256::update);
        let (sha384_tx, sha384) = digest_thread(scope, Sha384::new(), |h, d| h.update(d));
        let (sha512_tx, sha512) = digest_thread(scope, Sha512::new(), |h, d| h.update(d));
        let senders = [md5_tx, sha_tx, sha384_tx, sha512_tx];
        // CRC32 is cheap enough to stay with the reader.
        let mut crc = Crc32::new();
        let read = read_chunks(file, cancel, progress, |chunk| {
            let shared: Arc<[u8]> = Arc::from(chunk);
            for tx in &senders {
                // A digest thread only stops early by panicking, which `joined` reports.
                let _ = tx.send(Arc::clone(&shared));
            }
            crc.update(chunk);
        });
        drop(senders);
        let (md5, sha, sha384, sha512) = (joined(md5), joined(sha), joined(sha384), joined(sha512));
        Ok(FileHashes {
            md5: hex_lower(&md5.finalize()),
            sha256: hex_lower(&sha.finalize()),
            sha384: hex_lower(sha384.finalize().as_slice()),
            sha512: hex_lower(sha512.finalize().as_slice()),
            crc32: format!("{:08x}", crc.finalize()),
            bytes: read?,
        })
    })
}

/// Streaming full-file SHA-256 digest (for exact duplicate comparison).
pub fn sha256_file(path: &Path, cancel: &AtomicBool) -> Result<[u8; 32], String> {
    let mut f = open_local(path)?;
    let mut sha = Sha256::new();
    let mut buf = [0u8; 64 * 1024];
    let mut span = crate::perf::span("hash.sha256");
    let mut total = 0u64;
    span.items(1);
    // Stands for an early return.
    span.outcome("stopped");
    loop {
        if cancel.load(Ordering::Relaxed) {
            return Err("отменено".into());
        }
        let n = f.read(&mut buf).map_err(|e| e.to_string())?;
        if n == 0 {
            break;
        }
        sha.update(&buf[..n]);
        total += n as u64;
        span.bytes(total);
    }
    span.outcome("ok");
    Ok(sha.finalize())
}

/// Streaming full-file BLAKE3 digest for duplicate search. Internal only: it is
/// never compared with a digest from outside, and it is several times faster
/// than SHA-256 on CPUs without SHA extensions.
pub fn blake3_file(path: &Path, cancel: &AtomicBool) -> Result<[u8; 32], String> {
    let mut f = open_local(path)?;
    let mut hasher = blake3::Hasher::new();
    let mut buf = [0u8; 64 * 1024];
    let mut span = crate::perf::span("hash.blake3");
    let mut total = 0u64;
    span.items(1);
    // Stands for an early return.
    span.outcome("stopped");
    loop {
        if cancel.load(Ordering::Relaxed) {
            return Err("отменено".into());
        }
        let n = f.read(&mut buf).map_err(|e| e.to_string())?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
        total += n as u64;
        span.bytes(total);
    }
    span.outcome("ok");
    Ok(*hasher.finalize().as_bytes())
}

/// Fast partial fingerprint: length + first 4 KiB + last 4 KiB hashed with SHA-256.
pub fn head_tail_hash(path: &Path, len: u64) -> Result<[u8; 32], String> {
    let mut f = open_local(path)?;
    let mut sha = Sha256::new();
    sha.update(&len.to_le_bytes());
    let mut buf = [0u8; 4096];
    let head = (len as usize).min(4096);
    f.read_exact(&mut buf[..head]).map_err(|e| e.to_string())?;
    sha.update(&buf[..head]);
    if len > 4096 {
        let tail_start = len - 4096;
        f.seek(SeekFrom::Start(tail_start)).map_err(|e| e.to_string())?;
        f.read_exact(&mut buf).map_err(|e| e.to_string())?;
        sha.update(&buf);
    }
    Ok(sha.finalize())
}

/// Matches a user-pasted hash string (trimmed, case-insensitive) against `hashes`.
pub fn match_hash(hashes: &FileHashes, input: &str) -> Option<&'static str> {
    let q = input.trim();
    if q.is_empty() {
        return None;
    }
    if q.eq_ignore_ascii_case(&hashes.sha512) {
        Some("SHA-512")
    } else if q.eq_ignore_ascii_case(&hashes.sha384) {
        Some("SHA-384")
    } else if q.eq_ignore_ascii_case(&hashes.sha256) {
        Some("SHA-256")
    } else if q.eq_ignore_ascii_case(&hashes.md5) {
        Some("MD5")
    } else if q.eq_ignore_ascii_case(&hashes.crc32) {
        Some("CRC32")
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sha256_hex(data: &[u8]) -> String {
        let mut s = Sha256::new();
        s.update(data);
        hex_lower(&s.finalize())
    }

    fn sha384_hex(data: &[u8]) -> String {
        let mut s = Sha384::new();
        s.update(data);
        hex_lower(s.finalize().as_slice())
    }

    fn sha512_hex(data: &[u8]) -> String {
        let mut s = Sha512::new();
        s.update(data);
        hex_lower(s.finalize().as_slice())
    }

    #[test]
    fn sha256_and_crc32_vectors() {
        assert_eq!(sha256_hex(b""), "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855");
        assert_eq!(sha256_hex(b"abc"), "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad");
        assert_eq!(
            sha256_hex(b"The quick brown fox jumps over the lazy dog"),
            "d7a8fbb307d7809469ca9abcb0082e4f8d5651e46d3cdb762d02d0bf37c9e592"
        );
        let mut crc = Crc32::new();
        crc.update(b"123456789");
        assert_eq!(crc.finalize(), 0xcbf43926);
    }

    #[test]
    fn sha384_and_sha512_vectors() {
        assert_eq!(
            sha384_hex(b""),
            "38b060a751ac96384cd9327eb1b1e36a21fdb71114be07434c0cc7bf63f6e1da274edebfe76f65fbd51ad2f14898b95b"
        );
        assert_eq!(
            sha384_hex(b"abc"),
            "cb00753f45a35e8bb5a03d699ac65007272c32ab0eded1631a8b605a43ff5bed8086072ba1e7cc2358baeca134c825a7"
        );
        assert_eq!(
            sha384_hex(b"The quick brown fox jumps over the lazy dog"),
            "ca737f1014a48f4c0b6dd43cb177b0afd9e5169367544c494011e3317dbf9a509cb1e5dc1e85a941bbee3d7f2afbc9b1"
        );
        assert_eq!(
            sha512_hex(b""),
            "cf83e1357eefb8bdf1542850d66d8007d620e4050b5715dc83f4a921d36ce9ce47d0d13c5d85f2b0ff8318d2877eec2f63b931bd47417a81a538327af927da3e"
        );
        assert_eq!(
            sha512_hex(b"abc"),
            "ddaf35a193617abacc417349ae20413112e6fa4e89a97ea20a9eeee64b55d39a2192992a274fc1a836ba3c23a3feebbd454d4423643ce80e2a9ac94fa54ca49f"
        );
        assert_eq!(
            sha512_hex(b"The quick brown fox jumps over the lazy dog"),
            "07e547d9586f6a73f73fbac0435ed76951218fb7d0c8d788a309d785436bbb642e93a252a954f23912547d1e8a3b5ed6e1bfd7097821233fa0538f3db854fee6"
        );
    }

    #[test]
    fn parallel_digests_equal_serial_ones() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("big.bin");
        // Not a whole number of chunks, so the last one is short.
        let data: Vec<u8> = (0..3 * CHUNK + 123).map(|i| (i * 31 + i / 997) as u8).collect();
        std::fs::write(&file, &data).unwrap();
        let cancel = AtomicBool::new(false);
        let open = || std::fs::File::open(&file).unwrap();
        let progress = AtomicU64::new(0);
        let parallel = hash_parallel(open(), &cancel, &progress).unwrap();
        assert_eq!(progress.load(Ordering::Relaxed), data.len() as u64);
        assert_eq!(parallel, hash_serial(open(), &cancel, &AtomicU64::new(0)).unwrap());
        cancel.store(true, Ordering::Relaxed);
        assert!(hash_parallel(open(), &cancel, &AtomicU64::new(0)).is_err());
    }

    #[test]
    fn file_hashes_and_match() {
        let dir = std::env::temp_dir().join(format!("folderfox-hash-test-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        let file = dir.join("sample.bin");
        std::fs::write(&file, b"The quick brown fox jumps over the lazy dog").unwrap();
        let cancel = AtomicBool::new(false);
        let progress = AtomicU64::new(0);
        let h = compute_file_hashes(&file, &cancel, &progress).unwrap();
        assert_eq!(h.bytes, 43);
        assert_eq!(h.sha256, "d7a8fbb307d7809469ca9abcb0082e4f8d5651e46d3cdb762d02d0bf37c9e592");
        assert_eq!(h.md5, "9e107d9d372bb6826bd81d3542a419d6");
        assert_eq!(
            h.sha384,
            "ca737f1014a48f4c0b6dd43cb177b0afd9e5169367544c494011e3317dbf9a509cb1e5dc1e85a941bbee3d7f2afbc9b1"
        );
        assert_eq!(
            h.sha512,
            "07e547d9586f6a73f73fbac0435ed76951218fb7d0c8d788a309d785436bbb642e93a252a954f23912547d1e8a3b5ed6e1bfd7097821233fa0538f3db854fee6"
        );
        assert_eq!(h.crc32, "414fa339");
        assert_eq!(match_hash(&h, " 9E107D9D372BB6826BD81D3542A419D6 "), Some("MD5"));
        assert_eq!(match_hash(&h, &h.sha256.to_uppercase()), Some("SHA-256"));
        assert_eq!(match_hash(&h, &h.sha384.to_uppercase()), Some("SHA-384"));
        assert_eq!(match_hash(&h, &format!("  {}  ", h.sha384.to_uppercase())), Some("SHA-384"));
        assert_eq!(match_hash(&h, &h.sha512.to_uppercase()), Some("SHA-512"));
        assert_eq!(match_hash(&h, &format!("\t{}\n", h.sha512.to_uppercase())), Some("SHA-512"));
        assert_eq!(match_hash(&h, &h.crc32), Some("CRC32"));
        assert_eq!(match_hash(&h, "deadbeef"), None);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
