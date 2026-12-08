//! An editable file tab built on the gpui-kit code editor.
//!
//! `EditorState` owns the text, selection, undo history, scrolling, line
//! numbers, find and the context menu. This pane owns the facts about the file
//! on disk — the saved baseline, etag, encoding and line ending — and the
//! rules that keep a save from silently losing work:
//!
//! - editing marks the tab dirty, and an undo back to the saved text cleans it;
//! - a save writes through `cob-fs`'s sibling-temp-then-rename path with the
//!   expected etag, restoring the original BOM, UTF-16 endianness and EOL;
//! - an external change reloads a clean buffer and asks a dirty one;
//! - a failed etag check surfaces Reload / Force instead of overwriting.

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Instant;

use cob_fs::{FileContent, FsError, WriteResult};
use gpui_kit::assets::IconName;
use gpui_kit::base::text::{TextView, TextViewStyle};
use gpui_kit::component::Theme;
use gpui_kit::component::{
    ActiveTheme as _, Sizable as _,
    button::{Button, ButtonVariants as _},
    h_flex,
    input::{Editor, EditorState, InputEvent},
    label::Label,
    v_flex,
};
use gpui_kit::prelude::*;
use gpui_kit::{
    AnyElement, App, ElementId, Entity, EventEmitter, FocusHandle, ObjectFit, Render, SharedString,
    Subscription, Window, div, px, relative,
};

use crate::backend::Backend;
use crate::editor_model::{DiskVerdict, OpenBuffer};
use crate::i18n::{tr, tr_args};
use crate::markdown::{self, ImageBases, MAX_PREVIEW_BYTES};

/// Signals the shell that the buffer's saved/clean state changed. The dirty
/// flag drives the tab title, which the shell renders, so the pane must tell
/// its parent when it flips.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EditorEvent {
    /// The dirty flag flipped.
    Changed,
    /// The file was written; Git views should refresh.
    Saved,
    /// A save finished without writing (conflict or I/O error); a close that
    /// was waiting for the write must be abandoned.
    SaveFailed,
}

/// What happened to a save request. A remote write finishes on a later frame.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SaveOutcome {
    Saved,
    Failed,
    Pending,
}

impl EventEmitter<EditorEvent> for EditorPane {}

pub struct EditorPane {
    path: SharedString,
    title: SharedString,
    state: Entity<EditorState>,
    pane_focus: FocusHandle,
    backend: Backend,
    buffer: OpenBuffer,
    /// Cached [`OpenBuffer::is_dirty`] so the tab title does not walk the text
    /// every frame.
    dirty: bool,
    /// Binary, image or truncated content cannot be written back safely.
    read_only: bool,
    /// The file is a raster/SVG image: render it instead of text.
    image: bool,
    /// Non-image binary content: show a hint instead of an empty editor.
    binary: bool,
    /// Absolute path of the file on disk, used by the image element.
    abs_path: PathBuf,
    /// Directory relative image links in a Markdown preview resolve from.
    base_dir: Option<PathBuf>,
    /// The workspace root that bounds those image links.
    root: Option<PathBuf>,
    /// A `.md`/`.markdown` file can switch between editing and preview.
    markdown: bool,
    preview: bool,
    detail: SharedString,
    truncated: bool,
    /// The disk moved while the buffer was dirty; the user chooses Reload or
    /// Keep.
    external_dirty: bool,
    /// `stat` signature that raised [`Self::external_dirty`], so Keep can
    /// acknowledge exactly that version.
    external_signature: Option<(u64, u64)>,
    /// A version the user chose to keep editing against; re-detecting the same
    /// `stat` must not raise the banner again.
    acknowledged_disk: Option<(u64, u64)>,
    /// The last save hit a stale etag and offers Reload / Force.
    conflict: bool,
    error: Option<SharedString>,
    bytes: u64,
    /// A remote save is in flight; another request is ignored instead of
    /// racing the first one.
    saving: bool,
    opened_at: Instant,
    first_paint_logged: bool,
    _state_sub: Subscription,
}

impl EditorPane {
    pub fn new(
        window: &mut Window,
        cx: &mut Context<Self>,
        content: &FileContent,
        backend: Backend,
    ) -> Self {
        let name = content
            .path
            .rsplit(['/', '\\'])
            .next()
            .unwrap_or(&content.path)
            .to_string();
        let detail = describe(content);
        // syntect resolves both names and extensions; the extension is the
        // most reliable token (`rs` for Rust, `toml`, `json`, ...).
        let language = content
            .path
            .rsplit_once('.')
            .map(|(_, extension)| extension.to_string())
            .unwrap_or_else(|| content.language.clone());
        // A truncated read holds only the first TEXT_LIMIT bytes; saving it
        // back would destroy the rest of the file, so it is never writable.
        let read_only = content.binary || content.truncated;
        let markdown = matches!(
            content
                .path
                .rsplit_once('.')
                .map(|(_, extension)| extension.to_ascii_lowercase())
                .as_deref(),
            Some("md" | "markdown" | "mdx")
        );
        let base_dir = content.abs_path.parent().map(std::path::Path::to_path_buf);
        let text = content.text.clone();
        let state_language = language.clone();
        let state = {
            // Reborrow so the `move` closure does not consume the caller's
            // `&mut Window`; `cx.new` calls it synchronously.
            let window = &mut *window;
            cx.new(move |cx| {
                let mut state = EditorState::new(window, cx)
                    .default_value(text)
                    .language(state_language);
                if read_only {
                    state.set_readonly(true, cx);
                }
                state
            })
        };
        let state_sub = cx.subscribe_in(
            &state,
            window,
            |this, _state, event: &InputEvent, _window, cx| {
                if matches!(event, InputEvent::Change) {
                    this.refresh_dirty(cx);
                }
            },
        );
        Self {
            path: content.path.clone().into(),
            title: name.into(),
            state,
            pane_focus: cx.focus_handle(),
            backend,
            buffer: OpenBuffer::from_content(content),
            dirty: false,
            read_only,
            image: content.image,
            binary: content.binary && !content.image,
            abs_path: content.abs_path.clone(),
            base_dir,
            root: content.root.clone(),
            markdown,
            preview: false,
            detail: detail.into(),
            truncated: content.truncated,
            external_dirty: false,
            external_signature: None,
            acknowledged_disk: None,
            conflict: false,
            error: None,
            bytes: content.size,
            saving: false,
            opened_at: Instant::now(),
            first_paint_logged: false,
            _state_sub: state_sub,
        }
    }

    pub fn title(&self) -> SharedString {
        self.title.clone()
    }

    pub fn path(&self) -> &SharedString {
        &self.path
    }

    /// Follow a rename of the file or one of its parent directories.
    ///
    /// The buffer, its saved baseline and its etag move with the entry, so a
    /// dirty tab keeps its text and becomes savable at the new path. Returns
    /// whether this editor was affected.
    pub(crate) fn retarget(&mut self, from: &str, to: &str, cx: &mut Context<Self>) -> bool {
        let path = self.path.to_string();
        let new_path = if path == from {
            to.to_string()
        } else if let Some(rest) = path
            .strip_prefix(from)
            .and_then(|rest| rest.strip_prefix('/'))
        {
            format!("{to}/{rest}")
        } else {
            return false;
        };
        if new_path == path {
            return false;
        }
        self.title = new_path
            .rsplit(['/', '\\'])
            .next()
            .unwrap_or(&new_path)
            .to_string()
            .into();
        self.markdown = matches!(
            new_path
                .rsplit_once('.')
                .map(|(_, extension)| extension.to_ascii_lowercase())
                .as_deref(),
            Some("md" | "markdown" | "mdx")
        );
        self.path = new_path.clone().into();
        if let Some(root) = &self.root {
            // `root` only exists for a local workspace; a remote editor keeps
            // its display-only absolute path untouched.
            let abs_path = root.join(&new_path);
            self.base_dir = abs_path.parent().map(std::path::Path::to_path_buf);
            self.abs_path = abs_path;
        }
        cx.notify();
        true
    }

    pub fn is_dirty(&self) -> bool {
        self.dirty
    }

    pub fn focus(&self, window: &mut Window, cx: &mut App) {
        if self.preview {
            self.pane_focus.focus(window, cx);
        } else {
            self.state.update(cx, |state, cx| state.focus(window, cx));
        }
    }

    /// Toggle the rendered Markdown view. Files without Markdown handling
    /// leave the shortcut untouched.
    pub(crate) fn toggle_markdown_preview(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if !self.markdown {
            return false;
        }
        self.preview = !self.preview;
        self.focus(window, cx);
        cx.notify();
        true
    }

    fn refresh_dirty(&mut self, cx: &mut Context<Self>) {
        let state = self.state.read(cx);
        let text = state.text();
        let dirty = self.buffer.differs(text.len(), text.chars());
        if dirty != self.dirty {
            self.dirty = dirty;
            cx.emit(EditorEvent::Changed);
            cx.notify();
        }
    }

    /// Write the buffer back. `force` skips the etag precondition after the
    /// user picked Force on a conflict. Returns whether the file was written.
    pub fn save(
        &mut self,
        _window: &mut Window,
        cx: &mut Context<Self>,
        force: bool,
    ) -> SaveOutcome {
        if self.read_only {
            return SaveOutcome::Saved;
        }
        // A remote write is already in flight; do not let a second dialog or
        // a Ctrl+S race it.
        if self.saving {
            return SaveOutcome::Pending;
        }
        let text = self.state.read(cx).text().to_string();
        let encoding = self.buffer.encoding;
        let eol = self.buffer.eol;
        let expected = self.buffer.etag.clone();
        let reply = self.backend.write_file_encoded(
            &self.path,
            &text,
            encoding,
            eol,
            expected.as_deref(),
            force,
        );
        match reply {
            crate::backend::FsReply::Ready(result) => self.finish_save(result, cx),
            crate::backend::FsReply::Pending(receiver) => {
                self.saving = true;
                cx.spawn(async move |this, cx| {
                    let result = receiver
                        .recv()
                        .await
                        .unwrap_or_else(|_| Err(FsError::Io(tr("保存结束但没有结果").to_string())));
                    let _ = this.update(cx, |this, cx| {
                        this.finish_save(result, cx);
                    });
                })
                .detach();
                SaveOutcome::Pending
            }
        }
    }

    fn finish_save(
        &mut self,
        result: Result<WriteResult, FsError>,
        cx: &mut Context<Self>,
    ) -> SaveOutcome {
        self.saving = false;
        match result {
            Ok(written) => {
                let text = self.state.read(cx).text().to_string();
                self.buffer.adopt_saved(&text, &written);
                self.dirty = false;
                self.conflict = false;
                self.external_dirty = false;
                self.external_signature = None;
                self.acknowledged_disk = None;
                self.error = None;
                cx.emit(EditorEvent::Saved);
                cx.notify();
                SaveOutcome::Saved
            }
            Err(FsError::Conflict { .. }) => {
                self.conflict = true;
                cx.emit(EditorEvent::SaveFailed);
                cx.notify();
                SaveOutcome::Failed
            }
            Err(error) => {
                self.error =
                    Some(tr_args("保存失败：{error}", &[("error", error.to_string())]).into());
                cx.emit(EditorEvent::SaveFailed);
                cx.notify();
                SaveOutcome::Failed
            }
        }
    }

    /// Replace the buffer with the file on disk, discarding unsaved edits.
    /// A failed read keeps the buffer and reports the error instead.
    pub fn reload_from_disk(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let reply = self.backend.read_file(&self.path);
        match reply {
            crate::backend::FsReply::Ready(result) => {
                self.apply_read(result, window, cx);
            }
            crate::backend::FsReply::Pending(receiver) => {
                cx.spawn_in(window, async move |this, cx| {
                    let result = receiver
                        .recv()
                        .await
                        .unwrap_or_else(|_| Err(FsError::Io(tr("读取结束但没有结果").to_string())));
                    let _ = this.update_in(cx, |this, window, cx| {
                        this.apply_read(result, window, cx);
                    });
                })
                .detach();
            }
        }
    }

    fn apply_read(
        &mut self,
        result: Result<FileContent, FsError>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match result {
            // A file that turned binary cannot be represented as text; keep
            // the buffer instead of replacing it with an empty one.
            Ok(content) if content.binary => {
                self.error = Some(tr("重新加载失败：文件现在是二进制").into());
                cx.notify();
            }
            Ok(content) => self.apply_content(content, window, cx),
            Err(error) => {
                self.error =
                    Some(tr_args("重新加载失败：{error}", &[("error", error.to_string())]).into());
                cx.notify();
            }
        }
    }

    fn apply_content(&mut self, content: FileContent, window: &mut Window, cx: &mut Context<Self>) {
        let cursor = self.state.read(cx).cursor();
        let text = content.text.clone();
        let cursor = clamp_char_boundary(&text, cursor);
        // A file that grew past TEXT_LIMIT was only partially read; it must
        // become read-only here too, or a save would truncate it on disk.
        let read_only = content.binary || content.truncated;
        self.state.update(cx, |state, cx| {
            state.set_value(text, window, cx);
            state.set_selected_range(cursor..cursor, cx);
            state.set_readonly(read_only, cx);
        });
        let was_dirty = self.dirty;
        self.buffer.adopt_reloaded(&content);
        self.detail = describe(&content).into();
        self.read_only = read_only;
        self.truncated = content.truncated;
        self.dirty = false;
        self.conflict = false;
        self.external_dirty = false;
        self.external_signature = None;
        self.acknowledged_disk = None;
        self.error = None;
        if was_dirty {
            cx.emit(EditorEvent::Changed);
        }
        cx.notify();
    }

    /// `stat` the file and react to an external change. Called when the tab
    /// gains focus or the window becomes active, not on a timer.
    pub fn check_external(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.read_only {
            return;
        }
        let reply = self.backend.stat(&self.path);
        match reply {
            crate::backend::FsReply::Ready(Ok(entry)) => self.apply_stat(entry, window, cx),
            crate::backend::FsReply::Ready(Err(_)) => {
                // Missing during a save's rename window is not an orphan
                // signal this phase acts on; leave the buffer alone.
            }
            crate::backend::FsReply::Pending(receiver) => {
                cx.spawn_in(window, async move |this, cx| {
                    if let Ok(Ok(entry)) = receiver.recv().await {
                        let _ = this.update_in(cx, |this, window, cx| {
                            this.apply_stat(entry, window, cx);
                        });
                    }
                })
                .detach();
            }
        }
    }

    fn apply_stat(&mut self, entry: cob_fs::Entry, window: &mut Window, cx: &mut Context<Self>) {
        let mtime = entry.mtime.unwrap_or(0);
        let size = entry.size.unwrap_or(0);
        match self.buffer.disk_verdict(mtime, size, self.dirty) {
            DiskVerdict::Unchanged => {}
            DiskVerdict::Reload => self.reload_from_disk(window, cx),
            DiskVerdict::DirtyConflict => {
                if self.acknowledged_disk == Some((mtime, size)) || self.external_dirty {
                    return;
                }
                self.external_dirty = true;
                self.external_signature = Some((mtime, size));
                cx.notify();
            }
        }
    }

    fn keep_external_edits(&mut self, cx: &mut Context<Self>) {
        self.acknowledged_disk = self.external_signature.take();
        self.external_dirty = false;
        cx.notify();
    }
}

fn describe(content: &FileContent) -> String {
    if content.image {
        tr_args("图片 · {size}", &[("size", human_size(content.size))])
    } else if content.binary {
        tr_args("二进制文件 · {size}", &[("size", human_size(content.size))])
    } else {
        tr_args(
            "{language} · {lines} 行 · {encoding} · {eol}",
            &[
                ("language", content.language.clone()),
                ("lines", content.line_count.to_string()),
                ("encoding", content.encoding.label().to_string()),
                ("eol", eol_label(content.eol).to_string()),
            ],
        )
    }
}

fn human_size(bytes: u64) -> String {
    const UNITS: [&str; 4] = ["B", "KiB", "MiB", "GiB"];
    let mut value = bytes as f64;
    let mut unit = 0;
    while value >= 1024.0 && unit + 1 < UNITS.len() {
        value /= 1024.0;
        unit += 1;
    }
    if unit == 0 {
        format!("{bytes} B")
    } else {
        format!("{value:.1} {}", UNITS[unit])
    }
}

fn eol_label(eol: cob_fs::LineEnding) -> &'static str {
    match eol {
        cob_fs::LineEnding::Lf => "LF",
        cob_fs::LineEnding::Crlf => "CRLF",
        cob_fs::LineEnding::Cr => "CR",
    }
}

fn clamp_char_boundary(text: &str, offset: usize) -> usize {
    let mut offset = offset.min(text.len());
    while offset > 0 && !text.is_char_boundary(offset) {
        offset -= 1;
    }
    offset
}

impl EditorPane {
    /// Map gpui-kit's theme tokens onto the preview's rich-text roles.
    fn preview_style(&self, theme: &Theme) -> TextViewStyle {
        TextViewStyle::default()
            .with_foreground(theme.foreground)
            .with_muted_foreground(theme.muted_foreground)
            .with_link(theme.primary)
            .with_selection(theme.selection)
            .with_code_background(theme.accent)
            .with_border(theme.border)
    }

    /// The rendered Markdown body. The source is the live editor buffer, so a
    /// preview reflects unsaved edits; images are rewritten here (not by
    /// `TextView`) so remote URLs never turn into a network request.
    fn markdown_preview(&self, cx: &mut Context<Self>) -> AnyElement {
        let text = self.state.read(cx).text().to_string();
        if text.len() > MAX_PREVIEW_BYTES {
            return v_flex()
                .flex_1()
                .items_center()
                .justify_center()
                .gap_2()
                .child(Label::new(tr("文件过大，已跳过预览")).text_sm())
                .child(
                    Label::new(tr_args(
                        "预览上限为 {limit} KiB",
                        &[("limit", (MAX_PREVIEW_BYTES / 1024).to_string())],
                    ))
                    .text_xs()
                    .text_color(cx.theme().muted_foreground),
                )
                .into_any_element();
        }
        let (source, images) = markdown::rewrite_images(
            &text,
            ImageBases {
                base_dir: self.base_dir.as_deref(),
                root: self.root.as_deref(),
            },
        );
        TextView::markdown(
            ElementId::Name(SharedString::from(format!("v1-md-preview-{}", self.path))),
            SharedString::from(source),
        )
        .style(self.preview_style(cx.theme()))
        .image_source(markdown::resolver(Arc::new(images)))
        .selectable(true)
        .scrollable(true)
        .text_sm()
        .p_4()
        .w_full()
        .flex_1()
        .min_h(px(0.0))
        .into_any_element()
    }
}

impl Render for EditorPane {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if !self.first_paint_logged {
            self.first_paint_logged = true;
            // Evidence for the P1 large-file first-frame check; documents up
            // to 64 KiB parse syntect synchronously in this paint, larger ones
            // schedule a background parse.
            log::info!(
                "1.0 editor: first paint of {} ({} B) after {} ms",
                self.path,
                self.bytes,
                self.opened_at.elapsed().as_millis()
            );
        }
        let muted = cx.theme().muted_foreground;
        let border = cx.theme().border;
        let bg = cx.theme().background;
        let fg = cx.theme().foreground;
        let warning = cx.theme().warning;
        let danger = cx.theme().danger;
        let banner_bg = cx.theme().sidebar;
        let truncated = self.truncated;
        let read_only = self.read_only;
        let dirty = self.dirty;
        let external_dirty = self.external_dirty;
        let conflict = self.conflict;
        let error = self.error.clone();

        let state_label = if read_only {
            Some(tr("只读"))
        } else if dirty {
            Some(tr("已修改"))
        } else {
            None
        };

        let key_context = if self.markdown {
            "MarkdownEditor"
        } else {
            "EditorPane"
        };
        let mut content = v_flex()
            .key_context(key_context)
            .track_focus(&self.pane_focus)
            .flex_1()
            .min_h_0()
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
                    .children(self.markdown.then(|| {
                        let preview = self.preview;
                        Button::new("v1-editor-preview")
                            .ghost()
                            .xsmall()
                            .icon(if preview {
                                IconName::FileText
                            } else {
                                IconName::Eye
                            })
                            .tooltip(if preview {
                                tr("编辑 Markdown")
                            } else {
                                tr("预览 Markdown")
                            })
                            .label(if preview { tr("编辑") } else { tr("预览") })
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.toggle_markdown_preview(window, cx);
                            }))
                    }))
                    .children(state_label.map(|label| {
                        Label::new(label).text_xs().text_color(if read_only {
                            muted
                        } else {
                            warning
                        })
                    })),
            )
            .children(truncated.then(|| {
                div()
                    .px_3()
                    .py_1()
                    .text_xs()
                    .text_color(muted)
                    .child(tr("文件较大，仅加载前半部分"))
            }));

        if let Some(error) = error {
            content = content.child(
                div()
                    .px_3()
                    .py_1()
                    .text_xs()
                    .text_color(danger)
                    .child(error),
            );
        }

        if external_dirty {
            content = content.child(
                h_flex()
                    .px_3()
                    .py_1()
                    .gap_2()
                    .items_center()
                    .bg(banner_bg)
                    .border_b_1()
                    .border_color(border)
                    .child(
                        div()
                            .flex_1()
                            .text_xs()
                            .text_color(warning)
                            .child(tr("文件已在磁盘上修改；重新加载会丢弃当前编辑。")),
                    )
                    .child(
                        Button::new("v1-editor-reload-external")
                            .secondary()
                            .xsmall()
                            .label(tr("重新加载"))
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.reload_from_disk(window, cx);
                            })),
                    )
                    .child(
                        Button::new("v1-editor-keep-external")
                            .ghost()
                            .xsmall()
                            .label(tr("保留编辑"))
                            .on_click(cx.listener(|this, _, _window, cx| {
                                this.keep_external_edits(cx);
                            })),
                    ),
            );
        }

        if conflict {
            content = content.child(
                h_flex()
                    .px_3()
                    .py_1()
                    .gap_2()
                    .items_center()
                    .bg(banner_bg)
                    .border_b_1()
                    .border_color(border)
                    .child(
                        div()
                            .flex_1()
                            .text_xs()
                            .text_color(danger)
                            .child(tr("保存冲突：文件已在磁盘上修改，未保存的内容仍保留。")),
                    )
                    .child(
                        Button::new("v1-editor-conflict-reload")
                            .secondary()
                            .xsmall()
                            .label(tr("重新加载"))
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.reload_from_disk(window, cx);
                            })),
                    )
                    .child(
                        Button::new("v1-editor-conflict-force")
                            .danger()
                            .xsmall()
                            .label(tr("强制保存"))
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.save(window, cx, true);
                            })),
                    ),
            );
        }

        let body = if self.image {
            v_flex()
                .flex_1()
                .min_h_0()
                .items_center()
                .justify_center()
                .p_4()
                .child(
                    gpui_kit::img(self.abs_path.clone())
                        .object_fit(ObjectFit::Contain)
                        .size_full()
                        .with_fallback(|| {
                            Label::new(tr("无法预览此图片"))
                                .text_sm()
                                .into_any_element()
                        }),
                )
                .into_any_element()
        } else if self.binary {
            v_flex()
                .flex_1()
                .min_h_0()
                .items_center()
                .justify_center()
                .gap_2()
                .child(Label::new(tr("二进制文件，无法以文本显示")).text_sm())
                .child(
                    Label::new(tr("该文件类型没有内置预览"))
                        .text_xs()
                        .text_color(muted),
                )
                .into_any_element()
        } else if self.preview {
            self.markdown_preview(cx)
        } else {
            div()
                .flex_1()
                .min_h_0()
                .child(
                    Editor::new(&self.state)
                        .readonly(read_only)
                        .bordered(false)
                        .appearance(false)
                        .h(relative(1.0)),
                )
                .into_any_element()
        };

        content.child(body).size_full().bg(bg).text_color(fg)
    }
}
