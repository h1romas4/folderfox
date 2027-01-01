//! Modal windows of the main workspace: saved workspaces, tab search and
//! quick jump.

use super::*;

/// A saved named workspace snapshot for the modal list.
pub(super) struct WorkspacesModal {
    workspace: WeakEntity<Workspace>,
    pub(super) input: Entity<InputState>,
    list: Vec<session::NamedWorkspace>,
    selected: Option<usize>,
    error: Option<String>,
    _sub: Subscription,
}

impl WorkspacesModal {
    pub(super) fn new(workspace: WeakEntity<Workspace>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let input = cx.new(|cx| InputState::new(window, cx).placeholder(tr("Название рабочего пространства")));
        let _sub = cx.subscribe_in(&input, window, |this, _, ev: &InputEvent, window, cx| match ev {
            InputEvent::PressEnter { .. } => this.save_current(window, cx),
            InputEvent::Change => {
                this.error = None;
                cx.notify();
            }
            _ => {}
        });
        let list = session::load_workspaces();
        let selected = (!list.is_empty()).then_some(0);
        Self { workspace, input, list, selected, error: None, _sub }
    }

    fn save_current(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let name = self.input.read(cx).value().trim().to_string();
        if name.is_empty() {
            self.error = Some(tr("Введите название").to_string());
            cx.notify();
            return;
        }
        let snapshot = match self.workspace.update(cx, |ws, cx| ws.capture_named_workspace(&name, cx)) {
            Ok(snapshot) => snapshot,
            Err(_) => return,
        };
        let mut all = session::load_workspaces();
        let Some(ix) = session::upsert_workspace(&mut all, snapshot) else { return };
        if let Err(e) = session::save_workspaces(&all) {
            self.error = Some(trf("Не удалось сохранить: {}", &[&crate::i18n::say(&e)]));
            cx.notify();
            return;
        }
        self.list = all;
        self.selected = Some(ix.min(self.list.len().saturating_sub(1)));
        self.error = None;
        self.input.update(cx, |input, cx| input.set_value("", window, cx));
        cx.notify();
    }

    fn switch_to(&mut self, ix: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(data) = self.list.get(ix).cloned() else { return };
        window.close_dialog(cx);
        let _ = self.workspace.update(cx, |ws, cx| ws.apply_named_workspace(&data, window, cx));
    }

    fn switch_selected(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(ix) = self.selected {
            self.switch_to(ix, window, cx);
        }
    }

    fn restore_previous(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        window.close_dialog(cx);
        let _ = self.workspace.update(cx, |ws, cx| ws.restore_previous_workspace(window, cx));
    }

    fn delete_at(&mut self, ix: usize, cx: &mut Context<Self>) {
        let Some(name) = self.list.get(ix).map(|w| w.name.clone()) else { return };
        let mut all = session::load_workspaces();
        session::remove_workspace(&mut all, &name);
        if let Err(e) = session::save_workspaces(&all) {
            self.error = Some(trf("Не удалось сохранить: {}", &[&crate::i18n::say(&e)]));
            cx.notify();
            return;
        }
        self.list = all;
        self.selected = if self.list.is_empty() {
            None
        } else {
            Some(ix.min(self.list.len() - 1))
        };
        self.error = None;
        cx.notify();
    }

    fn on_key(&mut self, ev: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        match ev.keystroke.key.as_str() {
            "down" => {
                cx.stop_propagation();
                if !self.list.is_empty() {
                    self.selected = Some(match self.selected {
                        Some(ix) => (ix + 1).min(self.list.len() - 1),
                        None => 0,
                    });
                    cx.notify();
                }
            }
            "up" => {
                cx.stop_propagation();
                if !self.list.is_empty() {
                    self.selected = Some(match self.selected {
                        Some(ix) => ix.saturating_sub(1),
                        None => 0,
                    });
                    cx.notify();
                }
            }
            "enter" => {
                let value = self.input.read(cx).value();
                let typing_name = self.input.read(cx).focus_handle(cx).is_focused(window)
                    && !value.trim().is_empty();
                if typing_name {
                    // Let the input emit PressEnter, which saves the current layout.
                    return;
                }
                cx.stop_propagation();
                self.switch_selected(window, cx);
            }
            _ => {}
        }
    }
}

impl Render for WorkspacesModal {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let (border, muted, fg, primary, danger, hover) = (
            theme.border,
            theme.muted_foreground,
            theme.foreground,
            theme.primary,
            theme.danger,
            theme.list_hover,
        );
        let previous = self.workspace.upgrade().and_then(|ws| {
            ws.read(cx)
                .previous_workspace_snapshot
                .as_ref()
                .map(|s| (s.workspace.tab_count(), s.label.clone()))
        });
        let restore_banner = previous.map(|(count, label)| {
            v_flex()
                .gap_1()
                .p_2()
                .rounded_md()
                .border_1()
                .border_color(border)
                .bg(hover)
                .child(
                    h_flex()
                        .w_full()
                        .gap_2()
                        .items_center()
                        .child(
                            Button::new("ws-restore-prev")
                                .primary()
                                .small()
                                .label(trf("Вернуть предыдущие вкладки ({})", &[&count]))
                                .on_click(cx.listener(|this, _, window, cx| this.restore_previous(window, cx))),
                        )
                        .child(div().flex_1().min_w_0().truncate().text_xs().text_color(muted).child(label)),
                )
        });
        let mut list = v_flex()
            .id("workspaces-list")
            .flex_1()
            .min_h_0()
            .overflow_y_scroll()
            .p_1p5()
            .gap_1()
            .rounded_md()
            .border_1()
            .border_color(border);
        if self.list.is_empty() {
            list = list.child(
                div()
                    .p_2()
                    .text_sm()
                    .text_color(muted)
                    .child(tr("Сохранённых рабочих пространств пока нет")),
            );
        } else {
            for (ix, ws) in self.list.iter().enumerate() {
                let selected = self.selected == Some(ix);
                let name = ws.name.clone();
                let tabs = ws.tab_count();
                let dual = ws.has_dual_panes();
                list = list.child(
                    h_flex()
                        .id(("ws-row", ix))
                        .w_full()
                        .px_2()
                        .py_1p5()
                        .gap_2()
                        .items_center()
                        .rounded_md()
                        .cursor_pointer()
                        .when(selected, |d| d.bg(hover))
                        .hover(move |s| s.bg(hover))
                        .on_click(cx.listener(move |this, _, window, cx| this.switch_to(ix, window, cx)))
                        .child(Icon::new(Lucide::LayoutGrid).size_4().text_color(primary))
                        .child(div().flex_1().min_w_0().truncate().text_sm().font_weight(FontWeight::MEDIUM).text_color(fg).child(name))
                        .child(
                            div()
                                .flex_shrink_0()
                                .text_xs()
                                .text_color(muted)
                                .child(trf("Вкладок: {}", &[&tabs])),
                        )
                        .when(dual, |d| {
                            d.child(
                                h_flex()
                                    .flex_shrink_0()
                                    .gap_1()
                                    .items_center()
                                    .text_xs()
                                    .text_color(muted)
                                    .child(Icon::new(Lucide::Columns2).size_3p5())
                                    .child(tr("Две панели")),
                            )
                        })
                        .child(
                            Button::new(("ws-del", ix))
                                .ghost()
                                .xsmall()
                                .icon(Lucide::Trash)
                                .named_tooltip(tr("Удалить"))
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    cx.stop_propagation();
                                    this.delete_at(ix, cx);
                                })),
                        ),
                );
            }
        }
        v_flex()
            .size_full()
            .min_h_0()
            .gap_2()
            .capture_key_down(cx.listener(Self::on_key))
            .when_some(restore_banner, |d, banner| d.child(banner))
            .child(
                h_flex()
                    .w_full()
                    .gap_2()
                    .items_center()
                    .child(div().flex_1().min_w_0().child(Input::new(&self.input)))
                    .child(
                        Button::new("ws-save")
                            .primary()
                            .small()
                            .label(tr("Сохранить текущее"))
                            .on_click(cx.listener(|this, _, window, cx| this.save_current(window, cx))),
                    ),
            )
            .child(
                div()
                    .text_xs()
                    .text_color(muted)
                    .child(tr(
                        "Введите название и нажмите «Сохранить текущее». Щелчок по строке или Enter — переключиться.",
                    )),
            )
            .when_some(self.error.clone(), |d, err| {
                d.child(div().text_xs().text_color(danger).child(err))
            })
            .child(list)
    }
}

/// The body of the tab search dialog: filters open and closed tabs as the
/// query changes and opens the first match on Enter.
pub(super) struct TabSearchView {
    pub(super) input: Entity<InputState>,
    open_items: Vec<(usize, String, String, bool)>,
    closed_items: Vec<(usize, String, String)>,
    workspace: WeakEntity<Workspace>,
    accepted: bool,
    _subs: Vec<Subscription>,
}

impl TabSearchView {
    pub(super) fn new(
        open_items: Vec<(usize, String, String, bool)>,
        closed_items: Vec<(usize, String, String)>,
        workspace: WeakEntity<Workspace>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let input = cx.new(|cx| InputState::new(window, cx).placeholder(tr("Поиск по открытым и закрытым вкладкам…")));
        let subs = vec![cx.subscribe_in(&input, window, |this, _, ev: &InputEvent, window, cx| match ev {
            InputEvent::Change => cx.notify(),
            InputEvent::PressEnter { .. } => {
                this.accept_top(window, cx);
            }
            _ => {}
        })];
        Self { input, open_items, closed_items, workspace, accepted: false, _subs: subs }
    }

    pub(super) fn accept_top(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        if self.accepted {
            return false;
        }
        let needle = self.input.read(cx).value().trim().to_lowercase();
        let matches = |title: &str, path: &str| {
            needle.is_empty() || title.to_lowercase().contains(&needle) || path.to_lowercase().contains(&needle)
        };
        let open = self.open_items.iter().find(|(_, title, path, _)| matches(title, path)).map(|(ix, ..)| *ix);
        if let Some(ix) = open {
            self.accepted = true;
            let ws = self.workspace.clone();
            let _ = ws.update(cx, |this, cx| {
                this.close_overlays(cx);
                this.activate(ix, window, cx);
            });
            window.close_dialog(cx);
            return true;
        }
        let closed = self.closed_items.iter().find(|(_, title, path)| matches(title, path)).map(|(ix, ..)| *ix);
        if let Some(ix) = closed {
            self.accepted = true;
            let ws = self.workspace.clone();
            let _ = ws.update(cx, |this, cx| {
                this.close_overlays(cx);
                if ix < this.closed_tabs.len() {
                    let spec = this.closed_tabs.remove(ix);
                    this.open_spec(spec, window, cx);
                }
            });
            window.close_dialog(cx);
            return true;
        }
        false
    }
}

impl Render for TabSearchView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let needle = self.input.read(cx).value().trim().to_lowercase();
        let theme = cx.theme();
        let fg = theme.foreground;
        let muted = theme.muted_foreground;
        let hover = theme.list_hover;
        let primary = theme.primary;
        let border = theme.border;
        let matches = |title: &str, path: &str| {
            needle.is_empty() || title.to_lowercase().contains(&needle) || path.to_lowercase().contains(&needle)
        };
        let mut list = v_flex().id("tab-search-list").gap_1().max_h(crate::ui::s(380.)).overflow_y_scroll();
        for (ix, title, path, pinned) in &self.open_items {
            if !matches(title, path) {
                continue;
            }
            let ws_pick = self.workspace.clone();
            let ix = *ix;
            let pinned = *pinned;
            list = list.child(
                h_flex()
                    .id(("tab-search-open", ix))
                    .px_2()
                    .py_1p5()
                    .gap_2()
                    .rounded_md()
                    .items_center()
                    .cursor_pointer()
                    .hover(move |s| s.bg(hover))
                    .on_click(move |_, window, cx| {
                        let _ = ws_pick.update(cx, |this, cx| {
                            this.close_overlays(cx);
                            this.activate(ix, window, cx);
                        });
                        window.close_dialog(cx);
                    })
                    .child(
                        Icon::new(if pinned { Lucide::Pin } else { Lucide::Folder })
                            .size_3p5()
                            .text_color(if pinned { primary } else { muted }),
                    )
                    .child(
                        v_flex()
                            .flex_1()
                            .min_w_0()
                            .child(div().text_xs().font_weight(FontWeight::MEDIUM).text_color(fg).truncate().child(title.clone()))
                            .child(div().text_xs().text_color(muted).truncate().child(path.clone())),
                    ),
            );
        }
        if !self.closed_items.is_empty() {
            let any_closed = self.closed_items.iter().any(|(_, t, p)| matches(t, p));
            if any_closed {
                list = list.child(
                    div()
                        .pt_2()
                        .mt_1()
                        .border_t_1()
                        .border_color(border)
                        .text_xs()
                        .text_color(muted)
                        .child(tr("Недавно закрытые")),
                );
                for (ix, title, path) in &self.closed_items {
                    if !matches(title, path) {
                        continue;
                    }
                    let ws_pick = self.workspace.clone();
                    let ix = *ix;
                    list = list.child(
                        h_flex()
                            .id(("tab-search-closed", ix))
                            .px_2()
                            .py_1p5()
                            .gap_2()
                            .rounded_md()
                            .items_center()
                            .cursor_pointer()
                            .hover(move |s| s.bg(hover))
                            .on_click(move |_, window, cx| {
                                let _ = ws_pick.update(cx, |this, cx| {
                                    if ix < this.closed_tabs.len() {
                                        let spec = this.closed_tabs.remove(ix);
                                        this.open_spec(spec, window, cx);
                                    }
                                });
                                window.close_dialog(cx);
                            })
                            .child(Icon::new(Lucide::Clock).size_3p5().text_color(muted))
                            .child(
                                v_flex()
                                    .flex_1()
                                    .min_w_0()
                                    .child(div().text_xs().text_color(fg).truncate().child(title.clone()))
                                    .child(div().text_xs().text_color(muted).truncate().child(path.clone())),
                            ),
                    );
                }
            }
        }
        v_flex().gap_2().child(Input::new(&self.input)).child(list)
    }
}

#[path = "workspace_quick_jump.rs"]
mod quick_jump;
pub(super) use quick_jump::QuickJump;
