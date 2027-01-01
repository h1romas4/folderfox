//! Duplicate finder view. The search itself is in `folderfox_engine::dupes`.

use std::collections::HashSet;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::checkbox::Checkbox;
use gpui_kit::component::{ActiveTheme as _, Disableable as _, Sizable as _, WindowExt as _, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use crate::i18n::{tr, trf};
use crate::dupe_scan::{DupeGroup, scan_dupes};
use crate::{fs, ops};

#[derive(Default)]
struct ScanProgress {
    stage: u8,
    dirs: u64,
    files: u64,
    candidates: u64,
    hashed: u64,
    done: bool,
    /// Shared so that a frame does not copy every path.
    groups: Arc<Vec<DupeGroup>>,
}

struct StopOnDrop(Arc<AtomicBool>);
impl Drop for StopOnDrop {
    fn drop(&mut self) {
        self.0.store(true, Ordering::Relaxed);
    }
}

fn short_hex(bytes: &[u8; 32]) -> String {
    bytes[..6].iter().map(|b| format!("{b:02x}")).collect()
}

pub type RevealCallback = Rc<dyn Fn(PathBuf, &mut Window, &mut App)>;
pub type ChangedCallback = Rc<dyn Fn(&mut Window, &mut App)>;

/// Builds an embeddable duplicate finder view for `dir`.
pub fn open_view(
    dir: PathBuf,
    reveal: RevealCallback,
    on_changed: ChangedCallback,
    cx: &mut App,
) -> Entity<DupesView> {
    cx.new(|cx| DupesView::new(dir, reveal, on_changed, cx))
}

pub struct DupesView {
    dir: PathBuf,
    progress: Arc<Mutex<ScanProgress>>,
    _stop: StopOnDrop,
    selected: HashSet<PathBuf>,
    deleting: bool,
    scroll: ScrollHandle,
    _poll: Option<Task<()>>,
    reveal: RevealCallback,
    on_changed: ChangedCallback,
}

impl DupesView {
    fn new(
        dir: PathBuf,
        reveal: RevealCallback,
        on_changed: ChangedCallback,
        cx: &mut Context<Self>,
    ) -> Self {
        let cancel = Arc::new(AtomicBool::new(false));
        let progress = Arc::new(Mutex::new(ScanProgress::default()));
        let scan_dir = dir.clone();
        let scan_prog = progress.clone();
        let scan_cancel = cancel.clone();
        if std::thread::Builder::new()
            .name("folderfox-dupes".into())
            .spawn(move || {
                let groups = scan_dupes(&scan_dir, &scan_cancel, |stage, dirs, files, cand, hashed| {
                    let mut p = scan_prog.lock().unwrap_or_else(|e| e.into_inner());
                    p.stage = stage;
                    p.dirs = dirs;
                    p.files = files;
                    p.candidates = cand;
                    p.hashed = hashed;
                });
                let mut p = scan_prog.lock().unwrap_or_else(|e| e.into_inner());
                p.groups = Arc::new(groups);
                p.done = true;
            })
            .is_err()
        {
            progress.lock().unwrap_or_else(|e| e.into_inner()).done = true;
        }
        let watch = progress.clone();
        let poll = cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(Duration::from_millis(120)).await;
                let done = watch.lock().unwrap_or_else(|e| e.into_inner()).done;
                if this.update(cx, |_, cx| cx.notify()).is_err() || done {
                    break;
                }
            }
        });
        Self {
            dir,
            progress,
            _stop: StopOnDrop(cancel),
            selected: HashSet::new(),
            deleting: false,
            scroll: ScrollHandle::new(),
            _poll: Some(poll),
            reveal,
            on_changed,
        }
    }

    fn select_copies(&mut self, cx: &mut Context<Self>) {
        let p = self.progress.lock().unwrap_or_else(|e| e.into_inner());
        self.selected.clear();
        for g in p.groups.iter() {
            for f in g.files.iter().skip(1) {
                self.selected.insert(f.clone());
            }
        }
        cx.notify();
    }

    fn clear_selection(&mut self, cx: &mut Context<Self>) {
        self.selected.clear();
        cx.notify();
    }

    fn trash_selected(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.deleting || self.selected.is_empty() {
            return;
        }
        let selected = self.selected.clone();
        let progress = self.progress.clone();
        let paths: Vec<PathBuf> = self.selected.iter().cloned().collect();
        self.deleting = true;
        cx.notify();
        cx.spawn_in(window, async move |this, cx| {
            let sent = paths.clone();
            // Checks and deletion both read the disk, which may not answer.
            // `None`: refused; otherwise the result and the files now missing.
            let res = cx
                .background_spawn(async move {
                    let groups = progress.lock().unwrap_or_else(|e| e.into_inner()).groups.clone();
                    // Every group keeps at least one file that is still there
                    // with the scanned size: a fully checked group is refused,
                    // not emptied.
                    let orphaned = groups.iter().any(|g| {
                        g.files.iter().any(|f| selected.contains(f))
                            && !g.files.iter().any(|f| {
                                !selected.contains(f) && std::fs::metadata(f).is_ok_and(|m| m.len() == g.size)
                            })
                    });
                    if orphaned {
                        return None;
                    }
                    Some(ops::trash_paths(&sent).map(|()| {
                        groups
                            .iter()
                            .flat_map(|g| g.files.iter())
                            .filter(|f| std::fs::symlink_metadata(f).is_err())
                            .cloned()
                            .collect::<HashSet<PathBuf>>()
                    }))
                })
                .await;
            let _ = this.update_in(cx, |this, window, cx| {
                this.deleting = false;
                match res {
                    None => window.push_notification(tr("Оставьте хотя бы один файл в каждой группе"), cx),
                    Some(Ok(gone)) => {
                        let count = paths.len();
                        let trashed: HashSet<PathBuf> = paths.into_iter().collect();
                        {
                            let mut p = this.progress.lock().unwrap_or_else(|e| e.into_inner());
                            let groups = Arc::make_mut(&mut p.groups);
                            for g in groups.iter_mut() {
                                g.files.retain(|f| !trashed.contains(f) && !gone.contains(f));
                            }
                            groups.retain(|g| g.files.len() >= 2);
                        }
                        this.selected.retain(|f| !trashed.contains(f));
                        (this.on_changed)(window, cx);
                        window.push_notification(trf("Копии отправлены в корзину ({})", &[&count]), cx);
                    }
                    Some(Err(e)) => window.push_notification(crate::i18n::say(&e), cx),
                }
                cx.notify();
            });
        })
        .detach();
    }
}

impl Render for DupesView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let (border, muted, fg, accent) = (theme.border, theme.muted_foreground, theme.foreground, theme.accent);
        let (stage, dirs, files, cand, hashed, done, groups) = {
            let p = self.progress.lock().unwrap_or_else(|e| e.into_inner());
            (p.stage, p.dirs, p.files, p.candidates, p.hashed, p.done, p.groups.clone())
        };
        let total_wasted: u64 = groups
            .iter()
            .fold(0u64, |acc, g| acc.saturating_add(g.size.saturating_mul((g.files.len() - 1) as u64)));
        let status = if !done {
            match stage {
                2 => trf("Этап 2/3 · быстрая проверка ({}/{})", &[&hashed, &cand]),
                3 => trf("Этап 3/3 · полное содержимое ({}/{})", &[&hashed, &cand]),
                _ => trf("Этап 1/3 · обход папок (папок {}, файлов {})", &[&dirs, &files]),
            }
        } else if groups.is_empty() {
            tr("Дубликаты не найдены").to_string()
        } else {
            trf("Групп: {} · можно освободить {}", &[&groups.len(), &fs::format_size(total_wasted)])
        };
        let sel_count = self.selected.len();
        let dir = self.dir.clone();

        v_flex()
            .size_full()
            .flex_1()
            .min_h_0()
            .gap_3()
            .w_full()
            .child(
                h_flex()
                    .gap_2()
                    .items_center()
                    .child(div().flex_1().min_w_0().text_xs().text_color(muted).truncate().child(status))
                    .child(
                        Button::new("dupes-select-copies")
                            .xsmall()
                            .label(tr("Выбрать копии"))
                            .disabled(!done || groups.is_empty() || self.deleting)
                            .on_click(cx.listener(|this, _, _, cx| this.select_copies(cx))),
                    )
                    .child(
                        Button::new("dupes-clear")
                            .xsmall()
                            .label(tr("Снять выбор"))
                            .disabled(sel_count == 0 || self.deleting)
                            .on_click(cx.listener(|this, _, _, cx| this.clear_selection(cx))),
                    )
                    .child(
                        Button::new("dupes-trash")
                            .xsmall()
                            .danger()
                            .label(trf("В корзину ({})", &[&sel_count]))
                            .disabled(sel_count == 0 || self.deleting)
                            .on_click(cx.listener(|this, _, window, cx| this.trash_selected(window, cx))),
                    ),
            )
            .child(
                v_flex()
                    .id("dupes-list")
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .track_scroll(&self.scroll)
                    .gap_2()
                    .when(groups.is_empty() && !done, |d| {
                        d.child(div().py_6().text_sm().text_color(muted).child(tr("Сканирование…")))
                    })
                    .children(groups.iter().enumerate().map(|(gi, g)| {
                        let wasted = g.size.saturating_mul((g.files.len() - 1) as u64);
                        let header = trf(
                            "{} × {} (потери: {}) · {}",
                            &[&g.files.len(), &fs::format_size(g.size), &fs::format_size(wasted), &short_hex(&g.digest)],
                        );
                        v_flex()
                            .id(("dupe-group", gi))
                            .p_2()
                            .gap_1()
                            .rounded_md()
                            .border_1()
                            .border_color(border)
                            .child(div().text_xs().font_weight(FontWeight::SEMIBOLD).text_color(muted).child(header))
                            .children(g.files.iter().cloned().enumerate().map(|(fi, path)| {
                                let checked = self.selected.contains(&path);
                                let rel = path
                                    .strip_prefix(&dir)
                                    .map(|r| r.display().to_string())
                                    .unwrap_or_else(|_| path.display().to_string());
                                let p_chk = path.clone();
                                let p_rev = path;
                                h_flex()
                                    .id((gpui_kit::SharedString::from(format!("dupe-file-{gi}")), fi))
                                    .gap_2()
                                    .px_1()
                                    .py_0p5()
                                    .rounded_sm()
                                    .items_center()
                                    .hover(move |s| s.bg(accent))
                                    .child(
                                        Checkbox::new((gpui_kit::SharedString::from(format!("dupe-chk-{gi}")), fi))
                                            .checked(checked)
                                            .on_click(cx.listener(move |this, _, _, cx| {
                                                if !this.selected.remove(&p_chk) {
                                                    this.selected.insert(p_chk.clone());
                                                }
                                                cx.notify();
                                            })),
                                    )
                                    .child(
                                        div()
                                            .id((gpui_kit::SharedString::from(format!("dupe-path-{gi}")), fi))
                                            .flex_1()
                                            .min_w_0()
                                            .truncate()
                                            .text_xs()
                                            .text_color(fg)
                                            .cursor_pointer()
                                            .child(rel)
                                            .on_click(cx.listener(move |this, _, window, cx| {
                                                let reveal = this.reveal.clone();
                                                let target = p_rev.clone();
                                                window.close_dialog(cx);
                                                reveal(target, window, cx);
                                            })),
                                    )
                            }))
                    })),
            )
    }
}
