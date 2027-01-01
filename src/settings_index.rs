//! Search, index, preview and keys sections.

use super::*;

impl SettingsView {
    pub(super) fn render_search_section(&mut self, cx: &mut Context<Self>) -> impl IntoElement {
        let general = General::get(cx);
        let muted = cx.theme().muted_foreground;
        let index = if cfg!(windows) { "Everything" } else { "locate" };
        let mut row = h_flex().gap_1().flex_wrap();
        for (i, (key, label)) in [
            ("auto", tr("Индекс, иначе fzf или обход")),
            ("folderfox", tr("Индекс FolderFox")),
            ("index", index),
            ("fzf", "fzf"),
            ("builtin", tr("Обход текущей папки")),
        ]
        .into_iter()
        .enumerate()
        {
            let next = General { search: key.into(), ..general.clone() };
            row = row.child(
                Button::new(("search-engine", i))
                    .small()
                    .label(label)
                    .selected(general.search == key)
                    .on_click(cx.listener(move |_, _, _, cx| set_general(next.clone(), cx))),
            );
        }
        if general.search != self.defaults.search {
            row = row.child(self.reset_btn("search-engine", |g, defaults| g.search.clone_from(&defaults.search), cx));
        }
        let engine_body = v_flex()
            .gap_2()
            .child(row)
            .child(div().text_xs().text_color(muted).child(
                tr("«Авто»: сначала индекс FolderFox (если построен), затем Everything (Windows) или locate (Linux), иначе fzf или обход папки."),
            ));
        let idx_body = v_flex().child(self.render_index(cx));
        let drives_empty = self.index_drives.is_empty();
        let drives = self.settings_card("Диски в индексе", self.render_index_drives(cx), cx);

        v_flex()
            .gap_4()
            .child(self.settings_card("Поиск по диску (Ctrl+E)", engine_body, cx))
            .child(self.settings_card("Индекс FolderFox (встроенный аналог Everything)", idx_body, cx))
            .when(!drives_empty, |d| d.child(drives))
    }

    /// Refreshes cached `index::status()` / `index::config()` / `mft_build::state()` asynchronously.
    fn refresh_index_state(&mut self, cx: &mut Context<Self>) {
        cx.spawn(async move |this, cx| {
            let (st, cfg, mft) = cx
                .background_spawn(async {
                    (crate::index::status(), crate::index::config(), crate::mft_build::state())
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                this.index_status = Some(st);
                this.index_config = Some(cfg);
                this.mft_status = Some(mft);
                cx.notify();
            });
        })
        .detach();
    }

    /// Polls the index status while a build (own or the elevated MFT one) runs.
    fn poll_index_briefly(&mut self, cx: &mut Context<Self>) {
        self._index_poll = Some(cx.spawn(async move |this, cx| {
            for _ in 0..30 {
                cx.background_executor().timer(std::time::Duration::from_millis(500)).await;
                let (st, cfg, mft) = cx
                    .background_spawn(async {
                        (crate::index::status(), crate::index::config(), crate::mft_build::state())
                    })
                    .await;
                let keep_waiting = st.building.is_some() || mft.running;
                if this
                    .update(cx, |this, cx| {
                        this.index_status = Some(st);
                        this.index_config = Some(cfg);
                        this.mft_status = Some(mft);
                        cx.notify();
                        if !keep_waiting {
                            this._index_poll = None;
                        }
                    })
                    .is_err()
                    || !keep_waiting
                {
                    break;
                }
            }
            let _ = this.update(cx, |this, _| {
                this._index_poll = None;
            });
        }));
    }

    /// "Индекс FolderFox": status, live tracking, build buttons, exclusions.
    /// A switch per drive. Leaving one out takes its files out of the index.
    fn render_index_drives(&self, cx: &mut Context<Self>) -> Div {
        let excluded = self.index_config.clone().unwrap_or_default().excluded;
        let busy = crate::index::is_building();
        let muted = cx.theme().muted_foreground;
        let mut list = v_flex().gap_0p5().child(div().text_xs().text_color(muted).child(tr(
            "Выключите диски, на которых не нужен поиск: индекс станет меньше и обновляться будет быстрее.",
        )));
        for (i, (path, label)) in self.index_drives.iter().enumerate() {
            let on = !excluded.iter().any(|e| crate::util::path_eq(e, path));
            let dir = path.clone();
            list = list.child(
                h_flex()
                    .id(("index-drive", i))
                    .gap_3()
                    .py_1()
                    .cursor_pointer()
                    .child(Checkbox::new(("index-drive-box", i)).checked(on).disabled(busy))
                    .child(div().text_sm().child(label.clone()))
                    .on_click(cx.listener(move |this, _, window, cx| {
                        if crate::index::is_building() {
                            return;
                        }
                        if let Err(e) = crate::index::set_excluded(&dir, on) {
                            gpui_kit::component::WindowExt::push_notification(window, crate::i18n::say(&e), cx);
                        }
                        this.refresh_index_state(cx);
                        this.poll_index_briefly(cx);
                    })),
            );
        }
        list
    }

    fn render_index(&mut self, cx: &mut Context<Self>) -> impl IntoElement {
        let muted = cx.theme().muted_foreground;
        let primary = cx.theme().primary;
        let st = self.index_status.clone().unwrap_or_default();
        let cfg = self.index_config.clone().unwrap_or_default();
        let mft = self.mft_status.clone().unwrap_or_default();
        // Redraw twice a second while a build runs.
        if (st.building.is_some() || mft.running) && self._index_poll.is_none() {
            self.poll_index_briefly(cx);
        }
        let line = match (&st.building, st.records) {
            (Some(n), _) => trf("Строится… найдено путей: {}", &[&n]),
            (None, Some(n)) => trf(
                "Путей: {} · на диске {} · построен {}",
                &[&n, &crate::fs::format_size(st.bytes), &crate::fs::format_time(st.built)],
            ),
            (None, None) => tr("Индекс не построен").to_string(),
        };
        let live_line = if st.watched > 0 {
            if cfg!(windows) {
                trf("Изменения отслеживаются: дисков {}", &[&st.watched])
            } else {
                trf("Изменения отслеживаются: папок {}", &[&st.watched])
            }
        } else {
            tr("Изменения не отслеживаются").to_string()
        };
        let changed_line = (st.changed_dirs > 0).then(|| {
            trf("С момента постройки изменилось папок: {} (записей в них: {})", &[&st.changed_dirs, &st.changed_entries])
        });
        let building = st.building.is_some();
        let report = |r: Result<(), String>, window: &mut Window, cx: &mut App| {
            if let Err(e) = r {
                gpui_kit::component::WindowExt::push_notification(window, crate::i18n::say(&e), cx);
            }
        };
        let mut excluded = v_flex().gap_0p5();
        let has_excluded = !cfg.excluded.is_empty();
        let drives = &self.index_drives;
        let folders = cfg.excluded.into_iter().filter(|e| !drives.iter().any(|d| crate::util::path_eq(&d.0, e)));
        for (i, dir) in folders.enumerate() {
            excluded = excluded.child(
                h_flex()
                    .gap_2()
                    .items_center()
                    .child(div().flex_1().min_w_0().truncate().text_xs().child(dir.display().to_string()))
                    .child(Button::new(("index-include", i)).xsmall().ghost().label(tr("Вернуть")).on_click(
                        cx.listener(move |this, _, window, cx| {
                            report(crate::index::set_excluded(&dir, false), window, cx);
                            this.refresh_index_state(cx);
                        }),
                    )),
            );
        }

        let building = building || mft.running;
        let fast = cfg.fast;
        let format = h_flex()
            .id("index-fast")
            .gap_3()
            .py_1()
            .cursor_pointer()
            .child(Checkbox::new("index-fast-box").checked(fast).disabled(building))
            .child(
                v_flex()
                    .flex_1()
                    .min_w_0()
                    .child(div().text_sm().child(tr("Быстрый индекс с размерами и датами")))
                    .child(div().text_xs().text_color(muted).child(tr(
                        "Занимает больше места на диске и больше памяти, зато быстрее ищет по одной-двум буквам и сортирует по имени, размеру и дате среди всех совпадений, а не среди первых найденных. Размеры и даты в нём — на момент последнего сканирования. При переключении индекс строится заново, до готовности работает прежний.",
                    )))
                    .when(cfg!(windows) && fast, |d| {
                        d.child(div().text_xs().text_color(muted).child(tr(
                            "MFT не содержит размеров и дат: после «Быстро через MFT» такая сортировка заработает, когда вы нажмёте «Обновить индекс».",
                        )))
                    }),
            )
            .on_click(cx.listener(move |this, _, window, cx| {
                if building {
                    return;
                }
                report(crate::index::set_fast(!fast), window, cx);
                this.refresh_index_state(cx);
                this.poll_index_briefly(cx);
            }));

        let background = self.index_config.as_ref().is_some_and(|c| c.agent);
        let agent = h_flex()
            .id("index-agent")
            .items_start()
            .gap_3()
            .py_1()
            .cursor_pointer()
            .child(Checkbox::new("index-agent-box").checked(background))
            .child(
                v_flex()
                    .flex_1()
                    .min_w_0()
                    .child(div().text_sm().child(tr("Обновлять индекс, когда FolderFox закрыт")))
                    .child(div().text_xs().text_color(muted).child(tr(
                        "После выхода из FolderFox и при входе в систему работает небольшой фоновый процесс без окна с низким приоритетом: изменения попадают в поиск и без открытой программы. Пока FolderFox запущен, этот процесс не работает.",
                    ))),
            )
            .on_click(cx.listener(move |this, _, window, cx| {
                report(folderfox_index::agent::set_enabled(!background), window, cx);
                this.refresh_index_state(cx);
            }));

        v_flex()
            .gap_2()
            .child(div().text_xs().text_color(muted).child(line))
            .child(div().text_xs().text_color(if st.watched > 0 { primary } else { muted }).child(live_line))
            .when_some(changed_line, |d, l| d.child(div().text_xs().text_color(muted).child(l)))
            .when(st.watch_limit, |d| {
                d.child(div().text_xs().text_color(cx.theme().warning).child(tr(
                    "Достигнут лимит inotify: часть папок не отслеживается сразу, их изменения подхватываются раз в 30 минут. Лимит поднимается через sysctl fs.inotify.max_user_watches или переменную FOLDERFOX_MAX_INOTIFY_WATCHES.",
                )))
            })
            .when(mft.running, |d| d.child(div().text_xs().text_color(primary).child(tr("Индекс строится через MFT…"))))
            .when_some(mft.error, |d, e| {
                d.child(div().text_xs().text_color(cx.theme().danger).child(trf("Постройка через MFT не удалась: {}", &[&crate::i18n::say(&e)])))
            })
            .when_some(st.error, |d, e| d.child(div().text_xs().text_color(cx.theme().danger).child(crate::i18n::say(&e))))
            .child(
                h_flex()
                    .gap_1()
                    .child(
                        Button::new("index-build")
                            .small()
                            .label(if st.records.is_some() { tr("Обновить индекс") } else { tr("Построить индекс") })
                            .disabled(building)
                            .on_click(cx.listener(move |this, _, window, cx| {
                                report(crate::index::rebuild_all(), window, cx);
                                this.poll_index_briefly(cx);
                            })),
                    )
                    .when(cfg!(windows), |r| {
                        r.child(
                            Button::new("index-mft")
                                .small()
                                .label(tr("Быстро через MFT (UAC)"))
                                .disabled(building)
                                .on_click(cx.listener(move |this, _, window, cx| {
                                    report(crate::mft_build::start_elevated(), window, cx);
                                    this.poll_index_briefly(cx);
                                })),
                        )
                    })
                    .child(
                        Button::new("index-reset")
                            .small()
                            .label(tr("Сбросить индекс"))
                            .disabled(building || st.records.is_none())
                            .on_click(cx.listener(move |this, _, window, cx| {
                                report(crate::index::reset(), window, cx);
                                this.refresh_index_state(cx);
                            })),
                    ),
            )
            .child(format)
            .when(folderfox_index::agent::supported(), |d| d.child(agent))
            .when(cfg!(windows), |d| {
                d.child(div().text_xs().text_color(muted).child(tr(
                    "Индекс лежит на диске и почти не занимает память. Пока FolderFox запущен, новые, удалённые и переименованные файлы попадают в поиск за долю секунды; то, что изменилось, пока он был закрыт, подхватывается при запуске (на Windows — из журнала NTFS). «Быстро через MFT» один раз строит индекс за секунды с правами администратора и сразу завершается. Папку можно исключить в её «Свойствах» (Alt+Enter).",
                )))
            })
            .when(has_excluded, |d| {
                d.child(div().text_xs().text_color(muted).child(tr("Не индексируются:"))).child(excluded)
            })
    }

    pub(super) fn render_preview(&mut self, cx: &mut Context<Self>) -> impl IntoElement {
        let current = PreviewSettings::get(cx);
        let (muted, border) = (cx.theme().muted_foreground, cx.theme().border);
        let mut grid = v_flex().gap_0p5();
        for (i, (key, label, hint)) in crate::preview::KINDS.iter().enumerate() {
            let on = current.on(key);
            let mut next = current.clone();
            if on {
                next.off.insert(key.to_string());
            } else {
                next.off.remove(*key);
            }
            grid = grid.child(
                h_flex()
                    .id(("preview-kind", i))
                    .gap_3()
                    .py_1()
                    .mx_neg_2()
                    .px_2()
                    .rounded_md()
                    .cursor_pointer()
                    .hover(|d| d.bg(cx.theme().accent))
                    .child(Checkbox::new(("preview-kind-box", i)).checked(on))
                    .child(div().w(crate::ui::s(170.)).flex_shrink_0().text_sm().child(tr(label)))
                    .child(div().flex_1().min_w_0().text_xs().text_color(muted).child(tr(hint)))
                    .on_click(cx.listener(move |_, _, _, cx| set_preview_settings(next.clone(), cx))),
            );
        }
        let mut sizes = h_flex().gap_1();
        for (i, (mb, label)) in [(50u64, tr("50 МБ")), (300, tr("300 МБ")), (1000, tr("1 ГБ")), (0, tr("Без ограничения"))]
            .into_iter()
            .enumerate()
        {
            let next = PreviewSettings { max_mb: mb, ..current.clone() };
            sizes = sizes.child(
                Button::new(("preview-max", i))
                    .small()
                    .label(label)
                    .selected(current.max_mb == mb)
                    .on_click(cx.listener(move |_, _, _, cx| set_preview_settings(next.clone(), cx))),
            );
        }
        let system = current.office_system;
        let toggled = PreviewSettings { office_system: !system, ..current.clone() };
        let accent = cx.theme().accent;
        let option = |id: &'static str, on: bool, label: &'static str, hint: &'static str, next: PreviewSettings, cx: &mut Context<Self>| {
            h_flex()
                .id(id)
                .gap_3()
                .py_1()
                .mx_neg_2()
                .px_2()
                .rounded_md()
                .cursor_pointer()
                .hover(move |d| d.bg(accent))
                .child(Checkbox::new(SharedString::from(format!("{id}-box"))).checked(on))
                .child(div().w(crate::ui::s(170.)).flex_shrink_0().text_sm().child(tr(label)))
                // min_w_0 lets the hint wrap instead of widening the row.
                .child(div().flex_1().min_w_0().text_xs().text_color(muted).child(tr(hint)))
                .on_click(cx.listener(move |_, _, _, cx| set_preview_settings(next.clone(), cx)))
        };
        let c = current;
        // Properties and file details fold with a chevron in the preview.
        let parts = v_flex()
            .gap_0p5()
            .child(option(
                "preview-hints",
                c.hints,
                "Подсказки",
                "«колесо — лупа» и другие строки об управлении",
                PreviewSettings { hints: !c.hints, ..c.clone() },
                cx,
            ))
            .child(option(
                "preview-archive-files",
                c.archive_files,
                "Файлы в архивах",
                "показывать как обычные: файл распаковывается во временную папку",
                PreviewSettings { archive_files: !c.archive_files, ..c.clone() },
                cx,
            ))
            .child(option(
                "preview-player",
                c.player,
                "Видеоплеер",
                "видео играет прямо в предпросмотре; нужен mpv (libmpv), его можно получить на странице «Программы»",
                PreviewSettings { player: !c.player, ..c.clone() },
                cx,
            ))
            .child(option(
                "look-autoplay",
                c.look_autoplay,
                "Быстрый просмотр: автозапуск",
                "видео и музыка в окне по пробелу начинают играть сами",
                PreviewSettings { look_autoplay: !c.look_autoplay, ..c.clone() },
                cx,
            ))
            .child(option(
                "look-fit",
                c.look_fit,
                "Быстрый просмотр: окно по размеру файла",
                "без полей вокруг фото и видео; выключено — окно одного размера",
                PreviewSettings { look_fit: !c.look_fit, ..c },
                cx,
            ));
        v_flex()
            .gap_3()
            .child(div().text_sm().child(tr("Что показывать")))
            .child(grid)
            .child(div().h(px(1.)).bg(border))
            .child(div().text_sm().child(tr("Вокруг предпросмотра")))
            .child(parts)
            .child(div().h(px(1.)).bg(border))
            .child(div().text_sm().child(tr("Тяжёлые файлы")))
            .child(div().text_xs().text_color(muted).child(
                tr("3D, STEP, PSD, PDF, RAW и архивы больше этого размера не открываются в предпросмотре."),
            ))
            .child(sizes)
            .when(cfg!(windows), |d| {
                d.child(
                    h_flex()
                        .id("preview-office-system")
                        .gap_3()
                        .cursor_pointer()
                        .child(Checkbox::new("preview-office-system-box").checked(system))
                        .child(v_flex().flex_1().min_w_0().child(div().text_sm().child(tr("Документы через Windows"))).child(
                            div().text_xs().text_color(muted).child(
                                tr("Word, Excel, PowerPoint, письма и другие файлы показывает тот же обработчик, что и Проводник, если он установлен. Иначе — текст и таблицы FolderFox."),
                            ),
                        ))
                        .on_click(cx.listener(move |_, _, _, cx| set_preview_settings(toggled.clone(), cx))),
                )
            })
    }

    pub(super) fn render_keys(&mut self, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let (border, muted, fg, accent, primary) =
            (theme.border, theme.muted_foreground, theme.foreground, theme.accent, theme.primary);
        let query = self.filter.read(cx).value().to_lowercase();
        let rows = keymap::rows(cx);
        let capture = self.capture;

        let chip = |id: ElementId, text: String, recording: bool| {
            div()
                .id(id)
                .px_2()
                .py_0p5()
                .rounded_md()
                .border_1()
                .border_color(if recording { primary } else { border })
                .when(recording, |d| d.bg(accent))
                .text_xs()
                .text_color(if recording { fg } else { muted })
                .cursor_pointer()
                .child(text)
        };

        let mut list = v_flex().id("keymap-list").gap_0p5();
        for group in keymap::GROUPS {
            let group_rows: Vec<_> = rows
                .iter()
                .enumerate()
                .filter(|(_, r)| r.2 == group && (query.is_empty() || matches_command(r.0, &query)))
                .collect();
            if group_rows.is_empty() {
                continue;
            }
            list = list.child(div().pt_3().pb_1().text_xs().text_color(muted).child(tr(group)));
            for (n, (id, label, _, keys, custom)) in group_rows {
                let (id, n) = (*id, n * 32);
                let mut chips = h_flex().gap_2().items_center().flex_wrap().justify_end();
                for (i, key) in keys.iter().enumerate() {
                    let recording = capture == Some(Capture { id, index: Some(i) });
                    let text = if recording { tr("Нажмите…").to_string() } else { keymap::display(key) };
                    chips = chips.child(
                        h_flex()
                            .gap_1()
                            .items_center()
                            .child(chip(("key", n + i).into(), text, recording).on_click(cx.listener(
                                move |this, _, _, cx| this.start_capture(id, Some(i), cx),
                            )))
                            .child(
                                Button::new(("remove", n + i))
                                    .ghost()
                                    .xsmall()
                                    .icon(IconName::Close)
                                    .named_tooltip(tr("Удалить сочетание"))
                                    .on_click(cx.listener(move |this, _, _, cx| this.remove_key(id, i, cx))),
                            ),
                    );
                }
                let adding = capture == Some(Capture { id, index: None });
                chips = chips.child(if adding {
                    chip(("adding", n).into(), tr("Нажмите…").to_string(), true).into_any_element()
                } else {
                    Button::new(("add", n))
                        .ghost()
                        .xsmall()
                        .icon(IconName::Plus)
                        .named_tooltip(tr("Добавить сочетание"))
                        .on_click(cx.listener(move |this, _, _, cx| this.start_capture(id, None, cx)))
                        .into_any_element()
                });
                if *custom {
                    chips = chips.child(
                        Button::new(("reset", n))
                            .ghost()
                            .xsmall()
                            .icon(IconName::Undo)
                            .named_tooltip(tr("Вернуть по умолчанию"))
                            .on_click(cx.listener(move |this, _, _, cx| {
                                keymap::reset(id, cx);
                                this.capture = None;
                                cx.notify();
                            })),
                    );
                }
                list = list.child(
                    h_flex()
                        .justify_between()
                        .gap_3()
                        .py_1()
                        .border_b_1()
                        .border_color(border)
                        .child(
                            h_flex()
                                .gap_2()
                                .text_sm()
                                .text_color(fg)
                                .child(*label)
                                .when(*custom, |d| d.child(div().text_xs().text_color(primary).child(tr("изменено")))),
                        )
                        .child(chips),
                );
            }
        }

        v_flex()
            .gap_3()
            .w_full()
            .child(Input::new(&self.filter).small())
            .children(self.message.clone().map(|m| div().text_xs().text_color(primary).child(m)))
            .child(list)
            .child(
                h_flex()
                    .justify_between()
                    .pt_2()
                    .child(
                        div()
                            .text_xs()
                            .text_color(muted)
                            .child(tr("Клик по клавише или «+», затем нужное сочетание. Esc — отмена.")),
                    )
                    .child(Button::new("reset-all").small().label(tr("Сбросить все")).on_click(cx.listener(
                        |this, _, _, cx| {
                            keymap::reset_all(cx);
                            this.capture = None;
                            this.message = Some(tr("Все клавиши по умолчанию").into());
                            cx.notify();
                        },
                    ))),
            )
    }
}
