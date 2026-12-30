//! Multi-select and drag ordering for the terminal title-bar controls.

use gpui_kit::assets::IconName;
use gpui_kit::component::{
    ActiveTheme as _, Icon, Sizable as _, checkbox::Checkbox, h_flex, label::Label, v_flex,
};
use gpui_kit::prelude::*;
use gpui_kit::{App, Context, IntoElement, Render, SharedString, Subscription, Window, div, px};

use crate::i18n::tr;
use crate::prefs::{
    ALL_TERMINAL_TITLE_BUTTONS, Prefs, TerminalTitleButton, normalize_terminal_title_buttons,
    update,
};

#[derive(Clone)]
struct TitleButtonDrag {
    button: TerminalTitleButton,
}

struct TitleButtonDragGhost {
    label: SharedString,
}

impl Render for TitleButtonDragGhost {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .id("terminal-title-button-drag-ghost")
            .h(px(30.0))
            .px_3()
            .flex()
            .items_center()
            .rounded(cx.theme().radius_lg)
            .border_1()
            .border_color(cx.theme().primary)
            .bg(cx.theme().tab_bar)
            .text_sm()
            .child(self.label.clone())
    }
}

pub(crate) struct TerminalTitleButtonEditor {
    drop_target: Option<TerminalTitleButton>,
    _prefs_sub: Subscription,
}

impl TerminalTitleButtonEditor {
    pub(crate) fn new(cx: &mut Context<Self>) -> Self {
        let mut buttons = cx.global::<Prefs>().terminal_title_buttons.clone();
        Self {
            drop_target: None,
            _prefs_sub: cx.observe_global::<Prefs>(move |_, cx| {
                let current = &cx.global::<Prefs>().terminal_title_buttons;
                if buttons != *current {
                    buttons.clone_from(current);
                    cx.notify();
                }
            }),
        }
    }

    fn toggle(button: TerminalTitleButton, checked: bool, cx: &mut App) {
        update(cx, |prefs| {
            if checked {
                if !prefs.terminal_title_buttons.contains(&button) {
                    prefs.terminal_title_buttons.push(button);
                }
            } else {
                prefs
                    .terminal_title_buttons
                    .retain(|configured| *configured != button);
            }
            prefs.terminal_title_buttons =
                normalize_terminal_title_buttons(prefs.terminal_title_buttons.clone());
        });
    }

    fn reorder(
        &mut self,
        source: TerminalTitleButton,
        target: TerminalTitleButton,
        cx: &mut Context<Self>,
    ) {
        self.drop_target = None;
        if source == target
            || source == TerminalTitleButton::Zoom
            || target == TerminalTitleButton::Zoom
        {
            cx.notify();
            return;
        }
        update(cx, |prefs| {
            reorder_buttons(&mut prefs.terminal_title_buttons, source, target);
        });
    }
}

impl Render for TerminalTitleButtonEditor {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let configured = cx.global::<Prefs>().terminal_title_buttons.clone();
        let mut order = configured.clone();
        for button in ALL_TERMINAL_TITLE_BUTTONS {
            if !order.contains(&button) {
                order.push(button);
            }
        }

        v_flex()
            .id("terminal-title-button-editor")
            .w_full()
            .gap_1()
            .child(Label::new(tr("终端标题栏按钮")).text_sm())
            .child(
                Label::new(tr("选择常驻按钮；放大固定在最左侧，其他按钮可拖动排序"))
                    .text_xs()
                    .text_color(cx.theme().muted_foreground),
            )
            .children(order.into_iter().enumerate().map(|(index, button)| {
                let selected = configured.contains(&button);
                let label = button_label(button);
                let description = if button == TerminalTitleButton::Zoom {
                    tr("固定在标题栏最左侧")
                } else {
                    tr("勾选后常驻；拖动右侧手柄调整顺序")
                };
                let target = self.drop_target == Some(button);
                let toggle_editor = button;
                let checkbox = Checkbox::new(("terminal-title-button", index))
                    .checked(selected)
                    .on_change(move |checked, _, cx| Self::toggle(toggle_editor, *checked, cx));

                let drag = (selected && button != TerminalTitleButton::Zoom)
                    .then(|| TitleButtonDrag { button });
                let drop_enabled = selected && button != TerminalTitleButton::Zoom;
                let drag_label = label.clone();
                let drag_handle = div()
                    .id(("terminal-title-button-drag", index))
                    .flex_shrink_0()
                    .p_1()
                    .rounded(cx.theme().radius_lg)
                    .when_some(drag, |this, drag| {
                        this.on_drag(drag, move |_, _, _, cx| {
                            cx.new(|_| TitleButtonDragGhost {
                                label: drag_label.clone(),
                            })
                        })
                    })
                    .child(
                        Icon::new(if button == TerminalTitleButton::Zoom {
                            IconName::Pin
                        } else {
                            IconName::GripVertical
                        })
                        .small()
                        .text_color(cx.theme().muted_foreground),
                    );

                h_flex()
                    .id(("terminal-title-button-row", index))
                    .w_full()
                    .min_h(px(42.0))
                    .gap_3()
                    .px_2()
                    .rounded(cx.theme().radius_lg)
                    .when(target, |this| this.bg(cx.theme().tokens.secondary_hover))
                    .child(drag_handle)
                    .child(checkbox)
                    .child(
                        v_flex()
                            .flex_1()
                            .gap_0p5()
                            .child(Label::new(label).text_sm())
                            .child(
                                Label::new(description)
                                    .text_xs()
                                    .text_color(cx.theme().muted_foreground),
                            ),
                    )
                    .when(drop_enabled, |this| {
                        this.drag_over::<TitleButtonDrag>(move |this, _drag, _, cx| {
                            this.bg(cx.theme().tokens.secondary_hover)
                        })
                        .on_drop(cx.listener(
                            move |this, drag: &TitleButtonDrag, _, cx| {
                                this.reorder(drag.button, button, cx);
                            },
                        ))
                    })
            }))
    }
}

fn button_label(button: TerminalTitleButton) -> SharedString {
    match button {
        TerminalTitleButton::Zoom => tr("放大"),
        TerminalTitleButton::LineTimestamps => tr("显示行时间"),
        TerminalTitleButton::SplitRight => tr("向右分屏"),
        TerminalTitleButton::SplitDown => tr("向下分屏"),
        TerminalTitleButton::OpenWorkspace => tr("打开工作区"),
        TerminalTitleButton::Close => tr("关闭窗格"),
    }
    .into()
}

fn reorder_buttons(
    buttons: &mut Vec<TerminalTitleButton>,
    source: TerminalTitleButton,
    target: TerminalTitleButton,
) -> bool {
    if source == target
        || source == TerminalTitleButton::Zoom
        || target == TerminalTitleButton::Zoom
    {
        return false;
    }
    let Some(from) = buttons.iter().position(|button| *button == source) else {
        return false;
    };
    let Some(mut to) = buttons.iter().position(|button| *button == target) else {
        return false;
    };
    let button = buttons.remove(from);
    if from < to {
        to -= 1;
    }
    buttons.insert(to, button);
    *buttons = normalize_terminal_title_buttons(buttons.clone());
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reordering_buttons_keeps_zoom_first() {
        let mut buttons = vec![
            TerminalTitleButton::Zoom,
            TerminalTitleButton::LineTimestamps,
            TerminalTitleButton::SplitRight,
            TerminalTitleButton::Close,
        ];
        assert!(reorder_buttons(
            &mut buttons,
            TerminalTitleButton::SplitRight,
            TerminalTitleButton::LineTimestamps,
        ));
        assert_eq!(
            buttons,
            vec![
                TerminalTitleButton::Zoom,
                TerminalTitleButton::SplitRight,
                TerminalTitleButton::LineTimestamps,
                TerminalTitleButton::Close,
            ]
        );
        assert!(!reorder_buttons(
            &mut buttons,
            TerminalTitleButton::Close,
            TerminalTitleButton::Zoom,
        ));
        assert_eq!(buttons[0], TerminalTitleButton::Zoom);
    }
}
