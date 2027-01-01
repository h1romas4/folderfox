//! File input shared with the standalone worker. Validate the opened handle,
//! since checking a path alone races with a replacement before open.
use std::fs::{File, OpenOptions};
use std::io::{self, Read};
use std::path::Path;

pub fn open(path: &Path) -> io::Result<File> {
    let mut opts = OpenOptions::new();
    opts.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        opts.custom_flags(libc::O_NONBLOCK | libc::O_NOCTTY);
    }
    let file = opts.open(path)?;
    if !file.metadata()?.is_file() {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "not a regular file"));
    }
    Ok(file)
}

pub fn read(path: &Path, cap: u64) -> io::Result<Vec<u8>> {
    let file = open(path)?;
    let len = file.metadata()?.len();
    if len > cap {
        return Err(io::ErrorKind::FileTooLarge.into());
    }
    let mut bytes = Vec::with_capacity(len.min(1 << 20) as usize);
    file.take(cap.saturating_add(1)).read_to_end(&mut bytes)?;
    if bytes.len() as u64 > cap {
        return Err(io::ErrorKind::FileTooLarge.into());
    }
    Ok(bytes)
}

/// Validate GLB lengths before the parser subtracts the header size.
/// Parsing a slice also avoids allocating based solely on a declared size.
pub fn parse_gltf(data: &[u8]) -> Result<gltf::Gltf, String> {
    if data.starts_with(b"glTF") {
        let len = data.get(8..12).and_then(|b| b.try_into().ok()).map(u32::from_le_bytes);
        if len.map(|n| n as usize) != Some(data.len()) {
            return Err("invalid GLB length".into());
        }
    }
    gltf::Gltf::from_slice(data).map_err(|e| e.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_inconsistent_glb_length() {
        for size in [0u32, 1, 11, u32::MAX] {
            let mut glb = b"glTF\x02\0\0\0".to_vec();
            glb.extend(size.to_le_bytes());
            assert!(parse_gltf(&glb).is_err());
        }
    }

    #[test]
    fn read_rejects_non_files_and_oversized_input() {
        let dir = tempfile::tempdir().unwrap();
        assert!(read(dir.path(), 3).is_err());
        let path = dir.path().join("test");
        std::fs::write(&path, b"abc").unwrap();
        assert_eq!(read(&path, 3).unwrap(), b"abc");
        assert_eq!(read(&path, 2).unwrap_err().kind(), io::ErrorKind::FileTooLarge);
    }

    #[cfg(unix)]
    #[test]
    fn fifo_and_symlink_are_rejected_without_a_writer() {
        let dir = tempfile::tempdir().unwrap();
        let fifo = dir.path().join("test.step");
        let link = dir.path().join("test.3mf");
        let name = std::ffi::CString::new(fifo.as_os_str().as_encoded_bytes()).unwrap();
        // SAFETY: name points to a live, NUL-terminated temporary pathname.
        assert_eq!(unsafe { libc::mkfifo(name.as_ptr(), 0o600) }, 0);
        std::os::unix::fs::symlink(&fifo, &link).unwrap();
        for path in [fifo, link] {
            assert_eq!(open(&path).unwrap_err().kind(), io::ErrorKind::InvalidInput);
        }
    }
}
