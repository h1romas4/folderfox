//! What tells that a file is still the one FolderFox wrote.

use std::os::windows::fs::OpenOptionsExt as _;
use std::os::windows::io::AsRawHandle as _;
use std::path::Path;

use windows::Win32::Foundation::HANDLE;
use windows::Win32::Storage::FileSystem::{
    FILE_BASIC_INFO, FILE_ID_INFO, FILE_REMOTE_PROTOCOL_INFO, FileBasicInfo, FileIdInfo, FileRemoteProtocolInfo,
    GetFileAttributesW, GetFileInformationByHandleEx, GetVolumeInformationByHandleW, SetFileAttributesW,
};
use windows::core::PCWSTR;

/// Volume, file id and the times the file system maintains. `change_time`
/// moves on every write, attribute, stream or name change and is not restored
/// by setting the modification time back.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FileIdentity {
    pub volume: u64,
    pub id: [u8; 16],
    pub change_time: i64,
    pub write_time: i64,
}

/// `None` where identity cannot be trusted: network shares and file systems
/// other than NTFS and ReFS (FAT has no change time and no stable file id).
/// A link at `path` is described itself, not its target.
pub fn stable_identity(path: &Path) -> Option<FileIdentity> {
    const FILE_READ_ATTRIBUTES: u32 = 0x80;
    const BACKUP_SEMANTICS: u32 = 0x0200_0000;
    const OPEN_REPARSE_POINT: u32 = 0x0020_0000;
    let file = std::fs::OpenOptions::new()
        .access_mode(FILE_READ_ATTRIBUTES)
        .share_mode(7)
        .custom_flags(BACKUP_SEMANTICS | OPEN_REPARSE_POINT)
        .open(path)
        .ok()?;
    handle_identity(&file)
}

/// [`stable_identity`] of an already open file.
pub fn handle_identity(file: &std::fs::File) -> Option<FileIdentity> {
    let handle = HANDLE(file.as_raw_handle());
    let mut remote = FILE_REMOTE_PROTOCOL_INFO::default();
    let mut name = [0u16; 16];
    let mut id = FILE_ID_INFO::default();
    let mut basic = FILE_BASIC_INFO::default();
    // SAFETY: the handle and the sized output buffers live through each call.
    unsafe {
        // Succeeds only for files behind a redirector.
        let is_remote = GetFileInformationByHandleEx(
            handle,
            FileRemoteProtocolInfo,
            (&raw mut remote).cast(),
            size_of_val(&remote) as u32,
        )
        .is_ok();
        if is_remote {
            return None;
        }
        GetVolumeInformationByHandleW(handle, None, None, None, None, Some(&mut name)).ok()?;
        if !matches!(crate::wide::from_wide(&name).as_str(), "NTFS" | "ReFS") {
            return None;
        }
        GetFileInformationByHandleEx(handle, FileIdInfo, (&raw mut id).cast(), size_of_val(&id) as u32).ok()?;
        GetFileInformationByHandleEx(handle, FileBasicInfo, (&raw mut basic).cast(), size_of_val(&basic) as u32).ok()?;
    }
    Some(FileIdentity {
        volume: id.VolumeSerialNumber,
        id: id.FileId.Identifier,
        change_time: basic.ChangeTime,
        write_time: basic.LastWriteTime,
    })
}

/// Clears the hidden, system, temporary and offline attributes. Best-effort.
pub fn clear_hidden_attributes(path: &Path) {
    use windows::Win32::Storage::FileSystem::FILE_FLAGS_AND_ATTRIBUTES;
    const CLEARED: u32 = 0x2 | 0x4 | 0x100 | 0x1000;
    const NORMAL: u32 = 0x80;
    let wide = crate::wide::long_path(path);
    // SAFETY: `wide` is NUL-terminated and lives through both calls.
    unsafe {
        let attributes = GetFileAttributesW(PCWSTR(wide.as_ptr()));
        if attributes != u32::MAX && attributes & CLEARED != 0 {
            let kept = match attributes & !CLEARED {
                0 => NORMAL,
                kept => kept,
            };
            let _ = SetFileAttributesW(PCWSTR(wide.as_ptr()), FILE_FLAGS_AND_ATTRIBUTES(kept));
        }
    }
}
