//! Built-in Git UI: status/staging, inline colored diff, commit, history log,
//! branch management, stash, fetch/pull/push, and `git init`.

use crate::ui::{ButtonA11y as _, CenteredDialog as _, ResizableSpec};
use std::cell::Cell;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use gpui_kit::assets::IconName as Lucide;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::diff::{
    Diff, DiffAnnotation, DiffFile, DiffLinePosition, DiffMode, DiffParseOptions, DiffSide, DiffState,
};
use gpui_kit::component::input::{Input, InputState};
use gpui_kit::component::{ActiveTheme as _, Icon, IconName, Selectable as _, Sizable as _, WindowExt as _, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use crate::git_data;
use crate::i18n::{tr, trf};

mod branches;
mod more;

#[allow(unused_imports)]
pub use folderfox_core::vpath::git_page::{URI, is_page, page, target, title};

/// Opens the history of one file, or the authors of its lines.
pub fn open_file(path: &Path, blame: bool, window: &mut Window, cx: &mut App) {
    let path = path.to_path_buf();
    window
        .spawn(cx, async move |cx| {
            let found = cx
                .background_spawn(async move {
                    let root = path.ancestors().skip(1).find(|a| a.join(".git").exists())?;
                    let inside = path.strip_prefix(root).ok()?;
                    let mut parts = Vec::new();
                    for c in inside.components() {
                        parts.push(c.as_os_str().to_str()?.to_string());
                    }
                    let inside = parts.join("/");
                    Some((root.to_path_buf(), inside))
                })
                .await;
            if let Some((root, inside)) = found {
                let _ = cx.update(|window, cx| open_at(root, Some((inside, blame)), window, cx));
            }
        })
        .detach();
}

/// Debug builds: opens one tab with something picked in it, for screenshots.
#[cfg(debug_assertions)]
pub fn debug_open(dir: PathBuf, tab: String, window: &mut Window, cx: &mut App) {
    let dialog_size = std::rc::Rc::new(Cell::new((0., 0.)));
    let view = cx.new(|cx| {
        let mut v = GitModal::new(dir, window, cx);
        v.dialog_size = Some(dialog_size.clone());
        v
    });
    let shown = view.clone();
    let initial_h = (window.viewport_size().height - crate::ui::s(110.)).max(crate::ui::s(420.));
    window.open_resizable_centered_with_size(
        cx,
        ResizableSpec::new(size(crate::ui::s(960.), initial_h), size(crate::ui::s(640.), crate::ui::s(420.))),
        dialog_size,
        move |dialog, _, _| dialog.title(tr("Git-репозиторий")).child(shown.clone()),
    );
    cx.spawn(async move |cx| {
        for step in 0..2 {
            cx.background_executor().timer(std::time::Duration::from_millis(900)).await;
            view.update(cx, |this, cx| this.debug_show(&tab, step, cx));
        }
    })
    .detach();
}

fn open_at(dir: PathBuf, file: Option<(String, bool)>, window: &mut Window, cx: &mut App) {
    let dialog_size = std::rc::Rc::new(Cell::new((0., 0.)));
    let view = cx.new(|cx| {
        let mut view = GitModal::new(dir, window, cx);
        view.dialog_size = Some(dialog_size.clone());
        match file {
            Some((path, true)) => view.show_blame(path, cx),
            Some((path, false)) => view.show_history(Some(path), cx),
            None => {}
        }
        view
    });
    let initial_h = (window.viewport_size().height - crate::ui::s(110.)).max(crate::ui::s(420.));
    window.open_resizable_centered_with_size(
        cx,
        ResizableSpec::new(size(crate::ui::s(960.), initial_h), size(crate::ui::s(640.), crate::ui::s(420.))),
        dialog_size,
        move |dialog, _, _| dialog.title(tr("Git-репозиторий")).child(view.clone()),
    );
}

/// Applies syntax highlighting through the isolated preview worker, with a
/// per-installation call budget and size limits for diff fragments.
struct DiffHighlighter {
    dark: bool,
    calls: Arc<AtomicUsize>,
}

impl DiffHighlighter {
    fn new(dark: bool) -> Self {
        let calls = Arc::new(AtomicUsize::new(crate::viewers::code::DIFF_MAX_CALLS));
        Self { dark, calls }
    }

    fn is_dark(&self) -> bool {
        self.dark
    }

    fn reset(&self) {
        self.calls
            .store(crate::viewers::code::DIFF_MAX_CALLS, Ordering::Relaxed);
    }

    fn build(&self) -> impl Fn(&str, &str) -> Vec<(std::ops::Range<usize>, HighlightStyle)> + Send + Sync + 'static {
        let dark = self.dark;
        let calls = self.calls.clone();
        move |language, text| {
            crate::viewers::code::highlight_language_fragment(text, language, dark, &calls)
                .into_iter()
                .map(|(range, [r, g, b], bold, italic)| {
                    let color = gpui_kit::rgb((u32::from(r) << 16) | (u32::from(g) << 8) | u32::from(b));
                    (
                        range,
                        HighlightStyle {
                            color: Some(color.into()),
                            font_weight: bold.then_some(FontWeight::BOLD),
                            font_style: italic.then_some(FontStyle::Italic),
                            ..Default::default()
                        },
                    )
                })
                .collect()
        }
    }
}

/// Responsive layout tier driven by actual logical panel width (`panel_w / scale`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum LayoutMode {
    /// >= 820 logical px: side-by-side list + diff and full inline toolbars.
    Wide,
    /// 520..819 logical px: stacked vertical split and wrapped filter chips.
    Medium,
    /// < 520 logical px: single-column compact mode with diff back-navigation.
    Narrow,
}

impl LayoutMode {
    pub(super) fn from_logical_width(w: f32) -> Self {
        if w >= 820. {
            Self::Wide
        } else if w >= 520. {
            Self::Medium
        } else {
            Self::Narrow
        }
    }
}

pub struct GitModal {
    dir: PathBuf,
    embedded: bool,
    tab: Tab,
    /// Actual measured `(width, height)` in window px from the last paint pass.
    panel_size: std::rc::Rc<Cell<(f32, f32)>>,
    /// Live resized `(width, height)` of the host modal dialog surface, when opened via `open_at`.
    dialog_size: Option<std::rc::Rc<Cell<(f32, f32)>>>,
    summary: Arc<Mutex<Option<Arc<RepoSummary>>>>,
    load_error: Arc<Mutex<Option<String>>>,
    diff: Arc<Mutex<Option<Arc<DiffView>>>>,
    /// Count what was asked for, so a late answer to an old question is dropped.
    shown: Cell<u64>,
    refreshed: Cell<u64>,
    /// The repository check has answered at least once.
    loaded: Cell<bool>,
    /// Whether the repository is trusted; checked off the UI thread.
    trusted: Cell<Option<bool>>,
    shown_staged: usize,
    shown_unstaged: usize,
    diff_state: Entity<DiffState>,
    diff_highlighter: DiffHighlighter,
    output: Arc<Mutex<String>>,
    status_line: Arc<Mutex<(String, bool)>>,
    busy: Arc<AtomicBool>,
    commit_input: Entity<InputState>,
    branch_input: Entity<InputState>,
    more: more::More,
    _diff_sub: Subscription,
}

impl GitModal {
    /// Opens Git embedded inside a workspace tab (`git:///<folder>`).
    pub fn new_page(dir: PathBuf, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let mut this = Self::new(dir, window, cx);
        this.embedded = true;
        this
    }

    fn new(dir: PathBuf, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let summary = Arc::new(Mutex::new(None));
        let load_error = Arc::new(Mutex::new(None));
        let diff = Arc::new(Mutex::new(None));
        let output = Arc::new(Mutex::new(String::new()));
        let status_line = Arc::new(Mutex::new((String::new(), false)));
        let busy = Arc::new(AtomicBool::new(false));
        let commit_input =
            cx.new(|cx| InputState::new(window, cx).placeholder(tr("Сообщение коммита…")));
        let branch_input =
            cx.new(|cx| InputState::new(window, cx).placeholder(tr("Имя новой ветки…")));
        let diff_highlighter = DiffHighlighter::new(cx.theme().mode.is_dark());
        let hl = diff_highlighter.build();
        let diff_state = cx.new(move |cx| DiffState::new([], cx).with_syntax_highlighter(hl));
        // A conflict resolved there shows the button that saves the file.
        let _diff_sub = cx.observe(&diff_state, |_, _, cx| cx.notify());
        let m = Self {
            dir,
            embedded: false,
            tab: Tab::Changes,
            panel_size: std::rc::Rc::new(Cell::new((0., 0.))),
            dialog_size: None,
            summary,
            load_error,
            diff,
            shown: Cell::new(0),
            refreshed: Cell::new(0),
            loaded: Cell::new(false),
            trusted: Cell::new(None),
            shown_staged: CHANGED_PAGE,
            shown_unstaged: CHANGED_PAGE,
            diff_state,
            diff_highlighter,
            output,
            status_line,
            busy,
            commit_input,
            branch_input,
            more: more::More::new(window, cx),
            _diff_sub,
        };
        m.refresh(cx);
        m
    }

    fn work_dir(&self) -> PathBuf {
        self.summary
            .lock().unwrap_or_else(|e| e.into_inner())
            .as_ref()
            .map(|s| s.root.clone())
            .unwrap_or_else(|| self.dir.clone())
    }

    pub(crate) fn refresh(&self, cx: &mut Context<Self>) {
        let dir = self.dir.clone();
        let asked = self.refreshed.get() + 1;
        self.refreshed.set(asked);
        cx.spawn(async move |this, cx| {
            let (info, lists, trusted) = cx
                .background_executor()
                .spawn(async move {
                    let info = inspect_repo(&dir);
                    let lists = match &info {
                        Ok(Some(i)) => more::Lists::read(&i.root),
                        _ => more::Lists::default(),
                    };
                    let trusted = crate::gitcmd::repo_root(&dir).is_none_or(|r| crate::gitcmd::is_trusted(&r));
                    (info, lists, trusted)
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                if this.refreshed.get() != asked {
                    return;
                }
                match info {
                    Ok(info) => {
                        *this.summary.lock().unwrap_or_else(|e| e.into_inner()) = info.map(Arc::new);
                        *this.load_error.lock().unwrap_or_else(|e| e.into_inner()) = None;
                    }
                    Err(e) => {
                        *this.summary.lock().unwrap_or_else(|e| e.into_inner()) = None;
                        *this.load_error.lock().unwrap_or_else(|e| e.into_inner()) = Some(e);
                    }
                }
                this.loaded.set(true);
                this.trusted.set(Some(trusted));
                this.set_lists(lists, cx);
                cx.notify();
            });
        })
        .detach();
    }

    fn run_owned(&self, args: Vec<String>, read_only: bool, cx: &mut Context<Self>) {
        if self.busy.swap(true, Ordering::SeqCst) {
            return;
        }
        let dir = self.work_dir();
        let ask = crate::settings::General::get(cx).ui.feat_git_ask;
        let out_box = self.output.clone();
        let status_line = self.status_line.clone();
        let busy = self.busy.clone();
        let weak = cx.entity().downgrade();
        let preview = format!("git {}…", args.join(" "));
        *status_line.lock().unwrap_or_else(|e| e.into_inner()) = (preview.clone(), false);
        *out_box.lock().unwrap_or_else(|e| e.into_inner()) = preview;
        cx.notify();

        cx.spawn(async move |_, cx| {
            // One refresh below re-reads the repository after the command.
            let res = cx
                .background_executor()
                .spawn(async move {
                    let _activity = (!read_only).then(crate::ops::acquire_activity);
                    let refs: Vec<&str> = args.iter().map(String::as_str).collect();
                    git_run_asking(&dir, &refs, read_only, ask)
                })
                .await;
            match res {
                Ok(s) => {
                    let full = if s.trim().is_empty() { tr("Готово").to_string() } else { s };
                    let first = full.lines().next().unwrap_or(tr("Готово")).to_string();
                    *out_box.lock().unwrap_or_else(|e| e.into_inner()) = full;
                    *status_line.lock().unwrap_or_else(|e| e.into_inner()) = (first, false);
                }
                Err(e) => {
                    let first = e.lines().next().unwrap_or(tr("Ошибка")).to_string();
                    *out_box.lock().unwrap_or_else(|e| e.into_inner()) = format!("{}:\n{e}", tr("Ошибка"));
                    *status_line.lock().unwrap_or_else(|e| e.into_inner()) = (first, true);
                }
            }
            busy.store(false, Ordering::SeqCst);
            let _ = weak.update(cx, |this, cx| {
                this.refresh(cx);
                cx.notify();
            });
        })
        .detach();
    }

    fn run_git(&self, args: &[&str], read_only: bool, cx: &mut Context<Self>) {
        self.run_owned(args.iter().map(|s| (*s).to_string()).collect(), read_only, cx);
    }

    fn commit(&self, stage_all: bool, window: &mut Window, cx: &mut Context<Self>) {
        let msg = self.commit_input.read(cx).value().trim().to_string();
        if msg.is_empty() {
            *self.status_line.lock().unwrap_or_else(|e| e.into_inner()) = (tr("Введите сообщение коммита.").into(), true);
            cx.notify();
            return;
        }
        if self.busy.swap(true, Ordering::SeqCst) {
            return;
        }
        let dir = self.work_dir();
        let out_box = self.output.clone();
        let status_line = self.status_line.clone();
        let busy = self.busy.clone();
        let input = self.commit_input.clone();
        let amend = self.more.amend;
        let weak = cx.entity().downgrade();
        *status_line.lock().unwrap_or_else(|e| e.into_inner()) = (tr("Выполняется коммит…").into(), false);
        cx.notify();

        cx.spawn_in(window, async move |_, cx| {
            // The refresh in the update below reads the summary once.
            let res = cx
                .background_executor()
                .spawn(async move {
                    let _activity = crate::ops::acquire_activity();
                    if stage_all
                        && let Err(e) = git_run(&dir, &["add", "-A"], false)
                    {
                        return Err(e);
                    }
                    let args: &[&str] = if amend { &["commit", "--amend", "-m", &msg] } else { &["commit", "-m", &msg] };
                    git_run(&dir, args, false)
                })
                .await;
            let ok = res.is_ok();
            match res {
                Ok(s) => {
                    let first = s.lines().next().unwrap_or(tr("Коммит создан")).to_string();
                    *out_box.lock().unwrap_or_else(|e| e.into_inner()) = s;
                    *status_line.lock().unwrap_or_else(|e| e.into_inner()) = (first, false);
                }
                Err(e) => {
                    let first = e.lines().next().unwrap_or(tr("Ошибка коммита")).to_string();
                    *out_box.lock().unwrap_or_else(|e| e.into_inner()) = format!("{}:\n{e}", tr("Ошибка"));
                    *status_line.lock().unwrap_or_else(|e| e.into_inner()) = (first, true);
                }
            }
            busy.store(false, Ordering::SeqCst);
            let _ = cx.update(|window, cx| {
                if ok {
                    input.update(cx, |inp, cx| inp.set_value("", window, cx));
                }
                let _ = weak.update(cx, |this, cx| {
                    if ok {
                        this.hide();
                        this.more.amend = false;
                    }
                    this.refresh(cx);
                    cx.notify();
                });
            });
        })
        .detach();
    }

    /// Switches between a new commit and replacing the last one, whose message
    /// is put into the empty field.
    fn toggle_amend(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.more.amend = !self.more.amend;
        cx.notify();
        let typed = self.commit_input.read(cx).value().trim().to_string();
        if !self.more.amend {
            // A new commit does not get the message of the old one.
            if self.more.old_message.take().is_some_and(|old| old == typed) {
                self.commit_input.update(cx, |input, cx| input.set_value("", window, cx));
            }
            return;
        }
        if !typed.is_empty() {
            return;
        }
        let root = self.work_dir();
        cx.spawn_in(window, async move |this, cx| {
            let last = cx.background_executor().spawn(async move { git_data::message(&root, "HEAD") }).await;
            let _ = this.update_in(cx, |this, window, cx| {
                let Ok(last) = last else { return };
                if this.more.amend && this.commit_input.read(cx).value().trim().is_empty() {
                    this.commit_input.update(cx, |input, cx| input.set_value(last.clone(), window, cx));
                    this.more.old_message = Some(last);
                }
            });
        })
        .detach();
    }

    fn create_branch(&self, window: &mut Window, cx: &mut Context<Self>) {
        let name = self.branch_input.read(cx).value().trim().to_string();
        if !crate::gitcmd::branch_name_precheck(&name) {
            *self.status_line.lock().unwrap_or_else(|e| e.into_inner()) =
                (tr("Введите корректное имя ветки без пробелов.").into(), true);
            cx.notify();
            return;
        }
        self.branch_input.update(cx, |inp, cx| inp.set_value("", window, cx));
        self.run_owned(vec!["checkout".into(), "-b".into(), name], false, cx);
    }

    /// Puts the changes shown away, and those still being read.
    fn hide(&self) {
        self.shown.set(self.shown.get() + 1);
        *self.diff.lock().unwrap_or_else(|e| e.into_inner()) = None;
    }

    /// Loads changes off the UI thread and shows them.
    fn show(&self, load: impl FnOnce(&Path) -> DiffView + Send + 'static, cx: &mut Context<Self>) {
        let root = self.work_dir();
        let asked = self.shown.get() + 1;
        self.shown.set(asked);
        cx.spawn(async move |this, cx| {
            let view = cx.background_executor().spawn(async move { load(&root) }).await;
            let _ = this.update(cx, |this, cx| {
                if this.shown.get() != asked {
                    return;
                }
                this.set_diff_files(&view.files, cx);
                *this.diff.lock().unwrap_or_else(|e| e.into_inner()) = Some(Arc::new(view));
                cx.notify();
            });
        })
        .detach();
    }

    fn set_diff_files(&mut self, files: &[DiffFile], cx: &mut Context<Self>) {
        let dark = cx.theme().mode.is_dark();
        let reinstall = self.diff_highlighter.is_dark() != dark;
        if reinstall {
            self.diff_highlighter = DiffHighlighter::new(dark);
        }
        self.diff_highlighter.reset();
        let hl = reinstall.then(|| self.diff_highlighter.build());
        let files = files.to_vec();
        self.diff_state.update(cx, |state, cx| {
            if let Some(hl) = hl {
                state.set_files(std::iter::empty::<DiffFile>(), cx);
                state.set_syntax_highlighter(hl, cx);
            }
            state.set_files(files, cx);
        });
    }

    fn show_file_diff(&self, path: String, staged: bool, untracked: bool, cx: &mut Context<Self>) {
        self.show(move |root| load_file_diff(root, &path, staged, untracked), cx);
    }

    /// Moves hunk `ix` of the file shown into the index, or out of it.
    fn move_hunk(&self, ix: usize, cx: &mut Context<Self>) {
        let Some(view) = self.diff.lock().unwrap_or_else(|e| e.into_inner()).clone() else { return };
        let (Some((hunk, _)), Some(path)) = (view.hunks.get(ix).cloned(), view.path.clone()) else { return };
        if self.busy.swap(true, Ordering::SeqCst) {
            return;
        }
        let (root, asked) = (self.work_dir(), self.shown.get());
        cx.spawn(async move |this, cx| {
            let staged = view.staged;
            let done = cx
                .background_executor()
                .spawn(async move {
                    let _activity = crate::ops::acquire_activity();
                    git_data::apply_hunk(&root, &hunk, staged)
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                this.busy.store(false, Ordering::SeqCst);
                let line = match done {
                    Ok(()) if staged => (tr("Фрагмент снят с индекса").to_string(), false),
                    Ok(()) => (tr("Фрагмент добавлен в индекс").to_string(), false),
                    Err(e) => (e.lines().next().unwrap_or(tr("Ошибка")).to_string(), true),
                };
                *this.status_line.lock().unwrap_or_else(|e| e.into_inner()) = line;
                this.refresh(cx);
                // Unless something else was opened meanwhile.
                if this.shown.get() == asked {
                    this.show_file_diff(path, staged, false, cx);
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn render_diff_panel(&self, view: &DiffView, cx: &mut Context<Self>) -> AnyElement {
        let h = self.more.room * if view.conflict.is_some() { 0.95 } else { 0.52 };
        self.render_diff_panel_sized(view, h, cx)
    }

    fn render_diff_panel_sized(&self, view: &DiffView, diff_h: f32, cx: &mut Context<Self>) -> AnyElement {
        self.render_diff_panel_inner(view, Some(diff_h), 0., cx)
    }

    /// Flexible-height diff panel used inside fixed-height responsive History/Blame/Stash containers.
    fn render_diff_panel_fill(&self, view: &DiffView, min_h: f32, cx: &mut Context<Self>) -> AnyElement {
        self.render_diff_panel_inner(view, None, min_h, cx)
    }

    fn render_diff_panel_inner(
        &self,
        view: &DiffView,
        fixed_h: Option<f32>,
        min_h: f32,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let theme = cx.theme();
        let (border, muted, bg) = (theme.border, theme.muted_foreground, theme.secondary);
        let split = self.diff_state.read(cx).mode() == DiffMode::Split;
        let resolved = view.conflict.is_some()
            && view.path.as_ref().is_some_and(|p| self.diff_state.read(cx).resolved_text(p).is_some());
        let weak = cx.entity().downgrade();
        let label = if view.staged { tr("Убрать фрагмент из индекса") } else { tr("Фрагмент в индекс") };
        let marks = view.hunks.iter().enumerate().map(|(i, (_, at))| DiffAnnotation::line(("git-hunk", i), at.clone()));
        let body = Diff::new(&self.diff_state)
            .size_full()
            .annotations(marks)
            .render_annotation(move |mark, _, _| {
                let ix = match mark.id() {
                    ElementId::NamedInteger(_, ix) => *ix as usize,
                    _ => usize::MAX,
                };
                let weak = weak.clone();
                h_flex().px_2().py_1().child(Button::new(mark.id().clone()).xsmall().label(label).on_click(
                    move |_, _, cx| {
                        let _ = weak.update(cx, |this, cx| this.move_hunk(ix, cx));
                    },
                ))
            });
        v_flex()
            .when(fixed_h.is_none(), |d| d.flex_1().min_h(px(min_h)))
            .border_1()
            .border_color(border)
            .rounded_md()
            .overflow_hidden()
            .child(
                h_flex()
                    .flex_shrink_0()
                    .px_2()
                    .py_1()
                    .gap_1()
                    .bg(bg)
                    .border_b_1()
                    .border_color(border)
                    .items_center()
                    .child(
                        div().flex_1().min_w_0().truncate().text_xs().font_weight(FontWeight::MEDIUM).child(view.title.clone()),
                    )
                    .when(resolved, |d| {
                        d.child(
                            Button::new("git-save-conflict")
                                .xsmall()
                                .primary()
                                .label(tr("Сохранить и отметить решённым"))
                                .on_click(cx.listener(|this, _, _, cx| this.save_conflict(cx))),
                        )
                    })
                    .when(!view.files.is_empty() && view.conflict.is_none(), |d| {
                        d.child(
                            Button::new("git-diff-split")
                                .xsmall()
                                .ghost()
                                .icon(Lucide::Columns2)
                                .selected(split)
                                .label(tr("Рядом"))
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.diff_state.update(cx, |state, cx| {
                                        let split = state.mode() == DiffMode::Split;
                                        state.set_mode(if split { DiffMode::Unified } else { DiffMode::Split }, cx);
                                    });
                                    cx.notify();
                                })),
                        )
                    })
                    .child(
                        crate::ui::icon_close_btn("git-diff-close", tr("Закрыть просмотр")).on_click(cx.listener(
                            |this, _, _, cx| {
                                this.hide();
                                cx.notify();
                            },
                        )),
                    ),
            )
            .when_some(view.note.clone(), |d, note| {
                d.child(div().flex_shrink_0().p_2().text_xs().text_color(muted).child(note))
            })
            .when(!view.files.is_empty(), |d| {
                d.child(match fixed_h {
                    Some(diff_h) => div().h(px(diff_h)).text_xs().child(body),
                    None => div().flex_1().min_h_0().text_xs().child(body),
                })
            })
            .into_any_element()
    }

    /// Compact back-to-list header shown above a diff in narrow (`< 520 px`) mode.
    fn render_diff_back_bar(&self, cx: &mut Context<Self>) -> AnyElement {
        h_flex()
            .w_full()
            .items_center()
            .justify_between()
            .child(
                Button::new("git-diff-back")
                    .xsmall()
                    .ghost()
                    .icon(IconName::ArrowLeft)
                    .label(tr("Назад к списку"))
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.hide();
                        this.more.clear_picked();
                        cx.notify();
                    })),
            )
            .into_any_element()
    }
}

fn status_color(c: char, cx: &App) -> Hsla {
    let t = cx.theme();
    match c {
        'M' => t.warning,
        'A' | '?' => t.success,
        'D' | 'U' => t.danger,
        _ => t.info,
    }
}

impl GitModal {
    #[inline(never)]
    fn render_changes_tab(
        &self,
        repo: &RepoSummary,
        diff: Option<&DiffView>,
        room: f32,
        layout: LayoutMode,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let theme = cx.theme();
        let (muted, border, hover, danger) = (theme.muted_foreground, theme.border, theme.list_hover, theme.danger);
        let staged = &repo.staged;
        let unstaged = &repo.unstaged;
        let (staged_visible, staged_more) = capped_window(staged.len(), self.shown_staged);
        let (unstaged_visible, unstaged_more) = capped_window(unstaged.len(), self.shown_unstaged);
        let list_h = px(if diff.is_some() {
            (room * 0.36).max(crate::ui::sf(110.))
        } else {
            (room - crate::ui::sf(56.)).max(crate::ui::sf(120.))
        });
        let has_staged = !staged.is_empty();
        let no_conflicts = self.more.lists.conflicts.is_empty() && self.more.lists.conflicts_error.is_none();
        let has_unstaged = !unstaged.is_empty();

        let files_box = v_flex()
            .id("git-files-list")
            .h(list_h)
            .overflow_y_scroll()
            .border_1()
            .border_color(border)
            .rounded_md()
            .p_2()
            .gap_2()
            .when(!has_staged && !has_unstaged, |d| {
                d.child(
                    v_flex().gap_1().py_4().items_center().child(
                        div()
                            .text_sm()
                            .text_color(muted)
                            .child(tr("Рабочее дерево чистое — нет локальных изменений")),
                    ),
                )
            })
            .when(has_staged, |d| {
                d.child(
                    v_flex()
                        .gap_1()
                        .child(
                            h_flex()
                                .justify_between()
                                .items_center()
                                .child(
                                    div()
                                        .text_xs()
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(muted)
                                        .child(format!("{} ({})", tr("Индексировано"), staged.len())),
                                )
                                .child(
                                    Button::new("git-unstage-all")
                                        .xsmall()
                                        .ghost()
                                        .label(tr("Снять все"))
                                        .on_click(cx.listener(|this, _, _, cx| {
                                            this.run_git(&["reset", "HEAD"], false, cx);
                                        })),
                                ),
                        )
                        .children(staged.iter().take(staged_visible).enumerate().map(|(i, ch)| {
                            let p_diff = ch.path.clone();
                            let p_unstage = ch.path.clone();
                            h_flex()
                                .id(("git-st", i))
                                .px_2()
                                .py(crate::ui::s(2.))
                                .rounded_sm()
                                .gap_2()
                                .items_center()
                                .cursor_pointer()
                                .hover(move |s| s.bg(hover))
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    this.show_file_diff(p_diff.clone(), true, false, cx);
                                }))
                                .child(
                                    div()
                                        .w(crate::ui::s(16.))
                                        .font_family(cx.theme().mono_font_family.clone())
                                        .text_xs()
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_color(status_color(ch.status, cx))
                                        .child(ch.status.to_string()),
                                )
                                .child(div().flex_1().min_w_0().truncate().text_xs().child(ch.path.clone()))
                                .child(
                                    Button::new(("git-unstage", i))
                                        .xsmall()
                                        .ghost()
                                        .icon(IconName::Minus)
                                        .named_tooltip(tr("Убрать из индекса"))
                                        .on_click(cx.listener(move |this, _, _, cx| {
                                            cx.stop_propagation();
                                            this.run_owned(
                                                vec!["reset".into(), "HEAD".into(), "--".into(), git_data::literal(&p_unstage)],
                                                false,
                                                cx,
                                            );
                                        })),
                                )
                        }))
                        .when(staged_more > 0, |d| {
                            d.child(
                                h_flex().justify_center().py_1().child(
                                    Button::new("git-st-more")
                                        .xsmall()
                                        .ghost()
                                        .label(trf("Показать ещё: {}", &[&staged_more.min(CHANGED_PAGE)]))
                                        .on_click(cx.listener(|this, _, _, cx| {
                                            this.shown_staged += CHANGED_PAGE;
                                            cx.notify();
                                        })),
                                ),
                            )
                        }),
                )
            })
            .when(has_unstaged, |d| {
                d.child(
                    v_flex()
                        .gap_1()
                        .child(
                            h_flex()
                                .justify_between()
                                .items_center()
                                .child(
                                    div()
                                        .text_xs()
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(muted)
                                        .child(format!("{} ({})", tr("Не индексировано"), unstaged.len())),
                                )
                                .when(no_conflicts, |d| {
                                    d.child(
                                        Button::new("git-stage-all")
                                            .xsmall()
                                            .ghost()
                                            .label(tr("Добавить все"))
                                            .on_click(cx.listener(|this, _, _, cx| {
                                                this.run_git(&["add", "-A"], false, cx);
                                            })),
                                    )
                                }),
                        )
                        .children(unstaged.iter().take(unstaged_visible).enumerate().map(|(i, ch)| {
                            let p_diff = ch.path.clone();
                            let p_stage = ch.path.clone();
                            let p_disc = ch.path.clone();
                            let untracked = ch.untracked;
                            h_flex()
                                .id(("git-us", i))
                                .px_2()
                                .py(crate::ui::s(2.))
                                .rounded_sm()
                                .gap_2()
                                .items_center()
                                .cursor_pointer()
                                .hover(move |s| s.bg(hover))
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    this.show_file_diff(p_diff.clone(), false, untracked, cx);
                                }))
                                .child(
                                    div()
                                        .w(crate::ui::s(16.))
                                        .font_family(cx.theme().mono_font_family.clone())
                                        .text_xs()
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_color(status_color(ch.status, cx))
                                        .child(if ch.status == '?' { "U".into() } else { ch.status.to_string() }),
                                )
                                .child(div().flex_1().min_w_0().truncate().text_xs().child(ch.path.clone()))
                                .when(!untracked, |row| {
                                    row.child(
                                        Button::new(("git-disc", i))
                                            .xsmall()
                                            .ghost()
                                            .icon(Lucide::Undo2)
                                            .named_tooltip(tr("Откатить изменения"))
                                            .on_click(cx.listener(move |this, _, _, cx| {
                                                cx.stop_propagation();
                                                let path = p_disc.clone();
                                                this.ask_first(
                                                    trf("Отменить несохранённые в Git изменения файла {}?", &[&path]),
                                                    move |this, cx| {
                                                        let spec = git_data::literal(&path);
                                                        this.run_owned(vec!["checkout".into(), "--".into(), spec], false, cx)
                                                    },
                                                    cx,
                                                );
                                            })),
                                    )
                                })
                                .child(
                                    Button::new(("git-stage", i))
                                        .xsmall()
                                        .ghost()
                                        .icon(IconName::Plus)
                                        .named_tooltip(tr("Добавить в индекс"))
                                        .on_click(cx.listener(move |this, _, _, cx| {
                                            cx.stop_propagation();
                                            this.run_owned(
                                                vec!["add".into(), "--".into(), git_data::literal(&p_stage)],
                                                false,
                                                cx,
                                            );
                                        })),
                                )
                        }))
                        .when(unstaged_more > 0, |d| {
                            d.child(
                                h_flex().justify_center().py_1().child(
                                    Button::new("git-us-more")
                                        .xsmall()
                                        .ghost()
                                        .label(trf("Показать ещё: {}", &[&unstaged_more.min(CHANGED_PAGE)]))
                                        .on_click(cx.listener(|this, _, _, cx| {
                                            this.shown_unstaged += CHANGED_PAGE;
                                            cx.notify();
                                        })),
                                ),
                            )
                        }),
                )
            });

        let resolving = diff.is_some_and(|d| d.conflict.is_some());
        let amend = self.more.amend;
        // Its replacement would differ from what others already have.
        let sent = amend && repo.ahead == 0 && repo.branches.iter().any(|b| b.current && !b.upstream.is_empty());
        let amend_and_commit_btns = h_flex()
            .flex_wrap()
            .gap_2()
            .items_center()
            .child(
                Button::new("git-amend")
                    .small()
                    .ghost()
                    .selected(amend)
                    .label(tr("Исправить последний"))
                    .tooltip(tr("Заменить последний коммит вместо нового (git commit --amend)"))
                    .on_click(cx.listener(|this, _, window, cx| this.toggle_amend(window, cx))),
            )
            .when(amend && !has_staged, |d| {
                d.child(Button::new("git-commit-amend").small().primary().label(tr("Коммит")).on_click(
                    cx.listener(|this, _, window, cx| this.commit(false, window, cx)),
                ))
            })
            .when(has_staged, |d| {
                d.child(Button::new("git-commit").small().primary().label(tr("Коммит")).on_click(cx.listener(
                    |this, _, window, cx| {
                        this.commit(false, window, cx);
                    },
                )))
            })
            .when(!amend && !has_staged && has_unstaged, |d| {
                d.child(
                    Button::new("git-commit-all")
                        .small()
                        .primary()
                        .label(tr("Добавить все и коммит"))
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.commit(true, window, cx);
                        })),
                )
            });
        let commit_bar: AnyElement = if layout == LayoutMode::Narrow {
            v_flex()
                .w_full()
                .gap_1p5()
                .child(div().w_full().min_w_0().child(Input::new(&self.commit_input)))
                .child(amend_and_commit_btns)
                .into_any_element()
        } else {
            h_flex()
                .w_full()
                .flex_wrap()
                .gap_2()
                .items_center()
                .child(div().flex_1().min_w(crate::ui::s(180.)).child(Input::new(&self.commit_input)))
                .child(amend_and_commit_btns)
                .into_any_element()
        };

        let narrow_diff_only = layout == LayoutMode::Narrow && diff.is_some();
        v_flex()
            .gap_2()
            .when(!resolving && !narrow_diff_only, |d| d.child(files_box))
            .when(narrow_diff_only && !resolving, |d| d.child(self.render_diff_back_bar(cx)))
            .when_some(diff, |d, dv| {
                let panel = if narrow_diff_only {
                    let h = (self.more.room - crate::ui::sf(36.)).max(crate::ui::sf(200.));
                    self.render_diff_panel_sized(dv, h, cx)
                } else {
                    self.render_diff_panel(dv, cx)
                };
                d.child(panel)
            })
            .when(no_conflicts, |d| d.child(commit_bar))
            .when(sent, |d| {
                d.child(div().text_xs().text_color(danger).child(tr(
                    "Последний коммит уже отправлен: после исправления обычная отправка не пройдёт.",
                )))
            })
            .into_any_element()
    }

    #[inline(never)]
    fn render_branches_tab(&self, repo: &RepoSummary, room: f32, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme();
        let (muted, border, secondary) = (theme.muted_foreground, theme.border, theme.secondary);
        let extra_remotes = branches::extra_remotes(repo.branches.iter().map(|b| b.name.as_str()), &repo.remotes);

        v_flex()
            .gap_2()
            .child(
                h_flex()
                    .gap_2()
                    .child(div().flex_1().child(Input::new(&self.branch_input)))
                    .child(
                        Button::new("git-new-branch")
                            .small()
                            .primary()
                            .label(tr("Создать ветку"))
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.create_branch(window, cx);
                            })),
                    ),
            )
            .child(
                v_flex()
                    .id("git-branches-list")
                    .h(px(room - crate::ui::sf(40.)))
                    .overflow_y_scroll()
                    .border_1()
                    .border_color(border)
                    .rounded_md()
                    .p_2()
                    .gap_1()
                    .child(
                        div()
                            .text_xs()
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(muted)
                            .child(tr("Локальные ветки")),
                    )
                    .children(repo.branches.iter().enumerate().map(|(i, b)| {
                        let name_sw = b.name.clone();
                        let name_mg = b.name.clone();
                        let name_dl = b.name.clone();
                        h_flex()
                            .id(("git-br", i))
                            .px_2()
                            .py_1()
                            .rounded_sm()
                            .gap_2()
                            .items_center()
                            .when(b.current, |d| d.bg(secondary))
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .truncate()
                                    .text_xs()
                                    .font_weight(if b.current { FontWeight::SEMIBOLD } else { FontWeight::NORMAL })
                                    .child(if b.current { format!("● {}", b.name) } else { b.name.clone() }),
                            )
                            .when(!b.upstream.is_empty(), |row| {
                                row.child(div().text_xs().text_color(muted).child(b.upstream.clone()))
                            })
                            .when(!b.current, |row| {
                                row.child(
                                    Button::new(("git-sw", i))
                                        .xsmall()
                                        .label(tr("Переключить"))
                                        .on_click(cx.listener(move |this, _, _, cx| {
                                            this.run_owned(vec!["checkout".into(), name_sw.clone()], false, cx);
                                        })),
                                )
                                .child(
                                    Button::new(("git-mg", i))
                                        .xsmall()
                                        .ghost()
                                        .label(tr("Слить"))
                                        .tooltip("git merge")
                                        .on_click(cx.listener(move |this, _, _, cx| {
                                            this.run_owned(vec!["merge".into(), name_mg.clone()], false, cx);
                                        })),
                                )
                                .child(
                                    crate::ui::icon_close_btn(("git-dl", i), tr("Удалить ветку")).on_click(
                                        cx.listener(move |this, _, _, cx| {
                                            this.run_owned(vec!["branch".into(), "-d".into(), name_dl.clone()], false, cx);
                                        }),
                                    ),
                                )
                            })
                    }))
                    .when(!extra_remotes.is_empty(), |d| {
                        d.child(
                            div()
                                .pt_2()
                                .text_xs()
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(muted)
                                .child(tr("Удалённые ветки")),
                        )
                        .children(extra_remotes.into_iter().enumerate().map(|(i, r)| {
                            let r_tr = r.clone();
                            h_flex()
                                .id(("git-rm", i))
                                .px_2()
                                .py_1()
                                .gap_2()
                                .items_center()
                                .child(div().flex_1().min_w_0().truncate().text_xs().text_color(muted).child(r))
                                .child(
                                    Button::new(("git-track", i))
                                        .xsmall()
                                        .label(tr("Отслеживать"))
                                        .on_click(cx.listener(move |this, _, _, cx| {
                                            this.run_owned(
                                                vec!["checkout".into(), "--track".into(), r_tr.clone()],
                                                false,
                                                cx,
                                            );
                                        })),
                                )
                        }))
                    }),
            )
            .into_any_element()
    }

    #[inline(never)]
    fn render_output_tab(&self, out: String, room: f32, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme();
        let (muted, border) = (theme.muted_foreground, theme.border);
        v_flex()
            .gap_2()
            .child(
                h_flex().gap_2().child(
                    Button::new("git-status-sb")
                        .xsmall()
                        .label("git status -sb")
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.run_git(&["status", "-sb", crate::gitcmd::IGNORE_SUBMODULES], true, cx);
                        })),
                ),
            )
            .child(
                div()
                    .id("git-out")
                    .h(px(room - crate::ui::sf(30.)))
                    .overflow_y_scroll()
                    .border_1()
                    .border_color(border)
                    .rounded_md()
                    .p_2()
                    .text_xs()
                    .text_color(muted)
                    .child(if out.is_empty() {
                        tr("Здесь отображается вывод выполненных Git-команд.").to_string()
                    } else {
                        out
                    }),
            )
            .into_any_element()
    }
}

#[cfg(test)]
mod tests;

mod refs;
mod render;
mod repo;
mod time_machine;
pub use repo::*;
