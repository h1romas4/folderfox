//! Hop mode: keyboard jump hints and the methods that act on them.

use super::*;

/// Maximum number of visible file rows offered as Hop mode targets.
const HOP_ROW_MAX: usize = 32;
/// Letters in hint-code order: the home row first, then the rest of the alphabet.
const HOP_ALPHABET: [char; 26] = [
    'a', 's', 'd', 'f', 'g', 'h', 'j', 'k', 'l', 'q', 'w', 'e', 'r', 't', 'y', 'u', 'i', 'o', 'p', 'z', 'x', 'c', 'v', 'b',
    'n', 'm',
];

/// Short prefix-free jump hints for `count` targets: single home-row-first
/// letters while they fit, then home-row-first two-letter combinations
/// (`aa`, `as`, `ad`, ...). Mixing lengths is avoided so a short code can
/// never block a longer one.
pub fn generate_hop_codes(count: usize) -> Vec<String> {
    if count == 0 {
        return Vec::new();
    }
    if count <= HOP_ALPHABET.len() {
        return HOP_ALPHABET.iter().take(count).map(|c| c.to_string()).collect();
    }
    // Longer target lists use one uniform width so the set stays prefix-free.
    let mut width = 2usize;
    while width < 6 && 26usize.pow(width as u32) < count {
        width += 1;
    }
    let capacity = 26usize.pow(width as u32);
    let count = count.min(capacity);
    let mut out = Vec::with_capacity(count);
    for i in 0..count {
        let mut n = i;
        let mut chars = vec!['a'; width];
        for slot in (0..width).rev() {
            chars[slot] = HOP_ALPHABET[n % HOP_ALPHABET.len()];
            n /= HOP_ALPHABET.len();
        }
        out.push(chars.into_iter().collect());
    }
    out
}

/// Indices of `codes` that start with `prefix` (all of them for an empty prefix).
pub(super) fn hop_matches(codes: &[String], prefix: &str) -> Vec<usize> {
    if prefix.is_empty() {
        return (0..codes.len()).collect();
    }
    codes
        .iter()
        .enumerate()
        .filter(|(_, code)| code.starts_with(prefix))
        .map(|(ix, _)| ix)
        .collect()
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum HopStep {
    /// Key is not a hint letter or matches no remaining hint.
    Ignore,
    /// More letters are needed; the prefix grew.
    Narrow(String),
    /// A complete, unique hint matched target `usize`.
    Execute(usize),
}

/// Feeds one letter into the typed hint prefix. Hints are prefix-free, so an
/// exact match is always unique and can jump at once.
pub(super) fn hop_step(codes: &[String], prefix: &str, letter: char) -> HopStep {
    if !letter.is_ascii_alphabetic() {
        return HopStep::Ignore;
    }
    let mut next = prefix.to_ascii_lowercase();
    next.push(letter.to_ascii_lowercase());
    let matches = hop_matches(codes, &next);
    if matches.is_empty() {
        return HopStep::Ignore;
    }
    if matches.len() == 1 && codes[matches[0]] == next {
        return HopStep::Execute(matches[0]);
    }
    HopStep::Narrow(next)
}

/// What a Hop mode hint jumps to.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum HopTarget {
    /// A tab of the window-wide tab strip.
    Tab(usize),
    /// A tab of one side in per-pane tab mode.
    SideTab { side: usize, ix: usize },
    /// A visible breadcrumb segment in the address bar.
    Crumb(PathBuf),
    /// A pinned folder row in the visible sidebar.
    Pin(PathBuf),
    /// A visible top row of the active pane, by stable entry key.
    Row { key: String, label: String },
}

/// Active Hop mode: targets, their hint codes and the letters typed so far.
pub(super) struct HopState {
    prefix: String,
    targets: Vec<HopTarget>,
    codes: Vec<String>,
}

/// The ASCII letter typed by a key event, if it was one.
fn hop_key_letter(ks: &Keystroke) -> Option<char> {
    if ks.modifiers.control || ks.modifiers.alt || ks.modifiers.platform {
        return None;
    }
    let single = |text: &str| -> Option<char> {
        let mut chars = text.chars();
        let c = chars.next()?;
        if chars.next().is_some() {
            return None;
        }
        let c = c.to_ascii_lowercase();
        c.is_ascii_alphabetic().then_some(c)
    };
    ks.key_char.as_deref().and_then(single).or_else(|| single(&ks.key))
}

/// Compact high-contrast hint badge (`A`, `S`, `DF`, ...).
pub(super) fn hop_badge(code: &str, cx: &App) -> impl IntoElement {
    let theme = cx.theme();
    div()
        .px(crate::ui::s(4.))
        .h(crate::ui::s(16.))
        .min_w(crate::ui::s(16.))
        .flex()
        .items_center()
        .justify_center()
        .rounded_sm()
        .bg(theme.primary)
        .text_color(theme.primary_foreground)
        .font_family(theme.mono_font_family.clone())
        .text_xs()
        .font_weight(FontWeight::BOLD)
        .flex_shrink_0()
        .child(SharedString::from(code.to_ascii_uppercase()))
}

impl Workspace {
    /// Top rows of the active pane, approximating the list order (folders
    /// first, the pane's sort column, hidden files setting).
    fn hop_pane_rows(&self, pane: &Entity<FilePane>, cx: &App) -> Vec<(String, String)> {
        let p = pane.read(cx);
        if p.location().is_page() || p.is_search() {
            return Vec::new();
        }
        let general = crate::settings::General::get(cx);
        let (col, desc) = p.sort_state();
        let mut entries: Vec<&fs::Entry> = p
            .entries()
            .iter()
            .filter(|e| {
                (general.show_hidden || !e.hidden) && (general.show_system || !e.system)
            })
            .collect();
        let size_of = |e: &fs::Entry| e.size;
        entries.sort_by(|a, b| {
            b.is_dir.cmp(&a.is_dir).then_with(|| {
                let by_col = match col {
                    crate::pane::COL_MODIFIED => a.modified.cmp(&b.modified),
                    crate::pane::COL_TYPE => a.dir().cmp(&b.dir()).then_with(|| a.ext.cmp(&b.ext)),
                    crate::pane::COL_SIZE => size_of(a).cmp(&size_of(b)),
                    crate::pane::COL_LINK_TARGET => a.target().cmp(&b.target()),
                    crate::pane::COL_CLOUD_STATUS => (a.sync_state as u8).cmp(&(b.sync_state as u8)),
                    _ => std::cmp::Ordering::Equal,
                };
                let ord = by_col.then_with(|| fs::natural_cmp(&a.sort_name(), &b.sort_name()));
                if desc { ord.reverse() } else { ord }
            })
        });
        entries
            .into_iter()
            .take(HOP_ROW_MAX)
            .map(|e| (e.key(), e.shown(true).to_string()))
            .collect()
    }

    fn build_hop_state(&self, window: &Window, cx: &App) -> Option<HopState> {
        let mut targets: Vec<HopTarget> = Vec::new();
        let settings_open = self.settings_view.is_some() || self.tool_view.is_some();
        if self.per_pane {
            if !settings_open {
                for side in 0..2 {
                    for ix in 0..self.side_tabs[side].len() {
                        targets.push(HopTarget::SideTab { side, ix });
                    }
                }
            }
        } else {
            for ix in 0..self.tabs.len() {
                targets.push(HopTarget::Tab(ix));
            }
        }
        if !settings_open && !self.address_editing {
            let pane = self.pane().read(cx);
            if !pane.is_search() {
                let width = f32::from(window.viewport_size().width) / crate::ui::scale();
                let max_crumbs = if width < 780. {
                    3
                } else if width < 1050. {
                    4
                } else {
                    6
                };
                let crumbs = compact_crumbs(&breadcrumbs(&pane.path), max_crumbs);
                for (_, path) in crumbs {
                    targets.push(HopTarget::Crumb(path));
                }
            }
        }
        if self.hop_sidebar_shows_pins(window, cx) {
            for pin in &self.pins {
                targets.push(HopTarget::Pin(pin.clone()));
            }
        }
        if !settings_open {
            let rows = self.hop_pane_rows(self.pane(), cx);
            for (key, label) in rows {
                targets.push(HopTarget::Row { key, label });
            }
        }
        if targets.is_empty() {
            return None;
        }
        let codes = generate_hop_codes(targets.len());
        let count = codes.len().min(targets.len());
        targets.truncate(count);
        Some(HopState { prefix: String::new(), targets, codes })
    }

    pub(super) fn hop_hint_for(&self, target: &HopTarget) -> Option<String> {
        let hop = self.hop.as_ref()?;
        let ix = hop.targets.iter().position(|t| t == target)?;
        let code = hop.codes.get(ix)?;
        if hop.prefix.is_empty() || code.starts_with(&hop.prefix) {
            Some(code.to_ascii_uppercase())
        } else {
            None
        }
    }

    pub(super) fn hop_rows_overlay(&self, cx: &App) -> Option<AnyElement> {
        let hop = self.hop.as_ref()?;
        let mut items: Vec<(String, String)> = Vec::new();
        for (ix, target) in hop.targets.iter().enumerate() {
            if let HopTarget::Row { label, .. } = target {
                let code = hop.codes.get(ix)?;
                if hop.prefix.is_empty() || code.starts_with(&hop.prefix) {
                    items.push((code.to_ascii_uppercase(), label.clone()));
                }
            }
        }
        if items.is_empty() {
            return None;
        }
        let theme = cx.theme();
        let grid = h_flex()
            .flex_wrap()
            .gap_1()
            .children(items.into_iter().map(|(code, label)| {
                h_flex()
                    .w(crate::ui::s(186.))
                    .gap_1()
                    .items_center()
                    .child(hop_badge(&code, cx))
                    .child(div().min_w_0().truncate().text_xs().text_color(theme.foreground).child(label))
            }));
        Some(
            div()
                .id("hop-rows-overlay")
                .absolute()
                .top(crate::ui::s(4.))
                .left(crate::ui::s(4.))
                .max_w(crate::ui::s(400.))
                .p_1p5()
                .rounded_md()
                .border_1()
                .border_color(theme.border)
                .bg(theme.popover)
                .shadow_lg()
                .child(grid)
                .into_any_element(),
        )
    }

    pub(super) fn hop_status_banner(&self, cx: &App) -> Option<AnyElement> {
        let hop = self.hop.as_ref()?;
        let theme = cx.theme();
        let text: SharedString = if hop.prefix.is_empty() {
            tr("Режим перехода: введите буквы подсказки  ·  Esc — отмена").into()
        } else {
            trf(
                "Режим перехода: {}  ·  Backspace — стереть, Esc — отмена",
                &[&hop.prefix.to_ascii_uppercase()],
            )
            .into()
        };
        Some(
            div()
                .absolute()
                .top(crate::ui::s(86.))
                .left_0()
                .right_0()
                .flex()
                .justify_center()
                .child(
                    h_flex()
                        .px_3()
                        .py_1()
                        .gap_2()
                        .items_center()
                        .rounded_md()
                        .border_1()
                        .border_color(theme.border)
                        .bg(theme.popover)
                        .shadow_lg()
                        .text_xs()
                        .text_color(theme.foreground)
                        .child(Icon::new(Lucide::Command).size_3p5().text_color(theme.primary))
                        .child(text),
                )
                .into_any_element(),
        )
    }

    pub(super) fn on_toggle_hop_mode(&mut self, _: &ToggleHopMode, window: &mut Window, cx: &mut Context<Self>) {
        if self.hop.is_some() {
            self.hop = None;
            self.focus_active(window, cx);
            cx.notify();
            return;
        }
        if self.address_editing {
            self.address_editing = false;
            self.clear_suggestions();
        }
        self.hop = self.build_hop_state(window, cx);
        if self.hop.is_some() {
            self.hop_focus.focus(window, cx);
        }
        cx.notify();
    }

    pub(super) fn on_fullscreen_key(&mut self, ev: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        let ks = &ev.keystroke;
        if ks.key.as_str() == "escape"
            && !ks.modifiers.modified()
            && self.hop.is_none()
            && !window.has_active_dialog(cx)
            && self.tool_view.is_some()
        {
            cx.stop_propagation();
            self.close_tool(window, cx);
            return;
        }
        if ks.key.as_str() == "f11"
            && !ks.modifiers.control
            && !ks.modifiers.alt
            && !ks.modifiers.shift
            && !ks.modifiers.platform
        {
            cx.stop_propagation();
            window.toggle_fullscreen();
        }
    }

    pub(super) fn on_hop_key(&mut self, ev: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        if self.hop.is_none() {
            return;
        }
        let ks = &ev.keystroke;
        if ks.modifiers.control || ks.modifiers.alt || ks.modifiers.platform {
            return;
        }
        let key = ks.key.as_str();
        if key == "escape" {
            cx.stop_propagation();
            self.hop = None;
            self.focus_active(window, cx);
            cx.notify();
            return;
        }
        if key == "backspace" {
            cx.stop_propagation();
            let cancel = match self.hop.as_mut() {
                Some(hop) => hop.prefix.pop().is_none(),
                None => true,
            };
            if cancel {
                self.hop = None;
                self.focus_active(window, cx);
            }
            cx.notify();
            return;
        }
        let Some(letter) = hop_key_letter(ks) else { return };
        cx.stop_propagation();
        let step = match self.hop.as_ref() {
            Some(hop) => hop_step(&hop.codes, &hop.prefix, letter),
            None => return,
        };
        match step {
            HopStep::Ignore => {}
            HopStep::Narrow(prefix) => {
                if let Some(hop) = self.hop.as_mut() {
                    hop.prefix = prefix;
                }
                cx.notify();
            }
            HopStep::Execute(ix) => {
                let target = self.hop.as_ref().and_then(|hop| hop.targets.get(ix).cloned());
                self.hop = None;
                if let Some(target) = target {
                    self.execute_hop_target(target, window, cx);
                }
                cx.notify();
            }
        }
    }

    fn execute_hop_target(&mut self, target: HopTarget, window: &mut Window, cx: &mut Context<Self>) {
        match target {
            HopTarget::Tab(ix) => {
                if ix < self.tabs.len() {
                    self.close_overlays(cx);
                    self.activate(ix, window, cx);
                }
            }
            HopTarget::SideTab { side, ix } => {
                if side < 2 && ix < self.side_tabs[side].len() {
                    self.activate_side(side, ix, window, cx);
                }
            }
            HopTarget::Crumb(path) | HopTarget::Pin(path) => self.navigate(path, window, cx),
            HopTarget::Row { key, .. } => self.hop_jump_row(key, window, cx),
        }
    }

    /// Focuses the active pane and moves its selection to the row with `key`.
    /// The row order lives in `FilePane`, so step through its own
    /// SelectFirst/SelectNext actions until the cursor reports the target;
    /// works in table and grid views alike.
    fn hop_jump_row(&mut self, key: String, window: &mut Window, cx: &mut Context<Self>) {
        let pane = self.pane().clone();
        pane.update(cx, |p, cx| p.focus(window, cx));
        window.dispatch_action(Box::new(crate::pane::SelectFirst), cx);
        cx.spawn_in(window, async move |this, cx| {
            let mut last: Option<String> = None;
            let mut same = 0usize;
            for _ in 0..160 {
                cx.background_executor()
                    .timer(std::time::Duration::from_millis(6))
                    .await;
                let current = match this.update(cx, |ws, cx| {
                    ws.pane()
                        .read(cx)
                        .cursor_item()
                        .map(|(_, e)| e.key())
                }) {
                    Ok(current) => current,
                    Err(_) => return,
                };
                if current.as_deref() == Some(key.as_str()) {
                    return;
                }
                if current.is_none() {
                    return;
                }
                if current == last {
                    same += 1;
                    if same >= 3 {
                        return;
                    }
                } else {
                    same = 0;
                    last = current;
                }
                let _ = this.update_in(cx, |_, window, cx| {
                    let grid = pane.read(cx).is_grid();
                    if grid {
                        window.dispatch_action(Box::new(crate::pane::SelectRight), cx);
                    } else {
                        window.dispatch_action(Box::new(crate::pane::SelectNext), cx);
                    }
                });
            }
        })
        .detach();
    }
}
