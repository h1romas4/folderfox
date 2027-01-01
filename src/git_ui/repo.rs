//! The Git window's state that needs the UI. Git commands and parsing are in
//! `folderfox_git::repo`.

use super::*;

pub use folderfox_git::repo::{RepoSummary, inspect_repo};
use folderfox_git::repo::new_file_patch;
pub(super) use folderfox_git::repo::{git_run, remote_host_label};

/// With `ask`, git may open a window for a name, password or passphrase: only
/// for commands the user started.
pub(super) fn git_run_asking(dir: &Path, args: &[&str], read_only: bool, ask: bool) -> Result<String, String> {
    folderfox_git::repo::git_run_prepared(dir, args, read_only, |cmd| {
        if ask {
            crate::askpass::offer(cmd);
        }
    })
}

/// The changes shown under a list.
#[derive(Clone)]
pub(super) struct DiffView {
    pub(super) title: String,
    /// Shown instead of the changes, or above them when a part is missing.
    pub(super) note: Option<String>,
    pub(super) files: Vec<DiffFile>,
    /// Every hunk as a patch of its own, and the line its button stands under.
    pub(super) hunks: Vec<(Vec<u8>, DiffLinePosition)>,
    /// The hunks are in the index already.
    pub(super) staged: bool,
    /// The file the changes belong to, when they can be staged by hunk.
    pub(super) path: Option<String>,
    /// The text of a file in conflict, as it was read.
    pub(super) conflict: Option<String>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Tab {
    Changes,
    History,
    /// Read-only historical folder browser.
    TimeMachine,
    Branches,
    Stashes,
    Tags,
    Trees,
    /// The authors of the lines of one file.
    Blame,
    Output,
}

/// Rows drawn at once per changed-files section; the rest is added on demand.
pub(super) const CHANGED_PAGE: usize = 250;

/// How many rows of a section are visible, and how many are still hidden.
pub(super) fn capped_window(total: usize, shown: usize) -> (usize, usize) {
    let visible = shown.min(total);
    (visible, total - visible)
}

impl DiffView {
    pub(super) fn note(title: String, note: String) -> Self {
        Self { title, note: Some(note), files: Vec::new(), hunks: Vec::new(), staged: false, path: None, conflict: None }
    }

    pub(super) fn new(title: String, patch: Result<git_data::Patch, String>) -> Self {
        let patch = match patch {
            Ok(patch) if patch.data.is_empty() => return Self::note(title, tr("(нет текстовых различий)").into()),
            Ok(patch) => patch,
            Err(e) => return Self::note(title, e),
        };
        let options = DiffParseOptions::new().truncated_hunks(patch.cut);
        match DiffFile::parse_with(&String::from_utf8_lossy(&patch.data), options) {
            Ok(files) if files.iter().all(DiffFile::is_binary) => Self::note(title, tr("(бинарный файл)").into()),
            Ok(files) => {
                let note = patch.cut.then(|| tr("Изменений слишком много: показано только начало.").to_string());
                Self { note, files, ..Self::note(title, String::new()) }
            }
            Err(e) => Self::note(title, e.to_string()),
        }
    }

    /// Offers the hunks of one file for the index, or out of it.
    fn with_hunks(mut self, patch: &[u8], path: &str, staged: bool) -> Self {
        if let [file] = &self.files[..] {
            self.hunks = git_data::hunks(patch)
                .into_iter()
                .filter_map(|hunk| {
                    let (side, line) = hunk_end(&hunk)?;
                    Some((hunk, DiffLinePosition::new(file.path().clone(), side, line)))
                })
                .collect();
            (self.staged, self.path) = (staged, Some(path.to_string()));
        }
        self
    }
}

/// The last line of a hunk: on the new side, or the old one when all is deleted.
pub(super) fn hunk_end(hunk: &[u8]) -> Option<(DiffSide, usize)> {
    let head = hunk.split(|b| *b == b'\n').find(|l| l.starts_with(b"@@ "))?;
    let head = String::from_utf8_lossy(head);
    let mut ranges = head.split(' ').skip(1);
    let mut range = |sign: char| -> Option<(usize, usize)> {
        let text = ranges.next()?.strip_prefix(sign)?;
        let (start, count) = text.split_once(',').unwrap_or((text, "1"));
        Some((start.parse().ok()?, count.parse().ok()?))
    };
    let (old, new) = (range('-')?, range('+')?);
    Some(if new.1 > 0 { (DiffSide::Modified, new.0 + new.1 - 1) } else { (DiffSide::Original, (old.0 + old.1).max(2) - 1) })
}

pub(super) fn load_file_diff(root: &Path, path: &str, staged: bool, untracked: bool) -> DiffView {
    if untracked {
        return DiffView::new(trf("{} (новый)", &[&path]), new_file_patch(root, path));
    }
    let title = if staged { trf("{} (индексировано)", &[&path]) } else { path.to_string() };
    let patch = git_data::file_patch(root, path, staged);
    let whole = patch.as_ref().ok().filter(|p| !p.cut).map(|p| p.data.clone());
    let view = DiffView::new(title, patch);
    match whole {
        Some(data) => view.with_hunks(&data, path, staged),
        None => view,
    }
}
