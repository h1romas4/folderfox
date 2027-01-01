//! Workspace strip, vertical tabs and the collapsed sidebar strip and peek.

use super::*;

impl Workspace {
    /// Compact row of saved workspaces at the bottom of the sidebar: circular
    /// accent-colored letter buttons with the workspace name as tooltip.
    pub(super) fn render_workspaces_strip(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let workspaces = session::load_named_workspaces();
        if workspaces.is_empty() {
            return None;
        }
        let theme = cx.theme();
        let border = theme.border;
        let primary = theme.primary;
        let mut strip = h_flex()
            .id("sidebar-workspaces-strip")
            .w_full()
            .flex_shrink_0()
            .flex_wrap()
            .items_center()
            .gap_1()
            .px_1()
            .py_1()
            .border_t_1()
            .border_color(border.opacity(0.6))
            .max_h(crate::ui::s(76.))
            .overflow_y_scroll();
        for (i, ws) in workspaces.into_iter().enumerate() {
            let color = workspace_accent(&ws, primary);
            let ink = ink_on(color);
            let letter: String = ws
                .name
                .trim()
                .chars()
                .next()
                .map(|c| c.to_uppercase().next().unwrap_or(c))
                .unwrap_or('?')
                .to_string();
            let label = ws.name.clone();
            let saved = ws.clone();
            strip = strip.child(
                div()
                    .id(("sb-workspace", i))
                    .role(Role::Button)
                    .aria_label(label.clone())
                    .size(crate::ui::s(22.))
                    .flex_shrink_0()
                    .flex()
                    .items_center()
                    .justify_center()
                    .rounded_full()
                    .bg(color)
                    .text_color(ink)
                    .text_xs()
                    .font_weight(FontWeight::SEMIBOLD)
                    .cursor_pointer()
                    .hover(move |s| s.opacity(0.85))
                    .tooltip(move |window, cx| {
                        gpui_kit::component::tooltip::Tooltip::new(label.clone()).build(window, cx)
                    })
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.apply_named_workspace(&saved, window, cx);
                    }))
                    .child(letter),
            );
        }
        Some(strip.into_any_element())
    }

    /// Vertical tabs at the top of the sidebar (`ui.tab_style == "vertical"`).
    /// `compact` draws only the icons for the collapsed sidebar strip and rail.
    pub(in crate::workspace) fn render_vertical_tabs_section(&self, compact: bool, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme();
        let (accent, hover_bg, muted, fg, primary, drop_bg, border) = (
            theme.accent,
            theme.list_hover,
            theme.muted_foreground,
            theme.foreground,
            theme.primary,
            theme.drag_border,
            theme.border,
        );
        let mut list = v_flex()
            .id("sidebar-tabs-list")
            .w_full()
            .flex_shrink_0()
            .px_1()
            .pb_1()
            .gap_0p5()
            .overflow_y_scroll()
            .max_h(crate::ui::s(if compact { 132. } else { self.vertical_tabs_h }));
        for (ix, tab) in self.tabs.iter().enumerate() {
            let active = ix == self.active;
            let title = tab.display_title(cx);
            let tip_title = title.clone();
            let is_pinned = tab.pinned;
            let active_pane = tab.active();
            let is_search_tab = active_pane.read(cx).is_search();
            let tab_path = active_pane.read(cx).path.clone();
            let tab_loc = active_pane.read(cx).location().clone();
            let (drop_p1, drop_p2) = (tab_path.clone(), tab_path);
            let group: SharedString = format!("sidebar-tab-{ix}").into();
            let row = h_flex()
                .id(("sidebar-tab", ix))
                .group(group.clone())
                .w_full()
                .min_w_0()
                .flex_shrink_0()
                .px_2()
                .py_1()
                .gap_1p5()
                .rounded_md()
                .items_center()
                .cursor_pointer()
                .text_color(if active { fg } else { muted })
                .when(active, move |d| d.bg(accent).font_weight(FontWeight::MEDIUM))
                .when(!active, move |d| d.hover(move |s| s.bg(accent).text_color(fg)))
                .drag_over::<DraggedFiles>(move |s, _, _, _| s.bg(drop_bg))
                .drag_over::<ExternalPaths>(move |s, _, _, _| s.bg(drop_bg))
                .on_drag_move(cx.listener(move |this, ev: &DragMoveEvent<DraggedFiles>, window, cx| {
                    if !active && ev.bounds.contains(&ev.event.position) {
                        this.arm_spring_tab(ix, window, cx);
                    } else if this.spring_tab == Some(ix) {
                        this.clear_spring();
                    }
                }))
                .on_drag_move(cx.listener(move |this, ev: &DragMoveEvent<ExternalPaths>, window, cx| {
                    if !active && ev.bounds.contains(&ev.event.position) {
                        this.arm_spring_tab(ix, window, cx);
                    } else if this.spring_tab == Some(ix) {
                        this.clear_spring();
                    }
                }))
                .on_drop(cx.listener(move |this, d: &DraggedFiles, window, cx| {
                    cx.stop_propagation();
                    this.clear_spring();
                    pane::drop_files(d.paths.to_vec(), drop_p1.clone(), window, cx);
                }))
                .on_drop(cx.listener(move |this, d: &ExternalPaths, window, cx| {
                    cx.stop_propagation();
                    this.clear_spring();
                    pane::drop_files(d.paths().to_vec(), drop_p2.clone(), window, cx);
                }))
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |this, _, window, cx| {
                        window.prevent_default();
                        this.close_overlays(cx);
                        this.activate(ix, window, cx);
                    }),
                )
                .on_mouse_down(
                    MouseButton::Middle,
                    cx.listener(move |this, _, window, cx| {
                        cx.stop_propagation();
                        window.prevent_default();
                        this.close_tab(ix, window, cx);
                    }),
                )
                .on_mouse_down(
                    MouseButton::Right,
                    cx.listener(move |this, ev: &MouseDownEvent, window, cx| {
                        cx.stop_propagation();
                        window.prevent_default();
                        this.open_tab_menu(ix, ev.position, window, cx)
                    }),
                )
                .child({
                    let icon_name = if is_search_tab {
                        Lucide::Search
                    } else {
                        match tab_loc {
                            crate::location::Location::Downloads => Lucide::Download,
                            crate::location::Location::DiskUsage(_) => Lucide::ChartPie,
                            crate::location::Location::Git(_) => Lucide::GitBranch,
                            crate::location::Location::Home => Lucide::House,
                            _ => Lucide::Folder,
                        }
                    };
                    Icon::new(icon_name)
                        .size_3p5()
                        .flex_shrink_0()
                        .text_color(if active { primary } else { muted })
                })
                .when(compact, move |d| {
                    d.tooltip(move |window, cx| {
                        gpui_kit::component::tooltip::Tooltip::new(tip_title.clone()).build(window, cx)
                    })
                })
                .when(!compact, move |d| d.child(div().flex_1().min_w_0().truncate().child(title)))
                .when(!compact && is_pinned, move |d| {
                    d.child(Icon::new(Lucide::Pin).size_3().flex_shrink_0().text_color(if active { primary } else { muted }))
                })
                .when(!compact && !is_pinned, |d| {
                    d.child(
                        h_flex()
                            .id(("sidebar-close-tab", ix))
                            .role(Role::Button)
                            .aria_label(tr("Закрыть вкладку"))
                            .when(!active, |d| d.invisible().group_hover(group.clone(), |s| s.visible()))
                            .size(crate::ui::s(18.))
                            .flex_shrink_0()
                            .items_center()
                            .justify_center()
                            .rounded_sm()
                            .cursor_pointer()
                            .text_color(muted)
                            .hover(move |s| s.bg(hover_bg).text_color(fg))
                            .tooltip(|window, cx| {
                                gpui_kit::component::tooltip::Tooltip::new(tr("Закрыть вкладку")).build(window, cx)
                            })
                            .child(Icon::new(IconName::Close).size_3())
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(move |this, _, window, cx| {
                                    cx.stop_propagation();
                                    window.prevent_default();
                                    this.close_tab(ix, window, cx);
                                }),
                            ),
                    )
                });
            list = list.child(row);
        }
        let active_resize = self.vertical_tabs_drag.is_some();
        let resize_bar = (!compact).then(|| {
            div()
                .id("sidebar-tabs-resize")
                .flex_shrink_0()
                .w_full()
                .h(crate::ui::s(5.))
                .cursor_row_resize()
                .flex_col()
                .justify_center()
                .hover(move |s| s.bg(primary.opacity(0.25)))
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|this, ev: &MouseDownEvent, _, cx| {
                        cx.stop_propagation();
                        this.vertical_tabs_drag = Some((f32::from(ev.position.y), this.vertical_tabs_h));
                        cx.notify();
                    }),
                )
                .child(div().h(px(1.)).w_full().bg(if active_resize { primary } else { border.opacity(0.6) }))
        });
        v_flex()
            .w_full()
            .flex_shrink_0()
            .child(
                h_flex()
                    .px_2()
                    .pt_3()
                    .pb_1()
                    .items_center()
                    .justify_between()
                    .when(!compact, move |d| {
                        d.child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .text_xs()
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(muted)
                                .whitespace_nowrap()
                                .overflow_hidden()
                                .child(tr("Вкладки")),
                        )
                    })
                    .child(
                        Button::new("sidebar-new-tab")
                            .xsmall()
                            .ghost()
                            .icon(IconName::Plus)
                            .named_tooltip(tr("Новая вкладка"))
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.close_overlays(cx);
                                this.on_new_tab(&NewTab, window, cx);
                            })),
                    ),
            )
            .child(list)
            .when_some(resize_bar, |d, bar| d.child(bar))
            .into_any_element()
    }

    pub(in crate::workspace) fn hop_sidebar_shows_pins(&self, window: &Window, cx: &App) -> bool {
        let ui = crate::settings::General::get(cx).ui;
        if !ui.show_sidebar || self.focus_mode || self.sidebar_tree || self.settings_view.is_some() {
            return false;
        }
        // Same layout rules as `render`: a narrow window folds the sidebar to
        // the rail, where the pinned rows are not visible.
        let width = f32::from(window.viewport_size().width) / crate::ui::scale();
        let lists = self.tabs.get(self.active).map_or(1, |t| t.layout.columns()) as f32;
        let need = lists * PANE_MIN_W + (lists - 1.) * SPLITTER_W;
        let preview_right = self.preview.is_some() && !self.preview_bottom;
        let preview_w = if preview_right { self.preview_w + SPLITTER_W } else { 0. };
        let narrow = width < 720. || (width - (self.sidebar_w + SPLITTER_W) - preview_w < need);
        let effective_rail = self.rail_collapsed || narrow;
        !effective_rail
    }

    /// Pointer over the hover strip (`part` 0) or the slid-out panel (1):
    /// open after a short dwell, close a little after the pointer leaves both.
    pub(in crate::workspace) fn peek_hover(&mut self, part: usize, over: bool, window: &mut Window, cx: &mut Context<Self>) {
        self.peek_over[part] = over;
        let want = self.peek_over.iter().any(|o| *o);
        if want == self.sidebar_peek {
            self._peek_task = None;
            return;
        }
        let delay = if want { 150 } else { 220 };
        self._peek_task = Some(cx.spawn_in(window, async move |this, cx| {
            cx.background_executor().timer(std::time::Duration::from_millis(delay)).await;
            let _ = this.update(cx, |this, cx| {
                let want = this.peek_over.iter().any(|o| *o);
                if this.sidebar_peek != want {
                    this.sidebar_peek = want;
                    cx.notify();
                }
            });
        }));
    }

    /// Width of the collapsed hover sidebar (design px).
    pub(in crate::workspace) const STRIP_W: f32 = 48.;

    /// The collapsed hover sidebar: a narrow clip of the compact sidebar, so
    /// its icons sit exactly where the full panel draws them. Hovering it lets
    /// the full panel grow out of it (`render_sidebar_peek`).
    pub(in crate::workspace) fn render_sidebar_strip(&self, window: &Window, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme();
        let (bg, border) = (crate::glass::panel(cx), theme.border);
        div()
            .id("sidebar-strip")
            .w(crate::ui::s(Self::STRIP_W))
            .h_full()
            .flex_shrink_0()
            .bg(bg)
            .border_r_1()
            .border_color(border)
            .overflow_hidden()
            .on_hover(cx.listener(|this, over: &bool, window, cx| this.peek_hover(0, *over, window, cx)))
            // Row icons end at ~30 px; labels start at ~38 px. Clip in between.
            .child(div().w(crate::ui::s(31.)).h_full().overflow_hidden().child(self.render_sidebar_as(true, window, cx)))
            .into_any_element()
    }

    /// The full sidebar growing out of the strip over the files: same left
    /// edge, so its icons do not move; only the width animates.
    pub(in crate::workspace) fn render_sidebar_peek(&self, window: &Window, cx: &mut Context<Self>) -> AnyElement {
        let full = crate::ui::s(self.sidebar_w);
        let strip = crate::ui::s(Self::STRIP_W);
        div()
            .id("sidebar-peek")
            .absolute()
            .top_0()
            .bottom_0()
            .left_0()
            .w(full)
            .overflow_hidden()
            .occlude()
            // It lies over the files, so it is solid on glass too.
            .bg(cx.theme().sidebar)
            .shadow_lg()
            .on_hover(cx.listener(|this, over: &bool, window, cx| this.peek_hover(1, *over, window, cx)))
            .child(self.render_sidebar(window, cx))
            .with_animation(
                "sidebar-peek-grow",
                Animation::new(crate::motion::slow()).with_easing(crate::motion::ease),
                move |d, t| d.w(strip + (full - strip) * t),
            )
            .into_any_element()
    }
}
