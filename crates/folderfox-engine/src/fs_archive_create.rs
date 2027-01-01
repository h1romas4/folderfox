//! Creating new archives, including RAR.

use super::*;

/// A name a new archive can get: zip, 7z or tar (plain or gz/bz2/xz/zst), and rar
/// when the external `rar` program is installed.
pub fn creatable(name: &str) -> bool {
    let lower = name.to_lowercase();
    lower.ends_with(".zip")
        || lower.ends_with(".7z")
        || stream_of(&lower).is_some_and(|(_, _, tar)| tar)
        || (lower.ends_with(".rar") && rar_binary().is_some())
}

/// True when a new archive of this name can be protected by a password
/// (zip and 7z: AES-256; rar: `-hp`). Tar formats have no encryption. The same
/// formats can be split into parts.
pub fn supports_password(name: &str) -> bool {
    let lower = name.to_lowercase();
    lower.ends_with(".zip") || lower.ends_with(".7z") || (lower.ends_with(".rar") && rar_binary().is_some())
}

/// The first `names` file that exists (and is executable on Unix) in `dirs`.
pub fn find_binary_in<I: IntoIterator<Item = PathBuf>>(dirs: I, names: &[&str]) -> Option<PathBuf> {
    for dir in dirs {
        for name in names {
            let cand = dir.join(name);
            let Ok(meta) = std::fs::metadata(&cand) else { continue };
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt as _;
                if meta.permissions().mode() & 0o111 == 0 {
                    continue;
                }
            }
            if meta.is_file() {
                return Some(cand);
            }
        }
    }
    None
}

/// Folders searched for `rar`: the PATH, and on Windows the WinRAR folders.
fn rar_search_dirs() -> Vec<PathBuf> {
    let mut dirs: Vec<PathBuf> =
        std::env::var_os("PATH").map(|p| std::env::split_paths(&p).collect()).unwrap_or_default();
    if cfg!(windows) {
        for var in ["ProgramFiles", "ProgramFiles(x86)"] {
            if let Some(base) = std::env::var_os(var) {
                dirs.push(PathBuf::from(base).join("WinRAR"));
            }
        }
    }
    dirs
}

/// The external `rar` program, looked up once.
pub fn rar_binary() -> Option<&'static Path> {
    static RAR: std::sync::OnceLock<Option<PathBuf>> = std::sync::OnceLock::new();
    let names: &[&str] = if cfg!(windows) { &["Rar.exe", "rar.exe"] } else { &["rar"] };
    RAR.get_or_init(|| find_binary_in(rar_search_dirs(), names)).as_deref()
}

/// Command line (without the program) that packs `sources` into `arc`.
/// The password is passed as `-hp<password>` (it also encrypts file names).
pub(super) fn rar_args(arc: &Path, sources: &[PathBuf], how: &Packing) -> Vec<std::ffi::OsString> {
    let mut args: Vec<std::ffi::OsString> = vec!["a".into(), "-ep1".into(), "-idq".into(), "-r".into()];
    args.push(format!("-m{}", how.level.rar_method()).into());
    if let Some(size) = how.volume {
        args.push(format!("-v{size}b").into());
    }
    if let Some(pw) = how.password() {
        args.push(format!("-hp{pw}").into());
    }
    args.push("--".into());
    args.push(arc.into());
    args.extend(sources.iter().map(|s| s.as_os_str().to_owned()));
    args
}

/// The parts `<name>.part1.rar`, `<name>.part2.rar`... of the rar `arc`.
fn rar_parts(arc: &Path) -> Vec<PathBuf> {
    let base = format!("{}.part", crate::util::name_key(&stem(arc)));
    let is_part = |p: &PathBuf| {
        let name = crate::util::name_key(&p.file_name().unwrap_or_default().to_string_lossy());
        name.strip_prefix(&base)
            .and_then(|n| n.strip_suffix(".rar").or_else(|| n.strip_suffix(".RAR")))
            .is_some_and(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()))
    };
    let dir = arc.parent().unwrap_or(Path::new(""));
    let mut parts: Vec<PathBuf> =
        std::fs::read_dir(dir).into_iter().flatten().flatten().map(|e| e.path()).filter(is_part).collect();
    parts.sort_by_key(|p| (p.as_os_str().len(), p.clone()));
    parts
}

/// Packs `sources` into the new rar archive `arc` with the external `rar`.
/// Progress is the growth of the archive file against the size of the
/// sources. On cancel or failure the partial archive is removed.
fn create_rar(arc: &Path, sources: &[PathBuf], how: &Packing, obs: &dyn Observer) -> Result<PathBuf, String> {
    use std::io::Read as _;
    use std::process::{Command, Stdio};
    let bin = rar_binary().ok_or_else(|| tr("не найден rar: установите WinRAR или rar").to_string())?;
    if let Some(taken) = rar_parts(arc).first().filter(|_| how.volume.is_some()) {
        return Err(trf("«{}» уже существует", &[&taken.file_name().unwrap_or_default().to_string_lossy()]));
    }
    obs.set_total(tree_totals(sources).0, 1);
    // Absolute paths: a name can then never read as a switch or "@listfile".
    let abs: Vec<PathBuf> = sources.iter().map(|s| std::path::absolute(s).unwrap_or_else(|_| s.clone())).collect();
    let arc_abs = std::path::absolute(arc).unwrap_or_else(|_| arc.to_path_buf());
    let mut cmd = Command::new(bin);
    cmd.args(rar_args(&arc_abs, &abs, how))
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt as _;
        cmd.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
    }
    let mut child = cmd.spawn().map_err(|e| format!("rar: {e}"))?;
    let mut stderr = child.stderr.take();
    let err_reader = std::thread::spawn(move || {
        let mut text = String::new();
        if let Some(e) = stderr.as_mut() {
            let _ = e.take(4096).read_to_string(&mut text);
        }
        text
    });
    let mut seen = 0u64;
    let outcome = loop {
        if obs.cancelled() {
            let _ = child.kill();
            let _ = child.wait();
            break Err(folderfox_archive::CANCELLED.to_string());
        }
        match child.try_wait() {
            Ok(Some(status)) => break Ok(status),
            Ok(None) => {}
            Err(e) => break Err(e.to_string()),
        }
        let written = if how.volume.is_some() { rar_parts(&arc_abs) } else { vec![arc_abs.clone()] };
        let len: u64 = written.iter().filter_map(|p| std::fs::metadata(p).ok()).map(|m| m.len()).sum();
        if len > seen {
            obs.bytes(len - seen);
            seen = len;
        }
        std::thread::sleep(Duration::from_millis(100));
    };
    let stderr_text = err_reader.join().unwrap_or_default();
    let result = match outcome {
        Ok(status) if status.success() => {
            obs.file_done();
            Ok(())
        }
        Ok(status) => {
            let detail = stderr_text.trim();
            Err(if detail.is_empty() { trf("rar завершился с кодом {}", &[&status.code().unwrap_or(-1)]) } else { detail.to_string() })
        }
        Err(e) => Err(e),
    };
    let parts = if how.volume.is_some() { rar_parts(&arc_abs) } else { Vec::new() };
    if result.is_err() {
        for p in parts.iter().chain([&arc_abs]) {
            let _ = std::fs::remove_file(p);
        }
    }
    result.map(|()| parts.into_iter().next().unwrap_or(arc_abs))
}

/// How a new archive is packed.
#[derive(Clone, Debug, Default)]
pub struct Packing {
    pub level: Level,
    /// zip, 7z and rar only; an empty one is none.
    pub password: Option<String>,
    /// Dictionary of a 7z in bytes; `None` goes by the level.
    pub dict: Option<u32>,
    /// Size of one part in bytes when the archive is split (zip, 7z, rar).
    pub volume: Option<u64>,
}

impl Packing {
    pub(super) fn password(&self) -> Option<&str> {
        self.password.as_deref().filter(|p| !p.is_empty())
    }
}

/// Packs `sources` into the new archive `arc`; its format comes from the
/// name (`creatable`).
#[cfg(test)]
pub fn create(arc: &Path, sources: &[PathBuf], level: Level) -> Result<(), String> {
    create_with(arc, sources, &Packing { level, ..Default::default() }, &NoObserver).map(|_| ())
}

/// `create` with a password, parts, progress and cancel. Returns the file to
/// open: `arc`, or its first part.
pub fn create_with(arc: &Path, sources: &[PathBuf], how: &Packing, obs: &dyn Observer) -> Result<PathBuf, String> {
    let mut span = folderfox_core::perf::span("archive.create");
    let result = create_inner(arc, sources, how, obs, &mut span);
    span.result(&result);
    if obs.cancelled() {
        span.outcome("cancelled");
    }
    result
}

fn create_inner(
    arc: &Path,
    sources: &[PathBuf],
    how: &Packing,
    obs: &dyn Observer,
    span: &mut folderfox_core::perf::Span,
) -> Result<PathBuf, String> {
    let name = arc.file_name().unwrap_or_default().to_string_lossy();
    if !creatable(&name) {
        return Err(tr("формат архива: .zip, .7z, .tar, .tar.gz, .tar.xz, .tar.zst или .tar.bz2").into());
    }
    if how.password().is_some() && !supports_password(&name) {
        return Err(tr("Этот формат не поддерживает пароль").into());
    }
    if how.volume.is_some() && !supports_password(&name) {
        return Err(tr("Этот формат не делится на части").into());
    }
    let first = folderfox_archive::volume::part_path(arc, 1);
    for taken in [Some(arc), how.volume.is_some().then_some(first.as_path())].into_iter().flatten() {
        if std::fs::symlink_metadata(taken).is_ok() {
            return Err(trf("«{}» уже существует", &[&taken.file_name().unwrap_or_default().to_string_lossy()]));
        }
    }
    if sources.iter().any(|s| crate::util::path_starts_with(arc, s)) {
        return Err(tr("нельзя добавить архив в самого себя").into());
    }
    let lower = name.to_lowercase();
    if lower.ends_with(".rar") {
        // Walked only for the log: rar counts for itself.
        if span.on() {
            let (bytes, files) = tree_totals(sources);
            span.items(files);
            span.bytes(bytes);
        }
        return create_rar(arc, sources, how, obs);
    }
    let (bytes, files) = tree_totals(sources);
    span.items(files);
    span.bytes(bytes);
    obs.set_total(bytes, files);
    if lower.ends_with(".7z") {
        let (plan, _) = plan_of(&mut BTreeSet::new(), "", sources)?;
        let tmp = part_of(arc, "part");
        let packing = folderfox_archive::sevenz::Packing {
            level: how.level.number(),
            dict: how.dict,
            password: how.password(),
        };
        let result = folderfox_archive::sevenz::create_observed(&tmp, &plan, packing, obs);
        replace_archive(arc, result)?;
    } else {
        add_with(arc, "", sources, how.level, how.password(), obs, None)?;
    }
    match how.volume {
        Some(size) => folderfox_archive::volume::split_file(arc, size, obs),
        None => Ok(arc.to_path_buf()),
    }
}

/// "archive.zip" → ".archive.zip.<pid>.<seq>.<nanos>.<tag>.tmp" next to it.
/// The archive writers create it exclusively and add a suffix on collision.
pub(super) fn part_of(arc: &Path, tag: &str) -> PathBuf {
    let seq = TMP_SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let pid = std::process::id();
    let nanos = SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.subsec_nanos());
    let name = arc.file_name().and_then(|n| n.to_str()).unwrap_or("arc");
    arc.with_file_name(format!(".{name}.{pid}.{seq}.{nanos}.{tag}.tmp"))
}

/// `base/name`, or `base/stem (копия)ext`, `(копия 2)`... when taken.
pub(super) fn free_inner(taken: &BTreeSet<String>, base: &str, name: &str) -> String {
    let join = |n: &str| if base.is_empty() { n.to_string() } else { format!("{base}/{n}") };
    let first = join(name);
    if !taken.contains(&first) {
        return first;
    }
    let (stem, ext) = match name.rfind('.') {
        Some(i) if i > 0 => (&name[..i], &name[i..]),
        _ => (name, ""),
    };
    (1..)
        .map(|n| {
            let suffix = crate::i18n::copy_suffix(n);
            join(&format!("{stem}{suffix}{ext}"))
        })
        .find(|c| !taken.contains(c))
        .unwrap_or(first)
}

/// Walks `src` into `plan`. Symlinks (to files or folders) are never followed
/// so creating an archive cannot silently exfiltrate target files outside the tree.
/// Anything that cannot be added is recorded in `skipped` and fails the pack.
pub(super) fn collect(
    src: &Path,
    name: &str,
    plan: &mut Vec<(PathBuf, String)>,
    depth: usize,
    skipped: &SkipCounts,
) -> Result<(), String> {
    if depth > 64 {
        skipped.note(SkipReason::TooDeep);
        return Ok(());
    }
    let meta = std::fs::symlink_metadata(src).map_err(|e| format!("{}: {e}", src.display()))?;
    if meta.file_type().is_symlink() {
        skipped.note(SkipReason::Symlink);
        return Ok(());
    }
    if let Some(why) = unsafe_reason(name) {
        skipped.note(why);
        return Ok(());
    }
    if meta.is_dir() {
        plan.push((src.to_path_buf(), format!("{name}/")));
        let rd = std::fs::read_dir(src).map_err(|e| format!("{}: {e}", src.display()))?;
        let mut kids: Vec<PathBuf> = Vec::new();
        for ent in rd {
            match ent {
                Ok(e) => kids.push(e.path()),
                Err(_) => skipped.note(SkipReason::Unreadable),
            }
        }
        kids.sort();
        for kid in kids {
            let kid_name = kid.file_name().unwrap_or_default().to_string_lossy().into_owned();
            collect(&kid, &format!("{name}/{kid_name}"), plan, depth + 1, skipped)?;
        }
    } else if meta.is_file() {
        plan.push((src.to_path_buf(), name.to_string()));
    } else {
        skipped.note(SkipReason::Special);
    }
    Ok(())
}

pub(super) fn add_zip(
    arc: &Path,
    tmp: &Path,
    plan: &[(PathBuf, String)],
    level: Level,
    password: Option<&str>,
    obs: &dyn Observer,
) -> Result<PathBuf, String> {
    folderfox_archive::zip_arc::write_plan_observed(arc, tmp, plan, level.number(), password, obs)
        .map_err(archive_err_plain)
}

pub(super) fn add_tar(
    arc: &Path,
    tmp: &Path,
    comp: Comp,
    plan: &[(PathBuf, String)],
    level: Level,
    obs: &dyn Observer,
) -> Result<PathBuf, String> {
    let plain = part_of(arc, "tar");
    folderfox_archive::tar_arc::write_plan_observed(arc, tmp, &plain, comp, plan, level.number(), obs)
}
