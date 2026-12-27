//! Native read-only virtual disks. No shell command or file association is involved.
use std::path::Path;
use windows::Win32::Foundation::{CloseHandle, HANDLE};
use windows::Win32::Storage::Vhd::*;
use windows::core::PCWSTR;

pub fn set_attached(path: &Path, attach: bool) -> Result<(), String> {
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or_default();
    let device = match ext.to_ascii_lowercase().as_str() {
        "iso" => VIRTUAL_STORAGE_TYPE_DEVICE_ISO,
        "vhd" => VIRTUAL_STORAGE_TYPE_DEVICE_VHD,
        "vhdx" => VIRTUAL_STORAGE_TYPE_DEVICE_VHDX,
        _ => return Err(std::io::ErrorKind::InvalidInput.to_string()),
    };
    if !path.is_absolute() || !path.is_file() {
        return Err(std::io::ErrorKind::InvalidInput.to_string());
    }
    let kind = VIRTUAL_STORAGE_TYPE {
        DeviceId: device,
        VendorId: VIRTUAL_STORAGE_TYPE_VENDOR_MICROSOFT,
    };
    let params = OPEN_VIRTUAL_DISK_PARAMETERS {
        Version: OPEN_VIRTUAL_DISK_VERSION_1,
        Anonymous: OPEN_VIRTUAL_DISK_PARAMETERS_0 {
            Version1: OPEN_VIRTUAL_DISK_PARAMETERS_0_0 {
                RWDepth: OPEN_VIRTUAL_DISK_RW_DEPTH_DEFAULT,
            },
        },
    };
    let access = if attach {
        VIRTUAL_DISK_ACCESS_ATTACH_RO
    } else {
        VIRTUAL_DISK_ACCESS_DETACH
    };
    let wide = crate::wide::wide(path);
    let mut handle = HANDLE::default();
    // SAFETY: all input buffers live through these synchronous calls. Only
    // successful opens yield an owned handle, closed once after either action.
    unsafe {
        OpenVirtualDisk(
            &kind,
            PCWSTR(wide.as_ptr()),
            access,
            OPEN_VIRTUAL_DISK_FLAG_NONE,
            Some(&params),
            &mut handle,
        )
        .ok()
        .map_err(|e| e.to_string())?;
        let status = if attach {
            let options = ATTACH_VIRTUAL_DISK_PARAMETERS {
                Version: ATTACH_VIRTUAL_DISK_VERSION_1,
                ..Default::default()
            };
            AttachVirtualDisk(
                handle,
                None,
                ATTACH_VIRTUAL_DISK_FLAG_READ_ONLY | ATTACH_VIRTUAL_DISK_FLAG_PERMANENT_LIFETIME,
                0,
                Some(&options),
                None,
            )
        } else {
            DetachVirtualDisk(handle, DETACH_VIRTUAL_DISK_FLAG_NONE, 0)
        };
        let _ = CloseHandle(handle);
        status.ok().map_err(|e| e.to_string())
    }
}
