//! Windows listing, drives and shell folders.

use crate::i18n::tr;
use super::Entry;
use std::ffi::c_void;

/// UNC path or a drive of type DRIVE_REMOTE.
pub fn is_network(path: &Path) -> bool {
    use windows::Win32::Storage::FileSystem::GetDriveTypeW;
    let s = path.to_string_lossy();
    if let Some(rest) = s.strip_prefix("\\\\?\\") {
        if rest.starts_with("UNC\\") || rest.starts_with("unc\\") {
            return true;
        }
        let b = rest.as_bytes();
        if b.len() >= 2 && b[1] == b':' && b[0].is_ascii_alphabetic() {
            let root: Vec<u16> = format!("{}:\\", b[0] as char).encode_utf16().chain(Some(0)).collect();
            return unsafe { GetDriveTypeW(windows::core::PCWSTR(root.as_ptr())) } == 4;
        }
        return false;
    }
    if s.starts_with("\\\\") && !s.starts_with("\\\\.\\") {
        return true;
    }
    let b = s.as_bytes();
    if b.len() >= 2 && b[1] == b':' && b[0].is_ascii_alphabetic() {
        let root: Vec<u16> = format!("{}:\\", b[0] as char).encode_utf16().chain(Some(0)).collect();
        return unsafe { GetDriveTypeW(windows::core::PCWSTR(root.as_ptr())) } == 4;
    }
    false
}
use std::io;
use std::os::windows::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use windows::Win32::Storage::FileSystem::{
    FIND_FIRST_EX_LARGE_FETCH, FindClose, FindExInfoBasic, FindExSearchNameMatch,
    FindFirstFileExW, FindNextFileW, GetLogicalDrives, WIN32_FIND_DATAW,
};
use windows::core::PCWSTR;

const ERROR_FILE_NOT_FOUND: u32 = 2;
const ERROR_NO_MORE_FILES: u32 = 18;
const ATTR_READONLY: u32 = 0x1;
const ATTR_HIDDEN: u32 = 0x2;
const ATTR_SYSTEM: u32 = 0x4;
const ATTR_DIRECTORY: u32 = 0x10;

/// The path as UTF-16, with the `\\?\` prefix when it is too long for
/// the classic MAX_PATH APIs.
fn wide_long(path: &Path) -> Vec<u16> {
    let raw: Vec<u16> = path.as_os_str().encode_wide().collect();
    let bs = b'\\' as u16;
    let has_rel = path.components().any(|c| matches!(c, std::path::Component::ParentDir | std::path::Component::CurDir));
    if raw.len() < 240
        || raw.starts_with(&[bs, bs, b'?' as u16, bs])
        || raw.starts_with(&[bs, bs, b'.' as u16, bs])
        || !path.is_absolute()
        || has_rel
    {
        return raw;
    }
    // The prefix turns off normalization, so separators must be '\'.
    let raw: Vec<u16> = raw.into_iter().map(|c| if c == b'/' as u16 { bs } else { c }).collect();
    let mut out: Vec<u16> = Vec::with_capacity(raw.len() + 8);
    if raw.starts_with(&[bs, bs]) {
        out.extend("\\\\?\\UNC\\".encode_utf16());
        out.extend_from_slice(&raw[2..]);
    } else {
        out.extend("\\\\?\\".encode_utf16());
        out.extend_from_slice(&raw);
    }
    out
}

pub fn space_of(path: &Path) -> Option<(u64, u64)> {
    use windows::Win32::Storage::FileSystem::GetDiskFreeSpaceExW;
    let wide: Vec<u16> = path.as_os_str().encode_wide().chain(Some(0)).collect();
    let (mut free, mut total) = (0u64, 0u64);
    unsafe { GetDiskFreeSpaceExW(PCWSTR(wide.as_ptr()), Some(&mut free), Some(&mut total), None) }
        .ok()
        .filter(|_| total > 0)
        .map(|_| (free, total))
}

pub fn drive_info(path: PathBuf) -> super::DriveInfo {
    use windows::Win32::Storage::FileSystem::{GetDiskFreeSpaceExW, GetVolumeInformationW};
    let root: Vec<u16> = path.as_os_str().encode_wide().chain(Some(0)).collect();
    let mut label = [0u16; 261];
    let has_label = unsafe {
        GetVolumeInformationW(PCWSTR(root.as_ptr()), Some(&mut label), None, None, None, None)
    }
    .is_ok();
    let label = if has_label {
        let len = label.iter().position(|&c| c == 0).unwrap_or(0);
        String::from_utf16_lossy(&label[..len])
    } else {
        String::new()
    };
    let (mut free, mut total) = (0u64, 0u64);
    let space = unsafe {
        GetDiskFreeSpaceExW(PCWSTR(root.as_ptr()), Some(&mut free), Some(&mut total), None)
    }
    .is_ok()
    .then_some((free, total))
    .filter(|&(_, total)| total > 0);
    use windows::Win32::Storage::FileSystem::GetDriveTypeW;
    // DRIVE_REMOVABLE 2, DRIVE_REMOTE 4, DRIVE_CDROM 5.
    let kind = match unsafe { GetDriveTypeW(PCWSTR(root.as_ptr())) } {
        2 | 5 => super::DriveKind::Removable,
        4 => super::DriveKind::Network,
        _ => super::DriveKind::Fixed,
    };
    // A mapped drive without a volume label shows its share: \\server\share.
    let label = if label.is_empty() && kind == super::DriveKind::Network {
        remote_name(&path).unwrap_or_default()
    } else {
        label
    };
    super::DriveInfo { kind, path, label, space, device: None, disk: None, mounted: true }
}

// ---- shell namespace (phones over MTP and other non-file-system places)

use windows::Win32::System::Com::CoTaskMemFree;
use windows::Win32::UI::Shell::Common::{ITEMIDLIST, STRRET};
use windows::Win32::UI::Shell::{
    IEnumIDList, IShellFolder, IShellFolder2, SHGDNF, SHGetDesktopFolder, SHGetNameFromIDList,
    SHParseDisplayName, SIGDN_NORMALDISPLAY, StrRetToStrW,
};
use windows::core::{Interface as _, PWSTR};

/// Absolute PIDLs of shell items seen in listings, by parsing path. MTP
/// parsing names cannot be parsed back (E_INVALIDARG for the full name,
/// "file not found" relative to the parent), so items are found by the
/// PIDL the shell gave for them while listing their folder.
static PIDLS: std::sync::Mutex<Option<std::collections::HashMap<String, Vec<u8>>>> =
    std::sync::Mutex::new(None);

fn remember(path: &str, parent_prefix: &str, abs: *const ITEMIDLIST) {
    use windows::Win32::UI::Shell::ILGetSize;
    unsafe {
        let n = ILGetSize(Some(abs)) as usize;
        if n == 0 {
            return;
        }
        let bytes = std::slice::from_raw_parts(abs as *const u8, n).to_vec();
        let mut map = PIDLS.lock().unwrap_or_else(|e| e.into_inner());
        let map = map.get_or_insert_with(Default::default);
        if map.len() >= 100_000 {
            // Evict items outside the active folder first so large MTP folders aren't wiped mid-scan.
            let prefix = parent_prefix.to_lowercase();
            map.retain(|k, _| k.starts_with(&prefix));
            if map.len() >= 100_000 {
                let drop_n = map.len() / 2;
                let drop_keys: Vec<String> = map.keys().take(drop_n).cloned().collect();
                for k in drop_keys {
                    map.remove(&k);
                }
            }
        }
        map.insert(path.to_lowercase(), bytes);
    }
}

fn cached(path: &Path) -> Option<*mut ITEMIDLIST> {
    use windows::Win32::System::Com::CoTaskMemAlloc;
    let map = PIDLS.lock().unwrap_or_else(|e| e.into_inner());
    let bytes = map.as_ref()?.get(&path.to_string_lossy().to_lowercase())?;
    unsafe {
        let p = CoTaskMemAlloc(bytes.len()) as *mut u8;
        if p.is_null() {
            return None;
        }
        std::ptr::copy_nonoverlapping(bytes.as_ptr(), p, bytes.len());
        Some(p as *mut ITEMIDLIST)
    }
}

/// Absolute PIDL of a path (free it with CoTaskMemFree): from the cache
/// of listed items, by parsing, or by looking the item up in its
/// parent folder's listing.
pub fn shell_pidl(path: &Path) -> io::Result<*mut ITEMIDLIST> {
    let _com = crate::winutil::ComGuard::sta();
    if let Some(p) = cached(path) {
        return Ok(p);
    }
    let w = crate::winutil::to_wide(path.as_os_str());
    let mut pidl = std::ptr::null_mut();
    let whole = unsafe { SHParseDisplayName(PCWSTR(w.as_ptr()), None, &mut pidl, 0, None) };
    if whole.is_ok() && !pidl.is_null() {
        return Ok(pidl);
    }
    let err = io::Error::other(whole.err().map(|e| e.message()).unwrap_or_default());
    #[allow(clippy::disallowed_methods)]
    if !super::is_shell_path(path) {
        return Err(err);
    }
    // Listing the parent remembers its children, this one included.
    let parent = super::parent_of(path).ok_or(err)?;
    list_shell(&parent)?;
    cached(path).ok_or_else(|| io::Error::other(tr("элемент не найден на устройстве")))
}

fn pidl_of(path: &Path) -> io::Result<crate::winutil::OwnedPidl> {
    let raw = shell_pidl(path)?;
    unsafe { crate::winutil::OwnedPidl::from_raw(raw) }.ok_or_else(|| io::Error::other("null pidl"))
}

fn name_of(folder: &IShellFolder, child: *const ITEMIDLIST, flags: u32) -> Option<String> {
    unsafe {
        let mut sr = STRRET::default();
        folder.GetDisplayNameOf(child, SHGDNF(flags as _), &mut sr).ok()?;
        let mut p = PWSTR::null();
        StrRetToStrW(&mut sr, Some(child), &mut p).ok()?;
        let s = p.to_string().ok();
        CoTaskMemFree(Some(p.0 as *const _));
        s
    }
}

/// Lists a shell folder given by its parsing name ("::{CLSID}\..."),
/// e.g. a phone's storage. Entries carry their own parsing path in `full`.
pub fn list_shell(path: &Path) -> io::Result<Vec<Entry>> {
    use windows::Win32::Storage::EnhancedStorage::{PKEY_DateModified, PKEY_Size};
    use windows::Win32::System::Variant::{PSTIME_FLAGS, VariantToFileTime, VariantToUInt64};
    const SHCONTF: u32 = 0x20 | 0x40 | 0x80; // folders, non-folders, hidden
    const SFGAO_FOLDER: u32 = 0x2000_0000;
    const SFGAO_STREAM: u32 = 0x0040_0000;
    unsafe {
        let _com = crate::winutil::ComGuard::sta();
        let pidl = pidl_of(path)?;
        let parent_prefix = path.to_string_lossy();
        let desktop = SHGetDesktopFolder().map_err(|e| io::Error::other(e.message()))?;
        let folder: windows::core::Result<IShellFolder> =
            if (*pidl.as_const()).mkid.cb == 0 { Ok(desktop) } else { desktop.BindToObject(pidl.as_const(), None) };
        let folder = folder.map_err(|e| io::Error::other(e.message()))?;
        let details: Option<IShellFolder2> = folder.cast().ok();
        let mut en: Option<IEnumIDList> = None;
        folder.EnumObjects(windows::Win32::Foundation::HWND::default(), SHCONTF as _, &mut en).ok().map_err(|e| io::Error::other(e.message()))?;
        let Some(en) = en else { return Ok(Vec::new()) };
        let mut out = Vec::new();
        loop {
            let mut item = [std::ptr::null_mut::<ITEMIDLIST>()];
            let mut got = 0u32;
            if en.Next(&mut item, Some(&mut got)).is_err() || got == 0 || item[0].is_null() {
                break;
            }
            let Some(child_owned) = crate::winutil::OwnedPidl::from_raw(item[0]) else { break };
            let child = child_owned.as_const();
            let name = name_of(&folder, child, 0x1).unwrap_or_default(); // SHGDN_INFOLDER
            let full = name_of(&folder, child, 0x8000).map(PathBuf::from); // SHGDN_FORPARSING
            let mut attrs = SFGAO_FOLDER | SFGAO_STREAM;
            if let Err(e) = folder.GetAttributesOf(&[child], &mut attrs as *mut u32 as *mut _) {
                crate::debug_log!("shell listing: GetAttributesOf failed for {name:?}: {e}");
                continue;
            }
            // Zip files are folders and streams: list them as files.
            let is_dir = attrs & SFGAO_FOLDER != 0 && attrs & SFGAO_STREAM == 0;
            let (mut size, mut modified) = (0u64, None);
            if let Some(d) = &details {
                if let Ok(v) = d.GetDetailsEx(child, &PKEY_Size) {
                    size = VariantToUInt64(&v).unwrap_or(0);
                }
                if let Ok(v) = d.GetDetailsEx(child, &PKEY_DateModified)
                    && let Ok(ft) = VariantToFileTime(&v, PSTIME_FLAGS(0))
                {
                    modified = super::filetime_to_system(
                        ((ft.dwHighDateTime as u64) << 32) | ft.dwLowDateTime as u64,
                    );
                }
            }
            if let Some(full) = &full {
                let abs = windows::Win32::UI::Shell::ILCombine(Some(pidl.as_const()), Some(child));
                if let Some(abs_owned) = crate::winutil::OwnedPidl::from_raw(abs) {
                    remember(&full.to_string_lossy(), &parent_prefix, abs_owned.as_const());
                }
            }
            let mut entry = Entry::new(name, is_dir, false, if is_dir { 0 } else { size }, modified);
            entry.set_full(full);
            out.push(entry);
        }
        Ok(out)
    }
}

/// Phones, cameras and other non-file-system items of "This PC".
pub fn devices() -> Vec<(PathBuf, String)> {
    list_shell(Path::new(super::THIS_PC))
        .unwrap_or_default()
        .into_iter()
        .filter_map(|e| {
            let is_dir = e.is_dir;
            let name = e.name.clone();
            let full = e.into_full()?;
            #[allow(clippy::disallowed_methods)]
            let is_shell = super::is_shell_path(&full);
            (is_dir && is_shell).then_some((full, name))
        })
        .collect()
}

/// Display name of a shell path ("Galaxy S23 › Внутренняя память").
pub fn shell_name(path: &Path) -> Option<String> {
    unsafe {
        let _com = crate::winutil::ComGuard::sta();
        let pidl = pidl_of(path).ok()?;
        let name = SHGetNameFromIDList(pidl.as_const(), SIGDN_NORMALDISPLAY).ok()?;
        let s = name.to_string().ok();
        CoTaskMemFree(Some(name.0 as *const _));
        s
    }
}

fn remote_name(path: &Path) -> Option<String> {
    use windows::Win32::NetworkManagement::WNet::WNetGetConnectionW;
    use windows::core::PWSTR;
    let letter: Vec<u16> = path.to_string_lossy().trim_end_matches('\\').encode_utf16().chain(Some(0)).collect();
    let mut buf = [0u16; 512];
    let mut len = buf.len() as u32;
    let ok = unsafe { WNetGetConnectionW(PCWSTR(letter.as_ptr()), Some(PWSTR(buf.as_mut_ptr())), &mut len) };
    if ok.0 != 0 {
        return None;
    }
    let n = buf.iter().position(|&c| c == 0).unwrap_or(0);
    Some(String::from_utf16_lossy(&buf[..n]))
}

pub fn list_dir(path: &Path) -> io::Result<Vec<Entry>> {
    // Avoid 21-second Windows SMB stall on sleeping or offline servers.
    if !folderfox_win::netprobe::path_reachable(path) {
        return Err(io::Error::new(
            io::ErrorKind::TimedOut,
            tr("Сетевой сервер не отвечает"),
        ));
    }
    let mut pattern: Vec<u16> = wide_long(path);
    if !matches!(pattern.last(), Some(&c) if c == b'\\' as u16 || c == b'/' as u16) {
        pattern.push(b'\\' as u16);
    }
    pattern.push(b'*' as u16);
    pattern.push(0);

    let mut data = WIN32_FIND_DATAW::default();
    let found = unsafe {
        FindFirstFileExW(
            PCWSTR(pattern.as_ptr()),
            FindExInfoBasic,
            &mut data as *mut _ as *mut c_void,
            FindExSearchNameMatch,
            None,
            FIND_FIRST_EX_LARGE_FETCH,
        )
    };
    let handle = match found {
        Ok(h) => h,
        // An empty drive root has no "." / ".." and reports "not found".
        Err(e) if win32_code(&e) == ERROR_FILE_NOT_FOUND => return Ok(Vec::new()),
        Err(e) => return Err(io::Error::from_raw_os_error(win32_code(&e) as i32)),
    };

    // Windows marks folders that have a desktop.ini as read-only or system.
    let labels = super::LOCALIZED_NAMES.load(std::sync::atomic::Ordering::Relaxed) && !is_network(path);
    let in_sync_root = !is_network(path) && {
        let roots = folderfox_win::syncroots::discover_cfapi_roots_cached();
        folderfox_win::syncroots::is_path_in_sync_roots(path, &roots)
    };
    let mut out = Vec::with_capacity(256);
    let result = loop {
        if let Some(mut entry) = convert(&data, in_sync_root) {
            if entry.link {
                entry.set_target(read_link_target(&path.join(&entry.name)));
            }
            if labels
                && entry.is_dir
                && data.dwFileAttributes & (ATTR_READONLY | ATTR_SYSTEM) != 0
                && let Some(label) = folderfox_win::localized::folder_label(&path.join(&entry.name))
            {
                entry.set_label(label);
            }
            out.push(entry);
        }
        if let Err(e) = unsafe { FindNextFileW(handle, &mut data) } {
            let code = win32_code(&e);
            break if code == ERROR_NO_MORE_FILES {
                Ok(())
            } else {
                Err(io::Error::from_raw_os_error(code as i32))
            };
        }
    };
    unsafe {
        let _ = FindClose(handle);
    }
    result.map(|()| out)
}

/// One item, as `list_dir` would list it.
pub fn entry_of(path: &Path) -> Option<Entry> {
    let mut name: Vec<u16> = wide_long(path);
    name.push(0);
    let mut data = WIN32_FIND_DATAW::default();
    let handle = unsafe {
        FindFirstFileExW(
            PCWSTR(name.as_ptr()),
            FindExInfoBasic,
            &mut data as *mut _ as *mut c_void,
            FindExSearchNameMatch,
            None,
            FIND_FIRST_EX_LARGE_FETCH,
        )
    }
    .ok()?;
    unsafe {
        let _ = FindClose(handle);
    }
    let in_sync_root = !is_network(path) && {
        let roots = folderfox_win::syncroots::discover_cfapi_roots_cached();
        folderfox_win::syncroots::is_path_in_sync_roots(path, &roots)
    };
    let mut entry = convert(&data, in_sync_root)?;
    if entry.link {
        entry.set_target(read_link_target(path));
    }
    Some(entry)
}

fn read_link_target(path: &Path) -> Option<PathBuf> {
    let target = std::fs::read_link(path).ok()?;
    let s = target.to_string_lossy();
    if let Some(rest) = s.strip_prefix(r"\\?\UNC\") {
        Some(PathBuf::from(format!(r"\\{rest}")))
    } else if let Some(rest) = s.strip_prefix(r"\\?\") {
        Some(PathBuf::from(rest))
    } else {
        Some(target)
    }
}

/// Win32 error code out of an HRESULT_FROM_WIN32 value.
fn win32_code(e: &windows::core::Error) -> u32 {
    (e.code().0 as u32) & 0xFFFF
}

fn convert(d: &WIN32_FIND_DATAW, in_sync_root: bool) -> Option<Entry> {
    let len = d.cFileName.iter().position(|&c| c == 0).unwrap_or(d.cFileName.len());
    let name = String::from_utf16_lossy(&d.cFileName[..len]);
    if name == "." || name == ".." {
        return None;
    }
    let attrs = d.dwFileAttributes;
    let is_dir = attrs & ATTR_DIRECTORY != 0;
    let hidden = attrs & (ATTR_HIDDEN | ATTR_SYSTEM) != 0;
    let size = ((d.nFileSizeHigh as u64) << 32) | d.nFileSizeLow as u64;
    let ft = ((d.ftLastWriteTime.dwHighDateTime as u64) << 32)
        | d.ftLastWriteTime.dwLowDateTime as u64;
    let modified = super::filetime_to_system(ft);
    let mut entry = Entry::new(name, is_dir, hidden, if is_dir { 0 } else { size }, modified);
    entry.system = attrs & ATTR_HIDDEN != 0 && attrs & ATTR_SYSTEM != 0;
    entry.sync_state =
        match folderfox_win::syncroots::cloud_sync_state_in_root(attrs, d.dwReserved0, in_sync_root) {
            folderfox_win::syncroots::CloudSyncState::Local => super::CloudSyncState::None,
            folderfox_win::syncroots::CloudSyncState::OnlineOnly => super::CloudSyncState::OnlineOnly,
            folderfox_win::syncroots::CloudSyncState::AvailableLocally => {
                super::CloudSyncState::AvailableLocally
            }
            folderfox_win::syncroots::CloudSyncState::AlwaysKeepOnDevice => {
                super::CloudSyncState::AlwaysKeepOnDevice
            }
        };
    // Only mark actual symlinks (0xA000000C) and junctions/mount points (0xA0000003) as links,
    // avoiding OneDrive Files On-Demand placeholders and AppExecLinks.
    entry.link = attrs & 0x400 != 0 && matches!(d.dwReserved0, 0xA000_000C | 0xA000_0003);
    Some(entry)
}

pub fn drives() -> Vec<PathBuf> {
    let mask = unsafe { GetLogicalDrives() };
    (0..26u8)
        .filter(|i| mask & (1 << i) != 0)
        .map(|i| PathBuf::from(format!("{}:\\", (b'A' + i) as char)))
        .collect()
}
