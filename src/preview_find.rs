//! Find, selection and copy, with the highlight and table helpers.

use super::*;

impl Preview {
    pub(super) fn clear_selection(&mut self) {
        self.text_sel = None;
        self.text_drag = false;
        *self.text_layout.borrow_mut() = None;
        self.sheet_drag = None;
        self.sheet_cell = None;
        self.sheet_all = false;
    }

    /// Whether the current content can be searched or filtered.
    pub(super) fn find_support(&self) -> FindSupport {
        use viewers::office::Doc;
        match &self.content {
            Content::Text { .. } | Content::Document { doc: Doc::Text(_), .. } | Content::Email(_) => FindSupport::Text,
            Content::Markdown { .. } => FindSupport::Markdown,
            Content::Document { doc: Doc::Sheets(_), .. } => FindSupport::Table,
            Content::Stream(_) => FindSupport::Stream,
            _ => FindSupport::None,
        }
    }

    pub(super) fn find_supported(&self) -> bool {
        self.find_support() != FindSupport::None
    }

    /// Creates the find input lazily, once a window exists for it.
    fn ensure_find_input(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.find_input.is_some() {
            return;
        }
        let input = cx.new(|cx| InputState::new(window, cx).placeholder(tr("Найти в предпросмотре…")));
        let sub = cx.subscribe_in(&input, window, |this, input, ev: &InputEvent, window, cx| match ev {
            InputEvent::Change => {
                let query = input.read(cx).value().to_string();
                this.set_find_query(query, cx);
            }
            InputEvent::PressEnter { shift, .. } => {
                if matches!(this.find_support(), FindSupport::Table) {
                    window.focus(&this.focus, cx);
                } else {
                    this.step_match(if *shift { -1 } else { 1 }, cx);
                }
            }
            _ => {}
        });
        self.find_input = Some(input);
        self._find_sub = Some(sub);
    }

    /// Opens (or refocuses) the find/filter bar; for streamed text it focuses
    /// the stream's own search field.
    pub(super) fn open_find(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        match self.find_support() {
            FindSupport::None => return,
            FindSupport::Stream => {
                self.ensure_stream_input(window, cx);
                let input = match &self.content {
                    Content::Stream(view) => view.search_input.clone(),
                    _ => None,
                };
                if let Some(input) = input {
                    input.update(cx, |input, cx| input.focus(window, cx));
                }
                return;
            }
            _ => {}
        }
        self.ensure_find_input(window, cx);
        self.find_open = true;
        if let Some(input) = self.find_input.clone() {
            input.update(cx, |input, cx| input.focus(window, cx));
        }
        cx.notify();
    }

    /// Closes the find bar, clearing the query and all highlights/filters.
    pub(super) fn close_find(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.find_open {
            return;
        }
        self.find_open = false;
        if let Some(input) = self.find_input.clone() {
            input.update(cx, |input, cx| input.set_value("", window, cx));
        }
        self.find_query.clear();
        self.find_matches.clear();
        self.find_text.clear();
        self.find_active = 0;
        self.sheet_cell = None;
        self.sheet_all = false;
        self.apply_markdown_highlights(cx, false);
        window.focus(&self.focus, cx);
        cx.notify();
    }

    /// Esc in the quick-look window: closes the find bar if open and reports
    /// whether it consumed the key (so the window stays open).
    pub fn dismiss_find(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        if self.find_open {
            self.close_find(window, cx);
            true
        } else {
            false
        }
    }

    fn set_find_query(&mut self, query: String, cx: &mut Context<Self>) {
        if self.find_query == query {
            return;
        }
        self.find_query = query;
        self.find_follow = true;
        match self.find_support() {
            FindSupport::Table => {
                self.find_matches.clear();
                self.find_text.clear();
                self.find_active = 0;
                self.sheet_cell = None;
                self.sheet_all = false;
            }
            FindSupport::Text | FindSupport::Markdown => {
                self.find_active = 0;
                self.refresh_find(cx, true);
            }
            _ => {}
        }
        cx.notify();
    }

    /// Computes matches for the current content and query and repaints the
    /// highlights. `reveal` scrolls the active match into view.
    pub(super) fn refresh_find(&mut self, cx: &mut Context<Self>, reveal: bool) {
        use viewers::office::Doc;
        let text = match &self.content {
            Content::Text { text, .. } => Some(text.to_string()),
            Content::Markdown { state, .. } => Some(state.read(cx).rendered_text().as_str().to_string()),
            Content::Document { doc: Doc::Text(text), .. } => Some(text.clone()),
            Content::Email(email) => Some(email.body.clone()),
            _ => None,
        };
        if let Some(text) = text {
            self.find_matches = find_matches(&text, &self.find_query);
            self.find_text = text;
            if self.find_active >= self.find_matches.len() {
                self.find_active = 0;
            }
        } else {
            self.find_matches.clear();
            self.find_text.clear();
            self.find_active = 0;
        }
        self.apply_markdown_highlights(cx, reveal);
        if reveal {
            self.scroll_to_active_match();
        }
    }

    /// Paints match lines (and the active match) in a Markdown view, and asks
    /// it to scroll to the active match when `reveal` is set.
    fn apply_markdown_highlights(&self, cx: &mut Context<Self>, reveal: bool) {
        let Content::Markdown { state, .. } = &self.content else { return };
        let state = state.clone();
        let (line_bg, active_bg) = {
            let theme = cx.theme();
            (theme.selection, theme.accent)
        };
        let mut highlights = Vec::new();
        let mut last_line = None;
        for m in &self.find_matches {
            if last_line != Some(m.line) {
                last_line = Some(m.line);
                if m.line_start < m.line_end {
                    highlights.push(RangeHighlight::new(m.line_start..m.line_end, line_bg));
                }
            }
        }
        let active = self.find_matches.get(self.find_active).cloned();
        if let Some(m) = &active {
            highlights.push(RangeHighlight::new(m.start..m.end, active_bg));
        }
        state.update(cx, |state, cx| {
            let _ = state.set_range_highlights(highlights, cx);
            if reveal && let Some(m) = active {
                let _ = state.reveal_range(m.start..m.end, cx);
            }
        });
    }

    /// Scrolls the preview body so the active text match is visible.
    fn scroll_to_active_match(&self) {
        use viewers::office::Doc;
        if !matches!(&self.content, Content::Text { .. } | Content::Document { doc: Doc::Text(_), .. }) {
            return;
        }
        let Some(m) = self.find_matches.get(self.find_active) else { return };
        let (pos, line_h) = {
            let held = self.text_layout.borrow();
            let Some((layout, _)) = held.as_ref() else { return };
            let Some(pos) = layout.position_for_index(m.start) else { return };
            (pos, layout.line_height())
        };
        let scroll = &self.text_scroll;
        let viewport = scroll.bounds();
        if viewport.size.height <= px(0.) {
            return;
        }
        let mut off = scroll.offset();
        let desired_top = viewport.top() + (viewport.size.height - line_h) / 2.;
        off.y += desired_top - pos.y;
        let max = scroll.max_offset();
        off.y = off.y.clamp(-max.y, px(0.));
        scroll.set_offset(off);
    }

    pub(super) fn step_match(&mut self, delta: isize, cx: &mut Context<Self>) {
        let n = self.find_matches.len();
        if n == 0 {
            return;
        }
        let next = (self.find_active as isize + delta).rem_euclid(n as isize) as usize;
        self.find_active = next;
        self.find_follow = true;
        self.apply_markdown_highlights(cx, true);
        self.scroll_to_active_match();
        cx.notify();
    }

    /// "1 / N" for text/markdown, "matched / total" for tables (matched data
    /// rows out of all data rows, with row 0 always kept as the header).
    pub(super) fn find_status_text(&self) -> Option<String> {
        if self.find_query.trim().is_empty() {
            return None;
        }
        match self.find_support() {
            FindSupport::Table => {
                let Content::Document { doc: viewers::office::Doc::Sheets(sheets), sheet } = &self.content else {
                    return None;
                };
                let current = sheets.get(*sheet).or(sheets.first())?;
                let (matched, total) = sheet_match_counts(&current.rows, &self.find_query);
                Some(format!("{matched} / {total}"))
            }
            FindSupport::Text | FindSupport::Markdown => {
                if self.find_matches.is_empty() {
                    Some(tr("Не найдено").to_string())
                } else {
                    Some(format!("{} / {}", self.find_active + 1, self.find_matches.len()))
                }
            }
            _ => None,
        }
    }

    /// Shows a short "copied" check on the source button, then clears it.
    pub(super) fn flash_copy(&mut self, target: CopyTarget, cx: &mut Context<Self>) {
        self.copy_flash = Some(target);
        self._copy_flash_task = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(Duration::from_millis(1200)).await;
            let _ = this.update(cx, |this, cx| {
                if this.copy_flash == Some(target) {
                    this.copy_flash = None;
                    cx.notify();
                }
            });
        }));
        cx.notify();
    }

    fn sheet_cell_value(&self, r: usize, c: usize) -> Option<String> {
        let Content::Document { doc: viewers::office::Doc::Sheets(sheets), sheet } = &self.content else { return None };
        let current = sheets.get(*sheet).or(sheets.first())?;
        current.rows.get(r).and_then(|row| row.get(c)).cloned()
    }

    pub(super) fn copy_cell(&mut self, r: usize, c: usize, cx: &mut Context<Self>) {
        let Some(text) = self.sheet_cell_value(r, c) else { return };
        cx.write_to_clipboard(ClipboardItem::new_string(text));
        self.flash_copy(CopyTarget::SheetCell(r, c), cx);
    }

    /// Text the mouse can select (Ctrl+C copies it, Ctrl+A selects all),
    /// drawn with `spans` (sorted, disjoint byte ranges).
    pub(super) fn selectable_text(&self, text: SharedString, spans: Vec<(std::ops::Range<usize>, HighlightStyle)>, cx: &mut Context<Self>) -> Div {
        let theme = cx.theme();
        let bg = theme.selection;
        let accent = theme.accent;
        let mut overlays: Vec<(std::ops::Range<usize>, HighlightStyle)> = Vec::new();
        if !self.find_matches.is_empty() {
            let mut last_line = None;
            for m in &self.find_matches {
                if last_line != Some(m.line) {
                    last_line = Some(m.line);
                    if m.line_start < m.line_end && m.line_end <= text.len() {
                        overlays.push((
                            m.line_start..m.line_end,
                            HighlightStyle { background_color: Some(bg), ..Default::default() },
                        ));
                    }
                }
            }
            if let Some(m) = self.find_matches.get(self.find_active)
                && m.start < m.end
                && m.end <= text.len()
            {
                overlays.push((
                    m.start..m.end,
                    HighlightStyle { background_color: Some(accent), ..Default::default() },
                ));
            }
        }
        if let Some((a, b)) = self.text_sel
            && let (s, e) = (a.min(b).min(text.len()), a.max(b).min(text.len()))
            && s < e
        {
            overlays.push((
                s..e,
                HighlightStyle { background_color: Some(bg), ..Default::default() },
            ));
        }
        let highlights = with_highlights(spans, overlays, text.len());
        let styled = StyledText::new(text.clone()).with_highlights(highlights);
        *self.text_layout.borrow_mut() = Some((styled.layout().clone(), text));
        div()
            .cursor(CursorStyle::IBeam)
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, ev: &MouseDownEvent, window, cx| {
                    let Some(ix) = this.text_index(ev.position) else { return };
                    this.text_sel = Some((ix, ix));
                    this.text_drag = true;
                    window.focus(&this.focus, cx);
                    cx.notify();
                }),
            )
            .on_mouse_move(cx.listener(|this, ev: &MouseMoveEvent, _, cx| {
                if !this.text_drag {
                    return;
                }
                if ev.pressed_button != Some(MouseButton::Left) {
                    this.text_drag = false;
                    return;
                }
                if let (Some(ix), Some((anchor, _))) = (this.text_index(ev.position), this.text_sel) {
                    this.text_sel = Some((anchor, ix));
                    cx.notify();
                }
            }))
            .on_mouse_up(MouseButton::Left, cx.listener(|this, _, _, _| this.text_drag = false))
            .child(styled)
    }

    /// Byte offset in the selectable text under `pos`.
    fn text_index(&self, pos: Point<Pixels>) -> Option<usize> {
        let held = self.text_layout.borrow();
        let (layout, _) = held.as_ref()?;
        Some(match layout.index_for_position(pos) {
            Ok(i) | Err(i) => i,
        })
    }

    /// What Ctrl+C copies: the selected text, or the selected cell / whole
    /// sheet as tab-separated text.
    pub(super) fn copy_text(&self) -> Option<String> {
        if let (Some((a, b)), Some((_, text))) = (self.text_sel, self.text_layout.borrow().as_ref()) {
            let (s, e) = (a.min(b), a.max(b));
            return text.get(s..e).filter(|t| !t.is_empty()).map(str::to_string);
        }
        let Content::Document { doc: viewers::office::Doc::Sheets(sheets), sheet } = &self.content else { return None };
        let current = sheets.get(*sheet).or(sheets.first())?;
        if self.sheet_all {
            return Some(current.rows.iter().map(|r| r.join("\t")).collect::<Vec<_>>().join("\n"));
        }
        let (r, c) = self.sheet_cell?;
        current.rows.get(r).and_then(|row| row.get(c)).cloned()
    }

    /// Ctrl+A: the whole text or the whole sheet. False when nothing selectable is shown.
    pub(super) fn select_all(&mut self) -> bool {
        if let Content::Document { doc: viewers::office::Doc::Sheets(_), .. } = &self.content {
            self.sheet_all = true;
            self.sheet_cell = None;
            return true;
        }
        let len = self.text_layout.borrow().as_ref().map(|(_, t)| t.len());
        match len {
            Some(len) => {
                self.text_sel = Some((0, len));
                true
            }
            None => false,
        }
    }
}

/// `spans` (sorted, disjoint) with the selection's background laid over
/// them; the result is sorted and disjoint too.
#[cfg(test)]
pub(super) fn with_selection(
    spans: Vec<(std::ops::Range<usize>, HighlightStyle)>,
    sel: Option<(usize, usize)>,
    len: usize,
    bg: Hsla,
) -> Vec<(std::ops::Range<usize>, HighlightStyle)> {
    let Some((a, b)) = sel else { return spans };
    let (s, e) = (a.min(b).min(len), a.max(b).min(len));
    if s >= e {
        return spans;
    }
    fn push(out: &mut Vec<(std::ops::Range<usize>, HighlightStyle)>, r: std::ops::Range<usize>, st: HighlightStyle, sel: (usize, usize), bg: Hsla) {
        let (s, e) = sel;
        for (lo, hi, on) in [(r.start, r.end.min(s), false), (r.start.max(s), r.end.min(e), true), (r.start.max(e), r.end, false)] {
            if lo < hi {
                let mut st = st;
                if on {
                    st.background_color = Some(bg);
                }
                if st != HighlightStyle::default() {
                    out.push((lo..hi, st));
                }
            }
        }
    }
    let mut out = Vec::new();
    let mut at = 0;
    for (r, st) in spans {
        if r.start > at {
            push(&mut out, at..r.start, HighlightStyle::default(), (s, e), bg);
        }
        at = at.max(r.end);
        push(&mut out, r, st, (s, e), bg);
    }
    if at < len {
        push(&mut out, at..len, HighlightStyle::default(), (s, e), bg);
    }
    out
}

/// Overlays background highlights (search lines, active match, selection) on
/// top of syntax spans. The result is sorted, disjoint and clamped to `len`.
pub(super) fn with_highlights(
    base: Vec<(std::ops::Range<usize>, HighlightStyle)>,
    mut overlays: Vec<(std::ops::Range<usize>, HighlightStyle)>,
    len: usize,
) -> Vec<(std::ops::Range<usize>, HighlightStyle)> {
    let clip = |r: &std::ops::Range<usize>| r.start.min(len)..r.end.min(len);
    let mut base: Vec<_> = base
        .into_iter()
        .filter_map(|(r, st)| {
            let r = clip(&r);
            (r.start < r.end).then_some((r, st))
        })
        .collect();
    base.sort_by_key(|(r, _)| r.start);
    overlays = overlays
        .into_iter()
        .filter_map(|(r, st)| {
            let r = clip(&r);
            (r.start < r.end).then_some((r, st))
        })
        .collect();
    // Stable sort keeps the push order for highlights starting together:
    // line, active match, selection.
    overlays.sort_by_key(|(r, _)| r.start);
    if base.is_empty() && overlays.is_empty() {
        return Vec::new();
    }
    let mut points: Vec<usize> = vec![0, len];
    for (r, _) in &base {
        points.push(r.start);
        points.push(r.end);
    }
    for (r, _) in &overlays {
        points.push(r.start);
        points.push(r.end);
    }
    points.sort_unstable();
    points.dedup();
    let mut out: Vec<(std::ops::Range<usize>, HighlightStyle)> = Vec::new();
    let mut base_ix = 0usize;
    let mut next_ov = 0usize;
    let mut active_ov: Vec<usize> = Vec::new();
    for pair in points.windows(2) {
        let (a, b) = (pair[0], pair[1]);
        if a >= b {
            continue;
        }
        while base_ix < base.len() && base[base_ix].0.end <= a {
            base_ix += 1;
        }
        let mut st = if base_ix < base.len() && base[base_ix].0.start <= a && base[base_ix].0.end >= b {
            base[base_ix].1
        } else {
            HighlightStyle::default()
        };
        while next_ov < overlays.len() && overlays[next_ov].0.start <= a {
            active_ov.push(next_ov);
            next_ov += 1;
        }
        active_ov.retain(|&i| overlays[i].0.end > a);
        for &i in &active_ov {
            if let Some(bg) = overlays[i].1.background_color {
                st.background_color = Some(bg);
            }
        }
        if st != HighlightStyle::default() {
            if let Some((last_r, last_st)) = out.last_mut()
                && last_r.end == a
                && *last_st == st
            {
                last_r.end = b;
            } else {
                out.push((a..b, st));
            }
        }
    }
    out
}

/// Lowercase for case-insensitive matching (handles Unicode expansions).
fn fold_lower(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for ch in s.chars() {
        out.extend(ch.to_lowercase());
    }
    out
}

/// Case-insensitive, non-overlapping occurrences of `query` in `text`,
/// returning byte ranges and their line spans. An empty/blank query matches
/// nothing.
pub(super) fn find_matches(text: &str, query: &str) -> Vec<FindMatch> {
    if query.trim().is_empty() || text.is_empty() {
        return Vec::new();
    }
    if query.is_ascii() && text.is_ascii() {
        if query.len() > text.len() {
            return Vec::new();
        }
        // ASCII folding preserves byte offsets. Advance the line cursor only
        // when a match starts beyond the current newline.
        let folded = text.to_ascii_lowercase();
        let needle = query.to_ascii_lowercase();
        let mut newlines = text.match_indices('\n').map(|(i, _)| i);
        let mut line = 0;
        let mut line_start = 0;
        let mut line_end = newlines.next().unwrap_or(text.len());
        let mut out = Vec::new();
        for (start, _) in folded.match_indices(&needle) {
            while start > line_end {
                line += 1;
                line_start = line_end + 1;
                line_end = newlines.next().unwrap_or(text.len());
            }
            let end = start + needle.len();
            out.push(FindMatch { start, end, line, line_start, line_end });
        }
        return out;
    }
    let needle: Vec<char> = query.chars().flat_map(char::to_lowercase).collect();
    if needle.is_empty() {
        return Vec::new();
    }
    let mut folded: Vec<(char, usize, usize)> = Vec::new();
    for (start, ch) in text.char_indices() {
        let end = start + ch.len_utf8();
        for lower in ch.to_lowercase() {
            folded.push((lower, start, end));
        }
    }
    let mut line_starts = vec![0usize];
    for (i, b) in text.bytes().enumerate() {
        if b == b'\n' {
            line_starts.push(i + 1);
        }
    }
    let mut out = Vec::new();
    let mut i = 0;
    while i + needle.len() <= folded.len() {
        if folded[i].0 == needle[0]
            && folded[i..i + needle.len()].iter().map(|c| c.0).eq(needle.iter().copied())
        {
            let start = folded[i].1;
            let end = folded[i + needle.len() - 1].2;
            let line = line_starts.partition_point(|&s| s <= start).saturating_sub(1);
            let line_start = line_starts.get(line).copied().unwrap_or(0);
            let line_end = line_starts.get(line + 1).map_or(text.len(), |&s| s.saturating_sub(1));
            out.push(FindMatch { start, end, line, line_start, line_end });
            i += needle.len();
        } else {
            i += 1;
        }
    }
    out
}

fn sheet_row_matches(row: &[String], needle_lower: &str) -> bool {
    row.iter().any(|cell| fold_lower(cell).contains(needle_lower))
}

/// Row indices visible while filtering a table: row 0 (the header row) always
/// stays, and data rows match when any cell contains the query.
pub(super) fn visible_sheet_rows(rows: &[Vec<String>], query: &str) -> Vec<usize> {
    if rows.is_empty() {
        return Vec::new();
    }
    let needle = fold_lower(query.trim());
    if needle.is_empty() {
        return (0..rows.len()).collect();
    }
    let mut visible = vec![0];
    for (r, row) in rows.iter().enumerate().skip(1) {
        if sheet_row_matches(row, &needle) {
            visible.push(r);
        }
    }
    visible
}

/// (matching data rows, all data rows), excluding the kept header row 0.
pub(super) fn sheet_match_counts(rows: &[Vec<String>], query: &str) -> (usize, usize) {
    let total = rows.len().saturating_sub(1);
    let needle = fold_lower(query.trim());
    if needle.is_empty() {
        return (total, total);
    }
    let matched = rows.iter().skip(1).filter(|row| sheet_row_matches(row, &needle)).count();
    (matched, total)
}

const SHEET_MAX_ROWS: usize = 200;
const SHEET_MAX_COLS: usize = 30;

/// Picks tab, comma or semicolon from the first line (outside quotes).
pub(super) fn sniff_delimiter(text: &str, ext: &str) -> char {
    if ext == "tsv" {
        return '\t';
    }
    let first = text.lines().next().unwrap_or("");
    let mut counts = [('\t', 0usize), (',', 0usize), (';', 0usize)];
    let mut in_quotes = false;
    for ch in first.chars() {
        if ch == '"' {
            in_quotes = !in_quotes;
            continue;
        }
        if in_quotes {
            continue;
        }
        if let Some((_, n)) = counts.iter_mut().find(|(c, _)| *c == ch) {
            *n += 1;
        }
    }
    counts
        .into_iter()
        .max_by_key(|&(c, n)| (n, c == ','))
        .filter(|&(_, n)| n > 0)
        .map_or(',', |(c, _)| c)
}

/// A delimited text file (CSV/TSV) as a one-sheet table. Quoted fields may
/// contain the delimiter, newlines and doubled quotes.
pub(super) fn delimited_sheet(name: &str, text: &str, delimiter: char) -> viewers::office::Sheet {
    let mut rows: Vec<Vec<String>> = Vec::new();
    let mut row: Vec<String> = Vec::new();
    let mut field = String::new();
    let mut in_quotes = false;
    let mut chars = text.chars().peekable();
    while let Some(ch) = chars.next() {
        if in_quotes {
            if ch == '"' {
                if chars.peek() == Some(&'"') {
                    chars.next();
                    field.push('"');
                } else {
                    in_quotes = false;
                }
            } else {
                field.push(ch);
            }
        } else if ch == '"' && field.is_empty() {
            in_quotes = true;
        } else if ch == delimiter {
            if row.len() < SHEET_MAX_COLS {
                row.push(std::mem::take(&mut field));
            } else {
                field.clear();
            }
        } else if ch == '\n' || ch == '\r' {
            if ch == '\r' && chars.peek() == Some(&'\n') {
                chars.next();
            }
            if row.len() < SHEET_MAX_COLS {
                row.push(std::mem::take(&mut field));
            }
            field.clear();
            if !row.is_empty() {
                rows.push(std::mem::take(&mut row));
            }
            if rows.len() >= SHEET_MAX_ROWS {
                break;
            }
        } else {
            field.push(ch);
        }
    }
    if (!field.is_empty() || !row.is_empty()) && rows.len() < SHEET_MAX_ROWS {
        if row.len() < SHEET_MAX_COLS {
            row.push(field);
        }
        if !row.is_empty() {
            rows.push(row);
        }
    }
    let width = rows.iter().map(Vec::len).max().unwrap_or(0).min(SHEET_MAX_COLS);
    for row in &mut rows {
        row.resize(width, String::new());
    }
    viewers::office::Sheet { name: name.to_string(), rows, styles: Vec::new(), widths: Vec::new() }
}

pub(super) fn code_hash(code: &str) -> u64 {
    use std::hash::{Hash as _, Hasher as _};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    code.hash(&mut h);
    h.finish()
}

/// Width of the row number column of a sheet.
pub(super) const ROW_NUM_W: f32 = 40.0;

/// "A", "Z", "AA"... for a zero-based column.
pub(super) fn column_name(mut c: usize) -> String {
    let mut out = Vec::new();
    loop {
        out.push(b'A' + (c % 26) as u8);
        if c < 26 {
            break;
        }
        c = c / 26 - 1;
    }
    out.reverse();
    String::from_utf8(out).unwrap_or_default()
}

/// Pixel width of each column: the file's own, else sized by the content.
pub(super) fn sheet_widths(sheet: &viewers::office::Sheet, cols: usize) -> Vec<f32> {
    (0..cols)
        .map(|c| match sheet.widths.get(c) {
            Some(&w) if w >= 0.0 => w,
            _ => {
                let chars = sheet.rows.iter().filter_map(|r| r.get(c)).map(|t| t.chars().count()).max().unwrap_or(0);
                (chars as f32 * 7.0 + 12.0).clamp(56.0, 320.0)
            }
        })
        .collect()
}

/// One cell of a sheet with its fill, font and alignment. Font colours that
/// would vanish on the theme's background are dropped.
pub(super) fn sheet_cell(
    w: f32,
    text: String,
    style: viewers::office::CellStyle,
    fg: Hsla,
    border: Hsla,
    dark: bool,
) -> gpui_kit::Div {
    use viewers::office::Align;
    let luma = |c: u32| {
        let (r, g, b) = ((c >> 16) & 0xff, (c >> 8) & 0xff, c & 0xff);
        (0.299 * r as f32 + 0.587 * g as f32 + 0.114 * b as f32) / 255.0
    };
    let color = match (style.fill, style.color) {
        // On a fill: the file's colour, or black/white by the fill.
        (Some(fill), c) => Some(c.unwrap_or(if luma(fill) > 0.5 { 0x000000 } else { 0xFFFFFF })),
        (None, Some(c)) if (dark && luma(c) > 0.35) || (!dark && luma(c) < 0.75) => Some(c),
        _ => None,
    };
    let right = match style.align {
        Align::Right => true,
        Align::Auto => style.number,
        _ => false,
    };
    div()
        .w(crate::ui::s(w))
        .h(crate::ui::s(22.))
        .flex_shrink_0()
        .px_1()
        .flex()
        .items_center()
        .overflow_hidden()
        .when(style.align == Align::Center, |d| d.justify_center())
        .when(right, |d| d.justify_end())
        .when_some(style.fill, |d, f| d.bg(gpui_kit::rgb(f)))
        .border_r_1()
        .border_b_1()
        .border_color(border)
        .text_xs()
        .text_color(color.map_or(fg, |c| gpui_kit::rgb(c).into()))
        .when(style.bold, |d| d.font_weight(gpui_kit::FontWeight::BOLD))
        .when(style.italic, |d| d.italic())
        .child(div().w_full().min_w_0().overflow_hidden().whitespace_nowrap().text_ellipsis().child(text))
}
