//! Tells about the downloads of the plugins: what the status bar and the
//! taskbar button show, and the messages when one starts, ends or fails.
//!
//! The program takes the notes with `notes` and shows what `messages` makes of them.

use std::path::PathBuf;
use std::sync::OnceLock;
use std::sync::atomic::Ordering::Relaxed;
use std::time::{Duration, Instant};

use futures::channel::mpsc;

use crate::i18n::{tr, trf};
use crate::ops::{JOBS, JobKind};

/// Downloads left from the last time go on by themselves after a start.
const RESUMING: Duration = Duration::from_secs(15);

#[derive(Clone, Debug, PartialEq)]
pub enum What {
    Started,
    Done,
    Failed(String),
}

#[derive(Clone, Debug, PartialEq)]
pub struct Note {
    /// The same for all notes of one download.
    pub id: String,
    pub title: String,
    pub dest: PathBuf,
    pub what: What,
}

static NOTES: OnceLock<mpsc::UnboundedSender<Note>> = OnceLock::new();
static BEGAN: OnceLock<Instant> = OnceLock::new();

pub fn tell(note: Note) {
    let resuming = note.what == What::Started && BEGAN.get().is_none_or(|t| t.elapsed() < RESUMING);
    if let Some(tx) = NOTES.get().filter(|_| !resuming) {
        let _ = tx.unbounded_send(note);
    }
}

/// The notes from now on. Taken once, at the start of the program.
pub fn notes() -> mpsc::UnboundedReceiver<Note> {
    let (tx, rx) = mpsc::unbounded();
    let _ = NOTES.set(tx);
    let _ = BEGAN.set(Instant::now());
    rx
}

/// The running downloads together.
#[derive(Clone, Debug, PartialEq)]
pub struct Running {
    pub count: usize,
    /// The only one's name and what it says about itself.
    pub title: String,
    pub note: String,
    /// How much is done, 0..1; unknown for some.
    pub share: Option<f32>,
    pub paused: bool,
}

/// `None` when nothing is downloaded.
pub fn running() -> Option<Running> {
    let lock = |m: &std::sync::Mutex<String>| m.lock().unwrap_or_else(|e| e.into_inner()).clone();
    let jobs = JOBS.lock().unwrap_or_else(|e| e.into_inner());
    let all: Vec<_> = jobs.iter().filter(|j| j.kind == JobKind::Plugin && !j.finished.load(Relaxed)).collect();
    let share = |j: &crate::ops::Job| {
        let (done, total) = (j.done_bytes.load(Relaxed), j.total_bytes.load(Relaxed));
        (total > 0).then(|| (done as f32 / total as f32).min(1.))
    };
    // A torrent that is complete and only shared is not news.
    let open: Vec<_> = all.iter().filter(|j| share(j) != Some(1.)).collect();
    let first = open.first()?;
    let shares: Option<Vec<f32>> = open.iter().map(|j| share(j)).collect();
    Some(Running {
        count: open.len(),
        title: lock(&first.title),
        note: lock(&first.current),
        share: shares.map(|s| s.iter().sum::<f32>() / s.len() as f32),
        paused: open.iter().all(|j| j.paused.load(Relaxed)),
    })
}

impl Running {
    /// "file.zip · 43% · 5 MB/s" or "Downloads: 3 · 43%".
    pub fn label(&self) -> String {
        let percent = self.share.map(|s| format!("{}%", (s * 100.) as u32));
        let mut parts = Vec::new();
        if self.count == 1 {
            let mut name: String = self.title.chars().take(40).collect();
            if name.len() < self.title.len() {
                name.push('…');
            }
            parts.push(name);
            parts.extend(percent);
            parts.push(if self.paused { tr("пауза").to_string() } else { self.note.clone() });
        } else {
            parts.push(trf("Загрузок: {}", &[&self.count]));
            parts.extend(percent);
            if self.paused {
                parts.push(tr("пауза").to_string());
            }
        }
        parts.retain(|p| !p.is_empty());
        parts.join(" · ")
    }
}

/// One message for the user.
#[derive(Clone, Debug, PartialEq)]
pub struct Message {
    pub title: String,
    pub body: String,
    pub dest: PathBuf,
    pub failed: bool,
}

/// What to say about `notes`, as few messages as possible.
pub fn messages(notes: &[Note]) -> Vec<Message> {
    let of = |f: fn(&What) -> bool| notes.iter().filter(|n| f(&n.what)).collect::<Vec<_>>();
    let done = of(|w| *w == What::Done);
    let failed = of(|w| matches!(w, What::Failed(_)));
    let mut started = of(|w| *w == What::Started);
    started.retain(|s| !done.iter().chain(&failed).any(|n| n.id == s.id));
    let names = |list: &[&Note]| {
        let mut text = list.iter().take(3).map(|n| n.title.as_str()).collect::<Vec<_>>().join(", ");
        if list.len() > 3 {
            text.push('…');
        }
        text
    };
    let mut out = Vec::new();
    let mut add = |list: &[&Note], one: &str, many: String, body: String, failed: bool| {
        if let Some(first) = list.first() {
            let title = if list.len() == 1 { one.to_string() } else { many };
            out.push(Message { title, body, dest: first.dest.clone(), failed });
        }
    };
    add(&started, tr("Загрузка началась"), trf("Начато загрузок: {}", &[&started.len()]), names(&started), false);
    add(&done, tr("Загрузка завершена"), trf("Завершено загрузок: {}", &[&done.len()]), names(&done), false);
    let why = match failed.as_slice() {
        [Note { title, what: What::Failed(e), .. }] => format!("{title}: {e}"),
        list => names(list),
    };
    add(&failed, tr("Загрузка не удалась"), trf("Не удалось загрузок: {}", &[&failed.len()]), why, true);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn note(id: &str, what: What) -> Note {
        Note { id: id.into(), title: format!("{id}.zip"), dest: "/d".into(), what }
    }

    #[test]
    fn many_notes_make_few_messages() {
        // Over at once: the start is no news any more.
        let m = messages(&[note("a", What::Started), note("a", What::Done)]);
        assert_eq!(m.len(), 1);
        assert_eq!(m[0].body, "a.zip");
        let list: Vec<Note> = ["a", "b", "c", "d"].map(|i| note(i, What::Started)).into();
        let m = messages(&list);
        assert_eq!(m.len(), 1);
        assert!(m[0].title.contains('4') && m[0].body == "a.zip, b.zip, c.zip…", "{m:?}");
        let m = messages(&[note("a", What::Done), note("b", What::Failed("404".into())), note("c", What::Started)]);
        assert_eq!(m.iter().map(|m| m.failed).collect::<Vec<_>>(), [false, false, true]);
        assert_eq!(m[2].body, "b.zip: 404");
        assert!(messages(&[]).is_empty());
    }

    #[test]
    fn the_label_is_short() {
        let mut r = Running { count: 1, title: "x".repeat(60), note: "5 MB/s".into(), share: Some(0.439), paused: false };
        assert_eq!(r.label(), format!("{}… · 43% · 5 MB/s", "x".repeat(40)));
        (r.title, r.share, r.note) = ("a".into(), None, String::new());
        assert_eq!(r.label(), "a");
    }
}
