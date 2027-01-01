//! Stashes, tags and worktrees tabs.

use super::*;
use super::more::when;
use crate::git_data::Commit;

impl GitModal {
    pub(super) fn render_stashes(&self, diff: Option<&DiffView>, cx: &mut Context<Self>) -> AnyElement {
        let layout = self.more.layout;
        let narrow = layout == LayoutMode::Narrow;
        let stashes = &self.more.lists.stashes;
        let mut rows = Vec::new();
        for (i, stash) in stashes.iter().enumerate() {
            let (show, gone) = (stash.clone(), stash.clone());
            let run = |what: &'static str| {
                let stash = stash.clone();
                move |this: &mut Self, _: &ClickEvent, _: &mut Window, cx: &mut Context<Self>| {
                    let stash = stash.clone();
                    this.act(format!("git stash {what}…"), move |root| git_data::stash_do(root, what, &stash), cx);
                }
            };
            let btn_show = Button::new(("git-sh", i)).xsmall().label(tr("Показать")).on_click(cx.listener(
                move |this, _, _, cx| {
                    let stash = show.clone();
                    this.show(move |root| DiffView::new(stash.subject.clone(), git_data::stash_patch(root, &stash)), cx)
                },
            ));
            let btn_apply = Button::new(("git-sa", i))
                .xsmall()
                .label(tr("Применить"))
                .tooltip(tr("Вернуть изменения и оставить запись (git stash apply)"))
                .on_click(cx.listener(run("apply")));
            let btn_pop = Button::new(("git-sp", i))
                .xsmall()
                .label(tr("Вернуть изменения"))
                .tooltip(tr("Вернуть изменения и убрать запись (git stash pop)"))
                .on_click(cx.listener(run("pop")));
            let btn_drop = Button::new(("git-sd", i)).xsmall().ghost().label("×").tooltip(tr("Удалить")).on_click(cx.listener(
                move |this, _, _, cx| {
                    let stash = gone.clone();
                    this.ask_first(
                        trf("Удалить отложенное «{}»? Вернуть его будет нельзя.", &[&stash.subject]),
                        move |this, cx| {
                            let stash = stash.clone();
                            this.act("git stash drop…".into(), move |root| git_data::stash_do(root, "drop", &stash), cx)
                        },
                        cx,
                    )
                },
            ));
            let row = if narrow {
                v_flex()
                    .w_full()
                    .min_w_0()
                    .gap_1()
                    .py_0p5()
                    .child(self.line(stash.subject.clone(), when(stash.time), cx))
                    .child(
                        h_flex()
                            .w_full()
                            .flex_wrap()
                            .gap_1()
                            .items_center()
                            .child(btn_show)
                            .child(btn_apply)
                            .child(btn_pop)
                            .child(btn_drop),
                    )
            } else {
                self.line(stash.subject.clone(), when(stash.time), cx)
                    .child(btn_show)
                    .child(btn_apply)
                    .child(btn_pop)
                    .child(btn_drop)
            };
            rows.push(row);
        }
        let room = self.more.room;
        match diff {
            Some(view) if layout == LayoutMode::Wide => {
                let list_w = (self.more.inner_w * 0.42).clamp(crate::ui::sf(300.), crate::ui::sf(460.));
                h_flex()
                    .w_full()
                    .min_w_0()
                    .gap_2()
                    .items_start()
                    .child(
                        self.list_box("git-stashes", room, cx)
                            .w(px(list_w))
                            .flex_shrink_0()
                            .when(stashes.is_empty(), |d| d.child(self.nothing(tr("Ничего не отложено"), cx)))
                            .children(rows),
                    )
                    .child(div().flex_1().min_w_0().child(self.render_diff_panel_sized(view, room, cx)))
                    .into_any_element()
            }
            Some(view) if layout == LayoutMode::Medium => {
                let usable = (room - crate::ui::sf(8.)).max(crate::ui::sf(220.));
                let list_h = (usable * 0.42).max(crate::ui::sf(100.));
                let diff_h = (usable - list_h).max(crate::ui::sf(120.));
                v_flex()
                    .w_full()
                    .min_w_0()
                    .gap_2()
                    .child(
                        self.list_box("git-stashes", list_h, cx)
                            .w_full()
                            .when(stashes.is_empty(), |d| d.child(self.nothing(tr("Ничего не отложено"), cx)))
                            .children(rows),
                    )
                    .child(self.render_diff_panel_sized(view, diff_h, cx))
                    .into_any_element()
            }
            Some(view) => v_flex()
                .w_full()
                .min_w_0()
                .h(px(room))
                .gap_1p5()
                .child(self.render_diff_back_bar(cx))
                .child(self.render_diff_panel_fill(view, crate::ui::sf(150.), cx))
                .into_any_element(),
            None => self
                .list_box("git-stashes", room, cx)
                .w_full()
                .when(stashes.is_empty(), |d| d.child(self.nothing(tr("Ничего не отложено"), cx)))
                .children(rows)
                .into_any_element(),
        }
    }

    pub(super) fn render_tags(&self, cx: &mut Context<Self>) -> AnyElement {
        let narrow = self.more.layout == LayoutMode::Narrow;
        let tags = &self.more.lists.tags;
        let mut rows = Vec::new();
        for (i, tag) in tags.iter().enumerate() {
            let (show, name) = (tag.clone(), tag.name.clone());
            let short = tag.hash.get(..8).unwrap_or_default();
            let btn_show = Button::new(("git-tg", i)).xsmall().label(tr("Показать коммит")).on_click(cx.listener(
                move |this, _, _, cx| {
                    this.show_history(None, cx);
                    let commit = Commit { hash: show.hash.clone(), subject: show.name.clone(), ..Default::default() };
                    this.pick(commit, cx);
                },
            ));
            let btn_del = Button::new(("git-td", i)).xsmall().ghost().label("×").tooltip(tr("Удалить")).on_click(cx.listener(
                move |this, _, _, cx| {
                    let name = name.clone();
                    this.ask_first(
                        trf("Удалить тег «{}» на этом компьютере?", &[&name]),
                        move |this, cx| this.act_git(vec!["tag".into(), "-d".into(), name.clone()], cx),
                        cx,
                    )
                },
            ));
            let row = if narrow {
                v_flex()
                    .w_full()
                    .min_w_0()
                    .gap_1()
                    .py_0p5()
                    .child(self.line(tag.name.clone(), format!("{short} · {}", when(tag.time)), cx))
                    .child(h_flex().w_full().flex_wrap().gap_1().items_center().child(btn_show).child(btn_del))
            } else {
                self.line(tag.name.clone(), format!("{short} · {}", when(tag.time)), cx).child(btn_show).child(btn_del)
            };
            rows.push(row);
        }
        let create_btn = Button::new("git-tag-new").small().primary().flex_shrink_0().label(tr("Создать тег")).on_click(
            cx.listener(|this, _, _, cx| {
                if let Some(name) = this.new_name(cx) {
                    this.act_git(vec!["tag".into(), name], cx);
                }
            }),
        );
        let top_bar = if narrow {
            v_flex()
                .w_full()
                .min_w_0()
                .gap_1p5()
                .child(div().w_full().min_w_0().child(Input::new(&self.more.name).small()))
                .child(h_flex().w_full().child(create_btn))
        } else {
            h_flex()
                .w_full()
                .min_w_0()
                .gap_2()
                .child(div().flex_1().min_w(crate::ui::s(160.)).child(Input::new(&self.more.name).small()))
                .child(create_btn)
        };
        let list_h = (self.more.room - if narrow { crate::ui::sf(74.) } else { crate::ui::sf(40.) }).max(crate::ui::sf(120.));
        v_flex()
            .w_full()
            .min_w_0()
            .gap_2()
            .child(top_bar)
            .child(
                self.list_box("git-tags", list_h, cx)
                    .w_full()
                    .when(tags.is_empty(), |d| d.child(self.nothing(tr("Тегов нет"), cx)))
                    .children(rows),
            )
            .into_any_element()
    }

    /// A new worktree beside the repository, on the branch named.
    fn add_worktree(&mut self, cx: &mut Context<Self>) {
        let Some(name) = self.new_name(cx) else { return };
        let work = move |root: &Path| {
            let known = git_data::bytes(root, &["show-ref", "--verify", "--quiet", &format!("refs/heads/{name}")]).is_ok();
            let folder = root.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
            let path = root.with_file_name(format!("{folder}-{}", name.replace(['/', '\\', ':'], "-")));
            let path = path.to_string_lossy();
            let tail: [&str; 3] = if known { ["--", &path, &name] } else { ["-b", &name, &path] };
            git_data::text(root, &[&["worktree", "add"], &tail[..]].concat())
        };
        self.act("git worktree add…".into(), work, cx);
    }

    pub(super) fn render_trees(&self, cx: &mut Context<Self>) -> AnyElement {
        let narrow = self.more.layout == LayoutMode::Narrow;
        let mut rows = Vec::new();
        for (i, tree) in self.more.lists.trees.iter().enumerate() {
            let (open, gone) = (tree.path.clone(), tree.path.to_string_lossy().into_owned());
            let branch = if tree.branch.is_empty() { tr("без ветки").to_string() } else { tree.branch.clone() };
            let btn_open = Button::new(("git-wo", i))
                .xsmall()
                .label(tr("Открыть"))
                .on_click(move |_, _, cx| crate::workspace::open_window(vec![open.clone()], cx));
            let btn_del = (!tree.main && !tree.locked).then(|| {
                Button::new(("git-wd", i)).xsmall().ghost().label("×").tooltip(tr("Удалить")).on_click(cx.listener(
                    move |this, _, _, cx| {
                        let path = gone.clone();
                        this.ask_first(
                            trf("Удалить рабочую копию {}? Папку с несохранёнными изменениями Git не удалит.", &[&path]),
                            move |this, cx| this.act_git(vec!["worktree".into(), "remove".into(), "--".into(), path.clone()], cx),
                            cx,
                        )
                    },
                ))
            });
            let row = if narrow {
                v_flex()
                    .w_full()
                    .min_w_0()
                    .gap_1()
                    .py_0p5()
                    .child(self.line(tree.path.to_string_lossy().into_owned(), branch, cx))
                    .child(h_flex().w_full().flex_wrap().gap_1().items_center().child(btn_open).children(btn_del))
            } else {
                self.line(tree.path.to_string_lossy().into_owned(), branch, cx).child(btn_open).children(btn_del)
            };
            rows.push(row);
        }
        let create_btn = Button::new("git-tree-new")
            .small()
            .primary()
            .flex_shrink_0()
            .label(tr("Создать рабочую копию"))
            .tooltip(tr("Папка рядом с репозиторием, в которой открыта другая ветка"))
            .on_click(cx.listener(|this, _, _, cx| this.add_worktree(cx)));
        let top_bar = if narrow {
            v_flex()
                .w_full()
                .min_w_0()
                .gap_1p5()
                .child(div().w_full().min_w_0().child(Input::new(&self.more.name).small()))
                .child(h_flex().w_full().child(create_btn))
        } else {
            h_flex()
                .w_full()
                .min_w_0()
                .gap_2()
                .child(div().flex_1().min_w(crate::ui::s(160.)).child(Input::new(&self.more.name).small()))
                .child(create_btn)
        };
        let list_h = (self.more.room - if narrow { crate::ui::sf(74.) } else { crate::ui::sf(40.) }).max(crate::ui::sf(120.));
        v_flex()
            .w_full()
            .min_w_0()
            .gap_2()
            .child(top_bar)
            .child(self.list_box("git-trees", list_h, cx).w_full().children(rows))
            .into_any_element()
    }
}
