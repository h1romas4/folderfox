//! Scale, icons, the appearance page, window materials and motion.

use super::*;

impl SettingsView {
    #[inline(never)]
    fn render_scale_and_icons_card(&mut self, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme();
        let (muted, border) = (theme.muted_foreground, theme.border);
        let scale_card = v_flex()
            .gap_3()
            .child(
                h_flex()
                    .flex_wrap()
                    .gap_3()
                    .items_center()
                    .child({
                        let (min, max) = (crate::ui::SCALE_MIN, crate::ui::SCALE_MAX);
                        let shown = self.scale_pending.get().unwrap_or(crate::pane::ui_scale(cx));
                        let (pending, release) = (self.scale_pending.clone(), self.scale_pending.clone());
                        let view = cx.entity().downgrade();
                        crate::ui::slider(
                            "ui-scale-slider",
                            (shown - min) / (max - min),
                            crate::ui::s(260.),
                            Rc::new(move |frac, _, cx| {
                                let scale = ((min + frac * (max - min)) * 20.).round() / 20.;
                                pending.set(Some(scale));
                                let _ = view.update(cx, |_, cx| cx.notify());
                            }),
                            Some(Rc::new(move |_, cx| {
                                if let Some(scale) = release.take() {
                                    let mut mode = crate::workspace::scale_mode(cx);
                                    mode.manual = Some(scale);
                                    crate::workspace::set_scale_mode(mode, cx);
                                    cx.refresh_windows();
                                }
                            })),
                            cx,
                        )
                    })
                    .child(div().text_sm().child(format!(
                        "{}%",
                        (self.scale_pending.get().unwrap_or(crate::pane::ui_scale(cx)) * 100.).round()
                    )))
                    .child({
                        let auto_on = crate::workspace::scale_mode(cx).manual.is_none();
                        let label = format!("{} ({}%)", tr("Авто"), (crate::workspace::scale_mode(cx).auto * 100.).round());
                        Button::new("ui-scale-auto").xsmall().ghost().selected(auto_on).label(label).on_click(cx.listener(
                            |_, _, _, cx| {
                                let mut mode = crate::workspace::scale_mode(cx);
                                mode.manual = None;
                                crate::workspace::set_scale_mode(mode, cx);
                                cx.refresh_windows();
                            },
                        ))
                    }),
            )
            .child(div().text_xs().text_color(muted).child(
                tr("Масштаб меняет интерфейс: меню, панели, вкладки, предпросмотр. «Авто» подбирает его по размеру экрана. Также Ctrl+= / Ctrl+- / Ctrl+0 (авто). Размер файлов в списке — отдельно: Ctrl+колесо мыши или ползунок справа внизу."),
            ));

        let (icon_packs, preview) = {
            let general = General::get(cx);
            let current = crate::icon_theme::canonical_setting(&general.icon_pack);
            let shown = self.pack_hover.clone().unwrap_or_else(|| current.clone());
            self.ensure_pack_preview(&shown, cx);
            let preview = self.render_pack_preview(&shown, cx);
            let mut row = h_flex().gap_1().flex_wrap();
            let mut choices: Vec<(String, String)> = vec![("builtin".into(), tr("Встроенные").to_string())];
            if cfg!(all(unix, not(target_os = "macos"))) {
                choices.push(("system".into(), tr("Системная тема").to_string()));
                for t in crate::icon_theme::installed_themes() {
                    choices.push((format!("theme:{}", t.id), t.name));
                }
            }
            for pack in &self.icon_packs {
                choices.push((pack.clone(), pack.clone()));
            }
            for (i, (value, label)) in choices.into_iter().enumerate() {
                let selected = current == value;
                let hover_value = value.clone();
                let next = General { icon_pack: value, ..general.clone() };
                row = row.child(
                    div()
                        .id(("icon-pack-w", i))
                        .on_hover(cx.listener(move |this, hovered: &bool, _, cx| {
                            if *hovered {
                                this.pack_hover = Some(hover_value.clone());
                            } else if this.pack_hover.as_ref() == Some(&hover_value) {
                                this.pack_hover = None;
                            }
                            cx.notify();
                        }))
                        .child(
                            Button::new(("icon-pack", i))
                                .small()
                                .label(label)
                                .selected(selected)
                                .on_click(cx.listener(move |_, _, _, cx| {
                                    set_general(next.clone(), cx);
                                    crate::icons::IconCache::global(cx).update(cx, |c, cx| {
                                        c.clear_cache(cx);
                                        cx.notify();
                                    });
                                    cx.refresh_windows();
                                })),
                        ),
                );
            }
            let list = row
                .child(
                    Button::new("icon-pack-dir")
                        .small()
                        .ghost()
                        .label(tr("Открыть папку пакетов"))
                        .on_click(cx.listener(|this, _, window, cx| {
                            let dir = if cfg!(all(unix, not(target_os = "macos"))) {
                                crate::icon_theme::user_icons_dir()
                            } else {
                                crate::icon_theme::icons_dir()
                            };
                            this.open_folder(dir, window, cx);
                        })),
                )
                .child(
                    Button::new("icon-pack-rescan")
                        .small()
                        .ghost()
                        .label(tr("Обновить список"))
                        .on_click(cx.listener(|this, _, _, cx| {
                            crate::icon_theme::rescan();
                            this.icon_packs = crate::icon_theme::list_packs();
                            let g = General::get(cx);
                            crate::ui_icons::apply(&g.icon_pack, &g.ui_icon_pack, true, cx);
                            crate::icons::IconCache::global(cx).update(cx, |c, cx| {
                                c.clear_cache(cx);
                                cx.notify();
                            });
                            cx.notify();
                        })),
                )
                .child(
                    Button::new("icon-catalog-toggle")
                        .small()
                        .icon(Lucide::Globe)
                        .selected(self.icon_catalog_open)
                        .label(tr("Каталог иконок"))
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.icon_catalog_open = !this.icon_catalog_open;
                            if this.icon_catalog_open && this.icon_catalog.is_empty() {
                                this.refresh_icon_catalog(cx);
                            } else {
                                cx.notify();
                            }
                        })),
                );
            (list, preview)
        };
        let mut icon_section = v_flex()
            .gap_2()
            .child(icon_packs)
            .child(preview)
            .child(self.ui_icon_choices(cx));
        if self.icon_catalog_open {
            icon_section = icon_section.child(self.render_icon_catalog(cx));
        }

        self.settings_card(
            "Масштаб и набор иконок",
            v_flex()
                .gap_3()
                .child(scale_card)
                .child(div().h(px(1.)).bg(border))
                .child(div().text_xs().text_color(muted).child(tr("Набор иконок")))
                .child(icon_section),
            cx,
        )
        .into_any_element()
    }

    #[inline(never)]
    pub(super) fn render_appearance(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let current = cx.try_global::<Appearance>().cloned().unwrap_or_default();
        let dark = cx.theme().mode.is_dark();
        let base = crate::glass::base_of(cx);
        let mode_key = if dark { "dark" } else { "light" };

        let palette_card = self.render_palette_card(&current, dark, base, mode_key, cx);
        let colors_card = self.render_colors_card(&current, dark, base, mode_key, window, cx);
        let design_body = self.render_design_studio(&current, dark, cx);
        let glass_body = self.render_glass(&current, window, cx);
        let fonts_card = self.render_fonts_card(window, cx);
        let motion_body = self.render_motion(cx);
        let scale_icons_card = self.render_scale_and_icons_card(cx);

        v_flex()
            .gap_4()
            .child(palette_card)
            .child(colors_card)
            .child(self.settings_card("Стиль интерфейса", design_body, cx))
            .child(self.settings_card("Стекло и металл", glass_body, cx))
            .child(fonts_card)
            .child(self.settings_card("Движение", motion_body, cx))
            .child(scale_icons_card)
    }

    #[inline(never)]
    fn ui_icon_choices(&self, cx: &mut Context<Self>) -> Div {
        let g = General::get(cx);
        let muted = cx.theme().muted_foreground;
        let mut choices = h_flex().gap_1().flex_wrap();
        let options = [("", tr("Как у файлов")), ("builtin", tr("Встроенные"))]
            .into_iter()
            .chain(self.icon_packs.iter().map(|name| (name.as_str(), name.as_str())));
        for (i, (value, label)) in options.enumerate() {
            let value = value.to_owned();
            choices = choices.child(
                Button::new(("ui-icon-pack", i))
                    .small()
                    .selected(g.ui_icon_pack == value)
                    .label(label.to_owned())
                    .on_click(cx.listener(move |_, _, _, cx| {
                        let mut g = General::get(cx);
                        g.ui_icon_pack.clone_from(&value);
                        set_general(g, cx);
                    })),
            );
        }
        let mut sample = h_flex().gap_3().flex_wrap().items_center();
        for name in [
            Lucide::House, Lucide::Search, Lucide::FolderPlus, Lucide::Copy, Lucide::Trash,
            Lucide::Archive, Lucide::RefreshCw, Lucide::Terminal, Lucide::Settings,
        ] {
            sample = sample.child(Icon::new(name).size_5());
        }
        let count = crate::ui_icons::count(cx);
        let caption = if count == 0 {
            tr("Встроенные").to_string()
        } else {
            trf("Иконок интерфейса: {}", &[&count])
        };
        v_flex()
            .gap_2()
            .child(div().text_xs().text_color(muted).child(tr("Иконки интерфейса")))
            .child(choices)
            .child(sample.child(div().text_xs().text_color(muted).child(caption)))
    }

    /// A row of sample icons drawn with icon pack `value` (see `icon_theme::SAMPLES`).
    fn render_pack_preview(&self, value: &str, cx: &Context<Self>) -> Div {
        let theme = cx.theme();
        let (muted, border) = (theme.muted_foreground, theme.border);
        let px_size = crate::ui::s(PACK_PREVIEW_PX as f32);
        let mut row = h_flex().flex_wrap().gap_2().items_center().min_h(px_size + crate::ui::s(16.));
        if matches!(crate::icon_theme::parse_setting(value), crate::icon_theme::Mode::Builtin) {
            // The built-in pack draws its own icons: a folder and a generic file.
            return row
                .child(crate::icons::stock_icon(IconName::Folder).size(px_size).text_color(muted))
                .child(crate::icons::stock_icon(IconName::File).size(px_size).text_color(muted));
        }
        let Some(images) = self.pack_preview.get(value) else {
            return row.child(div().text_xs().text_color(muted).child("…"));
        };
        for (sample, image) in crate::icon_theme::SAMPLES.iter().zip(images) {
            row = row.child(match image {
                Some(image) => img(image.clone()).size(px_size).flex_shrink_0().into_any_element(),
                None => crate::icons::stock_icon(if sample.is_dir { IconName::Folder } else { IconName::File })
                    .size(px_size)
                    .text_color(border)
                    .into_any_element(),
            });
        }
        row
    }

    pub(super) fn render_hidden_drives_section(&mut self, cx: &mut Context<Self>) -> Div {
        let general = General::get(cx);
        if general.ui.hidden_drives.is_empty() {
            return div();
        }
        let mut rows = v_flex().gap_1();
        for (i, raw) in general.ui.hidden_drives.iter().enumerate() {
            let path = std::path::PathBuf::from(raw);
            let shown = crate::place_names::display_or(&path, raw.clone(), cx);
            let target = path.clone();
            rows = rows.child(
                h_flex()
                    .id(("hidden-drive", i))
                    .gap_2()
                    .items_center()
                    .child(div().flex_1().min_w_0().truncate().text_sm().child(shown))
                    .child(
                        Button::new(("hidden-drive-show", i))
                            .small()
                            .label(tr("Показать"))
                            .on_click(cx.listener(move |_, _, _, cx| {
                                let mut g = General::get(cx);
                                g.ui.toggle_hidden_drive(&target);
                                set_general(g, cx);
                            })),
                    ),
            );
        }
        let body = v_flex().gap_2().child(rows).child(
            Button::new("hidden-drives-show-all")
                .small()
                .label(tr("Показать все"))
                .on_click(cx.listener(|_, _, _, cx| {
                    let mut g = General::get(cx);
                    g.ui.hidden_drives.clear();
                    set_general(g, cx);
                })),
        );
        self.settings_card("Скрытые диски", body, cx)
    }

    /// Window materials: the switch, samples of the presets, opacity and the
    /// own material. Every change shows at once in the window around.
    fn render_glass(&mut self, current: &Appearance, window: &mut Window, cx: &mut Context<Self>) -> Div {
        use crate::design::style::ContrastPolicy;
        use crate::glass;
        fn policy_at(i: usize) -> ContrastPolicy {
            match i {
                0 => ContrastPolicy::Warn,
                1 => ContrastPolicy::Protect,
                _ => ContrastPolicy::HighContrast,
            }
        }
        let theme = cx.theme();
        let (muted, border, primary, warning, danger) =
            (theme.muted_foreground, theme.border, theme.primary, theme.warning, theme.danger);
        let dark = theme.mode.is_dark();
        let g = current.glass.clone();
        let effective_surface = current.effective_design(dark).surface;
        let effective_on = glass::surface_is_active(&g, effective_surface.as_ref());
        let effective_policy = effective_surface
            .as_ref()
            .map_or(g.contrast_policy, |s| s.contrast_policy);
        let effective_rim = effective_surface
            .as_ref()
            .map_or(g.rim, |s| s.rim)
            .clamp(0., 1.);
        let effective_solid_files = effective_surface
            .as_ref()
            .map_or(g.solid_files, |s| s.solid_files);
        let with = |change: &dyn Fn(&mut glass::Glass)| {
            let mut next = current.clone();
            change(&mut next.glass);
            next
        };
        let on = {
            let mut next = current.clone();
            if effective_on {
                // Explicitly turn off both legacy Glass and any Theme v2 surface.
                next.glass.on = false;
                let has_theme_surface = next
                    .user_theme(dark)
                    .and_then(|t| t.design)
                    .and_then(|d| d.surface)
                    .is_some();
                if has_theme_surface || next.design.as_ref().and_then(|d| d.surface.as_ref()).is_some() {
                    with_design_surface(&mut next, dark, |s| {
                        s.mode = crate::design::style::SurfaceMode::Solid;
                        s.opacity = 1.0;
                        s.tint_top = None;
                        s.tint_bottom = None;
                        s.rim = 0.0;
                        s.solid_files = false;
                    });
                }
            } else {
                next.glass.on = true;
                let surface = surface_from_glass(&next.glass, dark);
                with_design_surface(&mut next, dark, |s| *s = surface);
            }
            next
        };
        let switch = self.toggle_row(
            "glass-on",
            effective_on,
            "Материал окна",
            Some("Окно становится стеклянным или металлическим. Меню и диалоги остаются непрозрачными."),
            move |_, cx| apply_appearance(on.clone(), None, cx),
            cx,
        );
        if !effective_on {
            return v_flex().gap_2().child(switch);
        }

        let mut samples = h_flex().gap_2().flex_wrap();
        for (i, (shown, name, look)) in glass::samples(cx).iter().enumerate() {
            let chosen = *shown == g;
            let shown = shown.clone();
            samples = samples.child(
                v_flex()
                    .id(("glass", i))
                    .w(crate::ui::s(168.))
                    .max_w(relative(0.48))
                    .min_w(crate::ui::s(136.))
                    .role(Role::Button)
                    .aria_label(tr(name))
                    .aria_selected(chosen)
                    .rounded_md()
                    .overflow_hidden()
                    .border_2()
                    .border_color(if chosen { primary } else { border })
                    .when(!chosen, |d| d.hover(move |s| s.border_color(muted)))
                    .cursor_pointer()
                    .child(glass::sample(name, look, cx).w_full())
                    .on_click(cx.listener(move |_, _, window, cx| {
                        let mut next = cx.global::<Appearance>().clone();
                        next.glass = shown.clone();
                        next.glass.on = true;
                        let surf = surface_from_glass(&next.glass, dark);
                        with_design_surface(&mut next, dark, |s| *s = surf);
                        apply_appearance(next, Some(window), cx);
                    })),
            );
        }

        let label = |text: &'static str| div().w(crate::ui::s(170.)).flex_shrink_0().text_sm().child(tr(text));
        let dirty = self.glass_dirty.clone();
        let slider = move |id: &'static str, value: f32, set: Rc<dyn Fn(&mut Appearance, f32)>, cx: &App| {
            let (slid, released) = (dirty.clone(), dirty.clone());
            crate::ui::slider(
                id,
                value,
                crate::ui::s(260.),
                Rc::new(move |frac, window, cx| {
                    let mut next = cx.try_global::<Appearance>().cloned().unwrap_or_default();
                    set(&mut next, (frac * 100.).round() / 100.);
                    slid.set(true);
                    crate::settings::show_appearance(next, Some(window), cx);
                }),
                Some(Rc::new(move |_, cx| {
                    // Every release over the page comes here.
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

        let wallpaper_active = g.effective_preset() == "wallpaper"
            || effective_surface
                .as_ref()
                .is_some_and(|s| s.mode == crate::design::style::SurfaceMode::Wallpaper);
        let wallpaper = wallpaper_active.then(|| {
            let blur_value = (g.wallpaper_blur as f32 / 48.0).clamp(0.0, 1.0);
            let set_blur = Rc::new(move |a: &mut Appearance, v: f32| {
                a.glass.wallpaper_blur = (v * 48.0).round().clamp(0.0, 48.0) as u32;
            });
            let sat_value = (g.wallpaper_saturation / 2.5).clamp(0.0, 1.0);
            let set_sat = Rc::new(move |a: &mut Appearance, v: f32| {
                a.glass.wallpaper_saturation = (v * 2.5).clamp(0.0, 2.5);
            });
            let mut section = v_flex()
                .gap_2()
                .child(div().text_xs().text_color(muted).child(tr(
                    "Экспериментально: размытые обои рабочего стола.",
                )))
                .child(
                    h_flex()
                        .flex_wrap()
                        .gap_3()
                        .items_center()
                        .child(label("Размытие обоев"))
                        .child(slider("wallpaper-blur", blur_value, set_blur, cx))
                        .child(div().text_sm().child(format!("{} px", g.wallpaper_blur))),
                )
                .child(
                    h_flex()
                        .flex_wrap()
                        .gap_3()
                        .items_center()
                        .child(label("Насыщенность обоев"))
                        .child(slider("wallpaper-saturation", sat_value, set_sat, cx))
                        .child(
                            div()
                                .text_sm()
                                .child(format!("{}%", (g.wallpaper_saturation * 100.).round())),
                        ),
                );
            let mut picker_row = h_flex().flex_wrap().gap_2().items_center().child(
                Button::new("wallpaper-pick")
                    .small()
                    .label(tr("Выбрать картинку…"))
                    .on_click(cx.listener(|_, _, window, cx| {
                        let rx = cx.prompt_for_paths(PathPromptOptions {
                            files: true,
                            directories: false,
                            multiple: false,
                            prompt: Some(tr("Выбрать").into()),
                        });
                        cx.spawn_in(window, async move |this, cx| {
                            let Ok(Ok(Some(paths))) = rx.await else { return };
                            let Some(path) = paths.into_iter().next() else { return };
                            let path = path.to_string_lossy().into_owned();
                            let _ = this.update_in(cx, |_, window, cx| {
                                let mut next =
                                    cx.try_global::<Appearance>().cloned().unwrap_or_default();
                                next.glass.wallpaper_path = Some(path);
                                apply_appearance(next, Some(window), cx);
                            });
                        })
                        .detach();
                    })),
            );
            if g.wallpaper_path.is_some() {
                let reset = {
                    let mut next = current.clone();
                    next.glass.wallpaper_path = None;
                    next
                };
                picker_row = picker_row.child(
                    Button::new("wallpaper-system")
                        .small()
                        .ghost()
                        .label(tr("Системные обои"))
                        .on_click(cx.listener(move |_, _, window, cx| {
                            apply_appearance(reset.clone(), Some(window), cx)
                        })),
                );
            }
            section = section.child(picker_row);
            let loading = crate::wallpaper::is_loading(cx);
            let err = crate::wallpaper::current_error(cx);
            section
                .when(loading, |d| {
                    d.child(div().text_xs().text_color(muted).child(tr("Загрузка обоев…")))
                })
                .when_some(err, |d, e| {
                    d.child(div().text_xs().text_color(danger).child(crate::i18n::say(&e)))
                })
        });

        let opacity = (!glass::is_metal(g.effective_preset())).then(|| {
            let (real, wanted, warning_ratio) = glass::look(cx).map_or((1., 1., None), |l| {
                (
                    l.opacity,
                    l.requested_opacity,
                    l.contrast_warning.then_some(l.min_contrast),
                )
            });
            let reset = {
                let mut next = current.clone();
                reset_glass_opacity(&mut next, dark);
                next
            };
            let set_opacity = Rc::new(move |a: &mut Appearance, v: f32| {
                a.glass.opacity = Some(v);
                with_design_surface(a, dark, |s| s.opacity = v);
            });
            v_flex()
                .gap_1()
                .child(
                    h_flex()
                        .flex_wrap()
                        .gap_3()
                        .items_center()
                        .child(label("Непрозрачность"))
                        .child(slider("glass-opacity", wanted, set_opacity, cx))
                        .child(div().text_sm().child(format!("{}%", (wanted * 100.).round())))
                        .when(g.opacity.is_some(), |d| {
                            d.child(Button::new("glass-opacity-reset").xsmall().ghost().label(tr("Сбросить")).on_click(
                                cx.listener(move |_, _, window, cx| apply_appearance(reset.clone(), Some(window), cx)),
                            ))
                        }),
                )
                .when_some(warning_ratio, |d, ratio| {
                    let protect = {
                        let mut next = current.clone();
                        next.glass.contrast_policy = ContrastPolicy::Protect;
                        with_design_surface(&mut next, dark, |s| s.contrast_policy = ContrastPolicy::Protect);
                        next
                    };
                    d.child(
                        h_flex()
                            .flex_wrap()
                            .gap_2()
                            .items_center()
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(warning)
                                    .child(trf(
                                        "Контраст текста может быть ниже нормы ({}:1)",
                                        &[&format!("{ratio:.1}")],
                                    )),
                            )
                            .child(
                                Button::new("glass-opacity-protect")
                                    .xsmall()
                                    .ghost()
                                    .label(tr("Включить защиту"))
                                    .on_click(cx.listener(move |_, _, window, cx| {
                                        apply_appearance(protect.clone(), Some(window), cx)
                                    })),
                            ),
                    )
                })
                .when(real > wanted + 0.005, |d| {
                    d.child(div().text_xs().text_color(muted).child(trf(
                        "Для читаемости текста непрозрачность повышена до {}%.",
                        &[&(real * 100.).round().to_string()],
                    )))
                })
        });

        let mut policy_row = h_flex().gap_1().flex_wrap();
        for (i, label_text) in ["Предупреждать", "Защищать", "Высокий контраст"]
            .into_iter()
            .enumerate()
        {
            let choice = i;
            let next = {
                let mut next = current.clone();
                next.glass.contrast_policy = policy_at(choice);
                with_design_surface(&mut next, dark, move |s| {
                    s.contrast_policy = policy_at(choice)
                });
                next
            };
            let selected = matches!(
                (i, &effective_policy),
                (0, ContrastPolicy::Warn)
                    | (1, ContrastPolicy::Protect)
                    | (2, ContrastPolicy::HighContrast)
            );
            policy_row = policy_row.child(
                Button::new(("glass-policy", i))
                    .small()
                    .label(tr(label_text))
                    .selected(selected)
                    .on_click(cx.listener(move |_, _, window, cx| {
                        apply_appearance(next.clone(), Some(window), cx)
                    })),
            );
        }
        let policy_section = v_flex()
            .gap_1()
            .child(
                h_flex()
                    .flex_wrap()
                    .gap_3()
                    .items_center()
                    .child(label("Контраст текста"))
                    .child(policy_row),
            )
            .child(div().text_xs().text_color(muted).child(tr(
                "Предупреждать — ползунок остаётся как есть, низкий контраст показывается предупреждением. Защищать — непрозрачность сама поднимается до читаемой. Высокий контраст — сплошной фон окна.",
            )));

        let rim = effective_rim;
        let set_rim = Rc::new(move |a: &mut Appearance, v: f32| {
            let v = v.clamp(0., 1.);
            a.glass.rim = v;
            with_design_surface(a, dark, |s| s.rim = v);
        });
        let rim_row = h_flex()
            .flex_wrap()
            .gap_3()
            .items_center()
            .child(label("Верхний блик"))
            .child(slider("glass-rim", rim, set_rim, cx))
            .child(div().text_sm().child(format!("{}%", (rim * 100.).round())));

        let own = (g.preset == "custom").then(|| {
            let state = self.picker(
                "glass",
                crate::themes::parse(&g.tint).unwrap_or(primary),
                window,
                cx,
            );
            let blur = with(&|g| g.blur = !g.blur);
            let set_shine = Rc::new(move |a: &mut Appearance, v: f32| a.glass.shine = v);
            v_flex()
                .gap_2()
                .child(h_flex().gap_3().items_center().child(label("Цвет")).child(ColorPicker::new(&state)))
                .child(
                    h_flex()
                        .flex_wrap()
                        .gap_3()
                        .items_center()
                        .child(label("Блик"))
                        .child(slider("glass-shine", g.shine, set_shine, cx))
                        .child(div().text_sm().child(format!("{}%", (g.shine * 100.).round()))),
                )
                .child(self.toggle_row(
                    "glass-blur",
                    g.blur,
                    "Размывать то, что за окном",
                    None,
                    move |_, cx| apply_appearance(blur.clone(), None, cx),
                    cx,
                ))
        });

        let solid = {
            let mut next = current.clone();
            let value = !effective_solid_files;
            next.glass.solid_files = value;
            with_design_surface(&mut next, dark, |s| s.solid_files = value);
            next
        };
        v_flex()
            .gap_3()
            .child(switch)
            .child(samples)
            .children(wallpaper)
            .children(opacity)
            .child(policy_section)
            .child(rim_row)
            .children(own)
            .child(self.toggle_row(
                "glass-solid",
                effective_solid_files,
                "Список файлов на сплошном фоне",
                None,
                move |_, cx| apply_appearance(solid.clone(), None, cx),
                cx,
            ))
            .when(cfg!(target_os = "linux") && glass::behind(cx) == WindowBackgroundAppearance::Blurred, |d| {
                d.child(div().text_xs().text_color(muted).child(tr(
                    "Размытие делает рабочий стол: оно есть в KDE Plasma. Там, где его нет, стекло просто прозрачное.",
                )))
            })
    }

    /// Animations and smooth scrolling.
    fn render_motion(&self, cx: &mut Context<Self>) -> Div {
        let general = General::get(cx);
        let mut modes = h_flex().flex_wrap().gap_1();
        for (i, (key, label)) in
            [("system", tr("Как в системе")), ("on", tr("Включены")), ("off", tr("Выключены"))].into_iter().enumerate()
        {
            let on = general.motion == key || (key == "system" && !matches!(general.motion.as_str(), "on" | "off"));
            let next = General { motion: key.into(), ..general.clone() };
            modes = modes.child(
                Button::new(("motion", i))
                    .small()
                    .label(label)
                    .selected(on)
                    .on_click(cx.listener(move |_, _, _, cx| set_general(next.clone(), cx))),
            );
        }
        v_flex()
            .gap_2()
            .child(
                h_flex()
                    .flex_wrap()
                    .gap_3()
                    .items_center()
                    .child(div().w(crate::ui::s(170.)).flex_shrink_0().text_sm().child(tr("Анимации")))
                    .child(modes),
            )
            .child(self.toggle_row(
                "smooth-scroll",
                general.smooth_scroll,
                "Плавная прокрутка колесом",
                Some("Тачпад прокручивает плавно всегда."),
                |_, cx| {
                    let mut g = General::get(cx);
                    g.smooth_scroll = !g.smooth_scroll;
                    set_general(g, cx);
                },
                cx,
            ))
    }

    pub(super) fn reset_btn(
        &self,
        id: &'static str,
        restore: impl Fn(&mut General, &General) + 'static,
        cx: &Context<Self>,
    ) -> Button {
        Button::new(SharedString::from(format!("reset-{id}")))
            .ghost()
            .small()
            .label("↺")
            .named_tooltip(tr("Сбросить по умолчанию"))
            .on_click(cx.listener(move |this, _, _, cx| {
                cx.stop_propagation();
                let mut general = General::get(cx);
                restore(&mut general, &this.defaults);
                set_general(general, cx);
            }))
    }

    // Only rows backed by General can be restored via set_general.
    pub(super) fn toggle_field(id: &str) -> Option<fn(&mut General) -> &mut bool> {
        Some(match id {
            "show-extensions" => |g| &mut g.show_extensions,
            "cut-names-in-middle" => |g| &mut g.cut_names_in_middle,
            "empty-hints" => |g| &mut g.empty_hints,
            "show-hidden" => |g| &mut g.show_hidden,
            "show-parent-row" => |g| &mut g.show_parent_row,
            "show-system" => |g| &mut g.show_system,
            "localized-names" => |g| &mut g.localized_names,
            "show-link-targets" => |g| &mut g.show_link_targets,
            "folder-sizes" => |g| &mut g.folder_sizes,
            "compact-columns" => |g| &mut g.columns.compact,
            "adaptive-view" => |g| &mut g.adaptive_view,
            "ui-hover-cards" => |g| &mut g.ui.hover_cards,
            "mouse-gestures" => |g| &mut g.mouse_gestures,
            "list-scrollbar" => |g| &mut g.list_scrollbar,
            "middle-autoscroll" => |g| &mut g.middle_autoscroll,
            "smooth-scroll" => |g| &mut g.smooth_scroll,
            "smooth-zoom" => |g| &mut g.smooth_zoom,
            "clipboard-uri-list" => |g| &mut g.clipboard_files,
            "size-in-kb" => |g| &mut g.size_in_kb,
            "sanitize-rename" => |g| &mut g.sanitize_rename,
            "keep-in-tray" => |g| &mut g.keep_in_tray,
            "catch-explorer" => |g| &mut g.catch_explorer,
            "fast-recycle" => |g| &mut g.fast_recycle,
            "disk-queue" => |g| &mut g.disk_queue_enabled,
            "auto-update" => |g| &mut g.auto_update,
            "show-whats-new" => |g| &mut g.show_whats_new,
            "feat-clouds" => |g| &mut g.ui.feat_clouds,
            _ => return None,
        })
    }
}
