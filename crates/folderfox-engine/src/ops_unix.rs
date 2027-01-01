//! Shared Unix operations with desktop-specific clipboard and Trash backends.
use super::FileOp;
#[cfg(not(target_os = "macos"))]
pub(super) use super::freedesktop::{clipboard_forget, clipboard_get, clipboard_set, paste_content_as_file, trash};
#[cfg(target_os = "macos")]
pub(super) use crate::macos::{clipboard_forget, clipboard_get, clipboard_set, paste_content_as_file, trash};
use crate::i18n::tr;
use std::path::{Path, PathBuf};
use std::process::Command;

pub(super) fn open_wait_or_watch(path: &Path) -> super::OpenOutcome {
    #[cfg(target_os = "macos")]
    let (program, path) = (crate::macos::OPEN, crate::macos::operand(path));
    #[cfg(not(target_os = "macos"))]
    let program = "xdg-open";
    open_cmd_or_watch(program, &[path.as_os_str()], std::time::Duration::from_millis(1500))
}

fn open_cmd_or_watch(program: &str, args: &[&std::ffi::OsStr], initial_wait: std::time::Duration) -> super::OpenOutcome {
    use std::process::Stdio;
    use std::time::{Duration, Instant};
    let mut child = match Command::new(program)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
    {
        Ok(c) => c,
        Err(e) => return super::OpenOutcome::Failed(e.to_string()),
    };
    let deadline = Instant::now() + initial_wait;
    loop {
        match child.try_wait() {
            Ok(Some(status)) => {
                return match opener_result(status) {
                    Ok(()) => super::OpenOutcome::Done,
                    Err(e) => super::OpenOutcome::Failed(e),
                };
            }
            Ok(None) if Instant::now() >= deadline => {
                let (tx, rx) = futures::channel::oneshot::channel();
                let _ = std::thread::Builder::new().name("opener-reap".into()).spawn(move || {
                    let res = match child.wait() {
                        Ok(status) => opener_result(status),
                        Err(e) => Err(e.to_string()),
                    };
                    let _ = tx.send(res);
                });
                return super::OpenOutcome::Running { rx, recent: None };
            }
            Ok(None) => std::thread::sleep(Duration::from_millis(25)),
            Err(e) => return super::OpenOutcome::Failed(e.to_string()),
        }
    }
}

fn opener_result(status: std::process::ExitStatus) -> Result<(), String> {
    if status.success() {
        Ok(())
    } else if let Some(code) = status.code() {
        #[cfg(target_os = "macos")]
        return Err(crate::i18n::trf("open завершился с кодом {}", &[&code]));
        #[cfg(not(target_os = "macos"))]
        return Err(crate::i18n::trf("xdg-open завершился с кодом {}", &[&code]));
    } else {
        Err(tr("прервано").to_string())
    }
}

#[cfg(all(test, unix))]
#[test]
fn failed_opener_is_reported() {
    use std::os::unix::process::ExitStatusExt as _;
    assert!(opener_result(std::process::ExitStatus::from_raw(0)).is_ok());
    assert!(opener_result(std::process::ExitStatus::from_raw(3 << 8)).unwrap_err().contains('3'));
    assert!(opener_result(std::process::ExitStatus::from_raw(9)).is_err());
}

#[cfg(all(test, unix))]
#[test]
fn late_opener_failure_is_delivered() {
    use std::ffi::OsStr;
    let outcome = open_cmd_or_watch(
        "/bin/sh",
        &[OsStr::new("-c"), OsStr::new("sleep 0.25; exit 3")],
        std::time::Duration::from_millis(40),
    );
    match outcome {
        super::OpenOutcome::Running { rx, .. } => {
            let res = futures::executor::block_on(rx).expect("watcher channel closed");
            assert!(res.unwrap_err().contains('3'));
        }
        super::OpenOutcome::Done => panic!("expected Running, got Done"),
        super::OpenOutcome::Failed(e) => panic!("expected Running, got immediate Failed: {e}"),
    }
}

#[cfg(target_os = "macos")]
pub fn open(path: &Path) -> Result<(), String> {
    crate::macos::open(&[], &[path.to_owned()])
}

#[cfg(not(target_os = "macos"))]
pub fn open(path: &Path) -> Result<(), String> {
    let mut child = std::process::Command::new("xdg-open")
        .arg(path)
        .spawn()
        .map_err(|e| e.to_string())?;
    // Reap the child so it does not stay a zombie.
    std::thread::spawn(move || {
        let _ = child.wait();
    });
    Ok(())
}

pub fn file_op(op: FileOp, sources: &[PathBuf], dest: Option<&Path>) -> Result<(), String> {
    #[cfg(target_os = "linux")]
    if op == FileOp::DeletePermanently {
        let cancel = std::sync::atomic::AtomicBool::new(false);
        return crate::linux_ext::fast_delete_many(sources, &cancel);
    }
    for src in sources {
        let name = src.file_name().ok_or("bad name")?;
        let res = match op {
            FileOp::Copy | FileOp::Move => {
                let dest = dest.ok_or("no destination")?;
                // Never overwrite: an existing name gets " (копия)".
                let target = unique_target(dest, name);
                if op == FileOp::Copy {
                    copy_recursive(src, &target)
                } else {
                    match std::fs::rename(src, &target) {
                        // Another filesystem: copy, then remove the source.
                        Err(e) if e.kind() == std::io::ErrorKind::CrossesDevices => {
                            copy_recursive(src, &target).and_then(|()| remove(src))
                        }
                        other => other,
                    }
                }
            }
            FileOp::Recycle => trash(src).map_err(std::io::Error::other),
            FileOp::DeletePermanently => remove(src),
        };
        res.map_err(|e| format!("{}: {e}", src.display()))?;
    }
    Ok(())
}

/// Delete / trash as a job: permanent deletes count the files first and
/// report per removed entry, trashing reports per item.
pub fn delete_job(job: &super::Job, op: FileOp, sources: &[PathBuf]) -> Result<(), String> {
    use std::sync::atomic::Ordering::Relaxed;
    #[cfg(target_os = "linux")]
    if op == FileOp::DeletePermanently {
        *job.current.lock().unwrap_or_else(|e| e.into_inner()) = tr("подсчёт…").to_string();
        return crate::linux_ext::fast_delete_progress(
            sources,
            &|| !job.proceed(),
            Some(&job.total_files),
            Some(&job.done_files),
        );
    }
    #[cfg(target_os = "macos")]
    if op == FileOp::DeletePermanently {
        *job.current.lock().unwrap_or_else(|e| e.into_inner()) = tr("подсчёт…").to_string();
        return delete_tree_progress(
            sources,
            &|| job.proceed(),
            Some(&job.total_files),
            Some(&job.done_files),
            Some(&job.current),
        );
    }
    job.total_files.store(sources.len() as u64, Relaxed);
    for src in sources {
        if !job.proceed() {
            return Err(tr("отменено").into());
        }
        *job.current.lock().unwrap_or_else(|e| e.into_inner()) =
            src.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        match op {
            FileOp::Recycle => trash(src),
            _ => remove(src).map_err(|e| e.to_string()),
        }
        .map_err(|e| format!("{}: {e}", src.display()))?;
        job.done_files.fetch_add(1, Relaxed);
    }
    Ok(())
}

#[cfg(any(target_os = "macos", test))]
fn delete_tree_progress(
    sources: &[PathBuf],
    proceed: &dyn Fn() -> bool,
    total_files: Option<&std::sync::atomic::AtomicU64>,
    done_files: Option<&std::sync::atomic::AtomicU64>,
    current: Option<&std::sync::Mutex<String>>,
) -> Result<(), String> {
    use std::sync::atomic::Ordering::Relaxed;
    // Pass 1: count entries iteratively without following symlinks.
    let mut count = 0u64;
    let mut walk: Vec<PathBuf> = sources.iter().rev().cloned().collect();
    while let Some(path) = walk.pop() {
        if !proceed() {
            return Err(tr("отменено").into());
        }
        let Ok(meta) = std::fs::symlink_metadata(&path) else { continue };
        count += 1;
        if meta.is_dir() {
            if let Ok(rd) = std::fs::read_dir(&path) {
                for entry in rd.flatten() {
                    walk.push(entry.path());
                }
            }
        }
    }
    if let Some(total) = total_files {
        total.store(count, Relaxed);
    }
    // Pass 2: iterative post-order deletion with pause/cancel checks.
    let mut stack: Vec<(PathBuf, bool, bool)> = sources
        .iter()
        .rev()
        .filter_map(|p| {
            let meta = std::fs::symlink_metadata(p).ok()?;
            Some((p.clone(), meta.is_dir(), false))
        })
        .collect();
    while let Some((path, is_dir, entered)) = stack.pop() {
        if !proceed() {
            return Err(tr("отменено").into());
        }
        if is_dir && !entered {
            stack.push((path.clone(), true, true));
            let rd = match std::fs::read_dir(&path) {
                Ok(rd) => rd,
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
                Err(e) => return Err(format!("{}: {e}", path.display())),
            };
            for entry in rd {
                let entry = entry.map_err(|e| format!("{}: {e}", path.display()))?;
                let child = entry.path();
                let child_is_dir = std::fs::symlink_metadata(&child).is_ok_and(|m| m.is_dir());
                stack.push((child, child_is_dir, false));
            }
            continue;
        }
        if let Some(cur) = current {
            *cur.lock().unwrap_or_else(|e| e.into_inner()) =
                path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        }
        let res = if is_dir {
            std::fs::remove_dir(&path)
        } else {
            std::fs::remove_file(&path)
        };
        match res {
            Ok(()) => {
                if let Some(done) = done_files {
                    done.fetch_add(1, Relaxed);
                }
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(format!("{}: {e}", path.display())),
        }
    }
    Ok(())
}

#[cfg(test)]
#[test]
fn iterative_delete_reports_progress_respects_cancel_and_preserves_symlink_target() {
    use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
    let dir = tempfile::tempdir().unwrap();
    let outside = tempfile::tempdir().unwrap();
    let target_file = outside.path().join("keep.txt");
    std::fs::write(&target_file, b"keep").unwrap();

    let root = dir.path().join("tree");
    std::fs::create_dir_all(root.join("sub")).unwrap();
    std::fs::write(root.join("a.txt"), b"a").unwrap();
    std::fs::write(root.join("sub/b.txt"), b"b").unwrap();
    #[cfg(unix)]
    std::os::unix::fs::symlink(&target_file, root.join("link")).unwrap();

    let total = AtomicU64::new(0);
    let done = AtomicU64::new(0);
    let cur = std::sync::Mutex::new(String::new());
    delete_tree_progress(std::slice::from_ref(&root), &|| true, Some(&total), Some(&done), Some(&cur)).unwrap();
    assert!(!root.exists());
    assert!(target_file.exists(), "symlink target must not be deleted");
    assert!(total.load(Relaxed) >= 4);
    assert_eq!(done.load(Relaxed), total.load(Relaxed));

    let blocked = dir.path().join("blocked");
    std::fs::create_dir_all(&blocked).unwrap();
    std::fs::write(blocked.join("f.txt"), b"x").unwrap();
    let err = delete_tree_progress(std::slice::from_ref(&blocked), &|| false, Some(&total), Some(&done), Some(&cur));
    assert!(err.is_err());
    assert!(blocked.join("f.txt").exists());
}

fn remove(path: &Path) -> std::io::Result<()> {
    if std::fs::symlink_metadata(path)?.is_dir() {
        std::fs::remove_dir_all(path)
    } else {
        std::fs::remove_file(path)
    }
}

/// `dest/name`, or `name (копия)`, `name (копия 2)`... when taken.
pub(super) fn unique_target(dest: &Path, name: &std::ffi::OsStr) -> PathBuf {
    let first = dest.join(name);
    if std::fs::symlink_metadata(&first).is_err() {
        return first;
    }
    let name = name.to_string_lossy();
    let (stem, ext) = match name.rfind('.') {
        Some(i) if i > 0 => (&name[..i], &name[i..]),
        _ => (&name[..], ""),
    };
    (1..)
        .map(|n| {
            let suffix = crate::i18n::copy_suffix(n);
            dest.join(format!("{stem}{suffix}{ext}"))
        })
        .find(|p| std::fs::symlink_metadata(p).is_err())
        .unwrap()
}

fn copy_recursive(src: &Path, dst: &Path) -> std::io::Result<()> {
    let meta = std::fs::symlink_metadata(src)?;
    if meta.file_type().is_symlink() {
        #[cfg(unix)]
        return std::os::unix::fs::symlink(std::fs::read_link(src)?, dst);
        #[cfg(not(unix))]
        return std::fs::copy(src, dst).map(|_| ());
    }
    if meta.is_dir() {
        std::fs::create_dir(dst)?;
        for item in std::fs::read_dir(src)? {
            let item = item?;
            copy_recursive(&item.path(), &dst.join(item.file_name()))?;
        }
        Ok(())
    } else {
        std::fs::copy(src, dst).map(|_| ())
    }
}

pub fn resolve_shortcut(_: &Path) -> Option<PathBuf> {
    None
}

pub fn shell_verb(_: &Path, _: &str) -> Result<(), String> {
    Err(tr("только в Windows").into())
}

pub fn shell_op(_: FileOp, _: &[PathBuf], _: Option<&Path>) -> Result<(), String> {
    Err(tr("только в Windows").into())
}

pub fn shell_transfer_job(
    _: &std::sync::Arc<super::Job>,
    _: FileOp,
    _: &[PathBuf],
    _: &Path,
) -> Result<(), String> {
    Err(tr("только в Windows").into())
}

pub fn unique_name(path: &Path) -> PathBuf {
    super::unique_sibling(path)
}

pub fn shell_rename(_: &Path, _: &str) -> Result<(), String> {
    Err(tr("только в Windows").into())
}

pub fn shell_new_folder(_: &Path, _: &str) -> Result<(), String> {
    Err(tr("только в Windows").into())
}
