//! NTFS volumes for the Master File Table build.
//!
//! [`open_raw`] gives the bytes of a volume, which the index parses itself
//! (`folderfox-index`, `ntfs_scan`). The fallback reads `FSCTL_ENUM_USN_DATA` on local fixed NTFS volumes (`\\.\C:`, `\\.\D:`, ...)
//! to build the initial name index in ~1–3 seconds (run via one-shot UAC
//! `folderfox --mft-build`).

use std::collections::HashMap;

use windows::Win32::Foundation::{CloseHandle, GENERIC_READ, HANDLE};
use windows::Win32::Storage::FileSystem::{
    CreateFileW, FILE_ATTRIBUTE_DIRECTORY, FILE_FLAGS_AND_ATTRIBUTES, FILE_SHARE_DELETE,
    FILE_SHARE_READ, FILE_SHARE_WRITE, GetDriveTypeW, GetLogicalDrives, GetVolumeInformationW,
    OPEN_EXISTING,
};
use windows::Win32::System::IO::DeviceIoControl;
use windows::Win32::System::Ioctl::{
    FSCTL_ENUM_USN_DATA, FSCTL_QUERY_USN_JOURNAL, MFT_ENUM_DATA_V0, USN_JOURNAL_DATA_V0,
    USN_RECORD_V2,
};
use windows::core::PCWSTR;

const DRIVE_FIXED: u32 = 3;
/// Standard NTFS root directory File Reference Number (record 5, lower 48 bits).
const NTFS_ROOT_MFT_INDEX: u64 = 5;
const FRN_INDEX_MASK: u64 = 0x0000_FFFF_FFFF_FFFF;

struct OwnedHandle(HANDLE);

impl Drop for OwnedHandle {
    fn drop(&mut self) {
        unsafe {
            let _ = CloseHandle(self.0);
        }
    }
}

fn wide_str(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

fn open_volume(drive: char) -> Result<OwnedHandle, String> {
    let path = format!("\\\\.\\{}:", drive.to_ascii_uppercase());
    let w = wide_str(&path);
    unsafe {
        CreateFileW(
            PCWSTR(w.as_ptr()),
            GENERIC_READ.0,
            FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
            None,
            OPEN_EXISTING,
            FILE_FLAGS_AND_ATTRIBUTES(0),
            None,
        )
    }
    .map(OwnedHandle)
    .map_err(|e| format!("{path}: {e}"))
}

/// Writes the cached changes of `drive` to the disk (needs admin rights).
pub fn flush_volume(drive: char) -> std::io::Result<()> {
    let volume = format!("\\\\.\\{}:", drive.to_ascii_uppercase());
    std::fs::OpenOptions::new().read(true).write(true).open(volume)?.sync_all()
}

/// The volume of `drive` for reading its bytes (needs admin rights). An
/// unlocked BitLocker volume reads decrypted; a locked one fails.
pub fn open_raw(drive: char) -> std::io::Result<std::fs::File> {
    std::fs::File::open(format!("\\\\.\\{}:", drive.to_ascii_uppercase()))
}

/// Returns uppercase drive letters of all local fixed NTFS volumes (e.g. `['C', 'D', 'F']`).
pub fn ntfs_drive_letters() -> Vec<char> {
    let mask = unsafe { GetLogicalDrives() };
    let mut out = Vec::new();
    for bit in 0..26u32 {
        if mask & (1 << bit) == 0 {
            continue;
        }
        let letter = (b'A' + bit as u8) as char;
        let root = wide_str(&format!("{letter}:\\"));
        let dtype = unsafe { GetDriveTypeW(PCWSTR(root.as_ptr())) };
        if dtype != DRIVE_FIXED {
            continue;
        }
        let mut fs_name = [0u16; 32];
        let ok = unsafe {
            GetVolumeInformationW(
                PCWSTR(root.as_ptr()),
                None,
                None,
                None,
                None,
                Some(&mut fs_name),
            )
        };
        if ok.is_ok() {
            let len = fs_name.iter().position(|&c| c == 0).unwrap_or(fs_name.len());
            let fs = String::from_utf16_lossy(&fs_name[..len]);
            if fs.eq_ignore_ascii_case("NTFS") {
                out.push(letter);
            }
        }
    }
    out
}

#[derive(Clone, Debug)]
struct MftNode {
    parent_frn: u64,
    name: String,
    is_dir: bool,
}

/// In-memory FRN table for a single NTFS volume, kept live via its USN Change Journal.
pub struct MftVolume {
    pub drive: char,
    journal_id: u64,
    next_usn: i64,
    nodes: HashMap<u64, MftNode>,
}

fn parse_usn_v2_name(buf: &[u8], rec_off: usize, rec: &USN_RECORD_V2) -> Option<String> {
    let name_off = rec_off.checked_add(rec.FileNameOffset as usize)?;
    let name_len = rec.FileNameLength as usize;
    let name_end = name_off.checked_add(name_len)?;
    let slice = buf.get(name_off..name_end)?;
    if !slice.len().is_multiple_of(2) {
        return None;
    }
    let units: Vec<u16> = slice
        .as_chunks::<2>()
        .0
        .iter()
        .map(|c| u16::from_le_bytes([c[0], c[1]]))
        .collect();
    Some(String::from_utf16_lossy(&units))
}

fn query_journal(h: HANDLE) -> Result<USN_JOURNAL_DATA_V0, String> {
    let mut jd = USN_JOURNAL_DATA_V0::default();
    let mut got = 0u32;
    unsafe {
        DeviceIoControl(
            h,
            FSCTL_QUERY_USN_JOURNAL,
            None,
            0,
            Some(&mut jd as *mut _ as *mut _),
            std::mem::size_of_val(&jd) as u32,
            Some(&mut got),
            None,
        )
    }
    .map_err(|e| format!("FSCTL_QUERY_USN_JOURNAL: {e}"))?;
    Ok(jd)
}

impl MftVolume {
    /// Enumerates the entire NTFS MFT of `drive` via `FSCTL_ENUM_USN_DATA`.
    pub fn build(drive: char) -> Result<Self, String> {
        let h = open_volume(drive)?;
        let jd = query_journal(h.0)?;

        let mut med = MFT_ENUM_DATA_V0 {
            StartFileReferenceNumber: 0,
            LowUsn: 0,
            HighUsn: jd.NextUsn,
        };
        let mut buf = vec![0u8; 1024 * 1024];
        let mut nodes: HashMap<u64, MftNode> = HashMap::with_capacity(65_536);

        loop {
            let mut got = 0u32;
            let ok = unsafe {
                DeviceIoControl(
                    h.0,
                    FSCTL_ENUM_USN_DATA,
                    Some(&med as *const _ as *const _),
                    std::mem::size_of_val(&med) as u32,
                    Some(buf.as_mut_ptr() as *mut _),
                    buf.len() as u32,
                    Some(&mut got),
                    None,
                )
            };
            if let Err(e) = ok {
                // Anything but the end would publish a truncated index.
                if crate::usn_reason::enumeration_ended(e.code().0 as u32 & 0xFFFF) {
                    break;
                }
                return Err(format!("FSCTL_ENUM_USN_DATA: {e}"));
            }
            if got < 8 {
                break;
            }
            let next_frn = u64::from_le_bytes(buf[..8].try_into().unwrap());
            let mut off = 8usize;
            while off + std::mem::size_of::<USN_RECORD_V2>() <= got as usize {
                let rec: USN_RECORD_V2 =
                    unsafe { std::ptr::read_unaligned(buf.as_ptr().add(off) as *const USN_RECORD_V2) };
                if rec.RecordLength == 0 {
                    break;
                }
                if rec.MajorVersion == 2
                    && let Some(name) = parse_usn_v2_name(&buf, off, &rec)
                    && !name.is_empty()
                {
                    let frn = rec.FileReferenceNumber & FRN_INDEX_MASK;
                    let parent_frn = rec.ParentFileReferenceNumber & FRN_INDEX_MASK;
                    let is_dir = (rec.FileAttributes & FILE_ATTRIBUTE_DIRECTORY.0) != 0;
                    nodes.insert(
                        frn,
                        MftNode {
                            parent_frn,
                            name,
                            is_dir,
                        },
                    );
                }
                off = match off.checked_add(rec.RecordLength as usize) {
                    Some(n) => n,
                    None => break,
                };
            }
            if next_frn <= med.StartFileReferenceNumber {
                break;
            }
            med.StartFileReferenceNumber = next_frn;
        }

        nodes.shrink_to_fit();
        Ok(Self {
            drive: drive.to_ascii_uppercase(),
            journal_id: jd.UsnJournalID,
            next_usn: jd.NextUsn,
            nodes,
        })
    }

    /// USN journal id and next USN as of the enumeration.
    pub fn journal(&self) -> (u64, i64) {
        (self.journal_id, self.next_usn)
    }

    /// Calls `f(path, is_dir)` for every record with a full path (`X:\a\b`),
    /// skipping NTFS metadata and orphans. Folder paths are resolved once and
    /// cached, so this stays linear in the number of records.
    pub fn for_each_path(&self, mut f: impl FnMut(&str, bool)) {
        let root = format!("{}:\\", self.drive);
        // FRN -> full path of a folder (None: orphan or metadata).
        let mut dirs: HashMap<u64, Option<String>> = HashMap::new();
        dirs.insert(NTFS_ROOT_MFT_INDEX, Some(root.trim_end_matches('\\').to_string()));
        let mut chain: Vec<u64> = Vec::new();
        for (&frn, node) in &self.nodes {
            if frn == NTFS_ROOT_MFT_INDEX {
                continue;
            }
            // Resolve the parent folder path, walking up until a cached one.
            let mut cur = node.parent_frn;
            chain.clear();
            let base = loop {
                if let Some(known) = dirs.get(&cur) {
                    break known.clone();
                }
                if chain.len() > 256 || chain.contains(&cur) {
                    break None;
                }
                match self.nodes.get(&cur) {
                    Some(n) => {
                        chain.push(cur);
                        cur = n.parent_frn;
                    }
                    None => break None,
                }
            };
            // Fill the cache for the folders walked through, top down.
            let mut acc = base;
            for &d in chain.iter().rev() {
                acc = match (acc, self.nodes.get(&d)) {
                    (Some(p), Some(n)) if !(n.name.starts_with('$') && n.parent_frn == NTFS_ROOT_MFT_INDEX) => {
                        Some(format!("{p}\\{}", n.name))
                    }
                    _ => None,
                };
                dirs.insert(d, acc.clone());
            }
            let Some(parent) = acc else { continue };
            if node.name.starts_with('$') && node.parent_frn == NTFS_ROOT_MFT_INDEX {
                continue;
            }
            let path = format!("{parent}\\{}", node.name);
            f(&path, node.is_dir);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn for_each_path_reconstructs_and_skips_system_meta() {
        let mut nodes = HashMap::new();
        nodes.insert(10, MftNode { parent_frn: NTFS_ROOT_MFT_INDEX, name: "SteamLibrary".into(), is_dir: true });
        nodes.insert(11, MftNode { parent_frn: 10, name: "dota2".into(), is_dir: true });
        nodes.insert(12, MftNode { parent_frn: 11, name: "9114928543.dem".into(), is_dir: false });
        nodes.insert(14, MftNode { parent_frn: NTFS_ROOT_MFT_INDEX, name: "$MFT".into(), is_dir: false });
        let vol = MftVolume { drive: 'F', journal_id: 1, next_usn: 0, nodes };
        let mut paths = Vec::new();
        vol.for_each_path(|p, d| paths.push((p.to_string(), d)));
        assert!(paths.contains(&("F:\\SteamLibrary\\dota2\\9114928543.dem".into(), false)));
        assert!(!paths.iter().any(|(p, _)| p.contains("$MFT")));
    }
}
