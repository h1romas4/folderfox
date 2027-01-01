//! Settings transfer, problem report, conversion and the system page.

use super::*;

impl SettingsView {
    /// Export, import, and settings next to the program.
    fn render_transfer(&self, cx: &mut Context<Self>) -> Div {
        use crate::settings_file::{self, Portable};
        let muted = cx.theme().muted_foreground;
        let export = cx.listener(|_, _: &ClickEvent, _, cx| {
            let dir = dirs::document_dir().or_else(dirs::home_dir).unwrap_or_default();
            let rx = cx.prompt_for_new_path(&dir, Some(&settings_file::suggested_name()));
            cx.spawn(async move |this, cx| {
                let Ok(Ok(Some(to))) = rx.await else { return };
                let result = cx.background_spawn(async move { settings_file::export(&to).map(|_| to) }).await;
                let _ = this.update(cx, |this, cx| {
                    this.transfer_note = Some(match result {
                        Ok(p) => trf("Сохранено: {}", &[&p.display()]).into(),
                        Err(e) => trf("Не удалось сохранить: {}", &[&crate::i18n::say(&e)]).into(),
                    });
                    cx.notify();
                });
            })
            .detach();
        });
        let import = cx.listener(|_, _: &ClickEvent, window, cx| {
            let rx = cx.prompt_for_paths(PathPromptOptions {
                files: true,
                directories: false,
                multiple: false,
                prompt: Some(tr("Выбрать").into()),
            });
            cx.spawn_in(window, async move |this, cx| {
                let Ok(Ok(Some(paths))) = rx.await else { return };
                let Some(from) = paths.into_iter().next() else { return };
                let read = cx.background_spawn(async move { settings_file::read(&from) }).await;
                let _ = this.update_in(cx, |this, window, cx| match read {
                    Ok(incoming) => this.ask_import(incoming, window, cx),
                    Err(e) => {
                        this.transfer_note = Some(crate::i18n::say(&e).into());
                        cx.notify();
                    }
                });
            })
            .detach();
        });
        let state = self.portable;
        let hint = match state {
            Portable::On | Portable::Off => "Настройки лежат рядом с программой и переезжают вместе с ней, например на флешке. Пароли облаков на другом компьютере придётся ввести снова.",
            Portable::Fixed => "Папка настроек задана снаружи: переменной FOLDERFOX_CONFIG_DIR или папкой рядом с программой.",
            Portable::Unavailable => "Недоступно: в папку программы нельзя записывать.",
        };
        v_flex()
            .gap_2()
            .child(
                h_flex()
                    .gap_2()
                    .child(Button::new("settings-export").small().label(tr("Экспорт в файл…")).on_click(export))
                    .child(Button::new("settings-import").small().label(tr("Импорт из файла…")).on_click(import)),
            )
            .child(div().text_xs().text_color(muted).child(tr(
                "В файл входят настройки, темы, клавиши, метки и свои действия. Облака, серверы, пароли и открытые вкладки не входят.",
            )))
            .when_some(self.transfer_note.clone(), |d, note| d.child(div().text_xs().child(note)))
            .when(self.import_ready, |d| {
                d.child(h_flex().child(
                    Button::new("settings-restart").small().primary().label(tr("Перезапустить сейчас")).on_click(
                        cx.listener(|this, _, window, cx| {
                            if let Some(note) = restart_blocked_note(crate::has_active_jobs()) {
                                this.transfer_note = Some(note.into());
                                gpui_kit::component::WindowExt::push_notification(window, note.to_string(), cx);
                                cx.notify();
                                return;
                            }
                            if let Err(e) = settings_file::restart(cx) {
                                this.transfer_note = Some(crate::i18n::say(&e).into());
                                cx.notify();
                            }
                        }),
                    ),
                ))
            })
            .child(self.toggle_row(
                "portable-mode",
                matches!(state, Portable::On | Portable::Fixed),
                "Портативный режим",
                Some(hint),
                move |this, cx| {
                    if !matches!(state, Portable::On | Portable::Off) {
                        return;
                    }
                    let result = settings_file::set_portable(state == Portable::Off);
                    this.portable = settings_file::portable();
                    this.transfer_note = result.err().map(SharedString::from);
                    cx.notify();
                },
                cx,
            ))
    }

    /// Own actions run programs, so an import never happens unasked.
    fn ask_import(&mut self, incoming: crate::settings_file::Incoming, window: &mut Window, cx: &mut Context<Self>) {
        use crate::ui::CenteredDialog as _;
        use gpui_kit::component::WindowExt as _;
        let view = cx.entity().downgrade();
        let incoming = Arc::new(incoming);
        let submitted = Rc::new(std::cell::Cell::new(false));
        let submit: Rc<dyn Fn(&mut Window, &mut App)> = {
            let (view, incoming, submitted) = (view.clone(), incoming.clone(), submitted.clone());
            Rc::new(move |window, cx| {
                if submitted.replace(true) {
                    return;
                }
                let (view, taken) = (view.clone(), incoming.clone());
                window.close_dialog(cx);
                cx.spawn(async move |cx| {
                    let result = cx
                        .background_executor()
                        .spawn(async move { crate::settings_file::stage(&taken) })
                        .await;
                    let _ = view.update(cx, |this, cx| {
                        this.import_ready = result.is_ok();
                        this.transfer_note = Some(match &result {
                            Ok(()) => tr("Готово: применится при следующем запуске.").into(),
                            Err(e) => e.clone().into(),
                        });
                        cx.notify();
                    });
                })
                .detach();
            })
        };
        window.open_centered(cx, move |dialog, _, _| {
            let submit_ok = submit.clone();
            let submit_btn = submit.clone();
            dialog
                .title(crate::ui::dialog_title(tr("Заменить настройки?")))
                .w(crate::ui::s(460.))
                .on_ok(move |_, window, cx| {
                    submit_ok(window, cx);
                    false
                })
                .child(
                    v_flex()
                        .gap_2()
                        .child(tr("Настройки из файла вступят в силу при следующем запуске. Нынешние сохранятся в папке настроек."))
                        .when(incoming.actions > 0, |d| {
                            d.child(trf(
                                "В файле есть команды, которые запускают программы: {} (свои действия, кнопки панели инструментов, терминал, редактор). Берите такой файл только у тех, кому доверяете.",
                                &[&incoming.actions],
                            ))
                        }),
                )
                .footer(
                crate::ui::Commands::default()
                        .child(
                            Button::new("import-no")
                                .small()
                                .label(tr("Отмена"))
                                .on_click(|_, window, cx| window.close_dialog(cx)),
                        )
                        .child(Button::new("import-yes").small().primary().label(tr("Заменить")).on_click(
                            move |_, window, cx| {
                                submit_btn(window, cx);
                            },
                        )),
                )
        });
    }

    /// "Report a problem": makes the zip and shows where it is.
    pub(super) fn render_report(&self, cx: &mut Context<Self>) -> Div {
        let muted = cx.theme().muted_foreground;
        let on = General::get(cx).keep_log;
        let make = cx.listener(|_, _: &ClickEvent, _, cx| {
            cx.spawn(async move |this, cx| {
                let made = cx.background_spawn(async { crate::report::make() }).await;
                let _ = this.update(cx, |this, cx| {
                    this.report = Some(made);
                    cx.notify();
                });
            })
            .detach();
        });
        v_flex()
            .gap_2()
            .child(div().text_sm().child(tr(
                "Отчёт — архив в «Загрузках»: версия, система, короткий журнал и настройки. Имена файлов, адреса и логины из него убраны. Сам он никуда не отправляется: посмотрите, что внутри, и приложите к описанию на GitHub.",
            )))
            .child(
                h_flex()
                    .gap_2()
                    .child(Button::new("report-make").small().label(tr("Собрать отчёт")).on_click(make))
                    .child(Button::new("report-issue").small().ghost().label(tr("Описать проблему на GitHub")).on_click(
                        |_, _, _| {
                            let _ = crate::ops::open(std::path::Path::new(&format!("{}/issues/new", crate::about::REPO)));
                        },
                    )),
            )
            .when_some(self.report.as_ref(), |d, made| match made {
                Ok(path) => {
                    let dir = path.parent().map(std::path::Path::to_path_buf);
                    d.child(
                        h_flex()
                            .gap_2()
                            .child(div().text_xs().child(trf("Сохранено: {}", &[&path.display()])))
                            .child(Button::new("report-show").xsmall().ghost().label(tr("Показать в папке")).on_click(
                                cx.listener(move |this, _, window, cx| this.open_folder(dir.clone(), window, cx)),
                            )),
                    )
                }
                Err(e) => d.child(div().text_xs().text_color(muted).child(trf("Не удалось сохранить: {}", &[e]))),
            })
            .child(self.toggle_row(
                "keep-log",
                on,
                "Вести журнал для отчётов",
                Some("Последние операции и ошибки хранятся в памяти, сбои — в файле на этом компьютере."),
                |_, cx| {
                    let mut g = General::get(cx);
                    g.keep_log = !g.keep_log;
                    set_general(g, cx);
                },
                cx,
            ))
    }

    pub(super) fn toggle_row(
        &self,
        id: &'static str,
        checked: bool,
        label: &'static str,
        hint: Option<&'static str>,
        on_toggle: impl Fn(&mut Self, &mut Context<Self>) + 'static,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let theme = cx.theme();
        let (accent, muted) = (theme.accent, theme.muted_foreground);
        let row = h_flex()
            .id(id)
            .gap_3()
            // The highlight reaches past the text edge of the card.
            .mx_neg_2()
            .px_2()
            .py_1p5()
            .rounded_md()
            .items_start()
            .cursor_pointer()
            .hover(move |d| d.bg(accent))
            .child(
                div().pt(crate::ui::s(2.)).child(
                    Checkbox::new(SharedString::from(format!("{id}-box")))
                        .accessibility_label(tr(label))
                        .checked(checked),
                ),
            )
            .child(
                v_flex()
                    .flex_1()
                    .min_w_0()
                    .child(div().text_sm().child(tr(label)))
                    .when_some(hint, |d, h| d.child(div().text_xs().text_color(muted).child(tr(h)))),
            )
            .when_some(Self::toggle_field(id), |row, field| {
                let default = *field(&mut self.defaults.clone());
                row.when(checked != default, |row| {
                    row.child(self.reset_btn(id, move |g, _| *field(g) = default, cx))
                })
            })
            .on_click(cx.listener(move |this, _, _, cx| on_toggle(this, cx)))
            .into_any_element();
        if self.found.borrow().is_some() && self.query_matches(label, hint) {
            if let Some(found) = self.found.borrow_mut().as_mut() {
                found.push((self.found_tab.get(), row));
            }
            return div().into_any_element();
        }
        row
    }

    /// ffmpeg path and quality presets of "Convert to".
    pub(super) fn render_convert_body(&mut self, cx: &mut Context<Self>) -> Div {
        use crate::convert::ConvertConfig;
        let cfg = General::get(cx).convert;
        let muted = cx.theme().muted_foreground;
        let found = crate::convert::ffmpeg_path(&cfg);
        let status = match &found {
            Some(p) => trf("ffmpeg: {}", &[&p.display()]),
            None => tr("ffmpeg не найден — аудио и видео конвертироваться не будут. Его можно получить на странице «Программы» или указать путь.").to_string(),
        };
        fn row(
            id: &'static str,
            label: &'static str,
            options: Vec<(u32, String)>,
            current: u32,
            set: fn(&mut ConvertConfig, u32),
            cx: &mut Context<SettingsView>,
        ) -> Div {
            let mut r = h_flex().gap_1().flex_wrap().items_center().child(
                div().text_sm().w(crate::ui::s(170.)).flex_shrink_0().child(tr(label)),
            );
            for (i, (value, text)) in options.into_iter().enumerate() {
                r = r.child(
                    Button::new((id, i))
                        .small()
                        .label(text)
                        .selected(value == current)
                        .on_click(cx.listener(move |_, _, _, cx| {
                            let mut g = General::get(cx);
                            set(&mut g.convert, value);
                            set_general(g, cx);
                        })),
                );
            }
            r
        }
        v_flex()
            .gap_2()
            .child(Input::new(&self.ffmpeg_input).small())
            .child(div().text_xs().text_color(muted).child(status))
            .child(row(
                "cv-crf",
                "Качество видео",
                vec![(18, tr("Высокое").into()), (23, tr("Среднее").into()), (28, tr("Компактное").into())],
                u32::from(cfg.video_crf),
                |c, v| c.video_crf = v as u8,
                cx,
            ))
            .child(row(
                "cv-height",
                "Макс. высота видео",
                vec![(0, tr("Как в оригинале").into()), (2160, "2160p".into()), (1080, "1080p".into()), (720, "720p".into()), (480, "480p".into())],
                cfg.max_height,
                |c, v| c.max_height = v,
                cx,
            ))
            .child(row(
                "cv-abr",
                "Битрейт звука",
                [128, 192, 256, 320].into_iter().map(|k| (k, trf("{} кбит/с", &[&k]))).collect(),
                cfg.audio_kbps,
                |c, v| c.audio_kbps = v,
                cx,
            ))
            .child(row(
                "cv-gifw",
                "Ширина GIF",
                [320, 480, 640, 800].into_iter().map(|w| (w, trf("{} пикс.", &[&w]))).collect(),
                cfg.gif_width,
                |c, v| c.gif_width = v,
                cx,
            ))
            .child(row(
                "cv-giffps",
                "Кадров в секунду GIF",
                [10, 12, 15, 24].into_iter().map(|f| (f, f.to_string())).collect(),
                cfg.gif_fps,
                |c, v| c.gif_fps = v,
                cx,
            ))
            .child(div().text_xs().text_color(muted).child(tr(
                "Документы, таблицы и изображения конвертируются встроенными библиотеками. Результат сохраняется рядом с исходником; существующие файлы не перезаписываются.",
            )))
    }

    pub(super) fn render_system_section(&mut self, cx: &mut Context<Self>) -> impl IntoElement {
        let general = General::get(cx);
        let muted = cx.theme().muted_foreground;

        let win_card = if cfg!(windows) {
            let catch_on = general.catch_explorer;
            let open_in_on = crate::defaultfm::is_open_in_menu();
            #[cfg(windows)]
            let dlg_on = folderfox_win::dialog_reg::is_enabled();
            #[cfg(not(windows))]
            let dlg_on = false;
            let body = v_flex()
                .gap_2()
                .child(self.toggle_row(
                    "win-open-in-menu",
                    open_in_on,
                    "Пункт «Открыть в FolderFox» в ПКМ Проводника",
                    None,
                    move |this, cx| {
                        let res = crate::defaultfm::set_open_in_menu(!open_in_on);
                        this.default_note = Some(match res {
                            Ok(()) => tr("Пункт меню Проводника обновлён.").into(),
                            Err(e) => trf("Ошибка: {}", &[&crate::i18n::say(&e)]).into(),
                        });
                        cx.notify();
                    },
                    cx,
                ))
                .child(self.toggle_row(
                    "catch-explorer",
                    catch_on,
                    "Перехватывать новые окна Проводника",
                    None,
                    |_, cx| {
                        let mut g = General::get(cx);
                        g.catch_explorer = !g.catch_explorer;
                        set_general(g, cx);
                    },
                    cx,
                ))
                .child(
                    h_flex()
                        .gap_2()
                        .items_center()
                        .pt_1()
                        .child(div().text_xs().text_color(muted).child(if dlg_on {
                            tr("Диалоги Открыть/Сохранить: FolderFox активен")
                        } else {
                            tr("Диалоги Открыть/Сохранить: стандартные Windows")
                        }))
                        .child(
                            Button::new("win-dlg-toggle")
                                .small()
                                .label(if dlg_on {
                                    tr("Отключить диалоги FolderFox")
                                } else {
                                    tr("Заменить диалоги Открыть/Сохранить")
                                })
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    #[cfg(windows)]
                                    {
                                        let res = if folderfox_win::dialog_reg::is_enabled() {
                                            folderfox_win::dialog_reg::disable()
                                        } else {
                                            std::env::current_exe()
                                                .map_err(|e| e.to_string())
                                                .and_then(|exe| folderfox_win::dialog_reg::enable(&exe))
                                        };
                                        this.default_note = Some(match res {
                                            Ok(()) => tr("Настройка системных диалогов обновлена.").into(),
                                            Err(e) => trf("Ошибка: {}", &[&crate::i18n::say(&e)]).into(),
                                        });
                                        cx.notify();
                                    }
                                    #[cfg(not(windows))]
                                    let _ = (this, cx);
                                })),
                        ),
                );
            Some(self.settings_card("Интеграция с Windows", body, cx))
        } else {
            None
        };

        let mut ops_body = v_flex().gap_2();
        if cfg!(windows) {
            ops_body = ops_body.child(self.toggle_row(
                "fast-recycle",
                general.fast_recycle,
                "Быстрое удаление в корзину ($Recycle.Bin)",
                Some("Мгновенное перемещение локальных файлов напрямую в $Recycle.Bin с автооткатом на системный Shell для сети и OneDrive."),
                |_, cx| {
                    let mut g = General::get(cx);
                    g.fast_recycle = !g.fast_recycle;
                    set_general(g, cx);
                },
                cx,
            ));
        }
        ops_body = ops_body.child(self.toggle_row(
            "disk-queue",
            general.disk_queue_enabled,
            "Очередь операций по дискам",
            Some("Выстраивает параллельные копирования на один физический диск в очередь, а на разные диски запускает одновременно."),
            |_, cx| {
                let mut g = General::get(cx);
                g.disk_queue_enabled = !g.disk_queue_enabled;
                set_general(g, cx);
            },
            cx,
        ));
        if general.disk_queue_enabled {
            let mut slots = h_flex()
                .gap_1p5()
                .items_center()
                .child(div().text_xs().text_color(muted).child(tr("Одновременных операций на один диск:")));
            for n in [1usize, 2, 4] {
                let next = General { disk_queue_max_per_disk: n, ..general.clone() };
                slots = slots.child(
                    Button::new(("disk-queue-max", n))
                        .xsmall()
                        .label(n.to_string())
                        .selected(general.disk_queue_max_per_disk == n)
                        .on_click(cx.listener(move |_, _, _, cx| set_general(next.clone(), cx))),
                );
            }
            if general.disk_queue_max_per_disk != self.defaults.disk_queue_max_per_disk {
                slots = slots.child(self.reset_btn("disk-queue-max", |g, defaults| {
                    g.disk_queue_max_per_disk = defaults.disk_queue_max_per_disk;
                }, cx));
            }
            ops_body = ops_body.child(slots);
        }

        let auto_update_hint = if cfg!(target_os = "macos") {
            "Проверяет новые версии в фоне; установка выполняется вручную со страницы релиза."
        } else {
            "Проверка цифровой подписи, автооткат, если новая версия не запустилась; пауза во время копирования и на лимитном интернете. Работает в Windows, для tar.gz и AppImage в доступной для записи папке."
        };
        let updates_body = v_flex()
            .gap_2()
            .child(self.toggle_row(
                "auto-update",
                general.auto_update,
                auto_update_label(),
                Some(auto_update_hint),
                |_, cx| {
                    let mut g = General::get(cx);
                    g.auto_update = !g.auto_update;
                    set_general(g, cx);
                },
                cx,
            ))
            .child(self.toggle_row(
                "show-whats-new",
                general.show_whats_new,
                "Показывать «Что нового» после обновления",
                None,
                |_, cx| {
                    let mut g = General::get(cx);
                    g.show_whats_new = !g.show_whats_new;
                    set_general(g, cx);
                },
                cx,
            ))
            .child(
                div().w(crate::ui::s(340.)).child(Input::new(&self.mirror_input).small()),
            )
            .child(crate::updater_ui::controls(cx));

        let tools_body = h_flex()
            .gap_2()
            .child(Button::new("open-speedtest").small().label(tr("Тест скорости диска/сети…")).on_click(
                cx.listener(|_, _, window, cx| {
                    crate::speedtest::open(window, cx);
                }),
            ))
            .child(Button::new("open-config-dir").small().ghost().label(tr("Папка настроек")).on_click(
                cx.listener(|this, _, window, cx| {
                    this.open_folder(crate::util::config_dir(), window, cx);
                }),
            ));

        v_flex()
            .gap_4()
            .child(self.settings_card("Файловые операции и очередь дисков", ops_body, cx))
            .child(self.settings_card("Обновления", updates_body, cx))
            .child(self.settings_card("Перенос настроек", self.render_transfer(cx), cx))
            .when(!cfg!(target_os = "macos"), |v| {
                let tray_body = v_flex().child(self.toggle_row(
                    "keep-in-tray",
                    general.keep_in_tray,
                    "Фоновый режим в трее (быстрый старт)",
                    Some("При закрытии окна освобождает кэши и рабочий набор ОЗУ."),
                    |_, cx| {
                        let mut g = General::get(cx);
                        g.keep_in_tray = !g.keep_in_tray;
                        set_general(g, cx);
                    },
                    cx,
                ));
                v.child(self.settings_card("Фоновый режим", tray_body, cx))
            })
            .children(win_card)
            .when(!cfg!(target_os = "macos"), |v| {
                let fm_body = v_flex().child(self.render_default_fm(cx));
                v.child(self.settings_card("Файловый менеджер по умолчанию", fm_body, cx))
            })
            .child(self.settings_card("Диагностика", tools_body, cx))
            .child(self.related(
                &[(Page::Workspace, "своё или системное меню"), (Page::About, "версия и отчёт о проблеме")],
                cx,
            ))
    }
}
