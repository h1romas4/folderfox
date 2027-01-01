//! Context menus, spring folders, drag and key input.

use super::*;

impl FilePane {
    /// Shows the context menu for the selection, or for the folder background.
    /// Uses FolderFox's own fast menu by default (with all built-in tools, editors,
    /// and a "Windows system menu..." item); Shift+right-click or disabling
    /// `own_context_menu` in Settings invokes the Explorer shell menu with
    /// automatic fallback to FolderFox's menu on virtual/archive paths.
    pub(super) fn show_context_menu(
        &mut self,
        background: bool,
        extended: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let use_own = !cfg!(windows) || self.in_trash() || (crate::settings::General::get(cx).own_context_menu && !extended);
        if use_own {
            let at = window.mouse_position();
            self.show_own_menu(background, at, window, cx);
            return;
        }
        self.show_system_menu_inner(background, extended, window.mouse_position(), window, cx);
    }

    pub(crate) fn show_system_menu(&mut self, background: bool, window: &mut Window, cx: &mut Context<Self>) {
        self.show_system_menu_inner(background, false, window.mouse_position(), window, cx);
    }

    fn show_system_menu_inner(
        &mut self,
        background: bool,
        extended: bool,
        fallback_at: Point<Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let selected: Vec<PathBuf> = if background { Vec::new() } else { self.selected_paths() };
        // The shell menu needs items of one folder: take the first item's
        // folder (search results can span many).
        let dir = match selected.first().and_then(|p| fs::parent_of(p)) {
            Some(dir) => dir,
            None if self.search.is_some() => {
                self.show_own_menu(background, fallback_at, window, cx);
                return;
            }
            None => self.path.clone(),
        };
        let items: Vec<PathBuf> =
            selected.into_iter().filter(|p| fs::parent_of(p).as_ref() == Some(&dir)).collect();
        let reply = shellmenu::show(shellmenu::Request { dir, items, extended });
        cx.spawn_in(window, async move |this, cx| match reply.await {
            Ok(shellmenu::Outcome::Rename) => {
                let _ = this.update_in(cx, |this, window, cx| this.on_rename(&Rename, window, cx));
            }
            Ok(shellmenu::Outcome::Failed) => {
                let _ = this.update_in(cx, |this, window, cx| {
                    this.show_own_menu(background, fallback_at, window, cx);
                });
            }
            _ => {}
        })
        .detach();
    }

    pub(super) fn on_context_menu(&mut self, _: &ContextMenu, window: &mut Window, cx: &mut Context<Self>) {
        let background = self.selected.is_empty();
        if !cfg!(windows) || self.in_trash() || crate::settings::General::get(cx).own_context_menu {
            let at = self.cursor_menu_pos();
            self.show_own_menu(background, at, window, cx);
            return;
        }
        self.show_system_menu_inner(background, false, self.cursor_menu_pos(), window, cx);
    }

    /// Where the keyboard-opened menu goes: just under the cursor row.
    fn cursor_menu_pos(&self) -> Point<Pixels> {
        let handle = self.scroll.0.borrow().base_handle.clone();
        let (b, off) = (handle.bounds(), handle.offset());
        let level = self.level();
        let cursor = self.cursor.filter(|_| !self.selected.is_empty());
        let spot = cursor.filter(|_| self.in_timeline()).and_then(|row| self.timeline_spot(row));
        let (x, y) = match cursor {
            _ if spot.is_some() => spot.unwrap_or_default(),
            Some(row) => {
                let line = self.line_of(row) as f32;
                let col = if level.kind == ViewKind::Details { 0. } else { (self.listing.disp_of(row) % self.cols.max(1)) as f32 };
                (col * level.cell_w + crate::ui::sf(40.), (line + 1.) * self.row_height())
            }
            None => (40., 40.),
        };
        let y = (f32::from(off.y) + y).clamp(0., f32::from(b.size.height).max(1.));
        point(b.origin.x + px(x), b.origin.y + px(y))
    }

    /// Prepares the menu of the file under the pointer once it rests there.
    pub(super) fn warm_menu(&mut self, row: usize, cx: &mut Context<Self>) {
        let g = crate::settings::General::get(cx);
        self._menu_task = None;
        if !g.menu_ahead || !g.own_context_menu || !g.ui.feat_open_with || self.in_trash() {
            return;
        }
        let Some(path) = self.listing.entry(row).filter(|e| !e.is_dir).map(|e| self.entry_path(e)) else { return };
        // Types of files on other machines are not worth a request.
        if !on_disk(&path) {
            return;
        }
        let timer = cx.background_executor().timer(std::time::Duration::from_millis(150));
        self._menu_task = Some(cx.background_spawn(async move {
            timer.await;
            apps::warm(&path);
        }));
    }

    /// Opens the own context menu at `at` (selection menu, or the background
    /// one). MIME lookup and link probing run off the UI thread first.
    fn show_own_menu(&mut self, background: bool, at: Point<Pixels>, window: &mut Window, cx: &mut Context<Self>) {
        let selection = if background { Vec::new() } else { self.selected_paths() };
        if self.in_trash() {
            self.open_own_menu(menu::Spec { selection, trash: true, ..Default::default() }, at, window, cx);
            return;
        }
        let dir = self.path.clone();
        let show_hidden = self.listing.show_hidden;
        let in_search = self.search.is_some();
        let general = crate::settings::General::get(cx);
        let (open_with, in_git) = (general.ui.feat_open_with, general.ui.feat_git);
        // An archive file itself is a plain file here; only items inside one are not.
        let plain = |p: &PathBuf| on_disk(p);
        cx.spawn_in(window, async move |this, cx| {
            let work = cx.background_executor().spawn(async move {
                let dir_loc = crate::location::Location::parse(&dir);
                let ok = !selection.is_empty() && !dir_loc.is_home() && selection.iter().all(plain);
                if selection.iter().any(|p| crate::convert::wants_ffmpeg(&crate::convert::ext_of(p))) {
                    // Remembered for "Convert to", which is built on the UI thread.
                    crate::convert::ffmpeg_path(&general.convert);
                }
                // Metadata goes here, so rebuilding the filtered menu stays pure.
                let selection_dirs = selection.iter().filter(|p| p.is_dir()).count();
                let first_is_link = selection.first().is_some_and(|p| menu::is_link(p));
                let first_is_file = selection.first().is_some_and(|p| p.is_file());
                let (mut app_list, mut all_apps, mut links) = (Vec::new(), Vec::new(), Vec::new());
                if ok {
                    // One list of apps, only when the files share an extension.
                    let ext = |p: &PathBuf| p.extension().map(|e| e.to_ascii_lowercase());
                    if selection.iter().all(|p| ext(p) == ext(&selection[0])) && selection_dirs == 0
                        && open_with {
                            app_list = apps::apps_for(&selection[0]);
                            all_apps = apps::all_apps();
                        }
                    if on_disk(&dir) && fs::archive::split(&dir).is_none() {
                        links = ops::link_kinds(&selection, &dir);
                    }
                }
                let archives = ok && selection.iter().all(|p| is_archive_file(p));
                #[cfg(windows)]
                let editors: Vec<(String, PathBuf)> = if ok {
                    folderfox_win::win_extras::detect_editors()
                        .into_iter()
                        .map(|e| (e.name, e.program))
                        .collect()
                } else {
                    Vec::new()
                };
                #[cfg(not(windows))]
                let editors = Vec::new();
                // An editor registered for the type is in the list already.
                #[cfg(windows)]
                let editors: Vec<(String, PathBuf)> = editors
                    .into_iter()
                    .filter(|(_, p)| !app_list.iter().any(|a| crate::util::path_eq(Path::new(&a.id), p)))
                    .collect();
                let app_icons = app_list.iter().filter_map(|a| Some((a.icon.clone(), apps::app_icon(a)?))).collect();
                // Background menu in a folder on disk: files can be created here.
                let new_files = selection.is_empty() && on_disk(&dir) && !dir_loc.is_home();
                let templates = if new_files { crate::new_file::templates() } else { Vec::new() };
                let git = ok
                    && in_git
                    && selection.len() == 1
                    && first_is_file
                    && selection.first().is_some_and(|p| crate::gitcmd::repo_root(p).is_some());
                let here = on_disk(&dir).then_some(dir).filter(|_| !dir_loc.is_home());
                #[cfg(windows)]
                let cloud_sync = ok
                    && !selection.is_empty()
                    && {
                        let roots = folderfox_win::syncroots::discover_cfapi_roots_cached();
                        selection
                            .iter()
                            .any(|p| folderfox_win::syncroots::is_path_in_sync_roots(p, &roots))
                    };
                #[cfg(not(windows))]
                let cloud_sync = false;
                menu::Spec {
                    here,
                    selection,
                    apps: app_list,
                    all_apps,
                    app_icons,
                    editors,
                    links,
                    show_hidden,
                    pack: ok,
                    archives,
                    new_files,
                    templates,
                    in_search,
                    trash: false,
                    git,
                    selection_dirs,
                    first_is_link,
                    first_is_file,
                    cloud_sync,
                }
            });
            let spec = work.await;
            let _ = this.update_in(cx, |this, window, cx| this.open_own_menu(spec, at, window, cx));
        })
        .detach();
    }

    /// Builds the menu's [`crate::commands::CommandCtx`] directly from `&self`.
    ///
    /// The menu opens inside `FilePane::update`, so going through
    /// `WeakEntity::read_with` on the already borrowed pane would panic.
    pub(crate) fn menu_command_ctx(&self, spec: &menu::Spec, cx: &App) -> crate::commands::CommandCtx {
        let loc = self.loc.clone();
        let searching = spec.in_search || self.is_search();
        let caps = crate::location::ViewCtx { loc: &loc, searching }.caps();
        let selection_count = spec.selection.len();
        let pane_local_files = self.selected_local_files(3).len();
        let virtual_items = matches!(&loc, crate::location::Location::ArchiveEntry { .. })
            || (!loc.is_on_disk() && !searching);
        let selected_local_file_count = if virtual_items {
            pane_local_files
        } else {
            let counted = spec
                .selection
                .iter()
                .filter(|p| self.is_comparable_local_file(p.as_path(), false))
                .count()
                .saturating_sub(spec.selection_dirs);
            pane_local_files.max(counted).min(selection_count)
        };
        let in_trash = self.in_trash() || spec.trash || (loc.is_trash() && !searching);
        crate::commands::CommandCtx {
            loc,
            caps,
            searching,
            selection_count,
            selected_local_file_count,
            has_local_file: selected_local_file_count > 0 || (spec.pack && spec.first_is_file),
            has_other_pane: false,
            other_loc: None,
            transfer_other_loc: None,
            other_caps: None,
            other_has_local_file: false,
            in_trash,
            ui: crate::settings::General::get(cx).ui,
            downloads_offered: crate::downloads_ui::offered(cx),
            split_count: 1,
        }
    }

    fn open_own_menu(&mut self, spec: menu::Spec, at: Point<Pixels>, window: &mut Window, cx: &mut Context<Self>) {
        self.ctx_menu = None;
        let ctx = self.menu_command_ctx(&spec, cx);
        let menu = menu::build(spec.clone(), ctx, cx.weak_entity(), self.focus_handle.clone(), window, cx);
        let sub = cx.subscribe_in(&menu, window, |this, m, _: &DismissEvent, window, cx| {
            this.ctx_menu = None;
            if !window.has_active_dialog(cx)
                && (window.focused(cx).is_none() || m.focus_handle(cx).contains_focused(window, cx))
            {
                this.focus(window, cx);
            }
            cx.notify();
        });
        menu.focus_handle(cx).focus(window, cx);
        self.ctx_menu = Some(OpenMenu { menu, spec, filter: String::new(), pos: at, _sub: sub });
        cx.notify();
    }

    pub(super) fn update_ctx_menu_filter(&mut self, next_filter: String, window: &mut Window, cx: &mut Context<Self>) {
        let Some((spec, pos)) = self.ctx_menu.as_ref().map(|m| (m.spec.clone(), m.pos)) else { return };
        let ctx = self.menu_command_ctx(&spec, cx);
        let menu = menu::build_filtered(
            spec.clone(),
            &next_filter,
            ctx,
            cx.weak_entity(),
            self.focus_handle.clone(),
            window,
            cx,
        );
        let sub = cx.subscribe_in(&menu, window, |this, m, _: &DismissEvent, window, cx| {
            this.ctx_menu = None;
            if !window.has_active_dialog(cx)
                && (window.focused(cx).is_none() || m.focus_handle(cx).contains_focused(window, cx))
            {
                this.focus(window, cx);
            }
            cx.notify();
        });
        menu.focus_handle(cx).focus(window, cx);
        self.ctx_menu = Some(OpenMenu { menu, spec, filter: next_filter, pos, _sub: sub });
        cx.notify();
    }

    pub(super) fn arm_spring_folder(&mut self, dir: PathBuf, window: &mut Window, cx: &mut Context<Self>) {
        if self.spring_target.as_ref() == Some(&dir) {
            return;
        }
        self.spring_target = Some(dir.clone());
        self.spring_hover_at = Some(Instant::now());
        self._spring_task = Some(cx.spawn_in(window, async move |this, cx| {
            cx.background_executor()
                .timer(std::time::Duration::from_millis(600))
                .await;
            let _ = this.update_in(cx, |this, window, cx| {
                if this.spring_target.as_ref() != Some(&dir) {
                    return;
                }
                // Also after a drag that ended elsewhere: a target left behind
                // would keep this folder from opening in the next drag.
                this.clear_spring();
                if cx.has_active_drag() {
                    if this.spring_back.is_none() {
                        let scroll_offset = this.list_geometry().1;
                        let selected_paths = this.selected_paths();
                        this.spring_back = Some(SpringBackState {
                            origin_dir: this.path.clone(),
                            scroll_offset,
                            selected_paths,
                        });
                    }
                    this.navigate(dir, window, cx);
                }
            });
        }));
    }

    pub(super) fn clear_spring(&mut self) {
        self.spring_target = None;
        self.spring_hover_at = None;
        self._spring_task = None;
    }

    /// Progress (0..=1) of the 600 ms dwell before `path` spring-opens.
    pub(super) fn spring_progress_for(&self, path: &Path) -> Option<f32> {
        if !self.spring_target.as_ref().is_some_and(|t| crate::util::path_eq(t, path)) {
            return None;
        }
        let started = self.spring_hover_at?;
        Some((started.elapsed().as_secs_f32() / 0.6).clamp(0.0, 1.0))
    }

    /// Ends the drag without a drop; the selection stays as it was. If the
    /// drag spring-opened a folder, returns to where it started and restores
    /// its scroll offset and selection.
    pub(super) fn cancel_drag(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        cx.stop_active_drag(window);
        clear_drag_hint(cx);
        self.clear_spring();
        self.clear_ghost_drop(cx);
        // The button is still down: its release must not count as a click.
        self.pending_collapse = None;
        if let Some(back) = self.spring_back.take() {
            let needs_load = !crate::util::path_eq(&back.origin_dir, &self.path);
            let target_gen = if needs_load {
                self.load_gen.wrapping_add(1)
            } else {
                self.load_gen
            };
            self.pending_spring_restore = Some(SpringRestore {
                dir: back.origin_dir.clone(),
                load_gen: target_gen,
                selected_paths: back.selected_paths,
                scroll_offset: back.scroll_offset,
            });
            if needs_load {
                self.load(back.origin_dir, true, cx);
                self.ensure_git_view(window, cx);
            } else {
                self.apply_pending_spring_restore(cx);
            }
        }
        cx.notify();
    }

    /// "Open with" a desktop application.
    pub(crate) fn open_with(&mut self, app: apps::DesktopApp, files: Vec<PathBuf>, window: &mut Window, cx: &mut Context<Self>) {
        if let Err(e) = apps::launch(&app, &files) {
            window.push_notification(trf("Не удалось открыть {}: {}", &[&app.name, &crate::i18n::say(&e)]), cx);
        }
    }

    /// Windows native "Open with..." dialog for a single file.
    pub(crate) fn open_with_system(&mut self, path: PathBuf, _window: &mut Window, _cx: &mut Context<Self>) {
        #[cfg(windows)]
        {
            if let Ok(mut child) = std::process::Command::new("rundll32.exe")
                .arg("shell32.dll,OpenAs_RunDLL")
                .arg(&path)
                .spawn()
            {
                std::thread::spawn(move || {
                    let _ = child.wait();
                });
            }
        }
        #[cfg(not(windows))]
        let _ = path;
    }

    /// "Open file location": the folder of a shortcut's or link's target (or
    /// of a search hit), with the item selected.
    pub(crate) fn open_location(&mut self, path: PathBuf, window: &mut Window, cx: &mut Context<Self>) {
        cx.spawn_in(window, async move |this, cx| {
            let found = cx
                .background_spawn(async move { ops::location_of(&path).filter(|(dir, _)| dir.is_dir()) })
                .await;
            let _ = this.update_in(cx, |this, window, cx| match found {
                Some((dir, name)) => {
                    this.navigate(dir, window, cx);
                    this.pending_select = Some(name);
                    this.reveal = true;
                    this.focus(window, cx);
                }
                _ => window.push_notification(tr("Объект, на который указывает ярлык, не найден"), cx),
            });
        })
        .detach();
    }

    /// Runs a shell verb (run as administrator, pin to Start) off the UI thread.
    pub(crate) fn shell_verb(&mut self, path: PathBuf, verb: &'static str, window: &mut Window, cx: &mut Context<Self>) {
        cx.spawn_in(window, async move |_, cx| {
            let res = cx.background_spawn(async move { ops::shell_verb(&path, verb) }).await;
            if let Err(e) = res {
                let _ = cx.update(|window, cx| window.push_notification(trf("Ошибка: {}", &[&crate::i18n::say(&e)]), cx));
            }
        })
        .detach();
    }

    /// Copies the paths as text, one per line, using the user's configured format.
    pub(crate) fn copy_paths(&mut self, paths: Vec<PathBuf>, window: &mut Window, cx: &mut Context<Self>) {
        let g = crate::settings::General::get(cx);
        let text = paths.iter().map(|p| g.format_copy_path(p)).collect::<Vec<_>>().join("\n");
        cx.write_to_clipboard(ClipboardItem::new_string(text));
        window.push_notification(tr("Путь скопирован"), cx);
    }

    /// Creates links to `sources` in the current folder.
    pub(crate) fn make_links(&mut self, kind: ops::LinkKind, sources: Vec<PathBuf>, window: &mut Window, cx: &mut Context<Self>) {
        let done = ops::make_links(kind, sources, self.path.clone());
        cx.spawn_in(window, async move |_, cx| {
            if let Ok(Err(e)) = done.await {
                let _ = cx.update(|window, cx| window.push_notification(crate::i18n::say(&e), cx));
            }
        })
        .detach();
    }

    /// Explorer-style type-ahead: typing letters jumps to a matching name,
    /// and repeating the same single letter cycles through matching items.
    pub(super) fn on_key_down(&mut self, ev: &KeyDownEvent, _: &mut Window, cx: &mut Context<Self>) {
        if self.inline_rename.is_some() {
            return;
        }
        let ks = &ev.keystroke;
        if ks.modifiers.control || ks.modifiers.alt || ks.modifiers.platform {
            return;
        }
        let Some(ch) = ks.key_char.as_deref() else { return };
        if ch.chars().count() != 1 || ch.chars().any(char::is_control) {
            return;
        }
        let now = Instant::now();
        if now.duration_since(self.typeahead_at) > Duration::from_millis(900) {
            self.typeahead.clear();
        }
        if ch == " " && self.typeahead.is_empty() {
            return;
        }
        self.typeahead_at = now;
        let low = ch.to_lowercase();
        // "a", "a", "a": the third press still cycles through names on "a".
        let same_char_repeat = !self.typeahead.is_empty() && low.chars().count() == 1 && self.typeahead.chars().all(|c| low.starts_with(c));
        self.typeahead.push_str(&low);

        let l = &self.listing;
        let count = l.rows.len();
        if count == 0 {
            cx.stop_propagation();
            return;
        }
        let prefix = self.typeahead.as_str();
        let matches = |row: usize, text: &str| l.entry(row).is_some_and(|e| e.starts_with(text) && !is_parent_entry(e));
        let hit = (0..count).find(|&r| matches(r, prefix)).or_else(|| {
            if same_char_repeat {
                let start = self.cursor.map(|c| (c + 1) % count).unwrap_or(0);
                (0..count)
                    .map(|off| (start + off) % count)
                    .find(|&r| matches(r, &low))
            } else {
                None
            }
        });
        self.typeahead_miss = hit.is_none();
        if let Some(r) = hit {
            self.set_cursor(r, false, cx);
        }
        // The badge shows what was typed until the prefix expires.
        self._typeahead_task = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(Duration::from_millis(950)).await;
            let _ = this.update(cx, |this, cx| {
                this.typeahead.clear();
                cx.notify();
            });
        }));
        cx.notify();
        cx.stop_propagation();
    }

    /// Shows or updates the Ghost Drop Preview when Alt-dragging files over
    /// the pane. Pure apart from spawning the off-thread byte-size estimate.
    pub(super) fn update_ghost_drop(&mut self, sources: Arc<[PathBuf]>, active: bool, cx: &mut Context<Self>) {
        if !active || !self.cached_loc_caps().has(crate::location::LocationCaps::PASTE) {
            self.clear_ghost_drop(cx);
            return;
        }
        if let Some(cur) = &self.ghost_drop
            && crate::util::path_eq(&cur.dest_dir, &self.path)
            && (Arc::ptr_eq(&cur.sources, &sources) || cur.sources.as_ref() == sources.as_ref())
        {
            return;
        }
        let Some(preview) = compute_ghost_drop(&sources, &self.path, &self.listing.entries, 5) else {
            self.clear_ghost_drop(cx);
            return;
        };
        let accepted = preview.accepted_sources.clone();
        let estimate_bytes = !accepted.is_empty()
            && accepted.len() <= 200
            && accepted
                .iter()
                .all(|p| crate::location::Location::parse(p).is_on_disk());
        self._ghost_drop_task = None;
        self.ghost_drop = Some(preview);
        cx.notify();
        if !estimate_bytes {
            return;
        }
        let dest = self.path.clone();
        let task_sources = sources;
        self._ghost_drop_task = Some(cx.spawn(async move |this, cx| {
            let total = cx
                .background_spawn(async move {
                    let mut sum = 0u64;
                    for p in &accepted {
                        if fs::archive::is_inside(p) {
                            return None;
                        }
                        let meta = std::fs::symlink_metadata(p).ok()?;
                        if !meta.is_file() {
                            // Directories / special entries have unknown recursive size: hide total rather than showing 0 B.
                            return None;
                        }
                        sum = sum.saturating_add(meta.len());
                    }
                    Some(sum)
                })
                .await;
            let Some(total) = total else { return };
            let _ = this.update(cx, |this, cx| {
                if let Some(cur) = &mut this.ghost_drop
                    && crate::util::path_eq(&cur.dest_dir, &dest)
                    && cur.sources.as_ref() == task_sources.as_ref()
                    && cur.total_bytes.is_none()
                {
                    cur.total_bytes = Some(total);
                    cx.notify();
                }
            });
        }));
    }

    /// Hides the Ghost Drop Preview and cancels its byte-size estimate.
    pub(crate) fn clear_ghost_drop(&mut self, cx: &mut Context<Self>) {
        self._ghost_drop_task = None;
        if self.ghost_drop.take().is_some() {
            cx.notify();
        }
    }

    /// Live OS Alt key state on Windows (for external OLE drops where GPUI's
    /// cached `window.modifiers()` may lag behind the real keyboard state).
    pub(super) fn os_alt_key_down() -> bool {
        dnd::os_alt_key_down()
    }
}
