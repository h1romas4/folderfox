//! Panes, tabs, splits, dual mode and the pinned transfer target.

use super::*;

impl Workspace {
    /// Clears the explicit F5/F6 target when its pane is closed, absent from
    /// the active tab, or became the active pane itself.
    pub(super) fn reconcile_transfer_pin(&mut self) {
        let Some(pin) = self.pinned_transfer_target else { return };
        let valid = self.tabs.get(self.active).is_some_and(|tab| {
            tab.layout
                .find(|p| p.entity_id() == pin)
                .is_some_and(|id| id != tab.layout.active_id())
        });
        if !valid {
            self.pinned_transfer_target = None;
        }
    }

    /// The pane F5/F6 transfer into: the pinned pane when valid, else the
    /// other pane `split_other()` picks.
    pub(super) fn transfer_target_id(&self) -> Option<PaneId> {
        let tab = self.tabs.get(self.active)?;
        let active_id = tab.layout.active_id();
        if let Some(pin) = self.pinned_transfer_target
            && let Some(id) = tab.layout.find(|p| p.entity_id() == pin)
            && id != active_id
        {
            return Some(id);
        }
        let other = tab.layout.inactive()?.entity_id();
        tab.layout.find(|p| p.entity_id() == other)
    }

    pub(crate) fn transfer_target_pane(&self) -> Option<Entity<FilePane>> {
        let tab = self.tabs.get(self.active)?;
        let id = self.transfer_target_id()?;
        tab.layout.get(id).cloned()
    }

    pub(super) fn toggle_transfer_pin(&mut self, pane: EntityId, cx: &mut Context<Self>) {
        let active_id = self.tabs.get(self.active).map(|tab| tab.layout.active_id());
        let Some(id) = self
            .tabs
            .get(self.active)
            .and_then(|tab| tab.layout.find(|p| p.entity_id() == pane))
        else {
            return;
        };
        if Some(id) == active_id || self.pinned_transfer_target == Some(pane) {
            self.pinned_transfer_target = None;
        } else {
            self.pinned_transfer_target = Some(pane);
        }
        cx.notify();
    }

    /// The pane the toolbar, address bar and status bar act on.
    /// Debug builds: FOLDERFOX_DEBUG_OPEN=connect|cloud|menu opens that UI once
    /// after start, for headless screenshots.
    #[cfg(debug_assertions)]
    pub(super) fn debug_open(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        static DONE: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
        let Ok(what) = std::env::var("FOLDERFOX_DEBUG_OPEN") else { return };
        if DONE.swap(true, std::sync::atomic::Ordering::Relaxed) {
            return;
        }
        let pane = self.pane().clone();
        let workspace = cx.entity().downgrade();
        window.defer(cx, move |window, cx| match what.as_str() {
            "connect" => crate::connect::ask_server(pane, window, cx),
            "cloud" => crate::cloud_ui::open(Rc::new(|_, _, _| {}), window, cx),
            "update" | "update-page" => {
                crate::updater::set_offer(Some(match what.as_str() {
                    "update" => crate::updater::Offer::Ready("9.9.9".into()),
                    _ => crate::updater::Offer::Page("9.9.9".into()),
                }));
                cx.refresh_windows();
            }
            "photo" => {
                let dir = pane.read(cx).path.clone();
                let pane_weak = pane.downgrade();
                window
                    .spawn(cx, async move |cx| {
                        let files: Vec<PathBuf> = cx
                            .background_spawn(async move {
                                std::fs::read_dir(&dir)
                                    .into_iter()
                                    .flatten()
                                    .flatten()
                                    .map(|e| e.path())
                                    .collect()
                            })
                            .await;
                        let _ = cx.update(|window, cx| crate::convert_photo_ui::open(files, pane_weak, window, cx));
                    })
                    .detach();
            }
            "downloads" => {
                crate::download_list::show_samples(&pane.read(cx).path);
                window.dispatch_action(Box::new(OpenDownloads), cx);
            }
            "download" => {
                use crate::downloads::{Note, What};
                let dest = pane.read(cx).path.clone();
                let job = crate::ops::plugin_job(dest.clone());
                *job.title.lock().unwrap_or_else(|e| e.into_inner()) = "debian-13.2.0-amd64-netinst.iso".into();
                *job.current.lock().unwrap_or_else(|e| e.into_inner()) = "12.4 MB/s".into();
                job.done_bytes.store(292 << 20, std::sync::atomic::Ordering::Relaxed);
                job.total_bytes.store(680 << 20, std::sync::atomic::Ordering::Relaxed);
                cx.spawn(async move |cx| {
                    // The messages are served once the start is over.
                    cx.background_executor().timer(std::time::Duration::from_secs(1)).await;
                    for (id, what) in [("photos.zip", What::Done), ("video.mp4", What::Failed("404".into()))] {
                        crate::downloads::tell(Note { id: id.into(), title: id.into(), dest: dest.clone(), what });
                    }
                })
                .detach();
            }
            // Restarts as soon as a real update has been loaded.
            "update-go" => cx
                .spawn(async move |cx| {
                    while !matches!(crate::updater::offer(), Some(crate::updater::Offer::Ready(_))) {
                        cx.background_executor().timer(std::time::Duration::from_secs(1)).await;
                    }
                    cx.update(|cx| crate::updater::restart(cx))
                })
                .detach(),
            // "git:history": the Git window of the folder shown, on that tab.
            git if git.starts_with("git:") => {
                let dir = pane.read(cx).path.clone();
                crate::git_ui::debug_open(dir, git[4..].to_string(), window, cx);
            }
            page if page.starts_with("settings") => {
                // "settings1:600": the second page, scrolled down by 600.
                let (tab, scrolled) = page.trim_start_matches("settings").split_once(':').unwrap_or((&page[8..], "0"));
                let (tab, scrolled) = (tab.parse().unwrap_or(0), scrolled.parse().unwrap_or(0.));
                let _ = workspace.update(cx, |ws, cx| {
                    ws.on_open_settings(&OpenSettings, window, cx);
                    if let Some(view) = &ws.settings_view {
                        view.update(cx, |v, cx| v.show_tab(tab, scrolled, cx));
                    }
                });
            }
            // Two operations that do nothing: one ends, one stops half-way.
            "ops" => {
                for share in [100u64, 42] {
                    let dest = dirs::home_dir().unwrap_or_default();
                    let _ = ops::run_task_job(ops::JobKind::Transfer, ops::FileOp::Copy, dest, move |job| {
                        use std::sync::atomic::Ordering::Relaxed;
                        job.total_bytes.store(5 << 30, Relaxed);
                        job.done_bytes.store((5 << 30) / 100 * share, Relaxed);
                        job.total_files.store(100, Relaxed);
                        job.done_files.store(share, Relaxed);
                        while share < 100 && job.proceed() {
                            std::thread::sleep(std::time::Duration::from_millis(100));
                        }
                        Ok(())
                    });
                }
            }
            _ => {}
        });
    }

    pub(crate) fn pane(&self) -> &Entity<FilePane> {
        self.tabs[self.active].active()
    }

    /// The focused pane (used by the file-chooser window).
    pub fn active_pane(&self) -> Entity<FilePane> {
        self.pane().clone()
    }

    pub(super) fn new_pane(&mut self, path: PathBuf, window: &mut Window, cx: &mut Context<Self>) -> Entity<FilePane> {
        let pane = cx.new(|cx| FilePane::new(path, window, cx));
        let id = pane.entity_id();
        let focus = pane.read(cx).focus_handle();
        let root_focus = cx.focus_handle().tab_stop(false);
        let subs = vec![
            cx.on_focus(&root_focus, window, |this, window, cx| {
                if this.settings_view.is_none()
                    && this.tool_view.is_none()
                    && this.hop.is_none()
                    && !this.address_editing
                    && !window.has_active_dialog(cx)
                {
                    this.focus_active(window, cx);
                }
            }),
            cx.subscribe_in(&pane, window, |this, pane, ev: &PaneEvent, window, cx| {
                match ev {
                    PaneEvent::Listed => {
                        // New or removed subfolders show up in the tree. Only on a
                        // (re)read: forgetting re-lists the folder.
                        let path = pane.read(cx).path.clone();
                        this.tree.forget(&path);
                        cx.notify();
                        return;
                    }
                    PaneEvent::SelectionChanged => {
                        // Cursor/selection move: only refresh preview, status bar
                        // and command bar, never re-render Workspace (title bar,
                        // tabs, toolbar, sidebar, split tree).
                        if this.pane() == pane {
                            this.update_preview(cx);
                            this.status_bar.update(cx, |_, cx| cx.notify());
                            this.command_bar.update(cx, |_, cx| cx.notify());
                        }
                        return;
                    }
                    PaneEvent::Changed => {}
                }
                if this.pane() == pane {
                    this.sync_address(window, cx);
                    this.update_preview(cx);
                    this.sync_zoom(window, cx);
                    this.sync_search_placeholder(window, cx);
                }
                let path = pane.read(cx).path.clone();
                this.remember_share(&path);
                let can_recent = pane.read(cx).caps().has(crate::location::LocationCaps::CAN_RECENT);
                if this.recent.first() != Some(&path) && !pane.read(cx).is_search() && can_recent {
                    this.recent.retain(|p| p != &path);
                    this.recent.insert(0, path);
                    this.recent.truncate(200);
                }
                this.schedule_save(cx);
                cx.notify();
            }),
            // Clicking into a pane makes it the active side.
            cx.on_focus_in(&focus, window, move |this, window, cx| {
                this.mark_active(id, window, cx);
            }),
        ];
        self.pane_subs.insert(id, subs);
        pane
    }

    /// The user went into the pane `id` of the open tab (a click or the focus).
    pub(super) fn mark_active(&mut self, id: EntityId, window: &mut Window, cx: &mut Context<Self>) {
        let Some(tab) = self.tabs.get_mut(self.active) else { return };
        let Some(leaf) = tab.layout.find(|p| p.entity_id() == id) else { return };
        if tab.layout.set_active(leaf) {
            if self.pinned_transfer_target == Some(id) {
                self.pinned_transfer_target = None;
            }
            self.update_preview(cx);
            self.schedule_save(cx);
            // Forced: on a click the address bar may still hold the focus.
            self.force_sync_address(window, cx);
            self.sync_search_placeholder(window, cx);
            cx.notify();
        }
    }

    /// A new tab on `path` (for other views, e.g. folders from the settings).
    pub fn open_tab(&mut self, path: PathBuf, window: &mut Window, cx: &mut Context<Self>) {
        self.add_tab(path, window, cx);
    }

    /// Opens one tab as described (all its panes, cursor on a file).
    pub(super) fn open_spec(&mut self, spec: TabSpec, window: &mut Window, cx: &mut Context<Self>) {
        match &spec.layout {
            Some(saved) if !self.per_pane => {
                let layout = self.open_layout(saved, |p| p, window, cx);
                self.tabs.push(TabPanes::new(layout));
                self.activate(self.tabs.len() - 1, window, cx);
            }
            _ => self.add_tab(spec.left, window, cx),
        }
        if self.per_pane {
            return;
        }
        let tab = &mut self.tabs[self.active];
        tab.pinned = spec.pinned;
        tab.custom_title = spec.custom_title;
        if let Some(name) = spec.select {
            tab.active().update(cx, |p, _| p.select_name(name));
        }
    }

    /// Ctrl+N: another window on the current folder.
    pub(super) fn on_new_window(&mut self, _: &NewWindow, _: &mut Window, cx: &mut Context<Self>) {
        let path = self.pane().read(cx).path.clone();
        open_window(vec![path], cx);
    }

    pub(super) fn on_move_tab(&mut self, _: &MoveTabToNewWindow, window: &mut Window, cx: &mut Context<Self>) {
        self.move_tab_to_new_window(self.active, window, cx);
    }

    /// Right-click on Back / Forward: a compact popup of recent history
    /// folders; clicking an entry jumps that many steps and closes the menu.
    pub(super) fn open_history_menu(&mut self, forward: bool, at: Point<Pixels>, window: &mut Window, cx: &mut Context<Self>) {
        let pane = self.pane().clone();
        let entries = {
            let p = pane.read(cx);
            if forward { p.forward_history() } else { p.back_history() }
        };
        if entries.is_empty() {
            return;
        }
        let menu = PopupMenu::build(window, cx, move |menu, _, _| {
            let mut menu = menu.min_w(crate::ui::s(340.)).max_w(crate::ui::s(520.));
            for (ix, path) in entries.iter().enumerate() {
                let name: SharedString = fs::shown_name(path).into();
                let full: SharedString = path.to_string_lossy().into_owned().into();
                let pane = pane.clone();
                let steps = ix + 1;
                let item = PopupMenuItem::element(move |_, cx| {
                    let theme = cx.theme();
                    h_flex()
                        .w_full()
                        .min_w_0()
                        .gap_2()
                        .items_center()
                        .child(
                            Icon::new(Lucide::Folder)
                                .size(crate::ui::s(14.))
                                .flex_shrink_0()
                                .text_color(theme.muted_foreground),
                        )
                        .child(
                            v_flex()
                                .min_w_0()
                                .child(div().text_sm().truncate().child(name.clone()))
                                .child(
                                    div()
                                        .text_xs()
                                        .text_color(theme.muted_foreground)
                                        .truncate()
                                        .child(full.clone()),
                                ),
                        )
                })
                .on_click(move |_, window, cx| {
                    let _ = pane.update(cx, |p, cx| {
                        p.clear_filter_now(window, cx);
                        if forward { p.jump_forward(steps, cx); } else { p.jump_back(steps, cx); }
                        p.ensure_git_view(window, cx);
                        p.focus(window, cx);
                    });
                });
                menu = menu.item(item);
            }
            menu
        });
        let sub = cx.subscribe_in(&menu, window, |this, _, _: &DismissEvent, window, cx| {
            this.history_menu = None;
            this.focus_active(window, cx);
            cx.notify();
        });
        menu.focus_handle(cx).focus(window, cx);
        self.tab_menu = None;
        self.history_menu = Some(HistoryMenu { menu, pos: at, _sub: sub });
        cx.notify();
    }

    /// Splits the active pane in the current tab along `axis` (Horizontal = side-by-side,
    /// Vertical = stacked), opening `path` in the newly created leaf. False when the window has
    /// tabs on each side or the pane is nested too deep to split.
    pub(crate) fn split_active_pane(
        &mut self,
        axis: folderfox_core::split_tree::SplitAxis,
        path: PathBuf,
        first_side: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if self.per_pane {
            return false;
        }
        let new_pane = self.new_pane(path, window, cx);
        let layout = &mut self.tabs[self.active].layout;
        let Some(id) = layout.split(layout.active_id(), axis, new_pane, first_side) else {
            self.forget_closed_panes();
            return false;
        };
        layout.set_dual_ratio(self.split);
        layout.set_active(id);
        self.activate(self.active, window, cx);
        true
    }

    pub(super) fn activate_split_pane(&mut self, id: PaneId, window: &mut Window, cx: &mut Context<Self>) {
        let layout = &mut self.tabs[self.active].layout;
        if layout.get(id).is_some() {
            layout.set_active(id);
            self.activate(self.active, window, cx);
        }
    }

    /// Closes one pane of the open tab; the last one stays.
    pub(super) fn close_split_pane(&mut self, id: PaneId, window: &mut Window, cx: &mut Context<Self>) {
        // With tabs on each side both sides always have a pane.
        if self.per_pane || !self.tabs[self.active].layout.close(id) {
            return;
        }
        self.forget_closed_panes();
        self.activate(self.active, window, cx);
        self.force_sync_address(window, cx);
    }

    pub(super) fn on_open_in_new_tab(&mut self, _: &OpenInNewTab, window: &mut Window, cx: &mut Context<Self>) {
        let pane = self.pane().clone();
        let mut dirs: Vec<PathBuf> = {
            let p = pane.read(cx);
            p.selected_entries().into_iter().filter(|e| e.is_dir).map(|e| p.entry_path(e)).collect()
        };
        if dirs.is_empty() {
            dirs.push(pane.read(cx).path.clone());
        }
        dirs.truncate(12);
        for dir in dirs {
            self.add_tab(dir, window, cx);
        }
    }

    pub(super) fn on_swap_panes(&mut self, _: &SwapPanes, window: &mut Window, cx: &mut Context<Self>) {
        if self.per_pane {
            self.side_tabs.swap(0, 1);
            self.side_active.swap(0, 1);
            self.sync_sides();
        } else if !self.tabs[self.active].layout.swap() {
            return;
        }
        self.reconcile_transfer_pin();
        self.focus_active(window, cx);
        self.force_sync_address(window, cx);
        self.update_preview(cx);
        self.schedule_save(cx);
        cx.notify();
    }

    pub(super) fn on_sync_other_pane(&mut self, _: &SyncOtherPane, window: &mut Window, cx: &mut Context<Self>) {
        let path = self.pane().read(cx).path.clone();
        if !self.tabs[self.active].layout.is_split() {
            self.on_toggle_dual(&ToggleDual, window, cx);
        }
        let Some(other) = self.tabs[self.active].inactive().cloned() else { return };
        other.update(cx, |p, cx| p.navigate(path, window, cx));
        self.schedule_save(cx);
        cx.notify();
    }

    pub(super) fn on_open_in_other_pane(&mut self, _: &OpenInOtherPane, window: &mut Window, cx: &mut Context<Self>) {
        let pane = self.pane().clone();
        let target = {
            let p = pane.read(cx);
            p.selected_entries()
                .into_iter()
                .find(|e| e.is_dir)
                .map(|e| p.entry_path(e))
                .unwrap_or_else(|| p.path.clone())
        };
        if !self.tabs[self.active].layout.is_split() {
            self.on_toggle_dual(&ToggleDual, window, cx);
        }
        let Some(other) = self.tabs[self.active].inactive().cloned() else { return };
        other.update(cx, |p, cx| p.navigate(target, window, cx));
        self.schedule_save(cx);
        cx.notify();
    }

    pub(super) fn add_tab(&mut self, path: PathBuf, window: &mut Window, cx: &mut Context<Self>) {
        let pane = self.new_pane(path, window, cx);
        if self.per_pane {
            let side = self.active_side();
            self.side_tabs[side].push(pane);
            self.side_active[side] = self.side_tabs[side].len() - 1;
            self.sync_sides();
            self.activate(0, window, cx);
            return;
        }
        self.tabs.push(TabPanes::new(SplitLayout::single(pane)));
        self.activate(self.tabs.len() - 1, window, cx);
    }

    /// 0 = left, 1 = right.
    pub(super) fn active_side(&self) -> usize {
        usize::from(self.tabs[self.active].layout.right_active())
    }

    /// Per-pane tabs: shows the open tab of each side.
    pub(super) fn sync_sides(&mut self) {
        self.show_sides(self.tabs.get(self.active).is_some_and(|t| t.layout.right_active()));
    }

    /// Like `sync_sides`, and says which side is the active one.
    pub(super) fn show_sides(&mut self, right_active: bool) {
        if self.side_tabs[0].is_empty() || self.side_tabs[1].is_empty() {
            return;
        }
        let pick = |side: &Vec<Entity<FilePane>>, ix: usize| side[ix.min(side.len().saturating_sub(1))].clone();
        let left = pick(&self.side_tabs[0], self.side_active[0]);
        let right = pick(&self.side_tabs[1], self.side_active[1]);
        self.tabs = vec![TabPanes::new(SplitLayout::dual(left, right, right_active, self.split))];
        self.active = 0;
    }

    /// Switches between tabs for the whole window and tabs of each pane.
    pub(super) fn set_per_pane(&mut self, on: bool, window: &mut Window, cx: &mut Context<Self>) {
        if on == self.per_pane {
            return;
        }
        if on {
            // Every tab's first pane goes left, all others go right.
            let current = self.active;
            let lefts: Vec<_> = self.tabs.iter().map(|t| t.layout.first().clone()).collect();
            let mut rights: Vec<_> =
                self.tabs.iter().flat_map(|t| t.layout.all_panes().into_iter().skip(1).cloned()).collect();
            // On the right: the active pane, or the one it works with.
            let tab = &self.tabs[current];
            let shown = if tab.layout.right_active() { Some(tab.active().clone()) } else { tab.inactive().cloned() };
            let right_ix = rights.iter().position(|p| Some(p) == shown.as_ref()).unwrap_or(0);
            if rights.is_empty() {
                let path = self.tabs[current].layout.first().read(cx).path.clone();
                rights.push(self.new_pane(path, window, cx));
            }
            self.side_tabs = [lefts, rights];
            self.side_active = [current, right_ix];
            self.per_pane = true;
            self.sync_sides();
        } else {
            // Tab i pairs the i-th left and right panes.
            let [lefts, rights] = std::mem::take(&mut self.side_tabs);
            let right_active = self.tabs[0].layout.right_active();
            let n = lefts.len().max(rights.len());
            let (mut l, mut r) = (lefts.into_iter(), rights.into_iter());
            let active = self.side_active[0].min(n.saturating_sub(1));
            let mut tabs = Vec::new();
            for ix in 0..n {
                tabs.push(TabPanes::new(match (l.next(), r.next()) {
                    (Some(left), Some(right)) => SplitLayout::dual(left, right, right_active && ix == active, self.split),
                    (Some(only), None) | (None, Some(only)) => SplitLayout::single(only),
                    (None, None) => break,
                }));
            }
            self.tabs = tabs;
            self.active = active;
            self.per_pane = false;
        }
        self.forget_closed_panes();
        self.schedule_save(cx);
        self.activate(self.active, window, cx);
    }

    /// Per-pane tabs: opens tab `ix` of `side`.
    pub(super) fn activate_side(&mut self, side: usize, ix: usize, window: &mut Window, cx: &mut Context<Self>) {
        self.side_active[side] = ix.min(self.side_tabs[side].len().saturating_sub(1));
        self.show_sides(side == 1);
        self.activate(0, window, cx);
    }

    pub(super) fn close_side_tab(&mut self, side: usize, ix: usize, window: &mut Window, cx: &mut Context<Self>) {
        let (removed, new_len) = {
            let list = &mut self.side_tabs[side];
            if list.len() <= 1 || ix >= list.len() {
                return;
            }
            let r = list.remove(ix);
            (r, list.len())
        };
        self.push_closed_tab(TabSpec::folder(removed.read(cx).path.clone()));
        let active = &mut self.side_active[side];
        if *active > ix || *active == new_len {
            *active = active.saturating_sub(1);
        }
        self.sync_sides();
        self.forget_closed_panes();
        self.activate(0, window, cx);
    }

    pub(crate) fn focus_active(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let pane = self.pane().clone();
        pane.update(cx, |pane, cx| pane.focus(window, cx));
    }

    /// One pane <-> two side by side. A tab with more panes goes back to one.
    pub(super) fn on_toggle_dual(&mut self, _: &ToggleDual, window: &mut Window, cx: &mut Context<Self>) {
        if self.per_pane {
            // One pane again: back to tabs for the whole window first.
            self.set_per_pane(false, window, cx);
        }
        let ix = self.active;
        if self.tabs[ix].layout.is_split() {
            self.tabs[ix].layout.keep_first();
            self.forget_closed_panes();
        } else {
            let path = self.pane().read(cx).path.clone();
            let pane = self.new_pane(path, window, cx);
            let layout = &mut self.tabs[ix].layout;
            layout.split(layout.active_id(), folderfox_core::split_tree::SplitAxis::Horizontal, pane, false);
            layout.set_dual_ratio(self.split);
        }
        self.sync_side_active(cx);
        self.schedule_save(cx);
        self.focus_active(window, cx);
        self.force_sync_address(window, cx);
        cx.notify();
    }

    /// The next pane in tree order (the other one of two).
    pub(super) fn on_switch_side(&mut self, _: &SwitchSide, window: &mut Window, cx: &mut Context<Self>) {
        if self.tabs[self.active].layout.next(true) {
            self.reconcile_transfer_pin();
            self.update_preview(cx);
            self.schedule_save(cx);
            self.sync_search_placeholder(window, cx);
            self.focus_active(window, cx);
            self.force_sync_address(window, cx);
            cx.notify();
        } else {
            self.focus_active(window, cx);
        }
    }

    pub(super) fn on_switch_side_prev(&mut self, _: &SwitchSidePrev, window: &mut Window, cx: &mut Context<Self>) {
        if self.tabs[self.active].layout.next(false) {
            self.reconcile_transfer_pin();
            self.update_preview(cx);
            self.schedule_save(cx);
            self.sync_search_placeholder(window, cx);
            self.focus_active(window, cx);
            self.force_sync_address(window, cx);
            cx.notify();
        } else {
            self.focus_active(window, cx);
        }
    }

    /// F5: copy to the other pane in dual mode, refresh otherwise.
    pub(super) fn on_copy_or_refresh(&mut self, _: &CopyOrRefresh, window: &mut Window, cx: &mut Context<Self>) {
        let is_embedded_page = {
            let loc = self.pane().read(cx).location();
            loc.is_page() && !loc.is_home()
        };
        if is_embedded_page || !self.transfer(ops::FileOp::Copy, window, cx) {
            self.pane().update(cx, |pane, cx| pane.refresh(cx));
        }
    }

    /// F6: move to the other pane in dual mode.
    pub(super) fn on_move_to_other(&mut self, _: &MoveToOther, window: &mut Window, cx: &mut Context<Self>) {
        self.transfer(ops::FileOp::Move, window, cx);
    }

    /// Copies or moves the active pane's selection into the other pane's
    /// folder. Returns false when F5 should fall back to refreshing the pane.
    fn transfer(&mut self, op: ops::FileOp, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let Some(other) = self.transfer_target_pane() else { return false };
        let (dest, dest_loc) = {
            let p = other.read(cx);
            (p.path.clone(), p.location().clone())
        };
        if !crate::location::can_receive_transfer(&dest_loc) {
            // F5 falls back to refresh; F6 explains why the destination cannot accept files.
            if op == ops::FileOp::Move {
                window.push_notification(
                    crate::location::TransferRefusal::NotAFolder.message(&dest_loc),
                    cx,
                );
            }
            return false;
        }
        let source = self.tabs[self.active].active().read(cx);
        let paths = source.selected_paths();
        match crate::location::transfer_plan(
            Some(op),
            &paths,
            &dest,
            &dest_loc,
            crate::location::TransferMods::default(),
            false,
        ) {
            Ok(plan) => {
                let win_id = window.window_handle().window_id().as_u64();
                drop(ops::run_for_window(win_id, plan.to_file_op(), paths, Some(dest)));
            }
            Err(
                crate::location::TransferRefusal::EmptySources
                | crate::location::TransferRefusal::SamePlace,
            ) => {}
            Err(refusal) => {
                window.push_notification(refusal.message(&dest_loc), cx);
            }
        }
        true
    }

    pub(super) fn activate(&mut self, ix: usize, window: &mut Window, cx: &mut Context<Self>) {
        if self.tabs.is_empty() {
            return;
        }
        self.active = ix.min(self.tabs.len().saturating_sub(1));
        self.reconcile_transfer_pin();
        self.update_preview(cx);
        self.schedule_save(cx);
        self.sync_address(window, cx);
        self.sync_search_placeholder(window, cx);
        self.focus_active(window, cx);
        cx.notify();
    }
}
