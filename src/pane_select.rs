//! Cursor and selection.

use super::*;

impl FilePane {
    pub(super) fn cursor_entry(&self) -> Option<&Entry> {
        self.cursor.and_then(|r| self.listing.entry(r))
    }

    pub(super) fn is_selected(&self, row: usize) -> bool {
        self.listing.entry(row).is_some_and(|e| self.selected.contains(e.key_ref().as_ref()))
    }

    /// Selected entries in display order. Costs the size of the selection,
    /// not of the folder: it runs on every frame (status bar, drag payload).
    pub(crate) fn selected_entries(&self) -> Vec<&Entry> {
        let l = &self.listing;
        let mut rows: Vec<usize> = self.selected.iter().filter_map(|k| l.row_index.get(k).copied()).collect();
        rows.sort_unstable();
        rows.into_iter().filter_map(|r| l.entry(r)).filter(|e| !is_parent_entry(e)).collect()
    }

    pub fn selected_paths(&self) -> Vec<PathBuf> {
        // Never expose the synthetic ".." parent row as a file target: it is
        // not a real item and must not reach copy, move, delete or drag-out.
        self.selected_entries()
            .into_iter()
            .filter(|e| !is_parent_entry(e))
            .map(|e| self.entry_path(e))
            .collect()
    }

    /// A comparable local file: not a directory, a plain on-disk location
    /// (not Cloud, Trash, GVfs, Shell, Recent, downloads/pages or an archive entry).
    pub(crate) fn is_comparable_local_file(&self, path: &Path, is_dir: bool) -> bool {
        !is_dir
            && !matches!(self.loc, crate::location::Location::ArchiveEntry { .. })
            && crate::location::Location::parse(path).is_on_disk()
    }

    /// Up to `max` selected non-directory local paths (purely from cached
    /// listing entries, zero filesystem syscalls on the UI thread).
    pub fn selected_local_files(&self, max: usize) -> Vec<PathBuf> {
        // A zero limit historically returns all comparable files.
        let limit = if max == 0 { usize::MAX } else { max };
        let local_path = |e: &Entry| {
            if e.is_dir || is_parent_entry(e) {
                return None;
            }
            let path = self.entry_path(e);
            self.is_comparable_local_file(&path, e.is_dir).then_some(path)
        };

        // Probe a bounded prefix for small UI queries so dense selections
        // (even with many folders sorted at the top) avoid sorting 1M rows.
        let listing = &self.listing;
        let selected = self.selected.len();
        if limit <= 64 && selected >= 32 && selected >= listing.rows.len() / 16 {
            let max_scan = listing.rows.len().min(4096.max(limit * 32));
            let mut paths = Vec::with_capacity(limit);
            let mut row = 0;
            while row < max_scan && paths.len() < limit {
                if let Some(e) = listing.entry(row)
                    && !e.is_dir
                    && !is_parent_entry(e)
                {
                    let key = e.key_ref();
                    if self.selected.contains(key.as_ref())
                        && listing.row_index.get(key.as_ref()) == Some(&row)
                        && let Some(path) = local_path(e)
                    {
                        paths.push(path);
                    }
                }
                row += 1;
            }
            if paths.len() == limit || row == listing.rows.len() {
                return paths;
            }
        }
        // Resolve entries lazily so sparse queries only touch the rows they need.
        let mut rows: Vec<_> = self.selected.iter().filter_map(|k| listing.row_index.get(k).copied()).collect();
        rows.sort_unstable();
        rows.into_iter().filter_map(|row| listing.entry(row)).filter_map(local_path).take(limit).collect()
    }

    /// Cached `Arc<[PathBuf]>` for per-frame drag handlers — avoids O(K log K)
    /// sorting and K heap allocations on every repaint when thousands of items are selected.
    pub(crate) fn selected_paths_arc(&mut self) -> Arc<[PathBuf]> {
        if let Some(cached) = &self.sel_paths_cache {
            return cached.clone();
        }
        let arc: Arc<[PathBuf]> = Arc::from(self.selected_paths());
        self.sel_paths_cache = Some(arc.clone());
        arc
    }

    /// Moves the cursor to `row`. With `extend`, selects the range from the
    /// anchor (Shift); otherwise selects only that row.
    pub(super) fn set_cursor(&mut self, row: usize, extend: bool, cx: &mut Context<Self>) {
        let count = self.listing.rows.len();
        if count == 0 {
            return;
        }
        self.cursor_shown = true;
        let row = row.min(count - 1);
        if extend {
            let anchor = *self.anchor.get_or_insert(self.cursor.unwrap_or(row));
            let (a, b) = if anchor <= row { (anchor, row) } else { (row, anchor) };
            let rows = if self.in_timeline() { self.timeline_between(a, b) } else { (a..=b).collect() };
            self.selected = rows
                .into_iter()
                .filter_map(|r| self.listing.entry(r))
                .filter(|e| !is_parent_entry(e))
                .map(|e| e.key())
                .collect();
        } else {
            self.remember_selection_before_collapse();
            self.anchor = Some(row);
            self.selected.clear();
            if let Some(e) = self.listing.entry(row)
                && !is_parent_entry(e)
            {
                self.selected.insert(e.key());
            }
        }
        self.cursor = Some(row);
        self.refresh_sel_stats();
        self.reveal_row(row, cx);
        self.schedule_read_ahead(Some(row), cx);
        cx.emit(PaneEvent::SelectionChanged);
        cx.notify();
    }

    /// Scrolls just enough to show `row`.
    pub(super) fn reveal_row(&mut self, row: usize, cx: &mut Context<Self>) {
        if self.in_timeline() {
            self.timeline_reveal(row, cx);
            return;
        }
        self.ensure_grid_lines();
        let line = self.line_of(row);
        self.scroll.scroll_to_item(line, ScrollStrategy::Nearest);
    }

    fn move_cursor(&mut self, m: Move, extend: bool, cx: &mut Context<Self>) {
        let count = self.listing.rows.len();
        if count == 0 {
            return;
        }
        // The first key after opening a folder picks the hidden cursor row.
        if !self.cursor_shown && self.selected.is_empty() {
            self.set_cursor(self.cursor.unwrap_or(0), extend, cx);
            return;
        }
        if self.in_timeline() {
            self.set_cursor(self.timeline_target(m, self.cursor), extend, cx);
            return;
        }
        let level = self.level();
        // In grid views up/down move a line of cells, left/right one cell.
        let step = if level.kind == ViewKind::Details { 1 } else { self.cols.max(1) };
        let page = {
            let height = self.scroll.0.borrow().base_handle.bounds().size.height;
            let line_h = px(self.row_height());
            ((height / line_h) as usize).saturating_sub(1).max(1) * step
        };
        let target = match (m, self.cursor) {
            (Move::First, _) => 0,
            (Move::Last, _) => count - 1,
            (_, None) => 0,
            (Move::Prev, Some(c)) => c.saturating_sub(step),
            (Move::Next, Some(c)) => (c + step).min(count - 1),
            (Move::Left, Some(c)) if step > 1 => c.saturating_sub(1),
            (Move::Right, Some(c)) if step > 1 => c + 1,
            (Move::Left | Move::Right, Some(c)) => c,
            (Move::PageUp, Some(c)) => c.saturating_sub(page),
            (Move::PageDown, Some(c)) => c + page,
        };
        self.set_cursor(target, extend, cx);
    }

    pub(super) fn on_select_prev(&mut self, _: &SelectPrev, _: &mut Window, cx: &mut Context<Self>) {
        self.move_cursor(Move::Prev, false, cx);
    }
    pub(super) fn on_select_next(&mut self, _: &SelectNext, _: &mut Window, cx: &mut Context<Self>) {
        self.move_cursor(Move::Next, false, cx);
    }
    pub(super) fn on_select_first(&mut self, _: &SelectFirst, _: &mut Window, cx: &mut Context<Self>) {
        self.move_cursor(Move::First, false, cx);
    }
    pub(super) fn on_select_last(&mut self, _: &SelectLast, _: &mut Window, cx: &mut Context<Self>) {
        self.move_cursor(Move::Last, false, cx);
    }
    pub(super) fn on_select_page_up(&mut self, _: &SelectPageUp, _: &mut Window, cx: &mut Context<Self>) {
        self.move_cursor(Move::PageUp, false, cx);
    }
    pub(super) fn on_select_page_down(&mut self, _: &SelectPageDown, _: &mut Window, cx: &mut Context<Self>) {
        self.move_cursor(Move::PageDown, false, cx);
    }
    pub(super) fn on_extend_prev(&mut self, _: &ExtendPrev, _: &mut Window, cx: &mut Context<Self>) {
        self.move_cursor(Move::Prev, true, cx);
    }
    pub(super) fn on_extend_next(&mut self, _: &ExtendNext, _: &mut Window, cx: &mut Context<Self>) {
        self.move_cursor(Move::Next, true, cx);
    }
    pub(super) fn on_extend_first(&mut self, _: &ExtendFirst, _: &mut Window, cx: &mut Context<Self>) {
        self.move_cursor(Move::First, true, cx);
    }
    pub(super) fn on_extend_last(&mut self, _: &ExtendLast, _: &mut Window, cx: &mut Context<Self>) {
        self.move_cursor(Move::Last, true, cx);
    }
    pub(super) fn on_extend_page_up(&mut self, _: &ExtendPageUp, _: &mut Window, cx: &mut Context<Self>) {
        self.move_cursor(Move::PageUp, true, cx);
    }
    pub(super) fn on_extend_page_down(&mut self, _: &ExtendPageDown, _: &mut Window, cx: &mut Context<Self>) {
        self.move_cursor(Move::PageDown, true, cx);
    }

    pub(super) fn on_select_left(&mut self, _: &SelectLeft, _: &mut Window, cx: &mut Context<Self>) {
        self.move_cursor(Move::Left, false, cx);
    }
    pub(super) fn on_select_right(&mut self, _: &SelectRight, _: &mut Window, cx: &mut Context<Self>) {
        self.move_cursor(Move::Right, false, cx);
    }
    pub(super) fn on_extend_left(&mut self, _: &ExtendLeft, _: &mut Window, cx: &mut Context<Self>) {
        self.move_cursor(Move::Left, true, cx);
    }
    pub(super) fn on_extend_right(&mut self, _: &ExtendRight, _: &mut Window, cx: &mut Context<Self>) {
        self.move_cursor(Move::Right, true, cx);
    }

    pub(super) fn on_select_all(&mut self, _: &SelectAll, _: &mut Window, cx: &mut Context<Self>) {
        let mut next = HashSet::with_capacity(self.listing.rows.len());
        let mut count = 0usize;
        let mut bytes = 0u64;
        let mut first: Option<(String, bool, u64)> = None;
        for &i in &self.listing.rows {
            if let Some(e) = self.listing.view.get(i)
                && !is_parent_entry(e)
            {
                if next.insert(e.key()) {
                    count += 1;
                    if !e.is_dir {
                        bytes = bytes.saturating_add(e.size);
                    }
                    if count == 1 {
                        first = Some((e.name.clone(), e.is_dir, e.size));
                    } else {
                        first = None;
                    }
                }
            }
        }
        self.selected = next;
        self.sel_rev = self.sel_rev.wrapping_add(1);
        self.sel_stats = (count, bytes, first);
        self.sel_paths_cache = None;
        if count >= 2 {
            self.last_dropped_selection = None;
        }
        cx.emit(PaneEvent::Changed);
        cx.notify();
    }

    pub(super) fn on_invert_selection(&mut self, _: &InvertSelection, _: &mut Window, cx: &mut Context<Self>) {
        let prev = std::mem::take(&mut self.selected);
        let mut next = HashSet::with_capacity(self.listing.rows.len().saturating_sub(prev.len()));
        for &i in &self.listing.rows {
            if let Some(e) = self.listing.view.get(i)
                && !is_parent_entry(e)
            {
                let k = e.key();
                if !prev.contains(&k) {
                    next.insert(k);
                }
            }
        }
        self.selected = next;
        self.refresh_sel_stats();
        cx.emit(PaneEvent::Changed);
        cx.notify();
    }

    pub(super) fn on_select_same_ext(&mut self, _: &SelectSameExt, _: &mut Window, cx: &mut Context<Self>) {
        let anchor = self
            .cursor
            .and_then(|r| self.listing.entry(r))
            .or_else(|| self.selected_entries().into_iter().next());
        let Some(anchor) = anchor else { return };
        if is_parent_entry(anchor) {
            return;
        }
        let want_dir = anchor.is_dir;
        let want_ext = anchor.ext.to_lowercase();
        self.selected = self
            .listing
            .rows
            .iter()
            .filter_map(|&i| self.listing.view.get(i))
            .filter(|e| !is_parent_entry(e))
            .filter(|e| {
                if want_dir {
                    e.is_dir
                } else {
                    !e.is_dir && e.ext.to_lowercase() == want_ext
                }
            })
            .map(|e| e.key())
            .collect();
        self.refresh_sel_stats();
        cx.emit(PaneEvent::Changed);
        cx.notify();
    }

    pub(super) fn on_copy_names(&mut self, _: &CopyNames, window: &mut Window, cx: &mut Context<Self>) {
        let names: Vec<String> = self.selected_entries().into_iter().map(|e| e.name.clone()).collect();
        if names.is_empty() {
            return;
        }
        let multi = names.len() > 1;
        cx.write_to_clipboard(ClipboardItem::new_string(names.join("\n")));
        window.push_notification(if multi { tr("Имена скопированы") } else { tr("Имя скопировано") }, cx);
    }

    pub(super) fn on_clear_selection(&mut self, _: &ClearSelection, window: &mut Window, cx: &mut Context<Self>) {
        self.clear_ghost_drop(cx);
        if self.inline_rename.is_some() {
            self.cancel_inline_rename(window, cx);
            return;
        }
        // Escape during a drag only cancels the drag.
        if cx.has_active_drag() {
            self.cancel_drag(window, cx);
            return;
        }
        // Escape first ends middle-button autoscroll.
        if self.autoscroll.is_some() {
            self.stop_autoscroll(cx);
            return;
        }
        // Nothing selected: Escape drops the folder's filter, so it can be
        // reset without the mouse (the status bar says so).
        if !self.typeahead.is_empty() {
            self.typeahead.clear();
            self.typeahead_miss = false;
            cx.notify();
            return;
        }
        // First Escape resets an active folder filter immediately (matching
        // the status-bar hint "Esc — сбросить"), even when a row is selected.
        if !self.listing.filter.is_empty() || self.listing.spec.is_active() {
            self.reset_filter(window, cx);
            return;
        }
        if !self.selected.is_empty() {
            self.remember_selection_before_collapse();
            self.selected.clear();
            self.refresh_sel_stats();
            cx.emit(PaneEvent::SelectionChanged);
            cx.notify();
            return;
        }
        if self.search.is_some() {
            self.leave_search(cx);
            cx.emit(PaneEvent::Changed);
            cx.notify();
            return;
        }
        // Let enclosing containers (e.g. File Chooser `--pick`) handle Escape.
        cx.propagate();
    }
}
