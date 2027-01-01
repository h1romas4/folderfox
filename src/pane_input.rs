//! List geometry, band selection, scrollbar, autoscroll and mouse gestures.

use super::*;

impl FilePane {
    /// List bounds and scroll offset (window coordinates).
    pub(super) fn list_geometry(&self) -> (Bounds<Pixels>, Point<Pixels>) {
        let handle = self.scroll.0.borrow().base_handle.clone();
        (handle.bounds(), handle.offset())
    }

    /// Where to click a Details row (window coordinates).
    #[cfg(test)]
    pub(crate) fn row_point(&self, row: usize) -> Point<Pixels> {
        let (b, off) = self.list_geometry();
        point(b.origin.x + off.x + px(50.), b.origin.y + off.y + px(self.row_height() * (row as f32 + 0.5)))
    }

    fn list_top_pad(&self) -> Pixels {
        if self.level().kind != ViewKind::Details || self.special.is_some() {
            crate::ui::s(4.)
        } else {
            px(0.)
        }
    }

    fn to_content(&self, pos: Point<Pixels>) -> Point<Pixels> {
        let (b, off) = self.list_geometry();
        point(pos.x - b.origin.x - off.x, pos.y - b.origin.y - off.y - self.list_top_pad())
    }

    pub(super) fn arm_band(&mut self, pos: Point<Pixels>, ctrl: bool, shift: bool) {
        let at = self.to_content(pos);
        let base = if ctrl || shift { self.selected.clone() } else { HashSet::new() };
        self.band = Some(Band { start: at, cur: at, base, ctrl, shift, live: false });
    }

    pub(super) fn drag_band(&mut self, pos: Point<Pixels>, cx: &mut Context<Self>) {
        let (b, off) = self.list_geometry();
        // Near or past the top/bottom edge: scroll the list along.
        let edge = crate::ui::s(24.);
        let dy = if pos.y < b.origin.y + edge {
            pos.y - (b.origin.y + edge)
        } else if pos.y > b.origin.y + b.size.height - edge {
            pos.y - (b.origin.y + b.size.height - edge)
        } else {
            px(0.)
        };
        if dy != px(0.) {
            let handle = self.scroll.0.borrow().base_handle.clone();
            let max = handle.max_offset().y;
            let y = (off.y - dy * 0.5).min(px(0.)).max(-max);
            handle.set_offset(point(off.x, y));
        }
        let cur = self.to_content(pos);
        let Some(band) = self.band.as_mut() else { return };
        band.cur = cur;
        if !band.live {
            let d = band.cur - band.start;
            if f32::from(d.x).abs() < 4. && f32::from(d.y).abs() < 4. {
                return;
            }
            band.live = true;
            self.pending_collapse = None;
            self.clear_hover_card(cx);
        }
        self.apply_band(cx);
    }

    /// Selects the rows the band touches.
    fn apply_band(&mut self, cx: &mut Context<Self>) {
        let Some(band) = self.band.as_ref() else { return };
        let (x0, x1) = (band.start.x.min(band.cur.x), band.start.x.max(band.cur.x));
        let (y0, y1) = (band.start.y.min(band.cur.y), band.start.y.max(band.cur.y));
        let level = self.level();
        let row_h = self.row_height();
        let first = (f32::from(y0) / row_h).floor().max(0.) as usize;
        let last = (f32::from(y1) / row_h).floor().max(0.) as usize;
        let mut rows: Vec<usize> = Vec::new();
        if self.in_timeline() {
            rows = self.timeline_band((f32::from(x0), f32::from(x1)), (f32::from(y0), f32::from(y1)));
        } else if level.kind == ViewKind::Details {
            for d in first..=last.min(self.listing.display.len().saturating_sub(1)) {
                if let Some(Disp::Item(row)) = self.listing.display.get(d).copied() {
                    rows.push(row);
                }
            }
        } else {
            let stride = level.cell_w + crate::ui::sf(4.);
            for l in first..=last.min(self.lines.len().saturating_sub(1)) {
                let Some(Line::Items(a, b)) = self.lines.get(l).copied() else { continue };
                for (j, disp) in (a..b).enumerate() {
                    let cx0 = px(crate::ui::sf(4.) + j as f32 * stride);
                    let cx1 = cx0 + px(level.cell_w);
                    if cx1 < x0 || cx0 > x1 {
                        continue;
                    }
                    if let Some(Disp::Item(row)) = self.listing.display.get(disp).copied() {
                        rows.push(row);
                    }
                }
            }
        }
        let in_band: Vec<String> = rows
            .iter()
            .filter_map(|&r| {
                let e = self.listing.entry(r)?;
                (!is_parent_entry(e)).then(|| e.key())
            })
            .collect();
        let sel = apply_band_selection(&band.base, &in_band, band.ctrl, band.shift);
        if sel != self.selected {
            self.selected = sel;
            self.refresh_sel_stats();
            cx.emit(PaneEvent::SelectionChanged);
        }
        if let Some(&r) = rows.last() {
            self.cursor = Some(r);
            self.cursor_shown = true;
        }
        cx.notify();
    }

    pub(super) fn end_band(&mut self, cx: &mut Context<Self>) {
        if self.band.take().is_some_and(|b| b.live) {
            cx.notify();
        }
    }

    /// Vertical scrollbar over the right edge of the list (table and grid):
    /// always visible when the content does not fit, draggable, a click on the
    /// track jumps there. Colours come from the theme's scrollbar tokens.
    pub(super) fn render_list_scrollbar(&self) -> AnyElement {
        if !LIST_SCROLLBAR.load(std::sync::atomic::Ordering::Relaxed) {
            return div().into_any_element();
        }
        self.render_list_scrollbar_inner().into_any_element()
    }

    fn render_list_scrollbar_inner(&self) -> impl IntoElement {
        use gpui_kit::component::scroll::{Scrollbar, ScrollbarMode};
        let track = crate::ui::s(LIST_SCROLL_W);
        Scrollbar::vertical(&self.scroll).id("list-scrollbar").mode(ScrollbarMode::Always).styles(move |st| {
            st.track(|t| t.width(track))
                .track_hover(|t| t.width(track))
                .track_active(|t| t.width(track))
                .thumb(|t| t.width(crate::ui::s(6.)).inset(crate::ui::s(4.)).radius(crate::ui::s(3.)).min_length(crate::ui::s(32.)))
                .thumb_hover(|t| t.width(crate::ui::s(8.)).inset(crate::ui::s(3.)).radius(crate::ui::s(4.)).min_length(crate::ui::s(32.)))
                .thumb_active(|t| t.width(crate::ui::s(8.)).inset(crate::ui::s(3.)).radius(crate::ui::s(4.)).min_length(crate::ui::s(32.)))
        })
    }

    /// Starts middle-button autoscroll with the anchor at `pos`.
    pub(super) fn start_autoscroll(&mut self, pos: Point<Pixels>, window: &mut Window, cx: &mut Context<Self>) {
        if !AUTOSCROLL.load(std::sync::atomic::Ordering::Relaxed) {
            return;
        }
        self.band = None;
        self.clear_hover_card(cx);
        self.autoscroll = Some(AutoScroll { anchor: pos, held: true, moved: false, last_tick: Instant::now() });
        self._autoscroll_task = Some(cx.spawn_in(window, async move |this, cx| {
            loop {
                cx.background_executor().timer(Duration::from_millis(16)).await;
                let alive = this.update_in(cx, |this, window, cx| this.autoscroll_tick(window, cx));
                if !matches!(alive, Ok(true)) {
                    break;
                }
            }
        }));
        cx.notify();
    }

    pub(super) fn stop_autoscroll(&mut self, cx: &mut Context<Self>) {
        if self.autoscroll.take().is_some() {
            self._autoscroll_task = None;
            cx.notify();
        }
    }

    /// The middle button went up: a drag-and-release ends autoscroll, a plain
    /// click leaves it running until the next click.
    pub(super) fn autoscroll_middle_up(&mut self, cx: &mut Context<Self>) {
        let Some(a) = self.autoscroll.as_mut() else { return };
        if !a.held {
            return;
        }
        a.held = false;
        if a.moved {
            self.stop_autoscroll(cx);
        }
    }

    /// One frame of autoscroll; false when it ended.
    fn autoscroll_tick(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let Some(mut a) = self.autoscroll else { return false };
        if !window.is_window_active() {
            self.stop_autoscroll(cx);
            return false;
        }
        let now = Instant::now();
        let dt = now.duration_since(a.last_tick).as_secs_f32().min(0.1);
        a.last_tick = now;
        let dead = crate::ui::sf(AUTOSCROLL_DEAD);
        let dist = f32::from(window.mouse_position().y - a.anchor.y);
        if a.held && dist.abs() > dead {
            a.moved = true;
        }
        self.autoscroll = Some(a);
        let v = autoscroll_speed(dist, dead);
        if v != 0. {
            let handle = self.scroll.0.borrow().base_handle.clone();
            let off = handle.offset();
            let max = handle.max_offset().y;
            let y = (off.y - px(v * dt)).min(px(0.)).max(-max);
            if y != off.y {
                handle.set_offset(point(off.x, y));
            }
        }
        // The marker's arrows follow the pointer, so repaint every frame.
        cx.notify();
        true
    }

    /// The anchor marker; also holds the window-level listeners that end
    /// autoscroll (any click, Escape, middle release after a drag).
    pub(super) fn render_autoscroll(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let a = self.autoscroll?;
        let theme = cx.theme();
        let (fg, bg, accent) = (theme.muted_foreground, theme.background, theme.primary);
        let pane = cx.entity();
        let dead = crate::ui::sf(AUTOSCROLL_DEAD);
        // Deferred: painted over rows and the header, which covered it as a
        // plain child of the pane.
        Some(
            deferred(canvas(|_, _, _| (), move |_, _, window, _| {
                window.set_window_cursor_style(CursorStyle::ResizeUpDown);
                let (r, c) = (crate::ui::sf(11.), a.anchor);
                let ring = Bounds::from_corners(point(c.x - px(r), c.y - px(r)), point(c.x + px(r), c.y + px(r)));
                window.paint_quad(quad(ring, px(r), bg.opacity(0.9), px(1.5), fg, BorderStyle::Solid));
                let d = crate::ui::sf(2.);
                let dot = Bounds::from_corners(point(c.x - px(d), c.y - px(d)), point(c.x + px(d), c.y + px(d)));
                window.paint_quad(quad(dot, px(d), fg, px(0.), fg, BorderStyle::Solid));
                // Arrows: the one in the scroll direction is highlighted.
                let dist = f32::from(window.mouse_position().y - a.anchor.y);
                for up in [true, false] {
                    let active = if up { dist < -dead } else { dist > dead };
                    let sign = if up { -1. } else { 1. };
                    let (w, h, gap) = (crate::ui::sf(4.), crate::ui::sf(3.5), crate::ui::sf(5.));
                    let base = c.y + px(sign * gap);
                    let tip = c.y + px(sign * (gap + h));
                    let mut path = gpui_kit::PathBuilder::fill();
                    path.move_to(point(c.x - px(w), base));
                    path.line_to(point(c.x + px(w), base));
                    path.line_to(point(c.x, tip));
                    path.line_to(point(c.x - px(w), base));
                    if let Ok(path) = path.build() {
                        window.paint_path(path, if active { accent } else { fg });
                    }
                }
                window.on_mouse_event({
                    let pane = pane.clone();
                    move |ev: &MouseDownEvent, phase, _, cx| {
                        if phase.capture() {
                            // The click only ends autoscroll; it does not reach the files.
                            pane.update(cx, |p, cx| p.stop_autoscroll(cx));
                            cx.stop_propagation();
                        }
                        let _ = ev;
                    }
                });
                window.on_mouse_event({
                    let pane = pane.clone();
                    move |ev: &MouseUpEvent, phase, _, cx| {
                        if phase.capture() && ev.button == MouseButton::Middle {
                            pane.update(cx, |p, cx| p.autoscroll_middle_up(cx));
                        }
                    }
                });
                window.on_key_event({
                    let pane = pane;
                    move |ev: &KeyDownEvent, phase, _, cx| {
                        if phase.capture() && ev.keystroke.key == "escape" {
                            pane.update(cx, |p, cx| p.stop_autoscroll(cx));
                            cx.stop_propagation();
                        }
                    }
                });
            })
            .absolute()
            .size_full())
            .with_priority(gpui_kit::base::POPUP_PRIORITY)
            .into_any_element(),
        )
    }

    /// The band rectangle over the list, clipped to it.
    pub(super) fn render_band(&self, cx: &App) -> Option<AnyElement> {
        let band = self.band.as_ref().filter(|b| b.live)?;
        let (b, off) = self.list_geometry();
        let top_pad = self.list_top_pad();
        let to_win = |p: Point<Pixels>| point(p.x + b.origin.x + off.x, p.y + b.origin.y + off.y + top_pad);
        let (a, c) = (to_win(band.start), to_win(band.cur));
        let clamp_x = |x: Pixels| x.max(b.origin.x).min(b.origin.x + b.size.width);
        let clamp_y = |y: Pixels| y.max(b.origin.y).min(b.origin.y + b.size.height);
        let origin = point(clamp_x(a.x.min(c.x)), clamp_y(a.y.min(c.y)));
        let corner = point(clamp_x(a.x.max(c.x)), clamp_y(a.y.max(c.y)));
        let rect = Bounds::from_corners(origin, corner);
        let color = cx.theme().primary;
        Some(
            canvas(|_, _, _| (), move |_, _, window, _| {
                window.paint_quad(
                    quad(rect, crate::ui::s(2.), color.opacity(0.12), px(1.), color.opacity(0.7), BorderStyle::Solid),
                );
            })
            .absolute()
            .size_full()
            .into_any_element(),
        )
    }

    /// Mouse gestures (right button held + move). Registers window-level
    /// capture listeners so rows that stop propagation cannot hide the
    /// events, and paints the trail. Without a live gesture the events pass
    /// through untouched and the context menu opens on release as before.
    pub(super) fn render_gesture(&mut self, cx: &mut Context<Self>) -> Option<AnyElement> {
        if !crate::gesture::enabled() {
            return None;
        }
        let this = cx.entity();
        Some(
            canvas(
                |bounds, window, _| window.insert_hitbox(bounds, HitboxBehavior::Normal),
                move |_, hitbox, window, _| {
                    let e = this.clone();
                    window.on_mouse_event(move |ev: &MouseDownEvent, phase, window, cx| {
                        if phase != DispatchPhase::Capture {
                            return;
                        }
                        let hit = hitbox.is_hovered(window);
                        let (button, pos) = (ev.button, ev.position);
                        let swallow = e.update(cx, |pane, cx| pane.gesture_down(button, pos, hit, window, cx));
                        if swallow {
                            cx.stop_propagation();
                        }
                    });
                    let e = this.clone();
                    window.on_mouse_event(move |ev: &MouseMoveEvent, phase, _, cx| {
                        if phase != DispatchPhase::Capture {
                            return;
                        }
                        let (pressed, pos) = (ev.pressed_button, ev.position);
                        if e.update(cx, |pane, cx| pane.gesture_move(pressed, pos, cx)) {
                            cx.stop_propagation();
                        }
                    });
                    let e = this.clone();
                    window.on_mouse_event(move |ev: &MouseUpEvent, phase, window, cx| {
                        if phase != DispatchPhase::Capture || ev.button != MouseButton::Right {
                            return;
                        }
                        let (swallow, action) = e.update(cx, |pane, cx| pane.gesture_up(cx));
                        if let Some(action) = action {
                            window.dispatch_action(action, cx);
                        }
                        if swallow {
                            cx.stop_propagation();
                        }
                    });
                    let e = this;
                    window.on_key_event(move |ev: &KeyDownEvent, phase, _, cx| {
                        if phase == DispatchPhase::Capture
                            && ev.keystroke.key == "escape"
                            && e.update(cx, |pane, cx| pane.gesture_cancel(cx))
                        {
                            cx.stop_propagation();
                        }
                    });
                },
            )
            .absolute()
            .size_full()
            .into_any_element(),
        )
    }

    /// The gesture trail, painted after (over) everything else in the window:
    /// as a child of the pane it was covered by rows and the header. Opaque,
    /// with points closer than 2 px dropped, so overlapping segments of a
    /// translucent stroke no longer show as a double line.
    pub(super) fn render_gesture_trail(&self, cx: &App) -> Option<AnyElement> {
        let g = self.gesture.as_ref().filter(|g| g.rec.is_live() && !g.cancelled)?;
        let min = crate::ui::sf(2.);
        let mut trail: Vec<Point<Pixels>> = Vec::with_capacity(g.trail.len());
        for p in &g.trail {
            if trail.last().is_none_or(|l: &Point<Pixels>| {
                f32::from(p.x - l.x).hypot(f32::from(p.y - l.y)) >= min
            }) {
                trail.push(*p);
            }
        }
        if trail.len() < 2 {
            return None;
        }
        let color = cx.theme().primary;
        Some(
            deferred(
                canvas(|_, _, _| (), move |_, _, window, _| {
                    let mut path = PathBuilder::stroke(crate::ui::s(2.5));
                    path.move_to(trail[0]);
                    for p in &trail[1..] {
                        path.line_to(*p);
                    }
                    if let Ok(path) = path.build() {
                        window.paint_path(path, color);
                    }
                })
                .absolute()
                .size_full(),
            )
            .with_priority(gpui_kit::base::POPUP_PRIORITY)
            .into_any_element(),
        )
    }

    /// Small label near the pointer with the recognised gesture.
    pub(super) fn render_gesture_hint(&self, cx: &App) -> Option<AnyElement> {
        let g = self.gesture.as_ref().filter(|g| g.rec.is_live() && !g.cancelled)?;
        let strokes = g.rec.strokes();
        if strokes.is_empty() {
            return None;
        }
        let at = *g.trail.last()?;
        let text = match crate::gesture::lookup(strokes) {
            Some(def) => format!("{}  {}", crate::gesture::arrows(strokes), crate::gesture::label(def)),
            None => crate::gesture::arrows(strokes),
        };
        let theme = cx.theme();
        let card = div()
            .px_2()
            .py_1()
            .rounded_md()
            .text_xs()
            .bg(theme.popover)
            .text_color(theme.popover_foreground)
            .border_1()
            .border_color(theme.border)
            .child(text);
        Some(
            deferred(
                anchored()
                    .position(point(at.x + crate::ui::s(16.), at.y + crate::ui::s(20.)))
                    .snap_to_window_with_margin(crate::ui::s(8.))
                    .anchor(Anchor::TopLeft)
                    .child(card),
            )
            .with_priority(gpui_kit::base::POPUP_PRIORITY)
            .into_any_element(),
        )
    }

    /// Right/left press. Returns true to swallow the event.
    fn gesture_down(
        &mut self,
        button: MouseButton,
        pos: Point<Pixels>,
        hit: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        match button {
            MouseButton::Right => {
                self.gesture = None;
                if hit && self.ctx_menu.is_none() && self.band.is_none() && self.resizing.is_none() {
                    self.gesture = Some(Gesture {
                        rec: crate::gesture::Recognizer::new(f32::from(pos.x), f32::from(pos.y), crate::ui::scale()),
                        trail: vec![pos],
                        cancelled: false,
                    });
                    self.focus(window, cx);
                }
                false
            }
            MouseButton::Left => match self.gesture.as_mut() {
                Some(g) if g.rec.is_live() => {
                    g.cancelled = true;
                    cx.notify();
                    true
                }
                Some(_) => {
                    self.gesture = None;
                    false
                }
                None => false,
            },
            _ => false,
        }
    }

    /// Pointer move; returns true while a live gesture owns the pointer.
    fn gesture_move(&mut self, pressed: Option<MouseButton>, pos: Point<Pixels>, cx: &mut Context<Self>) -> bool {
        let Some(g) = self.gesture.as_mut() else { return false };
        // The button was released outside the window: forget the gesture.
        if pressed.is_none() {
            self.gesture = None;
            cx.notify();
            return false;
        }
        let was_live = g.rec.is_live();
        g.rec.feed(f32::from(pos.x), f32::from(pos.y));
        if !g.rec.is_live() {
            return false;
        }
        let far_enough = g.trail.last().is_none_or(|l| {
            f32::from(l.x - pos.x).hypot(f32::from(l.y - pos.y)) >= crate::ui::sf(3.)
        });
        if far_enough && g.trail.len() < 1024 {
            g.trail.push(pos);
        }
        if !was_live {
            self.clear_hover_card(cx);
        }
        cx.notify();
        true
    }

    /// Right release. Returns (swallow the event, action to run).
    fn gesture_up(&mut self, cx: &mut Context<Self>) -> (bool, Option<Box<dyn Action>>) {
        let Some(g) = self.gesture.take() else { return (false, None) };
        if !g.rec.is_live() {
            return (false, None);
        }
        cx.notify();
        let action = if g.cancelled {
            None
        } else {
            crate::gesture::lookup(g.rec.strokes()).and_then(crate::gesture::make_action)
        };
        (true, action)
    }

    /// Escape during a live gesture: the release will do nothing.
    fn gesture_cancel(&mut self, cx: &mut Context<Self>) -> bool {
        match self.gesture.as_mut() {
            Some(g) if g.rec.is_live() && !g.cancelled => {
                g.cancelled = true;
                cx.notify();
                true
            }
            _ => false,
        }
    }

    /// Ctrl+click: toggles one row without touching the rest.
    pub(super) fn toggle_row(&mut self, row: usize, cx: &mut Context<Self>) {
        let Some(entry) = self.listing.entry(row) else { return };
        if is_parent_entry(entry) {
            return;
        }
        let name = entry.key();
        if !self.selected.remove(&name) {
            self.selected.insert(name);
        }
        self.cursor = Some(row);
        self.cursor_shown = true;
        self.anchor = Some(row);
        self.refresh_sel_stats();
        self.schedule_read_ahead(Some(row), cx);
        cx.emit(PaneEvent::SelectionChanged);
        cx.notify();
    }
}

/// Width reserved at the right of the list for the scrollbar (design px).
pub(super) const LIST_SCROLL_W: f32 = 14.;
/// Autoscroll: mouse distance from the anchor (design px) that does not scroll.
const AUTOSCROLL_DEAD: f32 = 10.;

/// Middle-button autoscroll state (like browsers and Explorer).
#[derive(Clone, Copy)]
pub(super) struct AutoScroll {
    /// Where the middle button went down, in window coordinates.
    pub(super) anchor: Point<Pixels>,
    /// The middle button is still down: moving away and releasing ends it.
    pub(super) held: bool,
    /// The pointer left the dead zone while held (release then ends it).
    pub(super) moved: bool,
    pub(super) last_tick: Instant,
}

/// Scroll speed in pixels per second for a pointer `dist` pixels (signed,
/// positive = below the anchor) from the anchor, both in real pixels: zero
/// inside the dead zone, then growing smoothly (linear plus a quadratic term).
fn autoscroll_speed(dist: f32, dead: f32) -> f32 {
    let excess = (dist.abs() - dead).max(0.);
    if excess == 0. {
        return 0.;
    }
    let v = (excess * 6. + excess * excess * 0.05).min(5000.);
    v.copysign(dist)
}

/// Rubber-band selection state. Points are in list content coordinates
/// (scroll offset removed), so the band survives scrolling.
/// A right-button press that may turn into a mouse gesture.
pub(super) struct Gesture {
    pub(super) rec: crate::gesture::Recognizer,
    /// Pointer path in window coordinates (thinned), for the trail.
    pub(super) trail: Vec<Point<Pixels>>,
    /// Cancelled by Escape or the left button: the release does nothing.
    pub(super) cancelled: bool,
}

pub(super) struct Band {
    pub(super) start: Point<Pixels>,
    pub(super) cur: Point<Pixels>,
    /// Selection at press for Shift and Ctrl. Plain drags ignore the prior selection.
    pub(super) base: HashSet<String>,
    /// Ctrl held at the press: items in the band toggle membership in `base`.
    pub(super) ctrl: bool,
    /// Shift held at the press: items in the band are added to `base`.
    pub(super) shift: bool,
    pub(super) live: bool,
}

/// Selection the band leaves behind: plain replaces the selection, Shift adds
/// to `base`, Ctrl toggles every item in the band relative to `base`.
pub(super) fn apply_band_selection(base: &HashSet<String>, in_band: &[String], ctrl: bool, shift: bool) -> HashSet<String> {
    if ctrl {
        let mut sel = base.clone();
        for key in in_band {
            if !sel.remove(key) {
                sel.insert(key.clone());
            }
        }
        sel
    } else if shift {
        let mut sel = base.clone();
        sel.extend(in_band.iter().cloned());
        sel
    } else {
        in_band.iter().cloned().collect()
    }
}
