//! Read-only file viewer for the first 1.0 shell.
//!
//! Editing, diffs, find and the drawer are deliberately out of the v1 scope;
//! this pane proves the tab model and the themed text surface. It renders one
//! virtualized uniform list, so large files stay scrollable.

use std::ops::Range;

use cob_fs::FileContent;
use gpui_kit::component::{ActiveTheme as _, h_flex, label::Label, v_flex};
use gpui_kit::prelude::*;
use gpui_kit::{Render, SharedString, UniformListScrollHandle, Window, div, px, uniform_list};

pub struct EditorPane {
    path: SharedString,
    title: SharedString,
    lines: Vec<SharedString>,
    detail: SharedString,
    truncated: bool,
    scroll: UniformListScrollHandle,
}

impl EditorPane {
    pub fn new(content: &FileContent) -> Self {
        let mut lines: Vec<SharedString> = content
            .text
            .split('\n')
            .map(|line| SharedString::from(line.trim_end_matches('\r')))
            .collect();
        // A file ending in a newline has an empty final line; `split` already
        // produced it, so only the fully empty file needs a row.
        if lines.is_empty() {
            lines.push("".into());
        }
        let name = content
            .path
            .rsplit(['/', '\\'])
            .next()
            .unwrap_or(&content.path);
        let detail = if content.binary {
            "二进制".to_string()
        } else {
            format!(
                "{} · {} 行 · {} · {}",
                content.language,
                content.line_count,
                content.encoding.label(),
                content.eol.as_str()
            )
        };
        Self {
            path: content.path.clone().into(),
            title: name.to_string().into(),
            lines,
            detail: detail.into(),
            truncated: content.truncated,
            scroll: UniformListScrollHandle::default(),
        }
    }

    pub fn title(&self) -> SharedString {
        self.title.clone()
    }

    pub fn path(&self) -> &SharedString {
        &self.path
    }
}

impl Render for EditorPane {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let muted = cx.theme().muted_foreground;
        let border = cx.theme().border;
        let bg = cx.theme().background;
        let line_count = self.lines.len();
        let truncated = self.truncated;
        let line_height = px(20.0);
        let gutter_width = px(52.0);

        let processor = cx.processor(move |this: &mut Self, range: Range<usize>, _window, cx| {
            let muted = cx.theme().muted_foreground;
            let mono = cx.theme().mono_font_family.clone();
            range
                .filter_map(|ix| {
                    let line = this.lines.get(ix)?;
                    Some(
                        h_flex()
                            .id(ix)
                            .h(line_height)
                            .w_full()
                            .items_center()
                            .child(
                                div()
                                    .w(gutter_width)
                                    .flex_shrink_0()
                                    .pr_2()
                                    .text_right()
                                    .text_size(px(11.0))
                                    .text_color(muted)
                                    .child(format!("{}", ix + 1)),
                            )
                            .child(
                                Label::new(line.clone())
                                    .text_size(px(12.0))
                                    .font_family(mono.clone())
                                    .whitespace_nowrap(),
                            )
                            .into_any_element(),
                    )
                })
                .collect::<Vec<_>>()
        });

        v_flex()
            .size_full()
            .bg(bg)
            .child(
                h_flex()
                    .h(px(32.0))
                    .flex_shrink_0()
                    .px_3()
                    .gap_2()
                    .items_center()
                    .border_b_1()
                    .border_color(border)
                    .child(Label::new(self.path.clone()).text_xs())
                    .child(div().flex_1())
                    .child(Label::new(self.detail.clone()).text_xs().text_color(muted))
                    .child(Label::new("只读").text_xs().text_color(muted)),
            )
            .children(truncated.then(|| {
                div()
                    .px_3()
                    .py_1()
                    .text_xs()
                    .text_color(muted)
                    .child("文件较大，仅显示前半部分")
            }))
            .child(
                div().flex_1().min_h_0().child(
                    uniform_list(
                        SharedString::from(format!("editor-lines-{}", self.path)),
                        line_count,
                        processor,
                    )
                    .size_full()
                    .track_scroll(&self.scroll),
                ),
            )
    }
}
