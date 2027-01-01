//! Drawing of the disk view.

use super::*;

impl DiskView {
    fn render_bar(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        for image in self.retired_pictures.drain(..) {
            let _ = window.drop_image(image);
        }
        let input = self.filter_input(window, cx);
        let border = cx.theme().border;
        let ready = self.tree.is_some();
        let choice = |id: &'static str, icon: Lucide, tip: &'static str, on: bool| {
            Button::new(id).ghost().small().icon(icon).named_tooltip(tip).selected(on).disabled(!ready)
        };
        h_flex()
            .h(s(36.))
            .flex_shrink_0()
            .px_2()
            .gap_1()
            .items_center()
            .border_b_1()
            .border_color(border)
            .child(choice("du-map", Lucide::LayoutDashboard, tr("Карта"), self.shape == Shape::Map).on_click(
                cx.listener(|this, _, _, cx| {
                    this.set_look(Shape::Map, this.tint, cx);
                }),
            ))
            .child(choice("du-rings", Lucide::ChartPie, tr("Кольца"), self.shape == Shape::Rings).on_click(
                cx.listener(|this, _, _, cx| {
                    this.set_look(Shape::Rings, this.tint, cx);
                }),
            ))
            .child(div().w(px(1.)).h(s(16.)).mx_1().bg(border))
            .child(choice("du-kind", Lucide::Shapes, tr("Цвет по содержимому"), self.tint == Tint::Kind).on_click(
                cx.listener(|this, _, _, cx| this.set_look(this.shape, Tint::Kind, cx)),
            ))
            .child(choice("du-age", Lucide::CalendarClock, tr("Цвет по возрасту"), self.tint == Tint::Age).on_click(
                cx.listener(|this, _, _, cx| this.set_look(this.shape, Tint::Age, cx)),
            ))
            .child(div().flex_1())
            .when(self.hashing.is_some(), |d| {
                d.child(div().min_w_0().truncate().text_xs().text_color(cx.theme().muted_foreground).child(tr("Сравниваю файлы…")))
            })
            .child(
                div()
                    .id("du-filter-help")
                    .w(s(290.))
                    .min_w_0()
                    .tooltip(|window, cx| {
                        gpui_kit::component::tooltip::Tooltip::new(tr("Фильтр: *.mp4 >1GB >2y :duplicates")).build(window, cx)
                    })
                    .child(Input::new(&input).small().cleanable(true).disabled(!ready)),
            )
    }

    /// The choice is remembered for the next analysis.
    fn set_look(&mut self, shape: Shape, tint: Tint, cx: &mut Context<Self>) {
        (self.shape, self.tint) = (shape, tint);
        self.hover_cat = None;
        let mut general = crate::settings::General::get(cx);
        general.ui.disk_rings = shape == Shape::Rings;
        general.ui.disk_by_age = tint == Tint::Age;
        crate::settings::set_general(general, cx);
        if matches!(self.lit, Lit::Kind(_) | Lit::Age(_)) {
            self.lit = self.found.clone().map_or(Lit::All, Lit::Nodes);
        }
        cx.notify();
    }

    fn render_picture(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let (primary, fg, frame_bg) = (theme.primary, theme.foreground, theme.sidebar);
        let muted = theme.muted_foreground;
        let (area, view) = (self.area.clone(), cx.entity().downgrade());
        let mut boxed = div()
            .id("du-picture")
            .relative()
            .flex_1()
            .min_h_0()
            .overflow_hidden()
            .child(
                canvas(
                    move |bounds, window, cx| {
                        if area.replace(bounds).size != bounds.size {
                            let view = view;
                            window.defer(cx, move |_, cx| drop(view.update(cx, |_, cx| cx.notify())));
                        }
                    },
                    |_, _, _, _| {},
                )
                .absolute()
                .inset_0(),
            )
            .on_mouse_move(cx.listener(|this, ev: &MouseMoveEvent, _, cx| {
                let over = this.node_at(ev.position);
                if over != this.hover {
                    this.hover = over;
                    cx.notify();
                }
            }))
            .on_hover(cx.listener(|this, over: &bool, _, cx| {
                if !over && this.hover.take().is_some() {
                    cx.notify();
                }
            }))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, ev: &MouseDownEvent, window, cx| {
                    this.focus.focus(window, cx);
                    match this.node_at(ev.position) {
                        Some(id) if ev.click_count >= 2 => {
                            // Not all the way down at once: into the folder of
                            // this one that holds the place.
                            let Some(tree) = this.tree.clone() else { return };
                            let into = std::iter::successors(Some(id), |i| tree.parent(*i))
                                .take_while(|i| *i != this.at)
                                .last()
                                .unwrap_or(id);
                            this.enter(into, window, cx);
                        }
                        Some(id) => this.select(id, ev.modifiers.secondary(cx), cx),
                        // The middle of the rings leads up.
                        None if this.shape == Shape::Rings && ev.click_count >= 2 => {
                            this.with_pane(window, cx, |p, window, cx| p.go_up(window, cx));
                        }
                        None => {
                            this.selected.clear();
                            cx.notify();
                        }
                    }
                }),
            );
        let Some(p) = &self.picture else { return boxed };
        let (tree, scale) = (&p.tree, p.scale);
        let shown = p.image.size(0);
        let (w, h) = (shown.width.0 as f32 / scale, shown.height.0 as f32 / scale);
        let hover_cat = self.hover_category();
        let layer = |x: f32, y: f32, w: f32, h: f32| div().absolute().left(px(x)).top(px(y)).w(px(w)).h(px(h));
        match &p.drawn {
            Drawn::Map(map) => {
                boxed = boxed.child(img(p.image.clone()).absolute().top_0().left_0().w(px(w)).h(px(h)));
                if let Some(hover_key) = hover_cat.as_ref().and_then(lit_key) {
                    let blocks = p.blocks.clone();
                    let ground = Hsla::from(rgb(p.ground));
                    boxed = boxed.child(
                        canvas(
                            |_, _, _| (),
                            move |bounds, _, window, _| {
                                let dim = ground.opacity(0.62);
                                let (left, top) = (bounds.left(), bounds.top());
                                for &(key, [x0, y0, x1, y1]) in blocks.iter() {
                                    if key == hover_key {
                                        continue;
                                    }
                                    let rect = Bounds::new(
                                        point(left + px(x0), top + px(y0)),
                                        size(px(x1 - x0), px(y1 - y0)),
                                    );
                                    window.paint_quad(fill(rect, dim));
                                }
                            },
                        )
                        .absolute()
                        .inset_0(),
                    );
                }
                // Names of folders, then of the files that have the room.
                for f in map.frames.iter().filter(|f| f.x1 - f.x0 > sf(56.) * scale).take(250) {
                    let n = tree.node(f.id);
                    let wide = (f.x1 - f.x0) / scale;
                    boxed = boxed.child(
                        layer(f.x0 / scale, f.y0 / scale, wide, f.strip / scale)
                            .flex()
                            .items_center()
                            .gap_1()
                            .px_1()
                            .bg(frame_bg)
                            .text_xs()
                            .text_color(fg)
                            .child(div().min_w_0().truncate().child(tree.name(f.id).to_string()))
                            .when(wide > sf(130.), |d| {
                                d.child(div().flex_shrink_0().text_color(muted).child(fs::format_size(n.size)))
                            }),
                    );
                }
                let now = disk_tree::now();
                let roomy = |b: &&treemap::Block| b.x1 - b.x0 > sf(84.) * scale && b.y1 - b.y0 > sf(30.) * scale;
                for b in map.blocks.iter().filter(roomy).take(160) {
                    let n = tree.node(b.id);
                    let name = if n.is_small() { trf("Мелкие файлы: {}", &[&n.files]) } else { tree.name(b.id).to_string() };
                    let block_rgb = match self.tint {
                        Tint::Kind => kind_look(n.kind()).1,
                        Tint::Age => AGES[age_of(n.newest, now)].2,
                    };
                    let label_fg = if crate::design::tokens::relative_luminance(block_rgb) > 0.30 {
                        Hsla::from(rgb(0x141211))
                    } else {
                        white().opacity(0.95)
                    };
                    let block_lit = match self.tint {
                        Tint::Kind => Lit::Kind(n.kind()),
                        Tint::Age => Lit::Age(age_of(n.newest, now)),
                    };
                    let dimmed = hover_cat.as_ref().is_some_and(|hover| hover != &block_lit);
                    boxed = boxed.child(
                        layer(b.x0 / scale, b.y0 / scale, (b.x1 - b.x0) / scale, sf(20.))
                            .when(dimmed, |d| d.opacity(0.30))
                            .px_1()
                            .pt_0p5()
                            .text_xs()
                            .text_color(label_fg)
                            .truncate()
                            .child(name),
                    );
                }
                let outline = |id: usize, color: Hsla, wide: f32| {
                    let [x0, y0, x1, y1] = self.place_of(id)?;
                    Some(layer(x0, y0, x1 - x0, y1 - y0).border(px(wide)).border_color(color))
                };
                boxed
                    .children(self.hover.and_then(|id| outline(id, white().opacity(0.7), 1.)))
                    .children(self.selected.iter().take(300).filter_map(|id| outline(*id, primary, 2.)))
            }
            Drawn::Rings(r) => {
                let area = self.area.get().size;
                let (x, y) = ((f32::from(area.width) - w) / 2., (f32::from(area.height) - h) / 2.);
                let hole = r.hole() / scale;
                let n = tree.node(p.at);
                boxed.child(img(p.image.clone()).absolute().left(px(x)).top(px(y)).w(px(w)).h(px(h))).child(
                    layer(x + w / 2. - hole, y + h / 2. - hole, hole * 2., hole * 2.)
                        .flex()
                        .flex_col()
                        .items_center()
                        .justify_center()
                        .px_2()
                        .child(div().max_w_full().truncate().text_sm().child(tree.name(p.at).to_string()))
                        .child(div().text_xs().text_color(muted).child(fs::format_size(n.size))),
                )
            }
        }
    }

    fn render_rows(&mut self, range: std::ops::Range<usize>, _: &mut Window, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let Some(tree) = self.tree.clone() else { return Vec::new() };
        let theme = cx.theme();
        let (muted, hover_bg, active_bg, track) = (theme.muted_foreground, theme.list_hover, theme.list_active, theme.border);
        let mono = theme.mono_font_family.clone();
        let (rows, now) = (self.rows(), disk_tree::now());
        let whole = match &self.found {
            Some(_) => rows.first().map_or(1, |r| tree.node(*r).size),
            None => tree.node(self.at).size,
        }
        .max(1);
        let mut out = Vec::new();
        for i in range {
            let Some(&id) = rows.get(i) else { continue };
            let n = *tree.node(id);
            let color = match self.tint {
                Tint::Kind => kind_look(n.kind()).1,
                Tint::Age => AGES[age_of(n.newest, now)].2,
            };
            let share = (n.size as f32 / whole as f32).clamp(0., 1.);
            let name = if n.is_small() { trf("Мелкие файлы: {}", &[&n.files]) } else { tree.name(id).to_string() };
            let on = self.selected.contains(&id);
            let place = self.found.as_ref().map(|_| {
                let path = tree.path(id);
                let dir = path.parent().unwrap_or(&path);
                dir.strip_prefix(&tree.root).unwrap_or(dir).display().to_string()
            });
            out.push(
                v_flex()
                    .id(("du-row", id))
                    .w_full()
                    .h(s(36.))
                    .px_2()
                    .justify_center()
                    .gap_1()
                    .when(on, |d| d.bg(active_bg))
                    .when(!on, |d| d.hover(|d| d.bg(hover_bg)))
                    .on_hover(cx.listener(move |this, over: &bool, _, cx| {
                        let next = if *over { Some(id) } else { this.hover.filter(|h| *h != id) };
                        if next != this.hover {
                            this.hover = next;
                            cx.notify();
                        }
                    }))
                    .on_click(cx.listener(move |this, ev: &ClickEvent, window, cx| {
                        this.focus.focus(window, cx);
                        if ev.click_count() >= 2 {
                            this.enter(id, window, cx);
                        } else {
                            this.select(id, ev.modifiers().secondary(cx), cx);
                        }
                    }))
                    .child(
                        h_flex()
                            .gap_1p5()
                            .items_center()
                            .text_sm()
                            .child(div().size(s(8.)).flex_shrink_0().rounded_full().bg(rgb(color)))
                            .child(
                                Icon::new(if n.is_dir() { Lucide::Folder } else { Lucide::File })
                                    .size(s(14.))
                                    .text_color(muted),
                            )
                            .child(div().min_w_0().truncate().child(name))
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .truncate()
                                    .text_xs()
                                    .text_color(muted)
                                    .children(place.filter(|p| !p.is_empty())),
                            )
                            .child(
                                div()
                                    .flex_shrink_0()
                                    .font_family(mono.clone())
                                    .text_xs()
                                    .text_color(muted)
                                    .child(fs::format_size(n.size)),
                            ),
                    )
                    .child(
                        div()
                            .h(s(4.))
                            .w_full()
                            .rounded_sm()
                            .bg(track)
                            .child(div().h_full().rounded_sm().w(relative(share.max(0.004))).bg(rgb(color))),
                    )
                    .into_any_element(),
            );
        }
        out
    }

    fn render_legend(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let (muted, hover_bg, active_bg) = (theme.muted_foreground, theme.list_hover, theme.list_active);
        let mono = theme.mono_font_family.clone();
        let items: Vec<(&'static str, u32, u64, Lit)> = match self.tint {
            Tint::Kind => self.facts.kinds.iter().map(|(k, n)| (kind_look(*k).0, kind_look(*k).1, *n, Lit::Kind(*k))).collect(),
            Tint::Age => {
                AGES.iter().zip(self.facts.ages).enumerate().map(|(i, (a, n))| (a.1, a.2, n, Lit::Age(i))).collect()
            }
        };
        let hovered = self.hover_category();
        h_flex().flex_wrap().children(items.into_iter().filter(|i| i.2 > 0).enumerate().map(|(i, (name, color, size, lit))| {
            let on = self.lit == lit;
            let hover_here = hovered.as_ref().is_some_and(|hover| hover == &lit);
            let dimmed = hovered.as_ref().is_some_and(|hover| hover != &lit);
            let hover_lit = lit.clone();
            let click_lit = lit;
            h_flex()
                .id(("du-legend", i))
                .flex_grow(1.)
                .flex_basis(s(150.))
                .min_w_0()
                .h(s(24.))
                .px_2()
                .gap_2()
                .items_center()
                .cursor_pointer()
                .text_xs()
                .when(on, |d| d.bg(active_bg))
                .when(!on && hover_here, |d| d.bg(hover_bg))
                .when(!on, |d| d.hover(|d| d.bg(hover_bg)))
                .when(dimmed, |d| d.opacity(0.35))
                .on_hover(cx.listener(move |this, over: &bool, _, cx| {
                    let next = if *over {
                        Some(hover_lit.clone())
                    } else if this.hover_cat.as_ref() == Some(&hover_lit) {
                        None
                    } else {
                        this.hover_cat.clone()
                    };
                    if next != this.hover_cat {
                        this.hover_cat = next;
                        cx.notify();
                    }
                }))
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.lit = if this.lit == click_lit {
                        this.found.clone().map_or(Lit::All, Lit::Nodes)
                    } else {
                        click_lit.clone()
                    };
                    cx.notify();
                }))
                .child(div().size(s(8.)).flex_shrink_0().rounded_sm().bg(rgb(color)))
                .child(div().flex_1().min_w_0().truncate().child(tr(name)))
                .child(div().font_family(mono.clone()).text_color(muted).child(fs::format_size(size)))
        }))
    }

    fn render_hints(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let (muted, hover_bg, active_bg) = (theme.muted_foreground, theme.list_hover, theme.list_active);
        // What could be freed: one copy of every file stays.
        let spare = self.duplicates.as_ref().zip(self.tree.as_ref()).map(|(groups, tree)| {
            groups.iter().map(|g| tree.node(g[0]).size * (g.len() as u64 - 1)).sum::<u64>()
        });
        let same = match spare {
            Some(n) => fs::format_size(n),
            None if self.hashing.is_some() => "…".to_string(),
            None => tr("найти").to_string(),
        };
        let rows = self.hints.iter().map(|h| (h.0, fs::format_size(h.2))).chain([(Hint::Duplicates, same)]);
        v_flex().children(rows.enumerate().map(|(i, (hint, size))| {
            let on = self.hint == Some(hint);
            h_flex()
                .id(("du-hint", i))
                .h(s(24.))
                .px_2()
                .gap_2()
                .items_center()
                .cursor_pointer()
                .text_xs()
                .when(on, |d| d.bg(active_bg))
                .when(!on, |d| d.hover(|d| d.bg(hover_bg)))
                .on_click(cx.listener(move |this, _, window, cx| {
                    if this.hint == Some(hint) {
                        this.reset_filter(window, cx);
                    } else {
                        this.pick_hint(hint, cx);
                    }
                }))
                .child(div().flex_1().min_w_0().truncate().child(tr(hint_look(hint))))
                .child(div().text_color(muted).child(size))
        }))
    }

    fn render_panel(&mut self, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let (border, muted) = (theme.border, theme.muted_foreground);
        let head = |text: String| div().px_2().pt_2().pb_1().text_xs().text_color(muted).truncate().child(text);
        let rows = self.rows();
        let title = match (&self.found, &self.tree) {
            (Some(f), Some(t)) => {
                let size = f.iter().map(|id| t.node(*id).size).sum::<u64>();
                trf("Найдено: {}, {}", &[&f.len(), &fs::format_size(size)])
            }
            (_, Some(t)) => {
                let n = t.node(self.at);
                trf("{} в файлах: {}", &[&fs::format_size(n.size), &n.files])
            }
            _ => String::new(),
        };
        v_flex()
            .w(relative(0.46))
            .max_w(s(310.))
            .min_w_0()
            .h_full()
            .flex_shrink_0()
            .border_l_1()
            .border_color(border)
            .child(
                h_flex().items_center().child(div().flex_1().min_w_0().child(head(title))).when(self.found.is_some(), |d| {
                    d.child(
                        Button::new("du-clear").ghost().xsmall().icon(Lucide::X).tooltip(tr("Показать всё")).on_click(
                            cx.listener(|this, _, window, cx| this.reset_filter(window, cx)),
                        ),
                    )
                    .pr_1()
                }),
            )
            .child(
                div().relative().flex_1().min_h_0().child(self.smooth.layer(&self.scroll.0.borrow().base_handle)).child(
                    uniform_list("du-rows", rows.len(), cx.processor(Self::render_rows))
                        .track_scroll(&self.scroll)
                        .size_full(),
                ),
            )
            // Preserve a scrollable file list even when the legend has many entries.
            .child(
                div()
                    .id("du-details")
                    .max_h(relative(0.48))
                    .overflow_y_scroll()
                    .border_t_1()
                    .border_color(border)
                    .pb_1()
                    .child(
                        h_flex()
                            .items_center()
                            .child(div().flex_1().min_w_0().child(head(
                                if self.tint == Tint::Kind { tr("Содержимое") } else { tr("Последнее изменение") }
                                    .to_string(),
                            )))
                            .child(
                                Button::new("du-legend-toggle")
                                    .ghost()
                                    .xsmall()
                                    .icon(if self.legend_open { Lucide::ChevronDown } else { Lucide::ChevronRight })
                                    .named_tooltip(if self.legend_open { tr("Свернуть") } else { tr("Развернуть") })
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.legend_open = !this.legend_open;
                                        if !this.legend_open {
                                            this.hover_cat = None;
                                        }
                                        cx.notify();
                                    })),
                            )
                            .pr_1(),
                    )
                    .when(self.legend_open, |d| d.child(self.render_legend(cx)))
                    .child(div().mt_1().border_t_1().border_color(border))
                    .child(head(tr("Что можно удалить").to_string()))
                    .child(self.render_hints(cx)),
            )
    }

    /// Passive summary text for the Workspace status bar so `disk:///` does not
    /// render a duplicate status bar underneath `render_foot`.
    pub fn status_text(&self) -> String {
        let about = |id: usize| {
            let tree = self.tree.as_ref()?;
            let n = tree.node(id);
            let changed = (n.newest > 0)
                .then(|| fs::format_time(Some(std::time::UNIX_EPOCH + Duration::from_secs(n.newest as u64))));
            let files = (n.is_dir() || n.is_small()).then(|| trf("файлов: {}", &[&n.files]));
            let denied = (n.flags & disk_tree::DENIED != 0).then(|| tr("нет доступа").to_string());
            let whole = tree.node(self.at).size;
            let share = (id != self.at && whole > 0)
                .then(|| trf("{}% от «{}»", &[&format!("{:.1}", n.size as f64 * 100. / whole as f64), &tree.name(self.at)]));
            let parts = [Some(tree.path(id).display().to_string()), Some(fs::format_size(n.size)), share, files, changed, denied];
            Some(parts.into_iter().flatten().collect::<Vec<_>>().join("  ·  "))
        };
        let (paths, size) = self.chosen();
        let over = self.hover.filter(|h| !self.selected.contains(h)).and_then(about);
        if paths.is_empty() {
            over.or_else(|| self.selected.first().and_then(|id| about(*id)))
                .or_else(|| about(self.at))
                .unwrap_or_default()
        } else {
            over.unwrap_or_else(|| match paths.len() {
                1 => about(*self.selected.last().unwrap_or(&self.at)).unwrap_or_default(),
                n => trf("Выбрано: {}, {}", &[&n, &fs::format_size(size)]),
            })
        }
    }

    fn render_foot(&self, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme();
        let border = theme.border;
        let foot = h_flex()
            .flex_wrap()
            .min_h(s(32.))
            .flex_shrink_0()
            .px_2()
            .gap_2()
            .items_center()
            .border_t_1()
            .border_color(border)
            .bg(theme.secondary.opacity(0.45))
            .text_xs();
        let text = |t: String| div().flex_1().min_w_0().truncate().child(t);
        if let Some((gone, _, size, _)) = &self.undo {
            let offer = h_flex().size_full().gap_2().items_center();
            let offer = offer.child(text(trf("В корзину перемещено: {}, {}", &[&gone.len(), &fs::format_size(*size)]))).child(
                Button::new("du-undo").small().icon(Lucide::Undo2).label(tr("Отменить")).on_click(cx.listener(
                    |this, _, window, cx| {
                        let Some((gone, since, ..)) = this.undo.take() else { return };
                        this.cleanup_report = None;
                        let back = crate::trash::undelete(gone, since);
                        cx.spawn_in(window, async move |_, cx| {
                            if let Ok(Err(e)) = back.await {
                                let _ = cx.update(|window, cx| window.push_notification(crate::i18n::say(&e), cx));
                            }
                        })
                        .detach();
                        cx.notify();
                    },
                )),
            );
            return foot.child(crate::motion::fade("du-undo-in", offer)).into_any_element();
        }
        let (paths, _) = self.chosen();
        if paths.is_empty() {
            return div().into_any_element();
        }
        let line = self.status_text();
        foot.child(text(line))
            .when(self.selected.len() == 1, |d| {
                d.child(Button::new("du-show").small().ghost().label(tr("Показать в папке")).on_click(cx.listener(
                    |this, _, window, cx| {
                        if let Some(id) = this.selected.first() {
                            this.reveal(*id, window, cx);
                        }
                    },
                )))
            })
            .child(
                Button::new("du-trash")
                    .small()
                    .icon(Lucide::Trash)
                    .label(tr("В корзину"))
                    .on_click(cx.listener(|this, _, window, cx| this.delete(false, window, cx))),
            )
            .into_any_element()
    }

    /// The first page: drives, WSL and disk images of virtual machines.
    fn render_places(&self, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme();
        let (border, muted, hover_bg, track, bar) =
            (theme.border, theme.muted_foreground, theme.list_hover, theme.border, theme.primary);
        let row = |id: ElementId, icon: Lucide, name: String, note: String| {
            h_flex()
                .id(id)
                .w_full()
                .px_3()
                .py_2()
                .gap_3()
                .items_center()
                .rounded_md()
                .cursor_pointer()
                .hover(|d| d.bg(hover_bg))
                .child(Icon::new(icon).size(s(18.)).text_color(muted))
                .child(div().flex_1().min_w_0().truncate().child(name))
                .child(div().text_sm().text_color(muted).child(note))
        };
        let drives = self.drives.iter().filter(|d| d.mounted).enumerate().map(|(i, d)| {
            let note = d.space.map_or(String::new(), |(free, total)| {
                trf("занято {} из {}", &[&fs::format_size(total.saturating_sub(free)), &fs::format_size(total)])
            });
            let used = d.space.filter(|s| s.1 > 0).map(|(free, total)| 1. - free as f32 / total as f32);
            let to = page_of_root(&d.path);
            row(("du-drive", i).into(), Lucide::HardDrive, d.title(), note)
                .when_some(used, |r, used| {
                    r.child(
                        div()
                            .w(s(180.))
                            .h(s(6.))
                            .flex_shrink_0()
                            .rounded_full()
                            .bg(track)
                            .child(div().h_full().rounded_full().w(relative(used.clamp(0., 1.))).bg(bar)),
                    )
                })
                .on_click(cx.listener(move |this, _, window, cx| this.go(to.clone(), window, cx)))
        });
        let spots = self.spots.iter().enumerate().map(|(i, spot)| {
            let (icon, note) = match spot.image {
                Some(size) => (Lucide::Disc3, fs::format_size(size)),
                None => (Lucide::Terminal, String::new()),
            };
            let (path, image) = (spot.path.clone(), spot.image.is_some());
            row(("du-spot", i).into(), icon, spot.name.clone(), note).on_click(cx.listener(move |this, _, window, cx| {
                let Some((dir, name)) = path.parent().zip(path.file_name()).filter(|_| image) else {
                    return this.go(page_of_root(&path), window, cx);
                };
                let (dir, name) = (dir.to_path_buf(), name.to_string_lossy().into_owned());
                this.with_pane(window, cx, move |p, window, cx| p.navigate_to_item(dir, name, window, cx));
            }))
        });
        let has_spots = !self.spots.is_empty();
        div()
            .id("du-places")
            .size_full()
            .overflow_y_scroll()
            .child(
                v_flex()
                    .w_full()
                    .max_w(s(760.))
                    .mx_auto()
                    .p_4()
                    .gap_1()
                    .child(div().px_3().pb_2().text_lg().child(tr("Что занимает место")))
                    .children(drives)
                    .when(has_spots, |d| {
                        d.child(
                            div()
                                .mt_3()
                                .pt_3()
                                .px_3()
                                .pb_1()
                                .border_t_1()
                                .border_color(border)
                                .text_sm()
                                .text_color(muted)
                                .child(tr("WSL и диски виртуальных машин")),
                        )
                        .children(spots)
                    }),
            )
            .into_any_element()
    }

    fn render_waiting(&self, cx: &mut Context<Self>) -> AnyElement {
        let muted = cx.theme().muted_foreground;
        let body = v_flex().size_full().items_center().justify_center().gap_2();
        if self.failed {
            return body.text_color(muted).child(tr("Папку не удалось прочитать")).into_any_element();
        }
        let (files, bytes) = self.scan.as_ref().map_or((0, 0), |s| {
            (s.progress.files.load(Ordering::Relaxed), s.progress.bytes.load(Ordering::Relaxed))
        });
        body.child(div().text_lg().child(fs::format_size(bytes)))
            .child(div().text_sm().text_color(muted).child(trf("Просмотрено файлов: {}", &[&files])))
            .into_any_element()
    }
}

impl Render for DiskView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let bg = crate::glass::canvas(cx);
        let c = Rgba::from(bg);
        let part = |v: f32| (v.clamp(0., 1.) * 255.).round() as u32;
        self.draw(window, part(c.r) << 16 | part(c.g) << 8 | part(c.b), cx);
        let cleanup_tab = matches!(self.tab, Tab::Cleanup(_));
        let body = if self.dir.is_none() {
            self.render_places(cx)
        } else if cleanup_tab {
            self.render_category(cx)
        } else if self.tree.is_none() {
            self.render_waiting(cx)
        } else {
            h_flex()
                .size_full()
                .child(
                    v_flex().flex_1().min_w_0().h_full().child(self.render_picture(cx)).child(self.render_foot(cx)),
                )
                .child(self.render_panel(cx))
                .into_any_element()
        };
        let tabs = self.dir.is_some().then(|| self.render_tabs(cx).into_any_element());
        let bar = if self.dir.is_none() {
            None
        } else if cleanup_tab {
            Some(self.render_category_toolbar(cx).into_any_element())
        } else {
            Some(self.render_bar(window, cx).into_any_element())
        };
        v_flex()
            .id("disk-view")
            .size_full()
            .overflow_hidden()
            .bg(bg)
            .track_focus(&self.focus)
            .key_context(pane::CONTEXT)
            .on_action(cx.listener(|this, _: &pane::Open, window, cx| {
                if matches!(this.tab, Tab::Overview)
                    && let Some(id) = this.selected.last().copied()
                {
                    this.enter(id, window, cx);
                }
            }))
            .on_action(cx.listener(|this, _: &pane::GoUp, window, cx| {
                this.with_pane(window, cx, |p, window, cx| p.go_up(window, cx));
            }))
            .on_action(cx.listener(|this, _: &pane::GoBack, window, cx| {
                this.with_pane(window, cx, |p, window, cx| p.go_back(window, cx));
            }))
            .on_action(cx.listener(|this, _: &pane::GoForward, window, cx| {
                this.with_pane(window, cx, |p, window, cx| p.go_forward(window, cx));
            }))
            .on_action(cx.listener(|this, _: &pane::Refresh, _, cx| this.rescan(cx)))
            .on_action(cx.listener(|this, _: &crate::workspace::CopyOrRefresh, _, cx| this.rescan(cx)))
            .on_action(cx.listener(|this, _: &pane::DeleteToTrash, window, cx| this.delete_action(false, window, cx)))
            .on_action(cx.listener(|this, _: &pane::DeletePermanently, window, cx| {
                this.delete_action(true, window, cx)
            }))
            .on_action(cx.listener(|this, _: &pane::QuickLook, window, cx| {
                if matches!(this.tab, Tab::Overview) {
                    this.look(window, cx);
                }
            }))
            .on_action(cx.listener(|this, _: &pane::SelectPrev, _, cx| {
                if matches!(this.tab, Tab::Overview) {
                    this.step(-1, false, cx);
                }
            }))
            .on_action(cx.listener(|this, _: &pane::SelectNext, _, cx| {
                if matches!(this.tab, Tab::Overview) {
                    this.step(1, false, cx);
                }
            }))
            .on_action(cx.listener(|this, _: &pane::ExtendPrev, _, cx| {
                if matches!(this.tab, Tab::Overview) {
                    this.step(-1, true, cx);
                }
            }))
            .on_action(cx.listener(|this, _: &pane::ExtendNext, _, cx| {
                if matches!(this.tab, Tab::Overview) {
                    this.step(1, true, cx);
                }
            }))
            .on_action(cx.listener(|this, _: &pane::ClearSelection, window, cx| {
                if matches!(this.tab, Tab::Cleanup(_)) {
                    this.clear_category_selection(cx);
                    return;
                }
                if this.selected.is_empty() {
                    this.reset_filter(window, cx);
                }
                this.selected.clear();
                cx.notify();
            }))
            .on_action(cx.listener(|this, _: &pane::CopyPath, window, cx| {
                let paths = match this.tab {
                    Tab::Overview => this.chosen().0,
                    Tab::Cleanup(_) => {
                        let mut paths: Vec<PathBuf> = this.category_selected.iter().cloned().collect();
                        paths.sort();
                        paths
                    }
                };
                if !paths.is_empty() {
                    this.with_pane(window, cx, move |p, window, cx| p.copy_paths(paths, window, cx));
                }
            }))
            .on_action(cx.listener(|this, _: &crate::workspace::FocusFilter, window, cx| {
                if let Some(f) = &this.filter {
                    f.read(cx).focus_handle(cx).focus(window, cx);
                }
            }))
            .children(tabs)
            .children(bar)
            .children(self.cleanup_report.as_ref().map(|report| self.render_cleanup(report, cx)))
            .child(div().flex_1().min_h_0().child(body))
    }
}
