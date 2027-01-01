//! Small helpers behind Linux parity, without any decoder (and unit-tested on every OS):
//! - FreeDesktop `.trashinfo` parser & percent-decoding (`~/.local/share/Trash`)
//! - Fast 2-second TCP reachability probe (`probe_uri_reachable`) for SMB/SSH/FTP hosts
//! - Local cloud sync folder auto-discovery (Nextcloud, Dropbox, Yandex.Disk, etc.)

#![cfg_attr(windows, allow(dead_code))]

use std::net::{TcpStream, ToSocketAddrs};
#[cfg(any(test, target_os = "linux"))]
use std::path::{Path, PathBuf};
use std::time::Duration;

/// Parsed contents of a FreeDesktop `*.trashinfo` metadata file.
#[derive(Clone, Debug, PartialEq, Eq)]
#[cfg(any(test, target_os = "linux"))]
pub struct TrashInfo {
    pub original_path: PathBuf,
    pub deletion_date: String,
}

/// Parses a FreeDesktop `.trashinfo` file body (`[Trash Info]\nPath=...\nDeletionDate=...`).
#[cfg(any(test, target_os = "linux"))]
pub fn parse_trashinfo(text: &str, trash_root: &Path) -> Option<TrashInfo> {
    let mut in_section = false;
    let mut raw_path: Option<&str> = None;
    let mut deletion_date = String::new();
    for line in text.lines() {
        let t = line.trim();
        if t.starts_with('[') && t.ends_with(']') {
            in_section = t == "[Trash Info]";
            continue;
        }
        if !in_section {
            continue;
        }
        if let Some(p) = t.strip_prefix("Path=") {
            raw_path = Some(p);
        } else if let Some(d) = t.strip_prefix("DeletionDate=") {
            deletion_date = d.to_string();
        }
    }
    let decoded = percent_decode(raw_path?);
    if decoded.is_empty() || decoded.contains('\0') {
        return None;
    }
    let path = PathBuf::from(&decoded);
    if path.components().any(|c| matches!(c, std::path::Component::ParentDir)) {
        return None;
    }
    let original_path = if path.is_absolute() {
        path
    } else {
        let parent = trash_root.parent().unwrap_or(trash_root);
        let top = if parent.file_name().is_some_and(|n| n == ".Trash") {
            parent.parent().unwrap_or(parent)
        } else {
            parent
        };
        top.join(path)
    };
    Some(TrashInfo { original_path, deletion_date })
}

/// Decodes `%XX` sequences in a FreeDesktop Trash `Path=` entry.
pub fn percent_decode(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%'
            && i + 2 < bytes.len()
            && let (Some(hi), Some(lo)) = (hex_val(bytes[i + 1]), hex_val(bytes[i + 2]))
        {
            out.push((hi << 4) | lo);
            i += 3;
            continue;
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn hex_val(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

/// Fast non-hanging TCP reachability check for remote URI hosts (`smb://`, `sftp://`, `ftp://`).
pub fn probe_uri_reachable(uri: &str, timeout: Duration) -> bool {
    let Some((scheme, rest)) = uri.split_once("://") else {
        return true;
    };
    let default_port = match scheme.to_ascii_lowercase().as_str() {
        "smb" => 445u16,
        "sftp" | "ssh" => 22,
        "ftp" => 21,
        "ftps" => 990,
        _ => return true,
    };
    let authority = rest.split('/').next().unwrap_or("");
    let host_port = authority.rsplit('@').next().unwrap_or(authority);
    if host_port.is_empty() {
        return true;
    }
    let addr_str = if host_port.contains(':') && !host_port.ends_with(']') {
        host_port.to_string()
    } else {
        format!("{host_port}:{default_port}")
    };
    let Ok(addrs) = addr_str.to_socket_addrs() else {
        return false;
    };
    for addr in addrs {
        if TcpStream::connect_timeout(&addr, timeout).is_ok() {
            return true;
        }
    }
    false
}

/// Discovers common local cloud sync directories under `home` (used on Linux sidebar).
#[cfg(any(test, target_os = "linux"))]
pub fn discover_local_cloud_dirs(home: &Path) -> Vec<(String, PathBuf)> {
    const CANDIDATES: &[(&str, &str)] = &[
        ("Nextcloud", "Nextcloud"),
        ("ownCloud", "ownCloud"),
        ("Dropbox", "Dropbox"),
        ("Yandex.Disk", "Yandex.Disk"),
        ("Google Drive", "Google Drive"),
        ("Google Drive", "GoogleDrive"),
        ("Insync", "Insync"),
        ("OneDrive", "OneDrive"),
        ("MEGA", "MEGA"),
        ("pCloud", "pCloudDrive"),
        ("Cloudreve", "Cloudreve"),
        ("Immich", "Immich"),
    ];
    let mut out = Vec::new();
    for &(label, folder) in CANDIDATES {
        let p = home.join(folder);
        if p.is_dir() && !out.iter().any(|(_, existing)| existing == &p) {
            out.push((label.to_string(), p));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_freedesktop_trashinfo() {
        let info = parse_trashinfo(
            "[Trash Info]\nPath=/home/user/My%20Docs/%D0%BF%D1%80%D0%B8%D0%B2%D0%B5%D1%82.txt\nDeletionDate=2026-11-30T01:00:00\n",
            Path::new("/home/user/.local/share/Trash"),
        )
        .unwrap();
        assert_eq!(info.original_path, PathBuf::from("/home/user/My Docs/привет.txt"));
        assert_eq!(info.deletion_date, "2026-11-30T01:00:00");
    }

    #[test]
    fn discovers_local_cloud_dirs() {
        let tmp = std::env::temp_dir().join(format!("folderfox-cloud-discover-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        std::fs::create_dir_all(tmp.join("Nextcloud")).unwrap();
        std::fs::create_dir_all(tmp.join("Dropbox")).unwrap();
        let found = discover_local_cloud_dirs(&tmp);
        assert_eq!(found.len(), 2);
        assert_eq!(found[0].0, "Nextcloud");
        assert_eq!(found[1].0, "Dropbox");
        let _ = std::fs::remove_dir_all(&tmp);
    }
}
