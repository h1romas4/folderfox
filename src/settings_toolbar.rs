//! The toolbar editor of the interface page and the custom button form.

use super::*;

impl SettingsView {
    /// Order, visibility and custom commands of the toolbar action buttons.
    pub(super) fn render_toolbar_body(&self, general: &General, cx: &mut Context<Self>) -> Div {
        use crate::ui::ButtonA11y as _;
        use folderfox_core::toolbar::ToolbarItem;

        let muted = cx.theme().muted_foreground;
        let border = cx.theme().border;
        let layout = general.ui.toolbar.clone();
        let mut rows = v_flex().gap_1();
        let count = layout.items.len();
        for (ix, item) in layout.items.iter().enumerate() {
            let anchored = toolbar_item_anchored(item);
            let name = toolbar_item_label(item);
            let custom_detail = match item {
                ToolbarItem::Custom(btn) => {
                    let mut parts = vec![btn.command.clone()];
                    parts.extend(btn.args.iter().cloned());
                    Some(parts.join(" "))
                }
                _ => None,
            };
            let mut controls = h_flex().gap_1().items_center().flex_shrink_0();
            let up = Button::new(("toolbar-item-up", ix))
                .xsmall()
                .ghost()
                .label("↑")
                .named_tooltip(tr("Вверх"));
            controls = controls.child(if ix > 0 {
                up.on_click(cx.listener(move |_, _, _, cx| {
                    let mut g = General::get(cx);
                    if g.ui.toolbar.move_item(ix, ix - 1) {
                        set_general(g, cx);
                    }
                }))
            } else {
                up.disabled(true)
            });
            let down = Button::new(("toolbar-item-down", ix))
                .xsmall()
                .ghost()
                .label("↓")
                .named_tooltip(tr("Вниз"));
            controls = controls.child(if ix + 1 < count {
                down.on_click(cx.listener(move |_, _, _, cx| {
                    let mut g = General::get(cx);
                    if g.ui.toolbar.move_item(ix, ix + 1) {
                        set_general(g, cx);
                    }
                }))
            } else {
                down.disabled(true)
            });
            if anchored {
                controls = controls.child(div().px_1().text_xs().text_color(muted).child(tr("Закреплено")));
            } else {
                controls = controls.child(
                    Button::new(("toolbar-item-remove", ix))
                        .xsmall()
                        .ghost()
                        .label("×")
                        .named_tooltip(tr("Убрать"))
                        .on_click(cx.listener(move |_, _, _, cx| {
                            let mut g = General::get(cx);
                            g.ui.toolbar.remove_at(ix);
                            set_general(g, cx);
                        })),
                );
            }
            rows = rows.child(
                h_flex()
                    .id(("toolbar-item-row", ix))
                    .gap_2()
                    .py_0p5()
                    .items_center()
                    .child(
                        v_flex()
                            .flex_1()
                            .min_w_0()
                            .child(div().truncate().text_sm().child(name))
                            .when_some(custom_detail, |d, detail| {
                                d.child(div().truncate().text_xs().text_color(muted).child(detail))
                            }),
                    )
                    .child(controls),
            );
        }

        let builtins = [
            ToolbarItem::NewFolder,
            ToolbarItem::DualPane,
            ToolbarItem::Preview,
            ToolbarItem::DiskUsage,
            ToolbarItem::Shelf,
            ToolbarItem::Duplicates,
            ToolbarItem::Terminal,
            ToolbarItem::OpenEditor,
            ToolbarItem::LocalSend,
            ToolbarItem::Settings,
            ToolbarItem::Separator,
        ];
        let mut chips = h_flex().gap_1().flex_wrap();
        let mut has_chips = false;
        for (i, item) in builtins.into_iter().enumerate() {
            if layout.items.contains(&item) {
                continue;
            }
            has_chips = true;
            let label = toolbar_item_label(&item);
            chips = chips.child(
                Button::new(("toolbar-add-chip", i))
                    .xsmall()
                    .label(label)
                    .on_click(cx.listener(move |_, _, _, cx| {
                        let mut g = General::get(cx);
                        g.ui.toolbar.toggle_item(item.clone());
                        set_general(g, cx);
                    })),
            );
        }

        v_flex()
            .gap_2()
            .child(div().text_xs().text_color(muted).child(tr(
                "Порядок и видимость кнопок панели. Навигация, адресная строка и поиск закреплены в основной панели.",
            )))
            .child(rows)
            .child(
                h_flex()
                    .gap_2()
                    .flex_wrap()
                    .items_center()
                    .child(
                        Button::new("toolbar-add-custom")
                            .small()
                            .label(tr("Добавить свою кнопку…"))
                            .on_click(cx.listener(|_, _, window, cx| open_custom_button_form(window, cx))),
                    )
                    .child(
                        Button::new("toolbar-reset")
                            .small()
                            .label(tr("Сбросить"))
                            .on_click(cx.listener(|_, _, _, cx| {
                                let mut g = General::get(cx);
                                g.ui.toolbar.reset();
                                set_general(g, cx);
                            })),
                    ),
            )
            .when(has_chips, |d| {
                d.child(
                    v_flex()
                        .gap_1()
                        .pt_1()
                        .border_t_1()
                        .border_color(border)
                        .child(div().text_xs().text_color(muted).child(tr("Доступные кнопки")))
                        .child(chips),
                )
            })
    }
}

fn toolbar_item_anchored(item: &folderfox_core::toolbar::ToolbarItem) -> bool {
    use folderfox_core::toolbar::ToolbarItem;
    matches!(item, ToolbarItem::NavButtons | ToolbarItem::AddressBar | ToolbarItem::SearchBox)
}

fn toolbar_item_label(item: &folderfox_core::toolbar::ToolbarItem) -> SharedString {
    use folderfox_core::toolbar::ToolbarItem;
    match item {
        ToolbarItem::NavButtons => tr("Навигация").into(),
        ToolbarItem::AddressBar => tr("Адресная строка").into(),
        ToolbarItem::SearchBox => tr("Поиск").into(),
        ToolbarItem::NewFolder => tr("Новая папка").into(),
        ToolbarItem::DualPane => tr("Две панели").into(),
        ToolbarItem::Preview => tr("Предпросмотр").into(),
        ToolbarItem::DiskUsage => tr("Анализ диска").into(),
        ToolbarItem::Shelf => tr("Полка").into(),
        ToolbarItem::Duplicates => tr("Поиск дубликатов").into(),
        ToolbarItem::Terminal => tr("Терминал").into(),
        ToolbarItem::OpenEditor => tr("Открыть в редакторе").into(),
        ToolbarItem::LocalSend => tr("LocalSend (LAN)").into(),
        ToolbarItem::Settings => tr("Настройки").into(),
        ToolbarItem::Separator => tr("Разделитель").into(),
        ToolbarItem::Custom(btn) => {
            if btn.label.trim().is_empty() {
                tr("Своя кнопка").into()
            } else {
                SharedString::from(btn.label.clone())
            }
        }
    }
}

fn next_custom_button_id(layout: &folderfox_core::toolbar::ToolbarLayout) -> String {
    use folderfox_core::toolbar::ToolbarItem;
    let mut n = 1;
    loop {
        let id = format!("custom-{n}");
        let taken = layout.items.iter().any(|item| matches!(item, ToolbarItem::Custom(btn) if btn.id == id));
        if !taken {
            return id;
        }
        n += 1;
    }
}

struct CustomButtonForm {
    label: Entity<InputState>,
    command: Entity<InputState>,
    args: Entity<InputState>,
    _subs: Vec<Subscription>,
}

impl CustomButtonForm {
    fn commit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        use folderfox_core::toolbar::{CustomButton, ToolbarItem};

        let label = self.label.read(cx).value().trim().to_string();
        if label.is_empty() {
            gpui_kit::component::WindowExt::push_notification(window, tr("Укажите название кнопки"), cx);
            return;
        }
        let command = self.command.read(cx).value().trim().to_string();
        if command.is_empty() {
            gpui_kit::component::WindowExt::push_notification(window, tr("Укажите команду"), cx);
            return;
        }
        let args_text = self.args.read(cx).value().trim().to_string();
        let args = if args_text.is_empty() {
            Vec::new()
        } else {
            match crate::custom_actions_ui::split_command_line(&args_text) {
                Ok(args) => args,
                Err(e) => {
                    gpui_kit::component::WindowExt::push_notification(window, e, cx);
                    return;
                }
            }
        };
        let mut g = General::get(cx);
        let id = next_custom_button_id(&g.ui.toolbar);
        g.ui.toolbar.items.push(ToolbarItem::Custom(CustomButton {
            id,
            label,
            icon: "terminal".into(),
            command,
            args,
        }));
        set_general(g, cx);
        gpui_kit::component::WindowExt::close_dialog(window, cx);
    }
}

impl Render for CustomButtonForm {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let muted = cx.theme().muted_foreground;
        v_flex()
            .gap_3()
            .child(
                v_flex()
                    .gap_1()
                    .child(div().text_xs().text_color(muted).child(tr("Название кнопки")))
                    .child(Input::new(&self.label).small()),
            )
            .child(
                v_flex()
                    .gap_1()
                    .child(div().text_xs().text_color(muted).child(tr("Команда (напр. ffmpeg)")))
                    .child(Input::new(&self.command).small()),
            )
            .child(
                v_flex()
                    .gap_1()
                    .child(div().text_xs().text_color(muted).child(tr("Аргументы (необязательно)")))
                    .child(Input::new(&self.args).small()),
            )
            .child(div().text_xs().text_color(muted).child(tr(
                "Аргументы разделяются пробелами; {folder} — текущая папка, {file} — первый выбранный файл, {files} — все выбранные файлы, {name} — имя первого.",
            )))
    }
}

fn open_custom_button_form(window: &mut Window, cx: &mut App) {
    use crate::ui::CenteredDialog as _;
    use gpui_kit::component::WindowExt as _;

    let form = cx.new(|cx| {
        let label = cx.new(|cx| InputState::new(window, cx).placeholder(tr("Название кнопки")));
        let command = cx.new(|cx| InputState::new(window, cx).placeholder(tr("Команда (напр. ffmpeg)")));
        let args = cx.new(|cx| InputState::new(window, cx).placeholder(tr("Аргументы (необязательно)")));
        let mut subs = Vec::new();
        for input in [&label, &command, &args] {
            subs.push(cx.subscribe_in(input, window, |this: &mut CustomButtonForm, _, ev: &InputEvent, window, cx| {
                if let InputEvent::PressEnter { .. } = ev {
                    this.commit(window, cx);
                }
            }));
        }
        CustomButtonForm { label, command, args, _subs: subs }
    });
    let first = std::cell::Cell::new(true);
    window.open_centered(cx, move |dialog, window, cx| {
        if first.replace(false) {
            form.read(cx).label.focus_handle(cx).focus(window, cx);
        }
        let ok = form.clone();
        dialog.title(crate::ui::dialog_title(tr("Своя кнопка панели инструментов"))).w(crate::ui::s(480.)).child(form.clone()).footer(
                crate::ui::Commands::default()
                .child(
                    Button::new("tb-custom-cancel")
                        .small()
                        .label(tr("Отмена"))
                        .on_click(|_, window, cx| window.close_dialog(cx)),
                )
                .child(
                    Button::new("tb-custom-add")
                        .small()
                        .primary()
                        .label(tr("Добавить"))
                        .on_click(move |_, window, cx| ok.update(cx, |f, cx| f.commit(window, cx))),
                ),
        )
    });
}
