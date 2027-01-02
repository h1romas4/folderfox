//! Video, loupe and video bar rendering.

use super::*;

/// Speaker icons (Lucide volume-2 / volume-x, ISC). Embedded as data: the
/// asset crate ships only its default icon list, without these.
const VOLUME_ON_SVG: &[u8] = br#"<svg xmlns="http://www.w3.org/2000/svg" width="24" height="24" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><path d="M11 4.702a.705.705 0 0 0-1.203-.498L6.413 7.587A1.4 1.4 0 0 1 5.416 8H3a1 1 0 0 0-1 1v6a1 1 0 0 0 1 1h2.416a1.4 1.4 0 0 1 .997.413l3.383 3.384A.705.705 0 0 0 11 19.298z"/><path d="M16 9a5 5 0 0 1 0 6"/><path d="M19.364 18.364a9 9 0 0 0 0-12.728"/></svg>"#;
const VOLUME_OFF_SVG: &[u8] = br#"<svg xmlns="http://www.w3.org/2000/svg" width="24" height="24" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><path d="M11 4.702a.705.705 0 0 0-1.203-.498L6.413 7.587A1.4 1.4 0 0 1 5.416 8H3a1 1 0 0 0-1 1v6a1 1 0 0 0 1 1h2.416a1.4 1.4 0 0 1 .997.413l3.383 3.384A.705.705 0 0 0 11 19.298z"/><line x1="22" x2="16" y1="9" y2="15"/><line x1="16" x2="22" y1="9" y2="15"/></svg>"#;

impl Preview {
    /// The playing video: frames sized to the box, click to pause, a seek
    /// bar, time and volume.
    pub(super) fn render_video(&self, v: &VideoState, hints: bool, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme();
        let (muted, border, primary) = (theme.muted_foreground, theme.border, theme.primary);
        let s = v.player.state();
        let sf = window.scale_factor();
        let (bw, bh) = v.frame_box.get();
        if bw > 0. && bh > 0. {
            v.player.set_size((bw * sf) as u32, (bh * sf) as u32);
        }
        let cell = v.frame_box.clone();
        let picture = match (&v.image, &v.poster) {
            (_, Some(cover)) if v.audio => img(cover.clone()).size_full().object_fit(ObjectFit::Contain).into_any_element(),
            _ if v.audio => Icon::empty().path("icons/music.svg").size_16().text_color(muted).into_any_element(),
            (Some(image), _) => img(image.clone()).size_full().object_fit(ObjectFit::Contain).into_any_element(),
            (None, _) => div().text_sm().text_color(muted).child(tr("Загрузка…")).into_any_element(),
        };
        let (audio, bare) = (v.audio, v.audio && v.poster.is_none());
        let cover_ratio = v.compact_cover().map(|cover| cover_aspect_ratio(cover));
        let frac = if s.duration > 0. { (s.pos / s.duration).clamp(0., 1.) as f32 } else { 0. };
        let duration = s.duration;
        let bar_box = v.bar_box.clone();
        let bar_cell = bar_box.clone();
        let time = format!("{} / {}", format_duration(s.pos as u64), format_duration(s.duration as u64));
        let volume = s.volume.clamp(0., 100.).max(0.);
        let _shown_vol = if v.scrubbing { s.volume } else { v.volume };
        v_flex()
            .when(cover_ratio.is_none(), |d| d.flex_1().min_h(crate::ui::s(160.)))
            .gap_1()
            .when(cover_ratio.is_some(), |d| d.pt_2())
            .child(
                div()
                    .id("video")
                    .debug_selector(|| "preview-video-cover".into())
                    .relative()
                    // Music without a cover: a note sign, not a whole black screen.
                    .when(!bare && cover_ratio.is_none(), |d| d.flex_1())
                    .when(bare, |d| d.h(crate::ui::s(140.)))
                    .w_full()
                    .when_some(cover_ratio, |d, ratio| d.aspect_ratio(ratio).flex_shrink_0())
                    .when(cover_ratio.is_some(), |d| d.mb_2())
                    .when(cover_ratio.is_none(), |d| d.min_h(crate::ui::s(120.)))
                    .when(!audio, |d| d.bg(gpui_kit::black()))
                    .when(!self.quick, |d| d.rounded_md())
                    .overflow_hidden()
                    .flex()
                    .items_center()
                    .justify_center()
                    .cursor_pointer()
                    .child(
                        canvas(
                            move |b, window, _| {
                                let size = (f32::from(b.size.width), f32::from(b.size.height));
                                if cell.get() != size {
                                    cell.set(size);
                                    window.refresh();
                                }
                            },
                            |_, _, _, _| {},
                        )
                        .absolute()
                        .size_full(),
                    )
                    .child(picture)
                    .on_click(cx.listener(|this, _, _, cx| {
                        if let Content::Video(v) = &this.content {
                            v.player.toggle_pause();
                        }
                        cx.notify();
                    })),
            )
            .child(
                h_flex()
                    .debug_selector(|| "preview-video-controls".into())
                    .gap_2()
                    .items_center()
                    .when(self.quick, |d| d.h(crate::ui::s(LOOK_BAR_H)).px_3())
                    .child(
                        // Plain buttons, not ghost: on the dark bar a ghost
                        // button looked transparent.
                        Button::new("video-play")
                            .small()
                            .icon(if s.paused { IconName::Play } else { IconName::Pause })
                            .named_tooltip(if s.paused { tr("Продолжить") } else { tr("Пауза") })
                            .on_click(cx.listener(|this, _, _, cx| {
                                if let Content::Video(v) = &this.content {
                                    v.player.toggle_pause();
                                }
                                cx.notify();
                            })),
                    )
                    .child(
                        div()
                            .id("video-seek")
                            .relative()
                            .flex_1()
                            .h(crate::ui::s(14.))
                            .flex()
                            .items_center()
                            .cursor_pointer()
                            .child(
                                canvas(move |b, _, _| bar_cell.set(b), |_, _, _, _| {}).absolute().size_full(),
                            )
                            .child(
                                div()
                                    .w_full()
                                    .h(crate::ui::s(4.))
                                    .rounded_full()
                                    .bg(border)
                                    .child(div().h_full().rounded_full().bg(primary).w(relative(frac))),
                            )
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(move |this, ev: &MouseDownEvent, _, cx| {
                                    let b = this.content_video_bar().unwrap_or_else(|| bar_box.get());
                                    let w = f32::from(b.size.width);
                                    if let Content::Video(v) = &mut this.content {
                                        v.scrubbing = true;
                                        if w > 0. && duration > 0. {
                                            let x = (f32::from(ev.position.x - b.origin.x) / w).clamp(0., 1.);
                                            v.player.seek(duration * x as f64);
                                        }
                                    }
                                    cx.stop_propagation();
                                    cx.notify();
                                }),
                            )
                            .on_mouse_move(cx.listener(|this, ev: &MouseMoveEvent, _, cx| {
                                let Content::Video(v) = &mut this.content else { return };
                                if !v.scrubbing {
                                    return;
                                }
                                if ev.pressed_button != Some(MouseButton::Left) {
                                    v.scrubbing = false;
                                    return;
                                }
                                let b = v.bar_box.get();
                                let w = f32::from(b.size.width);
                                let dur = v.player.state().duration;
                                if w > 0. && dur > 0. {
                                    let x = (f32::from(ev.position.x - b.origin.x) / w).clamp(0., 1.);
                                    v.player.seek(dur * x as f64);
                                    cx.notify();
                                }
                            }))
                            .on_mouse_up(
                                MouseButton::Left,
                                cx.listener(|this, _, _, cx| {
                                    if let Content::Video(v) = &mut this.content {
                                        v.scrubbing = false;
                                        cx.notify();
                                    }
                                }),
                            ),
                    )
                    .child(div().text_xs().text_color(muted).child(time))
                    .child(
                        // Plain buttons, not ghost: on the dark bar a ghost
                        // button looked transparent.
                        Button::new("video-mute")
                            .small()
                            .icon(Icon::default().data(if s.muted || volume <= 0. { VOLUME_OFF_SVG } else { VOLUME_ON_SVG }))
                            .named_tooltip(if s.muted || volume <= 0. { tr("Звук") } else { tr("Без звука") })
                            .on_click(cx.listener(|this, _, _, cx| {
                                if let Content::Video(v) = &this.content {
                                    v.player.toggle_mute();
                                }
                                cx.notify();
                            })),
                    )
                    .child(
                        div()
                            .id("video-volume")
                            .text_xs()
                            .text_color(muted)
                            .w(crate::ui::s(34.))
                            .child(format!("{}%", volume.round()))
                            // The wheel over the number changes the volume.
                            .on_scroll(cx.listener(move |this, ev: &ScrollEvent, _, cx| {
                                let dy = f32::from(ev.delta.pixel_delta(px(20.)).y);
                                if let Content::Video(v) = &mut this.content {
                                    let base = v.player.state().volume;
                                    let next = (base + if dy > 0. { 5. } else { -5. }).clamp(0., 100.);
                                    LAST_VOLUME.store(next as u32, Ordering::Relaxed);
                                    v.volume = next;
                                    v.player.set_volume(next);
                                }
                                cx.stop_propagation();
                                cx.notify();
                            })),
                    ),
            )
            .when_some(v.caption.clone(), |d, (text, _)| {
                d.child(self.selectable_text(text, Vec::new(), cx))
            })
            .when(hints, |d| {
                d.child(div().text_xs().text_color(muted).child(if audio {
                    tr("Клик по обложке — пауза · колесо над громкостью — громче/тише")
                } else {
                    tr("Клик по кадру — пауза · колесо над громкостью — громче/тише")
                }))
            })
            .into_any_element()
    }

    /// A picture with a magnifier: the wheel zooms at the cursor, dragging
    /// pans, a double click switches between fitted and 1:1.
    pub(super) fn render_loupe(&self, image: &Arc<RenderImage>, hints: bool, cx: &mut Context<Self>) -> AnyElement {
        let muted = cx.theme().muted_foreground;
        let size = image.size(0);
        let (iw, ih) = (size.width.0.max(1) as f32, size.height.0.max(1) as f32);
        let bounds = self.loupe_box.get();
        let (bw, bh) = (f32::from(bounds.size.width), f32::from(bounds.size.height));
        let allow_grow = self.loupe_source().is_some();
        let mut l = self.loupe;
        if l.zoomed() && bw > 0. && bh > 0. {
            l.off = clamp_loupe_off(l.off, (iw, ih), (bw, bh), l.scale, allow_grow);
        }
        let cell = self.loupe_box.clone();
        let photo_inspector = !self.quick && matches!(self.content, Content::Picture(_));
        let hint = if l.zoomed() {
            trf("Увеличение ×{} · двойной клик — вписать", &[&fs::decimal(f64::from(l.scale), 1)])
        } else {
            tr("Колесо — лупа · двойной клик — 1:1").to_string()
        };
        let frame = div()
            .id("loupe")
            .relative()
            .w_full()
            .flex_1()
            .min_h(crate::ui::s(120.))
            .overflow_hidden()
            .when(l.zoomed(), |d| d.cursor_grab())
            .when(photo_inspector, |d| d.group("preview-photo-hover"))
            .child(
                canvas(
                    move |b, window, _| {
                        if cell.get() != b {
                            cell.set(b);
                            window.refresh();
                        }
                    },
                    |_, _, _, _| {},
                )
                .absolute()
                .size_full(),
            );
        let mut sharp = None;
        let picture = if bw > 0. && bh > 0. {
            let (left, top, w, h) = placement((iw, ih), (bw, bh), &l, allow_grow);
            // The sharp part, where it lies now (also while a newer one renders).
            if let Some(d) = &self.detail {
                let r = d.region;
                sharp = Some(
                    img(d.image.clone())
                        .absolute()
                        .left(px(left + r[0] * w))
                        .top(px(top + r[1] * h))
                        .w(px((r[2] - r[0]) * w))
                        .h(px((r[3] - r[1]) * h))
                        .into_any_element(),
                );
            }
            img(image.clone())
                .absolute()
                .left(px(left))
                .top(px(top))
                .w(px(w))
                .h(px(h))
                .into_any_element()
        } else {
            img(image.clone()).size_full().object_fit(ObjectFit::Contain).into_any_element()
        };
        v_flex()
            .flex_1()
            .w_full()
            .min_h(crate::ui::s(120.))
            .gap_1()
            .child(
                frame
                    .child(checkerboard((iw, ih), l, allow_grow, cx))
                    .child(picture)
                    .children(sharp)
                    .when(photo_inspector, |d| {
                        d.child(
                            h_flex()
                                .absolute()
                                .right(crate::ui::s(8.))
                                .bottom(crate::ui::s(8.))
                                .gap_1()
                                .items_center()
                                .px_2()
                                .py_1()
                                .rounded_full()
                                .bg(cx.theme().secondary.opacity(0.82))
                                .border_1()
                                .border_color(cx.theme().border)
                                .text_xs()
                                .text_color(muted)
                                .opacity(0.)
                                .group_hover("preview-photo-hover", |s| s.opacity(1.))
                                .child(Icon::new(IconName::Search).size_3())
                                .child(hint.clone()),
                        )
                    })
                    .on_scroll(cx.listener(move |this, ev: &ScrollEvent, _, cx| {
                        let dy = -f32::from(ev.delta.pixel_delta(px(20.)).y);
                        let b = this.loupe_box.get();
                        let bw = f32::from(b.size.width);
                        let bh = f32::from(b.size.height);
                        let c = (
                            f32::from(ev.position.x - b.origin.x) - bw / 2.,
                            f32::from(ev.position.y - b.origin.y) - bh / 2.,
                        );
                        this.zoom_loupe((1. + dy * 0.004).clamp(0.5, 2.), c, (iw, ih), (bw, bh));
                        cx.stop_propagation();
                        cx.notify();
                    }))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, ev: &MouseDownEvent, _, cx| {
                            let b = this.loupe_box.get();
                            let bw = f32::from(b.size.width);
                            let bh = f32::from(b.size.height);
                            if bw <= 0. || bh <= 0. {
                                return;
                            }
                            let c = (
                                f32::from(ev.position.x - b.origin.x) - bw / 2.,
                                f32::from(ev.position.y - b.origin.y) - bh / 2.,
                            );
                            if ev.click_count == 2 {
                                if this.loupe.zoomed() {
                                    this.loupe = Loupe::default();
                                } else {
                                    // 1:1 pixels, or twice the size for small pictures.
                                    let fit = loupe_fit((iw, ih), (bw, bh), allow_grow);
                                    let target = if fit < 0.99 { 1. / fit } else { 2. };
                                    this.zoom_loupe(target, c, (iw, ih), (bw, bh));
                                }
                            } else if this.loupe.zoomed() {
                                this.loupe.off = clamp_loupe_off(this.loupe.off, (iw, ih), (bw, bh), this.loupe.scale, allow_grow);
                                this.loupe.drag = Some((ev.position, this.loupe.off));
                            }
                            cx.notify();
                        }),
                    )
                    .on_mouse_up(
                        MouseButton::Left,
                        cx.listener(|this, _, _, _| this.loupe.drag = None),
                    )
                    .on_mouse_move(cx.listener(move |this, ev: &MouseMoveEvent, _, cx| {
                        let Some((start, off)) = this.loupe.drag else { return };
                        if ev.pressed_button != Some(MouseButton::Left) {
                            this.loupe.drag = None;
                            return;
                        }
                        let raw = (off.0 + f32::from(ev.position.x - start.x), off.1 + f32::from(ev.position.y - start.y));
                        let b = this.loupe_box.get();
                        let allow_grow = this.loupe_source().is_some();
                        this.loupe.off = clamp_loupe_off(
                            raw,
                            (iw, ih),
                            (f32::from(b.size.width), f32::from(b.size.height)),
                            this.loupe.scale,
                            allow_grow,
                        );
                        cx.notify();
                    })),
            )
            .when(hints && !photo_inspector, |d| {
                d.child(div().text_xs().text_color(muted).child(hint.clone()))
            })
            .into_any_element()
    }

    fn content_video_bar(&self) -> Option<Bounds<Pixels>> {
        if let Content::Video(v) = &self.content {
            Some(v.bar_box.get())
        } else {
            None
        }
    }

    /// Multiplies the magnification by `factor` keeping the point `c`
    /// (relative to the box centre) under the cursor.
    fn zoom_loupe(&mut self, factor: f32, c: (f32, f32), image_sz: (f32, f32), box_sz: (f32, f32)) {
        let old = self.loupe.scale.max(1.);
        let new = (old * factor).clamp(1., 64.);
        let k = new / old;
        let (ox, oy) = self.loupe.off;
        self.loupe.scale = new;
        let off = if new <= 1.001 { (0., 0.) } else { (c.0 - (c.0 - ox) * k, c.1 - (c.1 - oy) * k) };
        let allow_grow = self.loupe_source().is_some();
        self.loupe.off = clamp_loupe_off(off, image_sz, box_sz, new, allow_grow);
    }
}
