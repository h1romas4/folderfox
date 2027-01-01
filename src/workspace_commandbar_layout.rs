//! Width planner of the command bar: pure, testable without a window.

// Width-budget constants in design pixels (before the UI scale).
pub(super) const BAR_PADDING_PX: f32 = 16.;
pub(super) const BAR_GAP_PX: f32 = 4.;
pub(super) const ICON_BUTTON_PX: f32 = 28.;
pub(super) const SEPARATOR_PX: f32 = 9.;
pub(super) const LABEL_FONT_PX: f32 = 12.;
pub(super) const LABEL_PADDING_PX: f32 = 16.;
pub(super) const LABEL_ICON_PX: f32 = 16.;
pub(super) const LABEL_INNER_GAP_PX: f32 = 4.;
pub(super) const LABEL_CARET_PX: f32 = 12.;

pub(super) fn char_width_em(c: char) -> f32 {
    if c.is_whitespace() {
        0.30
    } else if (c as u32) >= 0x2E80 {
        1.0
    } else if c.is_ascii_lowercase() || c.is_ascii_digit() {
        0.52
    } else if c.is_ascii_uppercase() {
        0.62
    } else if c.is_ascii() {
        0.34
    } else {
        // Cyrillic and other alphabets are wider than average ASCII.
        0.60
    }
}

/// Rough width of a label at the small button font size, designed to be
/// pure and deterministic so layout decisions can be tested without a window.
pub(super) fn estimated_text_width(label: &str) -> f32 {
    label.chars().map(char_width_em).sum::<f32>().max(1.) * LABEL_FONT_PX
}

/// Estimated button width: icon-only when `label` is `None`, otherwise icon,
/// padding, actual label length and optional dropdown caret.
pub(super) fn estimated_item_width(label: Option<&str>, caret: bool) -> f32 {
    match label {
        None => ICON_BUTTON_PX,
        Some(text) => (LABEL_PADDING_PX
            + LABEL_ICON_PX
            + LABEL_INNER_GAP_PX
            + estimated_text_width(text)
            + if caret { LABEL_CARET_PX } else { 0. })
        .max(ICON_BUTTON_PX),
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum CommandBarMode {
    /// Labels on primary and secondary actions.
    Full,
    /// Labels on primary actions, secondary actions icon-only.
    PrimaryLabels,
    /// All actions icon-only.
    Icons,
    /// Primary actions icon-only, secondary actions moved to the `…` menu.
    Compact,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct CommandBarItem {
    pub label: &'static str,
    pub primary: bool,
    pub caret: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct CommandBarGroup {
    pub separator_after: bool,
    pub items: Vec<CommandBarItem>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct CommandBarGroupPlan {
    pub show: bool,
    /// Aligned with the group's items: show the label next to the icon.
    pub labels: Vec<bool>,
    /// Aligned with the group's items: moved into the overflow menu.
    pub hidden: Vec<bool>,
}

#[derive(Clone, Debug, PartialEq)]
pub(super) struct CommandBarPlan {
    pub mode: CommandBarMode,
    pub groups: Vec<CommandBarGroupPlan>,
    pub width: f32,
}

pub(super) fn plan_group(group: &CommandBarGroup, mode: CommandBarMode) -> CommandBarGroupPlan {
    let mut labels = Vec::with_capacity(group.items.len());
    let mut hidden = Vec::with_capacity(group.items.len());
    let mut show = false;
    for item in &group.items {
        let (label, hide) = match mode {
            CommandBarMode::Full => (true, false),
            CommandBarMode::PrimaryLabels => (item.primary, false),
            CommandBarMode::Icons => (false, false),
            CommandBarMode::Compact => (false, !item.primary),
        };
        labels.push(label);
        hidden.push(hide);
        show |= !hide;
    }
    CommandBarGroupPlan { show, labels, hidden }
}

pub(super) fn measure_commandbar(
    groups: &[CommandBarGroup],
    mode: CommandBarMode,
    toolbar_px: f32,
    has_more: bool,
) -> CommandBarPlan {
    let plans: Vec<CommandBarGroupPlan> = groups.iter().map(|group| plan_group(group, mode)).collect();
    let mut width = BAR_PADDING_PX;
    let mut children = 0usize;
    for (group, plan) in groups.iter().zip(plans.iter()) {
        if !plan.show {
            continue;
        }
        for (item, (&label, &hidden)) in group.items.iter().zip(plan.labels.iter().zip(plan.hidden.iter())) {
            if hidden {
                continue;
            }
            width += estimated_item_width(label.then_some(item.label), label && item.caret);
            children += 1;
        }
    }
    let overflow_button = mode == CommandBarMode::Compact && !has_more;
    let tail = has_more || overflow_button;
    for (gi, (group, plan)) in groups.iter().zip(plans.iter()).enumerate() {
        if !plan.show || !group.separator_after {
            continue;
        }
        let has_later = plans.iter().skip(gi + 1).any(|plan| plan.show);
        if has_later || tail {
            width += SEPARATOR_PX;
            children += 1;
        }
    }
    if has_more || overflow_button {
        width += ICON_BUTTON_PX;
        children += 1;
    }
    // The flexible spacer and the configurable toolbar on the right.
    children += 2;
    if children > 1 {
        width += BAR_GAP_PX * (children - 1) as f32;
    }
    width += toolbar_px.max(0.);
    CommandBarPlan { mode, groups: plans, width }
}

/// Picks the richest progressive layout that fits `avail_px` (design pixels):
/// full labels, primary labels only, icons only, then compact overflow.
pub(super) fn compute_commandbar_layout(
    avail_px: f32,
    groups: &[CommandBarGroup],
    toolbar_px: f32,
    has_more: bool,
) -> CommandBarPlan {
    let avail = if avail_px.is_finite() { avail_px.max(0.) } else { 0. };
    for mode in [CommandBarMode::Full, CommandBarMode::PrimaryLabels, CommandBarMode::Icons] {
        let plan = measure_commandbar(groups, mode, toolbar_px, has_more);
        if plan.width <= avail {
            return plan;
        }
    }
    measure_commandbar(groups, CommandBarMode::Compact, toolbar_px, has_more)
}
