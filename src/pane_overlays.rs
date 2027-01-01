//! Drop ghost, typeahead, badges, restore pill, hover card and group header.

use super::*;

impl FilePane {
    /// Whether a drop right now is a read-only Alt preview drop (never writes).
    /// Checks live OS Alt state on Windows as well because GPUI's cached
    /// `window.modifiers()` can be stale during external OLE drops.
    pub(super) fn is_alt_preview_drop(&self, window: &Window) -> bool {
        self.ghost_drop.is_some() || window.modifiers().alt || Self::os_alt_key_down()
    }

    /// Translucent non-interactive preview of what an Alt-drop would do.
    pub(super) fn render_ghost_drop(&self, cx: &App) -> Option<AnyElement> {
        if !cx.has_active_drag() {
            return None;
        }
        let preview = self.ghost_drop.as_ref()?;
        let theme = cx.theme();
        let (fg, muted, primary, warning, border, bg) = (
            theme.foreground,
            theme.muted_foreground,
            theme.primary,
            theme.warning,
            theme.border,
            theme.popover,
        );
        let mut header = h_flex()
            .items_center()
            .gap_1()
            .text_xs()
            .font_weight(FontWeight::MEDIUM)
            .child(div().text_color(primary).child(trf("+{} файлов", &[&preview.incoming_count])));
        if preview.conflict_count > 0 {
            header =
                header.child(div().text_color(warning).child(trf("· {} конфл.", &[&preview.conflict_count])));
        }
        if let Some(bytes) = preview.total_bytes {
            header = header.child(div().text_color(muted).child(format!("· {}", fs::format_list_size(bytes))));
        }
        header = header.child(div().text_color(muted).child(tr("Alt — примерка (без записи)")));
        let rows = preview.entries.iter().map(|entry| {
            let (color, badge) = if entry.conflict {
                (warning, tr("заменит?"))
            } else {
                (primary, tr("новый"))
            };
            h_flex()
                .items_center()
                .justify_between()
                .gap_2()
                .px_2()
                .py_0p5()
                .rounded_sm()
                .border_1()
                .border_dashed()
                .border_color(color.opacity(0.5))
                .bg(color.opacity(0.08))
                .opacity(0.75)
                .child(div().min_w_0().truncate().text_color(fg).child(entry.name.clone()))
                .child(div().flex_shrink_0().text_color(color).child(badge))
        });
        Some(
            v_flex()
                .absolute()
                .left_2()
                .right_2()
                .bottom_2()
                .p_2()
                .gap_1()
                .rounded_md()
                .border_1()
                .border_color(border)
                .bg(bg.opacity(0.88))
                .shadow_md()
                .text_xs()
                .child(header)
                .children(rows)
                .when(preview.overflow > 0, |d| {
                    d.child(div().text_color(muted).child(trf("+ ещё {}", &[&preview.overflow])))
                })
                .into_any_element(),
        )
    }

    /// Bottom-right badge with the type-ahead prefix being typed.
    pub(super) fn render_typeahead(&self, cx: &App) -> Option<AnyElement> {
        if self.typeahead.is_empty() {
            return None;
        }
        let theme = cx.theme();
        Some(
            div()
                .absolute()
                .bottom_2()
                .right_3()
                .px_2()
                .py_0p5()
                .rounded_md()
                .border_1()
                .border_color(theme.border)
                .bg(theme.popover)
                .shadow_md()
                .text_sm()
                .text_color(if self.typeahead_miss { theme.danger } else { theme.foreground })
                .child(self.typeahead.clone())
                .into_any_element(),
        )
    }

    /// Compact strip under the pane header: content-search toggle, clickable
    /// freeze-order pill and subtle "changing now" indicator. None when all
    /// are inactive.
    pub(super) fn render_pane_badges(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let changing = self.active_changing_now();
        if !self.freeze_order && changing.is_empty() && self.search.is_none() {
            return None;
        }
        let theme = cx.theme();
        let (primary, warning, muted, border, hover) = (
            theme.primary,
            theme.warning,
            theme.muted_foreground,
            crate::design::resolve::ResolvedDesign::get(cx).border_color(theme.border),
            theme.list_hover,
        );
        let mut row = h_flex()
            .id("pane-badges")
            .flex_shrink_0()
            .px_3()
            .py_0p5()
            .gap_1p5()
            .items_center()
            .text_xs();
        if self.search.is_some() {
            let content = self.content_search_active();
            row = row.child(
                div()
                    .id("content-search-toggle")
                    .flex()
                    .items_center()
                    .gap_1()
                    .px_1p5()
                    .py_0p5()
                    .rounded_md()
                    .cursor_pointer()
                    .border_1()
                    .border_color(if content { primary.opacity(0.4) } else { border })
                    .when(content, |d| d.bg(primary.opacity(0.14)).text_color(primary))
                    .when(!content, |d| d.text_color(muted).hover(move |s| s.bg(hover)))
                    .child(Icon::new(Lucide::FileText).size_3())
                    .child(tr("В тексте"))
                    .tooltip(|window, cx| {
                        gpui_kit::component::tooltip::Tooltip::new(tr(
                            "Искать внутри файлов (можно начать запрос с text:)",
                        ))
                        .build(window, cx)
                    })
                    .on_click(cx.listener(|this, _, window, cx| this.toggle_content_search(window, cx))),
            );
        }
        if self.freeze_order {
            row = row.child(
                div()
                    .id("freeze-order-pill")
                    .px_1p5()
                    .py_0p5()
                    .rounded_md()
                    .cursor_pointer()
                    .bg(primary.opacity(0.14))
                    .text_color(primary)
                    .child(tr("Порядок закреплён"))
                    .tooltip(|window, cx| {
                        gpui_kit::component::tooltip::Tooltip::new(tr("Порядок строк закреплён — нажмите, чтобы снять"))
                            .build(window, cx)
                    })
                    .on_click(cx.listener(|this, _, _, cx| this.toggle_freeze_order(cx))),
            );
        }
        if !changing.is_empty() {
            let count = changing.len();
            let names = changing.join("\n");
            row = row.child(
                div()
                    .id("changing-now-badge")
                    .px_1p5()
                    .py_0p5()
                    .rounded_md()
                    .bg(warning.opacity(0.16))
                    .text_color(warning)
                    .child(trf("Меняются: {}", &[&count]))
                    .tooltip(move |window, cx| {
                        gpui_kit::component::tooltip::Tooltip::new(SharedString::from(names.clone()))
                            .build(window, cx)
                    }),
            );
        }
        Some(row.into_any_element())
    }

    /// Compact bottom pill bringing back the multi-selection last cleared by
    /// Esc, an empty-space click or a single-row click.
    pub(super) fn render_restore_selection_pill(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let count = self.restorable_selection_count();
        if count < 2 {
            return None;
        }
        let theme = cx.theme();
        let (fg, muted, border, hover, primary) = (
            theme.foreground,
            theme.muted_foreground,
            crate::design::resolve::ResolvedDesign::get(cx).border_color(theme.border),
            theme.list_hover,
            theme.primary,
        );
        let label = format!("{} {} · {}", tr("Вернуть"), tr("Выделение").to_lowercase(), count);
        Some(
            h_flex()
                .id("restore-selection-pill")
                .flex_shrink_0()
                .px_3()
                .py_1()
                .gap_2()
                .items_center()
                .justify_between()
                .bg(theme.popover)
                .border_t_1()
                .border_color(border)
                .text_xs()
                .child(
                    h_flex()
                        .id("restore-selection-btn")
                        .gap_1()
                        .items_center()
                        .px_1p5()
                        .py_0p5()
                        .rounded_md()
                        .cursor_pointer()
                        .bg(primary.opacity(0.14))
                        .text_color(primary)
                        .hover(move |s| s.bg(primary.opacity(0.22)))
                        .child(Icon::new(Lucide::Undo2).size_3())
                        .child(label)
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.restore_dropped_selection(cx);
                        })),
                )
                .child(
                    div()
                        .id("restore-selection-dismiss")
                        .cursor_pointer()
                        .p(px(2.))
                        .rounded_sm()
                        .text_color(muted)
                        .hover(move |s| s.text_color(fg).bg(hover))
                        .child(Icon::new(IconName::Close).size_3())
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.last_dropped_selection = None;
                            cx.notify();
                        })),
                )
                .into_any_element(),
        )
    }

    pub(super) fn clear_hover_card(&mut self, cx: &mut Context<Self>) {
        self._hover_task = None;
        if let Some(h) = self.hover_card.take()
            && h.visible
        {
            cx.notify();
        }
    }

    pub(super) fn schedule_hover_card(&mut self, row: usize, pos: Point<Pixels>, cx: &mut Context<Self>) {
        if !crate::settings::General::get(cx).ui.hover_cards
            || self.ctx_menu.is_some()
            || self.resizing.is_some()
            || cx.has_active_drag()
        {
            self.clear_hover_card(cx);
            return;
        }
        if let Some(h) = &mut self.hover_card
            && h.row == row
        {
            if !h.visible {
                h.pos = pos;
            }
            return;
        }
        let Some(entry) = self.listing.entry(row).cloned() else {
            self.clear_hover_card(cx);
            return;
        };
        if is_parent_entry(&entry) {
            self.clear_hover_card(cx);
            return;
        }
        let path = self.entry_path(&entry);
        let was_visible = self.hover_card.as_ref().is_some_and(|h| h.visible);
        self.hover_card = Some(HoverCard {
            row,
            path: path.clone(),
            entry,
            pos,
            created: None,
            folder_size: None,
            visible: false,
        });
        if was_visible {
            cx.notify();
        }
        let dir_check = path;
        self._hover_task = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(Duration::from_millis(450)).await;
            let (created, folder_size) = cx
                .background_spawn(async move {
                    let created = std::fs::metadata(&dir_check).and_then(|m| m.created()).ok();
                    let folder_size = crate::preview::cached_stats(&dir_check).and_then(|s| {
                        let g = s.lock().unwrap_or_else(|e| e.into_inner());
                        g.done.then_some(g.bytes)
                    });
                    (created, folder_size)
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                if let Some(h) = &mut this.hover_card
                    && h.row == row
                    && this.ctx_menu.is_none()
                {
                    h.created = created;
                    h.folder_size = folder_size;
                    h.visible = true;
                    cx.notify();
                }
            });
        }));
    }

    pub(super) fn render_hover_card(&self, cx: &Context<Self>) -> Option<AnyElement> {
        let h = self.hover_card.as_ref().filter(|h| h.visible)?;
        if self.ctx_menu.is_some() {
            return None;
        }
        let theme = cx.theme();
        let (bg, border, fg, muted) = (theme.popover, theme.border, theme.foreground, theme.muted_foreground);
        let dot_color: Hsla = if let Some(c) = crate::tags::tags_of(&h.path, cx)
            .first()
            .and_then(|tag| crate::themes::parse(&tag.color))
        {
            c
        } else if h.entry.is_dir {
            theme.warning
        } else {
            muted
        };
        let location = h
            .path
            .parent()
            .map(|p| p.to_string_lossy().into_owned())
            .unwrap_or_else(|| self.path.to_string_lossy().into_owned());
        let size_val = if h.entry.is_dir {
            h.folder_size
                .or_else(|| self.listing.dir_sizes.get(&h.entry.name).copied())
                .map(fs::format_size)
        } else {
            Some(fs::format_size(h.entry.size))
        };
        let mod_val = h.entry.modified.map(format_relative_time);
        let cre_val = h.created.map(format_relative_time);

        let kv = |k: &'static str, v: String| {
            h_flex()
                .gap_3()
                .items_start()
                .text_xs()
                .child(div().w(crate::ui::s(108.)).flex_shrink_0().whitespace_nowrap().text_color(muted).child(tr(k)))
                .child(div().flex_1().min_w_0().truncate().text_color(fg).child(v))
        };

        let card = v_flex()
            .id("hover-info-card")
            .min_w(crate::ui::s(280.))
            .max_w(crate::ui::s(380.))
            .p_3()
            .gap_2()
            .rounded_lg()
            .bg(bg)
            .border_1()
            .border_color(border)
            .shadow_lg()
            .child(
                h_flex()
                    .gap_2()
                    .items_center()
                    .child(div().size(crate::ui::s(8.)).rounded_full().flex_shrink_0().bg(dot_color))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .text_sm()
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(fg)
                            .child(h.entry.name.clone()),
                    ),
            )
            .child(div().h(px(1.)).w_full().bg(border))
            .child(
                v_flex()
                    .gap_1()
                    .child(kv("Тип", h.entry.type_label()))
                    .when_some(size_val, |d, s| d.child(kv("Размер", s)))
                    .when_some(mod_val, |d, m| d.child(kv("Изменено", m)))
                    .when_some(cre_val, |d, c| d.child(kv("Создано", c)))
                    .child(kv("Расположение", location)),
            );

        Some(
            deferred(
                anchored()
                    .position(point(h.pos.x + crate::ui::s(14.), h.pos.y + crate::ui::s(18.)))
                    .snap_to_window_with_margin(crate::ui::s(12.))
                    .anchor(Anchor::TopLeft)
                    .child(card),
            )
            .with_priority(gpui_kit::base::POPUP_PRIORITY)
            .into_any_element(),
        )
    }

    pub(super) fn render_group_header(&self, line: usize, g: usize, height: Pixels, cx: &mut Context<Self>) -> Option<AnyElement> {
        let theme = cx.theme();
        let (muted, primary) = (theme.muted_foreground, theme.primary);
        let info = self.listing.groups.get(g)?;
        let title = info.title.clone();
        Some(
            h_flex()
                .id(("group", line))
                .h(height)
                .items_end()
                .pb_1()
                .px_2()
                .gap_2()
                .text_size(crate::ui::s(LIST_SMALL))
                .text_color(primary)
                .cursor_pointer()
                .child(
                    Icon::new(if info.collapsed { IconName::ChevronRight } else { IconName::ChevronDown }).size_3(),
                )
                .child(info.title.clone())
                .child(div().text_color(muted).child(format!("{}", info.count)))
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |this, _: &MouseDownEvent, _, cx| {
                        cx.stop_propagation();
                        this.toggle_group(&title, cx);
                    }),
                )
                .into_any_element(),
        )
    }
}
