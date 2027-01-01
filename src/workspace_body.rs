//! Conflicts, jobs, pane views, splits, splitters and side panels.

use super::*;

impl Workspace {
    /// Copy/move jobs with progress, pause and cancel, above the status bar.
    /// Opens a conflict dialog if any running file operation is waiting for a
    /// user decision. Called from `watch_jobs` (never inside `render`).
    fn check_pending_conflict(&self, window: &mut Window, cx: &mut Context<Self>) {
        let jobs: Vec<std::sync::Arc<ops::Job>> = ops::JOBS.lock().unwrap_or_else(|e| e.into_inner()).clone();
        if jobs.is_empty() {
            return;
        }
        // Ask about the first pending conflict (globally guarded across windows).
        // A window that showed it and is gone gives the question back.
        {
            let mut owner = ASKING_CONFLICT.lock().unwrap_or_else(|e| e.into_inner());
            if owner.is_some_and(|w| !cx.windows().iter().any(|h| h.window_id() == w)) {
                *owner = None;
            }
        }
        let pending = jobs.iter().find_map(|job| {
            let password = job.password_prompt();
            (password.is_some() || job.asking.lock().unwrap_or_else(|e| e.into_inner()).is_some())
                .then_some((job, password))
        });
        let mine = window.window_handle().window_id();
        let claimed = pending.is_some() && {
            let mut owner = ASKING_CONFLICT.lock().unwrap_or_else(|e| e.into_inner());
            owner.is_none() && owner.replace(mine).is_none()
        };
        if let Some((job, password)) = pending.filter(|_| claimed) {
            if let Some((label, retry)) = password {
                let job = job.clone();
                pane::archive_password_dialog(label, retry, window, cx, move |answer, _, _| {
                    match answer {
                        Some(password) => job.answer_password(password),
                        None => job.request_cancel(),
                    }
                    *ASKING_CONFLICT.lock().unwrap_or_else(|e| e.into_inner()) = None;
                });
                return;
            }
            let name = job.asking.lock().unwrap_or_else(|e| e.into_inner()).clone().unwrap_or_default();
            let deleting = job.delete_question.load(std::sync::atomic::Ordering::Acquire);
            // Read by the job's thread before it asked.
            let rows = job.asking_versions.lock().unwrap_or_else(|e| e.into_inner()).clone();
            let job = job.clone();
            let for_all = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
            // Answered once, by whatever comes first: a button, Esc, the
            // dialog closing. No answer = the operation is cancelled.
            let settled = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
            let settle = {
                let (job, settled) = (job.clone(), settled.clone());
                std::rc::Rc::new(move |answer: Option<(ops::Conflict, bool)>| {
                    if settled.swap(true, std::sync::atomic::Ordering::SeqCst) {
                        return;
                    }
                    match answer {
                        Some((c, all)) => job.answer(c, all),
                        None => job.request_cancel(),
                    }
                    *ASKING_CONFLICT.lock().unwrap_or_else(|e| e.into_inner()) = None;
                })
            };
            window.open_centered(cx, move |dialog, _, cx| {
                let muted = cx.theme().muted_foreground;
                let all_on = for_all.load(std::sync::atomic::Ordering::Relaxed);
                let choice = |id: &'static str, label: &'static str, c: ops::Conflict| {
                    let (settle, for_all) = (settle.clone(), for_all.clone());
                    Button::new(id).small().label(label).on_click(move |_, window, cx| {
                        settle(Some((c, for_all.load(std::sync::atomic::Ordering::Relaxed))));
                        window.close_dialog(cx);
                    })
                };
                let warn = cx.theme().warning;
                // Two rows, "from" and "into" a folder, to the second; the
                // newer one is marked only when it is newer by a second or more.
                let version = |label: String, info: Option<(u64, Option<std::time::SystemTime>)>, newer: bool| {
                    let (size, when) = info.map_or((String::new(), tr("нет сведений").to_string()), |(s, t)| {
                        (fs::format_size(s), fs::format_time_secs(t))
                    });
                    h_flex()
                        .gap_3()
                        .child(div().flex_1().min_w_0().truncate().child(label))
                        .child(div().w(crate::ui::s(80.)).flex_shrink_0().text_right().child(size))
                        .child(
                            div()
                                .w(crate::ui::s(210.))
                                .flex_shrink_0()
                                .whitespace_nowrap()
                                .child(if newer { trf("{} · новее", &[&when]) } else { when }),
                        )
                };
                let table = rows.clone().map(|v| {
                    let (ta, tb) = (v.new.and_then(|x| x.1), v.old.and_then(|x| x.1));
                    let order = fs::newer_of(ta, tb);
                    let a_newer = order == Some(Some(std::cmp::Ordering::Greater));
                    let b_newer = order == Some(Some(std::cmp::Ordering::Less));
                    let place = |p: &std::path::Path| p.parent().map(fs::display_name).unwrap_or_default();
                    v_flex()
                        .gap_1()
                        .text_sm()
                        .child(version(trf("Из папки «{}»", &[&place(&v.from)]), v.new, a_newer))
                        .child(version(trf("В папке «{}»", &[&place(&v.to)]), v.old, b_newer))
                        .when(order == Some(None), |d| {
                            d.child(div().text_xs().text_color(muted).child(tr("Время изменения отличается меньше чем на секунду")))
                        })
                        .when(b_newer, |d| {
                            d.child(
                                div()
                                    .text_xs()
                                    .text_color(warn)
                                    .child(tr("Файл в папке назначения новее: «Заменить» удалит более свежую версию")),
                            )
                        })
                        .child(div().text_xs().text_color(muted).child(trf(
                            "«Оставить оба» назовёт копию «{}»",
                            &[&fs::display_name(&v.both)],
                        )))
                });
                let cancel = {
                    let settle = settle.clone();
                    Button::new("c-cancel").small().ghost().label(tr("Отменить операцию")).on_click(move |_, window, cx| {
                        settle(None);
                        window.close_dialog(cx);
                    })
                };
                if deleting {
                    let skip_all = settle.clone();
                    let on_esc = settle.clone();
                    let on_close = settle.clone();
                    return dialog.title(tr("Не удалось удалить объект"))
                        .w(crate::ui::s(630.))
                        .on_ok(|_, _, _| false)
                        .on_cancel(move |_, _, _| { on_esc(None); true })
                        .on_close(move |_, _, _| on_close(None))
                        .child(div().id("delete-detail").max_h(crate::ui::s(180.)).overflow_y_scroll().child(name.clone()))
                        .footer(h_flex().flex_wrap().gap_2()
                            .child(cancel)
                            .child(choice("delete-skip", tr("Пропустить"), ops::Conflict::Skip))
                            .child(Button::new("delete-skip-all").small().label(tr("Пропустить все")).on_click(move |_, window, cx| {
                                skip_all(Some((ops::Conflict::Skip, true)));
                                window.close_dialog(cx);
                            }))
                            .child(choice("delete-retry", tr("Повторить попытку"), ops::Conflict::Replace)));
                }
                let toggle = {
                    let for_all = for_all.clone();
                    h_flex()
                        .id("c-all")
                        .gap_2()
                        .items_center()
                        .cursor_pointer()
                        .child(
                            gpui_kit::component::checkbox::Checkbox::new("c-all-box")
                                .checked(all_on)
                                // The caption beside it is drawn apart: name it.
                                .accessibility_label(tr("Применить к остальным конфликтам")),
                        )
                        .child(div().text_sm().child(tr("Применить к остальным конфликтам")))
                        .on_click(move |_, window, _| {
                            for_all.fetch_xor(true, std::sync::atomic::Ordering::Relaxed);
                            window.refresh();
                        })
                };
                let (on_esc, on_closed) = (settle.clone(), settle.clone());
                dialog
                    .title(trf("«{}» уже есть", &[&name]))
                    .w(crate::ui::s(560.))
                    .close_button(false)
                    .overlay_closable(false)
                    // Enter decides nothing: only a chosen button does.
                    .on_ok(|_, _, _| false)
                    // Esc = "Cancel the operation".
                    .on_cancel(move |_, _, _| {
                        on_esc(None);
                        true
                    })
                    .on_close(move |_, _, _| on_closed(None))
                    .child(
                        v_flex()
                            .gap_3()
                            .children(table)
                            .when(rows.is_none(), |d| {
                                d.child(div().text_color(muted).child(trf("«{}» уже есть в папке назначения.", &[&name])))
                            })
                            .child(toggle),
                    )
                    .footer(
                        h_flex()
                            .w_full()
                            .gap_2()
                            .child(cancel)
                            .child(div().flex_1())
                            .child(choice("c-skip", tr("Пропустить"), ops::Conflict::Skip))
                            .child(choice("c-rename", tr("Оставить оба"), ops::Conflict::Rename))
                            .child(choice("c-replace", tr("Заменить"), ops::Conflict::Replace)),
                    )
            });
        }
    }

    pub(super) fn render_jobs(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> Option<AnyElement> {
        // The operations center shows them instead.
        if crate::settings::General::get(cx).ui.ops_button || self.jobs_snapshot.is_empty() {
            return None;
        }
        let border = cx.theme().border;
        let mut panel = v_flex().gap_1().px_3().py_1().border_t_1().border_color(border);
        let ws = cx.entity().downgrade();
        for job in &self.jobs_snapshot {
            panel = panel.child(commands::job_row(job, false, ws.clone(), cx));
        }
        Some(panel.into_any_element())
    }

    /// Redraws the jobs panel while jobs run; drops finished ones after a while.
    pub(super) fn watch_jobs(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self._jobs_task = Some(cx.spawn_in(window, async move |this, cx| {
            let mut seen = u64::MAX;
            ops::touched_since(&mut seen);
            let mut jobs_before = (false, 0, 0u64);
            let mut save_err_before = crate::settings::save_error();
            let mut cloud_rev = crate::cloud_vfs::dirty_revision();
            let mut cloud_accounts: HashMap<String, u64> = HashMap::new();
            let mut sizes = (crate::folder_sizes::revision(), std::time::Instant::now());
            #[cfg(windows)]
            let mut on_taskbar = None;
            loop {
                cx.background_executor().timer(std::time::Duration::from_millis(250)).await;
                #[cfg(windows)]
                if this.update_in(cx, |_, window, cx| commands::downloads_on_taskbar(&mut on_taskbar, window, cx)).is_err() {
                    break;
                }
                let save_err_now = crate::settings::save_error();
                if save_err_now != save_err_before {
                    save_err_before = save_err_now;
                    if this.update(cx, |_, cx| crate::signals::bump_save_error(cx)).is_err() {
                        break;
                    }
                }
                let Ok(center) = this.read_with(cx, |_, cx| crate::settings::General::get(cx).ui.ops_button) else { break };
                let (running, count, fp, snapshot) = commands::tidy_jobs(center);
                let jobs_key = (running, count, fp);
                // Redraw while an operation is running or whenever the job list/state changed.
                let busy = running || jobs_key != jobs_before;
                jobs_before = jobs_key;
                if busy
                    && this
                        .update(cx, |ws, cx| {
                            ws.jobs_snapshot = snapshot;
                            crate::signals::bump_ops(cx);
                            cx.notify();
                        })
                        .is_err()
                {
                    break;
                }
                // Something on a cloud changed (a transfer ended, a delete...):
                // clouds have no folder watcher, so reload their panes.
                if this.update_in(cx, |ws, window, cx| ws.check_pending_conflict(window, cx)).is_err() {
                    break;
                }
                // An unknown SFTP server asks whether to trust its key.
                if let Some(req) = crate::cloud_vfs::take_hostkey_request()
                    && this.update_in(cx, |_, window, cx| crate::cloud_ui::ask_host_key(req, window, cx)).is_err()
                {
                    break;
                }
                let cur_cloud = crate::cloud_vfs::dirty_revision();
                if cur_cloud != cloud_rev {
                    cloud_rev = cur_cloud;
                    if this.update(cx, |ws, cx| ws.reload_cloud_panes(&mut cloud_accounts, cx)).is_err() {
                        break;
                    }
                }
                let done = ops::touched_since(&mut seen);
                if !done.is_empty() && this.update(cx, |ws, cx| ws.reload_touched_panes(&done, cx)).is_err() {
                    break;
                }
                if sizes.0 != crate::folder_sizes::revision() && sizes.1.elapsed() >= crate::folder_sizes::LOOK_EVERY {
                    sizes = (crate::folder_sizes::revision(), std::time::Instant::now());
                    let shown = this.update(cx, |ws, cx| {
                        for p in ws.all_panes() {
                            p.update(cx, |pane, cx| pane.look_at_sizes(cx));
                        }
                    });
                    if shown.is_err() {
                        break;
                    }
                }
                if busy && this.update(cx, |_, cx| cx.notify()).is_err() {
                    break;
                }
            }
        }));
    }

    /// A pane, or the start page when the pane is on it.
    fn pane_view(&self, pane: &Entity<FilePane>, cx: &mut Context<Self>) -> AnyElement {
        let (home, disk, downloads, git, parents) = {
            let p = pane.read(cx);
            let home = p.location().is_home() && !p.is_search();
            let disk = p.disk_view().cloned();
            let downloads = p.downloads_view().cloned();
            let git = p.git_view().cloned();
            let parents = p.parent_columns();
            (home, disk, downloads, git, parents)
        };
        let focus = pane.read(cx).focus_handle();
        let base: AnyElement = if home {
            self.render_home(pane, cx).into_any_element()
        } else if let Some(view) = disk {
            div().size_full().key_context(pane::CONTEXT).track_focus(&focus).child(cached_view(view)).into_any_element()
        } else if let Some(view) = downloads {
            div().size_full().key_context(pane::CONTEXT).track_focus(&focus).child(cached_view(view)).into_any_element()
        } else if let Some(view) = git {
            div().size_full().key_context(pane::CONTEXT).track_focus(&focus).child(cached_view(view)).into_any_element()
        } else {
            // Cached: a frame caused by another view (hovering rows of the other
            // pane, the preview, the sidebar) reuses this pane's last layout and
            // paint instead of building it again.
            let list = if no_view_cache() {
                pane.clone().into_any_element()
            } else {
                pane.clone().cached(StyleRefinement::default().size_full()).into_any_element()
            };
            match parents {
                Some(parents) => {
                    let width_cell = parents.read(cx).slot_width();
                    let parents_weak = parents.downgrade();
                    div()
                        .relative()
                        .size_full()
                        .child(
                            canvas(
                                move |b, window, cx| {
                                    let w = f32::from(b.size.width);
                                    if (width_cell.get() - w).abs() >= 1.0 {
                                        width_cell.set(w);
                                        let weak = parents_weak.clone();
                                        window.defer(cx, move |_, cx| {
                                            let _ = weak.update(cx, |_, cx| cx.notify());
                                        });
                                    }
                                },
                                |_, _, _, _| {},
                            )
                            .absolute()
                            .size_full(),
                        )
                        .child(
                            h_flex()
                                .size_full()
                                .child(parents)
                                .child(div().flex_1().min_w_0().h_full().child(list)),
                        )
                        .into_any_element()
                }
                None => list,
            }
        };
        if self.pane() == pane {
            if let Some(overlay) = self.hop_rows_overlay(cx) {
                return div().relative().size_full().child(base).child(overlay).into_any_element();
            }
        }
        base
    }

    /// Subtle header badge marking the exact F5/F6 destination pane. With 3+
    /// panes, clicking a non-active pane's pin badge pins/unpins it as target.
    fn render_transfer_target_badge(
        &self,
        id: PaneId,
        pane_eid: EntityId,
        active: bool,
        can_target: bool,
        split_count: usize,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        if active || !can_target || split_count < 2 {
            return None;
        }
        let target = self.transfer_target_id() == Some(id);
        let theme = cx.theme();
        let (primary, muted, hover, border) =
            (theme.primary, theme.muted_foreground, theme.list_hover, theme.border);
        if split_count == 2 {
            return Some(
                div()
                    .flex_shrink_0()
                    .text_color(muted)
                    .child(tr("цель F5/F6"))
                    .into_any_element(),
            );
        }
        let tooltip = tr("цель F5/F6");
        Some(
            h_flex()
                .id(("transfer-target-pin", id as usize))
                .flex_shrink_0()
                .items_center()
                .gap_0p5()
                .px_1()
                .py_0p5()
                .rounded_sm()
                .cursor_pointer()
                .border_1()
                .when(target, |d| {
                    d.bg(primary.opacity(0.16))
                        .border_color(primary.opacity(0.35))
                        .text_color(primary)
                })
                .when(!target, |d| {
                    d.border_color(border.opacity(0.35))
                        .text_color(muted)
                        .hover(move |s| s.bg(hover).text_color(primary))
                })
                .child(Icon::new(Lucide::Pin).size_3())
                .when(target, |d| d.child("→ F5/F6"))
                .tooltip(move |window, cx| {
                    gpui_kit::component::tooltip::Tooltip::new(tooltip).build(window, cx)
                })
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |this, _, _, cx| {
                        cx.stop_propagation();
                        this.toggle_transfer_pin(pane_eid, cx);
                    }),
                )
                .into_any_element(),
        )
    }

    fn render_split_node(
        &self,
        node: &folderfox_core::split_tree::SplitNode,
        split: &SplitLayout<Entity<FilePane>>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        use folderfox_core::split_tree::{SplitAxis, SplitNode};
        let design = crate::design::resolve::ResolvedDesign::get(cx);
        let islands = design.islands_gap > 0.0;
        match node {
            SplitNode::Pane { id } => {
                let id = *id;
                let Some(pane) = split.get(id) else {
                    return div().flex_1().into_any_element();
                };
                let active = split.active_id() == id;
                let title = pane.read(cx).title();
                let can_target = crate::location::can_receive_transfer(pane.read(cx).location());
                let split_count = split.ids().len();
                let theme = cx.theme();
                let (border, primary, muted, fg, bar_bg) = (
                    design.border_color(theme.border),
                    theme.primary,
                    theme.muted_foreground,
                    theme.foreground,
                    crate::glass::title(theme.title_bar, cx),
                );
                let view = self.pane_view(pane, cx);
                let pane_id = pane.entity_id();
                let transfer_badge =
                    self.render_transfer_target_badge(id, pane_id, active, can_target, split_count, cx);
                v_flex()
                    .id(("split-leaf", id as usize))
                    .flex_1()
                    .min_w_0()
                    .min_h_0()
                    .size_full()
                    .overflow_hidden()
                    .when(islands, |d| d.rounded(px(design.radius)))
                    .border_1()
                    .border_color(if active {
                        primary.opacity(0.65)
                    } else if islands {
                        border
                    } else {
                        border.opacity(0.5)
                    })
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, _, window, cx| {
                            this.activate_split_pane(id, window, cx);
                        }),
                    )
                    .child(
                        h_flex()
                            .h(crate::ui::s(24.))
                            .px_2()
                            .gap_2()
                            .items_center()
                            .bg(bar_bg)
                            .border_b_1()
                            .border_color(border)
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .truncate()
                                    .text_xs()
                                    .text_color(if active { fg } else { muted })
                                    .child(title),
                            )
                            .when_some(transfer_badge, |d, badge| d.child(badge))
                            .child(self.render_pane_close(id, cx)),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .min_h_0()
                            .overflow_hidden()
                            .bg(crate::glass::files(cx))
                            // On the way down: rows and other parts of the pane stop
                            // the press from bubbling up to the leaf handler above.
                            .capture_any_mouse_down(cx.listener(move |this, _, window, cx| {
                                this.mark_active(pane_id, window, cx);
                            }))
                            .child(view),
                    )
                    .into_any_element()
            }
            SplitNode::Split { axis, ratio, first, second } => {
                let first_el = self.render_split_node(first, split, cx);
                let second_el = self.render_split_node(second, split, cx);
                let border = design.border_color(cx.theme().border);
                let gap = if islands {
                    px(crate::ui::sf(design.islands_gap.max(5.)))
                } else {
                    px(2.)
                };
                let gap_color = if islands { transparent_black() } else { border };
                match axis {
                    SplitAxis::Horizontal => h_flex()
                        .size_full()
                        .min_w_0()
                        .min_h_0()
                        .child(div().h_full().min_w_0().flex_shrink_0().w(relative(*ratio)).child(first_el))
                        .child(div().w(gap).h_full().flex_shrink_0().bg(gap_color))
                        .child(div().h_full().flex_1().min_w_0().overflow_hidden().child(second_el))
                        .into_any_element(),
                    SplitAxis::Vertical => v_flex()
                        .size_full()
                        .min_w_0()
                        .min_h_0()
                        .child(div().w_full().min_h_0().flex_shrink_0().h(relative(*ratio)).child(first_el))
                        .child(div().h(gap).w_full().flex_shrink_0().bg(gap_color))
                        .child(div().w_full().flex_1().min_h_0().overflow_hidden().child(second_el))
                        .into_any_element(),
                }
            }
        }
    }

    /// The cross in the header of a pane of a split tab.
    fn render_pane_close(&self, id: PaneId, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let (fg, muted) = (cx.theme().foreground, cx.theme().muted_foreground);
        div()
            .id(("split-close", id as usize))
            .role(Role::Button)
            .aria_label(tr("Закрыть панель"))
            .cursor_pointer()
            .p(px(2.))
            .rounded_sm()
            .text_color(muted)
            .hover(move |s| s.text_color(fg))
            .tooltip(|window, cx| {
                gpui_kit::component::tooltip::Tooltip::new(tr("Закрыть панель")).build(window, cx)
            })
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, _, window, cx| {
                    cx.stop_propagation();
                    this.close_split_pane(id, window, cx);
                }),
            )
            .child(Icon::new(Lucide::X).size(crate::ui::s(12.)))
    }

    pub(super) fn render_center(&self, cx: &mut Context<Self>) -> AnyElement {
        let _part = crate::perf::part("ws:center");
        let design = crate::design::resolve::ResolvedDesign::get(cx);
        let islands = design.islands_gap > 0.0;
        let has_panel_border = design.border_style != crate::design::style::BorderStyle::None;
        let panel_border = design.border_color(cx.theme().border);
        let tab = &self.tabs[self.active];
        if !tab.layout.is_split() {
            let view = self.pane_view(tab.active(), cx);
            let single = div()
                .flex_1()
                .min_w_0()
                .h_full()
                .overflow_hidden()
                .bg(crate::glass::files(cx))
                .when(islands, |d| {
                    d.rounded(px(design.radius))
                        .when(has_panel_border, |d| d.border_1().border_color(panel_border))
                })
                .child(view)
                .into_any_element();
            return self.wrap_tab_split_drop_zones(single, cx);
        }
        // Two panes side by side have a divider to drag and say which is the
        // source; any other tree is drawn leaf by leaf.
        let (Some(share), &[left, right]) = (tab.layout.dual_ratio(), tab.layout.ids().as_slice()) else {
            let tree_el = self.render_split_node(tab.layout.tree(), &tab.layout, cx);
            return self.wrap_tab_split_drop_zones(tree_el, cx);
        };
        let design = crate::design::resolve::ResolvedDesign::get(cx);
        let sw = splitter_thickness(&design);
        let center_box = self.center_box.clone();
        // A saved 15/85 split may leave one side too narrow: each keeps
        // PANE_MIN_W while the two fit (the saved share stays).
        let split = visible_split(share, f32::from(center_box.get().size.width) / crate::ui::scale(), sw);
        let dual = h_flex()
            .relative()
            .flex_1()
            .min_w_0()
            .h_full()
            .child(canvas(move |b, _, _| center_box.set(b), |_, _, _, _| {}).absolute().size_full())
            .child(
                div()
                    .h_full()
                    .min_w_0()
                    .flex_shrink_0()
                    .w(relative(split))
                    .child(self.render_side(left, cx)),
            )
            .child(self.render_splitter(Splitter::Dual, cx))
            .child(
                div()
                    .h_full()
                    .flex_1()
                    .min_w_0()
                    .overflow_hidden()
                    .child(self.render_side(right, cx)),
            )
            .into_any_element();
        self.wrap_tab_split_drop_zones(dual, cx)
    }

    /// A thin vertical divider: drag to resize, double click to reset.
    pub(super) fn render_splitter(&self, which: Splitter, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let design = crate::design::resolve::ResolvedDesign::get(cx);
        let islands = design.islands_gap > 0.0;
        let (border, hover) = (design.border_color(theme.border), theme.primary);
        let active = self.dragging.is_some_and(|d| d.0 == which);
        let horizontal = which == Splitter::PreviewBottom;
        // The side panel and the preview have an edge of their own.
        let line = if active {
            hover
        } else if islands || matches!(which, Splitter::Sidebar | Splitter::Preview) {
            transparent_black()
        } else {
            border
        };
        // Floating islands keep a generously wide splitter hit area in the
        // gap between panels, so dragging never lands in a dead zone.
        let thickness = crate::ui::s(splitter_thickness(&design));
        div()
            .id(match which {
                Splitter::Sidebar => "split-sidebar",
                Splitter::Preview => "split-preview",
                Splitter::PreviewBottom => "split-preview-bottom",
                Splitter::Dual => "split-dual",
            })
            .flex_shrink_0()
            .flex()
            .when(!horizontal, |d| {
                d.w(thickness)
                    .h_full()
                    .cursor_col_resize()
                    .justify_center()
                    .child(div().w(px(1.)).h_full().bg(line))
            })
            .when(horizontal, |d| {
                d.h(thickness)
                    .w_full()
                    .cursor_row_resize()
                    .flex_col()
                    .justify_center()
                    .child(div().h(px(1.)).w_full().bg(line))
            })
            .hover(move |s| s.bg(hover.opacity(0.25)))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, ev: &MouseDownEvent, _, cx| {
                    cx.stop_propagation();
                    if ev.click_count == 2 {
                        match which {
                            Splitter::Sidebar => this.sidebar_w = SIDEBAR_W,
                            Splitter::Preview => this.preview_w = PREVIEW_W,
                            Splitter::PreviewBottom => this.preview_h = PREVIEW_H,
                            Splitter::Dual => this.set_dual_split(0.5),
                        }
                        this.dragging = None;
                        this.schedule_save(cx);
                    } else {
                        let design = crate::design::resolve::ResolvedDesign::get(cx);
                        let sw = splitter_thickness(&design);
                        let value = match which {
                            Splitter::Sidebar => this.sidebar_w,
                            Splitter::Preview => this.preview_w,
                            Splitter::PreviewBottom => visible_bottom_height(
                                this.preview_h,
                                (f32::from(this.body_box.get().size.height) / crate::ui::scale()
                                    - design.islands_gap * 2.0)
                                    .max(0.),
                                this.per_pane,
                                sw,
                            ),
                            Splitter::Dual => visible_split(
                                this.tabs[this.active].layout.dual_ratio().unwrap_or(this.split),
                                f32::from(this.center_box.get().size.width) / crate::ui::scale(),
                                sw,
                            ),
                        };
                        let at = if which == Splitter::PreviewBottom { ev.position.y } else { ev.position.x };
                        this.dragging = Some((which, f32::from(at), value));
                    }
                    cx.notify();
                }),
            )
    }

    /// The left pane's share, the same in every tab with two panes side by side.
    fn set_dual_split(&mut self, share: f32) {
        self.split = share;
        for tab in &mut self.tabs {
            tab.layout.set_dual_ratio(share);
        }
    }

    pub(super) fn on_drag_splitter(&mut self, ev: &MouseMoveEvent, window: &mut Window, cx: &mut Context<Self>) {
        // Guard against stuck GPUI drags when MouseUp was lost (e.g. external app
        // stole focus on double-click, or TitleBar swallowed WM_LBUTTONUP on a tab).
        if ev.pressed_button != Some(MouseButton::Left) && cx.has_active_drag() {
            self.tab_drag = None;
            self.tab_press_prev_active = None;
            self.tab_split_drop = None;
            cx.stop_active_drag(window);
            cx.notify();
        }
        let Some((which, start_x, start)) = self.dragging else { return };
        if ev.pressed_button != Some(MouseButton::Left) {
            self.dragging = None;
            self.schedule_save(cx);
            cx.notify();
            return;
        }
        let x = f32::from(ev.position.x);
        let width = f32::from(window.viewport_size().width);
        let height = f32::from(window.viewport_size().height);
        let sc = crate::ui::scale();
        match which {
            Splitter::PreviewBottom => {
                let y = f32::from(ev.position.y);
                self.preview_h = (start - (y - start_x) / sc).clamp(120., (height * 0.75 / sc).max(120.));
            }
            Splitter::Sidebar => self.sidebar_w = (start + (x - start_x) / sc).clamp(SIDEBAR_MIN_W, (width * 0.5 / sc).max(SIDEBAR_MIN_W)),
            Splitter::Preview => self.preview_w = (start - (x - start_x) / sc).clamp(180., (width * 0.7 / sc).max(180.)),
            Splitter::Dual => {
                // The share at the grab plus the pointer's way over the
                // measured width of the two panes; limits after that.
                let center = f32::from(self.center_box.get().size.width).max(1.);
                self.set_dual_split((start + (x - start_x) / center).clamp(0.15, 0.85));
            }
        }
        cx.notify()
    }

    /// One side in dual mode: path strip (classic highlight or Canvas-First 2px top accent bar).
    fn render_side(&self, id: PaneId, cx: &mut Context<Self>) -> AnyElement {
        let layout = &self.tabs[self.active].layout;
        let Some(pane) = layout.get(id) else { return div().into_any_element() };
        let (active, side) = (layout.active_id() == id, usize::from(layout.first() != pane));
        let theme = cx.theme();
        let design = crate::design::resolve::ResolvedDesign::get(cx);
        let islands = design.islands_gap > 0.0;
        let panel_border = design.border_color(theme.border);
        let has_panel_border = design.border_style != crate::design::style::BorderStyle::None;
        let (border, fg, muted, primary, bg) = (
            panel_border,
            theme.foreground,
            theme.muted_foreground,
            theme.primary,
            crate::glass::panel(cx),
        );
        let pane_ref = pane.read(cx);
        let this_caps = pane_ref.caps();
        let can_be_target = crate::location::can_receive_transfer(pane_ref.location());
        let is_transfer_source = this_caps.has(crate::location::LocationCaps::ROWS);
        let other_can_receive = layout
            .inactive()
            .is_some_and(|o| crate::location::can_receive_transfer(o.read(cx).location()));
        let role_label: Option<&'static str> = if active {
            Some(if is_transfer_source && other_can_receive {
                tr("● источник")
            } else {
                tr("● активно")
            })
        } else {
            None
        };
        let split_count = layout.ids().len();
        // A real folder: its parent may be cut, its own name always shows.
        // Pages of the app (home, disk usage, downloads, network) by name.
        let p = &pane_ref.path;
        let page = pane_ref.is_search() || !pane_ref.location().is_on_disk();
        let (parent, last) = if page {
            (String::new(), pane_ref.title())
        } else {
            match (p.parent(), p.file_name()) {
                (Some(dir), Some(name)) => {
                    let dir = dir.to_string_lossy();
                    let sep = if dir.ends_with(std::path::MAIN_SEPARATOR) { "" } else { std::path::MAIN_SEPARATOR_STR };
                    (format!("{dir}{sep}"), name.to_string_lossy().into_owned())
                }
                _ => (String::new(), p.to_string_lossy().into_owned()),
            }
        };
        let target = pane.clone();
        let view = self.pane_view(pane, cx);
        let transfer_badge = self.render_transfer_target_badge(
            id,
            target.entity_id(),
            active,
            can_be_target,
            split_count,
            cx,
        );
        v_flex()
            .size_full()
            .min_w_0()
            .h_full()
            .when(islands, |d| {
                d.rounded(px(design.radius))
                    .overflow_hidden()
                    .when(has_panel_border, |d| d.border_1().border_color(panel_border))
            })
            .when(self.per_pane, |d| d.child(self.render_side_tabs(side, cx)))
            .child(div().h(crate::ui::s(2.)).w_full().flex_shrink_0().bg(if active { primary } else { transparent_black() }))
            .child(
                div()
                    .id(("side", pane.entity_id()))
                    .h(crate::ui::s(24.))
                    .flex_shrink_0()
                    .px_2()
                    .flex()
                    .items_center()
                    .border_b_1()
                    .border_color(border)
                    .bg(bg)
                    .gap_2()
                    .text_xs()
                    .font_weight(if active { FontWeight::MEDIUM } else { FontWeight::NORMAL })
                    .text_color(if active { fg } else { muted })
                    .child(div().min_w_0().truncate().child(parent))
                    .child(div().flex_shrink_0().max_w(relative(0.7)).truncate().child(last))
                    .child(div().flex_1())
                    // In words too: which side is copied from, which to (only when transfer is valid).
                    .when_some(role_label, |d, label| {
                        d.child(
                            div()
                                .flex_shrink_0()
                                .text_color(if active { primary } else { muted })
                                .child(label),
                        )
                    })
                    .when_some(transfer_badge, |d, badge| d.child(badge))
                    .when(!self.per_pane, |d| d.child(self.render_pane_close(id, cx)))
                    .on_mouse_down(MouseButton::Left, move |_, window, cx| {
                        target.update(cx, |pane, cx| pane.focus(window, cx));
                    }),
            )
            .child(div().flex_1().min_h_0().overflow_hidden().child(view))
            .into_any_element()
    }
}
