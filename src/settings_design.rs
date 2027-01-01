//! Design helpers, the design studio and the palette, colour and font cards.

use super::*;

pub(super) fn set_radius(a: &mut Appearance, radius: Option<f32>) {
    a.radius = radius;
    if let Some(design) = &mut a.design {
        if let Some(layout) = &mut design.layout {
            let default = crate::design::style::DesignLayout::default();
            layout.radius = radius.unwrap_or(default.radius);
            if *layout == default {
                design.layout = None;
            }
        }
        if design.is_empty() {
            a.design = None;
        }
    }
}

fn with_design_layout(
    a: &mut Appearance,
    dark: bool,
    change: impl FnOnce(&mut crate::design::style::DesignLayout),
) {
    let mut layout = a.effective_design(dark).layout.unwrap_or_default();
    // Keep an inherited radius dynamic when switching themes.
    if a.radius_override().is_none() {
        layout.radius = crate::design::style::DesignLayout::default().radius;
    }
    // Likewise the overlay radius: only the user's own value is stored.
    layout.overlay_radius = a.design.as_ref().and_then(|d| d.layout.as_ref()).and_then(|l| l.overlay_radius);
    change(&mut layout);
    a.design.get_or_insert_default().layout = Some(layout);
}

/// Both WinUI presets. The own look is set aside by `carry_look_from`; what
/// was changed on WinUI since then is reset here.
pub(super) fn winui_appearance(current: &Appearance) -> Appearance {
    let mut next = current.clone();
    next.dark_preset = Some("winui-dark".into());
    next.light_preset = Some("winui-light".into());
    next.accent = None;
    if current.set_aside.is_some() {
        next.radius = None;
        next.design = None;
        for (dark, prefix) in [(true, "dark."), (false, "light.")] {
            if current.preset_design(dark).is_some() {
                next.colors.retain(|k, _| !k.starts_with(prefix));
            }
        }
    }
    next
}

/// States of an exported designed preset, as currently shown: the selection
/// tint is flattened over the background, theme files hold opaque colours.
pub(super) fn effective_states(t: &gpui_kit::component::Theme, bg: u32) -> crate::themes::ThemeStates {
    let selection = Hsla { a: 1., ..t.list_active };
    crate::themes::ThemeStates {
        raised: crate::themes::rgb_u32(t.popover),
        selection: crate::themes::rgb_u32(crate::themes::mix(crate::themes::color(bg), selection, t.list_active.a)),
        danger: crate::themes::rgb_u32(t.danger),
    }
}

pub(super) fn appearance_with_layout(
    current: &Appearance,
    dark: bool,
    change: impl FnOnce(&mut crate::design::style::DesignLayout),
) -> Appearance {
    let mut next = current.clone();
    with_design_layout(&mut next, dark, change);
    next
}

/// Synthesizes a `DesignSurface` from the legacy `Glass` settings, preserving
/// each preset's built-in default opacity when `g.opacity` is `None`.
pub(super) fn surface_from_glass(g: &crate::glass::Glass, dark: bool) -> crate::design::style::DesignSurface {
    use crate::design::style::{DesignSurface, SurfaceMode};
    let mut surface = DesignSurface::default();
    if g.on {
        surface.mode = match g.effective_preset() {
            "mica" => SurfaceMode::Mica,
            "wallpaper" => SurfaceMode::Wallpaper,
            "chrome" | "aluminium" => SurfaceMode::Solid,
            _ => SurfaceMode::Blur,
        };
        surface.opacity = g
            .opacity
            .unwrap_or_else(|| crate::glass::default_opacity(g, dark))
            .clamp(0.0, 1.0);
        if g.preset == "custom" {
            let trimmed = g.tint.trim().trim_start_matches('#');
            if trimmed.len() == 6 && trimmed.bytes().all(|b| b.is_ascii_hexdigit()) {
                surface.tint_top = Some(format!("#{trimmed}"));
            }
        }
        surface.tint_bottom = g.tint_bottom.clone();
        surface.rim = g.rim.clamp(0.0, 1.0);
        surface.solid_files = g.solid_files;
        surface.contrast_policy = g.contrast_policy;
    } else {
        surface.mode = SurfaceMode::Solid;
        surface.opacity = 1.0;
        surface.tint_top = None;
        surface.tint_bottom = None;
        surface.rim = 0.0;
        surface.solid_files = false;
        surface.contrast_policy = g.contrast_policy;
    }
    surface
}

/// Applies an explicit surface override into `Appearance::design.surface`
/// starting from the effective surface (theme or legacy `Glass`), so user edits
/// in the Appearance Studio (including turning off theme glass, setting `Warn`,
/// `rim = 0`, `solid_files = false`, or `opacity = 0`) cleanly override the theme.
pub(super) fn with_design_surface(
    a: &mut Appearance,
    dark: bool,
    change: impl FnOnce(&mut crate::design::style::DesignSurface),
) {
    let mut surface = a.effective_design(dark)
        .surface
        .unwrap_or_else(|| surface_from_glass(&a.glass, dark));
    change(&mut surface);
    a.design.get_or_insert_default().surface = Some(surface);
}

pub(super) fn set_glass_tint(a: &mut Appearance, dark: bool, hex: String) {
    a.glass.tint.clone_from(&hex);
    with_design_surface(a, dark, |s| s.tint_top = Some(format!("#{hex}")));
}

pub(super) fn reset_glass_opacity(a: &mut Appearance, dark: bool) {
    a.glass.opacity = None;
    let opacity = crate::glass::default_opacity(&a.glass, dark);
    with_design_surface(a, dark, |s| s.opacity = opacity);
}

/// Captures the effective surface + layout snapshot for both Theme Export and
/// Theme Publish, including legacy `Glass` settings or `Appearance::radius`
/// even when `Appearance::design` was not explicitly populated yet.
pub(super) fn effective_export_design(
    a: &Appearance,
    dark: bool,
) -> Option<crate::design::style::DesignSpec> {
    let mut spec = a.effective_design(dark);
    if spec.surface.is_none() && a.glass.on {
        spec.surface = Some(surface_from_glass(&a.glass, dark));
    }
    (!spec.is_empty()).then_some(spec)
}

impl SettingsView {
    /// Live design tokens: corner radius, island gap, density, borders,
    /// selection and tab shapes. Sliders preview instantly and save on release.
    pub(super) fn render_design_studio(
        &mut self,
        current: &Appearance,
        dark: bool,
        cx: &mut Context<Self>,
    ) -> Div {
        use crate::design::style::{
            BorderStyle, Density, DesignTabStyle, MAX_ISLANDS_GAP, MAX_RADIUS, SelectionStyle,
        };
        let theme = cx.theme();
        let muted = theme.muted_foreground;
        let layout = current.effective_design(dark).layout.unwrap_or_default();
        let dirty = self.glass_dirty.clone();
        let slider = |id: &'static str, value: f32, set: Rc<dyn Fn(&mut Appearance, f32)>, cx: &App| -> AnyElement {
            let (slid, released) = (dirty.clone(), dirty.clone());
            crate::ui::slider(
                id,
                value,
                crate::ui::s(240.),
                Rc::new(move |frac, window, cx| {
                    let mut next = cx.try_global::<Appearance>().cloned().unwrap_or_default();
                    set(&mut next, frac);
                    slid.set(true);
                    crate::settings::show_appearance(next, Some(window), cx);
                }),
                Some(Rc::new(move |_, cx| {
                    if !released.take() {
                        return;
                    }
                    let shown = cx.try_global::<Appearance>().cloned().unwrap_or_default();
                    crate::settings::save_appearance(&shown);
                })),
                cx,
            )
            .into_any_element()
        };
        let label_col = |text: &'static str| {
            div().w(crate::ui::s(170.)).flex_shrink_0().text_sm().child(tr(text))
        };

        let radius_slider = {
            slider(
                "design-radius",
                (layout.radius / MAX_RADIUS).clamp(0., 1.),
                Rc::new(move |a, frac| {
                    let radius = (frac * MAX_RADIUS).round();
                    set_radius(a, Some(radius));
                }),
                cx,
            )
        };
        let gap_slider = {
            let set_dark = dark;
            slider(
                "design-islands-gap",
                (layout.islands_gap / MAX_ISLANDS_GAP).clamp(0., 1.),
                Rc::new(move |a, frac| {
                    let gap = (frac * MAX_ISLANDS_GAP).round();
                    with_design_layout(a, set_dark, |l| l.islands_gap = gap);
                }),
                cx,
            )
        };

        let mut body = v_flex()
            .gap_3()
            .child(
                h_flex()
                    .flex_wrap()
                    .gap_3()
                    .items_center()
                    .child(label_col("Скругление углов"))
                    .child(radius_slider)
                    .child(div().text_sm().child(format!("{} px", layout.radius.round()))),
            )
            .child(
                h_flex()
                    .flex_wrap()
                    .gap_3()
                    .items_center()
                    .child(label_col("Зазор между островками"))
                    .child(gap_slider)
                    .child(div().text_sm().child(format!("{} px", layout.islands_gap.round()))),
            );

        let mut density_row = h_flex().gap_1().flex_wrap();
        for (i, label) in ["Компактная", "Обычная", "Свободная", "Просторная"].into_iter().enumerate() {
            let choice = i;
            let next = appearance_with_layout(current, dark, move |l| {
                l.density = match choice {
                    0 => Density::Compact,
                    1 => Density::Normal,
                    2 => Density::Cozy,
                    _ => Density::Spacious,
                };
            });
            let selected = matches!(
                (i, &layout.density),
                (0, Density::Compact) | (1, Density::Normal) | (2, Density::Cozy) | (3, Density::Spacious)
            );
            density_row = density_row.child(
                Button::new(("design-density", i))
                    .small()
                    .label(tr(label))
                    .selected(selected)
                    .on_click(cx.listener(move |_, _, window, cx| {
                        apply_appearance(next.clone(), Some(window), cx)
                    })),
            );
        }
        body = body.child(
            h_flex()
                .flex_wrap()
                .gap_3()
                .items_center()
                .child(label_col("Плотность"))
                .child(density_row),
        );

        let mut border_row = h_flex().gap_1().flex_wrap();
        for (i, label) in ["Без рамок", "Тонкие", "Чёткие"].into_iter().enumerate() {
            let choice = i;
            let next = appearance_with_layout(current, dark, move |l| {
                l.border_style = match choice {
                    0 => BorderStyle::None,
                    1 => BorderStyle::Hairline,
                    _ => BorderStyle::Crisp,
                };
            });
            let selected = matches!(
                (i, &layout.border_style),
                (0, BorderStyle::None) | (1, BorderStyle::Hairline) | (2, BorderStyle::Crisp)
            );
            border_row = border_row.child(
                Button::new(("design-border", i))
                    .small()
                    .label(tr(label))
                    .selected(selected)
                    .on_click(cx.listener(move |_, _, window, cx| {
                        apply_appearance(next.clone(), Some(window), cx)
                    })),
            );
        }
        body = body.child(
            h_flex()
                .flex_wrap()
                .gap_3()
                .items_center()
                .child(label_col("Рамки"))
                .child(border_row),
        );

        let mut selection_row = h_flex().gap_1().flex_wrap();
        for (i, label) in ["Заливка", "Контур", "Полоса слева", "Капсула", "Индикатор"].into_iter().enumerate() {
            let choice = i;
            let next = appearance_with_layout(current, dark, move |l| {
                l.selection_style = match choice {
                    0 => SelectionStyle::Fill,
                    1 => SelectionStyle::Outline,
                    2 => SelectionStyle::LeftBar,
                    3 => SelectionStyle::Pill,
                    _ => SelectionStyle::Indicator,
                };
            });
            let selected = matches!(
                (i, &layout.selection_style),
                (0, SelectionStyle::Fill)
                    | (1, SelectionStyle::Outline)
                    | (2, SelectionStyle::LeftBar)
                    | (3, SelectionStyle::Pill)
                    | (4, SelectionStyle::Indicator)
            );
            selection_row = selection_row.child(
                Button::new(("design-selection", i))
                    .small()
                    .label(tr(label))
                    .selected(selected)
                    .on_click(cx.listener(move |_, _, window, cx| {
                        apply_appearance(next.clone(), Some(window), cx)
                    })),
            );
        }
        body = body.child(
            h_flex()
                .flex_wrap()
                .gap_3()
                .items_center()
                .child(label_col("Выделение"))
                .child(selection_row),
        );

        let mut tab_row = h_flex().gap_1().flex_wrap();
        for (i, label) in ["Встроенные", "Подчёркнутые", "Капсулы"].into_iter().enumerate() {
            let choice = i;
            let next = appearance_with_layout(current, dark, move |l| {
                l.tab_style = match choice {
                    0 => DesignTabStyle::Attached,
                    1 => DesignTabStyle::Underline,
                    _ => DesignTabStyle::Pill,
                };
            });
            let selected = matches!(
                (i, &layout.tab_style),
                (0, DesignTabStyle::Attached) | (1, DesignTabStyle::Underline) | (2, DesignTabStyle::Pill)
            );
            tab_row = tab_row.child(
                Button::new(("design-tabs", i))
                    .small()
                    .label(tr(label))
                    .selected(selected)
                    .on_click(cx.listener(move |_, _, window, cx| {
                        apply_appearance(next.clone(), Some(window), cx)
                    })),
            );
        }
        body = body.child(
            h_flex()
                .flex_wrap()
                .gap_3()
                .items_center()
                .child(label_col("Вид вкладок"))
                .child(tab_row),
        );
        if General::get(cx).ui.tab_style == "vertical" {
            body = body.child(div().text_xs().text_color(muted).child(tr(
                "Сейчас включены вертикальные вкладки в боковой панели: они заменяют верхние вкладки.",
            )));
        }
        if current.design.is_some() || current.radius.is_some() {
            let mut next = current.clone();
            next.design = None;
            next.radius = None;
            body = body.child(
                Button::new("design-reset")
                    .small()
                    .ghost()
                    .icon(Lucide::Undo)
                    .label(tr("Сбросить стиль"))
                    .on_click(cx.listener(move |_, _, window, cx| {
                        apply_appearance(next.clone(), Some(window), cx)
                    })),
            );
        }
        body
    }

    #[inline(never)]
    pub(super) fn render_palette_card(
        &mut self,
        current: &Appearance,
        dark: bool,
        base: [Hsla; 6],
        mode_key: &'static str,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let theme = cx.theme();
        let (muted, border, primary) = (theme.muted_foreground, theme.border, theme.primary);
        let mut modes = h_flex().flex_wrap().gap_1();
        for (i, (mode, label)) in [("system", tr("Как в системе")), ("light", tr("Светлая")), ("dark", tr("Тёмная"))]
            .into_iter()
            .enumerate()
        {
            let on = current.mode == mode || (mode == "system" && current.mode.is_empty());
            let next = Appearance { mode: mode.to_string(), ..current.clone() };
            modes = modes.child(Button::new(("mode", i)).small().label(label).selected(on).on_click(cx.listener(
                move |this, _, window, cx| {
                    this.pickers.clear();
                    apply_appearance(next.clone(), Some(window), cx)
                },
            )));
        }

        let own_colors = |a: &Appearance| {
            let mut a = a.clone();
            a.colors.retain(|k, _| !k.starts_with(&format!("{mode_key}.")));
            a
        };
        let filter = self.theme_filter.read(cx).value().trim().to_lowercase();
        let matches_theme = |raw: &str, shown: &str| -> bool {
            filter.is_empty() || raw.to_lowercase().contains(&filter) || shown.to_lowercase().contains(&filter)
        };
        type Choice = (Option<String>, SharedString, Option<[u32; 6]>, bool);
        let mut groups: Vec<(&'static str, Vec<Choice>)> = Vec::new();
        let mut builtin = Vec::new();
        if matches_theme("Стандартная", tr("Стандартная")) {
            builtin.push((None, tr("Стандартная").into(), None, false));
        }
        for p in crate::themes::PRESETS.iter().filter(|p| !p.community && p.dark == dark) {
            let shown = tr(p.name);
            if matches_theme(p.name, shown) {
                builtin.push((Some(p.key.to_string()), shown.into(), Some(p.colors), p.accent.is_some()));
            }
        }
        if !builtin.is_empty() {
            groups.push(("Встроенные", builtin));
        }
        let mut community_choices = Vec::new();
        for p in crate::themes::PRESETS.iter().filter(|p| p.community && p.dark == dark) {
            let shown = tr(p.name);
            if matches_theme(p.name, shown) {
                community_choices.push((Some(p.key.to_string()), shown.into(), Some(p.colors), p.accent.is_some()));
            }
        }
        if !community_choices.is_empty() {
            groups.push(("Сообщество", community_choices));
        }
        let mut user_choices = Vec::new();
        for t in crate::themes::user_themes(dark) {
            if matches_theme(&t.name, &t.name) {
                user_choices.push((
                    Some(format!("{}{}", crate::themes::USER_PREFIX, t.name)),
                    t.name.into(),
                    Some(t.colors),
                    t.accent.is_some(),
                ));
            }
        }
        if !user_choices.is_empty() {
            groups.push(("Пользовательские", user_choices));
        }
        let mut palettes = v_flex().gap_3();
        let mut idx = 0usize;
        for (title, choices) in groups {
            let mut row = h_flex().gap_2().flex_wrap();
            for (key, name, colors, theme_accent) in choices {
                let i = idx;
                idx += 1;
                let on = current.preset_of(dark) == key.as_deref();
                let mut next = own_colors(current);
                if dark {
                    next.dark_preset = key;
                } else {
                    next.light_preset = key;
                }
                if theme_accent {
                    next.accent = None;
                }
                if let Some(d) = next.design.as_mut() {
                    d.surface = None;
                    if d.is_empty() {
                        next.design = None;
                    }
                }
                let stripes: Vec<Hsla> = match colors {
                    Some(c) => vec![c[0], c[1], c[2], c[5]].into_iter().map(crate::themes::color).collect(),
                    None => Vec::new(),
                };
                let tip_name = name.clone();
                row = row.child(
                    v_flex()
                        .id(("palette", i))
                        .w(crate::ui::s(136.))
                        .rounded_md()
                        .overflow_hidden()
                        .border_2()
                        .border_color(if on { primary } else { border })
                        .cursor_pointer()
                        .tooltip(move |window, cx| {
                            gpui_kit::component::tooltip::Tooltip::new(tip_name.clone()).build(window, cx)
                        })
                        .child(
                            h_flex()
                                .h(crate::ui::s(26.))
                                .when(stripes.is_empty(), |d| d.bg(base[0]))
                                .children(stripes.into_iter().map(|c| div().flex_1().h_full().bg(c))),
                        )
                        .child(div().px_1p5().py_0p5().text_xs().truncate().child(name))
                        .on_click(cx.listener(move |this, _, window, cx| {
                            if on {
                                return;
                            }
                            this.pickers.clear();
                            apply_appearance(next.clone(), Some(window), cx)
                        })),
                );
            }
            palettes = palettes
                .child(v_flex().gap_1().child(div().text_xs().text_color(muted).child(tr(title))).child(row));
        }
        let palette_filter = h_flex()
            .gap_2()
            .items_center()
            .child(div().w(crate::ui::s(240.)).child(Input::new(&self.theme_filter)));
        let theme_files = self.render_theme_files(dark, cx).into_any_element();
        let winui_next = winui_appearance(current);
        let winui_on = current.preset_of(true) == Some("winui-dark") && current.preset_of(false) == Some("winui-light");
        let winui = v_flex()
            .gap_1()
            .items_start()
            .child(Button::new("preset-winui").small().label("WinUI").selected(winui_on).on_click(cx.listener(
                move |this, _, window, cx| {
                    if winui_on {
                        return;
                    }
                    this.pickers.clear();
                    apply_appearance(winui_next.clone(), Some(window), cx)
                },
            )))
            .child(div().w_full().text_xs().text_color(muted).child(tr(
                "Тёмная и светлая темы WinUI вместе с формой элементов. Ваш стиль, цвета и акцент откладываются и вернутся, когда обе темы снова будут не WinUI.",
            )));

        self.settings_card(
            "Тема и палитра",
            v_flex()
                .gap_3()
                .child(modes)
                .child(winui)
                .child(palette_filter)
                .child(palettes)
                .child(theme_files),
            cx,
        )
        .into_any_element()
    }

    #[inline(never)]
    pub(super) fn render_colors_card(
        &mut self,
        current: &Appearance,
        dark: bool,
        base: [Hsla; 6],
        mode_key: &'static str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let theme = cx.theme();
        let (muted, border, primary, fg) = (theme.muted_foreground, theme.border, theme.primary, theme.foreground);
        let mut own = v_flex().gap_1();
        for (i, (role, label)) in crate::themes::ROLES.iter().enumerate() {
            let state = self.picker(role, base[i], window, cx);
            let set = current.colors.contains_key(&format!("{mode_key}.{role}"));
            own = own.child(
                h_flex()
                    .gap_3()
                    .child(ColorPicker::new(&state))
                    .child(div().w(crate::ui::s(170.)).flex_shrink_0().text_sm().child(tr(label)))
                    .when(set, |d| d.child(div().text_xs().text_color(muted).child(tr("свой")))),
            );
        }
        let mut reset = current.clone();
        reset.colors.retain(|k, _| !k.starts_with(&format!("{mode_key}.")));
        let has_own = reset.colors.len() != current.colors.len();

        let mut accents = h_flex().gap_2().flex_wrap().items_center();
        let default = Appearance { accent: None, ..current.clone() };
        let system = Appearance { accent: Some("system".into()), ..current.clone() };
        let system_on = current.accent.as_deref() == Some("system");
        accents = accents.child(
            Button::new("accent-system").small().label(tr("Системный")).selected(system_on).on_click(cx.listener(
                move |this, _, window, cx| {
                    this.pickers.clear();
                    apply_appearance(system.clone(), Some(window), cx)
                },
            )),
        );
        if system_on {
            accents = accents.child(match crate::sysaccent::system_accent() {
                Some(rgb) => div().size_6().rounded_full().bg(gpui_kit::rgb(rgb)).border_1().border_color(border).into_any_element(),
                None => div().text_xs().text_color(muted).child(tr("система не сообщает цвет")).into_any_element(),
            });
        }
        accents = accents.child(
            Button::new("accent-none").small().label(tr("Как в теме")).selected(current.accent.is_none()).on_click(
                cx.listener(move |this, _, window, cx| {
                    this.pickers.clear();
                    apply_appearance(default.clone(), Some(window), cx)
                }),
            ),
        );
        for (i, (name, hex)) in ACCENTS.into_iter().enumerate() {
            let color: Hsla = gpui_kit::rgb(u32::from_str_radix(hex, 16).unwrap_or(0)).into();
            let on = current.accent.as_deref() == Some(hex);
            let next = Appearance { accent: Some(hex.to_string()), ..current.clone() };
            accents = accents.child(
                div()
                    .id(("accent", i))
                    .size_6()
                    .rounded_full()
                    .bg(color)
                    .border_2()
                    .border_color(if on { fg } else { transparent_black() })
                    .cursor_pointer()
                    .tooltip(move |window, cx| gpui_kit::component::tooltip::Tooltip::new(tr(name)).build(window, cx))
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.pickers.clear();
                        apply_appearance(next.clone(), Some(window), cx)
                    })),
            );
        }
        let accent_state = self.picker("accent", primary, window, cx);
        let accent_extracting = self.accent_extracting;
        accents = accents
            .child(div().w(crate::ui::s(8.)))
            .child(ColorPicker::new(&accent_state))
            .child(div().text_xs().text_color(muted).child(tr("любой цвет")))
            .child(
                Button::new("accent-from-wallpaper")
                    .small()
                    .ghost()
                    .icon(Lucide::Image)
                    .disabled(accent_extracting)
                    .label(tr("Акцент из обоев"))
                    .on_click(cx.listener(|this, _, window, cx| {
                        this.extract_accent_from_wallpaper(window, cx);
                    })),
            );

        let resolved_radius = crate::design::resolve::ResolvedDesign::from_appearance(current, dark).radius;
        let has_radius_override = current.radius_override().is_some();
        let mut radii = h_flex().flex_wrap().gap_1();
        for (i, (r, label)) in
            [(None, tr("Как в теме")), (Some(0.), tr("Без")), (Some(3.), "3"), (Some(6.), "6"), (Some(10.), "10")]
                .into_iter()
                .enumerate()
        {
            let mut next = current.clone();
            set_radius(&mut next, r);
            let selected = match r {
                None => !has_radius_override,
                Some(val) => has_radius_override && (resolved_radius - val).abs() < 0.5,
            };
            radii = radii.child(
                Button::new(("radius", i))
                    .small()
                    .label(label)
                    .selected(selected)
                    .on_click(cx.listener(move |_, _, window, cx| apply_appearance(next.clone(), Some(window), cx))),
            );
        }

        let ratio = crate::design::tokens::contrast_ratio(
            crate::themes::rgb_u32(base[2]),
            crate::themes::rgb_u32(base[0]),
        );
        let ok = ratio >= 4.5;

        self.settings_card(
            "Цвета и скругление",
            v_flex()
                .gap_3()
                .child(
                    h_flex()
                        .gap_3()
                        .items_center()
                        .child(div().text_xs().text_color(muted).child(if dark {
                            tr("Свои цвета для тёмной темы")
                        } else {
                            tr("Свои цвета для светлой темы")
                        }))
                        .when(has_own, |d| {
                            d.child(Button::new("own-reset").xsmall().ghost().label(tr("Сбросить")).on_click(
                                cx.listener(move |this, _, window, cx| {
                                    this.pickers.clear();
                                    apply_appearance(reset.clone(), Some(window), cx)
                                }),
                            ))
                        }),
                )
                .child(own)
                .child(
                    div()
                        .text_xs()
                        .text_color(if ok { cx.theme().success } else { cx.theme().warning })
                        .child(trf(
                            "Текст на основном фоне: {}:1 ({})",
                            &[&format!("{ratio:.1}"), &(if ok { "AA" } else { "< AA" })],
                        )),
                )
                .child(div().text_xs().text_color(muted).child(tr("Акцентный цвет")))
                .child(accents)
                .when_some(self.accent_note.clone(), |d, note| {
                    d.child(div().text_xs().text_color(muted).child(note))
                })
                .child(div().text_xs().text_color(muted).child(tr("Скругление углов")))
                .child(radii),
            cx,
        )
        .into_any_element()
    }

    #[inline(never)]
    pub(super) fn render_fonts_card(&mut self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        self.ensure_fonts(window, cx);
        let font_row = |label: &'static str, state: &FontSelect| {
            h_flex()
                .flex_wrap()
                .gap_3()
                .items_center()
                .child(div().w(crate::ui::s(170.)).flex_shrink_0().text_sm().child(tr(label)))
                .child(
                    gpui_kit::component::select::Select::new(state)
                        .small()
                        .menu_width(crate::ui::s(320.))
                        .search_placeholder(tr("Поиск шрифта"))
                        .w(crate::ui::s(260.)),
                )
        };
        let fonts_body = match &self.fonts {
            Some(f) => v_flex()
                .gap_2()
                .child(font_row("Шрифт интерфейса", &f.ui))
                .child(font_row("Моноширинный шрифт", &f.mono)),
            None => v_flex(),
        };
        self.settings_card("Шрифты", fonts_body, cx).into_any_element()
    }
}
