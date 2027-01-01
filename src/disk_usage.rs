//! The disk analyzer: a page in a tab (`disk:///<folder>`) with a map or rings
//! of what takes the space, a list of the folder, a filter and suggestions.
//!
//! `DiskView` belongs to the pane that shows the page and uses its focus
//! handle and key context, so the keys of a file list work here too. Going
//! into a folder is a navigation of the pane: back, forward and the address
//! bar behave as everywhere. The tree itself is in `disk_tree.rs`; pictures
//! are drawn off the UI thread.

use std::cell::Cell;
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, SystemTime};

use folderfox_core::treemap;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::checkbox::Checkbox;
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::{ActiveTheme as _, Disableable as _, Icon, Selectable as _, Sizable as _, WindowExt as _, h_flex, v_flex};
use gpui_kit::assets::IconName as Lucide;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use crate::disk_cleanup::{self, CleanupPlan};
use crate::disk_tree::{self, Changed, Filter, Hint, Kind, Progress, Tree};
use crate::fs;
use crate::i18n::{tr, trf};
use crate::pane::{self, FilePane};
use crate::ui::{ButtonA11y as _, CenteredDialog as _, s, sf};

#[allow(unused_imports)]
pub use folderfox_core::vpath::disk_page::{URI, is_page, page, page_of_root, target, up};

/// A saved tree younger than this is not refreshed by itself when nothing can
/// tell what changed (seconds).
const FRESH_FOR: u32 = 10 * 60;
/// How long the offer to undo a deletion stays.
const UNDO_FOR: Duration = Duration::from_secs(10);
/// Rings shown at once.
const RING_LEVELS: usize = 6;
/// Duplicates are looked for among files of this size and bigger.
const DUPLICATES_FROM: u64 = 1 << 20;

/// Ages of the last change: up to so many days.
const AGES: [(u32, &str, u32); 5] = [
    (30, "Месяц", 0xD9713C),
    (182, "Полгода", 0xD2A03E),
    (365, "Год", 0x8FA84C),
    (730, "Два года", 0x4F9A94),
    (u32::MAX, "Дольше", 0x5873A8),
];

fn age_of(newest: u32, now: u32) -> usize {
    let days = now.saturating_sub(newest) / 86_400;
    if newest == 0 { AGES.len() - 1 } else { AGES.iter().position(|a| days <= a.0).unwrap_or(AGES.len() - 1) }
}

fn kind_look(k: Kind) -> (&'static str, u32) {
    match k {
        Kind::Games => ("Игры", 0x8A70CC),
        Kind::Video => ("Видео", 0x4C8BD0),
        Kind::Photo => ("Фото", 0x3FA796),
        Kind::Audio => ("Музыка", 0xC97A9E),
        Kind::Documents => ("Документы", 0xCFA046),
        Kind::Archives => ("Архивы", 0xBF6C43),
        Kind::Backups => ("Резервные копии", 0x96865F),
        Kind::Projects => ("Проекты", 0x6CA650),
        Kind::Programs => ("Программы", 0x5C70BE),
        Kind::System => ("Система", 0x74808F),
        Kind::Other => ("Остальное", 0x656C76),
    }
}

fn hint_look(h: Hint) -> &'static str {
    match h {
        Hint::NodeModules => "Папки node_modules",
        Hint::Caches => "Кэши программ",
        Hint::Temp => "Временные файлы",
        Hint::WindowsOld => "Прошлая версия Windows",
        Hint::Huge => "Файлы больше 1 ГБ",
        Hint::Untouched => "Не менялись два года",
        Hint::Images => "Архивы и образы дисков",
        Hint::Duplicates => "Одинаковые файлы",
    }
}

#[derive(Clone, Copy, PartialEq)]
enum Shape {
    Map,
    Rings,
}

#[derive(Clone, Copy, PartialEq)]
enum Tint {
    Kind,
    Age,
}

/// What stands out in the picture; the rest is faint.
#[derive(Clone, PartialEq)]
enum Lit {
    All,
    Nodes(Arc<Vec<usize>>),
    Kind(Kind),
    Age(usize),
}

fn lit_key(lit: &Lit) -> Option<u16> {
    match lit {
        Lit::Kind(kind) => Some(*kind as u8 as u16),
        Lit::Age(index) => Some(0x8000 | (*index as u16)),
        _ => None,
    }
}

enum Drawn {
    Map(treemap::Map),
    Rings(treemap::Rings),
}

struct Picture {
    image: Arc<RenderImage>,
    drawn: Drawn,
    /// Device pixels per layout pixel it was drawn with.
    scale: f32,
    /// The folder and the tree it shows.
    at: usize,
    tree: Arc<Tree>,
    /// Ground color of the picture, for dimming non-hovered categories.
    ground: u32,
    /// Map blocks as (category key, layout rect `[x0, y0, x1, y1]`).
    blocks: Arc<Vec<(u16, [f32; 4])>>,
}

/// Bytes by kind and by age of the folder on screen.
#[derive(Default, Clone)]
struct Facts {
    kinds: Vec<(Kind, u64)>,
    ages: [u64; AGES.len()],
}

/// What the picture was asked to look like; another wish makes a new one.
#[derive(Clone, PartialEq)]
struct Wish {
    tree: usize,
    at: usize,
    size: (u32, u32),
    shape: Shape,
    tint: Tint,
    lit: Lit,
    /// Rings have no outlines: the selection is part of the picture.
    selected: Vec<usize>,
    ground: u32,
}

struct Scan {
    progress: Arc<Progress>,
    _task: Task<()>,
}

impl Drop for Scan {
    fn drop(&mut self) {
        self.progress.stop.store(true, Ordering::Relaxed);
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Tab {
    Overview,
    Cleanup(disk_cleanup::Category),
}

fn category_label(category: disk_cleanup::Category) -> &'static str {
    match category {
        disk_cleanup::Category::Big => tr("Крупные файлы"),
        disk_cleanup::Category::Empty => tr("Пустые папки"),
        disk_cleanup::Category::Junk => tr("Временный мусор"),
        disk_cleanup::Category::Leftovers => tr("Хвосты программ"),
    }
}

struct CategoryScan {
    stop: Arc<AtomicBool>,
    _task: Task<()>,
}

impl Drop for CategoryScan {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
    }
}

/// The parts of a finished tree that are walked before the view can show it.
struct PreparedTree {
    selected: Vec<usize>,
    at: usize,
    hints: Vec<(Hint, Vec<usize>, u64)>,
    children: Arc<Vec<usize>>,
}

/// Walks the new tree off the UI thread: remaps the selection from `old`,
/// finds the folder on screen, collects hints and the children of that folder.
fn prepare_tree(tree: &Tree, old: Option<&Tree>, dir: Option<&Path>, selected: &[usize]) -> PreparedTree {
    let selected = match old {
        Some(old) => selected
            .iter()
            .filter_map(|&id| {
                let path = old.path(id);
                let new = tree.nearest(&path);
                (!old.node(id).is_small() && tree.path(new) == path).then_some(new)
            })
            .collect(),
        None => selected.to_vec(),
    };
    let mut at = dir.map_or(0, |d| tree.nearest(d));
    while !tree.node(at).is_dir() {
        at = tree.parent(at).unwrap_or(0);
    }
    let hints = disk_tree::hints(tree, disk_tree::now());
    let children = Arc::new(tree.children(at).collect());
    PreparedTree { selected, at, hints, children }
}

/// A place offered on the first page besides the drives.
struct Spot {
    name: String,
    /// A folder to analyze, or a disk image to show in its folder.
    path: PathBuf,
    image: Option<u64>,
}

pub struct DiskView {
    pane: WeakEntity<FilePane>,
    focus: FocusHandle,
    /// The folder on screen; `None` for the drives.
    dir: Option<PathBuf>,
    tree: Option<Arc<Tree>>,
    at: usize,
    scan: Option<Scan>,
    /// Folders that changed during a scan: looked at after it.
    late: HashSet<PathBuf>,
    failed: bool,
    shape: Shape,
    tint: Tint,
    filter: Option<Entity<InputState>>,
    query: Filter,
    /// What the filter or a suggestion found, the biggest first.
    found: Option<Arc<Vec<usize>>>,
    hint: Option<Hint>,
    hints: Vec<(Hint, Vec<usize>, u64)>,
    duplicates: Option<Vec<Vec<usize>>>,
    hashing: Option<Scan>,
    lit: Lit,
    /// Row of the list the keys move from.
    cursor: Option<usize>,
    selected: Vec<usize>,
    hover: Option<usize>,
    /// Category under the pointer in the legend or picture, dimming the others.
    hover_cat: Option<Lit>,
    /// The secondary category breakdown starts collapsed to give the map room.
    legend_open: bool,
    picture: Option<Picture>,
    retired_pictures: Vec<Arc<RenderImage>>,
    facts: Facts,
    wish: Option<Wish>,
    _draw: Option<Task<()>>,
    /// The picture area in the window.
    area: Rc<Cell<Bounds<Pixels>>>,
    scroll: UniformListScrollHandle,
    smooth: crate::motion::SmoothScroll,
    cleanup_report: Option<disk_cleanup::CleanupOutcome>,
    cleaning: bool,
    /// What was moved to the Recycle Bin a moment ago.
    undo: Option<(Vec<PathBuf>, SystemTime, u64, Task<()>)>,
    tab: Tab,
    category_items: Vec<disk_cleanup::CleanupEntry>,
    category_selected: HashSet<PathBuf>,
    category_loading: bool,
    category_scan: Option<CategoryScan>,
    category_gen: u64,
    drives: Vec<fs::DriveInfo>,
    spots: Vec<Spot>,
    dup_set: Arc<HashSet<usize>>,
    children_rows: Arc<Vec<usize>>,
    filter_gen: u64,
    #[cfg(test)]
    rescan_count: usize,
    _filter_task: Option<Task<()>>,
    _subs: Vec<Subscription>,
}

impl DiskView {
    pub fn new(pane: WeakEntity<FilePane>, focus: FocusHandle, path: &Path, cx: &mut Context<Self>) -> Self {
        let ui = crate::settings::General::get(cx).ui;
        let mut view = Self {
            pane,
            focus,
            #[cfg(test)]
            rescan_count: 0,
            dir: None,
            tree: None,
            at: 0,
            scan: None,
            late: HashSet::new(),
            failed: false,
            shape: if ui.disk_rings { Shape::Rings } else { Shape::Map },
            tint: if ui.disk_by_age { Tint::Age } else { Tint::Kind },
            filter: None,
            query: Filter::default(),
            found: None,
            hint: None,
            hints: Vec::new(),
            duplicates: None,
            hashing: None,
            lit: Lit::All,
            cursor: None,
            selected: Vec::new(),
            hover: None,
            hover_cat: None,
            legend_open: false,
            picture: None,
            retired_pictures: Vec::new(),
            facts: Facts::default(),
            wish: None,
            _draw: None,
            area: Default::default(),
            scroll: UniformListScrollHandle::new(),
            smooth: Default::default(),
            cleanup_report: None,
            cleaning: false,
            undo: None,
            tab: Tab::Overview,
            category_items: Vec::new(),
            category_selected: HashSet::new(),
            category_loading: false,
            category_scan: None,
            category_gen: 0,
            drives: Vec::new(),
            spots: Vec::new(),
            dup_set: Arc::default(),
            children_rows: Arc::default(),
            filter_gen: 0,
            _filter_task: None,
            _subs: Vec::new(),
        };
        view.show(path, cx);
        view
    }

    /// The pane went to another page.
    pub fn show(&mut self, path: &Path, cx: &mut Context<Self>) {
        self.dir = target(path);
        self.tab = Tab::Overview;
        self.category_scan = None;
        self.category_items.clear();
        self.category_selected.clear();
        self.category_loading = false;
        self.category_gen = self.category_gen.wrapping_add(1);
        self.selected.clear();
        self.cursor = None;
        self.hover = None;
        self.hover_cat = None;
        let Some(dir) = self.dir.clone() else {
            self.scan = None;
            self.load_places(cx);
            cx.notify();
            return;
        };
        let known = self.tree.as_ref().filter(|t| dir.starts_with(&t.root)).map(|t| (t.nearest(&dir), t.clone()));
        match known {
            Some((at, tree)) if tree.path(at) == dir && tree.node(at).is_dir() => {
                self.at = at;
                self.children_rows = Arc::new(tree.children(at).collect());
                self.scroll.scroll_to_item(0, ScrollStrategy::Top);
            }
            // Inside the known tree, but newer than it.
            Some((at, tree)) => {
                self.at = at;
                self.children_rows = Arc::new(tree.children(at).collect());
                self.start(tree.root.clone(), Some((tree.clone(), Changed::Under(tree.path(at)))), cx);
            }
            None => self.open(dir, cx),
        }
        cx.notify();
    }

    /// Opens a folder: the saved tree at once, then what changed since.
    fn open(&mut self, dir: PathBuf, cx: &mut Context<Self>) {
        self.forget_tree();
        self.scan = None;
        let progress = Arc::new(Progress::default());
        let task = cx.spawn({
            let dir = dir;
            async move |this, cx| {
                let wanted = dir.clone();
                let saved = cx
                    .background_spawn(async move {
                        // The tree of a drive also answers for its folders.
                        let tree = dir.ancestors().find_map(Tree::load)?;
                        let at = tree.nearest(&dir);
                        (tree.path(at) == dir).then(|| {
                            let changed = tree.changed_since();
                            (tree, changed)
                        })
                    })
                    .await;
                let saved = match saved {
                    Some((tree, changed)) => {
                        let Ok((old_tree, selected, leaf)) =
                            this.update(cx, |v, _| (v.tree.clone(), v.selected.clone(), v.dir.clone()))
                        else {
                            return;
                        };
                        let (tree, prepared) = cx
                            .background_spawn(async move {
                                let prepared =
                                    prepare_tree(&tree, old_tree.as_deref(), leaf.as_deref(), &selected);
                                (tree, prepared)
                            })
                            .await;
                        Some((tree, changed, prepared))
                    }
                    None => None,
                };
                let _ = this.update(cx, |v, cx| match saved {
                    Some((tree, changed, prepared)) => {
                        let tree = Arc::new(tree);
                        let old = disk_tree::now().saturating_sub(tree.at) > FRESH_FOR;
                        v.apply_tree(tree.clone(), prepared, cx);
                        let refresh = match &changed {
                            Changed::Folders(f) => !f.is_empty(),
                            _ => old,
                        };
                        v.scan = None;
                        if refresh {
                            v.start(tree.root.clone(), Some((tree, changed)), cx);
                        }
                    }
                    None => v.start(wanted, None, cx),
                });
            }
        });
        self.scan = Some(Scan { progress, _task: task });
    }

    fn forget_tree(&mut self) {
        self.tree = None;
        self.at = 0;
        self.children_rows = Arc::default();
        self.dup_set = Arc::default();
        self.filter_gen = self.filter_gen.wrapping_add(1);
        self._filter_task = None;
        self.failed = false;
        if let Some(old) = self.picture.take() {
            self.retired_pictures.push(old.image);
        }
        self.wish = None;
        self.hints.clear();
        self.duplicates = None;
        self.hashing = None;
        self.clear_found();
    }

    fn clear_found(&mut self) {
        self.found = None;
        self.hint = None;
        self.lit = Lit::All;
    }

    fn start(&mut self, root: PathBuf, old: Option<(Arc<Tree>, Changed)>, cx: &mut Context<Self>) {
        let progress = Arc::new(Progress::default());
        self.failed = false;
        let shared = progress.clone();
        let task = cx.spawn(async move |this, cx| {
            let work = cx.background_spawn(async move {
                let skip = crate::index::unsized_paths();
                let tree = disk_tree::scan(&root, old.as_ref().map(|(t, c)| (&**t, c)), &skip, &shared)?;
                tree.save();
                Some(tree)
            });
            let mut work = std::pin::pin!(work);
            let tree = loop {
                // The counters on screen move while it runs.
                let tick = cx.background_executor().timer(Duration::from_millis(200));
                match futures::future::select(work.as_mut(), std::pin::pin!(tick)).await {
                    futures::future::Either::Left((tree, _)) => break tree,
                    futures::future::Either::Right(_) => {
                        if this.update(cx, |_, cx| cx.notify()).is_err() {
                            return;
                        }
                    }
                }
            };
            let tree = match tree {
                Some(tree) => {
                    let Ok((old_tree, selected, leaf)) =
                        this.update(cx, |v, _| (v.tree.clone(), v.selected.clone(), v.dir.clone()))
                    else {
                        return;
                    };
                    let (tree, prepared) = cx
                        .background_spawn(async move {
                            let prepared = prepare_tree(&tree, old_tree.as_deref(), leaf.as_deref(), &selected);
                            (tree, prepared)
                        })
                        .await;
                    Some((Arc::new(tree), prepared))
                }
                None => None,
            };
            let _ = this.update(cx, |v, cx| {
                v.scan = None;
                match tree {
                    Some((tree, prepared)) => v.apply_tree(tree, prepared, cx),
                    None => v.failed = v.tree.is_none(),
                }
                let late = std::mem::take(&mut v.late);
                if !late.is_empty() {
                    v.changed(late, cx);
                }
                cx.notify();
            });
        });
        self.scan = Some(Scan { progress, _task: task });
    }

    /// Shows a new tree after its walks and aggregations were done off the UI thread.
    fn apply_tree(&mut self, tree: Arc<Tree>, prepared: PreparedTree, cx: &mut Context<Self>) {
        self.selected = prepared.selected;
        self.at = prepared.at;
        self.hover = None;
        self.hover_cat = None;
        self.cursor = None;
        self.duplicates = None;
        self.dup_set = Arc::default();
        self.hashing = None;
        // Synchronously drop stale node indices from the old tree before render
        // can index into the new (possibly smaller) tree.
        self._filter_task = None;
        self.filter_gen = self.filter_gen.wrapping_add(1);
        self.found = None;
        if matches!(self.lit, Lit::Nodes(_)) {
            self.lit = Lit::All;
        }
        self.hints = prepared.hints;
        self.children_rows = prepared.children;
        self.tree = Some(tree);
        match self.hint {
            Some(h) if h != Hint::Duplicates => self.pick_hint(h, cx),
            _ if self.query.is_empty() => self.clear_found(),
            _ => self.apply_filter(cx),
        }
        cx.notify();
    }

    /// Folders changed by an operation of FolderFox.
    pub fn changed<P: AsRef<std::path::Path> + Into<PathBuf>>(&mut self, dirs: impl IntoIterator<Item = P>, cx: &mut Context<Self>) {
        let Some(tree) = self.tree.clone() else { return };
        let mine: HashSet<PathBuf> = dirs.into_iter()
            .filter(|d| crate::util::path_starts_with(d.as_ref(), &tree.root))
            .map(Into::into)
            .collect();
        if mine.is_empty() {
            return;
        }
        if self.scan.is_some() {
            self.late.extend(mine);
            return;
        }
        self.start(tree.root.clone(), Some((tree, Changed::Folders(mine))), cx);
    }

    #[cfg(test)]
    pub(crate) fn test_rescan_count(&self) -> usize {
        self.rescan_count
    }

    /// F5: reads the folder on screen again with everything inside.
    pub fn rescan(&mut self, cx: &mut Context<Self>) {
        #[cfg(test)]
        {
            self.rescan_count = self.rescan_count.wrapping_add(1);
        }
        if matches!(self.tab, Tab::Cleanup(_)) {
            if self.dir.is_some() {
                self.reload_category(cx);
            } else {
                self.load_places(cx);
            }
            cx.notify();
            return;
        }
        let Some(dir) = self.dir.clone() else {
            self.load_places(cx);
            return;
        };
        match self.tree.clone() {
            Some(tree) => self.start(tree.root.clone(), Some((tree, Changed::Under(dir))), cx),
            None => self.start(dir, None, cx),
        }
        cx.notify();
    }

    fn load_places(&mut self, cx: &mut Context<Self>) {
        cx.spawn(async move |this, cx| {
            let (drives, spots) = cx.background_spawn(async { (fs::all_drives(), spots()) }).await;
            let _ = this.update(cx, |v, cx| {
                v.drives = drives;
                v.spots = spots;
                cx.notify();
            });
        })
        .detach();
    }

    // ------------------------------------------------------------ what is found

    fn apply_filter(&mut self, cx: &mut Context<Self>) {
        self.selected.clear();
        self.cursor = None;
        self.filter_gen = self.filter_gen.wrapping_add(1);
        let rev = self.filter_gen;
        let Some(tree) = self.tree.clone() else { return };
        if self.query.is_empty() {
            self._filter_task = None;
            self.clear_found();
            cx.notify();
            return;
        }
        if self.query.duplicates && self.duplicates.is_none() {
            self.find_duplicates(cx);
        }
        let query = self.query.clone();
        let same = self.dup_set.clone();
        self.hint = None;
        let now = disk_tree::now();
        self._filter_task = Some(cx.spawn(async move |this, cx| {
            let ids = cx.background_spawn(async move { query.find(&tree, &same, now) }).await;
            let _ = this.update(cx, |v, cx| {
                if v.filter_gen != rev {
                    return;
                }
                v.set_found(ids);
                cx.notify();
            });
        }));
    }

    fn set_found(&mut self, ids: Vec<usize>) {
        // A selection from the previous filter must not survive invisibly.
        self.selected.clear();
        let ids = Arc::new(ids);
        self.lit = Lit::Nodes(ids.clone());
        self.found = Some(ids);
        self.cursor = None;
        self.scroll.scroll_to_item(0, ScrollStrategy::Top);
    }

    fn pick_hint(&mut self, hint: Hint, cx: &mut Context<Self>) {
        self.filter_gen = self.filter_gen.wrapping_add(1);
        self._filter_task = None;
        let ids = match (hint, &self.duplicates) {
            (Hint::Duplicates, None) => {
                self.find_duplicates(cx);
                Vec::new()
            }
            (Hint::Duplicates, Some(groups)) => groups.concat(),
            _ => self.hints.iter().find(|h| h.0 == hint).map(|h| h.1.clone()).unwrap_or_default(),
        };
        self.set_found(ids);
        self.hint = Some(hint);
        cx.notify();
    }

    fn find_duplicates(&mut self, cx: &mut Context<Self>) {
        let Some(tree) = self.tree.clone().filter(|_| self.hashing.is_none()) else { return };
        let progress = Arc::new(Progress::default());
        let shared = progress.clone();
        let task = cx.spawn(async move |this, cx| {
            let groups = cx
                .background_spawn(async move { disk_tree::duplicates(&tree, DUPLICATES_FROM, &shared.stop) })
                .await;
            let _ = this.update(cx, |v, cx| {
                v.dup_set = Arc::new(groups.iter().flatten().copied().collect());
                v.duplicates = Some(groups);
                v.hashing = None;
                if v.hint == Some(Hint::Duplicates) {
                    v.pick_hint(Hint::Duplicates, cx);
                } else if v.query.duplicates {
                    v.apply_filter(cx);
                }
                cx.notify();
            });
        });
        self.hashing = Some(Scan { progress, _task: task });
    }

    /// The rows of the list: what was found, or the cached children of `self.at`.
    fn rows(&self) -> Arc<Vec<usize>> {
        match &self.found {
            Some(f) => f.clone(),
            None => self.children_rows.clone(),
        }
    }

    // --------------------------------------------------------------- the picture

    fn draw(&mut self, window: &Window, ground: u32, cx: &mut Context<Self>) {
        let Some(tree) = self.tree.clone() else { return };
        let scale = window.scale_factor();
        let area = self.area.get().size;
        let mut size = (f32::from(area.width) * scale, f32::from(area.height) * scale);
        if size.0 < 8. || size.1 < 8. {
            return;
        }
        if self.shape == Shape::Rings {
            let side = size.0.min(size.1);
            size = (side, side);
        }
        let wish = Wish {
            tree: Arc::as_ptr(&tree) as usize,
            at: self.at,
            size: (size.0 as u32, size.1 as u32),
            shape: self.shape,
            tint: self.tint,
            lit: self.lit.clone(),
            selected: if self.shape == Shape::Rings { self.selected.clone() } else { Vec::new() },
            ground,
        };
        if self.wish.as_ref() == Some(&wish) {
            return;
        }
        self.wish = Some(wish.clone());
        let strip = (sf(20.) * scale).round();
        let (tint, ground) = (wish.tint, wish.ground);
        self._draw = Some(cx.spawn_in(window, async move |this, cx| {
            let (shown, at) = (tree.clone(), wish.at);
            let (drawn, pixels, facts) = cx.background_spawn(async move { picture(&tree, &wish, strip) }).await;
            let _ = this.update_in(cx, |v, window, cx| {
                v.facts = facts;
                let (w, h) = match &drawn {
                    Drawn::Map(_) => (size.0 as u32, size.1 as u32),
                    Drawn::Rings(r) => (r.size as u32, r.size as u32),
                };
                if let Some(img) = image::RgbaImage::from_raw(w, h, pixels) {
                    let image = Arc::new(RenderImage::new(vec![image::Frame::new(img)]));
                    let now = disk_tree::now();
                    let blocks: Arc<Vec<(u16, [f32; 4])>> = match &drawn {
                        Drawn::Map(map) => Arc::new(
                            map.blocks
                                .iter()
                                .map(|b| {
                                    let n = shown.node(b.id);
                                    let key = match tint {
                                        Tint::Kind => n.kind() as u8 as u16,
                                        Tint::Age => 0x8000 | age_of(n.newest, now) as u16,
                                    };
                                    (key, [b.x0 / scale, b.y0 / scale, b.x1 / scale, b.y1 / scale])
                                })
                                .collect::<Vec<_>>(),
                        ),
                        Drawn::Rings(_) => Arc::new(Vec::new()),
                    };
                    let picture = Picture { image, drawn, scale, at, tree: shown, ground, blocks };
                    if let Some(old) = v.picture.replace(picture) {
                        let _ = window.drop_image(old.image);
                    }
                }
                cx.notify();
            });
        }));
    }

    /// The node under a point of the window, if the picture is up to date.
    fn node_at(&self, pos: Point<Pixels>) -> Option<usize> {
        let p = self.picture.as_ref().filter(|p| self.is_current(p))?;
        let area = self.area.get();
        let (mut x, mut y) = (f32::from(pos.x - area.origin.x) * p.scale, f32::from(pos.y - area.origin.y) * p.scale);
        match &p.drawn {
            Drawn::Map(m) => m.hit(x, y),
            Drawn::Rings(r) => {
                x -= (f32::from(area.size.width) * p.scale - r.size) / 2.;
                y -= (f32::from(area.size.height) * p.scale - r.size) / 2.;
                r.hit(x, y)
            }
        }
    }

    fn is_current(&self, p: &Picture) -> bool {
        p.at == self.at && self.tree.as_ref().is_some_and(|t| Arc::ptr_eq(t, &p.tree))
    }

    /// Category to keep crisp while the pointer is over a legend entry or a
    /// tile of the picture; the other categories are gently dimmed.
    fn hover_category(&self) -> Option<Lit> {
        if let Some(lit) = &self.hover_cat {
            return Some(lit.clone());
        }
        let tree = self.tree.as_ref()?;
        let id = self.hover?;
        let n = tree.node(id);
        Some(match self.tint {
            Tint::Kind => Lit::Kind(n.kind()),
            Tint::Age => Lit::Age(age_of(n.newest, disk_tree::now())),
        })
    }

    /// Where a node is on the map (layout pixels): its own place, or the one
    /// around everything inside it.
    fn place_of(&self, id: usize) -> Option<[f32; 4]> {
        let p = self.picture.as_ref().filter(|p| self.is_current(p))?;
        let Drawn::Map(map) = &p.drawn else { return None };
        let found = map.frames.iter().find(|f| f.id == id).map(|f| [f.x0, f.y0, f.x1, f.y1]).or_else(|| {
            let inside = |mut b: usize| loop {
                if b == id {
                    return true;
                }
                match p.tree.parent(b) {
                    // Numbers grow with depth: past it there is nothing to find.
                    Some(up) if up >= id => b = up,
                    _ => return false,
                }
            };
            map.blocks.iter().filter(|b| inside(b.id)).fold(None, |all: Option<[f32; 4]>, b| {
                let a = all.unwrap_or([b.x0, b.y0, b.x1, b.y1]);
                Some([a[0].min(b.x0), a[1].min(b.y0), a[2].max(b.x1), a[3].max(b.y1)])
            })
        })?;
        Some(found.map(|v| v / p.scale))
    }

    // ------------------------------------------------------------------ actions

    fn with_pane(
        &self,
        window: &mut Window,
        cx: &mut Context<Self>,
        f: impl FnOnce(&mut FilePane, &mut Window, &mut Context<FilePane>) + 'static,
    ) {
        // The pane calls this view back: after the current update.
        let pane = self.pane.clone();
        window.defer(cx, move |window, cx| {
            let _ = pane.update(cx, |p, cx| f(p, window, cx));
        });
    }

    fn go(&self, to: PathBuf, window: &mut Window, cx: &mut Context<Self>) {
        self.with_pane(window, cx, move |p, window, cx| p.navigate(to, window, cx));
    }

    /// Into a folder of the picture; a file is shown in its folder.
    fn enter(&mut self, id: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(tree) = &self.tree else { return };
        if tree.node(id).is_dir() {
            let dir = tree.path(id);
            if self.found.is_some() {
                self.reset_filter(window, cx);
            }
            self.go(page_of_root(&dir), window, cx);
        } else {
            self.reveal(id, window, cx);
        }
    }

    fn reveal(&self, id: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(tree) = &self.tree else { return };
        let path = tree.path(id);
        if tree.node(id).is_small() {
            self.go(path, window, cx);
        } else if let (Some(dir), Some(name)) = (path.parent(), path.file_name()) {
            let (dir, name) = (dir.to_path_buf(), name.to_string_lossy().into_owned());
            self.with_pane(window, cx, move |p, window, cx| p.navigate_to_item(dir, name, window, cx));
        } else {
            self.go(path, window, cx);
        }
    }

    fn reset_filter(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(f) = self.filter.clone() {
            f.update(cx, |f, cx| f.set_value("", window, cx));
        }
        self.query = Filter::default();
        self.apply_filter(cx);
        cx.notify();
    }

    fn select(&mut self, id: usize, add: bool, cx: &mut Context<Self>) {
        let small = self.tree.as_ref().is_some_and(|t| t.node(id).is_small());
        match self.selected.iter().position(|s| *s == id) {
            Some(i) if add => drop(self.selected.remove(i)),
            None if add && !small => self.selected.push(id),
            _ if add => {}
            _ => self.selected = vec![id],
        }
        let row = self.rows().iter().position(|r| *r == id);
        if let Some(row) = row {
            self.cursor = Some(row);
            self.scroll.scroll_to_item(row, ScrollStrategy::Nearest);
        }
        cx.notify();
    }

    fn step(&mut self, by: isize, add: bool, cx: &mut Context<Self>) {
        let rows = self.rows();
        if rows.is_empty() {
            return;
        }
        let last = rows.len() as isize - 1;
        let to = self.cursor.map_or(if by < 0 { last } else { 0 }, |c| (c as isize + by).clamp(0, last)) as usize;
        self.cursor = Some(to);
        if add {
            if !self.selected.contains(&rows[to]) {
                self.select(rows[to], true, cx);
            }
        } else {
            self.select(rows[to], false, cx);
        }
    }

    /// The selected items without those inside other selected ones, and their
    /// size. The small files of a folder are not items.
    fn chosen(&self) -> (Vec<PathBuf>, u64) {
        let Some(tree) = &self.tree else { return Default::default() };
        let set: HashSet<usize> = self.selected.iter().copied().collect();
        let (mut paths, mut size) = (Vec::new(), 0);
        for &id in &self.selected {
            let covered = std::iter::successors(tree.parent(id), |p| tree.parent(*p)).any(|p| set.contains(&p));
            if !covered && !tree.node(id).is_small() {
                paths.push(tree.path(id));
                size += tree.node(id).size;
            }
        }
        (paths, size)
    }

    fn delete(&mut self, forever: bool, window: &mut Window, cx: &mut Context<Self>) {
        let Some(root) = self.dir.clone().filter(|_| !self.cleaning) else {
            return;
        };
        let (paths, size) = self.chosen();
        if paths.is_empty() {
            return;
        }
        let home = dirs::home_dir();
        if paths.iter().any(|p| p.parent().is_none() || Some(p) == home.as_ref()) {
            window.push_notification(tr("Эту папку целиком удалить нельзя"), cx);
            return;
        }
        self.cleaning = true;
        let selection = self.selected.clone();
        let tree = self.tree.clone();
        cx.spawn_in(window, async move |this, cx| {
            let plan = cx
                .background_spawn(async move {
                    let free = fs::space_of(&root).map(|s| s.0);
                    disk_cleanup::build_plan(&root, &paths, free)
                })
                .await;
            let _ = cx.update(|window, cx| {
                let _ = this.update(cx, |v, cx| {
                    v.cleaning = false;
                    if v.dir.as_ref() == Some(&plan.root)
                        && v.selected == selection
                        && tree
                            .as_ref()
                            .zip(v.tree.as_ref())
                            .is_some_and(|(a, b)| Arc::ptr_eq(a, b))
                    {
                        v.confirm_cleanup(plan, forever, size, window, cx);
                    }
                });
            });
        })
        .detach();
    }

    fn offer_undo(&mut self, gone: Vec<PathBuf>, since: SystemTime, size: u64, cx: &mut Context<Self>) {
        self.selected.clear();
        self.category_selected.clear();
        if cfg!(target_os = "macos") {
            // Only Finder has the information required for Put Back.
            return;
        }
        let timer = cx.spawn(async move |this, cx| {
            cx.background_executor().timer(UNDO_FOR).await;
            let _ = this.update(cx, |v, cx| {
                v.undo = None;
                cx.notify();
            });
        });
        self.undo = Some((gone, since, size, timer));
        cx.notify();
    }

    fn look(&self, window: &mut Window, cx: &mut Context<Self>) {
        let id = self.hover.or(self.selected.last().copied()).unwrap_or(self.at);
        if let Some(tree) = &self.tree {
            pane::look_at(&tree.path(id), window, cx);
        }
    }

    // ------------------------------------------------------------------- render

    fn filter_input(&mut self, window: &mut Window, cx: &mut Context<Self>) -> Entity<InputState> {
        if let Some(f) = &self.filter {
            return f.clone();
        }
        let input = cx.new(|cx| InputState::new(window, cx).placeholder(tr("Фильтр: *.mp4 >1GB")));
        self._subs.push(cx.subscribe_in(&input, window, |this, input, ev: &InputEvent, window, cx| match ev {
            InputEvent::Change => {
                this.query = Filter::parse(&input.read(cx).value());
                this.apply_filter(cx);
            }
            InputEvent::PressEnter { .. } => this.focus.focus(window, cx),
            _ => {}
        }));
        self.filter = Some(input.clone());
        input
    }
}

/// Everything slow about a picture.
fn picture(tree: &Tree, wish: &Wish, strip: f32) -> (Drawn, Vec<u8>, Facts) {
    let now = disk_tree::now();
    // The folder on screen and what is inside, by number: parents come first.
    let mut inside = vec![false; tree.len()];
    let mut kinds = [0u64; Kind::ALL.len()];
    let mut facts = Facts::default();
    inside[wish.at] = true;
    for id in wish.at + 1..tree.len() {
        if !tree.parent(id).is_some_and(|p| inside[p]) {
            continue;
        }
        inside[id] = true;
        let n = tree.node(id);
        if !n.is_dir() {
            kinds[n.kind() as usize] += n.size;
            facts.ages[age_of(n.newest, now)] += n.size;
        }
    }
    facts.kinds = Kind::ALL.into_iter().zip(kinds).filter(|k| k.1 > 0).collect();
    facts.kinds.sort_by_key(|k| std::cmp::Reverse(k.1));

    let mut lit = vec![matches!(wish.lit, Lit::All); tree.len()];
    match &wish.lit {
        Lit::All => {}
        Lit::Nodes(ids) => {
            ids.iter().for_each(|id| lit[*id] = true);
            for id in 1..lit.len() {
                lit[id] |= tree.parent(id).is_some_and(|p| lit[p]);
            }
            for id in (1..lit.len()).rev() {
                if let Some(p) = tree.parent(id).filter(|_| lit[id]) {
                    lit[p] = true;
                }
            }
        }
        Lit::Kind(_) | Lit::Age(_) => {
            for id in (0..lit.len()).rev() {
                let n = tree.node(id);
                lit[id] |= !n.is_dir()
                    && match wish.lit {
                        Lit::Kind(k) => n.kind() == k,
                        Lit::Age(a) => age_of(n.newest, now) == a,
                        _ => false,
                    };
                if let Some(p) = tree.parent(id).filter(|_| lit[id]) {
                    lit[p] = true;
                }
            }
        }
    }
    let paint = |id: usize| {
        let n = tree.node(id);
        let color = match wish.tint {
            _ if wish.selected.contains(&id) => 0xFFFFFF,
            Tint::Kind => kind_look(n.kind()).1,
            Tint::Age => AGES[age_of(n.newest, now)].2,
        };
        (color, !lit[id])
    };
    struct Sizes<'a>(&'a Tree);
    impl treemap::Source for Sizes<'_> {
        fn size(&self, id: usize) -> u64 {
            self.0.node(id).size
        }
        fn children(&self, id: usize) -> std::ops::Range<usize> {
            self.0.children(id)
        }
    }
    let (w, h) = wish.size;
    match wish.shape {
        Shape::Map => {
            let map = treemap::layout(&Sizes(tree), wish.at, w as f32, h as f32, strip);
            let px = treemap::paint_map(&map, w, h, wish.ground, &paint);
            (Drawn::Map(map), px, facts)
        }
        Shape::Rings => {
            let rings = treemap::rings(&Sizes(tree), wish.at, w as f32, RING_LEVELS);
            let px = treemap::paint_rings(&rings, wish.ground, &paint);
            (Drawn::Rings(rings), px, facts)
        }
    }
}

/// WSL distributions and the disk images of virtual machines (Windows).
fn spots() -> Vec<Spot> {
    let mut out: Vec<Spot> = crate::wsl::distros()
        .into_iter()
        .map(|name| Spot { path: crate::wsl::root_of(&name), name: format!("WSL: {name}"), image: None })
        .collect();
    if cfg!(windows)
        && let Some(local) = dirs::data_local_dir()
    {
        let mut places = vec![local.join("Docker").join("wsl")];
        for base in [local.join("Packages"), local.join("wsl")] {
            places.extend(std::fs::read_dir(base).into_iter().flatten().flatten().map(|e| e.path()));
        }
        let mut images = Vec::new();
        for p in places {
            for dir in [p.join("LocalState"), p.join("disk"), p.join("main"), p.join("data"), p] {
                for e in std::fs::read_dir(dir).into_iter().flatten().flatten() {
                    let path = e.path();
                    if path.extension().is_some_and(|x| x.eq_ignore_ascii_case("vhdx"))
                        && let Ok(m) = e.metadata()
                    {
                        images.push(Spot { name: path.display().to_string(), path, image: Some(m.len()) });
                    }
                }
            }
        }
        images.sort_by_key(|i| std::cmp::Reverse(i.image));
        out.extend(images);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::{is_page, page, page_of_root, prepare_tree, target, up};
    use core::prelude::v1::test;
    use std::path::{Path, PathBuf};

    #[test]
    #[allow(clippy::disallowed_methods)]
    fn pages_and_folders() {
        let dir = if cfg!(windows) { r"C:\Users\me" } else { "/home/me" };
        let p = page(Path::new(dir));
        assert!(is_page(&p) && is_page(Path::new("disk:///")) && !is_page(Path::new(dir)));
        assert_eq!(target(&p), Some(PathBuf::from(dir)));
        assert_eq!(target(Path::new("disk:///")), None);
        // Up to the root of the drive, then to all drives.
        let mut at = p;
        for _ in 0..2 {
            at = up(&at).unwrap();
        }
        let root = if cfg!(windows) { r"C:\" } else { "/" };
        assert_eq!(target(&at), Some(PathBuf::from(root)));
        assert_eq!(at, page_of_root(Path::new(root)));
        assert_eq!(target(&up(&at).unwrap()), None);
        assert_eq!(up(Path::new("disk:///")), None);
    }

    #[test]
    fn prepared_tree_remaps_selection_and_collects_children() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join("sub")).unwrap();
        std::fs::write(dir.path().join("sub/file.bin"), vec![0u8; 300 * 1024]).unwrap();
        let tree = crate::disk_tree::scan(
            dir.path(),
            None,
            &[],
            &crate::disk_tree::Progress::default(),
        )
        .unwrap();
        let sub = tree.nearest(&dir.path().join("sub"));
        let prepared = prepare_tree(&tree, None, Some(&dir.path().join("sub")), &[sub]);
        assert_eq!(prepared.at, sub);
        assert_eq!(prepared.selected, vec![sub]);
        assert_eq!(*prepared.children, tree.children(sub).collect::<Vec<_>>());
        // Remapping from an identical old tree keeps the selection.
        let remapped = prepare_tree(&tree, Some(&tree), Some(dir.path()), &[sub]);
        assert_eq!(remapped.at, 0);
        assert_eq!(remapped.selected, vec![sub]);
    }
}

#[path = "disk_usage_cleanup.rs"]
mod cleanup;
#[path = "disk_usage_render.rs"]
mod render;
