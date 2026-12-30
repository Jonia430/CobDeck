//! Desktop actions, command metadata and command palette groups.
use cob_layout::SplitDirection;
use gpui_kit::assets::IconName;
use gpui_kit::component::{Icon, command::CommandItem, h_flex, kbd::Kbd};
use gpui_kit::prelude::*;
use gpui_kit::*;

use super::{DeckApp, PaneKind, Space};
use crate::i18n::tr;
use crate::prefs::{self, Prefs};
use crate::search_model::SearchMode;
use crate::ui::chrome::title_button_tooltip;

gpui_kit::actions!(
    deck,
    [
        TogglePalette,
        ToggleSettings,
        NewTab,
        CloseTab,
        CopySelectedFile,
        CutSelectedFile,
        PasteSelectedFile,
        UndoSelectedFile,
        DeleteSelectedFile,
        MoveFileSelectionUp,
        MoveFileSelectionDown,
        ExpandFileSelection,
        CollapseFileSelection,
        ActivateSelectedFile,
        SelectAllFiles,
        ToggleDock,
        ToggleSidebar,
        RefreshGit,
        SaveFile,
        ToggleMarkdownPreview,
        SplitPaneLeft,
        SplitPaneRight,
        SplitPaneUp,
        SplitPaneDown,
        ClosePane,
        FocusPreviousPane,
        FocusNextPane,
        ZoomTerminalIn,
        ZoomTerminalOut,
        ZoomTerminalReset
    ]
);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Cmd {
    NewTab,
    QuickCommands,
    NewChat,
    CloseTab,
    NextTab,
    PrevTab,
    SplitLeft,
    SplitRight,
    SplitUp,
    SplitDown,
    ClosePane,
    TogglePaneZoom,
    OpenPaneWorkspace,
    FocusPreviousPane,
    FocusNextPane,
    ToggleDock,
    FindFiles,
    SearchWorkspace,
    ToggleSidebar,
    Settings,
    AddWorkspace,
    Refresh,
}

pub(super) const COMMANDS: &[Cmd] = &[
    Cmd::NewTab,
    Cmd::QuickCommands,
    Cmd::NewChat,
    Cmd::CloseTab,
    Cmd::NextTab,
    Cmd::PrevTab,
    Cmd::SplitRight,
    Cmd::SplitDown,
    Cmd::ClosePane,
    Cmd::TogglePaneZoom,
    Cmd::OpenPaneWorkspace,
    Cmd::FocusPreviousPane,
    Cmd::FocusNextPane,
    Cmd::ToggleDock,
    Cmd::FindFiles,
    Cmd::SearchWorkspace,
    Cmd::ToggleSidebar,
    Cmd::Settings,
    Cmd::AddWorkspace,
    Cmd::Refresh,
];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum PaletteGroup {
    Terminal,
    Workspace,
    View,
    Settings,
}

pub(super) const PALETTE_GROUPS: &[PaletteGroup] = &[
    PaletteGroup::Terminal,
    PaletteGroup::Workspace,
    PaletteGroup::View,
    PaletteGroup::Settings,
];

impl PaletteGroup {
    pub(super) fn label(self) -> String {
        match self {
            Self::Terminal => tr("终端"),
            Self::Workspace => tr("工作区"),
            Self::View => tr("界面"),
            Self::Settings => tr("设置"),
        }
    }

    pub(super) fn commands(self) -> &'static [Cmd] {
        match self {
            Self::Terminal => &[
                Cmd::NewTab,
                Cmd::QuickCommands,
                Cmd::NewChat,
                Cmd::CloseTab,
                Cmd::NextTab,
                Cmd::PrevTab,
                Cmd::SplitRight,
                Cmd::SplitDown,
                Cmd::ClosePane,
                Cmd::TogglePaneZoom,
                Cmd::FocusPreviousPane,
                Cmd::FocusNextPane,
            ],
            Self::Workspace => &[
                Cmd::FindFiles,
                Cmd::SearchWorkspace,
                Cmd::AddWorkspace,
                Cmd::OpenPaneWorkspace,
            ],
            Self::View => &[Cmd::ToggleDock, Cmd::ToggleSidebar, Cmd::Refresh],
            Self::Settings => &[Cmd::Settings],
        }
    }
}

fn command_shortcut_action(cmd: Cmd) -> Option<&'static str> {
    Some(match cmd {
        Cmd::NewTab => "new_tab",
        Cmd::QuickCommands => "quick_commands",
        Cmd::CloseTab => "close_tab",
        Cmd::NextTab => "next_tab",
        Cmd::PrevTab => "prev_tab",
        Cmd::SplitLeft => "split_left",
        Cmd::SplitRight => "split_right",
        Cmd::SplitUp => "split_up",
        Cmd::SplitDown => "split_down",
        Cmd::ClosePane => "close_pane",
        Cmd::TogglePaneZoom => "toggle_pane_zoom",
        Cmd::OpenPaneWorkspace => "open_pane_workspace",
        Cmd::FocusPreviousPane => "focus_prev_pane",
        Cmd::FocusNextPane => "focus_next_pane",
        Cmd::ToggleDock => "toggle_dock",
        Cmd::FindFiles => "find_files",
        Cmd::SearchWorkspace => "search_workspace",
        Cmd::ToggleSidebar => "toggle_sidebar",
        Cmd::Settings => "settings",
        Cmd::Refresh => "refresh",
        Cmd::NewChat | Cmd::AddWorkspace => return None,
    })
}

pub(super) fn command_text(cmd: Cmd, prefs: &prefs::Prefs) -> (String, String) {
    let shortcut = command_shortcut_action(cmd)
        .and_then(|action| prefs.shortcuts.get(action))
        .cloned()
        .unwrap_or_default();
    match cmd {
        Cmd::NewTab => (tr("新建标签页"), shortcut),
        Cmd::QuickCommands => (tr("快捷命令"), shortcut),
        Cmd::NewChat => (tr("新建 Agent 对话"), shortcut),
        Cmd::CloseTab => (tr("关闭当前标签页"), shortcut),
        Cmd::NextTab => (tr("下一个标签页"), shortcut),
        Cmd::PrevTab => (tr("上一个标签页"), shortcut),
        Cmd::SplitLeft => (tr("向左分屏"), shortcut),
        Cmd::SplitRight => (tr("向右分屏"), shortcut),
        Cmd::SplitUp => (tr("向上分屏"), shortcut),
        Cmd::SplitDown => (tr("向下分屏"), shortcut),
        Cmd::ClosePane => (tr("关闭当前窗格"), shortcut),
        Cmd::TogglePaneZoom => (tr("最大化 / 还原窗格"), shortcut),
        Cmd::OpenPaneWorkspace => (tr("打开或切换到该目录的工作区"), shortcut),
        Cmd::FocusPreviousPane => (tr("聚焦上一个窗格"), shortcut),
        Cmd::FocusNextPane => (tr("聚焦下一个窗格"), shortcut),
        Cmd::ToggleDock => (tr("显示 / 隐藏右侧面板"), shortcut),
        Cmd::FindFiles => (tr("快速打开文件"), shortcut),
        Cmd::SearchWorkspace => (tr("搜索工作区内容"), shortcut),
        Cmd::ToggleSidebar => (tr("折叠 / 展开工作区侧栏"), shortcut),
        Cmd::Settings => (tr("打开设置"), shortcut),
        Cmd::AddWorkspace => (tr("新建工作区…"), String::new()),
        Cmd::Refresh => (tr("刷新文件树与 Git 状态"), shortcut),
    }
}

pub(super) fn command_tooltip(cmd: Cmd, cx: &App) -> String {
    let (label, shortcut) = command_text(cmd, cx.global::<Prefs>());
    title_button_tooltip(label, Some(&shortcut))
}

pub(super) fn app_shortcut_command(action: &str) -> Option<Cmd> {
    Some(match action {
        "new_tab" => Cmd::NewTab,
        "quick_commands" => Cmd::QuickCommands,
        "close_tab" => Cmd::CloseTab,
        "next_tab" => Cmd::NextTab,
        "prev_tab" => Cmd::PrevTab,
        "split_left" => Cmd::SplitLeft,
        "split_right" => Cmd::SplitRight,
        "split_up" => Cmd::SplitUp,
        "split_down" => Cmd::SplitDown,
        "close_pane" => Cmd::ClosePane,
        "toggle_pane_zoom" => Cmd::TogglePaneZoom,
        "open_pane_workspace" => Cmd::OpenPaneWorkspace,
        "focus_prev_pane" => Cmd::FocusPreviousPane,
        "focus_next_pane" | "focus_pane" => Cmd::FocusNextPane,
        "toggle_dock" => Cmd::ToggleDock,
        "find_files" => Cmd::FindFiles,
        "search_workspace" => Cmd::SearchWorkspace,
        "toggle_sidebar" => Cmd::ToggleSidebar,
        "refresh" => Cmd::Refresh,
        _ => return None,
    })
}

pub(super) fn command_icon(cmd: Cmd) -> IconName {
    match cmd {
        Cmd::NewTab => IconName::SquareTerminal,
        Cmd::QuickCommands => IconName::SquareTerminal,
        Cmd::NewChat => IconName::Bot,
        Cmd::CloseTab => IconName::Close,
        Cmd::NextTab | Cmd::PrevTab => IconName::SquareTerminal,
        Cmd::SplitLeft | Cmd::SplitRight | Cmd::SplitUp | Cmd::SplitDown => IconName::PanelLeft,
        Cmd::ClosePane => IconName::Close,
        Cmd::TogglePaneZoom => IconName::Maximize2,
        Cmd::OpenPaneWorkspace => IconName::FolderOpen,
        Cmd::FocusPreviousPane => IconName::SquareTerminal,
        Cmd::FocusNextPane => IconName::SquareTerminal,
        Cmd::ToggleDock => IconName::PanelRight,
        Cmd::FindFiles | Cmd::SearchWorkspace => IconName::Search,
        Cmd::ToggleSidebar => IconName::PanelLeft,
        Cmd::Settings => IconName::Settings,
        Cmd::AddWorkspace => IconName::Folder,
        Cmd::Refresh => IconName::RefreshCw,
    }
}

pub(super) fn palette_shortcut_keystroke(shortcut: &str) -> Option<gpui_kit::Keystroke> {
    let mut modifiers = gpui_kit::Modifiers::default();
    let mut key = None;
    for part in shortcut.split('+') {
        match part.trim().to_ascii_lowercase().as_str() {
            "ctrl" | "control" => modifiers.control = true,
            "alt" | "option" => modifiers.alt = true,
            "shift" => modifiers.shift = true,
            "cmd" | "command" | "meta" | "win" => modifiers.platform = true,
            "←" | "left" | "arrowleft" => key = Some("left".to_string()),
            "→" | "right" | "arrowright" => key = Some("right".to_string()),
            "↑" | "up" | "arrowup" => key = Some("up".to_string()),
            "↓" | "down" | "arrowdown" => key = Some("down".to_string()),
            "" => {}
            other => key = Some(other.to_string()),
        }
    }
    Some(gpui_kit::Keystroke {
        modifiers,
        key: key?,
        key_char: None,
    })
}

pub(super) fn palette_command_item(command: Cmd, prefs: &prefs::Prefs) -> CommandItem {
    let (label, shortcut) = command_text(command, prefs);
    let display_label = label.clone();
    let display_shortcut = shortcut.clone();
    let icon = command_icon(command);
    CommandItem::new()
        .label(label)
        .keywords([shortcut])
        .child(move |_, _| {
            let kbd = palette_shortcut_keystroke(&display_shortcut).map(Kbd::new);
            h_flex()
                .w_full()
                .gap_2()
                .items_center()
                .child(Icon::new(icon).size_4())
                .child(div().flex_1().min_w_0().child(display_label.clone()))
                .children(kbd)
        })
}

impl DeckApp {
    pub(super) fn run_command(&mut self, cmd: Cmd, window: &mut Window, cx: &mut Context<Self>) {
        // Close first: commands that open another overlay must not be closed
        // by the tail of this function.
        self.close_overlays(window, cx);
        match cmd {
            Cmd::NewTab => self.new_tab(window, cx),
            Cmd::QuickCommands => {
                let target = self
                    .current_space()
                    .and_then(Space::active_pane)
                    .and_then(|pane| match &pane.kind {
                        PaneKind::Terminal(term) => term.read(cx).command_target(),
                        PaneKind::Chat(chat) => Some(chat.read(cx).command_target()),
                        PaneKind::Editor(_) | PaneKind::Diff(_) => {
                            pane.editor(cx)?.read(cx).command_target()
                        }
                    });
                crate::quick_commands::open(target, window, cx);
            }
            Cmd::NewChat => {
                self.new_chat(None, None, window, cx);
            }
            Cmd::CloseTab => {
                let index = self
                    .current_space()
                    .and_then(|space| {
                        let active = space.layout.active_tab.as_deref()?;
                        space.layout.tabs.iter().position(|tab| tab.id == active)
                    })
                    .unwrap_or(0);
                self.close_tab(index, window, cx);
            }
            Cmd::NextTab => self.select_relative_tab(true, window, cx),
            Cmd::PrevTab => self.select_relative_tab(false, window, cx),
            Cmd::SplitLeft => self.split_active(SplitDirection::Row, true, window, cx),
            Cmd::SplitRight => self.split_active(SplitDirection::Row, false, window, cx),
            Cmd::SplitUp => self.split_active(SplitDirection::Column, true, window, cx),
            Cmd::SplitDown => self.split_active(SplitDirection::Column, false, window, cx),
            Cmd::ClosePane => {
                let pane_id = self
                    .current_space()
                    .and_then(Space::active_pane_id)
                    .map(str::to_string);
                if let Some(pane_id) = pane_id {
                    self.close_pane(&pane_id, window, cx);
                }
            }
            Cmd::TogglePaneZoom => {
                let target = self.current_space().and_then(|space| {
                    Some((
                        space.active_tab()?.id.clone(),
                        space.active_pane_id()?.to_string(),
                    ))
                });
                if let Some((tab_id, pane_id)) = target {
                    self.toggle_pane_zoom(&tab_id, &pane_id, cx);
                }
            }
            Cmd::OpenPaneWorkspace => {
                let pane_id = self
                    .current_space()
                    .and_then(Space::active_pane_id)
                    .map(str::to_string);
                if let Some(pane_id) = pane_id {
                    self.open_workspace_at_pane(&pane_id, window, cx);
                }
            }
            Cmd::FocusPreviousPane => self.focus_next_pane(false, window, cx),
            Cmd::FocusNextPane => self.focus_next_pane(true, window, cx),
            Cmd::ToggleDock => self.toggle_tool_dock(window, cx),
            Cmd::FindFiles => self.open_search(SearchMode::Names, window, cx),
            Cmd::SearchWorkspace => self.open_search(SearchMode::Content, window, cx),
            Cmd::ToggleSidebar => {
                self.sidebar_collapsed = !self.sidebar_collapsed;
                cx.notify();
            }
            Cmd::Settings => self.open_settings(window, cx),
            Cmd::AddWorkspace => self.open_add_workspace(window, cx),
            Cmd::Refresh => {
                self.refresh_search(cx);
                self.reload_files(window, cx);
                self.refresh_git(cx);
            }
        }
    }
}

/// Register the window actions on the focused shell, before adding its children.
pub(super) fn register_actions(root: Div, cx: &mut Context<DeckApp>) -> Div {
    root.on_action(cx.listener(|this, _: &TogglePalette, window, cx| {
        if this.palette_active() {
            this.close_overlays(window, cx);
        } else {
            this.open_palette(window, cx);
        }
    }))
    .on_action(cx.listener(|this, _: &ToggleSettings, window, cx| {
        if this.settings.open {
            this.close_overlays(window, cx);
        } else {
            this.open_settings(window, cx);
        }
    }))
    .on_action(cx.listener(|this, _: &NewTab, window, cx| this.new_tab(window, cx)))
    .on_action(cx.listener(|this, _: &CopySelectedFile, _, cx| {
        this.copy_selected_file(false, cx);
    }))
    .on_action(cx.listener(|this, _: &CutSelectedFile, _, cx| {
        this.copy_selected_file(true, cx);
    }))
    .on_action(cx.listener(|this, _: &PasteSelectedFile, window, cx| {
        this.paste_selected_file(window, cx);
    }))
    .on_action(cx.listener(|this, _: &UndoSelectedFile, window, cx| {
        let ws_id = this.host.active_ws.clone();
        this.undo_file_op(&ws_id, window, cx);
    }))
    .on_action(cx.listener(|this, _: &DeleteSelectedFile, window, cx| {
        this.delete_selected_file(window, cx);
    }))
    .on_action(cx.listener(|this, _: &MoveFileSelectionUp, window, cx| {
        this.move_file_selection(false, window, cx);
    }))
    .on_action(cx.listener(|this, _: &MoveFileSelectionDown, window, cx| {
        this.move_file_selection(true, window, cx);
    }))
    .on_action(cx.listener(|this, _: &ExpandFileSelection, window, cx| {
        this.expand_file_selection(window, cx);
    }))
    .on_action(cx.listener(|this, _: &CollapseFileSelection, window, cx| {
        this.collapse_file_selection(window, cx);
    }))
    .on_action(cx.listener(|this, _: &ActivateSelectedFile, window, cx| {
        this.activate_selected_file(window, cx);
    }))
    .on_action(cx.listener(|this, _: &SelectAllFiles, window, cx| {
        this.select_all_files(window, cx);
    }))
    .on_action(cx.listener(|this, _: &CloseTab, window, cx| {
        let index = this
            .current_space()
            .and_then(|space| {
                let active = space.layout.active_tab.as_deref()?;
                space.layout.tabs.iter().position(|tab| tab.id == active)
            })
            .unwrap_or(0);
        this.close_tab(index, window, cx);
    }))
    .on_action(cx.listener(|this, _: &ToggleDock, window, cx| {
        this.toggle_tool_dock(window, cx);
    }))
    .on_action(cx.listener(|this, _: &SplitPaneLeft, window, cx| {
        this.split_active(SplitDirection::Row, true, window, cx);
    }))
    .on_action(cx.listener(|this, _: &SplitPaneRight, window, cx| {
        this.split_active(SplitDirection::Row, false, window, cx);
    }))
    .on_action(cx.listener(|this, _: &SplitPaneUp, window, cx| {
        this.split_active(SplitDirection::Column, true, window, cx);
    }))
    .on_action(cx.listener(|this, _: &SplitPaneDown, window, cx| {
        this.split_active(SplitDirection::Column, false, window, cx);
    }))
    .on_action(cx.listener(|this, _: &ClosePane, window, cx| {
        let pane_id = this
            .current_space()
            .and_then(Space::active_pane_id)
            .map(str::to_string);
        if let Some(pane_id) = pane_id {
            this.close_pane(&pane_id, window, cx);
        }
    }))
    .on_action(cx.listener(|this, _: &FocusPreviousPane, window, cx| {
        this.focus_next_pane(false, window, cx);
    }))
    .on_action(cx.listener(|this, _: &FocusNextPane, window, cx| {
        this.focus_next_pane(true, window, cx);
    }))
    .on_action(cx.listener(|this, _: &ToggleSidebar, _window, cx| {
        this.sidebar_collapsed = !this.sidebar_collapsed;
        cx.notify();
    }))
    .on_action(cx.listener(|this, _: &RefreshGit, window, cx| {
        if !this.tool_visible {
            return;
        }
        this.reload_files(window, cx);
        this.refresh_git(cx);
    }))
    .on_action(cx.listener(|this, _: &SaveFile, window, cx| {
        this.save_active_editor(window, cx);
    }))
    .on_action(cx.listener(|this, _: &ToggleMarkdownPreview, window, cx| {
        let Some(editor) = this
            .current_space()
            .and_then(Space::active_pane)
            .and_then(|pane| pane.editor(cx))
            .cloned()
        else {
            return;
        };
        editor.update(cx, |pane, cx| {
            pane.toggle_markdown_preview(window, cx);
        });
    }))
    .on_action(cx.listener(|this, _: &ZoomTerminalIn, _window, cx| {
        this.zoom_terminal(1.0, cx);
    }))
    .on_action(cx.listener(|this, _: &ZoomTerminalOut, _window, cx| {
        this.zoom_terminal(-1.0, cx);
    }))
    .on_action(cx.listener(|this, _: &ZoomTerminalReset, _window, cx| {
        this.reset_terminal_zoom(cx);
    }))
}
