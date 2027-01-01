//! Cleanup categories of the disk view: scanning, confirmation, running and their widgets.

use super::*;

impl DiskView {
    fn set_tab(&mut self, tab: Tab, cx: &mut Context<Self>) {
        if self.tab == tab {
            return;
        }
        self.tab = tab;
        self.category_scan = None;
        self.category_items.clear();
        self.category_selected.clear();
        self.category_loading = false;
        self.category_gen = self.category_gen.wrapping_add(1);
        if let Tab::Cleanup(category) = tab
            && let Some(dir) = self.dir.clone()
        {
            self.start_category_scan(dir, category, cx);
        }
        cx.notify();
    }

    fn start_category_scan(&mut self, root: PathBuf, category: disk_cleanup::Category, cx: &mut Context<Self>) {
        let generation = self.category_gen.wrapping_add(1);
        self.category_gen = generation;
        self.category_loading = true;
        self.category_items.clear();
        self.category_selected.clear();
        let stop = Arc::new(AtomicBool::new(false));
        let stop_work = stop.clone();
        let task = cx.spawn(async move |this, cx| {
            let items = cx
                .background_spawn(async move { disk_cleanup::scan_category(&root, category, &stop_work) })
                .await;
            let _ = this.update(cx, |v, cx| {
                if v.category_gen != generation || v.tab != Tab::Cleanup(category) {
                    return;
                }
                v.category_loading = false;
                v.category_items = items;
                v.category_scan = None;
                cx.notify();
            });
        });
        self.category_scan = Some(CategoryScan { stop, _task: task });
    }

    pub(super) fn reload_category(&mut self, cx: &mut Context<Self>) {
        if let (Tab::Cleanup(category), Some(dir)) = (self.tab, self.dir.clone()) {
            self.start_category_scan(dir, category, cx);
        }
    }

    fn select_all_category(&mut self, cx: &mut Context<Self>) {
        self.category_selected = self.category_items.iter().map(|entry| entry.path.clone()).collect();
        cx.notify();
    }

    pub(super) fn clear_category_selection(&mut self, cx: &mut Context<Self>) {
        self.category_selected.clear();
        cx.notify();
    }

    fn toggle_category_item(&mut self, path: PathBuf, cx: &mut Context<Self>) {
        if !self.category_selected.remove(&path) {
            self.category_selected.insert(path);
        }
        cx.notify();
    }

    fn category_selected_size(&self) -> u64 {
        self.category_items
            .iter()
            .filter(|entry| self.category_selected.contains(&entry.path))
            .map(|entry| entry.size)
            .sum()
    }

    fn clean_category(&mut self, forever: bool, window: &mut Window, cx: &mut Context<Self>) {
        let Some(root) = self.dir.clone().filter(|_| !self.cleaning) else {
            return;
        };
        if !matches!(self.tab, Tab::Cleanup(_)) {
            return;
        }
        let selection = self.category_selected.clone();
        if selection.is_empty() {
            return;
        }
        let paths: Vec<PathBuf> = selection.iter().cloned().collect();
        let home = dirs::home_dir();
        if paths.iter().any(|p| p.parent().is_none() || Some(p) == home.as_ref()) {
            window.push_notification(tr("Эту папку целиком удалить нельзя"), cx);
            return;
        }
        let size = self.category_selected_size();
        let tab = self.tab;
        let empty_dirs_only = matches!(tab, Tab::Cleanup(disk_cleanup::Category::Empty));
        self.cleaning = true;
        cx.spawn_in(window, async move |this, cx| {
            let plan = cx
                .background_spawn(async move {
                    let free = fs::space_of(&root).map(|s| s.0);
                    if empty_dirs_only {
                        disk_cleanup::build_empty_plan(&root, &paths, free)
                    } else {
                        disk_cleanup::build_plan(&root, &paths, free)
                    }
                })
                .await;
            let _ = cx.update(|window, cx| {
                let _ = this.update(cx, |v, cx| {
                    v.cleaning = false;
                    if v.dir.as_ref() == Some(&plan.root)
                        && v.tab == tab
                        && v.category_selected == selection
                    {
                        v.confirm_cleanup(plan, forever, size, window, cx);
                    }
                });
            });
        })
        .detach();
    }

    pub(super) fn delete_action(&mut self, forever: bool, window: &mut Window, cx: &mut Context<Self>) {
        match self.tab {
            Tab::Overview => self.delete(forever, window, cx),
            Tab::Cleanup(_) => self.clean_category(forever, window, cx),
        }
    }

    pub(super) fn confirm_cleanup(
        &mut self,
        plan: CleanupPlan,
        forever: bool,
        size: u64,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let count = plan.items.len();
        let plan = Arc::new(plan);
        if count == 0 {
            self.run_cleanup(plan, forever, size, cx);
            return;
        }
        let view = cx.entity().downgrade();
        let confirmed = plan.clone();
        let start = move |_: &mut Window, cx: &mut App| {
            let _ = view.update(cx, |v, cx| v.run_cleanup(confirmed.clone(), forever, size, cx));
        };
        if !forever {
            pane::confirm_bulk(crate::ops::FileOp::Recycle, count, None, window, cx, start);
            return;
        }
        let body = if count == 1 {
            trf(
                "Удалить «{}» навсегда? Корзина не используется, отменить нельзя.",
                &[&fs::display_name(&plan.items[0].path)],
            )
        } else {
            let names = plan
                .items
                .iter()
                .take(4)
                .map(|i| fs::display_name(&i.path))
                .collect::<Vec<_>>();
            format!(
                "{}\n{}",
                trf(
                    "Объектов: {} в папке «{}». Корзина не используется, отменить нельзя.",
                    &[&count, &fs::display_name(&plan.root)]
                ),
                names.join(", ")
            )
        };
        // Like FilePane, never let Enter confirm an irreversible operation.
        window.open_centered(cx, move |dialog, _, _| {
            let start = start.clone();
            dialog
                .title(crate::ui::dialog_title(tr("Удалить навсегда?")))
                .child(body.clone())
                .on_ok(|_, _, _| false)
                .on_cancel(|_, _, _| true)
                .footer(
                crate::ui::Commands::default()
                        .child(
                            Button::new("du-cancel")
                                .label(tr("Отмена"))
                                .on_click(|_, window, cx| window.close_dialog(cx)),
                        )
                        .child(
                            Button::new("du-delete")
                                .danger()
                                .label(tr("Удалить навсегда"))
                                .on_click(move |_, window, cx| {
                                    window.close_dialog(cx);
                                    start(window, cx);
                                }),
                        ),
                )
        });
    }

    fn run_cleanup(&mut self, plan: Arc<CleanupPlan>, forever: bool, size: u64, cx: &mut Context<Self>) {
        if self.cleaning || self.dir.as_ref() != Some(&plan.root) {
            return;
        }
        self.cleaning = true;
        self.cleanup_report = None;
        self.undo = None;
        cx.notify();
        cx.spawn(async move |this, cx| {
            let (report, gone, since, size) = cx
                .background_spawn(async move {
                    let since = SystemTime::now();
                    let gone = std::cell::RefCell::new(Vec::new());
                    let report = disk_cleanup::execute_plan(&plan, forever, |batch| {
                        crate::ops::trash_paths(batch)?;
                        gone.borrow_mut().extend_from_slice(batch);
                        Ok(())
                    });
                    let dirs = plan
                        .items
                        .iter()
                        .filter_map(|i| i.path.parent().map(Path::to_owned))
                        .collect();
                    crate::ops::note_changed_dirs(dirs);
                    let gone = gone.into_inner();
                    let size = if report.skipped == 0 {
                        size
                    } else {
                        let moved: HashSet<_> = gone.iter().collect();
                        plan.items
                            .iter()
                            .filter(|i| moved.contains(&i.path))
                            .map(|i| i.expected_size)
                            .sum()
                    };
                    (report, gone, since, size)
                })
                .await;
            let _ = this.update(cx, |v, cx| {
                v.cleaning = false;
                if !gone.is_empty() {
                    v.offer_undo(gone, since, size, cx);
                }
                v.cleanup_report = Some(report);
                v.rescan(cx);
                cx.notify();
            });
        })
        .detach();
    }

    fn render_tab(&self, id: ElementId, label: &'static str, target: Tab, cx: &mut Context<Self>) -> Button {
        Button::new(id)
            .ghost()
            .small()
            .label(label)
            .selected(self.tab == target)
            .on_click(cx.listener(move |this, _, _, cx| this.set_tab(target, cx)))
    }

    pub(super) fn render_tabs(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let border = cx.theme().border;
        h_flex()
            .flex_wrap()
            .min_h(s(34.))
            .flex_shrink_0()
            .px_2()
            .py_1()
            .gap_1()
            .items_center()
            .border_b_1()
            .border_color(border)
            .child(self.render_tab("du-tab-overview".into(), tr("Обзор"), Tab::Overview, cx))
            .children(disk_cleanup::Category::available().map(|category| {
                let target = Tab::Cleanup(category);
                self.render_tab(
                    ("du-tab-cleanup", category as usize).into(),
                    category_label(category),
                    target,
                    cx,
                )
            }))
    }

    pub(super) fn render_category_toolbar(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let (border, muted) = (theme.border, theme.muted_foreground);
        let total: u64 = self.category_items.iter().map(|entry| entry.size).sum();
        let status = if self.category_loading {
            tr("Сканирование…").to_string()
        } else {
            trf("Найдено: {}, {}", &[&self.category_items.len(), &fs::format_size(total)])
        };
        h_flex()
            .flex_wrap()
            .min_h(s(36.))
            .flex_shrink_0()
            .px_2()
            .py_1()
            .gap_1()
            .items_center()
            .border_b_1()
            .border_color(border)
            .child(div().flex_grow(1.).text_xs().text_color(muted).child(status))
            .child(
                Button::new("du-cat-select-all")
                    .ghost()
                    .xsmall()
                    .label(tr("Выбрать всё"))
                    .disabled(self.category_loading || self.category_items.is_empty())
                    .on_click(cx.listener(|this, _, _, cx| this.select_all_category(cx))),
            )
            .child(
                Button::new("du-cat-clear")
                    .ghost()
                    .xsmall()
                    .label(tr("Снять выбор"))
                    .disabled(self.category_selected.is_empty())
                    .on_click(cx.listener(|this, _, _, cx| this.clear_category_selection(cx))),
            )
            .child(
                Button::new("du-cat-trash")
                    .xsmall()
                    .danger()
                    .icon(Lucide::Trash)
                    .label(trf("В корзину ({})", &[&self.category_selected.len()]))
                    .disabled(self.category_selected.is_empty() || self.cleaning)
                    .on_click(cx.listener(|this, _, window, cx| this.clean_category(false, window, cx))),
            )
    }

    pub(super) fn render_category(&mut self, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme();
        let (muted, fg, hover_bg, active_bg) =
            (theme.muted_foreground, theme.foreground, theme.list_hover, theme.list_active);
        let mono = theme.mono_font_family.clone();
        let root = self.dir.clone().unwrap_or_default();
        let list = if self.category_loading {
            v_flex()
                .flex_1()
                .min_h_0()
                .items_center()
                .justify_center()
                .child(div().text_sm().text_color(muted).child(tr("Сканирование…")))
                .into_any_element()
        } else if self.category_items.is_empty() {
            v_flex()
                .flex_1()
                .min_h_0()
                .items_center()
                .justify_center()
                .child(div().text_sm().text_color(muted).child(tr("Ничего не найдено")))
                .into_any_element()
        } else {
            v_flex()
                .id("du-category-list")
                .flex_1()
                .min_h_0()
                .overflow_y_scroll()
                .px_1()
                .py_1()
                .children(self.category_items.iter().enumerate().map(|(i, item)| {
                    let checked = self.category_selected.contains(&item.path);
                    let is_dir = item.is_dir;
                    let size = item.size;
                    let toggle_path = item.path.clone();
                    let shown = item
                        .path
                        .strip_prefix(&root)
                        .map(|p| p.display().to_string())
                        .unwrap_or_else(|_| item.path.display().to_string());
                    h_flex()
                        .id(("du-cat-row", i))
                        .w_full()
                        .h(s(30.))
                        .px_1()
                        .gap_2()
                        .items_center()
                        .rounded_sm()
                        .when(checked, |d| d.bg(active_bg))
                        .when(!checked, |d| d.hover(|d| d.bg(hover_bg)))
                        .child(
                            Checkbox::new(("du-cat-chk", i))
                                .checked(checked)
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    this.toggle_category_item(toggle_path.clone(), cx);
                                })),
                        )
                        .child(
                            Icon::new(if is_dir { Lucide::Folder } else { Lucide::File })
                                .size(s(14.))
                                .text_color(muted),
                        )
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .truncate()
                                .text_xs()
                                .text_color(fg)
                                .child(shown),
                        )
                        .child(
                            div()
                                .flex_shrink_0()
                                .font_family(mono.clone())
                                .text_xs()
                                .text_color(muted)
                                .child(fs::format_size(size)),
                        )
                }))
                .into_any_element()
        };
        v_flex()
            .size_full()
            .child(list)
            .child(self.render_category_foot(cx))
            .into_any_element()
    }

    fn render_category_foot(&self, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme();
        let border = theme.border;
        let foot = h_flex()
            .h(s(32.))
            .flex_shrink_0()
            .px_2()
            .gap_2()
            .items_center()
            .border_t_1()
            .border_color(border)
            .bg(theme.secondary.opacity(0.45))
            .text_xs();
        let text = |t: String| div().flex_1().min_w_0().truncate().child(t);
        if let Some((gone, _, size, _)) = &self.undo {
            let offer = h_flex().size_full().gap_2().items_center();
            let offer = offer
                .child(text(trf("В корзину перемещено: {}, {}", &[&gone.len(), &fs::format_size(*size)])))
                .child(
                    Button::new("du-undo").small().icon(Lucide::Undo2).label(tr("Отменить")).on_click(cx.listener(
                        |this, _, window, cx| {
                            let Some((gone, since, ..)) = this.undo.take() else { return };
                            this.cleanup_report = None;
                            let back = crate::trash::undelete(gone, since);
                            cx.spawn_in(window, async move |_, cx| {
                                if let Ok(Err(e)) = back.await {
                                    let _ = cx.update(|window, cx| window.push_notification(crate::i18n::say(&e), cx));
                                }
                            })
                            .detach();
                            cx.notify();
                        },
                    )),
                );
            return foot.child(crate::motion::fade("du-undo-in", offer)).into_any_element();
        }
        if self.category_selected.is_empty() {
            return div().into_any_element();
        }
        let size = self.category_selected_size();
        foot.child(text(trf("Выбрано: {}, {}", &[&self.category_selected.len(), &fs::format_size(size)])))
            .child(
                Button::new("du-cat-foot-trash")
                    .small()
                    .icon(Lucide::Trash)
                    .label(tr("В корзину"))
                    .disabled(self.cleaning)
                    .on_click(cx.listener(|this, _, window, cx| this.clean_category(false, window, cx))),
            )
            .into_any_element()
    }

    /// Contextual action strip under the picture: hidden in idle/hover state
    /// (passive status lives in the Workspace status bar), shown only for Undo
    /// or active selection actions.
    pub(super) fn render_cleanup(&self, report: &disk_cleanup::CleanupOutcome, cx: &mut Context<Self>) -> impl IntoElement {
        let mut details = vec![
            trf("Освобождено: {}", &[&fs::format_size(report.freed_bytes)]),
            trf("Удалено: {}", &[&report.deleted]),
        ];
        if report.skipped > 0 {
            details.push(trf("Пропущено: {}", &[&report.skipped]));
        }
        if let Some((before, after)) = report.free_before.zip(report.free_after) {
            details.push(trf(
                "Свободно: {} → {}",
                &[&fs::format_size(before), &fs::format_size(after)],
            ));
        }
        h_flex()
            .flex_shrink_0()
            .items_center()
            .px_3()
            .py_2()
            .gap_2()
            .bg(cx.theme().secondary.opacity(0.6))
            .child(
                v_flex()
                    .flex_1()
                    .min_w_0()
                    .gap_1()
                    .child(div().text_sm().child(tr("Очистка завершена")))
                    .child(div().text_xs().child(details.join("  ·  ")))
                    .when_some(report.errors.first(), |d, error| {
                        d.child(div().text_xs().truncate().child(crate::i18n::say(error)))
                    }),
            )
            .child(
                Button::new("du-dismiss")
                    .small()
                    .ghost()
                    .label("×")
                    .named_tooltip(tr("Закрыть"))
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.cleanup_report = None;
                        cx.notify();
                    })),
            )
    }
}
