//! Finder integration. Calls may originate from GPUI background executors,
//! so each Foundation/AppKit operation gets its own autorelease pool.

use crate::i18n::{tr, trf};
use objc2::rc::{Retained, autoreleasepool};
use objc2::runtime::ProtocolObject;
use objc2_app_kit::{NSPasteboard, NSPasteboardWriting, NSWorkspace};
use objc2_foundation::{NSArray, NSFileManager, NSString, NSURL, ns_string};
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Mutex;

pub const OPEN: &str = "/usr/bin/open";

/// Ask Launch Services which bundles handle this particular document. Pass
/// the absolute bundle path back to open(1), even for duplicate app names.
pub fn apps_for(path: &Path) -> Vec<crate::apps::DesktopApp> {
    autoreleasepool(|_| {
        let Some(url) = NSURL::from_file_path(path) else {
            return Vec::new();
        };
        let apps = NSWorkspace::sharedWorkspace().URLsForApplicationsToOpenURL(&url);
        apps.iter()
            .filter_map(|url| {
                let path = url.to_file_path()?;
                if !path.is_absolute() || !path.extension()?.eq_ignore_ascii_case("app") {
                    return None;
                }
                Some(crate::apps::DesktopApp {
                    id: path.to_str()?.to_owned(),
                    name: path.file_stem()?.to_str()?.to_owned(),
                    path,
                    exec: String::new(),
                    mime: Vec::new(),
                    terminal: false,
                    icon: String::new(),
                })
            })
            .collect()
    })
}

/// Keep URLs intact and prevent a relative filename like `-a` being parsed
/// as an option by open(1). No shell or lossy string conversion is involved.
pub fn operand(path: &Path) -> PathBuf {
    if path.as_os_str().as_encoded_bytes().starts_with(b"-") {
        Path::new(".").join(path)
    } else {
        path.to_owned()
    }
}

pub fn open(flags: &[&str], paths: &[PathBuf]) -> Result<(), String> {
    let mut child = Command::new(OPEN)
        .args(flags)
        .args(paths.iter().map(|p| operand(p)))
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|e| e.to_string())?;
    // Reap the child off the UI thread so Launch Services never stalls GPUI.
    std::thread::spawn(move || {
        let _ = child.wait();
    });
    Ok(())
}

fn escape_applescript(s: &str) -> String {
    s.replace('\\', "\\\\").replace('"', "\\\"")
}

/// Open Terminal.app and run a trusted command string (e.g. `brew install ...`).
pub fn run_in_terminal(command: &str) -> Result<(), String> {
    if command.is_empty() || command.contains(['\0', '\r', '\n']) {
        return Err(tr("Недопустимый путь").into());
    }
    let script = format!(
        "tell application \"Terminal\"\nactivate\ndo script \"{}\"\nend tell",
        escape_applescript(command)
    );
    let mut child = Command::new("/usr/bin/osascript")
        .arg("-e")
        .arg(script)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|e| e.to_string())?;
    std::thread::spawn(move || {
        let _ = child.wait();
    });
    Ok(())
}

pub fn trash(path: &Path) -> Result<(), String> {
    // Never canonicalize the leaf. Trashing a symlink must leave its target
    // alone. Let Finder's API handle volume selection and name collisions.
    let path = std::path::absolute(path).map_err(|e| e.to_string())?;
    if path.file_name().is_none() {
        return Err(tr("Недопустимый путь").into());
    }
    autoreleasepool(|_| {
        let url =
            NSURL::from_file_path(&path).ok_or_else(|| tr("Недопустимый путь").to_string())?;
        NSFileManager::defaultManager()
            .trashItemAtURL_resultingItemURL_error(&url, None)
            .map_err(|e| e.localizedDescription().to_string())
    })
}

// Finder file URLs always mean copy. A move requires the exact pasteboard
// generation and the entire ordered selection from our own Cut command.
type CutState = Mutex<Option<(isize, Vec<PathBuf>)>>;
static CUT: CutState = Mutex::new(None);
const MAX_PATHS: usize = 100_000;

pub fn clipboard_forget() {
    *CUT.lock().unwrap_or_else(|e| e.into_inner()) = None;
}

pub fn clipboard_set(paths: &[PathBuf], cut: bool) -> Result<(), String> {
    autoreleasepool(|_| write_paths(&NSPasteboard::generalPasteboard(), &CUT, paths, cut))
}

fn write_paths(
    board: &NSPasteboard,
    cut_state: &CutState,
    paths: &[PathBuf],
    cut: bool,
) -> Result<(), String> {
    if paths.is_empty() || paths.len() > MAX_PATHS {
        return Err(tr("Недопустимый путь").into());
    }
    let mut objects: Vec<Retained<ProtocolObject<dyn NSPasteboardWriting>>> =
        Vec::with_capacity(paths.len());
    for path in paths {
        let url = NSURL::from_file_path(path)
            .filter(|_| path.is_absolute())
            .ok_or_else(|| tr("Недопустимый путь").to_string())?;
        objects.push(ProtocolObject::from_retained(url));
    }
    let mut state = cut_state.lock().unwrap_or_else(|e| e.into_inner());
    *state = None;
    let generation = board.clearContents();
    if !board.writeObjects(&NSArray::from_retained_slice(&objects)) {
        return Err(tr("Не удалось записать в буфер обмена").into());
    }
    if cut && generation == board.changeCount() {
        *state = Some((generation, paths.to_vec()));
    }
    Ok(())
}

fn file_path(value: &NSString) -> Option<PathBuf> {
    let url = NSURL::URLWithString(value)?;
    if !url.isFileURL()
        || url
            .host()
            .is_some_and(|h| !h.is_empty() && !h.to_string().eq_ignore_ascii_case("localhost"))
        || url.user().is_some()
        || url.password().is_some()
        || url.port().is_some()
        || url.query().is_some()
        || url.fragment().is_some()
    {
        return None;
    }
    url.to_file_path()
        .filter(|p| p.is_absolute() && p.file_name().is_some())
}

pub fn clipboard_get() -> Option<(Vec<PathBuf>, bool)> {
    autoreleasepool(|_| read_paths(&NSPasteboard::generalPasteboard(), &CUT))
}

fn read_paths(board: &NSPasteboard, cut_state: &CutState) -> Option<(Vec<PathBuf>, bool)> {
    let generation = board.changeCount();
    let items = board.pasteboardItems()?;
    if items.is_empty() || items.len() > MAX_PATHS {
        return None;
    }
    let mut paths = Vec::with_capacity(items.len());
    for item in items.iter() {
        let value = item.stringForType(ns_string!("public.file-url"))?;
        paths.push(file_path(&value)?);
    }
    if board.changeCount() != generation {
        return None;
    }
    let state = cut_state.lock().unwrap_or_else(|e| e.into_inner());
    let cut = state
        .as_ref()
        .is_some_and(|(n, selected)| *n == generation && *selected == paths);
    Some((paths, cut))
}

pub fn paste_content_as_file(dest: &Path) -> Result<Vec<PathBuf>, String> {
    let (data, ext) = autoreleasepool(|_| {
        let board = NSPasteboard::generalPasteboard();
        for (kind, ext) in [
            (ns_string!("public.png"), "png"),
            (ns_string!("public.utf8-plain-text"), "txt"),
        ] {
            if let Some(data) = board.dataForType(kind) {
                if data.is_empty() || data.len() > 128 * 1024 * 1024 {
                    return Err(tr("Не удалось прочитать буфер обмена").to_string());
                }
                return Ok((data.to_vec(), ext));
            }
        }
        Err(tr("В буфере нет файла, изображения или текста").to_string())
    })?;
    let mut file = tempfile::Builder::new()
        .prefix("clipboard_")
        .suffix(&format!(".{ext}"))
        .tempfile_in(dest)
        .map_err(|e| e.to_string())?;
    file.write_all(&data).map_err(|e| e.to_string())?;
    let (_, path) = file.keep().map_err(|e| trf("Ошибка: {}", &[&e]))?;
    Ok(vec![path])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cut_requires_the_same_pasteboard_owner_and_selection() {
        autoreleasepool(|_| {
            // Use a private board and private cut state, never the user's clipboard.
            let board = NSPasteboard::pasteboardWithUniqueName();
            let state = CutState::new(None);
            let paths = vec![PathBuf::from("/tmp/a #1"), PathBuf::from("/tmp/日本語")];
            assert!(write_paths(&board, &state, &[PathBuf::from("relative")], false).is_err());
            write_paths(&board, &state, &paths, true).unwrap();
            assert_eq!(read_paths(&board, &state), Some((paths.clone(), true)));
            let generation = board.changeCount();
            *state.lock().unwrap() = Some((generation, vec![paths[0].clone()]));
            assert_eq!(read_paths(&board, &state), Some((paths.clone(), false)));
            *state.lock().unwrap() = Some((generation, paths.clone()));
            write_paths(&board, &CutState::new(None), &paths, false).unwrap();
            assert_eq!(read_paths(&board, &state), Some((paths, false)));
            board.clearContents();
            assert!(read_paths(&board, &state).is_none());
        });
    }

    #[test]
    fn escapes_applescript_quotes_and_backslashes() {
        assert_eq!(escape_applescript(r#"a\b"c"#), r#"a\\b\"c"#);
    }

    #[test]
    fn open_never_treats_a_path_as_an_option() {
        assert_eq!(operand(Path::new("-a")), Path::new("./-a"));
        assert_eq!(
            operand(Path::new("https://example.org/a%20b")),
            Path::new("https://example.org/a%20b")
        );
    }

    #[test]
    fn only_local_file_urls_are_accepted() {
        autoreleasepool(|_| {
            assert_eq!(
                file_path(ns_string!("file:///Users/me/a%20b")),
                Some(PathBuf::from("/Users/me/a b"))
            );
            for value in [
                "file://other/tmp/a",
                "file:///",
                "https://example.org/a",
                "/tmp/b",
                "file:///tmp/x?q",
            ] {
                assert!(file_path(&NSString::from_str(value)).is_none(), "{value}");
            }
        });
    }
}
