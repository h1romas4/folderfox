//! Search of the settings: links, matching, cards and result pages.

use super::*;

/// Supplement the searchable rows with links for custom controls and common aliases.
/// Reuse existing Russian captions as keywords so the translation table covers them.
const SEARCH_LINKS: &[(Page, &str, &str, &str)] = &[
    (Page::Look, "Масштаб и набор иконок", "Иконки интерфейса", "ui icons toolbar sidebar"),
    (Page::General, "Список файлов", "Файлы", "files view hidden extensions columns"),
    (Page::General, "Язык интерфейса", "Язык / Language", "language locale"),
    (Page::General, "Мышь и прокрутка", "Плавный масштаб файлов", "behavior mouse gestures scroll zoom"),
    (Page::General, "Формат копирования пути", "Копирование", "copy path format clipboard raw quoted forward slash"),
    (Page::General, "Показывать все размеры в КБ", "Размеры папок в списке", "size in kb kilobytes file size"),
    (Page::General, "Переименование", "Автоочистка запрещённых символов при переименовании", "rename sanitize"),
    (Page::Look, "Тема и палитра", "Цвета и скругление", "appearance theme dark light colors palette"),
    (Page::Look, "Масштаб и набор иконок", "Шрифты", "scale icons dpi fonts"),
    (Page::Look, "Стекло и металл", "Движение", "glass blur opacity motion animation"),
    (Page::Workspace, "Панели и элементы окна", "Вид вкладок", "interface layout panels sidebar tabs modules"),
    (Page::Workspace, "Облака", "Места и сеть", "cloud webdav nextcloud sftp immich cloudreve network"),
    (Page::Workspace, "Команды меню", "Открыть с помощью", "context menu right click open with"),
    (Page::Workspace, "Пользовательские действия", "Команды меню", "custom actions commands context menu"),
    (Page::Files, "Создание архивов", "Распаковка", "archives zip rar 7z extract compression"),
    (Page::Files, "Конвертация", "Путь к ffmpeg (пусто — найти в PATH)", "convert ffmpeg quality"),
    (Page::Files, "Что показывать", "Тяжёлые файлы", "preview pdf video audio images raw size limit"),
    (Page::Files, "Вокруг предпросмотра", "Быстрый просмотр: автозапуск", "quick look autoplay"),
    (Page::Files, "Поиск по диску (Ctrl+E)", "Диски в индексе", "search engine index everything locate fzf"),
    (Page::Files, "Индекс FolderFox (встроенный аналог Everything)", "Быстрый индекс с размерами и датами", "fast index size date sort"),
    (Page::Extensions, "Плагины", "Плагины", "plugins extensions addons"),
    (Page::Extensions, "Скачать ffmpeg, mpv, fzf", "внешние программы", "programs download tools ffmpeg mpv fzf"),
    (Page::System, "Файловые операции и очередь дисков", "Очередь операций по дискам", "copy disk queue recycle bin"),
    (Page::System, "Файловый менеджер по умолчанию", "Фоновый режим", "system integration explorer default tray"),
    (Page::System, "Перенос настроек", "Диагностика", "import export portable diagnostics"),
    (Page::System, "Обновления", "Тихие фоновые обновления", "automatic updates mirror proxy"),
    (Page::Extensions, "Редактор кода", "Терминал", "developer editor terminal git debug"),
    (Page::Keys, "Горячие клавиши", "Найти команду", "keyboard shortcuts hotkeys bindings"),
    (Page::About, "Обновления", "О программе", "about version updates"),
    (Page::About, "Сообщить о проблеме", "Диагностика", "report bug feedback"),
];

/// Whether a supplemental search link points at a card that exists on this OS.
fn search_link_available(page: Page, title: &'static str, keywords: &'static str) -> bool {
    if cfg!(target_os = "macos") {
        return !(page == Page::System
            && (title == "Файловый менеджер по умолчанию" || keywords.contains("Фоновый режим")));
    }
    true
}

/// Label of the automatic update toggle, matching what the OS actually does.
pub(super) fn auto_update_label() -> &'static str {
    if cfg!(target_os = "macos") {
        "Автоматически проверять обновления"
    } else {
        "Тихие фоновые обновления"
    }
}

/// Look up both source and translated labels regardless of the active locale.
fn matches_setting(text: &'static str, query: &str) -> bool {
    static EN: std::sync::LazyLock<std::collections::HashMap<&str, &str>> = std::sync::LazyLock::new(|| {
        include_str!("../i18n/en.tsv").lines().filter_map(|line| line.split_once('\t')).collect()
    });
    let has = |s: &str| s.to_lowercase().contains(query);
    has(text) || has(tr(text)) || EN.get(text).is_some_and(|en| has(en))
}

pub(super) fn matches_command(id: &str, query: &str) -> bool {
    static LABELS: std::sync::LazyLock<std::collections::HashMap<&str, &str>> = std::sync::LazyLock::new(|| {
        keymap::actions().into_iter().map(|def| (def.id, def.label)).collect()
    });
    LABELS.get(id).is_some_and(|label| matches_setting(label, query))
}

impl SettingsView {
    pub(super) fn settings_card(&self, title: &'static str, body: Div, cx: &Context<Self>) -> Div {
        let theme = cx.theme();
        let card = v_flex()
            .w_full()
            .p_4()
            .gap_3()
            .rounded_lg()
            .bg(crate::glass::panel(cx))
            .border_1()
            .border_color(theme.border)
            .child(div().text_sm().font_weight(FontWeight::SEMIBOLD).child(tr(title)))
            .child(body);
        if self.found.borrow().is_some() && self.query_matches(title, None) {
            if let Some(found) = self.found.borrow_mut().as_mut() {
                found.push((self.found_tab.get(), card.into_any_element()));
            }
            return div();
        }
        card
    }

    /// While collecting search results: whether `label` or `hint` (in the
    /// interface language or in the original) contains the query.
    pub(super) fn query_matches(&self, label: &'static str, hint: Option<&'static str>) -> bool {
        let q = self.found_query.borrow();
        matches_setting(label, &q) || hint.is_some_and(|h| matches_setting(h, &q))
    }

    /// Search results: every matching option row and every card whose title
    /// matches, grouped by section, plus matching keyboard commands.
    pub(super) fn render_search_results(&mut self, query: &str, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let muted = cx.theme().muted_foreground;
        *self.found_query.borrow_mut() = query.to_string();
        *self.found.borrow_mut() = Some(Vec::new());
        for page in Page::ALL.into_iter().filter(|p| p.searchable()) {
            self.found_tab.set(page);
            // The section's own tree is not kept: only the matches handed over count.
            let _ = self.render_page(page, window, cx);
        }
        let mut hits = self.found.borrow_mut().take().unwrap_or_default();
        let keys = keymap::rows(cx).iter().filter(|r| matches_command(r.0, query)).count();
        let mut list = v_flex().w_full().gap_3();
        let mut any = keys > 0;
        for tab in Page::ALL {
            let links: Vec<_> = SEARCH_LINKS.iter().enumerate().filter_map(|(i, &(page, title, keywords, aliases))| {
                if page != tab
                    || !search_link_available(page, title, keywords)
                    || !(matches_setting(title, query) || matches_setting(keywords, query) || aliases.contains(query))
                {
                    return None;
                }
                Some(Button::new(("settings-link", i)).ghost().small().label(tr(title))
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.query_input.update(cx, |input, cx| input.set_value("", window, cx));
                        this.open_page(page, cx);
                    })))
            }).collect();
            let items: Vec<AnyElement> = hits.extract_if(.., |(t, _)| *t == tab).map(|(_, e)| e).collect();
            if items.is_empty() && links.is_empty() && !matches_setting(tab.title(), query) {
                continue;
            }
            any = true;
            list = list.child(
                v_flex()
                    .gap_1()
                    .child(
                        div()
                            .id(("set-found-tab", tab as usize))
                            .text_xs()
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(muted)
                            .cursor_pointer()
                            .child(tr(tab.title()))
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.query_input.update(cx, |i, cx| i.set_value("", window, cx));
                                this.open_page(tab, cx);
                            })),
                    )
                    .when(!links.is_empty(), |d| d.child(h_flex().flex_wrap().gap_1().children(links)))
                    .children(items),
            );
        }
        if !any {
            return div().text_sm().text_color(muted).child(tr("Ничего не найдено")).into_any_element();
        }
        if keys > 0 {
            let q = query.to_string();
            list = list.child(
                v_flex().gap_1().child(div().text_xs().font_weight(FontWeight::SEMIBOLD).text_color(muted).child(tr("Горячие клавиши"))).child(
                    Button::new("set-found-keys")
                        .ghost()
                        .small()
                        .label(trf("Команд найдено: {}", &[&keys.to_string()]))
                        .on_click(cx.listener(move |this, _, window, cx| {
                            this.filter.update(cx, |i, cx| i.set_value(q.clone(), window, cx));
                            this.query_input.update(cx, |i, cx| i.set_value("", window, cx));
                            this.open_page(Page::Keys, cx);
                        })),
                ),
            );
        }
        list.into_any_element()
    }

    /// Every user-facing setting that differs from its default, with a
    /// one-click reset per row and a page badge that jumps straight there.
    pub(super) fn render_changed_settings(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let general = General::get(cx);
        let appearance = cx
            .try_global::<Appearance>()
            .cloned()
            .unwrap_or_else(|| Appearance::default().with_defaults(None));
        let preview = PreviewSettings::get(cx);
        let changed = collect_changed_settings(&general, &appearance, &preview);
        let theme = cx.theme();
        let (muted, border, primary, accent_bg) =
            (theme.muted_foreground, theme.border, theme.primary, theme.accent);
        if changed.is_empty() {
            return v_flex()
                .w_full()
                .items_center()
                .justify_center()
                .py_8()
                .child(
                    div()
                        .text_sm()
                        .text_color(muted)
                        .child(tr("Все настройки соответствуют значениям по умолчанию")),
                )
                .into_any_element();
        }
        let mut list = v_flex().w_full().gap_2();
        for (i, item) in changed.into_iter().enumerate() {
            let (page, reset, label) = (item.page, item.reset, item.label);
            let current_summary = item.current_summary;
            let default_summary = item.default_summary;
            list = list.child(
                h_flex()
                    .id(("changed-setting", i))
                    .gap_3()
                    .items_center()
                    .p_3()
                    .rounded_lg()
                    .bg(crate::glass::panel(cx))
                    .border_1()
                    .border_color(border)
                    .child(
                        v_flex()
                            .flex_1()
                            .min_w_0()
                            .gap_1()
                            .child(
                                h_flex()
                                    .gap_2()
                                    .items_center()
                                    .flex_wrap()
                                    .child(
                                        div()
                                            .text_sm()
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .child(tr(label)),
                                    )
                                    .child(
                                        div()
                                            .id(("changed-page", i))
                                            .px_1p5()
                                            .py_0p5()
                                            .rounded_md()
                                            .bg(accent_bg)
                                            .text_xs()
                                            .text_color(primary)
                                            .cursor_pointer()
                                            .child(tr(page.title()))
                                            .on_click(cx.listener(move |this, _, window, cx| {
                                                this.query_input.update(cx, |input, cx| {
                                                    input.set_value("", window, cx)
                                                });
                                                this.only_changed = false;
                                                this.open_page(page, cx);
                                            })),
                                    ),
                            )
                            .child(
                                div().text_xs().text_color(muted).child(format!(
                                    "{}: {}",
                                    tr("Сейчас"),
                                    current_summary
                                )),
                            )
                            .child(
                                div().text_xs().text_color(muted).child(format!(
                                    "{}: {}",
                                    tr("По умолчанию"),
                                    default_summary
                                )),
                            ),
                    )
                    .child(
                        Button::new(("changed-reset", i))
                            .xsmall()
                            .ghost()
                            .icon(Lucide::RotateCcw)
                            .named_tooltip(tr("Сбросить"))
                            .on_click(cx.listener(move |this, _, window, cx| {
                                let before_general = General::get(cx);
                                let before_appearance = cx
                                    .try_global::<Appearance>()
                                    .cloned()
                                    .unwrap_or_else(|| Appearance::default().with_defaults(None));
                                let before_preview = PreviewSettings::get(cx);
                                let mut general = before_general.clone();
                                let mut appearance = before_appearance.clone();
                                let mut preview = before_preview.clone();
                                reset_changed(reset, &mut general, &mut appearance, &mut preview);
                                if general != before_general {
                                    set_general(general, cx);
                                }
                                if appearance != before_appearance {
                                    this.pickers.clear();
                                    apply_appearance(appearance, Some(window), cx);
                                }
                                if preview != before_preview {
                                    set_preview_settings(preview, cx);
                                }
                                cx.notify();
                            })),
                    ),
            );
        }
        list.into_any_element()
    }
}
