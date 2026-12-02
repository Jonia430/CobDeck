//! File viewer built on the gpui-kit code editor.
//!
//! `EditorState` owns the buffer, selection, scrolling, line numbers, find and
//! the context menu; this pane only supplies the file header and the read-only
//! policy. Editing plus save/dirty/etag handling is the next step, not part of
//! the first version.

use cob_fs::FileContent;
use gpui_kit::component::{
    ActiveTheme as _, h_flex,
    input::{Editor, EditorState},
    label::Label,
    v_flex,
};
use gpui_kit::prelude::*;
use gpui_kit::{Entity, Render, SharedString, Window, div, px, relative};

pub struct EditorPane {
    path: SharedString,
    title: SharedString,
    state: Entity<EditorState>,
    detail: SharedString,
    truncated: bool,
}

impl EditorPane {
    pub fn new(window: &mut Window, cx: &mut Context<Self>, content: &FileContent) -> Self {
        let name = content
            .path
            .rsplit(['/', '\\'])
            .next()
            .unwrap_or(&content.path)
            .to_string();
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
        // syntect resolves both names and extensions; the extension is the
        // most reliable token (`rs` for Rust, `toml`, `json`, ...).
        let language = content
            .path
            .rsplit_once('.')
            .map(|(_, extension)| extension.to_string())
            .unwrap_or_else(|| content.language.clone());
        let text = content.text.clone();
        let state_language = language.clone();
        let state = cx.new(move |cx| {
            let mut state = EditorState::new(window, cx)
                .default_value(text)
                .language(state_language);
            // The first version deliberately cannot mutate the file. The
            // styled `Editor` is also rendered with `.readonly(true)`; the
            // state flag additionally suppresses edit-producing commands.
            state.set_readonly(true, cx);
            state
        });
        Self {
            path: content.path.clone().into(),
            title: name.into(),
            state,
            detail: detail.into(),
            truncated: content.truncated,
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
        let fg = cx.theme().foreground;
        let truncated = self.truncated;

        v_flex()
            .size_full()
            .bg(bg)
            .text_color(fg)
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
                    .child("文件较大，仅加载前半部分")
            }))
            .child(
                div().flex_1().min_h_0().child(
                    Editor::new(&self.state)
                        .readonly(true)
                        .bordered(false)
                        .appearance(false)
                        .h(relative(1.0)),
                ),
            )
    }
}
