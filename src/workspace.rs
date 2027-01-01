//! Main window: tabs, toolbar with the address bar, sidebar and status bar.

use crate::ui::{ButtonA11y as _, CenteredDialog as _, ResizableSpec};
use crate::i18n::{tr, trf};
use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::path::PathBuf;

use futures::StreamExt as _;
use gpui_kit::assets::IconName as Lucide;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::menu::{PopupMenu, PopupMenuItem};
use gpui_kit::component::input::{Input, InputEvent, InputState};
use std::rc::Rc;
use std::cell::Cell;
use gpui_kit::component::TitleBar;
use gpui_kit::component::{
    ActiveTheme as _, Disableable as _, Icon, IconName, Selectable as _, Sizable as _, WindowExt as _,
    h_flex,
    v_flex,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use crate::fs;
use crate::icons::{self, IconCache, IconKey};
use crate::ops;
use crate::pane::{self, DraggedFiles, FilePane, PaneEvent};
use crate::keymap;
use crate::preview::Preview;
use crate::settings::SettingsView;
use crate::session::{self, NamedWorkspace, Session, SessionLayout, SessionTab};
use crate::tree::FolderTree;

#[path = "workspace_split.rs"]
mod split;
use split::{PaneId, SplitLayout, TabPanes};

#[path = "workspace_statusbar.rs"]
mod statusbar;

#[path = "workspace_commandbar.rs"]
mod commandbar;

#[path = "workspace_tabs.rs"]
mod tabs;

use tabs::{DraggedTab, TabDropEdge, TabMenu, TabStripLayout};
#[cfg(test)]
use tabs::{tab_custom_title, tab_drop_edge, tab_strip_layout};

gpui_kit::actions!(
    folderfox,
    [
        NewTab,
        OpenInNewTab,
        CloseTab,
        ReopenTab,
        SearchTabs,
        PinTab,
        RenameTab,
        CloseDuplicateTabs,
        SplitHorizontal,
        SplitVertical,
        CloseSplitPane,
        NextTab,
        PrevTab,
        FocusAddress,
        GoToClipboardPath,
        FocusNextRegion,
        FocusPrevRegion,
        FocusFilter,
        ToggleDual,
        SwapPanes,
        SyncOtherPane,
        OpenInOtherPane,
        SwitchSide,
        SwitchSidePrev,
        AddressComplete,
        AddressCompletePrev,
        QuickJumpToggleMode,
        QuickJumpClosePeek,
        CopyOrRefresh,
        MoveToOther,
        ExtractToOtherPane,
        CompressToOtherPane,
        TogglePreview,
        FocusSearch,
        OpenSettings,
        PinFolder,
        ToggleFilters,
        ToggleFocusMode,
        ToggleRail,
        OpenQuickCompare,
        CompareFiles,
        OpenSmartCollections,
        OpenCustomActions,
        OpenTimeMachine,
        ZoomIn,
        ZoomOut,
        ZoomReset,
        QuickJumpOpen,
        OpenSemanticSearch,
        OpenTerminal,
        ToggleFolderSizes,
        ComparePanes,
        FindDuplicates,
        Undo,
        Redo,
        TypePath,
        OpenPalette,
        CreateTestData,
        OpenDesignGallery,
        MoveTabToNewWindow,
        NewWindow,
        OpenDiskUsage,
        OpenDownloads,
        OpenShelf,
        OpenWorkspaces,
        ToggleHopMode,
        OpenOrganizer,
        OpenPropChooser,
        OpenGitPanel,
        OpenRecycleBin,
        OpenCloudManager,
        OpenLocalSend,
        ResetUiLayout,
    ]
);

const CONTEXT: &str = "Workspace";

/// A draggable divider between parts of the window.
#[derive(Clone, Copy, PartialEq)]
enum Splitter {
    Sidebar,
    Preview,
    /// Above the preview when it sits under the panes.
    PreviewBottom,
    Dual,
}

const SPLITTER_W: f32 = 5.;
const SIDEBAR_W: f32 = 210.;
/// Narrower than this the place names and the Places/Tree switch get cut.
const SIDEBAR_MIN_W: f32 = 170.;
const PREVIEW_W: f32 = 320.;
const PREVIEW_H: f32 = 280.;
/// Height of the vertical tab list in the sidebar (design px).
const VERTICAL_TABS_H: f32 = 220.;
const VERTICAL_TABS_MIN_H: f32 = 80.;
const VERTICAL_TABS_MAX_H: f32 = 520.;
/// Width a file list wants before the sidebar folds and the preview moves.
const PANE_MIN_W: f32 = 240.;
/// Height the lists keep above a preview under them: side header, column
/// header and three rows (design px).
const LISTS_MIN_H: f32 = 26. + 28. + 3. * 28.;

#[derive(Clone, Copy, Debug)]
struct ChromeLayout {
    vertical_tabs: bool,
    sidebar: bool,
    tabs_rail_alone: bool,
    preview_visible: bool,
    effective_rail: bool,
    preview_down: bool,
}

fn splitter_thickness(design: &crate::design::resolve::ResolvedDesign) -> f32 {
    if design.islands_gap > 0.0 {
        design.islands_gap.max(SPLITTER_W)
    } else {
        SPLITTER_W
    }
}

/// Start a drag from the painted dimensions, even if a saved value was constrained.
fn visible_split(saved: f32, width: f32, splitter_w: f32) -> f32 {
    if width <= 0. {
        return saved;
    }
    let usable = (width - splitter_w).max(0.);
    let min = PANE_MIN_W.min(usable / 2.);
    saved.clamp(min / width, (usable - min) / width)
}

fn visible_bottom_height(saved: f32, body: f32, per_pane: bool, splitter_w: f32) -> f32 {
    let reserve = LISTS_MIN_H + if per_pane { 30. } else { 0. };
    if body > 0. { saved.min((body - reserve - splitter_w).max(0.)) } else { saved }
}

/// Floating-island chrome for a workspace panel. A zero gap keeps the flush
/// layout untouched; a positive gap rounds and clips each panel and draws its
/// outline according to the resolved border style.
fn island_panel(
    d: Div,
    design: &crate::design::resolve::ResolvedDesign,
    border: Hsla,
    has_border: bool,
) -> Div {
    if design.islands_gap > 0.0 {
        d.rounded(px(design.radius))
            .overflow_hidden()
            .when(has_border, |d| d.border_1().border_color(border))
    } else {
        d
    }
}

struct Place {
    label: SharedString,
    path: PathBuf,
    icon: Lucide,
}

/// One tab to open: a folder, or all panes of a split tab.
#[derive(Clone, Debug, Default)]
pub struct TabSpec {
    /// The folder; the first pane's when there is a `layout`.
    pub left: PathBuf,
    /// The panes of a copied, moved or closed tab.
    pub layout: Option<SessionLayout>,
    /// File to put the cursor on once the folder is listed.
    pub select: Option<String>,
    pub pinned: bool,
    pub custom_title: Option<String>,
}

impl TabSpec {
    fn folder(path: PathBuf) -> Self {
        Self { left: path, ..Self::default() }
    }

    /// The tab as it is now, for another window or to open it again.
    fn of_tab(tab: &TabPanes, cx: &App) -> Self {
        Self {
            left: tab.layout.first().read(cx).path.clone(),
            layout: Some(tab.saved_layout(cx)),
            custom_title: tab.custom_title.clone(),
            ..Self::default()
        }
    }
}

/// The sidebar drive context menu and where it is anchored.
struct DriveMenu {
    menu: Entity<PopupMenu>,
    pos: Point<Pixels>,
    _sub: Subscription,
}

/// Main windows of this process, the most recently active last.
#[derive(Default)]
struct Mains(Vec<(AnyWindowHandle, WeakEntity<Workspace>)>);

impl Global for Mains {}

impl Mains {
    fn register(handle: AnyWindowHandle, ws: WeakEntity<Workspace>, cx: &mut App) {
        cx.default_global::<Mains>().0.push((handle, ws));
    }

    fn touch(id: EntityId, cx: &mut App) {
        let list = &mut cx.default_global::<Mains>().0;
        if let Some(i) = list.iter().position(|(_, w)| w.entity_id() == id) {
            let item = list.remove(i);
            list.push(item);
        }
    }

    /// The window used last that is still open.
    fn latest(cx: &mut App) -> Option<(AnyWindowHandle, WeakEntity<Workspace>)> {
        let list = &mut cx.default_global::<Mains>().0;
        list.retain(|(_, w)| w.upgrade().is_some());
        list.last().cloned()
    }
}

const RECENT_CLOSED_MAX: usize = 20;
/// The window showing the conflict question (one at a time for all windows).
static ASKING_CONFLICT: std::sync::Mutex<Option<WindowId>> = std::sync::Mutex::new(None);

pub struct Workspace {
    /// The window that restores and saves the session (the first one).
    /// Windows opened later, and the file-chooser, neither restore nor save it.
    owner: bool,
    /// Tab being dragged, set while the drag moves.
    tab_drag: Option<usize>,
    /// Active tab before the current tab press activated the pressed tab.
    tab_press_prev_active: Option<usize>,
    tab_menu: Option<TabMenu>,
    history_menu: Option<HistoryMenu>,
    drive_menu: Option<DriveMenu>,
    /// Breadcrumb sibling/ancestor folder picker popup.
    crumb_menu: Option<(Entity<CrumbMenu>, Point<Pixels>)>,
    tabs: Vec<TabPanes>,
    /// Horizontal scroll offset of the main tab strip.
    tabs_scroll: ScrollHandle,
    /// Horizontal scroll offset of the address-bar breadcrumbs.
    crumbs_scroll: ScrollHandle,
    /// Path the breadcrumb scroll was last reset for.
    crumbs_path: Option<PathBuf>,
    /// Reveal the current tab on a switch or resize, without fighting the wheel.
    tab_position: Cell<Option<(usize, usize, TabStripLayout)>>,
    closed_tabs: Vec<TabSpec>,
    /// Tabs shown before the last named-workspace switch (in-memory only).
    previous_workspace_snapshot: Option<crate::session::WorkspaceSnapshot>,
    /// Name of the named workspace applied last, for snapshot labels.
    current_workspace_name: Option<String>,
    active: usize,
    /// Cached background counts for tab / breadcrumb hover cards.
    hover_summaries: HashMap<PathBuf, FolderSummaryState>,
    address: Entity<InputState>,
    address_editing: bool,
    addr_submit_gen: u64,
    address_history: InputHistory,
    /// Whole-disk search through Everything.
    search: Entity<InputState>,
    search_history: InputHistory,
    places: Vec<Place>,
    drives: Vec<fs::DriveInfo>,
    /// Plugged-in removable devices that are not mounted (Linux).
    idle_drives: Vec<fs::DriveInfo>,
    /// Windows Cloud Files sync roots (OneDrive, Google Drive, Nextcloud Desktop, Dropbox...).
    sync_roots: Vec<(String, PathBuf)>,
    /// WSL distribution names (Windows).
    wsl: Vec<String>,
    preview: Option<Entity<Preview>>,
    status_bar: Entity<statusbar::StatusBarView>,
    command_bar: Entity<commandbar::CommandBarView>,
    /// Lock-free job list snapshot refreshed by `watch_jobs()` so `render()` never locks `ops::JOBS`.
    jobs_snapshot: Vec<std::sync::Arc<ops::Job>>,
    /// Ultrawide window, and the two settings about it, as last applied.
    wide: (bool, bool, bool),
    /// The preview was opened by `sync_wide`.
    wide_preview_open: bool,
    /// The user closed the preview on an ultrawide window.
    wide_preview_off: bool,
    /// The window material this window was last set to (`glass::sync`).
    glass_seen: Option<(bool, WindowBackgroundAppearance)>,
    /// The filter and grouping bar under the toolbar.
    show_filters: bool,
    /// Focus Mode (`FEN-021.1`): temporarily hides chrome (sidebar, command bar, status bar, preview)
    /// without mutating saved user UI preferences; active transfer/error cards remain visible.
    focus_mode: bool,
    /// Collapsed Rail mode (`FEN-021.1`): narrows the sidebar to a 44px icon rail.
    rail_collapsed: bool,
    /// Hover sidebar: the full panel slid out over the files, and which of
    /// the strip / the slid-out panel the pointer is over.
    sidebar_peek: bool,
    peek_over: [bool; 2],
    _peek_task: Option<Task<()>>,
    /// Whole-UI scale (Ctrl+= / Ctrl+-).
    ui_scale: f32,
    /// The disk search field brought up by Ctrl+E while it is hidden.
    search_open: bool,
    /// View size of the active pane, bottom right.
    /// Pinned folders in the sidebar.
    pins: Vec<PathBuf>,
    /// Folders visited, newest first (Ctrl+P).
    recent: Vec<PathBuf>,
    /// Network shares (\\server\share) visited by path, newest first.
    recent_net: Vec<PathBuf>,
    sidebar_w: f32,
    preview_w: f32,
    /// Left pane share a new pair of panes starts with. The share shown is the
    /// one in the split tree of the tab; dragging the divider sets both.
    split: f32,
    /// Divider being dragged: which, mouse position at start, value at start.
    dragging: Option<(Splitter, f32, f32)>,
    /// The folder the search field's hint names ("Search in …").
    search_scope: (PathBuf, crate::everything::Engine, crate::workspace_tools::SearchMode),
    /// Active search mode selected via the search-mode chips or typed prefix.
    search_mode: crate::workspace_tools::SearchMode,
    /// True when `search_mode` was inferred automatically from a typed prefix
    /// (so clearing the search field resets it back to `Auto`).
    search_mode_from_prefix: bool,
    /// Where the two panes (with their splitter) were last painted: the dual
    /// splitter follows the pointer within it, whatever sits left or right.
    center_box: Rc<Cell<Bounds<Pixels>>>,
    /// The row under the toolbars (lists, sidebar, preview) as last painted:
    /// a preview under the lists takes only what leaves them a few rows.
    body_box: Rc<Cell<Bounds<Pixels>>>,
    /// The preview sits under the panes instead of on the right.
    preview_bottom: bool,
    preview_h: f32,
    /// Height of the vertical tabs section in the sidebar, and the drag that
    /// resizes it: pointer y and height at the start (design px).
    vertical_tabs_h: f32,
    vertical_tabs_drag: Option<(f32, f32)>,
    last_bounds: Option<[f32; 4]>,
    last_maximized: bool,
    /// Folders completing what is typed in the address bar, and the
    /// highlighted one.
    suggest: Vec<PathBuf>,
    suggest_ix: Option<usize>,
    _suggest_task: Option<Task<()>>,
    /// Focus handle on the root container: never holds focus directly; any
    /// click on empty chrome bounces focus back to the active pane so list
    /// shortcuts stay alive.
    root_focus: FocusHandle,
    /// Focus handle for keyboard region cycling (`Ctrl+F6` / `Ctrl+Shift+F6`).
    sidebar_focus: FocusHandle,
    /// Focus handle held while Hop mode (`Alt+J`) is active so `FilePane`
    /// keybindings (`Escape`, `Backspace`) do not hijack Hop keys.
    hop_focus: FocusHandle,
    /// The sidebar shows the folder tree instead of quick access.
    sidebar_tree: bool,
    tree: FolderTree,
    /// Dual mode with tabs of its own on each side: the tabs of each side
    /// and the open one. `tabs` then holds one tab with the open pair.
    per_pane: bool,
    side_tabs: [Vec<Entity<FilePane>>; 2],
    side_active: [usize; 2],
    /// Full-window settings view when open (replaces the file area below the title bar).
    settings_view: Option<Entity<SettingsView>>,
    /// Full-window embedded heavy tool (Dupes, File Compare, Organizer).
    tool_view: Option<crate::workspace_tools::EmbeddedTool>,
    /// Spring-loaded tab / breadcrumb / sidebar / tree hover target (~600 ms during drag).
    spring_tab: Option<usize>,
    /// Visual insertion marker during horizontal tab drag: `(target_ix, after)`.
    tab_drop_indicator: Option<(usize, bool)>,
    /// Edge under a dragged tab over the main panes, for the split preview.
    tab_split_drop: Option<TabDropEdge>,
    spring_crumb: Option<PathBuf>,
    spring_side: Option<PathBuf>,
    spring_tree: Option<PathBuf>,
    _spring_task: Option<Task<()>>,
    /// Active Hop mode (Alt+J): hint codes over tabs, crumbs, pins and rows.
    hop: Option<HopState>,
    /// Explicit F5/F6 destination pane when 3+ panes are open (pinned by click).
    pinned_transfer_target: Option<EntityId>,
    /// Subscriptions of every pane, dropped with the pane.
    pane_subs: HashMap<EntityId, Vec<Subscription>>,
    _save_task: Option<Task<()>>,
    _jobs_task: Option<Task<()>>,
    /// Dev builds: redraws the performance badge once a second.
    _perf_task: Option<Task<()>>,
    _subs: Vec<Subscription>,
}

/// Measuring aid: FOLDERFOX_NO_VIEW_CACHE=1 draws child views uncached.
fn no_view_cache() -> bool {
    static OFF: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *OFF.get_or_init(|| std::env::var_os("FOLDERFOX_NO_VIEW_CACHE").is_some())
}

/// A child view whose last layout and paint are reused while it is not notified.
fn cached_view<V: Render>(view: Entity<V>) -> AnyElement {
    if no_view_cache() {
        return view.into_any_element();
    }
    view.cached(StyleRefinement::default().size_full()).into_any_element()
}

fn search_hint(cx: &App) -> String {
    let key = keymap::shortcut("FocusSearch", cx);
    let engine = match crate::settings::General::get(cx).search_engine() {
        crate::everything::Engine::Index | crate::everything::Engine::FolderFox => tr("Поиск по индексу"),
        crate::everything::Engine::Fzf => tr("Поиск fzf"),
        crate::everything::Engine::Builtin => tr("Поиск по диску"),
        crate::everything::Engine::Auto => {
            if cfg!(windows) {
                tr("Поиск Everything")
            } else {
                tr("Поиск по диску (locate)")
            }
        }
    };
    if key.is_empty() {
        engine.to_string()
    } else {
        format!("{engine}  {key}")
    }
}

fn breadcrumbs(path: &Path) -> Vec<(String, PathBuf)> {
    use crate::location::Location;
    match Location::parse(path) {
        Location::Home => return vec![(tr("Главная").to_string(), path.to_path_buf())],
        Location::Cloud { .. } => return crate::cloud_vfs::crumbs(path),
        Location::DiskUsage(target) => {
            let mut parts = vec![(tr("Анализ диска").to_string(), PathBuf::from(crate::disk_usage::URI))];
            if let Some(dir) = target {
                parts.extend(breadcrumbs(&dir).into_iter().map(|(name, p)| (name, crate::disk_usage::page_of_root(&p))));
            }
            return parts;
        }
        Location::Trash | Location::Recent | Location::Downloads | Location::Git(_) | Location::Gvfs { .. } | Location::Shell(_) => {
            return vec![(fs::display_name(path), path.to_path_buf())];
        }
        Location::Local(_) | Location::ArchiveEntry { .. } => {}
    }
    let mut parts: Vec<(String, PathBuf)> = Vec::new();
    let mut cur = PathBuf::new();
    for comp in path.components() {
        use std::path::Component;
        match comp {
            Component::Prefix(p) => {
                cur.push(comp.as_os_str());
                parts.push((p.as_os_str().to_string_lossy().into_owned(), cur.clone()));
            }
            Component::RootDir => {
                cur.push(comp.as_os_str());
                if let Some(last) = parts.last_mut() {
                    last.0.push(std::path::MAIN_SEPARATOR);
                    last.1 = cur.clone();
                } else {
                    parts.push(("/".to_string(), cur.clone()));
                }
            }
            Component::Normal(s) => {
                cur.push(s);
                parts.push((fs::shown_name(&cur), cur.clone()));
            }
            Component::CurDir | Component::ParentDir => {
                cur.push(comp.as_os_str());
            }
        }
    }
    if parts.is_empty() {
        parts.push((path.display().to_string(), path.to_path_buf()));
    }
    parts
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct FolderSummary {
    folders: usize,
    files: usize,
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum FolderSummaryState {
    Loading,
    Ready(FolderSummary),
    Unavailable,
}

/// Counts the direct children of a folder off the UI thread for the hover
/// cards on background tabs and parent breadcrumb segments.
fn measure_folder_summary(path: &Path) -> Option<FolderSummary> {
    if !crate::location::Location::parse(path).is_on_disk() {
        return None;
    }
    let read = std::fs::read_dir(path).ok()?;
    let mut folders = 0usize;
    let mut files = 0usize;
    for entry in read.flatten() {
        if entry.file_type().is_ok_and(|kind| kind.is_dir()) {
            folders += 1;
        } else {
            files += 1;
        }
    }
    Some(FolderSummary { folders, files })
}

fn hover_card_view(
    path: PathBuf,
    title: String,
    summary: Option<FolderSummaryState>,
    window: &mut Window,
    cx: &mut App,
) -> AnyView {
    let path_text: SharedString = path.to_string_lossy().into_owned().into();
    let title_text: SharedString = title.into();
    gpui_kit::component::tooltip::Tooltip::element(move |_window, cx| {
        let muted = cx.theme().muted_foreground;
        let summary_line: Option<String> = match &summary {
            Some(FolderSummaryState::Loading) => Some(tr("считается…").to_string()),
            Some(FolderSummaryState::Ready(stats)) => {
                let total = stats.files + stats.folders;
                Some(trf(
                    "Объектов: {} (файлов {}, папок {})",
                    &[&total, &stats.files, &stats.folders],
                ))
            }
            Some(FolderSummaryState::Unavailable) | None => None,
        };
        v_flex()
            .gap_0p5()
            .min_w(crate::ui::s(150.))
            .max_w(crate::ui::s(360.))
            .child(div().font_weight(FontWeight::MEDIUM).truncate().child(title_text.clone()))
            .child(div().text_xs().text_color(muted).truncate().child(path_text.clone()))
            .when_some(summary_line, |d, line| {
                d.child(div().text_xs().text_color(muted).child(line))
            })
    })
    .build(window, cx)
}

impl Workspace {
    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        Self::build(None, window, cx)
    }

    /// `initial`: tabs of a secondary window (None = the main window, which
    /// restores the session).
    fn build(initial: Option<Vec<TabSpec>>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        crate::cloud_vfs::set_plugin_prefs(crate::settings::General::get(cx).plugins.clone());
        // Only the first window of a normal run owns the session. A run with
        // a command line does not, unless it is the primary instance (then
        // the folders are extra tabs on top of the restored session).
        let owner = initial.is_none()
            && (!crate::instance::has_start_args() || crate::instance::is_primary());
        let address = cx.new(|cx| InputState::new(window, cx).placeholder(tr("Путь")));
        let search = cx.new(|cx| InputState::new(window, cx).placeholder(tr("Поиск")));
        let root_focus = cx.focus_handle().tab_stop(false);
        let win_id = window.window_handle().window_id().as_u64();
        let subs = vec![
            cx.on_focus(&root_focus, window, |this, window, cx| {
                if this.settings_view.is_none()
                    && this.tool_view.is_none()
                    && this.hop.is_none()
                    && !this.address_editing
                    && !window.has_active_dialog(cx)
                {
                    this.focus_active(window, cx);
                }
            }),
            // Re-render Workspace (including TitleBar/tabs) immediately on live
            // Dark <-> Light or palette switches without requiring a restart.
            cx.observe_global::<crate::settings::Appearance>(|_, cx| cx.notify()),
            {
                let mut scoped = 0;
                cx.observe_global::<gpui_kit::component::Theme>(move |_, cx| {
                    if !crate::design::fluent_ui::scoped_change(&mut scoped) {
                        cx.notify()
                    }
                })
            },
            // The scale set in the settings is saved with the session.
            cx.observe_global::<ScaleMode>(|this, cx| {
                this.ui_scale = scale_mode(cx).effective();
                this.schedule_save(cx);
            }),
            // Auto UI scale follows the display the window is on.
            cx.observe_window_display(window, |this, window, cx| {
                crate::ui::set_dpi(window.scale_factor());
                this.sync_auto_scale(window, cx);
            }),
            cx.observe_window_bounds(window, |this, window, cx| {
                crate::ui::set_dpi(window.scale_factor());
                this.sync_auto_scale(window, cx);
                this.sync_wide(window, cx);
                this.record_window_bounds(window, cx);
            }),
            // WinUI presets follow the system accent: ask again when the
            // window gets the focus back (the colour is changed elsewhere).
            cx.observe_window_activation(window, |_, window, cx| {
                if !window.is_window_active() || !crate::ui::fluent() {
                    return;
                }
                cx.spawn_in(window, async move |_, cx| {
                    if cx.background_spawn(async { crate::sysaccent::refresh() }).await {
                        let _ = cx.update(|window, cx| {
                            let a = cx.try_global::<crate::settings::Appearance>().cloned().unwrap_or_default();
                            crate::settings::show_appearance(a, Some(window), cx);
                        });
                    }
                })
                .detach();
            }),
            // "As in the system": follow the OS switching light/dark at once,
            // with the palette and own colours of the new mode.
            cx.observe_window_appearance(window, |_, window, cx| {
                let a = cx.try_global::<crate::settings::Appearance>().cloned().unwrap_or_default();
                if a.mode.is_empty() || a.mode == "system" {
                    crate::settings::apply_appearance(a, Some(window), cx);
                }
            }),
            // Input hints and sidebar places follow the interface language & engine.
            cx.observe_global_in::<crate::settings::General>(window, |this, window, cx| {
                crate::cloud_vfs::set_plugin_prefs(crate::settings::General::get(cx).plugins.clone());
                this.address.update(cx, |a, cx| a.set_placeholder(tr("Путь"), window, cx));
                this.search_scope = (
                    PathBuf::new(),
                    crate::everything::Engine::Auto,
                    crate::workspace_tools::SearchMode::Auto,
                );
                this.sync_search_placeholder(window, cx);
                this.places = places();
                this.sync_wide(window, cx);
                cx.notify();
            }),
            cx.subscribe_in(&address, window, Self::on_address_event),
            cx.subscribe_in(&search, window, |this, input, ev: &InputEvent, window, cx| {
                if let InputEvent::PressEnter { .. } = ev {
                    let raw = input.read(cx).value().to_string();
                    if this.search_mode == crate::workspace_tools::SearchMode::Semantic
                        && crate::plugins::search_plugin_id().is_some()
                    {
                        let body = crate::workspace_tools::strip_mode_prefix(&raw).trim().to_string();
                        this.sync_search_placeholder(window, cx);
                        this.open_semantic_search_with_query((!body.is_empty()).then_some(body), window, cx);
                        return;
                    }
                    // History navigation (`set_value`) does not emit `Change`, so
                    // infer the mode from a typed/recalled prefix when in `Auto`
                    // or when the mode was previously auto-inferred from a prefix.
                    let effective = if this.search_mode == crate::workspace_tools::SearchMode::Auto
                        || this.search_mode_from_prefix
                    {
                        let detected = crate::workspace_tools::detect_search_mode(&raw);
                        if this.search_mode_from_prefix && detected != this.search_mode {
                            this.search_mode = detected;
                            if detected == crate::workspace_tools::SearchMode::Auto {
                                this.search_mode_from_prefix = false;
                            }
                            cx.notify();
                        }
                        detected
                    } else {
                        this.search_mode
                    };
                    let query = crate::workspace_tools::apply_search_mode(effective, &raw);
                    if !query.trim().is_empty() {
                        this.search_history.push(&query);
                    }
                    let force_name = effective == crate::workspace_tools::SearchMode::Name;
                    let pane = this.pane().clone();
                    pane.update(cx, |pane, cx| {
                        if force_name {
                            pane.clear_content_search_flag();
                        }
                        pane.search(query, window, cx);
                    });
                }
                // Emptied (the × button): back from the results to the folder.
                if let InputEvent::Change = ev {
                    this.search_history.reset();
                    let val = input.read(cx).value().to_string();
                    if val.is_empty() {
                        if this.search_mode_from_prefix {
                            this.search_mode = crate::workspace_tools::SearchMode::Auto;
                            this.search_mode_from_prefix = false;
                            cx.notify();
                        }
                        this.pane().clone().update(cx, |pane, cx| pane.leave_search(cx));
                    } else {
                        let detected = crate::workspace_tools::detect_search_mode(&val);
                        if detected != crate::workspace_tools::SearchMode::Auto && this.search_mode != detected {
                            this.search_mode = detected;
                            this.search_mode_from_prefix = true;
                            cx.notify();
                        } else if detected == crate::workspace_tools::SearchMode::Auto
                            && this.search_mode_from_prefix
                        {
                            this.search_mode = crate::workspace_tools::SearchMode::Auto;
                            this.search_mode_from_prefix = false;
                            cx.notify();
                        }
                    }
                }
                // A field brought up by Ctrl+E hides again once left empty.
                if let InputEvent::Blur = ev {
                    this.search_history.reset();
                    if this.search_open
                        && input.read(cx).value().is_empty()
                    {
                        this.search_open = false;
                        cx.notify();
                    }
                }
                this.sync_search_placeholder(window, cx);
            }),
            // Sidebar icons arrive asynchronously.
            cx.observe(&IconCache::global(cx), |_, _, cx| cx.notify()),
            // The debounced save may not have run yet.
            cx.on_app_quit(|this, cx| {
                let state = this.owner.then(|| this.session(cx));
                async move {
                    if let Some(state) = state {
                        let _ = session::save(&state);
                    }
                }
            }),
            // The newest window is the target of folders from other launches.
            // Also clear any stale in-window drag when focus leaves the window
            // (e.g. double-clicking a file launches an external app before MouseUp).
            cx.observe_window_activation(window, |this, window, cx| {
                if window.is_window_active() {
                    crate::ui::set_dpi(window.scale_factor());
                    crate::ui::set_active_window(window.window_handle().window_id().as_u64());
                    Mains::touch(cx.entity_id(), cx);
                } else {
                    if this.tab_drag.take().is_some() {
                        cx.notify();
                    }
                    this.tab_press_prev_active = None;
                    this.tab_split_drop = None;
                    this.tab_drop_indicator = None;
                    if cx.has_active_drag() {
                        cx.stop_active_drag(window);
                    }
                }
            }),
            // The owner closing while other windows live: save its state and
            // hand ownership to another surviving main window.
            cx.on_release(move |this, cx| {
                if let Some(tool) = this.tool_view.take() {
                    tool.cleanup(cx);
                }
                crate::history::release_window(win_id);
                if this.owner {
                    let state = this.session(cx);
                    let _ = session::save(&state);
                    cx.defer(|cx| {
                        if let Some((_, next)) = Mains::latest(cx) {
                            let _ = next.update(cx, |ws, cx| {
                                ws.owner = true;
                                ws.schedule_save(cx);
                            });
                        }
                    });
                }
            }),
        ];

        let ws_entity = cx.entity();
        let status_bar = cx.new(|cx| statusbar::StatusBarView::new(ws_entity.clone(), cx));
        let command_bar = cx.new(|cx| commandbar::CommandBarView::new(ws_entity, cx));
        let mut this = Self {
            owner,
            tab_drag: None,
            tab_press_prev_active: None,
            tab_menu: None,
            history_menu: None,
            drive_menu: None,
            crumb_menu: None,
            tabs: Vec::new(),
            tabs_scroll: ScrollHandle::new(),
            crumbs_scroll: ScrollHandle::new(),
            crumbs_path: None,
            tab_position: Cell::new(None),
            closed_tabs: Vec::new(),
            previous_workspace_snapshot: None,
            current_workspace_name: None,
            active: 0,
            hover_summaries: HashMap::new(),
            address,
            address_editing: false,
            addr_submit_gen: 0,
            address_history: InputHistory::default(),
            root_focus,
            sidebar_focus: cx.focus_handle(),
            hop_focus: cx.focus_handle().tab_stop(false),
            search,
            search_history: InputHistory::default(),
            places: places(),
            drives: fs::drives()
                .into_iter()
                .map(|path| fs::DriveInfo { kind: fs::DriveKind::Fixed, path, label: String::new(), space: None, device: None, disk: None, mounted: true })
                .collect(),
            idle_drives: Vec::new(),
            sync_roots: Vec::new(),
            wsl: Vec::new(),
            preview: None,
            show_filters: false,
            focus_mode: false,
            rail_collapsed: false,
            sidebar_peek: false,
            peek_over: [false; 2],
            _peek_task: None,
            ui_scale: 1.0,
            search_open: false,
            pins: Vec::new(),
            recent: Vec::new(),
            recent_net: Vec::new(),
            sidebar_w: SIDEBAR_W,
            preview_w: PREVIEW_W,
            status_bar,
            command_bar,
            jobs_snapshot: Vec::new(),
            split: 0.5,
            dragging: None,
            search_scope: (
                PathBuf::new(),
                crate::everything::Engine::Auto,
                crate::workspace_tools::SearchMode::Auto,
            ),
            search_mode: crate::workspace_tools::SearchMode::Auto,
            search_mode_from_prefix: false,
            center_box: Rc::default(),
            body_box: Rc::default(),
            preview_bottom: false,
            wide: (false, false, false),
            wide_preview_open: false,
            wide_preview_off: false,
            glass_seen: None,
            preview_h: PREVIEW_H,
            vertical_tabs_h: VERTICAL_TABS_H,
            vertical_tabs_drag: None,
            last_bounds: None,
            last_maximized: false,
            suggest: Vec::new(),
            suggest_ix: None,
            _suggest_task: None,
            sidebar_tree: false,
            tree: FolderTree::default(),
            per_pane: false,
            side_tabs: [Vec::new(), Vec::new()],
            side_active: [0, 0],
            settings_view: None,
            tool_view: None,
            spring_tab: None,
            tab_drop_indicator: None,
            tab_split_drop: None,
            spring_crumb: None,
            spring_side: None,
            spring_tree: None,
            _spring_task: None,
            hop: None,
            pinned_transfer_target: None,
            pane_subs: HashMap::new(),
            _save_task: None,
            _jobs_task: None,
            _perf_task: None,
            _subs: subs,
        };
        crate::ui::set_dpi(window.scale_factor());
        if window.is_window_active() {
            crate::ui::set_active_window(window.window_handle().window_id().as_u64());
        }
        this.restore(initial, window, cx);
        this.sync_wide(window, cx);
        this.sync_search_placeholder(window, cx);
        Mains::register(window.window_handle(), cx.weak_entity(), cx);
        this.watch_drives(cx);
        this.watch_jobs(window, cx);
        #[cfg(windows)]
        cx.spawn(async move |this, cx| {
            let roots = cx
                .background_spawn(async move {
                    folderfox_win::syncroots::discover_all()
                        .into_iter()
                        .map(|r| (r.name, r.path))
                        .collect::<Vec<_>>()
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                this.sync_roots = roots;
                cx.notify();
            });
        })
        .detach();
        #[cfg(windows)]
        cx.spawn(async move |this, cx| {
            let names = cx.background_spawn(async move { crate::wsl::distros() }).await;
            let _ = this.update(cx, |this, cx| {
                this.wsl = names;
                cx.notify();
            });
        })
        .detach();
        #[cfg(target_os = "linux")]
        cx.spawn(async move |this, cx| {
            let roots = cx
                .background_spawn(async move { crate::linux_ext::discover_cloud_roots() })
                .await;
            let _ = this.update(cx, |this, cx| {
                this.sync_roots = roots;
                cx.notify();
            });
        })
        .detach();
        #[cfg(not(test))]
        if owner {
            let ws = cx.entity().downgrade();
            window.defer(cx, move |window, cx| {
                let _ = ws.update(cx, |this, cx| this.run_startup_onboarding(window, cx));
            });
        }
        this
    }

    // ---- Hop mode (Alt+J) ---------------------------------------------------

    /// Pins the folder under the cursor, or the current folder; again unpins.
    fn on_pin_folder(&mut self, _: &PinFolder, _: &mut Window, cx: &mut Context<Self>) {
        let pane = self.pane().read(cx);
        let path = match pane.cursor_item() {
            Some((p, e)) if e.is_dir => p,
            _ => pane.path.clone(),
        };
        if self.pins.contains(&path) {
            self.unpin(&path, cx);
        } else {
            self.pin(path, cx);
        }
    }

    fn pin(&mut self, path: PathBuf, cx: &mut Context<Self>) {
        if !self.pins.contains(&path) {
            self.pins.push(path);
            self.schedule_save(cx);
            cx.notify();
        }
    }

    fn unpin(&mut self, path: &PathBuf, cx: &mut Context<Self>) {
        self.pins.retain(|p| p != path);
        self.schedule_save(cx);
        cx.notify();
    }

    /// The status bar slider shows the active pane's view size.
    fn sync_zoom(&mut self, _: &mut Window, cx: &mut Context<Self>) {
        cx.notify();
    }

    /// Manual scale (Ctrl+= / Ctrl+-); `None` goes back to the automatic one.
    fn set_ui_scale(&mut self, scale: Option<f32>, cx: &mut Context<Self>) {
        let mut mode = scale_mode(cx);
        mode.manual = scale.map(|v| ((v * 20.).round() / 20.).clamp(crate::ui::SCALE_MIN, crate::ui::SCALE_MAX));
        set_scale_mode(mode, cx);
        self.ui_scale = mode.effective();
        self.schedule_save(cx);
        cx.refresh_windows();
    }

    /// Recomputes the automatic scale for the display this window is on.
    fn sync_auto_scale(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        // The scale factor is taken by each window when it draws; this one
        // draws again on its new display.
        crate::ui::set_dpi(window.scale_factor());
        cx.notify();
        let mut mode = scale_mode(cx);
        let auto = crate::ui::auto_scale_of(window, cx);
        if (mode.auto - auto).abs() < 0.001 {
            return;
        }
        mode.auto = auto;
        set_scale_mode(mode, cx);
        self.ui_scale = mode.effective();
        cx.refresh_windows();
    }

    /// Keeps \\server\share of a UNC path in the "Сеть" section.
    fn remember_share(&mut self, path: &std::path::Path) {
        let text = path.to_string_lossy();
        let Some(rest) = text.strip_prefix("\\\\") else { return };
        let mut parts = rest.split('\\').filter(|p| !p.is_empty());
        let (Some(server), Some(share)) = (parts.next(), parts.next()) else { return };
        if server == "?" || server == "." {
            return;
        }
        let root = PathBuf::from(format!("\\\\{server}\\{share}"));
        self.recent_net.retain(|p| p != &root);
        self.recent_net.insert(0, root);
        self.recent_net.truncate(10);
    }

    pub(crate) fn on_open_semantic_search(&mut self, _: &OpenSemanticSearch, window: &mut Window, cx: &mut Context<Self>) {
        self.open_semantic_search_with_query(None, window, cx);
    }

    fn open_semantic_search_with_query(
        &mut self,
        initial_query: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let root = self.pane().read(cx).path.clone();
        crate::semantic_ui::open_with_query(root, initial_query, cx.entity().downgrade(), window, cx);
    }

    fn on_quick_jump(&mut self, _: &QuickJumpOpen, window: &mut Window, cx: &mut Context<Self>) {
        let mut items: Vec<PathBuf> = Vec::new();
        let mut push = |p: &PathBuf| {
            if !items.contains(p) {
                items.push(p.clone());
            }
        };
        self.recent.iter().for_each(&mut push);
        self.pins.iter().for_each(&mut push);
        self.places.iter().for_each(|p| push(&p.path));
        self.drives.iter().for_each(|d| push(&d.path));
        let ws = cx.entity().downgrade();
        let root = self.pane().read(cx).path.clone();
        let view = cx.new(|cx| QuickJump::new(items, root, ws, window, cx));
        let input = view.read(cx).input.clone();
        let first = std::cell::Cell::new(true);
        window.open_centered(cx, move |dialog, window, cx| {
            if first.replace(false) {
                input.focus_handle(cx).focus(window, cx);
            }
            dialog.title(tr("Быстрый переход")).w(crate::ui::s(680.)).child(view.clone())
        });
    }

    fn on_palette(&mut self, _: &OpenPalette, window: &mut Window, cx: &mut Context<Self>) {
        let cmd_ctx = self.command_ctx(cx);
        crate::palette::open(cx.entity().downgrade(), Some(cmd_ctx), window, cx);
    }

    fn on_open_terminal(&mut self, _: &OpenTerminal, window: &mut Window, cx: &mut Context<Self>) {
        let dir = {
            let pane = self.pane().read(cx);
            let selected = pane.selected_entries();
            match selected.as_slice() {
                [one] if one.is_dir => pane.entry_path(one),
                _ => match pane.cursor_item() {
                    Some((p, e)) if e.is_dir && selected.is_empty() => p,
                    _ => pane.path.clone(),
                },
            }
        };
        let custom = crate::settings::General::get(cx).terminal;
        cx.spawn_in(window, async move |_, cx| {
            let res: Result<(), Option<String>> = cx
                .background_executor()
                .spawn(async move {
                    let Some(local) = fs::local_folder(&dir) else {
                        return Err(None);
                    };
                    ops::open_terminal(&local, Some(&custom)).map_err(Some)
                })
                .await;
            if let Err(err) = res {
                let _ = cx.update(|window, cx| match err {
                    None => window.push_notification(tr("Терминал открывается только в папках на этом компьютере"), cx),
                    Some(e) => window.push_notification(trf("Терминал: {}", &[&crate::i18n::say(&e)]), cx),
                });
            }
        })
        .detach();
    }

    fn record_window_bounds(&mut self, window: &Window, cx: &mut Context<Self>) {
        if !self.owner {
            return;
        }
        let wb = window.window_bounds();
        let (maximized, rect) = match wb {
            WindowBounds::Maximized(b) => (true, b),
            WindowBounds::Windowed(b) | WindowBounds::Fullscreen(b) => (false, b),
        };
        let arr = [
            f32::from(rect.origin.x),
            f32::from(rect.origin.y),
            f32::from(rect.size.width),
            f32::from(rect.size.height),
        ];
        let valid = arr.iter().all(|v| v.is_finite()) && arr[2] >= 400. && arr[3] >= 300.;
        let next_bounds = valid.then_some(arr).or(self.last_bounds);
        if next_bounds != self.last_bounds || maximized != self.last_maximized {
            self.last_bounds = next_bounds;
            self.last_maximized = maximized;
            self.schedule_save(cx);
        }
    }

    fn on_toggle_preview(&mut self, _: &TogglePreview, window: &mut Window, cx: &mut Context<Self>) {
        self.flip_preview(window, cx);
        // Chosen by hand: `sync_wide` keeps to it.
        self.wide_preview_open = false;
        if self.wide.0 {
            self.wide_preview_off = self.preview.is_none();
        }
    }

    fn flip_preview(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.preview = match self.preview.take() {
            Some(prev) => {
                prev.update(cx, |p, _| p.dispose(window));
                None
            }
            None => Some(cx.new(Preview::new)),
        };
        self.update_preview(cx);
        self.schedule_save(cx);
        cx.notify();
    }

    /// Points the preview at the active pane's cursor entry.
    /// Keeps every pane's `side_active` flag in sync with the active tab's
    /// split layout outside `render`.
    fn sync_side_active(&self, cx: &mut Context<Self>) {
        let Some(tab) = self.tabs.get(self.active) else { return };
        let active_id = tab.layout.active_id();
        let split = tab.layout.is_split();
        for id in tab.layout.ids() {
            if let Some(pane) = tab.layout.get(id) {
                let is_active = !split || id == active_id;
                pane.update(cx, |p, cx| p.set_side_active(is_active, cx));
            }
        }
    }

    fn update_preview(&mut self, cx: &mut Context<Self>) {
        self.sync_side_active(cx);
        let Some(preview) = self.preview.clone() else { return };
        let (item, multi) = {
            let p = self.pane().read(cx);
            let (count, bytes) = p.selection_totals();
            (p.cursor_item(), (count > 1).then_some((count, bytes)))
        };
        preview.update(cx, |preview, cx| {
            preview.set_multi_selection(multi, cx);
            preview.show(item, cx);
        });
    }

}

#[path = "workspace_commands.rs"]
mod commands;
#[path = "workspace_sidebar.rs"]
mod sidebar;
#[path = "workspace_modals.rs"]
mod modals;
#[path = "workspace_address.rs"]
mod address;
#[path = "workspace_onboarding.rs"]
mod onboarding;

use address::{InputHistory, is_full_path_paste, parse_clipboard_path};
use modals::{QuickJump, TabSearchView, WorkspacesModal};
#[allow(unused_imports)]
pub(crate) use onboarding::{
    latest_changelog_section, parse_semver, should_prompt_default_fm, should_show_whats_new,
};

#[path = "workspace_hop.rs"]
mod hop;
#[path = "workspace_session.rs"]
mod sessions;
#[path = "workspace_ops.rs"]
mod file_ops;
#[path = "workspace_panes.rs"]
mod panes;
#[path = "workspace_nav.rs"]
mod nav;
#[path = "workspace_toolbar.rs"]
mod toolbar;
#[path = "workspace_body.rs"]
mod body;
#[path = "workspace_render.rs"]
mod render;
#[path = "workspace_windows.rs"]
mod windowing;
pub use windowing::{
    ScaleMode, api_open, api_run_command, api_state, latest_window, no_windows, open_main_window,
    open_window, scale_mode, serve_api, serve_plugins, serve_requests, set_scale_mode, show_folder,
};
pub(crate) use windowing::present_user_window;
#[cfg(any(windows, target_os = "linux"))]
pub(crate) use windowing::show_existing_window;
use hop::*;
use nav::*;
#[cfg(test)]
use file_ops::*;
use windowing::*;

#[cfg(test)]
use address::{expand_env_vars, is_address_glob_query, is_uri_input};

#[cfg(test)]
#[path = "workspace_tests.rs"]
mod tests_split;

#[cfg(test)]
#[path = "workspace_split_tests.rs"]
mod split_active_tests;

/// Computes the next focus region index for `Ctrl+F6` / `Ctrl+Shift+F6`.
fn cycle_region_index(current: Option<usize>, len: usize, forward: bool) -> Option<usize> {
    if len == 0 {
        return None;
    }
    Some(match current {
        None => {
            if forward {
                0
            } else {
                len - 1
            }
        }
        Some(i) => {
            if forward {
                (i + 1) % len
            } else {
                (i + len - 1) % len
            }
        }
    })
}

/// Lists immediate subdirectories of `dir` off the UI thread for the
/// breadcrumb sibling picker.
fn list_subdirectories(dir: &Path) -> Result<Vec<PathBuf>, String> {
    let read = std::fs::read_dir(dir)
        .map_err(|e| trf("Не удалось открыть: {}", &[&crate::i18n::say(&e)]))?;
    let dirs = read.flatten().filter_map(|entry| {
        let is_dir = entry.file_type().is_ok_and(|t| t.is_dir())
            || entry.metadata().is_ok_and(|m| m.is_dir());
        is_dir.then(|| entry.path())
    });
    Ok(first_sibling_dirs(dirs))
}

/// Retain only the smallest display names. Enumeration order breaks ties
/// exactly as in a stable sort, including ties across the menu cutoff.
fn first_sibling_dirs(dirs: impl Iterator<Item = PathBuf>) -> Vec<PathBuf> {
    const LIMIT: usize = 1000;
    let mut best = Vec::new();
    for (order, path) in dirs.enumerate() {
        best.push((fs::display_name(&path).to_lowercase(), order, path));
        if best.len() == 2 * LIMIT {
            best.select_nth_unstable(LIMIT);
            best.truncate(LIMIT);
        }
    }
    best.sort_unstable();
    best.into_iter().take(LIMIT).map(|(_, _, path)| path).collect()
}

/// Collapses intermediate ancestor crumbs into `"…"` on narrow windows while
/// keeping root + parent + current folder visible.
fn compact_crumbs(crumbs: &[(String, PathBuf)], max_visible: usize) -> Vec<(String, PathBuf)> {
    if crumbs.len() <= max_visible || max_visible < 3 {
        return crumbs.to_vec();
    }
    let tail_len = max_visible - 2; // reserve 1 for root + 1 for "…"
    let tail_start = crumbs.len() - tail_len;
    let mut out = Vec::with_capacity(max_visible);
    out.push(crumbs[0].clone());
    // Clicking "…" navigates to the immediate hidden parent above the visible tail.
    let collapsed_target = crumbs[tail_start - 1].1.clone();
    out.push(("…".to_string(), collapsed_target));
    out.extend_from_slice(&crumbs[tail_start..]);
    out
}

/// The title-bar colour behind browser-style tabs: a step darker than the
/// toolbar (`bg`) on dark themes, a touch darker on light ones. A preset may
/// name the colour itself (`strip`).
fn chrome_bg(bg: Hsla, strip: Option<u32>) -> Hsla {
    if let Some(rgb) = strip {
        return crate::themes::color(rgb);
    }
    let l = if bg.l < 0.5 { bg.l * 0.62 } else { (bg.l - 0.07).max(0.) };
    hsla(bg.h, bg.s, l, bg.a)
}
