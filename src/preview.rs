//! Preview pane (Alt+P). Each kind of file has its own view: pictures (also
//! SVG, PSD/PSB, camera RAW), PDF pages, Office documents (Explorer's preview
//! handlers on Windows or FolderFox's own text and tables), highlighted code,
//! Markdown, 3D models and STEP parts, archive contents, folder statistics,
//! audio tags and covers, video and program details, font samples. Every kind
//! can be switched off in the settings; the readers live in `viewers`.

use crate::i18n::{tr, trf};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;
use std::time::{Duration, SystemTime};

use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::text::{RangeHighlight, TextView, TextViewState};
use gpui_kit::component::{
    ActiveTheme as _, Disableable as _, Icon, IconName, Selectable as _, Sizable as _, WindowExt as _, h_flex, v_flex,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use crate::fs::{self, Category, Entry};
use crate::pane::DraggedFiles;
use crate::settings::PreviewSettings;
use crate::ui::{ButtonA11y as _, CenteredDialog as _};
use crate::viewers::{self, Bgra, Info};

use folderfox_media::preview_kinds::*;
pub use folderfox_media::preview_kinds::{FolderStats, KINDS};
pub(crate) use folderfox_media::preview_kinds::{Cancel, cached_stats, forget_stats, walk_into};

/// A loaded 3D model with its current view and last rendered image.
struct ModelState {
    mesh: Arc<crate::model3d::Mesh>,
    view: crate::model3d::View,
    image: Option<Arc<RenderImage>>,
    info: String,
    rendering: bool,
    /// The view changed while a render ran: render again when it finishes.
    dirty: bool,
    /// Mouse position and view at the start of a drag.
    drag: Option<(Point<Pixels>, crate::model3d::View)>,
}

/// A paged document (PDF, or Word/PowerPoint drawn by the storytold
/// crates) with the page shown.
struct PdfState {
    path: PathBuf,
    /// Word/PowerPoint pages (`docrender`) instead of PDF.
    doc: bool,
    pages: usize,
    page: usize,
    image: Option<Arc<RenderImage>>,
    rendering: bool,
    dirty: bool,
}

enum Content {
    Empty,
    Loading,
    /// A picture (image, drawing, page, cover, sample) above the details.
    Picture(Arc<RenderImage>),
    /// The icon of a file without a picture of its own: shown small.
    Icon(Arc<RenderImage>),
    Text {
        text: SharedString,
        truncated: bool,
        /// Syntax colours: byte range, RGB, bold, italic.
        spans: Option<Arc<Vec<viewers::code::Span>>>,
        cover: Option<Arc<RenderImage>>,
    },
    Markdown { truncated: bool, state: Entity<TextViewState> },
    /// A large text file streamed through a virtual list.
    Stream(StreamView),
    Folder(Arc<Mutex<FolderStats>>),
    Model(ModelState),
    Pdf(PdfState),
    Archive(ArchiveView),
    Video(VideoState),
    Document { doc: viewers::office::Doc, sheet: usize },
    Email(viewers::eml::ParsedEmail),
    Torrent(viewers::torrent::TorrentInfo),
    /// Raw bytes of a local file as a hex + ASCII dump.
    Hex { text: SharedString, total: u64, truncated: bool },
    /// Explorer's preview handler, started once a window is available.
    HandlerPending(PathBuf),
    Handler(Rc<crate::prevhandler::Host>),
    /// A message instead of content (e.g. a model that failed to load).
    Note(SharedString),
    /// Nothing to show beyond the details.
    None,
}

/// One case-insensitive occurrence found in the visible text.
#[derive(Clone, Debug, PartialEq, Eq)]
struct FindMatch {
    start: usize,
    end: usize,
    line: usize,
    line_start: usize,
    line_end: usize,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum FindSupport {
    None,
    Text,
    Markdown,
    Table,
    Stream,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum CopyTarget {
    MarkdownCode(u64),
    SheetCell(usize, usize),
}

impl Content {
    /// Images to free from the GPU atlas when this content goes away.
    fn images(&self) -> Vec<Arc<RenderImage>> {
        match self {
            Content::Picture(i) | Content::Icon(i) => vec![i.clone()],
            Content::Text { cover, .. } => cover.iter().cloned().collect(),
            Content::Model(m) => m.image.iter().cloned().collect(),
            Content::Pdf(p) => p.image.iter().cloned().collect(),
            Content::Video(v) => v.image.iter().chain(v.poster.iter()).cloned().collect(),
            _ => Vec::new(),
        }
    }
}

/// A big text file shown line by line (see `viewers::textstream`).
struct StreamView {
    stream: Arc<viewers::textstream::TextStream>,
    scroll: UniformListScrollHandle,
    search_input: Option<Entity<InputState>>,
    search_sub: Option<Subscription>,
    search_status: Option<String>,
    current_match: Option<usize>,
    _search_task: Option<Task<()>>,
    _search_cancel: Option<Arc<AtomicBool>>,
    /// Repaints while indexing and picks up changes of the file.
    _poll: Task<()>,
}

/// Text files above this size are streamed (plain, complete) instead of cut
/// to the start; smaller ones keep syntax highlighting.
const STREAM_MIN: u64 = 256 * 1024;

/// Largest file slice passed to a plugin preview handler.
const PLUGIN_PREVIEW_BYTES: usize = 256 * 1024;

const MODEL_PX: u32 = 384;

/// What the video controls showed last, to redraw them only on a change.
#[derive(Clone, Copy, Debug, PartialEq)]
struct ShownControls {
    second: i64,
    // A subsecond clip can become seekable while the clock still reads 0:00.
    duration_ms: i64,
    paused: bool,
    muted: bool,
    volume: i64,
}

impl Default for ShownControls {
    /// Nothing shown yet: differs from every real player state.
    fn default() -> Self {
        Self { second: -1, duration_ms: -1, paused: true, muted: false, volume: -1 }
    }
}

impl ShownControls {
    fn of(s: &crate::player::State) -> Self {
        Self {
            second: s.pos as i64,
            duration_ms: (s.duration * 1000.).round() as i64,
            paused: s.paused,
            muted: s.muted,
            volume: s.volume.round() as i64,
        }
    }

    fn follow<T: 'static>(&mut self, s: &crate::player::State, cx: &mut Context<T>) -> bool {
        let now = Self::of(s);
        if now == *self {
            return false;
        }
        *self = now;
        cx.notify();
        true
    }
}

/// A playing video or audio preview and its newest frame.
struct VideoState {
    player: crate::player::Player,
    /// Music: no frames; the cover (if any) is shown instead.
    audio: bool,
    poster: Option<Arc<RenderImage>>,
    image: Option<Arc<RenderImage>>,
    caption: Option<(SharedString, bool)>,
    seen: u64,
    shown_state: ShownControls,
    /// The video box, to size the frames mpv draws.
    frame_box: Rc<std::cell::Cell<(f32, f32)>>,
    bar_box: Rc<std::cell::Cell<Bounds<Pixels>>>,
    scrubbing: bool,
    volume: f64,
}

impl VideoState {
    fn compact_cover(&self) -> Option<&Arc<RenderImage>> {
        if self.audio && self.caption.is_some() { self.poster.as_ref() } else { None }
    }
}

fn cover_aspect_ratio(image: &RenderImage) -> f32 {
    let size = image.size(0);
    size.width.0.max(1) as f32 / size.height.0.max(1) as f32
}

fn plugin_preview_cover(path: &Path, playback: Option<folderfox_plugin::PreviewPlayback>) -> Result<Option<Bgra>, String> {
    if playback == Some(folderfox_plugin::PreviewPlayback::Chipstream) {
        viewers::audio::sibling_cover(path)
    } else {
        Ok(None)
    }
}

/// Unix timestamp from a `.torrent` creation date, within a safe calendar range.
fn torrent_time(secs: i64) -> Option<SystemTime> {
    const MIN: i64 = -62_135_596_800;
    const MAX: i64 = 253_402_300_799;
    if !(MIN..=MAX).contains(&secs) {
        return None;
    }
    if secs >= 0 {
        SystemTime::UNIX_EPOCH.checked_add(Duration::from_secs(secs as u64))
    } else {
        SystemTime::UNIX_EPOCH.checked_sub(Duration::from_secs(secs.unsigned_abs()))
    }
}

/// Volume of the last video, for the next one (0-100).
fn last_volume() -> f64 {
    LAST_VOLUME.load(Ordering::Relaxed) as f64
}
static LAST_VOLUME: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(70);

/// Height of the video controls in the quick look window (design px).
pub const LOOK_BAR_H: f32 = 40.;

/// What the quick look window should be sized for.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum LookSize {
    /// A picture or video of this size. `grow`: it may be drawn larger (a page,
    /// a picture whose full size is still to come). `bar`: controls below.
    Media { w: f32, h: f32, grow: bool, bar: bool },
    /// Text, tables, lists.
    Page,
    /// An icon and some details.
    Card,
}

/// System icons are square with see-through corners; thumbnails are not.
fn looks_like_icon(w: u32, h: u32, bgra: &[u8]) -> bool {
    let at = |x: u32, y: u32| bgra.get((y as usize * w as usize + x as usize) * 4 + 3).copied();
    w > 1 && w == h && [(0, 0), (w - 1, 0), (0, h - 1), (w - 1, h - 1)].iter().all(|&(x, y)| at(x, y) == Some(0))
}

/// An archive browsed in the preview: its totals and the folder open inside.
struct ArchiveView {
    arc: PathBuf,
    /// "a/b", '/'-separated; empty at the top.
    inner: String,
    overview: fs::archive::Overview,
    entries: Vec<Entry>,
    selected: Option<usize>,
}

impl ArchiveView {
    /// The path of an item inside the archive, as the panes and copying use it.
    fn path_of(&self, name: &str) -> PathBuf {
        let mut p = self.arc.clone();
        for seg in self.inner.split('/').filter(|s| !s.is_empty()) {
            p.push(seg);
        }
        p.push(name);
        p
    }
}

/// Folders first, then by name.
fn sorted(mut entries: Vec<Entry>) -> Vec<Entry> {
    entries.sort_by(|a, b| b.is_dir.cmp(&a.is_dir).then(a.name_lower.cmp(&b.name_lower)));
    entries
}

/// The label that follows the mouse when dragging out of an archive.
struct DragLabel(SharedString);

impl Render for DragLabel {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .px_2()
            .py_1()
            .rounded_md()
            .text_sm()
            .bg(cx.theme().popover)
            .text_color(cx.theme().popover_foreground)
            .border_1()
            .border_color(cx.theme().border)
            .shadow_md()
            .child(self.0.clone())
    }
}

/// Magnifier over a picture: scale over the fitted size and offset from
/// the centre, in pixels; the drag start while panning.
#[derive(Clone, Copy, Default)]
struct Loupe {
    scale: f32,
    off: (f32, f32),
    drag: Option<(Point<Pixels>, (f32, f32))>,
}

impl Loupe {
    fn zoomed(&self) -> bool {
        self.scale > 1.001
    }
}

pub struct Preview {
    focus: FocusHandle,
    last_lang: String,
    /// Path and modification time of what is shown, to skip needless reloads.
    shown: Option<(PathBuf, Option<SystemTime>)>,
    /// Reload the same item even though path and modification time match
    /// (settings or language changed).
    force_reload: bool,
    /// The item last asked for, to reload it when the settings change.
    item: Option<(PathBuf, Entry)>,
    entry: Option<Entry>,
    content: Content,
    /// Mouse selection in a text preview: (anchor, head) byte offsets.
    text_sel: Option<(usize, usize)>,
    text_drag: bool,
    /// Layout and text of the selectable text drawn last.
    text_layout: std::cell::RefCell<Option<(TextLayout, SharedString)>>,
    /// The sheet grid: scroll position, drag start (pointer, offset), whether
    /// the pointer moved (a drag, not a click), the selected cell, all selected.
    sheet_scroll: ScrollHandle,
    sheet_drag: Option<(Point<Pixels>, Point<Pixels>)>,
    sheet_moved: bool,
    sheet_cell: Option<(usize, usize)>,
    sheet_all: bool,
    /// Scroll position of the preview body (text, markdown, documents).
    text_scroll: ScrollHandle,
    /// Offset restored when a reload of the same path finishes.
    pending_scroll: Option<Point<Pixels>>,
    /// The same for a reloaded streamed text view.
    pending_stream_scroll: Option<Point<Pixels>>,
    /// In-preview find/filter bar (Ctrl+F).
    find_open: bool,
    find_input: Option<Entity<InputState>>,
    _find_sub: Option<Subscription>,
    find_query: String,
    find_matches: Vec<FindMatch>,
    find_active: usize,
    /// The text `find_matches` were computed against (also guards the markdown
    /// observer from reacting to highlight-only notifications).
    find_text: String,
    /// Whether a match landing (markdown parse) should scroll to the active one.
    find_follow: bool,
    /// Clear the input text on the next render (file changed outside a window context).
    clear_find_input: bool,
    /// The markdown view's observer, dropped with its content.
    _markdown_sub: Option<Subscription>,
    /// Brief feedback on copied markdown code / table cell.
    copy_flash: Option<CopyTarget>,
    _copy_flash_task: Option<Task<()>>,
    /// Format details (size, pages, tags...) under the content.
    info: Info,
    /// Multi-selection summary `(count, total_bytes)` shown in the inspector
    /// header when more than one item is selected in the active pane.
    multi_sel: Option<(usize, u64)>,
    /// Thumbnails replaced since the last render, to free from the GPU atlas.
    retired: Vec<Arc<RenderImage>>,
    /// Bumped whenever the content changes, so late background renders of a
    /// previous file (PDF page, model view) are dropped.
    generation: u64,
    /// Per-preview scope ID in `preview_client::RENDER` so one window never
    /// marks another window's preview requests as stale.
    render_scope: u64,
    /// Magnifier state of the picture shown, and the box it was last drawn in.
    loupe: Loupe,
    loupe_box: Rc<std::cell::Cell<Bounds<Pixels>>>,
    /// Carry the current picture's zoom/pan across the next item (DirectLook lock).
    preserve_view: bool,
    preserved_loupe: Option<Loupe>,
    /// Sharper source of the picture shown, the sharp part drawn over it,
    /// the part asked for and its render.
    sharp: Option<Sharp>,
    /// The archive (item and folder inside) a shown file was opened from.
    back: Option<(PathBuf, Entry, String)>,
    /// The settings the content was loaded with.
    loaded_with: PreviewSettings,
    /// Folder to open in this archive once it is listed (back from a file).
    pending_inner: Option<(PathBuf, String)>,
    /// Show the current local file as a hex dump instead of its normal preview.
    hex_mode: bool,
    /// Local file currently shown that can be inspected in hex mode.
    hex_path: Option<PathBuf>,
    detail: Option<Detail>,
    detail_want: Option<DetailKey>,
    _detail_task: Option<Task<()>>,
    _task: Option<Task<()>>,
    _walk: Option<Cancel>,
    _settings: Subscription,
    /// Shown in the quick look window: no frame, no hints, media plays, the
    /// details only with `quick_info`.
    quick: bool,
    pub quick_info: bool,
}

fn rgb_of(color: Hsla) -> u32 {
    let c = Rgba::from(color);
    let byte = |v: f32| (v.clamp(0., 1.) * 255.).round() as u32;
    (byte(c.r) << 16) | (byte(c.g) << 8) | byte(c.b)
}

impl Drop for Preview {
    fn drop(&mut self) {
        crate::preview_client::drop_render_scope(self.render_scope);
    }
}

impl Preview {
    pub fn new(cx: &mut Context<Self>) -> Self {
        let settings = cx.observe_global::<PreviewSettings>(|this, cx| {
            // Folding a block or hiding hints changes nothing loaded: a
            // playing video goes on.
            let now = PreviewSettings::get(cx);
            let layout_only = |s: &PreviewSettings| PreviewSettings { props: true, details: true, hints: true, ..s.clone() };
            let same = layout_only(&now) == layout_only(&this.loaded_with);
            this.loaded_with = now;
            if same {
                cx.notify();
                return;
            }
            this.force_reload = true;
            let item = this.item.take();
            let back = this.back.take();
            this.show_item(item, cx);
            this.back = back;
        });
        // Details and messages are built in the language of the moment.
        cx.observe_global::<crate::settings::General>(|this, cx| {
            let lang = crate::settings::General::get(cx).language;
            if lang == this.last_lang {
                return;
            }
            this.last_lang = lang;
            this.force_reload = true;
            let item = this.item.take();
            let back = this.back.take();
            this.show_item(item, cx);
            this.back = back;
        })
        .detach();
        Self {
            focus: cx.focus_handle(),
            last_lang: crate::settings::General::get(cx).language,
            shown: None,
            force_reload: false,
            item: None,
            entry: None,
            content: Content::Empty,
            text_sel: None,
            text_drag: false,
            text_layout: Default::default(),
            sheet_scroll: ScrollHandle::new(),
            sheet_drag: None,
            sheet_moved: false,
            sheet_cell: None,
            sheet_all: false,
            text_scroll: ScrollHandle::new(),
            pending_scroll: None,
            pending_stream_scroll: None,
            find_open: false,
            find_input: None,
            _find_sub: None,
            find_query: String::new(),
            find_matches: Vec::new(),
            find_active: 0,
            find_text: String::new(),
            find_follow: true,
            clear_find_input: false,
            _markdown_sub: None,
            copy_flash: None,
            _copy_flash_task: None,
            info: Vec::new(),
            multi_sel: None,
            retired: Vec::new(),
            generation: 0,
            render_scope: crate::preview_client::next_render_scope(),
            loupe: Loupe::default(),
            loupe_box: Default::default(),
            preserve_view: false,
            preserved_loupe: None,
            sharp: None,
            back: None,
            loaded_with: PreviewSettings::get(cx),
            pending_inner: None,
            hex_mode: false,
            hex_path: None,
            detail: None,
            detail_want: None,
            _detail_task: None,
            _task: None,
            _walk: None,
            _settings: settings,
            quick: false,
            quick_info: false,
        }
    }

    /// The preview of the quick look window (Space).
    pub fn new_quick(cx: &mut Context<Self>) -> Self {
        let mut this = Self::new(cx);
        this.quick = true;
        this
    }

    /// Updates the multi-selection summary badge shown in the preview pane.
    pub fn set_multi_selection(&mut self, sel: Option<(usize, u64)>, cx: &mut Context<Self>) {
        if self.multi_sel != sel {
            self.multi_sel = sel;
            cx.notify();
        }
    }

    /// The size the window should take; None while loading.
    pub fn look_size(&self) -> Option<LookSize> {
        let media = |i: &Arc<RenderImage>, grow: bool| {
            let s = i.size(0);
            LookSize::Media { w: s.width.0.max(1) as f32, h: s.height.0.max(1) as f32, grow, bar: false }
        };
        Some(match &self.content {
            Content::Empty | Content::Loading => return None,
            Content::Picture(i) => media(i, self.sharp.is_some()),
            Content::Pdf(p) => media(p.image.as_ref()?, true),
            Content::Video(v) if v.audio => LookSize::Card,
            Content::Video(v) => match v.player.state().video {
                (0, _) | (_, 0) => return None,
                (w, h) => LookSize::Media { w: w as f32, h: h as f32, grow: false, bar: true },
            },
            Content::Model(_) => LookSize::Media { w: 640., h: 640., grow: false, bar: false },
            Content::Icon(_) | Content::Folder(_) | Content::Note(_) | Content::None => LookSize::Card,
            _ => LookSize::Page,
        })
    }

    pub fn focus_handle(&self) -> FocusHandle {
        self.focus.clone()
    }

    /// The search field of a big text file, or the preview's own find bar, has
    /// the keyboard (quick look lets letters and Space through while typing).
    pub fn typing(&self, window: &Window, cx: &App) -> bool {
        if self.find_open
            && self.find_input.as_ref().is_some_and(|i| i.read(cx).focus_handle(cx).is_focused(window))
        {
            return true;
        }
        match &self.content {
            Content::Stream(s) => s.search_input.as_ref().is_some_and(|i| i.read(cx).focus_handle(cx).is_focused(window)),
            _ => false,
        }
    }

    /// Stops playback/walks and releases cached documents and GPU images when closing preview.
    pub fn dispose(&mut self, window: &mut Window) {
        self._task = None;
        self._walk = None;
        self.shown = None;
        self.item = None;
        self.entry = None;
        self.back = None;
        self.pending_inner = None;
        self.hex_mode = false;
        self.hex_path = None;
        self.info.clear();
        self.find_open = false;
        self.find_query.clear();
        self.find_matches.clear();
        self.find_text.clear();
        self.find_active = 0;
        self.pending_scroll = None;
        self.pending_stream_scroll = None;
        self.preserve_view = false;
        self.preserved_loupe = None;
        self.copy_flash = None;
        self.set_content(Content::Empty);
        for image in self.retired.drain(..) {
            let _ = window.drop_image(image);
        }
        clear_all_caches();
    }

    fn set_content(&mut self, content: Content) {
        self.generation += 1;
        crate::preview_client::set_render_generation(self.render_scope, self.generation);
        let new_is_picture = matches!(content, Content::Picture(_));
        let new_is_loading = matches!(content, Content::Loading);
        if !self.preserve_view {
            self.preserved_loupe = None;
        } else if matches!(self.content, Content::Picture(_)) {
            let mut kept = self.loupe;
            kept.drag = None;
            self.preserved_loupe = Some(kept);
        }
        if self.preserve_view && new_is_picture {
            self.loupe = self
                .preserved_loupe
                .take()
                .map(|mut l| {
                    l.drag = None;
                    l
                })
                .unwrap_or_default();
        } else if self.preserve_view && new_is_loading && let Some(saved) = self.preserved_loupe {
            self.loupe = saved;
        } else {
            self.loupe = Loupe::default();
            if !new_is_loading {
                self.preserved_loupe = None;
            }
        }
        self.sharp = None;
        self.drop_detail();
        self.clear_selection();
        self.sheet_scroll.set_offset(Point::default());
        let loading = matches!(content, Content::Loading);
        let old = std::mem::replace(&mut self.content, content);
        if matches!(old, Content::Markdown { .. }) {
            self._markdown_sub = None;
        }
        self.retired.extend(old.images());
        // Fresh content: matches are recomputed by the loader once it knows the
        // new text; until then the bar shows no stale positions.
        self.find_matches.clear();
        self.find_active = 0;
        self.find_text.clear();
        self.copy_flash = None;
        self._copy_flash_task = None;
        if !loading {
            if let Some(off) = self.pending_scroll.take() {
                self.text_scroll.set_offset(off);
            }
            if let Some(off) = self.pending_stream_scroll.take()
                && let Content::Stream(view) = &self.content
            {
                view.scroll.0.borrow().base_handle.set_offset(off);
            }
        }
    }

    /// Forgets the sharp part (the picture under it changed).
    fn drop_detail(&mut self) {
        self.detail_want = None;
        self._detail_task = None;
        if let Some(d) = self.detail.take() {
            self.retired.push(d.image);
        }
    }

    /// The picture under the loupe and where to get it sharper.
    fn loupe_source(&self) -> Option<(Arc<RenderImage>, Sharp)> {
        match &self.content {
            Content::Picture(image) => Some((image.clone(), self.sharp.clone()?)),
            // The page shown may be the previous one until it renders.
            Content::Pdf(p) if p.rendering => None,
            Content::Pdf(p) => {
                let src = if p.doc { Sharp::Doc(p.path.clone(), p.page) } else { Sharp::Pdf(p.path.clone(), p.page) };
                Some((p.image.clone()?, src))
            }
            _ => None,
        }
    }

    /// Asks for a sharp render of the visible part when the picture shown
    /// has fewer pixels than the screen gives it (zoomed, or a HiDPI screen).
    fn update_detail(&mut self, window: &Window, cx: &mut Context<Self>) {
        let Some((base, src)) = self.loupe_source() else { return };
        let b = self.loupe_box.get();
        let bx = (f32::from(b.size.width), f32::from(b.size.height));
        if bx.0 <= 0. || bx.1 <= 0. {
            return;
        }
        let size = base.size(0);
        let (iw, ih) = (size.width.0.max(1) as f32, size.height.0.max(1) as f32);
        let mut clamped = self.loupe;
        if clamped.zoomed() {
            clamped.off = clamp_loupe_off(clamped.off, (iw, ih), bx, clamped.scale, true);
        }
        let (left, top, w, h) = placement((iw, ih), bx, &clamped, true);
        let sf = window.scale_factor();
        let more = match &src {
            Sharp::Raster(full) => full.width() as f32 > iw + 0.5,
            _ => true,
        };
        if w * sf <= iw * 1.05 || !more {
            if self.detail.is_some() || self.detail_want.is_some() {
                self.drop_detail();
            }
            return;
        }
        // The visible part, in fractions of the picture, on a 1/512 grid so
        // small moves while panning reuse what is there.
        let q = |v: f32| ((v * 512.).round() / 512.).clamp(0., 1.);
        let r = [
            q((-left) / w),
            q((-top) / h),
            q((bx.0 - left) / w),
            q((bx.1 - top) / h),
        ];
        if r[2] <= r[0] || r[3] <= r[1] {
            return;
        }
        let out = (
            (((r[2] - r[0]) * w * sf).round() as u32).clamp(1, 8192),
            (((r[3] - r[1]) * h * sf).round() as u32).clamp(1, 8192),
        );
        let want = (r, out);
        if self.detail_want == Some(want) {
            return;
        }
        self.detail_want = Some(want);
        let (scope, generation) = (self.render_scope, self.generation);
        self._detail_task = Some(cx.spawn(async move |this, cx| {
            // Only once the wheel or the drag stops.
            cx.background_executor().timer(Duration::from_millis(140)).await;
            let rendered = cx
                .background_spawn(async move {
                    crate::preview_client::with_render_scope(scope, generation, || {
                        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| render_sharp(&src, r, out)))
                            .unwrap_or_else(|_| Err(tr("Страница не отрисовалась").into()))
                    })
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                if this.generation != generation || this.detail_want != Some(want) {
                    return;
                }
                if rendered.as_ref().err().is_some_and(|e| crate::preview_client::is_stale_error(e)) {
                    // Superseded by a newer preview request: keep the picture
                    // already shown and let a later pass retry this region.
                    this.detail_want = None;
                    return;
                }
                let new = rendered.ok().and_then(|(bgra, region)| Some(Detail { region, image: to_image(bgra)? }));
                // On failure the old part goes too: it may no longer fit.
                if let Some(old) = std::mem::replace(&mut this.detail, new) {
                    cx.drop_image(old.image, None);
                }
                cx.notify();
            });
        }));
    }

}

/// What the background part of the text preview produced.
enum Loaded {
    Stream(Arc<viewers::textstream::TextStream>),
    Text((String, bool), Option<Arc<Vec<viewers::code::Span>>>),
    /// A CSV/TSV file shown as a table.
    Sheet(viewers::office::Sheet),
    Nothing,
}

#[path = "preview_render.rs"]
mod render_view;

impl Preview {
    /// FolderFox's own view of a document: text, sheets as a grid, slides.
    fn render_document(&self, doc: &viewers::office::Doc, sheet: usize, cx: &mut Context<Self>) -> AnyElement {
        use viewers::office::Doc;
        let theme = cx.theme();
        let (border, muted, fg) = (theme.border, theme.muted_foreground, theme.foreground);
        match doc {
            Doc::Text(text) => div()
                .text_sm()
                .text_color(fg)
                .child(self.selectable_text(text.clone().into(), Vec::new(), cx))
                .into_any_element(),
            Doc::Slides(slides) => {
                // One selectable text: slide headings in muted colour.
                let mut all = String::new();
                let mut spans = Vec::new();
                for (i, text) in slides.iter().enumerate() {
                    if i > 0 {
                        all.push_str("\n\n");
                    }
                    let head = trf("Слайд {}", &[&(i + 1)]);
                    spans.push((all.len()..all.len() + head.len(), HighlightStyle { color: Some(muted), ..Default::default() }));
                    all.push_str(&head);
                    all.push('\n');
                    all.push_str(text);
                }
                div().text_sm().text_color(fg).child(self.selectable_text(all.into(), spans, cx)).into_any_element()
            }
            Doc::Sheets(sheets) => {
                let Some(current) = sheets.get(sheet).or(sheets.first()) else {
                    return div().text_sm().text_color(muted).child(tr("Пустая книга")).into_any_element();
                };
                let cols = current.rows.iter().map(Vec::len).max().unwrap_or(0);
                let widths = sheet_widths(current, cols);
                let header_bg = theme.muted;
                let dark = theme.mode.is_dark();
                let head = |w: f32, text: String, right: bool| {
                    div()
                        .w(crate::ui::s(w))
                        .h(crate::ui::s(22.))
                        .flex_shrink_0()
                        .px_1()
                        .flex()
                        .items_center()
                        .when(right, |d| d.justify_end())
                        .when(!right, |d| d.justify_center())
                        .bg(header_bg)
                        .border_r_1()
                        .border_b_1()
                        .border_color(border)
                        .text_xs()
                        .text_color(muted)
                        .child(text)
                };
                let total_w: f32 = ROW_NUM_W + widths.iter().filter(|&&w| w > 0.0).sum::<f32>();
                let header = h_flex()
                    .w(crate::ui::s(total_w))
                    .flex_shrink_0()
                    .child(head(ROW_NUM_W, String::new(), false))
                    .children((0..cols).filter(|&c| widths[c] > 0.0).map(|c| head(widths[c], column_name(c), false)));
                let sel_bg = theme.selection;
                let (picked, all) = (self.sheet_cell, self.sheet_all);
                let visible = visible_sheet_rows(&current.rows, &self.find_query);
                let row_h = f32::from(crate::ui::s(22.)).max(1.0);
                let scroll_y = (-f32::from(self.sheet_scroll.offset().y)).max(0.0);
                let view_h = f32::from(self.sheet_scroll.bounds().size.height).max(800.0);
                let total_rows = visible.len();
                let start = ((scroll_y / row_h).floor() as usize).saturating_sub(25).min(total_rows);
                let end = (((scroll_y + view_h) / row_h).ceil() as usize).saturating_add(25).min(total_rows);
                let top_pad = start as f32 * row_h;
                let bot_pad = total_rows.saturating_sub(end) as f32 * row_h;
                let body = visible[start..end].iter().map(|&r| {
                    let row = &current.rows[r];
                    h_flex().w(crate::ui::s(total_w)).flex_shrink_0().child(head(ROW_NUM_W, (r + 1).to_string(), true)).children(
                        (0..cols).filter(|&c| widths[c] > 0.0).map(|c| {
                            let style = current.styles.get(r).and_then(|s| s.get(c)).copied().unwrap_or_default();
                            let on = all || picked == Some((r, c));
                            sheet_cell(widths[c], row.get(c).cloned().unwrap_or_default(), style, fg, border, dark)
                                .when(on, |d| d.bg(sel_bg))
                                .id(("cell", r * 100_000 + c))
                                .on_click(cx.listener(move |this, ev: &ClickEvent, window, cx| {
                                    if !this.sheet_moved {
                                        this.sheet_cell = Some((r, c));
                                        this.sheet_all = false;
                                        window.focus(&this.focus, cx);
                                        if ev.click_count() >= 2 {
                                            this.copy_cell(r, c, cx);
                                        }
                                        cx.notify();
                                    }
                                }))
                        }),
                    )
                });
                let copied_cell = matches!(
                    (self.copy_flash, picked),
                    (Some(CopyTarget::SheetCell(r, c)), Some((pr, pc))) if r == pr && c == pc
                );
                v_flex()
                    .size_full()
                    .min_w_0()
                    .min_h_0()
                    .gap_2()
                    .child({
                        h_flex()
                            .gap_1()
                            .flex_wrap()
                            .items_center()
                            .children(sheets.iter().enumerate().map(|(i, s)| {
                                Button::new(("sheet", i))
                                    .xsmall()
                                    .label(s.name.clone())
                                    .selected(i == sheet)
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        if let Content::Document { sheet, .. } = &mut this.content {
                                            *sheet = i;
                                            this.sheet_cell = None;
                                            this.sheet_all = false;
                                            this.sheet_scroll.set_offset(Point::default());
                                            cx.notify();
                                        }
                                    }))
                            }))
                            .child(
                                Button::new("sheet-copy-cell")
                                    .ghost()
                                    .xsmall()
                                    .icon(if copied_cell && picked.is_some() { IconName::Check } else { IconName::Copy })
                                    .named_tooltip(if copied_cell && picked.is_some() {
                                        tr("Скопировано")
                                    } else {
                                        tr("Копировать ячейку")
                                    })
                                    .disabled(picked.is_none())
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        if let Some((r, c)) = this.sheet_cell {
                                            this.copy_cell(r, c, cx);
                                        }
                                    })),
                            )
                    })
                    .child(
                        div()
                            .id("sheet-grid")
                            .flex_1()
                            .min_h_0()
                            .w_full()
                            .overflow_scroll()
                            .track_scroll(&self.sheet_scroll)
                            .cursor(CursorStyle::OpenHand)
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(|this, ev: &MouseDownEvent, _, _| {
                                    this.sheet_drag = Some((ev.position, this.sheet_scroll.offset()));
                                    this.sheet_moved = false;
                                }),
                            )
                            .on_mouse_move(cx.listener(|this, ev: &MouseMoveEvent, _, cx| {
                                let Some((start, off)) = this.sheet_drag else { return };
                                if ev.pressed_button != Some(MouseButton::Left) {
                                    this.sheet_drag = None;
                                    return;
                                }
                                let d = ev.position - start;
                                if f32::from(d.x).abs() + f32::from(d.y).abs() > 4.0 {
                                    this.sheet_moved = true;
                                }
                                if this.sheet_moved {
                                    let max = this.sheet_scroll.max_offset();
                                    let x = (off.x + d.x).clamp(-max.x, px(0.));
                                    let y = (off.y + d.y).clamp(-max.y, px(0.));
                                    this.sheet_scroll.set_offset(point(x, y));
                                    cx.notify();
                                }
                            }))
                            .on_mouse_up(MouseButton::Left, cx.listener(|this, _, _, _| this.sheet_drag = None))
                            .on_mouse_up_out(MouseButton::Left, cx.listener(|this, _, _, _| this.sheet_drag = None))
                            .on_scroll(cx.listener(|this, ev: &ScrollEvent, _, cx| {
                                if ev.modifiers.shift {
                                    let delta = ev.delta.pixel_delta(crate::ui::s(24.));
                                    let dx = if f32::from(delta.x).abs() > 0.1 { delta.x } else { delta.y };
                                    let off = this.sheet_scroll.offset();
                                    let max = this.sheet_scroll.max_offset();
                                    let next_x = (off.x + dx).clamp(-max.x, px(0.));
                                    this.sheet_scroll.set_offset(point(next_x, off.y));
                                    cx.stop_propagation();
                                    cx.notify();
                                } else {
                                    // Refresh the windowed row slice on vertical wheel scroll.
                                    cx.notify();
                                }
                            }))
                            .child(
                                v_flex()
                                    .w(crate::ui::s(total_w))
                                    .flex_shrink_0()
                                    .border_t_1()
                                    .border_l_1()
                                    .border_color(border)
                                    .child(header)
                                    .when(top_pad > 0.0, |d| d.child(div().h(px(top_pad)).flex_shrink_0()))
                                    .children(body)
                                    .when(bot_pad > 0.0, |d| d.child(div().h(px(bot_pad)).flex_shrink_0())),
                            ),
                    )
                    .into_any_element()
            }
        }
    }
}

/// A checkerboard where the picture lies (same placement as the image), so
/// its transparent parts show. Placement is computed at paint time from the
/// frame's own bounds.
fn checkerboard(image: (f32, f32), loupe: Loupe, allow_grow: bool, cx: &App) -> AnyElement {
    let (c1, c2) = (cx.theme().background, cx.theme().border);
    canvas(
        |_, _, _| (),
        move |frame, _, window, _| {
            let (fw, fh) = (f32::from(frame.size.width), f32::from(frame.size.height));
            if fw <= 0. || fh <= 0. {
                return;
            }
            let (left, top, w, h) = placement(image, (fw, fh), &loupe, allow_grow);
            let pic = Bounds::new(
                point(frame.origin.x + px(left), frame.origin.y + px(top)),
                size(px(w), px(h)),
            );
            let visible = pic.intersect(&frame);
            if visible.size.width <= px(0.) || visible.size.height <= px(0.) {
                return;
            }
            window.paint_quad(fill(visible, c1));
            let step = 8f32;
            let (x0, y0) = (f32::from(pic.origin.x), f32::from(pic.origin.y));
            let (vx0, vy0) = (f32::from(visible.origin.x), f32::from(visible.origin.y));
            let (vx1, vy1) = (vx0 + f32::from(visible.size.width), vy0 + f32::from(visible.size.height));
            let (i0, j0) = (((vx0 - x0) / step).floor() as i64, ((vy0 - y0) / step).floor() as i64);
            let (i1, j1) = (((vx1 - x0) / step).ceil() as i64, ((vy1 - y0) / step).ceil() as i64);
            for j in j0..j1 {
                for i in i0..i1 {
                    if (i + j).rem_euclid(2) == 0 {
                        continue;
                    }
                    let sq = Bounds::new(point(px(x0 + i as f32 * step), px(y0 + j as f32 * step)), size(px(step), px(step)))
                        .intersect(&visible);
                    window.paint_quad(fill(sq, c2));
                }
            }
        },
    )
    .absolute()
    .size_full()
    .into_any_element()
}

fn is_safe_web_url(url: &str) -> bool {
    let trimmed = url.trim();
    let bytes = trimmed.as_bytes();
    bytes.get(..7).is_some_and(|p| p.eq_ignore_ascii_case(b"http://"))
        || bytes.get(..8).is_some_and(|p| p.eq_ignore_ascii_case(b"https://"))
}

fn open_markdown_link(raw_url: &str, window: &mut Window, cx: &mut App) {
    use gpui_kit::component::dialog::DialogId;
    let url = raw_url.trim().to_string();
    if url.is_empty() {
        return;
    }
    if is_safe_web_url(&url) {
        cx.open_url(&url);
        return;
    }
    let display = if url.chars().count() > 240 {
        let head: String = url.chars().take(240).collect();
        format!("{head}…")
    } else {
        url.clone()
    };
    let dialog_id: Rc<std::cell::Cell<Option<DialogId>>> = Rc::new(std::cell::Cell::new(None));
    let id_slot = dialog_id.clone();
    let opened = window.open_centered(cx, move |d, _, cx| {
        let target = url.clone();
        let target_btn = url.clone();
        let shown = display.clone();
        let muted = cx.theme().muted_foreground;
        let id_ok = id_slot.clone();
        let id_open = id_slot.clone();
        let id_cancel = id_slot.clone();
        let close = move |window: &mut Window, cx: &mut App, slot: &Rc<std::cell::Cell<Option<DialogId>>>| match slot.get() {
            Some(id) => window.close_dialog_by_id(id, cx),
            None => window.close_dialog(cx),
        };
        let close_ok = close.clone();
        let close_open = close.clone();
        let close_cancel = close;
        d.title(crate::ui::dialog_title(tr("Открыть внешнюю ссылку?")))
            .child(
                v_flex()
                    .gap_2()
                    .child(div().text_sm().child(tr("Эта ссылка не является веб-страницей (http/https). Открывайте её только если доверяете файлу:")))
                    .child(div().text_xs().text_color(muted).child(shown)),
            )
            .on_ok(move |_, window, cx| {
                cx.open_url(&target);
                close_ok(window, cx, &id_ok);
                false
            })
            .footer(
                crate::ui::Commands::default()
                    .child(
                        Button::new("md-link-cancel")
                            .label(tr("Отмена"))
                            .on_click(move |_, w, cx| close_cancel(w, cx, &id_cancel)),
                    )
                    .child(
                        Button::new("md-link-open")
                            .primary()
                            .label(tr("Открыть"))
                            .on_click(move |_, w, cx| {
                                cx.open_url(&target_btn);
                                close_open(w, cx, &id_open);
                            }),
                    ),
            )
    });
    dialog_id.set(Some(opened));
}

#[path = "preview_decode.rs"]
mod decode;
#[path = "preview_load.rs"]
mod load;
#[path = "preview_video.rs"]
mod video;
#[path = "preview_find.rs"]
mod find;
#[path = "preview_thumbs.rs"]
mod thumbs;
#[cfg(test)]
#[path = "preview_tests.rs"]
mod suites;
use folderfox_media::preview_decode::*;
pub use folderfox_media::preview_decode::{clear_all_caches, format_duration};
pub(crate) use folderfox_media::preview_decode::is_modern_photo_ext;
use folderfox_media::preview_thumbs::*;
pub(crate) use folderfox_media::preview_thumbs::has_worker_thumbnail;
pub use thumbs::ThumbCache;
#[cfg(windows)]
pub use thumbs::shell_icon;
use decode::*;
use find::*;
use thumbs::*;
