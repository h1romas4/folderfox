//! Reads the NTFS Master File Table from a byte source: every name of every
//! file (hard links included) with its size and date.
//!
//! It runs in the elevated `--mft-build` process on raw disk bytes, so nothing
//! read from the source is trusted: every access is bounds checked, every
//! allocation is bounded by what was actually read, and anything that would
//! leave the result incomplete is an error (the caller then falls back).
//!
//! Attribute lists are not followed: every extension record names its base
//! record, so one pass over the whole table finds everything.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::io::{Read, Seek, SeekFrom};

use crate::i18n::{tr, trf};

/// Record number of the root folder.
const ROOT: u32 = 5;
/// Records below this one (the root apart) are NTFS's own, as is everything
/// under them (`$Extend`).
const FIRST_USER: u32 = 24;
const UNKNOWN: u64 = u64::MAX;
/// 268 million records (256 GiB of table): more is taken for damage.
const MAX_RECORDS: u64 = 1 << 28;
const MAX_EXTENTS: usize = 1 << 17;
/// Longest path handed out, in bytes (Windows allows 32767 UTF-16 units).
const MAX_PATH: usize = 100_000;
const CHUNK: usize = 4 << 20;
/// Name surrogate bit of a reparse tag: symbolic links and junctions.
const SURROGATE: u32 = 0x2000_0000;

const SEEN: u8 = 1;
const DIR: u8 = 2;
const DATED: u8 = 4;

type Result<T> = std::result::Result<T, String>;

fn bytes<const N: usize>(b: &[u8], at: usize) -> Option<[u8; N]> {
    b.get(at..at.checked_add(N)?)?.try_into().ok()
}
fn u16_at(b: &[u8], at: usize) -> Option<u16> {
    bytes(b, at).map(u16::from_le_bytes)
}
fn u32_at(b: &[u8], at: usize) -> Option<u32> {
    bytes(b, at).map(u32::from_le_bytes)
}
fn u64_at(b: &[u8], at: usize) -> Option<u64> {
    bytes(b, at).map(u64::from_le_bytes)
}

struct Geometry {
    cluster: u64,
    record: usize,
    /// Size of the volume in bytes.
    volume: u64,
    /// Where the first record of the table is.
    mft: u64,
}

fn geometry(boot: &[u8]) -> Option<Geometry> {
    if boot.get(3..11)? != b"NTFS    " {
        return None;
    }
    let sector = u64::from(u16_at(boot, 11)?);
    if !(256..=4096).contains(&sector) || !sector.is_power_of_two() {
        return None;
    }
    let sectors = match *boot.get(13)? {
        n @ 1..=0x80 => u64::from(n),
        // Large clusters: a negative power of two.
        n @ 0xF0..=0xFF => 1u64 << (256 - u32::from(n)),
        _ => return None,
    };
    let cluster = sector.checked_mul(sectors).filter(|c| c.is_power_of_two() && *c <= 2 << 20)?;
    let record = match *boot.get(64)? as i8 {
        n @ 1.. => cluster.checked_mul(n as u64)?,
        n @ -16..=-9 => 1u64 << -i32::from(n),
        _ => return None,
    };
    if !(512..=65536).contains(&record) || !record.is_power_of_two() {
        return None;
    }
    let volume = u64_at(boot, 40)?.checked_mul(sector)?;
    let mft = u64_at(boot, 48)?.checked_mul(cluster)?;
    (mft < volume).then_some(Geometry { cluster, record: record as usize, volume, mft })
}

/// A run of the table on the volume, in bytes.
#[derive(Clone, Copy)]
struct Extent {
    start: u64,
    len: u64,
}

/// The run list of a non-resident attribute. Holes are refused: the table
/// has none.
fn decode_runs(mut runs: &[u8], geo: &Geometry) -> Option<Vec<Extent>> {
    let mut out = Vec::new();
    let mut lcn = 0i64;
    loop {
        let &head = runs.first()?;
        if head == 0 {
            return Some(out);
        }
        let (len_size, off_size) = (usize::from(head & 15), usize::from(head >> 4));
        if !(1..=8).contains(&len_size) || !(1..=8).contains(&off_size) || out.len() >= MAX_EXTENTS {
            return None;
        }
        let field = runs.get(1..1 + len_size + off_size)?;
        let (len, off) = field.split_at(len_size);
        let mut le = [0u8; 8];
        le[..len.len()].copy_from_slice(len);
        let len = u64::from_le_bytes(le);
        // The offset is signed, relative to the run before.
        let mut le = [if off.last()? & 0x80 != 0 { 0xFF } else { 0 }; 8];
        le[..off.len()].copy_from_slice(off);
        lcn = lcn.checked_add(i64::from_le_bytes(le))?;
        let start = u64::try_from(lcn).ok()?.checked_mul(geo.cluster)?;
        let bytes = len.checked_mul(geo.cluster)?;
        if bytes == 0 || start.checked_add(bytes)? > geo.volume {
            return None;
        }
        out.push(Extent { start, len: bytes });
        runs = runs.get(1 + len_size + off_size..)?;
    }
}

/// Puts back the last two bytes of every 512-byte stride, checking that all
/// strides were written together.
fn fixup(rec: &mut [u8]) -> Option<()> {
    let at = usize::from(u16_at(rec, 4)?);
    let count = usize::from(u16_at(rec, 6)?);
    if count != rec.len() / 512 + 1 || at < 42 || at + count * 2 > 510 {
        return None;
    }
    let check: [u8; 2] = bytes(rec, at)?;
    for i in 1..count {
        let end = i * 512 - 2;
        if bytes::<2>(rec, end)? != check {
            return None;
        }
        let real: [u8; 2] = bytes(rec, at + i * 2)?;
        rec.get_mut(end..end + 2)?.copy_from_slice(&real);
    }
    Some(())
}

#[derive(Clone, Copy)]
struct Node {
    seq: u16,
    flags: u8,
    mtime: u32,
    tag: u32,
    size: u64,
}

impl Default for Node {
    fn default() -> Self {
        Node { seq: 0, flags: 0, mtime: 0, tag: 0, size: UNKNOWN }
    }
}

/// One name of a file.
struct Link {
    node: u32,
    /// Sequence number of the file the name was found for.
    node_seq: u16,
    /// Folder reference: record number and sequence number.
    parent: u64,
    start: usize,
    len: u32,
    /// Not UTF-16, or with characters no path can hold: left out, as the
    /// folder walk does.
    unnameable: bool,
}

impl Link {
    fn parent_record(&self) -> u64 {
        self.parent & 0x0000_FFFF_FFFF_FFFF
    }
}

/// What a scan found, ready to be listed.
pub struct Mft {
    nodes: HashMap<u32, Node>,
    /// Sorted by parent record.
    links: Vec<Link>,
    names: String,
    stats: Stats,
}

#[derive(Clone, Copy, Debug, Default)]
pub struct Stats {
    /// Records that were in use but could not be read.
    pub damaged: u64,
    /// Names whose folder is missing or was reused.
    pub orphans: u64,
}

/// Size and date of an entry, `None` when they are not known.
pub type Meta = Option<(u64, u32)>;

impl Mft {
    fn name(&self, link: &Link) -> &str {
        self.names.get(link.start..link.start + link.len as usize).unwrap_or("")
    }

    fn children(&self, dir: u32) -> &[Link] {
        let dir = u64::from(dir);
        let from = self.links.partition_point(|l| l.parent_record() < dir);
        let to = self.links.partition_point(|l| l.parent_record() <= dir);
        self.links.get(from..to).unwrap_or(&[])
    }

    /// Whether `link` sits in the folder that is in record `dir` now.
    fn in_folder(&self, link: &Link, dir: u32) -> bool {
        self.nodes.get(&dir).is_some_and(|n| n.flags & DIR != 0 && n.seq == (link.parent >> 48) as u16)
    }

    fn entry(&self, node: u32) -> Option<(bool, Meta)> {
        let n = self.nodes.get(&node)?;
        let link = n.tag & SURROGATE != 0;
        let is_dir = n.flags & DIR != 0 && !link;
        // As the folder walk has it: folders and links have no size.
        let size = if n.flags & DIR != 0 || link {
            Some(0)
        } else {
            (n.size != UNKNOWN).then_some(n.size)
        };
        Some((is_dir, size.filter(|_| n.flags & DATED != 0).map(|s| (s, n.mtime))))
    }

    /// Date of the root folder.
    pub fn root_meta(&self) -> Meta {
        self.entry(ROOT).and_then(|e| e.1)
    }

    /// Calls `visit(parent, name, path, is_dir, meta)` for every entry, a
    /// folder before what is in it. The returned token is handed to the
    /// entries of that folder; `None` leaves the folder's contents out.
    /// `root` is the path of the volume and `top` its token.
    pub fn for_each(&self, root: &str, top: u32, mut visit: impl FnMut(u32, &str, &str, bool, Meta) -> Option<u32>) {
        let mut stack = vec![(ROOT, root.trim_end_matches(['/', '\\']).to_string(), top)];
        let mut seen = HashSet::from([ROOT]);
        while let Some((dir, path, token)) = stack.pop() {
            for link in self.children(dir) {
                if link.node < FIRST_USER || link.unnameable || !self.in_folder(link, dir) {
                    continue;
                }
                let Some((is_dir, meta)) = self.entry(link.node) else { continue };
                let name = self.name(link);
                if path.len() + name.len() >= MAX_PATH {
                    continue;
                }
                let full = format!("{path}{}{name}", std::path::MAIN_SEPARATOR);
                if let Some(next) = visit(token, name, &full, is_dir, meta)
                    && is_dir
                    && seen.insert(link.node)
                {
                    stack.push((link.node, full, next));
                }
            }
        }
    }

    pub fn stats(&self) -> Stats {
        self.stats
    }

    /// Names that no walk from the root or from NTFS's own folders reaches.
    fn count_orphans(&self) -> (u64, u64) {
        let mut stack: Vec<u32> = (0..FIRST_USER).collect();
        let mut seen: HashSet<u32> = stack.iter().copied().collect();
        let (mut reached, mut named) = (0u64, HashSet::new());
        while let Some(dir) = stack.pop() {
            for link in self.children(dir) {
                if link.node < FIRST_USER || !self.in_folder(link, dir) {
                    continue;
                }
                reached += 1;
                named.insert(link.node);
                if self.entry(link.node).is_some_and(|e| e.0) && seen.insert(link.node) {
                    stack.push(link.node);
                }
            }
        }
        let user = self.links.iter().filter(|l| l.node >= FIRST_USER);
        let orphans = (user.clone().count() as u64).saturating_sub(reached);
        for link in user {
            named.insert(link.node);
        }
        let nameless = self
            .nodes
            .iter()
            .filter(|(n, node)| **n >= FIRST_USER && node.flags & SEEN != 0 && !named.contains(n))
            .count() as u64;
        (orphans, nameless)
    }
}

#[derive(Default)]
struct Scan {
    nodes: HashMap<u32, Node>,
    links: Vec<Link>,
    names: String,
    /// What extension records say about their base record: (record,
    /// sequence number, size, reparse tag). Applied once it is known
    /// which of them are left over from an earlier file in that record.
    extensions: Vec<(u32, u16, Option<u64>, u32)>,
    damaged: u64,
    /// Runs of the table itself by their first cluster in it.
    own_runs: BTreeMap<u64, Vec<Extent>>,
    /// Bytes of the table and how many of them are written (record 0).
    own_size: Option<u64>,
}

impl Scan {
    /// One record; `number` is its place in the table. Damaged records are
    /// counted and leave nothing behind.
    fn record(&mut self, number: u32, rec: &mut [u8], geo: &Geometry) {
        match rec.get(..4) {
            Some(b"FILE") => {}
            Some([0, 0, 0, 0]) => return,
            _ => {
                self.damaged += 1;
                return;
            }
        }
        // Free records are of no interest, whatever state they are in.
        if u16_at(rec, 22).is_some_and(|f| f & 1 == 0) {
            return;
        }
        let (links, names) = (self.links.len(), self.names.len());
        if fixup(rec).and_then(|()| self.parse(number, rec, geo)).is_none() {
            self.damaged += 1;
            self.links.truncate(links);
            self.names.truncate(names);
        }
    }

    fn parse(&mut self, number: u32, rec: &[u8], geo: &Geometry) -> Option<()> {
        let seq = u16_at(rec, 16)?;
        let flags = u16_at(rec, 22)?;
        let used = usize::try_from(u32_at(rec, 24)?).ok()?;
        let rec = rec.get(..used)?;
        let base = u64_at(rec, 32)?;
        let (node, node_seq) = if base == 0 {
            (number, seq)
        } else {
            (u32::try_from(base & 0x0000_FFFF_FFFF_FFFF).ok()?, (base >> 48) as u16)
        };
        let (mut mtime, mut tag, mut size) = (None, 0, None);
        let mut at = usize::from(u16_at(rec, 20)?);
        loop {
            let kind = u32_at(rec, at)?;
            if kind == u32::MAX {
                break;
            }
            let len = usize::try_from(u32_at(rec, at + 4)?).ok()?;
            if len < 24 || !len.is_multiple_of(8) {
                return None;
            }
            let attr = rec.get(at..at.checked_add(len)?)?;
            at += len;
            let resident = *attr.get(8)? == 0;
            let unnamed = *attr.get(9)? == 0;
            let value = || {
                let size = usize::try_from(u32_at(attr, 16)?).ok()?;
                let from = usize::from(u16_at(attr, 20)?);
                attr.get(from..from.checked_add(size)?)
            };
            match kind {
                // $STANDARD_INFORMATION
                0x10 if resident => mtime = Some(unix_secs(u64_at(value()?, 8)?)),
                // $FILE_NAME
                0x30 if resident => self.file_name(node, node_seq, value()?)?,
                // The unnamed $DATA.
                0x80 if unnamed && resident => size = Some(value()?.len() as u64),
                0x80 if unnamed => {
                    let first = u64_at(attr, 16)?;
                    if first == 0 {
                        size = Some(u64_at(attr, 48)?);
                    }
                    if node == 0 {
                        let runs = attr.get(usize::from(u16_at(attr, 32)?)..)?;
                        self.own_runs.insert(first, decode_runs(runs, geo)?);
                        if first == 0 {
                            self.own_size = Some(u64_at(attr, 48)?.min(u64_at(attr, 56)?));
                        }
                    }
                }
                // $REPARSE_POINT
                0xC0 if resident => tag = u32_at(value()?, 0)?,
                _ => {}
            }
        }
        let size = size.map(|s| if s < 1 << 62 { s } else { UNKNOWN });
        if base != 0 {
            if size.is_some() || tag != 0 {
                self.extensions.push((node, node_seq, size, tag));
            }
            return Some(());
        }
        let n = self.nodes.entry(node).or_default();
        n.seq = seq;
        n.flags |= SEEN | if flags & 2 != 0 { DIR } else { 0 };
        if let Some(mtime) = mtime {
            n.mtime = mtime;
            n.flags |= DATED;
        }
        if tag != 0 {
            n.tag = tag;
        }
        if let Some(size) = size {
            n.size = size;
        }
        Some(())
    }

    fn file_name(&mut self, node: u32, node_seq: u16, value: &[u8]) -> Option<()> {
        let parent = u64_at(value, 0)?;
        let units = usize::from(*value.get(64)?);
        let namespace = *value.get(65)?;
        let raw = value.get(66..66 + units * 2)?;
        // The 8.3 alias of another name.
        if namespace == 2 {
            return Some(());
        }
        let start = self.names.len();
        let mut unnameable = units == 0;
        for c in char::decode_utf16(raw.as_chunks::<2>().0.iter().map(|c| u16::from_le_bytes(*c))) {
            match c {
                Ok('\0' | '/' | '\\') | Err(_) => unnameable = true,
                Ok(c) => self.names.push(c),
            }
        }
        let len = u32::try_from(self.names.len() - start).ok()?;
        self.links.push(Link { node, node_seq, parent, start, len, unnameable });
        Some(())
    }
}

fn unix_secs(filetime: u64) -> u32 {
    (filetime / 10_000_000).saturating_sub(11_644_473_600).min(u64::from(u32::MAX)) as u32
}

fn read_at(src: &mut (impl Read + Seek), at: u64, buf: &mut [u8]) -> Result<()> {
    src.seek(SeekFrom::Start(at)).and_then(|_| src.read_exact(buf)).map_err(|e| trf("Ошибка чтения MFT по смещению {}: {}", &[&at, &e]))
}

/// Scans the table of the NTFS volume `src`. Reads are whole clusters at
/// cluster boundaries, as a volume handle wants them.
pub fn scan(src: &mut (impl Read + Seek)) -> Result<Mft> {
    let mut boot = vec![0u8; 4096];
    read_at(src, 0, &mut boot)?;
    let geo = geometry(&boot).ok_or_else(|| tr("это не том NTFS"))?;
    let damaged = || tr("MFT повреждена").to_string();
    let incomplete = || tr("MFT прочитана не полностью").to_string();

    // Record 0 tells where the rest of the table is.
    let mut first = vec![0u8; geo.record.next_multiple_of(geo.cluster as usize).max(4096)];
    read_at(src, geo.mft, &mut first)?;
    let mut bootstrap = Scan::default();
    bootstrap.record(0, &mut first[..geo.record], &geo);
    let total = bootstrap.own_size.ok_or_else(damaged)?;
    let records = total / geo.record as u64;
    if records <= u64::from(FIRST_USER) || records > MAX_RECORDS || total > geo.volume {
        return Err(damaged());
    }
    let total = records * geo.record as u64;

    // The whole table from record 0 on, run by run.
    let mut scan = Scan { own_runs: bootstrap.own_runs, ..Scan::default() };
    let mut extents: Vec<Extent> = Vec::new();
    // Runs may not overlap: the table is never read twice.
    let mut used = BTreeMap::new();
    let mut next_cluster = 0u64;
    let (mut done, mut at, mut number) = (0u64, 0usize, 0u32);
    let mut buf = Vec::new();
    while done < total {
        if at == extents.len() {
            // More runs: from record 0 or from its extension records.
            let more = scan.own_runs.remove(&next_cluster).ok_or_else(incomplete)?;
            for e in more {
                let before = used.range(..e.start + e.len).next_back();
                if before.is_some_and(|(_, &end)| end > e.start) || extents.len() >= MAX_EXTENTS {
                    return Err(damaged());
                }
                used.insert(e.start, e.start + e.len);
                next_cluster += e.len / geo.cluster;
                extents.push(e);
            }
        }
        let e = *extents.get(at).ok_or_else(incomplete)?;
        at += 1;
        let mut off = 0;
        while off < e.len && done < total {
            let want = (e.len - off).min(CHUNK as u64).min((total - done).next_multiple_of(geo.cluster)) as usize;
            let old = buf.len();
            buf.resize(old + want, 0);
            read_at(src, e.start + off, &mut buf[old..])?;
            off += want as u64;
            let mut taken = 0;
            for rec in buf.chunks_exact_mut(geo.record) {
                if done >= total {
                    break;
                }
                scan.record(number, rec, &geo);
                number += 1;
                done += geo.record as u64;
                taken += geo.record;
            }
            buf.drain(..taken);
        }
    }

    let Scan { mut nodes, mut links, names, extensions, damaged: bad, .. } = scan;
    for (node, seq, size, tag) in extensions {
        let Some(n) = nodes.get_mut(&node).filter(|n| n.seq == seq) else { continue };
        if let Some(size) = size {
            n.size = size;
        }
        if tag != 0 {
            n.tag = tag;
        }
    }
    links.retain(|l| nodes.get(&l.node).is_some_and(|n| n.flags & SEEN != 0 && n.seq == l.node_seq));
    links.sort_unstable_by_key(|l| l.parent_record());
    if !nodes.get(&ROOT).is_some_and(|n| n.flags & (SEEN | DIR) == SEEN | DIR) {
        return Err(damaged());
    }
    let mut mft = Mft { nodes, links, names, stats: Stats::default() };
    let (orphans, nameless) = mft.count_orphans();
    mft.stats = Stats { damaged: bad + nameless, orphans };
    // A volume in use may lose a few to changes made during the scan (the
    // journal brings them back); more means the result is not the volume.
    let allowed = (mft.links.len() as u64 / 1000).max(16);
    if mft.stats.damaged + mft.stats.orphans > allowed {
        return Err(trf(
            "MFT прочитана не полностью: повреждённых записей {}, без папки {}",
            &[&mft.stats.damaged, &mft.stats.orphans],
        ));
    }
    Ok(mft)
}

#[cfg(test)]
#[path = "ntfs_scan_tests.rs"]
mod tests;
#[cfg(test)]
pub(crate) use tests::sample;
