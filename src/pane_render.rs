//! Rendering of the pane.

use super::*;

impl Render for FilePane {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        prof_scope!("pane render");
        let _part = crate::perf::part("pane");
        if !cx.has_active_drag() {
            if self.spring_target.is_some() {
                self.clear_spring();
            }
            self.spring_back = None;
            if self.ghost_drop.take().is_some() {
                self._ghost_drop_task = None;
            }
        }
        self.row_height_scale = crate::design::resolve::ResolvedDesign::get(cx).row_height_scale;
        let loc_caps = self.refresh_loc_caps();
        self.list_w.set(f32::from(self.scroll.0.borrow().base_handle.bounds().size.width));
        if crate::perf::spin() == Some("pane") && self.focus_handle.is_focused(window) {
            window.request_animation_frame();
        }
        if self.spring_target.is_some() {
            window.request_animation_frame();
        }
        let restore_pill = self.render_restore_selection_pill(cx);
        let ghost_drop = self.render_ghost_drop(cx);
        // Evicted thumbnails are freed directly across all windows via `App::drop_image`.
        let level = self.level();
        let grid = level.kind != ViewKind::Details;
        if grid && !self.in_timeline() {
            let width = f32::from(self.scroll.0.borrow().base_handle.bounds().size.width);
            let width = if width > 0. { width } else { 800. };
            let cell = level.cell_w + crate::ui::sf(4.);
            self.build_lines(((width - crate::ui::sf(8. + LIST_SCROLL_W)) / cell).floor().max(1.) as usize);
        }
        // The list stays rendered on an error, so the pane keeps keyboard
        // focus and Backspace / Alt+Left still work.
        let error = self.error.clone().map(|err| {
            let hints = cx.try_global::<crate::settings::General>().is_none_or(|g| g.empty_hints);
            v_flex()
                .px_4()
                .py_2()
                .gap_2()
                .child(div().text_sm().text_color(cx.theme().danger).child(err))
                .when(hints, |d| {
                    d.child(
                        h_flex()
                            .gap_2()
                            .child(Button::new("error-retry").xsmall().outline().label(tr("Повторить попытку")).on_click(
                                cx.listener(|this, _, window, cx| this.on_refresh(&Refresh, window, cx)),
                            ))
                            .child(Button::new("error-back").xsmall().ghost().label(tr("Назад")).on_click(
                                cx.listener(|this, _, window, cx| this.go_back(window, cx)),
                            )),
                    )
                })
        });
        // No row to show (the folder may still have items, filtered away).
        let empty_hint = self.render_empty_hint(self.listing.rows.is_empty(), cx);
        let offline = self.offline_banner.clone().map(|msg| {
            let theme = cx.theme();
            h_flex()
                .w_full()
                .px_3()
                .py_1p5()
                .gap_2()
                .items_center()
                .justify_between()
                .bg(theme.warning.opacity(0.14))
                .border_b_1()
                .border_color(theme.warning.opacity(0.35))
                .child(
                    h_flex()
                        .gap_1p5()
                        .items_center()
                        .min_w_0()
                        .child(Icon::new(IconName::Info).size_3p5().text_color(theme.warning))
                        .child(div().text_xs().text_color(theme.foreground).truncate().child(msg)),
                )
                .child(
                    Button::new("offline-retry")
                        .xsmall()
                        .outline()
                        .label(tr("Повторить попытку"))
                        .on_click(cx.listener(|this, _, window, cx| this.on_refresh(&Refresh, window, cx))),
                )
        });
        let count = if grid { self.lines.len() } else { self.listing.display.len() };
        let menu_layer = self.ctx_menu.as_ref().map(|m| {
            let win = window.bounds().size;
            deferred(
                anchored().child(
                    div()
                        .w(win.width)
                        .h(win.height)
                        .on_scroll(|_, _, cx| cx.stop_propagation())
                        .capture_key_down(cx.listener(|this, ev: &KeyDownEvent, window, cx| {
                            if ev.keystroke.modifiers.control || ev.keystroke.modifiers.alt || ev.keystroke.modifiers.platform {
                                return;
                            }
                            let cur = this.ctx_menu.as_ref().map(|m| m.filter.clone()).unwrap_or_default();
                            if ev.keystroke.key == "backspace" && !cur.is_empty() {
                                let mut next = cur;
                                next.pop();
                                this.update_ctx_menu_filter(next, window, cx);
                                cx.stop_propagation();
                            } else if ev.keystroke.key == "escape" && !cur.is_empty() {
                                this.update_ctx_menu_filter(String::new(), window, cx);
                                cx.stop_propagation();
                            } else if let Some(ch) = &ev.keystroke.key_char
                                && !ch.is_empty()
                                && ch.chars().all(|c| !c.is_control())
                                && ch != " "
                            {
                                let next = format!("{cur}{ch}");
                                this.update_ctx_menu_filter(next, window, cx);
                                cx.stop_propagation();
                            }
                        }))
                        .child(
                            anchored()
                                .position(m.pos)
                                .snap_to_window_with_margin(crate::ui::s(8.))
                                .anchor(Anchor::TopLeft)
                                .child(crate::motion::pop(("ctx-menu-in", m.menu.entity_id()), div().child(crate::design::fluent_ui::menu_scope(m.menu.clone())))),
                        ),
                ),
            )
            .with_priority(gpui_kit::base::POPUP_PRIORITY)
        });

        let timeline = self.in_timeline().then(|| self.render_timeline(window, cx));
        let dense = if self.special == Some(ViewMode::List) { LIST_LEVEL } else { level_at(self.zoom) }.cell_h;
        let text_size = LIST_TEXT.min(dense * 0.78);
        if !grid {
            // A monospaced timestamp plus the cell's two px_2 insets and rounding.
            let sample: SharedString = match tr("%d.%m.%Y %H:%M") {
                "%d.%m.%Y %H:%M" => "88.88.8888 88:88".into(),
                "%Y-%m-%d %H:%M" => "8888-88-88 88:88".into(),
                _ => fs::format_time(Some(std::time::UNIX_EPOCH)).replace(['\n', '\r'], " ").into(),
            };
            self.date_width = crate::ui::text_width(window, sample, &cx.theme().mono_font_family, text_size, FontWeight::NORMAL) + 18.;
        }
        let list = uniform_list("rows", count, cx.processor(Self::render_rows))
            // The two densest levels are lower than a line of normal text.
            .text_size(crate::ui::s(text_size))
            .track_scroll(&self.scroll)
            .size_full()
            // Without a header nothing parts the first row from the bar.
            .when(grid || self.special.is_some(), |l| l.pt_1())
            .pl_1()
            // Room for the scrollbar, so the last column stays readable.
            .pr(crate::ui::s(LIST_SCROLL_W));

        let drop_bg = cx.theme().drag_border;
        let pane_accepts_drop = loc_caps.has(crate::location::LocationCaps::PASTE)
            || loc_caps.has(crate::location::LocationCaps::DROP_RECYCLES);
        v_flex()
            .id("file-pane")
            .role(Role::List)
            .aria_label(tr("Список файлов"))
            .size_full()
            // Column headers wider than a narrow pane must not spill over
            // the neighbour pane or the preview.
            .overflow_hidden()
            .border_1()
            .border_color(transparent_black())
            .when(pane_accepts_drop, |d| {
                d.drag_over::<DraggedFiles>(move |style, _, _, _| {
                    style.bg(drop_bg.opacity(0.08)).border_1().border_color(drop_bg.opacity(0.75))
                })
                .drag_over::<ExternalPaths>(move |style, _, _, _| {
                    style.bg(drop_bg.opacity(0.08)).border_1().border_color(drop_bg.opacity(0.75))
                })
            })
            .track_focus(&self.focus_handle)
            .key_context(CONTEXT)
            // A click hides the keyboard focus outline; the next key brings it back.
            .capture_any_mouse_down(cx.listener(|this, _, _, cx| {
                if std::mem::take(&mut this.keyboard_focus) {
                    cx.notify();
                }
            }))
            .on_action(cx.listener(Self::on_open))
            .on_action(cx.listener(Self::on_go_up))
            .on_action(cx.listener(Self::on_go_back))
            .on_action(cx.listener(Self::on_go_forward))
            .on_action(cx.listener(Self::on_refresh))
            .on_action(cx.listener(Self::on_toggle_hidden))
            .on_action(cx.listener(Self::on_toggle_freeze_order))
            .on_action(cx.listener(Self::on_copy))
            .on_action(cx.listener(|this, _: &OpenInNewWindow, _, cx| {
                // Selected folders, or the current one when none is selected.
                let mut dirs: Vec<PathBuf> =
                    this.selected_entries().into_iter().filter(|e| e.is_dir).map(|e| this.entry_path(e)).collect();
                if dirs.is_empty() {
                    dirs.push(this.path.clone());
                }
                crate::workspace::open_window(dirs, cx);
            }))
            .on_action(cx.listener(|this, _: &CopyPath, window, cx| {
                let paths = this.selected_paths();
                if !paths.is_empty() {
                    this.copy_paths(paths, window, cx);
                }
            }))
            .on_action(cx.listener(Self::on_copy_names))
            .on_action(cx.listener(Self::on_invert_selection))
            .on_action(cx.listener(Self::on_select_same_ext))
            .on_action(cx.listener(Self::on_cut))
            .on_action(cx.listener(Self::on_paste))
            .on_action(cx.listener(Self::on_delete))
            .on_action(cx.listener(Self::on_delete_permanently))
            .on_action(cx.listener(Self::on_rename))
            .on_action(cx.listener(Self::on_new_folder))
            .on_action(cx.listener(Self::on_duplicate_files))
            .on_action(cx.listener(Self::on_move_to_new_folder))
            .on_action(cx.listener(Self::on_create_archive))
            .on_action(cx.listener(Self::on_extract_here))
            .on_action(cx.listener(Self::on_extract_to_folder))
            .on_action(cx.listener(|this, _: &QuickConvert, window, cx| {
                let files = this.selected_local_files(64);
                if !files.is_empty() {
                    crate::convert_radial_ui::open(files, cx.weak_entity(), window, cx);
                }
            }))
            .on_action(cx.listener(Self::on_show_properties))
            .on_action(cx.listener(Self::on_select_prev))
            .on_action(cx.listener(Self::on_select_next))
            .on_action(cx.listener(Self::on_select_first))
            .on_action(cx.listener(Self::on_select_last))
            .on_action(cx.listener(Self::on_select_page_up))
            .on_action(cx.listener(Self::on_select_page_down))
            .on_action(cx.listener(Self::on_extend_prev))
            .on_action(cx.listener(Self::on_extend_next))
            .on_action(cx.listener(Self::on_extend_first))
            .on_action(cx.listener(Self::on_extend_last))
            .on_action(cx.listener(Self::on_extend_page_up))
            .on_action(cx.listener(Self::on_extend_page_down))
            .on_action(cx.listener(Self::on_select_all))
            .on_action(cx.listener(Self::on_select_left))
            .on_action(cx.listener(Self::on_batch_rename))
            .on_action(cx.listener(Self::on_select_right))
            .on_action(cx.listener(Self::on_extend_left))
            .on_action(cx.listener(Self::on_extend_right))
            .on_action(cx.listener(Self::on_clear_selection))
            .on_action(cx.listener(Self::on_context_menu))
            .on_action(cx.listener(Self::on_quick_look))
            .on_action(cx.listener(Self::on_add_to_shelf))
            .on_action(cx.listener(Self::on_open_tag_picker))
            .on_action(cx.listener(Self::on_rotate_cw))
            .on_action(cx.listener(Self::on_rotate_ccw))
            .on_key_down(cx.listener(Self::on_key_down))
            .on_hover(cx.listener(|this, hovered: &bool, _, cx| {
                if !*hovered {
                    this.hovered_row = None;
                    this.hovered_tag = None;
                    this.clear_hover_card(cx);
                    this.clear_ghost_drop(cx);
                }
            }))
            // Column resizing follows the mouse anywhere over the pane; moving
            // over empty pane space (not a row) also dismisses any hover card.
            .on_mouse_move(cx.listener(|this, ev: &MouseMoveEvent, _, cx| {
                if this.timeline.scrubbing {
                    if ev.pressed_button == Some(MouseButton::Left) {
                        this.scrub_to(ev.position, cx);
                    } else {
                        this.end_scrub(cx);
                    }
                    return;
                }
                // The button may have been released outside the window.
                if this.resizing.is_some() && ev.pressed_button != Some(MouseButton::Left) {
                    this.end_resize(cx);
                }
                if this.band.is_some() {
                    if ev.pressed_button == Some(MouseButton::Left) {
                        this.drag_band(ev.position, cx);
                    } else {
                        this.end_band(cx);
                    }
                    return;
                }
                if let Some((col, start_x, start_w)) = this.resizing {
                    let scale = crate::ui::scale().max(0.01);
                    let w = start_w + (ev.position.x - start_x) / scale;
                    let mut cols = this.columns(cx);
                    cols.resize(col, f32::from(w));
                    this.col_live = Some(cols);
                    cx.notify();
                } else {
                    this.hovered_row = None;
                    this.clear_hover_card(cx);
                }
            }))
            .on_mouse_up(MouseButton::Left, cx.listener(|this, _, _, cx| this.end_resize(cx)))
            // Mouse side buttons: back / forward in the pane under the cursor.
            .on_mouse_down(
                MouseButton::Navigate(NavigationDirection::Back),
                cx.listener(|this, _, window, cx| {
                    cx.stop_propagation();
                    this.go_back(window, cx);
                }),
            )
            .on_mouse_down(
                MouseButton::Navigate(NavigationDirection::Forward),
                cx.listener(|this, _, window, cx| {
                    cx.stop_propagation();
                    this.go_forward(window, cx);
                }),
            )
            // Drops anywhere else in the pane go into its folder.
            .on_drag_move(cx.listener(|this, ev: &DragMoveEvent<DraggedFiles>, window, cx| {
                let pane = cx.entity_id();
                if ev.bounds.contains(&ev.event.position) {
                    let mods = window.modifiers();
                    let paths = ev.drag(cx).paths.clone();
                    if mods.alt {
                        this.update_ghost_drop(paths.clone(), true, cx);
                    } else {
                        this.clear_ghost_drop(cx);
                    }
                    show_drag_hint(&paths, &this.path, Some(pane), mods.shift, mods.control, cx);
                } else {
                    this.clear_ghost_drop(cx);
                    leave_pane_drag_hint(pane, cx);
                }
            }))
            .on_drag_move(cx.listener(|this, ev: &DragMoveEvent<ExternalPaths>, window, cx| {
                let alt = window.modifiers().alt || Self::os_alt_key_down();
                if ev.bounds.contains(&ev.event.position) && alt {
                    let paths: Arc<[PathBuf]> = Arc::from(ev.drag(cx).paths());
                    this.update_ghost_drop(paths, true, cx);
                } else {
                    this.clear_ghost_drop(cx);
                }
            }))
            .on_modifiers_changed(cx.listener(|this, ev: &ModifiersChangedEvent, _, cx| {
                if !ev.modifiers.alt {
                    this.clear_ghost_drop(cx);
                }
            }))
            .on_drop(cx.listener(|this, d: &DraggedFiles, window, cx| {
                let preview_only = this.is_alt_preview_drop(window);
                this.pending_collapse = None;
                this.clear_spring();
                this.spring_back = None;
                this.clear_ghost_drop(cx);
                clear_drag_hint(cx);
                if preview_only {
                    return;
                }
                drop_files(d.paths.to_vec(), this.path.clone(), window, cx);
            }))
            .on_drop(cx.listener(|this, d: &ExternalPaths, window, cx| {
                let preview_only = this.is_alt_preview_drop(window);
                this.clear_spring();
                this.spring_back = None;
                this.clear_ghost_drop(cx);
                clear_drag_hint(cx);
                if preview_only {
                    return;
                }
                drop_files(d.paths().to_vec(), this.path.clone(), window, cx);
            }))
            // Windows: a drag that leaves the window becomes a native OLE drag,
            // so files can be dropped into Explorer and other apps. Elsewhere
            // GPUI hands it to the platform itself (`external_payload`).
            .when(cfg!(windows), |d| d.on_drag_move(cx.listener(|this, ev: &DragMoveEvent<DraggedFiles>, window, cx| {
                this.clear_hover_card(cx);
                // Asked from the system (cheap: two calls per move): GPUI's
                // position against the viewport size started OLE drags in the
                // middle of the window on scaled displays.
                if ev.event.pressed_button != Some(MouseButton::Left)
                    || !cx.has_active_drag()
                    || !dragout::cursor_outside_window()
                {
                    return;
                }
                this.clear_spring();
                this.spring_back = None;
                this.clear_ghost_drop(cx);
                let (pos, size) = (ev.event.position, window.viewport_size());
                let paths = ev.drag(cx).paths.to_vec();
                let archive = !paths.is_empty() && paths.iter().all(|p| fs::archive::is_inside(p));
                let stage = if archive { archive_drag_stage().lock().unwrap_or_else(|e| e.into_inner()).take() } else { None };
                crate::debug_log!("drag left the window at {pos:?} (window {size:?}): OLE drag of {paths:?}");
                cx.stop_active_drag(window);
                this.pending_collapse = None;
                // GPUI holds the mouse capture until its own button-up, which
                // never comes once OLE runs the drag.
                dragout::release_capture();
                if dragout::elevated() {
                    window.push_notification(
                        tr("FolderFox запущен от администратора: Windows не даёт перетаскивать из него в обычные программы"),
                        cx,
                    );
                }
                // Outside the event handler: OLE runs its own modal loop.
                // Archive entries are staged to temporary files in the
                // background; wait for that off the UI thread first.
                cx.spawn(async move |_, cx| {
                    let staged = if archive {
                        match stage {
                            Some(stage) => cx.background_spawn(async move { stage.wait() }).await,
                            None => cx
                                .background_spawn(async move { crate::dragout::stage_archive_entries(&paths) })
                                .await,
                        }
                    } else {
                        Some(paths)
                    };
                    if let Some(paths) = staged {
                        dragout::start(paths);
                    }
                })
                .detach();
            })))
            .on_mouse_up_out(MouseButton::Left, cx.listener(|this, _, _, cx| {
                this.end_resize(cx);
                this.end_band(cx);
            }))
            .on_mouse_up(MouseButton::Left, cx.listener(|this, _, _, cx| this.end_band(cx)))
            .children(self.render_band(cx))
            .children(self.render_gesture(cx))
            .children(self.render_gesture_trail(cx))
            .children(self.render_gesture_hint(cx))
            .children(self.render_autoscroll(cx))
            .children(self.render_typeahead(cx))
            .when(!crate::settings::General::get(cx).ui.command_bar, |d| d.child(self.render_canvas_header(cx)))
            .when(!grid && self.special != Some(ViewMode::Columns), |d| d.child(self.render_header(cx)))
            .children(self.render_pane_badges(cx))
            // Ctrl+wheel changes the view size, as in Explorer.
            .on_scroll(cx.listener(|this, ev: &ScrollEvent, _, cx| {
                this.clear_hover_card(cx);
                if this.hovered_tag.take().is_some() {
                    cx.notify();
                }
                if !ev.modifiers.control && !ev.modifiers.secondary(cx) {
                    return;
                }
                // A mouse notch is one line; touchpads send small pixel deltas.
                let notches = match ev.delta {
                    ScrollDelta::Lines(l) => l.y.clamp(-1., 1.),
                    ScrollDelta::Pixels(p) => (f32::from(p.y) / WHEEL_NOTCH_PX).clamp(-2., 2.),
                    #[allow(unreachable_patterns)]
                    _ => 0.,
                };
                // Accumulate tiny deltas; a direction change drops the rest.
                if notches * this.wheel_acc < 0. {
                    this.wheel_acc = 0.;
                }
                this.wheel_acc += notches;
                if this.wheel_acc.abs() >= 0.2 {
                    let acc = std::mem::take(&mut this.wheel_acc);
                    if this.in_timeline() {
                        this.timeline_zoom(acc, cx);
                    } else {
                        this.set_zoom(zoom_after_wheel(this.zoom, acc), cx);
                    }
                }
                cx.stop_propagation();
            }))
            .children(error)
            .children(offline)
            .children(menu_layer)
            .children(self.render_hover_card(cx))
            .child(crate::motion::fade(
                ("rows-in", self.shown),
                match timeline {
                    Some(view) => div().relative().flex_1().min_h_0().child(view),
                    None => div()
                        .relative()
                        .flex_1()
                        .min_h_0()
                        .child(self.smooth.layer(&self.scroll.0.borrow().base_handle))
                        .child(empty_area(list, cx))
                        .children(empty_hint)
                        .child(self.render_list_scrollbar())
                        .children(ghost_drop),
                },
            ))
            .when_some(restore_pill, |d, pill| d.child(pill))
    }
}

/// Mouse behaviour of the space between and below the items, the same for the
/// list and the timeline.
pub(super) fn empty_area<E: InteractiveElement>(el: E, cx: &mut Context<FilePane>) -> E {
    el
        // A click on the empty area below the rows clears the
        // selection and may start a band.
        .on_mouse_down(
            MouseButton::Left,
            cx.listener(|this, ev: &MouseDownEvent, window, cx| {
                this.focus(window, cx);
                let ctrl = ev.modifiers.control || ev.modifiers.secondary(cx);
                let shift = ev.modifiers.shift;
                this.arm_band(ev.position, ctrl, shift);
                if ctrl || shift {
                    return;
                }
                this.remember_selection_before_collapse();
                this.selected.clear();
                this.refresh_sel_stats();
                cx.emit(PaneEvent::SelectionChanged);
                cx.notify();
            }),
        )
        // Middle button anywhere in the list (empty area or a row):
        // autoscroll. Rows have no middle handler, so it lands here.
        .on_mouse_down(
            MouseButton::Middle,
            cx.listener(|this, ev: &MouseDownEvent, window, cx| {
                this.focus(window, cx);
                this.start_autoscroll(ev.position, window, cx);
                cx.stop_propagation();
            }),
        )
        .on_mouse_up(
            MouseButton::Middle,
            cx.listener(|this, _: &MouseUpEvent, _, cx| this.autoscroll_middle_up(cx)),
        )
        .on_mouse_up_out(
            MouseButton::Middle,
            cx.listener(|this, _: &MouseUpEvent, _, cx| this.autoscroll_middle_up(cx)),
        )
        // Right click on the empty area: the folder's own menu.
        .on_mouse_up(
            MouseButton::Right,
            cx.listener(|this, ev: &MouseUpEvent, window, cx| {
                this.focus(window, cx);
                this.remember_selection_before_collapse();
                this.selected.clear();
                this.refresh_sel_stats();
                cx.notify();
                this.show_context_menu(true, ev.modifiers.shift, window, cx);
            }),
        )
}
