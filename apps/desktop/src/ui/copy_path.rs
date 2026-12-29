//! Clickable file paths shared by the editor and diff headers.
//!
//! The surface supplies the label typography; this unit owns the interaction:
//! pointer cursor, hover highlight, tooltip, clipboard write, and the toast
//! that confirms the copy.

use gpui_kit::base::{ObservedElement, TestSupportExt as _};
use gpui_kit::component::{
    ActiveTheme as _, WindowExt as _, label::Label, notification::Notification, tooltip::Tooltip,
};
use gpui_kit::prelude::*;
use gpui_kit::{App, ClipboardItem, Div, ElementId, SharedString, Stateful, div};

use crate::i18n::tr;

/// Wrap `label` in a click target that copies `path` to the clipboard and
/// confirms it with a toast. `id` must be unique among the siblings rendered
/// in the same frame.
pub(crate) fn copy_path_control(
    id: impl Into<ElementId>,
    path: impl Into<SharedString>,
    detail: Option<SharedString>,
    label: Label,
    cx: &App,
) -> ObservedElement<Stateful<Div>> {
    let copied: SharedString = path.into();
    let full_path = copied.clone();
    let hover = cx.theme().muted;
    div()
        .id(id)
        .min_w_0()
        .rounded(cx.theme().radius)
        .cursor_pointer()
        .hover(move |style| style.bg(hover))
        .tooltip(move |window, cx| {
            let tooltip = match &detail {
                Some(detail) => format!("{}\n{full_path}\n{detail}", tr("复制路径")),
                None => format!("{}\n{full_path}", tr("复制路径")),
            };
            Tooltip::new(tooltip).build(window, cx)
        })
        .on_click(move |_, window, cx| {
            cx.write_to_clipboard(ClipboardItem::new_string(copied.to_string()));
            window.push_notification(Notification::success(tr("已复制路径")), cx);
        })
        .test_support()
        .child(label)
}
