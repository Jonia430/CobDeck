//! Settings pages and their controls.
use cob_agent::{AgentHealth, AgentView, resolve_registry};
use gpui_kit::assets::IconName;
use gpui_kit::component::{
    ActiveTheme as _, Disableable as _, Icon, Sizable as _, StyledExt as _, WindowExt as _,
    button::{Button, ButtonVariants as _},
    dialog::DialogFooter,
    group_box::{GroupBox, GroupBoxVariants as _},
    h_flex,
    label::Label,
    link::Link,
    progress::Progress,
    select::Select,
    setting::{
        NumberFieldOptions, SelectIndex, SettingField, SettingGroup, SettingItem, SettingPage,
        Settings,
    },
    switch::Switch,
    v_flex,
};
use gpui_kit::prelude::*;
use gpui_kit::*;

use super::{SETTINGS_PAGE_COUNT, SettingsAgent, State, UpdateChannelSelect};
use crate::app::{APP_LOGO, DeckApp, theme_picker};
use crate::i18n::{tr, tr_args};
use crate::prefs::{self, Prefs};
use crate::ui::agent_icon::agent_icon as agent_identity_icon;
use crate::updates::{self, UpdateCheck, UpdateDownload};

fn shortcut_item(
    app: WeakEntity<DeckApp>,
    action: &'static str,
    label: impl Into<SharedString>,
    recording: Option<&str>,
) -> SettingItem {
    let recording = recording.map(str::to_string);
    SettingItem::new(
        label,
        SettingField::<SharedString>::render(move |_, _window, cx| {
            let prefs = cx.global::<Prefs>();
            let chord = prefs.shortcuts.get(action).cloned().unwrap_or_default();
            let is_recording = recording.as_deref() == Some(action);
            let conflict = prefs::shortcut_conflict(&prefs.shortcuts, action);
            let display = if is_recording {
                tr("按下快捷键…").to_string()
            } else if chord.is_empty() {
                tr("未绑定").to_string()
            } else if conflict {
                tr_args("{keys}（冲突）", &[("keys", chord)])
            } else {
                chord
            };
            let recorder = app.clone();
            Button::new(SharedString::from(format!("v1-shortcut-{action}")))
                .outline()
                .small()
                .w(px(160.0))
                .label(display)
                .on_click(move |_, window, cx| {
                    let action = action.to_string();
                    let _ = recorder.update(cx, |this, cx| {
                        this.settings.recording_shortcut = Some(action);
                        window.focus(&this.root_focus, cx);
                        cx.notify();
                    });
                })
        }),
    )
    .keywords(["快捷键", "shortcut", action])
}

fn shortcut_section_header(
    app: WeakEntity<DeckApp>,
    title: impl Into<SharedString>,
    id: &'static str,
    tooltip: &'static str,
    group: prefs::ShortcutGroup,
) -> SettingItem {
    let title = title.into();
    SettingItem::render(move |_, _, _| {
        let reset_app = app.clone();
        h_flex()
            .w_full()
            .items_center()
            .justify_between()
            .child(Label::new(title.clone()).text_sm())
            .child(
                Button::new(id)
                    .ghost()
                    .small()
                    .icon(IconName::RotateCcw)
                    .tooltip(tr(tooltip))
                    .on_click(move |_, window, cx| {
                        confirm_reset_shortcuts(reset_app.clone(), group, window, cx);
                    }),
            )
    })
    .keywords(["快捷键", tooltip, "reset"])
}

fn settings_label_item(label: impl Into<SharedString>, top_gap: bool) -> SettingItem {
    let label = label.into();
    SettingItem::render(move |_, _, cx| {
        div().w_full().when(top_gap, |this| this.pt_4()).child(
            Label::new(label.clone())
                .text_sm()
                .text_color(cx.theme().muted_foreground),
        )
    })
}

fn confirm_reset_shortcuts(
    app: WeakEntity<DeckApp>,
    group: prefs::ShortcutGroup,
    window: &mut Window,
    cx: &mut App,
) {
    let (title, body) = match group {
        prefs::ShortcutGroup::Global => (
            "恢复默认全局快捷键？",
            "全局与窗格的自定义快捷键将恢复为默认设置，此操作无法撤销。",
        ),
        prefs::ShortcutGroup::Terminal => (
            "恢复默认终端快捷键？",
            "终端编辑的自定义快捷键将恢复为默认设置，此操作无法撤销。",
        ),
    };
    window.open_dialog(cx, move |dialog, _window, _cx| {
        let app = app.clone();
        dialog
            .title(tr(title))
            .w(px(460.0))
            .child(Label::new(tr(body)).text_sm())
            .footer(
                DialogFooter::new()
                    .child(
                        Button::new("v1-reset-shortcuts-cancel")
                            .label(tr("取消"))
                            .on_click(|_, window, cx| window.close_dialog(cx)),
                    )
                    .child(
                        Button::new("v1-reset-shortcuts-confirm")
                            .danger()
                            .label(tr("恢复默认"))
                            .on_click(move |_, window, cx| {
                                window.close_dialog(cx);
                                let app = app.clone();
                                window.defer(cx, move |_window, cx| {
                                    prefs::reset_shortcut_group(cx, group);
                                    let _ = app.update(cx, |_, cx| cx.notify());
                                });
                            }),
                    ),
            )
    });
}

fn terminal_selection_options() -> Vec<(SharedString, SharedString)> {
    vec![
        (
            SharedString::from("copy-and-clear"),
            SharedString::from(tr("复制并取消选中")),
        ),
        (
            SharedString::from("copy-and-keep"),
            SharedString::from(tr("复制并保留选中")),
        ),
        (
            SharedString::from("keep-only"),
            SharedString::from(tr("仅保留选中")),
        ),
    ]
}

fn terminal_selection_id(action: prefs::TerminalSelectionAction) -> &'static str {
    match action {
        prefs::TerminalSelectionAction::CopyAndClear => "copy-and-clear",
        prefs::TerminalSelectionAction::CopyAndKeep => "copy-and-keep",
        prefs::TerminalSelectionAction::KeepOnly => "keep-only",
    }
}

fn terminal_right_click_options() -> Vec<(SharedString, SharedString)> {
    vec![
        (SharedString::from("paste"), SharedString::from(tr("粘贴"))),
        (
            SharedString::from("copy-or-paste"),
            SharedString::from(tr("有选中内容时复制，否则粘贴")),
        ),
        (
            SharedString::from("show-menu"),
            SharedString::from(tr("显示菜单")),
        ),
        (SharedString::from("none"), SharedString::from(tr("无操作"))),
    ]
}

fn terminal_right_click_id(action: prefs::TerminalRightClickAction) -> &'static str {
    match action {
        prefs::TerminalRightClickAction::Paste => "paste",
        prefs::TerminalRightClickAction::CopyOrPaste => "copy-or-paste",
        prefs::TerminalRightClickAction::ShowMenu => "show-menu",
        prefs::TerminalRightClickAction::None => "none",
    }
}

fn terminal_middle_click_options() -> Vec<(SharedString, SharedString)> {
    vec![
        (SharedString::from("none"), SharedString::from(tr("无操作"))),
        (SharedString::from("paste"), SharedString::from(tr("粘贴"))),
        (
            SharedString::from("copy-or-paste"),
            SharedString::from(tr("有选中内容时复制，否则粘贴")),
        ),
    ]
}

fn terminal_middle_click_id(action: prefs::TerminalMiddleClickAction) -> &'static str {
    match action {
        prefs::TerminalMiddleClickAction::None => "none",
        prefs::TerminalMiddleClickAction::Paste => "paste",
        prefs::TerminalMiddleClickAction::CopyOrPaste => "copy-or-paste",
    }
}

fn status_motion_options() -> Vec<(SharedString, SharedString)> {
    vec![
        (
            SharedString::from("system"),
            SharedString::from(tr("跟随系统")),
        ),
        (
            SharedString::from("always"),
            SharedString::from(tr("始终开启")),
        ),
        (SharedString::from("off"), SharedString::from(tr("关闭"))),
    ]
}

fn status_motion_id(mode: prefs::StatusMotionMode) -> &'static str {
    match mode {
        prefs::StatusMotionMode::System => "system",
        prefs::StatusMotionMode::Always => "always",
        prefs::StatusMotionMode::Off => "off",
    }
}

fn auto_save_id(mode: prefs::AutoSaveMode) -> &'static str {
    match mode {
        prefs::AutoSaveMode::Off => "off",
        prefs::AutoSaveMode::AfterDelay => "after-delay",
        prefs::AutoSaveMode::OnFocusChange => "on-focus-change",
        prefs::AutoSaveMode::OnWindowChange => "on-window-change",
    }
}

fn auto_save_from_id(id: &str) -> prefs::AutoSaveMode {
    match id {
        "off" => prefs::AutoSaveMode::Off,
        "on-focus-change" => prefs::AutoSaveMode::OnFocusChange,
        "on-window-change" => prefs::AutoSaveMode::OnWindowChange,
        _ => prefs::AutoSaveMode::AfterDelay,
    }
}

fn auto_save_options() -> Vec<(SharedString, SharedString)> {
    [
        ("off", tr("关闭")),
        ("after-delay", tr("延迟后")),
        ("on-focus-change", tr("焦点变化时")),
        ("on-window-change", tr("窗口失焦时")),
    ]
    .into_iter()
    .map(|(id, label)| (SharedString::from(id), SharedString::from(label)))
    .collect()
}

fn workspace_session_idle_options() -> Vec<(SharedString, SharedString)> {
    prefs::WORKSPACE_SESSION_IDLE_DAY_OPTIONS
        .iter()
        .map(|days| {
            (
                SharedString::from(days.to_string()),
                SharedString::from(tr_args("{days} 天", &[("days", days.to_string())])),
            )
        })
        .collect()
}

fn connection_card(app: WeakEntity<DeckApp>, rows: Vec<(String, String)>) -> SettingItem {
    SettingItem::render(move |_, _, cx| {
        let repair = app.upgrade().and_then(|entity| {
            let this = entity.read(cx);
            let remote = this.host.remote.as_ref()?;
            let generation = this.host_generation;
            let app = app.clone();
            Some(
                Button::new("reinstall-server")
                    .ghost()
                    .small()
                    .icon(IconName::Upload)
                    .tooltip(if this.settings.reinstalling_server {
                        tr("正在上传 Server…")
                    } else {
                        if remote
                            .client
                            .as_ref()
                            .is_some_and(|c| c.is_session_host() && !c.is_closed())
                        {
                            tr_args(
                                "重新上传 {host} 上的 Server，优先保留会话",
                                &[("host", remote.label())],
                            )
                        } else {
                            tr_args("重新上传 Server 到 {host}", &[("host", remote.label())])
                        }
                    })
                    .disabled(
                        this.settings.reinstalling_server || !remote.control.is_connected_now(),
                    )
                    .on_click(move |_, window, cx| {
                        let _ = app
                            .update(cx, |this, cx| this.reinstall_server(generation, window, cx));
                    }),
            )
        });
        let app = app.clone();
        v_flex()
            .id("connection-status-card")
            .debug_selector(|| "connection-status-card".into())
            .w_full()
            .gap_2()
            .p_3()
            .rounded_lg()
            .border_1()
            .border_color(cx.theme().border)
            .child(
                h_flex()
                    .justify_between()
                    .child(div().flex_1().child(tr("CobDeck 连接状态")))
                    .gap_1()
                    .children(repair)
                    .child(
                        Button::new("refresh-connection-status")
                            .ghost()
                            .small()
                            .icon(IconName::RefreshCw)
                            .tooltip(tr("刷新"))
                            .on_click(move |_, _, cx| {
                                let _ =
                                    app.update(cx, |this, cx| this.refresh_connection_status(cx));
                            }),
                    ),
            )
            .children(rows.iter().enumerate().map(|(ix, (key, value))| {
                h_flex()
                    .id(("connection-status-row", ix))
                    .gap_3()
                    .text_sm()
                    .child(
                        div()
                            .w(px(135.))
                            .text_color(cx.theme().muted_foreground)
                            .child(key.clone()),
                    )
                    .child(div().flex_1().min_w_0().child(value.clone()))
            }))
    })
}

pub(super) fn settings_view(
    app: WeakEntity<DeckApp>,
    connection_rows: Vec<(String, String)>,
    state: &State,
) -> Settings {
    let zh = !crate::i18n::is_english();
    let page = state.page;
    let generation = state.generation;
    let recording = state.recording_shortcut.clone();
    let agents_scanning = state.agents_scanning;
    let update_check = state.update_check.clone();
    let update_channel_select = state.update_channel_select.clone();
    let update_download = state.update_download.clone();
    let terminal_title_button_editor = state.terminal_title_button_editor.clone();
    let mut agent_views = state.agent_views.clone();
    if agent_views.is_empty() {
        agent_views = resolve_registry(&[], &[])
            .into_iter()
            .map(|agent| SettingsAgent {
                chat_available: false,
                view: AgentView {
                    agent,
                    installed: false,
                    path: None,
                    version: None,
                    health: AgentHealth::Missing,
                },
            })
            .collect();
    }
    let mut chat_options = vec![(SharedString::from("auto"), SharedString::from(tr("默认")))];
    chat_options.extend(agent_views.iter().filter_map(|entry| {
        let definition = &entry.view.agent.definition;
        (entry.chat_available && entry.view.agent.enabled).then(|| {
            (
                definition.id.clone().into(),
                SharedString::from(definition.localized_name(zh).to_owned()),
            )
        })
    }));
    let available = chat_options
        .iter()
        .map(|(id, _)| id.clone())
        .collect::<Vec<_>>();
    let mut agent_items = agent_views
        .into_iter()
        .map(|SettingsAgent { view, .. }| {
            let definition = view.agent.definition;
            let id = definition.id.clone();
            let icon_id = id.clone();
            let bin = definition.bin.clone();
            let name = definition.localized_name(zh).to_string();
            let installed = view.installed;
            let status = if installed {
                view.version.unwrap_or_else(|| tr("已安装"))
            } else if agents_scanning {
                tr("检测中…")
            } else {
                tr("未安装")
            };
            SettingItem::render(move |_, _window, cx| {
                h_flex()
                    .w_full()
                    .min_h(px(20.0))
                    .items_center()
                    .justify_between()
                    .gap_3()
                    .child(
                        h_flex()
                            .flex_1()
                            .min_w_0()
                            .items_center()
                            .gap_2()
                            .child(agent_identity_icon(&icon_id).xsmall())
                            .child(Label::new(name.clone()).text_sm()),
                    )
                    .child(
                        Label::new(status.clone())
                            .flex_shrink_0()
                            .text_xs()
                            .text_color(if installed {
                                cx.theme().success
                            } else {
                                cx.theme().muted_foreground
                            }),
                    )
            })
            .keywords([id, bin])
        })
        .collect::<Vec<_>>();
    let refresh_app = app.clone();
    agent_items.insert(
        0,
        SettingItem::render(move |_, _, _| {
            let app = refresh_app.clone();
            h_flex()
                .w_full()
                .items_center()
                .justify_between()
                .child(Label::new(tr("Agent列表")).text_sm())
                .child(
                    Button::new("refresh-agent-catalog")
                        .ghost()
                        .small()
                        .icon(IconName::RefreshCw)
                        .tooltip(tr("刷新"))
                        .disabled(agents_scanning)
                        .on_click(move |_, _, cx| {
                            let _ = app.update(cx, |this, cx| this.rescan_agents(cx));
                        }),
                )
        }),
    );
    let reset_shortcuts_app = app.clone();
    let update_app = app.clone();

    Settings::new(SharedString::from(format!("v1-settings-{generation}")))
        .default_selected_index(SelectIndex {
            page_ix: page.min(SETTINGS_PAGE_COUNT - 1),
            group_ix: None,
        })
        .page(
            SettingPage::new(tr("外观"))
                .icon(IconName::Palette)
                .description(tr("主题、字体、字号与语言；修改立即保存"))
                .default_open(true)
                .group(
                    SettingGroup::new().items([
                        theme_picker::setting(),
                        SettingItem::new(
                            tr("圆角"),
                            SettingField::number_input(
                                NumberFieldOptions {
                                    min: prefs::MIN_CORNER_RADIUS as f64,
                                    max: prefs::MAX_CORNER_RADIUS as f64,
                                    step: 1.0,
                                },
                                |cx| cx.global::<Prefs>().corner_radius as f64,
                                |value, cx| {
                                    prefs::update(cx, |prefs| {
                                        prefs.corner_radius = value as f32;
                                    });
                                },
                            ),
                        )
                        .description(tr("统一控制按钮、输入框、列表、卡片与窗口圆角")),
                        SettingItem::new(
                            tr("界面语言"),
                            SettingField::dropdown(
                                vec![
                                    (
                                        SharedString::from(crate::i18n::ZH_CN),
                                        SharedString::from(tr("中文")),
                                    ),
                                    (
                                        SharedString::from(crate::i18n::EN),
                                        SharedString::from("English"),
                                    ),
                                ],
                                |cx| SharedString::from(cx.global::<Prefs>().language.clone()),
                                |value, cx| {
                                    prefs::update(cx, |prefs| prefs.language = value.to_string());
                                },
                            ),
                        ),
                        SettingItem::new(
                            tr("界面字体"),
                            SettingField::dropdown(
                                ui_font_options(),
                                |cx| {
                                    let family = &cx.global::<Prefs>().ui_font_family;
                                    if family.trim().is_empty() {
                                        SharedString::from(SYSTEM_UI_FONT)
                                    } else {
                                        SharedString::from(family.clone())
                                    }
                                },
                                |name, cx| {
                                    let value = if name.as_ref() == SYSTEM_UI_FONT {
                                        String::new()
                                    } else {
                                        name.to_string()
                                    };
                                    prefs::update(cx, |prefs| prefs.ui_font_family = value);
                                },
                            ),
                        ),
                        SettingItem::new(
                            tr("界面字号"),
                            SettingField::number_input(
                                NumberFieldOptions {
                                    min: 11.0,
                                    max: 22.0,
                                    step: 1.0,
                                },
                                |cx| cx.global::<Prefs>().ui_font_size as f64,
                                |value, cx| {
                                    prefs::update(cx, |prefs| {
                                        prefs.ui_font_size = value as f32;
                                    });
                                },
                            ),
                        )
                        .description(tr("作为正文基准，界面各层级按比例缩放")),
                        SettingItem::new(
                            tr("代码字号"),
                            SettingField::number_input(
                                NumberFieldOptions {
                                    min: 8.0,
                                    max: 32.0,
                                    step: 1.0,
                                },
                                |cx| cx.global::<Prefs>().code_font_size as f64,
                                |value, cx| {
                                    prefs::update(cx, |prefs| {
                                        prefs.code_font_size = value as f32;
                                    });
                                },
                            ),
                        )
                        .description(tr("编辑器与 diff 的等宽字号")),
                    ]),
                ),
        )
        .page(
            SettingPage::new(tr("终端"))
                .icon(IconName::SquareTerminal)
                .description(tr("终端字体、字号、鼠标与标题栏按钮"))
                .group(
                    SettingGroup::new().items([
                        settings_label_item(tr("鼠标操作"), false),
                        SettingItem::new(
                            tr("选中内容时"),
                            SettingField::dropdown(
                                terminal_selection_options(),
                                |cx| {
                                    SharedString::from(terminal_selection_id(
                                        cx.global::<Prefs>().terminal_selection,
                                    ))
                                },
                                |value, cx| {
                                    let action = match value.as_ref() {
                                        "copy-and-keep" => {
                                            prefs::TerminalSelectionAction::CopyAndKeep
                                        }
                                        "keep-only" => prefs::TerminalSelectionAction::KeepOnly,
                                        _ => prefs::TerminalSelectionAction::CopyAndClear,
                                    };
                                    prefs::update(cx, |prefs| {
                                        prefs.terminal_selection = action;
                                    });
                                },
                            ),
                        ),
                        SettingItem::new(
                            tr("右键"),
                            SettingField::dropdown(
                                terminal_right_click_options(),
                                |cx| {
                                    SharedString::from(terminal_right_click_id(
                                        cx.global::<Prefs>().terminal_right_click,
                                    ))
                                },
                                |value, cx| {
                                    let action = match value.as_ref() {
                                        "copy-or-paste" => {
                                            prefs::TerminalRightClickAction::CopyOrPaste
                                        }
                                        "show-menu" => prefs::TerminalRightClickAction::ShowMenu,
                                        "none" => prefs::TerminalRightClickAction::None,
                                        _ => prefs::TerminalRightClickAction::Paste,
                                    };
                                    prefs::update(cx, |prefs| {
                                        prefs.terminal_right_click = action;
                                    });
                                },
                            ),
                        ),
                        SettingItem::new(
                            tr("中键"),
                            SettingField::dropdown(
                                terminal_middle_click_options(),
                                |cx| {
                                    SharedString::from(terminal_middle_click_id(
                                        cx.global::<Prefs>().terminal_middle_click,
                                    ))
                                },
                                |value, cx| {
                                    let action = match value.as_ref() {
                                        "paste" => prefs::TerminalMiddleClickAction::Paste,
                                        "copy-or-paste" => {
                                            prefs::TerminalMiddleClickAction::CopyOrPaste
                                        }
                                        _ => prefs::TerminalMiddleClickAction::None,
                                    };
                                    prefs::update(cx, |prefs| {
                                        prefs.terminal_middle_click = action;
                                    });
                                },
                            ),
                        ),
                        settings_label_item(tr("显示"), true),
                        SettingItem::new(
                            tr("终端字体"),
                            SettingField::dropdown(
                                terminal_font_options(),
                                |cx| {
                                    let family = &cx.global::<Prefs>().terminal_font_family;
                                    if family.trim().is_empty() {
                                        SharedString::from(BUNDLED_FONT)
                                    } else {
                                        SharedString::from(family.clone())
                                    }
                                },
                                |name, cx| {
                                    let value = if name.as_ref() == BUNDLED_FONT {
                                        String::new()
                                    } else {
                                        name.to_string()
                                    };
                                    prefs::update(cx, |prefs| prefs.terminal_font_family = value);
                                },
                            ),
                        ),
                        SettingItem::new(
                            tr("终端字号"),
                            SettingField::number_input(
                                NumberFieldOptions {
                                    min: 8.0,
                                    max: 32.0,
                                    step: 1.0,
                                },
                                |cx| cx.global::<Prefs>().terminal_font_size as f64,
                                |value, cx| {
                                    prefs::update(cx, |prefs| {
                                        prefs.terminal_font_size = value as f32;
                                    });
                                },
                            ),
                        )
                        .description(tr("只影响终端网格")),
                        SettingItem::new(
                            tr("新建终端默认显示时间"),
                            SettingField::switch(
                                |cx| cx.global::<Prefs>().default_terminal_line_timestamps,
                                |value, cx| {
                                    prefs::update(cx, |prefs| {
                                        prefs.default_terminal_line_timestamps = value;
                                    });
                                },
                            ),
                        )
                        .description(tr("只影响之后新建的终端；可在标题栏菜单单独切换")),
                        SettingItem::render(move |_, _, _| {
                            div()
                                .debug_selector(|| "settings-terminal-title-buttons".into())
                                .child(terminal_title_button_editor.clone())
                        }),
                    ]),
                ),
        )
        .page(
            SettingPage::new(tr("编辑器"))
                .icon(IconName::FileText)
                .group(
                SettingGroup::new().items([
                    SettingItem::new(
                        tr("自动保存"),
                        SettingField::dropdown(
                            auto_save_options(),
                            |cx| SharedString::from(auto_save_id(cx.global::<Prefs>().auto_save)),
                            |value, cx| {
                                let mode = auto_save_from_id(value.as_ref());
                                prefs::update(cx, |prefs| prefs.auto_save = mode);
                            },
                        ),
                    ),
                    SettingItem::new(
                        tr("光标跳转箭头"),
                        SettingField::switch(
                            |cx| cx.global::<Prefs>().cursor_navigation,
                            |value, cx| prefs::update(cx, |prefs| prefs.cursor_navigation = value),
                        ),
                    ),
                    SettingItem::new(
                        tr("预览标签页"),
                        SettingField::switch(
                            |cx| cx.global::<Prefs>().preview_tabs,
                            |value, cx| {
                                prefs::update(cx, |prefs| prefs.preview_tabs = value);
                            },
                        ),
                    )
                    .description(tr(
                        "打开文件或 diff 时复用同一个标签页；按 Ctrl+S 固定后，再打开会新建标签页",
                    )),
                ]),
            ),
        )
        .page(
            SettingPage::new(tr("连接"))
                .icon(IconName::Globe)
                .description(tr("SSH 会话、连接与恢复"))
                .group(SettingGroup::new().items([connection_card(app.clone(), connection_rows)]))
                .group(
                    SettingGroup::new().title("SSH").items([
                        SettingItem::new(
                            tr("记住 SSH 会话"),
                            SettingField::switch(
                                |cx| cx.global::<Prefs>().remember_ssh_sessions,
                                |value, cx| {
                                    prefs::update(cx, |prefs| prefs.remember_ssh_sessions = value);
                                },
                            ),
                        )
                        .description(tr(
                            "使用系统加密存储密码（Windows DPAPI），启动时自动重连上次使用的 SSH 主机",
                        )),
                        SettingItem::new(
                            tr("工作区会话保留"),
                            SettingField::dropdown(
                                workspace_session_idle_options(),
                                |cx| {
                                    SharedString::from(
                                        cx.global::<Prefs>()
                                            .workspace_session_idle_days
                                            .to_string(),
                                    )
                                },
                                |value, cx| {
                                    let days = value
                                        .parse::<u32>()
                                        .unwrap_or(prefs::DEFAULT_WORKSPACE_SESSION_IDLE_DAYS);
                                    prefs::update(cx, |prefs| {
                                        prefs.workspace_session_idle_days = days;
                                    });
                                },
                            ),
                        )
                        .description(tr(
                            "工作区关闭或所有客户端断开达到该天数后，服务器结束相关进程并保留布局",
                        )),
                    ]),
                ),
        )
        .page(
            SettingPage::new("Agent")
                .icon(IconName::Bot)
                .group(
                    SettingGroup::new().items([
                        SettingItem::new(
                            tr("默认对话 Agent"),
                            SettingField::dropdown(
                                chat_options,
                                move |cx| {
                                    let id = &cx.global::<Prefs>().default_chat_agent;
                                    available.iter().find(|key|key.as_ref() == id.as_str()).cloned().unwrap_or_else(|| "auto".into())
                                },
                                |value, cx| {
                                    prefs::update(cx, |prefs| {
                                        prefs.default_chat_agent = if value.as_ref() == "auto" { String::new() } else { value.to_string() };
                                    });
                                },
                            ),
                        )
                        .description(tr("用于新建对话。当前主机未安装所选 Agent 时，自动使用列表中首个可对话的 Agent。")),
                        SettingItem::new(
                            tr("状态动效"),
                            SettingField::dropdown(
                                status_motion_options(),
                                |cx| {
                                    SharedString::from(status_motion_id(
                                        cx.global::<Prefs>().status_motion,
                                    ))
                                },
                                |value, cx| {
                                    let mode = match value.as_ref() {
                                        "always" => prefs::StatusMotionMode::Always,
                                        "off" => prefs::StatusMotionMode::Off,
                                        _ => prefs::StatusMotionMode::System,
                                    };
                                    prefs::update(cx, |prefs| prefs.status_motion = mode);
                                },
                            ),
                        )
                        .description(tr("工作中的 Agent 状态点脉动")),
                        SettingItem::new(
                            tr("完成通知"),
                            SettingField::switch(
                                |cx| cx.global::<Prefs>().agent_notifications,
                                |value, cx| {
                                    prefs::update(cx, |prefs| prefs.agent_notifications = value);
                                },
                            ),
                        )
                        .description(tr("后台标签的 Agent 回合结束时弹出通知")),
                    ]),
                )
                .group(SettingGroup::new().items(agent_items)),
        )
        .page(
            SettingPage::new(tr("快捷键"))
                .icon(IconName::Command)
                .description(tr("点击组合键后重新录制；退格清除，Esc 取消"))
                .group(SettingGroup::new().items([
                    shortcut_section_header(
                        reset_shortcuts_app.clone(),
                        tr("全局"),
                        "v1-reset-global-shortcuts",
                        "恢复全局快捷键",
                        prefs::ShortcutGroup::Global,
                    ),
                    shortcut_item(app.clone(), "palette", tr("命令面板"), recording.as_deref()),
                    shortcut_item(
                        app.clone(),
                        "quick_commands",
                        tr("快捷命令"),
                        recording.as_deref(),
                    ),
                    shortcut_item(app.clone(), "settings", tr("设置"), recording.as_deref()),
                    shortcut_item(
                        app.clone(),
                        "new_tab",
                        tr("新建标签页"),
                        recording.as_deref(),
                    ),
                    shortcut_item(
                        app.clone(),
                        "close_tab",
                        tr("关闭标签页"),
                        recording.as_deref(),
                    ),
                    shortcut_item(
                        app.clone(),
                        "next_tab",
                        tr("下一个标签页"),
                        recording.as_deref(),
                    ),
                    shortcut_item(
                        app.clone(),
                        "prev_tab",
                        tr("上一个标签页"),
                        recording.as_deref(),
                    ),
                    shortcut_item(
                        app.clone(),
                        "find_files",
                        tr("快速打开文件"),
                        recording.as_deref(),
                    ),
                    shortcut_item(
                        app.clone(),
                        "search_workspace",
                        tr("搜索工作区内容"),
                        recording.as_deref(),
                    ),
                    shortcut_item(
                        app.clone(),
                        "toggle_dock",
                        tr("显示 / 隐藏右侧面板"),
                        recording.as_deref(),
                    ),
                    shortcut_item(
                        app.clone(),
                        "toggle_sidebar",
                        tr("折叠 / 展开侧栏"),
                        recording.as_deref(),
                    ),
                    shortcut_item(
                        app.clone(),
                        "refresh",
                        tr("刷新文件树与 Git"),
                        recording.as_deref(),
                    ),
                    shortcut_item(app.clone(), "save", tr("编辑器保存"), recording.as_deref()),
                    shortcut_item(
                        app.clone(),
                        "markdown_preview",
                        tr("切换 Markdown 预览"),
                        recording.as_deref(),
                    ),
                ]))
                .group(SettingGroup::new().items([
                    shortcut_section_header(
                        reset_shortcuts_app,
                        tr("终端"),
                        "v1-reset-terminal-shortcuts",
                        "恢复终端快捷键",
                        prefs::ShortcutGroup::Terminal,
                    ),
                    shortcut_item(
                        app.clone(),
                        "terminal_copy",
                        tr("复制"),
                        recording.as_deref(),
                    ),
                    shortcut_item(
                        app.clone(),
                        "terminal_paste",
                        tr("粘贴"),
                        recording.as_deref(),
                    ),
                    shortcut_item(
                        app.clone(),
                        "split_right",
                        tr("向右分屏"),
                        recording.as_deref(),
                    ),
                    shortcut_item(
                        app.clone(),
                        "split_down",
                        tr("向下分屏"),
                        recording.as_deref(),
                    ),
                    shortcut_item(
                        app.clone(),
                        "close_pane",
                        tr("关闭窗格"),
                        recording.as_deref(),
                    ),
                    shortcut_item(
                        app.clone(),
                        "toggle_pane_zoom",
                        tr("最大化 / 还原窗格"),
                        recording.as_deref(),
                    ),
                    shortcut_item(
                        app.clone(),
                        "toggle_line_timestamps",
                        tr("显示行时间"),
                        recording.as_deref(),
                    ),
                    shortcut_item(
                        app.clone(),
                        "open_pane_workspace",
                        tr("打开或切换到该目录的工作区"),
                        recording.as_deref(),
                    ),
                    shortcut_item(
                        app.clone(),
                        "focus_prev_pane",
                        tr("聚焦上一个窗格"),
                        recording.as_deref(),
                    ),
                    shortcut_item(
                        app.clone(),
                        "focus_next_pane",
                        tr("聚焦下一个窗格"),
                        recording.as_deref(),
                    ),
                    shortcut_item(app.clone(), "zoom_in", tr("终端放大"), recording.as_deref()),
                    shortcut_item(
                        app.clone(),
                        "zoom_out",
                        tr("终端缩小"),
                        recording.as_deref(),
                    ),
                    shortcut_item(
                        app.clone(),
                        "zoom_reset",
                        tr("终端缩放复位"),
                        recording.as_deref(),
                    ),
                    shortcut_item(
                        app.clone(),
                        "terminal_beginning_of_line",
                        tr("移到行首"),
                        recording.as_deref(),
                    ),
                    shortcut_item(
                        app.clone(),
                        "terminal_end_of_line",
                        tr("移到行尾"),
                        recording.as_deref(),
                    ),
                    shortcut_item(
                        app.clone(),
                        "terminal_delete_to_start",
                        tr("删除到行首"),
                        recording.as_deref(),
                    ),
                    shortcut_item(
                        app.clone(),
                        "terminal_delete_to_end",
                        tr("删除到行尾"),
                        recording.as_deref(),
                    ),
                    shortcut_item(
                        app.clone(),
                        "terminal_delete_word",
                        tr("删除前一个词"),
                        recording.as_deref(),
                    ),
                    shortcut_item(
                        app.clone(),
                        "terminal_reverse_search",
                        tr("反向搜索历史"),
                        recording.as_deref(),
                    ),
                    shortcut_item(
                        app.clone(),
                        "terminal_clear_screen",
                        tr("清屏"),
                        recording.as_deref(),
                    ),
                    shortcut_item(
                        app,
                        "terminal_yank",
                        tr("粘贴已删除文本"),
                        recording.as_deref(),
                    ),
                ])),
        )
        .page(
            SettingPage::new(tr("检查更新"))
                .icon(IconName::RefreshCw)
                .description(tr("从 GitHub 或 Gitee 检索最新发行版"))
                .resettable(false)
                .group(SettingGroup::new().items([
                    auto_check_updates_card(),
                    software_update_item(
                        update_check,
                        update_download,
                        update_channel_select,
                        update_app,
                    ),
                ])),
        )
        .page(
            SettingPage::new(tr("关于"))
                .icon(IconName::Info)
                .description(tr("软件信息与源码仓库"))
                .resettable(false)
                .group(SettingGroup::new().items([about_item()])),
        )
}

fn auto_check_updates_card() -> SettingItem {
    SettingItem::render(move |_, _, cx| {
        GroupBox::new()
            .id("v1-auto-check-updates-card")
            .outline()
            .child(
                h_flex()
                    .w_full()
                    .items_center()
                    .justify_between()
                    .gap_4()
                    .child(Label::new(tr("自动检查更新")).text_sm())
                    .child(
                        Switch::new("v1-auto-check-updates")
                            .accessibility_label(tr("自动检查更新"))
                            .checked(cx.global::<Prefs>().auto_check_updates)
                            .on_click(|checked: &bool, _, cx| {
                                prefs::update(cx, |prefs| {
                                    prefs.auto_check_updates = *checked;
                                });
                            }),
                    ),
            )
    })
}

fn software_update_item(
    update_check: UpdateCheck,
    update_download: UpdateDownload,
    update_channel_select: Entity<UpdateChannelSelect>,
    app: WeakEntity<DeckApp>,
) -> SettingItem {
    SettingItem::render(move |_, _, cx| {
        let checking = update_check.is_checking();
        let downloading = update_download.is_downloading();
        let disabled = checking || downloading;
        let control_width = px(104.0);
        let check_app = app.clone();
        let check_button = Button::new("v1-check-updates")
            .primary()
            .w(control_width)
            .icon(IconName::RefreshCw)
            .label(if checking {
                tr("检查中…")
            } else if update_check.available_release().is_some() {
                tr("重新检查")
            } else {
                tr("检查更新")
            })
            .disabled(disabled)
            .on_click(move |_, window, cx| {
                let _ = check_app.update(cx, |this, cx| this.check_updates(window, true, cx));
            });
        let update_channel_control = div()
            .w(control_width)
            .flex_shrink_0()
            .child(
                Select::new(&update_channel_select)
                    .menu_width(control_width)
                    .accessibility_label(tr("更新渠道"))
                    .disabled(disabled),
            )
            .into_any_element();
        let version_separator = if crate::i18n::is_english() {
            ": "
        } else {
            "："
        };

        let control_card = GroupBox::new().id("v1-update-main-card").outline().child(
            v_flex()
                .w_full()
                .gap_4()
                .child(
                    h_flex()
                        .w_full()
                        .items_center()
                        .justify_between()
                        .gap_4()
                        .child(
                            Label::new(format!(
                                "{}{}v{}",
                                tr("当前版本"),
                                version_separator,
                                cob_brand::VERSION
                            ))
                            .text_sm()
                            .font_semibold(),
                        )
                        .child(check_button),
                )
                .child(div().h(px(1.0)).w_full().bg(cx.theme().border))
                .child(
                    h_flex()
                        .w_full()
                        .items_center()
                        .justify_between()
                        .gap_4()
                        .child(
                            Label::new(tr("更新渠道"))
                                .text_sm()
                                .text_color(cx.theme().muted_foreground),
                        )
                        .child(update_channel_control),
                ),
        );

        let mut content = v_flex().w_full().gap_4().child(control_card);

        if let Some(release) = update_check.available_release().cloned() {
            content = content.child(update_available_card(
                release,
                update_download.clone(),
                app.clone(),
                cx,
            ));
        } else {
            match &update_check {
                UpdateCheck::UpToDate { version } => {
                    content = content.child(update_result_card(
                        IconName::CircleCheck,
                        tr("已是最新版本"),
                        tr_args(
                            "你正在使用版本 {version}，无需更新。",
                            &[("version", format!("v{version}"))],
                        ),
                        cx.theme().success,
                        cx,
                    ));
                }
                UpdateCheck::Failed => {
                    content = content.child(update_result_card(
                        IconName::TriangleAlert,
                        tr("暂时无法连接更新服务器"),
                        tr("请检查网络或代理设置，然后重新检查。"),
                        cx.theme().danger,
                        cx,
                    ));
                }
                UpdateCheck::NoReleases { source } => {
                    content = content.child(update_result_card(
                        IconName::Info,
                        tr("该渠道尚未发布可用版本"),
                        tr_args(
                            "{source} 仓库目前没有公开的 Release，发布后即可在这里检查更新。",
                            &[("source", source.to_string())],
                        ),
                        cx.theme().primary,
                        cx,
                    ));
                }
                UpdateCheck::RateLimited { source } => {
                    content = content.child(update_result_card(
                        IconName::TriangleAlert,
                        tr("该更新渠道请求过于频繁"),
                        tr_args(
                            "{source} API 已达到访问上限，请切换代理节点或稍后重试。",
                            &[("source", source.to_string())],
                        ),
                        cx.theme().danger,
                        cx,
                    ));
                }
                _ => {}
            }
        }

        content
    })
    .keywords([
        "check updates",
        "version",
        "更新",
        "版本",
        "GitHub",
        "Gitee",
    ])
}

fn update_result_card(
    icon: IconName,
    title: String,
    detail: String,
    color: gpui_kit::Hsla,
    cx: &App,
) -> AnyElement {
    GroupBox::new()
        .id("v1-update-result-card")
        .outline()
        .child(
            h_flex()
                .w_full()
                .items_start()
                .gap_3()
                .child(Icon::new(icon).large().text_color(color))
                .child(
                    v_flex()
                        .min_w_0()
                        .gap_1()
                        .child(Label::new(title).text_sm().font_semibold())
                        .child(
                            Label::new(detail)
                                .text_xs()
                                .text_color(cx.theme().muted_foreground),
                        ),
                ),
        )
        .into_any_element()
}

fn update_available_card(
    release: updates::ReleaseInfo,
    download: UpdateDownload,
    app: WeakEntity<DeckApp>,
    cx: &App,
) -> AnyElement {
    let version = release.version.clone();
    let download_button = |label: String| {
        let app = app.clone();
        Button::new("v1-download-update")
            .primary()
            .icon(IconName::Download)
            .label(label)
            .on_click(move |_, window, cx| {
                let _ = app.update(cx, |this, cx| this.start_update_download(window, cx));
            })
    };

    let action = match download {
        UpdateDownload::Downloading { progress, .. } => {
            let cancel_app = app.clone();
            v_flex()
                .w_full()
                .gap_1()
                .child(
                    Label::new(tr_args(
                        "下载中 {percent}%",
                        &[("percent", progress.to_string())],
                    ))
                    .text_xs(),
                )
                .child(
                    h_flex()
                        .w_full()
                        .items_center()
                        .gap_2()
                        .child(
                            div().flex_1().min_w_0().child(
                                Progress::new("v1-update-download-progress")
                                    .value(progress as f32)
                                    .large()
                                    .w_full()
                                    .accessibility_label(tr("更新下载进度")),
                            ),
                        )
                        .child(
                            Button::new("v1-cancel-update-download")
                                .ghost()
                                .xsmall()
                                .label(tr("取消"))
                                .tooltip(tr("取消下载"))
                                .on_click(move |_, _, cx| {
                                    let _ = cancel_app
                                        .update(cx, |this, cx| this.cancel_update_download(cx));
                                }),
                        ),
                )
                .into_any_element()
        }
        UpdateDownload::Downloaded { version, path } => {
            let install_app = app.clone();
            let install_path = path.clone();
            v_flex()
                .gap_2()
                .child(
                    Label::new(tr_args("版本 {version} 下载完成", &[("version", version)]))
                        .text_sm()
                        .text_color(cx.theme().success),
                )
                .child(
                    Label::new(path.display().to_string())
                        .text_xs()
                        .text_color(cx.theme().muted_foreground)
                        .truncate(),
                )
                .child(
                    Button::new("v1-install-downloaded-update")
                        .primary()
                        .label(tr("关闭并安装"))
                        .on_click(move |_, window, cx| {
                            let path = install_path.clone();
                            let _ = install_app.update(cx, |this, cx| {
                                this.install_downloaded_update(path, window, cx);
                            });
                        }),
                )
                .into_any_element()
        }
        UpdateDownload::Failed { version } => h_flex()
            .items_center()
            .gap_3()
            .child(
                Label::new(tr_args("版本 {version} 下载失败", &[("version", version)]))
                    .text_sm()
                    .text_color(cx.theme().danger),
            )
            .child(download_button(tr("立即下载")))
            .into_any_element(),
        UpdateDownload::Idle => {
            if release.asset.is_some() {
                download_button(tr("立即下载")).into_any_element()
            } else {
                Link::new("v1-open-release-page")
                    .href(release.url.clone())
                    .child(Label::new(tr("打开下载页")).text_sm())
                    .into_any_element()
            }
        }
    };

    v_flex()
        .w_full()
        .gap_4()
        .p_3()
        .rounded_md()
        .bg(cx.theme().tokens.group_box)
        .child(
            h_flex()
                .items_center()
                .gap_3()
                .child(
                    Icon::new(IconName::Download)
                        .large()
                        .text_color(cx.theme().primary),
                )
                .child(
                    v_flex()
                        .min_w_0()
                        .gap_1()
                        .child(
                            Label::new(tr_args("版本 {version} 可用", &[("version", version)]))
                                .text_sm()
                                .font_semibold(),
                        )
                        .child(
                            Label::new(tr_args(
                                "当前版本 v{version}",
                                &[("version", cob_brand::VERSION.to_string())],
                            ))
                            .text_xs()
                            .text_color(cx.theme().muted_foreground),
                        ),
                ),
        )
        .child(action)
        .into_any_element()
}

fn about_item() -> SettingItem {
    SettingItem::render(move |_, _, cx| {
        GroupBox::new()
            .id("v1-about-card")
            .outline()
            .child(
                v_flex()
                    .w_full()
                    .items_center()
                    .gap_3()
                    .child(
                        img(APP_LOGO.clone())
                            .flex_shrink_0()
                            .size(px(64.0)),
                    )
                    .child(
                        Label::new(cob_brand::NAME)
                            .text_lg()
                            .font_semibold(),
                    )
                    .child(
                        Label::new(tr_args(
                            "版本 {version}",
                            &[("version", cob_brand::VERSION.to_string())],
                        ))
                        .text_sm()
                        .text_color(cx.theme().muted_foreground),
                    )
                    .child(
                        Label::new(tr(
                            "为 Agent CLI 打造的终端工作台——一个窗口管理多个工作区，支持 Agent 状态跟踪、终端分屏、文件与 Git 管理，并可切换到 SSH 模式连接多台远程主机。",
                        ))
                        .text_sm()
                        .text_center()
                        .text_color(cx.theme().muted_foreground),
                    )
                    .child(
                        h_flex()
                            .items_center()
                            .gap_6()
                            .child(
                                Button::new("v1-about-github")
                                    .link()
                                    .label("GitHub")
                                    .on_click(|_, _, cx| {
                                        cx.open_url(updates::GITHUB_REPOSITORY);
                                    }),
                            )
                            .child(
                                Button::new("v1-about-gitee")
                                    .link()
                                    .label("Gitee")
                                    .on_click(|_, _, cx| {
                                        cx.open_url(updates::GITEE_REPOSITORY);
                                    }),
                            ),
                    ),
            )
    })
    .keywords(["about", "GitHub", "Gitee", "仓库", "版本"])
}

const BUNDLED_FONT: &str = "内置 Nerd Font";
const SYSTEM_UI_FONT: &str = "系统默认";

/// Common interface families plus the platform default and bundled Nerd Font.
/// Font names are proper nouns; only the two synthetic choices are localized.
fn ui_font_options() -> Vec<(SharedString, SharedString)> {
    const FONTS: &[&str] = &[
        "Segoe UI",
        "Segoe UI Variable Text",
        "Microsoft YaHei UI",
        "Microsoft YaHei",
        "Noto Sans",
        "Noto Sans SC",
        "Source Han Sans SC",
        "HarmonyOS Sans SC",
        "PingFang SC",
        "SF Pro Text",
        "Inter",
        "Arial",
        "Helvetica",
        "DejaVu Sans",
        "Ubuntu",
        "Cantarell",
    ];
    std::iter::once((SYSTEM_UI_FONT, tr(SYSTEM_UI_FONT)))
        .chain(std::iter::once((
            crate::fonts::BUNDLED_FONT_FAMILY,
            tr(BUNDLED_FONT),
        )))
        .chain(FONTS.iter().map(|font| (*font, font.to_string())))
        .map(|(family, label)| (SharedString::from(family), SharedString::from(label)))
        .collect()
}

/// Monospace families a terminal plausibly ships with. A free-form family list
/// from gpui's text system is hundreds of entries and rebuilds every frame, so
/// the common terminal fonts are offered explicitly.
fn terminal_font_options() -> Vec<(SharedString, SharedString)> {
    const FONTS: &[&str] = &[
        "Cascadia Mono",
        "Cascadia Code",
        "Consolas",
        "Courier New",
        "JetBrains Mono",
        "Fira Code",
        "Source Code Pro",
        "IBM Plex Mono",
        "Noto Sans Mono",
        "Sarasa Mono SC",
        "Sarasa Term SC",
        "Menlo",
        "Monaco",
        "DejaVu Sans Mono",
        "Ubuntu Mono",
        "Hack",
        "Inconsolata",
        "Victor Mono",
        "Iosevka",
        "SF Mono",
    ];
    std::iter::once(BUNDLED_FONT)
        .chain(FONTS.iter().copied())
        .map(|font| {
            // The value stays the sentinel; only the label is localized.
            let label = if font == BUNDLED_FONT {
                tr(font)
            } else {
                font.to_string()
            };
            (SharedString::from(font), SharedString::from(label))
        })
        .collect()
}
