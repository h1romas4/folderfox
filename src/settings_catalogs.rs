//! Likes, theme / icon / language catalogs and theme files.

use super::*;

impl SettingsView {
    /// Opens (creating it) a user-files folder in a new tab of FolderFox itself
    /// (not through the system: that may be FolderFox again, as a second
    /// window) and closes the settings; errors go to the note.
    pub(super) fn open_folder(&mut self, dir: Option<std::path::PathBuf>, window: &mut Window, cx: &mut Context<Self>) {
        let result = dir.ok_or_else(|| "no config dir".to_string()).and_then(|d| {
            std::fs::create_dir_all(&d).map_err(|e| e.to_string())?;
            Ok(d)
        });
        match result {
            Ok(d) => {
                let opened = self.workspace.update(cx, |ws, cx| {
                    ws.close_settings(window, cx);
                    ws.open_tab(d, window, cx);
                });
                if opened.is_ok() {
                    return;
                }
            }
            Err(e) => self.look_note = Some(trf("Не удалось открыть: {}", &[&crate::i18n::say(&e)]).into()),
        }
        cx.notify();
    }

    /// Fetches aggregate likes and the local liked-ID set off the UI thread.
    /// Fetches remote like counts AND loads local liked IDs independently into
    /// the process-wide `LikesState` global so heart buttons unlock as soon as
    /// the fast local file finishes, and slow GET responses never clobber newer
    /// confirmed POST results. Network errors are silent for offline use.
    fn refresh_likes(&mut self, cx: &mut Context<Self>) {
        if !cx.has_global::<crate::likes_store::LikesState>() {
            cx.set_global(crate::likes_store::LikesState::default());
        }
        let (need_local, remote_start_gen) = cx.update_global::<
            crate::likes_store::LikesState,
            (bool, Option<u64>),
        >(|state, _| {
            let need_local = if !state.local_loaded && !state.local_loading {
                state.local_loading = true;
                true
            } else {
                false
            };
            let remote_gen = if !state.remote_loading {
                state.remote_loading = true;
                Some(state.mutation_gen)
            } else {
                None
            };
            (need_local, remote_gen)
        });
        if need_local {
            cx.spawn(async move |_, cx| {
                let local = cx
                    .background_spawn(async { crate::likes_store::load_local_likes() })
                    .await;
                let _ = cx.update(|cx| {
                    cx.update_global::<crate::likes_store::LikesState, _>(|state, _| {
                        state.local_loading = false;
                        if !state.local_loaded {
                            state.local = local;
                            state.local_loaded = true;
                        }
                    });
                    cx.refresh_windows();
                });
            })
            .detach();
        }
        if let Some(start_gen) = remote_start_gen {
            cx.spawn(async move |_, cx| {
                let remote = cx
                    .background_spawn(async { crate::likes_store::fetch_likes() })
                    .await;
                let _ = cx.update(|cx| {
                    cx.update_global::<crate::likes_store::LikesState, _>(|state, _| {
                        match remote {
                            Ok(counts) => state.apply_remote_snapshot(counts, start_gen),
                            Err(_) => {
                                state.remote_loading = false;
                            }
                        }
                    });
                    cx.refresh_windows();
                });
            })
            .detach();
        }
    }

    /// Sends one like/unlike request off the UI thread using the shared
    /// `LikesState` global lock so two windows can never send duplicate `+1`.
    fn toggle_like(&mut self, kind: LikeKind, id: String, cx: &mut Context<Self>) {
        if !cx.has_global::<crate::likes_store::LikesState>() {
            return;
        }
        let key = (kind, id.clone());
        let like = cx.update_global::<crate::likes_store::LikesState, Option<bool>>(|state, _| {
            if !state.local_loaded || state.busy.contains(&key) {
                return None;
            }
            let was_liked = state.local.contains(kind, &id);
            state.busy.insert(key.clone());
            Some(!was_liked)
        });
        let Some(like) = like else {
            return;
        };
        cx.refresh_windows();
        cx.spawn(async move |this, cx| {
            let remote_id = id.clone();
            let res = cx
                .background_spawn(async move {
                    let count = crate::likes_store::toggle_like_remote(kind, &remote_id, like)?;
                    let save_res = crate::likes_store::update_local_like(kind, &remote_id, like);
                    Ok::<(u64, Result<crate::likes_store::LocalLikes, String>), String>((
                        count, save_res,
                    ))
                })
                .await;
            let _ = cx.update(|cx| {
                let mut note_err: Option<String> = None;
                cx.update_global::<crate::likes_store::LikesState, _>(|state, _| {
                    state.busy.remove(&key);
                    match res {
                        Ok((count, save_res)) => {
                            // Always keep confirmed state in shared process memory even if
                            // persisting `catalog-likes.json` fails.
                            state.record_confirmed(kind, &id, like, count);
                            match save_res {
                                Ok(disk_local) => state.merge_disk_local(disk_local),
                                Err(e) => note_err = Some(e),
                            }
                        }
                        Err(e) => note_err = Some(e),
                    }
                });
                if let Some(e) = note_err {
                    let msg: SharedString = crate::i18n::say(&e).into();
                    let _ = this.update(cx, |this, cx| {
                        match kind {
                            LikeKind::Theme => this.theme_catalog_error = Some(msg),
                            LikeKind::Icon => this.icon_catalog_error = Some(msg),
                        }
                        cx.notify();
                    });
                }
                cx.refresh_windows();
            });
        })
        .detach();
    }

    fn like_button(&self, kind: LikeKind, id: &str, cx: &mut Context<Self>) -> Button {
        let (local_loaded, liked, busy, count) = cx
            .try_global::<crate::likes_store::LikesState>()
            .map_or((false, false, false, 0), |s| {
                (
                    s.local_loaded,
                    s.local.contains(kind, id),
                    s.busy.contains(&(kind, id.to_string())),
                    if s.remote_loaded || s.confirmed_at.contains_key(&(kind, id.to_string())) {
                        s.counts.get(kind, id)
                    } else {
                        0
                    },
                )
            });
        let color = if liked {
            cx.theme().danger
        } else {
            cx.theme().muted_foreground
        };
        let tip = if liked { tr("Убрать лайк") } else { tr("Нравится") };
        let id_owned = id.to_string();
        let mut button = Button::new(ElementId::Name(format!("like-{}-{id}", kind.as_str()).into()))
            .xsmall()
            .ghost()
            .icon(Lucide::Heart)
            .disabled(!local_loaded || busy)
            .text_color(color)
            .named_tooltip(tip)
            .on_click(cx.listener(move |this, _, _, cx| {
                this.toggle_like(kind, id_owned.clone(), cx);
            }));
        if count > 0 {
            button = button.label(count.to_string());
        }
        button
    }

    fn catalog_sort_row(theme_catalog: bool, current: CatalogSort, cx: &mut Context<Self>) -> Div {
        let mut row = h_flex().gap_1().items_center();
        for (i, (sort, label)) in [
            (CatalogSort::Popular, tr("Популярные")),
            (CatalogSort::Newest, tr("Новые")),
            (CatalogSort::Name, tr("По имени")),
        ]
        .into_iter()
        .enumerate()
        {
            let id = if theme_catalog { "theme-sort" } else { "icon-sort" };
            row = row.child(
                Button::new((id, i))
                    .xsmall()
                    .ghost()
                    .label(label)
                    .selected(current == sort)
                    .on_click(cx.listener(move |this, _, _, cx| {
                        if theme_catalog {
                            this.theme_sort = sort;
                        } else {
                            this.icon_sort = sort;
                        }
                        cx.notify();
                    })),
            );
        }
        row
    }

    pub(super) fn extract_accent_from_wallpaper(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.accent_extracting {
            return;
        }
        let current = cx.try_global::<Appearance>().cloned().unwrap_or_default();
        let custom_path = current.glass.wallpaper_path.as_deref().map(std::path::PathBuf::from);
        let dark = cx.theme().mode.is_dark();
        self.accent_extracting = true;
        self.accent_note = None;
        cx.notify();
        cx.spawn_in(window, async move |this, cx| {
            let res = cx
                .background_spawn(async move {
                    crate::wallpaper::extract_accent_from_wallpaper(custom_path.as_deref(), dark)
                })
                .await;
            let _ = this.update_in(cx, |this, window, cx| {
                this.accent_extracting = false;
                match res {
                    Ok(rgb) => {
                        let hex = format!("{rgb:06x}");
                        let mut next = cx.try_global::<Appearance>().cloned().unwrap_or_default();
                        next.accent = Some(hex);
                        this.pickers.clear();
                        this.accent_note = None;
                        apply_appearance(next, Some(window), cx);
                    }
                    Err(e) => {
                        this.accent_note = Some(
                            trf("Не удалось подобрать акцент: {}", &[&crate::i18n::say(&e)])
                                .into(),
                        );
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn refresh_theme_catalog(&mut self, cx: &mut Context<Self>) {
        if self.theme_catalog_loading {
            return;
        }
        if self.theme_catalog.is_empty()
            && let Some(cached) = crate::theme_store::load_cached()
        {
            self.theme_catalog = cached;
        }
        self.theme_catalog_loading = true;
        self.theme_catalog_error = None;
        if crate::theme_store::is_official_catalog() {
            self.refresh_likes(cx);
        }
        cx.notify();
        cx.spawn(async move |this, cx| {
            let res = cx.background_spawn(async { crate::theme_store::fetch_catalog() }).await;
            let _ = this.update(cx, |this, cx| {
                this.theme_catalog_loading = false;
                match res {
                    Ok(list) => this.theme_catalog = list,
                    Err(e) => this.theme_catalog_error = Some(crate::i18n::say(&e).into()),
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn install_catalog_theme(
        &mut self,
        entry: crate::theme_store::CatalogTheme,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.theme_installing.is_some() {
            return;
        }
        self.theme_installing = Some(entry.id.clone());
        cx.notify();
        cx.spawn_in(window, async move |this, cx| {
            let res = cx.background_spawn(async move { crate::theme_store::install_theme(&entry) }).await;
            let _ = this.update_in(cx, |this, _window, cx| {
                this.theme_installing = None;
                match res {
                    Ok(saved) => {
                        this.look_note = Some(trf("Тема «{}» установлена", &[&saved.name]).into());
                    }
                    Err(e) => {
                        this.look_note = Some(trf("Не удалось установить тему: {}", &[&crate::i18n::say(&e)]).into());
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub(super) fn refresh_icon_catalog(&mut self, cx: &mut Context<Self>) {
        if self.icon_catalog_loading {
            return;
        }
        let load_cache = self.icon_catalog.is_empty();
        self.icon_catalog_loading = true;
        self.icon_catalog_error = None;
        if crate::icon_store::is_official_catalog() {
            self.refresh_likes(cx);
        }
        cx.notify();
        cx.spawn(async move |this, cx| {
            if load_cache {
                let cached =
                    cx.background_spawn(async { crate::icon_store::load_cached() }).await;
                if let Some(list) = cached {
                    let _ = this.update(cx, |this, cx| {
                        if this.icon_catalog.is_empty() {
                            this.icon_catalog = list;
                        }
                        cx.notify();
                    });
                }
            }
            let res = cx.background_spawn(async { crate::icon_store::fetch_catalog() }).await;
            let _ = this.update(cx, |this, cx| {
                this.icon_catalog_loading = false;
                match res {
                    Ok(list) => this.icon_catalog = list,
                    Err(e) => this.icon_catalog_error = Some(crate::i18n::say(&e).into()),
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn install_catalog_icon_pack(
        &mut self,
        entry: crate::icon_store::CatalogIconPack,
        cx: &mut Context<Self>,
    ) {
        if self.icon_installing.is_some() {
            return;
        }
        self.icon_installing = Some(entry.id.clone());
        self.icon_catalog_error = None;
        cx.notify();
        cx.spawn(async move |this, cx| {
            let res = cx
                .background_spawn(async move {
                    crate::icon_store::install_pack(&entry).map(|pack_name| {
                        let packs = crate::icon_theme::list_packs();
                        (pack_name, packs)
                    })
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                this.icon_installing = None;
                match res {
                    Ok((pack_name, packs)) => {
                        this.icon_packs = packs;
                        let mut g = General::get(cx);
                        let reinstall = g.icon_pack == pack_name || g.ui_icon_pack == pack_name;
                        g.icon_pack = pack_name;
                        if reinstall {
                            crate::ui_icons::apply(&g.icon_pack, &g.ui_icon_pack, true, cx);
                        }
                        set_general(g, cx);
                        crate::icons::IconCache::global(cx).update(cx, |c, cx| {
                            c.clear_cache(cx);
                            cx.notify();
                        });
                        cx.refresh_windows();
                    }
                    Err(e) => this.icon_catalog_error = Some(crate::i18n::say(&e).into()),
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn refresh_lang_catalog(&mut self, cx: &mut Context<Self>) {
        if self.lang_catalog_loading {
            return;
        }
        let load_cache = self.lang_catalog.is_empty();
        self.lang_catalog_loading = true;
        self.lang_catalog_error = None;
        cx.notify();
        cx.spawn(async move |this, cx| {
            if load_cache {
                let cached =
                    cx.background_spawn(async { crate::lang_store::load_cached() }).await;
                if let Some(list) = cached {
                    let _ = this.update(cx, |this, cx| {
                        if this.lang_catalog.is_empty() {
                            this.lang_catalog = list;
                        }
                        cx.notify();
                    });
                }
            }
            let res = cx.background_spawn(async { crate::lang_store::fetch_catalog() }).await;
            let _ = this.update(cx, |this, cx| {
                this.lang_catalog_loading = false;
                match res {
                    Ok(list) => this.lang_catalog = list,
                    Err(e) => this.lang_catalog_error = Some(crate::i18n::say(&e).into()),
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn install_catalog_language(
        &mut self,
        entry: crate::lang_store::CatalogLanguage,
        cx: &mut Context<Self>,
    ) {
        if self.lang_installing.is_some() {
            return;
        }
        self.lang_installing = Some(entry.code.clone());
        self.lang_catalog_error = None;
        cx.notify();
        cx.spawn(async move |this, cx| {
            let res = cx
                .background_spawn(async move {
                    crate::lang_store::install_language(&entry).map(|(code, name)| {
                        crate::i18n::preload_user_language(&code);
                        let langs = crate::i18n::user_languages().0;
                        (code, name, langs)
                    })
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                this.lang_installing = None;
                match res {
                    Ok((code, _name, langs)) => {
                        this.installed_lang_codes.insert(code.clone());
                        this.langs = langs;
                        let mut g = General::get(cx);
                        g.language = code;
                        set_general(g, cx);
                    }
                    Err(e) => this.lang_catalog_error = Some(crate::i18n::say(&e).into()),
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn publish_current_theme(&mut self, dark: bool, window: &mut Window, cx: &mut Context<Self>) {
        if self.theme_publishing {
            return;
        }
        let typed = self.theme_name.read(cx).value().trim().to_string();
        let name = if typed.is_empty() { crate::themes::next_name() } else { typed };
        let author = self.theme_author.read(cx).value().trim().to_string();
        let colors = crate::glass::base_of(cx).map(crate::themes::rgb_u32);
        let accent = crate::themes::rgb_u32(cx.theme().primary);
        let design = cx
            .try_global::<Appearance>()
            .and_then(|a| effective_export_design(a, dark));
        let req = crate::theme_store::SubmitRequest { name, author, dark, colors, accent, design };
        self.theme_publishing = true;
        self.theme_publish_pr = None;
        cx.notify();
        cx.spawn_in(window, async move |this, cx| {
            let res = cx.background_spawn(async move { crate::theme_store::submit_theme(&req) }).await;
            let _ = this.update_in(cx, |this, window, cx| {
                this.theme_publishing = false;
                match res {
                    Ok(done) => {
                        this.theme_publish_open = false;
                        this.theme_name.update(cx, |i, cx| i.set_value("", window, cx));
                        this.theme_publish_pr = (!done.pr_url.is_empty()).then_some(done.pr_url);
                        this.look_note = Some(
                            match done.pr_number {
                                Some(n) => trf("Тема отправлена на модерацию (PR #{})", &[&n]),
                                None => tr("Тема отправлена на модерацию").to_string(),
                            }
                            .into(),
                        );
                    }
                    Err(e) => {
                        this.look_note = Some(trf("Не удалось опубликовать: {}", &[&crate::i18n::say(&e)]).into());
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// Buttons for theme files, online catalog, 1-click publish, and result line.
    pub(super) fn render_theme_files(&mut self, dark: bool, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let (muted, border, fg) = (theme.muted_foreground, theme.border, theme.foreground);
        let name = self.theme_name.clone();
        let author = self.theme_author.clone();
        let filter = self.theme_filter.read(cx).value().trim().to_lowercase();
        let installed: std::collections::HashSet<(String, bool)> = [true, false]
            .into_iter()
            .flat_map(|d| crate::themes::user_themes(d).into_iter().map(move |t| (t.name, d)))
            .collect();
        let mut catalog_items: Vec<crate::theme_store::CatalogTheme> = self
            .theme_catalog
            .iter()
            .filter(|t| {
                filter.is_empty()
                    || t.name.to_lowercase().contains(&filter)
                    || t.author.to_lowercase().contains(&filter)
            })
            .cloned()
            .collect();
        let official = crate::theme_store::is_official_catalog();
        let sort = self.theme_sort;
        let (likes_ready, like_counts) = cx
            .try_global::<crate::likes_store::LikesState>()
            .map_or((false, crate::likes_store::LikeCounts::default()), |s| {
                (s.remote_loaded || !s.confirmed_at.is_empty(), s.counts.clone())
            });
        catalog_items.sort_by(|a, b| {
            let a_likes = if official && likes_ready { like_counts.get(LikeKind::Theme, &a.id) } else { 0 };
            let b_likes = if official && likes_ready { like_counts.get(LikeKind::Theme, &b.id) } else { 0 };
            crate::likes_store::compare_catalog_items(
                sort,
                a_likes,
                b_likes,
                a.published_at.as_deref(),
                b.published_at.as_deref(),
                &a.name,
                &b.name,
            )
        });
        let installing = self.theme_installing.clone();

        v_flex()
            .gap_2()
            .child(
                h_flex()
                    .flex_wrap()
                    .gap_2()
                    .items_center()
                    .child(div().w(crate::ui::s(180.)).child(Input::new(&name)))
                    .child(Button::new("theme-export").small().label(tr("Экспорт темы…")).on_click(cx.listener(
                        move |this, _, window, cx| {
                            let typed = this.theme_name.read(cx).value().trim().to_string();
                            let name = if typed.is_empty() { crate::themes::next_name() } else { typed };
                            let t = cx.theme();
                            let colors = crate::glass::base_of(cx).map(crate::themes::rgb_u32);
                            let accent = crate::themes::rgb_u32(t.primary);
                            let states = cx.try_global::<Appearance>().and_then(|a| match a.user_theme(dark) {
                                Some(u) => u.states,
                                None => a.preset_design(dark).map(|_| effective_states(t, colors[0])),
                            });
                            let design = cx
                                .try_global::<Appearance>()
                                .and_then(|a| effective_export_design(a, dark));
                            this.look_note = Some(match crate::themes::export(&name, dark, colors, accent, states, design) {
                                Ok(p) => trf("Сохранено: {}", &[&p.display()]),
                                Err(e) => trf("Не удалось сохранить: {}", &[&crate::i18n::say(&e)]),
                            }
                            .into());
                            this.scan_errors = crate::themes::scan_user();
                            this.theme_name.update(cx, |i, cx| i.set_value("", window, cx));
                            cx.notify();
                        },
                    )))
                    .child(
                        Button::new("theme-publish-toggle")
                            .small()
                            .icon(Lucide::Upload)
                            .selected(self.theme_publish_open)
                            .label(tr("Опубликовать…"))
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.theme_publish_open = !this.theme_publish_open;
                                cx.notify();
                            })),
                    )
                    .child(
                        Button::new("theme-catalog-toggle")
                            .small()
                            .icon(Lucide::Globe)
                            .when(!self.theme_catalog_open, |b| b.primary())
                            .selected(self.theme_catalog_open)
                            .label(tr("Каталог тем"))
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.theme_catalog_open = !this.theme_catalog_open;
                                if this.theme_catalog_open && this.theme_catalog.is_empty() {
                                    this.refresh_theme_catalog(cx);
                                } else {
                                    cx.notify();
                                }
                            })),
                    )
                    .child(Button::new("theme-import").small().label(tr("Импортировать…")).on_click(cx.listener(
                        |_, _, window, cx| {
                            let rx = cx.prompt_for_paths(PathPromptOptions {
                                files: true,
                                directories: false,
                                multiple: false,
                                prompt: Some(tr("Выбрать").into()),
                            });
                            cx.spawn_in(window, async move |this, cx| {
                                let Ok(Ok(Some(paths))) = rx.await else { return };
                                let Some(from) = paths.into_iter().next() else { return };
                                let result = cx.background_spawn(async move { crate::themes::import_file(&from) }).await;
                                let _ = this.update_in(cx, |this, _, cx| {
                                    this.look_note = Some(match result {
                                        Ok(list) => trf("Импортировано тем: {}", &[&list.len()]).into(),
                                        Err(e) => trf("Не удалось импортировать: {}", &[&crate::i18n::say(&e)]).into(),
                                    });
                                    this.scan_errors = crate::themes::scan_user();
                                    cx.notify();
                                });
                            })
                            .detach();
                        },
                    )))
                    .child(Button::new("theme-folder").small().ghost().label(tr("Открыть папку тем")).on_click(
                        cx.listener(|this, _, window, cx| {
                            this.open_folder(crate::themes::user_dir(), window, cx);
                        }),
                    )),
            )
            .when(self.theme_publish_open, |d| {
                d.child(
                    v_flex()
                        .gap_1p5()
                        .p_2p5()
                        .rounded_md()
                        .border_1()
                        .border_color(border)
                        .child(
                            h_flex()
                                .flex_wrap()
                                .gap_2()
                                .items_center()
                                .child(div().w(crate::ui::s(200.)).child(Input::new(&author)))
                                .child(
                                    Button::new("theme-publish-send")
                                        .small()
                                        .primary()
                                        .disabled(self.theme_publishing)
                                        .label(if self.theme_publishing {
                                            tr("Отправка…")
                                        } else {
                                            tr("Отправить в каталог")
                                        })
                                        .on_click(cx.listener(move |this, _, window, cx| {
                                            this.publish_current_theme(dark, window, cx);
                                        })),
                                ),
                        )
                        .child(
                            div()
                                .text_xs()
                                .text_color(muted)
                                .child(tr("Тема отправится как PR в kitsuneorg/folderfox-community и появится у всех после апрува.")),
                        ),
                )
            })
            .when_some(self.look_note.clone(), |d, n| {
                let pr = self.theme_publish_pr.clone();
                d.child(
                    h_flex()
                        .gap_2()
                        .items_center()
                        .child(div().text_xs().text_color(muted).child(n))
                        .when_some(pr, |h, url| {
                            h.child(
                                Button::new("theme-publish-pr")
                                    .ghost()
                                    .xsmall()
                                    .icon(Lucide::ExternalLink)
                                    .label(tr("Открыть PR"))
                                    .on_click(move |_, _, cx| cx.open_url(&url)),
                            )
                        }),
                )
            })
            .when(self.theme_catalog_open, |d| {
                let loading = self.theme_catalog_loading;
                let err = self.theme_catalog_error.clone();
                d.child(
                    v_flex()
                        .gap_2()
                        .p_3()
                        .rounded_md()
                        .border_1()
                        .border_color(border)
                        .child(
                            h_flex()
                                .items_center()
                                .gap_2()
                                .child(div().flex_1().text_xs().font_weight(FontWeight::MEDIUM).text_color(fg).child(tr("Каталог тем сообщества")))
                                .child(Self::catalog_sort_row(true, self.theme_sort, cx))
                                .child(
                                    Button::new("theme-catalog-refresh")
                                        .ghost()
                                        .xsmall()
                                        .icon(Lucide::RefreshCw)
                                        .disabled(loading)
                                        .label(if loading { tr("Загрузка…") } else { tr("Обновить") })
                                        .on_click(cx.listener(|this, _, _, cx| this.refresh_theme_catalog(cx))),
                                ),
                        )
                        .when_some(err, |box_d, e| {
                            box_d.child(div().text_xs().text_color(cx.theme().danger).child(e))
                        })
                        .when(catalog_items.is_empty() && !loading && self.theme_catalog_error.is_none(), |box_d| {
                            box_d.child(div().text_xs().text_color(muted).child(tr("Тем не найдено")))
                        })
                        .when(!catalog_items.is_empty(), |box_d| {
                            let mut grid = h_flex().gap_2().flex_wrap();
                            for item in catalog_items {
                                let is_installed = installed.contains(&(item.name.clone(), item.dark));
                                let busy = installing.as_deref() == Some(item.id.as_str());
                                let stripes = [item.colors[0], item.colors[1], item.colors[2], item.colors[5], item.accent];
                                let mode_badge = if item.dark { tr("Тёмная") } else { tr("Светлая") };
                                let btn_id = ElementId::Name(format!("theme-cat-install-{}", item.id).into());
                                let card_id = ElementId::Name(format!("theme-cat-card-{}", item.id).into());
                                let item_clone = item.clone();
                                grid = grid.child(
                                    v_flex()
                                        .id(card_id)
                                        .w(crate::ui::s(188.))
                                        .rounded_md()
                                        .overflow_hidden()
                                        .border_1()
                                        .border_color(border)
                                        .child(
                                            h_flex()
                                                .h(crate::ui::s(24.))
                                                .children(stripes.into_iter().map(|c| div().flex_1().h_full().bg(crate::themes::color(c)))),
                                        )
                                        .child(
                                            v_flex()
                                                .p_2()
                                                .gap_1()
                                                .child(
                                                    h_flex()
                                                        .items_center()
                                                        .gap_1()
                                                        .child(div().flex_1().min_w_0().text_xs().font_weight(FontWeight::MEDIUM).truncate().child(item.name.clone()))
                                                        .child(div().text_xs().text_color(muted).child(mode_badge)),
                                                )
                                                .child(div().text_xs().text_color(muted).truncate().child(item.author.clone()))
                                                .child(
                                                    h_flex()
                                                        .items_center()
                                                        .gap_1()
                                                        .child(
                                                            Button::new(btn_id)
                                                                .xsmall()
                                                                .when(!is_installed, |b| b.primary())
                                                                .when(is_installed, |b| b.ghost())
                                                                .disabled(busy)
                                                                .label(if busy {
                                                                    tr("Установка…")
                                                                } else if is_installed {
                                                                    tr("Переустановить")
                                                                } else {
                                                                    tr("Установить")
                                                                })
                                                                .on_click(cx.listener(move |this, _, window, cx| {
                                                                    this.install_catalog_theme(item_clone.clone(), window, cx);
                                                                })),
                                                        )
                                                        .when(official, |row| {
                                                            row.child(self.like_button(LikeKind::Theme, &item.id, cx))
                                                        }),
                                                ),
                                        ),
                                );
                            }
                            box_d.child(grid)
                        }),
                )
            })
            .children(
                self.scan_errors.iter().take(5).map(|e| div().text_xs().text_color(cx.theme().danger).child(trf("Пропущен файл {}", &[e]))),
            )
    }

    /// Collapsible online icon pack catalog panel under Scale & icon pack.
    pub(super) fn render_icon_catalog(&self, cx: &mut Context<Self>) -> Div {
        let theme = cx.theme();
        let (muted, border, fg, danger) = (
            theme.muted_foreground,
            theme.border,
            theme.foreground,
            theme.danger,
        );
        let loading = self.icon_catalog_loading;
        let err = self.icon_catalog_error.clone();
        let installing = self.icon_installing.clone();
        let official = crate::icon_store::is_official_catalog();
        let sort = self.icon_sort;
        let (likes_ready, like_counts) = cx
            .try_global::<crate::likes_store::LikesState>()
            .map_or((false, crate::likes_store::LikeCounts::default()), |s| {
                (s.remote_loaded || !s.confirmed_at.is_empty(), s.counts.clone())
            });
        let mut items = self.icon_catalog.clone();
        items.sort_by(|a, b| {
            let a_likes = if official && likes_ready { like_counts.get(LikeKind::Icon, &a.id) } else { 0 };
            let b_likes = if official && likes_ready { like_counts.get(LikeKind::Icon, &b.id) } else { 0 };
            crate::likes_store::compare_catalog_items(
                sort,
                a_likes,
                b_likes,
                a.published_at.as_deref(),
                b.published_at.as_deref(),
                &a.name,
                &b.name,
            )
        });
        let mut panel = v_flex()
            .gap_2()
            .p_3()
            .rounded_md()
            .border_1()
            .border_color(border)
            .child(
                h_flex()
                    .items_center()
                    .gap_2()
                    .child(
                        div()
                            .flex_1()
                            .text_xs()
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(fg)
                            .child(tr("Каталог иконок сообщества")),
                    )
                    .child(Self::catalog_sort_row(false, self.icon_sort, cx))
                    .child(
                        Button::new("icon-catalog-refresh")
                            .ghost()
                            .xsmall()
                            .icon(Lucide::RefreshCw)
                            .disabled(loading)
                            .label(if loading { tr("Загрузка…") } else { tr("Обновить") })
                            .on_click(cx.listener(|this, _, _, cx| this.refresh_icon_catalog(cx))),
                    ),
            )
            .when_some(err, |box_d, e| {
                box_d.child(div().text_xs().text_color(danger).child(e))
            })
            .when(items.is_empty() && !loading && self.icon_catalog_error.is_none(), |box_d| {
                box_d.child(div().text_xs().text_color(muted).child(tr("Наборов иконок не найдено")))
            });
        if !items.is_empty() {
            let mut list = v_flex().gap_1();
            for item in items {
                let folder = format!("catalog-{}", item.id);
                let is_installed = self.icon_packs.iter().any(|p| p == &folder);
                let busy = installing.as_deref() == Some(item.id.as_str());
                let count_text = item.count.map(|n| trf("Иконок: {}", &[&n]));
                let item_clone = item.clone();
                let row = h_flex()
                    .id(ElementId::Name(format!("icon-cat-row-{}", item.id).into()))
                    .gap_2()
                    .items_center()
                    .py_1()
                    .child(
                        v_flex()
                            .flex_1()
                            .min_w_0()
                            .gap_0p5()
                            .child(
                                h_flex()
                                    .gap_1()
                                    .items_center()
                                    .child(
                                        div()
                                            .text_xs()
                                            .font_weight(FontWeight::MEDIUM)
                                            .truncate()
                                            .child(item.name.clone()),
                                    )
                                    .when_some(count_text, |h, c| {
                                        h.child(div().text_xs().text_color(muted).child(c))
                                    }),
                            )
                            .child(div().text_xs().text_color(muted).truncate().child(item.author.clone())),
                    )
                    .when(official, |row| {
                        row.child(self.like_button(LikeKind::Icon, &item.id, cx))
                    })
                    .child(
                        Button::new(ElementId::Name(format!("icon-cat-install-{}", item.id).into()))
                            .xsmall()
                            .when(!is_installed, |b| b.primary())
                            .when(is_installed, |b| b.ghost())
                            .disabled(busy)
                            .label(if busy {
                                tr("Установка…")
                            } else if is_installed {
                                tr("Переустановить")
                            } else {
                                tr("Установить")
                            })
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.install_catalog_icon_pack(item_clone.clone(), cx);
                            })),
                    );
                list = list.child(row);
            }
            panel = panel.child(list);
        }
        panel
    }

    /// Collapsible online language catalog panel for General -> Language.
    pub(super) fn render_language_catalog_card(&mut self, cx: &mut Context<Self>) -> Div {
        let theme = cx.theme();
        let (muted, border, fg, danger) = (
            theme.muted_foreground,
            theme.border,
            theme.foreground,
            theme.danger,
        );
        let mut body = v_flex().gap_2().child(
            h_flex()
                .gap_2()
                .items_center()
                .flex_wrap()
                .child(
                    Button::new("lang-catalog-toggle")
                        .small()
                        .icon(Lucide::Globe)
                        .selected(self.lang_catalog_open)
                        .label(tr("Каталог языков"))
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.lang_catalog_open = !this.lang_catalog_open;
                            if this.lang_catalog_open && this.lang_catalog.is_empty() {
                                this.refresh_lang_catalog(cx);
                            } else {
                                cx.notify();
                            }
                        })),
                )
                .child(div().text_xs().text_color(muted).child(tr(
                    "Языковые пакеты сообщества из kitsuneorg/folderfox-community",
                ))),
        );
        if self.lang_catalog_open {
            let loading = self.lang_catalog_loading;
            let err = self.lang_catalog_error.clone();
            let installing = self.lang_installing.clone();
            let mut panel = v_flex()
                .gap_2()
                .p_3()
                .rounded_md()
                .border_1()
                .border_color(border)
                .child(
                    h_flex()
                        .items_center()
                        .gap_2()
                        .child(
                            div()
                                .flex_1()
                                .text_xs()
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(fg)
                                .child(tr("Каталог языков сообщества")),
                        )
                        .child(
                            Button::new("lang-catalog-refresh")
                                .ghost()
                                .xsmall()
                                .icon(Lucide::RefreshCw)
                                .disabled(loading)
                                .label(if loading { tr("Загрузка…") } else { tr("Обновить") })
                                .on_click(cx.listener(|this, _, _, cx| this.refresh_lang_catalog(cx))),
                        ),
                )
                .when_some(err, |box_d, e| {
                    box_d.child(div().text_xs().text_color(danger).child(e))
                })
                .when(self.lang_catalog.is_empty() && !loading && self.lang_catalog_error.is_none(), |box_d| {
                    box_d.child(div().text_xs().text_color(muted).child(tr("Языков не найдено")))
                });
            if !self.lang_catalog.is_empty() {
                let mut list = v_flex().gap_1();
                for item in self.lang_catalog.clone() {
                    let is_installed = self.installed_lang_codes.contains(&item.code);
                    let busy = installing.as_deref() == Some(item.code.as_str());
                    let coverage = item.coverage.map(|c| trf("Переведено: {}%", &[&c]));
                    let item_clone = item.clone();
                    let row = h_flex()
                        .id(ElementId::Name(format!("lang-cat-row-{}", item.code).into()))
                        .gap_2()
                        .items_center()
                        .py_1()
                        .child(
                            v_flex()
                                .flex_1()
                                .min_w_0()
                                .gap_0p5()
                                .child(
                                    h_flex()
                                        .gap_1()
                                        .items_center()
                                        .child(
                                            div()
                                                .text_xs()
                                                .font_weight(FontWeight::MEDIUM)
                                                .truncate()
                                                .child(format!("{} ({})", item.name, item.code)),
                                        )
                                        .when_some(coverage, |h, c| {
                                            h.child(div().text_xs().text_color(muted).child(c))
                                        }),
                                )
                                .child(
                                    div()
                                        .text_xs()
                                        .text_color(muted)
                                        .truncate()
                                        .child(item.author.clone()),
                                ),
                        )
                        .child(
                            Button::new(ElementId::Name(format!("lang-cat-install-{}", item.code).into()))
                                .xsmall()
                                .when(!is_installed, |b| b.primary())
                                .when(is_installed, |b| b.ghost())
                                .disabled(busy)
                                .label(if busy {
                                    tr("Установка…")
                                } else if is_installed {
                                    tr("Обновить")
                                } else {
                                    tr("Установить")
                                })
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    this.install_catalog_language(item_clone.clone(), cx);
                                })),
                        );
                    list = list.child(row);
                }
                panel = panel.child(list);
            }
            body = body.child(panel);
        }
        self.settings_card("Каталог языков", body, cx)
    }
}
