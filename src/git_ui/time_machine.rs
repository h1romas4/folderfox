//! Time machine: browsing the files of a past commit.

use super::*;
use super::more::when;
use crate::git_data::{Commit, TreeEntry};
use gpui_kit::component::Disableable as _;

/// State of the read-only Git Time Machine tab: history scrubber, historical
/// folder listing and preview of a file as of the selected commit.
#[derive(Default)]
pub(super) struct TimeMachine {
    tm_commits: Vec<Commit>,
    pub(super) tm_commits_loaded: bool,
    pub(super) tm_commits_loading: bool,
    pub(super) tm_commits_error: Option<String>,
    tm_index: usize,
    tm_dir: String,
    tm_dir_init: bool,
    tm_entries: Vec<TreeEntry>,
    tm_entries_truncated: bool,
    tm_loading: bool,
    tm_error: Option<String>,
    tm_selected_file: Option<String>,
    tm_mode_diff: bool,
    tm_preview_text: Option<String>,
    tm_preview_truncated: bool,
    tm_preview_loading: bool,
    tm_preview_error: Option<String>,
    tm_pending_commit: Option<Commit>,
    pub(super) tm_commits_asked: u64,
    tm_entries_asked: u64,
    tm_preview_asked: u64,
}

impl TimeMachine {
    /// Drops any selected file and invalidates an in-flight preview read.
    fn clear_preview(&mut self) {
        self.tm_preview_asked += 1;
        self.tm_selected_file = None;
        self.tm_preview_text = None;
        self.tm_preview_truncated = false;
        self.tm_preview_loading = false;
        self.tm_preview_error = None;
    }

    /// Places the scrubber on a commit requested from the History tab.
    fn apply_pending_commit(&mut self) {
        let Some(commit) = self.tm_pending_commit.take() else { return };
        if let Some(pos) = self.tm_commits.iter().position(|c| c.hash == commit.hash) {
            self.tm_index = pos;
        } else if !commit.hash.is_empty() {
            // Picked from an older page than the recent commits loaded here.
            self.tm_commits.push(commit);
            self.tm_index = self.tm_commits.len() - 1;
        }
    }
}

/// The pane's folder as a repo-relative forward-slash path ("" at the root).
fn tm_initial_dir(root: &Path, dir: &Path) -> String {
    let Ok(rel) = dir.strip_prefix(root) else { return String::new() };
    rel.components()
        .filter_map(|c| match c {
            std::path::Component::Normal(part) => Some(part.to_string_lossy().into_owned()),
            _ => None,
        })
        .collect::<Vec<_>>()
        .join("/")
}

impl GitModal {
    /// Opens the read-only Time Machine, optionally positioned at a commit.
    pub(super) fn open_time_machine(&mut self, at: Option<Commit>, cx: &mut Context<Self>) {
        self.tab = Tab::TimeMachine;
        self.hide();
        let root = self.work_dir();
        let base = self.dir.clone();
        {
            let tm = &mut self.more.tm;
            if !tm.tm_dir_init {
                tm.tm_dir = tm_initial_dir(&root, &base);
                tm.tm_dir_init = true;
            }
            tm.tm_pending_commit = at;
            if tm.tm_commits_loaded {
                tm.apply_pending_commit();
                tm.tm_index = tm.tm_index.min(tm.tm_commits.len().saturating_sub(1));
                tm.clear_preview();
            }
        }
        if self.more.tm.tm_commits_loaded {
            self.tm_reload_entries(cx);
        } else if !self.more.tm.tm_commits_loading {
            self.load_tm_commits(false, cx);
        }
        cx.notify();
    }

    pub(super) fn load_tm_commits(&mut self, force: bool, cx: &mut Context<Self>) {
        if !force && self.more.tm.tm_commits_loading {
            return;
        }
        let root = self.work_dir();
        let asked;
        {
            let tm = &mut self.more.tm;
            tm.tm_commits_loading = true;
            tm.tm_commits_error = None;
            tm.tm_commits_asked += 1;
            asked = tm.tm_commits_asked;
        }
        cx.notify();
        cx.spawn(async move |this, cx| {
            let res = cx.background_executor().spawn(async move { git_data::log(&root, 50) }).await;
            let _ = this.update(cx, |this, cx| {
                let ok = {
                    let tm = &mut this.more.tm;
                    if tm.tm_commits_asked != asked {
                        return;
                    }
                    tm.tm_commits_loading = false;
                    match res {
                        Ok(commits) => {
                            tm.tm_commits = commits;
                            tm.tm_commits_loaded = true;
                            tm.tm_commits_error = None;
                            tm.apply_pending_commit();
                            tm.tm_index = tm.tm_index.min(tm.tm_commits.len().saturating_sub(1));
                            tm.clear_preview();
                            true
                        }
                        Err(e) => {
                            tm.tm_commits_error = Some(e);
                            false
                        }
                    }
                };
                if ok {
                    this.tm_reload_entries(cx);
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn tm_retry_commits(&mut self, cx: &mut Context<Self>) {
        self.more.tm.tm_commits_error = None;
        self.load_tm_commits(true, cx);
        cx.notify();
    }

    fn tm_reload_entries(&mut self, cx: &mut Context<Self>) {
        let Some(commit) = self.more.tm.tm_commits.get(self.more.tm.tm_index).map(|c| c.hash.clone()) else {
            cx.notify();
            return;
        };
        let dir = self.more.tm.tm_dir.clone();
        let root = self.work_dir();
        let asked;
        {
            let tm = &mut self.more.tm;
            tm.tm_entries_asked += 1;
            asked = tm.tm_entries_asked;
            tm.tm_loading = true;
            tm.tm_error = None;
            tm.tm_entries.clear();
            tm.tm_entries_truncated = false;
            tm.clear_preview();
        }
        cx.notify();
        cx.spawn(async move |this, cx| {
            let res = cx
                .background_executor()
                .spawn(async move { git_data::list_tree(&root, &commit, &dir) })
                .await;
            let _ = this.update(cx, |this, cx| {
                let tm = &mut this.more.tm;
                if tm.tm_entries_asked != asked {
                    return;
                }
                tm.tm_loading = false;
                match res {
                    Ok((entries, cut)) => {
                        tm.tm_entries = entries;
                        tm.tm_entries_truncated = cut;
                        tm.tm_error = None;
                    }
                    Err(e) => {
                        tm.tm_entries.clear();
                        tm.tm_entries_truncated = false;
                        tm.tm_error = Some(e);
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn tm_step_commit(&mut self, delta: i32, cx: &mut Context<Self>) {
        let len = self.more.tm.tm_commits.len();
        if len == 0 {
            return;
        }
        let next = (self.more.tm.tm_index as i64 + i64::from(delta)).clamp(0, len as i64 - 1) as usize;
        if next == self.more.tm.tm_index {
            return;
        }
        self.more.tm.tm_index = next;
        self.tm_reload_entries(cx);
    }

    fn tm_navigate_dir(&mut self, dir: String, cx: &mut Context<Self>) {
        if self.more.tm.tm_dir == dir {
            return;
        }
        self.more.tm.tm_dir = dir;
        self.tm_reload_entries(cx);
    }

    fn tm_parent_dir(&mut self, cx: &mut Context<Self>) {
        let dir = self.more.tm.tm_dir.clone();
        if dir.is_empty() {
            return;
        }
        let parent = dir.rsplit_once('/').map_or("", |(p, _)| p).to_string();
        self.tm_navigate_dir(parent, cx);
    }

    fn tm_select_file(&mut self, path: String, cx: &mut Context<Self>) {
        let Some(commit) = self.more.tm.tm_commits.get(self.more.tm.tm_index).map(|c| c.hash.clone()) else {
            return;
        };
        self.more.tm.tm_selected_file = Some(path.clone());
        self.tm_load_preview(commit, path, cx);
        cx.notify();
    }

    fn tm_load_preview(&mut self, commit: String, rel_path: String, cx: &mut Context<Self>) {
        let root = self.work_dir();
        let mode_diff = self.more.tm.tm_mode_diff;
        let asked;
        {
            let tm = &mut self.more.tm;
            tm.tm_preview_asked += 1;
            asked = tm.tm_preview_asked;
            tm.tm_preview_loading = true;
            tm.tm_preview_text = None;
            tm.tm_preview_truncated = false;
            tm.tm_preview_error = None;
        }
        cx.notify();
        cx.spawn(async move |this, cx| {
            let res = cx
                .background_executor()
                .spawn(async move {
                    if mode_diff {
                        git_data::diff_file_with_working_tree(&root, &commit, &rel_path)
                    } else {
                        let (bytes, cut) = git_data::show_file_at(&root, &commit, &rel_path, 256 * 1024)?;
                        let binary = bytes[..bytes.len().min(8192)].contains(&0);
                        let text = if binary {
                            tr("(бинарный файл)").to_string()
                        } else {
                            String::from_utf8_lossy(&bytes).into_owned()
                        };
                        Ok((text, cut && !binary))
                    }
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                let tm = &mut this.more.tm;
                if tm.tm_preview_asked != asked {
                    return;
                }
                tm.tm_preview_loading = false;
                match res {
                    Ok((text, cut)) => {
                        tm.tm_preview_text = Some(text);
                        tm.tm_preview_truncated = cut;
                        tm.tm_preview_error = None;
                    }
                    Err(e) => {
                        tm.tm_preview_text = None;
                        tm.tm_preview_truncated = false;
                        tm.tm_preview_error = Some(e);
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn tm_set_mode(&mut self, diff: bool, cx: &mut Context<Self>) {
        if self.more.tm.tm_mode_diff == diff {
            return;
        }
        self.more.tm.tm_mode_diff = diff;
        if let (Some(commit), Some(file)) = (
            self.more.tm.tm_commits.get(self.more.tm.tm_index).map(|c| c.hash.clone()),
            self.more.tm.tm_selected_file.clone(),
        ) {
            self.tm_load_preview(commit, file, cx);
        } else {
            cx.notify();
        }
    }

    pub(super) fn render_time_machine(&self, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme();
        let (muted, border, hover, secondary, selected, primary, danger) = (
            theme.muted_foreground,
            theme.border,
            theme.list_hover,
            theme.secondary,
            theme.list_active,
            theme.primary,
            theme.danger,
        );
        let narrow = self.more.layout == LayoutMode::Narrow;
        let mono = theme.mono_font_family.clone();
        let tm = &self.more.tm;
        let readonly_badge = h_flex()
            .gap_1()
            .items_center()
            .px_2()
            .py_0p5()
            .rounded_md()
            .bg(secondary)
            .border_1()
            .border_color(border)
            .text_xs()
            .text_color(muted)
            .child(Icon::new(Lucide::Clock).size_3())
            .child(tr("Только чтение · без git checkout"));

        if tm.tm_commits.is_empty() {
            let mut empty = v_flex().w_full().min_w_0().gap_2().child(readonly_badge);
            if tm.tm_commits_loading {
                empty = empty.child(div().text_xs().text_color(muted).child(tr("Загрузка истории…")));
            } else if let Some(err) = &tm.tm_commits_error {
                empty = empty.child(div().text_xs().text_color(danger).child(err.clone())).child(
                    Button::new("git-tm-retry")
                        .small()
                        .label(tr("Повторить попытку"))
                        .on_click(cx.listener(|this, _, _, cx| this.tm_retry_commits(cx))),
                );
            } else if tm.tm_commits_loaded {
                empty = empty.child(div().text_xs().text_color(muted).child(tr("В репозитории пока нет коммитов")));
            } else {
                empty = empty.child(div().text_xs().text_color(muted).child(tr("Загрузка…")));
            }
            return empty.into_any_element();
        }

        let index = tm.tm_index.min(tm.tm_commits.len() - 1);
        let commit = &tm.tm_commits[index];
        let (short, subject, time) = (commit.short().to_string(), commit.subject.clone(), when(commit.time));
        let newer = index > 0;
        let older = index + 1 < tm.tm_commits.len();
        let scrubber = h_flex()
            .w_full()
            .min_w_0()
            .flex_wrap()
            .gap_2()
            .items_center()
            .child(readonly_badge)
            .child(
                Button::new("git-tm-newer")
                    .xsmall()
                    .disabled(!newer)
                    .label(tr("← Новее"))
                    .on_click(cx.listener(|this, _, _, cx| this.tm_step_commit(-1, cx))),
            )
            .child(
                Button::new("git-tm-older")
                    .xsmall()
                    .disabled(!older)
                    .label(tr("Старее →"))
                    .on_click(cx.listener(|this, _, _, cx| this.tm_step_commit(1, cx))),
            );
        let commit_pill = h_flex()
            .w_full()
            .min_w_0()
            .gap_2()
            .items_center()
            .px_2()
            .py_1()
            .rounded_md()
            .bg(secondary)
            .border_1()
            .border_color(border)
            .text_xs()
            .child(div().flex_shrink_0().font_family(mono.clone()).text_color(primary).child(short))
            .child(div().flex_1().min_w_0().truncate().child(subject))
            .child(div().flex_shrink_0().text_color(muted).child(time));

        let up_enabled = !tm.tm_dir.is_empty();
        let dir_label = if tm.tm_dir.is_empty() {
            tr("Корень репозитория").to_string()
        } else {
            format!("/{}", tm.tm_dir)
        };
        let dir_bar = h_flex()
            .w_full()
            .min_w_0()
            .flex_wrap()
            .gap_2()
            .items_center()
            .child(
                Button::new("git-tm-up")
                    .xsmall()
                    .disabled(!up_enabled)
                    .label(tr("↑ Вверх"))
                    .on_click(cx.listener(|this, _, _, cx| this.tm_parent_dir(cx))),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .font_family(mono.clone())
                    .text_xs()
                    .text_color(muted)
                    .child(dir_label),
            );

        let mut rows = Vec::new();
        for (i, entry) in tm.tm_entries.iter().enumerate() {
            let is_dir = entry.is_dir;
            let is_submodule = entry.is_submodule;
            let is_selected = !is_dir && !is_submodule && tm.tm_selected_file.as_deref() == Some(entry.path.as_str());
            let path = entry.path.clone();
            let icon = if is_dir {
                Lucide::Folder
            } else if is_submodule {
                Lucide::FolderGit2
            } else {
                Lucide::File
            };
            let size = if is_dir {
                String::new()
            } else if is_submodule {
                tr("подмодуль").to_string()
            } else {
                entry.size.map(crate::fs::format_size).unwrap_or_default()
            };
            rows.push(
                h_flex()
                    .id(("git-tm-entry", i))
                    .w_full()
                    .min_w_0()
                    .gap_2()
                    .items_center()
                    .px_2()
                    .py_0p5()
                    .rounded_sm()
                    .text_xs()
                    .when(!is_submodule, |d| d.cursor_pointer().hover(move |s| s.bg(hover)))
                    .when(is_submodule, |d| d.opacity(0.65))
                    .when(is_selected, |d| d.bg(selected))
                    .child(Icon::new(icon).size_3().text_color(muted))
                    .child(div().flex_1().min_w_0().truncate().child(entry.name.clone()))
                    .when(!size.is_empty(), |d| d.child(div().flex_shrink_0().text_color(muted).child(size.clone())))
                    .when(!is_submodule, |d| {
                        d.on_click(cx.listener(move |this, _, _, cx| {
                            if is_dir {
                                this.tm_navigate_dir(path.clone(), cx);
                            } else {
                                this.tm_select_file(path.clone(), cx);
                            }
                        }))
                    }),
            );
        }

        let content_h = (self.more.room - crate::ui::sf(if narrow { 190. } else { 150. })).max(crate::ui::sf(160.));
        let list_h = if narrow { (content_h * 0.42).max(crate::ui::sf(120.)) } else { content_h };
        let preview_h = if narrow { (content_h - list_h).max(crate::ui::sf(120.)) } else { content_h };
        let list_body: AnyElement = if tm.tm_loading {
            div().p_2().text_xs().text_color(muted).child(tr("Загрузка папки…")).into_any_element()
        } else if let Some(err) = &tm.tm_error {
            div().p_2().text_xs().text_color(danger).child(err.clone()).into_any_element()
        } else if tm.tm_entries.is_empty() {
            div().p_2().text_xs().text_color(muted).child(tr("Папка пуста в этом коммите")).into_any_element()
        } else {
            v_flex()
                .w_full()
                .min_w_0()
                .gap_0p5()
                .when(tm.tm_entries_truncated, |d| {
                    d.child(div().px_2().py_0p5().text_xs().text_color(muted).child(tr("Список папки обрезан по лимиту.")))
                })
                .children(rows)
                .into_any_element()
        };
        let list_box = v_flex()
            .id("git-tm-list")
            .w_full()
            .min_w_0()
            .h(px(list_h))
            .overflow_y_scroll()
            .border_1()
            .border_color(border)
            .rounded_md()
            .p_1()
            .child(list_body);

        let preview_header: AnyElement = if let Some(file) = &tm.tm_selected_file {
            h_flex()
                .w_full()
                .min_w_0()
                .flex_wrap()
                .gap_2()
                .items_center()
                .child(
                    div()
                        .flex_1()
                        .min_w(crate::ui::s(120.))
                        .truncate()
                        .font_family(mono.clone())
                        .text_xs()
                        .child(file.clone()),
                )
                .child(
                    Button::new("git-tm-content")
                        .xsmall()
                        .selected(!tm.tm_mode_diff)
                        .label(tr("Содержимое"))
                        .on_click(cx.listener(|this, _, _, cx| this.tm_set_mode(false, cx))),
                )
                .child(
                    Button::new("git-tm-diff")
                        .xsmall()
                        .selected(tm.tm_mode_diff)
                        .label(tr("Отличия от текущего"))
                        .on_click(cx.listener(|this, _, _, cx| this.tm_set_mode(true, cx))),
                )
                .into_any_element()
        } else {
            div()
                .w_full()
                .text_xs()
                .text_color(muted)
                .child(tr("Выберите файл слева, чтобы посмотреть его версию в этом коммите"))
                .into_any_element()
        };
        let preview_body: AnyElement = if tm.tm_selected_file.is_none() {
            div().into_any_element()
        } else if tm.tm_preview_loading {
            div().text_xs().text_color(muted).child(tr("Загрузка…")).into_any_element()
        } else if let Some(err) = &tm.tm_preview_error {
            div().text_xs().text_color(danger).child(err.clone()).into_any_element()
        } else {
            let raw = tm.tm_preview_text.clone().unwrap_or_default();
            let shown = if tm.tm_mode_diff && raw.trim().is_empty() {
                tr("(нет отличий от текущего файла)").to_string()
            } else if !tm.tm_mode_diff && raw.is_empty() {
                tr("(пустой файл)").to_string()
            } else {
                raw
            };
            v_flex()
                .w_full()
                .min_w_0()
                .gap_1()
                .when(tm.tm_preview_truncated, |d| {
                    let note = if tm.tm_mode_diff {
                        tr("Показано начало отличий (обрезано по лимиту).")
                    } else {
                        tr("Показано начало файла (256 КБ).")
                    };
                    d.child(div().text_xs().text_color(muted).child(note))
                })
                .child(div().font_family(mono.clone()).text_xs().child(shown))
                .into_any_element()
        };
        let preview_box = v_flex()
            .flex_1()
            .min_w_0()
            .h(px(preview_h))
            .border_1()
            .border_color(border)
            .rounded_md()
            .p_2()
            .gap_1()
            .child(preview_header)
            .child(
                div()
                    .id("git-tm-preview")
                    .flex_1()
                    .min_h_0()
                    .w_full()
                    .overflow_y_scroll()
                    .child(preview_body),
            );

        let content: AnyElement = if narrow {
            v_flex()
                .w_full()
                .min_w_0()
                .gap_2()
                .child(list_box)
                .child(preview_box)
                .into_any_element()
        } else {
            let list_w = (self.more.inner_w * 0.38).clamp(crate::ui::sf(240.), crate::ui::sf(420.));
            h_flex()
                .w_full()
                .min_w_0()
                .gap_2()
                .items_start()
                .child(div().w(px(list_w)).flex_shrink_0().child(list_box))
                .child(preview_box)
                .into_any_element()
        };

        v_flex()
            .w_full()
            .min_w_0()
            .gap_2()
            .child(scrubber)
            .child(commit_pill)
            .child(dir_bar)
            .child(content)
            .into_any_element()
    }
}
