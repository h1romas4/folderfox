//! The window toolbar.

use super::*;

impl Workspace {
    pub(super) fn render_toolbar(&self, viewport_w: f32, cx: &mut Context<Self>) -> impl IntoElement {
        prof_scope!("toolbar render");
        let _part = crate::perf::part("toolbar");
        let pane_ref = self.pane().read(cx);
        let (back, forward, up) = (pane_ref.can_go_back(), pane_ref.can_go_forward(), pane_ref.can_go_up());
        let ui = crate::settings::General::get(cx).ui;
        let (commands, ops_button) = (ui.command_bar, ui.ops_button);
        let filter = pane_ref.filter.clone();
        let filter_visible = pane_ref.filter_open || !filter.read(cx).value().is_empty() || crate::settings::General::get(cx).fields_open;
        let current_path = pane_ref.path.clone();
        let search_title = pane_ref.is_search().then(|| pane_ref.title());
        let dual = self.tabs[self.active].layout.is_split();
        let previewing = self.preview.is_some();
        let fields_open = crate::settings::General::get(cx).fields_open;
        let search_visible = fields_open
            || self.search_open
            || !self.search.read(cx).value().is_empty();
        let pane = self.pane().clone();
        let theme = cx.theme();
        let (bar_bg, border, muted, fg, accent) = (
            crate::glass::canvas(cx),
            theme.border,
            theme.muted_foreground,
            theme.foreground,
            theme.accent,
        );
        type PaneFn = fn(&mut FilePane, &mut Window, &mut Context<FilePane>);
        let ws_nav = cx.entity().downgrade();
        let nav = move |id: &'static str, icon: IconName, tip: &'static str, enabled: bool, f: PaneFn, history: Option<bool>| {
            let pane = pane.clone();
            let ws = ws_nav.clone();
            let button = Button::new(id)
                .ghost()
                .small()
                .icon(icon)
                .named_tooltip(tip)
                .disabled(!enabled)
                .on_click(move |_, window, cx| pane.update(cx, |pane, cx| f(pane, window, cx)));
            if let Some(forward) = history {
                button.on_mouse_down(MouseButton::Right, move |ev, window, cx| {
                    cx.stop_propagation();
                    window.prevent_default();
                    let _ = ws.update(cx, |ws, cx| ws.open_history_menu(forward, ev.position, window, cx));
                })
            } else {
                button
            }
        };
        let ws_handle = cx.entity().downgrade();
        let address_for_paste = self.address.clone();
        h_flex()
            .h(crate::ui::s(36.))
            .gap_1()
            .px_2()
            .bg(bar_bg)
            .border_b_1()
            .border_color(border)
            .items_center()
            .child(nav("back", IconName::ArrowLeft, tr("Назад"), back, FilePane::go_back, Some(false)))
            .child(nav("forward", IconName::ArrowRight, tr("Вперёд"), forward, FilePane::go_forward, Some(true)))
            .child(nav("up", IconName::ArrowUp, tr("Вверх"), up, FilePane::go_up, None))
            .child(nav("refresh", IconName::RefreshCw, tr("Обновить"), true, |pane, _, cx| pane.refresh(cx), None))
            .child(div().w(px(1.)).h(crate::ui::s(16.)).mx_0p5().bg(border))
            .child({
                let path = current_path;
                div()
                    .flex_1()
                    .min_w_0()
                    .relative()
                    .when(self.address_editing, |d| {
                        d.key_context("AddressBar")
                            .on_action(cx.listener(Self::on_address_complete))
                            .on_action(cx.listener(Self::on_address_complete_prev))
                            .capture_key_down(cx.listener(Self::on_address_key))
                            .child({
                                let ws = ws_handle.clone();
                                let address = address_for_paste.clone();
                                Input::new(&self.address).small().on_paste(move |item, window, cx| {
                                    let Some(text) = item.text() else { return false };
                                    if !is_full_path_paste(&text) {
                                        return false;
                                    }
                                    let Some(path) = parse_clipboard_path(&text) else { return false };
                                    let cleaned = path.to_string_lossy().into_owned();
                                    address.update(cx, |input, cx| input.set_value(cleaned.clone(), window, cx));
                                    let ws = ws.clone();
                                    window.defer(cx, move |_window, cx| {
                                        let _ = ws.update(cx, |ws, cx| {
                                            ws.update_suggestions(cleaned, cx);
                                            cx.notify();
                                        });
                                    });
                                    // Swallow the paste: the whole field was replaced.
                                    true
                                })
                            })
                            .when(!self.suggest.is_empty(), |d| d.child(self.render_suggestions(cx)))
                    })
                    .when(!self.address_editing, |d| {
                        let max_crumbs = if viewport_w < 780. {
                            3
                        } else if viewport_w < 1050. {
                            4
                        } else {
                            6
                        };
                        let full_crumbs = breadcrumbs(&path);
                        let crumbs = compact_crumbs(&full_crumbs, max_crumbs);
                        let overflow_ix = (full_crumbs.len() > max_crumbs && crumbs.len() < full_crumbs.len())
                            .then_some(1);
                        let hidden_crumbs: Vec<PathBuf> = if overflow_ix.is_some() {
                            let tail_path = crumbs.get(2).map(|(_, p)| p.clone());
                            let tail_start = tail_path
                                .and_then(|tp| full_crumbs.iter().position(|(_, p)| *p == tp))
                                .unwrap_or(full_crumbs.len());
                            full_crumbs
                                .iter()
                                .skip(1)
                                .take(tail_start.saturating_sub(1))
                                .map(|(_, p)| p.clone())
                                .collect()
                        } else {
                            Vec::new()
                        };
                        let last_ix = crumbs.len().saturating_sub(1);
                        // No "/" after a root crumb that already ends with a separator or
                        // directly before a "/" root crumb ("Disk analysis / / home").
                        let sep_after: Vec<bool> = crumbs
                            .iter()
                            .enumerate()
                            .map(|(i, (l, _))| {
                                !l.ends_with(['/', '\\']) && crumbs.get(i + 1).is_none_or(|(next, _)| next != "/")
                            })
                            .collect();
                        let sep_paths: Vec<Option<PathBuf>> = (0..crumbs.len())
                            .map(|i| (i > 0 && sep_after[i - 1]).then(|| crumbs[i - 1].1.clone()))
                            .collect();
                        let is_search = search_title.is_some();
                        d.child(
                            h_flex()
                                .id("address-breadcrumbs")
                                .w_full()
                                .h(crate::ui::s(28.))
                                .px_1p5()
                                .rounded_md()
                                .hover(move |s| s.bg(accent.opacity(0.35)))
                                .gap_0p5()
                                .items_center()
                                .overflow_x_scroll()
                                .restrict_scroll_to_axis()
                                .track_scroll(&self.crumbs_scroll)
                                .on_scroll(cx.listener(|this, ev: &ScrollEvent, _, cx| {
                                    let delta = ev.delta.pixel_delta(crate::ui::s(24.));
                                    // Vertical wheel over the address bar scrolls the
                                    // crumbs sideways; horizontal input is left to GPUI.
                                    if f32::from(delta.x) != 0. {
                                        return;
                                    }
                                    let dy = f32::from(delta.y);
                                    if dy == 0. {
                                        return;
                                    }
                                    let off = this.crumbs_scroll.offset();
                                    let max = f32::from(this.crumbs_scroll.max_offset().x).max(0.);
                                    let next = (f32::from(off.x) + dy).clamp(-max, 0.);
                                    if next != f32::from(off.x) {
                                        this.crumbs_scroll.set_offset(point(px(next), off.y));
                                        cx.notify();
                                    }
                                    cx.stop_propagation();
                                }))
                                .when_some(search_title.clone(), |bar, q_title| {
                                    let p_clear = self.pane().clone();
                                    bar.child(Icon::new(Lucide::Search).size_3p5().text_color(cx.theme().primary))
                                        .child(
                                            div()
                                                .px_1p5()
                                                .text_xs()
                                                .font_weight(FontWeight::MEDIUM)
                                                .text_color(fg)
                                                .truncate()
                                                .child(q_title),
                                        )
                                        .child(
                                            Button::new("crumb-clear-search")
                                                .ghost()
                                                .xsmall()
                                                .icon(IconName::Close)
                                                .named_tooltip(tr("Выйти из поиска"))
                                                .on_click(cx.listener(move |this, _, window, cx| {
                                                    cx.stop_propagation();
                                                    this.search.update(cx, |s, cx| s.set_value("", window, cx));
                                                    p_clear.update(cx, |p, cx| p.search(String::new(), window, cx));
                                                })),
                                        )
                                })
                                .when(!is_search, |bar| {
                                    bar.children(crumbs.into_iter().enumerate().map(|(i, (label, seg_path))| {
                                    let (drop_c1, drop_c2, spr_c1, spr_c2) = (
                                        seg_path.clone(),
                                        seg_path.clone(),
                                        seg_path.clone(),
                                        seg_path.clone(),
                                    );
                                    let drop_bg = accent;
                                    let is_last = i == last_ix;
                                    let is_overflow = overflow_ix == Some(i);
                                    let hidden = hidden_crumbs.clone();
                                    let sep_path = sep_paths.get(i).and_then(|p| p.clone());
                                    let tip_ws = ws_handle.clone();
                                    let tip_path = seg_path.clone();
                                    let tip_title = label.clone();
                                    h_flex()
                                        .gap_0p5()
                                        .items_center()
                                        .min_w_0()
                                        .when(is_last, |c| c.flex_shrink_0().max_w(crate::ui::s(240.)))
                                        .when(!is_last, |c| c.flex_shrink(1.).max_w(crate::ui::s(160.)))
                                        .when_some(sep_path, |c, sep_path| {
                                            let ws_menu = ws_handle.clone();
                                            c.child(
                                                div()
                                                    .id(("crumb-sep", i))
                                                    .flex_shrink_0()
                                                    .h_full()
                                                    .px_1()
                                                    .flex()
                                                    .items_center()
                                                    .cursor_pointer()
                                                    .text_xs()
                                                    .text_color(muted.opacity(0.6))
                                                    .hover(move |s| s.bg(accent).text_color(fg))
                                                    .tooltip(|window, cx| {
                                                        gpui_kit::component::tooltip::Tooltip::new(tr("Подпапки"))
                                                            .build(window, cx)
                                                    })
                                                    .child("/")
                                                    .on_mouse_down(MouseButton::Left, move |ev, window, cx| {
                                                        cx.stop_propagation();
                                                        let _ = ws_menu.update(cx, |ws, cx| {
                                                            ws.open_sibling_menu(
                                                                sep_path.clone(),
                                                                ev.position,
                                                                window,
                                                                cx,
                                                            );
                                                        });
                                                    }),
                                            )
                                        })
                                        .child(
                                            div()
                                                .id(("crumb", i))
                                                .min_w_0()
                                                .truncate()
                                                .px_1p5()
                                                .py_0p5()
                                                .rounded_md()
                                                .text_xs()
                                                .font_weight(if is_last {
                                                    FontWeight::MEDIUM
                                                } else {
                                                    FontWeight::NORMAL
                                                })
                                                .text_color(if is_last { fg } else { muted })
                                                .cursor_pointer()
                                                .hover(move |s| s.bg(accent).text_color(fg))
                                                .when(!is_last, |c| {
                                                    let prefetch_path = tip_path.clone();
                                                    c.on_hover(cx.listener(move |this, over: &bool, _, cx| {
                                                        if *over {
                                                            this.prefetch_folder_summary(prefetch_path.clone(), cx);
                                                        }
                                                    }))
                                                    .tooltip(move |window, cx| {
                                                        let summary = tip_ws.upgrade().and_then(|ws| {
                                                            ws.read(cx).hover_summaries.get(&tip_path).cloned()
                                                        });
                                                        hover_card_view(
                                                            tip_path.clone(),
                                                            tip_title.clone(),
                                                            summary,
                                                            window,
                                                            cx,
                                                        )
                                                    })
                                                })
                                                .drag_over::<DraggedFiles>(move |s, _, _, _| s.bg(drop_bg))
                                                .drag_over::<ExternalPaths>(move |s, _, _, _| s.bg(drop_bg))
                                                .on_drag_move(cx.listener(move |this, ev: &DragMoveEvent<DraggedFiles>, window, cx| {
                                                    let inside = ev.bounds.contains(&ev.event.position);
                                                    let mods = window.modifiers();
                                                    let paths = ev.drag(cx).paths.clone();
                                                    pane::update_drag_hint(&paths, &spr_c1, inside, mods.shift, mods.control, cx);
                                                    if i != last_ix && inside {
                                                        this.arm_spring_crumb(spr_c1.clone(), window, cx);
                                                    } else if this.spring_crumb.as_ref() == Some(&spr_c1) {
                                                        this.clear_spring();
                                                    }
                                                }))
                                                .on_drag_move(cx.listener(move |this, ev: &DragMoveEvent<ExternalPaths>, window, cx| {
                                                    if i != last_ix && ev.bounds.contains(&ev.event.position) {
                                                        this.arm_spring_crumb(spr_c2.clone(), window, cx);
                                                    } else if this.spring_crumb.as_ref() == Some(&spr_c2) {
                                                        this.clear_spring();
                                                    }
                                                }))
                                                .on_drop(cx.listener(move |this, d: &DraggedFiles, window, cx| {
                                                    cx.stop_propagation();
                                                    this.clear_spring();
                                                    pane::clear_drag_hint(cx);
                                                    pane::drop_files(d.paths.to_vec(), drop_c1.clone(), window, cx);
                                                }))
                                                .on_drop(cx.listener(move |this, d: &ExternalPaths, window, cx| {
                                                    cx.stop_propagation();
                                                    this.clear_spring();
                                                    pane::drop_files(d.paths().to_vec(), drop_c2.clone(), window, cx);
                                                }))
                                                .child(
                                                    h_flex()
                                                        .gap_1()
                                                        .items_center()
                                                        .min_w_0()
                                                        .child(div().min_w_0().truncate().child(label))
                                                        .when_some(
                                                            self.hop_hint_for(&HopTarget::Crumb(seg_path.clone())),
                                                            |d, code| d.child(hop_badge(&code, cx)),
                                                        ),
                                                )
                                                .on_mouse_down(
                                                    MouseButton::Left,
                                                    cx.listener(move |this, ev: &MouseDownEvent, window, cx| {
                                                        cx.stop_propagation();
                                                        if is_overflow {
                                                            if !hidden.is_empty() {
                                                                this.open_ancestor_menu(
                                                                    hidden.clone(),
                                                                    ev.position,
                                                                    window,
                                                                    cx,
                                                                );
                                                            }
                                                        } else {
                                                            this.navigate(seg_path.clone(), window, cx);
                                                        }
                                                    }),
                                                ),
                                        )
                                    }))
                                })
                                .child(
                                    div()
                                        .id("crumb-edit-trigger")
                                        .flex_1()
                                        .min_w(crate::ui::s(28.))
                                        .h_full()
                                        .cursor_text()
                                        .on_mouse_down(
                                            MouseButton::Left,
                                            cx.listener(|this, _, window, cx| {
                                                cx.stop_propagation();
                                                this.on_focus_address(&FocusAddress, window, cx);
                                            }),
                                        ),
                                ),
                        )
                    })
            })
            .when(!commands, |bar| bar.child(
                Button::new("tb-palette")
                    .ghost()
                    .small()
                    .icon(Lucide::Command)
                    .named_tooltip(trf("Палитра команд  {}", &[&keymap::shortcut("OpenPalette", cx)]))
                    .on_click(cx.listener(|_, _, window, cx| {
                        window.dispatch_action(Box::new(OpenPalette), cx);
                    })),
            ))
            .child(
                Button::new("tb-filter-btn")
                    .ghost()
                    .small()
                    .icon(Lucide::ListFilter)
                    .selected(filter_visible || self.pane().read(cx).filter_spec().is_active())
                    .named_tooltip(trf("Фильтр  {}", &[&keymap::shortcut("FocusFilter", cx)]))
                    .on_click(cx.listener(move |this, _, window, cx| {
                        let pane = this.pane().clone();
                        let (open, empty) = {
                            let p = pane.read(cx);
                            (p.filter_open, p.filter.read(cx).value().is_empty())
                        };
                        if open && empty {
                            pane.update(cx, |p, cx| {
                                p.filter_open = false;
                                cx.notify();
                            });
                            this.leave_input(window, cx);
                            cx.notify();
                        } else {
                            this.on_focus_filter(&FocusFilter, window, cx);
                        }
                    })),
            )
            .when(filter_visible, |d| {
                d.child(
                    div()
                        .id("tb-filter-field")
                        .w(crate::ui::s(150.))
                        .min_w(crate::ui::s(70.))
                        .flex_shrink(1.)
                        .overflow_hidden()
                        // Room for the focus ring, which is drawn around the field.
                        .p(px(3.))
                        .m(px(-3.))
                        .capture_key_down(cx.listener(|this, ev: &KeyDownEvent, window, cx| {
                            if ev.keystroke.key == "escape" && !ev.keystroke.modifiers.modified() {
                                // First Escape resets the active filter immediately and focuses the list.
                                cx.stop_propagation();
                                let pane = this.pane().clone();
                                pane.update(cx, |p, cx| p.reset_filter(window, cx));
                                this.leave_input(window, cx);
                            }
                        }))
                        .child(Input::new(&filter).small().cleanable(true))
                        .with_animation(
                            "tb-filter-in",
                            Animation::new(crate::motion::fast()).with_easing(crate::motion::ease),
                            |d, t| d.opacity(t),
                        ),
                )
            })
            .child(
                Button::new("tb-search-btn")
                    .ghost()
                    .small()
                    .icon(Lucide::Search)
                    .selected(search_visible)
                    .named_tooltip(search_hint(cx))
                    .on_click(cx.listener(|this, _, window, cx| {
                        if this.search_open && this.search.read(cx).value().is_empty() {
                            this.search_open = false;
                            this.leave_input(window, cx);
                            cx.notify();
                        } else {
                            this.on_focus_search(&FocusSearch, window, cx)
                        }
                    })),
            )
            .when(search_visible, |d| {
                d.child(
                    div()
                        .id("tb-search-field")
                        .w(crate::ui::s(190.))
                        .min_w(crate::ui::s(80.))
                        .flex_shrink(1.)
                        .overflow_hidden()
                        // Room for the focus ring, which is drawn around the field.
                        .p(px(3.))
                        .m(px(-3.))
                        .capture_key_down(cx.listener(|this, ev: &KeyDownEvent, window, cx| {
                            let ks = &ev.keystroke;
                            if ks.key == "escape" && !ks.modifiers.modified() {
                                cx.stop_propagation();
                                this.search_open = false;
                                this.leave_input(window, cx);
                                return;
                            }
                            if !ks.modifiers.modified() && (ks.key == "up" || ks.key == "down") {
                                cx.stop_propagation();
                                let current = this.search.read(cx).value().to_string();
                                let next = if ks.key == "up" {
                                    this.search_history.prev(&current)
                                } else {
                                    this.search_history.next()
                                };
                                if let Some(text) = next {
                                    this.search.update(cx, |input, cx| input.set_value(text, window, cx));
                                }
                                cx.notify();
                            }
                        }))
                        .child(Input::new(&self.search).small().cleanable(true))
                        .with_animation(
                            "tb-search-in",
                            Animation::new(crate::motion::fast()).with_easing(crate::motion::ease),
                            |d, t| d.opacity(t),
                        ),
                )
            })
            .when(crate::plugins::search_plugin_id().is_some(), |d| {
                d.child(
                    Button::new("tb-semantic-btn")
                        .ghost()
                        .small()
                        .icon(Lucide::ScanEye)
                        .named_tooltip(trf("Умный поиск  {}", &[&keymap::shortcut("OpenSemanticSearch", cx)]))
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.on_open_semantic_search(&OpenSemanticSearch, window, cx);
                        })),
                )
            })
            .map(|bar| {
                if commands {
                    return bar;
                }
                bar.child(div().w(px(1.)).h(crate::ui::s(18.)).mx_0p5().bg(border))
            .child(
                Button::new("dual")
                    .ghost()
                    .small()
                    .icon(Lucide::Columns2)
                    .selected(dual)
                    .named_tooltip(trf("Две панели  {}", &[&keymap::shortcut("ToggleDual", cx)]))
                    .on_click(cx.listener(|this, _, window, cx| {
                        this.on_toggle_dual(&ToggleDual, window, cx)
                    })),
            )
            .when(dual, |bar| {
                bar.child(
                    Button::new("compare-panes")
                        .ghost()
                        .small()
                        .icon(Lucide::ArrowLeftRight)
                        .named_tooltip(trf("Сравнить панели  {}", &[&keymap::shortcut("ComparePanes", cx)]))
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.on_compare(&ComparePanes, window, cx)
                        })),
                )
                .child(
                    Button::new("per-pane-tabs")
                        .ghost()
                        .small()
                        .icon(IconName::GalleryVerticalEnd)
                        .selected(self.per_pane)
                        .named_tooltip(if self.per_pane {
                            tr("Вкладки у каждой панели — сделать общими")
                        } else {
                            tr("Общие вкладки — сделать у каждой панели свои")
                        })
                        .on_click(cx.listener(|this, _, window, cx| {
                            let on = !this.per_pane;
                            this.set_per_pane(on, window, cx);
                        })),
                )
            })
            .child(
                Button::new("preview")
                    .ghost()
                    .small()
                    .icon(Lucide::Eye)
                    .selected(previewing)
                    .named_tooltip(trf("Предпросмотр  {}", &[&keymap::shortcut("TogglePreview", cx)]))
                    .on_click(cx.listener(|this, _, window, cx| {
                        this.on_toggle_preview(&TogglePreview, window, cx)
                    })),
            )
            .when(previewing, |bar| {
                bar.child(
                    Button::new("preview-place")
                        .ghost()
                        .small()
                        .icon(if self.preview_bottom { IconName::PanelBottom } else { IconName::PanelRight })
                        .named_tooltip(if self.preview_bottom {
                            tr("Предпросмотр снизу — переставить вправо")
                        } else {
                            tr("Предпросмотр справа — переставить вниз")
                        })
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.preview_bottom = !this.preview_bottom;
                            this.schedule_save(cx);
                            cx.notify();
                        })),
                )
            })
            .child(
                Button::new("filters")
                    .ghost()
                    .small()
                    .icon(Lucide::SlidersHorizontal)
                    .selected(self.show_filters || self.pane().read(cx).filter_spec().is_active())
                    .named_tooltip(trf("Фильтры и группы  {}  (в поле фильтра: *.jpg; *.png или /regex/)", &[&keymap::shortcut("ToggleFilters", cx)]))
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.show_filters = !this.show_filters;
                        cx.notify();
                    })),
            )
            })
            .when(crate::downloads_ui::offered(cx), |bar| {
                bar.child(
                    Button::new("tb-downloads")
                        .ghost()
                        .small()
                        .icon(Lucide::Download)
                        .selected(matches!(
                            self.pane().read(cx).location(),
                            crate::location::Location::Downloads
                        ))
                        .named_tooltip(trf("Загрузки  {}", &[&keymap::shortcut("OpenDownloads", cx)]))
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.on_open_downloads(&OpenDownloads, window, cx);
                        })),
                )
            })
            .when(ops_button, |bar| bar.child(self.render_ops_button(cx)))
    }
}
