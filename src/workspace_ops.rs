//! Drives, pane reloads, undo / redo, duplicate search and pane comparison.

use super::*;

impl Workspace {
    /// Drives, devices and unmounted removable devices; blocks, so call it
    /// off the UI thread.
    fn load_drives() -> (Vec<fs::DriveInfo>, Vec<fs::DriveInfo>) {
        let (mut drives, idle): (Vec<_>, Vec<_>) = fs::all_drives().into_iter().partition(|d| d.mounted);
        // Phones and cameras (MTP) from "This PC".
        drives.extend(fs::devices().into_iter().map(|(path, label)| fs::DriveInfo {
            kind: fs::DriveKind::Device,
            path,
            label,
            space: None,
            device: None,
            disk: None,
            mounted: true,
        }));
        (drives, idle)
    }

    /// Stores the loaded drives; true when something changed.
    fn apply_drives(&mut self, drives: Vec<fs::DriveInfo>, idle: Vec<fs::DriveInfo>) -> bool {
        let changed = self.drives != drives || self.idle_drives != idle;
        if changed {
            self.drives = drives;
            self.idle_drives = idle;
        }
        changed
    }

    /// True when a visible pane shows the start page.
    fn home_visible(&self, cx: &App) -> bool {
        let mut panes: Vec<&Entity<FilePane>> = Vec::new();
        if let Some(tab) = self.tabs.get(self.active) {
            panes.extend(tab.layout.all_panes());
        }
        if self.per_pane {
            for side in 0..2 {
                panes.extend(self.side_tabs[side].get(self.side_active[side]));
            }
        }
        panes.iter().any(|p| p.read(cx).location().is_home())
    }

    /// Refreshes drive labels and free space in the background; drives also
    /// appear and disappear (USB sticks), so the start page polls faster.
    pub(super) fn watch_drives(&mut self, cx: &mut Context<Self>) {
        cx.spawn(async move |this, cx| {
            loop {
                let (drives, idle) = cx.background_spawn(async move { Self::load_drives() }).await;
                let updated = this.update(cx, |this, cx| {
                    if this.apply_drives(drives, idle) {
                        cx.notify();
                    }
                    cfg!(not(windows)) && this.home_visible(cx)
                });
                let Ok(fast) = updated else { break };
                let wait = if fast { 2 } else { 10 };
                cx.background_executor().timer(std::time::Duration::from_secs(wait)).await;
            }
        })
        .detach();
    }

    /// One-off drive refresh after a mount or eject.
    pub(super) fn reload_drives(&mut self, cx: &mut Context<Self>) {
        cx.spawn(async move |this, cx| {
            let (drives, idle) = cx.background_spawn(async move { Self::load_drives() }).await;
            let _ = this.update(cx, |this, cx| {
                if this.apply_drives(drives, idle) {
                    cx.notify();
                }
            });
        })
        .detach();
    }

    /// Mounts an unplugged-but-unmounted device and opens it in `pane`.
    pub(super) fn mount_idle(&mut self, dev: String, pane: Entity<FilePane>, window: &mut Window, cx: &mut Context<Self>) {
        cx.spawn_in(window, async move |this, cx| {
            let result = cx.background_spawn(async move { fs::mount_device(&dev) }).await;
            let _ = this.update_in(cx, |this, window, cx| {
                match result {
                    Ok(path) => pane.update(cx, |p, cx| p.navigate(path, window, cx)),
                    Err(e) => window.push_notification(trf("Не удалось подключить: {}", &[&crate::i18n::say(&e)]), cx),
                }
                this.reload_drives(cx);
            });
        })
        .detach();
    }

    /// Unmounts a removable drive and powers it off; panes inside it go to
    /// the start page first.
    pub(super) fn eject_removable(&mut self, drive: fs::DriveInfo, window: &mut Window, cx: &mut Context<Self>) {
        let Some(dev) = drive.device.clone() else { return };
        // Panes inside the drive keep it busy, so they must leave first; a
        // failed eject then says so (they stay on the start page).
        let mut moved = false;
        for pane in self.all_panes() {
            if pane.read(cx).path.starts_with(&drive.path) {
                moved = true;
                pane.update(cx, |p, cx| p.navigate(PathBuf::from(fs::HOME), window, cx));
            }
        }
        let disk = drive.disk;
        cx.spawn_in(window, async move |this, cx| {
            let result = cx.background_spawn(async move { fs::eject_device(&dev, disk.as_deref()) }).await;
            let _ = this.update_in(cx, |this, window, cx| {
                match result {
                    Ok(true) => window.push_notification(tr("Можно извлечь"), cx),
                    Ok(false) => window.push_notification(tr("Отключено, но питание не снято"), cx),
                    Err(e) => {
                        let mut msg = trf("Не удалось извлечь: {}", &[&crate::i18n::say(&e)]);
                        if moved {
                            msg.push_str(&format!(" ({})", tr("панели переведены на главную")));
                        }
                        window.push_notification(msg, cx)
                    }
                }
                this.reload_drives(cx);
            });
        })
        .detach();
    }

    /// Reloads all cloud panes whose specific account revision advanced,
    /// updating `seen_accounts` only after every pane of that account is reloaded.
    pub(super) fn reload_cloud_panes(&self, seen_accounts: &mut HashMap<String, u64>, cx: &mut Context<Self>) {
        let mut updated: HashMap<String, u64> = HashMap::new();
        for p in self.all_panes() {
            let path = p.read(cx).path.clone();
            if let Some((account, _)) = crate::cloud_vfs::parse(&path) {
                let canon = crate::cloud_vfs::canonical(&account);
                let rev = crate::cloud_vfs::dirty_revision_for(&canon);
                let prev = seen_accounts.get(&canon).copied().unwrap_or(0);
                if rev != prev {
                    updated.insert(canon, rev);
                    p.update(cx, |pane, cx| pane.reload(cx));
                }
            } else if crate::cloud_vfs::is_cloud(&path) {
                p.update(cx, |pane, cx| pane.reload(cx));
            }
        }
        seen_accounts.extend(updated);
    }

    fn reload_affected_panes(&self, dirs: &[PathBuf], cx: &mut Context<Self>) {
        crate::tags::apply_pending(cx);
        for p in self.all_panes() {
            let cur = p.read(cx).path.clone();
            if dirs.is_empty() || dirs.iter().any(|d| crate::util::path_eq(&cur, d)) {
                p.update(cx, |pane, cx| pane.reload(cx));
            }
        }
    }

    /// Reloads panes showing `path`, or the folder holding `path` when it is a file.
    pub(super) fn reload_panes_for(&mut self, path: &Path, cx: &mut Context<Self>) {
        let parent = if crate::cloud_vfs::is_cloud(path) {
            crate::cloud_vfs::parent(path)
        } else {
            path.parent()
                .filter(|p| !p.as_os_str().is_empty())
                .map(Path::to_path_buf)
        };
        for p in self.all_panes() {
            let cur = p.read(cx).path.clone();
            let matches = crate::util::path_eq(&cur, path)
                || parent.as_ref().is_some_and(|par| crate::util::path_eq(&cur, par));
            if matches {
                p.update(cx, |pane, cx| pane.reload(cx));
            }
        }
    }

    /// Every live pane, also in hidden tabs, split trees and per-side tabs.
    pub(super) fn all_panes(&self) -> Vec<Entity<FilePane>> {
        let mut panes: Vec<Entity<FilePane>> = Vec::new();
        let mut seen: HashSet<EntityId> = HashSet::new();
        let mut push = |p: Entity<FilePane>| {
            if seen.insert(p.entity_id()) {
                panes.push(p);
            }
        };
        for t in &self.tabs {
            for p in t.layout.all_panes() {
                push(p.clone());
            }
        }
        for side in &self.side_tabs {
            for p in side {
                push(p.clone());
            }
        }
        panes
    }

    /// Reads again every pane that shows something a finished operation changed.
    pub(super) fn reload_touched_panes(&self, done: &[std::sync::Arc<ops::Touched>], cx: &mut Context<Self>) {
        self.tell_disk_views(done.iter().flat_map(|t| t.folders()), cx);
        for p in self.all_panes() {
            let (cur, bin) = {
                let pr = p.read(cx);
                (pr.path.clone(), pr.location().is_trash())
            };
            // Clouds have their own monotonic revision (`cloud_vfs::dirty_revision`).
            // The Recycle Bin has no watcher: any operation may have filled it.
            if !crate::cloud_vfs::is_cloud(&cur) && (bin || done.iter().any(|t| t.affects(&cur))) {
                p.update(cx, |pane, cx| pane.reload(cx));
            }
        }
    }

    /// The open disk analyzers look at these folders again.
    fn tell_disk_views<'a>(&self, dirs: impl Iterator<Item = &'a PathBuf> + Clone, cx: &mut Context<Self>) {
        for p in self.all_panes() {
            if let Some(view) = p.read(cx).disk_view().cloned() {
                view.update(cx, |v, cx| v.changed(dirs.clone(), cx));
            }
        }
    }

    pub(super) fn on_undo(&mut self, _: &Undo, window: &mut Window, cx: &mut Context<Self>) {
        // Enqueue synchronously on the UI thread to preserve exact keypress FIFO order,
        // scoped to this window so Ctrl+Z never silently undoes another window's ops.
        let win_id = window.window_handle().window_id().as_u64();
        let rx = crate::history::dispatch_undo_for_window(win_id);
        cx.spawn_in(window, async move |this, cx| {
            let res = cx
                .background_spawn(async move {
                    rx.recv().unwrap_or_else(|_| Err(tr("Очередь отмены недоступна").to_string()))
                })
                .await;
            let _ = this.update_in(cx, |this, window, cx| match res {
                Ok(done) => {
                    this.reload_affected_panes(&done.affected_dirs, cx);
                    this.tell_disk_views(done.affected_dirs.iter(), cx);
                    window.push_notification(done.message, cx);
                }
                Err(e) => window.push_notification(crate::i18n::say(&e), cx),
            });
        })
        .detach();
    }

    pub(super) fn on_redo(&mut self, _: &Redo, window: &mut Window, cx: &mut Context<Self>) {
        let win_id = window.window_handle().window_id().as_u64();
        let rx = crate::history::dispatch_redo_for_window(win_id);
        cx.spawn_in(window, async move |this, cx| {
            let res = cx
                .background_spawn(async move {
                    rx.recv().unwrap_or_else(|_| Err(tr("Очередь отмены недоступна").to_string()))
                })
                .await;
            let _ = this.update_in(cx, |this, window, cx| match res {
                Ok(done) => {
                    this.reload_affected_panes(&done.affected_dirs, cx);
                    this.tell_disk_views(done.affected_dirs.iter(), cx);
                    window.push_notification(done.message, cx);
                }
                Err(e) => window.push_notification(crate::i18n::say(&e), cx),
            });
        })
        .detach();
    }

    pub(super) fn on_find_duplicates(&mut self, _: &FindDuplicates, window: &mut Window, cx: &mut Context<Self>) {
        let (dir, can_walk) = {
            let pane = self.pane().read(cx);
            (pane.path.clone(), pane.caps().has(crate::location::LocationCaps::WALK))
        };
        if !can_walk {
            window.push_notification(tr("Поиск дубликатов работает только в обычных папках"), cx);
            return;
        }
        let ws_rev = cx.entity().downgrade();
        let ws_chg = cx.entity().downgrade();
        let ws_open = cx.entity().downgrade();
        cx.spawn_in(window, async move |_, cx| {
            let dir_check = dir.clone();
            let ok = cx
                .background_executor()
                .spawn(async move { fs::archive::split(&dir_check).is_none() && dir_check.is_dir() })
                .await;
            let _ = cx.update(|window, cx| {
                if !ok {
                    window.push_notification(tr("Поиск дубликатов работает только в обычных папках"), cx);
                    return;
                }
                type RevealFn = Rc<dyn Fn(PathBuf, &mut Window, &mut App)>;
                type ChangedFn = Rc<dyn Fn(&mut Window, &mut App)>;
                let reveal: RevealFn = Rc::new(move |file, window, cx| {
                    let parent = fs::parent_of(&file);
                    let name = file.file_name().map(|n| n.to_string_lossy().into_owned());
                    if let Some(parent) = parent {
                        let _ = ws_rev.update(cx, |ws, cx| {
                            ws.close_tool(window, cx);
                            let pane = ws.pane().clone();
                            pane.update(cx, |p, cx| {
                                p.navigate(parent, window, cx);
                                if let Some(name) = name {
                                    p.select_name(name);
                                }
                            });
                        });
                    }
                });
                let on_changed: ChangedFn = Rc::new(move |_, cx| {
                    let _ = ws_chg.update(cx, |ws, cx| ws.reload_affected_panes(&[], cx));
                });
                let view = crate::dupes::open_view(dir.clone(), reveal, on_changed, cx);
                let _ = ws_open.update(cx, |ws, cx| {
                    ws.open_tool(crate::workspace_tools::EmbeddedTool::Dupes { dir, view }, window, cx);
                });
            });
        })
        .detach();
    }

    /// Marks entries that differ between the active and the other pane and
    /// selects in each what the other lacks or has older (F5 then copies them
    /// across).
    pub(super) fn on_compare(&mut self, _: &ComparePanes, window: &mut Window, cx: &mut Context<Self>) {
        let tab = &self.tabs[self.active];
        let Some(right) = tab.right.clone() else {
            window.push_notification(tr("Сравнение работает в двух панелях (Ctrl+\\)"), cx);
            return;
        };
        let left = tab.left.clone();
        let compatible = left.read(cx).caps().has(crate::location::LocationCaps::COMPARE_TARGET)
            && right.read(cx).caps().has(crate::location::LocationCaps::COMPARE_TARGET);
        if !compatible {
            window.push_notification(tr("Сравнение работает только для папок и списков файлов"), cx);
            return;
        }
        if crate::util::path_eq(&left.read(cx).path, &right.read(cx).path) {
            window.push_notification(tr("В обеих панелях открыта одна папка"), cx);
            return;
        }
        let snap = |p: &Entity<FilePane>, cx: &App| -> Vec<CompareEntry> {
            p.read(cx)
                .visible_entries()
                .into_iter()
                .map(|e| CompareEntry {
                    entry_key: e.key(),
                    name: e.name.clone(),
                    is_dir: e.is_dir,
                    size: e.size,
                    modified: e.modified,
                })
                .collect()
        };
        let res = compare_pane_entries(&snap(&left, cx), &snap(&right, cx));
        let has_diffs = res.only_left + res.only_right + res.differing_pairs > 0;
        left.update(cx, |p, cx| p.set_marks(res.left_marks, cx));
        right.update(cx, |p, cx| p.set_marks(res.right_marks, cx));
        window.push_notification(
            if !has_diffs {
                tr("По размеру и дате отличий на этом уровне нет (вложенные папки и содержимое не проверялись)").to_string()
            } else {
                trf(
                    "Слева: {}, справа: {}, отличаются: {}. Выделено для копирования (F5)",
                    &[&res.only_left, &res.only_right, &res.differing_pairs],
                )
            },
            cx,
        );
    }
}

pub(super) struct CompareEntry {
    pub(super) entry_key: String,
    pub(super) name: String,
    pub(super) is_dir: bool,
    pub(super) size: u64,
    pub(super) modified: Option<std::time::SystemTime>,
}

pub(super) struct ComparePanesResult {
    pub(super) left_marks: HashMap<String, crate::pane::Mark>,
    pub(super) right_marks: HashMap<String, crate::pane::Mark>,
    pub(super) only_left: usize,
    pub(super) only_right: usize,
    pub(super) differing_pairs: usize,
}

pub(super) fn compare_pane_entries(left: &[CompareEntry], right: &[CompareEntry]) -> ComparePanesResult {
    use crate::pane::Mark;
    let to_map = |list: &[CompareEntry]| -> HashMap<String, (bool, u64, Option<std::time::SystemTime>)> {
        list.iter()
            .map(|e| (crate::util::name_key(&e.name), (e.is_dir, e.size, e.modified)))
            .collect()
    };
    let (lmap, rmap) = (to_map(left), to_map(right));
    let mut only_left = 0usize;
    let mut only_right = 0usize;
    let mut differing_keys = std::collections::HashSet::new();

    let mut build_marks = |list: &[CompareEntry],
                           other: &HashMap<String, (bool, u64, Option<std::time::SystemTime>)>,
                           only_counter: &mut usize| {
        let mut out = HashMap::new();
        for e in list {
            let key = crate::util::name_key(&e.name);
            let mark = match other.get(&key) {
                None => {
                    *only_counter += 1;
                    Some(Mark::Only)
                }
                Some(&(other_dir, osize, omod)) => {
                    if e.is_dir && other_dir {
                        None
                    } else if e.is_dir != other_dir {
                        // File on one side, folder with the same name on the other.
                        differing_keys.insert(key);
                        Some(Mark::Differs)
                    } else {
                        // Two seconds of slack: FAT and network shares round times.
                        let newer = match (e.modified, omod) {
                            (Some(m), Some(o)) => m.duration_since(o).map(|d| d.as_secs() > 2).unwrap_or(false),
                            _ => false,
                        };
                        let older = match (e.modified, omod) {
                            (Some(m), Some(o)) => o.duration_since(m).map(|d| d.as_secs() > 2).unwrap_or(false),
                            _ => false,
                        };
                        let m = if newer {
                            Some(Mark::Newer)
                        } else if older {
                            Some(Mark::Older)
                        } else if e.size != osize {
                            Some(Mark::Differs)
                        } else {
                            None
                        };
                        if m.is_some() {
                            differing_keys.insert(key);
                        }
                        m
                    }
                }
            };
            if let Some(m) = mark {
                out.insert(e.entry_key.clone(), m);
            }
        }
        out
    };

    let left_marks = build_marks(left, &rmap, &mut only_left);
    let right_marks = build_marks(right, &lmap, &mut only_right);
    ComparePanesResult {
        left_marks,
        right_marks,
        only_left,
        only_right,
        differing_pairs: differing_keys.len(),
    }
}
