//! Shared cross-platform utilities: config paths, atomic file writes,
//! bounded reads, URI encoding, linear glob matching, executable lookup on
//! `PATH`, and platform-aware path comparison.

//! Shared cross-platform utilities: config paths, atomic file writes,
//! bounded reads, URI encoding, linear glob matching, executable lookup, and
//! platform-aware path comparison.

use std::io::{Read as _, Write as _};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

static TMP_SEQ: AtomicU64 = AtomicU64::new(0);

/// Never probe or create portable settings inside a signed application bundle.
pub fn portable_exe_dir() -> Option<PathBuf> {
    let exe = std::env::current_exe().ok()?;
    portable_dir_for(&exe, cfg!(target_os = "macos")).map(Path::to_owned)
}

fn portable_dir_for(exe: &Path, macos: bool) -> Option<&Path> {
    let dir = exe.parent()?;
    if macos && dir.ends_with("Contents/MacOS")
        && dir.ancestors().nth(2)?.extension().is_some_and(|ext| ext.eq_ignore_ascii_case(std::ffi::OsStr::new("app")))
    {
        return None;
    }
    Some(dir)
}

/// A per-process temporary folder that stands in for the user's settings and
/// index while tests run, so they neither read nor rewrite the real ones.
/// `None` in the program itself; `FOLDERFOX_CONFIG_DIR` and
/// `FOLDERFOX_INDEX_DIR` still win.
pub fn test_sandbox() -> Option<&'static Path> {
    #[cfg(any(test, feature = "test-util"))]
    {
        static DIR: std::sync::OnceLock<Option<PathBuf>> = std::sync::OnceLock::new();
        DIR.get_or_init(|| {
            // `cargo build --all-targets` turns the feature on for the program
            // too: only a test binary may be redirected.
            if !std::env::current_exe().is_ok_and(|exe| is_test_binary(&exe)) {
                return None;
            }
            // A new private folder, never one that is already there. There is
            // no falling back to the user's own: a test run stops instead.
            Some(new_private_dir(&std::env::temp_dir()).expect("a temporary folder for the tests"))
        })
        .as_deref()
    }
    #[cfg(not(any(test, feature = "test-util")))]
    None
}

#[cfg(any(test, feature = "test-util"))]
fn new_private_dir(parent: &Path) -> std::io::Result<PathBuf> {
    #[cfg_attr(not(unix), allow(unused_mut))]
    let mut builder = std::fs::DirBuilder::new();
    #[cfg(unix)]
    std::os::unix::fs::DirBuilderExt::mode(&mut builder, 0o700);
    let stamp = std::time::UNIX_EPOCH.elapsed().map_or(0, |d| d.as_nanos());
    let mut last = std::io::Error::other("no name left");
    for n in 0..100u32 {
        let dir = parent.join(format!("folderfox-test-{}-{stamp:x}-{n}", std::process::id()));
        match builder.create(&dir) {
            Ok(()) => return Ok(dir),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => last = e,
            Err(e) => return Err(e),
        }
    }
    Err(last)
}

/// Cargo names test and benchmark binaries `<name>-<16 hex digits>`.
#[cfg(any(test, feature = "test-util"))]
fn is_test_binary(exe: &Path) -> bool {
    exe.file_stem()
        .and_then(|s| s.to_str())
        .and_then(|s| s.rsplit_once('-'))
        .is_some_and(|(_, hash)| hash.len() == 16 && hash.bytes().all(|b| b.is_ascii_hexdigit()))
}

/// `<config>/FolderFox` (or portable folder / `FOLDERFOX_CONFIG_DIR` override).
pub fn config_dir() -> Option<PathBuf> {
    let env_dir = std::env::var_os("FOLDERFOX_CONFIG_DIR")
        .filter(|d| !d.is_empty())
        .map(PathBuf::from)
        .or_else(|| test_sandbox().map(|d| d.join("config")));
    let exe_dir = portable_exe_dir();
    let default_dir = dirs::config_dir().map(|d| d.join("FolderFox"));
    crate::config::resolve_config_dir(env_dir.as_deref(), exe_dir.as_deref(), default_dir)
}

/// Loads JSON with AV-lock retries and automatic `.corrupt-<ts>` backup on parse failure.
pub fn load_json_resilient<T: serde::de::DeserializeOwned + Default>(path: &Path) -> T {
    crate::config::load_json_resilient(path)
}

/// Writes `bytes` to a unique sibling temp file and atomically renames it into
/// `path`. When `private` is true, Unix files are created with mode `0o600`.
///
/// Refuses (with an error) to replace a config that failed to load because of a
/// read error: the in-memory state came from defaults, so saving would destroy
/// the user's file. The temp file is fsynced before the rename and, on Unix,
/// the parent directory is fsynced best-effort afterwards.
pub fn write_bytes_atomic(path: &Path, bytes: &[u8], private: bool) -> std::io::Result<()> {
    let mut span = crate::perf::span("config_save");
    span.items(1);
    span.bytes(bytes.len() as u64);
    let result = replace_atomic(path, bytes, private);
    span.result(&result);
    result
}

fn replace_atomic(path: &Path, bytes: &[u8], private: bool) -> std::io::Result<()> {
    if crate::config::is_unreadable(path) {
        crate::debug_log!("refusing to overwrite unreadable config {}", path.display());
        return Err(std::io::Error::new(
            std::io::ErrorKind::PermissionDenied,
            "config file could not be read earlier; not overwriting it",
        ));
    }
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let seq = TMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let pid = std::process::id();
    let stem = path.file_name().and_then(|n| n.to_str()).unwrap_or("tmp");
    let tmp = path.with_file_name(format!(".{stem}.{pid}.{seq}.tmp"));

    let write_res = (|| -> std::io::Result<()> {
        let mut opts = std::fs::OpenOptions::new();
        opts.write(true).create_new(true);
        #[cfg(unix)]
        if private {
            use std::os::unix::fs::OpenOptionsExt as _;
            opts.mode(0o600);
        }
        let mut f = opts.open(&tmp)?;
        #[cfg(unix)]
        if private {
            use std::os::unix::fs::PermissionsExt as _;
            let _ = std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o600));
        }
        #[cfg(not(unix))]
        let _ = private;
        f.write_all(bytes)?;
        f.flush()?;
        f.sync_all()?;
        Ok(())
    })();

    if let Err(e) = write_res {
        let _ = std::fs::remove_file(&tmp);
        return Err(e);
    }

    for attempt in 0..4u32 {
        match std::fs::rename(&tmp, path) {
            Ok(()) => {
                #[cfg(unix)]
                if let Some(dir) = path.parent()
                    && let Ok(d) = std::fs::File::open(dir)
                {
                    let _ = d.sync_all();
                }
                return Ok(());
            }
            Err(e) if cfg!(windows) && e.kind() == std::io::ErrorKind::PermissionDenied && attempt < 3 => {
                std::thread::sleep(std::time::Duration::from_millis(8 * (attempt as u64 + 1)));
            }
            Err(e) => {
                let _ = std::fs::remove_file(&tmp);
                return Err(e);
            }
        }
    }
    Ok(())
}

/// Serializes `val` as pretty JSON and writes it atomically.
pub fn write_json_atomic<T: serde::Serialize>(path: &Path, val: &T, private: bool) -> std::io::Result<()> {
    let bytes = serde_json::to_vec_pretty(val).map_err(std::io::Error::other)?;
    write_bytes_atomic(path, &bytes, private)
}

/// Config files waiting for the writer thread, oldest first, one entry a path.
static QUEUED: std::sync::Mutex<Vec<(PathBuf, Vec<u8>)>> = std::sync::Mutex::new(Vec::new());
static QUEUED_WAKE: std::sync::Condvar = std::sync::Condvar::new();
/// Held while a queued file is written, so a flush waits for it.
static QUEUED_WRITE: std::sync::Mutex<()> = std::sync::Mutex::new(());

/// Writes the oldest queued file; false when nothing was waiting.
fn write_next_queued() -> bool {
    let _writing = QUEUED_WRITE.lock().unwrap_or_else(|e| e.into_inner());
    let job = {
        let mut queued = QUEUED.lock().unwrap_or_else(|e| e.into_inner());
        (!queued.is_empty()).then(|| queued.remove(0))
    };
    let Some((path, bytes)) = job else { return false };
    if let Err(e) = write_bytes_atomic(&path, &bytes, false) {
        eprintln!("saving {} failed: {e}", path.display());
    }
    true
}

/// [`write_json_atomic`] on a writer thread, for saves made from the window's
/// thread. A newer value of the same file replaces one still waiting. Call
/// [`flush_queued_writes`] before the process ends.
pub fn write_json_later<T: serde::Serialize>(path: &Path, val: &T) {
    static STARTED: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    let bytes = match serde_json::to_vec_pretty(val) {
        Ok(bytes) => bytes,
        Err(e) => return eprintln!("saving {} failed: {e}", path.display()),
    };
    {
        let mut queued = QUEUED.lock().unwrap_or_else(|e| e.into_inner());
        match queued.iter_mut().find(|(p, _)| p == path) {
            Some(waiting) => waiting.1 = bytes,
            None => queued.push((path.to_path_buf(), bytes)),
        }
        QUEUED_WAKE.notify_one();
    }
    let started = *STARTED.get_or_init(|| {
        std::thread::Builder::new()
            .name("config-save".into())
            .spawn(|| {
                loop {
                    let mut queued = QUEUED.lock().unwrap_or_else(|e| e.into_inner());
                    while queued.is_empty() {
                        queued = QUEUED_WAKE.wait(queued).unwrap_or_else(|e| e.into_inner());
                    }
                    drop(queued);
                    write_next_queued();
                }
            })
            .is_ok()
    });
    if !started {
        flush_queued_writes();
    }
}

/// Writes everything queued by [`write_json_later`] and waits for a write in
/// progress.
pub fn flush_queued_writes() {
    // A job is only taken under the write lock, so finding none there means
    // no write is in progress either.
    while write_next_queued() {}
}

/// Reads at most `max_bytes` from a regular file.
pub fn read_limited(path: &Path, max_bytes: u64) -> Result<Vec<u8>, String> {
    let meta = std::fs::metadata(path).map_err(|e| e.to_string())?;
    if !meta.is_file() {
        return Err("not a regular file".into());
    }
    if meta.len() > max_bytes {
        return Err(format!("file exceeds {} MB limit", (max_bytes >> 20).max(1)));
    }
    let f = std::fs::File::open(path).map_err(|e| e.to_string())?;
    let mut buf = Vec::with_capacity((meta.len() as usize).min(1 << 20));
    f.take(max_bytes + 1).read_to_end(&mut buf).map_err(|e| e.to_string())?;
    if buf.len() as u64 > max_bytes {
        return Err(format!("file exceeds {} MB limit", (max_bytes >> 20).max(1)));
    }
    Ok(buf)
}

/// Linear-time glob matcher supporting `*` and `?` over Unicode scalar values.
pub fn glob_match(pat: &str, text: &str) -> bool {
    let p: Vec<char> = pat.chars().collect();
    let t: Vec<char> = text.chars().collect();
    let (mut pi, mut ti) = (0usize, 0usize);
    let (mut star, mut back) = (None::<usize>, 0usize);
    while ti < t.len() {
        if pi < p.len() && (p[pi] == '?' || p[pi] == t[ti]) {
            pi += 1;
            ti += 1;
        } else if pi < p.len() && p[pi] == '*' {
            star = Some(pi);
            pi += 1;
            back = ti;
        } else if let Some(s) = star {
            pi = s + 1;
            back += 1;
            ti = back;
        } else {
            return false;
        }
    }
    while pi < p.len() && p[pi] == '*' {
        pi += 1;
    }
    pi == p.len()
}

/// Case-insensitive match of a name: substring, or a wildcard pattern when
/// the query has `*` or `?`.
pub fn name_matches(query: &str, name: &str) -> bool {
    if !query.contains(['*', '?']) {
        return name.contains(query);
    }
    glob_match(query, name)
}

/// A name safe to draw on one line: control characters (newlines, tabs and
/// the like) become a single space. Only for display; paths keep the raw name.
pub fn single_line_name(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut in_break = false;
    for c in s.chars() {
        if c.is_control() || matches!(c, '\u{2028}' | '\u{2029}') {
            if !in_break {
                out.push(' ');
                in_break = true;
            }
        } else {
            in_break = false;
            out.push(c);
        }
    }
    out
}

/// RFC 3986 `file://` URI with uppercase `%02X` percent-encoding (matches GLib/freedesktop).
pub fn file_uri(path: &Path) -> String {
    #[cfg(unix)]
    let raw: Vec<u8> = {
        use std::os::unix::ffi::OsStrExt as _;
        path.as_os_str().as_bytes().to_vec()
    };
    #[cfg(not(unix))]
    let raw: Vec<u8> = {
        let s = path.to_string_lossy().replace('\\', "/");
        if s.as_bytes().get(1) == Some(&b':') {
            format!("/{s}").into_bytes()
        } else {
            s.into_bytes()
        }
    };
    let mut out = String::with_capacity(7 + raw.len() * 2);
    out.push_str("file://");
    for &b in &raw {
        // glib's g_filename_to_uri set: thumbnail cache names are MD5s of it.
        if b.is_ascii_alphanumeric() || b"-_.!~*'()/&=:@+$,".contains(&b) {
            out.push(b as char);
        } else {
            use std::fmt::Write as _;
            let _ = write!(out, "%{b:02X}");
        }
    }
    out
}

/// Searches `PATH` (and on macOS the Homebrew folders) for an executable file
/// named `name`.
pub fn find_on_path(name: &str) -> Option<PathBuf> {
    if name.is_empty() {
        return None;
    }
    let path_var = std::env::var_os("PATH").unwrap_or_default();
    for dir in std::env::split_paths(&path_var) {
        // A relative folder would mean the current one.
        if !dir.is_absolute() {
            continue;
        }
        let candidate = dir.join(name);
        if is_executable(&candidate) {
            return Some(candidate);
        }
        #[cfg(windows)]
        if candidate.extension().is_none() {
            let exe = dir.join(format!("{name}.exe"));
            if is_executable(&exe) {
                return Some(exe);
            }
        }
    }
    #[cfg(target_os = "macos")]
    for dir in ["/opt/homebrew/bin", "/usr/local/bin"] {
        let candidate = Path::new(dir).join(name);
        if is_executable(&candidate) {
            return Some(candidate);
        }
    }
    None
}

pub fn is_executable(path: &Path) -> bool {
    let Ok(meta) = std::fs::metadata(path) else { return false };
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        meta.is_file() && meta.permissions().mode() & 0o111 != 0
    }
    #[cfg(not(unix))]
    {
        meta.is_file()
    }
}

/// Platform-aware path comparison (case-insensitive on Windows).
pub fn path_eq(a: &Path, b: &Path) -> bool {
    #[cfg(windows)]
    {
        path_key(a) == path_key(b)
    }
    #[cfg(not(windows))]
    {
        a == b
    }
}

/// Platform-aware `path.starts_with(base)` (case-insensitive on Windows).
pub fn path_starts_with(path: &Path, base: &Path) -> bool {
    #[cfg(windows)]
    {
        let mut pc = path.components();
        for bc in base.components() {
            let Some(c) = pc.next() else { return false };
            if c.as_os_str().to_string_lossy().to_lowercase() != bc.as_os_str().to_string_lossy().to_lowercase() {
                return false;
            }
        }
        true
    }
    #[cfg(not(windows))]
    {
        path.starts_with(base)
    }
}

/// Checks whether `path` is the same entry as any path in `bases` or lives
/// inside one of them, collecting `path`'s ancestor `(dev, ino)` IDs at most
/// once on Unix instead of repeating `stat` calls for every base.
pub fn path_inside_any(path: &Path, bases: &[PathBuf]) -> bool {
    if bases.is_empty() {
        return false;
    }
    if bases.iter().any(|base| path_starts_with(path, base)) {
        return true;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt as _;
        let mut ancestor_ids: Vec<(u64, u64)> = Vec::new();
        for (depth, ancestor) in path.ancestors().enumerate() {
            let meta = if depth == 0 {
                std::fs::symlink_metadata(ancestor)
            } else {
                std::fs::metadata(ancestor)
            };
            if let Ok(meta) = meta {
                ancestor_ids.push((meta.dev(), meta.ino()));
            }
        }
        for base in bases {
            if let Ok(base_meta) = std::fs::symlink_metadata(base) {
                let target = (base_meta.dev(), base_meta.ino());
                if ancestor_ids.contains(&target) {
                    return true;
                }
            } else {
                #[cfg(target_os = "macos")]
                if macos_case_insensitive_starts_with(path, base) {
                    return true;
                }
            }
        }
    }
    false
}

#[cfg(target_os = "macos")]
fn macos_case_insensitive_starts_with(path: &Path, base: &Path) -> bool {
    let mut pc = path.components();
    for bc in base.components() {
        let Some(c) = pc.next() else {
            return false;
        };
        if c.as_os_str().to_string_lossy().to_lowercase() != bc.as_os_str().to_string_lossy().to_lowercase() {
            return false;
        }
    }
    true
}

/// Checks whether `path` is the same entry as `base` or lives inside it.
/// Uses the fast lexical check first, then compares `(dev, ino)` across real
/// ancestors on Unix (catching APFS case-insensitivity and firmlinks/aliases
/// when paths exist) and case-insensitive components on macOS.
#[cfg(test)]
pub fn is_same_or_inside(path: &Path, base: &Path) -> bool {
    path_inside_any(path, &[base.to_path_buf()])
}

/// Canonical lookup key for a path or filename (lowercased on Windows).
pub fn path_key(p: &Path) -> String {
    let s = p.to_string_lossy();
    #[cfg(windows)]
    {
        s.to_lowercase()
    }
    #[cfg(not(windows))]
    {
        s.into_owned()
    }
}

/// Case-folds a file/folder name for key lookup (lowercased on Windows, exact on Unix).
pub fn name_key(name: &str) -> String {
    #[cfg(windows)]
    {
        name.to_lowercase()
    }
    #[cfg(not(windows))]
    {
        name.to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn queued_writes_keep_the_newest_value_and_are_flushed() {
        let dir = std::env::temp_dir().join(format!("folderfox-queued-{}", std::process::id()));
        let (a, b) = (dir.join("a.json"), dir.join("b.json"));
        for n in 0..20u32 {
            write_json_later(&a, &n);
        }
        write_json_later(&b, &"b");
        flush_queued_writes();
        assert_eq!(std::fs::read_to_string(&a).unwrap(), "19");
        assert_eq!(std::fs::read_to_string(&b).unwrap(), "\"b\"");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn portable_settings_skip_only_macos_app_bundles() {
        let bundled = Path::new("/Applications/FolderFox.app/Contents/MacOS/folderfox");
        assert_eq!(portable_dir_for(bundled, true), None);
        assert_eq!(portable_dir_for(bundled, false), bundled.parent());
        let standalone = Path::new("/tmp/FolderFox/Contents/MacOS/folderfox");
        assert_eq!(portable_dir_for(standalone, true), standalone.parent());
    }

    #[test]
    fn glob_linear_and_unicode() {
        assert!(glob_match("*.jpg", "photo.jpg"));
        assert!(!glob_match("*.jpg", "photo.png"));
        assert!(glob_match("файл-?.txt", "файл-1.txt"));
        assert!(!glob_match("файл-?.txt", "файл-12.txt"));
        // Pathological backtracking case for naive recursive matchers must return quickly.
        let pat = "*a*a*a*a*a*a*a*a*b";
        let text = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
        assert!(!glob_match(pat, text));
    }

    #[test]
    fn file_uri_uppercase_percent() {
        let p = Path::new("/tmp/тест 1.png");
        let u = file_uri(p);
        assert!(u.starts_with("file:///"));
        assert!(u.contains("%D1%82%D0%B5%D1%81%D1%82%201.png"), "uri was {u}");
    }

    #[test]
    fn atomic_write_and_limited_read() {
        let dir = std::env::temp_dir().join(format!("folderfox-util-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let file = dir.join("cfg.json");
        write_bytes_atomic(&file, b"{\"ok\":true}", true).unwrap();
        assert_eq!(read_limited(&file, 1024).unwrap(), b"{\"ok\":true}");
        assert!(read_limited(&file, 4).is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn atomic_write_refuses_unreadable_config() {
        let dir = std::env::temp_dir().join(format!("folderfox-util-unread-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("cfg.json");
        std::fs::write(&file, [0xff, 0xfe, 0x80]).unwrap();
        let _: std::collections::HashMap<String, String> = load_json_resilient(&file);
        assert!(write_json_atomic(&file, &1u32, false).is_err());
        assert_eq!(std::fs::read(&file).unwrap(), [0xff, 0xfe, 0x80]);
        crate::config::clear_unreadable(&file);
        write_json_atomic(&file, &1u32, false).unwrap();
        assert_eq!(std::fs::read_to_string(&file).unwrap().trim(), "1");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn path_prefix_and_eq() {
        #[cfg(windows)]
        {
            assert!(path_eq(Path::new(r"C:\Foo\Bar"), Path::new(r"c:\foo\bar")));
            assert!(path_starts_with(Path::new(r"c:\Users\Alice\Docs"), Path::new(r"C:\users\alice")));
            assert!(!path_starts_with(Path::new(r"C:\Users\Alice2"), Path::new(r"C:\Users\Alice")));
        }
        #[cfg(not(windows))]
        {
            assert!(!path_eq(Path::new("/tmp/Foo"), Path::new("/tmp/foo")));
            assert!(path_starts_with(Path::new("/tmp/a/b"), Path::new("/tmp/a")));
        }
    }

    #[test]
    fn is_same_or_inside_checks_file_ids() {
        let dir = tempfile::tempdir().unwrap();
        let base = dir.path().join("base");
        let sub = base.join("sub");
        let sibling = dir.path().join("base2");
        std::fs::create_dir_all(&sub).unwrap();
        std::fs::create_dir_all(&sibling).unwrap();
        assert!(is_same_or_inside(&base, &base));
        assert!(is_same_or_inside(&sub, &base));
        assert!(!is_same_or_inside(&sibling, &base));
        #[cfg(unix)]
        {
            let alias = dir.path().join("alias");
            std::os::unix::fs::symlink(&base, &alias).unwrap();
            // Even when lexical paths differ, an existing path under base matches via dev/ino.
            assert!(is_same_or_inside(&dir.path().join("base/./sub/missing"), &base));
            assert!(!is_same_or_inside(&alias, &base));
            // Resolving parent through a symlink to `base` matches `base` via dev/ino on ancestor.
            assert!(is_same_or_inside(&alias.join("sub"), &base));
        }
    }
}

#[cfg(test)]
mod sandbox_tests {
    use super::*;

    #[test]
    fn tests_never_use_the_real_settings_folder() {
        let sandbox = test_sandbox().expect("this is a test binary");
        if std::env::var_os("FOLDERFOX_CONFIG_DIR").is_none() {
            assert_eq!(config_dir(), Some(sandbox.join("config")));
        }
    }

    #[test]
    fn a_test_folder_is_never_one_that_was_there() {
        let parent = tempfile::tempdir().unwrap();
        let first = new_private_dir(parent.path()).unwrap();
        std::fs::write(first.join("kept"), b"x").unwrap();
        let second = new_private_dir(parent.path()).unwrap();
        assert_ne!(first, second);
        assert!(first.join("kept").exists());
    }

    #[test]
    fn only_cargo_test_binaries_are_redirected() {
        assert!(is_test_binary(Path::new("target/debug/deps/folderfox_core-0a1b2c3d4e5f6789")));
        assert!(is_test_binary(Path::new("folderfox-0a1b2c3d4e5f6789.exe")));
        assert!(!is_test_binary(Path::new("target/debug/folderfox")));
        assert!(!is_test_binary(Path::new("folderfox-preview-worker.exe")));
    }
}
