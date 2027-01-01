//! View modes, zoom levels and the pane methods that change them.

use super::*;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum ViewKind {
    Details,
    /// Small icons and names in lines, without columns.
    List,
    Tiles,
    Icons,
}

/// The views offered in the View menu.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ViewMode {
    Details,
    List,
    Cards,
    Grid,
    Columns,
    Timeline,
}

impl ViewMode {

    pub fn label(self) -> &'static str {
        match self {
            ViewMode::Details => tr("Таблица"),
            ViewMode::List => tr("Список"),
            ViewMode::Cards => tr("Карточки"),
            ViewMode::Grid => tr("Сетка"),
            ViewMode::Columns => tr("Колонки"),
            ViewMode::Timeline => tr("Лента"),
        }
    }
}

pub(super) const LIST_LEVEL: Level = Level { kind: ViewKind::List, cell_w: 230., cell_h: 26., visual: 18. };
/// Zoom positions "Cards" and "Grid" start from when the last grid was the other one.
const CARDS_ZOOM: f32 = 8.;

/// One step of the view zoom (Ctrl+wheel, the slider in the status bar).
#[derive(Clone, Copy)]
pub(super) struct Level {
    pub(super) kind: ViewKind,
    /// Row height (details) or cell size (tiles, icons), before UI scale.
    pub(super) cell_w: f32,
    pub(super) cell_h: f32,
    /// Icon or thumbnail size.
    pub(super) visual: f32,
}

/// WinUI-style selection mark: a 3 x 16 accent bar at the left edge of a
/// `relative` item, centred vertically.
pub(crate) fn selection_indicator(color: Hsla) -> Div {
    div().absolute().left_0().top_0().bottom_0().flex().items_center().child(
        div().w(crate::ui::s(3.)).h(crate::ui::s(16.)).rounded(crate::ui::s(1.5)).bg(color),
    )
}

/// Hover group of a row that paints its fill with [`inset_fill`].
pub(super) const ROW_GROUP: &str = "inset-row";

/// The fill of a row in the indicator style, inset so that neighbouring rows
/// stay apart while the row itself keeps its pitch and hit area. Goes first
/// into a row with a 1 px border: it covers the box inside the top and bottom
/// borders (1 px inset each) and reaches over the side ones. `ring` is the
/// keyboard focus outline.
pub(super) fn inset_fill(fill: Option<Hsla>, hover: Option<Hsla>, ring: Option<Hsla>, radius: Pixels) -> Div {
    div()
        .absolute()
        .top_0()
        .bottom_0()
        .left(px(-1.))
        .right(px(-1.))
        .rounded(radius)
        .border_1()
        .border_color(ring.unwrap_or_else(transparent_black))
        .when_some(fill, |d, c| d.bg(c))
        .when_some(hover, |d, c| d.group_hover(ROW_GROUP, move |s| s.bg(c)))
}

/// Anchor levels of the view zoom. The zoom position is continuous: between
/// two anchors of the same kind the sizes are interpolated, so one wheel
/// notch changes the icon size by about 10% (see `level_at`).
const LEVELS: [Level; 18] = [
    Level { kind: ViewKind::Details, cell_w: 0., cell_h: 16., visual: 10. },
    Level { kind: ViewKind::Details, cell_w: 0., cell_h: 19., visual: 12. },
    Level { kind: ViewKind::Details, cell_w: 0., cell_h: 22., visual: 14. },
    Level { kind: ViewKind::Details, cell_w: 0., cell_h: 26., visual: 16. },
    Level { kind: ViewKind::Details, cell_w: 0., cell_h: 30., visual: 19. },
    Level { kind: ViewKind::Details, cell_w: 0., cell_h: 33., visual: 23. },
    Level { kind: ViewKind::Details, cell_w: 0., cell_h: 36., visual: 28. },
    Level { kind: ViewKind::Tiles, cell_w: 240., cell_h: 52., visual: 32. },
    Level { kind: ViewKind::Tiles, cell_w: 246., cell_h: 56., visual: 40. },
    Level { kind: ViewKind::Tiles, cell_w: 250., cell_h: 60., visual: 49. },
    Level { kind: ViewKind::Icons, cell_w: 90., cell_h: 101., visual: 55. },
    Level { kind: ViewKind::Icons, cell_w: 100., cell_h: 116., visual: 70. },
    Level { kind: ViewKind::Icons, cell_w: 112., cell_h: 132., visual: 86. },
    Level { kind: ViewKind::Icons, cell_w: 130., cell_h: 149., visual: 103. },
    Level { kind: ViewKind::Icons, cell_w: 150., cell_h: 170., visual: 124. },
    Level { kind: ViewKind::Icons, cell_w: 170., cell_h: 196., visual: 150. },
    Level { kind: ViewKind::Icons, cell_w: 190., cell_h: 216., visual: 170. },
    Level { kind: ViewKind::Icons, cell_w: 220., cell_h: 236., visual: 190. },
];
impl Level {
    /// The level at the current UI scale: cell sizes and icon size in real
    /// pixels. Rendering, hit-testing, paging and scroll math all use this.
    fn scaled(self) -> Level {
        Level { cell_w: crate::ui::sf(self.cell_w), cell_h: crate::ui::sf(self.cell_h), visual: crate::ui::sf(self.visual), ..self }
    }
}

/// Largest zoom position (the last anchor level).
pub const ZOOM_MAX: f32 = (LEVELS.len() - 1) as f32;
/// The 100% position (the old default row height 26 px).
pub const DEFAULT_ZOOM: f32 = 3.;
/// Zoom position of the Tiles button the first time.
pub(super) const DEFAULT_GRID_ZOOM: f32 = 11.;
/// One Ctrl+wheel notch, in zoom positions (about 10% of the icon size).
const ZOOM_STEP: f32 = 0.5;
/// Positions this close to an anchor level snap onto it, so 100% is exact.
const ZOOM_SNAP: f32 = 0.08;
/// A wheel notch is one line or this many pixels (touchpads send pixels).
pub(super) const WHEEL_NOTCH_PX: f32 = 40.;
/// Zoom positions of the 9 levels older builds saved in `session.json`.
const OLD_LEVELS: [f32; 9] = [0., 1., 2., 3., 6., 9., 11., 14., 17.];

/// Clamps a zoom position into range; NaN becomes the default.
pub fn clamp_zoom(z: f32) -> f32 {
    if z.is_finite() { z.clamp(0., ZOOM_MAX) } else { DEFAULT_ZOOM }
}

static SMOOTH_ZOOM: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(true);
pub(super) static LIST_SCROLLBAR: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(true);
pub(super) static AUTOSCROLL: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(true);

/// Applies the General toggles of the list features (at load and on change).
pub fn configure_list_features(smooth_zoom: bool, scrollbar: bool, autoscroll: bool) {
    use std::sync::atomic::Ordering::Relaxed;
    SMOOTH_ZOOM.store(smooth_zoom, Relaxed);
    LIST_SCROLLBAR.store(scrollbar, Relaxed);
    AUTOSCROLL.store(autoscroll, Relaxed);
}

fn smooth_zoom() -> bool {
    SMOOTH_ZOOM.load(std::sync::atomic::Ordering::Relaxed)
}

/// The old whole level nearest to `z`.
fn nearest_old_level(z: f32) -> f32 {
    OLD_LEVELS[zoom_to_old(z) as usize]
}

/// Snaps a position within `ZOOM_SNAP` of an anchor level onto it; with
/// smooth zoom off, onto the nearest of the old whole levels.
pub fn snap_zoom(z: f32) -> f32 {
    let z = clamp_zoom(z);
    if !smooth_zoom() {
        return nearest_old_level(z);
    }
    let near = z.round();
    if (z - near).abs() <= ZOOM_SNAP { near } else { z }
}

/// The view level at zoom position `z`, in design pixels: sizes are
/// interpolated between the two neighbouring anchors when both have the same
/// kind; across a kind boundary the nearest anchor is used, so there is never
/// a half-way layout between a table and tiles.
pub(super) fn level_at(z: f32) -> Level {
    let z = clamp_zoom(z);
    let (lo, hi) = (z.floor() as usize, z.ceil() as usize);
    let (a, b) = (LEVELS[lo], LEVELS[hi]);
    if lo == hi {
        return a;
    }
    if a.kind != b.kind {
        return LEVELS[z.round() as usize];
    }
    let t = z - lo as f32;
    let mix = |x: f32, y: f32| x + (y - x) * t;
    Level { kind: a.kind, cell_w: mix(a.cell_w, b.cell_w), cell_h: mix(a.cell_h, b.cell_h), visual: mix(a.visual, b.visual) }
}

/// Size of the file icons at zoom position `z` in percent of the default view.
/// Icon size at zoom `z`, in design px: what the view size is shown as, so
/// that it does not read like the interface scale (a percentage).
pub fn zoom_px(z: f32) -> u32 {
    level_at(z).visual.round() as u32
}


/// The zoom position after `notches` wheel notches (positive = bigger).
pub fn zoom_after_wheel(z: f32, notches: f32) -> f32 {
    if !smooth_zoom() {
        let cur = zoom_to_old(z) as i32;
        let next = (cur + if notches > 0. { 1 } else { -1 }).clamp(0, OLD_LEVELS.len() as i32 - 1);
        return OLD_LEVELS[next as usize];
    }
    snap_zoom(clamp_zoom(z) + notches * ZOOM_STEP)
}

/// Zoom position of a level index saved by an older build.
pub fn zoom_from_old(index: u8) -> f32 {
    OLD_LEVELS[(index as usize).min(OLD_LEVELS.len() - 1)]
}

/// The old level index nearest to `z`, written for older builds.
pub fn zoom_to_old(z: f32) -> u8 {
    let z = clamp_zoom(z);
    let mut best = 0;
    for (i, p) in OLD_LEVELS.iter().enumerate() {
        if (p - z).abs() < (OLD_LEVELS[best] - z).abs() {
            best = i;
        }
    }
    best as u8
}

impl FilePane {
    pub fn zoom(&self) -> f32 {
        self.zoom
    }

    /// The current view level in real pixels (UI scale applied).
    pub(super) fn level(&self) -> Level {
        match self.special {
            Some(ViewMode::List) => LIST_LEVEL.scaled(),
            // Not a table; its own sizes are in `timeline.rs`.
            Some(ViewMode::Timeline) => level_at(DEFAULT_GRID_ZOOM).scaled(),
            _ => level_at(self.zoom).scaled(),
        }
    }

    /// Row height for Details and compact List rows in window px. Both
    /// rendering and hit-testing / marquee / scroll math read this same helper
    /// so pointer targets never drift; rows scale with the resolved density
    /// and keep a legible minimum (22 unscaled px). Content-search hits reserve
    /// a second line for the matched line snippet.
    pub(super) fn row_height(&self) -> f32 {
        let level = self.level();
        if !matches!(level.kind, ViewKind::Details | ViewKind::List) {
            return level.cell_h;
        }
        let base = if level.kind == ViewKind::Details
            && !self.search_snippets.is_empty()
            && self.special != Some(ViewMode::Columns)
        {
            level.cell_h.max(crate::ui::sf(44.))
        } else {
            level.cell_h
        };
        (base * self.row_height_scale).max(crate::ui::sf(22.))
    }

    /// The columns left of the list in the Columns view.
    pub fn parent_columns(&self) -> Option<Entity<crate::parent_columns::ParentColumns>> {
        self.parents.clone().filter(|_| self.search.is_none() && self.special == Some(ViewMode::Columns))
    }

    pub fn view_mode(&self) -> ViewMode {
        self.special.unwrap_or(match level_at(self.zoom).kind {
            ViewKind::Details | ViewKind::List => ViewMode::Details,
            ViewKind::Tiles => ViewMode::Cards,
            ViewKind::Icons => ViewMode::Grid,
        })
    }

    pub fn set_view_mode(&mut self, mode: ViewMode, cx: &mut Context<Self>) {
        self.auto_grid = false;
        self.timeline_chosen(mode);
        let kind = |z: f32| level_at(z).kind;
        let zoom = match mode {
            ViewMode::List | ViewMode::Timeline => self.zoom,
            ViewMode::Details | ViewMode::Columns if kind(self.zoom) == ViewKind::Details => self.zoom,
            ViewMode::Details | ViewMode::Columns => self.last_zoom[0],
            ViewMode::Cards if kind(self.zoom) == ViewKind::Tiles => self.zoom,
            ViewMode::Cards if kind(self.last_zoom[1]) == ViewKind::Tiles => self.last_zoom[1],
            ViewMode::Cards => CARDS_ZOOM,
            ViewMode::Grid if kind(self.zoom) == ViewKind::Icons => self.zoom,
            ViewMode::Grid if kind(self.last_zoom[1]) == ViewKind::Icons => self.last_zoom[1],
            ViewMode::Grid => DEFAULT_GRID_ZOOM,
        };
        self.special = None;
        self.set_zoom(zoom, cx);
        self.special = matches!(mode, ViewMode::List | ViewMode::Columns | ViewMode::Timeline).then_some(mode);
        self.parents = (mode == ViewMode::Columns).then(|| {
            let (pane, path) = (cx.entity(), self.path.clone());
            cx.new(|cx| crate::parent_columns::ParentColumns::new(&pane, path, cx))
        });
        self.ensure_grid_lines();
        self.queue_layout_save(cx);
        cx.emit(PaneEvent::Changed);
        cx.notify();
    }

    /// The "adaptive view" setting: a folder of mostly pictures and videos
    /// opens as a grid, the next ordinary one as a table again.
    pub(super) fn adapt_view(&mut self, cx: &mut Context<Self>) {
        if !crate::settings::General::get(cx).adaptive_view || self.special.is_some() || self.layout_view_saved {
            return;
        }
        let files = self.listing.entries.iter().filter(|e| !e.is_dir && !e.hidden).count();
        let media = self
            .listing
            .entries
            .iter()
            .filter(|e| !e.hidden && matches!(fs::Category::of(e), fs::Category::Image | fs::Category::Video))
            .count();
        let want = files >= 4 && media * 10 >= files * 7;
        let was_restoring = self.restoring_layout;
        self.restoring_layout = true;
        if want && !self.is_grid() {
            self.show_grid(cx);
            self.auto_grid = true;
        } else if !want && std::mem::take(&mut self.auto_grid) {
            self.show_table(cx);
        }
        self.restoring_layout = was_restoring;
    }

    pub fn is_grid(&self) -> bool {
        self.level().kind != ViewKind::Details
    }

    /// The "Table" button: back to the table at the size it last had (100%
    /// the first time), never the smallest level.
    pub fn show_table(&mut self, cx: &mut Context<Self>) {
        if self.is_grid() {
            self.set_zoom(self.last_zoom[0], cx);
        }
    }

    /// The "Tiles" button: icons at the size they last had.
    pub fn show_grid(&mut self, cx: &mut Context<Self>) {
        if !self.is_grid() {
            self.set_zoom(self.last_zoom[1], cx);
        }
    }

    /// Restores a tab's saved view, zoom and sort from `session.json` without
    /// overwriting the folder's own entry in `layouts.json`.
    pub fn restore_session_view(
        &mut self,
        zoom: Option<f32>,
        view: Option<ViewMode>,
        timeline: Option<&str>,
        sort: Option<(usize, bool)>,
        cx: &mut Context<Self>,
    ) {
        let was_restoring = self.restoring_layout;
        self.restoring_layout = true;
        if let Some(z) = zoom {
            self.set_zoom(z, cx);
        }
        if view == Some(ViewMode::Timeline) {
            self.restore_timeline(timeline.unwrap_or_default(), cx);
        } else if let Some(v) = view {
            self.set_view_mode(v, cx);
        }
        if let Some((col, desc)) = sort {
            self.set_sort_state(col, desc, cx);
        }
        self.restoring_layout = was_restoring;
    }

    pub fn set_zoom(&mut self, zoom: f32, cx: &mut Context<Self>) {
        let zoom = clamp_zoom(zoom);
        // The wheel leaves the list; the columns keep any table size.
        let left = matches!(self.special, Some(ViewMode::List | ViewMode::Timeline))
            || (self.special.is_some() && level_at(zoom).kind != ViewKind::Details);
        if left {
            self.special = None;
            self.parents = None;
        }
        if zoom != self.zoom || left {
            if left || level_at(zoom).kind != level_at(self.zoom).kind {
                self.shown += 1;
            }
            self.zoom = zoom;
            self.last_zoom[usize::from(self.is_grid())] = zoom;
            self.ensure_grid_lines();
            if let Some(r) = self.cursor {
                self.reveal_row(r, cx);
            }
            self.queue_layout_save(cx);
            cx.emit(PaneEvent::Changed);
            cx.notify();
        }
    }
}
