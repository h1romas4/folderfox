//! Settings dialog (Ctrl+,): every command with its keys; click a key or "+"
//! and press the new combination to rebind it.

use crate::ui::ButtonA11y as _;
use crate::i18n::{tr, trf};
use std::rc::Rc;
use std::sync::Arc;
use gpui_kit::assets::IconName as Lucide;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::checkbox::Checkbox;
use gpui_kit::component::color_picker::{ColorPicker, ColorPickerEvent, ColorPickerState};
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::{ActiveTheme as _, Disableable as _, Icon, IconName, Selectable as _, Sizable as _, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use crate::keymap;
use crate::likes_store::{CatalogSort, LikeKind};

#[path = "settings_schema.rs"]
mod schema;
#[path = "settings_pages.rs"]
mod pages;
use pages::Page;
pub use schema::*;

/// Set before dispatching `OpenSettings` so the new view opens on the
/// page where the external tools (ffmpeg, mpv, fzf) are installed.
static OPEN_PROGRAMS_NEXT: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Opens Settings directly on the Programs section.
pub fn open_programs(window: &mut Window, cx: &mut App) {
    OPEN_PROGRAMS_NEXT.store(true, std::sync::atomic::Ordering::Release);
    window.dispatch_action(Box::new(crate::workspace::OpenSettings), cx);
}

/// Post-import restart waits for running transfers instead of aborting them.
fn restart_blocked_note(active_jobs: bool) -> Option<&'static str> {
    active_jobs.then(|| tr("Сначала дождитесь конца файловых операций"))
}

/// The key being recorded: a command and which of its keys (None = a new one).
#[derive(Clone, Copy, PartialEq)]
struct Capture {
    id: &'static str,
    index: Option<usize>,
}

/// Logical size of the icons in the icon pack preview.
const PACK_PREVIEW_PX: u32 = 32;

/// A font family row of the font pickers; `None` = the theme's own font.
#[derive(Clone)]
struct FontItem {
    name: Option<SharedString>,
    label: SharedString,
}

impl gpui_kit::component::select::SelectItem for FontItem {
    type Value = Option<SharedString>;

    fn title(&self) -> SharedString {
        self.label.clone()
    }

    fn value(&self) -> &Self::Value {
        &self.name
    }

    /// Each family is drawn in its own face.
    fn render(&self, _: &mut Window, _: &mut App) -> impl IntoElement {
        let row = div().child(self.label.clone());
        match &self.name {
            Some(n) => row.font_family(n.clone()),
            None => row,
        }
    }
}

type FontSelect = Entity<gpui_kit::component::select::SelectState<gpui_kit::component::select::SearchableVec<FontItem>>>;

/// The two font pickers of the appearance tab, made at first render.
struct FontPickers {
    ui: FontSelect,
    mono: FontSelect,
    _subs: Vec<Subscription>,
}

pub struct SettingsView {
    /// Settings next to the program, asked once when the page opens.
    portable: crate::settings_file::Portable,
    /// Outcome of the last export, import or move.
    transfer_note: Option<SharedString>,
    /// An import waits for the next start.
    import_ready: bool,
    /// The problem report just made, or why it was not.
    report: Option<Result<std::path::PathBuf, String>>,
    /// A slider of the material has moved since the last save.
    glass_dirty: Rc<std::cell::Cell<bool>>,
    /// Scroll position of the page, one per tab.
    body_scroll: std::collections::HashMap<Page, ScrollHandle>,
    search_scroll: ScrollHandle,
    defaults: General,
    smooth: crate::motion::SmoothScroll,
    /// Interface / monospace font pickers (installed families are listed once).
    fonts: Option<FontPickers>,
    tab: Page,
    /// Editors and terminals found, looked up when their page is opened.
    dev_tools: Option<(Vec<crate::devtools::Tool>, Vec<crate::devtools::Tool>)>,
    plugins_page: Option<Entity<crate::plugins_ui::Page>>,
    /// Command of the code editor.
    editor_input: Entity<InputState>,
    /// The main window, for folders opened from here.
    workspace: WeakEntity<crate::workspace::Workspace>,
    /// External programs looked up when the about tab is opened.
    programs_page: Option<Entity<crate::programs_ui::Page>>,
    index_status: Option<crate::index::Status>,
    index_config: Option<crate::index::Config>,
    /// Drives the index may hold: root and caption.
    index_drives: Vec<(std::path::PathBuf, String)>,
    mft_status: Option<crate::mft_build::MftState>,
    /// FolderFox is the default file manager (None while checking) and the
    /// outcome of the last set/restore.
    default_fm: Option<bool>,
    default_note: Option<SharedString>,
    filter: Entity<InputState>,
    /// A set of panels and modules picked but not applied yet (its index).
    preset_pick: Option<usize>,
    /// The set before the last preset was applied: one click brings it back.
    /// (the set before, the set applied); offered while the applied set holds.
    preset_undo: Option<(UiConfig, UiConfig)>,
    /// Search over all settings (top of the side bar).
    query_input: Entity<InputState>,
    /// Show only settings changed from their defaults.
    only_changed: bool,
    /// While a search runs, `toggle_row` and `settings_card` hand their
    /// matching elements over here instead of drawing them in place.
    found: std::cell::RefCell<Option<Vec<(Page, AnyElement)>>>,
    /// The section being collected for `found`.
    found_tab: std::cell::Cell<Page>,
    /// The lowercased query while collecting.
    found_query: std::cell::RefCell<String>,
    /// Terminal command field of the appearance tab.
    terminal_input: Entity<InputState>,
    /// Optional update mirror / proxy URL input.
    mirror_input: Entity<InputState>,
    /// Path to ffmpeg for conversions (empty = from PATH).
    ffmpeg_input: Entity<InputState>,
    /// Status text of the manual update check button.
    capture: Option<Capture>,
    message: Option<SharedString>,
    /// Colour pickers of the appearance tab by role ("accent", "bg"...),
    /// made at first render; cleared when the colours change elsewhere.
    pickers: std::collections::HashMap<&'static str, (Entity<ColorPickerState>, Subscription)>,
    /// Interface scale being dragged (applied on release: each step would
    /// lay out the whole window again, the slider included).
    scale_pending: Rc<std::cell::Cell<Option<f32>>>,
    /// Name for "Export theme", the result line of the buttons below the
    /// palettes, user languages and the theme/language files rejected.
    theme_name: Entity<InputState>,
    /// Optional author name for publishing a theme to the community catalog.
    theme_author: Entity<InputState>,
    /// Filter over the palette presets on the appearance page.
    theme_filter: Entity<InputState>,
    theme_publish_open: bool,
    theme_publishing: bool,
    theme_publish_pr: Option<String>,
    theme_catalog_open: bool,
    theme_catalog_loading: bool,
    theme_catalog_error: Option<SharedString>,
    theme_catalog: Vec<crate::theme_store::CatalogTheme>,
    theme_installing: Option<String>,
    icon_catalog_open: bool,
    icon_catalog_loading: bool,
    icon_catalog_error: Option<SharedString>,
    icon_catalog: Vec<crate::icon_store::CatalogIconPack>,
    icon_installing: Option<String>,
    theme_sort: crate::likes_store::CatalogSort,
    icon_sort: crate::likes_store::CatalogSort,
    accent_extracting: bool,
    accent_note: Option<SharedString>,
    lang_catalog_open: bool,
    lang_catalog_loading: bool,
    lang_catalog_error: Option<SharedString>,
    lang_catalog: Vec<crate::lang_store::CatalogLanguage>,
    lang_installing: Option<String>,
    installed_lang_codes: std::collections::HashSet<String>,
    look_note: Option<SharedString>,
    i18n_note: Option<SharedString>,
    langs: Vec<(String, String)>,
    scan_errors: Vec<String>,
    /// Icon pack previews rendered in the background, by canonical pack
    /// setting; valid for `pack_preview_gen` of `icon_theme::generation()`.
    pack_preview: std::collections::HashMap<String, Vec<Option<Arc<RenderImage>>>>,
    pack_preview_pending: std::collections::HashSet<String>,
    pack_preview_gen: u64,
    /// Folder packs in the config themes folder, cached while the dialog is
    /// open and refreshed on open and on "Обновить список".
    icon_packs: Vec<String>,
    /// Cached `layouts.json` date grouping switch; updated when toggled.
    layouts_auto_group: bool,
    /// The pack button under the mouse (its preview is shown instead of the selected one's).
    pack_hover: Option<String>,
    /// Redraws the index status while a build runs.
    _index_poll: Option<Task<()>>,
    save_error_rev: u64,
    _subs: Vec<Subscription>,
}

impl SettingsView {
    pub fn new(workspace: WeakEntity<crate::workspace::Workspace>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let open_programs = OPEN_PROGRAMS_NEXT.swap(false, std::sync::atomic::Ordering::AcqRel);
        let filter = cx.new(|cx| InputState::new(window, cx).placeholder(tr("Найти команду")));
        let terminal_input = cx.new(|cx| {
            let mut st = InputState::new(window, cx).placeholder(tr("Терминал (пусто — автоматически)"));
            let command = General::get(cx).terminal;
            if !command.starts_with("preset:") {
                st.set_value(command, window, cx);
            }
            st
        });
        let editor_input = cx.new(|cx| {
            let mut st = InputState::new(window, cx).placeholder(tr("Команда редактора (пусто — нет пункта в меню)"));
            st.set_value(General::get(cx).editor, window, cx);
            st
        });
        let mirror_input = cx.new(|cx| {
            let mut st = InputState::new(window, cx).placeholder(tr("Зеркало / прокси URL (необязательно)"));
            st.set_value(General::get(cx).update_mirror, window, cx);
            st
        });
        let ffmpeg_input = cx.new(|cx| {
            let mut st = InputState::new(window, cx).placeholder(tr("Путь к ffmpeg (пусто — найти в PATH)"));
            st.set_value(General::get(cx).convert.ffmpeg, window, cx);
            st
        });
        let query_input = cx.new(|cx| InputState::new(window, cx).placeholder(tr("Поиск настроек…")));
        let theme_filter = cx.new(|cx| InputState::new(window, cx).placeholder(tr("Поиск темы…")));
        let view = cx.entity().downgrade();
        let signals = crate::signals::entity(cx);
        let init_save_error_rev = signals.read(cx).save_error_rev;
        let subs = vec![
            cx.observe(&signals, |this, signals, cx| {
                let rev = signals.read(cx).save_error_rev;
                if rev != this.save_error_rev {
                    this.save_error_rev = rev;
                    cx.notify();
                }
            }),
            cx.subscribe(&query_input, |this, _, ev: &InputEvent, cx| {
                if let InputEvent::Change = ev {
                    this.search_scroll.set_offset(Default::default());
                    cx.notify();
                }
            }),
            cx.subscribe(&theme_filter, |_, _, ev: &InputEvent, cx| {
                if let InputEvent::Change = ev {
                    cx.notify();
                }
            }),
            cx.subscribe(&ffmpeg_input, |_, input, ev: &InputEvent, cx| {
                if let InputEvent::Change = ev {
                    let text = input.read(cx).value().to_string();
                    let mut general = General::get(cx);
                    if general.convert.ffmpeg != text {
                        general.convert.ffmpeg = text;
                        set_general(general, cx);
                    }
                }
            }),
            cx.subscribe(&editor_input, |_, input, ev: &InputEvent, cx| {
                if let InputEvent::Change = ev {
                    let text = input.read(cx).value().to_string();
                    let general = General::get(cx);
                    if general.editor != text {
                        set_general(General { editor: text, ..general }, cx);
                    }
                }
            }),
            cx.subscribe(&terminal_input, |this, input, ev: &InputEvent, cx| {
                if let InputEvent::Change = ev {
                    let text = input.read(cx).value().to_string();
                    let general = General::get(cx);
                    if general.terminal != text {
                        set_general(General { terminal: text, ..general }, cx);
                    }
                    let _ = this;
                }
            }),
            cx.subscribe(&mirror_input, |this, input, ev: &InputEvent, cx| {
                if let InputEvent::Change = ev {
                    let text = input.read(cx).value().to_string();
                    let general = General::get(cx);
                    if general.update_mirror != text {
                        set_general(General { update_mirror: text, ..general }, cx);
                    }
                    let _ = this;
                }
            }),

            cx.observe_global_in::<General>(window, |this, window, cx| {
                this.query_input.update(cx, |f, cx| f.set_placeholder(tr("Поиск настроек…"), window, cx));
                this.theme_filter.update(cx, |f, cx| f.set_placeholder(tr("Поиск темы…"), window, cx));
                this.filter.update(cx, |f, cx| f.set_placeholder(tr("Найти команду"), window, cx));
            }),
            cx.subscribe(&filter, |_, _, ev: &InputEvent, cx| {
                if let InputEvent::Change = ev {
                    cx.notify();
                }
            }),
            // While recording, take every keystroke before any key binding
            // sees it, so even Tab, Esc or keys already in use can be assigned.
            // Esc clears the search before closing the settings view.
            cx.intercept_keystrokes({
                let ws = workspace.clone();
                let owner = window.window_handle().window_id();
                let search = query_input.clone();
                move |ev, window, cx| {
                    if window.window_handle().window_id() != owner
                        || gpui_kit::component::WindowExt::has_active_dialog(window, cx)
                    {
                        return;
                    }
                    let recording = view.read_with(cx, |v, _| v.capture.is_some()).unwrap_or(false);
                    if !recording {
                        if ev.keystroke.modifiers == Modifiers::control() && ev.keystroke.key == "f" {
                            cx.stop_propagation();
                            search.focus_handle(cx).focus(window, cx);
                        } else if ev.keystroke.key == "escape" && !ev.keystroke.modifiers.modified() {
                            cx.stop_propagation();
                            if search.read(cx).value().is_empty() {
                                let _ = ws.update(cx, |ws, cx| ws.close_settings(window, cx));
                            } else {
                                search.update(cx, |input, cx| input.set_value("", window, cx));
                            }
                        }
                        return;
                    }
                    if ev.keystroke.is_modifier_key() {
                        return;
                    }
                    cx.stop_propagation();
                    let keystroke = ev.keystroke.clone();
                    let _ = view.update(cx, |v, cx| v.on_captured(keystroke, cx));
                }
            }),
            // Leaving the window cancels key capture instead of leaving it armed.
            cx.observe_window_activation(window, |this, window, cx| {
                if !window.is_window_active() && this.capture.take().is_some() {
                    cx.notify();
                }
            }),
        ];
        // User themes and languages are re-read whenever the settings open.
        let mut scan_errors = crate::themes::scan_user();
        let (langs, lang_errors) = crate::i18n::user_languages();
        scan_errors.extend(lang_errors);
        let icon_packs = crate::icon_theme::list_packs();
        let layouts_auto_group = crate::util::config_dir()
            .map(|d| {
                crate::util::load_json_resilient::<folderfox_core::layouts::LayoutStore>(&d.join("layouts.json"))
                    .auto_group_downloads
            })
            .unwrap_or(true);
        let theme_name = cx.new(|cx| InputState::new(window, cx).placeholder(tr("Название темы")));
        let theme_author = cx.new(|cx| InputState::new(window, cx).placeholder(tr("Автор (необязательно)")));
        // xdg-mime / reg take a moment: ask in the background.
        cx.spawn(async move |this, cx| {
            let is = cx.background_spawn(async { crate::defaultfm::is_default() }).await;
            let _ = this.update(cx, |this, cx| {
                this.default_fm = Some(is);
                cx.notify();
            });
        })
        .detach();
        // Refresh index snapshot off the UI thread so render stays allocation/disk-free.
        cx.spawn(async move |this, cx| {
            let (st, cfg, mft, drives) = cx
                .background_spawn(async {
                    (crate::index::status(), crate::index::config(), crate::mft_build::state(), crate::index::drives())
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                this.index_status = Some(st);
                this.index_config = Some(cfg);
                this.mft_status = Some(mft);
                this.index_drives = drives;
                cx.notify();
            });
        })
        .detach();
        // Which language files exist on disk, read off the UI thread.
        cx.spawn(async move |this, cx| {
            let codes: std::collections::HashSet<String> = cx
                .background_spawn(async {
                    crate::i18n::dir()
                        .and_then(|d| std::fs::read_dir(d).ok())
                        .map(|rd| {
                            rd.flatten()
                                .filter_map(|e| {
                                    let p = e.path();
                                    if p.file_name()
                                        .and_then(|n| n.to_str())
                                        .is_none_or(|n| n.starts_with('.'))
                                    {
                                        return None;
                                    }
                                    if p.extension().is_some_and(|x| x == "json") {
                                        p.file_stem().and_then(|s| s.to_str()).map(str::to_string)
                                    } else {
                                        None
                                    }
                                })
                                .collect::<std::collections::HashSet<String>>()
                        })
                        .unwrap_or_default()
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                this.installed_lang_codes = codes;
                cx.notify();
            });
        })
        .detach();
        let mut view = Self {
            tab: Page::General,
            dev_tools: None,
            plugins_page: None,
            editor_input,
            workspace,
            programs_page: None,
            index_status: None,
            index_config: None,
            index_drives: Vec::new(),
            mft_status: None,
            default_fm: None,
            default_note: None,
            filter,
            preset_pick: None,
            preset_undo: None,
            query_input,
            only_changed: false,
            search_scroll: Default::default(),
            defaults: General::default(),
            found: Default::default(),
            found_tab: std::cell::Cell::new(Page::General),
            found_query: Default::default(),
            terminal_input,
            mirror_input,
            ffmpeg_input,
            capture: None,
            message: None,
            pickers: Default::default(),
            scale_pending: Default::default(),
            glass_dirty: Default::default(),
            portable: crate::settings_file::portable(),
            transfer_note: None,
            import_ready: false,
            report: None,
            body_scroll: Default::default(),
            smooth: Default::default(),
            theme_name,
            theme_author,
            theme_filter,
            theme_publish_open: false,
            theme_publishing: false,
            theme_publish_pr: None,
            theme_catalog_open: false,
            theme_catalog_loading: false,
            theme_catalog_error: None,
            theme_catalog: Vec::new(),
            theme_installing: None,
            icon_catalog_open: false,
            icon_catalog_loading: false,
            icon_catalog_error: None,
            icon_catalog: Vec::new(),
            icon_installing: None,
            theme_sort: CatalogSort::default(),
            icon_sort: CatalogSort::default(),
            accent_extracting: false,
            accent_note: None,
            lang_catalog_open: false,
            lang_catalog_loading: false,
            lang_catalog_error: None,
            lang_catalog: Vec::new(),
            lang_installing: None,
            installed_lang_codes: Default::default(),
            look_note: None,
            i18n_note: None,
            langs,
            scan_errors,
            pack_preview: Default::default(),
            pack_preview_pending: Default::default(),
            pack_preview_gen: 0,
            icon_packs,
            layouts_auto_group,
            pack_hover: None,
            fonts: None,
            _index_poll: None,
            save_error_rev: init_save_error_rev,
            _subs: subs,
        };
        if open_programs {
            view.open_page(Page::Extensions, cx);
        }
        view
    }

    /// Starts rendering the preview of icon pack `value` unless it is cached
    /// or on its way; the work happens off the UI thread.
    fn ensure_pack_preview(&mut self, value: &str, cx: &mut Context<Self>) {
        let generation = crate::icon_theme::generation();
        if self.pack_preview_gen != generation {
            self.pack_preview_gen = generation;
            for (_, images) in self.pack_preview.drain() {
                for img in images.into_iter().flatten() {
                    cx.drop_image(img, None);
                }
            }
            self.pack_preview_pending.clear();
        }
        if self.pack_preview.contains_key(value) || !self.pack_preview_pending.insert(value.to_string()) {
            return;
        }
        let key = value.to_string();
        cx.spawn(async move |this, cx| {
            let setting = key.clone();
            let images = cx
                .background_spawn(async move { crate::icon_theme::preview_images(&setting, PACK_PREVIEW_PX) })
                .await;
            let _ = this.update(cx, |this, cx| {
                if this.pack_preview_gen == generation {
                    this.pack_preview_pending.remove(&key);
                    this.pack_preview.insert(key, images);
                    cx.notify();
                }
            });
        })
        .detach();
    }

    fn start_capture(&mut self, id: &'static str, index: Option<usize>, cx: &mut Context<Self>) {
        self.capture = Some(Capture { id, index });
        self.message = None;
        cx.notify();
    }

    fn on_captured(&mut self, ks: Keystroke, cx: &mut Context<Self>) {
        let Some(capture) = self.capture.take() else { return };
        let plain = !ks.modifiers.modified();
        if plain && ks.key == "escape" {
            cx.notify();
            return;
        }
        let Some(key) = keymap::keystroke_string(&ks) else { return };
        let mut keys = keymap::keys(capture.id, cx);
        match capture.index {
            Some(i) if i < keys.len() => keys[i] = key.clone(),
            _ => keys.push(key.clone()),
        }
        let mut seen = std::collections::HashSet::new();
        keys.retain(|k| seen.insert(k.clone()));
        let taken = keymap::set(capture.id, keys, cx);
        self.message = (!taken.is_empty()).then(|| {
            trf("{} больше не делает: {}", &[&keymap::display(&key), &taken.join(", ")]).into()
        });
        cx.notify();
    }

    fn remove_key(&mut self, id: &'static str, index: usize, cx: &mut Context<Self>) {
        let mut keys = keymap::keys(id, cx);
        if index < keys.len() {
            keys.remove(index);
            keymap::set(id, keys, cx);
        }
        self.capture = None;
        cx.notify();
    }
}

/// Section names by tab, as in the side bar.
impl Render for SettingsView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let danger = theme.danger;
        let (bg, sidebar_bg, border, accent, fg, muted, primary) = (
            crate::glass::canvas(cx),
            crate::glass::panel(cx),
            theme.border,
            theme.accent,
            theme.foreground,
            theme.muted_foreground,
            theme.primary,
        );

        let room = f32::from(window.viewport_size().width) / crate::ui::scale();
        let compact = room < 700.;
        let query_input = self.query_input.clone();
        let search = || Input::new(&query_input).small().cleanable(true);
        let changed_count = collect_changed_settings(
            &General::get(cx),
            &cx.try_global::<Appearance>()
                .cloned()
                .unwrap_or_else(|| Appearance::default().with_defaults(None)),
            &PreviewSettings::get(cx),
        )
        .len();
        let searching = !self.query_input.read(cx).value().trim().is_empty();
        let show_changed = self.only_changed && !searching;
        let mut nav = v_flex()
            .w(crate::ui::s(if compact { 56. } else { 240. }))
            .h_full()
            .flex_shrink_0()
            .bg(sidebar_bg)
            .border_r_1()
            .border_color(border)
            .map(|d| if compact { d.p_2() } else { d.p_3() })
            .gap_1()
            .child(
                h_flex()
                    .pb_3()
                    .mb_1()
                    .border_b_1()
                    .border_color(border)
                    .justify_between()
                    .items_center()
                    .child(
                        Button::new("settings-back")
                            .ghost()
                            .small()
                            .icon(IconName::ArrowLeft)
                            .when(!compact, |b| b.label(tr("Назад к файлам")))
                            .when(compact, |b| b.named_tooltip(tr("Назад к файлам")))
                            .on_click(cx.listener(|this, _, window, cx| {
                                let _ = this.workspace.update(cx, |ws, cx| ws.close_settings(window, cx));
                            })),
                    ),
            )
            .when(!compact, |nav| {
                nav.child(
                    div()
                        .px_2()
                        .py_1()
                        .text_xs()
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(muted)
                        .child(tr("Настройки")),
                )
                .child(div().pb_2().child(search()))
            });

        let mut nav_list = v_flex()
            .id("settings-nav-list")
            .flex_1()
            .min_h_0()
            .overflow_y_scroll()
            .gap_1();
        for page in Page::ALL {
            let active = self.tab == page && !searching && !self.only_changed;
            let icon = page.icon().size_4().text_color(if active { primary } else { muted });
            let item = h_flex()
                    .id(("set-nav", page as usize))
                    .aria_label(tr(page.title()))
                    .flex_shrink_0()
                    .px_2p5()
                    .py_1p5()
                    .gap_2p5()
                    .rounded_md()
                    .items_center()
                    .cursor_pointer()
                    .bg(if active { accent } else { transparent_black() })
                    .hover(move |s| s.bg(accent))
                    .text_sm()
                    .font_weight(if active { FontWeight::MEDIUM } else { FontWeight::NORMAL })
                    .text_color(if active { fg } else { muted })
                    .child(icon)
                    .when(!compact, |d| d.child(div().truncate().child(tr(page.title()))))
                    .when(compact, |d| d.justify_center().tooltip(move |window, cx| {
                        gpui_kit::component::tooltip::Tooltip::new(tr(page.title())).build(window, cx)
                    }))
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.query_input.update(cx, |i, cx| i.set_value("", window, cx));
                        this.only_changed = false;
                        this.open_page(page, cx);
                    }));
            // NavigationView item; the label stays in the text colour.
            let item = item
                .when(crate::ui::fluent(), |d| d.text_color(fg).font_weight(FontWeight::NORMAL))
                .map(crate::design::fluent_ui::nav_line)
                .map(|d| crate::design::fluent_ui::nav_selected(d, active, cx));
            nav_list = nav_list.child(item);
        }
        nav = nav.child(nav_list);
        if changed_count > 0 || self.only_changed {
            let changed_label = trf("Изменённые ({})", &[&changed_count]);
            let changed_tooltip = changed_label.clone();
            nav = nav.child(
                div()
                    .pt_2()
                    .mt_1()
                    .border_t_1()
                    .border_color(border)
                    .child(
                        h_flex()
                            .id("settings-changed-toggle")
                            .aria_label(tr("Изменённые настройки"))
                            .flex_shrink_0()
                            .px_2p5()
                            .py_1p5()
                            .gap_2p5()
                            .rounded_md()
                            .items_center()
                            .cursor_pointer()
                            .bg(if show_changed { accent } else { transparent_black() })
                            .hover(move |s| s.bg(accent))
                            .text_sm()
                            .font_weight(if show_changed { FontWeight::MEDIUM } else { FontWeight::NORMAL })
                            .text_color(if show_changed { fg } else { muted })
                            .child(
                                Icon::new(Lucide::ListFilter)
                                    .size_4()
                                    .text_color(if show_changed { primary } else { muted }),
                            )
                            .when(!compact, |d| {
                                d.child(div().flex_1().min_w_0().truncate().child(changed_label))
                            })
                            .when(compact, |d| {
                                d.justify_center().tooltip(move |window, cx| {
                                    gpui_kit::component::tooltip::Tooltip::new(changed_tooltip.clone())
                                        .build(window, cx)
                                })
                            })
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.query_input.update(cx, |i, cx| i.set_value("", window, cx));
                                this.only_changed = !show_changed;
                                this.search_scroll.set_offset(Default::default());
                                cx.notify();
                            })),
                    ),
            );
        }

        let scroll = if searching || show_changed {
            self.search_scroll.clone()
        } else {
            self.body_scroll.entry(self.tab).or_default().clone()
        };
        let query = self.query_input.read(cx).value().trim().to_lowercase();
        let (page_title, content): (&'static str, AnyElement) = if searching {
            (tr("Поиск по настройкам"), self.render_search_results(&query, window, cx))
        } else if show_changed {
            (tr("Изменённые настройки"), self.render_changed_settings(window, cx))
        } else {
            (tr(self.tab.title()), self.render_page(self.tab, window, cx))
        };

        let view = cx.entity().downgrade();
        h_flex()
            .size_full()
            .bg(bg)
            .text_color(fg)
            // A click anywhere first takes the focus out of the text fields;
            // a click into a field focuses it again right after. Clicking away
            // from a capture chip also cancels key capture.
            .capture_any_mouse_down(move |_, window, cx| {
                window.blur(cx);
                let _ = view.update(cx, |this, cx| {
                    if this.capture.take().is_some() {
                        cx.notify();
                    }
                });
            })
            .child(nav)
            .child(
                div().relative().flex_1().min_w_0().h_full().child(self.smooth.layer(&scroll)).child(crate::motion::fade(
                ("settings-page", self.tab as usize),
                div()
                    .id(("settings-body-scroll", self.tab as usize))
                    .size_full()
                    .overflow_y_scroll()
                    .track_scroll(&scroll)
                    .map(|d| if room < 900. { d.p_3() } else { d.px_8().py_6() })
                    .child(
                        v_flex()
                            .w_full()
                            .max_w(crate::ui::s(860.))
                            .gap_4()
                            .when(compact, |d| d.child(search()))
                            .child(
                                h_flex()
                                    .justify_between()
                                    .items_center()
                                    .pb_2()
                                    .border_b_1()
                                    .border_color(border)
                                    .child(div().flex_1().min_w_0().text_xl().font_weight(FontWeight::SEMIBOLD).child(page_title))
                                    .child(
                                        crate::ui::icon_close_btn("settings-close-top", tr("Закрыть настройки (Esc)"))
                                            .on_click(cx.listener(|this, _, window, cx| {
                                                let _ = this.workspace.update(cx, |ws, cx| ws.close_settings(window, cx));
                                            })),
                                    ),
                            )
                            .when_some(schema::save_error(), |d, e| {
                                let text = trf("Настройки не сохранены: {}", &[&crate::i18n::say(&e)]);
                                d.child(div().text_sm().text_color(danger).child(text))
                            })
                            .child(content),
                    ),
                )),
            )
            .into_any_element()
    }
}

impl SettingsView {
    fn render_page(&mut self, page: Page, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        match page {
            Page::General => {
                let general = General::get(cx);
                let formats = [
                    ("raw", "Как есть"),
                    ("quoted", "В кавычках"),
                    ("forward_slash", "Прямые слэши (/)"),
                ].into_iter().map(|(key, label)| {
                    let next = General { copy_path_format: key.into(), ..general.clone() };
                    (tr(label).into(), general.copy_path_format == key, next)
                }).collect();
                let files = v_flex()
                    .child(h_flex().gap_2()
                        .child(div().flex_1().min_w_0().child(self.choice(
                            "copy-path-format", "Формат копирования пути", "", formats, cx,
                        )))
                        .when(general.copy_path_format != self.defaults.copy_path_format, |d| {
                            d.child(self.reset_btn("copy-path-format", |g, defaults| {
                                g.copy_path_format.clone_from(&defaults.copy_path_format);
                            }, cx))
                        }))
                    .child(self.switch(
                        "size-in-kb",
                        "Показывать все размеры в КБ",
                        "Как в Проводнике Windows (колонка «Размер»)",
                        |g| &mut g.size_in_kb,
                        cx,
                    ));
                let rename = v_flex().child(self.switch(
                    "sanitize-rename",
                    "Автоочистка запрещённых символов при переименовании",
                    ": → « - », /\\| → «-», \" → «'», *?<> удаляются. Пробелы и точки в конце убираются.",
                    |g| &mut g.sanitize_rename,
                    cx,
                ));
                self.render_general_section(cx)
                    .child(self.render_language_catalog_card(cx))
                    .child(self.settings_card("Файлы", files, cx))
                    .child(self.settings_card("Переименование", rename, cx))
                    .into_any_element()
            }
            Page::Workspace => v_flex()
                .gap_4()
                .child(self.render_interface_section(cx))
                .child(self.render_hidden_drives_section(cx))
                .child(self.render_menu_section(cx))
                .into_any_element(),
            Page::Look => self.render_appearance(window, cx).into_any_element(),
            Page::Files => v_flex()
                .gap_4()
                .child(self.render_preview(cx))
                .child(self.render_archives_section(cx))
                .child(self.render_search_section(cx))
                .into_any_element(),
            Page::Extensions => v_flex()
                .gap_4()
                .child(self.render_plugins_section(cx))
                .child(self.render_programs_section(cx))
                .child(self.render_developer_section(cx))
                .into_any_element(),
            Page::Keys => self.render_keys(cx).into_any_element(),
            Page::System => self.render_system_section(cx).into_any_element(),
            Page::About => v_flex()
                .gap_4()
                .child(crate::about::header(cx))
                .child(self.settings_card("Обновления", crate::updater_ui::controls(cx), cx))
                .child(self.settings_card("Сообщить о проблеме", self.render_report(cx), cx))
                .child(crate::about::render(cx))
                .into_any_element(),
        }
    }

    #[cfg(debug_assertions)]
    pub fn show_tab(&mut self, tab: usize, scrolled: f32, cx: &mut Context<Self>) {
        let tab = Page::ALL[tab.min(Page::ALL.len() - 1)];
        self.open_page(tab, cx);
        self.body_scroll.entry(tab).or_default().set_offset(point(px(0.), px(-scrolled)));
    }

    /// The colour picker of `role` ("accent" or a `themes::ROLES` key),
    /// made with `value` the first time.
    fn picker(&mut self, role: &'static str, value: Hsla, window: &mut Window, cx: &mut Context<Self>) -> Entity<ColorPickerState> {
        if let Some((state, _)) = self.pickers.get(role) {
            return state.clone();
        }
        let state = cx.new(|cx| ColorPickerState::new(window, cx).default_value(value));
        let sub = cx.subscribe_in(&state, window, move |_, _, ev: &ColorPickerEvent, window, cx| {
            let ColorPickerEvent::Change(Some(c)) = ev else { return };
            let mut a = cx.try_global::<Appearance>().cloned().unwrap_or_default();
            let hex = crate::themes::hex(*c);
            if role == "glass" {
                set_glass_tint(&mut a, cx.theme().mode.is_dark(), hex);
            } else if role == "accent" {
                a.accent = Some(hex);
            } else {
                let mode = if cx.theme().mode.is_dark() { "dark" } else { "light" };
                a.colors.insert(format!("{mode}.{role}"), hex);
            }
            apply_appearance(a, Some(window), cx);
        });
        self.pickers.insert(role, (state.clone(), sub));
        state
    }

    /// Makes the font pickers on first use; the installed families are read once.
    fn ensure_fonts(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        use gpui_kit::component::select::{SearchableVec, SelectEvent, SelectState};
        if self.fonts.is_some() {
            return;
        }
        let current = cx.try_global::<Appearance>().cloned().unwrap_or_default();
        let mut items = vec![FontItem { name: None, label: tr("Как в теме").into() }];
        items.extend(cx.text_system().all_font_names().into_iter().filter(|n| !n.is_empty()).map(|n| FontItem {
            name: Some(n.clone().into()),
            label: n.into(),
        }));
        let mut subs = Vec::new();
        let mut make = |own: &Option<String>, mono: bool, window: &mut Window, cx: &mut Context<Self>| {
            let row = own.as_ref().and_then(|f| items.iter().position(|i| i.name.as_deref() == Some(f.as_str()))).unwrap_or(0);
            let list = items.clone();
            let state = cx.new(|cx| {
                SelectState::new(SearchableVec::new(list), Some(gpui_kit::component::IndexPath::default().row(row)), window, cx)
                    .searchable(true)
            });
            subs.push(cx.subscribe_in(&state, window, move |_, _, ev: &SelectEvent<SearchableVec<FontItem>>, window, cx| {
                let SelectEvent::Confirm(v) = ev;
                let name = v.clone().flatten().map(|n| n.to_string());
                let mut a = cx.try_global::<Appearance>().cloned().unwrap_or_default();
                if mono {
                    a.mono_font = name;
                } else {
                    a.ui_font = name;
                }
                apply_appearance(a, Some(window), cx);
            }));
            state
        };
        let ui = make(&current.ui_font, false, window, cx);
        let mono = make(&current.mono_font, true, window, cx);
        self.fonts = Some(FontPickers { ui, mono, _subs: subs });
    }

    /// Status and buttons for "default file manager".
    fn render_default_fm(&mut self, cx: &mut Context<Self>) -> impl IntoElement {
        let muted = cx.theme().muted_foreground;
        let status = match self.default_fm {
            None => tr("проверяю…"),
            Some(true) => tr("Папки открываются в FolderFox."),
            Some(false) => tr("Папки открываются другой программой."),
        };
        let act = |restore: bool| {
            cx.listener(move |this: &mut Self, _, _, cx| {
                this.default_note = Some(tr("подождите…").into());
                cx.notify();
                cx.spawn(async move |this, cx| {
                    let (result, is) = cx
                        .background_spawn(async move {
                            let r = if restore { crate::defaultfm::restore() } else { crate::defaultfm::set() };
                            (r, crate::defaultfm::is_default())
                        })
                        .await;
                    let _ = this.update(cx, |this, cx| {
                        this.default_fm = Some(is);
                        this.default_note = Some(match result {
                            Ok(()) if restore => tr("Прежняя программа возвращена.").into(),
                            Ok(()) => tr("Готово: папки будут открываться в FolderFox.").into(),
                            Err(e) => trf("Не получилось: {}", &[&crate::i18n::say(&e)]).into(),
                        });
                        cx.notify();
                    });
                })
                .detach();
            })
        };
        v_flex()
            .gap_1()
            .child(
                h_flex()
                    .gap_2()
                    .child(div().text_xs().text_color(muted).child(status))
                    .child(
                        Button::new("default-fm-set")
                            .small()
                            .label(tr("Сделать по умолчанию"))
                            .disabled(self.default_fm == Some(true))
                            .on_click(act(false)),
                    )
                    .child(Button::new("default-fm-restore").small().label(tr("Вернуть как было")).on_click(act(true))),
            )
            .children(self.default_note.clone().map(|n| div().text_xs().text_color(muted).child(n)))
            .child(div().text_xs().text_color(muted).child(if cfg!(windows) {
                tr("Только для вашей учётной записи; Win+E по-прежнему открывает Проводник.")
            } else {
                tr("Через xdg-mime (inode/directory); браузеры и другие программы откроют папки в FolderFox.")
            }))
    }
}

#[path = "settings_changed.rs"]
mod changed;
#[path = "settings_search.rs"]
mod search;
#[path = "settings_design.rs"]
mod studio;
#[path = "settings_appearance.rs"]
mod appearance;
#[path = "settings_catalogs.rs"]
mod catalogs;
#[path = "settings_system.rs"]
mod system;
#[path = "settings_index.rs"]
mod indexing;

use changed::*;
use search::*;
use studio::*;

#[cfg(test)]
#[path = "settings_tests.rs"]
mod tests;
