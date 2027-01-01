//! Tests of the command bar layout.

use super::*;
use core::prelude::v1::test;

/// Fixed Russian labels keep width assertions independent of the UI language.
fn russian_groups() -> Vec<CommandBarGroup> {
    let item = |label: &'static str, primary: bool, caret: bool| CommandBarItem { label, primary, caret };
    vec![
        CommandBarGroup {
            separator_after: true,
            items: vec![item("Создать", true, true)],
        },
        CommandBarGroup {
            separator_after: true,
            items: vec![
                item("Вырезать", true, false),
                item("Копировать", true, false),
                item("Вставить", true, false),
                item("Переименовать", false, false),
                item("Поделиться", false, true),
                item("Удалить", true, false),
            ],
        },
        CommandBarGroup {
            separator_after: true,
            items: vec![item("Сортировка", false, true), item("Вид", false, true)],
        },
    ]
}

fn planner_groups(trash: bool) -> Vec<CommandBarGroup> {
    commandbar_groups(trash)
        .into_iter()
        .map(|group| CommandBarGroup {
            separator_after: group.separator_after,
            items: group
                .items
                .into_iter()
                .map(|item| CommandBarItem { label: item.label, primary: item.primary, caret: item.caret })
                .collect(),
        })
        .collect()
}

fn hidden_count(plan: &CommandBarPlan) -> usize {
    plan.groups.iter().flat_map(|group| group.hidden.iter()).filter(|hidden| **hidden).count()
}

fn label_count(plan: &CommandBarPlan) -> usize {
    plan.groups.iter().flat_map(|group| group.labels.iter()).filter(|show| **show).count()
}

#[test]
fn adaptive_layout_goes_full_primary_icons_then_compact() {
    let groups = russian_groups();
    let toolbar = 200.;
    let full = compute_commandbar_layout(1600., &groups, toolbar, true);
    assert_eq!(full.mode, CommandBarMode::Full);
    assert_eq!(full.groups.len(), 3);
    assert_eq!(hidden_count(&full), 0);
    assert_eq!(label_count(&full), 9);

    let medium = compute_commandbar_layout(1050., &groups, toolbar, true);
    assert_eq!(medium.mode, CommandBarMode::PrimaryLabels);
    assert_eq!(hidden_count(&medium), 0);
    // Primary labels stay; secondary actions (Rename, Share, Sort, View) are icons.
    assert_eq!(label_count(&medium), 5);

    let narrow = compute_commandbar_layout(750., &groups, toolbar, true);
    assert_eq!(narrow.mode, CommandBarMode::Icons);
    assert_eq!(hidden_count(&narrow), 0);
    assert_eq!(label_count(&narrow), 0);

    let tight = compute_commandbar_layout(320., &groups, toolbar, true);
    assert_eq!(tight.mode, CommandBarMode::Compact);
    assert_eq!(label_count(&tight), 0);
    assert_eq!(hidden_count(&tight), 4);
    assert!(tight.width < narrow.width);
    assert!(narrow.width < medium.width);
    assert!(medium.width < full.width);
    // All secondary actions can be moved into the overflow menu.
    let overflow: Vec<BarAction> = tight
        .groups
        .iter()
        .zip(commandbar_groups(false).iter())
        .flat_map(|(plan, group)| {
            plan.hidden
                .iter()
                .zip(group.items.iter())
                .filter_map(|(hidden, item)| (*hidden).then_some(item.action))
        })
        .collect();
    assert_eq!(overflow, vec![BarAction::Rename, BarAction::Share, BarAction::Sort, BarAction::View]);
}

#[test]
fn layout_boundaries_trigger_at_measured_width() {
    let groups = russian_groups();
    let toolbar = 180.;
    let full = compute_commandbar_layout(10_000., &groups, toolbar, true);
    assert_eq!(full.mode, CommandBarMode::Full);
    let just_below = compute_commandbar_layout(full.width - 1., &groups, toolbar, true);
    assert_eq!(just_below.mode, CommandBarMode::PrimaryLabels);
    let just_below_primary = compute_commandbar_layout(just_below.width - 1., &groups, toolbar, true);
    assert_eq!(just_below_primary.mode, CommandBarMode::Icons);
    let just_below_icons = compute_commandbar_layout(just_below_primary.width - 1., &groups, toolbar, true);
    assert_eq!(just_below_icons.mode, CommandBarMode::Compact);
    // Not finite falls back to the compact layout instead of panicking.
    assert_eq!(compute_commandbar_layout(f32::NAN, &groups, toolbar, true).mode, CommandBarMode::Compact);
}

#[test]
fn long_russian_labels_and_scaled_ui_need_more_room() {
    let short = vec![CommandBarGroup {
        separator_after: true,
        items: vec![
            CommandBarItem { label: "Вид", primary: true, caret: false },
            CommandBarItem { label: "Ещё", primary: false, caret: false },
        ],
    }];
    let long = vec![CommandBarGroup {
        separator_after: true,
        items: vec![
            CommandBarItem { label: "Вид", primary: true, caret: false },
            CommandBarItem {
                label: "Очень длинное название вторичной команды",
                primary: false,
                caret: false,
            },
        ],
    }];
    let short_full = compute_commandbar_layout(10_000., &short, 0., true);
    let long_full = compute_commandbar_layout(10_000., &long, 0., true);
    assert_eq!(short_full.mode, CommandBarMode::Full);
    assert!(long_full.width > short_full.width + 100.);
    let avail = short_full.width + 1.;
    assert_eq!(compute_commandbar_layout(avail, &short, 0., true).mode, CommandBarMode::Full);
    assert_eq!(compute_commandbar_layout(avail, &long, 0., true).mode, CommandBarMode::PrimaryLabels);
    // At 150% UI scaling the design budget shrinks by 1.5x.
    let scaled = compute_commandbar_layout(short_full.width / 1.5, &short, 0., true);
    assert_ne!(scaled.mode, CommandBarMode::Full);
}

#[test]
fn trash_layout_reserves_overflow_button_when_compact() {
    let groups = planner_groups(true);
    let wide = compute_commandbar_layout(1200., &groups, 0., true);
    assert_eq!(wide.mode, CommandBarMode::Full);
    assert_eq!(hidden_count(&wide), 0);
    let tight = compute_commandbar_layout(80., &groups, 0., true);
    assert_eq!(tight.mode, CommandBarMode::Compact);
    // RestoreAll, EmptyTrash, Sort, and View overflow into `cb-more`.
    assert_eq!(hidden_count(&tight), 4);
    assert_eq!(label_count(&tight), 0);
}
