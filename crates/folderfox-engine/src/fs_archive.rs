//! Archives (zip, 7z, rar, iso, tar, compressed streams) browsed as folders.

use crate::i18n::{tr, trf};
use super::Entry;
use folderfox_archive::streams::Comp;
use folderfox_archive::{ArchiveError, NoObserver, Observer};
use std::collections::{BTreeSet, HashMap};
use std::io;
use std::path::{Component, Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime};

/// Name suffixes of compressed streams; `true` = a tar inside. Tar suffixes
/// come before the bare ones they end with (`.tar.gz` before `.gz`).
const STREAMS: &[(&str, Comp, bool)] = &[
    (".tar.gz", Comp::Gz, true),
    (".tgz", Comp::Gz, true),
    (".tar.zst", Comp::Zst, true),
    (".tzst", Comp::Zst, true),
    (".tar.xz", Comp::Xz, true),
    (".txz", Comp::Xz, true),
    (".tar.bz2", Comp::Bz2, true),
    (".tbz2", Comp::Bz2, true),
    (".tbz", Comp::Bz2, true),
    (".tar", Comp::Plain, true),
    (".gz", Comp::Gz, false),
    (".zst", Comp::Zst, false),
    (".xz", Comp::Xz, false),
    (".bz2", Comp::Bz2, false),
];

fn stream_of(lower: &str) -> Option<(&'static str, Comp, bool)> {
    STREAMS.iter().find(|(suffix, _, _)| lower.ends_with(suffix)).copied()
}

pub fn is_archive_name(lower: &str) -> bool {
    lower.ends_with(".zip")
        || lower.ends_with(".7z")
        || lower.ends_with(".rar")
        || lower.ends_with(".iso")
        || lower.ends_with(".udf")
        || is_split_name(lower)
        || stream_of(lower).is_some()
}

/// The first part of a split archive; the others are found from it.
fn is_split_name(lower: &str) -> bool {
    lower.ends_with(".7z.001") || lower.ends_with(".zip.001")
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Kind {
    Zip,
    SevenZ,
    Rar,
    Iso,
    Tar(Comp),
    /// One compressed file that is not a tar.
    Single(Comp),
}

/// A decoder over the file, streaming (memory stays bounded).
fn open_stream(arc: &Path, comp: Comp) -> Result<Box<dyn io::Read>, String> {
    folderfox_archive::streams::open_stream(arc, comp)
}

/// True when the first block of the stream is a tar header (`ustar` magic).
fn holds_tar(arc: &Path, comp: Comp) -> bool {
    let Ok(mut r) = open_stream(arc, comp) else { return false };
    let mut head = [0u8; 512];
    let mut got = 0;
    while got < head.len() {
        match io::Read::read(&mut r, &mut head[got..]) {
            Ok(0) | Err(_) => break,
            Ok(n) => got += n,
        }
    }
    got == head.len() && &head[257..262] == b"ustar"
}

// Some producers use .tar.gz even when compression was disabled.
// Validate the checksum too, including for old tar headers without ustar.
fn plain_tar_header(path: &Path) -> bool {
    if !path.is_file() { return false; }
    use std::io::Read as _;
    let Ok(mut file) = std::fs::File::open(path) else { return false };
    let mut block = [0u8; 512];
    if file.read_exact(&mut block).is_err() || block.starts_with(&[0x1f, 0x8b]) {
        return false;
    }
    if block == [0; 512] {
        return file.read_exact(&mut block).is_ok() && block == [0; 512];
    }
    let Ok(field) = std::str::from_utf8(&block[148..156]) else { return false };
    let Ok(expected) = u32::from_str_radix(field.trim_matches([' ', '\0']), 8) else { return false };
    block[148..156].fill(b' ');
    block[0] != 0 && block.iter().map(|&b| u32::from(b)).sum::<u32>() == expected
}

fn kind_of(arc: &Path) -> Kind {
    let lower = arc.to_string_lossy().to_lowercase();
    let lower = if is_split_name(&lower) { lower.trim_end_matches(".001") } else { lower.as_str() };
    if lower.ends_with(".zip") {
        Kind::Zip
    } else if lower.ends_with(".7z") {
        Kind::SevenZ
    } else if lower.ends_with(".rar") {
        Kind::Rar
    } else if lower.ends_with(".iso") || lower.ends_with(".udf") {
        Kind::Iso
    } else {
        match stream_of(lower) {
            Some((_, Comp::Gz, true)) if plain_tar_header(arc) => Kind::Tar(Comp::Plain),
            Some((_, comp, true)) => Kind::Tar(comp),
            Some((_, comp, false)) if holds_tar(arc, comp) => Kind::Tar(comp),
            Some((_, comp, false)) => Kind::Single(comp),
            None => Kind::Tar(Comp::Plain),
        }
    }
}

/// Name of the one file inside a single-file compressed stream: the
/// archive's name without its suffix.
fn single_name(arc: &Path) -> String {
    let name = arc.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    let cut = stream_of(&name.to_lowercase()).map_or(0, |(suffix, _, _)| suffix.len());
    let stem = &name[..name.len() - cut];
    if stem.is_empty() { "data".to_string() } else { stem.to_string() }
}

/// Unpacked size of a single-file stream when it is cheap to know, else 0.
fn single_size(arc: &Path, comp: Comp) -> u64 {
    use io::{Read as _, Seek as _};
    let Ok(mut file) = std::fs::File::open(arc) else { return 0 };
    let len = file.metadata().map(|m| m.len()).unwrap_or(0);
    match comp {
        // The trailer holds the size modulo 2^32: right below ~4 GiB, which a
        // file this small cannot exceed.
        Comp::Gz if (4..4 * 1024 * 1024).contains(&len) => {
            let mut tail = [0u8; 4];
            if file.seek(io::SeekFrom::End(-4)).is_ok() && file.read_exact(&mut tail).is_ok() {
                u64::from(u32::from_le_bytes(tail))
            } else {
                0
            }
        }
        Comp::Xz => folderfox_archive::streams::xz_uncompressed_size(file),
        _ => 0,
    }
}

#[derive(Clone)]
struct Item {
    /// "a/b/c", '/'-separated, no leading or trailing slash.
    path: String,
    is_dir: bool,
    size: u64,
    modified: Option<SystemTime>,
    encrypted: bool,
    /// Compressed byte size when the archive format reports it (zip, streams).
    compressed: Option<u64>,
}

type Index = Arc<Vec<Item>>;
type CacheEntry = (PathBuf, Option<SystemTime>, u64, Index);

/// Indexes of recently opened archives, by path, mtime and byte length.
static CACHE: Mutex<Vec<CacheEntry>> = Mutex::new(Vec::new());
/// At most this many archive indexes are kept.
const CACHE_MAX_ARCHIVES: usize = 8;
/// And at most this many entries across all cached indexes, so a huge ISO or
/// ZIP cannot keep hundreds of megabytes alive.
const CACHE_MAX_ENTRIES: usize = 250_000;

fn cache_push_bounded(
    cache: &mut Vec<CacheEntry>,
    entry: CacheEntry,
    max_archives: usize,
    max_entries: usize,
) {
    cache.retain(|(p, _, _, _)| p != &entry.0);
    cache.push(entry);
    loop {
        let entries = cache.iter().fold(0usize, |n, (_, _, _, idx)| n.saturating_add(idx.len()));
        if cache.len() <= max_archives && entries <= max_entries {
            break;
        }
        // Always keep at least the most recently opened archive so browsing or
        // extracting a >250k-entry archive does not re-index it on every step.
        if cache.len() <= 1 {
            break;
        }
        cache.remove(0);
    }
}
static TMP_SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// (archive file, path inside it) when `path` is an archive or inside one.
pub fn split(path: &Path) -> Option<(PathBuf, String)> {
    for anc in path.ancestors() {
        let name = anc.file_name()?.to_string_lossy().to_lowercase();
        if is_archive_name(&name) && anc.is_file() {
            let inner: Vec<String> = path
                .strip_prefix(anc)
                .ok()?
                .components()
                .map(|c| c.as_os_str().to_string_lossy().into_owned())
                .collect();
            return Some((anc.to_path_buf(), inner.join("/")));
        }
    }
    None
}

/// True when `path` is strictly inside an archive (not the archive file).
pub fn is_inside(path: &Path) -> bool {
    split(path).is_some_and(|(_, inner)| !inner.is_empty())
}

fn clean(p: &str) -> String {
    p.replace('\\', "/").trim_start_matches("./").trim_matches('/').to_string()
}

pub use folderfox_core::util::single_line_name;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SkipReason {
    Symlink,
    TooDeep,
    Unreadable,
    Special,
    Rejected,
}

/// Counts entries skipped by packing or extraction so an operation can fail
/// explicitly instead of reporting success after silently losing items.
#[derive(Default)]
struct SkipCounts {
    symlinks: std::cell::Cell<usize>,
    too_deep: std::cell::Cell<usize>,
    unreadable: std::cell::Cell<usize>,
    special: std::cell::Cell<usize>,
    rejected: std::cell::Cell<usize>,
}

impl SkipCounts {
    fn note(&self, reason: SkipReason) {
        let cell = match reason {
            SkipReason::Symlink => &self.symlinks,
            SkipReason::TooDeep => &self.too_deep,
            SkipReason::Unreadable => &self.unreadable,
            SkipReason::Special => &self.special,
            SkipReason::Rejected => &self.rejected,
        };
        cell.set(cell.get() + 1);
    }

    fn total(&self) -> usize {
        self.symlinks.get()
            + self.too_deep.get()
            + self.unreadable.get()
            + self.special.get()
            + self.rejected.get()
    }

    fn reasons(&self) -> String {
        let parts: Vec<(usize, &str)> = [
            (self.symlinks.get(), tr("символические ссылки")),
            (self.too_deep.get(), tr("слишком глубокая вложенность")),
            (self.unreadable.get(), tr("нечитаемые элементы")),
            (self.special.get(), tr("специальные файлы")),
            (self.rejected.get(), tr("недопустимые имена")),
        ]
        .into_iter()
        .filter(|(n, _)| *n > 0)
        .map(|(n, label)| (n, label))
        .collect();
        parts
            .into_iter()
            .map(|(n, label)| format!("{label}: {n}"))
            .collect::<Vec<_>>()
            .join(", ")
    }

    fn pack_error(&self, planned_count: usize) -> Option<String> {
        // Symlinks inside folders (e.g. node_modules/.bin, .venv) are safely
        // skipped without following so archiving a project folder still works,
        // unless nothing at all could be packed.
        let hard = self.too_deep.get() + self.unreadable.get() + self.special.get() + self.rejected.get();
        let total = if hard > 0 || planned_count == 0 {
            self.total()
        } else {
            0
        };
        (total > 0).then(|| {
            trf(
                "Не удалось добавить в архив; пропущено элементов: {} ({})",
                &[&total, &self.reasons()],
            )
        })
    }

    fn unpack_error(&self) -> Option<String> {
        let total = self.total();
        (total > 0).then(|| {
            trf(
                "Не удалось распаковать архив; пропущено элементов: {} ({})",
                &[&total, &self.reasons()],
            )
        })
    }
}

/// Why an archive path cannot be safely extracted (or packed under that name).
fn unsafe_reason(s: &str) -> Option<SkipReason> {
    if s.is_empty() || s.contains('\0') {
        return Some(SkipReason::Rejected);
    }
    let rel = Path::new(s);
    let mut depth = 0usize;
    for c in rel.components() {
        let Component::Normal(os) = c else {
            return Some(SkipReason::Rejected);
        };
        let Some(seg) = os.to_str() else {
            return Some(SkipReason::Rejected);
        };
        if !folderfox_archive::is_safe_component(seg) {
            return Some(SkipReason::Rejected);
        }
        depth += 1;
        if depth > folderfox_archive::MAX_ARCHIVE_DEPTH {
            return Some(SkipReason::TooDeep);
        }
    }
    (depth == 0).then_some(SkipReason::Rejected)
}

fn safe_archive_rel(s: &str) -> Option<&Path> {
    unsafe_reason(s).is_none().then(|| Path::new(s))
}

fn index(arc: &Path) -> Result<Index, String> {
    let meta = std::fs::metadata(arc).ok();
    let mtime = meta.as_ref().and_then(|m| m.modified().ok());
    let arc_len = meta.as_ref().map_or(0, |m| m.len());
    if let Some((_, _, _, idx)) = CACHE
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .iter()
        .find(|(p, m, l, _)| p == arc && *m == mtime && *l == arc_len)
    {
        return Ok(idx.clone());
    }
    // A cache miss reads the archive's listing.
    let mut span = folderfox_core::perf::span("archive.list");
    span.outcome("error");
    span.bytes(arc_len);
    let mut items = match kind_of(arc) {
        Kind::Zip => read_zip(arc)?,
        Kind::SevenZ => read_7z(arc)?,
        Kind::Rar => folderfox_archive::rar::list(arc, None)
            .map_err(archive_err_plain)?
            .into_iter()
            .map(|i| Item { path: i.path, is_dir: i.is_dir, size: i.size, modified: i.modified, encrypted: i.encrypted, compressed: None })
            .collect(),
        Kind::Iso => folderfox_archive::iso::list(arc)
            .map_err(archive_err_plain)?
            .into_iter()
            .map(|i| Item { path: i.path, is_dir: i.is_dir, size: i.size, modified: i.modified, encrypted: false, compressed: None })
            .collect(),
        Kind::Tar(comp) => read_tar(arc, comp)?,
        Kind::Single(comp) => vec![Item {
            path: single_name(arc),
            is_dir: false,
            size: single_size(arc, comp),
            modified: mtime,
            encrypted: false,
            compressed: (arc_len > 0).then_some(arc_len),
        }],
    };
    for it in &mut items {
        it.path = clean(&it.path);
    }
    items.retain(|it| safe_archive_rel(&it.path).is_some());
    // Folders are often implied by the files in them.
    let mut dirs: BTreeSet<String> = items.iter().filter(|i| i.is_dir).map(|i| i.path.clone()).collect();
    let mut implied = Vec::new();
    for it in &items {
        let mut p = it.path.as_str();
        while let Some(i) = p.rfind('/') {
            p = &p[..i];
            if dirs.insert(p.to_string()) {
                implied.push(Item { path: p.to_string(), is_dir: true, size: 0, modified: None, encrypted: false, compressed: None });
            }
        }
    }
    items.extend(implied);
    span.items(items.len() as u64);
    span.outcome("ok");
    drop(span);
    let idx = Arc::new(items);
    let mut cache = CACHE.lock().unwrap_or_else(|e| e.into_inner());
    cache_push_bounded(
        &mut cache,
        (arc.to_path_buf(), mtime, arc_len, idx.clone()),
        CACHE_MAX_ARCHIVES,
        CACHE_MAX_ENTRIES,
    );
    Ok(idx)
}

fn read_zip(arc: &Path) -> Result<Vec<Item>, String> {
    folderfox_archive::zip_arc::list(arc).map(|items| {
        items
            .into_iter()
            .map(|f| Item {
                path: f.path,
                is_dir: f.is_dir,
                size: f.size,
                modified: f.modified,
                encrypted: f.encrypted,
                compressed: f.compressed_size.filter(|_| !f.is_dir),
            })
            .collect()
    })
}

fn read_7z(arc: &Path) -> Result<Vec<Item>, String> {
    let items = folderfox_archive::sevenz::list(arc).map_err(archive_err_plain)?;
    Ok(items
        .into_iter()
        .map(|f| Item { path: f.path, is_dir: f.is_dir, size: f.size, modified: f.modified, encrypted: f.encrypted, compressed: None })
        .collect())
}

fn read_tar(arc: &Path, comp: Comp) -> Result<Vec<Item>, String> {
    folderfox_archive::tar_arc::list(arc, comp).map(|items| {
        items
            .into_iter()
            .map(|f| Item { path: f.path, is_dir: f.is_dir, size: f.size, modified: f.modified, encrypted: false, compressed: None })
            .collect()
    })
}

/// What an archive holds, for the preview: totals of files, folders and
/// unpacked bytes.
pub struct Overview {
    pub files: u64,
    pub dirs: u64,
    pub bytes: u64,
}

pub fn overview(arc: &Path) -> io::Result<Overview> {
    let idx = index(arc).map_err(io::Error::other)?;
    let (mut files, mut dirs, mut bytes) = (0u64, 0u64, 0u64);
    for it in idx.iter() {
        if it.is_dir {
            dirs += 1;
        } else {
            files += 1;
            bytes = bytes.saturating_add(it.size);
        }
    }
    Ok(Overview { files, dirs, bytes })
}

/// Children of `inner` inside the archive.
pub fn list(arc: &Path, inner: &str) -> io::Result<Vec<Entry>> {
    let idx = index(arc).map_err(io::Error::other)?;
    let inner = clean(inner);
    let prefix = if inner.is_empty() { String::new() } else { format!("{inner}/") };
    let mut seen = HashMap::new();
    for it in idx.iter() {
        let Some(rest) = it.path.strip_prefix(&prefix) else { continue };
        if rest.is_empty() || rest.contains('/') {
            continue;
        }
        seen.entry(rest.to_string()).or_insert_with(|| {
            let mut entry =
                Entry::new(rest.to_string(), it.is_dir, rest.starts_with('.'), if it.is_dir { 0 } else { it.size }, it.modified);
            entry.encrypted = it.encrypted;
            if !it.is_dir {
                entry.set_compressed_size(it.compressed);
            }
            entry
        });
    }
    Ok(seen.into_values().collect())
}

/// True when `path` is an existing archive file that files can be dropped onto
/// to add them (zip, 7z or tar).
#[cfg(test)]
pub fn accepts_file_drop(path: &Path) -> bool {
    if !path.is_file() {
        return false;
    }
    let lower = path.file_name().map(|n| n.to_string_lossy().to_lowercase()).unwrap_or_default();
    writable_name(&lower) && !is_inside(path) && writable(path)
}

/// Adds `sources` (files or folders on disk) into the folder `inner_dir`
/// of the archive. Names already taken get " (копия)". The archive is
/// written to a copy that replaces it only when complete. (Jobs use
/// `add_observed`; this is kept for tests.)
#[cfg(test)]
pub fn add(arc: &Path, inner_dir: &str, sources: &[PathBuf]) -> Result<(), String> {
    add_observed(arc, inner_dir, sources, &NoObserver).map(|_| ())
}

/// `add` that reports the bytes and files written to `obs` (see
/// `tree_totals` for the expected totals) and stops with
/// `folderfox_archive::CANCELLED` when it asks to; the archive stays untouched then.
/// Returns the top-level inner paths that were added (free names included).
/// Canonical key for archive history stamps (follows symlinks like `add_with` / `rewrite`).
pub(crate) fn canonical_archive_key(arc: &Path) -> PathBuf {
    resolve_archive(arc)
}

#[cfg(test)]
pub fn add_observed(
    arc: &Path,
    inner_dir: &str,
    sources: &[PathBuf],
    obs: &dyn Observer,
) -> Result<Vec<String>, String> {
    add_with(arc, inner_dir, sources, Level::Normal, None, obs, None)
}

/// Like [`add_observed`], capturing the pre-write archive stamp and recording the
/// resulting `ArchiveAdd` history entry while still holding the per-archive lock
/// so a concurrent Undo in another window can never race with this add.
#[cfg(test)]
pub fn add_observed_and_record(
    window_id: u64,
    arc: &Path,
    inner_dir: &str,
    sources: &[PathBuf],
    obs: &dyn Observer,
) -> Result<Vec<String>, String> {
    let items: Vec<(PathBuf, String)> = sources
        .iter()
        .map(|s| {
            let name = s.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
            (s.clone(), name)
        })
        .collect();
    add_observed_with_names_and_record(window_id, arc, inner_dir, &items, &[], obs)
}

/// Adds explicit `(source path, target name in inner_dir)` pairs, removing any
/// existing files listed in `replaces`. Directory collisions keep both entries.
pub fn add_observed_with_names_and_record(
    window_id: u64,
    arc: &Path,
    inner_dir: &str,
    items: &[(PathBuf, String)],
    replaces: &[String],
    obs: &dyn Observer,
) -> Result<Vec<String>, String> {
    add_with_named(arc, inner_dir, items, replaces, Level::Normal, None, obs, Some(window_id))
}

// Ignored benchmarks, see docs/DEVELOPING.md.
#[cfg(test)]
#[path = "fs_archive_bench.rs"]
mod bench;

#[path = "fs_archive_extract.rs"]
mod extract;
#[path = "fs_archive_write.rs"]
mod write;
#[path = "fs_archive_rewrite.rs"]
mod rewrite;
#[path = "fs_archive_create.rs"]
mod create;
#[cfg(test)]
#[path = "fs_archive_tests.rs"]
mod tests;
#[cfg(test)]
#[path = "fs_archive_rewrite_tests.rs"]
mod rewrite_tests;
pub use extract::{
    ExtractConflict, MAX_EXTRACT_BYTES, declared_totals, extract,
    extract_all_interactive, extract_limited, extract_observed,
    inner_totals, is_password_error, many_tops, rewritable, stem, writable, writable_name,
};
pub use write::{Level, tree_totals};
pub use rewrite::{remove_observed, remove_totals, rename_inner_for_window};
pub(crate) use rewrite::{remove_observed_checked, rename_inner_no_record};
#[cfg(test)]
pub use rewrite::rename_inner;
pub use create::{Packing, create_with, creatable, rar_binary, supports_password};
#[cfg(test)]
pub use create::create;
use create::*;
use extract::*;
use rewrite::*;
use write::*;
