//! Opening items and file operations.

use super::*;

impl FilePane {
    pub(super) fn open_row(&mut self, row: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(entry) = self.listing.entry(row).cloned() else { return };
        if is_parent_entry(&entry) {
            self.go_up(window, cx);
            return;
        }
        let target = self.entry_path(&entry);
        // A cloud file is downloaded to the cache, then opened.
        if crate::cloud_vfs::is_cloud(&target) {
            if entry.is_dir {
                self.navigate(target, window, cx);
            } else if !crate::picker::try_activate(vec![target.clone()], window, cx) {
                self.fetch_cloud(target, false, window, cx);
            }
            return;
        }
        // Archives on disk open as folders; one inside another archive does not.
        if !entry.is_dir && fs::archive::is_archive_name(&entry.name_lower) {
            self.open_looked_up(target, |p| p.is_file().then(|| p.to_path_buf()), window, cx);
            return;
        }
        // A shortcut to a folder opens inside FolderFox, like in Explorer.
        if !entry.is_dir && entry.ext == "lnk" {
            self.open_looked_up(target, |p| ops::resolve_shortcut(p).filter(|t| t.is_dir()), window, cx);
            return;
        }
        if entry.is_dir {
            #[cfg(target_os = "macos")]
            if self.loc.is_on_disk() && is_app_bundle(&target) {
                crate::ops_ui::open_reporting(target, window, cx);
                return;
            }
            self.navigate(target, window, cx);
            return;
        }
        // File-chooser window: a file is the answer, not something to open.
        if crate::picker::try_activate(vec![target.clone()], window, cx) {
            return;
        }
        crate::ops_ui::open_reporting(target, window, cx);
    }

    /// Opens a macOS `.app` bundle as a regular folder so users can inspect its
    /// contents (e.g. from the context menu).
    #[allow(dead_code)]
    pub(crate) fn browse_bundle(&mut self, path: PathBuf, window: &mut Window, cx: &mut Context<Self>) {
        self.navigate(path, window, cx);
    }

    /// Opens a `.lnk` or an archive: the folder `find` gives for it in this
    /// pane, anything else with the system. `find` runs off the window's
    /// thread: the file may lie on a share that no longer answers.
    fn open_looked_up(
        &mut self,
        link: PathBuf,
        find: fn(&Path) -> Option<PathBuf>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // Clicked again while it is looked up: do not tie up another worker.
        if !self.links_opening.insert(link.clone()) {
            return;
        }
        let (from, search) = (self.path.clone(), self.search.clone());
        let lookup = cx.background_spawn({
            let link = link.clone();
            async move { find(&link) }
        });
        cx.spawn_in(window, async move |this, cx| {
            let folder = lookup.await;
            let _ = this.update_in(cx, |this, window, cx| {
                this.links_opening.remove(&link);
                let still_here = crate::util::path_eq(&this.path, &from) && this.search == search;
                match shortcut_action(folder, still_here, crate::picker::active()) {
                    ShortcutAction::Enter(folder) => this.navigate(folder, window, cx),
                    ShortcutAction::Launch => {
                        // File-chooser window: the file is the answer.
                        if !crate::picker::try_activate(vec![link.clone()], window, cx) {
                            crate::ops_ui::open_reporting(link, window, cx);
                        }
                    }
                    ShortcutAction::Ignore => {}
                }
            });
        })
        .detach();
    }

    /// Downloads a cloud file into the cache (a job of the progress panel),
    /// then opens it, or shows it in Quick Look when `look`.
    fn fetch_cloud(&mut self, path: PathBuf, look: bool, window: &mut Window, cx: &mut Context<Self>) {
        let outcome = ops::cloud_fetch_job(path);
        cx.spawn_in(window, async move |_, cx| {
            let result = outcome.await;
            let _ = cx.update(|window, cx| match result {
                Ok(Ok(local)) if look => {
                    if let Ok(exe) = std::env::current_exe()
                        && let Ok(mut child) = std::process::Command::new(exe).arg("--look").arg(&local).spawn()
                    {
                        std::thread::spawn(move || {
                            let _ = child.wait();
                        });
                    }
                }
                Ok(Ok(local)) => {
                    crate::ops_ui::open_reporting(local, window, cx);
                }
                Ok(Err(e)) if e == tr("отменено") => {}
                Ok(Err(e)) => window.push_notification(crate::i18n::say(&e), cx),
                Err(_) => {}
            });
        })
        .detach();
    }

    pub(crate) fn on_open(&mut self, _: &Open, window: &mut Window, cx: &mut Context<Self>) {
        let selected: Vec<Entry> = self.selected_entries().into_iter().cloned().collect();
        if selected.len() <= 1 {
            // One item, or nothing selected: open the cursor row (if shown).
            if let Some(row) = self.cursor.filter(|_| self.cursor_shown || !selected.is_empty()) {
                self.open_row(row, window, cx);
            }
        } else {
            // Several: open the files with their apps, skip folders.
            let files: Vec<PathBuf> =
                selected.iter().filter(|e| !e.is_dir).map(|e| self.entry_path(e)).collect();
            if crate::picker::active() && crate::picker::try_activate(files.clone(), window, cx) {
                return;
            }
            crate::ops_ui::open_all_reporting(files, window, cx);
        }
    }

    pub(super) fn on_go_up(&mut self, _: &GoUp, window: &mut Window, cx: &mut Context<Self>) {
        if window.has_active_dialog(cx) {
            return;
        }
        self.go_up(window, cx);
    }

    pub(super) fn on_go_back(&mut self, _: &GoBack, window: &mut Window, cx: &mut Context<Self>) {
        self.go_back(window, cx);
    }

    pub(super) fn on_go_forward(&mut self, _: &GoForward, window: &mut Window, cx: &mut Context<Self>) {
        self.go_forward(window, cx);
    }

    pub(super) fn on_refresh(&mut self, _: &Refresh, _: &mut Window, cx: &mut Context<Self>) {
        self.reload(cx);
    }

    pub(super) fn on_toggle_hidden(&mut self, _: &ToggleHidden, _: &mut Window, cx: &mut Context<Self>) {
        self.toggle_hidden(cx);
    }

    pub(super) fn on_toggle_freeze_order(&mut self, _: &ToggleFreezeOrder, _: &mut Window, cx: &mut Context<Self>) {
        self.toggle_freeze_order(cx);
    }

    /// Keeps the current row order on watcher patches (freeze) or returns to
    /// the active sort order.
    pub fn toggle_freeze_order(&mut self, cx: &mut Context<Self>) {
        self.set_freeze_order(!self.freeze_order, cx);
    }

    #[cfg(test)]
    pub fn is_order_frozen(&self) -> bool {
        self.freeze_order
    }

    fn set_freeze_order(&mut self, on: bool, cx: &mut Context<Self>) {
        if self.freeze_order == on {
            return;
        }
        self.freeze_order = on;
        let keep = self.cursor_entry().map(|e| e.key());
        let fallback = self.cursor;
        if on {
            // Rewrite the entry order to the order currently on screen so the
            // frozen rebuild (which skips sorting) keeps every row in place.
            let mut entries = self.listing.entries.as_ref().clone();
            apply_frozen_order(&mut entries, &self.listing.view, &self.listing.rows);
            self.listing.entries = Arc::new(entries);
        }
        self.after_rebuild(keep, fallback, false, false, false, cx);
        cx.emit(PaneEvent::Changed);
    }

    /// Records watcher-changed names for the "changing now" badge and keeps
    /// repainting until they expire.
    pub(super) fn record_changing_now(&mut self, names: Vec<String>, cx: &mut Context<Self>) {
        if names.is_empty() {
            return;
        }
        let now = Instant::now();
        for name in names {
            note_changing_now(&mut self.changing_now, name, now);
        }
        self._changing_task = Some(cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(Duration::from_millis(200)).await;
                let keep_going = this.update(cx, |this, cx| {
                    if prune_changing_now(&mut this.changing_now, Instant::now()) {
                        cx.notify();
                    }
                    !this.changing_now.is_empty()
                });
                if !keep_going.unwrap_or(false) {
                    break;
                }
            }
        }));
        cx.notify();
    }

    pub(super) fn active_changing_now(&self) -> Vec<String> {
        active_changing_names_at(&self.changing_now, Instant::now())
    }

    fn is_read_ahead_dir(&self, path: &Path) -> bool {
        let loc = crate::location::Location::parse(path);
        loc.is_on_disk() && !fs::is_network(path) && fs::archive::split(path).is_none()
    }

    /// Debounced background pre-read of the folder under the hover or cursor.
    pub(super) fn schedule_read_ahead(&mut self, row: Option<usize>, cx: &mut Context<Self>) {
        let target = row
            .and_then(|r| self.listing.entry(r))
            .filter(|e| e.is_dir && !e.link && !is_parent_entry(e) && !self.in_trash())
            .map(|e| self.entry_path(e))
            .filter(|p| self.is_read_ahead_dir(p));
        let target = target.filter(|_| self.is_read_ahead_dir(&self.path));
        if target == self.read_ahead_target {
            return;
        }
        self.read_ahead_target = target.clone();
        self._read_ahead_task = None;
        let Some(path) = target else { return };
        if read_ahead_peek(&path) {
            return;
        }
        self._read_ahead_task = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(READ_AHEAD_DELAY).await;
            let still = this
                .update(cx, |this, _| this.read_ahead_target.as_deref() == Some(path.as_path()))
                .unwrap_or(false);
            if !still {
                return;
            }
            let read_path = path.clone();
            let entries = cx.background_spawn(async move { fs::list_dir(&read_path).ok() }).await;
            if let Some(entries) = entries {
                let _ = this.update(cx, |this, _| {
                    if this.read_ahead_target.as_deref() == Some(path.as_path()) {
                        read_ahead_put(&path, entries);
                    }
                });
            }
        }));
    }

    pub(super) fn cancel_read_ahead_for(&mut self, path: &Path) {
        if self.read_ahead_target.as_deref() == Some(path) {
            self.read_ahead_target = None;
            self._read_ahead_task = None;
        }
    }

    /// Flips the "hidden files" setting; every pane follows it (`sync_hidden`).
    pub fn toggle_hidden(&mut self, cx: &mut Context<Self>) {
        let general = crate::settings::General::get(cx);
        let next = crate::settings::General { show_hidden: !general.show_hidden, ..general };
        crate::settings::set_general(next, cx);
    }

    /// Applies the "hidden files" setting when it changed.
    pub(super) fn sync_hidden(&mut self, cx: &mut Context<Self>) {
        let general = crate::settings::General::get(cx);
        // Localized names come with the listing: read it again.
        if std::mem::replace(&mut self.localized, general.localized_names) != general.localized_names {
            self.reload(cx);
        }
        let (on, system) = (general.show_hidden, general.show_system);
        let parent_row = self.wants_parent_row(cx);
        if self.listing.show_hidden != on || self.listing.show_system != system || self.listing.parent_row != parent_row {
            let keep = self.cursor_entry().map(|e| e.key());
            self.listing.show_hidden = on;
            self.listing.show_system = system;
            self.listing.parent_row = parent_row;
            self.after_rebuild(keep, None, true, true, false, cx);
        }
    }

    pub(crate) fn on_copy(&mut self, _: &CopyFiles, window: &mut Window, cx: &mut Context<Self>) {
        self.to_clipboard(false, window, cx);
    }

    pub(crate) fn on_cut(&mut self, _: &CutFiles, window: &mut Window, cx: &mut Context<Self>) {
        self.to_clipboard(true, window, cx);
    }

    #[allow(clippy::wrong_self_convention)]
    fn to_clipboard(&mut self, cut: bool, window: &mut Window, cx: &mut Context<Self>) {
        let paths = self.selected_paths();
        // Items of the Recycle Bin have other names on disk: restore them instead.
        if paths.is_empty() || self.in_trash() {
            return;
        }
        // Explorer-style: cut files fade until pasted; a copy clears that.
        set_cut_marks(if cut { &paths } else { &[] }, cx);
        // Cloud items stay inside FolderFox; their addresses go to the system
        // clipboard as text, so a later copy elsewhere is noticed on paste.
        if paths.iter().any(|p| crate::cloud_vfs::is_cloud(p)) {
            crate::cloud_vfs::clip_set(&paths, cut);
            cx.write_to_clipboard(ClipboardItem::new_string(crate::cloud_vfs::clip_marker(&paths)));
            return;
        }
        crate::cloud_vfs::clip_clear();
        // The Linux clipboard tools can take seconds: keep them off the UI thread.
        #[cfg(not(windows))]
        cx.spawn_in(window, async move |_, cx| {
            let res = cx.background_spawn(async move { ops::clipboard_set(&paths, cut) }).await;
            if let Err(e) = res {
                let _ = cx.update(|window, cx| {
                    window.push_notification(trf("Буфер обмена: {}", &[&crate::i18n::say(&e)]), cx);
                });
            }
        })
        .detach();
        #[cfg(windows)]
        if let Err(e) = ops::clipboard_set(&paths, cut) {
            window.push_notification(trf("Буфер обмена: {}", &[&crate::i18n::say(&e)]), cx);
        }
    }

    /// Runs a file operation, reloads the listing when it ends and shows a
    /// notification: the error, or for deletes what was removed.
    ///
    /// Nothing happens for an empty selection.
    pub(super) fn run_op(
        &mut self,
        op: FileOp,
        paths: Vec<PathBuf>,
        dest: Option<PathBuf>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if paths.is_empty() {
            return;
        }
        let pane = cx.entity().downgrade();
        let (count, at) = (paths.len(), dest.clone());
        confirm_bulk(op, count, at.as_deref(), window, cx, move |window, cx| {
            let (paths, dest) = (paths.clone(), dest.clone());
            let _ = pane.update(cx, |pane, cx| pane.run_op_now(op, paths, dest, window, cx));
        });
    }

    fn run_op_now(
        &mut self,
        op: FileOp,
        paths: Vec<PathBuf>,
        dest: Option<PathBuf>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(dest) = &dest {
            read_ahead_invalidate_with_children(dest);
        }
        for p in &paths {
            if let Some(parent) = p.parent() {
                read_ahead_invalidate(parent);
            }
        }
        let label = {
            let first = paths[0].file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
            if paths.len() > 1 { format!("{first} (+{})", paths.len() - 1) } else { first }
        };
        let held = paths.clone();
        let win_id = window.window_handle().window_id().as_u64();
        let outcome = ops::run_for_window(win_id, op, paths, dest);
        cx.spawn_in(window, async move |this, cx| {
            let result = match outcome.await {
                Ok(Err(e)) if op != FileOp::Copy => Ok(Err(with_holders(e, held, cx).await)),
                other => other,
            };
            let _ = cx.update(|window, cx| {
                // Reload explicitly: the watcher may be late or absent.
                let _ = this.update(cx, |pane, cx| pane.reload(cx));
                match result {
                    Ok(Err(e)) => window.push_notification(crate::i18n::say(&e), cx),
                    Ok(Ok(())) => match op {
                        FileOp::Recycle => window.push_notification(trf("Удалено в корзину: {}", &[&label]), cx),
                        FileOp::DeletePermanently => window.push_notification(trf("Удалено: {}", &[&label]), cx),
                        _ => {}
                    },
                    Err(_) => {}
                }
            });
        })
        .detach();
    }

    pub(crate) fn on_paste(&mut self, _: &PasteFiles, window: &mut Window, cx: &mut Context<Self>) {
        let dest = self.path.clone();
        if !self.caps().has(crate::location::LocationCaps::PASTE) {
            return;
        }
        let into_archive = fs::archive::split(&dest);
        if into_archive.as_ref().is_some_and(|(arc, _)| !fs::archive::writable(arc)) {
            window.push_notification(tr("в архив этого формата добавлять нельзя: только zip и tar"), cx);
            return;
        }
        // Only files can be added to an archive, not a copied picture or text.
        let files_only = into_archive.is_some();
        // Cloud items copied in FolderFox: valid while the system clipboard
        // still holds their marker text.
        if crate::cloud_vfs::clip_active() {
            let text = cx.read_from_clipboard().and_then(|c| c.text());
            if let Some((paths, cut)) = crate::cloud_vfs::clip_take_if(text.as_deref()) {
                self.paste_paths(paths, cut, dest, window, cx);
                return;
            }
        }
        #[cfg(not(windows))]
        cx.spawn_in(window, async move |this, cx| {
            let dest_for_content = dest.clone();
            let got = cx.background_spawn(async move { ops::clipboard_get() }).await;
            if let Some((paths, cut)) = got {
                let _ = this.update_in(cx, |pane, window, cx| {
                    pane.paste_paths(paths, cut, dest, window, cx);
                });
            } else if !files_only {
                let res = cx
                    .background_spawn(async move { ops::paste_virtual_or_content(&dest_for_content) })
                    .await;
                let _ = this.update_in(cx, |pane, window, cx| pane.content_pasted(res, window, cx));
            }
        })
        .detach();
        #[cfg(windows)]
        if let Some((paths, cut)) = ops::clipboard_get() {
            self.paste_paths(paths, cut, dest, window, cx);
        } else if !files_only {
            cx.spawn_in(window, async move |this, cx| {
                let res = cx
                    .background_spawn(async move { ops::paste_virtual_or_content(&dest) })
                    .await;
                let _ = this.update_in(cx, |pane, window, cx| pane.content_pasted(res, window, cx));
            })
            .detach();
        }
    }

    /// Tells what came of pasting text, a picture or files of another program.
    fn content_pasted(
        &mut self,
        result: Result<(Vec<PathBuf>, Vec<String>), String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let (written, failed) = result.unwrap_or_else(|e| (Vec::new(), vec![e]));
        if !written.is_empty() {
            self.reload(cx);
            window.push_notification(trf("Вставлено из буфера: {}", &[&written.len()]), cx);
        }
        if let Some(first) = failed.first() {
            let more = if failed.len() > 1 { format!(" (+{})", failed.len() - 1) } else { String::new() };
            let text = trf("Не удалось вставить: {}", &[&crate::i18n::say(first)]);
            window.push_notification(format!("{text}{more}"), cx);
        }
    }

    pub(super) fn on_quick_look(&mut self, _: &QuickLook, window: &mut Window, cx: &mut Context<Self>) {
        self.clear_hover_card(cx);
        if self.selected.len() == 2 {
            let sel_files = self.selected_local_files(3);
            if sel_files.len() == 2 {
                crate::file_compare_ui::open(sel_files[0].clone(), sel_files[1].clone(), window, cx);
                return;
            }
        }
        // Prefer the active keyboard cursor; fall back to hovered row when no cursor is set.
        let target = self.cursor_item().or_else(|| {
            self.hovered_row
                .and_then(|r| self.listing.entry(r))
                .filter(|e| !is_parent_entry(e))
                .map(|e| (self.entry_path(e), e.clone()))
        });
        let Some((path, entry)) = target else {
            return;
        };
        if crate::cloud_vfs::is_cloud(&path) {
            if !entry.is_dir {
                self.fetch_cloud(path, true, window, cx);
            }
            return;
        }
        look_at(&path, window, cx);
    }

    pub(super) fn on_add_to_shelf(&mut self, _: &AddToShelf, window: &mut Window, cx: &mut Context<Self>) {
        let mut paths = self.selected_paths();
        if paths.is_empty()
            && let Some((p, _)) = self.cursor_item()
        {
            paths.push(p);
        }
        if !paths.is_empty() {
            let added = crate::shelf::add_items(paths, cx);
            window.push_notification(trf("Добавлено на Полку: {}", &[&added]), cx);
        }
    }

    pub(crate) fn on_open_tag_picker(&mut self, _: &OpenTagPicker, window: &mut Window, cx: &mut Context<Self>) {
        let mut paths = self.selected_paths();
        if paths.is_empty()
            && let Some((p, _)) = self.cursor_item()
        {
            paths.push(p);
        }
        crate::tags::open_picker(paths, window, cx);
    }

    fn rotate_selected(&mut self, cw: bool, window: &mut Window, cx: &mut Context<Self>) {
        let mut paths = self.selected_paths();
        if paths.is_empty()
            && let Some((p, _)) = self.cursor_item()
        {
            paths.push(p);
        }
        if paths.is_empty() {
            return;
        }
        // A job of the progress panel (per-image progress, cancel); the work runs on its own thread.
        let dest = paths[0].parent().map(Path::to_path_buf).unwrap_or_default();
        let ok = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let ok_job = ok.clone();
        let rx = ops::run_task_job(ops::JobKind::Rotate, ops::FileOp::Move, dest, move |job| {
            use std::sync::atomic::Ordering::Relaxed;
            job.total_files.store(paths.len() as u64, Relaxed);
            let mut last_err = None;
            for p in paths {
                if !job.proceed() {
                    break;
                }
                *job.current.lock().unwrap_or_else(|e| e.into_inner()) =
                    p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
                match crate::rotate::rotate_90(&p, cw) {
                    Ok(()) => {
                        ok_job.fetch_add(1, Relaxed);
                    }
                    Err(e) => last_err = Some(e),
                }
                job.done_files.fetch_add(1, Relaxed);
            }
            last_err.map_or(Ok(()), Err)
        });
        cx.spawn_in(window, async move |this, cx| {
            let res = rx.await;
            let ok = ok.load(std::sync::atomic::Ordering::Relaxed);
            let err = match res {
                Ok(Err(e)) => Some(e),
                _ => None,
            };
            let _ = this.update_in(cx, |pane, window, cx| {
                if ok > 0 {
                    pane.reload(cx);
                    window.push_notification(trf("Повёрнуто изображений: {}", &[&ok]), cx);
                }
                if let Some(e) = err {
                    window.push_notification(crate::i18n::say(&e), cx);
                }
            });
        })
        .detach();
    }

    /// Converts `files` per a menu `offer`.
    pub fn convert_files(&mut self, files: Vec<PathBuf>, offer: crate::convert::Offer, window: &mut Window, cx: &mut Context<Self>) {
        let cfg = crate::settings::General::get(cx).convert;
        let plan = crate::convert::Plan::of_offer(&offer, &cfg);
        self.convert_with(files, plan, None, window, cx);
    }

    /// Converts `files` per `plan` as a progress-panel job; results land in
    /// `out_dir` (None = next to each source) under a free name.
    pub fn convert_with(
        &mut self,
        files: Vec<PathBuf>,
        plan: crate::convert::Plan,
        out_dir: Option<PathBuf>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if files.is_empty() {
            return;
        }
        let cfg = crate::settings::General::get(cx).convert;
        let ffmpeg = crate::convert::ffmpeg_path(&cfg);
        if matches!(plan, crate::convert::Plan::Ffmpeg(_)) && ffmpeg.is_none() {
            window.push_notification(tr("ffmpeg не найден — укажите путь в Настройках → Конвертация"), cx);
            return;
        }
        let dest = out_dir.clone().or_else(|| files[0].parent().map(Path::to_path_buf)).unwrap_or_default();
        // (converted, failed, first error); a cancelled file is neither.
        let tally = Arc::new(std::sync::Mutex::new((0usize, 0usize, None::<String>)));
        let tally_job = tally.clone();
        let rx = ops::run_task_job(ops::JobKind::Convert, ops::FileOp::Copy, dest, move |job| {
            use std::sync::atomic::Ordering::Relaxed;
            job.total_files.store(files.len() as u64, Relaxed);
            for src in files {
                if !job.proceed() {
                    break;
                }
                let name = src.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
                *job.current.lock().unwrap_or_else(|e| e.into_inner()) = name.clone();
                let dst = match &out_dir {
                    Some(dir) => crate::convert::free_target_in(dir, &src, plan.ext()),
                    None => crate::convert::free_target(&src, plan.ext()),
                };
                crate::file_progress::set_active(&src, -1.0);
                crate::file_progress::set_active(&dst, -1.0);
                let src_for_pct = src.clone();
                let dst_for_pct = dst.clone();
                let res = match (&plan, &ffmpeg) {
                    (crate::convert::Plan::Ffmpeg(recipe), Some(ff)) => {
                        crate::convert::run_ffmpeg(ff, &src, &dst, recipe, &job.cancel, |pct| {
                            let frac = (pct as f32 / 100.0).clamp(0.0, 1.0);
                            crate::file_progress::set_active(&src_for_pct, frac);
                            crate::file_progress::set_active(&dst_for_pct, frac);
                            *job.current.lock().unwrap_or_else(|e| e.into_inner()) = format!("{name} · {pct}%");
                        })
                    }
                    (crate::convert::Plan::Ffmpeg(_), None) => Err(tr("ffmpeg не найден").to_string()),
                    (crate::convert::Plan::Craft { .. }, _) => crate::convert_craft::convert(&src, &dst, &job.cancel),
                    (crate::convert::Plan::Photo(o), _) => crate::convert_craft::convert_photo(&src, &dst, o, ffmpeg.as_deref(), &job.cancel),
                };
                let mut t = tally_job.lock().unwrap_or_else(|e| e.into_inner());
                match res {
                    Ok(()) => {
                        crate::file_progress::clear(&src);
                        crate::file_progress::mark_done(&dst);
                        t.0 += 1;
                    }
                    Err(_) if job.cancel.load(Relaxed) => {
                        crate::file_progress::clear(&src);
                        crate::file_progress::clear(&dst);
                    }
                    Err(e) => {
                        crate::file_progress::clear(&src);
                        crate::file_progress::clear(&dst);
                        t.1 += 1;
                        t.2.get_or_insert(format!("{name}: {e}"));
                    }
                }
                drop(t);
                crate::file_progress::prune_expired();
                job.done_files.fetch_add(1, Relaxed);
            }
            let t = tally_job.lock().unwrap_or_else(|e| e.into_inner());
            match &t.2 {
                Some(e) if t.0 == 0 => Err(e.clone()),
                _ => Ok(()),
            }
        });
        cx.spawn_in(window, async move |this, cx| {
            let _ = rx.await;
            let (ok, failed, first) = tally.lock().map(|t| t.clone()).unwrap_or_default();
            let _ = this.update_in(cx, |pane, window, cx| {
                if ok > 0 {
                    pane.reload(cx);
                    window.push_notification(trf("Сконвертировано файлов: {}", &[&ok]), cx);
                }
                if failed > 0 {
                    let why = first.unwrap_or_default();
                    window.push_notification(trf("Не удалось сконвертировать: {} — {}", &[&failed, &why]), cx);
                }
            });
        })
        .detach();
    }

    pub(super) fn on_rotate_cw(&mut self, _: &RotateImageCw, window: &mut Window, cx: &mut Context<Self>) {
        self.rotate_selected(true, window, cx);
    }

    pub(super) fn on_rotate_ccw(&mut self, _: &RotateImageCcw, window: &mut Window, cx: &mut Context<Self>) {
        self.rotate_selected(false, window, cx);
    }

    fn paste_paths(&mut self, paths: Vec<PathBuf>, cut: bool, dest: PathBuf, window: &mut Window, cx: &mut Context<Self>) {
        let op = if cut { FileOp::Move } else { FileOp::Copy };
        let dest_loc = if crate::util::path_eq(&self.path, &dest) {
            self.loc.clone()
        } else {
            crate::location::Location::parse(&dest)
        };
        if let Err(refusal) = crate::location::transfer_plan(
            Some(op),
            &paths,
            &dest,
            &dest_loc,
            crate::location::TransferMods::default(),
            false,
        ) {
            // Keep cut marks and clipboard intact when pasting into an invalid target.
            if !matches!(refusal, crate::location::TransferRefusal::EmptySources) {
                window.push_notification(refusal.message(&dest_loc), cx);
            }
            return;
        }
        set_cut_marks(&[], cx);
        if cut {
            // The cut is consumed: a later copy by another app must not become a move.
            ops::clipboard_forget();
        }
        self.run_op(op, paths, Some(dest), window, cx);
    }


    pub fn selection_count(&self) -> usize {
        self.sel_stats.0
    }

    pub fn is_empty(&self) -> bool {
        self.listing.entries.is_empty()
    }

    pub fn in_trash(&self) -> bool {
        self.loc.is_trash() && self.search.is_none()
    }

    /// Whether the synthetic ".." row belongs in this pane: enabled in
    /// settings, not while showing search results, Home or the Recycle Bin,
    /// and only where there is a parent folder.
    pub(super) fn wants_parent_row(&self, cx: &App) -> bool {
        crate::settings::General::get(cx).show_parent_row
            && self.search.is_none()
            && !self.loc.is_home()
            && !self.loc.is_trash()
            && fs::parent_of(&self.path).is_some()
    }


    /// "Свойства": the selection, or the open folder when nothing is selected.
    pub(crate) fn on_show_properties(&mut self, _: &ShowProperties, window: &mut Window, cx: &mut Context<Self>) {
        let mut paths = self.selected_paths();
        if paths.is_empty() {
            paths.push(self.path.clone());
        }
        if !paths.iter().all(|p| on_disk(p)) {
            window.push_notification(tr("Свойства есть только у файлов на диске"), cx);
            return;
        }
        crate::props::open(paths, window, cx);
    }
}
