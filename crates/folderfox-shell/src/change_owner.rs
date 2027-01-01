//! One explicit Windows ownership change. Never called by deletion or retry.
#[cfg(windows)]
use crate::i18n::{tr, trf};
#[cfg(windows)]
use std::path::Path;

pub fn eligible_name(name: &str) -> bool {
    let b = name.as_bytes();
    b.len() > 3
        && b[0].is_ascii_alphabetic()
        && b[1..3] == *b":\\"
        && name.encode_utf16().count() < 260
        && name[3..].split('\\').all(|part| {
            !part.is_empty()
                && !part.ends_with(['.', ' '])
                && !part.contains([':', '/', '"', '*', '?', '<', '>', '|'])
                && !part.chars().any(char::is_control)
        })
}

#[cfg(windows)]
pub fn change(path: &Path) -> Result<(), String> {
    use std::os::windows::{fs::OpenOptionsExt, io::AsRawHandle};
    use windows::Win32::{
        Foundation::{CloseHandle, HANDLE, WAIT_OBJECT_0},
        Storage::FileSystem::*,
        System::{SystemInformation::GetSystemDirectoryW, Threading::*},
        UI::Shell::*,
    };
    use windows::core::{PCWSTR, w};
    let denied =
        || tr("Только для отдельных объектов на другом локальном диске без ссылок").to_string();
    let name = path
        .to_str()
        .filter(|n| eligible_name(n))
        .ok_or_else(denied)?;
    let wide = |s: &str| s.encode_utf16().chain(Some(0)).collect::<Vec<_>>();
    let root = wide(&name[..3]);
    // DRIVE_FIXED. Do not pass UNC, mapped network drives or device paths to UAC.
    if unsafe { GetDriveTypeW(PCWSTR(root.as_ptr())) } != 3 {
        return Err(denied());
    }
    let mut buffer = [0u16; 32768];
    let len = unsafe { GetSystemDirectoryW(Some(&mut buffer)) } as usize;
    if len == 0 || len >= buffer.len() {
        return Err(denied());
    }
    let system = String::from_utf16(&buffer[..len]).map_err(|_| denied())?;
    let pin = |p: &Path| {
        let file = std::fs::OpenOptions::new()
            .access_mode(0)
            .share_mode(FILE_SHARE_READ.0 | FILE_SHARE_WRITE.0)
            .custom_flags(FILE_FLAG_BACKUP_SEMANTICS.0 | FILE_FLAG_OPEN_REPARSE_POINT.0)
            .open(p)
            .map_err(|e| e.to_string())?;
        let mut info = BY_HANDLE_FILE_INFORMATION::default();
        unsafe { GetFileInformationByHandle(HANDLE(file.as_raw_handle()), &mut info) }
            .map_err(|e| e.to_string())?;
        Ok::<_, String>((file, info))
    };
    let (_, os) = pin(Path::new(&system))?;
    let mut pins = Vec::new();
    let mut current = std::path::PathBuf::from(&name[..3]);
    for part in name[3..].split('\\') {
        current.push(part);
        let (file, info) = pin(&current)?;
        if info.dwVolumeSerialNumber == os.dwVolumeSerialNumber
            || info.dwFileAttributes & FILE_ATTRIBUTE_REPARSE_POINT.0 != 0
            || (info.dwFileAttributes & FILE_ATTRIBUTE_DIRECTORY.0 == 0 && info.nNumberOfLinks != 1)
        {
            return Err(denied());
        }
        pins.push(file);
    }
    // Require a direct DOS drive path, excluding SUBST and device aliases.
    let actual = std::fs::canonicalize(path).map_err(|e| e.to_string())?;
    if !actual.to_str().is_some_and(|p| {
        p.strip_prefix(r"\\?\")
            .is_some_and(|s| s.eq_ignore_ascii_case(name))
    }) {
        return Err(denied());
    }
    let exe = wide(&format!("{system}\\takeown.exe"));
    let args = wide(&format!("/F \"{name}\""));
    let cwd = wide(&system);
    let _com = crate::winutil::ComGuard::sta();
    // Absolute system executable, no command interpreter, no recursion. Hold
    // all path components without delete sharing until the process exits.
    unsafe {
        let mut launch = SHELLEXECUTEINFOW {
            cbSize: std::mem::size_of::<SHELLEXECUTEINFOW>() as u32,
            fMask: SEE_MASK_NOCLOSEPROCESS | SEE_MASK_NOASYNC,
            lpVerb: w!("runas"),
            lpFile: PCWSTR(exe.as_ptr()),
            lpParameters: PCWSTR(args.as_ptr()),
            lpDirectory: PCWSTR(cwd.as_ptr()),
            ..Default::default()
        };
        ShellExecuteExW(&mut launch).map_err(|e| e.to_string())?;
        let h = launch.hProcess;
        if h.is_invalid() {
            return Err(denied());
        }
        let mut code = 1;
        let done = WaitForSingleObject(h, INFINITE) == WAIT_OBJECT_0
            && GetExitCodeProcess(h, &mut code).is_ok();
        let _ = CloseHandle(h);
        if !done || code != 0 {
            return Err(trf("Не удалось сменить владельца. Код: {}", &[&code]));
        }
    }
    Ok(())
}

#[test]
fn rejects_ambiguous_or_multiple_targets() {
    assert!(eligible_name(r"D:\Old Windows\résumé.txt"));
    for name in [
        r"D:\",
        r"D:\..\file",
        r"D:\a:*",
        r"D:\*",
        r"\\server\share\a",
        r"D:\a.",
        "D:\\a\" /R",
    ] {
        assert!(!eligible_name(name));
    }
}
