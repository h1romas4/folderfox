//! Drawing of the Git window.

use super::*;

impl Render for GitModal {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let dark = cx.theme().mode.is_dark();
        if self.diff_highlighter.is_dark() != dark {
            self.diff_highlighter = DiffHighlighter::new(dark);
            let hl = self.diff_highlighter.build();
            let state = self.diff_state.clone();
            cx.defer(move |cx| {
                state.update(cx, |state, cx| state.set_syntax_highlighter(hl, cx));
            });
        }
        let scale = crate::ui::scale();
        let (measured_w, measured_h) = self.panel_size.get();
        let (dialog_w, dialog_h) = self.dialog_size.as_ref().map(|c| c.get()).unwrap_or((0., 0.));
        let viewport = window.viewport_size();
        let panel_w = if measured_w >= 100. {
            measured_w
        } else if dialog_w >= 100. {
            dialog_w
        } else if self.embedded {
            f32::from(viewport.width)
        } else {
            f32::from(viewport.width).min(crate::ui::sf(980.))
        };
        // Embedded panes read their parent-constrained height from `measured_h`;
        // resizable modal dialogs read the live surface height directly from the
        // dialog's `ResizeState` so manual vertical resize updates `room` immediately
        // without any content-to-height feedback loop.
        let (panel_h, base_taken) = if self.embedded && measured_h >= 120. {
            (measured_h, 220.)
        } else if !self.embedded && dialog_h >= 240. {
            (dialog_h, 225.)
        } else {
            (f32::from(viewport.height), if self.embedded { 220. } else { 310. })
        };
        let layout = LayoutMode::from_logical_width(panel_w / scale);
        self.more.layout = layout;
        self.more.inner_w = (panel_w - crate::ui::sf(24.)).max(crate::ui::sf(240.));
        let chrome_extra = if self.more.lists.pending.is_some() { 96. } else { 0. }
            + if self.more.has_confirm() { 44. } else { 0. }
            + if layout == LayoutMode::Narrow { 52. } else { 0. };
        let taken = base_taken + chrome_extra;
        self.more.room = (panel_h - crate::ui::sf(taken)).max(crate::ui::sf(180.));
        let room = self.more.room;
        let theme = cx.theme();
        let (fg, muted, border, secondary, primary, danger, warning) = (
            theme.foreground,
            theme.muted_foreground,
            theme.border,
            theme.secondary,
            theme.primary,
            theme.danger,
            theme.warning,
        );
        let summary = self.summary.lock().unwrap_or_else(|e| e.into_inner()).clone();
        let load_error = self.load_error.lock().unwrap_or_else(|e| e.into_inner()).clone();
        let diff = self.diff.lock().unwrap_or_else(|e| e.into_inner()).clone();
        self.more.sync_search(window, cx);
        let out = self.output.lock().unwrap_or_else(|e| e.into_inner()).clone();
        let (status_msg, status_err) = self.status_line.lock().unwrap_or_else(|e| e.into_inner()).clone();
        let busy = self.busy.load(Ordering::Relaxed);
        let loaded = self.loaded.get();
        let trusted = self.trusted.get().unwrap_or(true);

        let Some(repo) = summary else {
            if !loaded {
                return v_flex()
                    .gap_3()
                    .child(div().text_sm().child(tr("Загрузка…")))
                    .child(
                        div()
                            .text_xs()
                            .text_color(muted)
                            .child(self.dir.to_string_lossy().into_owned()),
                    )
                    .into_any_element();
            }
            if let Some(err) = load_error {
                return v_flex()
                    .gap_3()
                    .child(div().text_sm().child(tr("Не удалось прочитать состояние репозитория")))
                    .child(div().text_xs().text_color(danger).child(err))
                    .child(
                        div()
                            .text_xs()
                            .text_color(muted)
                            .child(self.dir.to_string_lossy().into_owned()),
                    )
                    .child(
                        h_flex()
                            .gap_2()
                            .justify_between()
                            .child(
                                Button::new("git-refresh-error")
                                    .small()
                                    .primary()
                                    .label(tr("Обновить состояние"))
                                    .on_click(cx.listener(|this, _, _, cx| this.refresh(cx))),
                            )
                            .when(!self.embedded, |d| {
                                d.child(
                                    Button::new("git-close-error")
                                        .small()
                                        .label(tr("Закрыть"))
                                        .on_click(|_, window, cx| window.close_dialog(cx)),
                                )
                            }),
                    )
                    .into_any_element();
            }
            return v_flex()
                .gap_3()
                .child(div().text_sm().child(tr("Папка не является Git-репозиторием")))
                .child(
                    div()
                        .text_xs()
                        .text_color(muted)
                        .child(self.dir.to_string_lossy().into_owned()),
                )
                .child(
                    h_flex()
                        .gap_2()
                        .justify_between()
                        .child(
                            Button::new("git-init")
                                .small()
                                .primary()
                                .label(tr("Инициализировать (git init)"))
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.run_git(&["init"], false, cx);
                                })),
                        )
                        .when(!self.embedded, |d| {
                            d.child(
                                Button::new("git-close-empty")
                                    .small()
                                    .label(tr("Закрыть"))
                                    .on_click(|_, window, cx| window.close_dialog(cx)),
                            )
                        }),
                )
                .into_any_element();
        };

        let mut header_bar = h_flex()
            .flex_wrap()
            .gap_2()
            .items_center()
            .justify_between()
            .child(
                h_flex()
                    .gap_2()
                    .items_center()
                    .min_w_0()
                    .child(
                        h_flex()
                            .flex_shrink_0()
                            .gap_1()
                            .items_center()
                            .px_2()
                            .py(crate::ui::s(2.))
                            .rounded_md()
                            .bg(secondary)
                            .border_1()
                            .border_color(border)
                            .text_xs()
                            .font_weight(FontWeight::SEMIBOLD)
                            .child(Icon::new(Lucide::GitBranch).size_3().text_color(warning))
                            .child(repo.branch.clone()),
                    )
                    .child(div().text_xs().text_color(muted).truncate().child(format!(
                        "↑{} ↓{} · {}: {}",
                        repo.ahead,
                        repo.behind,
                        tr("изменений"),
                        repo.dirty
                    ))),
            )
            .child(
                h_flex()
                    .flex_wrap()
                    .gap_1()
                    .items_center()
                    .child(
                        Button::new("git-fetch")
                            .xsmall()
                            .ghost()
                            .icon(Lucide::Download)
                            .label(tr("Получить"))
                            .tooltip("git fetch --all --prune")
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.run_git(&["fetch", "--all", "--prune"], false, cx);
                            })),
                    )
                    .child(
                        Button::new("git-pull")
                            .xsmall()
                            .ghost()
                            .icon(Lucide::ArrowDown)
                            .label(tr("Подтянуть"))
                            .tooltip("git pull --rebase")
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.run_git(&["pull", "--rebase"], false, cx);
                            })),
                    )
                    .child(
                        Button::new("git-push")
                            .xsmall()
                            .ghost()
                            .icon(Lucide::ArrowUp)
                            .selected(repo.ahead > 0)
                            .label(tr("Отправить"))
                            .tooltip("git push")
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.run_git(&["push"], false, cx);
                            })),
                    )
                    .when(repo.dirty > 0, |d| {
                        d.child(
                            Button::new("git-stash")
                                .xsmall()
                                .ghost()
                                .icon(Lucide::Archive)
                                .named_tooltip(tr("Отложить"))
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.run_git(&["stash", "push", "-u"], false, cx);
                                })),
                        )
                    })
                    .when(repo.stash_count > 0, |d| {
                        d.child(
                            Button::new("git-stash-pop")
                                .xsmall()
                                .ghost()
                                .icon(Lucide::PackageOpen)
                                .named_tooltip(tr("Вернуть отложенное"))
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.run_git(&["stash", "pop"], false, cx);
                                })),
                        )
                    })
                    .when_some(repo.remote_url.clone(), |d, url| {
                        let label = remote_host_label(&url);
                        let tip = url.clone();
                        d.child(
                            Button::new("git-open-remote")
                                .xsmall()
                                .ghost()
                                .icon(Lucide::ExternalLink)
                                .label(label)
                                .tooltip(tip)
                                .on_click(move |_, _, cx| cx.open_url(&url)),
                        )
                    })
                    .child(div().w(px(1.)).h(crate::ui::s(14.)).bg(border))
                    .child(
                        Button::new("git-refresh")
                            .xsmall()
                            .ghost()
                            .icon(Lucide::RefreshCw)
                            .named_tooltip(tr("Обновить состояние"))
                            .on_click(cx.listener(|this, _, _, cx| this.refresh(cx))),
                    ),
            );
        if busy {
            header_bar = header_bar.opacity(0.75);
        }

        let trust_banner = (!trusted).then(|| {
            h_flex()
                .px_2()
                .py_1()
                .gap_2()
                .items_center()
                .justify_between()
                .rounded_md()
                .bg(secondary)
                .border_1()
                .border_color(warning.opacity(0.5))
                .child(
                    h_flex()
                        .gap_1p5()
                        .items_center()
                        .min_w_0()
                        .child(Icon::new(Lucide::ShieldCheck).size_3p5().text_color(warning))
                        .child(
                            div()
                                .text_xs()
                                .text_color(muted)
                                .truncate()
                                .child(tr("Репозиторий не доверен: хуки и автостатус отключены")),
                        ),
                )
                .child(
                    Button::new("git-trust")
                        .xsmall()
                        .label(tr("Доверять"))
                        .tooltip(tr("Разрешить хуки и фильтры репозитория и автоматический статус git в списке файлов"))
                        .on_click(cx.listener(|this, _, _, cx| {
                            let dir = this.dir.clone();
                            cx.spawn(async move |this, cx| {
                                let res = cx
                                    .background_spawn(async move {
                                        let _activity = crate::ops::acquire_activity();
                                        crate::gitcmd::trust(&dir)
                                    })
                                    .await;
                                let _ = this.update(cx, |this, cx| {
                                    match res {
                                        Ok(()) => this.refresh(cx),
                                        Err(e) => {
                                            *this.status_line.lock().unwrap_or_else(|e| e.into_inner()) = (e.to_string(), true);
                                        }
                                    }
                                    cx.notify();
                                });
                            })
                            .detach();
                        })),
                )
        });

        let tab_btn = |id: &'static str, label: &'static str, count: Option<usize>, tab: Tab, active: bool, cx: &mut Context<Self>| {
            let count = count.filter(|&n| n > 0);
            h_flex()
                .id(id)
                .role(Role::Tab)
                .aria_selected(active)
                .h_full()
                .px_1()
                .gap_1()
                .items_center()
                .text_xs()
                .cursor_pointer()
                .border_b_2()
                .when(active, |d| d.font_weight(FontWeight::SEMIBOLD).text_color(fg).border_color(primary))
                .when(!active, |d| d.text_color(muted).border_color(transparent_black()).hover(move |s| s.text_color(fg)))
                .child(label)
                .when_some(count, |d, n| d.child(div().text_color(muted).child(n.to_string())))
                .on_click(cx.listener(move |this, _, _, cx| {
                    if this.tab != tab {
                        this.hide();
                    }
                    this.tab = tab;
                    if tab == Tab::History {
                        let file = this.more.history_file();
                        this.show_history(file, cx);
                    } else if tab == Tab::TimeMachine {
                        this.open_time_machine(None, cx);
                    }
                    cx.notify();
                }))
        };

        let tabs_bar = h_flex()
            .id("git-tabs-bar")
            .h(crate::ui::s(32.))
            .gap_3()
            .overflow_x_scroll()
            .border_b_1()
            .border_color(border)
            .items_center()
            .child(tab_btn("git-tab-changes", tr("Изменения"), Some(repo.dirty), Tab::Changes, self.tab == Tab::Changes, cx))
            .child(tab_btn("git-tab-history", tr("История"), None, Tab::History, self.tab == Tab::History, cx))
            .child(tab_btn("git-tab-timemachine", tr("Машина времени"), None, Tab::TimeMachine, self.tab == Tab::TimeMachine, cx))
            .child(tab_btn("git-tab-branches", tr("Ветки"), Some(repo.branches.len()), Tab::Branches, self.tab == Tab::Branches, cx))
            .child(tab_btn("git-tab-stashes", tr("Отложенное"), Some(self.more.lists.stashes.len()), Tab::Stashes, self.tab == Tab::Stashes, cx))
            .child(tab_btn("git-tab-tags", tr("Теги"), Some(self.more.lists.tags.len()), Tab::Tags, self.tab == Tab::Tags, cx))
            .child(tab_btn("git-tab-trees", tr("Рабочие копии"), Some(self.more.lists.trees.len()), Tab::Trees, self.tab == Tab::Trees, cx))
            .when(self.more.blame.is_some(), |d| {
                d.child(tab_btn("git-tab-blame", tr("Авторы строк"), None, Tab::Blame, self.tab == Tab::Blame, cx))
            })
            .child(tab_btn("git-tab-output", tr("Вывод"), None, Tab::Output, self.tab == Tab::Output, cx));

        let body: AnyElement = match self.tab {
            Tab::Changes => self.render_changes_tab(&repo, diff.as_deref(), room, layout, cx),
            Tab::History => self.render_history(diff.as_deref(), cx),
            Tab::TimeMachine => self.render_time_machine(cx),
            Tab::Stashes => self.render_stashes(diff.as_deref(), cx),
            Tab::Tags => self.render_tags(cx),
            Tab::Trees => self.render_trees(cx),
            Tab::Blame => self.render_blame(diff.as_deref(), cx),
            Tab::Branches => self.render_branches_tab(&repo, room, cx),
            Tab::Output => self.render_output_tab(out, room, cx),
        };

        let root = v_flex()
            .w_full()
            .min_w_0()
            .gap_3()
            .child(header_bar)
            .children(trust_banner)
            .children(self.render_confirm(cx))
            .children(self.render_pending(cx))
            .child(tabs_bar)
            .child(body)
            .child(crate::ui::dialog_footer_row(
                Some(
                    div()
                        .text_color(if status_err { danger } else { muted })
                        .child(if status_msg.is_empty() {
                            trf("Корень: {}", &[&repo.root.to_string_lossy()])
                        } else {
                            status_msg
                        })
                        .into_any_element(),
                ),
                if self.embedded {
                    Vec::new()
                } else {
                    vec![Button::new("git-close")
                        .small()
                        .label(tr("Закрыть"))
                        .on_click(|_, window, cx| window.close_dialog(cx))
                        .into_any_element()]
                },
            ));
        let size_cell = self.panel_size.clone();
        let weak_self = cx.entity().downgrade();
        let track_height = self.embedded;
        let measurer = canvas(
            move |bounds, window, cx| {
                let (w, h) = (f32::from(bounds.size.width), f32::from(bounds.size.height));
                let (pw, ph) = size_cell.get();
                let changed = (pw - w).abs() >= 1.0 || (track_height && (ph - h).abs() >= 1.0);
                if changed {
                    size_cell.set((w, if track_height { h } else { ph }));
                    let weak = weak_self.clone();
                    window.defer(cx, move |_, cx| {
                        let _ = weak.update(cx, |_, cx| cx.notify());
                    });
                }
            },
            |_, _, _, _| {},
        )
        .absolute()
        .inset_0()
        .size_full();
        if self.embedded {
            div()
                .relative()
                .size_full()
                .child(measurer)
                .child(div().id("git-page-scroll").size_full().p_3().overflow_y_scroll().child(root))
                .into_any_element()
        } else {
            div().relative().w_full().child(measurer).child(root).into_any_element()
        }
    }
}
