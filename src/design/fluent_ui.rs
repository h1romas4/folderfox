//! Widgets of the WinUI presets. Each one leaves other presets untouched.

use gpui_kit::component::ActiveTheme as _;
use gpui_kit::*;

use std::sync::atomic::{AtomicU64, Ordering};

use gpui_kit::component::Theme;

use super::fluent::{CONTROL_RADIUS, NAV_ITEM_HEIGHT, OVERLAY_RADIUS};
use crate::ui::{fluent, s};

/// NavigationView item metrics for a sidebar row that is a column (`item`) or
/// a row of icon and label; selection fill and pill are `nav_selected`.
pub fn nav_item<E: Styled>(el: E) -> E {
    if !fluent() {
        return el;
    }
    let mut el = el.min_h(s(NAV_ITEM_HEIGHT)).pl(s(12.)).pr(s(8.)).rounded(s(CONTROL_RADIUS));
    el.style().justify_content = Some(JustifyContent::Center);
    el
}

/// Like `nav_item` for a single-line horizontal row.
pub fn nav_line<E: Styled>(el: E) -> E {
    if !fluent() {
        return el;
    }
    el.min_h(s(NAV_ITEM_HEIGHT)).pl(s(12.)).pr(s(8.)).rounded(s(CONTROL_RADIUS)).items_center()
}

/// Gives a selected NavigationView item its pill.
pub fn nav_selected<E: Styled + ParentElement>(el: E, selected: bool, cx: &App) -> E {
    if !fluent() || !selected {
        return el;
    }
    el.relative().child(crate::pane::selection_indicator(cx.theme().primary))
}

/// Theme changes made by `MenuScope`, which observers of the theme skip: the
/// colours and shapes are back as they were.
static SCOPED: AtomicU64 = AtomicU64::new(0);

/// True once after menus were laid out: not a change of the theme.
pub fn scoped_change(seen: &mut u64) -> bool {
    let now = SCOPED.load(Ordering::Relaxed);
    std::mem::replace(seen, now) != now
}

/// Lays `menu` out with WinUI's flyout corners: 8 px around, and so 4 px items
/// (the widget library derives both from the one control radius).
pub fn menu_scope(menu: impl IntoElement) -> MenuScope {
    MenuScope(menu.into_any_element())
}

pub struct MenuScope(AnyElement);

impl Element for MenuScope {
    type RequestLayoutState = ();
    type PrepaintState = ();

    fn id(&self) -> Option<ElementId> {
        None
    }

    fn source_location(&self) -> Option<&'static std::panic::Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, ()) {
        if !fluent() {
            return (self.0.request_layout(window, cx), ());
        }
        SCOPED.fetch_add(1, Ordering::Relaxed);
        let control = std::mem::replace(&mut Theme::global_mut(cx).radius, px(OVERLAY_RADIUS));
        let layout = self.0.request_layout(window, cx);
        Theme::global_mut(cx).radius = control;
        (layout, ())
    }

    fn prepaint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        _: Bounds<Pixels>,
        _: &mut (),
        window: &mut Window,
        cx: &mut App,
    ) {
        self.0.prepaint(window, cx);
    }

    fn paint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        _: Bounds<Pixels>,
        _: &mut (),
        _: &mut (),
        window: &mut Window,
        cx: &mut App,
    ) {
        self.0.paint(window, cx);
    }
}
