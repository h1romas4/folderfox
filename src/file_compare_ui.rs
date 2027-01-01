//! Two-file comparison modal: visual image comparison (side-by-side, split
//! curtain slider, pixel diff), line-by-line text diff, and binary SHA-256 /
//! metadata comparison.

use std::ops::Range;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};

use gpui_kit::assets::IconName as Lucide;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::diff::{
    Diff, DiffAnnotation, DiffFile, DiffLinePosition, DiffMode, DiffParseOptions, DiffSide, DiffState,
};
use gpui_kit::component::{
    ActiveTheme as _, Disableable as _, Selectable as _, Sizable as _, WindowExt as _, h_flex, v_flex,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use crate::design::{empty_state, inline_error_banner, modal_footer, modal_header};
use crate::i18n::{tr, trf};
use crate::ui::{ButtonA11y as _, CenteredDialog as _, ResizableSpec};

/// Applies syntax highlighting through the isolated preview worker, with a
/// per-installation call budget and size limits for diff fragments.
struct DiffHighlighter {
    dark: bool,
    calls: Arc<AtomicUsize>,
}

impl DiffHighlighter {
    fn new(dark: bool) -> Self {
        let calls = Arc::new(AtomicUsize::new(crate::viewers::code::DIFF_MAX_CALLS));
        Self { dark, calls }
    }

    fn is_dark(&self) -> bool {
        self.dark
    }

    fn reset(&self) {
        self.calls
            .store(crate::viewers::code::DIFF_MAX_CALLS, Ordering::Relaxed);
    }

    fn build(&self) -> impl Fn(&str, &str) -> Vec<(Range<usize>, HighlightStyle)> + Send + Sync + 'static {
        let dark = self.dark;
        let calls = self.calls.clone();
        move |language, text| {
            crate::viewers::code::highlight_language_fragment(text, language, dark, &calls)
                .into_iter()
                .map(|(range, [r, g, b], bold, italic)| {
                    let color = gpui_kit::rgb((u32::from(r) << 16) | (u32::from(g) << 8) | u32::from(b));
                    (
                        range,
                        HighlightStyle {
                            color: Some(color.into()),
                            font_weight: bold.then_some(FontWeight::BOLD),
                            font_style: italic.then_some(FontStyle::Italic),
                            ..Default::default()
                        },
                    )
                })
                .collect()
        }
    }
}

pub struct CompareFilesModal {
    left_path: PathBuf,
    right_path: PathBuf,
    left_meta: Option<FileMeta>,
    right_meta: Option<FileMeta>,
    identical: bool,
    body: CompareBody,
    only_diffs: bool,
    saving: bool,
    image_mode: ImageMode,
    curtain_pct: u8,
    closed: bool,
    diff_state: Entity<DiffState>,
    highlighter: DiffHighlighter,
    _diff_sub: Subscription,
    _task: Option<Task<()>>,
}

pub fn subtitle(left: &Path, right: &Path) -> SharedString {
    trf(
        "Слева: {}  |  Справа: {}",
        &[&crate::fs::display_name(left), &crate::fs::display_name(right)],
    )
    .into()
}

/// Builds an embeddable two-file comparison view.
pub fn open_view(left: PathBuf, right: PathBuf, cx: &mut App) -> Entity<CompareFilesModal> {
    cx.new(|cx| CompareFilesModal::new(left, right, cx))
}

pub fn open(left: PathBuf, right: PathBuf, window: &mut Window, cx: &mut App) {
    let subtitle_text = subtitle(&left, &right);
    let view = cx.new(|cx| CompareFilesModal::new(left, right, cx));
    window.open_resizable_centered(cx, ResizableSpec::design(880., 660., 560., 400.), move |dialog, _, cx| {
        let view_close = view.clone();
        let view_footer = view.clone();
        dialog
            .title(modal_header(
                Lucide::FileDiff,
                tr("Сравнение файлов"),
                Some(subtitle_text.clone()),
                cx,
            ))
            .child(view.clone())
            .footer(
                modal_footer(cx).child(div().flex_1()).child(
                    Button::new("cmp-files-close")
                        .small()
                        .label(tr("Закрыть"))
                        .on_click(move |_, window, cx| {
                            let _ = view_footer.update(cx, |v, cx| v.release_images(cx));
                            window.close_dialog(cx);
                        }),
                ),
            )
            .on_close(move |_, _, cx| {
                let _ = view_close.update(cx, |v, cx| v.release_images(cx));
            })
    });
}

fn rgba_to_render_image(mut img: image::RgbaImage) -> Arc<RenderImage> {
    for px in img.pixels_mut() {
        px.0.swap(0, 2); // RGBA -> BGRA straight alpha for GPUI
    }
    Arc::new(RenderImage::new(vec![image::Frame::new(img)]))
}

fn drop_body_images(body: CompareBody, cx: &mut App) {
    if let CompareBody::Images(pair) = body {
        cx.drop_image(pair.left_img, None);
        cx.drop_image(pair.right_img, None);
        cx.drop_image(pair.diff_img, None);
    }
}

impl CompareFilesModal {
    fn new(left_path: PathBuf, right_path: PathBuf, cx: &mut Context<Self>) -> Self {
        let l = left_path.clone();
        let r = right_path.clone();
        let task = cx.spawn(async move |this, cx| {
            let res = cx.background_executor().spawn(async move { run_compare(&l, &r) }).await;
            let _ = this.update(cx, |view, cx| {
                view.apply_compare_result(res, cx);
                cx.notify();
            });
        });
        let highlighter = DiffHighlighter::new(cx.theme().mode.is_dark());
        let hl = highlighter.build();
        let diff_state = cx.new(move |cx| DiffState::new([], cx).with_syntax_highlighter(hl));
        let _diff_sub = cx.observe(&diff_state, |_, _, cx| cx.notify());
        Self {
            left_path,
            right_path,
            left_meta: None,
            right_meta: None,
            identical: false,
            body: CompareBody::Loading,
            only_diffs: false,
            saving: false,
            image_mode: ImageMode::SideBySide,
            curtain_pct: 50,
            closed: false,
            diff_state,
            highlighter,
            _diff_sub,
            _task: Some(task),
        }
    }

    fn apply_compare_result(&mut self, res: CompareResult, cx: &mut Context<Self>) {
        if self.closed {
            drop_body_images(res.body, cx);
            return;
        }
        self.left_meta = Some(res.left);
        self.right_meta = Some(res.right);
        self.identical = res.identical;
        let files = match &res.body {
            CompareBody::Text { files, .. } => files.clone(),
            _ => Vec::new(),
        };
        let dark = cx.theme().mode.is_dark();
        let reinstall = self.highlighter.is_dark() != dark;
        if reinstall {
            self.highlighter = DiffHighlighter::new(dark);
        }
        self.highlighter.reset();
        let hl = reinstall.then(|| self.highlighter.build());
        self.diff_state.update(cx, |state, cx| {
            if let Some(hl) = hl {
                state.set_files(std::iter::empty::<DiffFile>(), cx);
                state.set_syntax_highlighter(hl, cx);
            }
            state.set_files(files, cx);
        });
        let old = std::mem::replace(&mut self.body, res.body);
        drop_body_images(old, cx);
    }

    pub(crate) fn release_images(&mut self, cx: &mut Context<Self>) {
        self.closed = true;
        self.diff_state
            .update(cx, |state, cx| state.set_files(std::iter::empty::<DiffFile>(), cx));
        let old = std::mem::replace(&mut self.body, CompareBody::Closed);
        drop_body_images(old, cx);
    }

    fn copy_hunk(
        &mut self,
        hunk_index: usize,
        direction: HunkDirection,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.saving || self.closed {
            return;
        }
        let CompareBody::Text { hunks, .. } = &self.body else {
            return;
        };
        if self.identical {
            return;
        }
        let Some(hunk) = hunks.get(hunk_index).cloned() else {
            return;
        };
        let expect = HunkExpect {
            left_sha256: self.left_meta.as_ref().and_then(|m| m.sha256.clone()),
            right_sha256: self.right_meta.as_ref().and_then(|m| m.sha256.clone()),
            left_block: hunk.left_block.clone(),
            right_block: hunk.right_block.clone(),
        };
        let (left, right) = (self.left_path.clone(), self.right_path.clone());
        self.saving = true;
        cx.notify();
        cx.spawn_in(window, async move |this, cx| {
            let left_bg = left.clone();
            let right_bg = right.clone();
            let res = cx
                .background_spawn(async move {
                    copy_hunk_to_file(&left_bg, &right_bg, &hunk, direction, &expect)?;
                    Ok::<CompareResult, String>(run_compare(&left_bg, &right_bg))
                })
                .await;
            let _ = this.update_in(cx, |this, window, cx| {
                this.saving = false;
                match res {
                    Ok(result) => this.apply_compare_result(result, cx),
                    Err(e) => window.push_notification(crate::i18n::say(&e), cx),
                }
                cx.notify();
            });
        })
        .detach();
    }
}

fn format_delta(a: u64, b: u64) -> String {
    if a == b {
        "0 B".into()
    } else if b > a {
        format!("+{}", crate::fs::format_size(b - a))
    } else {
        format!("-{}", crate::fs::format_size(a - b))
    }
}

impl Render for CompareFilesModal {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let dark = cx.theme().mode.is_dark();
        if self.highlighter.is_dark() != dark {
            self.highlighter = DiffHighlighter::new(dark);
            let hl = self.highlighter.build();
            let state = self.diff_state.clone();
            cx.defer(move |cx| {
                state.update(cx, |state, cx| state.set_syntax_highlighter(hl, cx));
            });
        }
        let theme = cx.theme();
        let fg = theme.foreground;
        let muted = theme.muted_foreground;
        let border = theme.border;
        let secondary = theme.secondary;
        let success = theme.success;
        let danger = theme.danger;
        let mono = theme.mono_font_family.clone();

        let left_name = self.left_meta.as_ref().map(|m| m.name.clone()).unwrap_or_else(|| crate::fs::display_name(&self.left_path));
        let right_name = self.right_meta.as_ref().map(|m| m.name.clone()).unwrap_or_else(|| crate::fs::display_name(&self.right_path));

        let header = h_flex()
            .gap_3()
            .px_3()
            .py_2()
            .rounded_md()
            .bg(secondary.opacity(0.35))
            .border_1()
            .border_color(border.opacity(0.6))
            .child(
                v_flex()
                    .flex_1()
                    .min_w_0()
                    .child(div().text_xs().font_weight(FontWeight::SEMIBOLD).text_color(fg).truncate().child(left_name))
                    .when_some(self.left_meta.as_ref(), |d, m| {
                        d.child(div().text_xs().font_family(mono.clone()).text_color(muted).child(crate::fs::format_size(m.size)))
                    }),
            )
            .child(
                div().text_xs().font_weight(FontWeight::MEDIUM).text_color(if self.identical { success } else { muted }).child(
                    if matches!(self.body, CompareBody::Loading) {
                        tr("Сравниваю…").to_string()
                    } else if self.identical {
                        tr("Идентичны").to_string()
                    } else if let (Some(l), Some(r)) = (&self.left_meta, &self.right_meta) {
                        format_delta(l.size, r.size)
                    } else {
                        tr("Различаются").to_string()
                    },
                ),
            )
            .child(
                v_flex()
                    .flex_1()
                    .min_w_0()
                    .items_end()
                    .child(div().text_xs().font_weight(FontWeight::SEMIBOLD).text_color(fg).truncate().child(right_name))
                    .when_some(self.right_meta.as_ref(), |d, m| {
                        d.child(div().text_xs().font_family(mono.clone()).text_color(muted).child(crate::fs::format_size(m.size)))
                    }),
            );

        let content: AnyElement = match &self.body {
            CompareBody::Loading => div()
                .size_full()
                .flex()
                .items_center()
                .justify_center()
                .text_sm()
                .text_color(muted)
                .child(tr("Загрузка и сравнение файлов…"))
                .into_any_element(),
            CompareBody::Closed => div().into_any_element(),
            CompareBody::Error(err) => div()
                .p_3()
                .child(inline_error_banner(err.clone(), cx))
                .into_any_element(),
            CompareBody::Images(pair) => {
                let left_img = pair.left_img.clone();
                let right_img = pair.right_img.clone();
                let diff_img = pair.diff_img.clone();
                let (lw, lh) = pair.left_dims;
                let (rw, rh) = pair.right_dims;
                let diff_pct = pair.diff_percent;
                let mode = self.image_mode;
                let pct = self.curtain_pct;

                let toolbar = h_flex()
                    .justify_between()
                    .items_center()
                    .gap_2()
                    .child(
                        h_flex()
                            .gap_1()
                            .child(
                                Button::new("cmp-img-side")
                                    .xsmall()
                                    .selected(mode == ImageMode::SideBySide)
                                    .label(tr("Рядом"))
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.image_mode = ImageMode::SideBySide;
                                        cx.notify();
                                    })),
                            )
                            .child(
                                Button::new("cmp-img-curtain")
                                    .xsmall()
                                    .selected(mode == ImageMode::Curtain)
                                    .label(tr("Шторка"))
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.image_mode = ImageMode::Curtain;
                                        cx.notify();
                                    })),
                            )
                            .child(
                                Button::new("cmp-img-diff")
                                    .xsmall()
                                    .selected(mode == ImageMode::Diff)
                                    .label(tr("Разница"))
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.image_mode = ImageMode::Diff;
                                        cx.notify();
                                    })),
                            ),
                    )
                    .child(
                        div()
                            .text_xs()
                            .font_family(mono.clone())
                            .text_color(muted)
                            .child(format!("{lw}×{lh} vs {rw}×{rh} · Δ {diff_pct:.2}%")),
                    );

                let stage: AnyElement = match mode {
                    ImageMode::SideBySide => h_flex()
                        .gap_2()
                        .flex_1()
                        .min_h_0()
                        .child(
                            div()
                                .flex_1()
                                .h_full()
                                .rounded_md()
                                .bg(secondary.opacity(0.35))
                                .border_1()
                                .border_color(border)
                                .flex()
                                .items_center()
                                .justify_center()
                                .overflow_hidden()
                                .child(img(left_img).max_w_full().max_h_full().object_fit(ObjectFit::Contain)),
                        )
                        .child(
                            div()
                                .flex_1()
                                .h_full()
                                .rounded_md()
                                .bg(secondary.opacity(0.35))
                                .border_1()
                                .border_color(border)
                                .flex()
                                .items_center()
                                .justify_center()
                                .overflow_hidden()
                                .child(img(right_img).max_w_full().max_h_full().object_fit(ObjectFit::Contain)),
                        )
                        .into_any_element(),
                    ImageMode::Curtain => {
                        let frac = f32::from(pct) / 100.0;
                        v_flex()
                            .flex_1()
                            .min_h_0()
                            .gap_2()
                            .child(
                                div()
                                    .relative()
                                    .w_full()
                                    .flex_1()
                                    .min_h_0()
                                    .rounded_md()
                                    .bg(secondary.opacity(0.35))
                                    .border_1()
                                    .border_color(border)
                                    .overflow_hidden()
                                    .child(
                                        div()
                                            .absolute()
                                            .inset_0()
                                            .flex()
                                            .items_center()
                                            .justify_center()
                                            .child(img(right_img).size_full().object_fit(ObjectFit::Contain)),
                                    )
                                    .child(
                                        div()
                                            .absolute()
                                            .top_0()
                                            .bottom_0()
                                            .left_0()
                                            .w(relative(frac))
                                            .overflow_hidden()
                                            .border_r_2()
                                            .border_color(theme.primary)
                                            .child(
                                                div()
                                                    // The clipped wrapper is `frac` of the stage; the
                                                    // reciprocal makes the layer itself stage-wide, so
                                                    // the left picture stays aligned with the right one.
                                                    .w(relative(if frac > 0. { 1. / frac } else { 1. }))
                                                    .h_full()
                                                    .flex()
                                                    .items_center()
                                                    .justify_center()
                                                    .child(img(left_img).size_full().object_fit(ObjectFit::Contain)),
                                            ),
                                    ),
                            )
                            .child(
                                h_flex()
                                    .items_center()
                                    .justify_center()
                                    .gap_1()
                                    .children([0u8, 25, 50, 75, 100].into_iter().map(|step| {
                                        Button::new(("cmp-curtain-step", usize::from(step)))
                                            .xsmall()
                                            .selected(pct == step)
                                            .label(format!("{step}%"))
                                            .on_click(cx.listener(move |this, _, _, cx| {
                                                this.curtain_pct = step;
                                                cx.notify();
                                            }))
                                    })),
                            )
                            .into_any_element()
                    }
                    ImageMode::Diff => div()
                        .flex_1()
                        .min_h_0()
                        .rounded_md()
                        .bg(secondary.opacity(0.35))
                        .border_1()
                        .border_color(border)
                        .flex()
                        .items_center()
                        .justify_center()
                        .overflow_hidden()
                        .child(img(diff_img).max_w_full().max_h_full().object_fit(ObjectFit::Contain))
                        .into_any_element(),
                };

                v_flex().size_full().min_h_0().gap_2().child(toolbar).child(stage).into_any_element()
            }
            CompareBody::Text { added, removed, hunks, .. } => {
                let added = *added;
                let removed = *removed;
                let has_changes = !self.diff_state.read(cx).files().is_empty();
                let split = self.diff_state.read(cx).mode() == DiffMode::Split;
                let saving = self.saving;
                let weak = cx.entity().downgrade();
                let toolbar = h_flex()
                    .justify_between()
                    .items_center()
                    .gap_2()
                    .child(
                        h_flex()
                            .gap_2()
                            .items_center()
                            .text_xs()
                            .font_family(mono.clone())
                            .child(div().text_color(success).child(format!("+{added}")))
                            .child(div().text_color(danger).child(format!("-{removed}"))),
                    )
                    .child(
                        h_flex()
                            .gap_1()
                            .items_center()
                            .child(
                                Button::new("cmp-text-prev")
                                    .xsmall()
                                    .ghost()
                                    .compact()
                                    .label("↑")
                                    .named_tooltip(tr("Предыдущая область"))
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.diff_state.update(cx, |state, cx| state.previous_change(cx));
                                        cx.notify();
                                    })),
                            )
                            .child(
                                Button::new("cmp-text-next")
                                    .xsmall()
                                    .ghost()
                                    .compact()
                                    .label("↓")
                                    .named_tooltip(tr("Следующая область"))
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.diff_state.update(cx, |state, cx| state.next_change(cx));
                                        cx.notify();
                                    })),
                            )
                            .child(
                                Button::new("cmp-text-split")
                                    .xsmall()
                                    .ghost()
                                    .selected(split)
                                    .label(tr("Рядом"))
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.diff_state.update(cx, |state, cx| {
                                            let split = state.mode() == DiffMode::Split;
                                            state.set_mode(
                                                if split { DiffMode::Unified } else { DiffMode::Split },
                                                cx,
                                            );
                                        });
                                        cx.notify();
                                    })),
                            )
                            .child(
                                Button::new("cmp-text-only-diffs")
                                    .xsmall()
                                    .selected(self.only_diffs)
                                    .label(tr("Только отличия"))
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.only_diffs = !this.only_diffs;
                                        let lines = if this.only_diffs {
                                            Some(0)
                                        } else {
                                            Some(DIFF_CONTEXT_LINES)
                                        };
                                        this.diff_state
                                            .update(cx, |state, cx| state.set_context_lines(lines, cx));
                                        cx.notify();
                                    })),
                            ),
                    );

                let body: AnyElement = if has_changes {
                    let marks = hunks
                        .iter()
                        .enumerate()
                        .map(|(i, hunk)| DiffAnnotation::line(("cmp-hunk", i), hunk.annotation.clone()));
                    Diff::new(&self.diff_state)
                        .size_full()
                        .header_visible(false)
                        .annotations(marks)
                        .render_annotation(move |mark, _window, _cx| {
                            let ix = match mark.id() {
                                ElementId::NamedInteger(_, ix) => *ix as usize,
                                _ => usize::MAX,
                            };
                            let weak_right = weak.clone();
                            let weak_left = weak.clone();
                            h_flex()
                                .px_2()
                                .py_1()
                                .gap_1()
                                .items_center()
                                .child(
                                    Button::new(("cmp-hunk-to-right", ix))
                                        .xsmall()
                                        .ghost()
                                        .compact()
                                        .disabled(saving)
                                        .label("→")
                                        .named_tooltip(tr("Скопировать блок слева направо"))
                                        .on_click(move |_, window, cx| {
                                            let _ = weak_right.update(cx, |this, cx| {
                                                this.copy_hunk(ix, HunkDirection::LeftToRight, window, cx);
                                            });
                                        }),
                                )
                                .child(
                                    Button::new(("cmp-hunk-to-left", ix))
                                        .xsmall()
                                        .ghost()
                                        .compact()
                                        .disabled(saving)
                                        .label("←")
                                        .named_tooltip(tr("Скопировать блок справа налево"))
                                        .on_click(move |_, window, cx| {
                                            let _ = weak_left.update(cx, |this, cx| {
                                                this.copy_hunk(ix, HunkDirection::RightToLeft, window, cx);
                                            });
                                        }),
                                )
                        })
                        .into_any_element()
                } else {
                    let message = if self.identical { tr("Идентичны") } else { tr("Различаются") };
                    div()
                        .size_full()
                        .flex()
                        .items_center()
                        .justify_center()
                        .child(empty_state(
                            if self.identical { Lucide::Files } else { Lucide::FileDiff },
                            message,
                            None,
                            cx,
                        ))
                        .into_any_element()
                };

                v_flex()
                    .size_full()
                    .min_h_0()
                    .gap_2()
                    .child(toolbar)
                    .child(
                        div()
                            .flex_1()
                            .min_h_0()
                            .min_w_0()
                            .rounded_md()
                            .border_1()
                            .border_color(border)
                            .overflow_hidden()
                            .child(body),
                    )
                    .into_any_element()
            }
            CompareBody::Binary => {
                let row = |label: &str, left: String, right: String| {
                    h_flex()
                        .gap_3()
                        .py_1()
                        .border_b_1()
                        .border_color(border.opacity(0.5))
                        .text_xs()
                        .child(div().w(crate::ui::s(110.)).text_color(muted).child(label.to_string()))
                        .child(div().flex_1().min_w_0().truncate().font_family(mono.clone()).text_color(fg).child(left))
                        .child(div().flex_1().min_w_0().truncate().font_family(mono.clone()).text_color(fg).child(right))
                };
                let (ls, rs) = match (&self.left_meta, &self.right_meta) {
                    (Some(l), Some(r)) => (crate::fs::format_size(l.size), crate::fs::format_size(r.size)),
                    _ => (String::new(), String::new()),
                };
                let (lh, rh) = match (&self.left_meta, &self.right_meta) {
                    (Some(l), Some(r)) => (l.sha256.clone().unwrap_or_default(), r.sha256.clone().unwrap_or_default()),
                    _ => (String::new(), String::new()),
                };
                v_flex()
                    .gap_1()
                    .p_3()
                    .rounded_md()
                    .border_1()
                    .border_color(border)
                    .child(
                        div()
                            .text_sm()
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(if self.identical { success } else { danger })
                            .pb_2()
                            .child(if self.identical {
                                tr("Бинарные файлы полностью идентичны (SHA-256 совпадает)")
                            } else {
                                tr("Бинарные файлы различаются")
                            }),
                    )
                    .child(row(tr("Размер"), ls, rs))
                    .child(row("SHA-256", lh, rh))
                    .into_any_element()
            }
        };

        v_flex()
            .size_full()
            .flex_1()
            .min_h_0()
            .gap_3()
            .w_full()
            .child(header)
            .child(div().flex_1().min_h_0().min_w_0().flex().flex_col().child(content))
    }
}

#[cfg(test)]
#[path = "file_diff_tests.rs"]
mod tests;

#[path = "file_diff.rs"]
mod file_diff;
use file_diff::*;
