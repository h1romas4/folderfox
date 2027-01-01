//! The window `Render` implementation.

use super::*;

impl Render for Workspace {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        prof_scope!("workspace render");
        // Each window is drawn on its own: its panes and icons in this frame
        // take its monitor's scale factor, not that of the last window.
        // Active window tracking happens in `observe_window_activation` (keeping render pure).
        crate::ui::set_dpi(window.scale_factor());
        let _part = crate::perf::part("workspace");
        let _frame = crate::perf::frame();
        // Escape or another cancelled drag leaves no active drag: drop any
        // split-drop highlight so it can never stick on screen.
        if !cx.has_active_drag() && self.tab_split_drop.is_some() {
            self.tab_split_drop = None;
        }
        // FOLDERFOX_PERF_SPIN=1: redraw every frame (measuring without input).
        // FOLDERFOX_PERF_SPIN=pane asks the active pane instead (as row hover does).
        if crate::perf::spin().is_some_and(|v| v != "pane") {
            window.request_animation_frame();
        }
        crate::glass::sync(&mut self.glass_seen, window, cx);
        #[cfg(debug_assertions)]
        self.debug_open(window, cx);
        let show_perf = crate::settings::General::get(cx).show_perf;
        if show_perf && self._perf_task.is_none() {
            self._perf_task = Some(cx.spawn(async move |this, cx| {
                loop {
                    cx.background_executor().timer(std::time::Duration::from_secs(1)).await;
                    if this.update(cx, |_, cx| cx.notify()).is_err() {
                        break;
                    }
                }
            }));
        } else if !show_perf && self._perf_task.is_some() {
            self._perf_task = None;
        }
        let jobs = {
            let _p = crate::perf::part("ws:jobs");
            self.render_jobs(window, cx)
        };
        let theme = cx.theme();
        let design = crate::design::resolve::ResolvedDesign::get(cx);
        let islands = design.islands_gap > 0.0;
        let has_panel_border = design.border_style != crate::design::style::BorderStyle::None;
        let border = design.border_color(theme.border);
        let (bg, fg, muted) = (crate::glass::canvas(cx), theme.foreground, theme.muted_foreground);
        let status_bg = crate::glass::status(cx);

        let tab_menu = self.tab_menu.as_ref().map(|m| {
            let win = window.bounds().size;
            deferred(
                anchored().child(
                    div().w(win.width).h(win.height).on_scroll(|_, _, cx| cx.stop_propagation()).child(
                        anchored()
                            .position(m.pos)
                            .snap_to_window_with_margin(crate::ui::s(8.))
                            .anchor(Anchor::TopLeft)
                            .child(crate::motion::pop(("tab-menu-in", m.menu.entity_id()), div().child(crate::design::fluent_ui::menu_scope(m.menu.clone())))),
                    ),
                ),
            )
            .with_priority(gpui_kit::base::POPUP_PRIORITY)
        });
        let history_menu = self.history_menu.as_ref().map(|m| {
            let win = window.bounds().size;
            deferred(
                anchored().child(
                    div().w(win.width).h(win.height).on_scroll(|_, _, cx| cx.stop_propagation()).child(
                        anchored()
                            .position(m.pos)
                            .snap_to_window_with_margin(crate::ui::s(8.))
                            .anchor(Anchor::TopLeft)
                            .child(crate::motion::pop(("history-menu-in", m.menu.entity_id()), div().child(crate::design::fluent_ui::menu_scope(m.menu.clone())))),
                    ),
                ),
            )
            .with_priority(gpui_kit::base::POPUP_PRIORITY)
        });
        let drive_menu = self.drive_menu.as_ref().map(|m| {
            let win = window.bounds().size;
            deferred(
                anchored().child(
                    div().w(win.width).h(win.height).on_scroll(|_, _, cx| cx.stop_propagation()).child(
                        anchored()
                            .position(m.pos)
                            .snap_to_window_with_margin(crate::ui::s(8.))
                            .anchor(Anchor::TopLeft)
                            .child(crate::motion::pop(("drive-menu-in", m.menu.entity_id()), div().child(crate::design::fluent_ui::menu_scope(m.menu.clone())))),
                    ),
                ),
            )
            .with_priority(gpui_kit::base::POPUP_PRIORITY)
        });
        let crumb_menu = self
            .crumb_menu
            .as_ref()
            .map(|(view, pos)| (view.clone(), *pos))
            .map(|(view, pos)| {
                let win = window.bounds().size;
                deferred(anchored().child(
                    div()
                        .w(win.width)
                        .h(win.height)
                        .occlude()
                        .on_scroll(|_, _, cx| cx.stop_propagation())
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(|this, _, window, cx| {
                                this.crumb_menu = None;
                                this.focus_active(window, cx);
                                cx.notify();
                            }),
                        )
                        .child(
                            anchored()
                                .position(pos)
                                .snap_to_window_with_margin(crate::ui::s(8.))
                                .anchor(Anchor::TopLeft)
                                .child(crate::motion::pop(("crumb-menu-in", view.entity_id()), div().child(crate::design::fluent_ui::menu_scope(view)))),
                        ),
                ))
                .with_priority(gpui_kit::base::POPUP_PRIORITY)
            });

        let root = v_flex()
            .size_full()
            .bg(bg)
            .text_color(fg)
            .relative()
            .children(crate::glass::layer(window, cx))
            .key_context(CONTEXT)
            .track_focus(&self.root_focus)
            .child(div().size_0().track_focus(&self.hop_focus))
            .capture_key_down(cx.listener(Self::on_fullscreen_key))
            .capture_key_down(cx.listener(Self::on_hop_key))
            .on_action(cx.listener(Self::on_open_workspaces))
            .on_action(cx.listener(Self::on_reset_ui_layout))
            .on_action(cx.listener(|this, _: &pane::Refresh, _, cx| {
                this.pane().update(cx, |p, cx| p.refresh(cx));
            }))
            .on_action(cx.listener(|this, _: &pane::GoBack, window, cx| {
                this.pane().update(cx, |p, cx| p.go_back(window, cx));
            }))
            .on_action(cx.listener(|this, _: &pane::GoForward, window, cx| {
                this.pane().update(cx, |p, cx| p.go_forward(window, cx));
            }))
            .on_action(cx.listener(Self::on_toggle_hop_mode))
            .on_action(cx.listener(Self::on_new_tab))
            .on_action(cx.listener(Self::on_new_window))
            .on_action(cx.listener(Self::on_move_tab))
            .on_action(cx.listener(Self::on_open_in_new_tab))
            .on_action(cx.listener(Self::on_swap_panes))
            .on_action(cx.listener(Self::on_sync_other_pane))
            .on_action(cx.listener(Self::on_open_in_other_pane))
            .on_action(cx.listener(Self::on_type_path))
            .on_action(cx.listener(Self::on_close_tab))
            .on_action(cx.listener(Self::on_reopen_tab))
            .on_action(cx.listener(|this, _: &SearchTabs, window, cx| this.open_tab_search(window, cx)))
            .on_action(cx.listener(|this, _: &PinTab, _, cx| {
                let active = this.active;
                this.toggle_pin_tab(active, cx);
            }))
            .on_action(cx.listener(|this, _: &RenameTab, window, cx| {
                let active = this.active;
                this.rename_tab_dialog(active, window, cx);
            }))
            .on_action(cx.listener(|this, _: &CloseDuplicateTabs, window, cx| {
                this.close_duplicate_tabs(window, cx);
            }))
            .on_action(cx.listener(|this, _: &SplitHorizontal, window, cx| {
                let path = this.pane().read(cx).path.clone();
                this.split_active_pane(folderfox_core::split_tree::SplitAxis::Horizontal, path, false, window, cx);
            }))
            .on_action(cx.listener(|this, _: &SplitVertical, window, cx| {
                let path = this.pane().read(cx).path.clone();
                this.split_active_pane(folderfox_core::split_tree::SplitAxis::Vertical, path, false, window, cx);
            }))
            .on_action(cx.listener(|this, _: &CloseSplitPane, window, cx| {
                let id = this.tabs[this.active].layout.active_id();
                this.close_split_pane(id, window, cx);
            }))
            .on_action(cx.listener(Self::on_next_tab))
            .on_action(cx.listener(Self::on_prev_tab))
            .on_action(cx.listener(Self::on_focus_address))
            .on_action(cx.listener(Self::on_goto_clipboard_path))
            .on_action(cx.listener(Self::on_focus_next_region))
            .on_action(cx.listener(Self::on_focus_prev_region))
            .on_action(cx.listener(Self::on_focus_filter))
            .on_action(cx.listener(Self::on_toggle_dual))
            .on_action(cx.listener(Self::on_switch_side))
            .on_action(cx.listener(Self::on_switch_side_prev))
            .on_action(cx.listener(Self::on_copy_or_refresh))
            .on_action(cx.listener(Self::on_move_to_other))
            .on_action(cx.listener(|this, _: &ExtractToOtherPane, window, cx| {
                this.extract_to_other_pane(window, cx);
            }))
            .on_action(cx.listener(|this, _: &CompressToOtherPane, window, cx| {
                this.compress_to_other_pane(window, cx);
            }))
            .on_action(cx.listener(Self::on_toggle_preview))
            .on_action(cx.listener(Self::on_focus_search))
            .on_action(cx.listener(Self::on_open_settings))
            .on_action(cx.listener(Self::on_create_test_data))
            .on_action(cx.listener(Self::on_pin_folder))
            .on_action(cx.listener(Self::on_quick_jump))
            .on_action(cx.listener(Self::on_open_semantic_search))
            .on_action(cx.listener(Self::on_palette))
            .on_action(cx.listener(Self::on_open_terminal))
            .on_action(cx.listener(Self::on_compare))
            .on_action(cx.listener(Self::on_find_duplicates))
            .on_action(cx.listener(Self::on_undo))
            .on_action(cx.listener(Self::on_redo))
            .on_action(cx.listener(|this, _: &ToggleFolderSizes, _, cx| {
                this.pane().clone().update(cx, |p, cx| p.toggle_folder_sizes(cx));
            }))
            .on_action(cx.listener(|this, _: &ZoomIn, _, cx| this.set_ui_scale(Some(this.ui_scale + 0.1), cx)))
            .on_action(cx.listener(|this, _: &ZoomOut, _, cx| this.set_ui_scale(Some(this.ui_scale - 0.1), cx)))
            .on_action(cx.listener(|this, _: &ZoomReset, window, cx| {
                this.set_ui_scale(None, cx);
                // Auto is a different size on every display: say which.
                let pct = (this.ui_scale * 100.).round() as u32;
                window.push_notification(trf("Автомасштаб интерфейса: {}%", &[&pct]), cx);
            }))
            .on_action(cx.listener(|this, _: &ToggleFilters, _, cx| {
                this.show_filters = !this.show_filters;
                cx.notify();
            }))
            .on_action(cx.listener(|this, _: &ToggleFocusMode, _, cx| {
                this.focus_mode = !this.focus_mode;
                cx.notify();
            }))
            .on_action(cx.listener(|this, _: &ToggleRail, _, cx| {
                this.rail_collapsed = !this.rail_collapsed;
                this.schedule_save(cx);
                cx.notify();
            }))
            .on_action(cx.listener(|this, _: &OpenQuickCompare, window, cx| {
                let t = &this.tabs[this.active];
                let left = t.left.read(cx).path.clone();
                let right = t
                    .right
                    .as_ref()
                    .map(|r| r.read(cx).path.clone())
                    .unwrap_or_else(|| left.clone());
                crate::compare_ui::open(left, right, window, cx);
            }))
            .on_action(cx.listener(|this, _: &CompareFiles, window, cx| {
                let active_files = this.pane().read(cx).selected_local_files(3);
                if active_files.len() == 2 {
                    let (l, r) = (active_files[0].clone(), active_files[1].clone());
                    let view = crate::file_compare_ui::open_view(l.clone(), r.clone(), cx);
                    this.open_tool(
                        crate::workspace_tools::EmbeddedTool::FileCompare { left: l, right: r, view },
                        window,
                        cx,
                    );
                    return;
                }
                let t = &this.tabs[this.active];
                if let Some(right_pane) = &t.right {
                    let pick_one = |pane: &Entity<FilePane>| -> Option<PathBuf> {
                        let p = pane.read(cx);
                        p.selected_local_files(1).into_iter().next().or_else(|| {
                            p.cursor_item()
                                .filter(|(path, e)| p.is_comparable_local_file(path, e.is_dir))
                                .map(|(path, _)| path)
                        })
                    };
                    if let (Some(l), Some(r)) = (pick_one(&t.left), pick_one(right_pane)) {
                        let view = crate::file_compare_ui::open_view(l.clone(), r.clone(), cx);
                        this.open_tool(
                            crate::workspace_tools::EmbeddedTool::FileCompare { left: l, right: r, view },
                            window,
                            cx,
                        );
                        return;
                    }
                }
                window.push_notification(
                    tr("Выберите 2 файла в панели или по одному файлу в обеих панелях"),
                    cx,
                );
            }))
            .on_action(cx.listener(|this, _: &OpenSmartCollections, window, cx| {
                #[cfg(feature = "dev")]
                {
                    let dir = this.pane().read(cx).path.clone();
                    crate::collections_ui::open(dir, window, cx);
                }
                #[cfg(not(feature = "dev"))]
                let _ = (this, window, cx);
            }))
            .on_action(cx.listener(|this, _: &OpenCustomActions, window, cx| {
                let sel = this.pane().read(cx).selected_paths().into_iter().next();
                crate::custom_actions_ui::open(sel, window, cx);
            }))
            .on_action(cx.listener(|this, _: &OpenTimeMachine, window, cx| {
                let dir = this.pane().read(cx).path.clone();
                crate::time_machine_ui::open(dir, window, cx);
            }))
            .on_action(cx.listener(|_, _: &OpenDesignGallery, window, cx| {
                #[cfg(feature = "dev")]
                crate::design::gallery::open(window, cx);
                #[cfg(not(feature = "dev"))]
                let _ = (window, cx);
            }))
            .on_action(cx.listener(Self::on_open_disk_usage))
            .on_action(cx.listener(Self::on_open_downloads))
            .on_action(cx.listener(Self::on_open_shelf))
            .on_action(cx.listener(Self::on_open_organizer))
            .on_action(cx.listener(|_, _: &OpenPropChooser, window, cx| {
                crate::prop_chooser::open(window, cx);
            }))
            .on_action(cx.listener(Self::on_open_git))
            .on_action(cx.listener(|this, _: &OpenRecycleBin, window, cx| {
                this.navigate(PathBuf::from(crate::trash::URI), window, cx);
            }))
            .on_action(cx.listener(Self::on_open_clouds))
            .on_action(cx.listener(Self::on_open_localsend))
            // Side buttons outside a pane (sidebar, toolbar): the active pane.
            .on_mouse_down(
                MouseButton::Navigate(NavigationDirection::Back),
                cx.listener(|this, _, window, cx| {
                    this.pane().clone().update(cx, |pane, cx| pane.go_back(window, cx));
                }),
            )
            .on_mouse_down(
                MouseButton::Navigate(NavigationDirection::Forward),
                cx.listener(|this, _, window, cx| {
                    this.pane().clone().update(cx, |pane, cx| pane.go_forward(window, cx));
                }),
            )
            .on_modifiers_changed(cx.listener(|this, ev: &ModifiersChangedEvent, _, cx| {
                if !ev.modifiers.alt {
                    for tab in &this.tabs {
                        for pane in tab.layout.all_panes() {
                            pane.update(cx, |p, cx| p.clear_ghost_drop(cx));
                        }
                    }
                    for side in &this.side_tabs {
                        for pane in side {
                            pane.update(cx, |p, cx| p.clear_ghost_drop(cx));
                        }
                    }
                }
            }))
            .on_mouse_move(cx.listener(Self::on_drag_splitter))
            // A tab dragged anywhere (fires in the capture phase, also while
            // the cursor is outside the window).
            .on_drag_move(cx.listener(|this, ev: &DragMoveEvent<DraggedTab>, window, cx| {
                if ev.event.pressed_button != Some(MouseButton::Left) || !cx.has_active_drag() {
                    this.tab_drag = None;
                    this.tab_press_prev_active = None;
                    this.tab_split_drop = None;
                    cx.stop_active_drag(window);
                    cx.notify();
                    return;
                }
                this.tab_drag = Some(ev.drag(cx).ix);
                if this.tab_split_drop.is_some() && !this.center_box.get().contains(&ev.event.position) {
                    this.tab_split_drop = None;
                    cx.notify();
                }
            }))
            .on_drag_move(cx.listener(|_this, ev: &DragMoveEvent<DraggedFiles>, window, cx| {
                if ev.event.pressed_button != Some(MouseButton::Left) {
                    cx.stop_active_drag(window);
                    cx.notify();
                }
            }))
            // A tab released outside the window becomes a window of its own.
            .on_mouse_up_out(
                MouseButton::Left,
                cx.listener(|this, ev: &MouseUpEvent, window, cx| {
                    let Some(ix) = this.tab_drag.take() else { return };
                    let inside = Bounds::new(Point::default(), window.bounds().size).contains(&ev.position);
                    if !inside && cx.has_active_drag() {
                        this.move_tab_to_new_window(ix, window, cx);
                    }
                }),
            )
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(|this, _, _, cx| {
                    this.tab_drag = None;
                    this.tab_press_prev_active = None;
                    if this.tab_split_drop.take().is_some() {
                        cx.notify();
                    }
                    if this.dragging.take().is_some() {
                        this.schedule_save(cx);
                        cx.notify();
                    }
                }),
            )
            // Tabs live in the window's title bar, next to the window buttons;
            // with tabs per pane each side has its own strip instead.
            // Keep TitleBar's built-in macOS left padding (80 px) for traffic lights.
            .child(TitleBar::new().when(!cfg!(target_os = "macos"), |bar| bar.pl_1()).map(|bar| {
                // Browser-style tabs need a darker strip for the active sheet
                // to stand out from, with no line between it and the toolbar.
                let style = crate::settings::General::get(cx).ui.tab_style;
                let vertical = style == "vertical";
                let browser = style != "pills"
                    && !vertical
                    && design.tab_style == crate::design::style::DesignTabStyle::Attached;
                let bar = if browser && !self.per_pane {
                    // Taller than the stock 34 px so the sheet has air above it.
                    bar.h(crate::ui::s(40.)).bg(crate::glass::title(chrome_bg(cx.theme().background, design.tab_strip), cx)).border_b_0()
                } else if !self.per_pane {
                    bar.h(crate::ui::s(34.).max(px(34.)))
                } else {
                    bar
                };
                if self.per_pane || vertical {
                    bar.child(div().px_2().text_sm().text_color(muted).child("FolderFox"))
                } else {
                    bar.child(self.render_tabs(window, cx))
                }
            }))
            .map(|root| {
                if let Some(settings) = self.settings_view.clone() {
                    return root.child(div().flex_1().min_h_0().w_full().overflow_hidden().child(settings));
                }
                if let Some(tool) = self.tool_view.clone() {
                    let ws_close = cx.entity().downgrade();
                    return root.child(tool.render_frame(
                        move |window, cx| {
                            let _ = ws_close.update(cx, |this, cx| this.close_tool(window, cx));
                        },
                        cx,
                    ));
                }
                let ui = crate::settings::General::get(cx).ui;
                let focus = self.focus_mode;
                // Room for the lists first (`FEN-021.1` / DESIGN_SPEC §6.9), in
                // design px after the UI scale: each list wants PANE_MIN_W.
                // Short of it the sidebar folds into the 48px rail, then the
                // preview moves under the lists; both only for as long as the
                // window is that narrow, the saved choices stay.
                let width = f32::from(window.viewport_size().width) / crate::ui::scale();
                let chrome = self.chrome_layout(width, &ui, cx);
                let vertical_tabs = chrome.vertical_tabs;
                let tabs_rail_alone = chrome.tabs_rail_alone;
                let effective_rail = chrome.effective_rail;
                let preview_down = chrome.preview_down;
                // The strip/peek can vanish under the pointer (Alt+Shift+R, focus
                // mode, window width) without a hover-out event; forget the hover
                // state then, or the peek reopens stuck the next time.
                if !(ui.show_sidebar && !focus && effective_rail && ui.sidebar_hover)
                    && (self.sidebar_peek || self.peek_over != [false; 2])
                {
                    self.sidebar_peek = false;
                    self.peek_over = [false; 2];
                    self._peek_task = None;
                }
                let search_modes_open =
                    self.search_open || !self.search.read(cx).value().is_empty();
                let ws_mode = cx.entity().downgrade();
                let search_mode_now = self.search_mode;
                let has_semantic = crate::plugins::search_plugin_id().is_some();
                root.child(self.render_toolbar(width, cx))
                    .when(search_modes_open && !focus, |d| {
                        let ws_pick = ws_mode.clone();
                        d.child(
                            h_flex()
                                .px_3()
                                .py_1()
                                .gap_2()
                                .items_center()
                                .bg(status_bg)
                                .border_b_1()
                                .border_color(border)
                                .child(crate::workspace_tools::render_mode_bar(
                                    search_mode_now,
                                    has_semantic,
                                    move |mode, window, cx| {
                                        let _ = ws_pick.update(cx, |this, cx| {
                                            this.search_open = true;
                                            this.search_mode = mode;
                                            this.search_mode_from_prefix = false;
                                            if mode == crate::workspace_tools::SearchMode::Semantic {
                                                let cur = this.search.read(cx).value().to_string();
                                                let body = crate::workspace_tools::strip_mode_prefix(&cur)
                                                    .trim()
                                                    .to_string();
                                                this.sync_search_placeholder(window, cx);
                                                this.open_semantic_search_with_query(
                                                    (!body.is_empty()).then_some(body),
                                                    window,
                                                    cx,
                                                );
                                                return;
                                            }
                                            let cur = this.search.read(cx).value().to_string();
                                            let rewritten = crate::workspace_tools::apply_search_mode(mode, &cur);
                                            if rewritten != cur {
                                                this.search.update(cx, |s, cx| s.set_value(rewritten.clone(), window, cx));
                                            }
                                            this.search.update(cx, |s, cx| s.focus(window, cx));
                                            this.sync_search_placeholder(window, cx);
                                            if !rewritten.trim().is_empty() {
                                                let force_name = mode == crate::workspace_tools::SearchMode::Name;
                                                let pane = this.pane().clone();
                                                pane.update(cx, |p, cx| {
                                                    if force_name {
                                                        p.clear_content_search_flag();
                                                    }
                                                    p.search(rewritten, window, cx);
                                                });
                                            }
                                            cx.notify();
                                        });
                                    },
                                    cx,
                                )),
                        )
                    })
                    .when(
                        ui.command_bar && !focus && !self.hides_preview(cx),
                        |d| d.child(self.command_bar.clone()),
                    )
                    .when(self.show_filters && !focus, |d| d.child(self.render_filter_bar(cx)))
                    .child(
                        h_flex()
                            .relative()
                            .flex_1()
                            .min_h_0()
                            .when(islands, |d| d.p(px(crate::ui::sf(design.islands_gap))))
                            .child({
                                let body_box = self.body_box.clone();
                                canvas(move |b, _, _| body_box.set(b), |_, _, _, _| {}).absolute().size_full()
                            })
                            .when(tabs_rail_alone, |row| {
                                row.child(
                                    v_flex()
                                        .map(|d| island_panel(d, &design, border, has_panel_border))
                                        .id("vertical-tabs-rail")
                                        .w(crate::ui::s(48.))
                                        .h_full()
                                        .flex_shrink_0()
                                        .bg(status_bg)
                                        .border_r_1()
                                        .border_color(border)
                                        .items_center()
                                        .pt_2()
                                        .child(
                                            div()
                                                .w(crate::ui::s(31.))
                                                .flex_shrink_0()
                                                .overflow_hidden()
                                                .child(self.render_vertical_tabs_section(true, cx)),
                                        ),
                                )
                            })
                            .when(ui.show_sidebar && !focus && effective_rail && ui.sidebar_hover, |row| {
                                row.relative().child(
                                    div()
                                        .h_full()
                                        .flex_shrink_0()
                                        .map(|d| island_panel(d, &design, border, has_panel_border))
                                        .child(self.render_sidebar_strip(window, cx)),
                                )
                            })
                            .when(ui.show_sidebar && !focus && !(effective_rail && ui.sidebar_hover), |row| {
                                if effective_rail {
                                    let on_home = {
                                        let p = self.pane().read(cx);
                                        p.location().is_home() && !p.is_search()
                                    };
                                    let shelf_n = crate::shelf::count(cx);
                                    row.child(
                                        v_flex()
                                            .map(|d| island_panel(d, &design, border, has_panel_border))
                                            .id("folderfox-rail")
                                            .w(crate::ui::s(48.))
                                            .h_full()
                                            .flex_shrink_0()
                                            .bg(status_bg)
                                            .border_r_1()
                                            .border_color(border)
                                            .items_center()
                                            .py_2()
                                            .gap_1()
                                            .child(
                                                Button::new("rail-expand")
                                                    .ghost()
                                                    .small()
                                                    .icon(Icon::new(IconName::PanelLeftOpen))
                                                    .named_tooltip(trf(
                                                        "Развернуть панель  {}",
                                                        &[&keymap::shortcut("ToggleRail", cx)],
                                                    ))
                                                    .on_click(cx.listener(|this, _, _, cx| {
                                                        this.rail_collapsed = false;
                                                        this.schedule_save(cx);
                                                        cx.notify();
                                                    })),
                                            )
                                            .when(vertical_tabs, |d| {
                                                d.child(div().w(crate::ui::s(20.)).h(px(1.)).my_1().bg(border))
                                                    .child(
                                                        div()
                                                            .w(crate::ui::s(31.))
                                                            .flex_shrink_0()
                                                            .overflow_hidden()
                                                            .child(self.render_vertical_tabs_section(true, cx)),
                                                    )
                                                    .child(div().w(crate::ui::s(20.)).h(px(1.)).my_1().bg(border))
                                            })
                                            .child(
                                                div()
                                                    .w_full()
                                                    .flex()
                                                    .justify_center()
                                                    .border_l_2()
                                                    .border_color(if on_home { cx.theme().primary } else { transparent_black() })
                                                    .child(
                                                        Button::new("rail-home")
                                                            .ghost()
                                                            .small()
                                                            .selected(on_home)
                                                            .icon(Lucide::House)
                                                            .named_tooltip(tr("Главная"))
                                                            .on_click(cx.listener(|this, _, window, cx| {
                                                                this.navigate(PathBuf::from(fs::HOME), window, cx);
                                                            })),
                                                    ),
                                            )
                                            .child(
                                                Button::new("rail-search")
                                                    .ghost()
                                                    .small()
                                                    .icon(Lucide::Command)
                                                    .named_tooltip(trf("Палитра команд ({})", &[&keymap::shortcut("OpenPalette", cx)]))
                                                    .on_click(cx.listener(|_, _, window, cx| {
                                                        window.dispatch_action(Box::new(OpenPalette), cx);
                                                    })),
                                            )
                                            .child(div().w(crate::ui::s(20.)).h(px(1.)).my_1().bg(border))
                                            .when(ui.feat_shelf, |d| {
                                                d.child(
                                                    Button::new("rail-shelf")
                                                        .ghost()
                                                        .small()
                                                        .selected(shelf_n > 0)
                                                        .icon(Lucide::Layers)
                                                        .named_tooltip(trf("Полка  {}", &[&keymap::shortcut("OpenShelf", cx)]))
                                                        .on_click(cx.listener(|this, _, window, cx| {
                                                            this.on_open_shelf(&OpenShelf, window, cx);
                                                        })),
                                                )
                                            })
                                            .when(ui.feat_git, |d| {
                                                d.child(
                                                    Button::new("rail-git")
                                                        .ghost()
                                                        .small()
                                                        .icon(Lucide::GitBranch)
                                                        .named_tooltip(trf("Git-репозиторий  {}", &[&keymap::shortcut("OpenGitPanel", cx)]))
                                                        .on_click(cx.listener(|this, _, window, cx| {
                                                            this.on_open_git(&OpenGitPanel, window, cx);
                                                        })),
                                                )
                                            })
                                            .when(crate::downloads_ui::offered(cx), |d| {
                                                d.child(
                                                    Button::new("rail-downloads")
                                                        .ghost()
                                                        .small()
                                                        .icon(Lucide::Download)
                                                        .named_tooltip(trf("Загрузки  {}", &[&keymap::shortcut("OpenDownloads", cx)]))
                                                        .on_click(cx.listener(|this, _, window, cx| {
                                                            this.on_open_downloads(&OpenDownloads, window, cx);
                                                        })),
                                                )
                                            })
                                            .when(ui.feat_disk_usage, |d| {
                                                d.child(
                                                    Button::new("rail-disk")
                                                        .ghost()
                                                        .small()
                                                        .icon(Lucide::ChartPie)
                                                        .named_tooltip(trf("Анализ диска  {}", &[&keymap::shortcut("OpenDiskUsage", cx)]))
                                                        .on_click(cx.listener(|this, _, window, cx| {
                                                            this.on_open_disk_usage(&OpenDiskUsage, window, cx);
                                                        })),
                                                )
                                            })
                                            .when(ui.feat_clouds, |d| {
                                                d.child(
                                                    Button::new("rail-clouds")
                                                        .ghost()
                                                        .small()
                                                        .icon(Lucide::Cloud)
                                                        .named_tooltip(tr("Облака и FTP"))
                                                        .on_click(cx.listener(|this, _, window, cx| {
                                                            this.on_open_clouds(&OpenCloudManager, window, cx);
                                                        })),
                                                )
                                            })
                                            .when(ui.feat_localsend, |d| {
                                                d.child(
                                                    Button::new("rail-localsend")
                                                        .ghost()
                                                        .small()
                                                        .icon(Lucide::Send)
                                                        .named_tooltip(tr("LocalSend (LAN)"))
                                                        .on_click(cx.listener(|this, _, window, cx| {
                                                            this.on_open_localsend(&OpenLocalSend, window, cx);
                                                        })),
                                                )
                                            })
                                            .child(div().flex_1())
                                            .child(
                                                Button::new("rail-settings")
                                                    .ghost()
                                                    .small()
                                                    .icon(Icon::new(IconName::Settings))
                                                    .named_tooltip(tr("Настройки"))
                                                    .on_click(cx.listener(|_, _, window, cx| {
                                                        window.dispatch_action(Box::new(OpenSettings), cx);
                                                    })),
                                            ),
                                    )
                                } else {
                                    let sidebar = div()
                                        .w(crate::ui::s(self.sidebar_w))
                                        .h_full()
                                        .flex_shrink_0()
                                        .map(|d| island_panel(d, &design, border, has_panel_border))
                                        .child(self.render_sidebar(window, cx));
                                    row.child(sidebar)
                                        .child(self.render_splitter(Splitter::Sidebar, cx))
                                }
                            })
                            .map(|row| {
                                let special_page = self.hides_preview(cx);
                                match self.preview.clone().filter(|_| !focus && !special_page) {
                                Some(preview) if preview_down => {
                                    // The saved height, but never so much that the lists
                                    // lose their header and three rows; too little room
                                    // for even a small preview: none this frame.
                                    let body = (f32::from(self.body_box.get().size.height) / crate::ui::scale()
                                        - design.islands_gap * 2.0)
                                        .max(0.);
                                    let sw = splitter_thickness(&design);
                                    let preview_h = visible_bottom_height(self.preview_h, body, self.per_pane, sw);
                                    if preview_h < 80. {
                                        return row.child(self.render_center(cx));
                                    }
                                    row.child(
                                    v_flex()
                                        .flex_1()
                                        .min_w_0()
                                        .h_full()
                                        .child(div().flex_1().min_h_0().flex().child(self.render_center(cx)))
                                        .child(self.render_splitter(Splitter::PreviewBottom, cx))
                                        .child(
                                            div()
                                                .h(crate::ui::s(preview_h))
                                                .w_full()
                                                .flex_shrink_0()
                                                .overflow_hidden()
                                                .map(|d| island_panel(d, &design, border, has_panel_border))
                                                .child(cached_view(preview)),
                                        ),
                                )
                                }
                                Some(preview) => row
                                    .child(self.render_center(cx))
                                    .child(self.render_splitter(Splitter::Preview, cx))
                                    .child(
                                        div()
                                            .w(crate::ui::s(self.preview_w))
                                            .h_full()
                                            .flex_shrink_0()
                                            .overflow_hidden()
                                            .map(|d| island_panel(d, &design, border, has_panel_border))
                                            .child(cached_view(preview)),
                                    ),
                                None => row.child(self.render_center(cx)),
                            }
                            })
                            // Last child, so it paints over the files.
                            .when(ui.show_sidebar && !focus && effective_rail && ui.sidebar_hover && self.sidebar_peek, |row| {
                                row.child(self.render_sidebar_peek(window, cx))
                            }),
                    )
                    .children(jobs)
                    .when(ui.show_status_bar && !focus, |root| {
                        root.child(self.status_bar.clone())
                    })
            })
            .children(tab_menu)
            .children(history_menu)
            .children(drive_menu)
            .children(crumb_menu)
            .when_some(self.hop_status_banner(cx), |root, banner| root.child(banner))
            // Full-window capture shield while dragging any splitter so fast
            // mouse motion never drops the drag or triggers pane hover work.
            .when(self.dragging.is_some() || self.vertical_tabs_drag.is_some(), |root| {
                let horizontal = match self.dragging {
                    Some((which, ..)) => which == Splitter::PreviewBottom,
                    None => true,
                };
                root.child(
                    div()
                        .id("splitter-drag-shield")
                        .absolute()
                        .inset_0()
                        .when(!horizontal, |d| d.cursor_col_resize())
                        .when(horizontal, |d| d.cursor_row_resize())
                        .on_mouse_move(cx.listener(|this, ev: &MouseMoveEvent, window, cx| {
                            if this.vertical_tabs_drag.is_some() {
                                this.on_drag_vertical_tabs(ev, cx);
                            } else {
                                this.on_drag_splitter(ev, window, cx);
                            }
                        }))
                        .on_mouse_up(
                            MouseButton::Left,
                            cx.listener(|this, _, _, cx| {
                                let tabs_done = this.vertical_tabs_drag.take().is_some();
                                let split_done = this.dragging.take().is_some();
                                if tabs_done {
                                    cx.notify();
                                }
                                if split_done {
                                    this.schedule_save(cx);
                                    cx.notify();
                                }
                            }),
                        )
                        .on_mouse_up_out(
                            MouseButton::Left,
                            cx.listener(|this, _, _, cx| {
                                let tabs_done = this.vertical_tabs_drag.take().is_some();
                                let split_done = this.dragging.take().is_some();
                                if tabs_done {
                                    cx.notify();
                                }
                                if split_done {
                                    this.schedule_save(cx);
                                    cx.notify();
                                }
                            }),
                        ),
                )
            })
            // Painted last: marks the end of the frame for `perf`.
            .child(canvas(|_, _, _| {}, |_, _, _, _| crate::perf::painted()).absolute().size_0());
        // Linux: client-side frame (shadow and resize edges); no-op elsewhere.
        gpui_kit::component::window_border().child(root)
    }
}
