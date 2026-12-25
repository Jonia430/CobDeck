//! The CobDeck 1.0 shell: workspaces, tabs, terminal panes, the FILES /
//! SEARCH / GIT dock, settings and the command palette.
//!
//! All chrome is gpui-kit (`Sidebar`, `TabBar`, `Tree`, `Input`, `Settings`,
//! `Button`); all data is real and comes from the `cob-*` crates.

use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, LazyLock};
use std::time::{Duration, Instant};

use cob_agent::{
    AgentHealth, AgentView, DiscoveryOptions, discover_local, resolve_registry, searchable_bins,
};
use cob_connections::{RecentEntry, RecentStore};
use cob_fs::{Cancellation, DeleteOutcome, Entry, EntryKind, FindHit, FsError};
use cob_git::{CommitOptions, GitCommit, GitRepo, GitStatus};
use cob_layout::{Layout, PaneNode, SplitDirection, TabLayout};
use cob_search::SearchOptions;
use cob_secret::SecretString;
use cob_server_client::Client;
use cob_server_protocol::{GitLogResult, GitStatusResult};
use cob_ssh::{ConnectionState, SshAuth, SshConfig, SshControl, SshSession};
use cob_workspace::{SidebarNode, Workspace, WorkspaceSet};
use gpui_kit::assets::IconName;
use gpui_kit::base::motion::{Presence, PresencePhase, Transition};
use gpui_kit::base::{ElementExt as _, Placement};
use gpui_kit::component::dock::AnyDrag;
use gpui_kit::component::{
    ActiveTheme as _, Collapsible, Disableable as _, Icon, IndexPath, Selectable as _,
    Sizable as _, StyledExt as _, TitleBar, WindowExt as _,
    animation::{EffectTransition, cubic_bezier, ease_in_out_cubic},
    button::{Button, ButtonVariants as _},
    checkbox::Checkbox,
    command::{Command, CommandGroup, CommandItem, CommandState},
    dialog::DialogFooter,
    empty::{Empty, EmptyContent, EmptyHeader, EmptyTitle},
    group_box::{GroupBox, GroupBoxVariants as _},
    h_flex,
    input::{
        Input, InputEvent, InputGroup, InputGroupAddon, InputGroupAddonAlignment, InputGroupButton,
        InputGroupInput, InputState,
    },
    kbd::Kbd,
    label::Label,
    link::Link,
    menu::{ContextMenuExt as _, DropdownMenu as _, PopupMenu, PopupMenuItem},
    notification::Notification,
    progress::Progress,
    resizable::{HandleEdge, resizable_panel, resize_handle, v_resizable},
    scroll::ScrollableElement as _,
    searchable_list::SearchableVec,
    select::{Select, SelectEvent, SelectState},
    setting::{
        NumberFieldOptions, SelectIndex, SettingField, SettingGroup, SettingItem, SettingPage,
        Settings,
    },
    sidebar::{
        Sidebar, SidebarCollapsible, SidebarGroup, SidebarHeader, SidebarItem, SidebarMenuItem,
    },
    switch::Switch,
    tab::{Tab, TabBar},
    tooltip::Tooltip,
    v_flex,
};
use gpui_kit::prelude::*;
use gpui_kit::*;
use gpui_kit::{Bounds, WindowBounds, WindowOptions, size};
use notify::{RecursiveMode, Watcher};

use crate::backend::{Backend, FsReply};
use crate::connections::{SavedLogin, SavedLoginAuth};
use crate::diff_pane::{DiffPane, DiffPaneEvent, OpenFind};
use crate::editor::{EditorEvent, EditorPane, SaveOutcome};
use crate::file_ops::{
    FileClipboard, FileDrag, FileUndo, FileUndoKind, base_name, clipboard_path, copy_name,
    dropped_path_line, is_within, join_rel, parent_of, shell_kind_for, validate_component,
    validate_rel_path,
};
use crate::frame_budget::{FrameBudget, collects_stats, should_degrade, traces_frames};
use crate::i18n::{tr, tr_args};
use crate::last_session::{self, HostRef, LastSession};
use crate::layout_store::{
    LayoutStore, MAX_SIDEBAR_WIDTH, MIN_SIDEBAR_WIDTH, PaneKind as PersistedPaneKind, PaneRecord,
    WorkspaceLayout,
};
use crate::palette::terminal_palette;
use crate::pane_dock::{PaneDockContent, PaneDockLab, PaneDockSeed, PaneDockSnapshot};
use crate::prefs::{self, Prefs};
use crate::remote::{RemoteWindow, SshFormAuth, SshFormData, expand_remote_tilde};
use crate::remote_server::ConnectBackendError;
use crate::search_model::{
    ContentFileRow, SearchMode, SearchQueryOptions, SearchToggle, group_search_hits, hit_count,
};
use crate::server_backend::ServerFs;
use crate::server_events::{
    BackfillDecision, EventDecision, ServerEventAction, ServerEventCursor, ServerEventGuard,
    guard_is_current, subscription_topics,
};
use crate::server_git::{commits_from_protocol, status_from_protocol};
use crate::server_session::{ServerSessionKey, ServerSessionRegistry, ServerSessionScope};
use crate::terminal_pane::{PaneEvent, TerminalPane};
use crate::terminal_title_buttons::TerminalTitleButtonEditor;
use crate::tool_panel::{
    FilesGitData, FilesGitFile, FilesToolData, GitToolCommit, GitToolData, GitToolFile,
    SearchToolData, ToolPanel,
};
use crate::ui::agent_icon::{
    agent_icon as agent_identity_icon, session_icon as session_identity_icon,
};
use crate::ui::motion::{StatusMotion, software_renderer, status_motion_permitted};
use crate::ui::password_toggle::PasswordToggle;
use crate::ui::status::{self, Flags, Indicator, StatusTone};
use crate::ui::status_mark::{StatusMarkSpec, StatusMarkView};
use crate::updates::{self, UpdateCheck, UpdateDownload};
use crate::window_close::{window_close_body, window_close_confirm_label, window_close_title};

/// The product mark keeps its embedded colors; GPUI's monochrome SVG path
/// would turn its opaque background into a solid text-colored block.
static APP_LOGO: LazyLock<Arc<Image>> = LazyLock::new(|| {
    Arc::new(Image::from_bytes(
        ImageFormat::Png,
        include_bytes!("../assets/icon-titlebar.png").to_vec(),
    ))
});

// ---------------------------------------------------------------------------
// Actions and shortcuts
// ---------------------------------------------------------------------------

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

pub fn bind_keys(cx: &mut App) {
    cx.bind_keys([
        KeyBinding::new("ctrl-c", CopySelectedFile, Some("Tree")),
        KeyBinding::new("ctrl-x", CutSelectedFile, Some("Tree")),
        KeyBinding::new("ctrl-v", PasteSelectedFile, Some("Tree")),
        KeyBinding::new("ctrl-z", UndoSelectedFile, Some("Tree")),
        KeyBinding::new("delete", DeleteSelectedFile, Some("Tree")),
        KeyBinding::new("up", MoveFileSelectionUp, Some("Tree")),
        KeyBinding::new("down", MoveFileSelectionDown, Some("Tree")),
        KeyBinding::new("left", CollapseFileSelection, Some("Tree")),
        KeyBinding::new("right", ExpandFileSelection, Some("Tree")),
        KeyBinding::new("enter", ActivateSelectedFile, Some("Tree")),
        // Settings controls own Enter (dropdowns, switches, buttons); the
        // enclosing dialog's Confirm binding must not swallow it.
        KeyBinding::new("enter", gpui_kit::NoAction, Some("SettingsCard")),
        KeyBinding::new("ctrl-a", SelectAllFiles, Some("Tree")),
        KeyBinding::new("ctrl-f", OpenFind, Some("Diff")),
    ]);
    cob_term_gpui::bind_terminal_keys(cx);
}

// ---------------------------------------------------------------------------
// Model
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ToolKind {
    Files,
    Search,
    Git,
}

impl ToolKind {
    pub(crate) fn title(self) -> &'static str {
        match self {
            Self::Files => "FILES",
            Self::Search => "SEARCH",
            Self::Git => "GIT",
        }
    }

    pub(crate) fn icon(self) -> IconName {
        match self {
            Self::Files => IconName::Folder,
            Self::Search => IconName::Search,
            Self::Git => IconName::GitBranch,
        }
    }

    pub(crate) fn panel_name(self) -> &'static str {
        match self {
            Self::Files => "cobdeck-files",
            Self::Search => "cobdeck-search",
            Self::Git => "cobdeck-git",
        }
    }

    pub(crate) fn index(self) -> usize {
        match self {
            Self::Files => 0,
            Self::Search => 1,
            Self::Git => 2,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Cmd {
    NewTab,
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
    ToggleSidebar,
    Settings,
    AddWorkspace,
    NewLocalWindow,
    ConnectSsh,
    Refresh,
}

const COMMANDS: &[Cmd] = &[
    Cmd::NewTab,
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
    Cmd::ToggleSidebar,
    Cmd::Settings,
    Cmd::AddWorkspace,
    Cmd::NewLocalWindow,
    Cmd::ConnectSsh,
    Cmd::Refresh,
];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PaletteGroup {
    Terminal,
    Workspace,
    View,
    Connections,
    Settings,
}

const PALETTE_GROUPS: &[PaletteGroup] = &[
    PaletteGroup::Terminal,
    PaletteGroup::Workspace,
    PaletteGroup::View,
    PaletteGroup::Connections,
    PaletteGroup::Settings,
];

impl PaletteGroup {
    fn label(self) -> String {
        match self {
            Self::Terminal => tr("终端"),
            Self::Workspace => tr("工作区"),
            Self::View => tr("界面"),
            Self::Connections => tr("连接"),
            Self::Settings => tr("设置"),
        }
    }

    fn commands(self) -> &'static [Cmd] {
        match self {
            Self::Terminal => &[
                Cmd::NewTab,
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
                Cmd::AddWorkspace,
                Cmd::OpenPaneWorkspace,
                Cmd::NewLocalWindow,
            ],
            Self::View => &[Cmd::ToggleDock, Cmd::ToggleSidebar, Cmd::Refresh],
            Self::Connections => &[Cmd::ConnectSsh],
            Self::Settings => &[Cmd::Settings],
        }
    }
}

fn command_shortcut_action(cmd: Cmd) -> Option<&'static str> {
    Some(match cmd {
        Cmd::NewTab => "new_tab",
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
        Cmd::ToggleSidebar => "toggle_sidebar",
        Cmd::Settings => "settings",
        Cmd::Refresh => "refresh",
        Cmd::AddWorkspace | Cmd::NewLocalWindow | Cmd::ConnectSsh => return None,
    })
}

fn command_text(cmd: Cmd, prefs: &prefs::Prefs) -> (String, String) {
    let shortcut = command_shortcut_action(cmd)
        .and_then(|action| prefs.shortcuts.get(action))
        .cloned()
        .unwrap_or_default();
    match cmd {
        Cmd::NewTab => (tr("新建终端标签页"), shortcut),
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
        Cmd::ToggleSidebar => (tr("折叠 / 展开工作区侧栏"), shortcut),
        Cmd::Settings => (tr("打开设置"), shortcut),
        Cmd::AddWorkspace => (tr("添加工作区…"), String::new()),
        Cmd::NewLocalWindow => (tr("打开本地窗口"), String::new()),
        Cmd::ConnectSsh => (tr("连接 SSH…"), String::new()),
        Cmd::Refresh => (tr("刷新文件树与 Git 状态"), shortcut),
    }
}

fn app_shortcut_command(action: &str) -> Option<Cmd> {
    Some(match action {
        "new_tab" => Cmd::NewTab,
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
        "toggle_sidebar" => Cmd::ToggleSidebar,
        "refresh" => Cmd::Refresh,
        _ => return None,
    })
}

/// Strip quotes that Explorer and shells add when they copy a path.
fn palette_path_text(query: &str) -> Option<&str> {
    let text = query.trim();
    if text.is_empty() {
        return None;
    }
    let bytes = text.as_bytes();
    if bytes.len() >= 2 && matches!(bytes[0], b'"' | b'\'') && bytes[bytes.len() - 1] == bytes[0] {
        let inner = &text[1..text.len() - 1];
        return (!inner.trim().is_empty()).then_some(inner);
    }
    Some(text)
}

/// Resolve a command-palette query that names a real file. Relative paths are
/// resolved from the active workspace, while absolute paths may point anywhere
/// on the local machine.
fn palette_file_path(query: &str, workspace_root: Option<&Path>) -> Option<PathBuf> {
    let text = palette_path_text(query)?;
    let requested = PathBuf::from(text);
    let candidate = if requested.is_absolute() {
        requested
    } else {
        workspace_root?.join(requested)
    };
    let canonical = std::fs::canonicalize(candidate).ok()?;
    canonical.is_file().then_some(canonical)
}

fn workspace_file_path(root: &Path, path: &Path) -> Option<String> {
    let relative = path.strip_prefix(root).ok()?;
    let relative = relative.to_string_lossy().replace('\\', "/");
    (!relative.is_empty()).then_some(relative)
}

/// A remote file addressed by the command palette. Workspace-relative paths
/// go through the workspace backend; absolute paths outside it get a backend
/// rooted at their parent, like an external local file.
#[derive(Clone, Debug, PartialEq, Eq)]
enum RemotePalettePath {
    Workspace { relative: String, absolute: String },
    External { absolute: String },
}

impl RemotePalettePath {
    fn into_target(self, ws_id: String) -> PaletteFileTarget {
        match self {
            Self::Workspace { relative, absolute } => PaletteFileTarget::RemoteWorkspace {
                ws_id,
                relative,
                absolute,
            },
            Self::External { absolute } => PaletteFileTarget::RemoteExternal { ws_id, absolute },
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum PaletteFileTarget {
    Local(PathBuf),
    RemoteWorkspace {
        ws_id: String,
        relative: String,
        absolute: String,
    },
    RemoteExternal {
        ws_id: String,
        absolute: String,
    },
}

impl PaletteFileTarget {
    fn label_path(&self) -> String {
        match self {
            Self::Local(path) => path.to_string_lossy().into_owned(),
            Self::RemoteWorkspace { absolute, .. } | Self::RemoteExternal { absolute, .. } => {
                absolute.clone()
            }
        }
    }
}

/// The asynchronous remote path probe behind the command palette.
#[derive(Default)]
struct RemotePaletteLookup {
    /// The query whose probe is stored in `resolved`.
    query: String,
    /// Bumped per query/close; a late SFTP probe for an older query is dropped.
    generation: u64,
    resolved: Option<RemotePalettePath>,
}

/// Canonicalize a POSIX absolute path lexically. Remote paths are POSIX, so a
/// backslash is a legal file-name byte rather than a separator.
fn normalize_posix_absolute(path: &str) -> Option<String> {
    if !path.starts_with('/') || path.contains('\0') || path.chars().any(char::is_control) {
        return None;
    }
    let mut parts = Vec::new();
    for part in path.split('/') {
        match part {
            "" | "." => {}
            ".." => {
                parts.pop();
            }
            other => parts.push(other),
        }
    }
    Some(format!("/{}", parts.join("/")))
}

fn posix_relative_to(root: &str, path: &str) -> Option<String> {
    if root == "/" {
        let rest = path.strip_prefix('/')?;
        return (!rest.is_empty()).then(|| rest.to_string());
    }
    let rest = path.strip_prefix(root)?.strip_prefix('/')?;
    (!rest.is_empty()).then(|| rest.to_string())
}

/// Interpret a command-palette query as a remote file path. Relative paths
/// and `~/` are resolved against the active workspace root and the remote
/// login directory; absolute paths outside the workspace stay absolute.
fn palette_remote_path(query: &str, workspace_root: &str, home: &str) -> Option<RemotePalettePath> {
    let text = palette_path_text(query)?;
    if text.contains('\0') || text.chars().any(char::is_control) {
        return None;
    }
    let expanded = if text == "~" || text.starts_with("~/") {
        crate::remote::expand_remote_tilde(text, home)
    } else {
        text.to_string()
    };
    if expanded.contains('\0') || expanded.chars().any(char::is_control) {
        return None;
    }
    let root = normalize_posix_absolute(workspace_root.trim())?;
    let raw = if expanded.starts_with('/') {
        expanded
    } else if expanded.starts_with('~') {
        // `~user` is left to the server, as in a remote shell.
        return None;
    } else if root == "/" {
        format!("/{expanded}")
    } else {
        format!("{root}/{expanded}")
    };
    let absolute = normalize_posix_absolute(&raw)?;
    if absolute == root || absolute == "/" {
        return None;
    }
    match posix_relative_to(&root, &absolute) {
        Some(relative) => Some(RemotePalettePath::Workspace { relative, absolute }),
        None => Some(RemotePalettePath::External { absolute }),
    }
}

fn shortcut_can_record(keystroke: &gpui_kit::Keystroke) -> bool {
    if keystroke.modifiers.control || keystroke.modifiers.alt || keystroke.modifiers.platform {
        return true;
    }
    let key = keystroke.key.to_ascii_lowercase();
    key.strip_prefix('f')
        .and_then(|number| number.parse::<u8>().ok())
        .is_some_and(|number| (1..=24).contains(&number))
}

fn focused_editor_input(window: &Window) -> bool {
    window.context_stack().iter().any(|context| {
        context
            .get("mode")
            .is_some_and(|mode| mode.as_ref() == "editor")
    })
}

fn focused_markdown_editor(window: &Window) -> bool {
    window
        .context_stack()
        .iter()
        .any(|context| context.contains("MarkdownEditor"))
}

fn command_icon(cmd: Cmd) -> IconName {
    match cmd {
        Cmd::NewTab => IconName::SquareTerminal,
        Cmd::CloseTab => IconName::Close,
        Cmd::NextTab | Cmd::PrevTab => IconName::SquareTerminal,
        Cmd::SplitLeft | Cmd::SplitRight | Cmd::SplitUp | Cmd::SplitDown => IconName::PanelLeft,
        Cmd::ClosePane => IconName::Close,
        Cmd::TogglePaneZoom => IconName::Maximize2,
        Cmd::OpenPaneWorkspace => IconName::FolderOpen,
        Cmd::FocusPreviousPane => IconName::SquareTerminal,
        Cmd::FocusNextPane => IconName::SquareTerminal,
        Cmd::ToggleDock => IconName::PanelRight,
        Cmd::ToggleSidebar => IconName::PanelLeft,
        Cmd::Settings => IconName::Settings,
        Cmd::AddWorkspace => IconName::Folder,
        Cmd::NewLocalWindow => IconName::SquareTerminal,
        Cmd::ConnectSsh => IconName::Globe,
        Cmd::Refresh => IconName::RefreshCw,
    }
}

fn palette_shortcut_keystroke(shortcut: &str) -> Option<gpui_kit::Keystroke> {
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

fn palette_command_item(command: Cmd, prefs: &prefs::Prefs) -> CommandItem {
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

enum PaneKind {
    Terminal(Entity<TerminalPane>),
    Editor(Entity<EditorPane>),
    Diff(Entity<DiffPane>),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PaneKindTag {
    Terminal,
    Editor,
    Diff,
}

/// Preview slots are tracked per kind so switching among files does not
/// replace an open diff preview and vice versa.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PreviewKind {
    File,
    Diff,
}

impl PreviewKind {
    fn for_tag(tag: PaneKindTag) -> Option<Self> {
        match tag {
            PaneKindTag::Editor => Some(Self::File),
            PaneKindTag::Diff => Some(Self::Diff),
            PaneKindTag::Terminal => None,
        }
    }

    fn pane_tag(self) -> PaneKindTag {
        match self {
            Self::File => PaneKindTag::Editor,
            Self::Diff => PaneKindTag::Diff,
        }
    }
}

struct PaneItem {
    kind: PaneKind,
    _sub: Option<Subscription>,
}

impl PaneItem {
    fn title(&self, cx: &App) -> SharedString {
        match &self.kind {
            PaneKind::Terminal(pane) => pane.read(cx).title(),
            PaneKind::Editor(editor) => editor.read(cx).title(),
            PaneKind::Diff(diff) => diff.read(cx).title(),
        }
    }

    fn icon(&self) -> IconName {
        match self.kind {
            PaneKind::Terminal(_) => IconName::SquareTerminal,
            PaneKind::Editor(_) => IconName::FileText,
            PaneKind::Diff(_) => IconName::GitBranch,
        }
    }

    fn kind_tag(&self) -> PaneKindTag {
        match self.kind {
            PaneKind::Terminal(_) => PaneKindTag::Terminal,
            PaneKind::Editor(_) => PaneKindTag::Editor,
            PaneKind::Diff(_) => PaneKindTag::Diff,
        }
    }

    fn terminal(&self) -> Option<&Entity<TerminalPane>> {
        match &self.kind {
            PaneKind::Terminal(pane) => Some(pane),
            PaneKind::Editor(_) | PaneKind::Diff(_) => None,
        }
    }

    fn editor(&self) -> Option<&Entity<EditorPane>> {
        match &self.kind {
            PaneKind::Editor(editor) => Some(editor),
            PaneKind::Terminal(_) | PaneKind::Diff(_) => None,
        }
    }

    fn diff(&self) -> Option<&Entity<DiffPane>> {
        match &self.kind {
            PaneKind::Diff(diff) => Some(diff),
            PaneKind::Terminal(_) | PaneKind::Editor(_) => None,
        }
    }

    fn is_file(&self) -> bool {
        matches!(self.kind, PaneKind::Editor(_) | PaneKind::Diff(_))
    }

    fn is_dirty(&self, cx: &App) -> bool {
        self.editor()
            .is_some_and(|editor| editor.read(cx).is_dirty())
    }

    fn close_risk(&self, cx: &App) -> CloseRisk {
        CloseRisk {
            dirty_files: usize::from(self.is_dirty(cx)),
            running_terminals: usize::from(
                self.terminal()
                    .is_some_and(|terminal| terminal.read(cx).has_running_process()),
            ),
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct CloseRisk {
    dirty_files: usize,
    running_terminals: usize,
}

impl CloseRisk {
    fn requires_confirmation(self) -> bool {
        self.dirty_files > 0 || self.running_terminals > 0
    }

    fn add(self, other: Self) -> Self {
        Self {
            dirty_files: self.dirty_files + other.dirty_files,
            running_terminals: self.running_terminals + other.running_terminals,
        }
    }
}

#[derive(Clone)]
enum CloseTarget {
    Pane(String),
    Tabs(Vec<String>),
}

fn close_running_message(target: &CloseTarget, risk: CloseRisk) -> String {
    match target {
        CloseTarget::Pane(_) => {
            tr("当前终端窗格中仍有程序正在运行。关闭窗格会终止该程序及其子进程。")
        }
        CloseTarget::Tabs(_) if risk.dirty_files > 0 => tr_args(
            "有 {files} 个文件未保存，{terminals} 个终端仍在运行。关闭标签页会丢弃修改并终止正在运行的程序。",
            &[
                ("files", risk.dirty_files.to_string()),
                ("terminals", risk.running_terminals.to_string()),
            ],
        ),
        CloseTarget::Tabs(_) => tr_args(
            "有 {terminals} 个终端窗格仍在运行程序。关闭标签页会终止这些程序及其子进程。",
            &[("terminals", risk.running_terminals.to_string())],
        ),
    }
}

fn unix_now_secs() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|duration| duration.as_secs())
        .unwrap_or(0)
}

#[cfg(test)]
mod close_guard_tests {
    use super::CloseRisk;

    #[test]
    fn close_confirmation_covers_unsaved_files_and_running_terminals() {
        assert!(!CloseRisk::default().requires_confirmation());
        assert!(
            CloseRisk {
                dirty_files: 1,
                running_terminals: 0,
            }
            .requires_confirmation()
        );
        assert!(
            CloseRisk {
                dirty_files: 0,
                running_terminals: 1,
            }
            .requires_confirmation()
        );
    }
}

/// What the terminal header's quick-open-workspace button does.
#[derive(Clone, Debug, PartialEq, Eq)]
enum WorkspaceAction {
    /// The folder is already the active workspace.
    Noop,
    /// An existing workspace has this root.
    Switch(String),
    /// No workspace has this root yet.
    Create,
}

/// Keep quick-open idempotent: never duplicate a workspace and do not churn
/// the active workspace when the pane is already sitting at its root.
fn workspace_action(existing: Option<String>, active_id: Option<&str>) -> WorkspaceAction {
    match existing {
        Some(id) if Some(id.as_str()) == active_id => WorkspaceAction::Noop,
        Some(id) => WorkspaceAction::Switch(id),
        None => WorkspaceAction::Create,
    }
}

#[derive(Clone)]
struct TabDrag {
    tab_id: String,
    source_index: usize,
    title: SharedString,
}

/// Where a dragged top-level tab would land inside the visible pane area.
#[derive(Clone, Debug, PartialEq)]
struct TabLayoutDropPreview {
    source_tab_id: String,
    target_tab_id: String,
    target_pane_id: String,
    placement: Placement,
    /// Highlight rectangle relative to the pane-area wrapper.
    left: f32,
    top: f32,
    width: f32,
    height: f32,
}

/// Where a dragged pane would land in the top-level tab strip, and which pane
/// is being dragged. A drop creates a new tab for that pane at this slot.
#[derive(Clone, Debug, PartialEq)]
struct PaneTabDropPreview {
    pane_id: String,
    /// Insertion index counted against the tab strip before the source tab
    /// loses the pane.
    insertion_index: usize,
    /// The pointer is in the left half of the strip, so the hint sits on the
    /// opposite side and stays clear of the drag preview that follows the
    /// pointer to the right.
    pointer_on_left: bool,
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct PaneSlotRect {
    left: f32,
    top: f32,
    width: f32,
    height: f32,
}

impl PaneSlotRect {
    fn contains(&self, x: f32, y: f32) -> bool {
        x >= self.left
            && x <= self.left + self.width
            && y >= self.top
            && y <= self.top + self.height
    }

    fn center_distance(&self, x: f32, y: f32) -> f32 {
        let dx = x - (self.left + self.width * 0.5);
        let dy = y - (self.top + self.height * 0.5);
        dx * dx + dy * dy
    }

    fn highlight(self, placement: Placement) -> Self {
        let half_width = self.width * 0.5;
        let half_height = self.height * 0.5;
        match placement {
            Placement::Left => Self {
                width: half_width,
                ..self
            },
            Placement::Right => Self {
                left: self.left + half_width,
                width: half_width,
                ..self
            },
            Placement::Top => Self {
                height: half_height,
                ..self
            },
            Placement::Bottom => Self {
                top: self.top + half_height,
                height: half_height,
                ..self
            },
        }
    }
}

/// Split the visible pane rectangle using the same ratios as the layout tree.
fn collect_pane_slots(node: &PaneNode, rect: PaneSlotRect, out: &mut Vec<(String, PaneSlotRect)>) {
    match node {
        PaneNode::Leaf { pane_id } => out.push((pane_id.clone(), rect)),
        PaneNode::Split {
            direction,
            ratio,
            first,
            second,
            ..
        } => {
            let ratio = ratio.clamp(0.0, 1.0);
            match direction {
                SplitDirection::Row => {
                    let first_width = rect.width * ratio;
                    collect_pane_slots(
                        first,
                        PaneSlotRect {
                            width: first_width,
                            ..rect
                        },
                        out,
                    );
                    collect_pane_slots(
                        second,
                        PaneSlotRect {
                            left: rect.left + first_width,
                            width: rect.width - first_width,
                            ..rect
                        },
                        out,
                    );
                }
                SplitDirection::Column => {
                    let first_height = rect.height * ratio;
                    collect_pane_slots(
                        first,
                        PaneSlotRect {
                            height: first_height,
                            ..rect
                        },
                        out,
                    );
                    collect_pane_slots(
                        second,
                        PaneSlotRect {
                            top: rect.top + first_height,
                            height: rect.height - first_height,
                            ..rect
                        },
                        out,
                    );
                }
            }
        }
    }
}

fn tab_drop_placement(rect: PaneSlotRect, x: f32, y: f32) -> Placement {
    let center_x = rect.left + rect.width * 0.5;
    let center_y = rect.top + rect.height * 0.5;
    let dx = (x - center_x).abs();
    let dy = (y - center_y).abs();
    if dx >= dy {
        if x < center_x {
            Placement::Left
        } else {
            Placement::Right
        }
    } else if y < center_y {
        Placement::Top
    } else {
        Placement::Bottom
    }
}

#[cfg(test)]
mod tab_layout_drop_tests {
    use super::{PaneNode, PaneSlotRect, SplitDirection, collect_pane_slots, tab_drop_placement};
    use gpui_kit::base::Placement;

    fn rect(left: f32, top: f32, width: f32, height: f32) -> PaneSlotRect {
        PaneSlotRect {
            left,
            top,
            width,
            height,
        }
    }

    #[test]
    fn slots_follow_the_split_tree_ratios() {
        let root = PaneNode::Split {
            split_id: "s1".into(),
            direction: SplitDirection::Row,
            ratio: 0.25,
            first: Box::new(PaneNode::leaf("p1")),
            second: Box::new(PaneNode::Split {
                split_id: "s2".into(),
                direction: SplitDirection::Column,
                ratio: 0.5,
                first: Box::new(PaneNode::leaf("p2")),
                second: Box::new(PaneNode::leaf("p3")),
            }),
        };
        let mut slots = Vec::new();
        collect_pane_slots(&root, rect(0.0, 0.0, 800.0, 400.0), &mut slots);

        assert_eq!(
            slots,
            vec![
                ("p1".into(), rect(0.0, 0.0, 200.0, 400.0)),
                ("p2".into(), rect(200.0, 0.0, 600.0, 200.0)),
                ("p3".into(), rect(200.0, 200.0, 600.0, 200.0)),
            ]
        );
    }

    #[test]
    fn placement_picks_the_nearest_pane_edge() {
        let slot = rect(100.0, 50.0, 400.0, 300.0);
        assert_eq!(tab_drop_placement(slot, 110.0, 180.0), Placement::Left);
        assert_eq!(tab_drop_placement(slot, 490.0, 180.0), Placement::Right);
        assert_eq!(tab_drop_placement(slot, 300.0, 55.0), Placement::Top);
        assert_eq!(tab_drop_placement(slot, 300.0, 340.0), Placement::Bottom);
    }

    #[test]
    fn highlight_covers_the_drop_side() {
        let slot = rect(100.0, 50.0, 400.0, 300.0);
        assert_eq!(
            slot.highlight(Placement::Left),
            rect(100.0, 50.0, 200.0, 300.0)
        );
        assert_eq!(
            slot.highlight(Placement::Right),
            rect(300.0, 50.0, 200.0, 300.0)
        );
        assert_eq!(
            slot.highlight(Placement::Top),
            rect(100.0, 50.0, 400.0, 150.0)
        );
        assert_eq!(
            slot.highlight(Placement::Bottom),
            rect(100.0, 200.0, 400.0, 150.0)
        );
    }
}

/// A tab is a compact title chip while a pane is a whole terminal surface.
/// Keep their drag previews separate so the preview communicates what is moving.
struct TabDragGhost {
    title: SharedString,
}

impl Render for TabDragGhost {
    fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .id("v1-tab-drag-ghost")
            .max_w(px(240.0))
            .truncate()
            .opacity(0.82)
            .child(
                Tab::new()
                    .selected(true)
                    .label(self.title.clone())
                    .h(px(30.0)),
            )
    }
}

/// A host, workspace, group, or session row dragged inside the sidebar. The
/// host is `None` in a local window and `Some(host)` in a remote window.
/// Workspaces and groups may only be reordered inside their own host.
#[derive(Clone, Debug, PartialEq, Eq)]
enum SidebarRowDrag {
    Host {
        id: String,
        label: String,
    },
    Workspace {
        host: Option<String>,
        id: String,
        label: String,
    },
    Group {
        host: Option<String>,
        id: String,
        label: String,
    },
    Session {
        workspace_id: String,
        pane_id: String,
        label: String,
    },
}

impl SidebarRowDrag {
    fn label(&self) -> &str {
        match self {
            Self::Host { label, .. }
            | Self::Workspace { label, .. }
            | Self::Group { label, .. }
            | Self::Session { label, .. } => label,
        }
    }
}

/// A session row is identified by both ids because pane ids are local to a
/// workspace and can repeat on another workspace or host.
#[derive(Clone, Debug, PartialEq, Eq)]
struct SessionKey {
    workspace_id: String,
    pane_id: String,
}

impl SessionKey {
    fn new(workspace_id: impl Into<String>, pane_id: impl Into<String>) -> Self {
        Self {
            workspace_id: workspace_id.into(),
            pane_id: pane_id.into(),
        }
    }
}

/// How the session section orders its rows. Default keeps the stable
/// sidebar/manual order; Priority sorts live by the status-indicator
/// precedence, using the default order to break ties.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum SessionSortMode {
    #[default]
    Default,
    Priority,
}

/// A compact copy of the dragged workspace/group that follows the pointer.
/// The insertion edge stays on the target row; this preview answers "what is
/// moving" while the line answers "where will it land".
struct SidebarDragGhost {
    label: String,
}

impl Render for SidebarDragGhost {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .id("v1-sidebar-drag-ghost")
            .w(px(190.0))
            .h(px(30.0))
            .px_2()
            .flex()
            .items_center()
            .gap_2()
            .rounded(px(6.0))
            .border_1()
            .border_color(cx.theme().border)
            .bg(cx.theme().sidebar)
            .shadow_md()
            .opacity(0.86)
            .child(
                div()
                    .flex_1()
                    .min_w(px(0.0))
                    .overflow_hidden()
                    .child(Label::new(self.label.clone())),
            )
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum SidebarDropTarget {
    HostOrder {
        id: String,
        after_target: bool,
    },
    Workspace {
        host: Option<String>,
        id: String,
        after_target: bool,
    },
    /// A workspace dropped on this row joins the group.
    Group {
        host: Option<String>,
        id: String,
    },
    /// A group dropped on this row is inserted before or after it.
    GroupOrder {
        host: Option<String>,
        id: String,
        after_target: bool,
    },
    Session {
        workspace_id: String,
        pane_id: String,
        after_target: bool,
    },
}

/// The stable part of a sidebar row's drop target. The actual before/after
/// edge is resolved by the live preview or the drag direction.
#[derive(Clone, Debug, PartialEq, Eq)]
enum SidebarRowTarget {
    Host {
        id: String,
    },
    Workspace {
        host: Option<String>,
        id: String,
    },
    Group {
        host: Option<String>,
        id: String,
    },
    Session {
        workspace_id: String,
        pane_id: String,
    },
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct SidebarRowPreview {
    highlight: bool,
    insertion_after: Option<bool>,
}

#[derive(Clone)]
struct SidebarStatusLamp {
    indicator: Indicator,
    mark: Option<(Entity<StatusMarkView>, StatusMarkSpec, bool)>,
}

#[derive(Clone)]
struct SidebarRow {
    item: SidebarMenuItem,
    status_lamp: Option<SidebarStatusLamp>,
    drag: Option<SidebarRowDrag>,
    target: Option<SidebarRowTarget>,
    preview: SidebarRowPreview,
}

impl SidebarRow {
    fn draggable(
        item: SidebarMenuItem,
        drag: SidebarRowDrag,
        target: SidebarRowTarget,
        preview: SidebarRowPreview,
    ) -> Self {
        Self {
            item,
            status_lamp: None,
            drag: Some(drag),
            target: Some(target),
            preview,
        }
    }

    fn with_status_lamp(mut self, lamp: Option<SidebarStatusLamp>) -> Self {
        self.status_lamp = lamp;
        self
    }
}

fn sidebar_row_preview(
    current: Option<&SidebarDropTarget>,
    target: &SidebarRowTarget,
) -> SidebarRowPreview {
    match (current, target) {
        (
            Some(SidebarDropTarget::HostOrder { id, after_target }),
            SidebarRowTarget::Host { id: row_id },
        ) if id == row_id => SidebarRowPreview {
            highlight: false,
            insertion_after: Some(*after_target),
        },
        (
            Some(SidebarDropTarget::Workspace {
                host,
                id,
                after_target,
            }),
            SidebarRowTarget::Workspace {
                host: row_host,
                id: row_id,
            },
        ) if host == row_host && id == row_id => SidebarRowPreview {
            highlight: true,
            insertion_after: Some(*after_target),
        },
        (
            Some(SidebarDropTarget::Group { host, id }),
            SidebarRowTarget::Group {
                host: row_host,
                id: row_id,
            },
        ) if host == row_host && id == row_id => SidebarRowPreview {
            highlight: true,
            insertion_after: None,
        },
        (
            Some(SidebarDropTarget::GroupOrder {
                host,
                id,
                after_target,
            }),
            SidebarRowTarget::Group {
                host: row_host,
                id: row_id,
            },
        ) if host == row_host && id == row_id => SidebarRowPreview {
            highlight: false,
            insertion_after: Some(*after_target),
        },
        (
            Some(SidebarDropTarget::Session {
                workspace_id,
                pane_id,
                after_target,
            }),
            SidebarRowTarget::Session {
                workspace_id: row_workspace,
                pane_id: row_pane,
            },
        ) if workspace_id == row_workspace && pane_id == row_pane => SidebarRowPreview {
            highlight: true,
            insertion_after: Some(*after_target),
        },
        _ => SidebarRowPreview::default(),
    }
}

/// When a release arrives before the pointer has painted an insertion edge,
/// moving down inserts after the target and moving up inserts before it.
fn sidebar_drag_prefers_after(source: Option<usize>, target: Option<usize>) -> bool {
    source
        .zip(target)
        .is_some_and(|(source, target)| source < target)
}

/// Move an id immediately before or after a target id. Host, workspace, and
/// session rows use the same insertion semantics.
fn move_id_order(ids: &mut Vec<String>, id: &str, target_id: &str, after_target: bool) -> bool {
    let Some(source_index) = ids.iter().position(|candidate| candidate == id) else {
        return false;
    };
    let Some(target_index) = ids.iter().position(|candidate| candidate == target_id) else {
        return false;
    };
    if source_index == target_index {
        return false;
    }
    let mut insertion_index = target_index + usize::from(after_target);
    if source_index < insertion_index {
        insertion_index -= 1;
    }
    let unchanged = insertion_index == source_index;
    let moved = ids.remove(source_index);
    ids.insert(insertion_index.min(ids.len()), moved);
    !unchanged
}

/// The workspace order for the session section. Wide scope deliberately uses
/// the sidebar order as-is: the active workspace must not jump to the front
/// when a session from another workspace is clicked.
fn session_workspace_ids(
    show_all: bool,
    active_workspace: &str,
    ordered_workspaces: impl IntoIterator<Item = String>,
    hidden_workspaces: &HashSet<String>,
) -> Vec<String> {
    if show_all {
        ordered_workspaces
            .into_iter()
            .filter(|workspace_id| !hidden_workspaces.contains(workspace_id))
            .collect()
    } else {
        vec![active_workspace.to_string()]
    }
}

/// Apply the current session sort. A manual order is applied first so it is
/// also the stable tie-breaker for Priority mode and for rows not yet present
/// in that order.
fn sort_session_rows<T>(
    rows: &mut [T],
    mode: SessionSortMode,
    manual_order: &[SessionKey],
    key: impl Fn(&T) -> Option<SessionKey>,
    priority_rank: impl Fn(&T) -> u8,
) {
    if !manual_order.is_empty() {
        rows.sort_by_key(|row| {
            key(row)
                .and_then(|key| manual_order.iter().position(|ordered| ordered == &key))
                .unwrap_or(usize::MAX)
        });
    }
    if mode == SessionSortMode::Priority {
        rows.sort_by_key(|row| priority_rank(row));
    }
}

/// Move one combined session key before or after another. This is the wide
/// session list's equivalent of the workspace id reorder helper.
fn move_session_key_order(
    keys: &mut Vec<SessionKey>,
    source: &SessionKey,
    target: &SessionKey,
    after_target: bool,
) -> bool {
    let Some(source_index) = keys.iter().position(|candidate| candidate == source) else {
        return false;
    };
    let Some(target_index) = keys.iter().position(|candidate| candidate == target) else {
        return false;
    };
    if source_index == target_index {
        return false;
    }
    let mut insertion_index = target_index + usize::from(after_target);
    if source_index < insertion_index {
        insertion_index -= 1;
    }
    let unchanged = insertion_index == source_index;
    let moved = keys.remove(source_index);
    keys.insert(insertion_index.min(keys.len()), moved);
    !unchanged
}

/// Replace one workspace's relative positions inside the combined manual
/// order without moving rows that belong to other workspaces.
fn replace_workspace_session_order(
    order: &mut Vec<SessionKey>,
    workspace_id: &str,
    pane_ids: &[String],
) {
    let mut replacements = pane_ids
        .iter()
        .map(|pane_id| SessionKey::new(workspace_id, pane_id));
    let mut rebuilt = Vec::with_capacity(order.len().max(pane_ids.len()));
    for key in order.iter() {
        if key.workspace_id == workspace_id {
            if let Some(replacement) = replacements.next() {
                rebuilt.push(replacement);
            }
        } else {
            rebuilt.push(key.clone());
        }
    }
    rebuilt.extend(replacements);
    *order = rebuilt;
}

/// Dragging rightwards lands after the target; dragging leftwards lands before
/// it. This makes moving either direction to the adjacent tab possible.
fn tab_drop_after_target(source_index: usize, target_index: usize) -> bool {
    source_index < target_index
}

fn relative_tab_index(current: usize, len: usize, forward: bool) -> usize {
    if forward {
        (current + 1) % len
    } else {
        (current + len - 1) % len
    }
}

/// Layout written to disk excludes runtime preview tabs. Only pinned tabs and
/// regular terminal tabs are restored on the next launch; an unpinned preview
/// tab is ephemeral and must not come back as a regular tab.
fn persisted_layout_without_preview_tabs(
    layout: &Layout,
    is_preview: impl Fn(&str) -> bool,
) -> Layout {
    let tabs: Vec<TabLayout> = layout
        .tabs
        .iter()
        .filter(|tab| !is_preview(&tab.id))
        .cloned()
        .collect();
    if tabs.is_empty() {
        return Layout::new();
    }
    let active_tab = layout
        .active_tab
        .as_deref()
        .filter(|id| tabs.iter().any(|tab| tab.id == *id))
        .map(str::to_string)
        .or_else(|| {
            let active_index = layout
                .active_tab
                .as_deref()
                .and_then(|id| layout.tabs.iter().position(|tab| tab.id == id))
                .unwrap_or(0);
            layout.tabs[..active_index]
                .iter()
                .rev()
                .chain(layout.tabs[active_index..].iter())
                .find(|tab| !is_preview(&tab.id))
                .map(|tab| tab.id.clone())
        });
    Layout { tabs, active_tab }
}

/// Default tab titles are the lowest free positive number ("1", "2", ...),
/// matching the 0.x app. User-renamed titles occupy their name.
fn next_numbered_title<'a>(titles: impl Iterator<Item = &'a str>) -> String {
    let used: HashSet<&str> = titles.collect();
    let mut number = 1usize;
    loop {
        let candidate = number.to_string();
        if !used.contains(candidate.as_str()) {
            return candidate;
        }
        number += 1;
    }
}

fn is_shell_session_title(title: &str) -> bool {
    matches!(
        title.to_ascii_lowercase().as_str(),
        "windows powershell"
            | "powershell"
            | "powershell 7"
            | "pwsh"
            | "pwsh.exe"
            | "cmd"
            | "cmd.exe"
            | "command prompt"
            | "windows terminal"
            | "bash"
            | "zsh"
            | "fish"
            | "sh"
            | "dash"
            | "ksh"
            | "tcsh"
            | "ssh"
            | "login"
    )
}

fn strip_session_status_glyph(title: &str) -> &str {
    let mut rest = title.trim();
    while let Some(first) = rest.chars().next() {
        if matches!(
            first,
            '\u{2800}'..='\u{28FF}'
                | '\u{25D0}'..='\u{25D3}'
                | '✓'
                | '✔'
                | '✗'
                | '✘'
                | '●'
                | '○'
                | '·'
                | '*'
                | '\u{2733}'
                | '\u{FE0E}'
                | '\u{FE0F}'
        ) {
            rest = &rest[first.len_utf8()..];
        } else {
            break;
        }
    }
    rest.trim()
}

fn sidebar_session_label(
    agent: Option<&str>,
    session_title: Option<&str>,
    fallback: &str,
) -> String {
    let topic = session_title
        .map(strip_session_status_glyph)
        .unwrap_or_default();
    let topic_is_useful = !topic.is_empty()
        && !is_shell_session_title(topic)
        && !topic.eq_ignore_ascii_case(fallback)
        && agent.is_none_or(|agent| !topic.eq_ignore_ascii_case(agent));
    match agent {
        Some(agent) if !topic_is_useful => agent.to_string(),
        _ if topic_is_useful => topic.to_string(),
        _ => fallback.to_string(),
    }
}

/// Plain terminals stay out of the agent-focused session list unless their
/// workspace opts in. This is the same default as 0.1.
fn sidebar_session_visible(show_terminals: bool, has_agent: bool) -> bool {
    show_terminals || has_agent
}

fn pane_dock_key(host_id: &str, workspace_id: &str, tab_id: &str) -> String {
    format!("{host_id}:{workspace_id}:{tab_id}")
}

#[cfg(test)]
mod sidebar_session_tests {
    use super::{
        HostConnection, IconName, SIDEBAR_GROUP_INDENT, SIDEBAR_HOST_INDENT, host_children_visible,
        host_sidebar_collapsible, sidebar_row_indent, sidebar_session_label,
        sidebar_session_visible, sidebar_tree_indent, workspace_sidebar_icon,
    };

    #[test]
    fn workspace_rows_use_the_project_folder_not_a_terminal() {
        assert_eq!(workspace_sidebar_icon(false), IconName::Folder);
        assert_eq!(workspace_sidebar_icon(true), IconName::FolderOpen);
        assert_ne!(workspace_sidebar_icon(false), IconName::SquareTerminal);
    }

    #[test]
    fn a_collapsed_host_hides_every_workspace_row_until_expanded() {
        assert!(host_sidebar_collapsible(HostConnection::Connected, false));
        assert!(host_sidebar_collapsible(HostConnection::Disconnected, true));
        assert!(!host_sidebar_collapsible(
            HostConnection::Disconnected,
            false
        ));

        assert!(host_children_visible(
            HostConnection::Connected,
            true,
            false
        ));
        assert!(!host_children_visible(
            HostConnection::Connected,
            true,
            true
        ));
        assert!(host_children_visible(
            HostConnection::Disconnected,
            true,
            false
        ));
        assert!(!host_children_visible(
            HostConnection::Disconnected,
            true,
            true
        ));
        assert!(!host_children_visible(
            HostConnection::Disconnected,
            false,
            false
        ));
    }

    #[test]
    fn agent_topic_replaces_the_shell_name() {
        assert_eq!(
            sidebar_session_label(Some("Codex"), Some("● Fix sidebar"), "pwsh.exe"),
            "Fix sidebar"
        );
    }

    #[test]
    fn agent_name_is_used_when_the_topic_is_just_the_shell() {
        assert_eq!(
            sidebar_session_label(Some("Codex"), Some("pwsh.exe"), "pwsh.exe"),
            "Codex"
        );
    }

    #[test]
    fn a_plain_shell_keeps_its_own_title() {
        assert_eq!(
            sidebar_session_label(None, Some("PowerShell"), "pwsh.exe"),
            "pwsh.exe"
        );
    }

    #[test]
    fn claude_code_idle_identity_mark_is_stripped_from_the_session_name() {
        assert_eq!(
            sidebar_session_label(Some("Claude Code"), Some("✳ cobdeck 终端粘贴"), "pwsh.exe"),
            "cobdeck 终端粘贴"
        );
        assert_eq!(
            sidebar_session_label(Some("Claude Code"), Some("✳️ Claude Code"), "pwsh.exe"),
            "Claude Code"
        );
    }

    #[test]
    fn plain_terminals_follow_the_workspace_opt_in() {
        assert!(!sidebar_session_visible(false, false));
        assert!(sidebar_session_visible(false, true));
        assert!(sidebar_session_visible(true, false));
    }

    #[test]
    fn host_and_group_rows_form_distinct_indent_levels() {
        assert_eq!(sidebar_tree_indent(false, false), 0.0);
        assert_eq!(sidebar_tree_indent(false, true), SIDEBAR_GROUP_INDENT);
        assert_eq!(sidebar_tree_indent(true, false), SIDEBAR_HOST_INDENT);
        assert_eq!(
            sidebar_tree_indent(true, true),
            SIDEBAR_HOST_INDENT + SIDEBAR_GROUP_INDENT
        );
    }

    #[test]
    fn collapse_drops_tree_indentation_so_every_rail_icon_centers() {
        assert_eq!(sidebar_row_indent(true, false, false), 0.0);
        assert_eq!(sidebar_row_indent(true, true, false), 0.0);
        assert_eq!(sidebar_row_indent(true, true, true), 0.0);
        assert_eq!(sidebar_row_indent(false, false, true), SIDEBAR_GROUP_INDENT);
        assert_eq!(sidebar_row_indent(false, true, false), SIDEBAR_HOST_INDENT);
        assert_eq!(
            sidebar_row_indent(false, true, true),
            SIDEBAR_HOST_INDENT + SIDEBAR_GROUP_INDENT
        );
    }
}

/// Dragging the right dock's leading edge. Width comes from the row bounds,
/// like every other splitter in the shell.
#[derive(Clone)]
struct DockDrag;

#[derive(Clone)]
struct SidebarDrag;

struct ResizeDragGhost;

impl Render for ResizeDragGhost {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div().w(px(0.0)).h(px(0.0))
    }
}

#[derive(Clone)]
struct SidebarSections {
    workspace_rows: Vec<SidebarRow>,
    session_rows: Vec<SessionSidebarItem>,
    workspace_ratio: f32,
    collapsed: bool,
    sessions_show_all: bool,
    show_terminals: bool,
    session_sort_mode: SessionSortMode,
    app: WeakEntity<DeckApp>,
}

#[derive(Clone)]
struct SessionSidebarItem {
    item: SidebarMenuItem,
    status_lamp: Option<SidebarStatusLamp>,
    workspace_id: Option<String>,
    pane_id: Option<String>,
    collapsed: bool,
    drag: Option<SidebarRowDrag>,
    target: Option<SidebarRowTarget>,
    preview: SidebarRowPreview,
    drag_app: Option<WeakEntity<DeckApp>>,
}

impl SessionSidebarItem {
    fn new(
        item: SidebarMenuItem,
        workspace_id: String,
        pane_id: String,
        indicator: Option<Indicator>,
        mark: Option<(Entity<StatusMarkView>, StatusMarkSpec, bool)>,
    ) -> Self {
        Self {
            item,
            status_lamp: indicator.map(|indicator| SidebarStatusLamp { indicator, mark }),
            workspace_id: Some(workspace_id),
            pane_id: Some(pane_id),
            collapsed: false,
            drag: None,
            target: None,
            preview: SidebarRowPreview::default(),
            drag_app: None,
        }
    }

    fn placeholder(item: SidebarMenuItem) -> Self {
        Self {
            item,
            status_lamp: None,
            workspace_id: None,
            pane_id: None,
            collapsed: false,
            drag: None,
            target: None,
            preview: SidebarRowPreview::default(),
            drag_app: None,
        }
    }

    fn draggable(
        mut self,
        drag: SidebarRowDrag,
        target: SidebarRowTarget,
        preview: SidebarRowPreview,
        app: WeakEntity<DeckApp>,
    ) -> Self {
        self.drag = Some(drag);
        self.target = Some(target);
        self.preview = preview;
        self.drag_app = Some(app);
        self
    }

    fn key(&self) -> Option<SessionKey> {
        Some(SessionKey::new(
            self.workspace_id.as_deref()?,
            self.pane_id.as_deref()?,
        ))
    }

    fn priority_rank(&self) -> u8 {
        status::session_priority_rank(self.status_lamp.as_ref().map(|lamp| lamp.indicator))
    }
}

impl Collapsible for SessionSidebarItem {
    fn is_collapsed(&self) -> bool {
        self.collapsed
    }

    fn collapsed(mut self, collapsed: bool) -> Self {
        self.collapsed = collapsed;
        self
    }
}

impl SidebarItem for SessionSidebarItem {
    fn render(
        self,
        id: impl Into<ElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> impl IntoElement {
        let id = id.into();
        let Self {
            item,
            status_lamp,
            workspace_id: _,
            pane_id: _,
            collapsed,
            drag,
            target,
            preview,
            drag_app,
        } = self;
        let row = render_sidebar_item(item, id.clone(), collapsed, status_lamp, window, cx);
        let mut container = div()
            .id(format!("{id}-drag"))
            .relative()
            .w_full()
            .when(preview.highlight, |this| {
                this.bg(cx.theme().tokens.sidebar_accent.opacity(0.35))
            })
            .child(row)
            .when_some(preview.insertion_after, |this, after_target| {
                this.child(sidebar_insertion_line(after_target, cx))
            });
        let (Some(drag), Some(row_target), Some(app)) = (drag, target, drag_app) else {
            return container.into_any_element();
        };

        let drag_app = app.clone();
        let move_app = app.clone();
        let drop_app = app;
        let drop_target = row_target.clone();
        container = container
            .cursor(gpui_kit::CursorStyle::OpenHand)
            .on_drag(drag, move |drag, _offset, _window, cx| {
                let _ = drag_app.update(cx, |this, cx| {
                    this.set_sidebar_drop_target(None, cx);
                });
                let label = drag.label().to_string();
                cx.new(move |_| SidebarDragGhost { label })
            })
            .on_drag_move::<SidebarRowDrag>(move |event, _window, cx| {
                let over_target = event.bounds.contains(&event.event.position);
                let target = if over_target {
                    match (event.drag(cx), &row_target) {
                        (
                            SidebarRowDrag::Session {
                                workspace_id,
                                pane_id,
                                ..
                            },
                            SidebarRowTarget::Session {
                                workspace_id: row_workspace,
                                pane_id: row_pane,
                            },
                        ) if workspace_id != row_workspace || pane_id != row_pane => {
                            Some(SidebarDropTarget::Session {
                                workspace_id: row_workspace.clone(),
                                pane_id: row_pane.clone(),
                                after_target: event.event.position.y >= event.bounds.center().y,
                            })
                        }
                        _ => None,
                    }
                } else {
                    None
                };
                let _ = move_app.update(cx, |this, cx| {
                    if target.is_some() || over_target {
                        this.set_sidebar_drop_target(target, cx);
                    }
                });
            })
            .on_drop(move |drag: &SidebarRowDrag, window, cx| {
                let drag = drag.clone();
                let target = drop_target.clone();
                let app = drop_app.clone();
                window.defer(cx, move |_window, cx| {
                    let _ = app.update(cx, |this, cx| {
                        this.drop_sidebar_row(&drag, &target, cx);
                    });
                });
            });

        container.into_any_element()
    }
}

impl Collapsible for SidebarSections {
    fn is_collapsed(&self) -> bool {
        self.collapsed
    }

    fn collapsed(mut self, collapsed: bool) -> Self {
        self.collapsed = collapsed;
        self
    }
}

impl SidebarItem for SidebarSections {
    fn render(
        self,
        id: impl Into<gpui_kit::ElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> impl IntoElement {
        let collapsed = self.collapsed;
        let show_all = self.sessions_show_all;
        let show_terminals = self.show_terminals;
        let session_sort_mode = self.session_sort_mode;
        let split_app = self.app.clone();
        let session_weak = self.app.clone();
        let sort_weak = self.app.clone();
        let collapsed_sort_weak = self.app.clone();
        let row_app = self.app.clone();
        let blank_drop_app = self.app.clone();
        let workspace_menu = v_flex()
            .id("v1-sidebar-workspaces")
            .w_full()
            .gap_2()
            .children(
                self.workspace_rows
                    .into_iter()
                    .enumerate()
                    .map(|(index, row)| {
                        render_sidebar_row(
                            row,
                            SharedString::from(format!("v1-sidebar-workspaces-{index}")),
                            row_app.clone(),
                            collapsed,
                            window,
                            cx,
                        )
                    }),
            )
            .into_any_element();
        let session_group = SidebarGroup::<SessionSidebarItem>::new(tr("会话"))
            .collapsed(collapsed)
            .suffix(move |_, _| {
                session_sort_button(
                    "v1-session-sort",
                    session_sort_mode,
                    false,
                    sort_weak.clone(),
                )
            })
            .children(self.session_rows)
            .render("v1-sidebar-sessions", window, cx)
            .into_any_element();
        // The kit `Sidebar` renders its content through an intrinsic-height
        // list item. Give the split an explicit height for the space below
        // the title bar, sidebar header and content padding; otherwise the
        // divider can only travel to the initial content height.
        let available_section_height = (window.viewport_size().height.as_f32()
            - TITLEBAR_HEIGHT
            - TAB_STRIP_HEIGHT
            - SIDEBAR_SECTION_PADDING)
            .max(1.0);
        let icon_rail_overhead = if collapsed {
            SIDEBAR_ICON_RAIL_PADDING * 2.0
        } else {
            0.0
        };
        let section_height = (available_section_height - icon_rail_overhead).max(1.0);
        // The rail's extra container padding must not change the split ratio:
        // both states use the full height as the workspace/session reference.
        let min_height = available_section_height * prefs::MIN_SIDEBAR_WORKSPACES_RATIO;
        let max_height = available_section_height * prefs::MAX_SIDEBAR_WORKSPACES_RATIO;
        let workspace_ratio = self.workspace_ratio.clamp(
            prefs::MIN_SIDEBAR_WORKSPACES_RATIO,
            prefs::MAX_SIDEBAR_WORKSPACES_RATIO,
        );
        let workspace_height =
            (available_section_height * workspace_ratio).clamp(min_height, max_height);

        div()
            .id("v1-sidebar-sections")
            .w_full()
            .h(px(section_height))
            // The icon rail adds vertical padding around the list. The kit's
            // header/content gap is already absorbed by the shorter collapsed
            // header band, so cancel only the leading list padding here. Use a
            // layout margin rather than a relative visual offset: the latter
            // can be clipped by the virtualized list.
            .when(collapsed, |sections| {
                sections.mt(px(-SIDEBAR_ICON_RAIL_PADDING))
            })
            .child(
                v_resizable(id)
                    .on_resize(move |state, _window, cx| {
                        let Some(height) = state.read(cx).sizes().first().copied() else {
                            return;
                        };
                        let ratio = (f32::from(height) / available_section_height).clamp(
                            prefs::MIN_SIDEBAR_WORKSPACES_RATIO,
                            prefs::MAX_SIDEBAR_WORKSPACES_RATIO,
                        );
                        if (ratio - cx.global::<Prefs>().sidebar_workspaces_ratio).abs() < 0.005 {
                            return;
                        }
                        let _ = split_app.update(cx, |_this, cx| {
                            prefs::update(cx, |prefs| {
                                prefs.sidebar_workspaces_ratio = ratio;
                            });
                        });
                    })
                    .child(
                        resizable_panel()
                            .size(px(workspace_height))
                            .size_range(px(min_height)..px(max_height))
                            .child(
                                div()
                                    .id("v1-sidebar-workspace-scroll")
                                    .size_full()
                                    .min_h_0()
                                    .overflow_y_scroll()
                                    .on_drop(move |drag: &SidebarRowDrag, window, cx| {
                                        let SidebarRowDrag::Workspace { host, id, .. } = drag
                                        else {
                                            return;
                                        };
                                        let host = host.clone();
                                        let id = id.clone();
                                        let app = blank_drop_app.clone();
                                        window.defer(cx, move |_window, cx| {
                                            let _ = app.update(cx, |this, cx| {
                                                this.set_sidebar_drop_target(None, cx);
                                                this.move_workspace_to_top_level_on_host(
                                                    host.as_deref(),
                                                    &id,
                                                    cx,
                                                );
                                            });
                                        });
                                    })
                                    .child(workspace_menu),
                            ),
                    )
                    .child(
                        resizable_panel().child(
                            div()
                                .id("v1-sidebar-session-scroll")
                                .size_full()
                                .min_h_0()
                                .overflow_y_scroll()
                                .context_menu(move |menu, _window, _cx| {
                                    let terminal_weak = session_weak.clone();
                                    let scope_weak = session_weak.clone();
                                    menu.item(
                                        menu_action(
                                            tr("显示终端"),
                                            true,
                                            move |_window, cx| {
                                                let _ = terminal_weak.update(cx, |this, cx| {
                                                    let active = this.active_ws.clone();
                                                    this.toggle_workspace_terminals(&active, cx);
                                                });
                                            },
                                        )
                                        .checked(show_terminals),
                                    )
                                    .item(PopupMenuItem::separator())
                                    .item(
                                        menu_action(
                                            tr("显示主机全部会话"),
                                            true,
                                            move |_window, cx| {
                                                let _ = scope_weak.update(cx, |this, cx| {
                                                    this.sessions_show_all = !show_all;
                                                    cx.notify();
                                                });
                                            },
                                        )
                                        .checked(show_all),
                                    )
                                })
                                .child(
                                    v_flex()
                                        .w_full()
                                        .when(collapsed, |panel| {
                                            let weak = collapsed_sort_weak.clone();
                                            panel.child(
                                                h_flex()
                                                    .id("v1-sidebar-collapsed-session-sort")
                                                    .w_full()
                                                    // Match `SidebarGroup`'s 32px
                                                    // header so the first session
                                                    // starts at the expanded Y.
                                                    .h(px(SIDEBAR_GROUP_HEADER_HEIGHT))
                                                    .flex_shrink_0()
                                                    .justify_center()
                                                    .child(session_sort_button(
                                                        "v1-session-sort-collapsed",
                                                        session_sort_mode,
                                                        true,
                                                        weak,
                                                    )),
                                            )
                                        })
                                        .child(session_group),
                                ),
                        ),
                    ),
            )
    }
}

fn session_sort_button(
    id: &'static str,
    mode: SessionSortMode,
    icon_only: bool,
    app: WeakEntity<DeckApp>,
) -> Button {
    let priority = mode == SessionSortMode::Priority;
    let (label, tooltip, icon) = if priority {
        (
            tr("优先级"),
            tr("排序方式：优先级（按指示灯处理优先级），点击切换为默认顺序"),
            IconName::ListSortAscending,
        )
    } else {
        (
            tr("默认顺序"),
            tr("排序方式：默认顺序（可拖动调整），点击切换为优先级"),
            IconName::ArrowUpDown,
        )
    };
    let accessibility = tooltip.clone();
    let button = Button::new(id)
        .xsmall()
        .icon(icon)
        .tooltip(tooltip)
        .accessibility_label(accessibility)
        .toggled(priority)
        .on_click(move |_, _, cx| {
            let _ = app.update(cx, |this, cx| this.toggle_session_sort_mode(cx));
        });
    let button = if icon_only {
        button
    } else {
        button.label(label)
    };
    if priority {
        button.primary()
    } else {
        button.ghost()
    }
}

fn workspace_sidebar_header(
    collapsed: bool,
    app: WeakEntity<DeckApp>,
    muted: Hsla,
) -> impl IntoElement {
    let header_inset = if collapsed {
        SIDEBAR_HEADER_INSET_COLLAPSED
    } else {
        SIDEBAR_HEADER_INSET
    };
    // The collapsed kit inserts an 8px gap below the header. Shorten the
    // layout band by that amount so the list starts on the same Y as expanded.
    let header_band_height = if collapsed {
        TAB_STRIP_HEIGHT - SIDEBAR_ICON_RAIL_GAP
    } else {
        TAB_STRIP_HEIGHT
    };
    // `w_full` because the slot is a flex row: without it the wrapper shrinks
    // to the label and the header's `justify_between` has no edge to reach.
    // The kit gives the header slot different top padding when it collapses.
    // Cancel that padding here, then place the same fixed-height row at the
    // same visual Y in both states. Do not put vertical margins on the row:
    // those made the `+` drift even though the content below was offset to
    // match.
    div()
        .w_full()
        .h(px(header_band_height))
        .flex()
        .items_center()
        .mt(rems(-header_inset))
        .child(
            SidebarHeader::new()
                .w_full()
                .h(px(TAB_HOVER_HEIGHT))
                .px_2()
                .py_0()
                .relative()
                .top(px(if collapsed { TAB_STRIP_INSET } else { 0.0 }))
                .child(
                    h_flex()
                        .w_full()
                        .items_center()
                        .when(collapsed, |header| header.justify_center())
                        .when(!collapsed, |header| {
                            header
                                .justify_between()
                                .child(Label::new(tr("工作区")).text_xs().text_color(muted))
                        })
                        .child(
                            Button::new("v1-add-workspace")
                                .ghost()
                                .xsmall()
                                .icon(IconName::Plus)
                                .tooltip(tr("新建工作区 / 分组，或连接 SSH"))
                                .dropdown_menu(move |menu, _window, _cx| {
                                    workspace_area_menu(menu, app.clone())
                                }),
                        ),
                ),
        )
}

/// Workspace rows show the project folder in both the expanded list and the
/// collapsed icon rail, open while active, so they stay distinct from the
/// terminal/agent glyphs in the session list below.
fn workspace_sidebar_icon(active: bool) -> IconName {
    if active {
        IconName::FolderOpen
    } else {
        IconName::Folder
    }
}

/// A group collects several workspaces, so it uses the stacked-folders glyph
/// rather than the single folder that represents one workspace. In the rail it
/// matches the smaller workspace and session icons.
fn group_sidebar_icon(collapsed: bool) -> Icon {
    let icon = Icon::new(IconName::Folders);
    if collapsed { icon.xsmall() } else { icon }
}

fn style_workspace_sidebar_item(
    item: SidebarMenuItem,
    collapsed: bool,
    active: bool,
) -> SidebarMenuItem {
    let item = item.icon(Icon::new(workspace_sidebar_icon(active)).xsmall());
    if collapsed {
        // The kit's text branch fixes its row at h_7. Give the icon branch the
        // same fixed height so switching labels for icons cannot move the row.
        item.h(px(TAB_HOVER_HEIGHT))
    } else {
        item
    }
}

/// Append a steady status dot to a background host's workspace row. The
/// shared `workspace_marks` entities are keyed only within the active host, so
/// background rows paint the same indicator directly.
fn with_background_status_dot(
    item: SidebarMenuItem,
    indicator: Indicator,
    cx: &mut App,
) -> SidebarMenuItem {
    let color = indicator_color(cx, indicator.tone);
    let outline = cx.theme().background;
    item.suffix(move |_, _| {
        div()
            .size(px(STATUS_MARK_DIAMETER))
            .flex_shrink_0()
            .rounded_full()
            .bg(color)
            .border_1()
            .border_color(outline)
            .into_any_element()
    })
}

fn render_sidebar_item(
    item: SidebarMenuItem,
    id: ElementId,
    collapsed: bool,
    status_lamp: Option<SidebarStatusLamp>,
    window: &mut Window,
    cx: &mut App,
) -> AnyElement {
    let item = item
        .collapsed(collapsed)
        .when(collapsed, |item| item.h(px(TAB_HOVER_HEIGHT)))
        .render(id, window, cx)
        .into_any_element();
    let Some(lamp) = status_lamp.filter(|_| collapsed) else {
        return item;
    };
    let lamp = sidebar_status_lamp(lamp, cx);

    div()
        .relative()
        .w_full()
        .child(item)
        // The kit hides suffixes in icon-collapse mode. Paint the same lamp
        // over the centered icon so workspace and session rows stay aligned.
        .child(
            div()
                .absolute()
                .inset_0()
                .flex()
                .items_center()
                .justify_center()
                .child(
                    div().relative().size(px(12.0)).child(
                        div()
                            .absolute()
                            .right(px(-2.0))
                            .bottom(px(-1.0))
                            .debug_selector(|| "sidebar-status-lamp".into())
                            .child(lamp),
                    ),
                ),
        )
        .into_any_element()
}

fn sidebar_status_lamp(lamp: SidebarStatusLamp, cx: &mut App) -> AnyElement {
    if let Some((mark, spec, animate)) = lamp.mark {
        mark.update(cx, |view, cx| view.set(spec, animate, cx));
        return div().flex_shrink_0().child(mark).into_any_element();
    }
    div()
        .size(px(STATUS_MARK_DIAMETER))
        .flex_shrink_0()
        .rounded_full()
        .bg(indicator_color(cx, lamp.indicator.tone))
        .into_any_element()
}

#[cfg(test)]
mod sidebar_lamp_tests {
    use super::{
        Icon, IconName, Indicator, SidebarMenuItem, SidebarStatusLamp, StatusMotion, StatusTone,
        render_sidebar_item,
    };
    use gpui_kit::component::Sizable as _;
    use gpui_kit::{
        Context, IntoElement, ParentElement as _, Render, Styled as _, TestAppContext, Window, div,
        px,
    };

    struct LampHarness {
        collapsed: bool,
    }

    impl Render for LampHarness {
        fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
            let lamp = SidebarStatusLamp {
                indicator: Indicator {
                    tone: StatusTone::Warning,
                    motion: StatusMotion::Steady,
                },
                mark: None,
            };
            div().w(px(40.0)).child(render_sidebar_item(
                SidebarMenuItem::new("Workspace")
                    .icon(Icon::new(IconName::SquareTerminal).xsmall()),
                "workspace-lamp".into(),
                self.collapsed,
                Some(lamp),
                window,
                cx,
            ))
        }
    }

    #[gpui_kit::test]
    fn a_collapsed_row_keeps_its_status_lamp_over_the_icon(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let (_, cx) = cx.add_window_view(|_, _| LampHarness { collapsed: true });
        cx.update(|window, cx| window.draw(cx).clear(cx));

        assert!(
            cx.debug_bounds("sidebar-status-lamp").is_some(),
            "icon-collapse mode must draw the row's status lamp"
        );
    }
}

fn sidebar_insertion_line(after_target: bool, cx: &App) -> AnyElement {
    div()
        .absolute()
        .left(px(6.0))
        .right(px(6.0))
        .h(px(8.0))
        .flex()
        .items_center()
        .gap_1()
        .child(
            div()
                .size(px(5.0))
                .flex_shrink_0()
                .rounded_full()
                .bg(cx.theme().primary),
        )
        .child(
            div()
                .h(px(2.0))
                .flex_1()
                .rounded_full()
                .bg(cx.theme().primary),
        )
        .child(
            div()
                .size(px(5.0))
                .flex_shrink_0()
                .rounded_full()
                .bg(cx.theme().primary),
        )
        .when(after_target, |line| line.bottom(px(-4.0)))
        .when(!after_target, |line| line.top(px(-4.0)))
        .into_any_element()
}

fn render_sidebar_row(
    row: SidebarRow,
    id: SharedString,
    app: WeakEntity<DeckApp>,
    collapsed: bool,
    window: &mut Window,
    cx: &mut App,
) -> AnyElement {
    let preview = row.preview;
    let row_target = row.target.clone();
    let item = render_sidebar_item(
        row.item,
        id.clone().into(),
        collapsed,
        row.status_lamp,
        window,
        cx,
    );
    let mut container = div()
        .id(SharedString::from(format!("{id}-drag")))
        .relative()
        .w_full()
        .cursor(gpui_kit::CursorStyle::OpenHand)
        .when(preview.highlight, |this| {
            this.bg(cx.theme().tokens.sidebar_accent.opacity(0.35))
        })
        .child(item)
        .when_some(preview.insertion_after, |this, after_target| {
            this.child(sidebar_insertion_line(after_target, cx))
        });
    let (Some(drag), Some(row_target)) = (row.drag, row_target) else {
        return container.into_any_element();
    };

    let drag_app = app.clone();
    let move_app = app.clone();
    let drop_app = app.clone();
    let drop_target = row_target.clone();
    container = container
        .on_drag(drag, move |drag, _offset, _window, cx| {
            let _ = drag_app.update(cx, |this, cx| {
                this.set_sidebar_drop_target(None, cx);
            });
            let label = drag.label().to_string();
            cx.new(move |_| SidebarDragGhost { label })
        })
        .on_drag_move::<SidebarRowDrag>(move |event, _window, cx| {
            let over_target = event.bounds.contains(&event.event.position);
            let target = if !over_target {
                None
            } else {
                match (event.drag(cx), &row_target) {
                    (SidebarRowDrag::Host { id, .. }, SidebarRowTarget::Host { id: row_id })
                        if id != row_id =>
                    {
                        Some(SidebarDropTarget::HostOrder {
                            id: row_id.clone(),
                            after_target: event.event.position.y >= event.bounds.center().y,
                        })
                    }
                    (
                        SidebarRowDrag::Workspace { host, id, .. },
                        SidebarRowTarget::Workspace {
                            host: row_host,
                            id: row_id,
                        },
                    ) if host == row_host && id != row_id => Some(SidebarDropTarget::Workspace {
                        host: row_host.clone(),
                        id: row_id.clone(),
                        after_target: event.event.position.y >= event.bounds.center().y,
                    }),
                    (
                        SidebarRowDrag::Workspace { host, .. },
                        SidebarRowTarget::Group {
                            host: row_host,
                            id: row_id,
                        },
                    ) if host == row_host => Some(SidebarDropTarget::Group {
                        host: row_host.clone(),
                        id: row_id.clone(),
                    }),
                    (
                        SidebarRowDrag::Group { host, id, .. },
                        SidebarRowTarget::Group {
                            host: row_host,
                            id: row_id,
                        },
                    ) if host == row_host && id != row_id => Some(SidebarDropTarget::GroupOrder {
                        host: row_host.clone(),
                        id: row_id.clone(),
                        after_target: event.event.position.y >= event.bounds.center().y,
                    }),
                    _ => None,
                }
            };
            let _ = move_app.update(cx, |this, cx| {
                if target.is_some() || over_target {
                    this.set_sidebar_drop_target(target, cx);
                }
            });
        })
        .on_drop(move |drag: &SidebarRowDrag, window, cx| {
            let drag = drag.clone();
            let target = drop_target.clone();
            let app = drop_app.clone();
            window.defer(cx, move |_window, cx| {
                let _ = app.update(cx, |this, cx| {
                    this.drop_sidebar_row(&drag, &target, cx);
                });
            });
        });

    container.into_any_element()
}

const MIN_TOOL_WIDTH: f32 = 220.0;
/// Extra left inset for workspaces and groups nested under a host row.
const SIDEBAR_HOST_INDENT: f32 = 16.0;
/// Extra left inset for workspaces nested under a group row.
const SIDEBAR_GROUP_INDENT: f32 = 24.0;
const TOOL_DOCK_TRANSITION_DURATION: Duration = Duration::from_millis(200);
/// Matches gpui-kit's default dialog entrance (`SlideDown`), so the command
/// palette and the settings dialog move on the same clock and curve.
const PALETTE_TRANSITION_DURATION: Duration = Duration::from_millis(250);

/// Height of the palette card from the last prepaint. The entrance uses it to
/// start the card at the same top margin the dialog's `SlideDown` clamps to,
/// rather than guessing the distance from the viewport alone.
struct PaletteCardMetrics {
    height: Rc<Cell<f32>>,
}

impl Default for PaletteCardMetrics {
    fn default() -> Self {
        Self {
            height: Rc::new(Cell::new(0.0)),
        }
    }
}

fn sidebar_tree_indent(nested_under_host: bool, in_group: bool) -> f32 {
    let host_indent = if nested_under_host {
        SIDEBAR_HOST_INDENT
    } else {
        0.0
    };
    let group_indent = if in_group { SIDEBAR_GROUP_INDENT } else { 0.0 };
    host_indent + group_indent
}

/// Left padding for a workspace or group row. The icon rail centers every icon
/// like the session rows, so tree nesting applies only in the expanded list.
fn sidebar_row_indent(collapsed: bool, nested_under_host: bool, in_group: bool) -> f32 {
    if collapsed {
        0.0
    } else {
        sidebar_tree_indent(nested_under_host, in_group)
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct ToolDockAnimationState {
    from_width: f32,
    target_width: f32,
    render_child: bool,
    hide_scheduled: bool,
    hide_request: u64,
    last_visible: bool,
}

impl ToolDockAnimationState {
    fn new(target_width: f32, visible: bool) -> Self {
        Self {
            from_width: target_width,
            target_width,
            render_child: visible,
            hide_scheduled: false,
            hide_request: 0,
            last_visible: visible,
        }
    }

    fn needs_update(&self, target_width: f32, visible: bool) -> bool {
        if self.last_visible != visible {
            return true;
        }
        let child_state_changed = if visible {
            !self.render_child || self.hide_scheduled
        } else {
            self.render_child && !self.hide_scheduled
        };
        self.target_width != target_width || child_state_changed
    }

    fn update_target(&mut self, target_width: f32, visible: bool) -> Option<u64> {
        if self.last_visible != visible {
            self.from_width = self.target_width;
            self.target_width = target_width;
            self.last_visible = visible;
        } else {
            // A resize while open is a direct width change, not a dock
            // open/close transition.
            self.from_width = target_width;
            self.target_width = target_width;
        }

        if visible {
            self.render_child = true;
            if self.hide_scheduled {
                self.hide_request = self.hide_request.wrapping_add(1);
            }
            self.hide_scheduled = false;
            None
        } else if self.render_child && !self.hide_scheduled {
            self.hide_scheduled = true;
            self.hide_request = self.hide_request.wrapping_add(1);
            Some(self.hide_request)
        } else {
            None
        }
    }

    fn finish_hide(&mut self, request: u64) -> bool {
        if self.render_child
            && self.hide_scheduled
            && self.hide_request == request
            && self.target_width == 0.0
        {
            self.render_child = false;
            self.hide_scheduled = false;
            true
        } else {
            false
        }
    }
}

#[cfg(test)]
mod tool_dock_animation_tests {
    use super::{
        Layout, PaneKindTag, PreviewKind, SessionKey, SessionSortMode, SidebarDropTarget,
        SidebarRowTarget, SplitDirection, TabLayout, ToolDockAnimationState, WorkspaceAction,
        insertion_after_last, move_id_order, move_session_key_order, next_numbered_title,
        persisted_layout_without_preview_tabs, replace_workspace_session_order,
        reusable_preview_tab_id, session_workspace_ids, sidebar_drag_prefers_after,
        sidebar_row_preview, sort_session_rows, tab_drop_after_target, workspace_action,
    };

    #[test]
    fn closing_keeps_the_dock_mounted_until_the_transition_finishes() {
        let mut state = ToolDockAnimationState::new(320.0, true);
        let hide_request = state.update_target(0.0, false).unwrap();

        assert!(state.render_child);
        assert!(state.finish_hide(hide_request));
        assert!(!state.render_child);
    }

    #[test]
    fn reopening_cancels_a_pending_hide() {
        let mut state = ToolDockAnimationState::new(320.0, true);
        let hide_request = state.update_target(0.0, false).unwrap();
        state.update_target(320.0, true);

        assert!(state.render_child);
        assert!(!state.finish_hide(hide_request));
    }

    #[test]
    fn resizing_an_open_dock_does_not_start_an_open_close_transition() {
        let mut state = ToolDockAnimationState::new(320.0, true);
        state.update_target(420.0, true);

        assert_eq!(state.from_width, 420.0);
        assert_eq!(state.target_width, 420.0);
    }

    #[test]
    fn tab_drag_drop_moves_in_the_drag_direction() {
        assert!(tab_drop_after_target(0, 2));
        assert!(!tab_drop_after_target(2, 0));
        assert!(!tab_drop_after_target(1, 1));

        let mut layout = Layout::new();
        layout.add_tab(TabLayout::new("t1", "one", "p1"));
        layout.add_tab(TabLayout::new("t2", "two", "p2"));
        layout.add_tab(TabLayout::new("t3", "three", "p3"));

        assert!(layout.move_tab("t1", "t3", tab_drop_after_target(0, 2)));
        assert_eq!(
            layout
                .tabs
                .iter()
                .map(|tab| tab.id.as_str())
                .collect::<Vec<_>>(),
            ["t2", "t3", "t1"]
        );

        assert!(layout.move_tab("t3", "t2", tab_drop_after_target(1, 0)));
        assert_eq!(
            layout
                .tabs
                .iter()
                .map(|tab| tab.id.as_str())
                .collect::<Vec<_>>(),
            ["t3", "t2", "t1"]
        );
    }

    #[test]
    fn sidebar_reordering_moves_down_after_and_up_before() {
        assert!(sidebar_drag_prefers_after(Some(0), Some(2)));
        assert!(!sidebar_drag_prefers_after(Some(2), Some(0)));
    }

    #[test]
    fn host_order_moves_up_before_and_down_after_the_target() {
        let mut order = vec!["h1".into(), "h2".into(), "h3".into()];

        assert!(move_id_order(&mut order, "h3", "h1", false));
        assert_eq!(order, ["h3", "h1", "h2"]);

        assert!(move_id_order(&mut order, "h3", "h2", true));
        assert_eq!(order, ["h1", "h2", "h3"]);
    }

    #[test]
    fn host_preview_uses_a_reorder_line_without_highlighting() {
        let target = SidebarRowTarget::Host { id: "h1".into() };
        let preview = sidebar_row_preview(
            Some(&SidebarDropTarget::HostOrder {
                id: "h1".into(),
                after_target: false,
            }),
            &target,
        );

        assert!(!preview.highlight);
        assert_eq!(preview.insertion_after, Some(false));
    }

    #[test]
    fn session_order_moves_use_before_and_after_edges() {
        let mut order = vec!["p1".into(), "p2".into(), "p3".into()];
        assert!(move_id_order(&mut order, "p1", "p3", true));
        assert_eq!(order, ["p2", "p3", "p1"]);
        assert!(move_id_order(&mut order, "p1", "p2", false));
        assert_eq!(order, ["p1", "p2", "p3"]);
        assert!(!move_id_order(&mut order, "p1", "p2", false));
        assert!(!move_id_order(&mut order, "missing", "p2", false));
    }

    #[test]
    fn host_wide_session_order_keeps_the_sidebar_workspace_order() {
        let hidden = std::collections::HashSet::from(["w3".to_string()]);
        assert_eq!(
            session_workspace_ids(
                true,
                "w2",
                ["w1", "w2", "w3"].into_iter().map(str::to_string),
                &hidden,
            ),
            ["w1", "w2"]
        );
        assert_eq!(
            session_workspace_ids(
                false,
                "w2",
                ["w1", "w2", "w3"].into_iter().map(str::to_string),
                &hidden,
            ),
            ["w2"]
        );
    }

    #[test]
    fn session_sort_is_stable_for_manual_and_priority_modes() {
        #[derive(Clone)]
        struct Row {
            key: SessionKey,
            priority: u8,
        }
        let row = |workspace_id: &str, pane_id: &str, priority: u8| Row {
            key: SessionKey::new(workspace_id, pane_id),
            priority,
        };
        let a1 = row("w1", "a1", 4);
        let a2 = row("w1", "a2", 0);
        let b1 = row("w2", "b1", 0);
        let manual = vec![a2.key.clone(), a1.key.clone(), b1.key.clone()];
        let mut rows = vec![a1.clone(), a2.clone(), b1.clone()];

        sort_session_rows(
            &mut rows,
            SessionSortMode::Default,
            &manual,
            |row| Some(row.key.clone()),
            |row| row.priority,
        );
        assert_eq!(
            rows.iter()
                .map(|row| (row.key.workspace_id.as_str(), row.key.pane_id.as_str()))
                .collect::<Vec<_>>(),
            [("w1", "a2"), ("w1", "a1"), ("w2", "b1")]
        );

        sort_session_rows(
            &mut rows,
            SessionSortMode::Priority,
            &manual,
            |row| Some(row.key.clone()),
            |row| row.priority,
        );
        assert_eq!(
            rows.iter()
                .map(|row| (row.key.workspace_id.as_str(), row.key.pane_id.as_str()))
                .collect::<Vec<_>>(),
            [("w1", "a2"), ("w2", "b1"), ("w1", "a1")]
        );
    }

    #[test]
    fn combined_session_order_moves_keys_across_workspaces() {
        let key = SessionKey::new;
        let mut order = vec![
            key("w1", "a"),
            key("w2", "b"),
            key("w1", "c"),
            key("w2", "d"),
        ];
        assert!(move_session_key_order(
            &mut order,
            &key("w1", "a"),
            &key("w2", "b"),
            true
        ));
        assert_eq!(
            order,
            [
                key("w2", "b"),
                key("w1", "a"),
                key("w1", "c"),
                key("w2", "d")
            ]
        );

        replace_workspace_session_order(&mut order, "w1", &["c".into(), "a".into()]);
        assert_eq!(
            order,
            [
                key("w2", "b"),
                key("w1", "c"),
                key("w1", "a"),
                key("w2", "d")
            ]
        );
    }

    #[test]
    fn sidebar_preview_distinguishes_group_membership_from_group_order() {
        let group = SidebarRowTarget::Group {
            host: None,
            id: "g1".into(),
        };
        let join = sidebar_row_preview(
            Some(&SidebarDropTarget::Group {
                host: None,
                id: "g1".into(),
            }),
            &group,
        );
        assert!(join.highlight);
        assert_eq!(join.insertion_after, None);

        let reorder = sidebar_row_preview(
            Some(&SidebarDropTarget::GroupOrder {
                host: None,
                id: "g1".into(),
                after_target: true,
            }),
            &group,
        );
        assert!(!reorder.highlight);
        assert_eq!(reorder.insertion_after, Some(true));
    }

    #[test]
    fn session_preview_uses_the_same_insertion_line_as_workspaces() {
        let target = SidebarRowTarget::Session {
            workspace_id: "w1".into(),
            pane_id: "p2".into(),
        };
        let preview = sidebar_row_preview(
            Some(&SidebarDropTarget::Session {
                workspace_id: "w1".into(),
                pane_id: "p2".into(),
                after_target: true,
            }),
            &target,
        );
        assert!(preview.highlight);
        assert_eq!(preview.insertion_after, Some(true));
    }

    #[test]
    fn default_tab_titles_are_the_lowest_free_numbers() {
        assert_eq!(next_numbered_title(std::iter::empty::<&str>()), "1");
        assert_eq!(next_numbered_title(["1", "2"].into_iter()), "3");
        assert_eq!(next_numbered_title(["1", "3"].into_iter()), "2");
        assert_eq!(next_numbered_title(["build", "1"].into_iter()), "2");
    }

    #[test]
    fn a_new_tab_lands_after_the_last_tab_of_its_kind() {
        assert_eq!(
            insertion_after_last(std::iter::empty(), &PaneKindTag::Terminal),
            None
        );
        assert_eq!(
            insertion_after_last(
                [Some(PaneKindTag::Terminal), Some(PaneKindTag::Editor)],
                &Some(PaneKindTag::Terminal),
            ),
            Some(1)
        );
        assert_eq!(
            insertion_after_last(
                [
                    Some(PaneKindTag::Editor),
                    Some(PaneKindTag::Terminal),
                    Some(PaneKindTag::Editor),
                ],
                &Some(PaneKindTag::Terminal),
            ),
            Some(2)
        );
        assert_eq!(
            insertion_after_last(
                [Some(PaneKindTag::Terminal), Some(PaneKindTag::Editor)],
                &Some(PaneKindTag::Diff),
            ),
            None
        );
    }

    #[test]
    fn preview_kinds_map_to_matching_pane_tags() {
        assert_eq!(PreviewKind::for_tag(PaneKindTag::Terminal), None);
        assert_eq!(
            PreviewKind::for_tag(PaneKindTag::Editor),
            Some(PreviewKind::File)
        );
        assert_eq!(
            PreviewKind::for_tag(PaneKindTag::Diff),
            Some(PreviewKind::Diff)
        );
        assert_eq!(PreviewKind::File.pane_tag(), PaneKindTag::Editor);
        assert_eq!(PreviewKind::Diff.pane_tag(), PaneKindTag::Diff);
    }

    #[test]
    fn preview_tab_reuse_requires_a_live_single_reusable_pane() {
        let mut layout = Layout::new();
        layout.add_tab(TabLayout::new("terminal", "1", "p1"));
        layout.add_tab(TabLayout::new("file", "main.rs", "p2"));

        assert_eq!(
            reusable_preview_tab_id(Some("file"), &layout, |pane| pane == "p2"),
            Some("file")
        );
        assert_eq!(
            reusable_preview_tab_id(Some("file"), &layout, |_| false),
            None
        );
        assert_eq!(
            reusable_preview_tab_id(Some("missing"), &layout, |_| true),
            None
        );
        assert_eq!(
            reusable_preview_tab_id(Some("terminal"), &layout, |_| false),
            None
        );
        assert!(layout.split_pane("file", "p2", SplitDirection::Row, "split", "p3", 0.5));
        assert_eq!(
            reusable_preview_tab_id(Some("file"), &layout, |_| true),
            None
        );
    }

    #[test]
    fn persisted_layout_drops_unpinned_preview_tabs() {
        let mut layout = Layout::new();
        layout.add_tab(TabLayout::new("t1", "1", "p1"));
        layout.add_tab(TabLayout::new("f1", "main.rs", "p2"));
        layout.add_tab(TabLayout::new("f2", "lib.rs", "p3"));
        layout.add_tab(TabLayout::new("d1", "diff", "p4"));
        layout.activate_tab("f2");

        let saved = persisted_layout_without_preview_tabs(&layout, |id| id == "f1" || id == "d1");
        let ids: Vec<&str> = saved.tabs.iter().map(|tab| tab.id.as_str()).collect();
        assert_eq!(ids, vec!["t1", "f2"]);
        assert_eq!(saved.active_tab.as_deref(), Some("f2"));

        layout.activate_tab("f1");
        let saved = persisted_layout_without_preview_tabs(&layout, |id| id == "f1" || id == "d1");
        assert_eq!(saved.active_tab.as_deref(), Some("t1"));

        let preview_only = Layout {
            tabs: vec![TabLayout::new("f1", "main.rs", "p2")],
            active_tab: Some("f1".to_string()),
        };
        let saved = persisted_layout_without_preview_tabs(&preview_only, |_| true);
        assert!(saved.tabs.is_empty());
        assert_eq!(saved.active_tab, None);
    }

    #[test]
    fn pane_quick_open_switches_or_creates_without_duplicates() {
        assert_eq!(workspace_action(None, Some("w1")), WorkspaceAction::Create);
        assert_eq!(
            workspace_action(Some("w1".into()), Some("w1")),
            WorkspaceAction::Noop
        );
        assert_eq!(
            workspace_action(Some("w2".into()), Some("w1")),
            WorkspaceAction::Switch("w2".into())
        );
    }
}

/// The center folder-tab strip's content height: the bar's 4px top padding plus
/// a 32px folder tab. The workspace header and the right dock header share that
/// band, so their bottom edge lands on the tab bar's border and their content
/// centers on the same line as a tab's.
const TITLEBAR_HEIGHT: f32 = 34.0;
const TAB_STRIP_HEIGHT: f32 = 36.0;
/// Top and bottom padding around the sidebar's virtualized content.
const SIDEBAR_SECTION_PADDING: f32 = 24.0;
/// A hovered folder tab paints 28px inside the strip, not the tab's full 32px:
/// the bar's 4px top padding above it and the tab's own 4px bottom padding below
/// it stay empty. The workspace header's hover fill uses the same box, so the
/// two controls highlight the same way.
const TAB_HOVER_HEIGHT: f32 = 28.0;
const TAB_STRIP_INSET: f32 = (TAB_STRIP_HEIGHT - TAB_HOVER_HEIGHT) / 2.0;
/// `Sidebar` insets its header slot above the list (`pt_3`, `pt_2` in the icon
/// rail, in rem). The workspace header cancels that inset so it starts at the
/// top of the tab strip's band instead of below it.
const SIDEBAR_HEADER_INSET: f32 = 0.75;
const SIDEBAR_HEADER_INSET_COLLAPSED: f32 = 0.5;
/// Padding on each vertical edge of the virtualized list in the icon rail.
const SIDEBAR_ICON_RAIL_PADDING: f32 = 8.0;
/// The kit's `gap_2` between the sidebar header and content in icon mode.
const SIDEBAR_ICON_RAIL_GAP: f32 = 8.0;
/// Height of a `SidebarGroup` header in gpui-kit (`h_8`).
const SIDEBAR_GROUP_HEADER_HEIGHT: f32 = 32.0;
/// The dock header draws its own 1px bottom border, and a fixed height keeps the
/// border inside the box (the tab bar's wrapper adds its border on top of the
/// strip), so it is one pixel taller to end on the same line.
const TOOL_HEADER_HEIGHT: f32 = TAB_STRIP_HEIGHT + 1.0;
const GIT_LOG_LIMIT: usize = 15;
/// Refresh the session actor's 2s drag-hold timeout well before it expires.
const PTY_DRAG_HOLD_REFRESH: Duration = Duration::from_millis(500);
/// Quiet time after a workspace switch before its Git status is reloaded.
const WORKSPACE_GIT_REFRESH_DELAY: Duration = Duration::from_millis(150);
/// Quiet time after a workspace switch before `workspaces.json` is written.
const WORKSPACE_SAVE_DELAY: Duration = Duration::from_millis(400);
/// Wait for a quiet filesystem window before invalidating the UI. A build or
/// checkout that keeps writing therefore produces one refresh after it settles,
/// rather than one refresh per event burst.
const WATCH_QUIET_DURATION: Duration = Duration::from_millis(350);
const MAX_WATCH_PATHS: usize = 4096;

enum WatchMessage {
    Event(notify::Result<notify::Event>),
    Stop,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct WatchBatch {
    /// Workspace-relative paths. Path names are never filtered: visibility is
    /// decided by the loaded tree, not by a dependency/build directory list.
    paths: Vec<String>,
    /// Paths from structural events. Content writes only refresh Git.
    tree_paths: Vec<String>,
    /// The burst exceeded the path cap and must conservatively refresh every
    /// loaded directory once, after the filesystem becomes quiet.
    overflow: bool,
}

impl WatchBatch {
    fn is_empty(&self) -> bool {
        self.paths.is_empty()
    }
}

fn collect_watch_event(
    result: notify::Result<notify::Event>,
    paths: &mut HashSet<PathBuf>,
    tree_paths: &mut HashSet<PathBuf>,
    overflow: &mut bool,
) {
    if let Ok(event) = result
        && !matches!(event.kind, notify::EventKind::Access(_))
    {
        let structural = !matches!(
            event.kind,
            notify::EventKind::Modify(notify::event::ModifyKind::Data(_))
        );
        for path in event.paths {
            if paths.len() < MAX_WATCH_PATHS {
                paths.insert(path.clone());
                if structural && tree_paths.len() < MAX_WATCH_PATHS {
                    tree_paths.insert(path);
                }
            } else {
                *overflow = true;
            }
        }
    }
}

fn prepare_watch_batch(
    root: &Path,
    paths: HashSet<PathBuf>,
    tree_paths: HashSet<PathBuf>,
    overflow: bool,
) -> WatchBatch {
    fn relative_paths(root: &Path, paths: HashSet<PathBuf>) -> Vec<String> {
        let mut relative = Vec::new();
        for path in paths {
            let Ok(path) = path.strip_prefix(root) else {
                continue;
            };
            relative.push(path.to_string_lossy().replace('\\', "/"));
        }
        relative.sort_unstable();
        relative.dedup();
        relative
    }
    WatchBatch {
        paths: relative_paths(root, paths),
        tree_paths: relative_paths(root, tree_paths),
        overflow,
    }
}

/// Return the loaded directories whose visible children can have changed.
/// This is an average O(1) lookup into the tree's current directory index. A
/// file inside a collapsed directory does not invalidate its loaded ancestor:
/// the ancestor's row is unchanged, and expanding it later reads fresh disk
/// contents.
fn loaded_dirs_for_watch(
    loaded_dirs: &HashMap<String, Vec<Entry>>,
    known_dirs: &HashSet<String>,
    paths: &[String],
) -> Vec<String> {
    fn vcs_metadata(path: &str) -> bool {
        path.split('/')
            .any(|component| matches!(component, ".git" | ".hg" | ".svn" | ".jj"))
    }

    fn direct_child<'a>(ancestor: &str, path: &'a str) -> &'a str {
        let rest = if ancestor.is_empty() {
            path
        } else {
            path.strip_prefix(ancestor)
                .and_then(|rest| rest.strip_prefix('/'))
                .unwrap_or(path)
        };
        rest.split('/').next().unwrap_or(rest)
    }

    let mut affected = HashSet::new();
    for path in paths {
        if path.is_empty() || vcs_metadata(path) {
            continue;
        }
        if loaded_dirs.contains_key(path) {
            affected.insert(path.to_string());
            let parent = parent_of(path);
            if loaded_dirs.contains_key(parent) {
                affected.insert(parent.to_string());
            }
            continue;
        }
        let mut ancestor = path.as_str();
        while !loaded_dirs.contains_key(ancestor) {
            if ancestor.is_empty() {
                break;
            }
            ancestor = parent_of(ancestor);
        }
        if !loaded_dirs.contains_key(ancestor) {
            continue;
        }
        // A direct child changes the visible row even when directory mtimes are
        // too coarse to change. A deep path under an already-known collapsed
        // child changes no visible row until that child is expanded.
        let child = direct_child(ancestor, path);
        let child_path = if ancestor.is_empty() {
            child.to_string()
        } else {
            format!("{ancestor}/{child}")
        };
        if parent_of(path) == ancestor || !known_dirs.contains(&child_path) {
            affected.insert(ancestor.to_string());
        }
    }
    let mut affected: Vec<_> = affected.into_iter().collect();
    affected.sort();
    affected
}

fn watcher_event_is_current(
    tool_visible: bool,
    active_ws: &str,
    watcher_ws: &str,
    watcher_generation: u64,
    current_generation: u64,
) -> bool {
    tool_visible && active_ws == watcher_ws && watcher_generation == current_generation
}

fn run_files_watcher_events(
    event_rx: std::sync::mpsc::Receiver<WatchMessage>,
    watch_root: PathBuf,
    tx: async_channel::Sender<WatchBatch>,
) {
    loop {
        let first = match event_rx.recv() {
            Ok(WatchMessage::Event(event)) => event,
            Ok(WatchMessage::Stop) | Err(_) => return,
        };
        let mut paths = HashSet::new();
        let mut tree_paths = HashSet::new();
        let mut overflow = false;
        collect_watch_event(first, &mut paths, &mut tree_paths, &mut overflow);
        loop {
            match event_rx.recv_timeout(WATCH_QUIET_DURATION) {
                Ok(WatchMessage::Event(event)) => {
                    collect_watch_event(event, &mut paths, &mut tree_paths, &mut overflow);
                }
                Ok(WatchMessage::Stop) => return,
                Err(std::sync::mpsc::RecvTimeoutError::Timeout) => break,
                Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => return,
            }
        }
        let batch = prepare_watch_batch(&watch_root, paths, tree_paths, overflow);
        if batch.is_empty() {
            continue;
        }
        if tx.send_blocking(batch).is_err() {
            return;
        }
    }
}

#[cfg(test)]
mod watch_tests {
    use super::{
        WatchBatch, WatchMessage, loaded_dirs_for_watch, prepare_watch_batch,
        run_files_watcher_events, watcher_event_is_current,
    };
    use std::collections::{HashMap, HashSet};
    use std::path::{Path, PathBuf};
    use std::time::Duration;

    #[test]
    fn watcher_batches_do_not_filter_path_names() {
        let root = Path::new("workspace");
        let paths = HashSet::from([
            PathBuf::from(root.join("tmp/a.txt")),
            PathBuf::from(root.join("target/debug/app.exe")),
            PathBuf::from(root.join("node_modules/pkg/a.js")),
            PathBuf::from(root.join(".git/index")),
        ]);
        assert_eq!(
            prepare_watch_batch(root, paths.clone(), paths, false),
            WatchBatch {
                paths: vec![
                    ".git/index".to_string(),
                    "node_modules/pkg/a.js".to_string(),
                    "target/debug/app.exe".to_string(),
                    "tmp/a.txt".to_string(),
                ],
                tree_paths: vec![
                    ".git/index".to_string(),
                    "node_modules/pkg/a.js".to_string(),
                    "target/debug/app.exe".to_string(),
                    "tmp/a.txt".to_string(),
                ],
                overflow: false,
            }
        );
    }

    #[test]
    fn content_only_events_refresh_git_without_invalidating_the_tree() {
        let root = Path::new("workspace");
        let paths = HashSet::from([PathBuf::from(root.join("src/main.rs"))]);
        assert_eq!(
            prepare_watch_batch(root, paths, HashSet::new(), false),
            WatchBatch {
                paths: vec!["src/main.rs".to_string()],
                tree_paths: Vec::new(),
                overflow: false,
            }
        );
    }

    #[test]
    fn only_loaded_directories_are_invalidated() {
        let loaded = HashMap::from([
            (String::new(), Vec::new()),
            ("tmp".to_string(), Vec::new()),
            ("target".to_string(), Vec::new()),
        ]);
        let known = HashSet::from([
            "tmp".to_string(),
            "target".to_string(),
            "target/deep".to_string(),
        ]);
        assert_eq!(
            loaded_dirs_for_watch(&loaded, &known, &["tmp/new.txt".to_string()]),
            vec!["tmp".to_string()]
        );
        assert_eq!(
            loaded_dirs_for_watch(&loaded, &known, &["target".to_string()]),
            vec!["".to_string(), "target".to_string()]
        );
        assert!(
            loaded_dirs_for_watch(&loaded, &known, &["target/deep/a.o".to_string()]).is_empty(),
            "an event inside a collapsed directory does not change a visible row"
        );
        assert!(
            loaded_dirs_for_watch(&loaded, &known, &[".git/index".to_string()]).is_empty(),
            "Git metadata is handled by the Git refresh, not the visible tree"
        );
        assert!(
            loaded_dirs_for_watch(&loaded, &known, &["vendor/.git/index".to_string()]).is_empty(),
            "nested VCS metadata is hidden at every level"
        );
    }

    #[test]
    fn a_deep_new_directory_invalidates_its_loaded_ancestor() {
        let loaded = HashMap::from([(String::new(), Vec::new()), ("src".to_string(), Vec::new())]);
        let known = HashSet::from(["src".to_string()]);

        assert_eq!(
            loaded_dirs_for_watch(&loaded, &known, &["src/new/deep/file.rs".to_string()]),
            vec!["src".to_string()]
        );
    }

    #[test]
    fn watcher_events_are_scoped_to_the_active_workspace_generation() {
        assert!(watcher_event_is_current(true, "w2", "w2", 7, 7));
        assert!(!watcher_event_is_current(true, "w1", "w2", 7, 7));
        assert!(!watcher_event_is_current(true, "w2", "w2", 6, 7));
        assert!(!watcher_event_is_current(false, "w2", "w2", 7, 7));
    }

    #[test]
    fn watcher_stop_signal_exits_the_event_thread() {
        let (event_tx, event_rx) = std::sync::mpsc::channel();
        let (batch_tx, _batch_rx) = async_channel::bounded(1);
        let (done_tx, done_rx) = std::sync::mpsc::channel();
        let thread = std::thread::spawn(move || {
            run_files_watcher_events(event_rx, PathBuf::from("workspace"), batch_tx);
            let _ = done_tx.send(());
        });

        event_tx.send(WatchMessage::Stop).unwrap();
        done_rx
            .recv_timeout(Duration::from_secs(1))
            .expect("the watcher thread must exit when its workspace is left");
        thread.join().unwrap();
    }
}

static LAYOUT_ID_COUNTER: AtomicU64 = AtomicU64::new(1);

/// The automatic update check runs once per process. Opening another window
/// must not spend another release API request.
static AUTO_UPDATE_CHECK_STARTED: AtomicBool = AtomicBool::new(false);

struct GitFileRow {
    path: String,
    code: char,
    /// The compact FILES marker (`M`, `A`, `U`, ...), matching 0.1.
    label: char,
    orig_path: Option<String>,
    /// The row belongs to the staged section (`git diff --cached`) rather than
    /// the working-tree section.
    staged: bool,
}

struct GitInfo {
    repo: bool,
    branch: SharedString,
    ahead: u32,
    behind: u32,
    commits: Vec<GitCommit>,
    files: Vec<GitFileRow>,
    /// Paths Git reports as ignored. Directories keep Git's trailing slash.
    ignored: Vec<String>,
    error: Option<SharedString>,
}

impl Default for GitInfo {
    fn default() -> Self {
        Self {
            repo: false,
            branch: "—".into(),
            ahead: 0,
            behind: 0,
            commits: Vec::new(),
            files: Vec::new(),
            ignored: Vec::new(),
            error: None,
        }
    }
}

fn load_git(root: &Path) -> GitInfo {
    let repo = match GitRepo::new(root) {
        Ok(repo) => repo,
        Err(_) => return GitInfo::default(),
    };
    match repo.status() {
        Ok(status) => {
            let commits = repo.log(GIT_LOG_LIMIT).unwrap_or_default();
            GitInfo::from_status(status, commits)
        }
        Err(error) => GitInfo {
            repo: true,
            error: Some(error.message().to_string().into()),
            ..GitInfo::default()
        },
    }
}

impl GitInfo {
    /// One mapping for the local `GitRepo` and the remote text status, so the
    /// GIT panel is identical on both backends.
    fn from_status(status: GitStatus, commits: Vec<GitCommit>) -> Self {
        Self {
            repo: true,
            branch: if status.branch.is_empty() {
                "HEAD".into()
            } else {
                status.branch.clone().into()
            },
            ahead: status.ahead,
            behind: status.behind,
            commits,
            files: status
                .files
                .iter()
                .flat_map(|file| {
                    let conflict = file.kind == "conflict";
                    // A file with changes on both sides appears in both
                    // sections, exactly as the staged and working-tree diffs
                    // are two separate views of it.
                    let staged = file.staged.then(|| GitFileRow {
                        path: file.path.clone(),
                        code: if conflict { '!' } else { file.index },
                        label: file.label.chars().next().unwrap_or('M'),
                        orig_path: file.orig_path.clone(),
                        staged: true,
                    });
                    let unstaged = file.unstaged.then(|| GitFileRow {
                        path: file.path.clone(),
                        code: if conflict { '!' } else { file.worktree },
                        label: file.label.chars().next().unwrap_or('M'),
                        orig_path: file.orig_path.clone(),
                        staged: false,
                    });
                    staged.into_iter().chain(unstaged)
                })
                .collect(),
            ignored: status.ignored,
            error: None,
        }
    }
}

/// Build the GIT panel model from the two `cobdeck-server` queries.
///
/// A non-repository workspace clears the panel like the remote "not a git
/// repository" path, while a protocol failure keeps the panel visible and
/// surfaces the error message. The status conversion itself lives in
/// `server_git` so server and local panels share one model.
fn server_git_info(
    status: Result<GitStatusResult, FsError>,
    log: Result<GitLogResult, FsError>,
) -> GitInfo {
    let status = match status {
        Ok(status) => status,
        Err(error) => {
            let message = error.to_string();
            if message
                .to_ascii_lowercase()
                .contains("not a git repository")
            {
                return GitInfo::default();
            }
            log::warn!("1.0 server git: status failed: {message}");
            return GitInfo {
                repo: true,
                error: Some(message.into()),
                ..GitInfo::default()
            };
        }
    };
    if !status.is_repo {
        return GitInfo::default();
    }
    let status_error = status.error.clone();
    let commits = match log {
        Ok(log) => commits_from_protocol(log),
        Err(error) => {
            log::warn!("1.0 server git: log failed: {error}");
            Vec::new()
        }
    };
    let mut git = GitInfo::from_status(status_from_protocol(status), commits);
    if let Some(error) = status_error {
        git.error = Some(error.into());
    }
    git
}

/// Expand one section's requested paths with their rename source, so staging,
/// unstaging and discarding a renamed file act on both sides of the entry.
fn expand_git_section_paths(files: &[GitFileRow], paths: &[String], staged: bool) -> Vec<String> {
    let mut expanded = Vec::new();
    let mut seen = HashSet::new();
    for path in paths {
        if !seen.insert(path.clone()) {
            continue;
        }
        expanded.push(path.clone());
        if let Some(file) = files
            .iter()
            .find(|file| file.staged == staged && &file.path == path)
            && let Some(orig) = &file.orig_path
            && orig != path
            && seen.insert(orig.clone())
        {
            expanded.push(orig.clone());
        }
    }
    expanded
}

/// Paths for the local and server discard backends: every target plus its
/// rename source, deduplicated across the selection.
fn git_discard_paths(targets: &[(String, Option<String>, char)]) -> Vec<String> {
    let mut paths = Vec::new();
    let mut seen = HashSet::new();
    for (path, orig, _) in targets {
        if seen.insert(path.clone()) {
            paths.push(path.clone());
        }
        if let Some(orig) = orig.as_ref().filter(|orig| *orig != path)
            && seen.insert(orig.clone())
        {
            paths.push(orig.clone());
        }
    }
    paths
}

#[cfg(test)]
mod delete_dialog_tests {
    use super::DeleteDialogMode;

    #[test]
    fn delete_dialog_mode_matrix_covers_local_sftp_and_server() {
        // Local backend with a usable system trash.
        assert_eq!(
            DeleteDialogMode::from_capabilities(false, true),
            DeleteDialogMode::Trash
        );
        // Local backend without a usable system trash.
        assert_eq!(
            DeleteDialogMode::from_capabilities(false, false),
            DeleteDialogMode::LocalPermanent
        );
        // SFTP remote workspace: remote and no trash capability.
        assert_eq!(
            DeleteDialogMode::from_capabilities(true, false),
            DeleteDialogMode::RemotePermanent
        );
        // Server backend: remote flag is true, but the host offers trash.
        assert_eq!(
            DeleteDialogMode::from_capabilities(true, true),
            DeleteDialogMode::Trash
        );
    }

    #[test]
    fn only_trash_mode_offers_the_recycle_action() {
        assert!(DeleteDialogMode::Trash.offers_trash());
        assert!(!DeleteDialogMode::RemotePermanent.offers_trash());
        assert!(!DeleteDialogMode::LocalPermanent.offers_trash());
    }
}

#[cfg(test)]
mod git_discard_tests {
    use super::{GitFileRow, expand_git_section_paths};

    fn row(path: &str, staged: bool) -> GitFileRow {
        GitFileRow {
            path: path.to_string(),
            code: 'M',
            label: 'M',
            orig_path: None,
            staged,
        }
    }

    #[test]
    fn expand_git_section_paths_adds_a_rename_source_only_in_its_section() {
        let mut renamed = row("src/new.rs", false);
        renamed.orig_path = Some("src/old.rs".to_string());
        let files = vec![renamed, row("src/main.rs", true)];
        assert_eq!(
            expand_git_section_paths(&files, &["src/new.rs".to_string()], false),
            vec!["src/new.rs".to_string(), "src/old.rs".to_string()]
        );
        // The same path requested in the staged section has no rename source.
        assert_eq!(
            expand_git_section_paths(&files, &["src/new.rs".to_string()], true),
            vec!["src/new.rs".to_string()]
        );
    }
}

#[cfg(test)]
mod server_git_tests {
    use super::{git_discard_paths, server_git_info};
    use cob_fs::FsError;
    use cob_server_protocol::{GitCommitEntry, GitFileEntry, GitLogResult, GitStatusResult};

    fn status_result(is_repo: bool) -> GitStatusResult {
        if !is_repo {
            return GitStatusResult {
                workspace_id: "ws-1".to_string(),
                generation: 5,
                is_repo: false,
                root: "/srv/repo".to_string(),
                branch: String::new(),
                upstream: None,
                ahead: 0,
                behind: 0,
                operation: String::new(),
                files: Vec::new(),
                ignored: Vec::new(),
                error: None,
            };
        }
        GitStatusResult {
            workspace_id: "ws-1".to_string(),
            generation: 5,
            is_repo: true,
            root: "/srv/repo".to_string(),
            branch: "main".to_string(),
            upstream: Some("origin/main".to_string()),
            ahead: 3,
            behind: 2,
            operation: "merge".to_string(),
            files: vec![
                GitFileEntry {
                    path: "src/staged.rs".to_string(),
                    orig_path: None,
                    index: 'M',
                    worktree: ' ',
                    staged: true,
                    unstaged: false,
                    kind: "modified".to_string(),
                    label: "M".to_string(),
                },
                GitFileEntry {
                    path: "src/new.rs".to_string(),
                    orig_path: Some("src/old.rs".to_string()),
                    index: ' ',
                    worktree: 'R',
                    staged: false,
                    unstaged: true,
                    kind: "renamed".to_string(),
                    label: "R".to_string(),
                },
                GitFileEntry {
                    path: "conflict.rs".to_string(),
                    orig_path: None,
                    index: 'U',
                    worktree: 'U',
                    staged: true,
                    unstaged: true,
                    kind: "conflict".to_string(),
                    label: "U".to_string(),
                },
            ],
            ignored: vec!["target/".to_string()],
            error: None,
        }
    }

    fn log_result() -> GitLogResult {
        GitLogResult {
            workspace_id: "ws-1".to_string(),
            generation: 5,
            commits: vec![
                GitCommitEntry {
                    hash: "bbb".to_string(),
                    author: "Ada".to_string(),
                    date: "2026-12-19T10:00:00+08:00".to_string(),
                    subject: "second".to_string(),
                },
                GitCommitEntry {
                    hash: "aaa".to_string(),
                    author: "Grace".to_string(),
                    date: "2026-12-18T09:00:00+08:00".to_string(),
                    subject: "first".to_string(),
                },
            ],
        }
    }

    #[test]
    fn server_git_info_maps_status_and_log_through_server_git() {
        let info = server_git_info(Ok(status_result(true)), Ok(log_result()));
        assert!(info.repo);
        assert_eq!(info.branch.to_string(), "main");
        assert_eq!(info.ahead, 3);
        assert_eq!(info.behind, 2);
        assert_eq!(info.ignored, vec!["target/".to_string()]);
        assert_eq!(info.commits.len(), 2);
        assert_eq!(info.commits[0].hash, "bbb");
        assert_eq!(info.commits[0].subject, "second");
        assert_eq!(info.commits[1].hash, "aaa");
        assert_eq!(info.files.len(), 4);
        assert_eq!(info.files[0].path, "src/staged.rs");
        assert_eq!(info.files[0].staged, true);
        assert_eq!(info.files[0].code, 'M');
        assert_eq!(info.files[1].path, "src/new.rs");
        assert_eq!(info.files[1].orig_path.as_deref(), Some("src/old.rs"));
        assert_eq!(info.files[1].staged, false);
        assert_eq!(info.files[1].code, 'R');
        assert_eq!(info.files[2].code, '!');
        assert_eq!(info.files[2].staged, true);
        assert_eq!(info.files[2].label, 'U');
        assert_eq!(info.files[3].code, '!');
        assert_eq!(info.files[3].staged, false);
        assert!(info.error.is_none());
    }

    #[test]
    fn server_git_info_non_repository_clears_the_panel() {
        let info = server_git_info(
            Ok(status_result(false)),
            Err(FsError::Io(
                "workspace is not a git repository: /srv/repo".to_string(),
            )),
        );
        assert!(!info.repo);
        assert_eq!(info.branch.to_string(), "—");
        assert!(info.files.is_empty());
        assert!(info.commits.is_empty());
        assert!(info.error.is_none());
    }

    #[test]
    fn server_git_info_protocol_error_keeps_panel_and_shows_message() {
        let info = server_git_info(
            Err(FsError::Io("server connection closed".to_string())),
            Ok(log_result()),
        );
        assert!(info.repo);
        assert_eq!(info.branch.to_string(), "—");
        assert!(info.files.is_empty());
        assert!(info.commits.is_empty());
        assert_eq!(
            info.error.map(|error| error.to_string()),
            Some("server connection closed".to_string())
        );
    }

    #[test]
    fn server_git_info_not_a_repository_error_clears_the_panel() {
        let error = "workspace is not a git repository: /srv/repo".to_string();
        let info = server_git_info(Err(FsError::Io(error.clone())), Err(FsError::Io(error)));
        assert!(!info.repo);
        assert!(info.error.is_none());
    }

    #[test]
    fn server_git_info_log_error_keeps_status_without_commits() {
        let info = server_git_info(
            Ok(status_result(true)),
            Err(FsError::Io("server request timed out".to_string())),
        );
        assert!(info.repo);
        assert_eq!(info.branch.to_string(), "main");
        assert_eq!(info.files.len(), 4);
        assert!(info.commits.is_empty());
        assert!(info.error.is_none());
    }

    #[test]
    fn server_git_info_preserves_status_warning() {
        let mut status = status_result(true);
        status.error = Some("warning text".to_string());
        let info = server_git_info(Ok(status), Ok(log_result()));
        assert!(info.repo);
        assert_eq!(
            info.error.map(|error| error.to_string()),
            Some("warning text".to_string())
        );
    }

    #[test]
    fn server_git_discard_paths_include_rename_source_once() {
        let targets = vec![
            (
                "src/new.rs".to_string(),
                Some("src/old.rs".to_string()),
                'R',
            ),
            (
                "src/new.rs".to_string(),
                Some("src/old.rs".to_string()),
                'R',
            ),
            (
                "src/same.rs".to_string(),
                Some("src/same.rs".to_string()),
                'M',
            ),
            ("new.rs".to_string(), None, '?'),
        ];
        assert_eq!(
            git_discard_paths(&targets),
            vec![
                "src/new.rs".to_string(),
                "src/old.rs".to_string(),
                "src/same.rs".to_string(),
                "new.rs".to_string(),
            ]
        );
    }
}

/// Destination for pasting next to the current FILES selection. Directories
/// receive the paste inside themselves; a selected file's parent receives it.
fn file_paste_dir(path: &str, is_dir: bool) -> String {
    if path.is_empty() || is_dir {
        path.to_string()
    } else {
        parent_of(path).to_string()
    }
}

/// Collapse a selection before a batch file operation: drop the workspace
/// root and duplicate entries, and skip descendants of selected directories
/// because deleting or moving the parent already moves them.
fn normalized_file_paths(paths: impl IntoIterator<Item = String>) -> Vec<String> {
    let mut paths: Vec<String> = paths.into_iter().filter(|path| !path.is_empty()).collect();
    paths.sort_by(|a, b| {
        a.matches('/')
            .count()
            .cmp(&b.matches('/').count())
            .then_with(|| a.cmp(b))
    });
    let mut result: Vec<String> = Vec::new();
    for path in paths {
        if !result.iter().any(|ancestor| is_within(&path, ancestor)) {
            result.push(path);
        }
    }
    result
}

fn file_location_directory(root: &Path, path: &str, is_dir: bool) -> PathBuf {
    root.join(file_paste_dir(path, is_dir))
}

/// Directories whose listings are needed to reveal a newly created file,
/// ordered parent before child. The starting directory is always included
/// because creating the file invalidated its cached listing.
fn dirs_to_reveal_file(start_dir: &str, file_path: &str) -> Vec<String> {
    let mut directories = vec![start_dir.to_string()];
    let parent = parent_of(file_path);
    let remainder = if start_dir.is_empty() {
        parent
    } else {
        let Some(rest) = parent.strip_prefix(start_dir) else {
            return directories;
        };
        rest.strip_prefix('/').unwrap_or("")
    };
    let mut current = start_dir.to_string();
    for component in remainder
        .split('/')
        .filter(|component| !component.is_empty())
    {
        if !current.is_empty() {
            current.push('/');
        }
        current.push_str(component);
        directories.push(current.clone());
    }
    directories
}

#[cfg(test)]
mod file_shortcut_tests {
    use std::path::{Path, PathBuf};
    use std::sync::Arc;

    use cob_fs::{Entry, EntryKind};
    use gpui_kit::TestAppContext;

    use super::{
        FileRowActivation, FileSelection, FileTree, FileTreeRow, dirs_to_reveal_file,
        file_location_directory, file_paste_dir, normalized_file_paths,
    };

    fn row(path: &str, is_dir: bool) -> FileTreeRow {
        let actual_path = if path.is_empty() {
            "/workspace".to_string()
        } else {
            format!("/workspace/{path}")
        };
        FileTreeRow {
            path: actual_path,
            relative_path: path.to_string(),
            label: path.rsplit('/').next().unwrap_or("root").into(),
            depth: path.matches('/').count(),
            is_dir,
            expanded: is_dir,
        }
    }

    fn dir_entry(path: &str) -> Entry {
        Entry {
            name: path.to_string(),
            path: path.to_string(),
            abs_path: PathBuf::from(path),
            kind: EntryKind::Dir,
            size: None,
            mtime: None,
            has_children: true,
        }
    }

    fn file_entry(path: &str) -> Entry {
        Entry {
            name: path.rsplit('/').next().unwrap_or(path).to_string(),
            path: path.to_string(),
            abs_path: PathBuf::from(path),
            kind: EntryKind::File,
            size: Some(0),
            mtime: None,
            has_children: false,
        }
    }

    #[gpui_kit::test]
    fn root_click_collapses_and_reopens_the_tree(cx: &mut TestAppContext) {
        let mut tree = cx.update(|cx| {
            gpui_kit::init(cx);
            FileTree::new(cx, "root".into(), "/workspace", false)
        });
        tree.insert_children("", vec![dir_entry("src")]);
        tree.rebuild_rows();

        assert_eq!(tree.rows.len(), 2);
        assert_eq!(tree.rows[0].path, "/workspace");
        assert!(tree.rows[0].relative_path.is_empty());
        assert!(tree.rows[0].expanded);
        assert_eq!(
            tree.apply_click("", true, false, false, 1),
            FileRowActivation::ToggleDirectory
        );
        assert_eq!(tree.toggle_directory(""), Some(false));
        assert_eq!(tree.rows.len(), 1);
        assert!(!tree.rows[0].expanded);

        tree.rebuild_rows();
        assert_eq!(tree.rows.len(), 1);

        assert_eq!(
            tree.apply_click("", true, false, false, 1),
            FileRowActivation::ToggleDirectory
        );
        assert_eq!(tree.toggle_directory(""), Some(true));
        assert_eq!(tree.rows.len(), 2);
        assert!(tree.rows[0].expanded);
    }

    #[test]
    fn paste_uses_a_directory_or_the_parent_of_a_file() {
        assert_eq!(file_paste_dir("", true), "");
        assert_eq!(file_paste_dir("src", true), "src");
        assert_eq!(file_paste_dir("src/main.rs", false), "src");
        assert_eq!(file_paste_dir("README.md", false), "");
    }

    #[test]
    fn file_location_uses_the_workspace_root() {
        let root = Path::new("workspace");
        assert_eq!(
            file_location_directory(root, "src/main.rs", false),
            root.join("src")
        );
        assert_eq!(file_location_directory(root, "src", true), root.join("src"));
    }

    #[test]
    fn reveal_directories_follow_the_created_file_path() {
        assert_eq!(dirs_to_reveal_file("", "notes.txt"), vec![String::new()]);
        assert_eq!(
            dirs_to_reveal_file("src", "src/main.rs"),
            vec!["src".to_string()]
        );
        assert_eq!(
            dirs_to_reveal_file("src", "src/components/button.rs"),
            vec!["src".to_string(), "src/components".to_string()]
        );
        assert_eq!(
            dirs_to_reveal_file("", "a/b/c.txt"),
            vec![String::new(), "a".to_string(), "a/b".to_string()]
        );
    }

    #[gpui_kit::test]
    fn revealing_a_created_file_expands_ancestors_and_selects_it(cx: &mut TestAppContext) {
        let mut tree = cx.update(|cx| {
            gpui_kit::init(cx);
            FileTree::new(cx, "root".into(), "/workspace", false)
        });
        tree.insert_children("", vec![dir_entry("src")]);
        tree.insert_children("src", vec![dir_entry("src/nested")]);
        tree.insert_children("src/nested", vec![file_entry("src/nested/new.txt")]);
        tree.expanded.clear();
        tree.rebuild_rows();

        assert!(tree.reveal_file("src/nested/new.txt"));
        assert!(tree.expanded.contains(""));
        assert!(tree.expanded.contains("src"));
        assert!(tree.expanded.contains("src/nested"));
        assert_eq!(
            tree.selected_paths(),
            vec!["src/nested/new.txt".to_string()]
        );
        assert_eq!(tree.active_path(), Some("src/nested/new.txt"));
    }

    #[test]
    fn batch_paths_drop_duplicates_and_descendants_of_selected_directories() {
        let paths = normalized_file_paths(vec![
            "src/a.rs".to_string(),
            "src".to_string(),
            "src/deep".to_string(),
            String::new(),
            "README.md".to_string(),
            "src/a.rs".to_string(),
            "src2".to_string(),
        ]);
        assert_eq!(
            paths,
            vec![
                "README.md".to_string(),
                "src".to_string(),
                "src2".to_string()
            ]
        );
    }

    #[gpui_kit::test]
    fn file_clicks_select_toggle_ranges_and_only_double_click_opens(cx: &mut TestAppContext) {
        let mut tree = cx.update(|cx| {
            gpui_kit::init(cx);
            FileTree::new(cx, "root".into(), "/workspace", false)
        });
        tree.rows = Arc::new(vec![
            row("", true),
            row("a.txt", false),
            row("b.txt", false),
            row("dir", true),
            row("dir/c.txt", false),
        ]);

        assert_eq!(
            tree.apply_click("a.txt", false, false, false, 1),
            FileRowActivation::SelectOnly
        );
        assert_eq!(tree.selected_paths(), vec!["a.txt".to_string()]);

        tree.apply_click("b.txt", false, true, false, 1);
        assert_eq!(
            tree.selected_paths(),
            vec!["a.txt".to_string(), "b.txt".to_string()]
        );

        tree.apply_click("a.txt", false, true, false, 1);
        assert_eq!(tree.selected_paths(), vec!["b.txt".to_string()]);

        tree.apply_click("dir/c.txt", false, false, true, 1);
        assert_eq!(
            tree.selected_paths(),
            vec![
                "a.txt".to_string(),
                "b.txt".to_string(),
                "dir".to_string(),
                "dir/c.txt".to_string()
            ]
        );

        assert_eq!(
            tree.apply_click("dir", true, false, false, 1),
            FileRowActivation::ToggleDirectory
        );
        assert_eq!(tree.selected_paths(), vec!["dir".to_string()]);

        assert_eq!(
            tree.apply_click("b.txt", false, false, false, 2),
            FileRowActivation::OpenFile
        );
        assert_eq!(tree.selected_paths(), vec!["b.txt".to_string()]);

        assert_eq!(
            tree.apply_click("dir", true, false, false, 2),
            FileRowActivation::SelectOnly
        );
    }

    #[gpui_kit::test]
    fn comparison_paths_keep_selection_order_and_require_two_files(cx: &mut TestAppContext) {
        let mut tree = cx.update(|cx| {
            gpui_kit::init(cx);
            FileTree::new(cx, "root".into(), "/workspace", false)
        });
        tree.rows = Arc::new(vec![
            row("", true),
            row("a.txt", false),
            row("b.txt", false),
            row("dir", true),
            row("c.txt", false),
        ]);

        assert_eq!(tree.comparison_paths(), None);

        tree.apply_click("b.txt", false, false, false, 1);
        tree.apply_click("a.txt", false, true, false, 1);
        assert_eq!(
            tree.comparison_paths(),
            Some(("b.txt".to_string(), "a.txt".to_string()))
        );

        tree.apply_click("b.txt", false, false, false, 1);
        tree.apply_click("a.txt", false, false, true, 1);
        assert_eq!(
            tree.comparison_paths(),
            Some(("b.txt".to_string(), "a.txt".to_string()))
        );

        tree.apply_click("dir", true, true, false, 1);
        assert_eq!(tree.comparison_paths(), None);

        tree.apply_click("c.txt", false, false, false, 1);
        tree.apply_click("a.txt", false, true, false, 1);
        tree.apply_click("b.txt", false, true, false, 1);
        assert_eq!(tree.comparison_paths(), None);
    }

    #[test]
    fn file_selection_follows_renames_and_forgets_deleted_subtrees() {
        let mut selection = FileSelection::default();
        selection.paths.insert("src".to_string());
        selection.paths.insert("src/a.rs".to_string());
        selection.anchor = Some("src".to_string());
        selection.active = Some("src/a.rs".to_string());

        selection.remap("src", "lib");
        assert!(selection.paths.contains("lib"));
        assert!(selection.paths.contains("lib/a.rs"));
        assert_eq!(selection.anchor.as_deref(), Some("lib"));
        assert_eq!(selection.active.as_deref(), Some("lib/a.rs"));

        selection.retain_visible(&[row("", true), row("lib", true)]);
        assert_eq!(selection.paths.len(), 1);
        assert!(selection.paths.contains("lib"));
        assert_eq!(selection.anchor.as_deref(), Some("lib"));
        assert!(selection.active.is_none());

        selection.forget_subtree("lib");
        assert!(selection.paths.is_empty());
        assert!(selection.anchor.is_none());
    }
}

#[cfg(test)]
mod app_shortcut_tests {
    use super::{
        COMMANDS, Cmd, PALETTE_GROUPS, app_shortcut_command, command_text,
        palette_shortcut_keystroke, relative_tab_index, shortcut_can_record,
    };
    use crate::prefs::Prefs;

    fn keystroke(control: bool, key: &str) -> gpui_kit::Keystroke {
        gpui_kit::Keystroke {
            modifiers: gpui_kit::Modifiers {
                control,
                ..Default::default()
            },
            key: key.to_string(),
            key_char: None,
        }
    }

    #[test]
    fn every_global_shortcut_maps_to_its_shell_action() {
        assert_eq!(app_shortcut_command("new_tab"), Some(Cmd::NewTab));
        assert_eq!(app_shortcut_command("next_tab"), Some(Cmd::NextTab));
        assert_eq!(app_shortcut_command("prev_tab"), Some(Cmd::PrevTab));
        assert_eq!(app_shortcut_command("split_left"), Some(Cmd::SplitLeft));
        assert_eq!(
            app_shortcut_command("toggle_pane_zoom"),
            Some(Cmd::TogglePaneZoom)
        );
        assert_eq!(
            app_shortcut_command("open_pane_workspace"),
            Some(Cmd::OpenPaneWorkspace)
        );
        assert_eq!(app_shortcut_command("refresh"), Some(Cmd::Refresh));
        assert_eq!(app_shortcut_command("save"), None);
    }

    #[test]
    fn tab_switching_wraps_in_both_directions() {
        assert_eq!(relative_tab_index(0, 3, true), 1);
        assert_eq!(relative_tab_index(2, 3, true), 0);
        assert_eq!(relative_tab_index(0, 3, false), 2);
        assert_eq!(relative_tab_index(1, 3, false), 0);
    }

    #[test]
    fn recording_accepts_modified_chords_and_function_keys() {
        assert!(shortcut_can_record(&keystroke(true, "p")));
        assert!(shortcut_can_record(&keystroke(false, "f8")));
        assert!(
            !shortcut_can_record(&keystroke(false, "a")),
            "bare printable keys stay available to the focused surface"
        );
    }

    #[test]
    fn command_palette_omits_left_and_up_splits_and_shows_shortcuts() {
        assert!(!COMMANDS.contains(&Cmd::SplitLeft));
        assert!(!COMMANDS.contains(&Cmd::SplitUp));
        assert!(COMMANDS.contains(&Cmd::SplitRight));
        assert!(COMMANDS.contains(&Cmd::SplitDown));

        let prefs = Prefs::default();
        let (new_tab_label, new_tab_hint) = command_text(Cmd::NewTab, &prefs);
        assert!(!new_tab_label.is_empty());
        assert_eq!(new_tab_hint, "Ctrl+Shift+T");
        assert_eq!(command_text(Cmd::SplitRight, &prefs).1, "Ctrl+Shift+→");
    }

    #[test]
    fn command_palette_groups_cover_every_command_once() {
        let grouped = PALETTE_GROUPS
            .iter()
            .flat_map(|group| group.commands().iter().copied())
            .collect::<Vec<_>>();
        assert_eq!(grouped.len(), COMMANDS.len());
        for command in COMMANDS {
            assert_eq!(
                grouped
                    .iter()
                    .filter(|grouped_command| *grouped_command == command)
                    .count(),
                1,
                "{command:?} must appear in exactly one palette group"
            );
        }
    }

    #[test]
    fn palette_shortcut_strings_become_native_kbd_keystrokes() {
        let split = palette_shortcut_keystroke("Ctrl+Alt+Shift+→").unwrap();
        assert!(split.modifiers.control);
        assert!(split.modifiers.alt);
        assert!(split.modifiers.shift);
        assert_eq!(split.key, "right");

        let settings = palette_shortcut_keystroke("Ctrl+,").unwrap();
        assert!(settings.modifiers.control);
        assert_eq!(settings.key, ",");
    }
}

#[cfg(test)]
mod command_palette_path_tests {
    use super::{
        RemotePalettePath, normalize_posix_absolute, palette_file_path, palette_path_text,
        palette_remote_path, workspace_file_path,
    };
    use std::path::PathBuf;

    fn temp_root(name: &str) -> PathBuf {
        let path =
            std::env::temp_dir().join(format!("cobdeck-palette-{name}-{}", std::process::id()));
        let _ = std::fs::remove_file(&path);
        let _ = std::fs::remove_dir(&path);
        std::fs::create_dir_all(&path).unwrap();
        path
    }

    #[test]
    fn copied_quoted_paths_are_accepted() {
        assert_eq!(
            palette_path_text("  C:\\notes.txt  "),
            Some("C:\\notes.txt")
        );
        assert_eq!(
            palette_path_text("\"C:\\notes with spaces.txt\""),
            Some("C:\\notes with spaces.txt")
        );
        assert_eq!(
            palette_path_text("'C:\\notes with spaces.txt'"),
            Some("C:\\notes with spaces.txt")
        );
        assert_eq!(palette_path_text("   "), None);
    }

    #[test]
    fn workspace_and_external_files_resolve_to_canonical_paths() {
        let root = temp_root("paths");
        let workspace_file = root.join("inside.txt");
        std::fs::write(&workspace_file, "inside").unwrap();
        let canonical_workspace_file = std::fs::canonicalize(&workspace_file).unwrap();

        assert_eq!(
            palette_file_path("inside.txt", Some(&root)),
            Some(canonical_workspace_file.clone())
        );
        assert_eq!(
            palette_file_path(&format!("\"{}\"", workspace_file.display()), Some(&root)),
            Some(canonical_workspace_file.clone())
        );
        assert_eq!(
            workspace_file_path(
                &std::fs::canonicalize(&root).unwrap(),
                &canonical_workspace_file
            ),
            Some("inside.txt".to_string())
        );

        let outside_dir = temp_root("outside");
        let outside_file = outside_dir.join("note.txt");
        std::fs::write(&outside_file, "outside").unwrap();
        assert_eq!(
            palette_file_path(&outside_file.display().to_string(), Some(&root)),
            Some(std::fs::canonicalize(&outside_file).unwrap())
        );
        assert_eq!(palette_file_path("missing.txt", Some(&root)), None);

        std::fs::remove_file(workspace_file).unwrap();
        std::fs::remove_dir(root).unwrap();
        std::fs::remove_file(outside_file).unwrap();
        std::fs::remove_dir(outside_dir).unwrap();
    }

    #[test]
    fn posix_paths_normalize_lexically() {
        assert_eq!(
            normalize_posix_absolute("/srv//app/./src/../main.rs"),
            Some("/srv/app/main.rs".to_string())
        );
        assert_eq!(normalize_posix_absolute("/.."), Some("/".to_string()));
        assert_eq!(normalize_posix_absolute("relative/path"), None);
        assert_eq!(normalize_posix_absolute("/srv/app\n"), None);
    }

    #[test]
    fn remote_palette_paths_resolve_inside_and_outside_the_workspace() {
        assert_eq!(
            palette_remote_path("src/main.rs", "/srv/app", "/home/dev"),
            Some(RemotePalettePath::Workspace {
                relative: "src/main.rs".to_string(),
                absolute: "/srv/app/src/main.rs".to_string(),
            })
        );
        assert_eq!(
            palette_remote_path("\"/srv/app/README.md\"", "/srv/app/", "/home/dev"),
            Some(RemotePalettePath::Workspace {
                relative: "README.md".to_string(),
                absolute: "/srv/app/README.md".to_string(),
            })
        );
        assert_eq!(
            palette_remote_path("~/app/src/lib.rs", "/home/dev", "/home/dev"),
            Some(RemotePalettePath::Workspace {
                relative: "app/src/lib.rs".to_string(),
                absolute: "/home/dev/app/src/lib.rs".to_string(),
            })
        );
        assert_eq!(
            palette_remote_path("/srv/app/./a/../b.txt", "/srv/app", "/home/dev"),
            Some(RemotePalettePath::Workspace {
                relative: "b.txt".to_string(),
                absolute: "/srv/app/b.txt".to_string(),
            })
        );
        assert_eq!(
            palette_remote_path("/etc/hosts", "/srv/app", "/home/dev"),
            Some(RemotePalettePath::External {
                absolute: "/etc/hosts".to_string(),
            })
        );
        assert_eq!(
            palette_remote_path("../other/log.txt", "/srv/app", "/home/dev"),
            Some(RemotePalettePath::External {
                absolute: "/srv/other/log.txt".to_string(),
            })
        );
        assert_eq!(
            palette_remote_path("rootfile.txt", "/", "/home/dev"),
            Some(RemotePalettePath::Workspace {
                relative: "rootfile.txt".to_string(),
                absolute: "/rootfile.txt".to_string(),
            })
        );
        assert_eq!(
            palette_remote_path("/srv/app", "/srv/app", "/home/dev"),
            None
        );
        assert_eq!(
            palette_remote_path("~other/x", "/srv/app", "/home/dev"),
            None
        );
        assert_eq!(palette_remote_path("   ", "/srv/app", "/home/dev"), None);
    }
}

/// One visible row in the FILES tree. The shell owns selection and expansion
/// state so clicks can distinguish selection from activation and support
/// Ctrl/Shift multi-selection.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct FileTreeRow {
    /// The path shown to the user and copied from the context menu.
    pub path: String,
    /// Backend-relative path. The workspace root is the empty relative path.
    pub relative_path: String,
    pub label: SharedString,
    pub depth: usize,
    pub is_dir: bool,
    pub expanded: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum FileRowActivation {
    SelectOnly,
    ToggleDirectory,
    OpenFile,
}

#[derive(Default)]
struct FileSelection {
    paths: HashSet<String>,
    /// Selection order for actions whose left/right sides should follow the
    /// user's intent instead of tree order.
    order: Vec<String>,
    anchor: Option<String>,
    active: Option<String>,
}

impl FileSelection {
    fn clear(&mut self) {
        self.paths.clear();
        self.order.clear();
        self.anchor = None;
        self.active = None;
    }

    fn select_only(&mut self, path: &str) {
        self.paths.clear();
        self.order.clear();
        if !path.is_empty() {
            self.paths.insert(path.to_string());
            self.order.push(path.to_string());
        }
        self.anchor = (!path.is_empty()).then(|| path.to_string());
        self.active = self.anchor.clone();
    }

    fn toggle(&mut self, path: &str) {
        if path.is_empty() {
            return;
        }
        if !self.paths.remove(path) {
            self.paths.insert(path.to_string());
            self.order.push(path.to_string());
        } else {
            self.order.retain(|selected| selected != path);
        }
        self.anchor = Some(path.to_string());
        self.active = Some(path.to_string());
    }

    fn select_range(&mut self, rows: &[FileTreeRow], anchor: &str, target: &str, extend: bool) {
        let Some(anchor_ix) = rows.iter().position(|row| row.relative_path == anchor) else {
            return;
        };
        let Some(target_ix) = rows.iter().position(|row| row.relative_path == target) else {
            return;
        };
        let (start, end) = if anchor_ix <= target_ix {
            (anchor_ix, target_ix)
        } else {
            (target_ix, anchor_ix)
        };
        if !extend {
            self.paths.clear();
            self.order.clear();
        }
        for row in &rows[start..=end] {
            if !row.relative_path.is_empty() {
                if self.paths.insert(row.relative_path.clone()) {
                    self.order.push(row.relative_path.clone());
                }
            }
        }
        if !extend && self.order.len() == 2 {
            // A two-row Shift selection still has a meaningful first entry:
            // the row the user was on before Shift-clicking.
            if let Some(ix) = self.order.iter().position(|path| path == anchor) {
                let anchor = self.order.remove(ix);
                self.order.insert(0, anchor);
            }
        }
        self.active = Some(target.to_string());
    }

    fn select_all(&mut self, rows: &[FileTreeRow]) {
        self.clear();
        for row in rows {
            if !row.relative_path.is_empty() && self.paths.insert(row.relative_path.clone()) {
                self.order.push(row.relative_path.clone());
            }
        }
        self.anchor = self.order.first().cloned();
        self.active = self.order.last().cloned();
    }

    fn retain_visible(&mut self, rows: &[FileTreeRow]) {
        let visible: HashSet<&str> = rows
            .iter()
            .filter(|row| !row.relative_path.is_empty())
            .map(|row| row.relative_path.as_str())
            .collect();
        self.paths.retain(|path| visible.contains(path.as_str()));
        self.order
            .retain(|path| self.paths.contains(path) && visible.contains(path.as_str()));
        if self
            .anchor
            .as_deref()
            .is_some_and(|anchor| !visible.contains(anchor))
        {
            self.anchor = None;
        }
        if self
            .active
            .as_deref()
            .is_some_and(|active| !visible.contains(active))
        {
            self.active = None;
        }
    }

    fn remap(&mut self, from: &str, to: &str) {
        fn remap_path(path: &str, from: &str, to: &str) -> String {
            if path == from {
                return to.to_string();
            }
            match path
                .strip_prefix(from)
                .and_then(|rest| rest.strip_prefix('/'))
            {
                Some(rest) => format!("{to}/{rest}"),
                None => path.to_string(),
            }
        }
        let paths = std::mem::take(&mut self.paths);
        self.paths = paths
            .into_iter()
            .map(|path| remap_path(&path, from, to))
            .collect();
        let mut seen = HashSet::new();
        self.order = self
            .order
            .drain(..)
            .map(|path| remap_path(&path, from, to))
            .filter(|path| seen.insert(path.clone()))
            .collect();
        self.anchor = self.anchor.take().map(|path| remap_path(&path, from, to));
        self.active = self.active.take().map(|path| remap_path(&path, from, to));
    }

    fn forget_subtree(&mut self, path: &str) {
        self.paths.retain(|selected| !is_within(selected, path));
        self.order.retain(|selected| !is_within(selected, path));
        if self
            .anchor
            .as_deref()
            .is_some_and(|anchor| is_within(anchor, path))
        {
            self.anchor = None;
        }
        if self
            .active
            .as_deref()
            .is_some_and(|active| is_within(active, path))
        {
            self.active = None;
        }
    }
}

struct FileTree {
    children: HashMap<String, Vec<Entry>>,
    dirs: HashSet<String>,
    expanded: HashSet<String>,
    root_label: SharedString,
    workspace_root: String,
    remote: bool,
    rows: Arc<Vec<FileTreeRow>>,
    selection: FileSelection,
    scroll_handle: UniformListScrollHandle,
    focus_handle: FocusHandle,
}

impl FileTree {
    fn new(
        cx: &mut App,
        root_label: SharedString,
        workspace_root: impl Into<String>,
        remote: bool,
    ) -> Self {
        let mut tree = Self {
            children: HashMap::new(),
            dirs: HashSet::new(),
            expanded: HashSet::from([String::new()]),
            root_label,
            workspace_root: workspace_root.into(),
            remote,
            rows: Arc::new(Vec::new()),
            selection: FileSelection::default(),
            scroll_handle: UniformListScrollHandle::new(),
            focus_handle: cx.focus_handle(),
        };
        tree.rebuild_rows();
        tree
    }

    fn push_rows(&self, dir: &str, depth: usize, rows: &mut Vec<FileTreeRow>) {
        let Some(entries) = self.children.get(dir) else {
            return;
        };
        for entry in entries {
            let is_dir = entry.kind == EntryKind::Dir;
            let expanded = is_dir && self.expanded.contains(&entry.path);
            rows.push(FileTreeRow {
                path: clipboard_path(&self.workspace_root, self.remote, &entry.path, false),
                relative_path: entry.path.clone(),
                label: entry.name.clone().into(),
                depth,
                is_dir,
                expanded,
            });
            if expanded {
                self.push_rows(&entry.path, depth + 1, rows);
            }
        }
    }

    fn rebuild_rows(&mut self) {
        let mut rows = Vec::new();
        let root_expanded = self.expanded.contains("");
        rows.push(FileTreeRow {
            path: self.workspace_root.clone(),
            relative_path: String::new(),
            label: self.root_label.clone(),
            depth: 0,
            is_dir: true,
            expanded: root_expanded,
        });
        if root_expanded {
            self.push_rows("", 1, &mut rows);
        }
        self.selection.retain_visible(&rows);
        self.rows = Arc::new(rows);
    }

    fn rebuild(&mut self, _cx: &mut App) {
        self.rebuild_rows();
    }

    fn expand_ancestors(&mut self, file_path: &str) {
        self.expanded.insert(String::new());
        let mut directory = String::new();
        for component in parent_of(file_path)
            .split('/')
            .filter(|component| !component.is_empty())
        {
            if !directory.is_empty() {
                directory.push('/');
            }
            directory.push_str(component);
            self.expanded.insert(directory.clone());
        }
    }

    /// Expand every ancestor, select the file once it is visible, and scroll
    /// it into view. Returns false when the row is unavailable, such as for a
    /// hidden file while dotfiles are disabled.
    fn reveal_file(&mut self, file_path: &str) -> bool {
        self.expand_ancestors(file_path);
        self.rebuild_rows();
        let Some(index) = self.row_index(file_path) else {
            return false;
        };
        self.selection.select_only(file_path);
        self.scroll_handle
            .scroll_to_item(index, gpui_kit::ScrollStrategy::Nearest);
        true
    }

    fn toggle_directory(&mut self, path: &str) -> Option<bool> {
        if !path.is_empty() && !self.dirs.contains(path) {
            return None;
        }
        let expanded = if self.expanded.remove(path) {
            false
        } else {
            self.expanded.insert(path.to_string());
            true
        };
        self.rebuild_rows();
        Some(expanded)
    }

    fn row_index(&self, path: &str) -> Option<usize> {
        self.rows.iter().position(|row| row.relative_path == path)
    }

    fn selected_paths(&self) -> Vec<String> {
        self.rows
            .iter()
            .filter(|row| {
                !row.relative_path.is_empty() && self.selection.paths.contains(&row.relative_path)
            })
            .map(|row| row.relative_path.clone())
            .collect()
    }

    fn selected_paths_in_selection_order(&self) -> Vec<String> {
        self.selection
            .order
            .iter()
            .filter(|path| !path.is_empty() && self.selection.paths.contains(*path))
            .cloned()
            .collect()
    }

    /// The selected left/right files for Compare Selected. Only exactly two
    /// selected file rows qualify; directories and larger selections disable
    /// the action.
    fn comparison_paths(&self) -> Option<(String, String)> {
        let selected = self.selected_paths_in_selection_order();
        let [left, right] = selected.as_slice() else {
            return None;
        };
        let both_files = [left, right]
            .into_iter()
            .all(|path| self.row_index(path).is_some_and(|ix| !self.rows[ix].is_dir));
        both_files.then(|| (left.clone(), right.clone()))
    }

    fn active_path(&self) -> Option<&str> {
        self.selection
            .active
            .as_deref()
            .filter(|path| self.selection.paths.contains(*path))
            .or_else(|| {
                self.rows
                    .iter()
                    .find(|row| {
                        !row.relative_path.is_empty()
                            && self.selection.paths.contains(&row.relative_path)
                    })
                    .map(|row| row.relative_path.as_str())
            })
    }

    /// Apply a click to the selection. Plain clicks select one row, Ctrl/Cmd
    /// toggles it, and Shift selects the visible range from the anchor.
    /// Double-clicking a file activates it; a single click never steals focus
    /// from the tree.
    fn apply_click(
        &mut self,
        path: &str,
        is_dir: bool,
        control: bool,
        shift: bool,
        click_count: usize,
    ) -> FileRowActivation {
        if path.is_empty() {
            if control || shift || click_count >= 2 {
                self.selection.clear();
                return FileRowActivation::SelectOnly;
            }
            return FileRowActivation::ToggleDirectory;
        }
        if self.row_index(path).is_none() {
            return FileRowActivation::SelectOnly;
        }
        if click_count >= 2 && (control || shift) {
            return FileRowActivation::SelectOnly;
        }
        if shift {
            if self
                .selection
                .anchor
                .as_deref()
                .and_then(|anchor| self.row_index(anchor))
                .is_none()
            {
                self.selection.anchor = Some(path.to_string());
            }
            let anchor = self
                .selection
                .anchor
                .clone()
                .unwrap_or_else(|| path.to_string());
            self.selection
                .select_range(&self.rows, &anchor, path, control);
        } else if control {
            self.selection.toggle(path);
        } else {
            self.selection.select_only(path);
        }

        if control || shift {
            return FileRowActivation::SelectOnly;
        }
        if click_count >= 2 {
            return if is_dir {
                FileRowActivation::SelectOnly
            } else {
                FileRowActivation::OpenFile
            };
        }
        if is_dir {
            FileRowActivation::ToggleDirectory
        } else {
            FileRowActivation::SelectOnly
        }
    }

    fn insert_children(&mut self, path: &str, entries: Vec<Entry>) {
        let old_dirs: Vec<String> = self
            .children
            .get(path)
            .into_iter()
            .flatten()
            .filter(|entry| entry.kind == EntryKind::Dir)
            .map(|entry| entry.path.clone())
            .collect();
        for entry in &entries {
            if entry.kind == EntryKind::Dir {
                self.dirs.insert(entry.path.clone());
            }
        }
        for old in old_dirs {
            if !entries
                .iter()
                .any(|entry| entry.kind == EntryKind::Dir && entry.path == old)
            {
                self.dirs.remove(&old);
                self.expanded.remove(&old);
                self.clear_children(&old);
            }
        }
        self.children.insert(path.to_string(), entries);
    }

    /// Drop the cache for one directory and everything below it, so the next
    /// listing rebuilds it.
    fn clear_children(&mut self, dir: &str) {
        if dir.is_empty() {
            self.children.clear();
            return;
        }
        let prefix = format!("{dir}/");
        self.children
            .retain(|path, _| path != dir && !path.starts_with(&prefix));
    }

    /// Follow a directory rename: cached listings, directory markers and
    /// expansion state move with the entry instead of pointing at a path that
    /// no longer exists.
    fn rename_prefix(&mut self, from: &str, to: &str) {
        fn remap(path: &str, from: &str, to: &str) -> String {
            if path == from {
                return to.to_string();
            }
            match path
                .strip_prefix(from)
                .and_then(|rest| rest.strip_prefix('/'))
            {
                Some(rest) => format!("{to}/{rest}"),
                None => path.to_string(),
            }
        }
        let children = std::mem::take(&mut self.children);
        self.children = children
            .into_iter()
            .map(|(path, mut entries)| {
                for entry in &mut entries {
                    entry.path = remap(&entry.path, from, to);
                }
                (remap(&path, from, to), entries)
            })
            .collect();
        let dirs = std::mem::take(&mut self.dirs);
        self.dirs = dirs
            .into_iter()
            .map(|path| remap(&path, from, to))
            .collect();
        let expanded = std::mem::take(&mut self.expanded);
        self.expanded = expanded
            .into_iter()
            .map(|path| remap(&path, from, to))
            .collect();
        self.selection.remap(from, to);
    }

    fn forget_subtree(&mut self, path: &str) {
        if path.is_empty() {
            self.children.clear();
            self.dirs.clear();
            self.expanded.clear();
            return;
        }
        self.children.retain(|key, _| !is_within(key, path));
        let prefix = format!("{path}/");
        self.dirs
            .retain(|dir| dir != path && !dir.starts_with(&prefix));
        self.expanded
            .retain(|dir| dir != path && !dir.starts_with(&prefix));
        self.selection.forget_subtree(path);
    }
}

/// The last SEARCH result for one workspace. Grouping happens when a result
/// lands, so the panel never regroups hits while painting.
#[derive(Clone, Default)]
struct SearchState {
    /// The mode the stored result belongs to; `None` before the first run.
    mode: Option<SearchMode>,
    /// The query the stored result (or pending edit) belongs to.
    query: String,
    names: Vec<FindHit>,
    content: Vec<ContentFileRow>,
    truncated: bool,
    timed_out: bool,
    error: Option<SharedString>,
    searching: bool,
    /// Whether the stored result answered the current query.
    searched: bool,
    cancelled: bool,
}

impl SearchState {
    /// Start a new query with a clean result set. The panel paints this state
    /// while the worker runs, so carrying over the previous mode's rows made a
    /// new query briefly (or indefinitely after a failed run) show stale
    /// results under the new query.
    fn begin(&mut self, mode: SearchMode, query: String) {
        self.mode = Some(mode);
        self.query = query;
        self.names.clear();
        self.content.clear();
        self.truncated = false;
        self.timed_out = false;
        self.error = None;
        self.searching = true;
        self.searched = false;
        self.cancelled = false;
    }

    /// The search box was edited but Enter has not run this query yet.
    fn edit(&mut self, mode: SearchMode, query: String) {
        self.mode = Some(mode);
        self.query = query;
        self.names.clear();
        self.content.clear();
        self.truncated = false;
        self.timed_out = false;
        self.error = None;
        self.searching = false;
        self.searched = false;
        self.cancelled = false;
    }

    /// The user stopped a running search.
    fn cancel(&mut self) {
        self.searching = false;
        self.searched = false;
        self.cancelled = true;
    }

    fn finish_names(&mut self, hits: Vec<FindHit>, truncated: bool, timed_out: bool) {
        self.names = hits;
        self.content.clear();
        self.truncated = truncated;
        self.timed_out = timed_out;
    }

    fn clear(&mut self) {
        self.mode = None;
        self.query.clear();
        self.names.clear();
        self.content.clear();
        self.truncated = false;
        self.timed_out = false;
        self.error = None;
        self.searching = false;
        self.searched = false;
        self.cancelled = false;
    }

    fn status(&self, mode: SearchMode) -> SharedString {
        if self.query.is_empty() {
            return tr("输入查询开始搜索").into();
        }
        if self.searching {
            return tr("搜索中…").into();
        }
        if self.cancelled {
            return tr("已取消").into();
        }
        if self.mode != Some(mode) {
            return tr("切换模式后重新搜索").into();
        }
        if !self.searched {
            return tr("按 Enter 搜索").into();
        }
        match mode {
            SearchMode::Names => {
                let mut text = tr_args(
                    "{count} 个匹配（按文件名）",
                    &[("count", self.names.len().to_string())],
                );
                if self.truncated {
                    text.push_str(&tr("（已截断）"));
                }
                if self.timed_out {
                    text.push_str(&tr("（超时）"));
                }
                text.into()
            }
            SearchMode::Content => {
                let mut text = tr_args(
                    "{files} 个文件 · {matches} 个匹配",
                    &[
                        ("files", self.content.len().to_string()),
                        ("matches", hit_count(&self.content).to_string()),
                    ],
                );
                if self.truncated {
                    text.push_str(&tr("（已截断）"));
                }
                if self.timed_out {
                    text.push_str(&tr("（超时）"));
                }
                text.into()
            }
        }
    }
}

/// What one search run produced before it is applied to a workspace.
enum SearchOutcome {
    /// File-name hits, truncated, timed out.
    Names(Vec<FindHit>, bool, bool),
    /// Grouped rows, truncated, timed out.
    Content(Vec<ContentFileRow>, bool, bool),
    Failed(String),
}

/// A content search returns at most this many lines; the same cap compiles
/// into the local walk and the remote `grep | head`.
const CONTENT_SEARCH_LIMIT: usize = 200;
const NAME_SEARCH_LIMIT: usize = 80;
/// Manual search stays cancellable; the timeout only bounds a forgotten
/// request so its SSH channel can never live forever.
const REMOTE_NAME_SEARCH_TIMEOUT: Duration = Duration::from_secs(30);
const REMOTE_CONTENT_SEARCH_TIMEOUT: Duration = Duration::from_secs(60);

fn content_search_options(toggles: SearchQueryOptions) -> SearchOptions {
    SearchOptions {
        case_sensitive: toggles.case_sensitive,
        whole_word: toggles.whole_word,
        regex: toggles.regex,
        limit: CONTENT_SEARCH_LIMIT,
        timeout_ms: 3000,
        // VS Code search respects `.gitignore`/`.ignore` and hidden entries by
        // default; VCS metadata and built-in dependency directories still skip.
        use_gitignore: true,
        hidden: true,
        ..SearchOptions::default()
    }
}

fn name_search_options(toggles: SearchQueryOptions) -> SearchOptions {
    SearchOptions {
        case_sensitive: toggles.case_sensitive,
        whole_word: toggles.whole_word,
        regex: toggles.regex,
        limit: NAME_SEARCH_LIMIT,
        timeout_ms: 800,
        use_gitignore: true,
        hidden: true,
        ..SearchOptions::default()
    }
}

#[cfg(test)]
mod search_options_tests {
    use super::{SearchState, content_search_options, name_search_options};
    use crate::search_model::{SearchMode, SearchQueryOptions};

    #[test]
    fn content_search_reads_gitignore_by_default() {
        assert!(content_search_options(SearchQueryOptions::default()).use_gitignore);
        assert!(name_search_options(SearchQueryOptions::default()).use_gitignore);
    }

    #[test]
    fn search_includes_hidden_entries_like_vscode() {
        assert!(content_search_options(SearchQueryOptions::default()).hidden);
        assert!(name_search_options(SearchQueryOptions::default()).hidden);
    }

    #[test]
    fn search_box_toggles_reach_both_search_modes() {
        let toggles = SearchQueryOptions {
            case_sensitive: true,
            whole_word: true,
            regex: true,
        };
        for options in [
            content_search_options(toggles),
            name_search_options(toggles),
        ] {
            assert!(options.case_sensitive);
            assert!(options.whole_word);
            assert!(options.regex);
        }
    }

    #[test]
    fn beginning_a_search_drops_the_previous_result_set() {
        let mut state = SearchState::default();
        state.mode = Some(SearchMode::Names);
        state.query = "old".into();
        state.names.push(cob_fs::FindHit {
            path: "old.txt".into(),
            name: "old.txt".into(),
            kind: cob_fs::EntryKind::File,
            score: 0,
        });
        state.error = Some("old error".into());

        state.begin(SearchMode::Content, "pvuser".into());

        assert_eq!(state.mode, Some(SearchMode::Content));
        assert_eq!(state.query, "pvuser");
        assert!(state.names.is_empty());
        assert!(state.content.is_empty());
        assert!(state.error.is_none());
        assert!(state.searching);
        assert!(!state.searched);
    }

    #[test]
    fn name_result_flags_reach_the_visible_status() {
        let mut state = SearchState::default();
        state.mode = Some(SearchMode::Names);
        state.query = "needle".into();
        state.searched = true;
        state.finish_names(
            vec![cob_fs::FindHit {
                path: "src/needle.rs".into(),
                name: "needle.rs".into(),
                kind: cob_fs::EntryKind::File,
                score: 0,
            }],
            true,
            true,
        );

        let status = state.status(SearchMode::Names).to_string();
        assert!(status.contains('1'));
        assert!(status.contains(&crate::i18n::tr("（已截断）")));
        assert!(status.contains(&crate::i18n::tr("（超时）")));
    }
}

/// One context-menu row. The action runs on the next effect cycle through
/// `window.defer`, so a menu click never drops an entity that is mid-update.
fn menu_action<F>(label: impl Into<SharedString>, enabled: bool, action: F) -> PopupMenuItem
where
    F: Fn(&mut Window, &mut App) + Clone + 'static,
{
    PopupMenuItem::new(label)
        .disabled(!enabled)
        .on_click(move |_, window, cx| action(window, cx))
}

/// The workspace-area actions shared by the sidebar header `+` dropdown and
/// the blank-area right-click menu: new workspace, new group and SSH.
fn workspace_area_menu(menu: PopupMenu, weak: WeakEntity<DeckApp>) -> PopupMenu {
    let new_workspace = weak.clone();
    let new_group = weak.clone();
    let local_window = weak.clone();
    let ssh = weak;
    menu.item(menu_action(
        tr("新建工作区…"),
        true,
        move |window, cx| {
            let weak = new_workspace.clone();
            window.defer(cx, move |window, cx| {
                let _ = weak.update(cx, |this, cx| this.open_add_workspace(window, cx));
            });
        },
    ))
    .item(menu_action(
        tr("新建分组…"),
        true,
        move |window, cx| {
            let weak = new_group.clone();
            window.defer(cx, move |window, cx| {
                let _ = weak.update(cx, |this, cx| this.begin_new_group(None, window, cx));
            });
        },
    ))
    .item(menu_action(
        tr("打开本地窗口"),
        true,
        move |window, cx| {
            let weak = local_window.clone();
            window.defer(cx, move |window, cx| {
                let _ = weak.update(cx, |this, cx| this.open_local_window(window, cx));
            });
        },
    ))
    .item(PopupMenuItem::separator())
    .item(menu_action(tr("连接 SSH…"), true, move |window, cx| {
        let weak = ssh.clone();
        window.defer(cx, move |window, cx| {
            let _ = weak.update(cx, |this, cx| this.open_ssh_form(window, cx));
        });
    }))
}

fn search_status(space: &Space, mode: SearchMode) -> SharedString {
    space.search.status(mode)
}

/// First free destination for a copy of `source` into `dir`: the original
/// name when it is free, otherwise `name copy`, `name copy 2`, … A cut never
/// uses this; it must fail instead of replacing a different file.
async fn unique_copy_destination(
    backend: &Backend,
    dir: &str,
    source: &str,
) -> Result<String, FsError> {
    let name = base_name(source);
    for attempt in 0..50 {
        let candidate = if attempt == 0 {
            join_rel(dir, name)
        } else {
            join_rel(dir, &copy_name(name, attempt - 1))
        };
        match backend.exists(&candidate).resolve().await {
            Ok(false) => return Ok(candidate),
            Ok(true) => continue,
            Err(error) => return Err(error),
        }
    }
    Err(FsError::Exists(join_rel(dir, name)))
}

/// A restored remote editor or diff waiting for the workspace's SFTP backend
/// (and, for editors, its asynchronous file read). The full [`PaneRecord`] is
/// kept so a layout write while the pane is still pending cannot drop its kind
/// or path and turn the tab into a terminal on the next restore.
enum PendingRemotePane {
    Editor(PaneRecord),
    Diff(PaneRecord),
    Comparison(PaneRecord),
}

impl PendingRemotePane {
    fn record(&self) -> &PaneRecord {
        match self {
            Self::Editor(record) | Self::Diff(record) | Self::Comparison(record) => record,
        }
    }

    fn icon(&self) -> IconName {
        match self {
            Self::Editor(_) => IconName::FileText,
            Self::Diff(_) | Self::Comparison(_) => IconName::GitBranch,
        }
    }
}

/// Subscribe the per-workspace SEARCH input. Enter runs the search; typing
/// only edits that workspace's query.
fn subscribe_search_input(
    input: &Entity<InputState>,
    window: &mut Window,
    cx: &mut Context<DeckApp>,
) -> Subscription {
    cx.subscribe_in(
        input,
        window,
        |this, _input, event: &InputEvent, _window, cx| match event {
            InputEvent::Change => this.search_input_changed(cx),
            InputEvent::PressEnter { .. } => this.run_search(cx),
            _ => {}
        },
    )
}

fn new_search_input(
    window: &mut Window,
    cx: &mut Context<DeckApp>,
) -> (Entity<InputState>, Subscription) {
    let input = cx.new(|cx| InputState::new(window, cx).placeholder(tr("搜索文件名…")));
    let sub = subscribe_search_input(&input, window, cx);
    (input, sub)
}

#[derive(Clone)]
enum RemotePaneBackend {
    /// Backend resolution is still in flight; the pane waits on its
    /// connecting placeholder until the workspace backend is known.
    Pending,
    /// SFTP fallback: open a plain SSH shell on the shared control.
    Sftp,
    /// Server authority: create/attach projected sessions on this shared
    /// handshaken client.
    Server(Arc<Client>),
}

/// Everything a remote terminal needs to choose and drive its transport.
#[derive(Clone)]
struct RemotePaneContext {
    config: SshConfig,
    control: SshControl,
    home: String,
    backend: RemotePaneBackend,
    workspace_id: String,
    registry: ServerSessionRegistry,
}

impl RemotePaneContext {
    fn scope(&self, pane_id: &str) -> ServerSessionScope {
        ServerSessionScope {
            registry: self.registry.clone(),
            key: ServerSessionKey {
                workspace_id: self.workspace_id.clone(),
                pane_id: pane_id.to_string(),
            },
        }
    }
}

struct Space {
    /// Workspace root. A remote root is kept as a string in
    /// [`Self::remote_root`]; this path is then display-only and must never be
    /// handed to a local filesystem or Git call.
    root: PathBuf,
    remote_root: Option<String>,
    /// `None` while a remote workspace's SFTP handle is still resolving.
    backend: Option<Backend>,
    /// An SFTP connect is in flight; a second activation must not open one.
    backend_connecting: bool,
    /// A failed backend attempt chose the SFTP plan; pending panes may use
    /// the existing plain SSH shell fallback instead of waiting forever.
    remote_shell_fallback: bool,
    /// Last failure of a server-selected backend plan, shown on pending panes.
    remote_backend_error: Option<String>,
    layout: Layout,
    panes: HashMap<String, PaneItem>,
    /// The single, replaceable file preview tab for this workspace.
    /// Runtime-only: unpinned preview tabs are not written to `layouts.json`.
    preview_file_tab_id: Option<String>,
    /// The single, replaceable diff/comparison preview tab for this workspace.
    /// Runtime-only: unpinned preview tabs are not written to `layouts.json`.
    preview_diff_tab_id: Option<String>,
    /// Invalidates an earlier async file read when the user opens another file
    /// before it finishes.
    preview_open_generation: u64,
    /// Editor and diff panes waiting for the workspace's SFTP backend before
    /// their remote content can be read.
    pending_remote_panes: HashMap<String, PendingRemotePane>,
    /// Restored remote terminal records stay dormant until the user activates
    /// that pane. This avoids opening every saved shell after a reconnect.
    deferred_remote_terminals: HashMap<String, PaneRecord>,
    files: FileTree,
    git: GitInfo,
    search: SearchState,
    /// Per-workspace SEARCH query box so switching workspaces keeps each
    /// workspace's own query, mode, toggles and result set.
    search_input: Entity<InputState>,
    _search_sub: Subscription,
    search_mode: SearchMode,
    search_options: SearchQueryOptions,
    /// Inverse of the file mutations made in this workspace, newest last.
    undo: Vec<FileUndo>,
    /// A commit is in flight; the GIT panel disables its buttons.
    git_committing: bool,
    /// The last commit failure, kept until the next successful commit.
    git_message_error: Option<SharedString>,
}

impl Space {
    fn new_local(
        window: &mut Window,
        cx: &mut Context<DeckApp>,
        _id: String,
        root: PathBuf,
    ) -> Option<Self> {
        let backend = Backend::local(&root).ok()?;
        let (search_input, search_sub) = new_search_input(window, cx);
        let root_label: SharedString = root
            .file_name()
            .and_then(|name| name.to_str())
            .unwrap_or("workspace")
            .to_string()
            .into();
        let workspace_root = root.to_string_lossy().into_owned();

        let files = FileTree::new(cx, root_label, workspace_root, false);

        Some(Self {
            root,
            remote_root: None,
            backend: Some(backend),
            backend_connecting: false,
            remote_shell_fallback: false,
            remote_backend_error: None,
            layout: Layout::new(),
            panes: HashMap::new(),
            preview_file_tab_id: None,
            preview_diff_tab_id: None,
            preview_open_generation: 0,
            pending_remote_panes: HashMap::new(),
            deferred_remote_terminals: HashMap::new(),
            files,
            git: GitInfo::default(),
            search: SearchState::default(),
            search_input,
            _search_sub: search_sub,
            search_mode: SearchMode::default(),
            search_options: SearchQueryOptions::default(),
            undo: Vec::new(),
            git_committing: false,
            git_message_error: None,
        })
    }

    /// A remote workspace starts without a file backend; the window resolves
    /// one SFTP handle and installs it, then loads the root listing.
    fn new_remote(
        window: &mut Window,
        cx: &mut Context<DeckApp>,
        _id: String,
        root: String,
    ) -> Self {
        let root_label: SharedString = root
            .trim_end_matches('/')
            .rsplit('/')
            .next()
            .filter(|name| !name.is_empty())
            .unwrap_or("workspace")
            .to_string()
            .into();
        let files = FileTree::new(cx, root_label, root.clone(), true);
        let (search_input, search_sub) = new_search_input(window, cx);
        Self {
            root: PathBuf::from(&root),
            remote_root: Some(root),
            backend: None,
            backend_connecting: false,
            remote_shell_fallback: false,
            remote_backend_error: None,
            layout: Layout::new(),
            panes: HashMap::new(),
            preview_file_tab_id: None,
            preview_diff_tab_id: None,
            preview_open_generation: 0,
            pending_remote_panes: HashMap::new(),
            deferred_remote_terminals: HashMap::new(),
            files,
            git: GitInfo::default(),
            search: SearchState::default(),
            search_input,
            _search_sub: search_sub,
            search_mode: SearchMode::default(),
            search_options: SearchQueryOptions::default(),
            undo: Vec::new(),
            git_committing: false,
            git_message_error: None,
        }
    }

    fn is_remote(&self) -> bool {
        self.remote_root.is_some()
    }

    fn root_display(&self) -> String {
        self.remote_root
            .clone()
            .unwrap_or_else(|| self.root.display().to_string())
    }

    fn backend(&self) -> Option<&Backend> {
        self.backend.as_ref()
    }

    fn active_tab(&self) -> Option<&TabLayout> {
        self.layout.active()
    }

    fn active_pane_id(&self) -> Option<&str> {
        self.active_tab()?.active_pane.as_deref()
    }

    fn active_pane(&self) -> Option<&PaneItem> {
        self.active_pane_id().and_then(|id| self.panes.get(id))
    }

    fn pane_in_tab(&self, tab: &TabLayout) -> Option<&PaneItem> {
        tab.active_pane.as_deref().and_then(|id| self.panes.get(id))
    }

    fn preview_tab_id(&self, kind: PreviewKind) -> Option<&str> {
        match kind {
            PreviewKind::File => self.preview_file_tab_id.as_deref(),
            PreviewKind::Diff => self.preview_diff_tab_id.as_deref(),
        }
    }

    fn set_preview_tab_id(&mut self, kind: PreviewKind, tab_id: Option<String>) {
        match kind {
            PreviewKind::File => self.preview_file_tab_id = tab_id,
            PreviewKind::Diff => self.preview_diff_tab_id = tab_id,
        }
    }

    fn clear_preview_tab(&mut self, tab_id: &str) {
        if self.preview_file_tab_id.as_deref() == Some(tab_id) {
            self.preview_file_tab_id = None;
        }
        if self.preview_diff_tab_id.as_deref() == Some(tab_id) {
            self.preview_diff_tab_id = None;
        }
    }

    fn is_preview_tab(&self, tab_id: &str) -> bool {
        self.preview_file_tab_id.as_deref() == Some(tab_id)
            || self.preview_diff_tab_id.as_deref() == Some(tab_id)
    }

    fn reusable_preview_tab_id(&self, kind: PreviewKind, cx: &App) -> Option<String> {
        let expected = kind.pane_tag();
        reusable_preview_tab_id(self.preview_tab_id(kind), &self.layout, |pane_id| {
            self.panes
                .get(pane_id)
                .is_some_and(|pane| pane.kind_tag() == expected && !pane.is_dirty(cx))
        })
        .map(str::to_string)
    }

    /// Keep the preview tab in place, but replace its one pane.
    fn replace_preview_file_pane(&mut self, tab_id: &str, pane_id: &str, title: &str) -> bool {
        let old_pane_id = {
            let Some(tab) = self.layout.tab(tab_id) else {
                return false;
            };
            let leaves = tab.leaves();
            if leaves.len() != 1 {
                return false;
            }
            leaves[0].to_string()
        };
        if old_pane_id == pane_id || !self.panes.contains_key(&old_pane_id) {
            return false;
        }
        self.panes.remove(&old_pane_id);
        let Some(tab) = self.layout.tab_mut(tab_id) else {
            return false;
        };
        tab.title = title.to_string();
        tab.root = Some(PaneNode::leaf(pane_id.to_string()));
        tab.active_pane = Some(pane_id.to_string());
        tab.zoomed_pane = None;
        self.layout.activate_tab(tab_id)
    }

    /// New tabs join their own kind before later groups. For example,
    /// `[terminal, editor]` plus another terminal becomes
    /// `[terminal, terminal, editor]`.
    fn insert_tab_after_same_kind(&mut self, tab: TabLayout, kind: PaneKindTag) -> bool {
        let insertion_index = insertion_after_last(
            self.layout
                .tabs
                .iter()
                .map(|tab| self.pane_in_tab(tab).map(PaneItem::kind_tag)),
            &Some(kind),
        )
        .unwrap_or(self.layout.tabs.len());
        self.layout.insert_tab(tab, insertion_index)
    }
}

fn reusable_preview_tab_id<'a>(
    preview_tab_id: Option<&'a str>,
    layout: &'a Layout,
    is_reusable_pane: impl FnOnce(&str) -> bool,
) -> Option<&'a str> {
    let tab_id = preview_tab_id?;
    let tab = layout.tab(tab_id)?;
    let leaves = tab.leaves();
    (leaves.len() == 1 && is_reusable_pane(leaves[0])).then_some(tab_id)
}

fn insertion_after_last<T: PartialEq>(
    items: impl IntoIterator<Item = T>,
    target: &T,
) -> Option<usize> {
    items
        .into_iter()
        .enumerate()
        .fold(None, |last, (index, item)| {
            if item == *target {
                Some(index + 1)
            } else {
                last
            }
        })
}

/// A host menu action that must be confirmed before it runs.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum HostAction {
    Disconnect,
    CloseAll,
    PopOut,
}

/// What a text prompt will do with the typed value.
#[derive(Clone, Debug, PartialEq, Eq)]
enum PromptKind {
    NewTab,
    NewFile { ws: String, dir: String },
    NewDir { ws: String, dir: String },
    RenameFile { ws: String, from: String },
    RenameTab { tab_id: String },
    RenamePane { pane_id: String },
    RenameWorkspace { id: String },
    NewGroup { member: Option<String> },
    RenameGroup { id: String },
}

/// One open text prompt (new name, destination, group name, …). The input is
/// a gpui-kit `InputState`; the shell validates and runs the action.
struct PromptState {
    title: SharedString,
    kind: PromptKind,
    input: Entity<InputState>,
    error: Option<SharedString>,
}

/// One SSH form. The fields are gpui-kit inputs; the window owns them while
/// the overlay is open.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SshAuthChoice {
    Password,
    Key,
    OneKey,
}

/// One entry in the SSH form's KIT select. The stored value is the stable
/// OneKey id, while the title is the label and user shown to the operator.
#[derive(Clone)]
struct SshOneKeyOption {
    id: String,
    title: SharedString,
}

impl SshOneKeyOption {
    fn from_saved(key: cob_connections::SavedOneKey) -> Self {
        let title = SharedString::from(format!("{} ({})", key.label, key.user));
        Self { id: key.id, title }
    }
}

impl gpui_kit::component::searchable_list::SearchableListItem for SshOneKeyOption {
    type Value = String;

    fn title(&self) -> SharedString {
        self.title.clone()
    }

    fn value(&self) -> &Self::Value {
        &self.id
    }
}

type SshOneKeySelect = SelectState<SearchableVec<SshOneKeyOption>>;

fn sorted_ssh_one_keys() -> Vec<SshOneKeyOption> {
    let mut one_keys = crate::connections::one_keys();
    one_keys.sort_by(|left, right| {
        right
            .updated_at
            .cmp(&left.updated_at)
            .then_with(|| left.label.to_lowercase().cmp(&right.label.to_lowercase()))
    });
    one_keys
        .into_iter()
        .map(SshOneKeyOption::from_saved)
        .collect()
}

fn one_key_select_index(
    options: &[SshOneKeyOption],
    one_key_id: Option<&str>,
) -> Option<IndexPath> {
    one_key_id.and_then(|id| {
        options
            .iter()
            .position(|option| option.id == id)
            .map(IndexPath::new)
    })
}

fn saved_login_password(auth: &SavedLoginAuth) -> Option<&str> {
    match auth {
        SavedLoginAuth::Password(password) | SavedLoginAuth::OneKey { password, .. } => {
            Some(password)
        }
        SavedLoginAuth::Key { .. } => None,
    }
}

struct SshForm {
    saved_sessions: Vec<cob_connections::SavedSession>,
    host: Entity<InputState>,
    port: Entity<InputState>,
    user: Entity<InputState>,
    password: Entity<InputState>,
    password_toggle: Entity<PasswordToggle>,
    auth: SshAuthChoice,
    key_path: Entity<InputState>,
    passphrase: Entity<InputState>,
    passphrase_toggle: Entity<PasswordToggle>,
    one_key_options: Vec<SshOneKeyOption>,
    one_key_select: Entity<SshOneKeySelect>,
    _one_key_sub: Subscription,
    one_key_id: Option<String>,
    save_as_one_key: bool,
    one_key_label: Entity<InputState>,
    trust_new: bool,
    connecting: bool,
    /// Host id of the in-flight connection attempt, for scoped cancellation.
    connecting_host: Option<String>,
    error: Option<SharedString>,
}

impl SshForm {
    fn set_one_key_selection(
        &mut self,
        one_key_id: Option<String>,
        window: &mut Window,
        cx: &mut Context<DeckApp>,
    ) {
        let selected_index = one_key_select_index(&self.one_key_options, one_key_id.as_deref());
        self.one_key_id = one_key_id;
        self.one_key_select.update(cx, |state, cx| {
            state.set_selected_index(selected_index, window, cx);
        });
    }

    /// Mirror the selected OneKey's decrypted account into the ordinary
    /// username/password inputs. Switching back to password auth then keeps
    /// the saved credential visible instead of presenting an empty field.
    fn fill_one_key_credentials(
        &mut self,
        one_key_id: &str,
        window: &mut Window,
        cx: &mut Context<DeckApp>,
    ) -> Result<(), String> {
        let Some((user, password)) = crate::connections::one_key_login(one_key_id)? else {
            return Err(tr("所选 OneKey 已不存在或没有可用的密码"));
        };
        self.user
            .update(cx, |state, cx| state.set_value(user, window, cx));
        self.password
            .update(cx, |state, cx| state.set_value(password, window, cx));
        Ok(())
    }
}

#[cfg(test)]
mod ssh_one_key_select_tests {
    use super::{SavedLoginAuth, SshOneKeyOption, one_key_select_index, saved_login_password};
    use gpui_kit::component::IndexPath;
    use gpui_kit::component::searchable_list::SearchableListItem as _;

    fn option(id: &str, title: &str) -> SshOneKeyOption {
        SshOneKeyOption {
            id: id.to_string(),
            title: title.into(),
        }
    }

    #[test]
    fn saved_one_keys_use_the_id_as_value_and_show_label_and_user() {
        let option = SshOneKeyOption::from_saved(cob_connections::SavedOneKey {
            id: "k7".to_string(),
            label: "Production".to_string(),
            user: "deploy".to_string(),
            secret: None,
            updated_at: 0,
        });

        assert_eq!(option.value().as_str(), "k7");
        assert_eq!(option.title().to_string(), "Production (deploy)");
    }

    #[test]
    fn saved_one_key_selection_only_matches_an_existing_option() {
        let options = vec![
            option("k2", "Staging (release)"),
            option("k1", "Production (deploy)"),
        ];

        assert_eq!(
            one_key_select_index(&options, Some("k2")),
            Some(IndexPath::new(0))
        );
        assert_eq!(
            one_key_select_index(&options, Some("k1")),
            Some(IndexPath::new(1))
        );
        assert_eq!(one_key_select_index(&options, Some("missing")), None);
        assert_eq!(one_key_select_index(&options, None), None);
    }

    #[test]
    fn one_key_sessions_mirror_their_password_into_the_password_input() {
        let auth = SavedLoginAuth::OneKey {
            user: "deploy".into(),
            password: "hunter2".into(),
        };

        assert_eq!(saved_login_password(&auth), Some("hunter2"));
    }
}

/// VS Code-style path suggestions for the add-workspace dialog. Unlike the
/// workspace-scoped backend, this lists any absolute directory on the host
/// through the window's control connection, so it can start at `~` and walk
/// outside the active workspace.
#[derive(Default)]
struct RemotePicker {
    /// The input text the current suggestions belong to.
    query: String,
    dirs: Vec<cob_remote::RemoteDirEntry>,
    loading: bool,
    error: Option<SharedString>,
    /// Bumped per query; a late SFTP reply for an older query is dropped.
    generation: u64,
}

/// A remote window being restored at startup. While this is present the
/// window paints a full-screen restoring overlay instead of its local tabs;
/// success replaces it with the real remote window, failure falls back to the
/// local shell with the SSH form prefilled.
#[derive(Clone)]
struct StartupRemote {
    user: String,
    host: String,
    port: u16,
    /// The other hosts the saved window had. Restored as the window's rows
    /// once multi-host reconnects them; a single-host file leaves this empty.
    hosts: Vec<HostRef>,
}

/// One SSH host in a remote window. The id is `user@host:port`; it survives a
/// disconnect, so an offline row keeps its identity and its saved workspaces.
#[derive(Clone, Debug, PartialEq, Eq)]
struct HostIdentity {
    user: String,
    host: String,
    port: u16,
}

impl HostIdentity {
    fn new(user: impl Into<String>, host: impl Into<String>, port: u16) -> Self {
        Self {
            user: user.into(),
            host: host.into(),
            port,
        }
    }

    fn from_remote(remote: &RemoteWindow) -> Self {
        Self::new(remote.user.clone(), remote.host.clone(), remote.port)
    }

    fn from_ref(reference: &HostRef) -> Self {
        Self::new(
            reference.user.clone(),
            reference.host.clone(),
            reference.port,
        )
    }

    fn id(&self) -> String {
        format!("{}@{}:{}", self.user, self.host, self.port)
    }

    fn label(&self) -> String {
        if self.port == 22 {
            format!("{}@{}", self.user, self.host)
        } else {
            format!("{}@{}:{}", self.user, self.host, self.port)
        }
    }

    fn host_ref(&self) -> HostRef {
        HostRef {
            user: self.user.clone(),
            host: self.host.clone(),
            port: self.port,
        }
    }
}

/// Connection lifecycle of one host in a remote window.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum HostConnection {
    Connected,
    /// At least one pooled transport still works, but another link is dead or
    /// unhealthy.
    Degraded,
    Disconnected,
    Connecting,
}

impl HostConnection {
    fn is_connected(self) -> bool {
        matches!(self, Self::Connected | Self::Degraded)
    }
}

fn host_connection_from_state(state: ConnectionState) -> HostConnection {
    match state {
        ConnectionState::Healthy => HostConnection::Connected,
        ConnectionState::Degraded => HostConnection::Degraded,
        ConnectionState::Down => HostConnection::Disconnected,
    }
}

/// Whether a host row lists workspace children and can be collapsed. A host
/// that never connected in this window is only a reconnect entry.
fn host_sidebar_collapsible(connection: HostConnection, ever_connected: bool) -> bool {
    ever_connected || connection.is_connected()
}

/// Whether the workspace rows beneath one host are painted. Collapsing a host
/// hides every workspace and group row under it without touching the host or
/// its sessions.
fn host_children_visible(
    connection: HostConnection,
    ever_connected: bool,
    collapsed: bool,
) -> bool {
    host_sidebar_collapsible(connection, ever_connected) && !collapsed
}

/// Recent workspace history lives beside `workspaces.json` in the state
/// directory of the active host, so the local window and each remote host keep
/// their own list without a separate preference.
fn recent_workspaces_path(workspaces_path: &Path) -> PathBuf {
    workspaces_path.with_file_name("recents.json")
}

/// The text a recent entry puts into the add-workspace input. `None` means
/// the entry carries no usable path.
fn recent_entry_input(entry: &RecentEntry) -> Option<String> {
    match entry {
        RecentEntry::Local { root } => {
            (!root.as_os_str().is_empty()).then(|| root.to_string_lossy().into_owned())
        }
        RecentEntry::Ssh { path, .. } => (!path.is_empty()).then(|| path.clone()),
    }
}

/// Whether an entry belongs to the active host's scope: local entries only in
/// a local window, SSH entries only on the host they were recorded for.
fn recent_entry_matches_scope(
    entry: &RecentEntry,
    is_remote: bool,
    host: Option<&HostIdentity>,
) -> bool {
    if !is_remote {
        return matches!(entry, RecentEntry::Local { .. });
    }
    let Some(host) = host else {
        return false;
    };
    matches!(
        entry,
        RecentEntry::Ssh {
            user,
            host: entry_host,
            port,
            ..
        } if user == &host.user
            && entry_host.eq_ignore_ascii_case(&host.host)
            && *port == host.port
    )
}

fn load_recent_store(path: &Path) -> RecentStore {
    let loaded = RecentStore::load(path);
    for warning in &loaded.warnings {
        log::warn!("1.0 recent workspaces: {}", warning.message);
    }
    loaded.store
}

/// Load the history file for one scope. A state directory that has never
/// written one is seeded with the workspaces that are already open; an
/// existing file is authoritative even when it lists nothing, so deleting
/// every entry sticks across dialogs.
fn load_recent_workspaces_for_scope(
    path: &Path,
    workspaces: &[Workspace],
    is_remote: bool,
    host: Option<&HostIdentity>,
) -> RecentStore {
    let file_existed = match std::fs::metadata(path) {
        Ok(_) => true,
        Err(error) => error.kind() != std::io::ErrorKind::NotFound,
    };
    let mut store = load_recent_store(path);
    if !file_existed {
        // `record_*` inserts at the front, so walk backwards to keep the
        // sidebar's order.
        for workspace in workspaces.iter().rev() {
            if is_remote {
                if let (Some(host), Some(root)) = (host, workspace.remote_root()) {
                    store.record_ssh(&host.user, &host.host, host.port, root, None);
                }
            } else if let Some(root) = workspace.local_root() {
                store.record_local(root.to_path_buf());
            }
        }
        if !store.is_empty() {
            if let Err(error) = store.save(path) {
                log::warn!("1.0 recent workspaces: save failed: {error}");
            }
        }
    }
    store
}

#[cfg(test)]
mod recent_workspace_tests {
    use std::path::{Path, PathBuf};

    use cob_connections::{RecentEntry, RecentStore};
    use cob_workspace::WorkspaceSet;

    use super::{
        HostIdentity, load_recent_workspaces_for_scope, recent_entry_input,
        recent_entry_matches_scope, recent_workspaces_path,
    };

    #[test]
    fn recent_history_lives_beside_workspaces_json() {
        assert_eq!(
            recent_workspaces_path(Path::new("/state/workspaces.json")),
            PathBuf::from("/state/recents.json")
        );
        assert_eq!(
            recent_workspaces_path(Path::new("/state/remote/u@h-22/workspaces.json")),
            PathBuf::from("/state/remote/u@h-22/recents.json")
        );
    }

    #[test]
    fn recent_entries_match_only_their_own_scope() {
        let local = RecentEntry::Local {
            root: PathBuf::from("/work/app"),
        };
        let remote = RecentEntry::Ssh {
            user: "alice".into(),
            host: "Example.COM".into(),
            port: 2222,
            path: "/srv/app".into(),
            ip: None,
        };
        let host = HostIdentity::new("alice", "example.com", 2222);

        assert!(recent_entry_matches_scope(&local, false, None));
        assert!(!recent_entry_matches_scope(&local, true, Some(&host)));
        assert!(!recent_entry_matches_scope(&remote, false, None));
        assert!(recent_entry_matches_scope(&remote, true, Some(&host)));
        assert!(!recent_entry_matches_scope(&remote, true, None));
        assert!(!recent_entry_matches_scope(
            &remote,
            true,
            Some(&HostIdentity::new("alice", "example.com", 22))
        ));
        assert!(!recent_entry_matches_scope(
            &remote,
            true,
            Some(&HostIdentity::new("bob", "example.com", 2222))
        ));

        assert_eq!(recent_entry_input(&local).as_deref(), Some("/work/app"));
        assert_eq!(recent_entry_input(&remote).as_deref(), Some("/srv/app"));
        let empty_remote = RecentEntry::Ssh {
            user: "alice".into(),
            host: "example.com".into(),
            port: 22,
            path: String::new(),
            ip: None,
        };
        assert_eq!(recent_entry_input(&empty_remote), None);
    }

    #[test]
    fn missing_history_seeds_from_open_workspaces_and_is_never_reseeded() {
        let dir = tempfile::tempdir().unwrap();
        let first_dir = dir.path().join("alpha");
        let second_dir = dir.path().join("beta");
        std::fs::create_dir_all(&first_dir).unwrap();
        std::fs::create_dir_all(&second_dir).unwrap();

        let mut set = WorkspaceSet::default();
        let first = set.add_local(first_dir).unwrap();
        let second = set.add_local(second_dir).unwrap();

        let path = dir.path().join("recents.json");
        let seeded = load_recent_workspaces_for_scope(&path, set.workspaces(), false, None);
        assert_eq!(seeded.entries().len(), 2);
        // The store lists newest first; seeding keeps the sidebar's order.
        assert_eq!(seeded.entries()[0].local_root(), first.local_root());
        assert_eq!(seeded.entries()[1].local_root(), second.local_root());
        assert!(path.exists());

        RecentStore::default().save(&path).unwrap();
        let reloaded = load_recent_workspaces_for_scope(&path, set.workspaces(), false, None);
        assert!(reloaded.is_empty());
    }

    #[test]
    fn missing_remote_history_seeds_remote_workspaces_for_the_host() {
        let dir = tempfile::tempdir().unwrap();
        let mut set = WorkspaceSet::default();
        set.add_remote("/srv/app").unwrap();
        let host = HostIdentity::new("alice", "example.com", 22);
        let path = dir.path().join("recents.json");

        let seeded = load_recent_workspaces_for_scope(&path, set.workspaces(), true, Some(&host));
        assert_eq!(seeded.entries().len(), 1);
        assert_eq!(seeded.entries()[0].display(), "alice@example.com:/srv/app");

        // The shared loader keeps every entry; the dialog filters by scope.
        let local_scope: Vec<_> = seeded
            .entries()
            .iter()
            .filter(|entry| recent_entry_matches_scope(entry, false, None))
            .collect();
        assert!(local_scope.is_empty());
    }
}

/// Everything a window remembers for one host that is not the active host.
/// The active host's copies live in the flat `DeckApp` fields, exactly as in a
/// single-host window; switching takes this struct out and installs the next
/// host's, so every existing code path keeps reading `self.workspaces`,
/// `self.spaces`, `self.remote`, … unchanged.
struct HostState {
    /// `None` while the host is disconnected: its panes and control channel
    /// are dropped, while workspaces and layouts stay in memory and on disk.
    remote: Option<RemoteWindow>,
    workspaces: WorkspaceSet,
    active_ws: String,
    spaces: HashMap<String, Space>,
    layouts: LayoutStore,
    workspaces_path: PathBuf,
    layouts_path: PathBuf,
    workspaces_baseline: WorkspaceSet,
    hidden_workspaces: HashSet<String>,
    /// Combined default-view order after a manual drag in the host-wide
    /// session list. Runtime-only, but follows the host across host switches.
    session_manual_order: Vec<SessionKey>,
    removed_layouts: Vec<String>,
    /// A connection that opened this host but has not filled its first pane.
    pending_session: Option<SshSession>,
    /// Runtime-only server-session resume records for this host's panes.
    server_sessions: ServerSessionRegistry,
}

impl HostState {
    /// Load a host that is not connected yet from its own state subtree.
    fn load(identity: &HostIdentity) -> Self {
        let workspaces_path =
            prefs::remote_workspaces_path(&identity.user, &identity.host, identity.port);
        let layouts_path =
            prefs::remote_layouts_path(&identity.user, &identity.host, identity.port);
        let mut workspaces = WorkspaceSet::load_remote(&workspaces_path).unwrap_or_default();
        workspaces.validate_active();
        let active_ws = workspaces.active_id().unwrap_or_default().to_string();
        let layouts = LayoutStore::load(&layouts_path);
        Self {
            remote: None,
            workspaces_baseline: workspaces.clone(),
            workspaces,
            active_ws,
            spaces: HashMap::new(),
            layouts,
            workspaces_path,
            layouts_path,
            hidden_workspaces: HashSet::new(),
            session_manual_order: Vec::new(),
            removed_layouts: Vec::new(),
            pending_session: None,
            server_sessions: ServerSessionRegistry::new(),
        }
    }

    /// Move the active host's state out of the shell. The active workspace's
    /// live `Space` is already in `spaces`; nothing has to be stashed.
    fn take_active(app: &mut DeckApp) -> Self {
        Self {
            remote: app.remote.take(),
            workspaces: std::mem::take(&mut app.workspaces),
            active_ws: std::mem::take(&mut app.active_ws),
            spaces: std::mem::take(&mut app.spaces),
            layouts: std::mem::take(&mut app.layouts),
            workspaces_path: std::mem::take(&mut app.workspaces_path),
            layouts_path: std::mem::take(&mut app.layouts_path),
            workspaces_baseline: std::mem::take(&mut app.workspaces_baseline),
            hidden_workspaces: std::mem::take(&mut app.hidden_workspaces),
            session_manual_order: std::mem::take(&mut app.session_manual_order),
            removed_layouts: std::mem::take(&mut app.removed_layouts),
            pending_session: app.pending_session.take(),
            server_sessions: std::mem::take(&mut app.server_sessions),
        }
    }

    /// Put this host's state back into the flat fields. The caller activates
    /// its workspace, which opens the SFTP backend and consumes any pending
    /// session.
    fn install(self, app: &mut DeckApp) {
        app.remote = self.remote;
        app.workspaces = self.workspaces;
        app.active_ws = self.active_ws;
        app.spaces = self.spaces;
        app.layouts = self.layouts;
        app.workspaces_path = self.workspaces_path;
        app.layouts_path = self.layouts_path;
        app.workspaces_baseline = self.workspaces_baseline;
        app.hidden_workspaces = self.hidden_workspaces;
        app.session_manual_order = self.session_manual_order;
        app.removed_layouts = self.removed_layouts;
        app.pending_session = self.pending_session;
        app.server_sessions = self.server_sessions;
    }

    /// Drop every live pane and the control channel, keeping the saved
    /// workspaces and layouts. Background work in flight is discarded by the
    /// host generation check.
    fn kill_sessions(&mut self) {
        self.spaces.clear();
        self.pending_session = None;
        self.remote = None;
    }
}

impl DeckApp {
    /// Snapshot every live terminal pane's latest server resume state into
    /// the runtime registry before spaces are rebuilt or dropped.
    fn capture_server_session_states(&mut self, cx: &mut Context<Self>) {
        let terminals: Vec<Entity<TerminalPane>> = self
            .spaces
            .values()
            .chain(
                self.hosts
                    .values()
                    .flat_map(|slot| slot.state.spaces.values()),
            )
            .flat_map(|space| space.panes.values())
            .filter_map(PaneItem::terminal)
            .cloned()
            .collect();
        for terminal in terminals {
            terminal.update(cx, |pane, _| pane.capture_server_session_state());
        }
    }

    /// Stop every local and remote pane owned by this window.
    ///
    /// Closing a native window must not depend on GPUI releasing the root view
    /// and all child entities before Rust destructors can send the PTY kill.
    /// The process can otherwise remain alive without a window and keep every
    /// Codex/OpenConsole tree running.
    fn kill_all_sessions(&mut self, cx: &mut Context<Self>) {
        // The active workspace was in use until the window closed, so its idle
        // retention clock starts now; closed/background workspaces keep theirs.
        let active_ws = self.active_ws.clone();
        if !active_ws.is_empty() && self.workspaces.touch_opened(&active_ws, unix_now_secs()) {
            self.save_workspaces();
        }
        // Every close and quit path passes here; a debounced workspace switch
        // must still reach `workspaces.json`.
        if self.workspace_save_pending {
            self.save_workspaces();
        }
        // Persist server session identities before handles drop and sessions
        // detach, so a normal window close stays re-attachable after restart.
        self.persist_layouts(cx);
        self.cancel_search();
        self.stop_server_events();
        let terminals: Vec<Entity<TerminalPane>> = self
            .spaces
            .values()
            .chain(
                self.hosts
                    .values()
                    .flat_map(|slot| slot.state.spaces.values()),
            )
            .flat_map(|space| space.panes.values())
            .filter_map(PaneItem::terminal)
            .cloned()
            .collect();
        for terminal in terminals {
            terminal.update(cx, |terminal, cx| terminal.kill(cx));
        }

        self.spaces.clear();
        self.pending_session = None;
        self.remote = None;
        for slot in self.hosts.values_mut() {
            slot.state.kill_sessions();
        }
    }
}

/// A host in the window's registry while another host is active.
struct HostSlot {
    identity: HostIdentity,
    connection: HostConnection,
    /// Last connection failure, shown in the row's tooltip until a retry.
    error: Option<String>,
    /// Whether this window ever had live panes for the host. A never-connected
    /// row shows no workspace children.
    ever_connected: bool,
    state: HostState,
}

/// The deferred pane a user tried to activate while its host was offline.
#[derive(Clone)]
struct PendingDeferredActivation {
    host_id: String,
    workspace_id: String,
    tab_id: String,
    pane_id: String,
}

type UpdateChannelSelect = SelectState<SearchableVec<&'static str>>;

/// How the delete confirmation presents the operation for a workspace.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum DeleteDialogMode {
    /// The backend can move entries to its system trash.
    Trash,
    /// SFTP remote workspace: no trash, permanent delete only.
    RemotePermanent,
    /// Local workspace without a usable system trash.
    LocalPermanent,
}

impl DeleteDialogMode {
    /// Choose by capability, not just by whether the workspace is remote: a
    /// `Server` backend is remote but offers the host's trash.
    fn from_capabilities(remote: bool, can_recycle: bool) -> Self {
        if can_recycle {
            Self::Trash
        } else if remote {
            Self::RemotePermanent
        } else {
            Self::LocalPermanent
        }
    }

    fn offers_trash(self) -> bool {
        matches!(self, Self::Trash)
    }
}

pub struct DeckApp {
    workspaces: WorkspaceSet,
    active_ws: String,
    spaces: HashMap<String, Space>,
    layouts: LayoutStore,
    /// Per-window state files: the local pair by default, the host's own
    /// directory in a remote window.
    workspaces_path: PathBuf,
    layouts_path: PathBuf,
    /// Where this window records its mode for the next launch. Empty disables
    /// the write.
    last_session_path: PathBuf,
    /// Keeps a test window's temporary state directory alive exactly as long
    /// as the window.
    #[cfg(test)]
    test_state_dir: Option<tempfile::TempDir>,
    /// The active host's connection. `None` for a local window and while the
    /// active remote host is disconnected.
    remote: Option<RemoteWindow>,
    /// The active host in a remote window. Set for the window's lifetime, also
    /// while the host is offline; `None` in a local window.
    active_host: Option<HostIdentity>,
    /// Every host that is not the active one, keyed by `HostIdentity::id`.
    hosts: HashMap<String, HostSlot>,
    /// Saved-credential reconnects currently opening. This keeps a rapid
    /// second click from starting another handshake for the same host.
    host_reconnecting: HashSet<String>,
    /// Paint order of all hosts, the active one included.
    host_order: Vec<String>,
    /// Hosts whose workspace rows are folded away in the multi-host sidebar.
    /// Runtime-only: connecting or reconnecting a host expands it again.
    collapsed_hosts: HashSet<String>,
    /// True for the life of a remote window, even while the active host is
    /// disconnected. Never derive this from `remote.is_some()`.
    remote_window: bool,
    /// Last connection failure of the active host, for the host row's tooltip.
    active_host_error: Option<String>,
    /// Bumped on every host switch. An async result that would mutate the
    /// flat per-host state compares it and drops itself.
    host_generation: u64,
    /// Runtime-only server-session resume records for the active host.
    server_sessions: ServerSessionRegistry,
    root_focus: FocusHandle,
    /// Non-tab-stop anchor at the start of the Settings card, used to enter
    /// its tab order at the search box after the dialog or page changes.
    settings_focus: FocusHandle,
    /// Keystroke interceptors are process-wide. Each shell instance handles
    /// only events from the window that owns it.
    window_id: WindowId,
    tool_panels: Vec<Entity<ToolPanel>>,
    /// Experimental Dock-backed pane areas, keyed by host/workspace/tab.
    pane_docks: HashMap<String, Entity<PaneDockLab>>,
    /// Layout drags keep every terminal's PTY at its previous settled size.
    pty_resize_hold: bool,
    /// Last time the actor's drag-hold timeout was refreshed.
    pty_resize_hold_refreshed: Instant,
    /// The right panel's visible tab. Runtime-only; the panel always opens on
    /// FILES.
    tool_tab: ToolKind,
    tool_width: f32,
    tool_visible: bool,
    /// Recursive watcher for the active local workspace; present only while
    /// the right dock is visible.
    files_watcher: Option<notify::RecommendedWatcher>,
    /// Workspace id owned by `files_watcher`; cleared with the watcher so an
    /// event cannot cross a workspace or host switch.
    files_watcher_workspace: Option<String>,
    /// Wakes the watcher thread immediately when its workspace is left.
    files_watcher_stop: Option<std::sync::mpsc::Sender<WatchMessage>>,
    /// Stop signal for the active server workspace event task; present only
    /// while the right dock is visible and the active backend is `Server`.
    server_events_stop: Option<async_channel::Sender<()>>,
    /// Invalidates queued server event results after hiding or switching.
    server_events_generation: u64,
    /// Invalidates queued watcher events after hiding or switching workspaces.
    watcher_generation: u64,
    /// Invalidates an older root/expanded-directory reload.
    files_generation: u64,
    /// One status-dot entity per workspace row and per tab, created outside
    /// `Render` so a pulse repaints only the dot.
    workspace_marks: HashMap<String, Entity<StatusMarkView>>,
    tab_marks: HashMap<String, Entity<StatusMarkView>>,
    session_marks: HashMap<String, Entity<StatusMarkView>>,
    /// Runtime-only scope for the session section: active workspace or every
    /// live workspace on this host. 0.1 also resets this to current-only on
    /// launch.
    sessions_show_all: bool,
    /// Current session-section ordering. Default keeps a stable, manually
    /// adjustable order; Priority sorts by indicator precedence.
    session_sort_mode: SessionSortMode,
    /// Combined manual order for this host, populated only after a drag in the
    /// host-wide session list.
    session_manual_order: Vec<SessionKey>,
    sidebar_collapsed: bool,
    sidebar_drop_target: Option<SidebarDropTarget>,
    /// Live drop target while a top-level tab is dragged over the pane area.
    tab_layout_drop: Option<TabLayoutDropPreview>,
    /// Live drop target while a pane is dragged over the top-level tab strip.
    pane_tab_drop: Option<PaneTabDropPreview>,
    sidebar_width: f32,
    search_generation: u64,
    /// Cooperative cancellation for the running local walk.
    search_cancel: Option<Cancellation>,
    /// Files copied or cut in the FILES panel.
    file_clipboard: Option<FileClipboard>,
    /// An open name/path prompt.
    prompt: Option<PromptState>,
    _prompt_sub: Option<Subscription>,
    /// A workspace created from a group's "new workspace" entry joins it.
    pending_workspace_group: Option<String>,
    /// The GIT panel's commit-message input; Enter commits.
    commit_message: Entity<InputState>,
    /// The workspace set as this window last loaded or wrote, used by
    /// `save_merging` so another window's edits survive.
    workspaces_baseline: WorkspaceSet,
    /// Workspaces moved out of this window; they stay in the shared registry
    /// for the window that received them but are not listed here.
    hidden_workspaces: HashSet<String>,
    /// Workspace ids whose saved layout this window deleted. Applied on the
    /// next layout write and then cleared.
    removed_layouts: Vec<String>,
    /// The gpui-kit command palette. `Some` while the overlay is mounted,
    /// including the exit transition after it closes; the entity owns the
    /// query, filtering and keyboard navigation.
    palette: Option<Entity<CommandState>>,
    /// Whether the mounted palette is open for input. Closing turns this
    /// false immediately so shortcuts and focus move on while the card fades
    /// out; `palette` stays mounted until the motion finishes.
    palette_open: bool,
    /// Remote command-palette path probing. Remote I/O cannot run
    /// synchronously from `render`, so the query callback resolves the
    /// candidate asynchronously and stores it here.
    palette_remote_path: RemotePaletteLookup,
    settings_open: bool,
    /// Settings page selected by a keyboard page shortcut. The gpui-kit
    /// Settings component keeps its own selection for mouse clicks; a new
    /// generation remounts it on the requested page.
    settings_page: usize,
    settings_generation: u64,
    /// Page row selected by arrow navigation in Settings. `None` means focus
    /// is owned by GPUI in the search box or the active page.
    settings_nav: Option<usize>,
    /// Focus handle of the mounted Settings search box, captured after each
    /// mount so content arrow navigation can stop at its boundary.
    settings_search_focus: Option<(u64, FocusHandle)>,
    /// What the current Settings generation should focus after it paints.
    settings_focus_goal: SettingsFocusGoal,
    /// Generation whose focus goal was last applied.
    settings_focus_applied: Option<u64>,
    /// Resolved agent catalog and the PATH probe result shown in Settings.
    agent_views: Vec<AgentView>,
    agents_scanning: bool,
    /// Latest background/manual release lookup. This is display-only state;
    /// failures never propagate into the workspace lifecycle.
    update_check: UpdateCheck,
    /// Invalidates a release response after the update source changes.
    update_generation: u64,
    /// Native single-select used by the update channel row.
    update_channel_select: Entity<UpdateChannelSelect>,
    _update_channel_sub: Subscription,
    /// Download state and cancellation for the available release.
    update_download: UpdateDownload,
    /// Invalidates progress events after cancellation or a source change.
    update_download_generation: u64,
    /// Shortcut currently waiting for the next chord in Settings.
    recording_shortcut: Option<String>,
    terminal_title_button_editor: Entity<TerminalTitleButtonEditor>,
    _shortcut_interceptor: Option<Subscription>,
    /// The shell overlay currently shown. Dialogs use gpui-kit's dialog layer;
    /// the command palette is rendered inline so its native `Command` keeps
    /// ownership of the surface instead of being wrapped in another frame.
    shell_overlay: Option<Overlay>,
    add_ws_open: bool,
    add_ws_input: Option<Entity<InputState>>,
    /// Recent workspace targets for the add-workspace dialog in the active
    /// host's scope. Loaded on demand from a file beside `workspaces.json`.
    add_ws_recent: RecentStore,
    remote_picker: RemotePicker,
    ssh_form: Option<SshForm>,
    /// Guards a late SSH connection result from opening a window after the
    /// form was cancelled.
    ssh_generation: u64,
    /// The remote window this launch is restoring; `None` after it succeeds,
    /// fails or is cancelled.
    startup_remote: Option<StartupRemote>,
    /// Guards a late automatic-reconnect result after the user cancelled.
    startup_generation: u64,
    /// The reconnect is started from the first paint, once the entity exists.
    startup_started: bool,
    git_generation: u64,
    /// Debounces the Git refresh a workspace switch schedules, so clicking
    /// through workspaces does not queue one `git status` per click.
    workspace_git_ticket: u64,
    /// Debounces the `workspaces.json` write a workspace switch schedules.
    workspace_save_ticket: u64,
    /// A debounced workspace save has not been written yet.
    workspace_save_pending: bool,
    /// An editor save started by the close dialog; the tab closes when the
    /// save lands, and stays open when it fails.
    pending_close: Option<Entity<EditorPane>>,
    /// The native window close was blocked while the unsaved-buffer
    /// confirmation is open.
    pending_window_close: bool,
    /// Downloaded installer waiting for unsaved changes to be resolved.
    pending_install: Option<PathBuf>,
    /// The window's first SSH shell, consumed by the active workspace's first
    /// restored pane (or by a new tab when the layout is empty).
    pending_session: Option<SshSession>,
    /// A deferred pane the user activated while the host was down. It is
    /// activated as soon as the host reconnect succeeds.
    pending_deferred_activation: Option<PendingDeferredActivation>,
    _add_ws_sub: Option<Subscription>,
    _commit_sub: Subscription,
    _prefs_sub: Subscription,
    _activation_sub: Subscription,
    _app_quit_sub: Subscription,
    /// When the window size was last sampled; the platform is read at a
    /// readable rate instead of once per frame.
    last_window_size_check: Instant,
    /// The windowed size last seen, so an unchanged window writes nothing.
    last_window_size: Option<(f32, f32)>,
    last_window_save: Instant,
    /// Rolling root-render construction cost; its P95 drives the motion gate.
    frame_budget: FrameBudget,
    /// Motion was turned off because the measured P95 missed the budget.
    /// Sticky for the process: a threshold missed once is not re-tested every
    /// window.
    motion_degraded: bool,
    next_id: u64,
}

impl DeckApp {
    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let app = Self::new_local_shell(window, cx, true);
        app.record_last_session();
        app
    }

    /// A window that first shows a "restoring" overlay and reconnects the
    /// saved remote host. Local panes are deliberately not started yet: the
    /// loading window may only paint the overlay, and a failed restore
    /// initializes the local shell at that point.
    pub fn new_restoring_remote(
        window: &mut Window,
        cx: &mut Context<Self>,
        user: String,
        host: String,
        port: u16,
        hosts: Vec<HostRef>,
    ) -> Self {
        let mut app = Self::new_local_shell(window, cx, false);
        app.startup_remote = Some(StartupRemote {
            user,
            host,
            port,
            hosts,
        });
        app
    }

    fn new_local_shell(window: &mut Window, cx: &mut Context<Self>, initialize: bool) -> Self {
        let workspaces_path = prefs::workspaces_path();
        let layouts_path = prefs::layouts_path();
        let mut workspaces = WorkspaceSet::load_or_default(&workspaces_path, default_local_root());
        workspaces.validate_active();
        let layouts = LayoutStore::load(&layouts_path);
        let mut app = Self::assemble(
            window,
            cx,
            workspaces,
            layouts,
            workspaces_path,
            layouts_path,
            None,
        );
        app.reconcile_marks(cx);
        if initialize {
            app.init_tool_dock(window, cx);
            let active = app.active_ws.clone();
            app.activate_workspace(&active, window, cx);
        }
        app
    }

    /// Start the local shell of a window that was waiting on a remote
    /// restore. Called once, after the restore fails or is cancelled.
    fn ensure_local_shell(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.tool_panels.is_empty() {
            return;
        }
        self.reconcile_marks(cx);
        self.init_tool_dock(window, cx);
        let active = self.active_ws.clone();
        self.activate_workspace(&active, window, cx);
    }

    // -- hosts -----------------------------------------------------------

    fn active_host_id(&self) -> Option<String> {
        self.active_host.as_ref().map(HostIdentity::id)
    }

    fn host_identity(&self, host_id: &str) -> Option<HostIdentity> {
        if self.active_host_id().as_deref() == Some(host_id) {
            return self.active_host.clone();
        }
        self.hosts.get(host_id).map(|slot| slot.identity.clone())
    }

    fn host_connection(&self, host_id: &str) -> Option<HostConnection> {
        if self.host_reconnecting.contains(host_id) {
            return Some(HostConnection::Connecting);
        }
        if self.active_host_id().as_deref() == Some(host_id) {
            return Some(match self.remote.as_ref() {
                Some(remote) => host_connection_from_state(remote.control.connection_state_now()),
                None => HostConnection::Disconnected,
            });
        }
        self.hosts.get(host_id).map(|slot| {
            if slot.connection.is_connected() {
                // A silently dead or degraded control behind a background
                // host must be reported from the actual pool state.
                match slot.state.remote.as_ref() {
                    Some(remote) => {
                        host_connection_from_state(remote.control.connection_state_now())
                    }
                    None => HostConnection::Disconnected,
                }
            } else {
                slot.connection
            }
        })
    }

    /// Whether the active remote host's transport pool still has a live link.
    fn remote_connected(&self) -> bool {
        self.remote
            .as_ref()
            .is_some_and(|remote| remote.control.is_connected_now())
    }

    fn clear_pending_deferred_for_host(&mut self, host_id: &str) {
        if self
            .pending_deferred_activation
            .as_ref()
            .is_some_and(|pending| pending.host_id == host_id)
        {
            self.pending_deferred_activation = None;
        }
    }

    /// Reset remote panes that were waiting for a host reconnect after that
    /// reconnect failed or was cancelled, so their retry UI returns.
    /// Only panes of `host_id` are touched: another host's pane may be
    /// mid-connect and must keep its pending result.
    fn abort_remote_reconnect_waiters(
        &mut self,
        host_id: &str,
        message: Option<String>,
        cx: &mut Context<Self>,
    ) {
        let mut terminals: Vec<Entity<TerminalPane>> = Vec::new();
        for space in self.spaces.values().chain(
            self.hosts
                .values()
                .flat_map(|slot| slot.state.spaces.values()),
        ) {
            for pane in space.panes.values() {
                if let Some(terminal) = pane.terminal() {
                    terminals.push(terminal.clone());
                }
            }
        }
        terminals.retain(|terminal| {
            terminal
                .read(cx)
                .remote_endpoint()
                .is_some_and(|(user, host, port)| {
                    HostIdentity::new(user, host, port).id() == host_id
                })
        });
        let message: Option<SharedString> = message.map(Into::into);
        for terminal in terminals {
            terminal.update(cx, |pane, cx| {
                pane.reconnect_aborted(message.clone(), cx);
            });
        }
    }

    /// `true` when the host already has a live control channel in this window,
    /// active or stashed.
    fn host_is_connected(&self, host_id: &str) -> bool {
        if self.active_host_id().as_deref() == Some(host_id) {
            return self.remote_connected();
        }
        self.hosts.get(host_id).is_some_and(|slot| {
            slot.connection.is_connected()
                && slot
                    .state
                    .remote
                    .as_ref()
                    .is_some_and(|remote| remote.control.is_connected_now())
        })
    }

    /// Switch the window's active host. The outgoing host keeps its sessions
    /// running in `hosts`; only its frames stop until it is shown again.
    fn switch_host(&mut self, host_id: &str, window: &mut Window, cx: &mut Context<Self>) {
        if self.active_host_id().as_deref() == Some(host_id) {
            return;
        }
        if self
            .pending_deferred_activation
            .as_ref()
            .is_some_and(|pending| pending.host_id != host_id)
        {
            self.pending_deferred_activation = None;
        }
        // The watcher belongs to the installed host. Drop it before moving
        // that host's state into the background so no old path tree can keep
        // receiving events while the target host is installed.
        self.stop_files_watcher();
        // Results that belong to the host being left must not land in the
        // next host's flat state, even when both use `w1` ids.
        self.host_generation = self.host_generation.wrapping_add(1);
        self.git_generation = self.git_generation.wrapping_add(1);
        self.cancel_search();
        self.add_ws_recent = RecentStore::default();
        if self.touch_active_workspace() {
            self.save_workspaces();
        }
        self.persist_layouts(cx);
        // Background hosts keep their sessions alive but stop painting; the
        // next `sync_pane_visibility` only sees the host that is installed.
        for space in self.spaces.values() {
            for pane in space.panes.values() {
                if let Some(terminal) = pane.terminal() {
                    terminal.update(cx, |pane, cx| pane.set_visible(false, cx));
                }
            }
        }
        let was_connected = self.remote_connected();
        if let Some(identity) = self.active_host.take() {
            let mut state = HostState::take_active(self);
            // An SFTP handshake still in flight is dropped by the generation
            // check; clear its flag so switching back retries immediately.
            for space in state.spaces.values_mut() {
                space.backend_connecting = false;
                // The commit itself continues on the old host; its result is
                // dropped, so the panel must not stay disabled forever.
                space.git_committing = false;
            }
            let error = self.active_host_error.take();
            self.hosts.insert(
                identity.id(),
                HostSlot {
                    identity,
                    connection: if was_connected {
                        HostConnection::Connected
                    } else {
                        HostConnection::Disconnected
                    },
                    error,
                    ever_connected: true,
                    state,
                },
            );
        }
        let Some(mut target) = self.hosts.remove(host_id) else {
            return;
        };
        self.active_host = Some(target.identity.clone());
        self.active_host_error = target.error.take();
        target.state.install(self);
        // The host's panes were hidden while the theme may have changed; give
        // them the current palette and font size before they paint again.
        self.apply_prefs(cx);
        let active = self.active_ws.clone();
        self.reconcile_marks(cx);
        self.activate_workspace(&active, window, cx);
        self.refresh_tool_panels(cx);
        self.sync_pane_visibility(cx);
        self.focus_active_tab(window, cx);
        self.record_last_session();
        cx.notify();
    }

    /// Fold or unfold every workspace and group row under one host in the
    /// multi-host sidebar. Only the sidebar list changes; sessions keep
    /// running, and the flag is not persisted across launches.
    fn toggle_host_collapsed(&mut self, host_id: &str, cx: &mut Context<Self>) {
        if !self.host_order.iter().any(|id| id == host_id) {
            return;
        }
        if !self.collapsed_hosts.remove(host_id) {
            self.collapsed_hosts.insert(host_id.to_string());
        }
        cx.notify();
    }

    /// Open a host row: switch when it has a live connection, otherwise ask
    /// for the password again and reconnect into this window.
    fn open_host(&mut self, host_id: &str, window: &mut Window, cx: &mut Context<Self>) {
        if self.host_reconnecting.contains(host_id) {
            return;
        }
        if self.host_is_connected(host_id) {
            self.switch_host(host_id, window, cx);
            return;
        }
        let Some(identity) = self.host_identity(host_id) else {
            return;
        };
        if !self.hosts.contains_key(host_id) && self.active_host_id().as_deref() != Some(host_id) {
            return;
        }
        if self.active_host_id().as_deref() != Some(host_id) {
            self.switch_host(host_id, window, cx);
        }
        let saved = crate::connections::saved_login(&identity.user, &identity.host, identity.port);
        let saved_error = match saved {
            Ok(Some(saved)) => {
                let mut config = Self::config_for_saved_login(&identity.host, identity.port, saved);
                config.resolve_alias();
                self.start_saved_host_reconnect(identity.clone(), config, window, cx);
                return;
            }
            Err(error) => Some(tr_args(
                "无法读取已保存的凭据：{error}",
                &[("error", error.to_string())],
            )),
            Ok(None) => None,
        };
        let error = saved_error
            .or_else(|| self.hosts.get(host_id).and_then(|slot| slot.error.clone()))
            .or_else(|| self.active_host_error.clone())
            .unwrap_or_else(|| tr("主机已断开，没有可用的已保存凭据").to_string());
        self.fill_ssh_account(
            &identity.user,
            &identity.host,
            identity.port,
            Some(error),
            window,
            cx,
        );
    }

    fn start_saved_host_reconnect(
        &mut self,
        identity: HostIdentity,
        config: SshConfig,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let host_id = identity.id();
        if !self.host_reconnecting.insert(host_id.clone()) {
            return;
        }
        let generation = self.host_generation;
        let (tx, rx) = async_channel::bounded(1);
        crate::runtime::runtime().spawn(async move {
            let _ = tx.send(crate::remote::connect(config).await).await;
        });
        cx.spawn_in(window, async move |this, cx| {
            let result = match rx.recv().await {
                Ok(result) => result,
                Err(_) => {
                    let _ = this.update_in(cx, |this, _, cx| {
                        this.host_reconnecting.remove(&host_id);
                        this.clear_pending_deferred_for_host(&host_id);
                        this.abort_remote_reconnect_waiters(
                            &host_id,
                            Some(tr("SSH 连接已断开").to_string()),
                            cx,
                        );
                        cx.notify();
                    });
                    return;
                }
            };
            let _ = this.update_in(cx, |this, window, cx| {
                this.host_reconnecting.remove(&host_id);
                if this.host_generation != generation
                    || this.host_identity(&identity.id()).is_none()
                {
                    if let Ok(ref start) = result {
                        start.session.terminal.kill();
                    }
                    return;
                }
                match result {
                    Ok(start) => {
                        if let Err(error) = this.join_host(start, window, cx) {
                            this.abort_remote_reconnect_waiters(&host_id, Some(error.clone()), cx);
                            this.fill_ssh_account(
                                &identity.user,
                                &identity.host,
                                identity.port,
                                Some(error),
                                window,
                                cx,
                            );
                        }
                    }
                    Err(error) => {
                        this.abort_remote_reconnect_waiters(&host_id, Some(error.clone()), cx);
                        this.fill_ssh_account(
                            &identity.user,
                            &identity.host,
                            identity.port,
                            Some(error),
                            window,
                            cx,
                        );
                    }
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    /// A workspace row under a host: switch hosts when needed and open it.
    fn open_workspace_on_host(
        &mut self,
        host_id: &str,
        workspace_id: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.host_is_connected(host_id) {
            return;
        }
        if self.active_host_id().as_deref() != Some(host_id) {
            self.switch_host(host_id, window, cx);
        }
        if self.active_host_id().as_deref() != Some(host_id) {
            return;
        }
        if self.remote_connected() {
            self.activate_workspace(workspace_id, window, cx);
        }
    }

    /// Make room for a host that has no workspace yet and return the id of the
    /// workspace to open.
    fn ensure_host_workspace(&mut self, home: &str) -> Option<String> {
        if let Some(id) = self.workspaces.active_id().map(str::to_string) {
            return Some(id);
        }
        if let Some(first) = self.workspaces.workspaces().first() {
            let id = first.id.clone();
            self.workspaces.activate(&id);
            return Some(id);
        }
        match self.workspaces.add_remote(home.to_string()) {
            Ok(workspace) => {
                let id = workspace.id.clone();
                self.save_workspaces();
                Some(id)
            }
            Err(error) => {
                log::warn!("1.0 remote: cannot add the login directory: {error}");
                None
            }
        }
    }

    /// Adopt a connection into this window: reconnect the active host, or
    /// register/refresh another host and switch to it.
    fn join_host(
        &mut self,
        start: crate::remote::RemoteStart,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Result<(), String> {
        let identity = HostIdentity::new(
            start.config.user.clone(),
            start.config.host.clone(),
            start.config.port,
        );
        let host_id = identity.id();
        // A successful connection or reconnect always starts expanded.
        self.collapsed_hosts.remove(&host_id);
        // Preserve server-session resume state before a dead host's spaces are
        // rebuilt or replaced, so restored panes re-attach instead of creating.
        self.capture_server_session_states(cx);
        let remote = RemoteWindow {
            user: start.config.user.clone(),
            host: start.config.host.clone(),
            port: start.config.port,
            home: start.home.clone(),
            config: start.config.clone(),
            control: start.session.control.clone(),
        };
        let home = start.home.clone();
        let session = start.session;
        if self.active_host_id().as_deref() == Some(host_id.as_str()) {
            let live = self.remote_connected()
                && self
                    .current_space()
                    .is_some_and(|space| !space.layout.tabs.is_empty());
            let previous_dead = self
                .remote
                .as_ref()
                .is_some_and(|remote| !remote.control.is_connected_now());
            self.remote = Some(remote);
            self.active_host_error = None;
            if live {
                // The host is already connected and painted; the extra shell
                // this form opened would have no pane to live in.
                session.terminal.kill();
                self.record_last_session();
                return Ok(());
            }
            if previous_dead {
                // The old control died silently. Persist the layouts and
                // rebuild the spaces with the new control so every terminal
                // returns to a deferred placeholder instead of staying bound
                // to the dead pool.
                if self.touch_active_workspace() {
                    self.save_workspaces();
                }
                self.persist_layouts(cx);
                self.cancel_search();
                self.spaces.clear();
                self.host_generation = self.host_generation.wrapping_add(1);
                self.git_generation = self.git_generation.wrapping_add(1);
            }
            self.pending_session = Some(session);
            let active = match self.ensure_host_workspace(&home) {
                Some(id) => id,
                None => return Err(tr("无法打开远程工作区").to_string()),
            };
            self.activate_workspace(&active, window, cx);
            self.finish_pending_deferred_activation(window, cx);
            self.record_last_session();
            return Ok(());
        }
        let mut slot = match self.hosts.remove(&host_id) {
            Some(slot) => slot,
            None => HostSlot {
                identity: identity.clone(),
                connection: HostConnection::Connecting,
                error: None,
                ever_connected: false,
                state: HostState::load(&identity),
            },
        };
        let previous_dead = slot
            .state
            .remote
            .as_ref()
            .is_some_and(|remote| !remote.control.is_connected_now());
        let live = !previous_dead
            && slot
                .state
                .spaces
                .values()
                .any(|space| !space.layout.tabs.is_empty());
        if previous_dead {
            let now = unix_now_secs();
            if !slot.state.active_ws.is_empty() {
                slot.state
                    .workspaces
                    .touch_opened(&slot.state.active_ws, now);
            }
            slot.state.spaces.clear();
        }
        slot.state.remote = Some(remote);
        if live {
            // Already connected in the background; keep its panes and drop
            // the redundant shell.
            session.terminal.kill();
        } else {
            slot.state.pending_session = Some(session);
        }
        slot.connection = HostConnection::Connected;
        slot.error = None;
        slot.ever_connected = true;
        if slot.state.active_ws.is_empty() {
            if let Some(id) = slot.state.workspaces.active_id().map(str::to_string) {
                slot.state.active_ws = id;
            } else if let Ok(workspace) = slot.state.workspaces.add_remote(home) {
                slot.state.active_ws = workspace.id.clone();
                let _ = slot.state.workspaces.save(&slot.state.workspaces_path);
                slot.state.workspaces_baseline = slot.state.workspaces.clone();
            }
        }
        if !self.host_order.contains(&host_id) {
            self.host_order.push(host_id.clone());
        }
        self.hosts.insert(host_id.clone(), slot);
        self.switch_host(&host_id, window, cx);
        self.finish_pending_deferred_activation(window, cx);
        Ok(())
    }

    /// Activate the deferred pane that waited for a host reconnect.
    fn finish_pending_deferred_activation(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(pending) = self.pending_deferred_activation.clone() else {
            return;
        };
        if self.active_host_id().as_deref() != Some(pending.host_id.as_str()) {
            return;
        }
        if !self.remote_connected() {
            return;
        }
        if !self.spaces.contains_key(&pending.workspace_id) {
            if self.workspaces.get(&pending.workspace_id).is_none() {
                self.pending_deferred_activation = None;
                return;
            }
            self.activate_workspace(&pending.workspace_id, window, cx);
        }
        let pending_deferred = self.spaces.get(&pending.workspace_id).is_some_and(|space| {
            space
                .deferred_remote_terminals
                .contains_key(&pending.pane_id)
        });
        self.pending_deferred_activation = None;
        if !pending_deferred {
            return;
        }
        if self.active_ws != pending.workspace_id {
            self.activate_workspace(&pending.workspace_id, window, cx);
        }
        self.activate_pane(&pending.tab_id, &pending.pane_id, window, cx);
    }

    /// Remember a deferred pane whose host is down and start the real host
    /// reconnect path (saved credentials or the SSH form).
    #[allow(clippy::too_many_arguments)]
    fn request_deferred_activation(
        &mut self,
        host_id: String,
        workspace_id: String,
        tab_id: &str,
        pane_id: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.active_host_id().as_deref() != Some(host_id.as_str()) {
            return;
        }
        self.pending_deferred_activation = Some(PendingDeferredActivation {
            host_id: host_id.clone(),
            workspace_id,
            tab_id: tab_id.to_string(),
            pane_id: pane_id.to_string(),
        });
        self.open_host(&host_id, window, cx);
    }

    /// End one host's sessions, drop its control channel and keep its
    /// workspaces (they stay as a disconnected row).
    fn disconnect_host(&mut self, host_id: &str, window: &mut Window, cx: &mut Context<Self>) {
        if self.host_has_dirty_editors(host_id, cx) {
            window.push_notification(
                Notification::error(tr("断开该主机前，请先保存或关闭其中未保存的文件")),
                cx,
            );
            return;
        }
        self.clear_pending_deferred_for_host(host_id);
        self.host_generation = self.host_generation.wrapping_add(1);
        self.git_generation = self.git_generation.wrapping_add(1);
        if self.active_host_id().as_deref() == Some(host_id) {
            self.cancel_search();
            self.stop_files_watcher();
            self.persist_layouts(cx);
            self.pending_session = None;
            for space in self.spaces.values() {
                for pane in space.panes.values() {
                    if let Some(terminal) = pane.terminal() {
                        terminal.update(cx, |pane, cx| pane.kill(cx));
                    }
                }
            }
            self.spaces.clear();
            self.remote = None;
            self.active_host_error = None;
            self.record_last_session();
            self.refresh_tool_panels(cx);
            self.sync_pane_visibility(cx);
        } else if let Some(slot) = self.hosts.get_mut(host_id) {
            for space in slot.state.spaces.values() {
                for pane in space.panes.values() {
                    if let Some(terminal) = pane.terminal() {
                        terminal.update(cx, |pane, cx| pane.kill(cx));
                    }
                }
            }
            slot.state.kill_sessions();
            slot.connection = HostConnection::Disconnected;
            slot.error = None;
        }
        cx.notify();
    }

    /// Unsaved buffers that belong to one host only; a dirty buffer on another
    /// host must not block this one.
    fn host_has_dirty_editors(&self, host_id: &str, cx: &App) -> bool {
        if self.active_host_id().as_deref() == Some(host_id) {
            return self
                .spaces
                .values()
                .any(|space| space.panes.values().any(|pane| pane.is_dirty(cx)));
        }
        self.hosts.get(host_id).is_some_and(|slot| {
            slot.state
                .spaces
                .values()
                .any(|space| space.panes.values().any(|pane| pane.is_dirty(cx)))
        })
    }

    /// Close every workspace of one host and remove the host from the window.
    fn close_all_on_host(&mut self, host_id: &str, window: &mut Window, cx: &mut Context<Self>) {
        if self.host_has_dirty_editors(host_id, cx) {
            window.push_notification(
                Notification::error(tr("关闭这些工作区前，请先保存或关闭其中未保存的文件")),
                cx,
            );
            return;
        }
        self.clear_pending_deferred_for_host(host_id);
        self.host_generation = self.host_generation.wrapping_add(1);
        self.git_generation = self.git_generation.wrapping_add(1);
        let is_active = self.active_host_id().as_deref() == Some(host_id);
        if is_active {
            self.cancel_search();
            self.stop_files_watcher();
            self.persist_layouts(cx);
            let ids: Vec<String> = self
                .workspaces
                .workspaces()
                .iter()
                .map(|workspace| workspace.id.clone())
                .collect();
            let mut deferred_ids = Vec::new();
            for space in self.spaces.values() {
                Self::collect_remote_close_ids(space, &mut deferred_ids);
                for pane in space.panes.values() {
                    if let Some(terminal) = pane.terminal() {
                        terminal.update(cx, |pane, cx| {
                            if pane.is_server_session() {
                                pane.close_server_session(cx);
                            }
                            pane.kill(cx);
                        });
                    }
                }
            }
            for id in &ids {
                self.layouts.workspaces.remove(id);
                self.server_sessions.remove_workspace(id);
                if !self.removed_layouts.contains(id) {
                    self.removed_layouts.push(id.clone());
                }
                let _ = self.workspaces.remove(id);
            }
            self.save_workspaces();
            self.persist_layouts(cx);
            self.spaces.clear();
            self.close_server_sessions_on(self.remote.as_ref(), deferred_ids);
            self.remote = None;
            self.active_ws.clear();
            self.active_host = None;
            self.active_host_error = None;
        } else if let Some(mut slot) = self.hosts.remove(host_id) {
            let mut deferred_ids = Vec::new();
            for space in slot.state.spaces.values() {
                Self::collect_remote_close_ids(space, &mut deferred_ids);
                for pane in space.panes.values() {
                    if let Some(terminal) = pane.terminal() {
                        terminal.update(cx, |pane, cx| {
                            if pane.is_server_session() {
                                pane.close_server_session(cx);
                            }
                            pane.kill(cx);
                        });
                    }
                }
            }
            slot.state.spaces.clear();
            let ids: Vec<String> = slot
                .state
                .workspaces
                .workspaces()
                .iter()
                .map(|workspace| workspace.id.clone())
                .collect();
            for id in &ids {
                slot.state.layouts.workspaces.remove(id);
                slot.state.server_sessions.remove_workspace(id);
                let _ = slot.state.workspaces.remove(id);
            }
            let _ = slot
                .state
                .workspaces
                .save_merging(&slot.state.workspaces_path, &slot.state.workspaces_baseline);
            let live = std::collections::BTreeMap::new();
            let _ = slot
                .state
                .layouts
                .save_merged(&slot.state.layouts_path, &live, &ids);
            self.close_server_sessions_on(slot.state.remote.as_ref(), deferred_ids);
        }
        self.drop_host_pane_docks(host_id);
        self.host_order.retain(|id| id != host_id);
        self.collapsed_hosts.remove(host_id);
        self.hosts.remove(host_id);
        if is_active {
            match self.host_order.first().cloned() {
                Some(next) => self.switch_host(&next, window, cx),
                None => {
                    // The last host left; this window has nothing to show.
                    self.record_last_session();
                    window.remove_window();
                    return;
                }
            }
        }
        self.reconcile_marks(cx);
        self.record_last_session();
        cx.notify();
    }

    /// Move a whole host to a new window without reconnecting. Live sessions,
    /// terminal views and editor buffers are handed over as-is.
    fn pop_out_host(&mut self, host_id: &str, window: &mut Window, cx: &mut Context<Self>) {
        if self.host_has_dirty_editors(host_id, cx) {
            window.push_notification(
                Notification::error(tr("移动该主机前，请先保存或关闭其中未保存的文件")),
                cx,
            );
            return;
        }
        self.clear_pending_deferred_for_host(host_id);
        let is_active = self.active_host_id().as_deref() == Some(host_id);
        if is_active {
            self.cancel_search();
            self.persist_layouts(cx);
        }
        let Some(identity) = self.host_identity(host_id) else {
            return;
        };
        let state = if is_active {
            Some(HostState::take_active(self))
        } else {
            self.hosts.remove(host_id).map(|slot| slot.state)
        };
        let Some(state) = state else {
            return;
        };
        if is_active {
            // The identity travels with the state to the new window; leaving
            // it here would make `switch_host` stash an empty old host.
            self.active_host = None;
            self.active_host_error = None;
        }
        self.drop_host_pane_docks(host_id);
        self.host_order.retain(|id| id != host_id);
        let was_collapsed = self.collapsed_hosts.remove(host_id);
        self.hosts.remove(host_id);
        let options = WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(Bounds::centered(
                None,
                size(
                    px(prefs::DEFAULT_WINDOW_SIZE.0),
                    px(prefs::DEFAULT_WINDOW_SIZE.1),
                ),
                cx,
            ))),
            window_min_size: Some(size(
                px(prefs::MIN_WINDOW_SIZE.0),
                px(prefs::MIN_WINDOW_SIZE.1),
            )),
            ..TitleBar::window_options()
        };
        let moved_identity = identity.clone();
        // `open_window` drops its constructor closure when it fails, so keep
        // the host in a shared slot until the window really exists.
        let handover = Rc::new(RefCell::new(Some(state)));
        let handover_for_window = handover.clone();
        // `gpui_kit::open_window` installs the Base `Root` (and the component
        // `WindowState` plugin). A raw `cx.open_window` would leave dialogs and
        // `has_active_dialog` without their window state and panic on the first
        // dirty-editor close.
        let created = gpui_kit::open_window(options, cx, move |window, cx| {
            cx.new(|cx| {
                let state = handover_for_window
                    .borrow_mut()
                    .take()
                    .expect("host state is handed over once");
                DeckApp::new_host_handover(window, cx, moved_identity, state)
            })
        });
        match created {
            Ok((handle, _)) => {
                let _ = handle.update(cx, |_, window, _| window.activate_window());
            }
            Err(error) => {
                log::warn!("1.0 remote: host handover failed: {error}");
                if let Some(state) = handover.borrow_mut().take() {
                    if was_collapsed {
                        self.collapsed_hosts.insert(host_id.to_string());
                    }
                    let connected = state
                        .remote
                        .as_ref()
                        .is_some_and(|remote| remote.control.is_connected_now());
                    if is_active {
                        let id = identity.id();
                        if !self.host_order.contains(&id) {
                            self.host_order.insert(0, id);
                        }
                        self.active_host = Some(identity);
                        state.install(self);
                        let active = self.active_ws.clone();
                        self.activate_workspace(&active, window, cx);
                    } else {
                        let id = identity.id();
                        if !self.host_order.contains(&id) {
                            self.host_order.push(id.clone());
                        }
                        self.hosts.insert(
                            id,
                            HostSlot {
                                identity,
                                connection: if connected {
                                    HostConnection::Connected
                                } else {
                                    HostConnection::Disconnected
                                },
                                error: None,
                                ever_connected: true,
                                state,
                            },
                        );
                    }
                }
                window.push_notification(
                    Notification::error(tr("无法打开新窗口，主机保留在当前窗口")),
                    cx,
                );
                cx.notify();
                return;
            }
        }
        if is_active {
            match self.host_order.first().cloned() {
                Some(next) => self.switch_host(&next, window, cx),
                None => {
                    self.record_last_session();
                    window.remove_window();
                    return;
                }
            }
        }
        self.reconcile_marks(cx);
        self.record_last_session();
        cx.notify();
    }

    /// Ask before a destructive host action. The action is deferred because it
    /// replaces the active host's state while the dialog is still mounted.
    fn confirm_host_action(
        &mut self,
        action: HostAction,
        host_id: String,
        name: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if window.has_active_dialog(cx) {
            return;
        }
        let (title, body, confirm) = match action {
            HostAction::Disconnect => (
                tr("断开主机"),
                tr_args(
                    "断开「{name}」？正在运行的终端会被关闭，工作区与布局会保留。",
                    &[("name", name.clone())],
                ),
                tr("断开"),
            ),
            HostAction::CloseAll => (
                tr("关闭所有工作区"),
                tr_args(
                    "关闭「{name}」的全部工作区？磁盘上的文件不会被删除。",
                    &[("name", name.clone())],
                ),
                tr("关闭全部"),
            ),
            HostAction::PopOut => (
                tr("移动到新窗口"),
                tr_args(
                    "把「{name}」及其终端、编辑器移动到新窗口？",
                    &[("name", name.clone())],
                ),
                tr("移动"),
            ),
        };
        let weak = cx.entity().downgrade();
        window.open_dialog(cx, move |dialog, _window, _cx| {
            let weak = weak.clone();
            let host_id = host_id.clone();
            dialog
                .title(title.clone())
                .w(px(480.0))
                .child(Label::new(body.clone()).text_sm())
                .footer(
                    DialogFooter::new()
                        .child(
                            Button::new("v1-host-action-cancel")
                                .label(tr("取消"))
                                .on_click(|_, window, cx| window.close_dialog(cx)),
                        )
                        .child(
                            Button::new("v1-host-action-confirm")
                                .danger()
                                .label(confirm.clone())
                                .on_click(move |_, window, cx| {
                                    window.close_dialog(cx);
                                    let weak = weak.clone();
                                    let host_id = host_id.clone();
                                    window.defer(cx, move |window, cx| {
                                        let _ = weak.update(cx, |this, cx| match action {
                                            HostAction::Disconnect => {
                                                this.disconnect_host(&host_id, window, cx)
                                            }
                                            HostAction::CloseAll => {
                                                this.close_all_on_host(&host_id, window, cx)
                                            }
                                            HostAction::PopOut => {
                                                this.pop_out_host(&host_id, window, cx)
                                            }
                                        });
                                    });
                                }),
                        ),
                )
        });
    }

    /// The sidebar when the window holds more than one host: a row per host
    /// with its workspaces beneath. A single host keeps the original grouped
    /// list, so its groups and their menus are unchanged.
    fn host_sidebar_rows(&self, cx: &mut Context<Self>) -> Vec<SidebarRow> {
        let muted = cx.theme().muted_foreground;
        let active_id = self.active_host_id();
        let mut rows = Vec::new();
        for host_id in &self.host_order {
            let Some(identity) = self.host_identity(host_id) else {
                continue;
            };
            let is_active = active_id.as_deref() == Some(host_id.as_str());
            let connection = self
                .host_connection(host_id)
                .unwrap_or(HostConnection::Disconnected);
            let workspaces = if is_active {
                &self.workspaces
            } else {
                match self.hosts.get(host_id) {
                    Some(slot) => &slot.state.workspaces,
                    None => continue,
                }
            };
            let ever_connected = is_active
                || self
                    .hosts
                    .get(host_id)
                    .is_some_and(|slot| slot.ever_connected);
            let workspaces_enabled = connection.is_connected();
            let collapsible = host_sidebar_collapsible(connection, ever_connected);
            let collapsed = collapsible && self.collapsed_hosts.contains(host_id);
            let hidden = if is_active {
                Some(&self.hidden_workspaces)
            } else {
                self.hosts
                    .get(host_id)
                    .map(|slot| &slot.state.hidden_workspaces)
            };
            let workspace_count = workspaces
                .workspaces()
                .iter()
                .filter(|workspace| !hidden.is_some_and(|hidden| hidden.contains(&workspace.id)))
                .count();
            // The active host keeps its full grouped rows and menus; a
            // background host lists its workspaces for navigation only, and
            // a never-connected host shows no children. Collapsing a host
            // hides every workspace and group row beneath it.
            let children = if !host_children_visible(connection, ever_connected, collapsed) {
                Vec::new()
            } else if is_active {
                self.workspace_rows(true, workspaces_enabled, cx)
            } else {
                self.background_workspace_rows(host_id, workspaces, hidden, workspaces_enabled, cx)
            };
            let detail = match connection {
                HostConnection::Connected => tr("已连接"),
                HostConnection::Degraded => tr("部分连接异常"),
                HostConnection::Disconnected => tr("已断开"),
                HostConnection::Connecting => tr("连接中…"),
            };
            let background_indicator = (!is_active)
                .then(|| {
                    self.hosts.get(host_id).and_then(|slot| {
                        status::workspace_indicator(
                            self.indicator_for(
                                slot.state
                                    .spaces
                                    .values()
                                    .flat_map(|space| space.panes.values()),
                                cx,
                            ),
                        )
                    })
                })
                .flatten();
            let background_tone = background_indicator.map(|indicator| indicator.tone);
            let collapsed_label = SharedString::from(tr_args(
                "{count} 个工作区",
                &[("count", workspace_count.to_string())],
            ));
            let collapse_weak = cx.entity().downgrade();
            let collapse_host = host_id.clone();
            let host_for_click = host_id.clone();
            let mut item = SidebarMenuItem::new(identity.label())
                .icon(IconName::Globe)
                .active(is_active)
                .suffix({
                    move |_, cx| {
                        let color = background_tone
                            .map(|tone| indicator_color(cx, tone))
                            .unwrap_or(muted);
                        let mut row = h_flex().items_center().gap_1().when(
                            background_tone.is_some(),
                            |row| {
                                row.child(
                                    div()
                                        .size(px(STATUS_MARK_DIAMETER))
                                        .rounded_full()
                                        .bg(color)
                                        .border_1()
                                        .border_color(cx.theme().background),
                                )
                            },
                        );
                        if collapsed {
                            row = row.child(
                                Label::new(collapsed_label.clone())
                                    .text_xs()
                                    .text_color(muted),
                            );
                        } else {
                            row = row.child(Label::new(detail.clone()).text_xs().text_color(color));
                        }
                        if collapsible {
                            let button_weak = collapse_weak.clone();
                            let button_host = collapse_host.clone();
                            let button_id_host = collapse_host.clone();
                            row = row.child(
                                Button::new(SharedString::from(format!(
                                    "v1-host-collapse-{button_id_host}"
                                )))
                                .ghost()
                                .xsmall()
                                .tab_stop(false)
                                .icon(if collapsed {
                                    IconName::ChevronRight
                                } else {
                                    IconName::ChevronDown
                                })
                                .on_click(move |_, _, cx| {
                                    cx.stop_propagation();
                                    let host = button_host.clone();
                                    let _ = button_weak.update(cx, |this, cx| {
                                        this.toggle_host_collapsed(&host, cx);
                                    });
                                }),
                            );
                        }
                        row
                    }
                })
                .on_click(cx.listener(move |this, _, window, cx| {
                    this.open_host(&host_for_click, window, cx);
                }));
            let weak = cx.entity().downgrade();
            let menu_host = host_id.clone();
            let menu_name = identity.label();
            item = item.context_menu(move |menu, _window, _cx| {
                let mut menu = menu;
                {
                    let weak = weak.clone();
                    let host = menu_host.clone();
                    menu = menu.item(menu_action(
                        tr("新建工作区…"),
                        true,
                        move |window, cx| {
                            let weak = weak.clone();
                            let host = host.clone();
                            window.defer(cx, move |window, cx| {
                                let _ = weak.update(cx, |this, cx| {
                                    if this.active_host_id().as_deref() != Some(host.as_str()) {
                                        this.switch_host(&host, window, cx);
                                    }
                                    if this.host_is_connected(&host) {
                                        this.open_add_workspace(window, cx);
                                    } else {
                                        this.open_host(&host, window, cx);
                                    }
                                });
                            });
                        },
                    ));
                }
                {
                    let weak = weak.clone();
                    let host = menu_host.clone();
                    menu = menu.item(menu_action(
                        tr("新建分组…"),
                        true,
                        move |window, cx| {
                            let weak = weak.clone();
                            let host = host.clone();
                            window.defer(cx, move |window, cx| {
                                let _ = weak.update(cx, |this, cx| {
                                    if this.active_host_id().as_deref() != Some(host.as_str()) {
                                        this.switch_host(&host, window, cx);
                                    }
                                    this.begin_new_group(None, window, cx);
                                });
                            });
                        },
                    ));
                }
                {
                    let weak = weak.clone();
                    menu = menu.item(menu_action(
                        tr("打开本地窗口"),
                        true,
                        move |window, cx| {
                            let weak = weak.clone();
                            window.defer(cx, move |window, cx| {
                                let _ =
                                    weak.update(cx, |this, cx| this.open_local_window(window, cx));
                            });
                        },
                    ));
                }
                menu = menu.item(PopupMenuItem::separator());
                {
                    let weak = weak.clone();
                    let host = menu_host.clone();
                    let name = menu_name.clone();
                    menu = menu.item(menu_action(tr("断开连接"), true, move |window, cx| {
                        let weak = weak.clone();
                        let host = host.clone();
                        let name = name.clone();
                        window.defer(cx, move |window, cx| {
                            let _ = weak.update(cx, |this, cx| {
                                this.confirm_host_action(
                                    HostAction::Disconnect,
                                    host.clone(),
                                    name.clone(),
                                    window,
                                    cx,
                                );
                            });
                        });
                    }));
                }
                {
                    let weak = weak.clone();
                    let host = menu_host.clone();
                    let name = menu_name.clone();
                    menu = menu.item(menu_action(
                        tr("关闭所有工作区"),
                        true,
                        move |window, cx| {
                            let weak = weak.clone();
                            let host = host.clone();
                            let name = name.clone();
                            window.defer(cx, move |window, cx| {
                                let _ = weak.update(cx, |this, cx| {
                                    this.confirm_host_action(
                                        HostAction::CloseAll,
                                        host.clone(),
                                        name.clone(),
                                        window,
                                        cx,
                                    );
                                });
                            });
                        },
                    ));
                }
                {
                    let weak = weak.clone();
                    let host = menu_host.clone();
                    let name = menu_name.clone();
                    menu = menu.item(menu_action(
                        tr("移动到新窗口"),
                        true,
                        move |window, cx| {
                            let weak = weak.clone();
                            let host = host.clone();
                            let name = name.clone();
                            window.defer(cx, move |window, cx| {
                                let _ = weak.update(cx, |this, cx| {
                                    this.confirm_host_action(
                                        HostAction::PopOut,
                                        host.clone(),
                                        name.clone(),
                                        window,
                                        cx,
                                    );
                                });
                            });
                        },
                    ));
                }
                menu
            });
            let target = SidebarRowTarget::Host {
                id: host_id.clone(),
            };
            let preview = self.sidebar_row_preview_for(&target, cx);
            rows.push(SidebarRow::draggable(
                item,
                SidebarRowDrag::Host {
                    id: host_id.clone(),
                    label: identity.label(),
                },
                target,
                preview,
            ));
            rows.extend(children);
        }
        rows
    }

    /// A window for one SSH host. Its workspaces and layouts live under
    /// `remote/<user>@<host>-<port>/`; the initial shell becomes the active
    /// workspace's first pane instead of a second connection.
    pub fn new_remote(
        window: &mut Window,
        cx: &mut Context<Self>,
        remote: RemoteWindow,
        initial: SshSession,
        other_hosts: Vec<HostRef>,
    ) -> Self {
        let workspaces_path =
            prefs::remote_workspaces_path(&remote.user, &remote.host, remote.port);
        let layouts_path = prefs::remote_layouts_path(&remote.user, &remote.host, remote.port);
        let mut workspaces = WorkspaceSet::load_remote(&workspaces_path).unwrap_or_default();
        if workspaces.is_empty() {
            // A host with no saved workspace opens its login directory.
            if let Ok(workspace) = workspaces.add_remote(remote.home.clone()) {
                log::info!("1.0 remote: first workspace {}", workspace.id);
                let _ = workspaces.save(&workspaces_path);
            }
        }
        workspaces.validate_active();
        let layouts = LayoutStore::load(&layouts_path);
        let mut app = Self::assemble(
            window,
            cx,
            workspaces,
            layouts,
            workspaces_path,
            layouts_path,
            Some(remote),
        );
        app.pending_session = Some(initial);
        // The other hosts of a restored window come back as disconnected
        // rows; only the active host reconnected. They keep their saved
        // workspaces and layouts in this window's registry.
        for reference in other_hosts {
            let identity = HostIdentity::from_ref(&reference);
            let id = identity.id();
            if app.active_host.as_ref() == Some(&identity) || app.hosts.contains_key(&id) {
                continue;
            }
            let state = HostState::load(&identity);
            if !app.host_order.contains(&id) {
                app.host_order.push(id.clone());
            }
            app.hosts.insert(
                id,
                HostSlot {
                    identity,
                    connection: HostConnection::Disconnected,
                    error: None,
                    ever_connected: false,
                    state,
                },
            );
        }
        app.reconcile_marks(cx);
        app.init_tool_dock(window, cx);
        let active = app.active_ws.clone();
        app.activate_workspace(&active, window, cx);
        app.record_last_session();
        app
    }

    /// A window that adopts one live workspace from another window ("move to
    /// new window"). The shells, editors and backend move with the `Space`;
    /// only their subscriptions are re-created in this window's context.
    #[allow(clippy::too_many_arguments)]
    fn new_handover(
        window: &mut Window,
        cx: &mut Context<Self>,
        workspaces: WorkspaceSet,
        layouts: LayoutStore,
        workspaces_path: PathBuf,
        layouts_path: PathBuf,
        remote: Option<RemoteWindow>,
        hidden: HashSet<String>,
        space: Space,
        space_id: String,
        server_sessions: ServerSessionRegistry,
    ) -> Self {
        let mut app = Self::assemble(
            window,
            cx,
            workspaces,
            layouts,
            workspaces_path,
            layouts_path,
            remote,
        );
        app.server_sessions = server_sessions;
        // This window lists only the workspace it received; the rest of the
        // shared registry is hidden from its sidebar but stays in its set so
        // the merge never deletes them.
        app.hidden_workspaces = hidden;
        app.active_ws = space_id.clone();
        app.spaces.insert(space_id.clone(), space);
        if let Some(space) = app.spaces.get_mut(&space_id) {
            Self::resubscribe_space(space, &space_id, window, cx);
        }
        // A workspace that was never opened has no tabs; do not hand over an
        // empty window.
        if app
            .current_space()
            .is_none_or(|space| space.layout.tabs.is_empty())
        {
            app.create_terminal_tab(None, window, cx);
        }
        app.reconcile_marks(cx);
        // The moved panes carry their old window's visibility; the new window
        // must recompute it or a hidden pane's session stays frame-paused and
        // the inherited active tab paints blank.
        app.sync_pane_visibility(cx);
        app.init_tool_dock(window, cx);
        app.refresh_tool_panels(cx);
        if app.tool_visible {
            app.restart_files_watcher(window, cx);
            app.reload_files(window, cx);
            app.refresh_git(cx);
        }
        app.focus_active_tab(window, cx);
        app.record_last_session();
        app
    }

    /// A remote window that adopts one whole host from another window ("move
    /// host to a new window"). Every live session, view, editor buffer and the
    /// control channel move with the `HostState`; nothing reconnects.
    fn new_host_handover(
        window: &mut Window,
        cx: &mut Context<Self>,
        identity: HostIdentity,
        state: HostState,
    ) -> Self {
        let HostState {
            remote,
            workspaces,
            active_ws,
            spaces,
            layouts,
            workspaces_path,
            layouts_path,
            workspaces_baseline: _,
            hidden_workspaces,
            session_manual_order,
            removed_layouts,
            pending_session,
            server_sessions,
        } = state;
        let mut app = Self::assemble(
            window,
            cx,
            workspaces,
            layouts,
            workspaces_path,
            layouts_path,
            remote,
        );
        app.server_sessions = server_sessions;
        // A disconnected host has no `remote`, but the window is still a
        // remote window for the rest of its life.
        app.remote_window = true;
        app.active_host = Some(identity.clone());
        app.host_order = vec![identity.id()];
        app.active_ws = active_ws.clone();
        app.spaces = spaces;
        app.hidden_workspaces = hidden_workspaces;
        app.session_manual_order = session_manual_order;
        app.removed_layouts = removed_layouts;
        app.pending_session = pending_session;
        for (id, space) in app.spaces.iter_mut() {
            Self::resubscribe_space(space, id, window, cx);
        }
        app.reconcile_marks(cx);
        app.init_tool_dock(window, cx);
        app.activate_workspace(&active_ws, window, cx);
        app.refresh_tool_panels(cx);
        app.sync_pane_visibility(cx);
        app.focus_active_tab(window, cx);
        app.record_last_session();
        app
    }

    fn assemble(
        window: &mut Window,
        cx: &mut Context<Self>,
        workspaces: WorkspaceSet,
        layouts: LayoutStore,
        workspaces_path: PathBuf,
        layouts_path: PathBuf,
        remote: Option<RemoteWindow>,
    ) -> Self {
        let active_ws = workspaces.active_id().unwrap_or_default().to_string();
        let commit_message =
            cx.new(|cx| InputState::new(window, cx).placeholder(tr("提交信息（Enter 提交）")));
        let commit_sub = cx.subscribe_in(
            &commit_message,
            window,
            |this, _input, event: &InputEvent, window, cx| {
                if matches!(event, InputEvent::PressEnter { .. }) {
                    this.commit_git(false, window, cx);
                }
            },
        );
        let update_channel = cx.global::<Prefs>().update_source;
        let update_channel_select = cx.new(|cx| {
            SelectState::new(
                SearchableVec::new(vec!["GitHub", "Gitee"]),
                Some(IndexPath::new(match update_channel {
                    updates::UpdateSource::Github => 0,
                    updates::UpdateSource::Gitee => 1,
                })),
                window,
                cx,
            )
        });
        let terminal_title_button_editor = cx.new(|cx| TerminalTitleButtonEditor::new(cx));
        let update_channel_sub = cx.subscribe(
            &update_channel_select,
            |this, _, event: &SelectEvent<SearchableVec<&'static str>>, cx| {
                let SelectEvent::Confirm(Some(value)) = event else {
                    return;
                };
                this.set_update_source(
                    if value.eq_ignore_ascii_case("github") {
                        updates::UpdateSource::Github
                    } else {
                        updates::UpdateSource::Gitee
                    },
                    cx,
                );
            },
        );
        let prefs_sub = cx.observe_global::<Prefs>(|this, cx| this.apply_prefs(cx));
        // External edits are noticed when the user returns to the window, not
        // by a watcher; stat is cheap and only the active workspace is read.
        let activation_sub = cx.observe_window_activation(window, |this, window, cx| {
            if window.is_window_active() {
                // Focus is the authoritative "last active window" signal; a
                // restoring window writes nothing until it resolves.
                if this.touch_active_workspace() {
                    this.schedule_workspace_save(cx);
                }
                this.record_last_session();
                this.check_open_editors(window, cx);
            } else if matches!(
                cx.global::<Prefs>().auto_save,
                prefs::AutoSaveMode::OnWindowChange
            ) {
                this.autosave_all_editors(window, cx);
            }
        });
        let app_quit_sub = cx.on_app_quit(|this, cx| {
            this.kill_all_sessions(cx);
            std::future::ready(())
        });
        let workspaces_baseline = workspaces.clone();
        let remote_window = remote.is_some();
        let active_host = remote.as_ref().map(HostIdentity::from_remote);
        let host_order: Vec<String> = active_host
            .as_ref()
            .map(|host| vec![host.id()])
            .unwrap_or_default();

        let mut app = Self {
            workspaces,
            active_ws,
            spaces: HashMap::new(),
            layouts: layouts.clone(),
            workspaces_path,
            layouts_path,
            last_session_path: prefs::last_session_path(),
            #[cfg(test)]
            test_state_dir: None,
            remote,
            active_host,
            hosts: HashMap::new(),
            host_reconnecting: HashSet::new(),
            host_order,
            collapsed_hosts: HashSet::new(),
            remote_window,
            active_host_error: None,
            host_generation: 0,
            server_sessions: ServerSessionRegistry::new(),
            root_focus: cx.focus_handle(),
            settings_focus: cx.focus_handle().tab_stop(false),
            window_id: window.window_handle().window_id(),
            tool_panels: Vec::new(),
            pane_docks: HashMap::new(),
            pty_resize_hold: false,
            pty_resize_hold_refreshed: Instant::now(),
            tool_tab: ToolKind::Files,
            tool_width: layouts.tool.width,
            tool_visible: layouts.tool.visible,
            files_watcher: None,
            files_watcher_workspace: None,
            files_watcher_stop: None,
            server_events_stop: None,
            server_events_generation: 0,
            watcher_generation: 0,
            files_generation: 0,
            workspace_marks: HashMap::new(),
            tab_marks: HashMap::new(),
            session_marks: HashMap::new(),
            sessions_show_all: false,
            session_sort_mode: SessionSortMode::Default,
            session_manual_order: Vec::new(),
            sidebar_collapsed: false,
            sidebar_drop_target: None,
            tab_layout_drop: None,
            pane_tab_drop: None,
            sidebar_width: layouts.sidebar.width,
            search_generation: 0,
            search_cancel: None,
            file_clipboard: None,
            prompt: None,
            _prompt_sub: None,
            pending_workspace_group: None,
            commit_message,
            workspaces_baseline,
            hidden_workspaces: HashSet::new(),
            removed_layouts: Vec::new(),
            palette: None,
            palette_open: false,
            palette_remote_path: RemotePaletteLookup::default(),
            settings_open: false,
            settings_page: 0,
            settings_generation: 0,
            settings_nav: None,
            settings_search_focus: None,
            settings_focus_goal: SettingsFocusGoal::Search,
            settings_focus_applied: None,
            agent_views: Vec::new(),
            agents_scanning: false,
            update_check: UpdateCheck::Idle,
            update_generation: 0,
            update_channel_select,
            _update_channel_sub: update_channel_sub,
            update_download: UpdateDownload::Idle,
            update_download_generation: 0,
            recording_shortcut: None,
            terminal_title_button_editor,
            _shortcut_interceptor: None,
            shell_overlay: None,
            add_ws_open: false,
            add_ws_input: None,
            add_ws_recent: RecentStore::default(),
            remote_picker: RemotePicker::default(),
            ssh_form: None,
            ssh_generation: 0,
            startup_remote: None,
            startup_generation: 0,
            startup_started: false,
            git_generation: 0,
            workspace_git_ticket: 0,
            workspace_save_ticket: 0,
            workspace_save_pending: false,
            pending_close: None,
            pending_window_close: false,
            pending_install: None,
            pending_session: None,
            pending_deferred_activation: None,
            _add_ws_sub: None,
            _commit_sub: commit_sub,
            _prefs_sub: prefs_sub,
            _activation_sub: activation_sub,
            _app_quit_sub: app_quit_sub,
            last_window_size_check: Instant::now(),
            last_window_size: None,
            last_window_save: Instant::now(),
            frame_budget: FrameBudget::default(),
            motion_degraded: false,
            next_id: 1,
        };
        let shortcut_app = cx.entity().downgrade();
        app._shortcut_interceptor = Some(cx.intercept_keystrokes(move |event, window, cx| {
            let event_window = window.window_handle().window_id();
            let _ = shortcut_app.update(cx, |this, cx| {
                if this.window_id == event_window
                    && this.intercept_shortcut(&event.keystroke, window, cx)
                {
                    cx.stop_propagation();
                }
            });
        }));
        app.install_close_guard(window, cx);
        if cx.global::<Prefs>().auto_check_updates
            && !AUTO_UPDATE_CHECK_STARTED.swap(true, Ordering::SeqCst)
        {
            app.check_updates(window, false, cx);
        }
        app
    }

    fn is_remote(&self) -> bool {
        self.remote_window
    }

    /// Keep the native close button from closing the window behind the user's
    /// back. Every close asks first; the dialog also lists dirty editors and
    /// running terminals in any workspace or host owned by this window so the
    /// user knows what will be discarded or terminated.
    fn install_close_guard(&self, window: &mut Window, cx: &mut Context<Self>) {
        let view = cx.entity().downgrade();
        window.on_window_should_close(cx, move |window, cx| {
            view.update(cx, |this, cx| {
                // A restore window is a loading screen that replaces itself.
                if this.startup_remote.is_some() {
                    return true;
                }
                // The native close callback can fire again while the
                // confirmation is open. Keep the window open until the user
                // chooses a button.
                if this.pending_window_close {
                    return false;
                }
                // Never stack this confirmation over another modal decision.
                // Closing again after that modal is gone will retry.
                if window.has_active_dialog(cx) {
                    return false;
                }
                let titles = this.dirty_editor_titles(cx);
                let running_terminals = this.running_terminal_count(cx);
                this.pending_window_close = true;
                let view = cx.entity().downgrade();
                window.defer(cx, move |window, cx| {
                    let _ = view.update(cx, |this, cx| {
                        this.confirm_window_close(titles, running_terminals, window, cx);
                    });
                });
                cx.notify();
                false
            })
            .unwrap_or(true)
        });
    }

    fn running_terminal_count(&self, cx: &App) -> usize {
        self.spaces
            .values()
            .chain(
                self.hosts
                    .values()
                    .flat_map(|slot| slot.state.spaces.values()),
            )
            .flat_map(|space| space.panes.values())
            .filter_map(PaneItem::terminal)
            .filter(|terminal| terminal.read(cx).has_running_process())
            .count()
    }

    fn dirty_editor_titles(&self, cx: &App) -> Vec<SharedString> {
        let mut titles = Vec::new();
        for space in self.spaces.values() {
            titles.extend(
                space
                    .panes
                    .values()
                    .filter_map(PaneItem::editor)
                    .filter(|editor| editor.read(cx).is_dirty())
                    .map(|editor| editor.read(cx).title()),
            );
        }
        for slot in self.hosts.values() {
            for space in slot.state.spaces.values() {
                titles.extend(
                    space
                        .panes
                        .values()
                        .filter_map(PaneItem::editor)
                        .filter(|editor| editor.read(cx).is_dirty())
                        .map(|editor| editor.read(cx).title()),
                );
            }
        }
        titles
    }

    fn confirm_window_close(
        &mut self,
        titles: Vec<SharedString>,
        running_terminals: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let body = window_close_body(&titles, running_terminals);
        let title = window_close_title(&titles, running_terminals);
        let installing = self.pending_install.is_some();
        let confirm = window_close_confirm_label(&titles, running_terminals, installing);
        let last_window = cx.windows().len() <= 1;
        let view = cx.entity().downgrade();
        window.open_dialog(cx, move |dialog, _window, _cx| {
            let view = view.clone();
            let cancel = view.clone();
            let discard = view.clone();
            let dialog = dialog.title(title.clone()).w(px(520.0));
            let dialog = if body.is_empty() {
                dialog
            } else {
                dialog.child(Label::new(body.clone()).text_sm())
            };
            dialog
                .footer(
                    DialogFooter::new()
                        .child(
                            Button::new("v1-window-close-cancel")
                                .label(tr("取消"))
                                .on_click(move |_, window, cx| {
                                    let _ = cancel.update(cx, |this, cx| {
                                        this.clear_pending_window_close(cx);
                                    });
                                    window.close_dialog(cx);
                                }),
                        )
                        .child(
                            Button::new("v1-window-close-discard")
                                .danger()
                                .label(confirm.clone())
                                .on_click(move |_, window, cx| {
                                    window.close_dialog(cx);
                                    let pending_install = discard
                                        .update(cx, |this, _| {
                                            this.pending_window_close = false;
                                            this.pending_install.take()
                                        })
                                        .ok()
                                        .flatten();
                                    if let Some(path) = pending_install {
                                        let _ = discard.update(cx, |this, cx| {
                                            this.launch_downloaded_update(path, window, cx);
                                        });
                                    } else {
                                        let _ = discard.update(cx, |this, cx| {
                                            this.kill_all_sessions(cx);
                                        });
                                        window.defer(cx, move |window, cx| {
                                            window.remove_window();
                                            if last_window {
                                                cx.quit();
                                            }
                                        });
                                    }
                                }),
                        ),
                )
                .on_close(move |_, _, cx| {
                    let _ = view.update(cx, |this, cx| {
                        this.clear_pending_window_close(cx);
                    });
                })
        });
    }

    /// Release the native-close guard after the confirmation is dismissed so
    /// the next close request opens a fresh dialog instead of being ignored.
    fn clear_pending_window_close(&mut self, cx: &mut Context<Self>) {
        if self.pending_window_close {
            self.pending_window_close = false;
            self.pending_install = None;
            cx.notify();
        }
    }

    fn config_for_saved_login(host: &str, port: u16, saved: SavedLogin) -> SshConfig {
        SshConfig {
            host: host.to_string(),
            port,
            user: saved.user,
            auth: match saved.auth {
                SavedLoginAuth::Password(password) => {
                    SshAuth::Password(SecretString::new(password))
                }
                SavedLoginAuth::Key { path, passphrase } => SshAuth::Key {
                    path,
                    passphrase: passphrase.map(SecretString::new),
                },
                SavedLoginAuth::OneKey { password, .. } => {
                    SshAuth::Password(SecretString::new(password))
                }
            },
            cols: crate::remote::DEFAULT_COLS,
            rows: crate::remote::DEFAULT_ROWS,
            scrollback: crate::remote::SCROLLBACK,
            accept_unknown_host_key: saved.accept_unknown_host_key,
            known_hosts_path: None,
            known_hosts_fallback_path: Some(prefs::known_hosts_fallback()),
            inactivity_timeout: None,
            max_transports: cob_ssh::DEFAULT_MAX_TRANSPORTS,
            idle_transport_timeout: cob_ssh::DEFAULT_IDLE_TRANSPORT_TIMEOUT,
        }
    }

    // -- workspaces ------------------------------------------------------

    /// Write this window's workspace changes over a fresh read of the file.
    ///
    /// A second window (including one opened by "move to new window") keeps
    /// its own workspaces and groups because only the difference from
    /// `workspaces_baseline` is applied.
    fn save_workspaces(&mut self) {
        self.workspace_save_pending = false;
        if self.workspaces_path.as_os_str().is_empty() {
            return;
        }
        match self
            .workspaces
            .save_merging(&self.workspaces_path, &self.workspaces_baseline)
        {
            Ok(()) => self.workspaces_baseline = self.workspaces.clone(),
            Err(error) => log::warn!("1.0 workspaces: save failed: {error}"),
        }
    }

    /// Toggle plain terminal sessions in one workspace's sidebar section.
    /// Agent sessions remain visible; the choice is persisted in
    /// `workspaces.json`.
    fn toggle_workspace_terminals(&mut self, id: &str, cx: &mut Context<Self>) {
        let Some(show) = self
            .workspaces
            .get(id)
            .map(|workspace| workspace.show_terminals)
        else {
            return;
        };
        if !self.workspaces.set_show_terminals(id, !show) {
            return;
        }
        self.save_workspaces();
        cx.notify();
    }

    fn activate_workspace(&mut self, id: &str, window: &mut Window, cx: &mut Context<Self>) {
        // An offline remote workspace has no pane runtime. Only the host row
        // may reconnect it; a workspace click or shortcut must not turn into a
        // second connection path.
        if self.is_remote() && !self.remote_connected() {
            return;
        }
        if !self.workspaces.activate(id) {
            return;
        }
        let previous_ws = self.active_ws.clone();
        let now = unix_now_secs();
        let ttl_days = u64::from(cx.global::<Prefs>().workspace_session_idle_days.max(1));
        let ttl_secs = ttl_days.saturating_mul(86_400);
        // The workspace that was active until now was in use, so switching away
        // must not make it look idle since its original opening.
        if !previous_ws.is_empty() && previous_ws != id {
            self.workspaces.touch_opened(&previous_ws, now);
        }
        let live_active = previous_ws == id && self.spaces.contains_key(id);
        let last_opened = self
            .workspaces
            .get(id)
            .map(Workspace::last_opened_at)
            .unwrap_or(0);
        let expired = !live_active && last_opened > 0 && now.saturating_sub(last_opened) > ttl_secs;
        let workspace_name = self
            .workspaces
            .get(id)
            .map(|workspace| workspace.name.clone())
            .unwrap_or_default();
        let reclaimed = if expired {
            self.reclaim_expired_workspace_sessions(id, cx)
        } else {
            0
        };
        self.workspaces.mark_opened(id, now);
        self.stop_files_watcher();
        self.active_ws = id.to_string();
        if previous_ws != self.active_ws {
            self.cancel_search();
        }
        // Clicking through workspaces must not fsync `workspaces.json` per
        // click; only the workspace the user settles on is written.
        self.schedule_workspace_save(cx);
        self.ensure_space(id, window, cx);
        let files_unloaded = self
            .current_space()
            .is_some_and(|space| !space.files.children.contains_key(""));
        // A disconnected remote host has no space and must not open a tab; its
        // saved layout is replayed after the reconnect.
        let needs_tab = self
            .current_space()
            .is_none_or(|space| space.layout.tabs.is_empty());
        if needs_tab && (!self.is_remote() || self.remote_connected()) {
            self.create_terminal_tab(None, window, cx);
        }
        // A previous SFTP handshake may have failed or been dropped while the
        // workspace was in the background; opening it retries the backend.
        if self.is_remote()
            && let Some(root) = self
                .current_space()
                .filter(|space| space.backend.is_none())
                .and_then(|space| space.remote_root.clone())
        {
            let ws_id = self.active_ws.clone();
            self.connect_remote_backend(ws_id, root, window, cx);
        }
        // The dock owns all file-system loading. Start listening before the
        // first listing so a write between the snapshot and the watcher
        // registration is still observed.
        if self.tool_visible {
            self.restart_files_watcher(window, cx);
        }
        // The watcher only reports changes from this point on, so a tree that
        // was loaded before this workspace went to the background can be stale
        // from the time it was inactive. Re-list the root and loaded expansions
        // after registering the watcher so changes during the switch are still
        // observed.
        if self.tool_visible && (files_unloaded || previous_ws != self.active_ws) {
            self.reload_files(window, cx);
        }
        // Visiting a workspace acknowledges every finished turn in it, the way
        // 0.x treats a workspace visit; the visible pane is acknowledged again
        // by the visibility sync below.
        let terminals = self.terminals_in_active_workspace(cx);
        for terminal in terminals {
            terminal.read(cx).mark_seen();
        }
        if self.tool_visible {
            self.schedule_workspace_git_refresh(cx);
        }
        self.reconcile_marks(cx);
        self.sync_pane_visibility(cx);
        self.focus_active_tab(window, cx);
        // Each workspace keeps its own SEARCH box, mode, toggles and rows.
        self.refresh_tool_panels(cx);
        if reclaimed > 0 {
            self.persist_layouts(cx);
            window.push_notification(
                Notification::info(tr_args(
                    "工作区「{name}」超过 {days} 天未打开，已回收 {count} 个远端会话并恢复布局",
                    &[
                        ("name", workspace_name),
                        ("days", ttl_days.to_string()),
                        ("count", reclaimed.to_string()),
                    ],
                )),
                cx,
            );
        }
        cx.notify();
    }

    /// Reclaim the remote server sessions of one idle workspace before its
    /// layout is restored. Identity records are stripped from the saved layout
    /// so restored terminal panes start fresh sessions instead of attaching.
    fn reclaim_expired_workspace_sessions(&mut self, id: &str, cx: &mut Context<Self>) -> usize {
        let mut ids = Vec::new();
        if let Some(stored) = self.layouts.workspaces.get_mut(id) {
            for record in stored.panes.values_mut() {
                if let Some(identity) = record.server_session.take() {
                    ids.push(identity.session_id);
                }
            }
        }
        if let Some(space) = self.spaces.remove(id) {
            for record in space.deferred_remote_terminals.values() {
                if let Some(identity) = record.server_session.as_ref() {
                    ids.push(identity.session_id.clone());
                }
            }
            for pending in space.pending_remote_panes.values() {
                if let Some(identity) = pending.record().server_session.as_ref() {
                    ids.push(identity.session_id.clone());
                }
            }
            let terminals: Vec<Entity<TerminalPane>> = space
                .panes
                .values()
                .filter_map(PaneItem::terminal)
                .cloned()
                .collect();
            for terminal in &terminals {
                if let Some((session_id, _)) = terminal.read(cx).server_session_identity() {
                    ids.push(session_id.to_string());
                }
            }
            for terminal in terminals {
                terminal.update(cx, |pane, cx| pane.kill(cx));
            }
        }
        self.server_sessions.remove_workspace(id);
        ids.sort();
        ids.dedup();
        let count = ids.len();
        self.close_server_sessions_by_id(ids);
        count
    }

    /// Explicitly close server sessions that have no live pane handle (for
    /// example a reclaimed persisted session or a removed deferred pane).
    fn close_server_sessions_by_id(&self, ids: Vec<String>) {
        self.close_server_sessions_on(self.remote.as_ref(), ids);
    }

    fn close_server_sessions_on(&self, remote: Option<&RemoteWindow>, ids: Vec<String>) {
        if ids.is_empty() {
            return;
        }
        let Some(remote) = remote.cloned() else {
            log::warn!(
                "1.0 remote: no connected host to close {} reclaimed session(s)",
                ids.len()
            );
            return;
        };
        crate::runtime::runtime().spawn(async move {
            match crate::remote_server::connect_server_client(&remote.control, &remote.home).await {
                Ok(client) => {
                    for session_id in ids {
                        match client.session_close(&session_id).await {
                            Ok(_) => {
                                log::info!("1.0 remote: closed reclaimed session {session_id}")
                            }
                            Err(error) => log::warn!(
                                "1.0 remote: closing reclaimed session {session_id} failed: {error}"
                            ),
                        }
                    }
                }
                Err(error) => log::warn!(
                    "1.0 remote: cannot close reclaimed sessions after reconnect: {error:#}"
                ),
            }
        });
    }

    /// Refresh the active workspace's idle-retention timestamp.
    fn touch_active_workspace(&mut self) -> bool {
        if self.active_ws.is_empty() {
            return false;
        }
        self.workspaces
            .touch_opened(&self.active_ws, unix_now_secs())
    }

    /// Collect persisted server session ids from panes that have no live
    /// terminal entity yet (deferred or pending remote-pane records).
    fn collect_remote_close_ids(space: &Space, ids: &mut Vec<String>) {
        for record in space.deferred_remote_terminals.values() {
            if let Some(identity) = record.server_session.as_ref() {
                ids.push(identity.session_id.clone());
            }
        }
        for pending in space.pending_remote_panes.values() {
            if let Some(identity) = pending.record().server_session.as_ref() {
                ids.push(identity.session_id.clone());
            }
        }
    }

    /// Persist the active workspace once switching has settled. Any other
    /// save in between already wrote the same state, so a late one is a
    /// harmless rewrite.
    fn schedule_workspace_save(&mut self, cx: &mut Context<Self>) {
        self.workspace_save_ticket = self.workspace_save_ticket.wrapping_add(1);
        self.workspace_save_pending = true;
        let ticket = self.workspace_save_ticket;
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(WORKSPACE_SAVE_DELAY).await;
            let _ = this.update(cx, |this, _cx| {
                if this.workspace_save_ticket == ticket && this.workspace_save_pending {
                    this.save_workspaces();
                }
            });
        })
        .detach();
    }

    /// Refresh Git for the workspace just opened once the user has stopped
    /// switching. The cached status stays visible meanwhile.
    fn schedule_workspace_git_refresh(&mut self, cx: &mut Context<Self>) {
        self.workspace_git_ticket = self.workspace_git_ticket.wrapping_add(1);
        let ticket = self.workspace_git_ticket;
        cx.spawn(async move |this, cx| {
            cx.background_executor()
                .timer(WORKSPACE_GIT_REFRESH_DELAY)
                .await;
            let _ = this.update(cx, |this, cx| {
                if this.workspace_git_ticket == ticket && this.tool_visible {
                    this.refresh_git(cx);
                }
            });
        })
        .detach();
    }

    /// Every terminal pane in the active workspace, across all its tabs.
    fn terminals_in_active_workspace(&self, _cx: &App) -> Vec<Entity<TerminalPane>> {
        self.current_space()
            .map(|space| {
                space
                    .panes
                    .values()
                    .filter_map(PaneItem::terminal)
                    .cloned()
                    .collect()
            })
            .unwrap_or_default()
    }

    fn ensure_space(&mut self, id: &str, window: &mut Window, cx: &mut Context<Self>) {
        if self.spaces.contains_key(id) {
            return;
        }
        if self.is_remote() {
            // A disconnected host keeps its workspaces and layouts but opens
            // no panes: every remote pane needs a live authenticated channel.
            if !self.remote_connected() {
                return;
            }
            let Some(root) = self
                .workspaces
                .get(id)
                .and_then(|workspace| workspace.remote_root().map(str::to_string))
            else {
                return;
            };
            let mut space = Space::new_remote(window, cx, id.to_string(), root.clone());
            if let Some(stored) = self.layouts.workspaces.get(id).cloned() {
                self.restore_space_layout(&mut space, id, stored, window, cx);
            }
            self.spaces.insert(id.to_string(), space);
            self.connect_remote_backend(id.to_string(), root, window, cx);
            return;
        }
        let Some(root) = self
            .workspaces
            .get(id)
            .and_then(|workspace| workspace.local_root().map(Path::to_path_buf))
        else {
            return;
        };
        let Some(mut space) = Space::new_local(window, cx, id.to_string(), root.clone()) else {
            window.push_notification(
                Notification::error(tr_args(
                    "无法打开工作区 {path}",
                    &[("path", root.display().to_string())],
                )),
                cx,
            );
            return;
        };
        if let Some(stored) = self.layouts.workspaces.get(id).cloned() {
            self.restore_space_layout(&mut space, id, stored, window, cx);
        }
        self.spaces.insert(id.to_string(), space);
    }

    /// Resolve the workspace's SFTP backend and load the FILES root. Results
    /// are dropped when another workspace took over while the channel opened.
    fn connect_remote_backend(
        &mut self,
        ws_id: String,
        root: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(remote) = self.remote.clone() else {
            return;
        };
        if !remote.control.is_connected_now() {
            return;
        }
        let control = remote.control.clone();
        let home = remote.home.clone();
        let Some(space) = self.spaces.get_mut(&ws_id) else {
            return;
        };
        if space.backend.is_some() || space.backend_connecting {
            return;
        }
        space.backend_connecting = true;
        let host_generation = self.host_generation;
        // Connecting opens an SSH probe or SFTP channel with
        // `tokio::time::timeout`, which panics on GPUI's executor (no Tokio
        // reactor). The connect runs on the process runtime and only its
        // result comes back here.
        let connect_root = root.clone();
        let (tx, rx) = async_channel::bounded(1);
        crate::runtime::runtime().spawn(async move {
            let _ = tx
                .send(crate::remote_server::connect_backend(control, connect_root, home).await)
                .await;
        });
        cx.spawn_in(window, async move |this, cx| {
            let Ok(connected) = rx.recv().await else {
                return;
            };
            let backend = match connected {
                Ok(backend) => backend,
                Err(error) => {
                    let sftp_fallback = matches!(error, ConnectBackendError::Sftp(_));
                    let message = format!("{error}");
                    let _ = this.update_in(cx, |this, window, cx| {
                        if this.host_generation != host_generation {
                            return;
                        }
                        let pending = {
                            let Some(space) = this.spaces.get_mut(&ws_id) else {
                                return;
                            };
                            space.backend_connecting = false;
                            if sftp_fallback {
                                space.remote_shell_fallback = true;
                                space.remote_backend_error = None;
                            } else {
                                space.remote_backend_error = Some(message.clone());
                            }
                            pending_remote_terminals(space)
                        };
                        if sftp_fallback {
                            for pane in pending {
                                pane.update(cx, |pane, cx| pane.attach_sftp_backend(cx));
                            }
                        } else {
                            let pane_error: SharedString =
                                tr_args("连接失败：{error}", &[("error", message.clone())]).into();
                            for pane in pending {
                                pane.update(cx, |pane, cx| {
                                    pane.backend_failed(pane_error.clone(), cx);
                                });
                            }
                        }
                        window.push_notification(
                            Notification::error(tr_args(
                                "无法打开远程工作区 {root}：{error}",
                                &[("root", root.to_string()), ("error", message)],
                            )),
                            cx,
                        );
                    });
                    return;
                }
            };
            let _ = this.update_in(cx, |this, window, cx| {
                if this.host_generation != host_generation {
                    return;
                }
                let (pending, server_client) = {
                    let Some(space) = this.spaces.get_mut(&ws_id) else {
                        return;
                    };
                    space.backend_connecting = false;
                    space.remote_backend_error = None;
                    space.remote_shell_fallback = false;
                    space.backend = Some(backend);
                    let server_client = space
                        .backend
                        .as_ref()
                        .and_then(Backend::server)
                        .map(ServerFs::client);
                    (pending_remote_terminals(space), server_client)
                };
                if let Some(client) = server_client {
                    for pane in pending {
                        pane.update(cx, |pane, cx| {
                            pane.attach_server_backend(client.clone(), cx)
                        });
                    }
                } else {
                    for pane in pending {
                        pane.update(cx, |pane, cx| pane.attach_sftp_backend(cx));
                    }
                }
                this.restore_pending_remote_panes(&ws_id, window, cx);
                this.restart_files_watcher(window, cx);
                if this.tool_visible {
                    this.reload_files(window, cx);
                    this.refresh_git(cx);
                } else {
                    this.refresh_tool_panels(cx);
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn restore_pending_remote_panes(
        &mut self,
        ws_id: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let host_generation = self.host_generation;
        let Some(space) = self.spaces.get_mut(ws_id) else {
            return;
        };
        let Some(backend) = space.backend.clone() else {
            return;
        };
        let pending = std::mem::take(&mut space.pending_remote_panes);
        let mut persist_now = true;
        for (pane_id, pending) in pending {
            if space.layout.pane_tab(&pane_id).is_none() {
                continue;
            }
            match pending {
                PendingRemotePane::Diff(record) => {
                    let diff = if let Some(revision) = record.commit.clone() {
                        cx.new(|cx| DiffPane::new_commit(backend.clone(), revision, window, cx))
                    } else {
                        let path = record.path.clone().unwrap_or_default();
                        let orig_path = record.orig_path.clone();
                        let staged = record.staged.unwrap_or(false);
                        cx.new(|cx| {
                            DiffPane::new(backend.clone(), path, orig_path, staged, window, cx)
                        })
                    };
                    let title = diff.read(cx).title();
                    if let Some(tab_id) = space.layout.pane_tab(&pane_id).map(|tab| tab.id.clone())
                    {
                        space.layout.rename_tab(&tab_id, title.as_ref());
                    }
                    Self::install_diff(space, pane_id, diff, window, cx);
                }
                PendingRemotePane::Comparison(record) => {
                    let left_path = record.orig_path.clone().unwrap_or_default();
                    let right_path = record.path.clone().unwrap_or_default();
                    let diff = cx.new(|cx| {
                        DiffPane::new_comparison(backend.clone(), left_path, right_path, window, cx)
                    });
                    let title = diff.read(cx).title();
                    if let Some(tab_id) = space.layout.pane_tab(&pane_id).map(|tab| tab.id.clone())
                    {
                        space.layout.rename_tab(&tab_id, title.as_ref());
                    }
                    Self::install_diff(space, pane_id, diff, window, cx);
                }
                PendingRemotePane::Editor(record) => {
                    persist_now = false;
                    let path = record.path.clone().unwrap_or_default();
                    // Keep the record pending until the read settles: another
                    // layout write while the SFTP read is in flight must still
                    // describe this tab as a file, not a terminal.
                    space
                        .pending_remote_panes
                        .insert(pane_id.clone(), PendingRemotePane::Editor(record));
                    let reply = backend.read_file(&path);
                    let ws_id = ws_id.to_string();
                    let pane_id_for_task = pane_id.clone();
                    let backend_for_task = backend.clone();
                    let path_for_task = path.clone();
                    cx.spawn_in(window, async move |this, cx| {
                        let mut result = reply.resolve().await;
                        if let Ok(content) = &mut result {
                            cache_remote_image(&backend_for_task, &path_for_task, content).await;
                        }
                        let _ = this.update_in(cx, |this, window, cx| {
                            if this.host_generation != host_generation {
                                return;
                            }
                            let remote = this.remote.clone();
                            let registry = this.server_sessions.clone();
                            let Some(space) = this.spaces.get_mut(&ws_id) else {
                                return;
                            };
                            if space.layout.pane_tab(&pane_id_for_task).is_none() {
                                return;
                            }
                            match result {
                                Ok(content) => {
                                    space.pending_remote_panes.remove(&pane_id_for_task);
                                    let editor = cx.new(|cx| {
                                        EditorPane::new(window, cx, &content, backend_for_task)
                                    });
                                    editor.update(cx, |editor, cx| {
                                        editor.prefetch_remote_markdown_images(cx);
                                    });
                                    let title = editor.read(cx).title();
                                    let pane_id_for_install = pane_id_for_task.clone();
                                    Self::install_editor(
                                        space,
                                        pane_id_for_install,
                                        editor,
                                        window,
                                        cx,
                                    );
                                    if let Some(tab_id) = space
                                        .layout
                                        .tabs
                                        .iter()
                                        .find(|tab| tab.contains(&pane_id_for_task))
                                        .map(|tab| tab.id.clone())
                                    {
                                        space.layout.rename_tab(&tab_id, title.as_ref());
                                    }
                                }
                                Err(error) => {
                                    window.push_notification(
                                        Notification::error(tr_args(
                                            "无法恢复远程文件 {path}：{error}",
                                            &[
                                                ("path", path_for_task.to_string()),
                                                ("error", error.to_string()),
                                            ],
                                        )),
                                        cx,
                                    );
                                    if let Some(remote) = remote {
                                        let context = remote_pane_context_from(
                                            space, &remote, &registry, &ws_id,
                                        );
                                        space.pending_remote_panes.remove(&pane_id_for_task);
                                        let start = space.remote_root.clone();
                                        Self::install_remote_terminal(
                                            space,
                                            pane_id_for_task,
                                            context,
                                            start,
                                            None,
                                            window,
                                            cx,
                                        );
                                    }
                                }
                            }
                            this.sync_pane_visibility(cx);
                            this.persist_layouts(cx);
                            cx.notify();
                        });
                    })
                    .detach();
                }
            }
        }
        self.sync_pane_visibility(cx);
        if persist_now {
            self.persist_layouts(cx);
        }
        cx.notify();
    }

    fn current_space(&self) -> Option<&Space> {
        self.spaces.get(&self.active_ws)
    }

    fn current_space_mut(&mut self) -> Option<&mut Space> {
        self.spaces.get_mut(&self.active_ws)
    }

    // -- workspace management --------------------------------------------

    fn begin_rename_tab(
        &mut self,
        tab_id: &str,
        title: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.open_prompt(
            PromptKind::RenameTab {
                tab_id: tab_id.to_string(),
            },
            tr("重命名标签"),
            tr("标签名称"),
            title.to_string(),
            window,
            cx,
        );
        if let Some(prompt) = &self.prompt {
            prompt
                .input
                .update(cx, |state, cx| state.select_all(window, cx));
        }
    }

    fn begin_rename_pane(
        &mut self,
        pane_id: &str,
        title: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.open_prompt(
            PromptKind::RenamePane {
                pane_id: pane_id.to_string(),
            },
            tr("重命名终端"),
            tr("终端名称"),
            title.to_string(),
            window,
            cx,
        );
        if let Some(prompt) = &self.prompt {
            prompt
                .input
                .update(cx, |state, cx| state.select_all(window, cx));
        }
    }

    fn begin_rename_workspace(&mut self, id: &str, window: &mut Window, cx: &mut Context<Self>) {
        let Some(name) = self
            .workspaces
            .get(id)
            .map(|workspace| workspace.name.clone())
        else {
            return;
        };
        self.open_prompt(
            PromptKind::RenameWorkspace { id: id.to_string() },
            tr("重命名工作区"),
            tr("工作区名称"),
            name,
            window,
            cx,
        );
    }

    fn begin_new_group(
        &mut self,
        member: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.open_prompt(
            PromptKind::NewGroup { member },
            tr("新建分组"),
            tr("分组名称"),
            String::new(),
            window,
            cx,
        );
    }

    fn begin_rename_group(&mut self, id: &str, window: &mut Window, cx: &mut Context<Self>) {
        let Some(name) = self.workspaces.group(id).map(|group| group.name.clone()) else {
            return;
        };
        self.open_prompt(
            PromptKind::RenameGroup { id: id.to_string() },
            tr("重命名分组"),
            tr("分组名称"),
            name,
            window,
            cx,
        );
    }

    fn dissolve_group(&mut self, id: &str, cx: &mut Context<Self>) {
        if !self.workspaces.dissolve_group(id) {
            return;
        }
        self.save_workspaces();
        self.refresh_tool_panels(cx);
        cx.notify();
    }

    fn move_workspace_to_group(&mut self, id: &str, group_id: &str, cx: &mut Context<Self>) {
        if !self.workspaces.move_workspace_into_group(id, group_id) {
            return;
        }
        self.save_workspaces();
        self.refresh_tool_panels(cx);
        cx.notify();
    }

    fn move_workspace_out_of_group(&mut self, id: &str, cx: &mut Context<Self>) {
        if !self.workspaces.move_workspace_to_top_level(id) {
            return;
        }
        self.save_workspaces();
        self.refresh_tool_panels(cx);
        cx.notify();
    }

    fn set_sidebar_drop_target(
        &mut self,
        target: Option<SidebarDropTarget>,
        cx: &mut Context<Self>,
    ) {
        if self.sidebar_drop_target != target {
            self.sidebar_drop_target = target;
            cx.notify();
        }
    }

    fn sidebar_row_preview_for(&self, target: &SidebarRowTarget, cx: &App) -> SidebarRowPreview {
        if cx.has_active_drag() {
            sidebar_row_preview(self.sidebar_drop_target.as_ref(), target)
        } else {
            SidebarRowPreview::default()
        }
    }

    fn workspaces_on_host(&self, host_id: Option<&str>) -> Option<&WorkspaceSet> {
        match host_id {
            None => Some(&self.workspaces),
            Some(host_id) if self.active_host_id().as_deref() == Some(host_id) => {
                Some(&self.workspaces)
            }
            Some(host_id) => self.hosts.get(host_id).map(|slot| &slot.state.workspaces),
        }
    }

    fn update_workspaces_on_host(
        &mut self,
        host_id: Option<&str>,
        update: impl FnOnce(&mut WorkspaceSet) -> bool,
        cx: &mut Context<Self>,
    ) -> bool {
        let active = host_id.is_none() || self.active_host_id().as_deref() == host_id;
        if active {
            if !update(&mut self.workspaces) {
                return false;
            }
            self.save_workspaces();
            cx.notify();
            return true;
        }

        let Some(host_id) = host_id else {
            return false;
        };
        let Some(slot) = self.hosts.get_mut(host_id) else {
            return false;
        };
        if !update(&mut slot.state.workspaces) {
            return false;
        }
        let state = &mut slot.state;
        match state
            .workspaces
            .save_merging(&state.workspaces_path, &state.workspaces_baseline)
        {
            Ok(()) => state.workspaces_baseline = state.workspaces.clone(),
            Err(error) => log::warn!("1.0 background workspaces: save failed: {error}"),
        }
        cx.notify();
        true
    }

    fn move_workspace_on_host(
        &mut self,
        host_id: Option<&str>,
        workspace_id: &str,
        target_workspace_id: &str,
        after_target: bool,
        cx: &mut Context<Self>,
    ) -> bool {
        self.update_workspaces_on_host(
            host_id,
            |workspaces| workspaces.move_workspace(workspace_id, target_workspace_id, after_target),
            cx,
        )
    }

    fn move_workspace_into_group_on_host(
        &mut self,
        host_id: Option<&str>,
        workspace_id: &str,
        group_id: &str,
        cx: &mut Context<Self>,
    ) -> bool {
        self.update_workspaces_on_host(
            host_id,
            |workspaces| workspaces.move_workspace_into_group(workspace_id, group_id),
            cx,
        )
    }

    fn move_workspace_to_top_level_on_host(
        &mut self,
        host_id: Option<&str>,
        workspace_id: &str,
        cx: &mut Context<Self>,
    ) -> bool {
        self.update_workspaces_on_host(
            host_id,
            |workspaces| workspaces.move_workspace_to_top_level(workspace_id),
            cx,
        )
    }

    fn toggle_session_sort_mode(&mut self, cx: &mut Context<Self>) {
        self.session_sort_mode = match self.session_sort_mode {
            SessionSortMode::Default => SessionSortMode::Priority,
            SessionSortMode::Priority => SessionSortMode::Default,
        };
        self.sidebar_drop_target = None;
        cx.notify();
    }

    /// Keep each workspace's persisted relative order in step with a manual
    /// drag across the combined host-wide list.
    fn sync_workspace_session_orders(&mut self, keys: &[SessionKey]) -> bool {
        let workspace_ids: Vec<String> = self
            .workspaces
            .workspaces()
            .iter()
            .map(|workspace| workspace.id.clone())
            .collect();
        let mut changed = false;
        for workspace_id in workspace_ids {
            let Some(old_order) = self
                .workspaces
                .get(&workspace_id)
                .map(|workspace| workspace.session_order().to_vec())
            else {
                continue;
            };
            let mut next: Vec<String> = keys
                .iter()
                .filter(|key| key.workspace_id == workspace_id)
                .map(|key| key.pane_id.clone())
                .collect();
            for pane_id in &old_order {
                if !next.contains(pane_id) {
                    next.push(pane_id.clone());
                }
            }
            if next != old_order {
                self.workspaces.set_session_order(&workspace_id, next);
                changed = true;
            }
        }
        changed
    }

    /// Reorder session rows without moving panes in the terminal split layout.
    /// In the host-wide view rows from different workspaces share one stable
    /// manual order; in the single-workspace view the workspace's persisted
    /// order is updated as before.
    fn move_sidebar_session(
        &mut self,
        workspace_id: &str,
        pane_id: &str,
        target_workspace_id: &str,
        target_pane_id: &str,
        after_target: bool,
        cx: &mut Context<Self>,
    ) -> bool {
        if self.session_sort_mode == SessionSortMode::Priority {
            return false;
        }
        let rows = self.session_sidebar_rows_for_mode(SessionSortMode::Default, cx);
        let mut keys: Vec<SessionKey> = rows.iter().filter_map(SessionSidebarItem::key).collect();
        let source = SessionKey::new(workspace_id, pane_id);
        let target = SessionKey::new(target_workspace_id, target_pane_id);
        if !move_session_key_order(&mut keys, &source, &target, after_target) {
            return false;
        }

        if self.sessions_show_all {
            let mut manual = keys.clone();
            for previous in &self.session_manual_order {
                if !manual.contains(previous) {
                    manual.push(previous.clone());
                }
            }
            let changed = self.sync_workspace_session_orders(&keys);
            self.session_manual_order = manual;
            if changed {
                self.save_workspaces();
            }
            cx.notify();
            return true;
        }

        let Some(old_order) = self
            .workspaces
            .get(workspace_id)
            .map(|workspace| workspace.session_order().to_vec())
        else {
            return false;
        };
        let mut next: Vec<String> = keys
            .iter()
            .filter(|key| key.workspace_id == workspace_id)
            .map(|key| key.pane_id.clone())
            .collect();
        for pane_id in old_order {
            if !next.contains(&pane_id) {
                next.push(pane_id);
            }
        }
        let next_for_workspace = next.clone();
        let changed = self.update_workspaces_on_host(
            None,
            |workspaces| workspaces.set_session_order(workspace_id, next_for_workspace),
            cx,
        );
        if changed && !self.session_manual_order.is_empty() {
            replace_workspace_session_order(&mut self.session_manual_order, workspace_id, &next);
            cx.notify();
        }
        changed
    }

    fn move_group_on_host(
        &mut self,
        host_id: Option<&str>,
        group_id: &str,
        target_group_id: &str,
        after_target: bool,
        cx: &mut Context<Self>,
    ) -> bool {
        self.update_workspaces_on_host(
            host_id,
            |workspaces| workspaces.move_group(group_id, target_group_id, after_target),
            cx,
        )
    }

    fn toggle_group_collapsed_on_host(
        &mut self,
        host_id: Option<&str>,
        group_id: &str,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(collapsed) = self
            .workspaces_on_host(host_id)
            .and_then(|workspaces| workspaces.group(group_id))
            .map(|group| group.collapsed)
        else {
            return false;
        };
        self.update_workspaces_on_host(
            host_id,
            |workspaces| workspaces.set_group_collapsed(group_id, !collapsed),
            cx,
        )
    }

    fn fallback_sidebar_drop_after(
        &self,
        drag: &SidebarRowDrag,
        target: &SidebarRowTarget,
        cx: &mut Context<Self>,
    ) -> bool {
        match (drag, target) {
            (SidebarRowDrag::Host { id, .. }, SidebarRowTarget::Host { id: target_id }) => {
                let source = self.host_order.iter().position(|candidate| candidate == id);
                let target = self
                    .host_order
                    .iter()
                    .position(|candidate| candidate == target_id);
                sidebar_drag_prefers_after(source, target)
            }
            (
                SidebarRowDrag::Workspace {
                    host,
                    id: workspace_id,
                    ..
                },
                SidebarRowTarget::Workspace {
                    host: target_host,
                    id: target_id,
                },
            ) if host == target_host => {
                let Some(workspaces) = self.workspaces_on_host(host.as_deref()) else {
                    return false;
                };
                let source = workspaces
                    .workspaces()
                    .iter()
                    .position(|workspace| &workspace.id == workspace_id);
                let target = workspaces
                    .workspaces()
                    .iter()
                    .position(|workspace| &workspace.id == target_id);
                sidebar_drag_prefers_after(source, target)
            }
            (
                SidebarRowDrag::Group {
                    host, id: group_id, ..
                },
                SidebarRowTarget::Group {
                    host: target_host,
                    id: target_id,
                },
            ) if host == target_host => {
                let Some(workspaces) = self.workspaces_on_host(host.as_deref()) else {
                    return false;
                };
                let group_ids: Vec<&str> = workspaces
                    .sidebar_nodes()
                    .iter()
                    .filter_map(|node| match node {
                        SidebarNode::Group { id } => Some(id.as_str()),
                        SidebarNode::Workspace { .. } => None,
                    })
                    .collect();
                let source = group_ids.iter().position(|id| *id == group_id);
                let target = group_ids.iter().position(|id| *id == target_id);
                sidebar_drag_prefers_after(source, target)
            }
            (
                SidebarRowDrag::Session {
                    workspace_id,
                    pane_id,
                    ..
                },
                SidebarRowTarget::Session {
                    workspace_id: target_workspace,
                    pane_id: target_pane,
                },
            ) => {
                let sessions = self.session_sidebar_rows_for_mode(SessionSortMode::Default, cx);
                let source = sessions.iter().position(|item| {
                    item.workspace_id.as_ref() == Some(workspace_id)
                        && item.pane_id.as_ref() == Some(pane_id)
                });
                let target = sessions.iter().position(|item| {
                    item.workspace_id.as_ref() == Some(target_workspace)
                        && item.pane_id.as_ref() == Some(target_pane)
                });
                sidebar_drag_prefers_after(source, target)
            }
            _ => false,
        }
    }

    fn drop_sidebar_row(
        &mut self,
        drag: &SidebarRowDrag,
        target: &SidebarRowTarget,
        cx: &mut Context<Self>,
    ) {
        let preview = self.sidebar_drop_target.take();
        match (drag, target) {
            (SidebarRowDrag::Host { id, .. }, SidebarRowTarget::Host { id: target_id })
                if id != target_id =>
            {
                let after_target = match preview {
                    Some(SidebarDropTarget::HostOrder {
                        id: preview_id,
                        after_target,
                    }) if &preview_id == target_id => after_target,
                    _ => self.fallback_sidebar_drop_after(drag, target, cx),
                };
                if move_id_order(&mut self.host_order, id, target_id, after_target) {
                    self.record_last_session();
                }
            }
            (
                SidebarRowDrag::Workspace { host, id, .. },
                SidebarRowTarget::Workspace {
                    host: target_host,
                    id: target_id,
                },
            ) if host == target_host => {
                let after_target = match preview {
                    Some(SidebarDropTarget::Workspace {
                        host: preview_host,
                        id: preview_id,
                        after_target,
                    }) if &preview_host == host && &preview_id == target_id => after_target,
                    _ => self.fallback_sidebar_drop_after(drag, target, cx),
                };
                self.move_workspace_on_host(host.as_deref(), id, target_id, after_target, cx);
            }
            (
                SidebarRowDrag::Workspace { host, id, .. },
                SidebarRowTarget::Group {
                    host: target_host,
                    id: group_id,
                },
            ) if host == target_host => {
                self.move_workspace_into_group_on_host(host.as_deref(), id, group_id, cx);
            }
            (
                SidebarRowDrag::Group { host, id, .. },
                SidebarRowTarget::Group {
                    host: target_host,
                    id: target_id,
                },
            ) if host == target_host => {
                let after_target = match preview {
                    Some(SidebarDropTarget::GroupOrder {
                        host: preview_host,
                        id: preview_id,
                        after_target,
                    }) if &preview_host == host && &preview_id == target_id => after_target,
                    _ => self.fallback_sidebar_drop_after(drag, target, cx),
                };
                self.move_group_on_host(host.as_deref(), id, target_id, after_target, cx);
            }
            (
                SidebarRowDrag::Session {
                    workspace_id,
                    pane_id,
                    ..
                },
                SidebarRowTarget::Session {
                    workspace_id: target_workspace,
                    pane_id: target_pane,
                },
            ) => {
                let after_target = match preview {
                    Some(SidebarDropTarget::Session {
                        workspace_id: preview_workspace,
                        pane_id: preview_pane,
                        after_target,
                    }) if &preview_workspace == target_workspace
                        && &preview_pane == target_pane =>
                    {
                        after_target
                    }
                    _ => self.fallback_sidebar_drop_after(drag, target, cx),
                };
                self.move_sidebar_session(
                    workspace_id,
                    pane_id,
                    target_workspace,
                    target_pane,
                    after_target,
                    cx,
                );
            }
            _ => {}
        }
        cx.notify();
    }

    fn open_add_workspace_in_group(
        &mut self,
        group_id: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.pending_workspace_group = Some(group_id.to_string());
        self.open_add_workspace(window, cx);
    }

    fn request_remove_workspace(&mut self, id: &str, window: &mut Window, cx: &mut Context<Self>) {
        let visible = self
            .workspaces
            .workspaces()
            .iter()
            .filter(|workspace| !self.hidden_workspaces.contains(&workspace.id))
            .count();
        if visible <= 1 {
            window.push_notification(Notification::error(tr("至少保留一个工作区")), cx);
            return;
        }
        let Some(name) = self
            .workspaces
            .get(id)
            .map(|workspace| workspace.name.clone())
        else {
            return;
        };
        // A background workspace keeps its live buffers in `spaces`, so the
        // guard covers every open editor, not only the visible tab.
        if self
            .spaces
            .get(id)
            .is_some_and(|space| space.panes.values().any(|pane| pane.is_dirty(cx)))
        {
            window.push_notification(
                Notification::error(tr("工作区还有未保存的更改，请先保存或关闭")),
                cx,
            );
            return;
        }
        if window.has_active_dialog(cx) {
            return;
        }
        let this = cx.entity().downgrade();
        let id_owned = id.to_string();
        window.open_dialog(cx, move |dialog, _window, _cx| {
            let weak = this.clone();
            let id = id_owned.clone();
            dialog
                .title(tr("删除工作区"))
                .w(px(460.0))
                .child(
                    Label::new(tr_args(
                        "从侧栏删除「{name}」？磁盘上的文件不会被删除。",
                        &[("name", name.clone())],
                    ))
                    .text_sm(),
                )
                .footer(
                    DialogFooter::new()
                        .child(
                            Button::new("v1-ws-delete-cancel")
                                .label(tr("取消"))
                                .on_click(move |_, window, cx| {
                                    window.close_dialog(cx);
                                }),
                        )
                        .child(
                            Button::new("v1-ws-delete-confirm")
                                .danger()
                                .label(tr("删除"))
                                .on_click(move |_, window, cx| {
                                    window.close_dialog(cx);
                                    let weak = weak.clone();
                                    let id = id.clone();
                                    window.defer(cx, move |window, cx| {
                                        let _ = weak.update(cx, |this, cx| {
                                            this.remove_workspace_now(&id, window, cx);
                                        });
                                    });
                                }),
                        ),
                )
        });
    }

    /// Close a workspace from the sidebar. Closing keeps its row and saved
    /// layout but detaches its remote sessions; opening it again reattaches
    /// them until the idle retention deadline has passed.
    fn close_workspace(&mut self, id: &str, window: &mut Window, cx: &mut Context<Self>) {
        let Some(workspace) = self.workspaces.get(id) else {
            return;
        };
        if workspace.is_closed() {
            self.activate_workspace(id, window, cx);
            return;
        }
        let open_visible = self
            .workspaces
            .workspaces()
            .iter()
            .filter(|workspace| {
                !workspace.is_closed() && !self.hidden_workspaces.contains(&workspace.id)
            })
            .count();
        if open_visible <= 1 {
            window.push_notification(Notification::error(tr("至少保留一个打开的工作区")), cx);
            return;
        }
        if self
            .spaces
            .get(id)
            .is_some_and(|space| space.panes.values().any(|pane| pane.is_dirty(cx)))
        {
            window.push_notification(
                Notification::error(tr("工作区还有未保存的更改，请先保存或关闭")),
                cx,
            );
            return;
        }
        let now = unix_now_secs();
        let was_active = self.active_ws == id;
        if was_active {
            // The workspace was in use until the moment it was closed.
            self.workspaces.mark_opened(id, now);
        }
        self.persist_layouts(cx);
        if let Some(space) = self.spaces.remove(id) {
            let terminals: Vec<Entity<TerminalPane>> = space
                .panes
                .values()
                .filter_map(PaneItem::terminal)
                .cloned()
                .collect();
            for terminal in terminals {
                terminal.update(cx, |pane, cx| pane.kill(cx));
            }
        }
        self.workspaces.set_closed(id, true);
        self.save_workspaces();
        if was_active {
            let next = self
                .workspaces
                .workspaces()
                .iter()
                .find(|workspace| {
                    workspace.id != id
                        && !workspace.is_closed()
                        && !self.hidden_workspaces.contains(&workspace.id)
                })
                .map(|workspace| workspace.id.clone());
            if let Some(next) = next {
                self.activate_workspace(&next, window, cx);
            }
        }
        self.persist_layouts(cx);
        self.reconcile_marks(cx);
        self.sync_pane_visibility(cx);
        cx.notify();
    }

    fn remove_workspace_now(&mut self, id: &str, window: &mut Window, cx: &mut Context<Self>) {
        let host_id = self.active_host_id().unwrap_or_else(|| "local".to_string());
        let was_active = self.active_ws == id;
        if self.workspaces.remove(id).is_none() {
            return;
        }
        if was_active {
            self.cancel_search();
        }
        let mut deferred_ids = Vec::new();
        if let Some(space) = self.spaces.remove(id) {
            for record in space.deferred_remote_terminals.values() {
                if let Some(identity) = record.server_session.as_ref() {
                    deferred_ids.push(identity.session_id.clone());
                }
            }
            for pending in space.pending_remote_panes.values() {
                if let Some(identity) = pending.record().server_session.as_ref() {
                    deferred_ids.push(identity.session_id.clone());
                }
            }
            let terminals: Vec<Entity<TerminalPane>> = space
                .panes
                .values()
                .filter_map(PaneItem::terminal)
                .cloned()
                .collect();
            for terminal in terminals {
                terminal.update(cx, |pane, cx| {
                    if pane.is_server_session() {
                        pane.close_server_session(cx);
                    }
                    pane.kill(cx);
                });
            }
        }
        self.server_sessions.remove_workspace(id);
        self.close_server_sessions_by_id(deferred_ids);
        self.drop_workspace_pane_docks(&host_id, id);
        self.layouts.workspaces.remove(id);
        self.removed_layouts.push(id.to_string());
        self.save_workspaces();
        if was_active {
            let next = self
                .workspaces
                .workspaces()
                .iter()
                .find(|workspace| !self.hidden_workspaces.contains(&workspace.id))
                .map(|workspace| workspace.id.clone());
            if let Some(next) = next {
                self.activate_workspace(&next, window, cx);
            }
        }
        self.persist_layouts(cx);
        self.refresh_tool_panels(cx);
        cx.notify();
    }

    /// Remove a workspace for transfer to another window, stopping any search
    /// that belonged to it before its state leaves this app context.
    fn detach_space_for_handover(&mut self, id: &str) -> Option<Space> {
        let host_id = self.active_host_id().unwrap_or_else(|| "local".to_string());
        if self.active_ws == id {
            self.cancel_search();
        }
        let space = self.spaces.remove(id)?;
        // The destination window builds its own Dock panels. Keeping this
        // window's cached Dock would pin the transferred pane entities.
        self.drop_workspace_pane_docks(&host_id, id);
        Some(space)
    }

    /// Hand one workspace to a new window without restarting its shells: the
    /// live `Space` entities (and its dirty buffers) move to the new window,
    /// which adopts it as the active workspace.
    fn pop_out_workspace(&mut self, id: &str, window: &mut Window, cx: &mut Context<Self>) {
        let visible = self
            .workspaces
            .workspaces()
            .iter()
            .filter(|workspace| !self.hidden_workspaces.contains(&workspace.id))
            .count();
        if visible <= 1 {
            window.push_notification(Notification::error(tr("至少保留一个工作区")), cx);
            return;
        }
        self.ensure_space(id, window, cx);
        // The new window reads layouts from disk; write the current
        // arrangement first so it inherits the live split.
        self.persist_layouts(cx);
        let Some(space) = self.detach_space_for_handover(id) else {
            return;
        };
        let mut handed = self.workspaces.clone();
        if !handed.activate(id) {
            self.spaces.insert(id.to_string(), space);
            return;
        }
        // One shared workspace file: the old window only hides the row and
        // leaves the entry in place, so the new window's first write cannot
        // race with a removal here. The moved window shows just this row.
        let hidden_in_new: HashSet<String> = handed
            .workspaces()
            .iter()
            .filter(|workspace| workspace.id != id)
            .map(|workspace| workspace.id.clone())
            .collect();
        let layouts = LayoutStore::load(&self.layouts_path);
        let remote = self.remote.clone();
        let workspaces_path = self.workspaces_path.clone();
        let layouts_path = self.layouts_path.clone();
        let space_id = id.to_string();
        let registry = self.server_sessions.clone();
        let options = WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(Bounds::centered(
                None,
                size(
                    px(prefs::DEFAULT_WINDOW_SIZE.0),
                    px(prefs::DEFAULT_WINDOW_SIZE.1),
                ),
                cx,
            ))),
            window_min_size: Some(size(
                px(prefs::MIN_WINDOW_SIZE.0),
                px(prefs::MIN_WINDOW_SIZE.1),
            )),
            ..TitleBar::window_options()
        };
        // Keep the space recoverable if the platform refuses the new window.
        let slot = std::rc::Rc::new(std::cell::RefCell::new(Some(space)));
        let slot_for_window = slot.clone();
        let handle = gpui_kit::open_window(options, cx, move |window, cx| {
            let space = slot_for_window
                .borrow_mut()
                .take()
                .expect("the handover space is moved once");
            cx.new(|cx| {
                DeckApp::new_handover(
                    window,
                    cx,
                    handed,
                    layouts,
                    workspaces_path,
                    layouts_path,
                    remote,
                    hidden_in_new,
                    space,
                    space_id,
                    registry,
                )
            })
        });
        match handle {
            Ok((handle, _)) => {
                let _ = handle.update(cx, |_, window, _| window.activate_window());
                self.hidden_workspaces.insert(id.to_string());
                if self.active_ws == id {
                    let next = self
                        .workspaces
                        .workspaces()
                        .iter()
                        .find(|workspace| !self.hidden_workspaces.contains(&workspace.id))
                        .map(|workspace| workspace.id.clone());
                    if let Some(next) = next {
                        self.activate_workspace(&next, window, cx);
                    }
                }
                self.persist_layouts(cx);
                self.refresh_tool_panels(cx);
                cx.notify();
            }
            Err(_error) => {
                if let Some(space) = slot.borrow_mut().take() {
                    self.spaces.insert(id.to_string(), space);
                }
                window.push_notification(
                    Notification::error(tr("无法打开新窗口，工作区保留在当前窗口")),
                    cx,
                );
            }
        }
    }

    /// Re-create the per-entity subscriptions a moved `Space` used to have in
    /// the old window's context. The entities themselves are untouched.
    fn resubscribe_space(
        space: &mut Space,
        _ws_id: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let search_input = space.search_input.clone();
        space._search_sub = subscribe_search_input(&search_input, window, cx);
        let terminals: Vec<(String, Entity<TerminalPane>)> = space
            .panes
            .iter()
            .filter_map(|(pane_id, pane)| {
                pane.terminal()
                    .map(|terminal| (pane_id.clone(), terminal.clone()))
            })
            .collect();
        for (pane_id, terminal) in terminals {
            Self::add_terminal_item(space, pane_id, terminal, window, cx);
        }
        let editors: Vec<(String, Entity<EditorPane>)> = space
            .panes
            .iter()
            .filter_map(|(pane_id, pane)| {
                pane.editor()
                    .map(|editor| (pane_id.clone(), editor.clone()))
            })
            .collect();
        for (pane_id, editor) in editors {
            Self::install_editor(space, pane_id, editor, window, cx);
        }
        let diffs: Vec<(String, Entity<DiffPane>)> = space
            .panes
            .iter()
            .filter_map(|(pane_id, pane)| pane.diff().map(|diff| (pane_id.clone(), diff.clone())))
            .collect();
        for (pane_id, diff) in diffs {
            Self::install_diff(space, pane_id, diff, window, cx);
        }
    }

    // -- tabs ------------------------------------------------------------

    /// Ask for a terminal tab name before creating it. The lowest free number
    /// is preselected, so Enter keeps the familiar numbered-title behavior.
    fn new_tab(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let default_title = self
            .current_space()
            .map(|space| {
                next_numbered_title(space.layout.tabs.iter().map(|tab| tab.title.as_str()))
            })
            .unwrap_or_else(|| "1".to_string());
        self.open_prompt(
            PromptKind::NewTab,
            tr("新建终端标签页"),
            tr("标签名称"),
            default_title,
            window,
            cx,
        );
        if let Some(prompt) = &self.prompt {
            prompt
                .input
                .update(cx, |state, cx| state.select_all(window, cx));
        }
    }

    /// Create the terminal pane and tab. User-initiated creation supplies a
    /// name; automatic workspace recovery passes `None` for a numbered title.
    fn create_terminal_tab(
        &mut self,
        title: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let pane_id = self.fresh_id('p');
        let tab_id = self.fresh_id('t');
        let pending = self.pending_session.take();
        let remote = self.remote.clone();
        let registry = self.server_sessions.clone();
        let workspace_id = self.active_ws.clone();
        let Some(space) = self.current_space_mut() else {
            return;
        };
        if let Some(remote) = remote {
            let context = remote_pane_context_from(space, &remote, &registry, &workspace_id);
            let start = space
                .remote_root
                .clone()
                .filter(|root| root != &remote.home);
            Self::install_remote_terminal(
                space,
                pane_id.clone(),
                context,
                start,
                pending,
                window,
                cx,
            );
        } else {
            if let Some(session) = pending {
                session.terminal.kill();
            }
            let cwd = space.root.clone();
            Self::install_local_terminal(space, pane_id.clone(), cwd, window, cx);
        }
        let title = title
            .map(|title| title.trim().to_string())
            .filter(|title| !title.is_empty())
            .unwrap_or_else(|| {
                next_numbered_title(space.layout.tabs.iter().map(|tab| tab.title.as_str()))
            });
        let tab = TabLayout::new(tab_id, title, pane_id);
        space.insert_tab_after_same_kind(tab, PaneKindTag::Terminal);
        self.focus_active_tab(window, cx);
        self.reconcile_marks(cx);
        self.sync_pane_visibility(cx);
        self.persist_layouts(cx);
        cx.notify();
    }

    /// Put a newly installed file pane in the workspace's preview tab for its
    /// kind, or in a new pin-able tab when preview tabs are disabled or
    /// unavailable.
    fn place_file_tab(
        &mut self,
        ws_id: &str,
        title: String,
        pane_id: String,
        kind: PaneKindTag,
        cx: &App,
    ) -> bool {
        let preview_kind = PreviewKind::for_tag(kind);
        let preview_enabled = cx.global::<Prefs>().preview_tabs && preview_kind.is_some();
        let preview_tab_id = self.spaces.get(ws_id).and_then(|space| {
            preview_kind
                .filter(|_| preview_enabled)
                .and_then(|preview_kind| space.reusable_preview_tab_id(preview_kind, cx))
        });
        if let Some(tab_id) = preview_tab_id {
            if let Some(space) = self.spaces.get_mut(ws_id) {
                if space.replace_preview_file_pane(&tab_id, &pane_id, &title) {
                    return true;
                }
            }
        }

        let tab_id = self.fresh_id('t');
        let Some(space) = self.spaces.get_mut(ws_id) else {
            return false;
        };
        if let Some(preview_kind) = preview_kind {
            space.set_preview_tab_id(preview_kind, None);
        }
        if !space.insert_tab_after_same_kind(TabLayout::new(tab_id.clone(), title, pane_id), kind) {
            return false;
        }
        if preview_enabled && let Some(preview_kind) = preview_kind {
            space.set_preview_tab_id(preview_kind, Some(tab_id));
        }
        true
    }

    fn fresh_id(&self, prefix: char) -> String {
        let mut serial = LAYOUT_ID_COUNTER.fetch_add(1, Ordering::Relaxed);
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_millis();
        loop {
            let id = format!("{prefix}{now:x}_{serial:x}");
            let occupied = self.spaces.values().any(|space| {
                space.layout.tabs.iter().any(|tab| {
                    tab.id == id
                        || tab.contains(&id)
                        || tab.split_ids().into_iter().any(|split| split == id)
                })
            });
            if !occupied {
                return id;
            }
            serial = LAYOUT_ID_COUNTER.fetch_add(1, Ordering::Relaxed);
        }
    }

    fn install_local_terminal(
        space: &mut Space,
        pane_id: String,
        cwd: PathBuf,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Entity<TerminalPane> {
        let line_timestamps = cx.global::<Prefs>().default_terminal_line_timestamps;
        Self::install_local_terminal_with_line_timestamps(
            space,
            pane_id,
            cwd,
            line_timestamps,
            window,
            cx,
        )
    }

    fn install_local_terminal_with_line_timestamps(
        space: &mut Space,
        pane_id: String,
        cwd: PathBuf,
        line_timestamps: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Entity<TerminalPane> {
        let palette = terminal_palette(cx);
        let font_size = px(prefs::terminal_size(cx));
        let pane_for_terminal = pane_id.clone();
        let pane = cx.new(|cx| {
            TerminalPane::new(
                cx,
                pane_for_terminal,
                cwd,
                font_size,
                palette,
                line_timestamps,
            )
        });
        Self::add_terminal_item(space, pane_id, pane.clone(), window, cx);
        pane
    }

    /// A remote pane. `session` is the window's first shell on startup; later
    /// panes open another shell channel on the same authenticated transport.
    fn install_remote_terminal(
        space: &mut Space,
        pane_id: String,
        context: RemotePaneContext,
        start_dir: Option<String>,
        session: Option<SshSession>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Entity<TerminalPane> {
        let line_timestamps = cx.global::<Prefs>().default_terminal_line_timestamps;
        Self::install_remote_terminal_with_line_timestamps(
            space,
            pane_id,
            context,
            start_dir,
            session,
            line_timestamps,
            window,
            cx,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn install_remote_terminal_with_line_timestamps(
        space: &mut Space,
        pane_id: String,
        context: RemotePaneContext,
        start_dir: Option<String>,
        session: Option<SshSession>,
        line_timestamps: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Entity<TerminalPane> {
        let palette = terminal_palette(cx);
        let font_size = px(prefs::terminal_size(cx));
        let scope = context.scope(&pane_id);
        let RemotePaneContext {
            config,
            control,
            home,
            backend,
            ..
        } = context;
        let is_pending = matches!(backend, RemotePaneBackend::Pending);
        let backend_error = space.remote_backend_error.clone();
        let pane_for_terminal = pane_id.clone();
        let pane = cx.new(|cx| match backend {
            RemotePaneBackend::Server(client) => {
                if let Some(session) = session {
                    session.terminal.kill();
                }
                TerminalPane::new_server(
                    cx,
                    pane_for_terminal,
                    config,
                    control,
                    start_dir,
                    home,
                    client,
                    Some(scope),
                    font_size,
                    palette,
                    line_timestamps,
                )
            }
            RemotePaneBackend::Pending => TerminalPane::new_remote_pending(
                cx,
                pane_for_terminal,
                config,
                control,
                start_dir,
                home,
                session,
                Some(scope),
                font_size,
                palette,
                line_timestamps,
            ),
            RemotePaneBackend::Sftp => match session {
                Some(session) => TerminalPane::from_remote_session(
                    cx,
                    pane_for_terminal,
                    config,
                    start_dir,
                    session,
                    font_size,
                    palette,
                    line_timestamps,
                ),
                None => TerminalPane::new_remote(
                    cx,
                    pane_for_terminal,
                    config,
                    control,
                    start_dir,
                    font_size,
                    palette,
                    line_timestamps,
                ),
            },
        });
        Self::add_terminal_item(space, pane_id, pane.clone(), window, cx);
        if is_pending && let Some(error) = backend_error {
            pane.update(cx, |pane, cx| pane.backend_failed(error.into(), cx));
        }
        pane
    }

    fn add_terminal_item(
        space: &mut Space,
        pane_id: String,
        pane: Entity<TerminalPane>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let pane_for_activation = pane_id.clone();
        let sub = cx.subscribe_in(
            &pane,
            window,
            move |this, _pane, event: &PaneEvent, window, cx| match event {
                PaneEvent::Changed => cx.notify(),
                PaneEvent::Zoom(step) => {
                    let step = *step as f32;
                    cx.defer_in(window, move |this, _window, cx| {
                        this.zoom_terminal(step, cx);
                    });
                }
                PaneEvent::Activated => {
                    let pane_id = pane_for_activation.clone();
                    cx.defer_in(window, move |this, window, cx| {
                        let tab_id = this
                            .current_space()
                            .and_then(|space| space.layout.pane_tab(&pane_id))
                            .map(|tab| tab.id.clone());
                        if let Some(tab_id) = tab_id {
                            this.activate_pane(&tab_id, &pane_id, window, cx);
                        }
                    });
                }
                PaneEvent::Connected => {
                    let pane_id = pane_for_activation.clone();
                    cx.defer_in(window, move |this, window, cx| {
                        this.focus_connected_terminal(&pane_id, window, cx);
                    });
                }
                PaneEvent::ReconnectRequested => {
                    let pane_id = pane_for_activation.clone();
                    // Resolve the target host/workspace/tab now, while the
                    // event still belongs to the pane that emitted it.
                    let host_id = this.active_host_id();
                    let workspace_id = this.active_ws.clone();
                    let tab_id = this
                        .current_space()
                        .and_then(|space| space.layout.pane_tab(&pane_id))
                        .map(|tab| tab.id.clone());
                    if let (Some(host_id), Some(tab_id)) = (host_id, tab_id) {
                        cx.defer_in(window, move |this, window, cx| {
                            if this.active_host_id().as_deref() != Some(host_id.as_str()) {
                                return;
                            }
                            this.request_deferred_activation(
                                host_id,
                                workspace_id,
                                &tab_id,
                                &pane_id,
                                window,
                                cx,
                            );
                        });
                    }
                }
                PaneEvent::BackendRetryRequested => {
                    let pane_id = pane_for_activation.clone();
                    cx.defer_in(window, move |this, window, cx| {
                        let workspace_id = this.active_ws.clone();
                        let Some(root) = this
                            .current_space()
                            .filter(|space| space.layout.pane_tab(&pane_id).is_some())
                            .and_then(|space| space.remote_root.clone())
                        else {
                            return;
                        };
                        if let Some(space) = this.spaces.get_mut(&workspace_id) {
                            space.backend_connecting = false;
                            space.remote_backend_error = None;
                        }
                        this.connect_remote_backend(workspace_id, root, window, cx);
                    });
                }
                PaneEvent::ServerSessionChanged => {
                    cx.defer_in(window, |this, _window, cx| {
                        this.persist_layouts(cx);
                    });
                }
                // A turn finished somewhere the user is not looking. A
                // visible pane is acknowledged by the visibility sync and by
                // the pane itself, so it never notifies.
                PaneEvent::Finished { agent } => {
                    // Notify only when the result is not in front of the
                    // user: a background tab, a hidden workspace or an
                    // inactive window.
                    let looking =
                        this.pane_is_visible(&pane_for_activation) && window.is_window_active();
                    if !looking && cx.global::<Prefs>().agent_notifications {
                        window.push_notification(
                            Notification::info(tr_args(
                                "{agent} 已完成",
                                &[("agent", agent.to_string())],
                            )),
                            cx,
                        );
                    }
                    cx.notify();
                }
            },
        );
        space.panes.insert(
            pane_id,
            PaneItem {
                kind: PaneKind::Terminal(pane),
                _sub: Some(sub),
            },
        );
    }

    fn install_editor(
        space: &mut Space,
        pane_id: String,
        editor: Entity<EditorPane>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let sub = cx.subscribe_in(
            &editor,
            window,
            |this, editor, event: &EditorEvent, window, cx| {
                match event {
                    EditorEvent::Saved => {
                        this.refresh_git(cx);
                        // The close dialog asked for this save; the tab closes
                        // only now that the write actually landed.
                        let waiting = this
                            .pending_close
                            .as_ref()
                            .is_some_and(|pending| pending.entity_id() == editor.entity_id());
                        if waiting {
                            this.pending_close = None;
                            let editor = editor.clone();
                            cx.defer_in(window, move |this, window, cx| {
                                this.close_editor_tab(&editor, window, cx);
                            });
                        }
                    }
                    EditorEvent::SaveFailed => {
                        if this
                            .pending_close
                            .as_ref()
                            .is_some_and(|pending| pending.entity_id() == editor.entity_id())
                        {
                            this.pending_close = None;
                        }
                    }
                    EditorEvent::Changed => {}
                }
                cx.notify();
            },
        );
        space.panes.insert(
            pane_id,
            PaneItem {
                kind: PaneKind::Editor(editor),
                _sub: Some(sub),
            },
        );
    }

    /// The diff tab is read-only; the only shell action is its Open file
    /// button, which routes the diffed path through the normal editor open.
    fn install_diff(
        space: &mut Space,
        pane_id: String,
        diff: Entity<DiffPane>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let sub = cx.subscribe_in(
            &diff,
            window,
            |this, diff, event: &DiffPaneEvent, window, cx| match event {
                DiffPaneEvent::OpenFile(path) => {
                    let ws_id = this
                        .spaces
                        .iter()
                        .find(|(_, space)| {
                            space.panes.values().any(|pane| pane.diff() == Some(&diff))
                        })
                        .map(|(id, _)| id.clone());
                    if let Some(ws_id) = ws_id {
                        this.open_file(&ws_id, path, window, cx);
                    }
                }
            },
        );
        space.panes.insert(
            pane_id,
            PaneItem {
                kind: PaneKind::Diff(diff),
                _sub: Some(sub),
            },
        );
    }

    fn restore_space_layout(
        &mut self,
        space: &mut Space,
        workspace_id: &str,
        stored: WorkspaceLayout,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        space.layout = stored.layout;
        let leaf_ids: Vec<String> = space
            .layout
            .tabs
            .iter()
            .flat_map(|tab| tab.leaves().into_iter().map(str::to_string))
            .collect();
        let remote = self.remote.as_ref().map(|remote| {
            remote_pane_context_from(space, remote, &self.server_sessions, workspace_id)
        });
        for pane_id in leaf_ids {
            let record = stored
                .panes
                .get(&pane_id)
                .cloned()
                .unwrap_or_else(|| PaneRecord::terminal(tr("终端"), space.root_display()));
            if let Some(context) = remote.as_ref()
                && record.kind == PersistedPaneKind::Terminal
                && let Some(identity) = record.server_session.as_ref()
            {
                context.scope(&pane_id).seed(identity);
            }
            if should_defer_remote_terminal(remote.is_some(), &record) {
                space.deferred_remote_terminals.insert(pane_id, record);
                continue;
            }
            master_record_restore(
                space,
                &pane_id,
                record,
                remote.clone(),
                &mut self.pending_session,
                window,
                cx,
            );
        }
        // Older 1.0 builds stored the shell name as the tab title. Treat a
        // single terminal whose saved title still equals that shell name as
        // unrenamed and migrate it to the 0.x numeric default. User names and
        // file tabs are left untouched.
        let legacy_shell_tabs: Vec<String> = space
            .layout
            .tabs
            .iter()
            .filter_map(|tab| {
                let leaves = tab.leaves();
                let [pane_id] = leaves.as_slice() else {
                    return None;
                };
                let shell_title = space
                    .panes
                    .get(*pane_id)
                    .and_then(PaneItem::terminal)?
                    .read(cx)
                    .title();
                (tab.title == shell_title).then(|| tab.id.clone())
            })
            .collect();
        for tab_id in legacy_shell_tabs {
            let title = next_numbered_title(space.layout.tabs.iter().map(|tab| tab.title.as_str()));
            space.layout.rename_tab(&tab_id, title);
        }
        // The layout deserializer already normalized ids and active fields.
        // A missing editor file falls back to a terminal so the saved split
        // remains usable instead of becoming a hole.
        if space.layout.tabs.iter().all(|tab| {
            tab.leaves().iter().all(|pane_id| {
                !space.panes.contains_key(*pane_id)
                    && !space.pending_remote_panes.contains_key(*pane_id)
                    && !space.deferred_remote_terminals.contains_key(*pane_id)
            })
        }) {
            space.layout = Layout::new();
            let pane_id = self.fresh_id('p');
            if let Some(context) = remote {
                let start = space.remote_root.clone();
                let session = self.pending_session.take();
                Self::install_remote_terminal(
                    space,
                    pane_id.clone(),
                    context,
                    start,
                    session,
                    window,
                    cx,
                );
            } else {
                let cwd = space.root.clone();
                Self::install_local_terminal(space, pane_id.clone(), cwd, window, cx);
            }
            let title = next_numbered_title(space.layout.tabs.iter().map(|tab| tab.title.as_str()));
            space
                .layout
                .add_tab(TabLayout::new(self.fresh_id('t'), title, pane_id));
        }
    }

    fn persist_layouts(&mut self, cx: &App) {
        // A window that just handed its host to another window has no paths
        // until the next host is installed.
        if self.layouts_path.as_os_str().is_empty() {
            return;
        }
        let mut workspaces = std::collections::BTreeMap::new();
        for (id, space) in &self.spaces {
            let layout = persisted_layout_without_preview_tabs(&space.layout, |tab_id| {
                space.is_preview_tab(tab_id)
            });
            let mut panes = std::collections::BTreeMap::new();
            for tab in &layout.tabs {
                for pane_id in tab.leaves() {
                    let record = if let Some(pane) = space.panes.get(pane_id) {
                        match &pane.kind {
                            PaneKind::Terminal(terminal) => {
                                let terminal = terminal.read(cx);
                                let mut record = PaneRecord::terminal(
                                    terminal.title().to_string(),
                                    terminal.cwd_display(),
                                )
                                .with_line_timestamps(terminal.line_timestamps());
                                if let Some((session_id, label)) =
                                    terminal.server_session_identity()
                                {
                                    record.set_server_session(session_id, label);
                                }
                                record
                            }
                            PaneKind::Editor(editor) => {
                                let editor = editor.read(cx);
                                if editor.is_external() {
                                    PaneRecord::external_editor(
                                        editor.title().to_string(),
                                        editor.path().to_string(),
                                    )
                                } else {
                                    PaneRecord::editor(
                                        editor.title().to_string(),
                                        editor.path().to_string(),
                                    )
                                }
                            }
                            PaneKind::Diff(diff) => {
                                let diff = diff.read(cx);
                                if let Some(revision) = diff.commit_hash() {
                                    PaneRecord::commit(diff.title().to_string(), revision)
                                } else if let Some((left, right)) = diff.comparison() {
                                    PaneRecord::comparison(diff.title().to_string(), left, right)
                                } else {
                                    PaneRecord::diff(
                                        diff.title().to_string(),
                                        diff.path(),
                                        diff.staged(),
                                        diff.orig_path().map(str::to_string),
                                    )
                                }
                            }
                        }
                    } else if let Some(pending) = space.pending_remote_panes.get(pane_id) {
                        pending.record().clone()
                    } else if let Some(record) = space.deferred_remote_terminals.get(pane_id) {
                        record.clone()
                    } else {
                        continue;
                    };
                    panes.insert(pane_id.to_string(), record);
                }
            }
            workspaces.insert(id.clone(), WorkspaceLayout { layout, panes });
        }
        self.layouts.update_open_workspaces(workspaces.clone());
        self.layouts.sidebar.width = self.sidebar_width;
        self.layouts.tool.width = self.tool_width;
        self.layouts.tool.visible = self.tool_visible;
        match self
            .layouts
            .save_merged(&self.layouts_path, &workspaces, &self.removed_layouts)
        {
            Ok(()) => self.removed_layouts.clear(),
            Err(error) => log::warn!("1.0 layouts: save failed: {error}"),
        }
    }

    fn close_risk_for_tabs(&self, tab_ids: &[String], cx: &App) -> CloseRisk {
        let Some(space) = self.current_space() else {
            return CloseRisk::default();
        };
        space
            .layout
            .tabs
            .iter()
            .filter(|tab| tab_ids.contains(&tab.id))
            .flat_map(|tab| tab.leaves())
            .filter_map(|pane_id| space.panes.get(pane_id))
            .fold(CloseRisk::default(), |risk, pane| {
                risk.add(pane.close_risk(cx))
            })
    }

    /// Close a tab, refusing to drop unsaved edits or terminate running work
    /// without an explicit choice.
    fn close_tab(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(tab_id) = self
            .current_space()
            .and_then(|space| space.layout.tabs.get(index))
            .map(|tab| tab.id.clone())
        else {
            return;
        };
        let risk = self.close_risk_for_tabs(std::slice::from_ref(&tab_id), cx);
        if risk.running_terminals > 0 {
            // A split tab can contain both a running terminal and an editor
            // with unsaved changes. One dialog must disclose both risks.
            if !window.has_active_dialog(cx) {
                self.confirm_close_running(CloseTarget::Tabs(vec![tab_id]), risk, window, cx);
            }
            return;
        }

        let editor = self
            .current_space()
            .and_then(|space| space.layout.tabs.get(index))
            .and_then(|tab| {
                tab.leaves().into_iter().find_map(|pane_id| {
                    self.current_space()?
                        .panes
                        .get(pane_id)?
                        .editor()
                        .filter(|editor| editor.read(cx).is_dirty())
                        .cloned()
                })
            });
        if let Some(editor) = editor {
            // A second close command while the dialog is open must not stack
            // another dialog on top of the same decision.
            if !window.has_active_dialog(cx) {
                self.confirm_close_dirty(editor, window, cx);
            }
            return;
        }
        self.close_tab_now(index, window, cx);
    }

    /// Remove the tab at `index` without asking. Only call after the dirty
    /// guard in [`Self::close_tab`] or an explicit discard.
    fn close_tab_now(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(tab_id) = self
            .current_space()
            .and_then(|space| space.layout.tabs.get(index))
            .map(|tab| tab.id.clone())
        else {
            return;
        };
        self.close_tabs_now(&[tab_id], window, cx);
    }

    fn close_tabs(&mut self, tab_ids: Vec<String>, window: &mut Window, cx: &mut Context<Self>) {
        if tab_ids.is_empty() {
            return;
        }
        let risk = self.close_risk_for_tabs(&tab_ids, cx);
        if !risk.requires_confirmation() {
            self.close_tabs_now(&tab_ids, window, cx);
            return;
        }
        if risk.running_terminals > 0 {
            if !window.has_active_dialog(cx) {
                self.confirm_close_running(CloseTarget::Tabs(tab_ids), risk, window, cx);
            }
            return;
        }
        if risk.dirty_files > 0 {
            if !window.has_active_dialog(cx) {
                self.confirm_close_tabs(tab_ids, risk.dirty_files, window, cx);
            }
            return;
        }
    }

    fn confirm_close_tabs(
        &mut self,
        tab_ids: Vec<String>,
        dirty_count: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let this = cx.entity().downgrade();
        window.open_dialog(cx, move |dialog, _window, _cx| {
            let discard = this.clone();
            let close_ids = tab_ids.clone();
            dialog
                .title(tr("未保存的更改"))
                .w(px(460.0))
                .child(
                    Label::new(tr_args(
                        "选中的标签中有 {count} 个文件未保存。关闭这些标签会丢弃这些修改。",
                        &[("count", dirty_count.to_string())],
                    ))
                    .text_sm(),
                )
                .footer(
                    DialogFooter::new()
                        .child(
                            Button::new("v1-close-tabs-cancel")
                                .label(tr("取消"))
                                .on_click(move |_, window, cx| {
                                    window.close_dialog(cx);
                                }),
                        )
                        .child(
                            Button::new("v1-close-tabs-discard")
                                .danger()
                                .label(tr("不保存并关闭"))
                                .on_click(move |_, window, cx| {
                                    window.close_dialog(cx);
                                    let close_ids = close_ids.clone();
                                    let _ = discard.update(cx, |this, cx| {
                                        this.close_tabs_now(&close_ids, window, cx);
                                    });
                                }),
                        ),
                )
        });
    }

    fn confirm_close_running(
        &mut self,
        target: CloseTarget,
        risk: CloseRisk,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let body = close_running_message(&target, risk);
        let this = cx.entity().downgrade();
        window.open_dialog(cx, move |dialog, _window, _cx| {
            let close = this.clone();
            let action_target = target.clone();
            dialog
                .title(tr("终端仍在运行"))
                .w(px(480.0))
                .child(Label::new(body.clone()).text_sm())
                .footer(
                    DialogFooter::new()
                        .child(
                            Button::new("v1-close-running-cancel")
                                .label(tr("取消"))
                                .on_click(|_, window, cx| {
                                    window.close_dialog(cx);
                                }),
                        )
                        .child(
                            Button::new("v1-close-running-confirm")
                                .danger()
                                .label(tr("仍要关闭"))
                                .on_click(move |_, window, cx| {
                                    window.close_dialog(cx);
                                    let target = action_target.clone();
                                    let _ = close.update(cx, |this, cx| match target {
                                        CloseTarget::Pane(pane_id) => {
                                            this.close_pane_now(&pane_id, window, cx);
                                        }
                                        CloseTarget::Tabs(tab_ids) => {
                                            this.close_tabs_now(&tab_ids, window, cx);
                                        }
                                    });
                                }),
                        ),
                )
        });
    }

    fn close_tabs_left(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(space) = self.current_space() else {
            return;
        };
        let Some(active_id) = space.layout.active().map(|tab| tab.id.as_str()) else {
            return;
        };
        let Some(index) = space.layout.tabs.iter().position(|tab| tab.id == active_id) else {
            return;
        };
        let tab_ids = space.layout.tabs[..index]
            .iter()
            .map(|tab| tab.id.clone())
            .collect();
        self.close_tabs(tab_ids, window, cx);
    }

    fn close_tabs_right(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(space) = self.current_space() else {
            return;
        };
        let Some(active_id) = space.layout.active().map(|tab| tab.id.as_str()) else {
            return;
        };
        let Some(index) = space.layout.tabs.iter().position(|tab| tab.id == active_id) else {
            return;
        };
        let tab_ids = space.layout.tabs[index + 1..]
            .iter()
            .map(|tab| tab.id.clone())
            .collect();
        self.close_tabs(tab_ids, window, cx);
    }

    fn close_all_tabs(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(space) = self.current_space() else {
            return;
        };
        let tab_ids = space.layout.tabs.iter().map(|tab| tab.id.clone()).collect();
        self.close_tabs(tab_ids, window, cx);
    }

    fn close_tabs_now(&mut self, tab_ids: &[String], window: &mut Window, cx: &mut Context<Self>) {
        let host_id = self.active_host_id().unwrap_or_else(|| "local".to_string());
        let workspace_id = self.active_ws.clone();
        let registry = self.server_sessions.clone();
        let Some(space) = self.current_space_mut() else {
            return;
        };
        let mut removed_tabs = Vec::new();
        let mut deferred_ids = Vec::new();
        for tab_id in tab_ids {
            space.clear_preview_tab(tab_id);
            let Some(removed) = space.layout.remove_tab(tab_id) else {
                continue;
            };
            removed_tabs.push(tab_id.clone());
            for pane_id in removed.leaves() {
                if let Some(PaneItem {
                    kind: PaneKind::Terminal(terminal),
                    ..
                }) = space.panes.remove(pane_id)
                {
                    terminal.update(cx, |terminal, cx| {
                        if terminal.is_server_session() {
                            terminal.close_server_session(cx);
                        }
                        terminal.kill(cx);
                    });
                }
                registry.remove(&ServerSessionKey {
                    workspace_id: workspace_id.clone(),
                    pane_id: pane_id.to_string(),
                });
                if let Some(pending) = space.pending_remote_panes.remove(pane_id)
                    && let Some(identity) = pending.record().server_session.as_ref()
                {
                    deferred_ids.push(identity.session_id.clone());
                }
                if let Some(record) = space.deferred_remote_terminals.remove(pane_id)
                    && let Some(identity) = record.server_session.as_ref()
                {
                    deferred_ids.push(identity.session_id.clone());
                }
            }
        }
        if removed_tabs.is_empty() {
            return;
        }
        self.close_server_sessions_by_id(deferred_ids);
        for tab_id in &removed_tabs {
            self.drop_pane_dock(&host_id, &workspace_id, tab_id);
        }
        self.focus_active_tab(window, cx);
        self.reconcile_marks(cx);
        self.sync_pane_visibility(cx);
        self.persist_layouts(cx);
        cx.notify();
    }

    /// Close one sidebar session after an explicit confirmation dialog.
    /// Confirming ends a server-backed session with `session.close`; closing
    /// the window or a workspace only detaches it.
    fn close_session_pane(&mut self, pane_id: &str, window: &mut Window, cx: &mut Context<Self>) {
        let Some(pane) = self
            .current_space()
            .and_then(|space| space.panes.get(pane_id))
        else {
            return;
        };
        let Some(terminal) = pane.terminal().cloned() else {
            self.close_pane(pane_id, window, cx);
            return;
        };
        let title = terminal.read(cx).title().to_string();
        let server = terminal.read(cx).is_server_session();
        let risk = pane.close_risk(cx);
        if window.has_active_dialog(cx) {
            return;
        }
        let body = if server {
            tr_args(
                "结束远端会话「{title}」？其中的程序和 Agent 会被终止，无法恢复。",
                &[("title", title)],
            )
        } else if risk.running_terminals > 0 {
            tr_args(
                "关闭会话「{title}」？其中仍有程序正在运行，会被终止。",
                &[("title", title)],
            )
        } else {
            tr_args("关闭会话「{title}」？", &[("title", title)])
        };
        let this = cx.entity().downgrade();
        let target = pane_id.to_string();
        window.open_dialog(cx, move |dialog, _window, _cx| {
            let this = this.clone();
            let target = target.clone();
            dialog
                .title(tr("关闭会话"))
                .w(px(460.0))
                .child(Label::new(body.clone()).text_sm())
                .footer(
                    DialogFooter::new()
                        .child(
                            Button::new("v1-close-session-cancel")
                                .label(tr("取消"))
                                .on_click(|_, window, cx| {
                                    window.close_dialog(cx);
                                }),
                        )
                        .child(
                            Button::new("v1-close-session-confirm")
                                .danger()
                                .label(tr("结束会话"))
                                .on_click(move |_, window, cx| {
                                    window.close_dialog(cx);
                                    let this = this.clone();
                                    let target = target.clone();
                                    window.defer(cx, move |window, cx| {
                                        let _ = this.update(cx, |this, cx| {
                                            this.close_pane_now(&target, window, cx);
                                        });
                                    });
                                }),
                        ),
                )
        });
    }

    fn close_pane(&mut self, pane_id: &str, window: &mut Window, cx: &mut Context<Self>) {
        let running_terminal = self
            .current_space()
            .and_then(|space| space.panes.get(pane_id))
            .is_some_and(|pane| pane.close_risk(cx).running_terminals > 0);
        if running_terminal {
            if !window.has_active_dialog(cx) {
                self.confirm_close_running(
                    CloseTarget::Pane(pane_id.to_string()),
                    CloseRisk {
                        dirty_files: 0,
                        running_terminals: 1,
                    },
                    window,
                    cx,
                );
            }
            return;
        }

        let dirty_editor = self
            .current_space()
            .and_then(|space| space.panes.get(pane_id))
            .and_then(PaneItem::editor)
            .filter(|editor| editor.read(cx).is_dirty())
            .cloned();
        if let Some(editor) = dirty_editor {
            if !window.has_active_dialog(cx) {
                self.confirm_close_dirty(editor, window, cx);
            }
            return;
        }
        self.close_pane_now(pane_id, window, cx);
    }

    fn close_pane_now(&mut self, pane_id: &str, window: &mut Window, cx: &mut Context<Self>) {
        let host_id = self.active_host_id().unwrap_or_else(|| "local".to_string());
        let workspace_id = self.active_ws.clone();
        let registry = self.server_sessions.clone();
        let mut deferred_ids = Vec::new();
        let Some(space) = self.current_space_mut() else {
            return;
        };
        let Some(tab_id) = space.layout.pane_tab(pane_id).map(|tab| tab.id.clone()) else {
            return;
        };
        space.layout.remove_pane(&tab_id, pane_id);
        if let Some(PaneItem {
            kind: PaneKind::Terminal(terminal),
            ..
        }) = space.panes.remove(pane_id)
        {
            terminal.update(cx, |terminal, cx| {
                if terminal.is_server_session() {
                    terminal.close_server_session(cx);
                }
                terminal.kill(cx);
            });
        }
        registry.remove(&ServerSessionKey {
            workspace_id: workspace_id.clone(),
            pane_id: pane_id.to_string(),
        });
        if let Some(pending) = space.pending_remote_panes.remove(pane_id)
            && let Some(identity) = pending.record().server_session.as_ref()
        {
            deferred_ids.push(identity.session_id.clone());
        }
        if let Some(record) = space.deferred_remote_terminals.remove(pane_id)
            && let Some(identity) = record.server_session.as_ref()
        {
            deferred_ids.push(identity.session_id.clone());
        }
        if space.layout.tab(&tab_id).is_some_and(TabLayout::is_empty) {
            space.layout.remove_tab(&tab_id);
            space.clear_preview_tab(&tab_id);
        }
        self.close_server_sessions_by_id(deferred_ids);
        // Drop the cached Dock even when the tab survives: its panels hold
        // strong references to the pane entities just removed.
        self.drop_pane_dock(&host_id, &workspace_id, &tab_id);
        self.focus_active_tab(window, cx);
        self.reconcile_marks(cx);
        self.sync_pane_visibility(cx);
        self.persist_layouts(cx);
        cx.notify();
    }

    /// Close every editor and diff pane in the active workspace while keeping
    /// terminal panes, including terminals that share a split with a file.
    fn close_all_files(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(space) = self.current_space() else {
            return;
        };
        let has_files = space.layout.tabs.iter().any(|tab| {
            tab.leaves().into_iter().any(|pane_id| {
                space.panes.get(pane_id).is_some_and(PaneItem::is_file)
                    || space.pending_remote_panes.contains_key(pane_id)
            })
        });
        if !has_files {
            return;
        }
        let dirty_count = space
            .panes
            .values()
            .filter_map(PaneItem::editor)
            .filter(|editor| editor.read(cx).is_dirty())
            .count();
        if dirty_count > 0 {
            if !window.has_active_dialog(cx) {
                self.confirm_close_all_files(dirty_count, window, cx);
            }
            return;
        }
        self.close_all_files_now(window, cx);
    }

    fn confirm_close_all_files(
        &mut self,
        dirty_count: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let this = cx.entity().downgrade();
        window.open_dialog(cx, move |dialog, _window, _cx| {
            let discard = this.clone();
            dialog
                .title(tr("未保存的更改"))
                .w(px(460.0))
                .child(
                    Label::new(tr_args(
                        "已打开的 {count} 个文件有未保存的更改。关闭所有文件会丢弃这些修改。",
                        &[("count", dirty_count.to_string())],
                    ))
                    .text_sm(),
                )
                .footer(
                    DialogFooter::new()
                        .child(
                            Button::new("v1-close-all-files-cancel")
                                .label(tr("取消"))
                                .on_click(move |_, window, cx| {
                                    window.close_dialog(cx);
                                }),
                        )
                        .child(
                            Button::new("v1-close-all-files-discard")
                                .danger()
                                .label(tr("不保存并关闭全部"))
                                .on_click(move |_, window, cx| {
                                    window.close_dialog(cx);
                                    let _ = discard.update(cx, |this, cx| {
                                        this.close_all_files_now(window, cx);
                                    });
                                }),
                        ),
                )
        });
    }

    fn close_all_files_now(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let host_id = self.active_host_id().unwrap_or_else(|| "local".to_string());
        let workspace_id = self.active_ws.clone();
        let affected_tabs = {
            let Some(space) = self.current_space_mut() else {
                return;
            };
            let targets: Vec<(String, Vec<String>)> = space
                .layout
                .tabs
                .iter()
                .filter_map(|tab| {
                    let file_panes = tab
                        .leaves()
                        .into_iter()
                        .filter(|pane_id| {
                            space.panes.get(*pane_id).is_some_and(PaneItem::is_file)
                                || space.pending_remote_panes.contains_key(*pane_id)
                        })
                        .map(str::to_string)
                        .collect::<Vec<_>>();
                    (!file_panes.is_empty()).then(|| (tab.id.clone(), file_panes))
                })
                .collect();
            if targets.is_empty() {
                return;
            }
            let mut affected = Vec::new();
            for (tab_id, pane_ids) in targets {
                for pane_id in pane_ids {
                    space.layout.remove_pane(&tab_id, &pane_id);
                    space.panes.remove(&pane_id);
                    space.pending_remote_panes.remove(&pane_id);
                }
                if space.layout.tab(&tab_id).is_some_and(TabLayout::is_empty) {
                    space.layout.remove_tab(&tab_id);
                    space.clear_preview_tab(&tab_id);
                }
                affected.push(tab_id);
            }
            affected
        };
        for tab_id in &affected_tabs {
            self.drop_pane_dock(&host_id, &workspace_id, tab_id);
        }
        self.focus_active_tab(window, cx);
        self.reconcile_marks(cx);
        self.sync_pane_visibility(cx);
        self.persist_layouts(cx);
        cx.notify();
    }

    fn split_active(
        &mut self,
        direction: SplitDirection,
        new_first: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some((tab_id, pane_id)) = self.current_space().and_then(|space| {
            let tab = space.active_tab()?;
            Some((tab.id.clone(), tab.active_pane.clone()?))
        }) else {
            return;
        };
        self.split_pane(&tab_id, &pane_id, direction, new_first, window, cx);
    }

    fn split_pane(
        &mut self,
        tab_id: &str,
        pane_id: &str,
        direction: SplitDirection,
        new_first: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(cwd) = self
            .current_space()
            .and_then(|space| space.panes.get(pane_id))
            .and_then(PaneItem::terminal)
            .map(|terminal| terminal.read(cx).cwd_display())
        else {
            return;
        };
        let remote = self.remote.clone();
        let registry = self.server_sessions.clone();
        let workspace_id = self.active_ws.clone();
        let pane = self.fresh_id('p');
        let split = self.fresh_id('s');
        let Some(space) = self.current_space_mut() else {
            return;
        };
        if let Some(remote) = remote {
            let context = remote_pane_context_from(space, &remote, &registry, &workspace_id);
            let start = cwd
                .starts_with('/')
                .then_some(cwd)
                .or_else(|| space.remote_root.clone());
            Self::install_remote_terminal(space, pane.clone(), context, start, None, window, cx);
        } else {
            Self::install_local_terminal(space, pane.clone(), PathBuf::from(cwd), window, cx);
        }
        if !space
            .layout
            .split_pane(tab_id, pane_id, direction, split, pane.clone(), 0.5)
        {
            if let Some(PaneItem {
                kind: PaneKind::Terminal(terminal),
                ..
            }) = space.panes.remove(&pane)
            {
                terminal.update(cx, |terminal, cx| {
                    if terminal.is_server_session() {
                        terminal.close_server_session(cx);
                    }
                    terminal.kill(cx);
                });
            }
            registry.remove(&ServerSessionKey {
                workspace_id,
                pane_id: pane,
            });
            return;
        }
        if new_first {
            space.layout.swap_panes(tab_id, pane_id, &pane);
        }
        space.layout.set_active_pane(tab_id, &pane);
        self.focus_active_tab(window, cx);
        self.reconcile_marks(cx);
        self.sync_pane_visibility(cx);
        self.persist_layouts(cx);
        cx.notify();
    }

    fn drop_pane_dock(&mut self, host_id: &str, workspace_id: &str, tab_id: &str) {
        self.pane_docks
            .remove(&pane_dock_key(host_id, workspace_id, tab_id));
    }

    fn drop_workspace_pane_docks(&mut self, host_id: &str, workspace_id: &str) {
        let prefix = format!("{host_id}:{workspace_id}:");
        self.pane_docks.retain(|key, _| !key.starts_with(&prefix));
    }

    fn drop_host_pane_docks(&mut self, host_id: &str) {
        let prefix = format!("{host_id}:");
        self.pane_docks.retain(|key, _| !key.starts_with(&prefix));
    }

    /// A cached tab/workspace Dock can still be zoomed while it is not the
    /// active tab being painted. Clear that state before activating a different
    /// session pane; clicking the zoomed pane itself keeps the zoom.
    fn clear_pane_dock_zoom(
        &mut self,
        workspace_id: &str,
        tab_id: &str,
        pane_id: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let host_id = self.active_host_id().unwrap_or_else(|| "local".to_string());
        let key = pane_dock_key(&host_id, workspace_id, tab_id);
        if let Some(area) = self.pane_docks.get(&key).cloned() {
            area.update(cx, |area, cx| {
                area.clear_zoom_unless_pane(pane_id, window, cx);
            });
        }
    }

    fn activate_session_pane(
        &mut self,
        workspace_id: &str,
        tab_id: &str,
        pane_id: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.clear_pane_dock_zoom(workspace_id, tab_id, pane_id, window, cx);
        if self.active_ws != workspace_id {
            self.activate_workspace(workspace_id, window, cx);
        }
        self.activate_pane(tab_id, pane_id, window, cx);
    }

    fn activate_pane(
        &mut self,
        tab_id: &str,
        pane_id: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let host_id = self.active_host_id();
        let workspace_id = self.active_ws.clone();
        self.restore_deferred_remote_terminal(pane_id, window, cx);
        let still_deferred = self
            .spaces
            .get(&workspace_id)
            .is_some_and(|space| space.deferred_remote_terminals.contains_key(pane_id));
        let Some(space) = self.current_space_mut() else {
            return;
        };
        if !space.layout.activate_tab(tab_id) || !space.layout.set_active_pane(tab_id, pane_id) {
            return;
        }
        if let Some(editor) = space.panes.get(pane_id).and_then(PaneItem::editor).cloned() {
            editor.update(cx, |pane, cx| pane.check_external(window, cx));
        }
        self.focus_active_tab(window, cx);
        self.sync_pane_visibility(cx);
        self.persist_layouts(cx);
        cx.notify();
        if still_deferred
            && !self.remote_connected()
            && let Some(host_id) = host_id
        {
            self.request_deferred_activation(host_id, workspace_id, tab_id, pane_id, window, cx);
        }
    }

    fn restore_deferred_remote_terminal(
        &mut self,
        pane_id: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(remote) = self
            .remote
            .as_ref()
            .filter(|remote| remote.control.is_connected_now())
            .cloned()
        else {
            // Keep the deferred record while the host is down so a later
            // reconnect can still activate it; never bind it to a dead pool.
            return false;
        };
        let registry = self.server_sessions.clone();
        let workspace_id = self.active_ws.clone();
        let Some(space) = self.spaces.get_mut(&workspace_id) else {
            return false;
        };
        if space.panes.contains_key(pane_id) {
            return false;
        }
        let Some(record) = take_deferred_remote_terminal(
            &mut space.deferred_remote_terminals,
            &space.layout,
            pane_id,
        ) else {
            return false;
        };
        let context = remote_pane_context_from(space, &remote, &registry, &workspace_id);
        master_record_restore(
            space,
            pane_id,
            record,
            Some(context),
            &mut self.pending_session,
            window,
            cx,
        );
        self.reconcile_marks(cx);
        self.persist_layouts(cx);
        cx.notify();
        true
    }

    /// Drop a FILES row on a terminal: hand the row's absolute path to that
    /// shell. The file itself is never moved or copied; quoting follows the
    /// target pane, so an SSH pane gets POSIX quoting.
    fn insert_dropped_paths(
        &mut self,
        tab_id: &str,
        pane_id: &str,
        drag: &FileDrag,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if drag.paths.is_empty() || drag.paths.iter().all(|path| path.is_empty()) {
            return;
        }
        let terminal = self
            .current_space()
            .and_then(|space| space.panes.get(pane_id))
            .and_then(|pane| pane.terminal().cloned());
        let Some(terminal) = terminal else {
            return;
        };
        let remote_pane = terminal.read(cx).is_remote();
        // A local path typed into a remote shell (or the reverse) points at a
        // file that does not exist on the other side.
        if drag.remote != remote_pane {
            window.push_notification(
                Notification::error(tr("本地路径只能拖入本地终端，远程路径只能拖入远程终端")),
                cx,
            );
            return;
        }
        let Some(root) = self
            .workspaces
            .get(&drag.ws)
            .map(|workspace| workspace.root_display())
        else {
            return;
        };
        let line = dropped_path_line(&drag.paths, &root, drag.remote, shell_kind_for(remote_pane));
        if line.is_empty() {
            return;
        }
        self.activate_pane(tab_id, pane_id, window, cx);
        terminal.read(cx).write_text(&line);
    }

    fn focus_next_pane(&mut self, forward: bool, window: &mut Window, cx: &mut Context<Self>) {
        let Some(space) = self.current_space() else {
            return;
        };
        let Some(tab) = space.active_tab() else {
            return;
        };
        let leaves: Vec<String> = tab.leaves().into_iter().map(str::to_string).collect();
        if leaves.is_empty() {
            return;
        }
        let current = tab
            .active_pane
            .as_ref()
            .and_then(|active| leaves.iter().position(|pane| pane == active))
            .unwrap_or(0);
        let next = if forward {
            (current + 1) % leaves.len()
        } else {
            (current + leaves.len() - 1) % leaves.len()
        };
        let tab_id = tab.id.clone();
        let pane_id = leaves[next].clone();
        self.activate_pane(&tab_id, &pane_id, window, cx);
    }

    /// Close the tab that shows `editor`, identified by entity rather than
    /// index so a dialog cannot close a different tab after a reorder.
    fn close_editor_tab(
        &mut self,
        editor: &Entity<EditorPane>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(pane_id) = self.current_space().and_then(|space| {
            space.panes.iter().find_map(|(pane_id, pane)| {
                pane.editor()
                    .is_some_and(|open| open.entity_id() == editor.entity_id())
                    .then(|| pane_id.clone())
            })
        }) else {
            return;
        };
        self.close_pane_now(&pane_id, window, cx);
    }

    fn clear_tab_layout_drop(&mut self, cx: &mut Context<Self>) {
        if self.tab_layout_drop.take().is_some() {
            cx.notify();
        }
    }

    fn compute_tab_layout_drop(
        &self,
        drag: &TabDrag,
        bounds: Bounds<Pixels>,
        position: gpui_kit::Point<Pixels>,
    ) -> Option<TabLayoutDropPreview> {
        let space = self.current_space()?;
        let target_tab = space.layout.active()?;
        if drag.tab_id == target_tab.id || space.layout.tab(&drag.tab_id).is_none() {
            return None;
        }
        let root = target_tab.root.as_ref()?;
        let width = bounds.size.width.as_f32();
        let height = bounds.size.height.as_f32();
        if width <= 0.0 || height <= 0.0 {
            return None;
        }
        let x = position.x.as_f32() - bounds.origin.x.as_f32();
        let y = position.y.as_f32() - bounds.origin.y.as_f32();
        let mut slots = Vec::new();
        if let Some(zoomed) = target_tab.zoomed_pane() {
            slots.push((
                zoomed.to_string(),
                PaneSlotRect {
                    left: 0.0,
                    top: 0.0,
                    width,
                    height,
                },
            ));
        } else {
            collect_pane_slots(
                root,
                PaneSlotRect {
                    left: 0.0,
                    top: 0.0,
                    width,
                    height,
                },
                &mut slots,
            );
        }
        let (target_pane_id, rect) = slots
            .iter()
            .find(|(_, rect)| rect.contains(x, y))
            .or_else(|| {
                slots.iter().min_by(|(_, left), (_, right)| {
                    left.center_distance(x, y)
                        .total_cmp(&right.center_distance(x, y))
                })
            })?
            .clone();
        let placement = tab_drop_placement(rect, x, y);
        let highlight = rect.highlight(placement);
        Some(TabLayoutDropPreview {
            source_tab_id: drag.tab_id.clone(),
            target_tab_id: target_tab.id.clone(),
            target_pane_id,
            placement,
            left: highlight.left,
            top: highlight.top,
            width: highlight.width,
            height: highlight.height,
        })
    }

    fn update_tab_layout_drop(
        &mut self,
        drag: &TabDrag,
        bounds: Bounds<Pixels>,
        position: gpui_kit::Point<Pixels>,
        cx: &mut Context<Self>,
    ) {
        let next = if bounds.contains(&position) {
            self.compute_tab_layout_drop(drag, bounds, position)
        } else {
            None
        };
        if self.tab_layout_drop != next {
            self.tab_layout_drop = next;
            cx.notify();
        }
    }

    /// Merge the dragged top-level tab into the active tab as a split at the
    /// previewed pane edge. Sessions in both tabs keep running; only the
    /// layout tree changes.
    fn drop_tab_into_pane(&mut self, drag: &TabDrag, window: &mut Window, cx: &mut Context<Self>) {
        let Some(preview) = self.tab_layout_drop.take() else {
            self.clear_tab_layout_drop(cx);
            return;
        };
        if preview.source_tab_id != drag.tab_id {
            self.clear_tab_layout_drop(cx);
            return;
        }
        let (direction, source_first) = match preview.placement {
            Placement::Left => (SplitDirection::Row, true),
            Placement::Right => (SplitDirection::Row, false),
            Placement::Top => (SplitDirection::Column, true),
            Placement::Bottom => (SplitDirection::Column, false),
        };
        let split_id = self.fresh_id('s');
        let host_id = self.active_host_id().unwrap_or_else(|| "local".to_string());
        let workspace_id = self.active_ws.clone();
        let merged = {
            let Some(space) = self.current_space_mut() else {
                return;
            };
            let merged = space.layout.merge_tab_into(
                &drag.tab_id,
                &preview.target_tab_id,
                &preview.target_pane_id,
                direction,
                source_first,
                split_id,
                0.5,
            );
            if merged {
                // A merged tab is no longer a replaceable single-pane preview.
                space.clear_preview_tab(&drag.tab_id);
                space.clear_preview_tab(&preview.target_tab_id);
            }
            merged
        };
        if !merged {
            cx.notify();
            return;
        }
        self.pane_docks
            .remove(&pane_dock_key(&host_id, &workspace_id, &drag.tab_id));
        self.focus_active_tab(window, cx);
        self.reconcile_marks(cx);
        self.sync_pane_visibility(cx);
        self.persist_layouts(cx);
        cx.notify();
    }

    fn set_pane_tab_drop(&mut self, next: Option<PaneTabDropPreview>, cx: &mut Context<Self>) {
        if self.pane_tab_drop != next {
            self.pane_tab_drop = next;
            cx.notify();
        }
    }

    fn update_pane_tab_drop(
        &mut self,
        pane_id: &str,
        insertion_index: Option<usize>,
        pointer_on_left: Option<bool>,
        cx: &mut Context<Self>,
    ) {
        let next = insertion_index.and_then(|insertion_index| {
            let space = self.current_space()?;
            space.layout.pane_tab(pane_id)?;
            let pointer_on_left = pointer_on_left
                .or_else(|| {
                    self.pane_tab_drop
                        .as_ref()
                        .filter(|preview| preview.pane_id == pane_id)
                        .map(|preview| preview.pointer_on_left)
                })
                .unwrap_or(false);
            Some(PaneTabDropPreview {
                pane_id: pane_id.to_string(),
                insertion_index: insertion_index.min(space.layout.tabs.len()),
                pointer_on_left,
            })
        });
        self.set_pane_tab_drop(next, cx);
    }

    fn clear_pane_tab_drop(&mut self, cx: &mut Context<Self>) {
        self.set_pane_tab_drop(None, cx);
    }

    fn drop_pane_into_new_tab(
        &mut self,
        drag: &AnyDrag,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let preview = self.pane_tab_drop.take();
        let Some(pane_id) = crate::pane_dock::dragged_pane_id(drag).map(str::to_string) else {
            cx.notify();
            return;
        };
        let insertion_index = preview
            .filter(|preview| preview.pane_id == pane_id)
            .map(|preview| preview.insertion_index);
        self.detach_pane_into_new_tab(&pane_id, insertion_index, window, cx);
    }

    /// Move one pane out of its tab into a new tab. The new tab takes the
    /// pane's title when the source tab keeps other panes, or preserves the
    /// source tab's title when the pane was alone.
    fn detach_pane_into_new_tab(
        &mut self,
        pane_id: &str,
        insertion_index: Option<usize>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let host_id = self.active_host_id().unwrap_or_else(|| "local".to_string());
        let workspace_id = self.active_ws.clone();
        let new_tab_id = self.fresh_id('t');
        let Some(space) = self.current_space_mut() else {
            cx.notify();
            return;
        };
        let Some(source_tab_id) = space.layout.pane_tab(pane_id).map(|tab| tab.id.clone()) else {
            cx.notify();
            return;
        };
        let source_tab_title = space
            .layout
            .tab(&source_tab_id)
            .map(|tab| tab.title.clone())
            .unwrap_or_default();
        let single_pane_source = space
            .layout
            .tab(&source_tab_id)
            .is_some_and(|tab| tab.leaves().len() <= 1);
        let title = if single_pane_source {
            source_tab_title.clone()
        } else {
            space
                .panes
                .get(pane_id)
                .map(|pane| pane.title(cx).to_string())
                .or_else(|| {
                    space
                        .pending_remote_panes
                        .get(pane_id)
                        .map(|pending| pending.record().title.clone())
                })
                .or_else(|| {
                    space
                        .deferred_remote_terminals
                        .get(pane_id)
                        .map(|record| record.title.clone())
                })
                .map(|title| title.trim().to_string())
                .filter(|title| !title.is_empty())
                .unwrap_or_else(|| source_tab_title.clone())
        };
        let title = if title.trim().is_empty() {
            next_numbered_title(space.layout.tabs.iter().map(|tab| tab.title.as_str()))
        } else {
            title
        };
        let index = insertion_index.unwrap_or(space.layout.tabs.len());
        if !space
            .layout
            .move_pane_to_new_tab(&source_tab_id, pane_id, new_tab_id, title, index)
        {
            cx.notify();
            return;
        }
        space.clear_preview_tab(&source_tab_id);
        // Drop the source tab's cached Dock even when the tab survives: its
        // panels hold a strong reference to the pane that just moved into the
        // new tab, which would otherwise pin the pane after it is closed.
        self.drop_pane_dock(&host_id, &workspace_id, &source_tab_id);
        self.focus_active_tab(window, cx);
        self.reconcile_marks(cx);
        self.sync_pane_visibility(cx);
        self.persist_layouts(cx);
        cx.notify();
    }

    fn reorder_tab_on_drop(
        &mut self,
        source_tab_id: &str,
        target_tab_id: &str,
        cx: &mut Context<Self>,
    ) {
        let Some(space) = self.current_space_mut() else {
            return;
        };
        let Some(source_index) = space
            .layout
            .tabs
            .iter()
            .position(|tab| tab.id == source_tab_id)
        else {
            return;
        };
        let Some(target_index) = space
            .layout
            .tabs
            .iter()
            .position(|tab| tab.id == target_tab_id)
        else {
            return;
        };
        if !space.layout.move_tab(
            source_tab_id,
            target_tab_id,
            tab_drop_after_target(source_index, target_index),
        ) {
            return;
        }
        self.persist_layouts(cx);
        cx.notify();
    }

    fn move_tab_to_end(&mut self, tab_id: &str, cx: &mut Context<Self>) {
        let Some(space) = self.current_space_mut() else {
            return;
        };
        let Some(last_tab_id) = space.layout.tabs.last().map(|tab| tab.id.clone()) else {
            return;
        };
        if last_tab_id == tab_id || !space.layout.move_tab(tab_id, &last_tab_id, true) {
            return;
        }
        self.persist_layouts(cx);
        cx.notify();
    }

    fn select_tab(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        let target = self
            .current_space()
            .and_then(|space| space.layout.tabs.get(index))
            .and_then(|tab| {
                tab.active_pane
                    .clone()
                    .map(|pane_id| (tab.id.clone(), pane_id))
            });
        if let Some((tab_id, pane_id)) = target {
            let host_id = self.active_host_id();
            self.restore_deferred_remote_terminal(&pane_id, window, cx);
            let workspace_id = self.active_ws.clone();
            let still_deferred = self
                .spaces
                .get(&workspace_id)
                .is_some_and(|space| space.deferred_remote_terminals.contains_key(&pane_id));
            if still_deferred
                && !self.remote_connected()
                && let Some(host_id) = host_id
            {
                self.request_deferred_activation(
                    host_id,
                    workspace_id,
                    &tab_id,
                    &pane_id,
                    window,
                    cx,
                );
            }
        }
        let Some(space) = self.current_space_mut() else {
            return;
        };
        let Some(tab) = space.layout.tabs.get(index).cloned() else {
            return;
        };
        if space.layout.activate_tab(&tab.id) {
            if let Some(editor) = space.pane_in_tab(&tab).and_then(PaneItem::editor).cloned() {
                editor.update(cx, |pane, cx| pane.check_external(window, cx));
            }
            self.focus_active_tab(window, cx);
            self.sync_pane_visibility(cx);
            self.persist_layouts(cx);
            cx.notify();
        }
    }

    fn select_relative_tab(&mut self, forward: bool, window: &mut Window, cx: &mut Context<Self>) {
        let Some((current, len)) = self.current_space().map(|space| {
            let current = space
                .layout
                .active_tab
                .as_deref()
                .and_then(|active| space.layout.tabs.iter().position(|tab| tab.id == active))
                .unwrap_or(0);
            (current, space.layout.tabs.len())
        }) else {
            return;
        };
        if len == 0 {
            return;
        }
        self.select_tab(relative_tab_index(current, len, forward), window, cx);
    }

    /// A remote terminal finished connecting. Move keyboard focus into its
    /// view only if it is still the active pane and the user has not moved
    /// focus to another control since asking to connect.
    fn focus_connected_terminal(
        &mut self,
        pane_id: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.any_overlay_open() || window.has_active_dialog(cx) {
            return;
        }
        if self.current_space().and_then(Space::active_pane_id) != Some(pane_id) {
            return;
        }
        let Some(terminal) = self
            .current_space()
            .and_then(|space| space.panes.get(pane_id))
            .and_then(PaneItem::terminal)
            .cloned()
        else {
            return;
        };
        terminal.update(cx, |pane, cx| {
            if pane.take_connect_focus(window, cx) {
                pane.grab_focus(window, cx);
            }
        });
    }

    /// Give focus to the active control: the terminal, the editor, or the
    /// shell itself when no tab is open.
    fn focus_active_tab(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(pane) = self.current_space().and_then(Space::active_pane) else {
            self.root_focus.focus(window, cx);
            return;
        };
        match &pane.kind {
            PaneKind::Terminal(terminal) => {
                terminal.update(cx, |pane, cx| pane.grab_focus(window, cx));
            }
            PaneKind::Editor(editor) => editor.update(cx, |pane, cx| pane.focus(window, cx)),
            // The kit viewer owns the keyboard: focus it so its native
            // scroll/selection/copy keys work. Without a viewer (loading or
            // error) the shell keeps the root focus.
            PaneKind::Diff(diff) => {
                if !diff.update(cx, |pane, cx| pane.focus(window, cx)) {
                    self.root_focus.focus(window, cx);
                }
            }
        }
    }

    /// Pin the active preview tab, then save it when it is an editor. Returns
    /// whether the file was written.
    fn save_active_editor(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let Some((tab_id, editor)) = self.current_space().and_then(|space| {
            let tab = space.active_tab()?;
            Some((tab.id.clone(), space.active_pane()?.editor().cloned()))
        }) else {
            return false;
        };
        let was_preview = self
            .current_space()
            .is_some_and(|space| space.is_preview_tab(&tab_id));
        if let Some(space) = self.current_space_mut() {
            space.clear_preview_tab(&tab_id);
        }
        // Preview tabs are not written to layouts.json until pinned; persist
        // now so the newly pinned file or diff tab survives a restart.
        if was_preview {
            self.persist_layouts(cx);
        }
        let Some(editor) = editor else {
            return false;
        };
        editor.update(cx, |pane, cx| pane.save(window, cx, false)) == SaveOutcome::Saved
    }

    /// `stat` every editor tab in the active workspace after the window
    /// becomes active again.
    fn check_open_editors(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let editors: Vec<Entity<EditorPane>> = self
            .current_space()
            .map(|space| {
                space
                    .panes
                    .values()
                    .filter_map(PaneItem::editor)
                    .cloned()
                    .collect()
            })
            .unwrap_or_default();
        for editor in editors {
            editor.update(cx, |pane, cx| pane.check_external(window, cx));
        }
    }

    fn autosave_all_editors(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let editors: Vec<Entity<EditorPane>> = self
            .spaces
            .values()
            .flat_map(|space| space.panes.values())
            .filter_map(PaneItem::editor)
            .cloned()
            .collect();
        for editor in editors {
            editor.update(cx, |pane, cx| {
                pane.autosave_if_needed(window, cx);
            });
        }
    }

    /// Ask before closing a tab with unsaved edits. Cancel keeps the buffer,
    /// Discard closes without writing, Save writes first and closes only when
    /// the write succeeds.
    fn confirm_close_dirty(
        &mut self,
        editor: Entity<EditorPane>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let this = cx.entity().downgrade();
        let title = editor.read(cx).title();
        window.open_dialog(cx, move |dialog, _window, _cx| {
            let discard = this.clone();
            let save = this.clone();
            let discard_editor = editor.clone();
            let save_editor = editor.clone();
            let title = title.clone();
            dialog
                .title(tr("未保存的更改"))
                .w(px(460.0))
                .child(
                    Label::new(tr_args(
                        "「{title}」有未保存的更改。",
                        &[("title", title.to_string())],
                    ))
                    .text_sm(),
                )
                .footer(
                    DialogFooter::new()
                        .child(Button::new("v1-close-cancel").label(tr("取消")).on_click(
                            move |_, window, cx| {
                                window.close_dialog(cx);
                            },
                        ))
                        .child(
                            Button::new("v1-close-discard")
                                .danger()
                                .label(tr("不保存"))
                                .on_click(move |_, window, cx| {
                                    window.close_dialog(cx);
                                    let _ = discard.update(cx, |this, cx| {
                                        this.close_editor_tab(&discard_editor, window, cx);
                                    });
                                }),
                        )
                        .child(
                            Button::new("v1-close-save")
                                .primary()
                                .label(tr("保存"))
                                .on_click(move |_, window, cx| {
                                    window.close_dialog(cx);
                                    let _ = save.update(cx, |this, cx| {
                                        let outcome = save_editor
                                            .update(cx, |pane, cx| pane.save(window, cx, false));
                                        match outcome {
                                            SaveOutcome::Saved => {
                                                this.close_editor_tab(&save_editor, window, cx);
                                            }
                                            SaveOutcome::Pending => {
                                                // Close when the remote write
                                                // reports back; a failure keeps
                                                // the tab open with its banner.
                                                this.pending_close = Some(save_editor.clone());
                                            }
                                            SaveOutcome::Failed => {
                                                this.refresh_git(cx);
                                            }
                                        }
                                    });
                                }),
                        ),
                )
        });
    }

    // -- FILES -----------------------------------------------------------

    /// Drop the active watcher or server event subscription and invalidate
    /// any event already queued for the UI thread. Hiding the dock calls this
    /// immediately.
    fn stop_files_watcher(&mut self) {
        if let Some(stop) = self.files_watcher_stop.take() {
            let _ = stop.send(WatchMessage::Stop);
        }
        self.files_watcher = None;
        self.files_watcher_workspace = None;
        self.watcher_generation = self.watcher_generation.wrapping_add(1);
        self.files_generation = self.files_generation.wrapping_add(1);
        self.stop_server_events();
    }

    /// Watch the active workspace while the right dock is visible. Local
    /// workspaces use the recursive `notify` watcher; server workspaces use
    /// the connection's event subscription; SFTP has neither and relies on
    /// the manual refresh action.
    fn restart_files_watcher(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.stop_files_watcher();
        if !self.tool_visible {
            return;
        }
        if self.current_server_backend().is_some() {
            self.start_server_events(window, cx);
            return;
        }
        if self.is_remote() {
            return;
        }
        let Some(root) = self
            .current_space()
            .filter(|space| !space.is_remote())
            .map(|space| space.root.clone())
        else {
            return;
        };
        let (tx, rx) = async_channel::bounded(1);
        let (event_tx, event_rx) = std::sync::mpsc::channel();
        let stop_tx = event_tx.clone();
        let mut watcher = match notify::recommended_watcher(move |result| {
            let _ = event_tx.send(WatchMessage::Event(result));
        }) {
            Ok(watcher) => watcher,
            Err(error) => {
                log::warn!("1.0 file watcher: {error}");
                return;
            }
        };
        if let Err(error) = watcher.watch(&root, RecursiveMode::Recursive) {
            log::warn!("1.0 file watcher {}: {error}", root.display());
            return;
        }
        self.files_watcher = Some(watcher);
        self.files_watcher_stop = Some(stop_tx);
        let watcher_generation = self.watcher_generation;
        let watcher_ws = self.active_ws.clone();
        self.files_watcher_workspace = Some(watcher_ws.clone());

        let watch_root = root.clone();
        std::thread::spawn(move || run_files_watcher_events(event_rx, watch_root, tx));

        cx.spawn_in(window, async move |this, cx| {
            while let Ok(batch) = rx.recv().await {
                let _ = this.update_in(cx, |this, window, cx| {
                    if this.files_watcher_workspace.as_deref() != Some(watcher_ws.as_str())
                        || !watcher_event_is_current(
                            this.tool_visible,
                            &this.active_ws,
                            &watcher_ws,
                            watcher_generation,
                            this.watcher_generation,
                        )
                    {
                        return;
                    }
                    this.handle_watch_batch(batch, window, cx);
                });
            }
        })
        .detach();
    }

    fn stop_server_events(&mut self) {
        if let Some(stop) = self.server_events_stop.take() {
            let _ = stop.try_send(());
        }
        self.server_events_generation = self.server_events_generation.wrapping_add(1);
    }

    fn clear_server_events_state(&mut self, guard: &ServerEventGuard) {
        if self.server_events_generation == guard.task_generation {
            self.server_events_stop = None;
            self.server_events_generation = self.server_events_generation.wrapping_add(1);
        }
    }

    fn server_events_are_current(&self, guard: &ServerEventGuard) -> bool {
        guard_is_current(
            self.tool_visible,
            self.host_generation,
            &self.active_ws,
            self.server_events_generation,
            guard,
        )
    }

    /// Subscribe the active server workspace to files, Git and lag events.
    /// The task reloads snapshots once the subscription is in place, so a
    /// change between the initial listing and `events.subscribe` cannot be
    /// missed.
    fn start_server_events(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(server) = self.current_server_backend() else {
            return;
        };
        self.server_events_generation = self.server_events_generation.wrapping_add(1);
        let guard = ServerEventGuard {
            workspace_id: self.active_ws.clone(),
            host_generation: self.host_generation,
            task_generation: self.server_events_generation,
        };
        let (stop_tx, stop_rx) = async_channel::bounded(1);
        self.server_events_stop = Some(stop_tx);
        let topics = subscription_topics();
        cx.spawn_in(window, async move |this, cx| {
            let mut subscription = match server.subscribe_events(topics.clone()).resolve().await {
                Ok(subscription) => subscription,
                Err(error) => {
                    log::warn!("1.0 server events: subscribe failed: {error}");
                    let guard = guard.clone();
                    let _ = this.update_in(cx, move |this, _window, _cx| {
                        this.clear_server_events_state(&guard);
                    });
                    return;
                }
            };
            // A stop requested while `events.subscribe` was in flight still
            // has to remove the server-side topic filter before exiting.
            if !matches!(stop_rx.try_recv(), Err(async_channel::TryRecvError::Empty)) {
                let _ = subscription.unsubscribe(Vec::new());
                return;
            }
            let mut cursor = ServerEventCursor::new(
                guard.workspace_id.clone(),
                subscription.generation(),
                subscription.last_seq(),
            );
            let ready_guard = guard.clone();
            let ready = this
                .update_in(cx, move |this, window, cx| {
                    if !this.server_events_are_current(&ready_guard) {
                        return false;
                    }
                    if this.tool_visible {
                        this.reload_files(window, cx);
                        this.refresh_git_async(cx);
                    }
                    true
                })
                .unwrap_or(false);
            if !ready {
                let _ = subscription.unsubscribe(Vec::new());
                return;
            }
            loop {
                tokio::select! {
                    biased;
                    _ = stop_rx.recv() => {
                        let _ = subscription.unsubscribe(Vec::new());
                        return;
                    }
                    event = subscription.recv() => {
                        let Some(event) = event else {
                            // The connection or event channel closed. Leave
                            // state clean so a reconnected backend subscribes
                            // again instead of keeping a dead task.
                            let guard = guard.clone();
                            let _ = this.update_in(cx, move |this, _window, _cx| {
                                this.clear_server_events_state(&guard);
                            });
                            return;
                        };
                        match cursor.on_event(&event) {
                            EventDecision::Ignore => {}
                            EventDecision::Apply(action) => {
                                let guard = guard.clone();
                                let current = this
                                    .update_in(cx, move |this, window, cx| {
                                        if !this.server_events_are_current(&guard) {
                                            return false;
                                        }
                                        if this.tool_visible {
                                            this.apply_server_event_action(action, window, cx);
                                        }
                                        true
                                    })
                                    .unwrap_or(false);
                                if !current {
                                    let _ = subscription.unsubscribe(Vec::new());
                                    return;
                                }
                            }
                            EventDecision::Backfill { after_seq } => {
                                let result = tokio::select! {
                                    biased;
                                    _ = stop_rx.recv() => {
                                        let _ = subscription.unsubscribe(Vec::new());
                                        return;
                                    }
                                    result = subscription
                                        .events_since(after_seq, topics.clone())
                                        .resolve() => result,
                                };
                                match result {
                                    Ok(result) => match cursor.on_backfill(&result) {
                                        BackfillDecision::Ignore => {}
                                        BackfillDecision::Reset { .. } => {
                                            let guard = guard.clone();
                                            let current = this
                                                .update_in(cx, move |this, window, cx| {
                                                    if !this.server_events_are_current(&guard) {
                                                        return false;
                                                    }
                                                    if this.tool_visible {
                                                        this.apply_server_event_action(
                                                            ServerEventAction::ReloadAll,
                                                            window,
                                                            cx,
                                                        );
                                                    }
                                                    true
                                                })
                                                .unwrap_or(false);
                                            if !current {
                                                let _ = subscription.unsubscribe(Vec::new());
                                                return;
                                            }
                                        }
                                        BackfillDecision::Apply { actions, .. } => {
                                            if actions.is_empty() {
                                                continue;
                                            }
                                            let guard = guard.clone();
                                            let current = this
                                                .update_in(cx, move |this, window, cx| {
                                                    if !this.server_events_are_current(&guard) {
                                                        return false;
                                                    }
                                                    if this.tool_visible {
                                                        for action in actions {
                                                            this.apply_server_event_action(
                                                                action, window, cx,
                                                            );
                                                        }
                                                    }
                                                    true
                                                })
                                                .unwrap_or(false);
                                            if !current {
                                                let _ = subscription.unsubscribe(Vec::new());
                                                return;
                                            }
                                        }
                                    },
                                    Err(error) => {
                                        log::warn!(
                                            "1.0 server events: backfill failed: {error}"
                                        );
                                        cursor.on_backfill_error(event.seq);
                                        let guard = guard.clone();
                                        let current = this
                                            .update_in(cx, move |this, window, cx| {
                                                if !this.server_events_are_current(&guard) {
                                                    return false;
                                                }
                                                if this.tool_visible {
                                                    this.apply_server_event_action(
                                                        ServerEventAction::ReloadAll,
                                                        window,
                                                        cx,
                                                    );
                                                }
                                                true
                                            })
                                            .unwrap_or(false);
                                        if !current {
                                            let _ = subscription.unsubscribe(Vec::new());
                                            return;
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            }
        })
        .detach();
    }

    fn apply_server_event_action(
        &mut self,
        action: ServerEventAction,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match action {
            ServerEventAction::Files {
                tree_paths,
                overflow,
                git_changed,
            } => {
                let affected = self
                    .current_space()
                    .map(|space| {
                        if overflow {
                            let mut dirs: Vec<_> = space.files.children.keys().cloned().collect();
                            dirs.sort();
                            dirs
                        } else {
                            loaded_dirs_for_watch(
                                &space.files.children,
                                &space.files.dirs,
                                &tree_paths,
                            )
                        }
                    })
                    .unwrap_or_default();
                self.reload_watched_dirs(affected, window, cx);
                if git_changed {
                    self.refresh_git_async(cx);
                }
            }
            ServerEventAction::Git => self.refresh_git_async(cx),
            ServerEventAction::ReloadAll => {
                self.reload_files(window, cx);
                self.refresh_git_async(cx);
            }
        }
    }

    fn handle_watch_batch(
        &mut self,
        batch: WatchBatch,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !batch.tree_paths.is_empty() {
            let affected = self
                .current_space()
                .map(|space| {
                    if batch.overflow {
                        let mut dirs: Vec<_> = space.files.children.keys().cloned().collect();
                        dirs.sort();
                        dirs
                    } else {
                        loaded_dirs_for_watch(
                            &space.files.children,
                            &space.files.dirs,
                            &batch.tree_paths,
                        )
                    }
                })
                .unwrap_or_default();
            self.reload_watched_dirs(affected, window, cx);
        }
        // Any non-access filesystem event can change Git state. Whether the
        // path is ignored, generated, or inside `.git` is Git's decision.
        self.refresh_git_async(cx);
    }

    /// Re-list only loaded directories affected by a coalesced structural
    /// event batch. The event is the source of truth: a preserved or coarse
    /// directory mtime must not suppress a visible change.
    fn reload_watched_dirs(
        &mut self,
        dirs: Vec<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if dirs.is_empty() || !self.tool_visible {
            return;
        }
        let Some(space) = self.current_space() else {
            return;
        };
        let Some(backend) = space.backend.clone() else {
            return;
        };
        let changed = dirs;

        let ws_id = self.active_ws.clone();
        let host_generation = self.host_generation;
        self.files_generation = self.files_generation.wrapping_add(1);
        let files_generation = self.files_generation;
        let show_hidden_files = cx.global::<Prefs>().show_hidden_files;
        cx.spawn_in(window, async move |this, cx| {
            let mut loaded = Vec::new();
            let mut missing = Vec::new();
            for dir in changed {
                match backend.list(&dir, show_hidden_files).resolve().await {
                    Ok(listing) => loaded.push((dir, listing.entries)),
                    Err(FsError::NotFound(_)) => missing.push(dir),
                    Err(_) => {}
                }
            }
            let _ = this.update_in(cx, |this, _window, cx| {
                if this.host_generation != host_generation
                    || !this.tool_visible
                    || this.active_ws != ws_id
                    || this.files_generation != files_generation
                {
                    return;
                }
                let Some(space) = this.spaces.get_mut(&ws_id) else {
                    return;
                };
                if loaded.is_empty() && missing.is_empty() {
                    return;
                }
                for dir in missing {
                    space.files.forget_subtree(&dir);
                }
                for (dir, entries) in loaded {
                    space.files.insert_children(&dir, entries);
                }
                space.files.rebuild(cx);
                this.refresh_tool_panels(cx);
                cx.notify();
            });
        })
        .detach();
    }

    /// Toggle hidden entries for the FILES tree and refresh every loaded tree
    /// so the choice applies immediately. The preference is persisted.
    pub(crate) fn toggle_hidden_files(
        &mut self,
        ws_id: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.active_ws != ws_id {
            return;
        }
        prefs::update(cx, |prefs| {
            prefs.show_hidden_files = !prefs.show_hidden_files;
        });
        for space in self.spaces.values_mut() {
            space.files.children.clear();
            space.files.dirs.clear();
            space.files.rebuild(cx);
        }
        self.reload_files(window, cx);
        self.refresh_tool_panels(cx);
        cx.notify();
    }

    pub(crate) fn reload_files(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.tool_visible {
            return;
        }
        let mut expanded = self
            .current_space()
            .map(|space| {
                space
                    .files
                    .expanded
                    .iter()
                    .filter(|path| !path.is_empty())
                    .cloned()
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default();
        expanded.sort();
        let Some(backend) = self.current_space().and_then(Space::backend).cloned() else {
            // A failed SFTP handshake leaves the workspace without a backend;
            // Refresh retries it instead of leaving FILES empty forever.
            if self.is_remote()
                && let Some(root) = self
                    .current_space()
                    .and_then(|space| space.remote_root.clone())
            {
                let ws_id = self.active_ws.clone();
                self.connect_remote_backend(ws_id, root, window, cx);
            }
            return;
        };
        let ws_id = self.active_ws.clone();
        let host_generation = self.host_generation;
        self.files_generation = self.files_generation.wrapping_add(1);
        let files_generation = self.files_generation;
        let show_hidden_files = cx.global::<Prefs>().show_hidden_files;
        cx.spawn_in(window, async move |this, cx| {
            let root = backend.list("", show_hidden_files).resolve().await;
            let mut children = Vec::new();
            if root.is_ok() {
                for directory in expanded {
                    if let Ok(listing) = backend.list(&directory, show_hidden_files).resolve().await
                    {
                        children.push((directory, listing.entries));
                    }
                }
            }
            let _ = this.update_in(cx, |this, window, cx| {
                if this.host_generation != host_generation
                    || !this.tool_visible
                    || this.active_ws != ws_id
                    || this.files_generation != files_generation
                {
                    return;
                }
                let Some(space) = this.spaces.get_mut(&ws_id) else {
                    return;
                };
                match root {
                    Ok(listing) => {
                        space.files.children.clear();
                        space.files.dirs.clear();
                        space.files.insert_children("", listing.entries);
                        for (path, entries) in children {
                            space.files.insert_children(&path, entries);
                        }
                        space.files.rebuild(cx);
                    }
                    Err(error) => {
                        window.push_notification(
                            Notification::error(tr_args(
                                "无法刷新文件树：{error}",
                                &[("error", error.to_string())],
                            )),
                            cx,
                        );
                    }
                }
                this.refresh_tool_panels(cx);
                cx.notify();
            });
        })
        .detach();
    }

    /// List one directory into the FILES tree. Both backends resolve through
    /// `FsReply`; a remote listing lands on a later frame.
    fn load_children(
        &mut self,
        ws_id: String,
        path: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(backend) = self.spaces.get(&ws_id).and_then(Space::backend).cloned() else {
            return;
        };
        let host_generation = self.host_generation;
        let show_hidden_files = cx.global::<Prefs>().show_hidden_files;
        cx.spawn_in(window, async move |this, cx| {
            let result = backend.list(&path, show_hidden_files).resolve().await;
            let _ = this.update_in(cx, |this, window, cx| {
                if this.host_generation != host_generation {
                    return;
                }
                match result {
                    Ok(listing) => {
                        if let Some(space) = this.spaces.get_mut(&ws_id) {
                            space.files.insert_children(&path, listing.entries);
                            space.files.rebuild(cx);
                        }
                    }
                    Err(error) => {
                        window.push_notification(
                            Notification::error(tr_args(
                                "无法列出 {path}：{error}",
                                &[("path", path.to_string()), ("error", error.to_string())],
                            )),
                            cx,
                        );
                    }
                }
                this.refresh_tool_panels(cx);
                cx.notify();
            });
        })
        .detach();
    }

    fn load_dir(&mut self, ws_id: &str, path: &str, window: &mut Window, cx: &mut Context<Self>) {
        let loaded = self
            .spaces
            .get(ws_id)
            .is_some_and(|space| space.files.children.contains_key(path));
        if loaded {
            return;
        }
        self.load_children(ws_id.to_string(), path.to_string(), window, cx);
    }

    pub(crate) fn open_file(
        &mut self,
        ws_id: &str,
        path: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.open_file_at(ws_id, path, None, window, cx);
    }

    /// Open a file and, when a one-based `line` is supplied, place and reveal
    /// the caret on that line. Content-search hits use this path; plain file
    /// opens keep their previous cursor and scroll behavior.
    pub(crate) fn open_file_at(
        &mut self,
        ws_id: &str,
        path: &str,
        line: Option<usize>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(space) = self.spaces.get_mut(ws_id) else {
            return;
        };
        space.preview_open_generation = space.preview_open_generation.wrapping_add(1);
        let preview_generation = space.preview_open_generation;
        let existing = self.spaces.get(ws_id).and_then(|space| {
            space.panes.iter().find_map(|(pane_id, pane)| {
                pane.editor()
                    .filter(|editor| editor.read(cx).path().as_ref() == path)
                    .map(|editor| (pane_id.clone(), editor.clone()))
            })
        });
        if let Some((pane_id, editor)) = existing {
            let tab_id = self
                .spaces
                .get(ws_id)
                .and_then(|space| space.layout.pane_tab(&pane_id))
                .map(|tab| tab.id.clone());
            if let Some(tab_id) = tab_id {
                if self.active_ws == ws_id {
                    self.activate_pane(&tab_id, &pane_id, window, cx);
                } else if let Some(space) = self.spaces.get_mut(ws_id) {
                    space.layout.activate_tab(&tab_id);
                    space.layout.set_active_pane(&tab_id, &pane_id);
                    self.persist_layouts(cx);
                }
            }
            editor.update(cx, |pane, cx| {
                pane.check_external(window, cx);
                if let Some(line) = line {
                    pane.go_to_line(line, cx);
                }
            });
            return;
        }

        let Some(backend) = self.spaces.get(ws_id).and_then(Space::backend).cloned() else {
            window.push_notification(
                Notification::info(tr("工作区正在连接远程文件系统，请稍候…")),
                cx,
            );
            return;
        };
        let path = path.to_string();
        let ws_id = ws_id.to_string();
        let host_generation = self.host_generation;
        cx.spawn_in(window, async move |this, cx| {
            let mut result = backend.read_file(&path).resolve().await;
            if let Ok(content) = &mut result {
                cache_remote_image(&backend, &path, content).await;
            }
            let _ = this.update_in(cx, |this, window, cx| {
                if this.host_generation != host_generation {
                    return;
                }
                if this
                    .spaces
                    .get(&ws_id)
                    .is_none_or(|space| space.preview_open_generation != preview_generation)
                {
                    return;
                }
                match result {
                    Ok(content) => {
                        let editor = cx.new(|cx| {
                            let mut editor = EditorPane::new(window, cx, &content, backend);
                            if let Some(line) = line {
                                editor.go_to_line(line, cx);
                            }
                            editor
                        });
                        editor.update(cx, |editor, cx| {
                            editor.prefetch_remote_markdown_images(cx);
                        });
                        let title = editor.read(cx).title().to_string();
                        let pane_id = this.fresh_id('p');
                        let Some(space) = this.spaces.get_mut(&ws_id) else {
                            return;
                        };
                        Self::install_editor(space, pane_id.clone(), editor, window, cx);
                        if !this.place_file_tab(
                            &ws_id,
                            title,
                            pane_id.clone(),
                            PaneKindTag::Editor,
                            cx,
                        ) {
                            if let Some(space) = this.spaces.get_mut(&ws_id) {
                                space.panes.remove(&pane_id);
                            }
                            return;
                        }
                        if this.active_ws == ws_id {
                            this.focus_active_tab(window, cx);
                        }
                        this.persist_layouts(cx);
                        cx.notify();
                    }
                    Err(error) => {
                        window.push_notification(
                            Notification::error(tr_args(
                                "无法打开 {path}：{error}",
                                &[("path", path.to_string()), ("error", error.to_string())],
                            )),
                            cx,
                        );
                    }
                }
            });
        })
        .detach();
    }

    /// Open a path entered in the command palette. Files inside the active
    /// workspace keep the normal workspace backend; any other file gets a
    /// backend rooted at its parent so reload and save still work.
    fn open_palette_file(
        &mut self,
        target: PaletteFileTarget,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.close_overlays(window, cx);
        match target {
            PaletteFileTarget::Local(path) => {
                self.open_palette_local_file(path, window, cx);
            }
            PaletteFileTarget::RemoteWorkspace {
                ws_id, relative, ..
            } => {
                self.open_file_at(&ws_id, &relative, None, window, cx);
            }
            PaletteFileTarget::RemoteExternal { ws_id, absolute } => {
                self.open_external_remote_file(&ws_id, &absolute, window, cx);
            }
        }
    }

    fn open_palette_local_file(
        &mut self,
        path: PathBuf,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let root = self.current_space().map(|space| space.root.clone());
        if let Some(root) = root
            && let Some(relative) = workspace_file_path(&root, &path)
        {
            let ws_id = self.active_ws.clone();
            self.open_file_at(&ws_id, &relative, None, window, cx);
            return;
        }
        self.open_external_file(path, window, cx);
    }

    /// Open an absolute remote file that is outside the active workspace by
    /// rooting a standalone SFTP backend at its parent directory.
    fn open_external_remote_file(
        &mut self,
        ws_id: &str,
        absolute: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let path_label = absolute.to_string();
        let existing = self.spaces.get(ws_id).and_then(|space| {
            space.panes.iter().find_map(|(pane_id, pane)| {
                let editor = pane.editor()?;
                let is_match = {
                    let editor = editor.read(cx);
                    editor.is_external() && editor.path().as_ref() == path_label
                };
                is_match.then(|| (pane_id.clone(), editor.clone()))
            })
        });
        if let Some((pane_id, editor)) = existing {
            if let Some(tab_id) = self
                .spaces
                .get(ws_id)
                .and_then(|space| space.layout.pane_tab(&pane_id))
                .map(|tab| tab.id.clone())
            {
                if self.active_ws == ws_id {
                    self.activate_pane(&tab_id, &pane_id, window, cx);
                } else if let Some(space) = self.spaces.get_mut(ws_id) {
                    space.layout.activate_tab(&tab_id);
                    space.layout.set_active_pane(&tab_id, &pane_id);
                    self.persist_layouts(cx);
                }
            }
            editor.update(cx, |editor, cx| editor.check_external(window, cx));
            return;
        }

        let backend = self.spaces.get(ws_id).and_then(Space::backend);
        let control = backend
            .and_then(|backend| backend.remote())
            .map(|remote| remote.control().clone())
            .or_else(|| self.remote.as_ref().map(|remote| remote.control.clone()));
        let Some(control) = control else {
            if backend.is_none() {
                window.push_notification(
                    Notification::info(tr("工作区正在连接远程文件系统，请稍候…")),
                    cx,
                );
            } else {
                window.push_notification(
                    Notification::error(tr_args(
                        "无法打开文件 {path}：{error}",
                        &[
                            ("path", path_label),
                            ("error", tr("没有活动的 SSH 连接").to_string()),
                        ],
                    )),
                    cx,
                );
            }
            return;
        };

        let path = absolute.to_string();
        let ws_id = ws_id.to_string();
        let host_generation = self.host_generation;
        cx.spawn_in(window, async move |this, cx| {
            let (tx, rx) = async_channel::bounded(1);
            let task_path = path.clone();
            crate::runtime::runtime().spawn(async move {
                let opened =
                    crate::backend::Backend::external_remote_file(control, &task_path).await;
                let _ = tx.send(opened).await;
            });
            let opened = rx
                .recv()
                .await
                .unwrap_or_else(|_| Err(FsError::Io(tr("读取结束但没有结果").to_string())));
            let result = match opened {
                Ok((backend, backend_path, mut content)) => {
                    cache_remote_image(&backend, &backend_path, &mut content).await;
                    Ok((backend, backend_path, content))
                }
                Err(error) => Err(error),
            };
            let _ = this.update_in(cx, |this, window, cx| {
                if this.host_generation != host_generation {
                    return;
                }
                if !this.spaces.contains_key(&ws_id) {
                    return;
                }
                match result {
                    Ok((backend, backend_path, content)) => {
                        let editor = cx.new(|cx| {
                            EditorPane::new_external(window, cx, &content, backend, backend_path)
                        });
                        editor.update(cx, |editor, cx| {
                            editor.prefetch_remote_markdown_images(cx);
                        });
                        let title = editor.read(cx).title().to_string();
                        let pane_id = this.fresh_id('p');
                        let Some(space) = this.spaces.get_mut(&ws_id) else {
                            return;
                        };
                        Self::install_editor(space, pane_id.clone(), editor, window, cx);
                        if !this.place_file_tab(
                            &ws_id,
                            title,
                            pane_id.clone(),
                            PaneKindTag::Editor,
                            cx,
                        ) {
                            if let Some(space) = this.spaces.get_mut(&ws_id) {
                                space.panes.remove(&pane_id);
                            }
                            return;
                        }
                        if this.active_ws == ws_id {
                            this.focus_active_tab(window, cx);
                        }
                        this.persist_layouts(cx);
                        cx.notify();
                    }
                    Err(error) => {
                        window.push_notification(
                            Notification::error(tr_args(
                                "无法打开文件 {path}：{error}",
                                &[("path", path.to_string()), ("error", error.to_string())],
                            )),
                            cx,
                        );
                    }
                }
            });
        })
        .detach();
    }

    fn open_external_file(&mut self, path: PathBuf, window: &mut Window, cx: &mut Context<Self>) {
        let path_label = path.to_string_lossy().into_owned();
        let existing = self.current_space().and_then(|space| {
            space.panes.iter().find_map(|(pane_id, pane)| {
                let editor = pane.editor()?;
                let is_match = {
                    let editor = editor.read(cx);
                    editor.is_external() && editor.path().as_ref() == path_label
                };
                is_match.then(|| (pane_id.clone(), editor.clone()))
            })
        });
        if let Some((pane_id, editor)) = existing {
            if let Some(tab_id) = self
                .current_space()
                .and_then(|space| space.layout.pane_tab(&pane_id))
                .map(|tab| tab.id.clone())
            {
                self.activate_pane(&tab_id, &pane_id, window, cx);
            }
            editor.update(cx, |editor, cx| editor.check_external(window, cx));
            return;
        }

        let (backend, backend_path, content) =
            match crate::backend::Backend::external_local_file(&path) {
                Ok(opened) => opened,
                Err(error) => {
                    window.push_notification(
                        Notification::error(tr_args(
                            "无法打开文件 {path}：{error}",
                            &[("path", path_label), ("error", error.to_string())],
                        )),
                        cx,
                    );
                    return;
                }
            };
        let editor =
            cx.new(|cx| EditorPane::new_external(window, cx, &content, backend, backend_path));
        let title = editor.read(cx).title().to_string();
        let pane_id = self.fresh_id('p');
        let ws_id = self.active_ws.clone();
        let Some(space) = self.spaces.get_mut(&ws_id) else {
            return;
        };
        Self::install_editor(space, pane_id.clone(), editor, window, cx);
        if !self.place_file_tab(&ws_id, title, pane_id.clone(), PaneKindTag::Editor, cx) {
            if let Some(space) = self.spaces.get_mut(&ws_id) {
                space.panes.remove(&pane_id);
            }
            return;
        }
        self.focus_active_tab(window, cx);
        self.persist_layouts(cx);
        cx.notify();
    }

    /// Apply a FILES row click. Single clicks only select; double-clicking a
    /// file (or pressing Enter) opens it. Directories toggle on a plain click
    /// while Ctrl/Cmd and Shift stay selection-only.
    pub(crate) fn click_file_row(
        &mut self,
        ws_id: &str,
        path: &str,
        is_dir: bool,
        control: bool,
        shift: bool,
        click_count: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let activation = {
            let Some(space) = self.spaces.get_mut(ws_id) else {
                return;
            };
            space
                .files
                .apply_click(path, is_dir, control, shift, click_count)
        };
        match activation {
            FileRowActivation::OpenFile => self.open_file(ws_id, path, window, cx),
            FileRowActivation::ToggleDirectory => {
                self.toggle_file_directory(ws_id, path, window, cx);
                self.focus_file_tree(ws_id, window, cx);
            }
            FileRowActivation::SelectOnly => {
                self.focus_file_tree(ws_id, window, cx);
                self.refresh_files_panel(cx);
                cx.notify();
            }
        }
    }

    /// Right-clicking a row outside the current selection selects that row
    /// first, matching the usual Explorer behavior.
    pub(crate) fn select_file_row_for_context(
        &mut self,
        ws_id: &str,
        path: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if path.is_empty() {
            return;
        }
        let changed = {
            let Some(space) = self.spaces.get_mut(ws_id) else {
                return;
            };
            if space.files.selection.paths.contains(path) {
                false
            } else {
                space.files.selection.select_only(path);
                true
            }
        };
        self.focus_file_tree(ws_id, window, cx);
        if changed {
            self.refresh_files_panel(cx);
            cx.notify();
        }
    }

    pub(crate) fn clear_file_selection(
        &mut self,
        ws_id: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let had_selection = {
            let Some(space) = self.spaces.get_mut(ws_id) else {
                return;
            };
            let had_selection = !space.files.selection.paths.is_empty();
            space.files.selection.clear();
            had_selection
        };
        self.focus_file_tree(ws_id, window, cx);
        if had_selection {
            self.refresh_files_panel(cx);
            cx.notify();
        }
    }

    fn focus_file_tree(&mut self, ws_id: &str, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(space) = self.spaces.get(ws_id) {
            space.files.focus_handle.focus(window, cx);
        }
    }

    fn toggle_file_directory(
        &mut self,
        ws_id: &str,
        path: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let expanded = {
            let Some(space) = self.spaces.get_mut(ws_id) else {
                return;
            };
            let Some(expanded) = space.files.toggle_directory(path) else {
                return;
            };
            expanded
        };
        if expanded {
            self.load_dir(ws_id, path, window, cx);
        }
        self.refresh_files_panel(cx);
        cx.notify();
    }

    /// Enter on the active FILES row: files open, directories toggle.
    fn activate_selected_file(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let ws_id = self.active_ws.clone();
        let Some((path, is_dir)) = self.current_space().and_then(|space| {
            let path = space.files.active_path()?.to_string();
            let is_dir = space.files.dirs.contains(path.as_str());
            Some((path, is_dir))
        }) else {
            return;
        };
        if is_dir {
            self.toggle_file_directory(&ws_id, &path, window, cx);
            self.focus_file_tree(&ws_id, window, cx);
        } else {
            self.open_file(&ws_id, &path, window, cx);
        }
    }

    fn move_file_selection(&mut self, forward: bool, window: &mut Window, cx: &mut Context<Self>) {
        let ws_id = self.active_ws.clone();
        let Some(space) = self.spaces.get_mut(&ws_id) else {
            return;
        };
        if space.files.rows.len() <= 1 {
            return;
        }
        let current = space
            .files
            .active_path()
            .and_then(|path| space.files.row_index(path));
        let next = match current {
            Some(ix) if forward => (ix + 1..space.files.rows.len())
                .find(|candidate| !space.files.rows[*candidate].relative_path.is_empty()),
            Some(ix) => (0..ix)
                .rev()
                .find(|candidate| !space.files.rows[*candidate].relative_path.is_empty()),
            None if forward => (0..space.files.rows.len())
                .find(|candidate| !space.files.rows[*candidate].relative_path.is_empty()),
            None => (0..space.files.rows.len())
                .rev()
                .find(|candidate| !space.files.rows[*candidate].relative_path.is_empty()),
        };
        let Some(next) = next.or(current) else {
            return;
        };
        let path = space.files.rows[next].relative_path.clone();
        space.files.selection.select_only(&path);
        space
            .files
            .scroll_handle
            .scroll_to_item(next, gpui_kit::ScrollStrategy::Nearest);
        space.files.focus_handle.focus(window, cx);
        self.refresh_files_panel(cx);
        cx.notify();
    }

    fn expand_file_selection(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let ws_id = self.active_ws.clone();
        let Some((path, expanded)) = self.current_space().and_then(|space| {
            let path = space.files.active_path()?.to_string();
            if !space.files.dirs.contains(path.as_str()) {
                return None;
            }
            let expanded = space.files.expanded.contains(path.as_str());
            Some((path, expanded))
        }) else {
            return;
        };
        if !expanded {
            self.toggle_file_directory(&ws_id, &path, window, cx);
        }
        self.focus_file_tree(&ws_id, window, cx);
    }

    fn collapse_file_selection(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let ws_id = self.active_ws.clone();
        let Some((path, is_dir, expanded)) = self.current_space().and_then(|space| {
            let path = space.files.active_path()?.to_string();
            let is_dir = space.files.dirs.contains(path.as_str());
            let expanded = space.files.expanded.contains(path.as_str());
            Some((path, is_dir, expanded))
        }) else {
            return;
        };
        if is_dir && expanded {
            self.toggle_file_directory(&ws_id, &path, window, cx);
            self.focus_file_tree(&ws_id, window, cx);
            return;
        }
        let parent = parent_of(&path).to_string();
        let Some(space) = self.spaces.get_mut(&ws_id) else {
            return;
        };
        if space.files.row_index(&parent).is_some() {
            if parent.is_empty() {
                space.files.selection.clear();
            } else {
                space.files.selection.select_only(&parent);
                if let Some(ix) = space.files.row_index(&parent) {
                    space
                        .files
                        .scroll_handle
                        .scroll_to_item(ix, gpui_kit::ScrollStrategy::Nearest);
                }
            }
        }
        space.files.focus_handle.focus(window, cx);
        self.refresh_files_panel(cx);
        cx.notify();
    }

    fn select_all_files(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let ws_id = self.active_ws.clone();
        let Some(space) = self.spaces.get_mut(&ws_id) else {
            return;
        };
        let rows = space.files.rows.clone();
        space.files.selection.select_all(&rows);
        space.files.focus_handle.focus(window, cx);
        self.refresh_files_panel(cx);
        cx.notify();
    }

    /// Open (or focus) the diff tab for one side of a changed file. Reusing an
    /// existing tab keeps `Ctrl+Shift+R` from stacking refreshes of the same
    /// file, and matches how clicking a SCM row behaves in 0.x.
    pub(crate) fn open_diff(
        &mut self,
        ws_id: &str,
        path: &str,
        orig_path: Option<&str>,
        staged: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.spaces.contains_key(ws_id) {
            return;
        }
        let existing = self.spaces.get(ws_id).and_then(|space| {
            space.panes.iter().find_map(|(pane_id, pane)| {
                pane.diff()
                    .filter(|diff| {
                        let diff = diff.read(cx);
                        !diff.is_comparison()
                            && diff.path() == path
                            && diff.staged() == staged
                            && diff.orig_path() == orig_path
                    })
                    .map(|diff| (pane_id.clone(), diff.clone()))
            })
        });
        if let Some((pane_id, diff)) = existing {
            let tab_id = self
                .spaces
                .get(ws_id)
                .and_then(|space| space.layout.pane_tab(&pane_id))
                .map(|tab| tab.id.clone());
            if let Some(tab_id) = tab_id {
                if self.active_ws == ws_id {
                    self.activate_pane(&tab_id, &pane_id, window, cx);
                } else if let Some(space) = self.spaces.get_mut(ws_id) {
                    space.layout.activate_tab(&tab_id);
                    space.layout.set_active_pane(&tab_id, &pane_id);
                    self.persist_layouts(cx);
                }
            }
            diff.update(cx, |pane, cx| pane.load(cx));
            return;
        }

        let Some(space) = self.spaces.get(ws_id) else {
            return;
        };
        let Some(backend) = space.backend.clone() else {
            window.push_notification(
                Notification::info(tr("文件后端仍在连接，请稍后再打开 diff")),
                cx,
            );
            return;
        };
        let diff = cx.new(|cx| {
            DiffPane::new(
                backend,
                path.to_string(),
                orig_path.map(str::to_string),
                staged,
                window,
                cx,
            )
        });
        let title = diff.read(cx).title().to_string();
        let pane_id = self.fresh_id('p');
        let Some(space) = self.spaces.get_mut(ws_id) else {
            return;
        };
        Self::install_diff(space, pane_id.clone(), diff, window, cx);
        if !self.place_file_tab(&ws_id, title, pane_id.clone(), PaneKindTag::Diff, cx) {
            if let Some(space) = self.spaces.get_mut(ws_id) {
                space.panes.remove(&pane_id);
            }
            return;
        }
        if self.active_ws == ws_id {
            self.focus_active_tab(window, cx);
        }
        self.persist_layouts(cx);
        cx.notify();
    }

    /// Open (or focus) the read-only detail view for one commit from the GIT
    /// panel's commit graph.
    pub(crate) fn open_commit(
        &mut self,
        ws_id: &str,
        revision: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.spaces.contains_key(ws_id) {
            return;
        }
        let existing = self.spaces.get(ws_id).and_then(|space| {
            space.panes.iter().find_map(|(pane_id, pane)| {
                pane.diff()
                    .filter(|diff| diff.read(cx).commit_hash() == Some(revision))
                    .map(|diff| (pane_id.clone(), diff.clone()))
            })
        });
        if let Some((pane_id, diff)) = existing {
            let tab_id = self
                .spaces
                .get(ws_id)
                .and_then(|space| space.layout.pane_tab(&pane_id))
                .map(|tab| tab.id.clone());
            if let Some(tab_id) = tab_id {
                if self.active_ws == ws_id {
                    self.activate_pane(&tab_id, &pane_id, window, cx);
                } else if let Some(space) = self.spaces.get_mut(ws_id) {
                    space.layout.activate_tab(&tab_id);
                    space.layout.set_active_pane(&tab_id, &pane_id);
                    self.persist_layouts(cx);
                }
            }
            diff.update(cx, |pane, cx| pane.load(cx));
            return;
        }

        let Some(space) = self.spaces.get(ws_id) else {
            return;
        };
        let Some(backend) = space.backend.clone() else {
            window.push_notification(
                Notification::info(tr("文件后端仍在连接，请稍后再打开 diff")),
                cx,
            );
            return;
        };
        let diff = cx.new(|cx| DiffPane::new_commit(backend, revision.to_string(), window, cx));
        let title = diff.read(cx).title().to_string();
        let pane_id = self.fresh_id('p');
        let Some(space) = self.spaces.get_mut(ws_id) else {
            return;
        };
        Self::install_diff(space, pane_id.clone(), diff, window, cx);
        if !self.place_file_tab(&ws_id, title, pane_id.clone(), PaneKindTag::Diff, cx) {
            if let Some(space) = self.spaces.get_mut(ws_id) {
                space.panes.remove(&pane_id);
            }
            return;
        }
        if self.active_ws == ws_id {
            self.focus_active_tab(window, cx);
        }
        self.persist_layouts(cx);
        cx.notify();
    }

    /// Open (or focus) a two-file comparison in the same diff viewer used by
    /// Git changes. The first selected path is the left side and the second is
    /// the right side.
    pub(crate) fn open_file_comparison(
        &mut self,
        ws_id: &str,
        left_path: &str,
        right_path: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.spaces.contains_key(ws_id) {
            return;
        }
        let existing = self.spaces.get(ws_id).and_then(|space| {
            space.panes.iter().find_map(|(pane_id, pane)| {
                pane.diff()
                    .filter(|diff| diff.read(cx).comparison() == Some((left_path, right_path)))
                    .map(|diff| (pane_id.clone(), diff.clone()))
            })
        });
        if let Some((pane_id, diff)) = existing {
            let tab_id = self
                .spaces
                .get(ws_id)
                .and_then(|space| space.layout.pane_tab(&pane_id))
                .map(|tab| tab.id.clone());
            if let Some(tab_id) = tab_id {
                if self.active_ws == ws_id {
                    self.activate_pane(&tab_id, &pane_id, window, cx);
                } else if let Some(space) = self.spaces.get_mut(ws_id) {
                    space.layout.activate_tab(&tab_id);
                    space.layout.set_active_pane(&tab_id, &pane_id);
                    self.persist_layouts(cx);
                }
            }
            diff.update(cx, |pane, cx| pane.load(cx));
            return;
        }

        let Some(space) = self.spaces.get(ws_id) else {
            return;
        };
        let Some(backend) = space.backend.clone() else {
            window.push_notification(
                Notification::info(tr("文件后端仍在连接，请稍后再打开 diff")),
                cx,
            );
            return;
        };
        let diff = cx.new(|cx| {
            DiffPane::new_comparison(
                backend,
                left_path.to_string(),
                right_path.to_string(),
                window,
                cx,
            )
        });
        let title = diff.read(cx).title().to_string();
        let pane_id = self.fresh_id('p');
        let Some(space) = self.spaces.get_mut(ws_id) else {
            return;
        };
        Self::install_diff(space, pane_id.clone(), diff, window, cx);
        if !self.place_file_tab(&ws_id, title, pane_id.clone(), PaneKindTag::Diff, cx) {
            if let Some(space) = self.spaces.get_mut(ws_id) {
                space.panes.remove(&pane_id);
            }
            return;
        }
        if self.active_ws == ws_id {
            self.focus_active_tab(window, cx);
        }
        self.persist_layouts(cx);
        cx.notify();
    }

    // -- SEARCH ----------------------------------------------------------

    /// Stop the running search, if any, whenever its query is superseded or
    /// its workspace/host leaves this view. Bumping the generation also
    /// discards a remote result that has already been queued.
    fn cancel_search(&mut self) {
        if let Some(cancel) = self.search_cancel.take() {
            cancel.cancel();
        }
        self.search_generation = self.search_generation.wrapping_add(1);
        for space in self.spaces.values_mut() {
            space.search.searching = false;
        }
    }

    /// Cancel the active search from the SEARCH panel's Cancel button.
    pub(crate) fn cancel_search_now(&mut self, cx: &mut Context<Self>) {
        let ws_id = self.active_ws.clone();
        let was_searching = self
            .spaces
            .get(&ws_id)
            .is_some_and(|space| space.search.searching);
        self.cancel_search();
        if was_searching && let Some(space) = self.spaces.get_mut(&ws_id) {
            space.search.cancel();
        }
        self.refresh_tool_panels(cx);
        cx.notify();
    }

    /// Typing edits the query only; Enter starts the search. Any running
    /// search belongs to the old text and is cancelled immediately.
    fn search_input_changed(&mut self, cx: &mut Context<Self>) {
        if !self.tool_visible || self.tool_tab != ToolKind::Search {
            self.cancel_search();
            return;
        }
        let ws_id = self.active_ws.clone();
        let Some((input, mode)) = self
            .spaces
            .get(&ws_id)
            .map(|space| (space.search_input.clone(), space.search_mode))
        else {
            return;
        };
        let query = input.read(cx).value().trim().to_string();
        if self
            .spaces
            .get(&ws_id)
            .is_some_and(|space| space.search.query == query && space.search.mode == Some(mode))
        {
            return;
        }
        self.cancel_search();
        if let Some(space) = self.spaces.get_mut(&ws_id) {
            space.search.edit(mode, query);
        }
        self.refresh_tool_panels(cx);
        cx.notify();
    }

    fn run_search(&mut self, cx: &mut Context<Self>) {
        if !self.tool_visible || self.tool_tab != ToolKind::Search {
            self.cancel_search();
            return;
        }
        let ws_id = self.active_ws.clone();
        let Some(space) = self.spaces.get(&ws_id) else {
            return;
        };
        let input = space.search_input.clone();
        let mode = space.search_mode;
        let toggles = space.search_options;
        let query = input.read(cx).value().trim().to_string();
        // Starting a new search cancels the old walk; a remote grep is
        // interrupted by closing its SSH channel and any late result is
        // discarded by the generation check as well.
        self.cancel_search();
        if query.is_empty() {
            if let Some(space) = self.spaces.get_mut(&ws_id) {
                space.search.clear();
            }
            self.refresh_tool_panels(cx);
            cx.notify();
            return;
        }
        let Some(backend) = self.spaces.get(&ws_id).and_then(Space::backend).cloned() else {
            return;
        };
        let generation = self.next_id;
        self.next_id += 1;
        self.search_generation = generation;
        let cancel = Cancellation::new();
        self.search_cancel = Some(cancel.clone());
        if let Some(space) = self.spaces.get_mut(&ws_id) {
            space.search.begin(mode, query.clone());
        }
        self.refresh_tool_panels(cx);
        cx.notify();

        match &backend {
            Backend::Local(fs) => {
                let root = fs.root().to_path_buf();
                let query_for_task = query.clone();
                let cancel_for_task = cancel;
                let options = if mode == SearchMode::Names {
                    name_search_options(toggles)
                } else {
                    content_search_options(toggles)
                };
                cx.spawn(async move |this, cx| {
                    let outcome = if mode == SearchMode::Names {
                        match cx
                            .background_executor()
                            .spawn(async move {
                                cob_search::find_files_cancellable(
                                    &root,
                                    &query_for_task,
                                    &options,
                                    Some(&cancel_for_task),
                                )
                            })
                            .await
                        {
                            Ok(hits) => SearchOutcome::Names(hits, false, false),
                            Err(error) => SearchOutcome::Failed(error.to_string()),
                        }
                    } else {
                        match cx
                            .background_executor()
                            .spawn(async move {
                                cob_search::search_cancellable(
                                    &root,
                                    &query_for_task,
                                    &options,
                                    Some(&cancel_for_task),
                                )
                            })
                            .await
                        {
                            Ok(response) => SearchOutcome::Content(
                                group_search_hits(&response.hits),
                                response.truncated,
                                response.timed_out,
                            ),
                            Err(error) => SearchOutcome::Failed(error.to_string()),
                        }
                    };
                    let _ = this.update(cx, |this, cx| {
                        this.apply_search_result(&ws_id, generation, mode, outcome, cx);
                    });
                })
                .detach();
            }
            Backend::Remote(_) | Backend::Server(_) => {
                let ws_id_for_task = ws_id.clone();
                let query_for_task = query.clone();
                let cancel_for_task = cancel.clone();
                let options = if mode == SearchMode::Names {
                    name_search_options(toggles)
                } else {
                    content_search_options(toggles)
                };
                cx.spawn(async move |this, cx| {
                    let outcome = if mode == SearchMode::Names {
                        match backend
                            .find_names(
                                &query_for_task,
                                options,
                                REMOTE_NAME_SEARCH_TIMEOUT,
                                Some(cancel_for_task.clone()),
                            )
                            .resolve()
                            .await
                        {
                            Ok(result) => SearchOutcome::Names(
                                result.hits,
                                result.truncated,
                                result.timed_out,
                            ),
                            Err(error) => SearchOutcome::Failed(error.to_string()),
                        }
                    } else {
                        match backend
                            .search_content(
                                &query_for_task,
                                options,
                                REMOTE_CONTENT_SEARCH_TIMEOUT,
                                Some(cancel_for_task),
                            )
                            .resolve()
                            .await
                        {
                            Ok(result) => SearchOutcome::Content(
                                result.files,
                                result.truncated,
                                result.timed_out,
                            ),
                            Err(error) => SearchOutcome::Failed(error.to_string()),
                        }
                    };
                    let _ = this.update(cx, |this, cx| {
                        this.apply_search_result(&ws_id_for_task, generation, mode, outcome, cx);
                    });
                })
                .detach();
            }
        }
    }

    fn apply_search_result(
        &mut self,
        ws_id: &str,
        generation: u64,
        mode: SearchMode,
        outcome: SearchOutcome,
        cx: &mut Context<Self>,
    ) {
        if self.search_generation != generation {
            return;
        }
        self.search_cancel = None;
        let Some(space) = self.spaces.get_mut(ws_id) else {
            return;
        };
        space.search.mode = Some(mode);
        space.search.searching = false;
        space.search.cancelled = false;
        space.search.searched = true;
        match outcome {
            SearchOutcome::Names(hits, truncated, timed_out) => {
                space.search.finish_names(hits, truncated, timed_out);
            }
            SearchOutcome::Content(files, truncated, timed_out) => {
                space.search.content = files;
                space.search.names.clear();
                space.search.truncated = truncated;
                space.search.timed_out = timed_out;
            }
            SearchOutcome::Failed(error) => {
                space.search.error = Some(error.into());
            }
        }
        self.refresh_tool_panels(cx);
        cx.notify();
    }

    pub(crate) fn set_search_mode(
        &mut self,
        mode: SearchMode,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let ws_id = self.active_ws.clone();
        let Some(space) = self.spaces.get_mut(&ws_id) else {
            return;
        };
        if space.search_mode == mode {
            return;
        }
        space.search_mode = mode;
        let input = space.search_input.clone();
        let placeholder = match mode {
            SearchMode::Names => tr("搜索文件名…"),
            SearchMode::Content => tr("搜索文件内容…"),
        };
        input.update(cx, |state, cx| {
            state.set_placeholder(placeholder, window, cx);
        });
        self.run_search(cx);
        cx.notify();
    }

    pub(crate) fn toggle_search_option(&mut self, option: SearchToggle, cx: &mut Context<Self>) {
        let ws_id = self.active_ws.clone();
        let Some(space) = self.spaces.get_mut(&ws_id) else {
            return;
        };
        space.search_options.toggle(option);
        self.run_search(cx);
        cx.notify();
    }

    // -- FILES operations ------------------------------------------------

    /// Re-list one directory after a mutation. Cached listings below it are
    /// dropped so a renamed or deleted entry cannot linger in the tree.
    pub(crate) fn reload_dir(
        &mut self,
        ws_id: &str,
        dir: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(space) = self.spaces.get_mut(ws_id) {
            space.files.clear_children(dir);
        }
        self.load_children(ws_id.to_string(), dir.to_string(), window, cx);
    }

    /// Refresh the directory containing a newly created file, load any
    /// intermediate directories from a sub-path, then reveal and open it.
    fn reload_dir_and_reveal_file(
        &mut self,
        ws_id: &str,
        dir: &str,
        file_path: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(backend) = self.workspace_backend(ws_id) else {
            return;
        };
        if let Some(space) = self.spaces.get_mut(ws_id) {
            space.files.clear_children(dir);
            space.files.expand_ancestors(file_path);
        }
        let directories = dirs_to_reveal_file(dir, file_path);
        let host_generation = self.host_generation;
        let show_hidden_files = cx.global::<Prefs>().show_hidden_files;
        let ws_id = ws_id.to_string();
        let file_path = file_path.to_string();
        cx.spawn_in(window, async move |this, cx| {
            let mut listings = Vec::with_capacity(directories.len());
            let mut list_error = None;
            for directory in directories {
                match backend.list(&directory, show_hidden_files).resolve().await {
                    Ok(listing) => listings.push((directory, listing.entries)),
                    Err(error) if list_error.is_none() => {
                        list_error = Some((directory, error));
                    }
                    Err(_) => {}
                }
            }
            let _ = this.update_in(cx, |this, window, cx| {
                if this.host_generation != host_generation {
                    return;
                }
                if let Some(space) = this.spaces.get_mut(&ws_id) {
                    for (directory, entries) in listings {
                        space.files.insert_children(&directory, entries);
                    }
                    space.files.reveal_file(&file_path);
                }
                this.refresh_tool_panels(cx);
                if let Some((directory, error)) = list_error {
                    window.push_notification(
                        Notification::error(tr_args(
                            "无法列出 {path}：{error}",
                            &[("path", directory), ("error", error.to_string())],
                        )),
                        cx,
                    );
                }
                this.open_file(&ws_id, &file_path, window, cx);
                cx.notify();
            });
        })
        .detach();
    }

    fn workspace_backend(&self, ws_id: &str) -> Option<Backend> {
        self.spaces.get(ws_id).and_then(Space::backend).cloned()
    }

    fn workspace_is_remote(&self, ws_id: &str) -> bool {
        self.spaces.get(ws_id).is_some_and(Space::is_remote)
    }

    /// Dirty editor buffers at or below `path`; a delete/rename guard uses
    /// this so an edit is never dropped silently.
    fn dirty_paths_under(&self, ws_id: &str, path: &str, cx: &App) -> Vec<String> {
        self.spaces
            .get(ws_id)
            .map(|space| {
                space
                    .panes
                    .values()
                    .filter_map(PaneItem::editor)
                    .filter(|editor| {
                        let editor = editor.read(cx);
                        editor.is_dirty() && is_within(editor.path().as_ref(), path)
                    })
                    .map(|editor| editor.read(cx).path().to_string())
                    .collect()
            })
            .unwrap_or_default()
    }

    fn push_undo(&mut self, ws_id: &str, undo: FileUndo) {
        if let Some(space) = self.spaces.get_mut(ws_id) {
            space.undo.push(undo);
            if space.undo.len() > 20 {
                space.undo.remove(0);
            }
        }
    }

    fn selected_file_paths(&self) -> Vec<String> {
        self.current_space()
            .map(|space| space.files.selected_paths())
            .unwrap_or_default()
    }

    fn copy_selected_file(&mut self, cut: bool, cx: &mut Context<Self>) {
        let paths = self.selected_file_paths();
        if paths.is_empty() {
            return;
        }
        let ws_id = self.active_ws.clone();
        self.set_file_clipboard(&ws_id, paths, cut, cx);
    }

    fn paste_selected_file(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let ws_id = self.active_ws.clone();
        let dir = self
            .current_space()
            .map(|space| {
                let selected = space.files.selected_paths();
                if selected.len() == 1 {
                    let path = &selected[0];
                    file_paste_dir(path, space.files.dirs.contains(path.as_str()))
                } else {
                    String::new()
                }
            })
            .unwrap_or_default();
        self.paste_clipboard(&ws_id, &dir, window, cx);
    }

    fn delete_selected_file(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let paths = self.selected_file_paths();
        if paths.is_empty() {
            return;
        }
        let ws_id = self.active_ws.clone();
        self.request_delete_paths(&ws_id, paths, window, cx);
    }

    pub(crate) fn open_file_location(&mut self, ws_id: &str, path: &str, is_dir: bool) {
        let Some(space) = self.spaces.get(ws_id) else {
            return;
        };
        if space.is_remote() {
            return;
        }
        let directory = file_location_directory(&space.root, path, is_dir);
        if let Err(error) = crate::platform::open_directory(&directory) {
            log::warn!("open file location {}: {error}", directory.display());
        }
    }

    pub(crate) fn set_file_clipboard(
        &mut self,
        ws_id: &str,
        paths: Vec<String>,
        cut: bool,
        cx: &mut Context<Self>,
    ) {
        let paths = normalized_file_paths(paths);
        if paths.is_empty() {
            return;
        }
        let remote = self.workspace_is_remote(ws_id);
        self.file_clipboard = Some(FileClipboard {
            ws: ws_id.to_string(),
            paths,
            cut,
            remote,
        });
        self.refresh_files_panel(cx);
        cx.notify();
    }

    pub(crate) fn begin_new_path(
        &mut self,
        ws_id: &str,
        dir: &str,
        is_dir: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let kind = if is_dir {
            PromptKind::NewDir {
                ws: ws_id.to_string(),
                dir: dir.to_string(),
            }
        } else {
            PromptKind::NewFile {
                ws: ws_id.to_string(),
                dir: dir.to_string(),
            }
        };
        let (title, hint) = if is_dir {
            (tr("新建目录"), tr("目录名（可包含子路径）"))
        } else {
            (tr("新建文件"), tr("文件名（可包含子路径）"))
        };
        self.open_prompt(kind, title, hint, String::new(), window, cx);
    }

    pub(crate) fn begin_rename_path(
        &mut self,
        ws_id: &str,
        from: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.open_prompt(
            PromptKind::RenameFile {
                ws: ws_id.to_string(),
                from: from.to_string(),
            },
            tr("重命名"),
            tr("新的名称"),
            base_name(from).to_string(),
            window,
            cx,
        );
    }

    fn confirm_delete_dialog(
        &mut self,
        ws_id: &str,
        paths: Vec<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(backend) = self.workspace_backend(ws_id) else {
            window.push_notification(Notification::error(tr("工作区还没有文件后端")), cx);
            return;
        };
        if paths.is_empty() {
            return;
        }
        let remote = backend.is_remote();
        let can_recycle = backend.can_recycle();
        let mode = DeleteDialogMode::from_capabilities(remote, can_recycle);
        let this = cx.entity().downgrade();
        let ws_owned = ws_id.to_string();
        let count = paths.len();
        let message = if count == 1 {
            let name = base_name(&paths[0]).to_string();
            match mode {
                DeleteDialogMode::Trash => tr_args("将「{name}」移到回收站？", &[("name", name)]),
                DeleteDialogMode::RemotePermanent => tr_args(
                    "永久删除「{name}」？远程文件没有回收站，此操作不可撤销。",
                    &[("name", name)],
                ),
                DeleteDialogMode::LocalPermanent => tr_args(
                    "系统回收站不可用，将永久删除「{name}」。此操作不可撤销。",
                    &[("name", name)],
                ),
            }
        } else {
            match mode {
                DeleteDialogMode::Trash => tr_args(
                    "将选中的 {count} 项移到回收站？",
                    &[("count", count.to_string())],
                ),
                DeleteDialogMode::RemotePermanent => tr_args(
                    "永久删除选中的 {count} 项？远程文件没有回收站，此操作不可撤销。",
                    &[("count", count.to_string())],
                ),
                DeleteDialogMode::LocalPermanent => tr_args(
                    "系统回收站不可用，将永久删除选中的 {count} 项。此操作不可撤销。",
                    &[("count", count.to_string())],
                ),
            }
        };
        let destructive = tr("永久删除");
        let paths = Arc::new(paths);
        window.open_dialog(cx, move |dialog, _window, _cx| {
            let mut footer = DialogFooter::new().child(
                Button::new("v1-delete-cancel")
                    .label(tr("取消"))
                    .on_click(move |_, window, cx| {
                        window.close_dialog(cx);
                    }),
            );
            if mode.offers_trash() {
                let weak = this.clone();
                let ws = ws_owned.clone();
                let paths = paths.clone();
                footer = footer.child(
                    Button::new("v1-delete-trash")
                        .primary()
                        .label(tr("移到回收站"))
                        .on_click(move |_, window, cx| {
                            window.close_dialog(cx);
                            let weak = weak.clone();
                            let ws = ws.clone();
                            let paths = paths.clone();
                            window.defer(cx, move |window, cx| {
                                let _ = weak.update(cx, |this, cx| {
                                    this.delete_paths_now(&ws, &paths, true, window, cx);
                                });
                            });
                        }),
                );
            }
            let weak = this.clone();
            let ws = ws_owned.clone();
            let paths = paths.clone();
            footer = footer.child(
                Button::new("v1-delete-permanent")
                    .danger()
                    .label(destructive.clone())
                    .on_click(move |_, window, cx| {
                        window.close_dialog(cx);
                        let weak = weak.clone();
                        let ws = ws.clone();
                        let paths = paths.clone();
                        window.defer(cx, move |window, cx| {
                            let _ = weak.update(cx, |this, cx| {
                                this.delete_paths_now(&ws, &paths, false, window, cx);
                            });
                        });
                    }),
            );
            dialog
                .title(tr("删除"))
                .w(px(480.0))
                .child(Label::new(message.clone()).text_sm())
                .footer(footer)
        });
    }

    pub(crate) fn request_delete_paths(
        &mut self,
        ws_id: &str,
        paths: Vec<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let paths = normalized_file_paths(paths);
        if paths.is_empty() {
            return;
        }
        let mut dirty = Vec::new();
        for path in &paths {
            for file in self.dirty_paths_under(ws_id, path, cx) {
                if !dirty.contains(&file) {
                    dirty.push(file);
                }
            }
        }
        if !dirty.is_empty() {
            window.push_notification(
                Notification::error(tr_args(
                    "删除前请先保存或关闭：{files}",
                    &[("files", dirty.join(", "))],
                )),
                cx,
            );
            return;
        }
        if window.has_active_dialog(cx) {
            return;
        }
        self.confirm_delete_dialog(ws_id, paths, window, cx);
    }

    fn delete_paths_now(
        &mut self,
        ws_id: &str,
        paths: &[String],
        trash: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(backend) = self.workspace_backend(ws_id) else {
            return;
        };
        let ws = ws_id.to_string();
        let paths = paths.to_vec();
        let host_generation = self.host_generation;
        cx.spawn_in(window, async move |this, cx| {
            let mut deleted = Vec::new();
            let mut failures = Vec::new();
            for path in paths {
                match backend.delete(&path, true, trash).resolve().await {
                    Ok(outcome) => deleted.push((path, outcome)),
                    Err(error) => failures.push((path, error)),
                }
            }
            let _ = this.update_in(cx, |this, window, cx| {
                if this.host_generation != host_generation {
                    return;
                }
                let mut reloads = Vec::new();
                let mut permanently_deleted = Vec::new();
                for (path, outcome) in deleted {
                    if let Some(space) = this.spaces.get_mut(&ws) {
                        space.files.forget_subtree(&path);
                    }
                    if matches!(outcome, DeleteOutcome::Recycled) {
                        this.push_undo(
                            &ws,
                            FileUndo {
                                kind: FileUndoKind::Trashed { path: path.clone() },
                                label: tr_args(
                                    "删除 {label}",
                                    &[("label", base_name(&path).to_string())],
                                ),
                            },
                        );
                    } else {
                        permanently_deleted.push(base_name(&path).to_string());
                    }
                    reloads.push(parent_of(&path).to_string());
                }
                for (path, error) in failures {
                    window.push_notification(
                        Notification::error(tr_args(
                            "删除失败：{error}",
                            &[("error", format!("{}: {error}", base_name(&path)))],
                        )),
                        cx,
                    );
                }
                if permanently_deleted.len() == 1 {
                    window.push_notification(
                        Notification::info(tr_args(
                            "已永久删除 {label}",
                            &[("label", permanently_deleted[0].clone())],
                        )),
                        cx,
                    );
                } else if permanently_deleted.len() > 1 {
                    window.push_notification(
                        Notification::info(tr_args(
                            "已永久删除 {count} 项",
                            &[("count", permanently_deleted.len().to_string())],
                        )),
                        cx,
                    );
                }
                reloads.sort();
                reloads.dedup();
                for dir in reloads {
                    this.reload_dir(&ws, &dir, window, cx);
                }
                this.refresh_git(cx);
                cx.notify();
            });
        })
        .detach();
    }

    pub(crate) fn paste_clipboard(
        &mut self,
        ws_id: &str,
        dir: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(clipboard) = self.file_clipboard.clone() else {
            window.push_notification(Notification::info(tr("剪贴板是空的")), cx);
            return;
        };
        if clipboard.ws != ws_id {
            window.push_notification(
                Notification::error(tr("剪贴板来自另一个工作区，路径含义不同，不能粘贴")),
                cx,
            );
            return;
        }
        if clipboard.remote != self.workspace_is_remote(ws_id) {
            window.push_notification(
                Notification::error(tr("剪贴板属于另一个后端，不能跨本机与远程粘贴")),
                cx,
            );
            return;
        }
        if self.spaces.get(ws_id).is_some_and(|space| {
            clipboard.paths.iter().any(|source| {
                (source.is_empty() || space.files.dirs.contains(source)) && is_within(dir, source)
            })
        }) {
            window.push_notification(Notification::error(tr("不能把目录移动到自身内部")), cx);
            return;
        }
        self.spawn_transfer(ws_id, clipboard.paths, dir, clipboard.cut, window, cx);
    }

    pub(crate) fn drop_file(
        &mut self,
        ws_id: &str,
        drag: &FileDrag,
        target_dir: &str,
        copy: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if drag.ws != ws_id {
            window.push_notification(Notification::error(tr("拖动来自另一个工作区，已忽略")), cx);
            return;
        }
        if drag.remote != self.workspace_is_remote(ws_id) {
            window.push_notification(
                Notification::error(tr("不能在本机与远程工作区之间拖动文件")),
                cx,
            );
            return;
        }
        let moving_into_self = self.spaces.get(ws_id).is_some_and(|space| {
            drag.paths.iter().any(|source| {
                (source.is_empty() || space.files.dirs.contains(source))
                    && is_within(target_dir, source)
            })
        });
        if moving_into_self {
            window.push_notification(Notification::error(tr("不能把目录移动到自身内部")), cx);
            return;
        }
        self.spawn_transfer(ws_id, drag.paths.clone(), target_dir, !copy, window, cx);
    }

    /// Move or copy `sources` into `target_dir`; used by both Paste and a
    /// FILES drop. The destination of a copy is made unique, while a cut must
    /// not overwrite anything.
    fn spawn_transfer(
        &mut self,
        ws_id: &str,
        sources: Vec<String>,
        target_dir: &str,
        cut: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let sources = normalized_file_paths(sources);
        if sources.is_empty() {
            return;
        }
        let Some(backend) = self.workspace_backend(ws_id) else {
            window.push_notification(Notification::error(tr("工作区还没有文件后端")), cx);
            return;
        };
        let ws = ws_id.to_string();
        let target = target_dir.to_string();
        let host_generation = self.host_generation;
        cx.spawn_in(window, async move |this, cx| {
            let mut moves: Vec<(String, String)> = Vec::new();
            let mut copies: Vec<String> = Vec::new();
            let mut reloads: Vec<String> = Vec::new();
            let mut errors: Vec<String> = Vec::new();
            for source in sources {
                let dest = if cut {
                    join_rel(&target, base_name(&source))
                } else {
                    match unique_copy_destination(&backend, &target, &source).await {
                        Ok(dest) => dest,
                        Err(error) => {
                            errors.push(format!("{}：{error}", base_name(&source)));
                            continue;
                        }
                    }
                };
                if dest == source {
                    continue;
                }
                let source_parent = parent_of(&source).to_string();
                let result = if cut {
                    backend.rename(&source, &dest).resolve().await
                } else {
                    backend.copy(&source, &dest).resolve().await
                };
                match result {
                    Ok(()) => {
                        if cut {
                            moves.push((source, dest.clone()));
                        } else {
                            copies.push(dest.clone());
                        }
                        reloads.push(parent_of(&dest).to_string());
                        if source_parent != parent_of(&dest) {
                            reloads.push(source_parent);
                        }
                    }
                    Err(error) => errors.push(format!("{}：{error}", base_name(&source))),
                }
            }
            let _ = this.update_in(cx, |this, window, cx| {
                if this.host_generation != host_generation {
                    return;
                }
                if let Some(space) = this.spaces.get_mut(&ws) {
                    for (from, to) in &moves {
                        space.files.rename_prefix(from, to);
                    }
                }
                for (from, to) in &moves {
                    this.retarget_editors(&ws, from, to, cx);
                    this.push_undo(
                        &ws,
                        FileUndo {
                            kind: FileUndoKind::Rename {
                                from: from.clone(),
                                to: to.clone(),
                            },
                            label: tr_args("移动 {name}", &[("name", base_name(to).to_string())]),
                        },
                    );
                }
                for dest in &copies {
                    this.push_undo(
                        &ws,
                        FileUndo {
                            kind: FileUndoKind::Copied { to: dest.clone() },
                            label: tr_args("复制 {name}", &[("name", base_name(dest).to_string())]),
                        },
                    );
                }
                if cut {
                    this.file_clipboard = None;
                }
                reloads.sort();
                reloads.dedup();
                for dir in reloads {
                    this.reload_dir(&ws, &dir, window, cx);
                }
                this.refresh_git(cx);
                for error in errors {
                    window.push_notification(
                        Notification::error(tr_args(
                            "操作失败：{error}",
                            &[("error", error.to_string())],
                        )),
                        cx,
                    );
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// Point every editor whose path is inside `from` at `to` and update the
    /// tab titles that follow.
    fn retarget_editors(&mut self, ws_id: &str, from: &str, to: &str, cx: &mut Context<Self>) {
        let Some(space) = self.spaces.get_mut(ws_id) else {
            return;
        };
        let editors: Vec<(String, Entity<EditorPane>)> = space
            .panes
            .iter()
            .filter_map(|(pane_id, pane)| {
                pane.editor()
                    .map(|editor| (pane_id.clone(), editor.clone()))
            })
            .collect();
        let mut renamed = Vec::new();
        for (pane_id, editor) in editors {
            if editor.update(cx, |pane, cx| pane.retarget(from, to, cx)) {
                let title = editor.read(cx).title().to_string();
                if let Some(tab) = space.layout.pane_tab(&pane_id) {
                    renamed.push((tab.id.clone(), title));
                }
            }
        }
        for (tab_id, title) in renamed {
            space.layout.rename_tab(&tab_id, title);
        }
    }

    pub(crate) fn undo_file_op(
        &mut self,
        ws_id: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(undo) = self
            .spaces
            .get_mut(ws_id)
            .and_then(|space| space.undo.pop())
        else {
            window.push_notification(Notification::info(tr("没有可撤销的文件操作")), cx);
            return;
        };
        // Undoing a delete or copy removes/restores the entry on disk, so a
        // dirty buffer there must not be discarded.
        let target = match &undo.kind {
            FileUndoKind::Copied { to } | FileUndoKind::Created { path: to } => Some(to.clone()),
            FileUndoKind::Trashed { path } => Some(path.clone()),
            FileUndoKind::Rename { .. } => None,
        };
        if let Some(target) = target {
            let dirty = self.dirty_paths_under(ws_id, &target, cx);
            if !dirty.is_empty() {
                if let Some(space) = self.spaces.get_mut(ws_id) {
                    space.undo.push(undo);
                }
                window.push_notification(
                    Notification::error(tr_args(
                        "撤销会影响未保存的文件：{files}",
                        &[("files", dirty.join(", "))],
                    )),
                    cx,
                );
                return;
            }
        }
        let Some(backend) = self.workspace_backend(ws_id) else {
            return;
        };
        let ws = ws_id.to_string();
        let kind = undo.kind.clone();
        let host_generation = self.host_generation;
        cx.spawn_in(window, async move |this, cx| {
            let result: Result<(), FsError> = match &kind {
                FileUndoKind::Rename { from, to } => backend.rename(to, from).resolve().await,
                FileUndoKind::Copied { to } | FileUndoKind::Created { path: to } => {
                    backend.delete(to, true, false).resolve().await.map(|_| ())
                }
                FileUndoKind::Trashed { path } => backend.restore_trash(path).resolve().await,
            };
            let _ = this.update_in(cx, |this, window, cx| {
                if this.host_generation != host_generation {
                    return;
                }
                match result {
                    Ok(()) => {
                        match &kind {
                            FileUndoKind::Rename { from, to } => {
                                if let Some(space) = this.spaces.get_mut(&ws) {
                                    space.files.rename_prefix(to, from);
                                }
                                this.retarget_editors(&ws, to, from, cx);
                                this.reload_dir(&ws, parent_of(to), window, cx);
                                if parent_of(to) != parent_of(from) {
                                    this.reload_dir(&ws, parent_of(from), window, cx);
                                }
                            }
                            FileUndoKind::Copied { to } | FileUndoKind::Created { path: to } => {
                                if let Some(space) = this.spaces.get_mut(&ws) {
                                    space.files.forget_subtree(to);
                                }
                                this.reload_dir(&ws, parent_of(to), window, cx);
                            }
                            FileUndoKind::Trashed { path } => {
                                if let Some(space) = this.spaces.get_mut(&ws) {
                                    space.files.forget_subtree(path);
                                }
                                this.reload_dir(&ws, parent_of(path), window, cx);
                            }
                        }
                        this.refresh_git(cx);
                        cx.notify();
                    }
                    Err(error) => window.push_notification(
                        Notification::error(tr_args(
                            "撤销失败：{error}",
                            &[("error", error.to_string())],
                        )),
                        cx,
                    ),
                }
            });
        })
        .detach();
    }

    // -- prompts ---------------------------------------------------------

    fn open_prompt(
        &mut self,
        kind: PromptKind,
        title: impl Into<SharedString>,
        hint: impl Into<SharedString>,
        value: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let title: SharedString = title.into();
        let input = cx.new(|cx| InputState::new(window, cx).placeholder(hint));
        input.update(cx, |state, cx| {
            state.set_value(value, window, cx);
            state.focus(window, cx);
        });
        let sub = cx.subscribe_in(
            &input,
            window,
            |this, _input, event: &InputEvent, window, cx| {
                if matches!(event, InputEvent::PressEnter { .. }) {
                    this.confirm_prompt(window, cx);
                }
            },
        );
        self.prompt = Some(PromptState {
            title,
            kind,
            input,
            error: None,
        });
        self._prompt_sub = Some(sub);
        self.drop_palette();
        self.settings_open = false;
        self.add_ws_open = false;
        self.add_ws_input = None;
        self.add_ws_recent = RecentStore::default();
        self.remote_picker = RemotePicker::default();
        self._add_ws_sub = None;
        self.dismiss_ssh(cx);
        self.show_overlay(Overlay::Prompt, window, cx);
        let input = self.prompt.as_ref().map(|prompt| prompt.input.clone());
        window.defer(cx, move |window, cx| {
            if let Some(input) = input.clone() {
                input.update(cx, |state, cx| state.focus(window, cx));
            }
        });
        cx.notify();
    }

    fn prompt_error(&mut self, error: impl Into<SharedString>) {
        if let Some(prompt) = &mut self.prompt {
            prompt.error = Some(error.into());
        }
    }

    fn close_prompt(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.prompt = None;
        self._prompt_sub = None;
        if self.shell_overlay == Some(Overlay::Prompt) {
            self.shell_overlay = None;
            window.close_dialog(cx);
        }
        self.focus_active_tab(window, cx);
        cx.notify();
    }

    #[allow(clippy::too_many_arguments)]
    fn create_path_prompt(
        &mut self,
        ws: String,
        dir: String,
        raw: &str,
        is_dir: bool,
        remote: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let rel = match validate_rel_path(raw, remote) {
            Ok(rel) => rel,
            Err(error) => {
                self.prompt_error(error);
                return;
            }
        };
        let Some(backend) = self.workspace_backend(&ws) else {
            self.prompt_error(tr("工作区还没有文件后端"));
            return;
        };
        let path = join_rel(&dir, &rel);
        let reload = dir;
        self.close_prompt(window, cx);
        let host_generation = self.host_generation;
        cx.spawn_in(window, async move |this, cx| {
            let result = if is_dir {
                backend.create_dir(&path).resolve().await
            } else {
                backend.create_file(&path).resolve().await
            };
            let _ = this.update_in(cx, |this, window, cx| {
                if this.host_generation != host_generation {
                    return;
                }
                match result {
                    Ok(()) => {
                        this.push_undo(
                            &ws,
                            FileUndo {
                                kind: FileUndoKind::Created { path: path.clone() },
                                label: tr_args(
                                    "新建 {name}",
                                    &[("name", base_name(&path).to_string())],
                                ),
                            },
                        );
                        if is_dir {
                            this.reload_dir(&ws, &reload, window, cx);
                        } else {
                            this.reload_dir_and_reveal_file(&ws, &reload, &path, window, cx);
                        }
                        this.refresh_git(cx);
                        cx.notify();
                    }
                    Err(error) => window.push_notification(
                        Notification::error(tr_args(
                            "新建失败：{error}",
                            &[("error", error.to_string())],
                        )),
                        cx,
                    ),
                }
            });
        })
        .detach();
    }

    fn confirm_prompt(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(prompt) = &self.prompt else {
            return;
        };
        let raw = prompt.input.read(cx).value().trim().to_string();
        let kind = prompt.kind.clone();
        let remote = match &kind {
            PromptKind::NewFile { ws, .. }
            | PromptKind::NewDir { ws, .. }
            | PromptKind::RenameFile { ws, .. } => self.workspace_is_remote(ws),
            _ => false,
        };
        match kind {
            PromptKind::NewTab => {
                let title = if raw.is_empty() {
                    self.current_space()
                        .map(|space| {
                            next_numbered_title(
                                space.layout.tabs.iter().map(|tab| tab.title.as_str()),
                            )
                        })
                        .unwrap_or_else(|| "1".to_string())
                } else {
                    raw
                };
                self.close_prompt(window, cx);
                self.create_terminal_tab(Some(title), window, cx);
            }
            PromptKind::RenameTab { tab_id } => {
                if raw.is_empty() {
                    self.prompt_error(tr("名称不能为空"));
                    return;
                }
                let Some(space) = self.current_space_mut() else {
                    self.prompt_error(tr("重命名失败"));
                    return;
                };
                if !space.layout.rename_tab(&tab_id, raw) {
                    self.prompt_error(tr("重命名失败"));
                    return;
                }
                self.persist_layouts(cx);
                self.close_prompt(window, cx);
            }
            PromptKind::RenamePane { pane_id } => {
                if raw.is_empty() {
                    self.prompt_error(tr("名称不能为空"));
                    return;
                }
                let deferred_renamed = self
                    .current_space_mut()
                    .and_then(|space| space.deferred_remote_terminals.get_mut(&pane_id))
                    .is_some_and(|record| {
                        record.title = raw.to_string();
                        true
                    });
                if deferred_renamed {
                    self.persist_layouts(cx);
                    self.close_prompt(window, cx);
                    cx.notify();
                    return;
                }
                let terminal = self
                    .current_space()
                    .and_then(|space| space.panes.get(&pane_id))
                    .and_then(PaneItem::terminal)
                    .cloned();
                let Some(terminal) = terminal else {
                    self.prompt_error(tr("重命名失败"));
                    return;
                };
                terminal.update(cx, |terminal, cx| terminal.rename(raw, cx));
                self.persist_layouts(cx);
                self.close_prompt(window, cx);
            }
            PromptKind::RenameWorkspace { id } => {
                if raw.is_empty() {
                    self.prompt_error(tr("名称不能为空"));
                    return;
                }
                if !self.workspaces.rename(&id, raw) {
                    self.prompt_error(tr("重命名失败"));
                    return;
                }
                self.save_workspaces();
                self.close_prompt(window, cx);
                self.refresh_tool_panels(cx);
            }
            PromptKind::NewGroup { member } => {
                let name = if raw.is_empty() {
                    tr("新分组").to_string()
                } else {
                    raw.clone()
                };
                let group = self.workspaces.create_group(name);
                if let Some(member) = member {
                    self.workspaces
                        .move_workspace_into_group(&member, &group.id);
                }
                self.save_workspaces();
                self.close_prompt(window, cx);
                self.refresh_tool_panels(cx);
            }
            PromptKind::RenameGroup { id } => {
                if raw.is_empty() {
                    self.prompt_error(tr("名称不能为空"));
                    return;
                }
                if !self.workspaces.rename_group(&id, raw) {
                    self.prompt_error(tr("重命名失败"));
                    return;
                }
                self.save_workspaces();
                self.close_prompt(window, cx);
                self.refresh_tool_panels(cx);
            }
            PromptKind::NewFile { ws, dir } => {
                self.create_path_prompt(ws, dir, raw.as_str(), false, remote, window, cx);
            }
            PromptKind::NewDir { ws, dir } => {
                self.create_path_prompt(ws, dir, raw.as_str(), true, remote, window, cx);
            }
            PromptKind::RenameFile { ws, from } => {
                let parent = parent_of(&from).to_string();
                if let Err(error) = validate_component(&raw, remote) {
                    self.prompt_error(error);
                    return;
                }
                let to = join_rel(&parent, &raw);
                if to == from {
                    self.close_prompt(window, cx);
                    return;
                }
                let Some(backend) = self.workspace_backend(&ws) else {
                    self.prompt_error(tr("工作区还没有文件后端"));
                    return;
                };
                self.close_prompt(window, cx);
                let host_generation = self.host_generation;
                cx.spawn_in(window, async move |this, cx| {
                    let result = backend.rename(&from, &to).resolve().await;
                    let _ = this.update_in(cx, |this, window, cx| {
                        if this.host_generation != host_generation {
                            return;
                        }
                        match result {
                            Ok(()) => {
                                if let Some(space) = this.spaces.get_mut(&ws) {
                                    space.files.rename_prefix(&from, &to);
                                }
                                this.retarget_editors(&ws, &from, &to, cx);
                                this.push_undo(
                                    &ws,
                                    FileUndo {
                                        kind: FileUndoKind::Rename {
                                            from: from.clone(),
                                            to: to.clone(),
                                        },
                                        label: tr_args(
                                            "重命名 {name}",
                                            &[("name", base_name(&to).to_string())],
                                        ),
                                    },
                                );
                                this.reload_dir(&ws, &parent, window, cx);
                                if parent_of(&to) != parent.as_str() {
                                    this.reload_dir(&ws, parent_of(&to), window, cx);
                                }
                                this.refresh_git(cx);
                                cx.notify();
                            }
                            Err(error) => window.push_notification(
                                Notification::error(tr_args(
                                    "重命名失败：{error}",
                                    &[("error", error.to_string())],
                                )),
                                cx,
                            ),
                        }
                    });
                })
                .detach();
            }
        }
    }

    // -- GIT -------------------------------------------------------------

    /// Reload only the status the GIT panel shows. Diff panes that emitted a
    /// change already reloaded themselves.
    fn reload_git_info(&mut self, cx: &mut Context<Self>) {
        self.git_generation = self.git_generation.wrapping_add(1);
        if let Some(server) = self.current_server_backend() {
            self.refresh_server_git(server, cx);
            return;
        }
        if self.is_remote() {
            // SFTP remote workspaces keep an empty GIT panel; remote Git
            // requires the server backend.
            return;
        }
        // One `load_git` spawns several Git processes; on a slow machine that
        // is hundreds of milliseconds, so it never runs on the UI thread. The
        // workspace keeps its previous status until the new one lands.
        self.load_local_git(false, cx);
    }

    /// Watcher refreshes run `git status` and `git log` on the blocking pool.
    /// A generation ticket and workspace check discard a result that lands
    /// after another refresh or a workspace switch.
    fn refresh_git_async(&mut self, cx: &mut Context<Self>) {
        if !self.tool_visible {
            return;
        }
        if let Some(server) = self.current_server_backend() {
            self.refresh_server_git(server, cx);
            return;
        }
        if self.is_remote() {
            return;
        }
        self.load_local_git(true, cx);
    }

    /// Load the active local workspace's Git status on the blocking pool.
    /// `require_visible` drops the result when the dock was hidden meanwhile.
    fn load_local_git(&mut self, require_visible: bool, cx: &mut Context<Self>) {
        let Some((ws_id, root)) = self
            .current_space()
            .filter(|space| !space.is_remote())
            .map(|space| (self.active_ws.clone(), space.root.clone()))
        else {
            return;
        };
        let host_generation = self.host_generation;
        self.git_generation = self.git_generation.wrapping_add(1);
        let generation = self.git_generation;
        let (tx, rx) = async_channel::bounded(1);
        let _ = crate::runtime::runtime().spawn_blocking(move || {
            let _ = tx.send_blocking(load_git(&root));
        });
        cx.spawn(async move |this, cx| {
            let Ok(git) = rx.recv().await else {
                return;
            };
            let _ = this.update(cx, |this, cx| {
                if (require_visible && !this.tool_visible)
                    || this.host_generation != host_generation
                    || this.active_ws != ws_id
                    || this.git_generation != generation
                {
                    return;
                }
                let Some(space) = this.spaces.get_mut(&ws_id) else {
                    return;
                };
                space.git = git;
                this.refresh_tool_panels(cx);
                cx.notify();
            });
        })
        .detach();
    }

    fn current_server_backend(&self) -> Option<ServerFs> {
        self.current_space()
            .and_then(Space::backend)
            .and_then(Backend::server)
            .cloned()
    }

    /// Refresh the GIT panel from the server's `git.status` and `git.log`
    /// queries. Generation, active-workspace and host-generation tickets drop
    /// late results the same way the local and SFTP refreshes do.
    fn refresh_server_git(&mut self, server: ServerFs, cx: &mut Context<Self>) {
        let ws_id = self.active_ws.clone();
        let host_generation = self.host_generation;
        self.git_generation = self.git_generation.wrapping_add(1);
        let generation = self.git_generation;
        let status = server.git_status();
        let log = server.git_log(GIT_LOG_LIMIT as u32);
        cx.spawn(async move |this, cx| {
            let status = status.resolve().await;
            let log = log.resolve().await;
            let _ = this.update(cx, |this, cx| {
                if this.host_generation != host_generation
                    || this.active_ws != ws_id
                    || this.git_generation != generation
                {
                    return;
                }
                let Some(space) = this.spaces.get_mut(&ws_id) else {
                    return;
                };
                space.git = server_git_info(status, log);
                this.refresh_tool_panels(cx);
                cx.notify();
            });
        })
        .detach();
    }

    /// Reload the status and every open diff in the active workspace. Used
    /// when something outside a diff tab may have changed repository state.
    fn refresh_git(&mut self, cx: &mut Context<Self>) {
        self.reload_git_info(cx);
        self.reload_open_diffs(cx);
    }

    fn reload_open_diffs(&mut self, cx: &mut Context<Self>) {
        let diffs: Vec<Entity<DiffPane>> = self
            .current_space()
            .map(|space| {
                space
                    .panes
                    .values()
                    .filter_map(PaneItem::diff)
                    .cloned()
                    .collect()
            })
            .unwrap_or_default();
        for diff in diffs {
            diff.update(cx, |pane, cx| pane.load(cx));
        }
    }

    pub(crate) fn stage_all(&mut self, cx: &mut Context<Self>) {
        if let Some(server) = self.current_server_backend() {
            self.spawn_server_git_op(server, None, cx, "1.0 git: stage all failed", |server| {
                server.git_stage(Vec::new(), true)
            });
            return;
        }
        if self.is_remote() {
            log::warn!("1.0 git: stage all requires the server backend for remote workspaces");
            return;
        }
        let Some(done) = self.spawn_local_git_op(|repo| repo.stage_all()) else {
            return;
        };
        let host_generation = self.host_generation;
        cx.spawn(async move |this, cx| {
            let Ok(result) = done.recv().await else {
                return;
            };
            let _ = this.update(cx, |this, cx| {
                if let Some(Err(error)) = result {
                    log::warn!("1.0 git: stage all failed: {error}");
                }
                if this.host_generation == host_generation {
                    this.refresh_git(cx);
                }
            });
        })
        .detach();
    }

    pub(crate) fn unstage_all(&mut self, cx: &mut Context<Self>) {
        if let Some(server) = self.current_server_backend() {
            self.spawn_server_git_op(server, None, cx, "1.0 git: unstage all failed", |server| {
                server.git_unstage(Vec::new(), true)
            });
            return;
        }
        if self.is_remote() {
            log::warn!("1.0 git: unstage all requires the server backend for remote workspaces");
            return;
        }
        let Some(done) = self.spawn_local_git_op(|repo| repo.unstage_all()) else {
            return;
        };
        let host_generation = self.host_generation;
        cx.spawn(async move |this, cx| {
            let Ok(result) = done.recv().await else {
                return;
            };
            let _ = this.update(cx, |this, cx| {
                if let Some(Err(error)) = result {
                    log::warn!("1.0 git: unstage all failed: {error}");
                }
                if this.host_generation == host_generation {
                    this.refresh_git(cx);
                }
            });
        })
        .detach();
    }

    pub(crate) fn toggle_git_files(
        &mut self,
        ws: &str,
        paths: Vec<String>,
        staged: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.active_ws != ws {
            return;
        }
        let Some(space) = self.spaces.get(ws) else {
            return;
        };
        let paths = expand_git_section_paths(&space.git.files, &paths, staged);
        if paths.is_empty() {
            return;
        }
        let is_remote = space.is_remote();
        if let Some(server) = self.current_server_backend() {
            self.spawn_server_git_op(
                server,
                Some(window),
                cx,
                "1.0 git: file stage toggle failed",
                move |server| {
                    if staged {
                        server.git_unstage(paths, false)
                    } else {
                        server.git_stage(paths, false)
                    }
                },
            );
            return;
        }
        if is_remote {
            log::warn!(
                "1.0 git: file stage toggle requires the server backend for remote workspaces"
            );
            return;
        }
        let Some(done) = self.spawn_local_git_op(move |repo| {
            if staged {
                repo.unstage(&paths)
            } else {
                repo.stage(&paths)
            }
        }) else {
            return;
        };
        let host_generation = self.host_generation;
        cx.spawn_in(window, async move |this, cx| {
            let Ok(result) = done.recv().await else {
                return;
            };
            let _ = this.update_in(cx, |this, window, cx| {
                if this.host_generation != host_generation {
                    return;
                }
                if let Some(Err(error)) = result {
                    log::warn!("1.0 git: file stage toggle failed: {error}");
                    window.push_notification(
                        Notification::error(tr_args(
                            "操作失败：{error}",
                            &[("error", error.to_string())],
                        )),
                        cx,
                    );
                }
                this.refresh_git(cx);
            });
        })
        .detach();
    }

    /// Ask before throwing away working-tree/staged changes. Confirming is
    /// required because a discard cannot be undone.
    pub(crate) fn request_discard_git(
        &mut self,
        ws: &str,
        paths: Vec<String>,
        staged: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.active_ws != ws || paths.is_empty() {
            return;
        }
        if window.has_active_dialog(cx) {
            return;
        }
        let count = paths.len();
        let message = if count == 1 {
            tr_args(
                "丢弃「{name}」的更改？此操作不可撤销。",
                &[("name", base_name(&paths[0]).to_string())],
            )
        } else {
            tr_args(
                "丢弃选中的 {count} 个文件的更改？此操作不可撤销。",
                &[("count", count.to_string())],
            )
        };
        let weak = cx.entity().downgrade();
        let ws = ws.to_string();
        let paths = Arc::new(paths);
        window.open_dialog(cx, move |dialog, _window, _cx| {
            let weak = weak.clone();
            let ws = ws.clone();
            let paths = paths.clone();
            dialog
                .title(tr("丢弃更改"))
                .w(px(480.0))
                .child(Label::new(message.clone()).text_sm())
                .footer(
                    DialogFooter::new()
                        .child(
                            Button::new("v1-git-discard-cancel")
                                .label(tr("取消"))
                                .on_click(|_, window, cx| {
                                    window.close_dialog(cx);
                                }),
                        )
                        .child(
                            Button::new("v1-git-discard-confirm")
                                .danger()
                                .label(tr("丢弃更改"))
                                .on_click(move |_, window, cx| {
                                    window.close_dialog(cx);
                                    let weak = weak.clone();
                                    let ws = ws.clone();
                                    let paths = paths.clone();
                                    window.defer(cx, move |window, cx| {
                                        let _ = weak.update(cx, |this, cx| {
                                            this.discard_git_now(&ws, &paths, staged, window, cx);
                                        });
                                    });
                                }),
                        ),
                )
        });
    }

    fn discard_git_now(
        &mut self,
        ws: &str,
        paths: &[String],
        staged: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.active_ws != ws {
            return;
        }
        let Some(space) = self.spaces.get(ws) else {
            return;
        };
        let requested: HashSet<&str> = paths.iter().map(String::as_str).collect();
        let mut targets = Vec::new();
        let mut seen = HashSet::new();
        for file in &space.git.files {
            if file.staged == staged
                && requested.contains(file.path.as_str())
                && seen.insert(file.path.clone())
            {
                targets.push((file.path.clone(), file.orig_path.clone(), file.code));
            }
        }
        if targets.is_empty() {
            return;
        }
        let is_remote = space.is_remote();
        if let Some(server) = self.current_server_backend() {
            // `cob-server-core`'s `git.discard` delegates to the same
            // `GitRepo::discard` / `discard_staged` methods as the local
            // backend, so the server takes the local target list (rename
            // target plus its source) rather than building shell commands.
            let op_paths = git_discard_paths(&targets);
            self.spawn_server_git_op(
                server,
                Some(window),
                cx,
                "1.0 git: discard failed",
                move |server| server.git_discard(op_paths, staged),
            );
            return;
        }
        if is_remote {
            log::warn!("1.0 git: discard requires the server backend for remote workspaces");
            return;
        }
        let op_paths = git_discard_paths(&targets);
        let Some(done) = self.spawn_local_git_op(move |repo| {
            if staged {
                repo.discard_staged(&op_paths)
            } else {
                repo.discard(&op_paths)
            }
        }) else {
            return;
        };
        let host_generation = self.host_generation;
        cx.spawn_in(window, async move |this, cx| {
            let Ok(result) = done.recv().await else {
                return;
            };
            let _ = this.update_in(cx, |this, window, cx| {
                if this.host_generation != host_generation {
                    return;
                }
                if let Some(Err(error)) = result {
                    log::warn!("1.0 git: discard failed: {error}");
                    window.push_notification(
                        Notification::error(tr_args(
                            "操作失败：{error}",
                            &[("error", error.to_string())],
                        )),
                        cx,
                    );
                }
                this.refresh_git(cx);
            });
        })
        .detach();
    }

    /// Run one fire-and-forget Git mutation on the active workspace's server
    /// backend and reload the GIT panel when it finishes. Actions with a
    /// window also report a failure notification; stage-all and unstage-all
    /// keep the log-only behavior of their local counterparts.
    fn spawn_server_git_op<F>(
        &mut self,
        server: ServerFs,
        window: Option<&mut Window>,
        cx: &mut Context<Self>,
        log_failure: &'static str,
        op: F,
    ) where
        F: FnOnce(ServerFs) -> FsReply<()> + 'static,
    {
        let host_generation = self.host_generation;
        let reply = op(server);
        if let Some(window) = window {
            cx.spawn_in(window, async move |this, cx| {
                let result = reply.resolve().await;
                let _ = this.update_in(cx, |this, window, cx| {
                    if let Err(error) = &result {
                        log::warn!("{log_failure}: {error}");
                        window.push_notification(
                            Notification::error(tr_args(
                                "操作失败：{error}",
                                &[("error", error.to_string())],
                            )),
                            cx,
                        );
                    }
                    if this.host_generation == host_generation {
                        this.refresh_git(cx);
                    }
                });
            })
            .detach();
        } else {
            cx.spawn(async move |this, cx| {
                let result = reply.resolve().await;
                let _ = this.update(cx, |this, cx| {
                    if let Err(error) = &result {
                        log::warn!("{log_failure}: {error}");
                    }
                    if this.host_generation == host_generation {
                        this.refresh_git(cx);
                    }
                });
            })
            .detach();
        }
    }

    /// Run one local Git mutation for the active workspace on the blocking
    /// pool. Mutations are serialized so two quick clicks do not race for
    /// `index.lock`. The reply is `None` when the root is not a work tree.
    fn spawn_local_git_op<F>(
        &self,
        op: F,
    ) -> Option<async_channel::Receiver<Option<Result<(), cob_git::GitError>>>>
    where
        F: FnOnce(&GitRepo) -> Result<(), cob_git::GitError> + Send + 'static,
    {
        static LOCAL_GIT_OPS: std::sync::Mutex<()> = std::sync::Mutex::new(());
        let root = self.current_space()?.root.clone();
        let (tx, rx) = async_channel::bounded(1);
        let _ = crate::runtime::runtime().spawn_blocking(move || {
            let _guard = LOCAL_GIT_OPS
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            let result = GitRepo::new(&root).ok().map(|repo| op(&repo));
            let _ = tx.send_blocking(result);
        });
        Some(rx)
    }

    /// Commit the staged index with the GIT panel's message. The message is
    /// cleared only after Git accepts the commit, so a failure keeps the
    /// user's text for a retry.
    pub(crate) fn commit_git(&mut self, push: bool, window: &mut Window, cx: &mut Context<Self>) {
        let message = self.commit_message.read(cx).value().trim().to_string();
        if message.is_empty() {
            if let Some(space) = self.spaces.get_mut(&self.active_ws) {
                space.git_message_error = Some(tr("提交信息为空").into());
            }
            self.refresh_tool_panels(cx);
            cx.notify();
            return;
        }
        let ws = self.active_ws.clone();
        if self
            .spaces
            .get(&ws)
            .is_some_and(|space| space.git_committing)
        {
            return;
        }
        if let Some(space) = self.spaces.get_mut(&ws) {
            space.git_committing = true;
            space.git_message_error = None;
        }
        self.refresh_tool_panels(cx);
        cx.notify();
        let server = self
            .spaces
            .get(&ws)
            .and_then(Space::backend)
            .and_then(Backend::server)
            .cloned();
        if let Some(server) = server {
            self.commit_server_git(server, ws, message, push, window, cx);
        } else if self.is_remote() {
            self.finish_commit(
                &ws,
                Err(tr("远程 Git 需要 server 后端").into()),
                push,
                window,
                cx,
            );
        } else {
            self.commit_local_git(ws, message, push, window, cx);
        }
    }

    fn finish_commit(
        &mut self,
        ws: &str,
        result: Result<(), String>,
        push: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match result {
            Ok(()) => {
                self.commit_message
                    .update(cx, |state, cx| state.set_value("", window, cx));
                if let Some(space) = self.spaces.get_mut(ws) {
                    space.git_committing = false;
                    space.git_message_error = None;
                }
                window.push_notification(
                    Notification::info(if push {
                        tr("已提交并推送")
                    } else {
                        tr("已提交")
                    }),
                    cx,
                );
            }
            Err(error) => {
                if let Some(space) = self.spaces.get_mut(ws) {
                    space.git_committing = false;
                    space.git_message_error = Some(error.clone().into());
                }
                window.push_notification(Notification::error(error), cx);
            }
        }
        self.refresh_git(cx);
        self.refresh_tool_panels(cx);
        cx.notify();
    }

    fn commit_local_git(
        &mut self,
        ws: String,
        message: String,
        push: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(root) = self.spaces.get(&ws).map(|space| space.root.clone()) else {
            self.finish_commit(&ws, Err(tr("工作区不存在")), push, window, cx);
            return;
        };
        let host_generation = self.host_generation;
        let (tx, rx) = async_channel::bounded(1);
        crate::runtime::runtime().spawn_blocking(move || {
            let result = (|| -> Result<(), String> {
                let repo = GitRepo::new(&root).map_err(|error| error.to_string())?;
                repo.commit_with(&message, CommitOptions::default())
                    .map_err(|error| error.to_string())?;
                if push {
                    repo.push().map_err(|error| {
                        tr_args(
                            "提交已完成，推送失败：{error}",
                            &[("error", error.to_string())],
                        )
                    })?;
                }
                Ok(())
            })();
            let _ = tx.send_blocking(result);
        });
        cx.spawn_in(window, async move |this, cx| {
            let Ok(result) = rx.recv().await else {
                return;
            };
            let _ = this.update_in(cx, |this, window, cx| {
                if this.host_generation != host_generation {
                    return;
                }
                this.finish_commit(&ws, result, push, window, cx);
            });
        })
        .detach();
    }

    fn commit_server_git(
        &mut self,
        server: ServerFs,
        ws: String,
        message: String,
        push: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let host_generation = self.host_generation;
        let commit = server.git_commit(&message, CommitOptions::default());
        cx.spawn_in(window, async move |this, cx| {
            let result: Result<(), String> = match commit.resolve().await {
                Ok(_) => {
                    if push {
                        match server.git_push().resolve().await {
                            Ok(()) => Ok(()),
                            Err(error) => Err(tr_args(
                                "提交已完成，推送失败：{error}",
                                &[("error", error.to_string())],
                            )),
                        }
                    } else {
                        Ok(())
                    }
                }
                Err(error) => Err(error.to_string()),
            };
            let _ = this.update_in(cx, |this, window, cx| {
                if this.host_generation != host_generation {
                    return;
                }
                this.finish_commit(&ws, result, push, window, cx);
            });
        })
        .detach();
    }

    // -- preferences -----------------------------------------------------

    fn zoom_terminal(&mut self, step: f32, cx: &mut Context<Self>) {
        prefs::zoom_terminal(cx, step);
        self.apply_prefs(cx);
    }

    fn reset_terminal_zoom(&mut self, cx: &mut Context<Self>) {
        prefs::reset_terminal_zoom(cx);
        self.apply_prefs(cx);
    }

    fn apply_prefs(&mut self, cx: &mut Context<Self>) {
        let palette = terminal_palette(cx);
        let font_size = px(prefs::terminal_size(cx));
        let preview_tabs = cx.global::<Prefs>().preview_tabs;
        let diff_mode = cx.global::<Prefs>().diff_mode;
        let mut unpinned_preview = false;
        for space in self.spaces.values_mut() {
            if !preview_tabs {
                unpinned_preview |= space.preview_file_tab_id.take().is_some();
                unpinned_preview |= space.preview_diff_tab_id.take().is_some();
            }
            for pane in space.panes.values().filter_map(PaneItem::terminal) {
                pane.update(cx, |pane, cx| {
                    pane.set_style(font_size, palette, cx);
                });
            }
            for pane in space.panes.values().filter_map(PaneItem::diff) {
                pane.update(cx, |pane, cx| {
                    pane.sync_preference_mode(diff_mode, cx);
                });
            }
        }
        for slot in self.hosts.values_mut() {
            for space in slot.state.spaces.values_mut() {
                if !preview_tabs {
                    space.preview_file_tab_id = None;
                    space.preview_diff_tab_id = None;
                }
                for pane in space.panes.values().filter_map(PaneItem::diff) {
                    pane.update(cx, |pane, cx| {
                        pane.sync_preference_mode(diff_mode, cx);
                    });
                }
            }
        }
        if unpinned_preview {
            self.persist_layouts(cx);
        }
        cx.notify();
    }

    // -- overlays --------------------------------------------------------

    /// Whether the command palette is open for input. `palette` stays mounted
    /// through its exit transition after this turns false.
    fn palette_active(&self) -> bool {
        self.palette_open && self.palette.is_some()
    }

    /// Release the command palette immediately, without an exit transition.
    fn drop_palette(&mut self) {
        self.palette = None;
        self.palette_open = false;
        self.reset_remote_palette_path();
    }

    fn open_palette(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let state = cx.new(|cx| CommandState::new(window, cx));
        self.palette = Some(state.clone());
        self.palette_open = true;
        self.reset_remote_palette_path();
        self.settings_open = false;
        self.add_ws_open = false;
        self.add_ws_input = None;
        self.add_ws_recent = RecentStore::default();
        self._add_ws_sub = None;
        self.show_overlay(Overlay::Palette, window, cx);
        window.defer(cx, move |window, cx| {
            state.update(cx, |state, cx| state.focus(window, cx));
        });
        cx.notify();
    }

    fn reset_remote_palette_path(&mut self) {
        let generation = self.palette_remote_path.generation.wrapping_add(1);
        self.palette_remote_path = RemotePaletteLookup {
            generation,
            ..RemotePaletteLookup::default()
        };
    }

    /// Called from the palette query callback. Local path candidates are
    /// resolved in `palette_card`; remote candidates need an SFTP probe.
    fn palette_query_changed(&mut self, query: &str, window: &mut Window, cx: &mut Context<Self>) {
        if !self.palette_active() {
            return;
        }
        if self.is_remote() {
            self.resolve_remote_palette_path(query, window, cx);
        }
        cx.notify();
    }

    fn resolve_remote_palette_path(
        &mut self,
        query: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let generation = self.palette_remote_path.generation.wrapping_add(1);
        self.palette_remote_path = RemotePaletteLookup {
            query: query.to_string(),
            generation,
            resolved: None,
        };
        let Some(space) = self.current_space() else {
            return;
        };
        let ws_id = self.active_ws.clone();
        let backend = space.backend().cloned();
        let root = backend
            .as_ref()
            .and_then(|backend| backend.remote())
            .map(|remote| remote.root().to_string())
            .or_else(|| space.remote_root.clone());
        let Some(root) = root else {
            return;
        };
        let home = self
            .remote
            .as_ref()
            .map(|remote| remote.home.clone())
            .unwrap_or_default();
        let Some(target) = palette_remote_path(query, &root, &home) else {
            return;
        };
        let control = backend
            .as_ref()
            .and_then(|backend| backend.remote())
            .map(|remote| remote.control().clone())
            .or_else(|| self.remote.as_ref().map(|remote| remote.control.clone()));
        match &target {
            RemotePalettePath::Workspace { .. } if backend.is_none() => return,
            RemotePalettePath::External { .. } if control.is_none() => return,
            _ => {}
        }
        let host_generation = self.host_generation;
        cx.spawn_in(window, async move |this, cx| {
            // Typing a path must not cost one SFTP round trip per keystroke.
            cx.background_executor()
                .timer(Duration::from_millis(120))
                .await;
            let Ok(still_current) = this.update(cx, |this, _| {
                this.palette_active()
                    && this.host_generation == host_generation
                    && this.active_ws == ws_id
                    && this.palette_remote_path.generation == generation
            }) else {
                return;
            };
            if !still_current {
                return;
            }
            let exists = match &target {
                RemotePalettePath::Workspace { relative, .. } => {
                    let Some(backend) = backend.as_ref() else {
                        return;
                    };
                    matches!(
                        backend.stat(relative).resolve().await,
                        Ok(entry) if entry.kind == EntryKind::File
                    )
                }
                RemotePalettePath::External { absolute } => {
                    let Some(control) = control else {
                        return;
                    };
                    let absolute = absolute.clone();
                    let (tx, rx) = async_channel::bounded(1);
                    crate::runtime::runtime().spawn(async move {
                        let exists = crate::backend::Backend::remote_absolute_file_exists(
                            control, &absolute,
                        )
                        .await;
                        let _ = tx.send(exists).await;
                    });
                    rx.recv().await.unwrap_or(false)
                }
            };
            if !exists {
                return;
            }
            let _ = this.update_in(cx, |this, _window, cx| {
                if !this.palette_active()
                    || this.host_generation != host_generation
                    || this.active_ws != ws_id
                    || this.palette_remote_path.generation != generation
                {
                    return;
                }
                this.palette_remote_path.resolved = Some(target);
                cx.notify();
            });
        })
        .detach();
    }

    /// Probe the resolved agent registry for the active host. The settings
    /// list must be populated immediately from the catalog, while PATH and
    /// version checks stay off the render thread.
    fn scan_agents(&mut self, cx: &mut Context<Self>) {
        if self.agents_scanning {
            return;
        }
        self.agents_scanning = true;
        if self.is_remote() {
            self.scan_remote_agents(cx);
        } else {
            self.scan_local_agents(cx);
        }
        cx.notify();
    }

    fn scan_local_agents(&mut self, cx: &mut Context<Self>) {
        let registry = resolve_registry(&[], &[]);
        let project_root = self.workspaces.active_local_root().map(Path::to_path_buf);
        let host_generation = self.host_generation;
        let (tx, rx) = async_channel::bounded(1);
        crate::runtime::runtime().spawn_blocking(move || {
            let views = discover_local(
                &registry,
                DiscoveryOptions {
                    project_root: project_root.as_deref(),
                    extra_path: None,
                },
            );
            let _ = tx.send_blocking(views);
        });
        cx.spawn(async move |this, cx| {
            let Ok(views) = rx.recv().await else {
                return;
            };
            let _ = this.update(cx, |this, cx| {
                if this.host_generation != host_generation || this.is_remote() {
                    return;
                }
                this.agent_views = views;
                this.agents_scanning = false;
                cx.notify();
            });
        })
        .detach();
    }

    fn scan_remote_agents(&mut self, cx: &mut Context<Self>) {
        let Some(remote) = self.remote.clone() else {
            self.agents_scanning = false;
            self.agent_views.clear();
            return;
        };
        let registry = resolve_registry(&[], &[]);
        let mut probe_bins = Vec::new();
        for agent in &registry {
            for bin in searchable_bins(&agent.definition) {
                if !probe_bins.iter().any(|candidate| candidate == bin) {
                    probe_bins.push(bin.to_string());
                }
            }
        }
        let bins = probe_bins
            .iter()
            .map(|bin| cob_session::posix_quote(bin))
            .collect::<Vec<_>>()
            .join(" ");
        let script = format!(
            "for b in {bins}; do p=$(command -v \"$b\" 2>/dev/null) || p=\"\"; printf '%s\\t%s\\n' \"$b\" \"$p\"; done"
        );
        let host_generation = self.host_generation;
        let (tx, rx) = async_channel::bounded(1);
        crate::runtime::runtime().spawn(async move {
            let result = remote
                .control
                .exec(&script, Duration::from_secs(8), 512 * 1024)
                .await;
            let _ = tx.send(result).await;
        });
        cx.spawn(async move |this, cx| {
            let Ok(result) = rx.recv().await else {
                return;
            };
            let _ = this.update(cx, |this, cx| {
                if this.host_generation != host_generation || !this.is_remote() {
                    return;
                }
                let paths: HashMap<String, String> = result
                    .ok()
                    .filter(|output| {
                        output.exit_status == Some(0) && !output.rejected && !output.timed_out
                    })
                    .map(|output| {
                        output
                            .stdout_text()
                            .lines()
                            .filter_map(|line| line.split_once('\t'))
                            .filter_map(|(bin, path)| {
                                let path = path.trim();
                                (!path.is_empty()).then(|| (bin.to_string(), path.to_string()))
                            })
                            .collect()
                    })
                    .unwrap_or_default();
                this.agent_views = registry
                    .into_iter()
                    .map(|agent| {
                        let path = searchable_bins(&agent.definition)
                            .into_iter()
                            .find_map(|bin| paths.get(bin).cloned());
                        let installed = path.is_some();
                        AgentView {
                            agent,
                            installed,
                            path: path.map(PathBuf::from),
                            version: None,
                            health: if installed {
                                AgentHealth::Ok
                            } else {
                                AgentHealth::Missing
                            },
                        }
                    })
                    .collect();
                this.agents_scanning = false;
                cx.notify();
            });
        })
        .detach();
    }

    fn rescan_agents(&mut self, cx: &mut Context<Self>) {
        self.agents_scanning = false;
        self.agent_views.clear();
        self.scan_agents(cx);
    }

    fn set_update_source(&mut self, source: updates::UpdateSource, cx: &mut Context<Self>) {
        if cx.global::<Prefs>().update_source == source {
            return;
        }
        if let UpdateDownload::Downloading { cancel, .. } = &self.update_download {
            cancel.cancel();
        }
        self.update_download_generation = self.update_download_generation.wrapping_add(1);
        self.update_generation = self.update_generation.wrapping_add(1);
        prefs::update(cx, |prefs| prefs.update_source = source);
        self.update_check = UpdateCheck::Idle;
        self.update_download = UpdateDownload::Idle;
        cx.notify();
    }

    /// Check the selected release host without holding up startup or the UI.
    /// The request has its own timeout, and every transport/API/parse failure
    /// lands in `UpdateCheck::Failed` rather than becoming an application
    /// error.
    fn check_updates(&mut self, window: &mut Window, notify: bool, cx: &mut Context<Self>) {
        if self.update_check.is_checking() {
            return;
        }
        if let UpdateDownload::Downloading { cancel, .. } = &self.update_download {
            cancel.cancel();
        }
        self.update_download_generation = self.update_download_generation.wrapping_add(1);
        self.update_download = UpdateDownload::Idle;
        let source = cx.global::<Prefs>().update_source;
        self.update_generation = self.update_generation.wrapping_add(1);
        let generation = self.update_generation;
        self.update_check = UpdateCheck::Checking;

        let (tx, rx) = async_channel::bounded(1);
        crate::runtime::runtime().spawn(async move {
            let result = updates::check(source).await;
            let _ = tx.send(result).await;
        });
        cx.spawn_in(window, async move |this, cx| {
            let Ok(result) = rx.recv().await else {
                return;
            };
            let _ = this.update_in(cx, |this, window, cx| {
                if this.update_generation != generation {
                    return;
                }
                if notify {
                    match &result {
                        UpdateCheck::UpToDate { version, .. } => {
                            window.push_notification(
                                Notification::success(tr_args(
                                    "当前已是最新版本（{version}）",
                                    &[("version", version.clone())],
                                )),
                                cx,
                            );
                        }
                        UpdateCheck::Failed => {
                            window.push_notification(
                                Notification::error(tr("检查更新失败，请稍后重试")),
                                cx,
                            );
                        }
                        _ => {}
                    }
                }
                this.update_check = result;
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    fn start_update_download(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(release) = self.update_check.available_release().cloned() else {
            return;
        };
        let Some(asset) = release.asset.clone() else {
            cx.open_url(&release.url);
            return;
        };
        let version = release.version;
        let cancel = Cancellation::new();
        self.update_download_generation = self.update_download_generation.wrapping_add(1);
        let generation = self.update_download_generation;
        self.update_download = UpdateDownload::Downloading {
            progress: 0,
            cancel: cancel.clone(),
        };

        let (tx, rx) = async_channel::bounded(16);
        crate::runtime::runtime().spawn(async move {
            updates::download_asset(asset, prefs::updates_dir(), cancel, tx).await;
        });
        cx.spawn_in(window, async move |this, cx| {
            while let Ok(event) = rx.recv().await {
                let _ = this.update_in(cx, |this, window, cx| {
                    if this.update_download_generation != generation {
                        return;
                    }
                    match event {
                        updates::DownloadEvent::Progress(progress) => {
                            if let UpdateDownload::Downloading {
                                progress: current, ..
                            } = &mut this.update_download
                            {
                                *current = progress;
                                cx.notify();
                            }
                        }
                        updates::DownloadEvent::Finished(path) => {
                            this.update_download = UpdateDownload::Downloaded {
                                version: version.clone(),
                                path,
                            };
                            window.push_notification(
                                Notification::success(tr_args(
                                    "版本 {version} 下载完成",
                                    &[("version", version.clone())],
                                )),
                                cx,
                            );
                            cx.notify();
                        }
                        updates::DownloadEvent::Failed(error) => {
                            log::warn!("update download failed: {error}");
                            this.update_download = UpdateDownload::Failed {
                                version: version.clone(),
                            };
                            window.push_notification(
                                Notification::error(tr("下载更新失败，请稍后重试")),
                                cx,
                            );
                            cx.notify();
                        }
                    }
                });
            }
        })
        .detach();
        cx.notify();
    }

    fn cancel_update_download(&mut self, cx: &mut Context<Self>) {
        let UpdateDownload::Downloading { cancel, .. } = &self.update_download else {
            return;
        };
        cancel.cancel();
        self.update_download_generation = self.update_download_generation.wrapping_add(1);
        self.update_download = UpdateDownload::Idle;
        cx.notify();
    }

    fn install_downloaded_update(
        &mut self,
        path: PathBuf,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let titles = self.dirty_editor_titles(cx);
        if titles.is_empty() {
            self.launch_downloaded_update(path, window, cx);
            return;
        }
        let running_terminals = self.running_terminal_count(cx);

        self.pending_install = Some(path);
        self.pending_window_close = true;
        window.close_dialog(cx);
        let view = cx.entity().downgrade();
        window.defer(cx, move |window, cx| {
            let _ = view.update(cx, |this, cx| {
                this.confirm_window_close(titles, running_terminals, window, cx);
            });
        });
    }

    fn launch_downloaded_update(
        &mut self,
        path: PathBuf,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.pending_install = None;
        self.pending_window_close = false;
        match crate::platform::launch_file(&path) {
            Ok(()) => {
                self.kill_all_sessions(cx);
                cx.quit();
            }
            Err(error) => {
                log::warn!("launch update installer {}: {error}", path.display());
                window.push_notification(Notification::error(tr("无法启动更新安装程序")), cx);
                cx.notify();
            }
        }
    }

    fn open_settings(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.settings_open = true;
        self.settings_page = 0;
        self.settings_generation = self.settings_generation.wrapping_add(1);
        self.reset_settings_keyboard_state();
        self.recording_shortcut = None;
        self.drop_palette();
        self.add_ws_open = false;
        self.add_ws_input = None;
        self.add_ws_recent = RecentStore::default();
        self.remote_picker = RemotePicker::default();
        self._add_ws_sub = None;
        self.scan_agents(cx);
        self.show_overlay(Overlay::Settings, window, cx);
        self.schedule_settings_focus(window, cx);
        cx.notify();
    }

    fn reset_settings_keyboard_state(&mut self) {
        self.settings_nav = None;
        self.settings_search_focus = None;
        self.settings_focus_goal = SettingsFocusGoal::Search;
        self.settings_focus_applied = None;
    }

    /// Focus work has to wait for the Settings element to render its new
    /// keyed state: the card is drawn on the frame after the request, and the
    /// new tab stops are only in the rendered frame after that. The first
    /// callback queues the second one, which applies the focus goal.
    fn schedule_settings_focus(&self, window: &mut Window, cx: &mut Context<Self>) {
        let weak = cx.entity().downgrade();
        let generation = self.settings_generation;
        window.on_next_frame(move |window, _cx| {
            let weak = weak.clone();
            window.on_next_frame(move |window, cx| {
                let _ = weak.update(cx, |app, cx| {
                    if app.settings_open && app.settings_generation == generation {
                        app.apply_settings_focus(window, cx);
                    }
                });
            });
        });
    }

    fn apply_settings_focus(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let anchor = self.settings_focus.clone();
        anchor.focus(window, cx);
        match self.settings_focus_goal {
            SettingsFocusGoal::Search => {
                window.focus_next(cx);
                self.remember_settings_search(window, cx);
            }
            SettingsFocusGoal::Nav => {
                // Capture the search box handle for content boundary checks
                // while keeping focus on the non-tab-stop anchor.
                window.focus_next(cx);
                self.remember_settings_search(window, cx);
                anchor.focus(window, cx);
            }
            SettingsFocusGoal::Content => {
                window.focus_next(cx);
                self.remember_settings_search(window, cx);
                window.focus_next(cx);
            }
        }
        self.settings_focus_applied = Some(self.settings_generation);
        cx.notify();
    }

    fn remember_settings_search(&mut self, window: &Window, cx: &App) {
        self.settings_search_focus = window
            .focused(cx)
            .map(|handle| (self.settings_generation, handle));
    }

    fn settings_search_focus_handle(&self) -> Option<FocusHandle> {
        self.settings_search_focus
            .as_ref()
            .filter(|(generation, _)| *generation == self.settings_generation)
            .map(|(_, handle)| handle.clone())
    }

    /// Whether keyboard focus is on a control of the active Settings page
    /// (not the search box, the card anchor or a popup outside the card).
    fn settings_content_focused(&self, window: &Window, cx: &App) -> bool {
        let Some(focused) = window.focused(cx) else {
            return false;
        };
        focused != self.settings_focus
            && focused.tab_stop
            && Some(&focused) != self.settings_search_focus_handle().as_ref()
            && self.settings_focus.contains_focused(window, cx)
    }

    /// Select a Settings page in the sidebar with the arrow keys. The
    /// gpui-kit Settings owns its selection, so a fresh generation mounts it
    /// at `page` and the sidebar active state follows the keyboard.
    fn enter_settings_nav(&mut self, page: usize, window: &mut Window, cx: &mut Context<Self>) {
        let page = page.min(SETTINGS_PAGE_COUNT - 1);
        self.settings_nav = Some(page);
        self.settings_page = page;
        self.settings_generation = self.settings_generation.wrapping_add(1);
        self.settings_focus_goal = SettingsFocusGoal::Nav;
        self.settings_focus_applied = None;
        self.settings_search_focus = None;
        self.settings_focus.focus(window, cx);
        self.schedule_settings_focus(window, cx);
        cx.notify();
    }

    fn leave_settings_nav_for_search(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.settings_nav = None;
        self.settings_focus_goal = SettingsFocusGoal::Search;
        if self.settings_focus_applied == Some(self.settings_generation) {
            self.apply_settings_focus(window, cx);
        } else {
            // The pending mount callback will apply the new goal.
            self.settings_focus.focus(window, cx);
            cx.notify();
        }
    }

    fn enter_settings_content(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.settings_nav.take().is_none() {
            return;
        }
        self.settings_focus_goal = SettingsFocusGoal::Content;
        if self.settings_focus_applied == Some(self.settings_generation) {
            self.apply_settings_focus(window, cx);
        } else {
            // The pending mount callback will apply the new goal.
            cx.notify();
        }
    }

    /// Move focus to the next or previous control on the active Settings
    /// page, staying inside the page (the search box and dialog chrome are
    /// boundaries, not neighbors).
    fn move_settings_content_focus(
        &mut self,
        forward: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let before = window.focused(cx);
        if forward {
            window.focus_next(cx);
        } else {
            window.focus_prev(cx);
        }
        if !self.settings_content_focused(window, cx) {
            if let Some(handle) = before {
                handle.focus(window, cx);
            }
        }
    }

    /// Keyboard handling for the Settings page list and page content.
    /// Tab and arrow keys move through the page list while it is selected;
    /// in the content, Tab and Enter keep their native component behavior.
    /// Returns true when the keystroke was consumed.
    fn settings_key_navigation(
        &mut self,
        keystroke: &gpui_kit::Keystroke,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let key = keystroke.key.to_ascii_lowercase();
        let unmodified = !keystroke.modifiers.control
            && !keystroke.modifiers.alt
            && !keystroke.modifiers.platform;
        let plain = unmodified && !keystroke.modifiers.shift;

        if self.settings_nav.is_some() && !self.settings_focus.is_focused(window) {
            self.settings_nav = None;
            cx.notify();
        }

        if let Some(page) = self.settings_nav {
            if unmodified && key == "tab" {
                if keystroke.modifiers.shift {
                    if page > 0 {
                        self.enter_settings_nav(page - 1, window, cx);
                    } else {
                        self.leave_settings_nav_for_search(window, cx);
                    }
                } else if page + 1 < SETTINGS_PAGE_COUNT {
                    self.enter_settings_nav(page + 1, window, cx);
                } else {
                    self.enter_settings_content(window, cx);
                }
                return true;
            }
            if !plain {
                return false;
            }
            match key.as_str() {
                "down" => {
                    let next = if page + 1 < SETTINGS_PAGE_COUNT {
                        page + 1
                    } else {
                        0
                    };
                    self.enter_settings_nav(next, window, cx);
                    return true;
                }
                "up" => {
                    let prev = if page > 0 {
                        page - 1
                    } else {
                        SETTINGS_PAGE_COUNT - 1
                    };
                    self.enter_settings_nav(prev, window, cx);
                    return true;
                }
                "home" => {
                    self.enter_settings_nav(0, window, cx);
                    return true;
                }
                "end" => {
                    self.enter_settings_nav(SETTINGS_PAGE_COUNT - 1, window, cx);
                    return true;
                }
                "enter" | "right" => {
                    self.enter_settings_content(window, cx);
                    return true;
                }
                "left" => return true,
                _ => {}
            }
            return false;
        }

        let search_focused = self
            .settings_search_focus_handle()
            .is_some_and(|handle| handle.is_focused(window));
        if search_focused {
            if plain && key == "left" {
                let query_empty = window
                    .focused_input(cx)
                    .is_some_and(|input| input.value(cx).is_empty());
                if query_empty {
                    let page = self.settings_page;
                    self.enter_settings_nav(page, window, cx);
                    return true;
                }
            }
            if plain && key == "tab" {
                let query_empty = window
                    .focused_input(cx)
                    .is_some_and(|input| input.value(cx).is_empty());
                if query_empty {
                    self.enter_settings_nav(0, window, cx);
                    return true;
                }
            }
            return false;
        }

        if plain && self.settings_content_focused(window, cx) {
            match key.as_str() {
                "left" => {
                    let page = self.settings_page;
                    self.enter_settings_nav(page, window, cx);
                    return true;
                }
                "up" => {
                    self.move_settings_content_focus(false, window, cx);
                    return true;
                }
                "down" => {
                    self.move_settings_content_focus(true, window, cx);
                    return true;
                }
                _ => {}
            }
        }

        false
    }

    fn recent_workspaces_path(&self) -> PathBuf {
        recent_workspaces_path(&self.workspaces_path)
    }

    /// Load the active host's recent-workspace store for the add dialog.
    fn load_recent_workspaces(&mut self) {
        let path = self.recent_workspaces_path();
        self.add_ws_recent = load_recent_workspaces_for_scope(
            &path,
            self.workspaces.workspaces(),
            self.is_remote(),
            self.active_host.as_ref(),
        );
    }

    /// Record a workspace that was just opened or added. The store is re-read
    /// before saving so another window's entries survive.
    fn remember_recent_workspace(&mut self, workspace: &Workspace) {
        let path = self.recent_workspaces_path();
        let mut store = load_recent_workspaces_for_scope(
            &path,
            self.workspaces.workspaces(),
            self.is_remote(),
            self.active_host.as_ref(),
        );
        let changed = if workspace.is_remote() {
            match (self.active_host.as_ref(), workspace.remote_root()) {
                (Some(host), Some(root)) => {
                    store.record_ssh(&host.user, &host.host, host.port, root, None)
                }
                _ => false,
            }
        } else if let Some(root) = workspace.local_root() {
            store.record_local(root.to_path_buf())
        } else {
            false
        };
        if changed {
            if let Err(error) = store.save(&path) {
                log::warn!("1.0 recent workspaces: save failed: {error}");
            }
        }
        if self.add_ws_open {
            self.add_ws_recent = store;
        }
    }

    /// Drop one entry from the active host's recent list.
    fn forget_recent_workspace(&mut self, entry: RecentEntry, cx: &mut Context<Self>) {
        let path = self.recent_workspaces_path();
        let mut store = load_recent_store(&path);
        if store.forget(&entry) {
            if let Err(error) = store.save(&path) {
                log::warn!("1.0 recent workspaces: save failed: {error}");
            }
        }
        self.add_ws_recent = store;
        cx.notify();
    }

    fn open_add_workspace(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.load_recent_workspaces();
        let placeholder = if self.is_remote() {
            tr("远程目录的绝对路径（例如 /srv/app）…")
        } else {
            tr("工作区目录的绝对路径…")
        };
        let input = cx.new(|cx| InputState::new(window, cx).placeholder(placeholder));
        let sub = cx.subscribe_in(
            &input,
            window,
            |this, _input, event: &InputEvent, window, cx| match event {
                InputEvent::PressEnter { .. } => {
                    this.add_workspace_from_input(window, cx);
                }
                InputEvent::Change => this.sync_remote_picker(window, cx),
                _ => {}
            },
        );
        self.add_ws_input = Some(input.clone());
        self._add_ws_sub = Some(sub);
        self.add_ws_open = true;
        self.drop_palette();
        self.settings_open = false;
        self.dismiss_ssh(cx);
        if self.is_remote() {
            // A new remote workspace starts at the login directory, the way a
            // fresh shell does, rather than at the workspace that happens to
            // be active. `~` is what the input shows; adding it expands to the
            // home path reported by the remote `pwd`.
            if let Some(input) = self.add_ws_input.clone() {
                input.update(cx, |state, cx| state.set_value("~/", window, cx));
            }
            self.remote_picker = RemotePicker::default();
            self.sync_remote_picker(window, cx);
        }
        self.show_overlay(Overlay::AddWorkspace, window, cx);
        window.defer(cx, move |window, cx| {
            input.update(cx, |state, cx| state.focus(window, cx));
        });
        cx.notify();
    }

    /// List the directories that match the current remote path input.
    ///
    /// This deliberately does not use the workspace-scoped [`Backend`]: that
    /// backend is rooted at the current workspace and rejects absolute paths,
    /// so it can never reach a sibling directory. The window's control channel
    /// opens a temporary SFTP session instead, which is why the picker can
    /// start at `~` and walk anywhere the account may read.
    fn sync_remote_picker(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.is_remote() {
            return;
        }
        let Some(input) = self.add_ws_input.clone() else {
            self.remote_picker = RemotePicker::default();
            return;
        };
        let mut query = input.read(cx).value().to_string();
        // A bare `~` is the default; list its children like `~/`.
        if query == "~" {
            query.push('/');
        }
        if query == self.remote_picker.query {
            return;
        }
        let generation = self.remote_picker.generation.wrapping_add(1);
        self.remote_picker = RemotePicker {
            query: query.clone(),
            generation,
            loading: true,
            ..RemotePicker::default()
        };
        let home = self
            .remote
            .as_ref()
            .map(|remote| remote.home.clone())
            .unwrap_or_default();
        let Some((parent, prefix)) = crate::remote::split_remote_query(&query, &home) else {
            self.remote_picker.loading = false;
            cx.notify();
            return;
        };
        let Some(control) = self.remote.as_ref().map(|remote| remote.control.clone()) else {
            self.remote_picker.loading = false;
            self.remote_picker.error = Some(tr("没有活动的 SSH 连接").into());
            cx.notify();
            return;
        };
        cx.spawn_in(window, async move |this, cx| {
            // Typing quickly must not cost one SFTP round trip per keystroke:
            // wait for a short pause, then list only the final query. A newer
            // keystroke bumps the generation and this task bails out.
            cx.background_executor()
                .timer(Duration::from_millis(160))
                .await;
            let Ok(still_current) = this.update(cx, |this, _| {
                this.remote_picker.generation == generation && this.add_ws_input.is_some()
            }) else {
                return;
            };
            if !still_current {
                return;
            }
            let (tx, rx) = async_channel::bounded(1);
            crate::runtime::runtime().spawn(async move {
                let result = cob_remote::list_remote_dirs(&control, &parent).await;
                let _ = tx.send(result).await;
            });
            let Ok(result) = rx.recv().await else {
                return;
            };
            let _ = this.update_in(cx, |this, _window, cx| {
                if this.remote_picker.generation != generation || this.add_ws_input.is_none() {
                    return;
                }
                this.remote_picker.loading = false;
                match result {
                    Ok(dirs) => {
                        let needle = prefix.to_lowercase();
                        this.remote_picker.dirs = dirs
                            .into_iter()
                            .filter(|dir| {
                                needle.is_empty() || dir.name.to_lowercase().starts_with(&needle)
                            })
                            .take(12)
                            .collect();
                    }
                    Err(error) => {
                        this.remote_picker.dirs.clear();
                        this.remote_picker.error = Some(
                            tr_args("无法列出目录：{error}", &[("error", error.to_string())])
                                .into(),
                        );
                    }
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    /// Native folder picker for a local workspace. Filling the field and
    /// returning focus to it keeps the dialog's Add button as the explicit
    /// confirm, matching the remote suggestion list.
    fn pick_local_workspace_folder(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.is_remote() || self.add_ws_input.is_none() {
            return;
        }
        let receiver = cx.prompt_for_paths(gpui_kit::PathPromptOptions {
            files: false,
            directories: true,
            multiple: false,
            prompt: None,
        });
        cx.spawn_in(window, async move |this, cx| {
            let paths = match receiver.await {
                Ok(Ok(Some(paths))) => paths,
                Ok(Ok(None)) => return,
                Ok(Err(error)) => {
                    log::warn!("choose workspace folder: {error}");
                    return;
                }
                Err(_) => return,
            };
            let Some(path) = paths.into_iter().next() else {
                return;
            };
            let _ = this.update_in(cx, |this, window, cx| {
                let Some(input) = this.add_ws_input.clone() else {
                    return;
                };
                let value = path.to_string_lossy().into_owned();
                input.update(cx, |state, cx| {
                    state.set_value(value, window, cx);
                    state.focus(window, cx);
                });
                cx.notify();
            });
        })
        .detach();
    }

    /// A suggestion click completes the typed path and lists its children.
    fn pick_remote_dir(&mut self, path: &str, window: &mut Window, cx: &mut Context<Self>) {
        let Some(input) = self.add_ws_input.clone() else {
            return;
        };
        let next = if path.ends_with('/') {
            path.to_string()
        } else {
            format!("{path}/")
        };
        input.update(cx, |state, cx| {
            state.set_value(next, window, cx);
            state.focus(window, cx);
        });
        self.sync_remote_picker(window, cx);
    }

    fn open_ssh_form(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let host = cx.new(|cx| InputState::new(window, cx).placeholder(tr("主机名或 IP")));
        let port = cx.new(|cx| InputState::new(window, cx).placeholder("22"));
        let user = cx.new(|cx| InputState::new(window, cx).placeholder(tr("用户名")));
        let password = cx.new(|cx| InputState::new(window, cx).placeholder(tr("密码")));
        password.update(cx, |state, cx| state.set_masked(true, window, cx));
        let password_toggle =
            cx.new(|cx| PasswordToggle::new("v1-toggle-password", password.clone(), cx));
        let key_path = cx.new(|cx| {
            InputState::new(window, cx).placeholder(tr("私钥路径（例如 ~/.ssh/id_ed25519）"))
        });
        let passphrase =
            cx.new(|cx| InputState::new(window, cx).placeholder(tr("私钥口令（可选）")));
        passphrase.update(cx, |state, cx| state.set_masked(true, window, cx));
        let passphrase_toggle =
            cx.new(|cx| PasswordToggle::new("v1-toggle-passphrase", passphrase.clone(), cx));
        let one_key_label = cx.new(|cx| {
            InputState::new(window, cx).placeholder(tr("OneKey 名称（例如 公司跳板机）"))
        });
        let one_key_options = sorted_ssh_one_keys();
        let one_key_select = cx.new(|cx| {
            SelectState::new(
                SearchableVec::new(one_key_options.clone()),
                None,
                window,
                cx,
            )
        });
        let one_key_sub = cx.subscribe_in(
            &one_key_select,
            window,
            |this, _, event: &SelectEvent<SearchableVec<SshOneKeyOption>>, window, cx| {
                let SelectEvent::Confirm(selected) = event;
                let Some(form) = &mut this.ssh_form else {
                    return;
                };
                let Some(id) = selected else {
                    form.one_key_id = None;
                    cx.notify();
                    return;
                };
                form.one_key_id = Some(id.clone());
                form.error = form
                    .fill_one_key_credentials(id, window, cx)
                    .err()
                    .map(Into::into);
                cx.notify();
            },
        );
        self.ssh_form = Some(SshForm {
            saved_sessions: crate::connections::saved_sessions(),
            host: host.clone(),
            port,
            user,
            password,
            password_toggle,
            auth: SshAuthChoice::Password,
            key_path,
            passphrase,
            passphrase_toggle,
            one_key_options,
            one_key_select,
            _one_key_sub: one_key_sub,
            one_key_id: None,
            save_as_one_key: false,
            one_key_label,
            trust_new: false,
            connecting: false,
            connecting_host: None,
            error: None,
        });
        self.settings_open = false;
        self.drop_palette();
        self.add_ws_open = false;
        self.add_ws_input = None;
        self.add_ws_recent = RecentStore::default();
        self.remote_picker = RemotePicker::default();
        self._add_ws_sub = None;
        self.show_overlay(Overlay::SshForm, window, cx);
        window.defer(cx, move |window, cx| {
            host.update(cx, |state, cx| state.focus(window, cx));
        });
        cx.notify();
    }

    /// Ask before dropping a saved SSH profile from the history dropdown.
    fn request_forget_saved_ssh(
        &mut self,
        id: &str,
        label: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let weak = cx.entity().downgrade();
        let id = id.to_string();
        let message = tr_args("确定删除「{label}」？", &[("label", label.to_string())]);
        window.open_dialog(cx, move |dialog, _window, _cx| {
            let confirm_weak = weak.clone();
            let confirm_id = id.clone();
            dialog
                .title(tr("删除历史主机"))
                .w(px(420.0))
                .child(Label::new(message.clone()).text_sm())
                .footer(
                    DialogFooter::new()
                        .child(
                            Button::new("v1-ssh-history-delete-cancel")
                                .label(tr("取消"))
                                .on_click(|_, window, cx| {
                                    window.close_dialog(cx);
                                }),
                        )
                        .child(
                            Button::new("v1-ssh-history-delete-confirm")
                                .danger()
                                .label(tr("删除"))
                                .on_click(move |_, window, cx| {
                                    window.close_dialog(cx);
                                    let weak = confirm_weak.clone();
                                    let id = confirm_id.clone();
                                    window.defer(cx, move |_window, cx| {
                                        let _ = weak.update(cx, |this, cx| {
                                            this.forget_saved_ssh(&id, cx);
                                        });
                                    });
                                }),
                        ),
                )
        });
    }

    /// Drop one saved SSH profile from the history dropdown.
    fn forget_saved_ssh(&mut self, id: &str, cx: &mut Context<Self>) {
        match crate::connections::forget_saved_session(id) {
            Ok(_) => {
                if let Some(form) = &mut self.ssh_form {
                    form.saved_sessions.retain(|session| session.id != id);
                }
            }
            Err(error) => {
                if let Some(form) = &mut self.ssh_form {
                    form.error =
                        Some(tr_args("无法删除已保存会话：{error}", &[("error", error)]).into());
                }
            }
        }
        cx.notify();
    }

    /// Fill the SSH form from a saved profile. Credentials stay encrypted
    /// until this selection resolves them; connecting remains an explicit
    /// second action so the user can change a rotated password first.
    fn fill_saved_ssh(
        &mut self,
        session: cob_connections::SavedSession,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(form) = &mut self.ssh_form else {
            return;
        };
        // A row click scheduled before the profile was removed must not fill
        // it.
        if !form
            .saved_sessions
            .iter()
            .any(|saved| saved.id == session.id)
        {
            return;
        }
        form.host
            .update(cx, |state, cx| state.set_value(&session.host, window, cx));
        form.port.update(cx, |state, cx| {
            state.set_value(session.port.to_string(), window, cx)
        });
        form.user
            .update(cx, |state, cx| state.set_value(&session.user, window, cx));
        form.password
            .update(cx, |state, cx| state.set_value("", window, cx));
        form.passphrase
            .update(cx, |state, cx| state.set_value("", window, cx));
        form.trust_new = session.accept_unknown_host_key;
        form.set_one_key_selection(None, window, cx);
        form.error = None;
        match &session.auth {
            cob_connections::SavedAuth::Password { .. } => {
                form.auth = SshAuthChoice::Password;
            }
            cob_connections::SavedAuth::Key { path, .. } => {
                form.auth = SshAuthChoice::Key;
                let path = path.to_string_lossy().into_owned();
                form.key_path
                    .update(cx, |state, cx| state.set_value(path, window, cx));
            }
            cob_connections::SavedAuth::OneKey { key_id } => {
                form.auth = SshAuthChoice::OneKey;
                form.set_one_key_selection(Some(key_id.clone()), window, cx);
            }
        }

        let login = match crate::connections::saved_login(
            &session.user,
            &session.host,
            session.port,
        ) {
            Ok(Some(login)) => login,
            Ok(None) => {
                if let Some(form) = &mut self.ssh_form {
                    form.error = Some(
                            tr("该已保存会话没有可用的凭据；主机和用户已填入，请重新输入密码或选择认证方式。")
                                .into(),
                        );
                    match form.auth {
                        SshAuthChoice::Password => {
                            form.password
                                .update(cx, |state, cx| state.focus(window, cx));
                        }
                        SshAuthChoice::Key => {
                            form.passphrase
                                .update(cx, |state, cx| state.focus(window, cx));
                        }
                        SshAuthChoice::OneKey => {}
                    }
                }
                cx.notify();
                return;
            }
            Err(error) => {
                if let Some(form) = &mut self.ssh_form {
                    form.error = Some(
                        tr_args(
                            "无法读取已保存会话：{error}",
                            &[("error", error.to_string())],
                        )
                        .into(),
                    );
                }
                cx.notify();
                return;
            }
        };

        form.user
            .update(cx, |state, cx| state.set_value(&login.user, window, cx));
        form.trust_new = login.accept_unknown_host_key;
        form.error = None;
        if let Some(password) = saved_login_password(&login.auth) {
            // Keep the masked field ready when an auth tab is switched back to password.
            form.password
                .update(cx, |state, cx| state.set_value(password, window, cx));
        }
        match login.auth {
            SavedLoginAuth::Password(_) => {
                form.auth = SshAuthChoice::Password;
                form.set_one_key_selection(None, window, cx);
            }
            SavedLoginAuth::Key { path, passphrase } => {
                form.auth = SshAuthChoice::Key;
                form.set_one_key_selection(None, window, cx);
                let path = path.to_string_lossy().into_owned();
                form.key_path
                    .update(cx, |state, cx| state.set_value(path, window, cx));
                form.passphrase.update(cx, |state, cx| {
                    state.set_value(passphrase.unwrap_or_default(), window, cx)
                });
            }
            SavedLoginAuth::OneKey { .. } => {
                form.auth = SshAuthChoice::OneKey;
                let cob_connections::SavedAuth::OneKey { key_id } = &session.auth else {
                    form.error = Some(tr("该已保存会话的 OneKey 已不可用。").into());
                    cx.notify();
                    return;
                };
                form.set_one_key_selection(Some(key_id.clone()), window, cx);
            }
        }
        match form.auth {
            SshAuthChoice::Password => {
                form.password
                    .update(cx, |state, cx| state.focus(window, cx));
            }
            SshAuthChoice::Key => {
                form.passphrase
                    .update(cx, |state, cx| state.focus(window, cx));
            }
            SshAuthChoice::OneKey => {}
        }
        cx.notify();
    }

    /// Drop the SSH form and invalidate any connection still opening for it.
    fn dismiss_ssh(&mut self, cx: &mut Context<Self>) {
        if let Some(form) = self.ssh_form.take() {
            self.ssh_generation = self.ssh_generation.wrapping_add(1);
            self.pending_deferred_activation = None;
            if let Some(host_id) = form.connecting_host {
                self.abort_remote_reconnect_waiters(
                    &host_id,
                    Some(tr("SSH 连接已断开").to_string()),
                    cx,
                );
            }
        }
    }

    /// Record this window's mode for the next launch. A window still restoring
    /// writes nothing: its final mode is only known once the reconnect lands
    /// (remote) or fails (local).
    fn record_last_session(&self) {
        if self.startup_remote.is_some() {
            return;
        }
        // The active host's identity survives a disconnect, so an offline
        // remote window still records its host and reconnects next launch.
        let identity = self
            .remote
            .as_ref()
            .map(HostIdentity::from_remote)
            .or_else(|| self.active_host.clone());
        let session = match identity {
            Some(identity) => {
                // Every host this window had, the active one included, so the
                // next launch can rebuild the registry rows.
                let mut hosts: Vec<HostRef> = self
                    .host_order
                    .iter()
                    .filter_map(|id| self.host_identity(id))
                    .map(|identity| identity.host_ref())
                    .collect();
                if !hosts.contains(&identity.host_ref()) {
                    hosts.push(identity.host_ref());
                }
                LastSession::Remote {
                    user: identity.user,
                    host: identity.host,
                    port: identity.port,
                    hosts,
                }
            }
            None => LastSession::Local,
        };
        if self.last_session_path.as_os_str().is_empty() {
            return;
        }
        last_session::save(&self.last_session_path, &session);
    }

    /// Reconnect the saved host with its stored credentials. The local shell
    /// is only a loading screen: success opens the remote window and removes
    /// it, failure keeps the local window and opens the SSH form prefilled.
    fn start_remote_restore(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(startup) = self.startup_remote.clone() else {
            return;
        };
        let saved =
            match crate::connections::saved_login(&startup.user, &startup.host, startup.port) {
                Ok(Some(saved)) => saved,
                Ok(None) => {
                    self.finish_remote_restore_failure(
                        tr("没有此主机的已保存会话。请输入密码后重新连接。"),
                        window,
                        cx,
                    );
                    return;
                }
                Err(error) => {
                    self.finish_remote_restore_failure(
                        tr_args(
                            "无法读取已保存的凭据：{error}",
                            &[("error", error.to_string())],
                        ),
                        window,
                        cx,
                    );
                    return;
                }
            };
        let mut config = Self::config_for_saved_login(&startup.host, startup.port, saved);
        config.resolve_alias();
        self.startup_generation = self.startup_generation.wrapping_add(1);
        let generation = self.startup_generation;
        let startup_hosts = startup.hosts.clone();
        let (tx, rx) = async_channel::bounded(1);
        crate::runtime::runtime().spawn(async move {
            let _ = tx.send(crate::remote::connect(config).await).await;
        });
        cx.spawn_in(window, async move |this, cx| {
            let Ok(result) = rx.recv().await else {
                return;
            };
            let _ = this.update_in(cx, |this, window, cx| {
                let current =
                    this.startup_generation == generation && this.startup_remote.is_some();
                match result {
                    Ok(start) => {
                        if !current {
                            start.session.terminal.kill();
                            return;
                        }
                        match this.open_remote_window_with_hosts(start, startup_hosts.clone(), cx) {
                            Ok(()) => {
                                this.startup_remote = None;
                                window.remove_window();
                            }
                            Err(error) => this.finish_remote_restore_failure(&error, window, cx),
                        }
                    }
                    Err(error) => {
                        if current {
                            this.finish_remote_restore_failure(&error, window, cx);
                        }
                    }
                }
            });
        })
        .detach();
        cx.notify();
    }

    /// Fall back to a normal local window after a failed automatic reconnect,
    /// with the SSH form prefilled and focused on the password field.
    fn finish_remote_restore_failure(
        &mut self,
        error: impl Into<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(startup) = self.startup_remote.take() else {
            return;
        };
        self.startup_generation = self.startup_generation.wrapping_add(1);
        self.ensure_local_shell(window, cx);
        self.record_last_session();
        self.fill_ssh_account(
            &startup.user,
            &startup.host,
            startup.port,
            Some(error.into()),
            window,
            cx,
        );
    }

    /// Keep using a local window when the user declines the automatic remote
    /// restore. The in-flight connection is discarded by its generation.
    fn cancel_remote_restore(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.startup_remote.take().is_none() {
            return;
        }
        self.startup_generation = self.startup_generation.wrapping_add(1);
        self.ensure_local_shell(window, cx);
        self.record_last_session();
        window.push_notification(Notification::info(tr("已取消恢复远程窗口")), cx);
        cx.notify();
    }

    /// Open the SSH form with an account already filled in. Used by the
    /// restore fallback and the SSH picker's edit action.
    fn fill_ssh_account(
        &mut self,
        user: &str,
        host: &str,
        port: u16,
        error: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.open_ssh_form(window, cx);
        if let Some(form) = &mut self.ssh_form {
            form.host
                .update(cx, |state, cx| state.set_value(host, window, cx));
            form.port.update(cx, |state, cx| {
                state.set_value(port.to_string(), window, cx)
            });
            form.user
                .update(cx, |state, cx| state.set_value(user, window, cx));
            form.error = error.map(Into::into);
            form.password
                .update(cx, |state, cx| state.focus(window, cx));
        }
        cx.notify();
    }

    fn connect_ssh(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(form) = &mut self.ssh_form else {
            return;
        };
        if form.connecting {
            return;
        }
        let host = form.host.read(cx).value().to_string();
        let port = form.port.read(cx).value().to_string();
        let mut user = form.user.read(cx).value().to_string();
        let password = form.password.read(cx).value().to_string();
        let key_path = form.key_path.read(cx).value().to_string();
        let passphrase = form.passphrase.read(cx).value().to_string();
        let selected_one_key = form.one_key_id.clone();
        let save_as_one_key = form.save_as_one_key;
        let one_key_label = form.one_key_label.read(cx).value().to_string();
        let trust_new = form.trust_new;
        let auth = match form.auth {
            SshAuthChoice::Password => SshFormAuth::Password {
                password: password.clone(),
            },
            SshAuthChoice::Key => SshFormAuth::Key {
                path: PathBuf::from(key_path.trim()),
                passphrase: passphrase.clone(),
            },
            SshAuthChoice::OneKey => {
                let Some(id) = selected_one_key.as_deref() else {
                    form.error = Some(tr("请选择一个 OneKey").into());
                    cx.notify();
                    return;
                };
                let login = match crate::connections::one_key_login(id) {
                    Ok(Some(login)) => login,
                    Ok(None) => {
                        form.error = Some(tr("所选 OneKey 已不存在或没有可用的密码").into());
                        cx.notify();
                        return;
                    }
                    Err(error) => {
                        form.error = Some(
                            tr_args("无法读取 OneKey：{error}", &[("error", error.to_string())])
                                .into(),
                        );
                        cx.notify();
                        return;
                    }
                };
                user = login.0;
                SshFormAuth::OneKey { password: login.1 }
            }
        };
        let data = SshFormData {
            host,
            port,
            user: user.clone(),
            auth,
            trust_new,
        };
        if data.trimmed_host().is_empty() || data.trimmed_user().is_empty() {
            form.error = Some(tr("请填写主机和用户名").into());
            cx.notify();
            return;
        }
        let needs_password = matches!(
            &data.auth,
            SshFormAuth::Password { password } | SshFormAuth::OneKey { password }
                if password.is_empty()
        );
        if needs_password {
            form.error = Some(tr("请输入密码").into());
            cx.notify();
            return;
        }
        if save_as_one_key && one_key_label.trim().is_empty() {
            form.error = Some(tr("请填写 OneKey 名称").into());
            cx.notify();
            return;
        }
        if matches!(&data.auth, SshFormAuth::Key { path, .. } if path.as_os_str().is_empty()) {
            form.error = Some(tr("请填写私钥路径").into());
            cx.notify();
            return;
        }
        let one_key_save = (save_as_one_key && matches!(form.auth, SshAuthChoice::Password))
            .then_some((one_key_label, user, password));
        let one_key_override = (form.auth == SshAuthChoice::OneKey)
            .then_some(selected_one_key)
            .flatten();
        let mut config = crate::remote::config_from_form(&data, prefs::known_hosts_fallback());
        // An OpenSSH `Host` alias resolves to the real host name before the
        // connection and the known_hosts check.
        config.resolve_alias();
        let attempt_host =
            HostIdentity::new(config.user.clone(), config.host.clone(), config.port).id();
        form.connecting = true;
        form.connecting_host = Some(attempt_host.clone());
        form.error = None;
        self.ssh_generation = self.ssh_generation.wrapping_add(1);
        let generation = self.ssh_generation;
        let (tx, rx) = async_channel::bounded(1);
        crate::runtime::runtime().spawn(async move {
            let _ = tx.send(crate::remote::connect(config).await).await;
        });
        cx.spawn_in(window, async move |this, cx| {
            let Ok(result) = rx.recv().await else {
                return;
            };
            match result {
                Ok(start) => {
                    let _ = this.update_in(cx, |this, window, cx| {
                        if this.ssh_generation != generation {
                            return;
                        }
                        if let Some(form) = &mut this.ssh_form {
                            form.connecting = false;
                        }
                        // Remember the login for the next launch's remote
                        // restore (a platform without DPAPI skips it).
                        if cx.global::<Prefs>().remember_ssh_sessions {
                            let auth_override = if let Some((label, user, password)) =
                                one_key_save.clone()
                            {
                                match crate::connections::save_one_key(&label, &user, &password) {
                                    Ok(id) => Some(cob_connections::SavedAuth::one_key(id)),
                                    Err(error) => {
                                        window.push_notification(
                                            Notification::error(tr_args(
                                                "OneKey 保存失败：{error}",
                                                &[("error", error.to_string())],
                                            )),
                                            cx,
                                        );
                                        None
                                    }
                                }
                            } else {
                                one_key_override
                                    .clone()
                                    .map(cob_connections::SavedAuth::one_key)
                            };
                            crate::connections::remember(
                                &start.config,
                                start.session.remote_ip.as_deref(),
                                auth_override,
                            );
                        }
                        let identity = HostIdentity::new(
                            start.config.user.clone(),
                            start.config.host.clone(),
                            start.config.port,
                        );
                        let host_id = identity.id();
                        // A host that is already one of this window's rows
                        // always reconnects into it; a brand-new host joins
                        // when `multi_host_window` is on. A local window
                        // always opens a remote one.
                        let join = this.is_remote()
                            && (this.hosts.contains_key(&host_id)
                                || this.active_host_id().as_deref() == Some(host_id.as_str())
                                || cx.global::<Prefs>().multi_host_window);
                        let opened = if join {
                            this.join_host(start, window, cx)
                        } else {
                            this.open_remote_window(start, cx)
                        };
                        match opened {
                            Ok(()) => {
                                // The form is content inside a gpui-kit native
                                // dialog. Dropping `ssh_form` alone leaves the
                                // dialog shell open with an empty body, so close
                                // both the shell overlay and its dialog.
                                this.close_overlays(window, cx);
                            }
                            Err(error) => {
                                this.abort_remote_reconnect_waiters(
                                    &host_id,
                                    Some(error.clone()),
                                    cx,
                                );
                                if let Some(form) = &mut this.ssh_form {
                                    form.error = Some(error.into());
                                }
                            }
                        }
                        cx.notify();
                    });
                }
                Err(error) => {
                    let _ = this.update_in(cx, |this, _window, cx| {
                        if this.ssh_generation != generation {
                            return;
                        }
                        this.abort_remote_reconnect_waiters(&attempt_host, Some(error.clone()), cx);
                        if let Some(form) = &mut this.ssh_form {
                            form.connecting = false;
                            form.connecting_host = None;
                            form.error = Some(error.into());
                        }
                        cx.notify();
                    });
                }
            }
        })
        .detach();
        cx.notify();
    }

    /// Open the host in its own window. A remote window never mixes local
    /// panes; the first SSH shell fills its active workspace.
    fn open_remote_window(
        &mut self,
        start: crate::remote::RemoteStart,
        cx: &mut Context<Self>,
    ) -> Result<(), String> {
        self.open_remote_window_with_hosts(start, Vec::new(), cx)
    }

    /// Open a remote window that also registers the saved window's other
    /// hosts as disconnected rows.
    fn open_remote_window_with_hosts(
        &mut self,
        start: crate::remote::RemoteStart,
        other_hosts: Vec<HostRef>,
        cx: &mut Context<Self>,
    ) -> Result<(), String> {
        let remote = RemoteWindow {
            user: start.config.user.clone(),
            host: start.config.host.clone(),
            port: start.config.port,
            home: start.home.clone(),
            config: start.config.clone(),
            control: start.session.control.clone(),
        };
        log::info!("1.0 remote: opening {} ({})", remote.label(), remote.home);
        let options = WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(Bounds::centered(
                None,
                size(
                    px(prefs::DEFAULT_WINDOW_SIZE.0),
                    px(prefs::DEFAULT_WINDOW_SIZE.1),
                ),
                cx,
            ))),
            window_min_size: Some(size(
                px(prefs::MIN_WINDOW_SIZE.0),
                px(prefs::MIN_WINDOW_SIZE.1),
            )),
            ..TitleBar::window_options()
        };
        let session = start.session;
        let handle = gpui_kit::open_window(options, cx, move |window, cx| {
            cx.new(|cx| DeckApp::new_remote(window, cx, remote, session, other_hosts.clone()))
        })
        .map_err(|error| {
            tr_args(
                "无法打开 SSH 窗口：{error}",
                &[("error", error.to_string())],
            )
        })?;
        let _ = handle.0.update(cx, |_, window, _| window.activate_window());
        self.dismiss_ssh(cx);
        Ok(())
    }

    /// Open another local workspace window. A remote window never has to be
    /// closed or converted to reach the standard local workspace set.
    fn open_local_window(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let options = WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(Bounds::centered(
                None,
                size(
                    px(prefs::DEFAULT_WINDOW_SIZE.0),
                    px(prefs::DEFAULT_WINDOW_SIZE.1),
                ),
                cx,
            ))),
            window_min_size: Some(size(
                px(prefs::MIN_WINDOW_SIZE.0),
                px(prefs::MIN_WINDOW_SIZE.1),
            )),
            ..TitleBar::window_options()
        };
        match gpui_kit::open_window(options, cx, |window, cx| {
            cx.new(|cx| DeckApp::new(window, cx))
        }) {
            Ok((handle, _)) => {
                let _ = handle.update(cx, |_, window, _| window.activate_window());
            }
            Err(error) => {
                log::warn!("1.0 window: opening a local window failed: {error}");
                window.push_notification(
                    Notification::error(tr_args(
                        "无法打开本地窗口：{error}",
                        &[("error", error.to_string())],
                    )),
                    cx,
                );
            }
        }
    }

    fn close_overlays(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.settings_open = false;
        self.reset_settings_keyboard_state();
        self.recording_shortcut = None;
        if self.palette_open {
            // The entity stays mounted only to paint its exit transition;
            // input stops here and `focus_active_tab` below moves focus away.
            self.palette_open = false;
        }
        self.reset_remote_palette_path();
        self.add_ws_open = false;
        self.add_ws_input = None;
        self.add_ws_recent = RecentStore::default();
        self.remote_picker = RemotePicker::default();
        self._add_ws_sub = None;
        self.prompt = None;
        self._prompt_sub = None;
        self.pending_workspace_group = None;
        self.dismiss_ssh(cx);
        // Only close a dialog when one of ours was open: `close_overlays` also
        // runs before every command, and must not dismiss a confirmation
        // dialog that has nothing to do with the shell's overlays.
        if self.shell_overlay.take().is_some_and(Overlay::uses_dialog) {
            window.close_dialog(cx);
        }
        self.focus_active_tab(window, cx);
        cx.notify();
    }

    fn add_workspace_from_input(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(input) = &self.add_ws_input else {
            return;
        };
        let raw = input.read(cx).value().trim().to_string();
        if raw.is_empty() {
            return;
        }
        if self.is_remote() {
            // Match 0.x/VS Code: resolve and check the typed directory before
            // adding it, so a typo cannot create a workspace that only fails
            // when its SFTP backend tries to connect.
            let home = self
                .remote
                .as_ref()
                .map(|remote| remote.home.clone())
                .unwrap_or_default();
            let expanded = expand_remote_tilde(&raw, &home);
            let Some(control) = self.remote.as_ref().map(|remote| remote.control.clone()) else {
                self.workspace_add_failed(tr("没有活动的 SSH 连接").to_string(), window, cx);
                return;
            };
            let (tx, rx) = async_channel::bounded(1);
            crate::runtime::runtime().spawn(async move {
                let result = cob_remote::canonical_remote_dir(&control, &expanded).await;
                let _ = tx.send(result).await;
            });
            cx.spawn_in(window, async move |this, cx| {
                let Ok(result) = rx.recv().await else {
                    return;
                };
                let _ = this.update_in(cx, |this, window, cx| match result {
                    Ok(canonical) => match this.workspaces.add_remote(canonical) {
                        Ok(workspace) => this.finish_add_workspace(workspace, window, cx),
                        Err(error) => {
                            this.workspace_add_failed(error.to_string(), window, cx);
                        }
                    },
                    Err(error) => this.workspace_add_failed(error.to_string(), window, cx),
                });
            })
            .detach();
            return;
        }
        let mut path = PathBuf::from(&raw);
        if path.is_relative() {
            path = std::env::current_dir().unwrap_or_default().join(path);
        }
        match self.workspaces.add_local(path) {
            Ok(workspace) => self.finish_add_workspace(workspace, window, cx),
            Err(error) => self.workspace_add_failed(error.to_string(), window, cx),
        }
    }

    fn finish_add_workspace(
        &mut self,
        workspace: cob_workspace::Workspace,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let id = workspace.id.clone();
        self.remember_recent_workspace(&workspace);
        // A workspace created from a group's row joins that group.
        if let Some(group) = self.pending_workspace_group.take() {
            self.workspaces.move_workspace_into_group(&id, &group);
        }
        self.save_workspaces();
        self.close_overlays(window, cx);
        self.activate_workspace(&id, window, cx);
    }

    fn workspace_add_failed(&mut self, error: String, window: &mut Window, cx: &mut Context<Self>) {
        self.pending_workspace_group = None;
        window.push_notification(
            Notification::error(tr_args("无法添加工作区：{error}", &[("error", error)])),
            cx,
        );
    }

    /// Open the workspace rooted at this terminal's live directory, or switch
    /// to it when it is already open. This is the same action as the 0.1 pane
    /// header button: a folder that is already active is a no-op.
    fn open_workspace_at_pane(
        &mut self,
        pane_id: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let cwd = self
            .current_space()
            .and_then(|space| space.panes.get(pane_id))
            .and_then(PaneItem::terminal)
            .and_then(|terminal| terminal.read(cx).working_dir());
        let Some(cwd) = cwd else {
            if self.is_remote() {
                window.push_notification(
                    Notification::error(tr(
                        "无法读取该 SSH 窗格的当前目录。请确认远程 shell 仍在运行后重试。",
                    )),
                    cx,
                );
            }
            return;
        };

        let remote_root = self
            .is_remote()
            .then(|| cwd.to_str().filter(|root| root.starts_with('/')))
            .flatten()
            .map(str::to_string);
        if self.is_remote() && remote_root.is_none() {
            window.push_notification(
                Notification::error(tr("该 SSH shell 没有报告绝对路径。")),
                cx,
            );
            return;
        }

        let existing = match remote_root.as_deref() {
            Some(root) => self
                .workspaces
                .find_remote(root)
                .map(|workspace| workspace.id.clone()),
            None => self
                .workspaces
                .find_local(&cwd)
                .map(|workspace| workspace.id.clone()),
        };
        match workspace_action(existing.clone(), self.workspaces.active_id()) {
            WorkspaceAction::Noop => {
                if let Some(workspace) = existing
                    .as_deref()
                    .and_then(|id| self.workspaces.get(id))
                    .cloned()
                {
                    self.remember_recent_workspace(&workspace);
                }
            }
            WorkspaceAction::Switch(id) => {
                if let Some(workspace) = self.workspaces.get(&id).cloned() {
                    self.remember_recent_workspace(&workspace);
                }
                self.activate_workspace(&id, window, cx);
            }
            WorkspaceAction::Create => {
                self.pending_workspace_group = None;
                let added = match remote_root {
                    Some(root) => self.workspaces.add_remote(root),
                    None => self.workspaces.add_local(cwd),
                };
                match added {
                    Ok(workspace) => {
                        self.remember_recent_workspace(&workspace);
                        let id = workspace.id.clone();
                        self.save_workspaces();
                        self.activate_workspace(&id, window, cx);
                    }
                    Err(error) => self.workspace_add_failed(error.to_string(), window, cx),
                }
            }
        }
    }

    fn run_command(&mut self, cmd: Cmd, window: &mut Window, cx: &mut Context<Self>) {
        // Close first: commands that open another overlay must not be closed
        // by the tail of this function.
        self.close_overlays(window, cx);
        match cmd {
            Cmd::NewTab => self.new_tab(window, cx),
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
            Cmd::ToggleSidebar => {
                self.sidebar_collapsed = !self.sidebar_collapsed;
                cx.notify();
            }
            Cmd::Settings => self.open_settings(window, cx),
            Cmd::AddWorkspace => self.open_add_workspace(window, cx),
            Cmd::NewLocalWindow => self.open_local_window(window, cx),
            Cmd::ConnectSsh => self.open_ssh_form(window, cx),
            Cmd::Refresh => {
                self.reload_files(window, cx);
                self.refresh_git(cx);
            }
        }
    }

    fn on_root_key_down(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if event.keystroke.key == "escape"
            && (self.settings_open
                || self.add_ws_open
                || self.ssh_form.is_some()
                || self.prompt.is_some())
        {
            self.close_overlays(window, cx);
            cx.stop_propagation();
        }
    }

    /// The application-level key interceptor runs before normal key routing.
    /// Keeping it as the only app-shortcut dispatcher means a rebound chord
    /// cannot leave its previous default active in GPUI's keymap.
    fn intercept_shortcut(
        &mut self,
        keystroke: &gpui_kit::Keystroke,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if self.settings_open {
            if let Some(action) = self.recording_shortcut.clone() {
                let key = keystroke.key.to_ascii_lowercase();
                if key == "escape" {
                    self.recording_shortcut = None;
                } else if matches!(key.as_str(), "backspace" | "delete")
                    && !keystroke.modifiers.control
                    && !keystroke.modifiers.alt
                    && !keystroke.modifiers.platform
                {
                    prefs::set_shortcut(cx, action, String::new());
                    self.recording_shortcut = None;
                } else if shortcut_can_record(keystroke) {
                    prefs::set_shortcut(cx, action, prefs::format_shortcut(keystroke));
                    self.recording_shortcut = None;
                }
                cx.notify();
                return true;
            }
            if let Some(page) = settings_page_shortcut(keystroke) {
                self.settings_page = page;
                self.settings_generation = self.settings_generation.wrapping_add(1);
                self.reset_settings_keyboard_state();
                self.schedule_settings_focus(window, cx);
                cx.notify();
                return true;
            }
            return self.settings_key_navigation(keystroke, window, cx);
        }

        let Some(action) = prefs::matching_app_shortcut(&cx.global::<Prefs>().shortcuts, keystroke)
        else {
            return false;
        };
        let action = action.to_string();
        if action == "save"
            && !focused_editor_input(window)
            && !self
                .current_space()
                .and_then(Space::active_pane)
                .is_some_and(PaneItem::is_file)
        {
            return false;
        }
        if action == "markdown_preview" && !focused_markdown_editor(window) {
            return false;
        }

        // The shortcut that opened an overlay may close it again. Every other
        // application shortcut yields to the focused dialog.
        if action == "palette" && self.palette_active() {
            self.close_overlays(window, cx);
            return true;
        }
        if action == "settings" && self.settings_open {
            self.close_overlays(window, cx);
            return true;
        }
        if self.any_overlay_open() || window.has_active_dialog(cx) {
            return false;
        }

        match action.as_str() {
            "palette" => self.open_palette(window, cx),
            "settings" => self.open_settings(window, cx),
            "zoom_in" => self.zoom_terminal(1.0, cx),
            "zoom_out" => self.zoom_terminal(-1.0, cx),
            "zoom_reset" => self.reset_terminal_zoom(cx),
            "toggle_line_timestamps" => {
                let pane_id = self
                    .current_space()
                    .and_then(Space::active_pane_id)
                    .map(str::to_string);
                if let Some(pane_id) = pane_id {
                    self.toggle_terminal_line_timestamps(&pane_id, cx);
                }
            }
            "save" => {
                self.save_active_editor(window, cx);
            }
            "markdown_preview" => {
                let Some(editor) = self
                    .current_space()
                    .and_then(Space::active_pane)
                    .and_then(PaneItem::editor)
                    .cloned()
                else {
                    return false;
                };
                editor.update(cx, |pane, cx| {
                    pane.toggle_markdown_preview(window, cx);
                });
            }
            _ => {
                let Some(command) = app_shortcut_command(&action) else {
                    return false;
                };
                self.run_command(command, window, cx);
            }
        }
        cx.notify();
        true
    }

    fn any_overlay_open(&self) -> bool {
        self.settings_open
            || self.palette_active()
            || self.add_ws_open
            || self.ssh_form.is_some()
            || self.prompt.is_some()
    }

    /// Create or drop the status-dot entities for the current workspace and
    /// tab sets. Runs from update contexts only, never from `Render`.
    fn reconcile_marks(&mut self, cx: &mut Context<Self>) {
        let spec = StatusMarkSpec {
            color: indicator_color(cx, StatusTone::Muted),
            outline: cx.theme().background,
            motion: StatusMotion::Steady,
            diameter: STATUS_MARK_DIAMETER,
        };
        let workspace_ids: HashSet<String> = self
            .workspaces
            .workspaces()
            .iter()
            .map(|workspace| workspace.id.clone())
            .collect();
        self.workspace_marks
            .retain(|id, _| workspace_ids.contains(id));
        for id in workspace_ids {
            self.workspace_marks
                .entry(id)
                .or_insert_with(|| cx.new(|cx| StatusMarkView::new(spec, false, cx)));
        }

        let tab_ids: HashSet<String> = self
            .spaces
            .values()
            .flat_map(|space| {
                space
                    .layout
                    .tabs
                    .iter()
                    .filter(|tab| {
                        tab.leaves().into_iter().any(|pane_id| {
                            space
                                .panes
                                .get(pane_id)
                                .is_some_and(|pane| pane.terminal().is_some())
                        })
                    })
                    .map(|tab| tab.id.clone())
            })
            .collect();
        self.tab_marks.retain(|id, _| tab_ids.contains(id));
        for id in tab_ids {
            self.tab_marks
                .entry(id)
                .or_insert_with(|| cx.new(|cx| StatusMarkView::new(spec, false, cx)));
        }

        let session_ids: HashSet<String> = self
            .spaces
            .values()
            .flat_map(|space| {
                space
                    .panes
                    .iter()
                    .filter(|(_, pane)| pane.terminal().is_some())
                    .map(|(id, _)| id.clone())
            })
            .collect();
        self.session_marks.retain(|id, _| session_ids.contains(id));
        for id in session_ids {
            self.session_marks
                .entry(id)
                .or_insert_with(|| cx.new(|cx| StatusMarkView::new(spec, false, cx)));
        }
    }

    /// The panes painted right now: the active tab's leaves, or only the
    /// zoomed pane when one fills the tab.
    fn visible_pane_ids(&self) -> HashSet<String> {
        let Some(tab) = self.current_space().and_then(Space::active_tab) else {
            return HashSet::new();
        };
        if let Some(zoomed) = tab.zoomed_pane() {
            return std::iter::once(zoomed.to_string()).collect();
        }
        tab.leaves().into_iter().map(str::to_string).collect()
    }

    fn pane_is_visible(&self, pane_id: &str) -> bool {
        self.visible_pane_ids().contains(pane_id)
    }

    /// Tell every session what is on screen. A hidden pane stops building
    /// frames; a visible one acknowledges its finished turn. Called whenever
    /// the active workspace, tab, zoom or pane set changes.
    fn sync_pane_visibility(&mut self, cx: &mut Context<Self>) {
        let active = self.active_ws.clone();
        let visible = self.visible_pane_ids();
        for (ws_id, space) in &self.spaces {
            for (pane_id, pane) in &space.panes {
                let Some(terminal) = pane.terminal() else {
                    continue;
                };
                let shown = ws_id == &active && visible.contains(pane_id);
                terminal.update(cx, |pane, cx| pane.set_visible(shown, cx));
                if shown {
                    terminal.read(cx).mark_seen();
                }
            }
        }
    }

    /// Hold PTY resizes for the duration of a layout drag.
    ///
    /// gpui-kit's `DockArea` owns its splitter drag lifecycle, so CobDeck
    /// reconciles the hold from GPUI's active-drag state at the top of every
    /// render, before terminal children can enqueue their new bounds. Holding
    /// during non-resizing drags is harmless: release flushes the unchanged
    /// size. Refreshes keep the actor's bounded hold timeout from expiring
    /// while a slow drag is still in progress.
    fn sync_pty_resize_hold(&mut self, held: bool, cx: &App) {
        if held {
            let refresh = !self.pty_resize_hold
                || self.pty_resize_hold_refreshed.elapsed() >= PTY_DRAG_HOLD_REFRESH;
            if !refresh {
                return;
            }
            self.pty_resize_hold = true;
            self.pty_resize_hold_refreshed = Instant::now();
        } else {
            if !self.pty_resize_hold {
                return;
            }
            self.pty_resize_hold = false;
        }

        for space in self.spaces.values() {
            for pane in space.panes.values().filter_map(PaneItem::terminal) {
                pane.read(cx).hold_pty(held);
            }
        }
    }

    fn status_motion_enabled(&self, cx: &App) -> bool {
        status_motion_permitted(cx.global::<Prefs>().status_motion) && !self.motion_degraded
    }

    fn indicator_for<'a>(&self, panes: impl Iterator<Item = &'a PaneItem>, cx: &App) -> Flags {
        let mut flags = Flags::default();
        for pane in panes {
            let Some(terminal) = pane.terminal() else {
                continue;
            };
            let status = terminal.read(cx).status();
            let has_agent = status.agent.is_some();
            flags.add(
                has_agent,
                status.status,
                status.finished_unread && !status.visible,
            );
        }
        flags
    }

    fn space_indicator(&self, space: &Space, cx: &App) -> Option<Indicator> {
        status::workspace_indicator(self.indicator_for(space.panes.values(), cx))
    }

    /// The indicator of one workspace on a background host. Its live panes
    /// live in the host's slot rather than the flat active-host `spaces`.
    fn background_workspace_indicator(
        &self,
        host_id: &str,
        workspace_id: &str,
        cx: &App,
    ) -> Option<Indicator> {
        let space = self.hosts.get(host_id)?.state.spaces.get(workspace_id)?;
        self.space_indicator(space, cx)
    }

    fn tab_indicator_for(&self, space: &Space, tab: &TabLayout, cx: &App) -> Option<Indicator> {
        status::tab_indicator(
            self.indicator_for(
                tab.leaves()
                    .into_iter()
                    .filter_map(|pane_id| space.panes.get(pane_id)),
                cx,
            ),
        )
    }

    /// Update a mark's spec and render the entity. An unchanged spec costs no
    /// repaint; a pulse then repaints only the dot.
    /// The mark entity plus the spec this frame paints. `set` is applied here
    /// so a suffix closure — which must be an `Fn` and cannot move a captured
    /// element out — can rebuild its element on every call.
    fn mark_parts(
        &self,
        marks: &HashMap<String, Entity<StatusMarkView>>,
        key: &str,
        indicator: Indicator,
        cx: &mut Context<Self>,
    ) -> Option<(Entity<StatusMarkView>, StatusMarkSpec, bool)> {
        let mark = marks.get(key)?.clone();
        let animate = self.status_motion_enabled(cx);
        let motion = if !animate {
            StatusMotion::Steady
        } else if indicator.motion == StatusMotion::WORKING {
            StatusMotion::working(software_renderer())
        } else {
            indicator.motion
        };
        let spec = StatusMarkSpec {
            color: indicator_color(cx, indicator.tone),
            outline: cx.theme().background,
            motion,
            diameter: STATUS_MARK_DIAMETER,
        };
        mark.update(cx, |view, cx| view.set(spec, animate, cx));
        Some((mark, spec, animate))
    }

    fn mark_element(
        &self,
        marks: &HashMap<String, Entity<StatusMarkView>>,
        key: &str,
        indicator: Indicator,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let (mark, _, _) = self.mark_parts(marks, key, indicator, cx)?;
        Some(div().flex_shrink_0().child(mark).into_any_element())
    }

    fn toggle_tool_dock(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let was_visible = self.tool_visible;
        self.tool_visible = !self.tool_visible;
        if !self.tool_visible {
            self.cancel_search();
            self.stop_files_watcher();
        } else if !was_visible {
            self.restart_files_watcher(window, cx);
            self.reload_files(window, cx);
            self.refresh_git_async(cx);
        }
        self.persist_layouts(cx);
        cx.notify();
    }

    fn set_tool_tab(&mut self, kind: ToolKind, cx: &mut Context<Self>) {
        if self.tool_tab == kind {
            return;
        }
        if self.tool_tab == ToolKind::Search {
            self.cancel_search();
        }
        self.tool_tab = kind;
        self.refresh_tool_panels(cx);
        cx.notify();
    }
}

/// Point a remote image's `abs_path` at a content-addressed local temp file so
/// `img()` can load it. A failed read or cache write leaves the binary hint
/// rather than a blank preview. Used by both a fresh open and tab restore: the
/// cache file can be pruned between runs, so restore must re-create it.
async fn cache_remote_image(backend: &Backend, path: &str, content: &mut cob_fs::FileContent) {
    if !content.image || !backend.is_remote() {
        return;
    }
    match backend.read_remote_image(path).resolve().await {
        Ok(image) => {
            match crate::image_cache::write_remote(&content.path, &image.etag, &image.bytes) {
                Ok(cached) => content.abs_path = cached,
                Err(error) => {
                    log::warn!("1.0 remote image {} cache failed: {error}", content.path);
                    content.image = false;
                    content.binary = true;
                }
            }
        }
        Err(error) => {
            log::warn!("1.0 remote image {} read failed: {error}", content.path);
            content.image = false;
            content.binary = true;
        }
    }
}

const STATUS_MARK_DIAMETER: f32 = 8.0;
/// Match 0.1's semantic status colours: the active theme supplies yellow for
/// work, red for attention, green for finished-unread, and grey for quiet.
fn indicator_color(cx: &App, tone: StatusTone) -> Hsla {
    let theme = cx.theme();
    match tone {
        StatusTone::Muted => theme.muted_foreground,
        StatusTone::Success => theme.success,
        StatusTone::Warning => theme.warning,
        StatusTone::Danger => theme.danger,
    }
}

fn should_defer_remote_terminal(remote_connected: bool, record: &PaneRecord) -> bool {
    remote_connected && record.kind == PersistedPaneKind::Terminal
}

/// The placeholder title prefers the saved `PaneRecord::title`; only an empty
/// saved title falls back to the caller's label.
fn deferred_remote_title(
    record: &PaneRecord,
    fallback: impl FnOnce() -> SharedString,
) -> SharedString {
    if record.title.is_empty() {
        fallback()
    } else {
        SharedString::from(record.title.clone())
    }
}

fn take_deferred_remote_terminal(
    deferred: &mut HashMap<String, PaneRecord>,
    layout: &Layout,
    pane_id: &str,
) -> Option<PaneRecord> {
    if !layout
        .tabs
        .iter()
        .any(|tab| tab.leaves().contains(&pane_id))
    {
        deferred.remove(pane_id);
        return None;
    }
    deferred.remove(pane_id)
}

#[cfg(test)]
mod deferred_restore_tests {
    use super::{
        DeckApp, HashMap, HostConnection, HostIdentity, HostSlot, HostState, Layout, PaneItem,
        PaneRecord, PersistedPaneKind, RemoteWindow, SshAuthChoice, TabLayout,
        deferred_remote_title, should_defer_remote_terminal, take_deferred_remote_terminal,
    };
    use crate::layout_store::{LayoutStore, WorkspaceLayout};
    use crate::prefs::{self, Prefs};
    use crate::search_model::SearchMode;
    use cob_ssh::test_support::TestSshServer;
    use cob_ssh::{SshControl, SshSession};
    use cob_workspace::WorkspaceSet;
    use gpui_kit::{AppContext as _, Entity, TestAppContext};
    use std::cell::RefCell;
    use std::collections::BTreeMap;
    use std::rc::Rc;
    use std::sync::atomic::Ordering;
    use std::time::{Duration, Instant};

    #[test]
    fn remote_restore_defers_all_terminals_and_activates_only_the_requested_pane() {
        let mut layout = Layout::new();
        let mut deferred = HashMap::new();
        for index in 0..100 {
            let pane_id = format!("p{index}");
            layout.add_tab(TabLayout::new(
                format!("t{index}"),
                format!("Terminal {index}"),
                pane_id.clone(),
            ));
            let record = PaneRecord::terminal(format!("Pane {index}"), format!("/srv/{index}"));
            assert!(should_defer_remote_terminal(true, &record));
            assert_eq!(record.kind, PersistedPaneKind::Terminal);
            deferred.insert(pane_id, record);
        }
        assert_eq!(
            deferred.len(),
            100,
            "restoring a 100-terminal layout must not create live panes"
        );

        let activated = take_deferred_remote_terminal(&mut deferred, &layout, "p42")
            .expect("the activated pane");
        assert_eq!(activated.title, "Pane 42");
        assert_eq!(deferred.len(), 99);
        assert!(!deferred.contains_key("p42"));
        assert!(deferred.contains_key("p41"));
        assert!(deferred.contains_key("p43"));
        assert!(take_deferred_remote_terminal(&mut deferred, &layout, "missing").is_none());

        assert!(!should_defer_remote_terminal(
            true,
            &PaneRecord::editor("main.rs", "/srv/main.rs")
        ));
        assert!(!should_defer_remote_terminal(
            false,
            &PaneRecord::terminal("local", "/tmp")
        ));
    }

    #[test]
    fn pending_remote_file_panes_keep_their_record_and_icon() {
        use super::{IconName, PendingRemotePane};

        let editor = PaneRecord::editor("main.rs", "src/main.rs");
        let pending = PendingRemotePane::Editor(editor.clone());
        assert_eq!(pending.record(), &editor);
        assert_eq!(pending.icon(), IconName::FileText);

        let diff = PaneRecord::diff("main.rs", "src/main.rs", true, None);
        let pending = PendingRemotePane::Diff(diff.clone());
        assert_eq!(pending.record(), &diff);
        assert_eq!(pending.icon(), IconName::GitBranch);

        let comparison = PaneRecord::comparison("a ↔ b", "a", "b");
        let pending = PendingRemotePane::Comparison(comparison.clone());
        assert_eq!(pending.record(), &comparison);
        assert_eq!(pending.icon(), IconName::GitBranch);
    }

    #[test]
    fn deferred_placeholder_prefers_the_saved_title() {
        let saved = PaneRecord::terminal("Build shell", "/srv/app");
        assert_eq!(
            deferred_remote_title(&saved, || "Terminal 1".into()),
            "Build shell"
        );
        let untitled = PaneRecord::terminal("", "/srv/app");
        assert_eq!(
            deferred_remote_title(&untitled, || "Terminal 1".into()),
            "Terminal 1"
        );
    }

    fn init_gpui(cx: &mut TestAppContext) {
        cx.update(|cx| {
            gpui_kit::init(cx);
            prefs::install(cx);
            // Never write test logins into the shared state directory.
            let mut prefs = cx.global::<Prefs>().clone();
            prefs.remember_ssh_sessions = false;
            cx.set_global(prefs);
        });
        // The SSH session and test server run on CobDeck's Tokio runtime, so
        // their wakeups are real cross-thread I/O, not deterministic test ticks.
        cx.executor().allow_parking();
    }

    fn remote_fixture(server: &TestSshServer, count: usize) -> (WorkspaceSet, LayoutStore, String) {
        let local = tempfile::tempdir().expect("local fallback root");
        let mut workspaces =
            WorkspaceSet::new_default(local.path().to_path_buf()).expect("workspace set");
        let remote = workspaces
            .add_remote("/srv/work")
            .expect("remote workspace");
        let mut layout = Layout::new();
        let mut records = BTreeMap::new();
        for index in 0..count {
            let tab_id = format!("t{index}");
            let pane_id = format!("p{index}");
            layout.add_tab(TabLayout::new(
                tab_id,
                format!("Terminal {index}"),
                pane_id.clone(),
            ));
            records.insert(
                pane_id,
                PaneRecord::terminal(format!("Pane {index}"), format!("/srv/work/{index}")),
            );
        }
        let _ = server;
        let mut store = LayoutStore::default();
        store.workspaces.insert(
            remote.id.clone(),
            WorkspaceLayout {
                layout,
                panes: records,
            },
        );
        (workspaces, store, remote.id)
    }

    fn start_server_and_session() -> (TestSshServer, SshSession) {
        crate::runtime::runtime().block_on(async {
            let server = TestSshServer::start().await.expect("test SSH server");
            let session = server.connect().await.expect("initial shell");
            (server, session)
        })
    }

    fn restart_server(server: TestSshServer) -> TestSshServer {
        crate::runtime::runtime().block_on(async {
            let listener = server
                .stop_and_take_listener()
                .await
                .expect("listener returned");
            TestSshServer::start_on(listener)
                .await
                .expect("restarted test server")
        })
    }

    fn remote_window(server: &TestSshServer, session: &SshSession) -> RemoteWindow {
        RemoteWindow {
            user: server.config.user.clone(),
            host: server.config.host.clone(),
            port: server.config.port,
            home: "/srv/work".to_string(),
            config: server.config.clone(),
            control: session.control.clone(),
        }
    }

    fn open_remote_app<'a>(
        cx: &'a mut TestAppContext,
        server: &TestSshServer,
        initial: SshSession,
        count: usize,
    ) -> (Entity<DeckApp>, String, &'a mut gpui_kit::VisualTestContext) {
        let (workspaces, layouts, workspace_id) = remote_fixture(server, count);
        let state_dir = tempfile::tempdir().expect("temp app state");
        let workspaces_path = state_dir.path().join("workspaces.json");
        let layouts_path = state_dir.path().join("layouts.json");
        let last_session_path = state_dir.path().join("last-session.json");
        let remote = remote_window(server, &initial);
        let mut state_dir = Some(state_dir);
        let app_slot = Rc::new(RefCell::new(None));
        let slot = app_slot.clone();
        let (_, cx) = cx.add_window_view(move |window, cx| {
            let app = cx.new(|cx| {
                let mut app = DeckApp::assemble(
                    window,
                    cx,
                    workspaces,
                    layouts,
                    workspaces_path,
                    layouts_path,
                    Some(remote),
                );
                app.last_session_path = last_session_path;
                app.test_state_dir = state_dir.take();
                app.pending_session = Some(initial);
                app.reconcile_marks(cx);
                app.init_tool_dock(window, cx);
                let active = app.active_ws.clone();
                app.activate_workspace(&active, window, cx);
                app
            });
            *slot.borrow_mut() = Some(app.clone());
            gpui_kit::base::Root::new(app, window, cx)
        });
        let app = app_slot.borrow_mut().take().expect("DeckApp entity");
        (app, workspace_id, cx)
    }

    fn wait_until_down(control: &SshControl) {
        let deadline = Instant::now() + Duration::from_secs(10);
        while crate::runtime::runtime().block_on(control.connection_state())
            != cob_ssh::ConnectionState::Down
            && Instant::now() < deadline
        {
            std::thread::sleep(Duration::from_millis(25));
        }
        assert_eq!(
            crate::runtime::runtime().block_on(control.connection_state()),
            cob_ssh::ConnectionState::Down
        );
    }

    fn wait_for_app(
        cx: &mut gpui_kit::VisualTestContext,
        app: &Entity<DeckApp>,
        mut ready: impl FnMut(&DeckApp) -> bool,
    ) -> bool {
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            cx.run_until_parked();
            let done = cx.update(|_, cx| app.update(cx, |app, _| ready(app)));
            if done {
                return true;
            }
            if Instant::now() >= deadline {
                return false;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    fn wait_for_shells(
        server: &TestSshServer,
        expected: usize,
        cx: &mut gpui_kit::VisualTestContext,
    ) {
        let deadline = Instant::now() + Duration::from_secs(10);
        while server.shell_requests.load(Ordering::SeqCst) < expected && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(20));
            cx.run_until_parked();
        }
        cx.run_until_parked();
    }

    /// Wait for the SSH server to receive `expected` shell requests without
    /// parking the GPUI executor. `open_shell` returns after sending the shell
    /// request rather than waiting for the server's reply, so leaving the
    /// foreground result undriven keeps the pane in its connecting placeholder
    /// while a test arranges focus.
    fn wait_for_shell_requests(server: &TestSshServer, expected: usize) {
        let deadline = Instant::now() + Duration::from_secs(10);
        while server.shell_requests.load(Ordering::SeqCst) < expected && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    fn stress_count(name: &str, default: usize) -> usize {
        std::env::var(name)
            .ok()
            .and_then(|value| value.parse().ok())
            .filter(|value| *value > 0)
            .unwrap_or(default)
    }

    fn wait_for_remote_panes_settled(
        cx: &mut gpui_kit::VisualTestContext,
        app: &Entity<DeckApp>,
        workspace_id: &str,
        expected: usize,
        timeout: Duration,
    ) -> (usize, usize, usize) {
        let deadline = Instant::now() + timeout;
        loop {
            cx.run_until_parked();
            let (panes, connected, failed) = cx.update(|_, cx| {
                let app = app.read(cx);
                let space = &app.spaces[workspace_id];
                let panes = space.panes.len();
                let (connected, failed) = space
                    .panes
                    .values()
                    .filter_map(super::PaneItem::terminal)
                    .map(|pane| pane.read(cx))
                    .fold((0, 0), |(connected, failed), pane| {
                        if pane.is_connected() {
                            (connected + 1, failed)
                        } else if pane.is_connecting() {
                            (connected, failed)
                        } else if pane.connect_error_message().is_some() {
                            (connected, failed + 1)
                        } else {
                            (connected, failed)
                        }
                    });
                (panes, connected, failed)
            });
            if panes == expected && connected + failed == expected {
                return (panes, connected, failed);
            }
            if Instant::now() >= deadline {
                return (panes, connected, failed);
            }
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    fn workspace_tab_ids(
        app: &Entity<DeckApp>,
        cx: &gpui_kit::App,
        workspace_id: &str,
    ) -> Vec<String> {
        app.read(cx).spaces[workspace_id]
            .layout
            .tabs
            .iter()
            .map(|tab| tab.id.clone())
            .collect()
    }

    #[gpui_kit::test]
    fn ssh_pane_creation_stops_at_transport_limit_cleanly(cx: &mut TestAppContext) {
        init_gpui(cx);
        let mut server = crate::runtime::runtime()
            .block_on(TestSshServer::start())
            .expect("test SSH server");
        server.config.max_transports = 4;
        let initial = crate::runtime::runtime()
            .block_on(server.connect())
            .expect("initial shell");
        let control = initial.control.clone();
        let (app, workspace_id, cx) = open_remote_app(cx, &server, initial, 0);
        const PANES: usize = 6;

        cx.update(|window, cx| {
            app.update(cx, |app, cx| {
                for _ in 1..PANES {
                    app.split_active(super::SplitDirection::Row, false, window, cx);
                }
            });
        });

        let (panes, connected, failed) =
            wait_for_remote_panes_settled(cx, &app, &workspace_id, PANES, Duration::from_secs(20));
        assert_eq!(panes, PANES);
        assert_eq!(connected, 4, "one shell per transport fills max_transports");
        assert_eq!(
            failed,
            PANES - 4,
            "extra panes must fail instead of hanging"
        );
        cx.update(|_, cx| {
            let space = &app.read(cx).spaces[&workspace_id];
            for pane in space.panes.values().filter_map(super::PaneItem::terminal) {
                let pane = pane.read(cx);
                if let Some(error) = pane.connect_error_message() {
                    assert!(
                        error.contains("transport limit reached"),
                        "unexpected limit error: {error}"
                    );
                }
            }
        });

        let tab_ids = cx.update(|_, cx| workspace_tab_ids(&app, cx, &workspace_id));
        cx.update(|window, cx| {
            app.update(cx, |app, cx| {
                app.close_tabs_now(&tab_ids, window, cx);
            });
        });
        cx.run_until_parked();
        cx.update(|_, cx| {
            let app = app.read(cx);
            assert!(app.spaces[&workspace_id].panes.is_empty());
            assert!(app.pane_docks.is_empty());
        });
        crate::runtime::runtime().block_on(control.shutdown());
        server.disconnect_all();
    }

    #[gpui_kit::test]
    #[ignore = "opt-in stress test: opens many SSH shells against the in-process server; set COBDECK_STRESS_SSH_PANES"]
    fn ssh_pane_creation_stress(cx: &mut TestAppContext) {
        init_gpui(cx);
        let count = stress_count("COBDECK_STRESS_SSH_PANES", 16);
        let (mut server, initial) = crate::runtime::runtime().block_on(async {
            let mut server = TestSshServer::start().await.expect("test SSH server");
            // Short idle window so the test can observe excess pooled
            // transports being reaped once every pane shell is closed.
            server.config.idle_transport_timeout = Duration::from_millis(400);
            let session = server.connect().await.expect("initial shell");
            (server, session)
        });
        let control = initial.control.clone();
        let (app, workspace_id, cx) = open_remote_app(cx, &server, initial, 0);
        let created = Instant::now();
        cx.update(|window, cx| {
            app.update(cx, |app, cx| {
                for _ in 1..count {
                    app.split_active(super::SplitDirection::Row, false, window, cx);
                }
            });
        });
        let creation = created.elapsed();
        let (panes, connected, failed) = wait_for_remote_panes_settled(
            cx,
            &app,
            &workspace_id,
            count,
            Duration::from_secs(30 + count as u64 * 2),
        );
        assert_eq!(panes, count);
        assert_eq!(
            connected, count,
            "every SSH pane must connect ({failed} failed)"
        );
        assert_eq!(
            server.shell_requests.load(Ordering::SeqCst),
            count,
            "one shell channel per pane"
        );
        println!(
            "ssh pane stress: {count} panes created in {creation:?} ({:.1} ms/pane), \
             connected in {:?} ({:.1} ms/pane)",
            creation.as_secs_f64() * 1000.0 / count as f64,
            created.elapsed(),
            created.elapsed().as_secs_f64() * 1000.0 / count as f64
        );

        let tab_ids = cx.update(|_, cx| workspace_tab_ids(&app, cx, &workspace_id));
        cx.update(|window, cx| {
            app.update(cx, |app, cx| {
                app.close_tabs_now(&tab_ids, window, cx);
            });
        });
        cx.run_until_parked();
        cx.update(|_, cx| {
            let app = app.read(cx);
            assert!(app.spaces[&workspace_id].panes.is_empty());
            assert!(app.pane_docks.is_empty());
        });

        // Closing panes must close their shell channels on the server before
        // the connection pool itself is shut down. The in-process server
        // refuses SFTP, so the workspace's failed SFTP request must also
        // close its channel instead of leaving it open on the shared
        // transport; no session channel should remain at all.
        let cleanup_started = Instant::now();
        let deadline = Instant::now() + Duration::from_secs(10);
        while (server.active_shell_channels.load(Ordering::SeqCst) != 0
            || server.active_channels.load(Ordering::SeqCst) != 0)
            && Instant::now() < deadline
        {
            cx.run_until_parked();
            std::thread::sleep(Duration::from_millis(20));
        }
        println!(
            "ssh pane cleanup before shutdown: active_shell_channels={}, active_channels={}, active_connections={}",
            server.active_shell_channels.load(Ordering::SeqCst),
            server.active_channels.load(Ordering::SeqCst),
            server.active_connections.load(Ordering::SeqCst),
        );
        assert_eq!(
            server.active_shell_channels.load(Ordering::SeqCst),
            0,
            "closing SSH panes must close every shell channel"
        );
        assert_eq!(
            server.active_channels.load(Ordering::SeqCst),
            0,
            "no session channel may stay open after the panes close"
        );
        let shells_closed = cleanup_started.elapsed();

        // The pool keeps one idle transport for later shells and reaps the
        // rest once they stay channel-free past the idle window.
        let reap_started = Instant::now();
        let deadline = Instant::now() + Duration::from_secs(10);
        while server.active_connections.load(Ordering::SeqCst) > 1 && Instant::now() < deadline {
            cx.run_until_parked();
            std::thread::sleep(Duration::from_millis(20));
        }
        assert_eq!(
            server.active_connections.load(Ordering::SeqCst),
            1,
            "idle shell transports must be reaped back to one pooled connection"
        );
        assert!(
            control.is_connected_now(),
            "the pool must stay connected for later panes"
        );
        let transports_reaped = reap_started.elapsed();
        println!(
            "ssh pane cleanup: 0 shell channels in {shells_closed:?}, \
             1 pooled transport in {transports_reaped:?}"
        );

        let shutdown_started = Instant::now();
        crate::runtime::runtime().block_on(control.shutdown());
        let deadline = Instant::now() + Duration::from_secs(5);
        while (server.active_connections.load(Ordering::SeqCst) != 0
            || server.active_channels.load(Ordering::SeqCst) != 0)
            && Instant::now() < deadline
        {
            cx.run_until_parked();
            std::thread::sleep(Duration::from_millis(20));
        }
        assert_eq!(
            server.active_connections.load(Ordering::SeqCst),
            0,
            "closing panes and shutting the pool must close every SSH transport"
        );
        assert_eq!(
            server.active_channels.load(Ordering::SeqCst),
            0,
            "shutting the pool must leave no open SSH channel behind"
        );
        println!(
            "ssh pane cleanup: pool shutdown in {:?}",
            shutdown_started.elapsed()
        );
        server.disconnect_all();
    }

    fn click_deferred_pane(
        app: &Entity<DeckApp>,
        cx: &mut gpui_kit::VisualTestContext,
        tab_id: &str,
        pane_id: &str,
    ) {
        cx.update(|window, cx| {
            app.update(cx, |app, cx| {
                app.dock_pane_activate(tab_id, pane_id, window, cx);
            });
        });
    }

    fn arm_active_search(app: &mut DeckApp, query: &str) -> cob_fs::Cancellation {
        let token = cob_fs::Cancellation::new();
        let ws_id = app.active_ws.clone();
        let space = app.spaces.get_mut(&ws_id).expect("active workspace space");
        space.search.begin(SearchMode::Content, query.to_string());
        app.search_cancel = Some(token.clone());
        app.search_generation = app.search_generation.wrapping_add(1);
        token
    }

    #[gpui_kit::test]
    fn switching_hosts_cancels_the_running_search_before_stashing_space(cx: &mut TestAppContext) {
        init_gpui(cx);
        let (mut server, initial) = start_server_and_session();
        let (app, _workspace, cx) = open_remote_app(cx, &server, initial, 1);
        let target_identity = HostIdentity::new("other", "127.0.0.1", 2222);
        let target_id = target_identity.id();

        cx.update(|window, cx| {
            app.update(cx, |app, cx| {
                let token = arm_active_search(app, "needle");
                let state_dir = app
                    .test_state_dir
                    .as_ref()
                    .expect("test state directory")
                    .path();
                let target_state = HostState {
                    remote: None,
                    workspaces: WorkspaceSet::default(),
                    active_ws: String::new(),
                    spaces: HashMap::new(),
                    layouts: LayoutStore::default(),
                    workspaces_path: state_dir.join("other-workspaces.json"),
                    layouts_path: state_dir.join("other-layouts.json"),
                    workspaces_baseline: WorkspaceSet::default(),
                    hidden_workspaces: Default::default(),
                    session_manual_order: Vec::new(),
                    removed_layouts: Vec::new(),
                    pending_session: None,
                    server_sessions: crate::server_session::ServerSessionRegistry::new(),
                };
                app.hosts.insert(
                    target_id.clone(),
                    HostSlot {
                        identity: target_identity.clone(),
                        connection: HostConnection::Disconnected,
                        error: None,
                        ever_connected: false,
                        state: target_state,
                    },
                );
                app.host_order.push(target_id.clone());

                app.switch_host(&target_id, window, cx);

                assert!(token.is_cancelled());
                assert!(app.search_cancel.is_none());
                let stashed = app
                    .hosts
                    .values()
                    .flat_map(|slot| slot.state.spaces.values())
                    .find(|space| space.search.query == "needle")
                    .expect("previous host keeps its workspace");
                assert!(!stashed.search.searching);
                assert!(!stashed.search.searched);
            });
        });
        server.disconnect_all();
    }

    #[gpui_kit::test]
    fn detaching_a_workspace_for_pop_out_cancels_its_search(cx: &mut TestAppContext) {
        init_gpui(cx);
        let (mut server, initial) = start_server_and_session();
        let (app, workspace_id, cx) = open_remote_app(cx, &server, initial, 1);

        cx.update(|_window, cx| {
            app.update(cx, |app, _| {
                let token = arm_active_search(app, "needle");
                let space = app
                    .detach_space_for_handover(&workspace_id)
                    .expect("active space detached");

                assert!(token.is_cancelled());
                assert!(app.search_cancel.is_none());
                assert_eq!(space.search.query, "needle");
                assert!(!space.search.searching);
                assert!(!space.search.searched);
            });
        });
        server.disconnect_all();
    }

    #[gpui_kit::test]
    fn remote_restore_creates_a_shell_only_for_an_activated_pane(cx: &mut TestAppContext) {
        init_gpui(cx);
        let (mut server, initial) = start_server_and_session();
        let (app, _workspace, cx) = open_remote_app(cx, &server, initial, 100);

        assert_eq!(
            server.shell_requests.load(Ordering::SeqCst),
            1,
            "connecting opens the initial shell"
        );
        cx.update(|window, cx| {
            app.update(cx, |app, cx| {
                let space = app.current_space().expect("active remote workspace");
                assert_eq!(space.deferred_remote_terminals.len(), 100);
                assert!(
                    space.panes.is_empty(),
                    "restoring a remote layout must not create shells"
                );
                app.dock_pane_activate("t42", "p42", window, cx);
                let space = app.current_space().expect("active remote workspace");
                assert_eq!(space.deferred_remote_terminals.len(), 99);
                assert_eq!(space.panes.len(), 1);
                assert!(!space.deferred_remote_terminals.contains_key("p42"));
                assert!(space.deferred_remote_terminals.contains_key("p43"));
            });
        });
        assert_eq!(
            server.shell_requests.load(Ordering::SeqCst),
            1,
            "the first activated pane consumes the initial connection shell"
        );

        click_deferred_pane(&app, cx, "t43", "p43");
        wait_for_shells(&server, 2, cx);
        assert_eq!(
            server.shell_requests.load(Ordering::SeqCst),
            2,
            "activating one more deferred pane must open exactly one shell"
        );
        cx.update(|_window, cx| {
            app.update(cx, |app, cx| {
                let space = app.current_space().expect("active remote workspace");
                assert_eq!(space.panes.len(), 2);
                assert_eq!(space.deferred_remote_terminals.len(), 98);
                app.kill_all_sessions(cx);
            });
        });
        server.disconnect_all();
    }

    fn wait_for_terminal_connected(
        app: &Entity<DeckApp>,
        cx: &mut gpui_kit::VisualTestContext,
        pane_id: &str,
    ) -> bool {
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            cx.run_until_parked();
            let ready = cx.update(|_window, cx| {
                app.update(cx, |app, cx| {
                    app.current_space()
                        .and_then(|space| space.panes.get(pane_id))
                        .and_then(PaneItem::terminal)
                        .is_some_and(|pane| pane.read(cx).is_connected())
                })
            });
            if ready || Instant::now() >= deadline {
                return ready;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    #[gpui_kit::test]
    fn connecting_a_deferred_pane_focuses_the_terminal_view(cx: &mut TestAppContext) {
        init_gpui(cx);
        let (mut server, initial) = start_server_and_session();
        let (app, _workspace, cx) = open_remote_app(cx, &server, initial, 2);

        // The first pane reuses the initial connection shell, so its view is
        // installed immediately.
        click_deferred_pane(&app, cx, "t0", "p0");
        cx.run_until_parked();
        let focus_p0 = cx.update(|window, cx| {
            app.update(cx, |app, cx| {
                let pane = app
                    .current_space()
                    .and_then(|space| space.panes.get("p0"))
                    .and_then(PaneItem::terminal)
                    .expect("p0 terminal");
                let pane = pane.read(cx);
                assert!(pane.is_connected());
                let expected = pane.focus_handle(cx);
                assert_eq!(window.focused(cx), Some(expected.clone()));
                expected
            })
        });

        // The second pane waits for a new SSH shell. Once it opens, keyboard
        // focus must move from the connecting placeholder to the terminal view.
        click_deferred_pane(&app, cx, "t1", "p1");
        wait_for_shells(&server, 2, cx);
        assert!(
            wait_for_terminal_connected(&app, cx, "p1"),
            "the second deferred pane did not connect"
        );
        cx.run_until_parked();
        cx.update(|window, cx| {
            app.update(cx, |app, cx| {
                let focus_p1 = {
                    let pane = app
                        .current_space()
                        .and_then(|space| space.panes.get("p1"))
                        .and_then(PaneItem::terminal)
                        .expect("p1 terminal");
                    pane.read(cx).focus_handle(cx)
                };
                assert_ne!(focus_p1, focus_p0);
                assert_eq!(
                    window.focused(cx),
                    Some(focus_p1),
                    "focus must land in the newly connected terminal view"
                );
                app.kill_all_sessions(cx);
            });
        });
        server.disconnect_all();
    }

    #[gpui_kit::test]
    fn a_finished_connection_does_not_steal_focus_from_another_control(cx: &mut TestAppContext) {
        init_gpui(cx);
        let (mut server, initial) = start_server_and_session();
        let (app, _workspace, cx) = open_remote_app(cx, &server, initial, 2);

        click_deferred_pane(&app, cx, "t0", "p0");
        cx.run_until_parked();
        server.hang_shells.store(true, Ordering::SeqCst);
        click_deferred_pane(&app, cx, "t1", "p1");
        wait_for_shell_requests(&server, 2);
        assert_eq!(server.shell_requests.load(Ordering::SeqCst), 2);

        let placeholder = cx.update(|window, cx| {
            app.update(cx, |app, cx| {
                let pane = app
                    .current_space()
                    .and_then(|space| space.panes.get("p1"))
                    .and_then(PaneItem::terminal)
                    .expect("p1 terminal");
                assert!(!pane.read(cx).is_connected());
                let placeholder = pane.read(cx).focus_handle(cx);
                assert_eq!(window.focused(cx), Some(placeholder.clone()));
                placeholder
            })
        });
        let other = cx.update(|window, cx| {
            app.update(cx, |app, cx| {
                let other = app.root_focus.clone();
                window.focus(&other, cx);
                other
            })
        });

        server.hang_shells.store(false, Ordering::SeqCst);
        assert!(
            wait_for_terminal_connected(&app, cx, "p1"),
            "the second deferred pane did not connect"
        );
        cx.run_until_parked();
        cx.update(|window, cx| {
            app.update(cx, |app, cx| {
                let view_focus = {
                    let pane = app
                        .current_space()
                        .and_then(|space| space.panes.get("p1"))
                        .and_then(PaneItem::terminal)
                        .expect("p1 terminal");
                    pane.read(cx).focus_handle(cx)
                };
                assert_ne!(view_focus, placeholder);
                assert_ne!(view_focus, other);
                assert_eq!(
                    window.focused(cx),
                    Some(other.clone()),
                    "a finished connection must not steal focus from the control the user chose"
                );
                app.kill_all_sessions(cx);
            });
        });
        server.disconnect_all();
    }

    #[gpui_kit::test]
    fn an_open_overlay_keeps_focus_when_a_connection_finishes(cx: &mut TestAppContext) {
        init_gpui(cx);
        let (mut server, initial) = start_server_and_session();
        let (app, _workspace, cx) = open_remote_app(cx, &server, initial, 2);

        click_deferred_pane(&app, cx, "t0", "p0");
        cx.run_until_parked();
        server.hang_shells.store(true, Ordering::SeqCst);
        click_deferred_pane(&app, cx, "t1", "p1");
        wait_for_shell_requests(&server, 2);
        assert_eq!(server.shell_requests.load(Ordering::SeqCst), 2);

        let placeholder = cx.update(|window, cx| {
            app.update(cx, |app, cx| {
                let placeholder = {
                    let pane = app
                        .current_space()
                        .and_then(|space| space.panes.get("p1"))
                        .and_then(PaneItem::terminal)
                        .expect("p1 terminal");
                    assert!(!pane.read(cx).is_connected());
                    pane.read(cx).focus_handle(cx)
                };
                assert_eq!(window.focused(cx), Some(placeholder.clone()));
                app.settings_open = true;
                placeholder
            })
        });

        server.hang_shells.store(false, Ordering::SeqCst);
        assert!(
            wait_for_terminal_connected(&app, cx, "p1"),
            "the second deferred pane did not connect"
        );
        cx.run_until_parked();
        cx.update(|window, cx| {
            app.update(cx, |app, cx| {
                let view_focus = {
                    let pane = app
                        .current_space()
                        .and_then(|space| space.panes.get("p1"))
                        .and_then(PaneItem::terminal)
                        .expect("p1 terminal");
                    pane.read(cx).focus_handle(cx)
                };
                assert_ne!(view_focus, placeholder);
                assert_eq!(
                    window.focused(cx),
                    Some(placeholder),
                    "an open overlay must keep focus out of the connecting terminal"
                );
                app.settings_open = false;
                app.kill_all_sessions(cx);
            });
        });
        server.disconnect_all();
    }

    #[gpui_kit::test]
    fn retrying_an_error_placeholder_focuses_the_terminal_when_connected(cx: &mut TestAppContext) {
        init_gpui(cx);
        let (mut server, initial) = start_server_and_session();
        let (app, _workspace, cx) = open_remote_app(cx, &server, initial, 2);

        click_deferred_pane(&app, cx, "t0", "p0");
        cx.run_until_parked();
        server.hang_shells.store(true, Ordering::SeqCst);
        click_deferred_pane(&app, cx, "t1", "p1");
        wait_for_shell_requests(&server, 2);
        assert_eq!(server.shell_requests.load(Ordering::SeqCst), 2);

        // Fail the pending connection so the pane shows the retry placeholder.
        cx.update(|_window, cx| {
            app.update(cx, |app, cx| {
                let pane = app
                    .current_space()
                    .and_then(|space| space.panes.get("p1"))
                    .and_then(PaneItem::terminal)
                    .cloned()
                    .expect("p1 terminal");
                pane.update(cx, |pane, cx| {
                    pane.reconnect_aborted(Some("连接失败".into()), cx);
                });
            });
        });
        // The retry button hands focus to the placeholder before restarting.
        cx.update(|window, cx| {
            app.update(cx, |app, cx| {
                let pane = app
                    .current_space()
                    .and_then(|space| space.panes.get("p1"))
                    .and_then(PaneItem::terminal)
                    .cloned()
                    .expect("p1 terminal");
                pane.update(cx, |pane, cx| pane.restart_from_ui(window, cx));
            });
        });
        wait_for_shell_requests(&server, 3);
        assert_eq!(
            server.shell_requests.load(Ordering::SeqCst),
            3,
            "retry must start one fresh shell request"
        );

        let placeholder = cx.update(|window, cx| {
            app.update(cx, |app, cx| {
                let pane = app
                    .current_space()
                    .and_then(|space| space.panes.get("p1"))
                    .and_then(PaneItem::terminal)
                    .expect("p1 terminal");
                assert!(!pane.read(cx).is_connected());
                let placeholder = pane.read(cx).focus_handle(cx);
                assert_eq!(
                    window.focused(cx),
                    Some(placeholder.clone()),
                    "the retry button hands focus to the connecting placeholder"
                );
                placeholder
            })
        });

        server.hang_shells.store(false, Ordering::SeqCst);
        assert!(
            wait_for_terminal_connected(&app, cx, "p1"),
            "the retried shell did not connect"
        );
        cx.run_until_parked();
        cx.update(|window, cx| {
            app.update(cx, |app, cx| {
                let view_focus = {
                    let pane = app
                        .current_space()
                        .and_then(|space| space.panes.get("p1"))
                        .and_then(PaneItem::terminal)
                        .expect("p1 terminal");
                    pane.read(cx).focus_handle(cx)
                };
                assert_ne!(view_focus, placeholder);
                assert_eq!(
                    window.focused(cx),
                    Some(view_focus),
                    "focus must enter the terminal after the retried connection completes"
                );
                app.kill_all_sessions(cx);
            });
        });
        server.disconnect_all();
    }

    #[gpui_kit::test]
    fn ssh_form_submission_reconnects_the_host_and_activates_the_pending_pane(
        cx: &mut TestAppContext,
    ) {
        init_gpui(cx);
        let (server, initial) = start_server_and_session();
        let (app, workspace_id, cx) = open_remote_app(cx, &server, initial, 2);
        let host_id = HostIdentity::new(
            server.config.user.clone(),
            server.config.host.clone(),
            server.config.port,
        )
        .id();
        let control = cx.update(|_, cx| {
            app.update(cx, |app, _| {
                app.remote.as_ref().expect("remote window").control.clone()
            })
        });

        // Drop the transport pool and wait until the client observes it.
        let mut server = server;
        server.disconnect_all();
        wait_until_down(&control);
        click_deferred_pane(&app, cx, "t1", "p1");
        cx.update(|_window, cx| {
            app.update(cx, |app, _| {
                assert!(!app.remote_connected());
                assert_eq!(
                    app.host_connection(&host_id),
                    Some(HostConnection::Disconnected)
                );
                let space = app.current_space().expect("active remote workspace");
                assert_eq!(space.deferred_remote_terminals.len(), 2);
                assert!(space.panes.is_empty());
                assert_eq!(
                    app.pending_deferred_activation
                        .as_ref()
                        .map(|pending| (pending.host_id.as_str(), pending.pane_id.as_str())),
                    Some((host_id.as_str(), "p1"))
                );
                assert!(
                    app.ssh_form.is_some(),
                    "a host with no saved credentials must open the reconnect form"
                );
            });
        });

        // Restart the same endpoint on the same port, then submit the real
        // SSH form against it.
        let port = server.config.port;
        let mut server = restart_server(server);
        assert_eq!(server.config.port, port);
        let login = server.config.clone();
        cx.update(|window, cx| {
            app.update(cx, |app, cx| {
                let form = app.ssh_form.as_mut().expect("reconnect form");
                form.auth = SshAuthChoice::Password;
                form.trust_new = true;
                let host = form.host.clone();
                let port = form.port.clone();
                let user = form.user.clone();
                let password = form.password.clone();
                host.update(cx, |state, cx| {
                    state.set_value(login.host.clone(), window, cx)
                });
                port.update(cx, |state, cx| {
                    state.set_value(login.port.to_string(), window, cx)
                });
                user.update(cx, |state, cx| {
                    state.set_value(login.user.clone(), window, cx)
                });
                password.update(cx, |state, cx| state.set_value("secret", window, cx));
                app.connect_ssh(window, cx);
            });
        });
        assert!(
            wait_for_app(cx, &app, |app| {
                app.remote_connected()
                    && app.pending_deferred_activation.is_none()
                    && app.ssh_form.is_none()
            }),
            "the SSH form did not reconnect the host"
        );
        cx.run_until_parked();
        cx.update(|_window, cx| {
            app.update(cx, |app, cx| {
                assert!(app.remote_connected());
                assert_eq!(
                    app.host_connection(&host_id),
                    Some(HostConnection::Connected)
                );
                assert!(app.pending_deferred_activation.is_none());
                assert!(app.pending_session.is_none());
                let space = app.spaces.get(&workspace_id).expect("rebuilt workspace");
                assert_eq!(space.deferred_remote_terminals.len(), 1);
                assert!(space.deferred_remote_terminals.contains_key("p0"));
                assert_eq!(space.panes.len(), 1);
                app.kill_all_sessions(cx);
            });
        });
        assert_eq!(
            server.shell_requests.load(Ordering::SeqCst),
            1,
            "the reconnect shell is reused by the pending pane; no extra shell is opened"
        );
        server.disconnect_all();
    }

    #[gpui_kit::test]
    fn cancelling_the_ssh_form_clears_the_pending_activation(cx: &mut TestAppContext) {
        init_gpui(cx);
        let (server, initial) = start_server_and_session();
        let (app, _workspace, cx) = open_remote_app(cx, &server, initial, 2);
        let control = cx.update(|_, cx| {
            app.update(cx, |app, _| {
                app.remote.as_ref().expect("remote window").control.clone()
            })
        });
        let mut server = server;
        server.disconnect_all();
        wait_until_down(&control);
        click_deferred_pane(&app, cx, "t0", "p0");
        cx.update(|_window, cx| {
            app.update(cx, |app, cx| {
                assert!(app.pending_deferred_activation.is_some());
                assert!(app.ssh_form.is_some());
                app.dismiss_ssh(cx);
                assert!(app.pending_deferred_activation.is_none());
                assert!(app.ssh_form.is_none());
                let space = app.current_space().expect("active remote workspace");
                assert_eq!(space.deferred_remote_terminals.len(), 2);
                assert!(space.panes.is_empty());
            });
        });
        // The placeholder remains retryable after cancellation.
        click_deferred_pane(&app, cx, "t0", "p0");
        cx.update(|_window, cx| {
            app.update(cx, |app, _| {
                assert!(app.pending_deferred_activation.is_some());
                assert!(app.ssh_form.is_some());
            });
        });
        server.disconnect_all();
    }

    #[gpui_kit::test]
    fn saved_reconnect_path_activates_the_pending_pane(cx: &mut TestAppContext) {
        init_gpui(cx);
        let (server, initial) = start_server_and_session();
        let (app, workspace_id, cx) = open_remote_app(cx, &server, initial, 2);
        let identity = HostIdentity::new(
            server.config.user.clone(),
            server.config.host.clone(),
            server.config.port,
        );
        let host_id = identity.id();
        let control = cx.update(|_, cx| {
            app.update(cx, |app, _| {
                app.remote.as_ref().expect("remote window").control.clone()
            })
        });
        let mut server = server;
        server.disconnect_all();
        wait_until_down(&control);
        click_deferred_pane(&app, cx, "t1", "p1");
        cx.update(|_window, cx| {
            app.update(cx, |app, _| {
                assert_eq!(
                    app.pending_deferred_activation
                        .as_ref()
                        .map(|pending| pending.pane_id.as_str()),
                    Some("p1")
                );
                // Drop the fallback form; the saved-credential path drives the
                // reconnect instead.
                app.ssh_form = None;
            });
        });
        let mut server = restart_server(server);
        let config = server.config.clone();
        cx.update(|window, cx| {
            app.update(cx, |app, cx| {
                app.start_saved_host_reconnect(identity.clone(), config, window, cx);
            });
        });
        assert!(
            wait_for_app(cx, &app, |app| {
                app.remote_connected() && app.pending_deferred_activation.is_none()
            }),
            "the saved reconnect path did not finish"
        );
        cx.run_until_parked();
        cx.update(|_window, cx| {
            app.update(cx, |app, cx| {
                assert!(app.remote_connected());
                assert_eq!(
                    app.host_connection(&host_id),
                    Some(HostConnection::Connected)
                );
                assert!(app.pending_session.is_none());
                let space = app.spaces.get(&workspace_id).expect("rebuilt workspace");
                assert_eq!(space.deferred_remote_terminals.len(), 1);
                assert!(space.deferred_remote_terminals.contains_key("p0"));
                assert_eq!(space.panes.len(), 1);
                app.kill_all_sessions(cx);
            });
        });
        assert_eq!(server.shell_requests.load(Ordering::SeqCst), 1);
        server.disconnect_all();
    }
}

fn remote_pane_context_from(
    space: &Space,
    remote: &RemoteWindow,
    registry: &ServerSessionRegistry,
    workspace_id: &str,
) -> RemotePaneContext {
    let backend = match &space.backend {
        Some(Backend::Server(fs)) => RemotePaneBackend::Server(fs.client()),
        Some(Backend::Remote(_)) => RemotePaneBackend::Sftp,
        Some(Backend::Local(_)) | None => {
            if space.remote_shell_fallback || !crate::remote_server::server_assets_possible() {
                RemotePaneBackend::Sftp
            } else {
                RemotePaneBackend::Pending
            }
        }
    };
    RemotePaneContext {
        config: remote.config.clone(),
        control: remote.control.clone(),
        home: remote.home.clone(),
        backend,
        workspace_id: workspace_id.to_string(),
        registry: registry.clone(),
    }
}

fn pending_remote_terminals(space: &Space) -> Vec<Entity<TerminalPane>> {
    space
        .panes
        .values()
        .filter_map(PaneItem::terminal)
        .cloned()
        .collect()
}

fn master_record_restore(
    space: &mut Space,
    pane_id: &str,
    record: PaneRecord,
    remote: Option<RemotePaneContext>,
    pending: &mut Option<SshSession>,
    window: &mut Window,
    cx: &mut Context<DeckApp>,
) {
    let show_line_timestamps = record.show_line_timestamps;
    if let Some(context) = remote {
        match record.kind {
            PersistedPaneKind::Editor if record.path.is_some() => {
                space
                    .pending_remote_panes
                    .insert(pane_id.to_string(), PendingRemotePane::Editor(record));
                return;
            }
            PersistedPaneKind::Diff
                if record.comparison && record.path.is_some() && record.orig_path.is_some() =>
            {
                space
                    .pending_remote_panes
                    .insert(pane_id.to_string(), PendingRemotePane::Comparison(record));
                return;
            }
            PersistedPaneKind::Diff if record.commit.is_some() => {
                space
                    .pending_remote_panes
                    .insert(pane_id.to_string(), PendingRemotePane::Diff(record));
                return;
            }
            PersistedPaneKind::Diff if record.path.is_some() => {
                space
                    .pending_remote_panes
                    .insert(pane_id.to_string(), PendingRemotePane::Diff(record));
                return;
            }
            _ => {}
        }
        if let Some(identity) = record.server_session.as_ref() {
            context.scope(pane_id).seed(identity);
        }
        let start = record
            .cwd
            .clone()
            .filter(|cwd| cwd.starts_with('/'))
            .or_else(|| space.remote_root.clone());
        let title = record.title.clone();
        let session = pending.take();
        let pane = DeckApp::install_remote_terminal_with_line_timestamps(
            space,
            pane_id.to_string(),
            context,
            start,
            session,
            show_line_timestamps,
            window,
            cx,
        );
        if !title.is_empty() {
            pane.update(cx, |pane, cx| pane.rename(title, cx));
        }
        return;
    }

    if record.kind == PersistedPaneKind::Diff
        && record.comparison
        && let (Some(left_path), Some(right_path)) = (record.orig_path.clone(), record.path.clone())
        && let Some(backend) = space.backend.clone()
    {
        let diff =
            cx.new(|cx| DiffPane::new_comparison(backend, left_path, right_path, window, cx));
        DeckApp::install_diff(space, pane_id.to_string(), diff, window, cx);
        return;
    }

    if record.kind == PersistedPaneKind::Diff
        && let Some(revision) = record.commit.clone()
        && let Some(backend) = space.backend.clone()
    {
        let diff = cx.new(|cx| DiffPane::new_commit(backend, revision, window, cx));
        DeckApp::install_diff(space, pane_id.to_string(), diff, window, cx);
        return;
    }

    if record.kind == PersistedPaneKind::Diff
        && let Some(path) = record.path.clone()
    {
        let staged = record.staged.unwrap_or(false);
        if let Some(backend) = space.backend.clone() {
            let orig_path = record.orig_path.clone();
            let diff = cx.new(|cx| DiffPane::new(backend, path, orig_path, staged, window, cx));
            DeckApp::install_diff(space, pane_id.to_string(), diff, window, cx);
            return;
        }
    }

    if record.kind == PersistedPaneKind::Editor
        && record.external
        && let Some(path) = record.path.as_deref()
        && let Ok((backend, backend_path, content)) = Backend::external_local_file(Path::new(path))
    {
        let editor =
            cx.new(|cx| EditorPane::new_external(window, cx, &content, backend, backend_path));
        DeckApp::install_editor(space, pane_id.to_string(), editor, window, cx);
        return;
    }

    if record.kind == PersistedPaneKind::Editor
        && let Some(path) = record.path.as_deref()
        && let Some(backend) = space.backend.clone()
        && let crate::backend::FsReply::Ready(Ok(content)) = backend.read_file(path)
    {
        let editor = cx.new(|cx| EditorPane::new(window, cx, &content, backend));
        DeckApp::install_editor(space, pane_id.to_string(), editor, window, cx);
        return;
    }

    let cwd = record
        .cwd
        .as_deref()
        .map(PathBuf::from)
        .filter(|path| path.is_dir())
        .unwrap_or_else(|| space.root.clone());
    let title = record.title;
    let pane = DeckApp::install_local_terminal_with_line_timestamps(
        space,
        pane_id.to_string(),
        cwd,
        show_line_timestamps,
        window,
        cx,
    );
    if !title.is_empty() {
        pane.update(cx, |pane, cx| pane.rename(title, cx));
    }
}

impl DeckApp {
    /// Remember the windowed size so the next launch reopens at it, the way
    /// the 0.x shell does. A maximized window records nothing: the user's
    /// *windowed* size is what should come back, not the screen size.
    /// Record how long building the root element tree took and run the
    /// motion-budget gate once per sample window. Returns `true` when motion
    /// was degraded, so the caller repaints once without the pulse.
    ///
    /// Construction is only part of a frame: layout, paint and the present
    /// happen inside GPUI after `render` returns. The wall gap between
    /// consecutive renders (logged with `COBDECK_FRAME_BUDGET=1` or a debug
    /// build under `RUST_LOG=debug`) is the closest in-app view of the whole
    /// frame; the construction P95 is the gate, matching the 0.x shell.
    fn record_frame_time(&mut self, started: Instant, cx: &App) -> bool {
        let elapsed = started.elapsed();
        if traces_frames() {
            log::debug!("frame trace: build {elapsed:?}");
        }
        let Some(summary) = self.frame_budget.record(started, elapsed) else {
            return false;
        };
        if collects_stats() {
            log::debug!(
                "frame budget: render avg {:.2} ms, P95 {:.2} ms, max {:.2} ms over {} frames; frame interval avg {:.2} ms",
                summary.average_ms,
                summary.p95_ms,
                summary.max_ms,
                summary.frames,
                summary.interval_average_ms,
            );
        }
        if !should_degrade(
            summary.p95_ms,
            self.status_motion_enabled(cx),
            self.motion_degraded,
        ) {
            return false;
        }
        self.motion_degraded = true;
        log::warn!(
            "frame budget: render P95 {:.2} ms exceeds {:.0} ms, motion disabled",
            summary.p95_ms,
            crate::frame_budget::FRAME_BUDGET_MS,
        );
        true
    }

    fn remember_window_size(&mut self, window: &Window, cx: &mut Context<Self>) {
        // The saved size belongs to the local startup window; resizing a
        // remote window must not change where the next launch opens.
        if self.is_remote() {
            return;
        }
        // Sample at a readable rate instead of once per rendered frame; a
        // resize drag still persists within ~700 ms of settling.
        if self.last_window_size_check.elapsed() < Duration::from_millis(700) {
            return;
        }
        self.last_window_size_check = Instant::now();
        if window.is_maximized() {
            return;
        }
        let bounds = window.bounds();
        let width = f32::from(bounds.size.width);
        let height = f32::from(bounds.size.height);
        if width < 700.0 || height < 400.0 {
            return;
        }
        let changed = self.last_window_size.is_none_or(|(old_width, old_height)| {
            (old_width - width).abs() > 2.0 || (old_height - height).abs() > 2.0
        });
        if !changed || self.last_window_save.elapsed() < Duration::from_millis(700) {
            return;
        }
        self.last_window_size = Some((width, height));
        self.last_window_save = Instant::now();
        prefs::save_window_size(cx, width, height);
    }
}

impl DeckApp {
    /// The startup window while the saved remote host reconnects. Success
    /// replaces this window with the remote one; Cancel keeps the local shell
    /// that is already built underneath.
    fn restoring_overlay(&self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let Some(startup) = &self.startup_remote else {
            return div().into_any_element();
        };
        let target = if startup.port == 22 {
            format!("{}@{}", startup.user, startup.host)
        } else {
            format!("{}@{}:{}", startup.user, startup.host, startup.port)
        };
        v_flex()
            .size_full()
            .bg(cx.theme().background)
            .text_color(cx.theme().foreground)
            .child(self.title_bar(window, cx))
            .child(
                v_flex()
                    .flex_1()
                    .items_center()
                    .justify_center()
                    .gap_4()
                    .child(
                        Label::new(tr_args(
                            "正在恢复远程窗口：{target}",
                            &[("target", target.clone())],
                        ))
                        .text_lg(),
                    )
                    .child(
                        Label::new(tr("正在使用已保存的凭据重新连接…"))
                            .text_sm()
                            .text_color(cx.theme().muted_foreground),
                    )
                    .children((startup.hosts.len() > 1).then(|| {
                        Label::new(tr_args(
                            "该窗口保存了 {count} 台主机",
                            &[("count", startup.hosts.len().to_string())],
                        ))
                        .text_xs()
                        .text_color(cx.theme().muted_foreground)
                    }))
                    .child(
                        Button::new("v1-cancel-restore")
                            .label(tr("取消并打开本地窗口"))
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.cancel_remote_restore(window, cx);
                            })),
                    ),
            )
            .into_any_element()
    }
}

impl Render for DeckApp {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let frame_started = Instant::now();
        if self.startup_remote.is_some() {
            if !self.startup_started {
                self.startup_started = true;
                // Start after the frame: a missing profile falls back to the
                // local shell synchronously, and creating its entities while
                // this window renders would re-enter the parent.
                cx.defer_in(window, |this, window, cx| {
                    this.start_remote_restore(window, cx);
                });
            }
            let overlay = self.restoring_overlay(window, cx);
            let _ = self.record_frame_time(frame_started, cx);
            return overlay;
        }
        self.sync_pty_resize_hold(cx.has_active_drag(), cx);
        if !cx.has_active_drag() {
            self.pane_tab_drop = None;
        }
        let bg = cx.theme().background;
        let fg = cx.theme().foreground;
        self.remember_window_size(window, cx);
        let sidebar_entity = cx.entity();
        let dock_entity = cx.entity();
        let palette_overlay = self
            .palette
            .as_ref()
            .map(|_| self.palette_inline_overlay(window, cx));

        let root = v_flex()
            .relative()
            .size_full()
            .bg(bg)
            .text_color(fg)
            .track_focus(&self.root_focus)
            .on_key_down(cx.listener(Self::on_root_key_down))
            .on_action(cx.listener(|this, _: &TogglePalette, window, cx| {
                if this.palette_active() {
                    this.close_overlays(window, cx);
                } else {
                    this.open_palette(window, cx);
                }
            }))
            .on_action(cx.listener(|this, _: &ToggleSettings, window, cx| {
                if this.settings_open {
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
                let ws_id = this.active_ws.clone();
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
                    .and_then(PaneItem::editor)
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
            .child(self.title_bar(window, cx))
            .child(
                h_flex()
                    .flex_1()
                    .min_h_0()
                    .on_drag_move::<SidebarDrag>(move |event, _window, cx| {
                        let width = f32::from(event.event.position.x - event.bounds.origin.x);
                        let max = (f32::from(event.bounds.size.width) * 0.4)
                            .clamp(MIN_SIDEBAR_WIDTH, MAX_SIDEBAR_WIDTH);
                        let next = width.clamp(MIN_SIDEBAR_WIDTH, max);
                        sidebar_entity.update(cx, |this, cx| {
                            if !this.sidebar_collapsed && (this.sidebar_width - next).abs() > 0.5 {
                                this.sidebar_width = next;
                                cx.notify();
                            }
                        });
                    })
                    .on_drag_move::<DockDrag>(move |event, _window, cx| {
                        let width = f32::from(
                            event.bounds.origin.x + event.bounds.size.width
                                - event.event.position.x,
                        );
                        let max = (f32::from(event.bounds.size.width) * 0.6).max(MIN_TOOL_WIDTH);
                        let next = width.clamp(MIN_TOOL_WIDTH, max);
                        dock_entity.update(cx, |this, cx| {
                            if (this.tool_width - next).abs() > 0.5 {
                                this.tool_width = next;
                                cx.notify();
                            }
                        });
                    })
                    .child(self.sidebar(window, cx))
                    .child(
                        v_flex()
                            .flex_1()
                            .min_w_0()
                            .h_full()
                            .child(self.tab_bar(window, cx))
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .min_h_0()
                                    .overflow_hidden()
                                    .child(self.main_area(window, cx)),
                            ),
                    )
                    .child(self.tool_dock(window, cx)),
            )
            .children(palette_overlay);

        if self.record_frame_time(frame_started, cx) {
            // Motion was degraded; repaint once so the frame without the pulse
            // is what the user sees next.
            cx.notify();
        }
        root.into_any_element()
    }
}

// ---------------------------------------------------------------------------
// Chrome
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, PartialEq, Eq)]
enum Overlay {
    Settings,
    Palette,
    AddWorkspace,
    SshForm,
    Prompt,
}

impl Overlay {
    fn uses_dialog(self) -> bool {
        !matches!(self, Self::Palette)
    }
}

#[cfg(test)]
mod session_pane_zoom_tests {
    use super::{
        DeckApp, Layout, LayoutStore, PaneDockContent, PaneDockLab, PaneDockSeed, PaneDockSnapshot,
        PaneNode, Prefs, SharedString, Space, SplitDirection, TabDrag, TabLayout,
        TabLayoutDropPreview, WorkspaceSet, pane_dock_key, prefs,
    };
    use gpui_kit::{AppContext as _, Entity, TestAppContext, VisualTestContext};
    use std::{cell::RefCell, rc::Rc};
    use tempfile::TempDir;

    struct TestShell<'a> {
        app: Entity<DeckApp>,
        workspace_a: String,
        workspace_b: String,
        cx: &'a mut VisualTestContext,
        _dirs: [TempDir; 3],
    }

    fn open_shell<'a>(cx: &'a mut TestAppContext) -> TestShell<'a> {
        cx.update(|cx| {
            gpui_kit::init(cx);
            super::bind_keys(cx);
            prefs::install(cx);
            let mut prefs = cx.global::<Prefs>().clone();
            prefs.auto_check_updates = false;
            prefs.remember_ssh_sessions = false;
            cx.set_global(prefs);
        });

        let root_a_dir = tempfile::tempdir().expect("workspace a");
        let root_b_dir = tempfile::tempdir().expect("workspace b");
        let state_dir = tempfile::tempdir().expect("state");
        let mut workspaces = WorkspaceSet::new_default(root_a_dir.path().to_path_buf()).unwrap();
        let workspace_a = workspaces.active_id().unwrap().to_string();
        let workspace_b = workspaces
            .add_local(root_b_dir.path().to_path_buf())
            .unwrap()
            .id;
        workspaces.activate(&workspace_a);

        let root_a = workspaces
            .get(&workspace_a)
            .unwrap()
            .local_root()
            .unwrap()
            .to_path_buf();
        let root_b = workspaces
            .get(&workspace_b)
            .unwrap()
            .local_root()
            .unwrap()
            .to_path_buf();
        let workspaces_path = state_dir.path().join("workspaces.json");
        let layouts_path = state_dir.path().join("layouts.json");
        let workspace_a_for_app = workspace_a.clone();
        let workspace_b_for_app = workspace_b.clone();
        let slot = Rc::new(RefCell::new(None));
        let slot_for_view = slot.clone();
        let (_, cx) = cx.add_window_view(move |window, cx| {
            let app = cx.new(|cx| {
                let mut app = DeckApp::assemble(
                    window,
                    cx,
                    workspaces,
                    LayoutStore::default(),
                    workspaces_path,
                    layouts_path,
                    None,
                );
                app.tool_visible = false;
                for (id, root) in [
                    (workspace_a_for_app.clone(), root_a.clone()),
                    (workspace_b_for_app.clone(), root_b.clone()),
                ] {
                    let space = Space::new_local(window, cx, id.clone(), root).unwrap();
                    app.spaces.insert(id, space);
                }
                app
            });
            *slot_for_view.borrow_mut() = Some(app.clone());
            gpui_kit::base::Root::new(app, window, cx)
        });
        let app = slot.borrow_mut().take().expect("DeckApp entity");
        TestShell {
            app,
            workspace_a,
            workspace_b,
            cx,
            _dirs: [root_a_dir, root_b_dir, state_dir],
        }
    }

    fn three_pane_layout() -> Layout {
        let mut layout = Layout::new();
        layout.add_tab(TabLayout::new("tab1", "Tab 1", "a"));
        assert!(layout.split_pane("tab1", "a", SplitDirection::Row, "s1", "b", 0.5));
        assert!(layout.split_pane("tab1", "b", SplitDirection::Row, "s2", "c", 0.5));
        assert!(layout.set_active_pane("tab1", "a"));
        layout
    }

    fn snapshot_for(layout: &Layout, tab_id: &str, active: &str) -> PaneDockSnapshot {
        let tab = layout.tab(tab_id).expect("tab layout");
        let seeds = tab
            .leaves()
            .into_iter()
            .map(|pane_id| {
                let label = SharedString::from(pane_id.to_string());
                PaneDockSeed::new(
                    pane_id.to_string(),
                    label.clone(),
                    PaneDockContent::Missing(label),
                )
            })
            .collect();
        PaneDockSnapshot {
            root: tab.root.clone(),
            active: Some(active.to_string()),
            zoomed: tab.zoomed_pane().map(str::to_string),
            seeds,
        }
    }

    fn set_layout(shell: &mut TestShell<'_>, workspace_id: &str, layout: Layout) {
        shell.cx.update(|_, cx| {
            shell.app.update(cx, |app, _| {
                app.spaces.get_mut(workspace_id).unwrap().layout = layout;
            });
        });
    }

    fn install_dock(
        shell: &mut TestShell<'_>,
        workspace_id: &str,
        tab_id: &str,
        snapshot: PaneDockSnapshot,
    ) -> String {
        let key = pane_dock_key("local", workspace_id, tab_id);
        let dock_key = key.clone();
        let tab_id = tab_id.to_string();
        shell.cx.update(|window, cx| {
            shell.app.update(cx, |app, cx| {
                let owner = cx.entity().downgrade();
                let dock = cx.new(|cx| {
                    PaneDockLab::new(owner, dock_key.clone().into(), tab_id, snapshot, window, cx)
                });
                app.pane_docks.insert(dock_key, dock);
            });
        });
        key
    }

    fn install_zoomed_dock(
        shell: &mut TestShell<'_>,
        workspace_id: &str,
        tab_id: &str,
        mut snapshot: PaneDockSnapshot,
        zoomed_pane: &str,
    ) -> String {
        snapshot.zoomed = Some(zoomed_pane.to_string());
        let key = install_dock(shell, workspace_id, tab_id, snapshot);
        shell.cx.update(|_, cx| {
            assert!(shell.app.read(cx).pane_docks[&key].read(cx).is_zoomed(cx));
        });
        key
    }

    #[gpui_kit::test]
    fn dropping_a_tab_on_a_pane_merges_it_as_a_split(cx: &mut TestAppContext) {
        let mut shell = open_shell(cx);
        let workspace_id = shell.workspace_a.clone();
        let mut layout = Layout::new();
        layout.add_tab(TabLayout::new("t1", "1", "p1"));
        layout.add_tab(TabLayout::new("t2", "2", "p2"));
        set_layout(&mut shell, &workspace_id, layout);

        shell.cx.update(|window, cx| {
            shell.app.update(cx, |app, cx| {
                app.tab_layout_drop = Some(TabLayoutDropPreview {
                    source_tab_id: "t1".into(),
                    target_tab_id: "t2".into(),
                    target_pane_id: "p2".into(),
                    placement: gpui_kit::base::Placement::Left,
                    left: 0.0,
                    top: 0.0,
                    width: 100.0,
                    height: 100.0,
                });
                let drag = TabDrag {
                    tab_id: "t1".into(),
                    source_index: 0,
                    title: "1".into(),
                };
                app.drop_tab_into_pane(&drag, window, cx);
            });
        });

        shell.cx.update(|_, cx| {
            let space = &shell.app.read(cx).spaces[&workspace_id];
            assert!(space.layout.tab("t1").is_none());
            assert_eq!(space.layout.active_tab.as_deref(), Some("t2"));
            let tab = space.layout.tab("t2").unwrap();
            assert_eq!(tab.leaves(), vec!["p1", "p2"]);
            assert_eq!(tab.active_pane.as_deref(), Some("p1"));
            assert!(matches!(
                tab.root.as_ref(),
                Some(PaneNode::Split {
                    direction: SplitDirection::Row,
                    ..
                })
            ));
        });
    }

    #[gpui_kit::test]
    fn dragging_a_pane_to_the_tab_bar_creates_a_new_tab(cx: &mut TestAppContext) {
        let mut shell = open_shell(cx);
        let workspace_id = shell.workspace_a.clone();
        let mut layout = Layout::new();
        layout.add_tab(TabLayout::new("t1", "Tab 1", "a"));
        assert!(layout.split_pane("t1", "a", SplitDirection::Row, "s1", "b", 0.5));
        layout.add_tab(TabLayout::new("t2", "Tab 2", "c"));
        assert!(layout.activate_tab("t1"));
        set_layout(&mut shell, &workspace_id, layout);

        shell.cx.update(|window, cx| {
            shell.app.update(cx, |app, cx| {
                app.detach_pane_into_new_tab("b", Some(1), window, cx);
            });
        });

        shell.cx.update(|_, cx| {
            let space = &shell.app.read(cx).spaces[&workspace_id];
            let ids: Vec<&str> = space
                .layout
                .tabs
                .iter()
                .map(|tab| tab.id.as_str())
                .collect();
            assert_eq!(ids.len(), 3);
            assert_eq!(ids[0], "t1");
            assert_eq!(ids[2], "t2");
            let new_id = ids[1];
            let new_tab = space.layout.tab(new_id).unwrap();
            assert_eq!(new_tab.leaves(), vec!["b"]);
            assert_eq!(space.layout.active_tab.as_deref(), Some(new_id));
            assert_eq!(space.layout.tab("t1").unwrap().leaves(), vec!["a"]);
        });
    }

    #[gpui_kit::test]
    fn dragging_the_only_pane_out_removes_the_source_tab_and_its_dock(cx: &mut TestAppContext) {
        let mut shell = open_shell(cx);
        let workspace_id = shell.workspace_a.clone();
        let mut layout = Layout::new();
        layout.add_tab(TabLayout::new("t1", "1", "a"));
        layout.add_tab(TabLayout::new("t2", "2", "b"));
        set_layout(&mut shell, &workspace_id, layout.clone());
        let key = install_dock(
            &mut shell,
            &workspace_id,
            "t2",
            snapshot_for(&layout, "t2", "b"),
        );

        shell.cx.update(|window, cx| {
            shell.app.update(cx, |app, cx| {
                app.detach_pane_into_new_tab("b", Some(2), window, cx);
            });
        });

        shell.cx.update(|_, cx| {
            let app = shell.app.read(cx);
            let space = &app.spaces[&workspace_id];
            let ids: Vec<&str> = space
                .layout
                .tabs
                .iter()
                .map(|tab| tab.id.as_str())
                .collect();
            assert_eq!(ids.len(), 2);
            assert_eq!(ids[0], "t1");
            assert_ne!(ids[1], "t1");
            assert!(space.layout.tab("t2").is_none());
            let new_tab = space.layout.tab(ids[1]).unwrap();
            assert_eq!(new_tab.title, "2");
            assert_eq!(new_tab.leaves(), vec!["b"]);
            assert_eq!(space.layout.active_tab.as_deref(), Some(ids[1]));
            assert!(!app.pane_docks.contains_key(&key));
        });
    }

    #[gpui_kit::test]
    fn dragging_a_pane_out_of_a_split_tab_releases_the_source_dock(cx: &mut TestAppContext) {
        let mut shell = open_shell(cx);
        let workspace_id = shell.workspace_a.clone();
        let mut layout = Layout::new();
        layout.add_tab(TabLayout::new("t1", "1", "a"));
        assert!(layout.split_pane("t1", "a", SplitDirection::Row, "s1", "b", 0.5));
        set_layout(&mut shell, &workspace_id, layout.clone());
        let key = install_dock(
            &mut shell,
            &workspace_id,
            "t1",
            snapshot_for(&layout, "t1", "a"),
        );

        shell.cx.update(|window, cx| {
            shell.app.update(cx, |app, cx| {
                app.detach_pane_into_new_tab("b", Some(1), window, cx);
            });
        });

        shell.cx.update(|_, cx| {
            let app = shell.app.read(cx);
            let space = &app.spaces[&workspace_id];
            let source = space.layout.tab("t1").expect("source tab survives");
            assert_eq!(source.leaves(), vec!["a"]);
            let new_tab = space
                .layout
                .tabs
                .iter()
                .find(|tab| tab.id != "t1")
                .expect("pane moved into a new tab");
            assert_eq!(new_tab.leaves(), vec!["b"]);
            assert!(
                !app.pane_docks.contains_key(&key),
                "the surviving source tab must not keep a stale Dock for the moved pane"
            );
        });
    }

    #[gpui_kit::test]
    fn closing_a_tab_releases_its_cached_pane_dock(cx: &mut TestAppContext) {
        let mut shell = open_shell(cx);
        let workspace_id = shell.workspace_a.clone();
        let mut layout = Layout::new();
        layout.add_tab(TabLayout::new("t1", "1", "p1"));
        layout.add_tab(TabLayout::new("t2", "2", "p2"));
        set_layout(&mut shell, &workspace_id, layout.clone());
        let key = install_dock(
            &mut shell,
            &workspace_id,
            "t1",
            snapshot_for(&layout, "t1", "p1"),
        );

        shell.cx.update(|window, cx| {
            shell.app.update(cx, |app, cx| {
                app.close_tabs_now(&["t1".to_string()], window, cx);
            });
        });

        shell.cx.update(|_, cx| {
            let app = shell.app.read(cx);
            assert!(app.spaces[&workspace_id].layout.tab("t1").is_none());
            assert!(!app.pane_docks.contains_key(&key));
        });
    }

    #[gpui_kit::test]
    fn closing_the_last_pane_releases_its_cached_pane_dock(cx: &mut TestAppContext) {
        let mut shell = open_shell(cx);
        let workspace_id = shell.workspace_a.clone();
        let mut layout = Layout::new();
        layout.add_tab(TabLayout::new("t1", "1", "p1"));
        set_layout(&mut shell, &workspace_id, layout.clone());
        let key = install_dock(
            &mut shell,
            &workspace_id,
            "t1",
            snapshot_for(&layout, "t1", "p1"),
        );

        shell.cx.update(|window, cx| {
            shell.app.update(cx, |app, cx| {
                app.close_pane_now("p1", window, cx);
            });
        });

        shell.cx.update(|_, cx| {
            let app = shell.app.read(cx);
            assert!(app.spaces[&workspace_id].layout.tab("t1").is_none());
            assert!(!app.pane_docks.contains_key(&key));
        });
    }

    #[gpui_kit::test]
    fn deleting_a_workspace_releases_its_cached_pane_docks(cx: &mut TestAppContext) {
        let mut shell = open_shell(cx);
        let workspace_id = shell.workspace_b.clone();
        let mut layout = Layout::new();
        layout.add_tab(TabLayout::new("t1", "1", "p1"));
        let key = install_dock(
            &mut shell,
            &workspace_id,
            "t1",
            snapshot_for(&layout, "t1", "p1"),
        );

        shell.cx.update(|window, cx| {
            shell.app.update(cx, |app, cx| {
                app.remove_workspace_now(&workspace_id, window, cx);
            });
        });

        shell.cx.update(|_, cx| {
            let app = shell.app.read(cx);
            assert!(app.workspaces.get(&workspace_id).is_none());
            assert!(!app.spaces.contains_key(&workspace_id));
            assert!(!app.pane_docks.contains_key(&key));
        });
    }

    #[gpui_kit::test]
    fn deleting_a_workspace_kills_its_terminals(cx: &mut TestAppContext) {
        let mut shell = open_shell(cx);
        let workspace_id = shell.workspace_b.clone();
        let mut layout = Layout::new();
        layout.add_tab(TabLayout::new("t1", "1", "p1"));
        set_layout(&mut shell, &workspace_id, layout.clone());
        let key = install_dock(
            &mut shell,
            &workspace_id,
            "t1",
            snapshot_for(&layout, "t1", "p1"),
        );
        let terminal = shell.cx.update(|window, cx| {
            shell.app.update(cx, |app, cx| {
                let root = app.spaces[&workspace_id].root.clone();
                let space = app.spaces.get_mut(&workspace_id).expect("workspace b");
                super::DeckApp::install_local_terminal(space, "p1".to_string(), root, window, cx)
            })
        });
        shell.cx.update(|_, cx| {
            assert!(
                terminal.read(cx).is_connected(),
                "local pane starts with a live session"
            );
        });

        shell.cx.update(|window, cx| {
            shell.app.update(cx, |app, cx| {
                app.remove_workspace_now(&workspace_id, window, cx);
            });
        });

        shell.cx.update(|_, cx| {
            let app = shell.app.read(cx);
            assert!(app.workspaces.get(&workspace_id).is_none());
            assert!(!app.spaces.contains_key(&workspace_id));
            assert!(!app.pane_docks.contains_key(&key));
            // The test keeps its own Entity handle: dropping the Space alone
            // leaves the pane's session alive, so this only clears after the
            // workspace deletion explicitly killed the terminal.
            assert!(
                !terminal.read(cx).is_connected(),
                "deleting a workspace must kill its terminals"
            );
        });
    }

    fn stress_count(name: &str, default: usize) -> usize {
        std::env::var(name)
            .ok()
            .and_then(|value| value.parse().ok())
            .filter(|value| *value > 0)
            .unwrap_or(default)
    }

    fn pane_tree_depth(node: Option<&PaneNode>) -> usize {
        match node {
            None => 0,
            Some(PaneNode::Leaf { .. }) => 1,
            Some(PaneNode::Split { first, second, .. }) => {
                1 + pane_tree_depth(Some(first)).max(pane_tree_depth(Some(second)))
            }
        }
    }

    #[gpui_kit::test]
    #[ignore = "opt-in stress test: spawns local shells; set COBDECK_STRESS_LOCAL_PANES to scale"]
    fn local_pane_creation_stress(cx: &mut TestAppContext) {
        cx.executor().allow_parking();
        let shell = open_shell(cx);
        let workspace_id = shell.workspace_a.clone();
        let count = stress_count("COBDECK_STRESS_LOCAL_PANES", 16);
        let created = std::time::Instant::now();
        shell.cx.update(|window, cx| {
            shell.app.update(cx, |app, cx| {
                app.create_terminal_tab(Some("stress".into()), window, cx);
                for _ in 1..count {
                    app.split_active(SplitDirection::Row, false, window, cx);
                }
            });
        });
        let creation = created.elapsed();
        let render_started = std::time::Instant::now();
        shell.cx.run_until_parked();
        let render = render_started.elapsed();
        shell.cx.update(|_, cx| {
            let app = shell.app.read(cx);
            let space = &app.spaces[&workspace_id];
            assert_eq!(space.panes.len(), count);
            let connected = space
                .panes
                .values()
                .filter_map(super::PaneItem::terminal)
                .filter(|pane| pane.read(cx).is_connected())
                .count();
            assert_eq!(connected, count, "every local shell must reach ready state");
            let depth =
                pane_tree_depth(space.layout.tabs.first().and_then(|tab| tab.root.as_ref()));
            assert_eq!(depth, count, "active-pane splits form a linear chain");
            println!(
                "local pane stress: {count} panes in {creation:?} ({:.1} ms/pane), \
                 skewed tree depth {depth}, one render pass {render:?}",
                creation.as_secs_f64() * 1000.0 / count as f64
            );
        });
        let tab_ids: Vec<String> = shell.cx.update(|_, cx| {
            shell.app.read(cx).spaces[&workspace_id]
                .layout
                .tabs
                .iter()
                .map(|tab| tab.id.clone())
                .collect()
        });
        shell.cx.update(|window, cx| {
            shell.app.update(cx, |app, cx| {
                app.close_tabs_now(&tab_ids, window, cx);
            });
        });
        shell.cx.run_until_parked();
        shell.cx.update(|_, cx| {
            let app = shell.app.read(cx);
            let space = &app.spaces[&workspace_id];
            assert!(space.panes.is_empty(), "closed panes must leave the space");
            assert!(
                app.pane_docks.is_empty(),
                "closed tabs must release their cached Dock and pane entities"
            );
        });
    }

    fn ctrl_key(key: &str) -> gpui_kit::Keystroke {
        gpui_kit::Keystroke {
            modifiers: gpui_kit::Modifiers {
                control: true,
                ..Default::default()
            },
            key: key.to_string(),
            key_char: None,
        }
    }

    #[gpui_kit::test]
    fn pane_zoom_shortcut_reconciles_the_dock(cx: &mut TestAppContext) {
        let mut shell = open_shell(cx);
        let workspace_id = shell.workspace_a.clone();
        set_layout(&mut shell, &workspace_id, three_pane_layout());

        // Exercise the same profile-selected binding the shell uses, including
        // a user override of the default chord.
        shell.cx.update(|_, cx| {
            let mut prefs = cx.global::<Prefs>().clone();
            prefs
                .shortcuts
                .insert("toggle_pane_zoom".to_string(), "Ctrl+M".to_string());
            cx.set_global(prefs);
        });

        let key = pane_dock_key("local", &workspace_id, "tab1");
        shell.cx.update(|window, cx| {
            shell.app.update(cx, |app, cx| {
                let _ = app.pane_dock_area(window, cx);
            });
        });
        shell.cx.update(|_, cx| {
            assert!(!shell.app.read(cx).pane_docks[&key].read(cx).is_zoomed(cx));
        });

        shell.cx.update(|window, cx| {
            shell.app.update(cx, |app, cx| {
                assert!(app.intercept_shortcut(&ctrl_key("m"), window, cx));
                let _ = app.pane_dock_area(window, cx);
                assert!(app.pane_docks[&key].read(cx).is_zoomed(cx));
                assert_eq!(
                    app.spaces[&workspace_id]
                        .layout
                        .tab("tab1")
                        .unwrap()
                        .zoomed_pane(),
                    Some("a")
                );
            });
        });

        shell.cx.update(|window, cx| {
            shell.app.update(cx, |app, cx| {
                assert!(app.intercept_shortcut(&ctrl_key("m"), window, cx));
                let _ = app.pane_dock_area(window, cx);
                assert!(!app.pane_docks[&key].read(cx).is_zoomed(cx));
                assert!(
                    app.spaces[&workspace_id]
                        .layout
                        .tab("tab1")
                        .unwrap()
                        .zoomed_pane()
                        .is_none()
                );
            });
        });
    }

    #[gpui_kit::test]
    fn session_jump_to_another_tab_clears_that_tabs_zoom(cx: &mut TestAppContext) {
        let mut shell = open_shell(cx);
        let workspace_id = shell.workspace_a.clone();
        let mut layout = three_pane_layout();
        layout.add_tab(TabLayout::new("tab2", "Tab 2", "d"));
        assert_eq!(layout.active_tab.as_deref(), Some("tab2"));
        set_layout(&mut shell, &workspace_id, layout.clone());

        let key = install_zoomed_dock(
            &mut shell,
            &workspace_id,
            "tab1",
            snapshot_for(&layout, "tab1", "a"),
            "c",
        );

        shell.cx.update(|window, cx| {
            shell.app.update(cx, |app, cx| {
                app.activate_session_pane(&workspace_id, "tab1", "a", window, cx);
            });
        });

        shell.cx.update(|_, cx| {
            shell.app.update(cx, |app, cx| {
                assert!(
                    !app.pane_docks[&key].read(cx).is_zoomed(cx),
                    "clicking a session in another tab must clear that tab's cached Dock zoom"
                );
                let layout = &app.spaces[&workspace_id].layout;
                assert_eq!(layout.active_tab.as_deref(), Some("tab1"));
                assert_eq!(
                    layout.tab("tab1").unwrap().active_pane.as_deref(),
                    Some("a")
                );
            });
        });
    }

    #[gpui_kit::test]
    fn session_jump_to_another_workspace_clears_that_tabs_zoom(cx: &mut TestAppContext) {
        let mut shell = open_shell(cx);
        let workspace_a = shell.workspace_a.clone();
        let workspace_b = shell.workspace_b.clone();
        let layout_a = three_pane_layout();
        set_layout(&mut shell, &workspace_a, layout_a.clone());

        let mut layout_b = Layout::new();
        layout_b.add_tab(TabLayout::new("tab-b", "Tab B", "x"));
        set_layout(&mut shell, &workspace_b, layout_b);
        shell.cx.update(|_, cx| {
            shell.app.update(cx, |app, _| {
                app.active_ws = workspace_b.clone();
                assert!(app.workspaces.activate(&workspace_b));
            });
        });

        let key = install_zoomed_dock(
            &mut shell,
            &workspace_a,
            "tab1",
            snapshot_for(&layout_a, "tab1", "a"),
            "c",
        );

        shell.cx.update(|window, cx| {
            shell.app.update(cx, |app, cx| {
                app.activate_session_pane(&workspace_a, "tab1", "a", window, cx);
            });
        });

        shell.cx.update(|_, cx| {
            shell.app.update(cx, |app, cx| {
                assert_eq!(app.active_ws, workspace_a);
                assert!(
                    !app.pane_docks[&key].read(cx).is_zoomed(cx),
                    "clicking a session in another workspace must clear that tab's cached Dock zoom"
                );
                let layout = &app.spaces[&workspace_a].layout;
                assert_eq!(layout.active_tab.as_deref(), Some("tab1"));
                assert_eq!(
                    layout.tab("tab1").unwrap().active_pane.as_deref(),
                    Some("a")
                );
            });
        });
    }

    #[gpui_kit::test]
    fn settings_dialog_keyboard_and_mouse_navigation(cx: &mut TestAppContext) {
        let mut shell = open_shell(cx);
        shell.cx.update(|_, cx| {
            shell.app.update(cx, |app, _| {
                // Keep the agent PATH scan out of the GPUI test scheduler.
                app.agents_scanning = true;
            });
        });
        shell.cx.update(|window, cx| {
            shell
                .app
                .update(cx, |app, cx| app.open_settings(window, cx));
        });
        draw_settings(&mut shell);
        shell.cx.simulate_input("no-such-setting");
        shell.cx.update(|window, cx| {
            window.draw(cx).clear(cx);
        });
        assert!(
            shell.cx.debug_bounds("settings-no-results").is_some(),
            "opening settings focuses its search box"
        );

        shell.cx.simulate_keystrokes("ctrl-2");
        shell.cx.update(|_, cx| {
            let app = shell.app.read(cx);
            assert_eq!(app.settings_page, 1);
            assert!(app.settings_open);
        });
        draw_settings(&mut shell);
        shell.cx.simulate_input("no-such-setting");
        shell.cx.update(|window, cx| {
            window.draw(cx).clear(cx);
        });
        assert!(
            shell.cx.debug_bounds("settings-no-results").is_some(),
            "a page shortcut remounts settings with the search focused"
        );

        // Return to the search box on page 0 with an empty query.
        shell.cx.simulate_keystrokes("ctrl-1");
        draw_settings(&mut shell);
        shell.cx.update(|window, cx| {
            let app = shell.app.read(cx);
            assert_eq!(app.settings_page, 0);
            assert_eq!(app.settings_nav, None);
            assert!(
                app.settings_search_focus_handle()
                    .expect("search handle")
                    .is_focused(window)
            );
        });

        // Opening Tab enters the sidebar at the first page; Tab and arrows
        // traverse the page list and switch the page shown on the right.
        shell.cx.simulate_keystrokes("tab");
        draw_settings(&mut shell);
        shell.cx.update(|window, cx| {
            let app = shell.app.read(cx);
            assert_eq!(app.settings_nav, Some(0));
            assert_eq!(app.settings_page, 0);
            assert!(app.settings_focus.is_focused(window));
        });
        shell.cx.simulate_keystrokes("tab");
        draw_settings(&mut shell);
        shell.cx.update(|_, cx| {
            let app = shell.app.read(cx);
            assert_eq!(app.settings_nav, Some(1));
            assert_eq!(app.settings_page, 1);
        });
        shell.cx.simulate_keystrokes("shift-tab");
        draw_settings(&mut shell);
        shell.cx.update(|_, cx| {
            let app = shell.app.read(cx);
            assert_eq!(app.settings_nav, Some(0));
            assert_eq!(app.settings_page, 0);
        });
        shell.cx.simulate_keystrokes("shift-tab");
        draw_settings(&mut shell);
        shell.cx.update(|window, cx| {
            let app = shell.app.read(cx);
            assert_eq!(app.settings_nav, None);
            assert!(
                app.settings_search_focus_handle()
                    .expect("search handle")
                    .is_focused(window)
            );
        });

        // An empty search box also goes to the sidebar with Left.
        shell.cx.simulate_keystrokes("left");
        draw_settings(&mut shell);
        shell.cx.update(|window, cx| {
            let app = shell.app.read(cx);
            assert_eq!(app.settings_nav, Some(0));
            assert_eq!(app.settings_page, 0);
            assert!(app.settings_focus.is_focused(window));
        });

        // Up/Down select pages in the sidebar; Right enters page content.
        shell.cx.simulate_keystrokes("down");
        draw_settings(&mut shell);
        shell.cx.update(|_, cx| {
            let app = shell.app.read(cx);
            assert_eq!(app.settings_nav, Some(1));
            assert_eq!(app.settings_page, 1);
        });
        shell.cx.simulate_keystrokes("up");
        draw_settings(&mut shell);
        shell.cx.update(|_, cx| {
            let app = shell.app.read(cx);
            assert_eq!(app.settings_nav, Some(0));
            assert_eq!(app.settings_page, 0);
        });
        shell.cx.simulate_keystrokes("down");
        draw_settings(&mut shell);
        shell.cx.simulate_keystrokes("right");
        draw_settings(&mut shell);
        let page_one_first = shell.cx.update(|window, cx| {
            let app = shell.app.read(cx);
            assert_eq!(app.settings_nav, None);
            assert_eq!(app.settings_page, 1);
            assert!(app.settings_content_focused(window, cx));
            window.focused(cx).expect("first page control")
        });

        // Tab and Up/Down both move through the page controls in order.
        shell.cx.simulate_keystrokes("tab");
        draw_settings(&mut shell);
        let tabbed_control = shell.cx.update(|window, cx| {
            let app = shell.app.read(cx);
            assert!(app.settings_content_focused(window, cx));
            let focused = window.focused(cx).expect("second page control");
            assert_ne!(focused, page_one_first);
            focused
        });
        shell.cx.simulate_keystrokes("shift-tab");
        draw_settings(&mut shell);
        shell.cx.update(|window, cx| {
            assert_eq!(window.focused(cx), Some(page_one_first.clone()));
        });
        shell.cx.simulate_keystrokes("down");
        draw_settings(&mut shell);
        shell.cx.update(|window, cx| {
            assert_eq!(window.focused(cx), Some(tabbed_control.clone()));
        });
        shell.cx.simulate_keystrokes("up");
        draw_settings(&mut shell);
        shell.cx.update(|window, cx| {
            assert_eq!(window.focused(cx), Some(page_one_first.clone()));
        });
        shell.cx.simulate_keystrokes("up");
        draw_settings(&mut shell);
        shell.cx.update(|window, cx| {
            assert_eq!(window.focused(cx), Some(page_one_first.clone()));
        });

        // Left returns to the sidebar; Enter opens the selected page again.
        shell.cx.simulate_keystrokes("left");
        draw_settings(&mut shell);
        shell.cx.update(|window, cx| {
            let app = shell.app.read(cx);
            assert_eq!(app.settings_nav, Some(1));
            assert!(app.settings_focus.is_focused(window));
        });
        shell.cx.simulate_keystrokes("enter");
        draw_settings(&mut shell);
        shell.cx.update(|window, cx| {
            let app = shell.app.read(cx);
            assert_eq!(app.settings_nav, None);
            assert!(app.settings_content_focused(window, cx));
        });

        // Tab past the last page enters that page's content.
        shell.cx.simulate_keystrokes("ctrl-1");
        draw_settings(&mut shell);
        shell.cx.simulate_keystrokes("tab");
        draw_settings(&mut shell);
        shell.cx.simulate_keystrokes("end");
        draw_settings(&mut shell);
        shell.cx.update(|_, cx| {
            assert_eq!(
                shell.app.read(cx).settings_nav,
                Some(crate::app::SETTINGS_PAGE_COUNT - 1)
            );
        });
        shell.cx.simulate_keystrokes("tab");
        draw_settings(&mut shell);
        shell.cx.update(|window, cx| {
            let app = shell.app.read(cx);
            assert_eq!(app.settings_nav, None);
            assert!(app.settings_content_focused(window, cx));
        });

        // Mouse selection still switches pages and leaves keyboard nav.
        shell.cx.simulate_keystrokes("ctrl-1");
        draw_settings(&mut shell);
        shell.cx.simulate_keystrokes("left");
        draw_settings(&mut shell);
        shell.cx.update(|_, cx| {
            assert_eq!(shell.app.read(cx).settings_nav, Some(0));
        });
        let card = shell
            .cx
            .debug_bounds("v1-settings-card")
            .expect("settings card bounds");
        let pos = gpui_kit::point(
            card.origin.x + gpui_kit::px(80.0),
            card.origin.y + gpui_kit::px(110.0),
        );
        shell.cx.simulate_click(pos, Default::default());
        draw_settings(&mut shell);
        assert!(
            shell
                .cx
                .debug_bounds("settings-terminal-title-buttons")
                .is_some(),
            "clicking the terminal page row shows the terminal page"
        );
        shell.cx.update(|_, cx| {
            let app = shell.app.read(cx);
            assert_eq!(app.settings_nav, None);
            assert!(app.settings_open);
        });

        // A filtered search sends Tab to the matching content, not the list.
        shell.cx.simulate_keystrokes("ctrl-1");
        draw_settings(&mut shell);
        shell.cx.simulate_input("SSH");
        draw_settings(&mut shell);
        shell.cx.simulate_keystrokes("tab");
        draw_settings(&mut shell);
        shell.cx.update(|window, cx| {
            let app = shell.app.read(cx);
            assert_eq!(
                app.settings_nav, None,
                "a filtered search tab goes to the matching content, not the page list"
            );
            assert!(app.settings_content_focused(window, cx));
        });

        // Enter reaches the selected control: the first Appearance control is
        // a dropdown, so Enter opens its popup instead of moving selection.
        shell.cx.simulate_keystrokes("ctrl-1");
        draw_settings(&mut shell);
        shell.cx.simulate_keystrokes("tab");
        draw_settings(&mut shell);
        shell.cx.simulate_keystrokes("right");
        draw_settings(&mut shell);
        shell.cx.update(|window, cx| {
            assert!(shell.app.read(cx).settings_content_focused(window, cx));
        });
        shell.cx.simulate_keystrokes("enter");
        draw_settings(&mut shell);
        shell.cx.update(|window, cx| {
            let app = shell.app.read(cx);
            assert!(app.settings_open);
            assert!(
                !app.settings_content_focused(window, cx),
                "Enter on the dropdown moves focus to its popup menu"
            );
        });
        // Arrow keys belong to the open popup menu, not the page list.
        shell.cx.simulate_keystrokes("down");
        draw_settings(&mut shell);
        shell.cx.update(|window, cx| {
            let app = shell.app.read(cx);
            assert_eq!(app.settings_nav, None);
            assert!(!app.settings_content_focused(window, cx));
        });
    }

    fn press_settings_key(shell: &mut TestShell<'_>, key: &str) {
        let os = shell.cx.update(|_, cx| cx.platform_info().os);
        let keystroke = gpui_kit::Keystroke::parse_with_os(key, os).unwrap();
        shell.cx.simulate_event(gpui_kit::KeyDownEvent {
            keystroke: keystroke.clone(),
            is_held: false,
            prefer_character_input: false,
        });
        shell.cx.simulate_event(gpui_kit::KeyUpEvent { keystroke });
        draw_settings(shell);
    }

    #[gpui_kit::test]
    fn settings_enter_toggles_focused_switch(cx: &mut TestAppContext) {
        let mut shell = open_shell(cx);
        shell.cx.update(|_, cx| {
            shell.app.update(cx, |app, _| {
                app.agents_scanning = true;
            });
        });
        shell.cx.update(|window, cx| {
            shell
                .app
                .update(cx, |app, cx| app.open_settings(window, cx));
        });
        draw_settings(&mut shell);
        // Editor page (index 2): first control is a dropdown, second a switch.
        shell.cx.simulate_keystrokes("ctrl-3");
        draw_settings(&mut shell);
        shell.cx.simulate_keystrokes("left");
        draw_settings(&mut shell);
        shell.cx.simulate_keystrokes("right");
        draw_settings(&mut shell);
        shell.cx.simulate_keystrokes("down");
        draw_settings(&mut shell);
        let focused = shell.cx.update(|window, cx| {
            let app = shell.app.read(cx);
            assert_eq!(app.settings_page, 2);
            assert!(app.settings_content_focused(window, cx));
            window.focused(cx).expect("switch control")
        });
        let before = shell.cx.update(|_, cx| cx.global::<Prefs>().preview_tabs);
        press_settings_key(&mut shell, "enter");
        shell.cx.update(|window, cx| {
            let app = shell.app.read(cx);
            assert_eq!(
                window.focused(cx),
                Some(focused.clone()),
                "Enter keeps focus on the switch"
            );
            assert_eq!(
                cx.global::<Prefs>().preview_tabs,
                !before,
                "Enter toggles the focused switch like a click"
            );
            assert!(app.settings_open);
        });
        // Toggle back so the shared prefs file keeps its original value.
        press_settings_key(&mut shell, "enter");
        shell.cx.update(|_, cx| {
            assert_eq!(cx.global::<Prefs>().preview_tabs, before);
        });
    }

    #[gpui_kit::test]
    fn clicking_the_zoomed_session_keeps_its_zoom(cx: &mut TestAppContext) {
        let mut shell = open_shell(cx);
        let workspace_a = shell.workspace_a.clone();
        let workspace_b = shell.workspace_b.clone();
        let mut layout_a = three_pane_layout();
        assert!(layout_a.toggle_zoom("tab1", "c"));
        layout_a.add_tab(TabLayout::new("tab2", "Tab 2", "d"));
        assert_eq!(layout_a.active_tab.as_deref(), Some("tab2"));
        set_layout(&mut shell, &workspace_a, layout_a.clone());

        let mut layout_b = Layout::new();
        layout_b.add_tab(TabLayout::new("tab-b", "Tab B", "x"));
        set_layout(&mut shell, &workspace_b, layout_b);

        let key = install_zoomed_dock(
            &mut shell,
            &workspace_a,
            "tab1",
            snapshot_for(&layout_a, "tab1", "a"),
            "c",
        );

        // Cross-tab: clicking c's session row keeps c zoomed and also survives
        // the subsequent render sync that reports c as the active pane.
        shell.cx.update(|window, cx| {
            shell.app.update(cx, |app, cx| {
                app.activate_session_pane(&workspace_a, "tab1", "c", window, cx);
            });
        });
        let synced = snapshot_for(&layout_a, "tab1", "c");
        shell.cx.update(|window, cx| {
            shell.app.update(cx, |app, cx| {
                app.pane_docks[&key].update(cx, |dock, cx| dock.sync(synced, window, cx));
                assert!(app.pane_docks[&key].read(cx).is_zoomed(cx));
                let layout = &app.spaces[&workspace_a].layout;
                assert_eq!(layout.active_tab.as_deref(), Some("tab1"));
                assert_eq!(
                    layout.tab("tab1").unwrap().active_pane.as_deref(),
                    Some("c")
                );
            });
        });

        // Same-tab: the layout's active pane can remain a while c is zoomed.
        // Clicking c must still keep the zoom.
        shell.cx.update(|_, cx| {
            shell.app.update(cx, |app, _| {
                let tab = app
                    .spaces
                    .get_mut(&workspace_a)
                    .unwrap()
                    .layout
                    .tab_mut("tab1")
                    .unwrap();
                tab.active_pane = Some("a".to_string());
                assert_eq!(tab.zoomed_pane(), Some("c"));
            });
        });
        shell.cx.update(|window, cx| {
            shell.app.update(cx, |app, cx| {
                app.activate_session_pane(&workspace_a, "tab1", "c", window, cx);
                assert!(app.pane_docks[&key].read(cx).is_zoomed(cx));
            });
        });

        // Cross-workspace: switching back to c from another workspace also
        // preserves the zoom on c.
        shell.cx.update(|_, cx| {
            shell.app.update(cx, |app, _| {
                app.active_ws = workspace_b.clone();
                assert!(app.workspaces.activate(&workspace_b));
            });
        });
        shell.cx.update(|window, cx| {
            shell.app.update(cx, |app, cx| {
                app.activate_session_pane(&workspace_a, "tab1", "c", window, cx);
                assert_eq!(app.active_ws, workspace_a);
                assert!(
                    app.pane_docks[&key].read(cx).is_zoomed(cx),
                    "clicking the zoomed session itself must keep its zoom in every scenario"
                );
                let layout = &app.spaces[&workspace_a].layout;
                assert_eq!(layout.active_tab.as_deref(), Some("tab1"));
                assert_eq!(
                    layout.tab("tab1").unwrap().active_pane.as_deref(),
                    Some("c")
                );
            });
        });
    }

    #[gpui_kit::test]
    fn local_add_workspace_uses_the_native_folder_picker(cx: &mut TestAppContext) {
        let shell = open_shell(cx);
        shell.cx.update(|window, cx| {
            shell.app.update(cx, |app, cx| {
                app.open_add_workspace(window, cx);
            });
        });

        // Cancelling the picker leaves the typed path untouched.
        shell.cx.update(|window, cx| {
            shell.app.update(cx, |app, cx| {
                let input = app.add_ws_input.clone().expect("add input");
                input.update(cx, |state, cx| state.set_value("typed", window, cx));
                app.pick_local_workspace_folder(window, cx);
            });
        });
        assert!(shell.cx.did_prompt_for_paths());
        shell.cx.simulate_path_prompt_response(|options| {
            assert!(!options.files);
            assert!(options.directories);
            assert!(!options.multiple);
            None
        });
        shell.cx.cx.run_until_parked();
        shell.cx.update(|_, cx| {
            let input = shell.app.read(cx).add_ws_input.clone().expect("add input");
            assert_eq!(input.read(cx).value().as_ref(), "typed");
        });

        // A chosen folder fills the field for confirmation.
        shell.cx.update(|window, cx| {
            shell.app.update(cx, |app, cx| {
                app.pick_local_workspace_folder(window, cx);
            });
        });
        assert!(shell.cx.did_prompt_for_paths());
        let chosen = shell._dirs[1].path().to_path_buf();
        let expected = chosen.clone();
        shell
            .cx
            .simulate_path_prompt_response(move |_| Some(vec![expected.clone()]));
        shell.cx.cx.run_until_parked();
        shell.cx.update(|_, cx| {
            let input = shell.app.read(cx).add_ws_input.clone().expect("add input");
            assert_eq!(
                input.read(cx).value().as_ref(),
                chosen.to_string_lossy().as_ref()
            );
        });
    }

    fn draw_command_palette_frame(shell: &mut TestShell<'_>) {
        shell.cx.run_until_parked();
        shell.cx.update(|window, cx| {
            window.draw(cx).clear(cx);
            window.simulate_next_frame(cx);
            window.draw(cx).clear(cx);
        });
        shell.cx.run_until_parked();
    }

    #[gpui_kit::test]
    fn closing_the_command_palette_plays_its_exit_transition_before_unmounting(
        cx: &mut TestAppContext,
    ) {
        let mut shell = open_shell(cx);
        shell.cx.update(|_, cx| cx.set_reduce_motion(false));
        shell.cx.update(|window, cx| {
            shell.app.update(cx, |app, cx| app.open_palette(window, cx));
        });
        draw_command_palette_frame(&mut shell);
        assert!(shell.cx.update(|_, cx| shell.app.read(cx).palette_active()));

        // Let the entrance settle at rest.
        shell
            .cx
            .background_executor
            .advance_clock(std::time::Duration::from_millis(260));
        draw_command_palette_frame(&mut shell);
        let resting_top = shell
            .cx
            .debug_bounds("v1-palette-inline-card")
            .expect("palette card painted")
            .top();

        shell.cx.update(|window, cx| {
            shell
                .app
                .update(cx, |app, cx| app.close_overlays(window, cx));
        });
        draw_command_palette_frame(&mut shell);
        // Logically closed, but the entity stays mounted to fade out.
        shell.cx.update(|_, cx| {
            let app = shell.app.read(cx);
            assert!(!app.palette_active());
            assert!(app.palette.is_some());
        });

        // Halfway through, the card is still mounted and sliding back toward
        // the window top, matching the dialog's SlideDown entrance.
        shell
            .cx
            .background_executor
            .advance_clock(std::time::Duration::from_millis(125));
        draw_command_palette_frame(&mut shell);
        shell.cx.update(|_, cx| {
            assert!(shell.app.read(cx).palette.is_some());
        });
        let halfway_top = shell
            .cx
            .debug_bounds("v1-palette-inline-card")
            .expect("closing card painted")
            .top();
        assert!(
            halfway_top < resting_top,
            "closing card should slide upward: resting {resting_top:?}, halfway {halfway_top:?}"
        );

        // Once the transition ends, the palette entity is released.
        shell
            .cx
            .background_executor
            .advance_clock(std::time::Duration::from_millis(140));
        draw_command_palette_frame(&mut shell);
        shell.cx.update(|_, cx| {
            assert!(shell.app.read(cx).palette.is_none());
        });
    }

    fn draw_settings(shell: &mut TestShell<'_>) {
        shell.cx.run_until_parked();
        shell.cx.update(|window, cx| {
            window.draw(cx).clear(cx);
            window.simulate_next_frame(cx);
            window.draw(cx).clear(cx);
            window.simulate_next_frame(cx);
            window.draw(cx).clear(cx);
        });
    }
}

#[cfg(test)]
mod overlay_tests {
    use super::{Overlay, SETTINGS_PAGE_COUNT, settings_page_shortcut};

    #[test]
    fn the_command_palette_is_inline_while_dialogs_keep_the_dialog_layer() {
        assert!(!Overlay::Palette.uses_dialog());
        assert!(Overlay::Settings.uses_dialog());
        assert!(Overlay::AddWorkspace.uses_dialog());
        assert!(Overlay::SshForm.uses_dialog());
        assert!(Overlay::Prompt.uses_dialog());
    }

    #[test]
    fn settings_page_shortcuts_use_ctrl_digits() {
        let stroke = |key: &str, control: bool, shift: bool| gpui_kit::Keystroke {
            modifiers: gpui_kit::Modifiers {
                control,
                shift,
                ..Default::default()
            },
            key: key.to_string(),
            key_char: None,
        };
        for index in 0..SETTINGS_PAGE_COUNT {
            assert_eq!(
                settings_page_shortcut(&stroke(&(index + 1).to_string(), true, false)),
                Some(index)
            );
        }
        assert_eq!(settings_page_shortcut(&stroke("9", true, false)), None);
        assert_eq!(settings_page_shortcut(&stroke("0", true, false)), None);
        assert_eq!(settings_page_shortcut(&stroke("1", false, false)), None);
        assert_eq!(settings_page_shortcut(&stroke("1", true, true)), None);
    }
}

fn overlay_title(overlay: Overlay) -> SharedString {
    match overlay {
        Overlay::Settings => tr("设置").into(),
        Overlay::Palette => SharedString::default(),
        Overlay::AddWorkspace => tr("添加工作区").into(),
        Overlay::SshForm => tr("连接 SSH").into(),
        Overlay::Prompt => SharedString::default(),
    }
}

fn overlay_width(overlay: Overlay) -> f32 {
    match overlay {
        Overlay::Settings => 900.0,
        Overlay::Palette => 560.0,
        Overlay::AddWorkspace => 560.0,
        Overlay::SshForm => 520.0,
        Overlay::Prompt => 520.0,
    }
}

/// The body of a shell overlay's dialog.
///
/// The dialog layer paints the scrim and the surface; this entity renders the
/// card itself. It observes the app, so a change to the overlay's state
/// (picker results, connection errors, a validation message) repaints the
/// card without rebuilding the whole window. Rendering goes back through
/// [`DeckApp::overlay_card`], which keeps every card's `cx.listener` wiring
/// and its state in one place.
struct OverlayContent {
    app: WeakEntity<DeckApp>,
    overlay: Overlay,
    /// Dropped with the card; the dialog layer owns one card per overlay.
    _observed: Option<Subscription>,
}

impl OverlayContent {
    fn new(app: WeakEntity<DeckApp>, overlay: Overlay, cx: &mut Context<Self>) -> Self {
        let observed = app
            .upgrade()
            .map(|app| cx.observe(&app, |_, _, cx| cx.notify()));
        Self {
            app,
            overlay,
            _observed: observed,
        }
    }
}

impl Render for OverlayContent {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let overlay = self.overlay;
        self.app
            .update(cx, |this, cx| this.overlay_card(overlay, window, cx))
            .unwrap_or_else(|_| div().into_any_element())
    }
}

impl DeckApp {
    fn title_bar(&self, window: &Window, cx: &Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let muted = theme.muted_foreground;
        let primary = theme.primary;
        let border = theme.border;
        let bg = theme.title_bar;
        let current = self
            .workspaces
            .get(&self.active_ws)
            .map(|workspace| workspace.root_display())
            .unwrap_or_default();
        let sidebar_toggle = Button::new("v1-sidebar-toggle")
            .ghost()
            .xsmall()
            .icon(if self.sidebar_collapsed {
                IconName::PanelLeftOpen
            } else {
                IconName::PanelLeftClose
            })
            .tooltip(tr("折叠 / 展开工作区侧栏（Ctrl+Shift+B）"))
            .on_click(cx.listener(|this, _, _window, cx| {
                this.sidebar_collapsed = !this.sidebar_collapsed;
                cx.notify();
            }));

        // The window buttons are plain control areas: on Windows the OS
        // answers HTCLOSE / HTMINBUTTON / HTMAXBUTTON, which preserves snap
        // layouts and the close-request hook. Other platforms get a click.
        let hover_fg = theme.foreground;
        let hover_bg = theme.secondary;
        let danger = theme.danger;
        let danger_fg = theme.danger_foreground;
        let minimize = div()
            .id("v1-window-minimize")
            .flex()
            .items_center()
            .justify_center()
            .w(px(46.0))
            .h_full()
            .window_control_area(gpui_kit::WindowControlArea::Min)
            .text_color(muted)
            .hover(move |s| s.bg(hover_bg).text_color(hover_fg))
            .when(!cfg!(target_os = "windows"), |this| {
                this.on_click(|_, window, _| window.minimize_window())
            })
            .child(Icon::new(IconName::WindowMinimize).small());
        let maximize = div()
            .id("v1-window-maximize")
            .flex()
            .items_center()
            .justify_center()
            .w(px(46.0))
            .h_full()
            .window_control_area(gpui_kit::WindowControlArea::Max)
            .text_color(muted)
            .hover(move |s| s.bg(hover_bg).text_color(hover_fg))
            .when(!cfg!(target_os = "windows"), |this| {
                this.on_click(|_, window, _| window.zoom_window())
            })
            .child(
                Icon::new(if window.is_maximized() {
                    IconName::WindowRestore
                } else {
                    IconName::WindowMaximize
                })
                .small(),
            );
        let close = div()
            .id("v1-window-close")
            .flex()
            .items_center()
            .justify_center()
            .w(px(46.0))
            .h_full()
            .window_control_area(gpui_kit::WindowControlArea::Close)
            .text_color(muted)
            .hover(move |s| s.bg(danger).text_color(danger_fg))
            .when(!cfg!(target_os = "windows"), |this| {
                this.on_click(|_, window, _| window.remove_window())
            })
            .child(Icon::new(IconName::WindowClose).small());

        // ELY-style top bar: the tab strip carries only tabs; every action
        // lives here. Only the empty middle is a caption area (`HTCAPTION` on
        // Windows), so the window drags there while the button groups stay
        // ordinary client hits. `TitleBar` cannot do this: its drag area wraps
        // the children and swallows every press, and `start_window_move` is a
        // no-op on Windows.
        div()
            .id("v1-title-bar")
            .relative()
            .flex()
            .items_center()
            .h(px(TITLEBAR_HEIGHT))
            .w_full()
            .flex_shrink_0()
            .bg(bg)
            .border_b_1()
            .border_color(border)
            .child(
                h_flex()
                    .relative()
                    .h_full()
                    .w_full()
                    .items_center()
                    .gap_1()
                    .pl_2()
                    // macOS draws its traffic lights at the leading edge.
                    .when(cfg!(target_os = "macos"), |this| this.pl(px(80.0)))
                    // The brand, path and empty middle are the only caption
                    // area. Windows answers HTCAPTION for this hitbox alone,
                    // so the window drags here while the button groups stay
                    // clickable client area. (`Window::start_window_move` is a
                    // no-op on Windows, and a Drag area over the whole bar
                    // would swallow the buttons' presses.)
                    .child(
                        div()
                            .id("v1-title-drag")
                            .flex()
                            .flex_1()
                            .h_full()
                            .items_center()
                            .gap_1()
                            .window_control_area(gpui_kit::WindowControlArea::Drag)
                            .child(img(APP_LOGO.clone()).flex_shrink_0().size(px(16.0)))
                            .child(Label::new("CobDeck").text_xs().font_semibold())
                            .children(
                                self.active_host.as_ref().map(|host| {
                                    Label::new(host.label()).text_xs().text_color(primary)
                                }),
                            )
                            .child(Label::new(current).text_xs().text_color(muted)),
                    )
                    .child(
                        h_flex()
                            .occlude()
                            .h_full()
                            .gap_1()
                            .items_center()
                            .child(
                                Button::new("v1-palette")
                                    .ghost()
                                    .xsmall()
                                    .icon(IconName::Command)
                                    .tooltip(tr("命令面板（Ctrl+Shift+P）"))
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.open_palette(window, cx);
                                    })),
                            )
                            .child(sidebar_toggle)
                            .child(
                                Button::new("v1-dock-toggle")
                                    .ghost()
                                    .xsmall()
                                    .icon(if self.tool_visible {
                                        IconName::PanelRightClose
                                    } else {
                                        IconName::PanelRightOpen
                                    })
                                    .tooltip(tr("显示 / 隐藏右侧面板（Ctrl+Shift+E）"))
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.toggle_tool_dock(window, cx);
                                    })),
                            )
                            .child(
                                Button::new("v1-settings")
                                    .ghost()
                                    .xsmall()
                                    .icon(IconName::Settings)
                                    .tooltip(tr("设置（Ctrl+,）"))
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.open_settings(window, cx);
                                    })),
                            ),
                    )
                    // macOS draws its own traffic lights; the other platforms
                    // get the three window buttons here.
                    .when(!cfg!(target_os = "macos"), |this| {
                        this.child(div().w(px(8.0))).child(
                            h_flex()
                                .occlude()
                                .h_full()
                                .items_center()
                                .child(minimize)
                                .child(maximize)
                                .child(close),
                        )
                    }),
            )
    }

    /// The grouped workspace rows of the active host. The model normalizes the
    /// top level to ungrouped workspaces followed by groups; group members are
    /// flattened below their group so every row can be its own drop target.
    fn workspace_rows(
        &self,
        nested_under_host: bool,
        enabled: bool,
        cx: &mut Context<Self>,
    ) -> Vec<SidebarRow> {
        let host = self.active_host_id();
        let mut rows = Vec::new();
        for node in self.workspaces.sidebar_nodes().to_vec() {
            match node {
                SidebarNode::Workspace { id } => {
                    if self.hidden_workspaces.contains(&id) {
                        continue;
                    }
                    if let Some(workspace) = self.workspaces.get(&id) {
                        rows.push(self.workspace_sidebar_row(
                            workspace.id.clone(),
                            workspace.name.clone(),
                            false,
                            nested_under_host,
                            host.clone(),
                            enabled,
                            cx,
                        ));
                    }
                }
                SidebarNode::Group { id } => {
                    let Some(group) = self.workspaces.group(&id) else {
                        continue;
                    };
                    let name = group.name.clone();
                    let drag_label = name.clone();
                    let collapsed = group.collapsed;
                    let members: Vec<String> = group.members().to_vec();
                    let children: Vec<SidebarRow> = members
                        .iter()
                        .filter(|member| !self.hidden_workspaces.contains(*member))
                        .filter_map(|member| {
                            self.workspaces.get(member).map(|workspace| {
                                self.workspace_sidebar_row(
                                    workspace.id.clone(),
                                    workspace.name.clone(),
                                    true,
                                    nested_under_host,
                                    host.clone(),
                                    enabled,
                                    cx,
                                )
                            })
                        })
                        .collect();
                    // A group whose every member moved out has nothing to
                    // show in this window; an empty group is still listed so
                    // it can receive a new workspace.
                    if !members.is_empty() && children.is_empty() {
                        continue;
                    }
                    let weak = cx.entity().downgrade();
                    let group_id = id.clone();
                    let toggle_weak = weak.clone();
                    let toggle_id = id.clone();
                    let toggle_host = host.clone();
                    let group_indent =
                        sidebar_row_indent(self.sidebar_collapsed, nested_under_host, false);
                    let item = SidebarMenuItem::new(name)
                        .icon(group_sidebar_icon(self.sidebar_collapsed))
                        .when(group_indent > 0.0, |item| item.pl(px(group_indent)))
                        .suffix(move |_, _| {
                            h_flex()
                                .gap_1()
                                .items_center()
                                .child(Label::new(members.len().to_string()).text_xs())
                                .child(Icon::new(if collapsed {
                                    IconName::ChevronRight
                                } else {
                                    IconName::ChevronDown
                                }))
                        })
                        .on_click(move |_, _, cx| {
                            let _ = toggle_weak.update(cx, |this, cx| {
                                this.toggle_group_collapsed_on_host(
                                    toggle_host.as_deref(),
                                    &toggle_id,
                                    cx,
                                );
                            });
                        })
                        .context_menu(move |menu, _window, _cx| {
                            let mut menu = menu;
                            {
                                let weak = weak.clone();
                                let id = group_id.clone();
                                menu = menu.item(menu_action(
                                    tr("重命名分组…"),
                                    true,
                                    move |window, cx| {
                                        let weak = weak.clone();
                                        let id = id.clone();
                                        window.defer(cx, move |window, cx| {
                                            let _ = weak.update(cx, |this, cx| {
                                                this.begin_rename_group(&id, window, cx);
                                            });
                                        });
                                    },
                                ));
                            }
                            {
                                let weak = weak.clone();
                                let id = group_id.clone();
                                menu = menu.item(menu_action(
                                    tr("新建工作区…"),
                                    true,
                                    move |window, cx| {
                                        let weak = weak.clone();
                                        let id = id.clone();
                                        window.defer(cx, move |window, cx| {
                                            let _ = weak.update(cx, |this, cx| {
                                                this.open_add_workspace_in_group(&id, window, cx);
                                            });
                                        });
                                    },
                                ));
                            }
                            menu = menu.item(PopupMenuItem::separator());
                            {
                                let weak = weak.clone();
                                let id = group_id.clone();
                                menu = menu.item(menu_action(
                                    tr("解散分组"),
                                    true,
                                    move |window, cx| {
                                        let weak = weak.clone();
                                        let id = id.clone();
                                        window.defer(cx, move |_window, cx| {
                                            let _ = weak.update(cx, |this, cx| {
                                                this.dissolve_group(&id, cx);
                                            });
                                        });
                                    },
                                ));
                            }
                            menu
                        });
                    let target = SidebarRowTarget::Group {
                        host: host.clone(),
                        id: id.clone(),
                    };
                    let preview = self.sidebar_row_preview_for(&target, cx);
                    rows.push(SidebarRow::draggable(
                        item,
                        SidebarRowDrag::Group {
                            host: host.clone(),
                            id,
                            label: drag_label,
                        },
                        target,
                        preview,
                    ));
                    if !collapsed {
                        rows.extend(children);
                    }
                }
            }
        }
        rows
    }

    /// A background host's grouped workspaces. They remain navigable and can
    /// be reordered on that host's own workspace file without switching it to
    /// the foreground.
    fn background_workspace_rows(
        &self,
        host_id: &str,
        workspaces: &WorkspaceSet,
        hidden: Option<&HashSet<String>>,
        enabled: bool,
        cx: &mut Context<Self>,
    ) -> Vec<SidebarRow> {
        let host = Some(host_id.to_string());
        let is_hidden = |id: &str| hidden.is_some_and(|hidden| hidden.contains(id));
        let mut rows = Vec::new();
        for node in workspaces.sidebar_nodes().to_vec() {
            match node {
                SidebarNode::Workspace { id } => {
                    if is_hidden(&id) {
                        continue;
                    }
                    let Some(workspace) = workspaces.get(&id) else {
                        continue;
                    };
                    let ws_id = workspace.id.clone();
                    let drag_label = workspace.name.clone();
                    let click_id = ws_id.clone();
                    let click_host = host_id.to_string();
                    let indicator = self.background_workspace_indicator(host_id, &ws_id, cx);
                    let indent = sidebar_row_indent(self.sidebar_collapsed, true, false);
                    let mut item = SidebarMenuItem::new(workspace.name.clone())
                        .when(indent > 0.0, |item| item.pl(px(indent)));
                    if !enabled {
                        item = item.disable(true);
                    }
                    item = style_workspace_sidebar_item(item, self.sidebar_collapsed, false);
                    if let Some(indicator) = indicator {
                        item = with_background_status_dot(item, indicator, cx);
                    }
                    let item = item.on_click(cx.listener(move |this, _, window, cx| {
                        if !enabled {
                            return;
                        }
                        this.open_workspace_on_host(&click_host, &click_id, window, cx);
                    }));
                    let target = SidebarRowTarget::Workspace {
                        host: host.clone(),
                        id: ws_id.clone(),
                    };
                    let preview = self.sidebar_row_preview_for(&target, cx);
                    rows.push(
                        SidebarRow::draggable(
                            item,
                            SidebarRowDrag::Workspace {
                                host: host.clone(),
                                id: ws_id,
                                label: drag_label,
                            },
                            target,
                            preview,
                        )
                        .with_status_lamp(indicator.map(|indicator| {
                            SidebarStatusLamp {
                                indicator,
                                mark: None,
                            }
                        })),
                    );
                }
                SidebarNode::Group { id } => {
                    let Some(group) = workspaces.group(&id) else {
                        continue;
                    };
                    let visible_members: Vec<String> = group
                        .members()
                        .iter()
                        .filter(|member| !is_hidden(member))
                        .cloned()
                        .collect();
                    if !group.members().is_empty() && visible_members.is_empty() {
                        continue;
                    }
                    let collapsed = group.collapsed;
                    let member_count = group.members().len();
                    let drag_label = group.name.clone();
                    let toggle_host = host_id.to_string();
                    let toggle_id = id.clone();
                    let indent = sidebar_row_indent(self.sidebar_collapsed, true, false);
                    let item = SidebarMenuItem::new(group.name.clone())
                        .icon(group_sidebar_icon(self.sidebar_collapsed))
                        .when(indent > 0.0, |item| item.pl(px(indent)))
                        .suffix(move |_, _| {
                            h_flex()
                                .gap_1()
                                .items_center()
                                .child(Label::new(member_count.to_string()).text_xs())
                                .child(Icon::new(if collapsed {
                                    IconName::ChevronRight
                                } else {
                                    IconName::ChevronDown
                                }))
                        })
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.toggle_group_collapsed_on_host(Some(&toggle_host), &toggle_id, cx);
                        }));
                    let target = SidebarRowTarget::Group {
                        host: host.clone(),
                        id: id.clone(),
                    };
                    let preview = self.sidebar_row_preview_for(&target, cx);
                    rows.push(SidebarRow::draggable(
                        item,
                        SidebarRowDrag::Group {
                            host: host.clone(),
                            id: id.clone(),
                            label: drag_label,
                        },
                        target,
                        preview,
                    ));
                    if !collapsed {
                        for member in visible_members {
                            let Some(workspace) = workspaces.get(&member) else {
                                continue;
                            };
                            let ws_id = workspace.id.clone();
                            let drag_label = workspace.name.clone();
                            let click_id = ws_id.clone();
                            let click_host = host_id.to_string();
                            let indicator =
                                self.background_workspace_indicator(host_id, &ws_id, cx);
                            let indent = sidebar_row_indent(self.sidebar_collapsed, true, true);
                            let mut item = SidebarMenuItem::new(workspace.name.clone())
                                .when(indent > 0.0, |item| item.pl(px(indent)));
                            if !enabled {
                                item = item.disable(true);
                            }
                            item =
                                style_workspace_sidebar_item(item, self.sidebar_collapsed, false);
                            if let Some(indicator) = indicator {
                                item = with_background_status_dot(item, indicator, cx);
                            }
                            let item = item.on_click(cx.listener(move |this, _, window, cx| {
                                if !enabled {
                                    return;
                                }
                                this.open_workspace_on_host(&click_host, &click_id, window, cx);
                            }));
                            let target = SidebarRowTarget::Workspace {
                                host: host.clone(),
                                id: ws_id.clone(),
                            };
                            let preview = self.sidebar_row_preview_for(&target, cx);
                            rows.push(
                                SidebarRow::draggable(
                                    item,
                                    SidebarRowDrag::Workspace {
                                        host: host.clone(),
                                        id: ws_id,
                                        label: drag_label,
                                    },
                                    target,
                                    preview,
                                )
                                .with_status_lamp(indicator.map(
                                    |indicator| SidebarStatusLamp {
                                        indicator,
                                        mark: None,
                                    },
                                )),
                            );
                        }
                    }
                }
            }
        }
        rows
    }

    /// Terminal sessions in the active workspace, or across every live
    /// workspace on this host when the session-area menu widens the scope.
    /// Plain terminals stay hidden until their workspace opts in, matching 0.1.
    fn session_sidebar_rows(&self, cx: &mut Context<Self>) -> Vec<SessionSidebarItem> {
        self.session_sidebar_rows_for_mode(self.session_sort_mode, cx)
    }

    fn session_sidebar_rows_for_mode(
        &self,
        sort_mode: SessionSortMode,
        cx: &mut Context<Self>,
    ) -> Vec<SessionSidebarItem> {
        let workspace_ids = session_workspace_ids(
            self.sessions_show_all,
            &self.active_ws,
            self.workspaces
                .workspaces()
                .iter()
                .map(|workspace| workspace.id.clone()),
            &self.hidden_workspaces,
        );
        let mut rows = Vec::new();
        let mut has_terminal_panes = false;
        for workspace_id in workspace_ids {
            let Some(workspace) = self.workspaces.get(&workspace_id) else {
                continue;
            };
            let show_terminals = workspace.show_terminals;
            let workspace_name = workspace.name.clone();
            let Some(space) = self.spaces.get(&workspace_id) else {
                continue;
            };
            let active_tab = space.layout.active_tab.as_deref();
            let workspace_row_start = rows.len();
            for (tab_index, tab) in space.layout.tabs.iter().enumerate() {
                for pane_id in tab.leaves() {
                    let Some(terminal) = space
                        .panes
                        .get(pane_id)
                        .and_then(PaneItem::terminal)
                        .cloned()
                    else {
                        continue;
                    };
                    has_terminal_panes = true;
                    let pane_status = terminal.read(cx).status();
                    let has_agent = pane_status.agent.is_some();
                    if !sidebar_session_visible(show_terminals, has_agent) {
                        continue;
                    }
                    let title = sidebar_session_label(
                        pane_status.agent.as_deref(),
                        terminal.read(cx).session_title().as_deref(),
                        terminal.read(cx).title().as_ref(),
                    );
                    let label = if self.sessions_show_all {
                        SharedString::from(format!("{title}  ·  {workspace_name}"))
                    } else {
                        SharedString::from(title.clone())
                    };
                    let indicator = status::session_indicator(
                        has_agent,
                        pane_status.status,
                        pane_status.finished_unread && !pane_status.visible,
                    );
                    let active_workspace = workspace_id == self.active_ws;
                    let active = active_workspace
                        && active_tab == Some(tab.id.as_str())
                        && tab.active_pane.as_deref() == Some(pane_id);
                    let tab_id = tab.id.clone();
                    let owned_pane_id = pane_id.to_string();
                    let click_workspace = workspace_id.clone();
                    let activate_pane = owned_pane_id.clone();
                    let session_identity = session_identity_icon(pane_status.agent_id.as_deref());
                    let mut item = SidebarMenuItem::new(label)
                        .active(active)
                        .icon(session_identity.clone().xsmall())
                        .on_click(cx.listener(move |this, _, window, cx| {
                            this.activate_session_pane(
                                &click_workspace,
                                &tab_id,
                                &activate_pane,
                                window,
                                cx,
                            );
                        }));
                    let mark = indicator.and_then(|indicator| {
                        self.mark_parts(&self.session_marks, &owned_pane_id, indicator, cx)
                    });
                    match mark.clone() {
                        Some((mark, spec, animate)) => {
                            let position = SharedString::from((tab_index + 1).to_string());
                            let muted = cx.theme().muted_foreground;
                            item = item.suffix(move |_, cx| {
                                mark.update(cx, |view, cx| view.set(spec, animate, cx));
                                h_flex()
                                    .gap_1()
                                    .items_center()
                                    .child(Label::new(position.clone()).text_xs().text_color(muted))
                                    .child(mark.clone())
                                    .into_any_element()
                            });
                        }
                        None => {
                            let position = SharedString::from((tab_index + 1).to_string());
                            let muted = cx.theme().muted_foreground;
                            item = item.suffix(move |_, _| {
                                h_flex()
                                    .items_center()
                                    .child(Label::new(position.clone()).text_xs().text_color(muted))
                                    .into_any_element()
                            });
                        }
                    }
                    if active_workspace {
                        let close_weak = cx.entity().downgrade();
                        let close_pane = owned_pane_id.clone();
                        item = item.context_menu(move |menu, _window, _cx| {
                            let weak = close_weak.clone();
                            let pane_id = close_pane.clone();
                            menu.item(menu_action(tr("关闭会话"), true, move |window, cx| {
                                let weak = weak.clone();
                                let pane_id = pane_id.clone();
                                window.defer(cx, move |window, cx| {
                                    let _ = weak.update(cx, |this, cx| {
                                        this.close_session_pane(&pane_id, window, cx);
                                    });
                                });
                            }))
                        });
                    }
                    let mut session_item = SessionSidebarItem::new(
                        item,
                        workspace_id.clone(),
                        owned_pane_id.clone(),
                        indicator,
                        mark,
                    );
                    if sort_mode == SessionSortMode::Default {
                        let target = SidebarRowTarget::Session {
                            workspace_id: workspace_id.clone(),
                            pane_id: owned_pane_id.clone(),
                        };
                        let preview = self.sidebar_row_preview_for(&target, cx);
                        session_item = session_item.draggable(
                            SidebarRowDrag::Session {
                                workspace_id: workspace_id.clone(),
                                pane_id: owned_pane_id,
                                label: title,
                            },
                            target,
                            preview,
                            cx.entity().downgrade(),
                        );
                    }
                    rows.push(session_item);
                }
            }

            let session_order = workspace.session_order();
            if !session_order.is_empty() {
                rows[workspace_row_start..].sort_by_key(|item| {
                    item.pane_id
                        .as_ref()
                        .and_then(|pane_id| session_order.iter().position(|id| id == pane_id))
                        .unwrap_or(usize::MAX)
                });
            }
        }
        sort_session_rows(
            &mut rows,
            sort_mode,
            &self.session_manual_order,
            SessionSidebarItem::key,
            SessionSidebarItem::priority_rank,
        );
        if rows.is_empty() && !has_terminal_panes {
            rows.push(SessionSidebarItem::placeholder(
                SidebarMenuItem::new(tr("暂无会话")).disable(true),
            ));
        }
        rows
    }

    fn sidebar(&self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let muted = cx.theme().muted_foreground;
        // A multi-host window lists a row per host with its workspaces
        // beneath; with one host the original grouped list is unchanged.
        let rows: Vec<SidebarRow> = if self.host_order.len() > 1 {
            self.host_sidebar_rows(cx)
        } else {
            self.workspace_rows(false, !self.is_remote() || self.remote_connected(), cx)
        };

        let menu_weak = cx.entity().downgrade();
        let header_weak = menu_weak.clone();
        let blank_weak = menu_weak;
        let section_app = cx.entity().downgrade();
        // The header occupies the tab strip's band. `Sidebar` pads its header
        // slot above the list, so this wrapper cancels that padding and the
        // header inside it is inset by the strip's own margins: a hovered tab
        // highlights 28px of the 36px strip, and the workspace header fills the
        // same box so both controls light up the same size.
        let resize_handle = resize_handle("v1-sidebar-resize", Axis::Horizontal)
            .inside(HandleEdge::Trailing)
            .on_drag(SidebarDrag, move |_drag, _, _, cx| {
                cx.new(|_| ResizeDragGhost)
            })
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(|this, _, _, cx| {
                    this.persist_layouts(cx);
                    cx.notify();
                }),
            )
            .on_mouse_up_out(
                MouseButton::Left,
                cx.listener(|this, _, _, cx| {
                    this.persist_layouts(cx);
                    cx.notify();
                }),
            );
        // The product entry rule puts SSH in the workspace header `+` menu and
        // in the workspace list's blank-area right-click menu, with the
        // command palette as the third path (CLAUDE.md, "SSH entry").
        h_flex()
            .relative()
            .h_full()
            .flex_shrink_0()
            .context_menu(move |menu, _window, _cx| workspace_area_menu(menu, blank_weak.clone()))
            .child(
                Sidebar::<SidebarSections>::new("v1-workspaces")
                    .collapsible(SidebarCollapsible::Icon)
                    .collapsed(self.sidebar_collapsed)
                    .w(px(self.sidebar_width))
                    // Keep the header's vertical rhythm in the icon rail, but
                    // drop only the label. The section height reserves the
                    // rail's extra list padding so this cannot add a scrollbar.
                    .header(workspace_sidebar_header(
                        self.sidebar_collapsed,
                        header_weak,
                        muted,
                    ))
                    .child(SidebarSections {
                        workspace_rows: rows,
                        session_rows: self.session_sidebar_rows(cx),
                        workspace_ratio: cx.global::<Prefs>().sidebar_workspaces_ratio,
                        collapsed: self.sidebar_collapsed,
                        sessions_show_all: self.sessions_show_all,
                        show_terminals: self
                            .workspaces
                            .get(&self.active_ws)
                            .is_some_and(|workspace| workspace.show_terminals),
                        session_sort_mode: self.session_sort_mode,
                        app: section_app,
                    }),
            )
            .children((!self.sidebar_collapsed).then_some(resize_handle))
    }

    /// One workspace row, with the actions that manage it. A member row inside
    /// a group offers "move out"; an ungrouped row offers every group.
    fn workspace_sidebar_row(
        &self,
        id: String,
        name: String,
        in_group: bool,
        nested_under_host: bool,
        host: Option<String>,
        enabled: bool,
        cx: &mut Context<Self>,
    ) -> SidebarRow {
        let active = id == self.active_ws;
        let closed = self.workspaces.get(&id).is_some_and(Workspace::is_closed);
        let drag_label = name.clone();
        let indicator = self
            .spaces
            .get(&id)
            .and_then(|space| self.space_indicator(space, cx));
        let mark = indicator
            .and_then(|indicator| self.mark_parts(&self.workspace_marks, &id, indicator, cx));
        let weak = cx.entity().downgrade();
        let activate_id = id.clone();
        let indent = sidebar_row_indent(self.sidebar_collapsed, nested_under_host, in_group);
        let mut item = SidebarMenuItem::new(name)
            .active(active)
            .when(indent > 0.0, |item| item.pl(px(indent)));
        if !enabled {
            item = item.disable(true);
        }
        item = item.on_click(cx.listener(move |this, _, window, cx| {
            if !enabled {
                return;
            }
            this.activate_workspace(&activate_id, window, cx);
        }));
        item = style_workspace_sidebar_item(item, self.sidebar_collapsed, active);
        if closed && indicator.is_none() && !self.sidebar_collapsed {
            let muted = cx.theme().muted_foreground;
            item = item.suffix(move |_, _| {
                Label::new(tr("已关闭"))
                    .text_xs()
                    .text_color(muted)
                    .into_any_element()
            });
        }
        if let Some(indicator) = indicator {
            let fallback = indicator_color(cx, indicator.tone);
            match mark.clone() {
                Some((mark, spec, animate)) => {
                    // `suffix` takes an `Fn`, so the element is built on each
                    // call instead of moving one captured element out.
                    item = item.suffix(move |_, cx| {
                        mark.update(cx, |view, cx| view.set(spec, animate, cx));
                        div().flex_shrink_0().child(mark.clone()).into_any_element()
                    });
                }
                None => {
                    let outline = cx.theme().background;
                    item = item.suffix(move |_, _| {
                        div()
                            .size(px(STATUS_MARK_DIAMETER))
                            .rounded_full()
                            .bg(fallback)
                            .border_1()
                            .border_color(outline)
                            .into_any_element()
                    });
                }
            }
        }
        let status_lamp = indicator.map(|indicator| SidebarStatusLamp {
            indicator,
            mark: mark.clone(),
        });
        let groups: Vec<(String, String)> = self
            .workspaces
            .groups()
            .iter()
            .map(|group| (group.id.clone(), group.name.clone()))
            .collect();
        let current_group = self.workspaces.group_of(&id).map(str::to_string);
        let visible_count = self
            .workspaces
            .workspaces()
            .iter()
            .filter(|workspace| !self.hidden_workspaces.contains(&workspace.id))
            .count();
        let can_pop_out = visible_count > 1;
        let show_terminals = self
            .workspaces
            .get(&id)
            .is_some_and(|workspace| workspace.show_terminals);
        let row_id = id.clone();
        item = item.context_menu(move |menu, _window, _cx| {
            let mut menu = menu;
            {
                let weak = weak.clone();
                let id = id.clone();
                menu = menu.item(
                    menu_action(tr("显示终端"), true, move |window, cx| {
                        let weak = weak.clone();
                        let id = id.clone();
                        window.defer(cx, move |_window, cx| {
                            let _ = weak.update(cx, |this, cx| {
                                this.toggle_workspace_terminals(&id, cx);
                            });
                        });
                    })
                    .checked(show_terminals),
                );
            }
            menu = menu.item(PopupMenuItem::separator());
            {
                let weak = weak.clone();
                let id = id.clone();
                menu = menu.item(menu_action(tr("重命名…"), true, move |window, cx| {
                    let weak = weak.clone();
                    let id = id.clone();
                    window.defer(cx, move |window, cx| {
                        let _ = weak.update(cx, |this, cx| {
                            this.begin_rename_workspace(&id, window, cx);
                        });
                    });
                }));
            }
            menu = menu.item(PopupMenuItem::separator());
            {
                let weak = weak.clone();
                let id = id.clone();
                menu = menu.item(menu_action(
                    tr("新建分组并移入…"),
                    true,
                    move |window, cx| {
                        let weak = weak.clone();
                        let id = id.clone();
                        window.defer(cx, move |window, cx| {
                            let _ = weak.update(cx, |this, cx| {
                                this.begin_new_group(Some(id.clone()), window, cx);
                            });
                        });
                    },
                ));
            }
            for (group_id, group_name) in &groups {
                if current_group.as_deref() == Some(group_id.as_str()) {
                    continue;
                }
                let weak = weak.clone();
                let id = id.clone();
                let group_id = group_id.clone();
                menu = menu.item(menu_action(
                    SharedString::from(tr_args(
                        "移入分组「{group_name}」",
                        &[("group_name", group_name.clone())],
                    )),
                    true,
                    move |window, cx| {
                        let weak = weak.clone();
                        let id = id.clone();
                        let group_id = group_id.clone();
                        window.defer(cx, move |_window, cx| {
                            let _ = weak.update(cx, |this, cx| {
                                this.move_workspace_to_group(&id, &group_id, cx);
                            });
                        });
                    },
                ));
            }
            if in_group {
                let weak = weak.clone();
                let id = id.clone();
                menu = menu.item(menu_action(tr("移出分组"), true, move |window, cx| {
                    let weak = weak.clone();
                    let id = id.clone();
                    window.defer(cx, move |_window, cx| {
                        let _ = weak.update(cx, |this, cx| {
                            this.move_workspace_out_of_group(&id, cx);
                        });
                    });
                }));
            }
            menu = menu.item(PopupMenuItem::separator());
            {
                let weak = weak.clone();
                let id = id.clone();
                menu = menu.item(menu_action(
                    tr("移动到新窗口"),
                    can_pop_out,
                    move |window, cx| {
                        let weak = weak.clone();
                        let id = id.clone();
                        window.defer(cx, move |window, cx| {
                            let _ = weak.update(cx, |this, cx| {
                                this.pop_out_workspace(&id, window, cx);
                            });
                        });
                    },
                ));
            }
            {
                let weak = weak.clone();
                let id = id.clone();
                let label = if closed {
                    tr("打开工作区")
                } else {
                    tr("关闭工作区")
                };
                menu = menu.item(menu_action(label, true, move |window, cx| {
                    let weak = weak.clone();
                    let id = id.clone();
                    window.defer(cx, move |window, cx| {
                        let _ = weak.update(cx, |this, cx| {
                            this.close_workspace(&id, window, cx);
                        });
                    });
                }));
            }
            {
                let weak = weak.clone();
                let id = id.clone();
                menu = menu.item(menu_action(
                    tr("删除工作区…"),
                    visible_count > 1,
                    move |window, cx| {
                        let weak = weak.clone();
                        let id = id.clone();
                        window.defer(cx, move |window, cx| {
                            let _ = weak.update(cx, |this, cx| {
                                this.request_remove_workspace(&id, window, cx);
                            });
                        });
                    },
                ));
            }
            menu
        });
        let target = SidebarRowTarget::Workspace {
            host: host.clone(),
            id: row_id.clone(),
        };
        let preview = self.sidebar_row_preview_for(&target, cx);
        SidebarRow::draggable(
            item,
            SidebarRowDrag::Workspace {
                host,
                id: row_id,
                label: drag_label,
            },
            target,
            preview,
        )
        .with_status_lamp(status_lamp)
    }

    fn tab_bar(&self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let drag_clear_owner = cx.entity().downgrade();
        let pane_drop_tab_owner = cx.entity().downgrade();
        let bg = cx.theme().tab_bar;
        let border = cx.theme().border;
        let muted = cx.theme().muted_foreground;
        let active_index = self
            .current_space()
            .and_then(|space| {
                let active = space.layout.active_tab.as_deref()?;
                space.layout.tabs.iter().position(|tab| tab.id == active)
            })
            .unwrap_or(0);
        let tab_count = self
            .current_space()
            .map_or(0, |space| space.layout.tabs.len());
        let pane_tab_drop = self.pane_tab_drop.clone().filter(|_| cx.has_active_drag());

        let tabs: Vec<Tab> = self
            .current_space()
            .map(|space| {
                space
                    .layout
                    .tabs
                    .iter()
                    .enumerate()
                    .map(|(index, tab)| {
                        let dirty = tab.leaves().into_iter().any(|pane_id| {
                            space
                                .panes
                                .get(pane_id)
                                .is_some_and(|pane| pane.is_dirty(cx))
                        });
                        let preview = space.is_preview_tab(&tab.id);
                        let zoom_badge = tab.zoomed_pane().is_some().then(|| {
                            div()
                                .flex_none()
                                .flex()
                                .items_center()
                                .justify_center()
                                .size(px(18.0))
                                .rounded(cx.theme().radius)
                                .bg(cx.theme().primary)
                                .text_color(cx.theme().primary_foreground)
                                .text_size(px(12.0))
                                .font_weight(gpui_kit::FontWeight::BOLD)
                                .child("Z")
                        });
                        let title = if dirty {
                            SharedString::from(format!("{} ●", tab.title))
                        } else {
                            SharedString::from(tab.title.clone())
                        };
                        let icon = space
                            .pane_in_tab(tab)
                            .map(PaneItem::icon)
                            .or_else(|| {
                                tab.active_pane
                                    .as_deref()
                                    .and_then(|pane_id| space.pending_remote_panes.get(pane_id))
                                    .map(PendingRemotePane::icon)
                            })
                            .unwrap_or(IconName::SquareTerminal);
                        // Only tabs with an Agent get one dot: attention >
                        // finished > working > quiet, the same precedence as
                        // 0.x.
                        let dot = self
                            .tab_indicator_for(space, tab, cx)
                            .and_then(|indicator| {
                                self.mark_element(&self.tab_marks, &tab.id, indicator, cx)
                            });
                        let drag = TabDrag {
                            tab_id: tab.id.clone(),
                            source_index: index,
                            title: title.clone(),
                        };
                        let drop_target = tab.id.clone();
                        let drag_clear = drag_clear_owner.clone();
                        let pane_drop_tab = pane_drop_tab_owner.clone();
                        let insert_before = pane_tab_drop
                            .as_ref()
                            .is_some_and(|drop| drop.insertion_index == index);
                        let insert_after = pane_tab_drop.as_ref().is_some_and(|drop| {
                            drop.insertion_index == index + 1 && index + 1 < tab_count
                        });
                        let mut tab_element = Tab::new()
                            .label(title)
                            .prefix(
                                h_flex()
                                    .gap_1()
                                    .items_center()
                                    .children(dot)
                                    .child(Icon::new(icon).xsmall()),
                            )
                            .on_drag(drag, move |drag, _, _, cx| {
                                let _ = drag_clear.update(cx, |this, cx| {
                                    this.clear_tab_layout_drop(cx);
                                    this.clear_pane_tab_drop(cx);
                                });
                                cx.new(|_| TabDragGhost {
                                    title: drag.title.clone(),
                                })
                            })
                            .drag_over::<TabDrag>(move |this, drag, _, cx| {
                                if drag.source_index == index {
                                    this
                                } else if tab_drop_after_target(drag.source_index, index) {
                                    this.border_r_2().border_color(cx.theme().primary)
                                } else {
                                    this.border_l_2().border_color(cx.theme().primary)
                                }
                            })
                            .on_drag_move::<AnyDrag>(move |event, _window, cx| {
                                let position = event.event.position;
                                if !event.bounds.contains(&position) {
                                    return;
                                }
                                let Some(pane_id) =
                                    crate::pane_dock::dragged_pane_id(event.drag(cx))
                                else {
                                    return;
                                };
                                let insertion_index = if position.x
                                    < event.bounds.origin.x + event.bounds.size.width * 0.5
                                {
                                    index
                                } else {
                                    index + 1
                                };
                                let pane_id = pane_id.to_string();
                                let owner = pane_drop_tab.clone();
                                let _ = owner.update(cx, |this, cx| {
                                    this.update_pane_tab_drop(
                                        &pane_id,
                                        Some(insertion_index),
                                        None,
                                        cx,
                                    );
                                });
                            })
                            .on_drop(cx.listener(move |this, drag: &TabDrag, _window, cx| {
                                this.reorder_tab_on_drop(&drag.tab_id, &drop_target, cx);
                            }))
                            .on_mouse_down(
                                MouseButton::Right,
                                cx.listener(move |this, _event, window, cx| {
                                    this.select_tab(index, window, cx);
                                }),
                            )
                            .suffix(
                                h_flex().gap_1().items_center().children(zoom_badge).child(
                                    Button::new(("v1-close-tab", index))
                                        .ghost()
                                        .xsmall()
                                        .icon(IconName::Close)
                                        .text_color(muted)
                                        .on_click(cx.listener(move |this, _, window, cx| {
                                            this.close_tab(index, window, cx);
                                        })),
                                ),
                            );
                        if preview {
                            tab_element = tab_element.italic();
                        }
                        if insert_before {
                            tab_element = tab_element.border_l_2().border_color(cx.theme().primary);
                        } else if insert_after {
                            tab_element = tab_element.border_r_2().border_color(cx.theme().primary);
                        }
                        tab_element
                    })
                    .collect()
            })
            .unwrap_or_default();

        // A right-clicked tab selects itself before this strip menu opens;
        // right-clicking blank strip space falls back to the active tab. The
        // menu is built from the shell's own actions so it cannot drift from
        // the palette and shortcuts.
        let menu_new = cx.entity().downgrade();
        let menu_rename = menu_new.clone();
        let menu_close = menu_new.clone();
        let menu_close_left = menu_new.clone();
        let menu_close_right = menu_new.clone();
        let menu_close_all = menu_new.clone();
        let menu_close_files = menu_new.clone();
        let has_open_files = self.current_space().is_some_and(|space| {
            space.layout.tabs.iter().any(|tab| {
                tab.leaves().into_iter().any(|pane_id| {
                    space.panes.get(pane_id).is_some_and(PaneItem::is_file)
                        || space.pending_remote_panes.contains_key(pane_id)
                })
            })
        });

        let pane_drop_area_owner = cx.entity().downgrade();
        let pane_drop_at_end = pane_tab_drop
            .as_ref()
            .is_some_and(|drop| drop.insertion_index >= tab_count);
        let pane_drop_pointer_on_left = pane_tab_drop
            .as_ref()
            .is_some_and(|drop| drop.pointer_on_left);
        let pane_tab_hint = pane_tab_drop.as_ref().map(|_| {
            let foreground = cx.theme().primary_foreground;
            let primary = cx.theme().primary;
            div()
                .debug_selector(|| "v1-pane-tab-drop-hint".into())
                .absolute()
                .top_0()
                .bottom_0()
                .when(pane_drop_pointer_on_left, |this| this.right(px(48.0)))
                .when(!pane_drop_pointer_on_left, |this| this.left(px(12.0)))
                .flex()
                .items_center()
                .child(
                    h_flex()
                        .gap_1()
                        .items_center()
                        .h(px(24.0))
                        .px_2()
                        .rounded_full()
                        .border_1()
                        .border_color(primary)
                        .bg(primary)
                        .child(Icon::new(IconName::Plus).xsmall().text_color(foreground))
                        .child(
                            Label::new(tr("松开以新建标签页"))
                                .text_xs()
                                .text_color(foreground),
                        ),
                )
                .into_any_element()
        });
        div()
            .id("v1-tab-bar-area")
            .relative()
            .flex_shrink_0()
            .bg(bg)
            .border_b_1()
            .border_color(border)
            .when(pane_tab_drop.is_some(), |this| {
                this.bg(cx.theme().tokens.drop_target)
                    .border_color(cx.theme().primary)
            })
            .on_drag_move::<AnyDrag>(move |event, _window, cx| {
                let position = event.event.position;
                if !event.bounds.contains(&position) {
                    let owner = pane_drop_area_owner.clone();
                    let _ = owner.update(cx, |this, cx| this.clear_pane_tab_drop(cx));
                    return;
                }
                let pane_id = crate::pane_dock::dragged_pane_id(event.drag(cx)).map(str::to_string);
                let pointer_on_left =
                    position.x < event.bounds.origin.x + event.bounds.size.width * 0.5;
                let owner = pane_drop_area_owner.clone();
                let _ = owner.update(cx, |this, cx| match pane_id {
                    Some(pane_id) => {
                        let tab_count = this
                            .current_space()
                            .map_or(0, |space| space.layout.tabs.len());
                        this.update_pane_tab_drop(
                            &pane_id,
                            Some(tab_count),
                            Some(pointer_on_left),
                            cx,
                        );
                    }
                    None => this.clear_pane_tab_drop(cx),
                });
            })
            .on_drop(cx.listener(|this, drag: &AnyDrag, window, cx| {
                this.drop_pane_into_new_tab(drag, window, cx);
            }))
            .context_menu(move |menu, _window, cx| {
                let new_tab = menu_new.clone();
                let rename_tab = menu_rename.clone();
                let close_tab = menu_close.clone();
                let close_left = menu_close_left.clone();
                let close_right = menu_close_right.clone();
                let close_all = menu_close_all.clone();
                let close_files = menu_close_files.clone();
                // The tab under the pointer selects itself before this menu
                // opens, so resolve the target after the right-click update.
                let active_target = rename_tab
                    .update(cx, |this, _| {
                        let space = this.current_space()?;
                        let tab = space.layout.active()?;
                        let position = space
                            .layout
                            .tabs
                            .iter()
                            .position(|candidate| candidate.id == tab.id)?;
                        Some((tab.id.clone(), tab.title.clone(), position))
                    })
                    .ok()
                    .flatten();
                let has_left = active_target
                    .as_ref()
                    .is_some_and(|(_, _, index)| *index > 0);
                let has_right = active_target
                    .as_ref()
                    .is_some_and(|(_, _, index)| *index + 1 < tab_count);
                let rename_target = active_target.map(|(tab_id, title, _)| (tab_id, title));
                menu.item(
                    PopupMenuItem::new(tr("新建终端"))
                        .icon(IconName::Plus)
                        .on_click(move |_, window, cx| {
                            let _ = new_tab.update(cx, |this, cx| this.new_tab(window, cx));
                        }),
                )
                .item(
                    PopupMenuItem::new(tr("重命名"))
                        .icon(IconName::Pencil)
                        .disabled(rename_target.is_none())
                        .on_click(move |_, window, cx| {
                            let Some((tab_id, title)) = rename_target.clone() else {
                                return;
                            };
                            let _ = rename_tab.update(cx, |this, cx| {
                                this.begin_rename_tab(&tab_id, &title, window, cx);
                            });
                        }),
                )
                .item(PopupMenuItem::separator())
                .item(
                    PopupMenuItem::new(tr("关闭标签"))
                        .icon(IconName::Close)
                        .on_click(move |_, window, cx| {
                            let _ = close_tab.update(cx, |this, cx| {
                                let index = this
                                    .current_space()
                                    .and_then(|space| {
                                        let active = space.layout.active_tab.as_deref()?;
                                        space.layout.tabs.iter().position(|tab| tab.id == active)
                                    })
                                    .unwrap_or(0);
                                this.close_tab(index, window, cx);
                            });
                        }),
                )
                .item(
                    PopupMenuItem::new(tr("关闭左侧"))
                        .icon(IconName::ChevronLeft)
                        .disabled(!has_left)
                        .on_click(move |_, window, cx| {
                            let _ = close_left.update(cx, |this, cx| {
                                this.close_tabs_left(window, cx);
                            });
                        }),
                )
                .item(
                    PopupMenuItem::new(tr("关闭右侧"))
                        .icon(IconName::ChevronRight)
                        .disabled(!has_right)
                        .on_click(move |_, window, cx| {
                            let _ = close_right.update(cx, |this, cx| {
                                this.close_tabs_right(window, cx);
                            });
                        }),
                )
                .item(
                    PopupMenuItem::new(tr("全部关闭"))
                        .icon(IconName::Close)
                        .disabled(tab_count == 0)
                        .on_click(move |_, window, cx| {
                            let _ = close_all.update(cx, |this, cx| {
                                this.close_all_tabs(window, cx);
                            });
                        }),
                )
                .item(PopupMenuItem::separator())
                .item(
                    PopupMenuItem::new(tr("关闭所有文件"))
                        .icon(IconName::FileText)
                        .disabled(!has_open_files)
                        .on_click(move |_, window, cx| {
                            let _ = close_files.update(cx, |this, cx| {
                                this.close_all_files(window, cx);
                            });
                        }),
                )
            })
            .child(
                TabBar::new("v1-main-tabs")
                    .folder()
                    // Keep the strip height when the workspace has no tabs.
                    .min_h(px(TAB_STRIP_HEIGHT))
                    .selected_index(active_index)
                    .on_click(cx.listener(|this, index: &usize, window, cx| {
                        this.select_tab(*index, window, cx);
                    }))
                    .children(tabs)
                    .last_empty_space(
                        div()
                            .id("v1-main-tabs-empty-space")
                            .h_full()
                            .flex_grow_1()
                            .min_w_16()
                            .when(pane_drop_at_end, |this| {
                                this.bg(cx.theme().tokens.drop_target)
                                    .border_l_2()
                                    .border_color(cx.theme().primary)
                            })
                            .drag_over::<TabDrag>(move |this, drag, _, cx| {
                                let after_last = tab_count > 0 && drag.source_index + 1 < tab_count;
                                let this = this.bg(cx.theme().tokens.drop_target);
                                if after_last {
                                    this.border_l_2().border_color(cx.theme().primary)
                                } else {
                                    this
                                }
                            })
                            .on_drop(cx.listener(|this, drag: &TabDrag, _window, cx| {
                                this.move_tab_to_end(&drag.tab_id, cx);
                            })),
                    )
                    .suffix(
                        h_flex().px_2().child(
                            Button::new("v1-new-tab")
                                .ghost()
                                .xsmall()
                                .icon(IconName::Plus)
                                .tooltip(tr("新建终端（Ctrl+Shift+T）"))
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.new_tab(window, cx);
                                })),
                        ),
                    ),
            )
            .children(pane_tab_hint)
    }

    fn main_area(&mut self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let Some(space) = self.current_space() else {
            return div().flex_1().into_any_element();
        };
        if space.layout.active().is_none() {
            return Empty::new()
                .size_full()
                .header(
                    EmptyHeader::new().title(EmptyTitle::new().child(tr("这个工作区还没有标签页"))),
                )
                .content(
                    EmptyContent::new().child(
                        h_flex()
                            .items_center()
                            .gap_2()
                            .child(
                                Button::new("v1-empty-new-workspace")
                                    .icon(IconName::FolderPlus)
                                    .label(tr("新建工作区…"))
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.open_add_workspace(window, cx);
                                    })),
                            )
                            .child(
                                Button::new("v1-empty-new-tab")
                                    .primary()
                                    .icon(IconName::Plus)
                                    .label(tr("新建终端"))
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.new_tab(window, cx);
                                    })),
                            ),
                    ),
                )
                .into_any_element();
        }
        self.pane_dock_area(window, cx)
    }

    fn pane_dock_area(&mut self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let host_id = self.active_host_id().unwrap_or_else(|| "local".to_string());
        let active_ws = self.active_ws.clone();
        let Some(space) = self.current_space() else {
            return div().flex_1().into_any_element();
        };
        let Some(tab) = space.layout.active() else {
            return div().flex_1().into_any_element();
        };
        let tab_id = tab.id.clone();
        let root = tab.root.clone();
        let active = tab.active_pane.clone();
        let zoomed = tab.zoomed_pane().map(str::to_string);
        let seeds = tab
            .leaves()
            .into_iter()
            .map(|pane_id| {
                let fallback_title = space
                    .panes
                    .get(pane_id)
                    .map(|pane| pane.title(cx))
                    .or_else(|| {
                        space.deferred_remote_terminals.get(pane_id).map(|record| {
                            deferred_remote_title(record, || tr("正在恢复远程文件…").into())
                        })
                    })
                    .unwrap_or_else(|| tr("正在恢复远程文件…").into());
                let content = match space.panes.get(pane_id).map(|pane| &pane.kind) {
                    Some(PaneKind::Terminal(pane)) => PaneDockContent::Terminal(pane.clone()),
                    Some(PaneKind::Editor(pane)) => PaneDockContent::Editor(pane.clone()),
                    Some(PaneKind::Diff(pane)) => PaneDockContent::Diff(pane.clone()),
                    None if space.deferred_remote_terminals.contains_key(pane_id) => {
                        PaneDockContent::DeferredTerminal {
                            title: fallback_title.clone(),
                            remote_available: self.remote_connected(),
                        }
                    }
                    None => PaneDockContent::Missing(fallback_title.clone()),
                };
                PaneDockSeed::new(pane_id.to_string(), fallback_title, content)
            })
            .collect::<Vec<_>>();
        let snapshot = PaneDockSnapshot {
            root,
            active,
            zoomed,
            seeds,
        };
        let key = pane_dock_key(&host_id, &active_ws, &tab_id);
        let owner = cx.entity().downgrade();
        let area = if let Some(area) = self.pane_docks.get(&key).cloned() {
            area
        } else {
            let created = cx.new(|cx| {
                PaneDockLab::new(
                    owner,
                    SharedString::from(format!("cobdeck-pane-dock-{key}")),
                    tab_id.clone(),
                    snapshot.clone(),
                    window,
                    cx,
                )
            });
            self.pane_docks.insert(key, created.clone());
            created
        };
        area.update(cx, |area, cx| {
            area.sync(snapshot, window, cx);
        });
        let drag_owner = cx.entity().downgrade();
        let drop_preview = self
            .tab_layout_drop
            .clone()
            .filter(|_| cx.has_active_drag());
        let mut wrapper = div()
            .id("v1-pane-layout-drop-area")
            .relative()
            .size_full()
            .on_drag_move::<TabDrag>(move |event, _window, cx| {
                let bounds = event.bounds;
                let position = event.event.position;
                let drag = event.drag(cx).clone();
                let _ = drag_owner.update(cx, |app, cx| {
                    app.update_tab_layout_drop(&drag, bounds, position, cx);
                });
            })
            .on_drop(cx.listener(|this, drag: &TabDrag, window, cx| {
                this.drop_tab_into_pane(drag, window, cx);
            }))
            .child(area);
        if let Some(preview) = drop_preview {
            wrapper = wrapper.child(crate::ui::drop_highlight::drop_highlight(
                preview.left,
                preview.top,
                preview.width,
                preview.height,
                cx,
            ));
        }
        wrapper.into_any_element()
    }

    pub(crate) fn dock_pane_activated(
        &mut self,
        tab_id: &str,
        pane_id: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(space) = self.current_space_mut() else {
            return;
        };
        if !space.layout.activate_tab(tab_id) || !space.layout.set_active_pane(tab_id, pane_id) {
            return;
        }
        if let Some(editor) = space.panes.get(pane_id).and_then(PaneItem::editor).cloned() {
            editor.update(cx, |pane, cx| pane.check_external(window, cx));
        }
        self.focus_active_tab(window, cx);
        self.persist_layouts(cx);
        cx.notify();
    }

    pub(crate) fn dock_pane_activate(
        &mut self,
        tab_id: &str,
        pane_id: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.activate_pane(tab_id, pane_id, window, cx);
    }

    pub(crate) fn dock_pane_split(
        &mut self,
        tab_id: &str,
        pane_id: &str,
        direction: SplitDirection,
        new_first: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.split_pane(tab_id, pane_id, direction, new_first, window, cx);
    }

    pub(crate) fn dock_pane_toggle_zoom(
        &mut self,
        tab_id: &str,
        pane_id: &str,
        cx: &mut Context<Self>,
    ) {
        self.toggle_pane_zoom(tab_id, pane_id, cx);
    }

    pub(crate) fn dock_pane_layout_changed(
        &mut self,
        tab_id: &str,
        root: PaneNode,
        cx: &mut Context<Self>,
    ) {
        let Some(space) = self.current_space_mut() else {
            return;
        };
        let Some(tab) = space.layout.tab_mut(tab_id) else {
            return;
        };
        if tab.root.as_ref() == Some(&root) {
            return;
        }
        tab.root = Some(root);
        tab.ensure_active_pane();
        tab.clear_zoom();
        self.sync_pane_visibility(cx);
        self.persist_layouts(cx);
        cx.notify();
    }

    pub(crate) fn dock_pane_toggle_timestamps(&mut self, pane_id: &str, cx: &mut Context<Self>) {
        self.toggle_terminal_line_timestamps(pane_id, cx);
    }

    pub(crate) fn dock_pane_rename(
        &mut self,
        tab_id: &str,
        pane_id: &str,
        title: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // Renaming a deferred placeholder must not activate it, because
        // activation restores the remote terminal and starts a connection.
        let deferred = self
            .current_space()
            .is_some_and(|space| space.deferred_remote_terminals.contains_key(pane_id));
        if !deferred {
            self.activate_pane(tab_id, pane_id, window, cx);
        }
        self.begin_rename_pane(pane_id, title, window, cx);
    }

    pub(crate) fn dock_pane_close(
        &mut self,
        pane_id: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.close_pane(pane_id, window, cx);
    }

    pub(crate) fn dock_pane_open_workspace(
        &mut self,
        pane_id: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.open_workspace_at_pane(pane_id, window, cx);
    }

    pub(crate) fn dock_pane_insert_dropped_path(
        &mut self,
        tab_id: &str,
        pane_id: &str,
        drag: &FileDrag,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.insert_dropped_paths(tab_id, pane_id, drag, window, cx);
    }

    fn toggle_terminal_line_timestamps(&mut self, pane_id: &str, cx: &mut Context<Self>) {
        let terminal = self
            .current_space()
            .and_then(|space| space.panes.get(pane_id))
            .and_then(PaneItem::terminal)
            .cloned();
        let Some(terminal) = terminal else {
            return;
        };
        let show = terminal.read(cx).line_timestamps();
        if terminal.update(cx, |terminal, cx| terminal.set_line_timestamps(!show, cx)) {
            self.persist_layouts(cx);
            cx.notify();
        }
    }

    fn toggle_pane_zoom(&mut self, tab_id: &str, pane_id: &str, cx: &mut Context<Self>) {
        let Some(space) = self.current_space_mut() else {
            return;
        };
        if space.layout.toggle_zoom(tab_id, pane_id) || space.layout.tab(tab_id).is_some() {
            self.sync_pane_visibility(cx);
            self.persist_layouts(cx);
            cx.notify();
        }
    }

    fn tools(&self, cx: &mut Context<Self>) -> AnyElement {
        let Some(panel) = self.tool_panels.get(self.tool_tab.index()).cloned() else {
            return div().into_any_element();
        };
        let border = cx.theme().border;
        let bg = cx.theme().tab_bar;
        let handle = resize_handle("v1-dock-resize", Axis::Horizontal)
            .inside(HandleEdge::Leading)
            .on_drag(DockDrag, move |_drag, _, _, cx| cx.new(|_| ResizeDragGhost))
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(|this, _, _, cx| {
                    this.persist_layouts(cx);
                    cx.notify();
                }),
            )
            .on_mouse_up_out(
                MouseButton::Left,
                cx.listener(|this, _, _, cx| {
                    this.persist_layouts(cx);
                    cx.notify();
                }),
            );
        let tool_tabs = [ToolKind::Files, ToolKind::Search, ToolKind::Git]
            .into_iter()
            .map(|kind| {
                let tooltip = match kind {
                    ToolKind::Files => tr("文件"),
                    ToolKind::Search => tr("搜索"),
                    ToolKind::Git => "Git".to_string(),
                };
                Tab::new()
                    .flex_1()
                    .label(kind.title())
                    .tooltip(move |window, cx| Tooltip::new(tooltip.clone()).build(window, cx))
            });

        v_flex()
            .relative()
            .w(px(self.tool_width))
            .h_full()
            .min_w_0()
            .flex_shrink_0()
            .bg(bg)
            .child(
                div()
                    .w_full()
                    .h(px(TOOL_HEADER_HEIGHT))
                    .flex_shrink_0()
                    .flex()
                    .items_center()
                    .px_2()
                    .border_b_1()
                    .border_color(border)
                    .child(
                        TabBar::new("v1-tool-tabs")
                            .segmented()
                            .w_full()
                            .selected_index(self.tool_tab.index())
                            .on_click(cx.listener(|this, index: &usize, _window, cx| {
                                let kind = match index {
                                    0 => ToolKind::Files,
                                    1 => ToolKind::Search,
                                    _ => ToolKind::Git,
                                };
                                this.set_tool_tab(kind, cx);
                            }))
                            .children(tool_tabs),
                    ),
            )
            .child(
                div()
                    .flex_1()
                    .min_h_0()
                    .min_w_0()
                    .overflow_hidden()
                    .child(panel),
            )
            .child(handle)
            .into_any_element()
    }

    /// The right dock is a shell-owned panel rather than a gpui-kit `Sidebar`,
    /// so it needs its own width transition. Keep the content mounted while
    /// closing, then release it after the animation.
    fn tool_dock(&self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let target_width = if self.tool_visible {
            self.tool_width
        } else {
            0.0
        };
        let animation_state = window.use_keyed_state("v1-tool-dock-animation", cx, |_, _| {
            ToolDockAnimationState::new(target_width, self.tool_visible)
        });

        let hide_request = if animation_state
            .read(cx)
            .needs_update(target_width, self.tool_visible)
        {
            animation_state.update(cx, |state, _| {
                state.update_target(target_width, self.tool_visible)
            })
        } else {
            None
        };
        if let Some(hide_request) = hide_request {
            let hide_state = animation_state.clone();
            cx.spawn(async move |_this, cx| {
                cx.background_executor()
                    .timer(TOOL_DOCK_TRANSITION_DURATION)
                    .await;
                hide_state.update(cx, |state, cx| {
                    if state.finish_hide(hide_request) {
                        cx.notify();
                    }
                });
            })
            .detach();
        }

        let animation_state = *animation_state.read(cx);
        let wrapper = div()
            .id("v1-tool-dock-transition")
            .flex()
            .h_full()
            .flex_shrink_0()
            .overflow_hidden()
            .when(animation_state.render_child, |this| {
                this.child(self.tools(cx))
            });

        EffectTransition::new(TOOL_DOCK_TRANSITION_DURATION)
            .ease(ease_in_out_cubic)
            .width(
                px(animation_state.from_width),
                px(animation_state.target_width),
            )
            .apply(
                wrapper,
                (
                    "v1-tool-dock-animation",
                    (animation_state.from_width.to_bits() as u64) << 32
                        | animation_state.target_width.to_bits() as u64,
                ),
            )
            .into_any_element()
    }

    fn files_tool_data(&self, space: &Space, cx: &mut Context<Self>) -> FilesToolData {
        FilesToolData {
            ws_id: self.active_ws.clone(),
            root: space.root_display(),
            rows: space.files.rows.clone(),
            selected_paths: Arc::new(space.files.selected_paths()),
            comparison_paths: space.files.comparison_paths(),
            scroll_handle: space.files.scroll_handle.clone(),
            focus_handle: space.files.focus_handle.clone(),
            clipboard: self.file_clipboard.clone(),
            remote: space.is_remote(),
            git: FilesGitData {
                repository: space.git.repo,
                files: space
                    .git
                    .files
                    .iter()
                    .map(|file| FilesGitFile {
                        path: file.path.clone(),
                        label: file.label,
                    })
                    .collect(),
                ignored: space.git.ignored.clone(),
            },
            show_hidden: cx.global::<Prefs>().show_hidden_files,
        }
    }

    /// Selection changes only affect the FILES snapshot. Avoid rebuilding and
    /// repainting the SEARCH / GIT panels for every Ctrl/Shift click.
    fn refresh_files_panel(&mut self, cx: &mut Context<Self>) {
        let files = self
            .current_space()
            .map(|space| self.files_tool_data(space, cx));
        let Some(panel) = self.tool_panels.first() else {
            return;
        };
        match files {
            Some(files) => panel.update(cx, |panel, cx| panel.set_files(files, cx)),
            None => panel.update(cx, |panel, cx| panel.clear(cx)),
        }
    }

    fn refresh_tool_panels(&mut self, cx: &mut Context<Self>) {
        let Some(space) = self.current_space() else {
            // A disconnected host has no live workspace; an old host's rows
            // must not stay clickable with this host's state behind them.
            for panel in &self.tool_panels {
                panel.update(cx, |panel, cx| panel.clear(cx));
            }
            return;
        };
        let files = self.files_tool_data(space, cx);
        let search = SearchToolData {
            ws_id: self.active_ws.clone(),
            input: space.search_input.clone(),
            query: space.search.query.clone(),
            mode: space.search_mode,
            options: space.search_options,
            status: search_status(space, space.search_mode),
            searching: space.search.searching,
            error: space.search.error.clone(),
            hits: space.search.names.clone(),
            files: space.search.content.clone(),
        };
        let git = GitToolData {
            ws_id: self.active_ws.clone(),
            repo: space.git.repo,
            branch: space.git.branch.clone(),
            ahead: space.git.ahead,
            behind: space.git.behind,
            commits: space
                .git
                .commits
                .iter()
                .map(|commit| GitToolCommit {
                    hash: commit.hash.clone(),
                    date: commit.date.clone(),
                    subject: commit.subject.clone(),
                })
                .collect(),
            files: space
                .git
                .files
                .iter()
                .map(|file| GitToolFile {
                    path: file.path.clone(),
                    code: file.code,
                    orig_path: file.orig_path.clone(),
                    staged: file.staged,
                })
                .collect(),
            error: space.git.error.clone(),
            message: self.commit_message.clone(),
            committing: space.git_committing,
            message_error: space.git_message_error.clone(),
        };
        for (panel, kind) in
            self.tool_panels
                .iter()
                .zip([ToolKind::Files, ToolKind::Search, ToolKind::Git])
        {
            panel.update(cx, |panel, cx| match kind {
                ToolKind::Files => panel.set_files(files.clone(), cx),
                ToolKind::Search => panel.set_search(search.clone(), cx),
                ToolKind::Git => panel.set_git(git.clone(), cx),
            });
        }
    }

    /// Create the three right-dock panels once. The dock is the shell's own
    /// tab strip and splitter: gpui-kit's `DockArea` always draws an ellipsis
    /// menu whose only actions here (zoom, close) are either broken or
    /// unwanted.
    fn init_tool_dock(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.tool_panels.is_empty() {
            return;
        }
        let owner = cx.weak_entity();
        for kind in [ToolKind::Files, ToolKind::Search, ToolKind::Git] {
            let panel = cx.new(|cx| ToolPanel::new(owner.clone(), kind, window, cx));
            self.tool_panels.push(panel);
        }
    }

    /// Show a shell overlay in gpui-kit's `Dialog`. The dialog layer owns the
    /// scrim, the surface and the keyboard, so the shell only supplies the
    /// card through [`OverlayContent`].
    fn show_overlay(&mut self, overlay: Overlay, window: &mut Window, cx: &mut Context<Self>) {
        if self
            .shell_overlay
            .replace(overlay)
            .is_some_and(Overlay::uses_dialog)
        {
            window.close_dialog(cx);
        }
        if !overlay.uses_dialog() {
            cx.notify();
            return;
        }
        let weak = cx.entity().downgrade();
        let content = cx.new(|cx| OverlayContent::new(weak.clone(), overlay, cx));
        let close = weak;
        let width = overlay_width(overlay);
        let title = match overlay {
            Overlay::Prompt => self
                .prompt
                .as_ref()
                .map(|prompt| prompt.title.clone())
                .unwrap_or_default(),
            _ => overlay_title(overlay),
        };
        window.open_dialog(cx, move |dialog, _window, _cx| {
            let weak = close.clone();
            let dialog = match overlay {
                Overlay::Palette => dialog.close_button(false),
                _ => dialog.title(title.clone()),
            };
            dialog
                .w(px(width))
                .centered()
                // Enter belongs to the field that has focus (the add-workspace
                // path, a prompt's name, the palette's command). A dialog-level
                // confirm would close the dialog before that field sees it.
                .on_ok(|_, _, _| false)
                .on_close(move |_, window, cx| {
                    let _ = weak.update(cx, |this, cx| {
                        this.overlay_dismissed(overlay, window, cx);
                    });
                })
                .child(content.clone())
        });
    }

    /// The dialog closed itself (Esc, backdrop or its close button). Drop the
    /// state that kept it open; the dialog layer already removed the surface.
    fn overlay_dismissed(&mut self, overlay: Overlay, window: &mut Window, cx: &mut Context<Self>) {
        if self.shell_overlay == Some(overlay) {
            self.shell_overlay = None;
        }
        match overlay {
            Overlay::Settings => {
                self.settings_open = false;
                self.reset_settings_keyboard_state();
                self.recording_shortcut = None;
            }
            Overlay::Palette => {
                self.drop_palette();
            }
            Overlay::AddWorkspace => {
                self.add_ws_open = false;
                self.add_ws_input = None;
                self.add_ws_recent = RecentStore::default();
                self.remote_picker = RemotePicker::default();
                self._add_ws_sub = None;
                self.pending_workspace_group = None;
            }
            Overlay::SshForm => self.dismiss_ssh(cx),
            Overlay::Prompt => {
                self.prompt = None;
                self._prompt_sub = None;
            }
        }
        self.focus_active_tab(window, cx);
        cx.notify();
    }

    /// The card for `overlay`, built in this app's own update context so the
    /// card's `cx.listener` handlers and its state stay where they were.
    fn overlay_card(
        &self,
        overlay: Overlay,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        match overlay {
            Overlay::Settings => self.settings_card(cx).into_any_element(),
            Overlay::Palette => self.palette_card(window, cx),
            Overlay::AddWorkspace => self.add_workspace_card(cx),
            Overlay::SshForm => self.ssh_form_card(window, cx),
            Overlay::Prompt => self.prompt_card(cx),
        }
    }

    fn settings_card(&self, cx: &mut Context<Self>) -> impl IntoElement {
        v_flex()
            .id("v1-settings-card")
            .debug_selector(|| "v1-settings-card".into())
            .key_context("SettingsCard")
            .track_focus(&self.settings_focus)
            .occlude()
            .w_full()
            .h(px(600.0))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _event, _window, cx| {
                    if this.settings_nav.take().is_some() {
                        cx.notify();
                    }
                }),
            )
            .child(settings_view(
                cx.entity().downgrade(),
                self.settings_page,
                self.settings_generation,
                self.recording_shortcut.clone(),
                self.agent_views.clone(),
                self.agents_scanning,
                self.update_check.clone(),
                self.update_channel_select.clone(),
                self.update_download.clone(),
                self.terminal_title_button_editor.clone(),
            ))
    }

    /// The gpui-kit command palette: `CommandState` owns the query field,
    /// filtering, selection and Enter/Esc/arrow keys; this only supplies the
    /// command list and runs the confirmed row.
    ///
    /// The palette stays inline rather than in the dialog layer so `Command`
    /// keeps its own key context. It shares the dialog's default `SlideDown`
    /// entrance: the scrim and card fade in while the card settles from the
    /// window top, and closing plays the same motion back out before the
    /// palette entity is released.
    fn palette_inline_overlay(&self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let sample = Presence::new("v1-palette-motion", self.palette_open)
            .transition(
                Transition::new(PALETTE_TRANSITION_DURATION).ease(cubic_bezier(
                    1.0 / 3.0,
                    0.72,
                    2.0 / 3.0,
                    1.0,
                )),
            )
            .sample(window, cx);
        if !sample.should_render() {
            let weak = cx.entity().downgrade();
            window.defer(cx, move |_window, cx| {
                let _ = weak.update(cx, |this, cx| {
                    if !this.palette_open && this.palette.is_some() {
                        this.drop_palette();
                        cx.notify();
                    }
                });
            });
            return div().into_any_element();
        }
        let progress = sample.progress.clamp(0.0, 1.0);
        let closing = sample.phase == PresencePhase::Exiting;
        let card = self.palette_card(window, cx);
        let metrics = window.use_keyed_state("v1-palette-card-metrics", cx, |_, _| {
            PaletteCardMetrics::default()
        });
        let measured = metrics.read(cx).height.clone();
        let viewport = window.viewport_size();
        let resting_top = ((viewport.height - px(measured.get())) / 2.0).max(px(0.0));
        let travel = (resting_top - px(16.0)).max(px(0.0));
        let offset_y = -travel * (1.0 - progress);
        let measure_height = measured.clone();
        div()
            .id("v1-palette-inline")
            .absolute()
            .top_0()
            .left_0()
            .size_full()
            .flex()
            .items_center()
            .justify_center()
            .py_4()
            .px_4()
            .when(!closing, |this| {
                this.occlude().on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|this, _event, window, cx| {
                        cx.stop_propagation();
                        this.close_overlays(window, cx);
                    }),
                )
            })
            .child(
                div()
                    .absolute()
                    .top_0()
                    .left_0()
                    .size_full()
                    .bg(cx.theme().overlay)
                    .opacity(progress),
            )
            .child(
                div()
                    .id("v1-palette-inline-card")
                    .debug_selector(|| "v1-palette-inline-card".into())
                    .relative()
                    .top(offset_y)
                    .occlude()
                    .opacity(progress)
                    .w_full()
                    .max_w(px(680.0))
                    .shadow_lg()
                    .when(!closing, |this| {
                        this.on_mouse_down(
                            MouseButton::Left,
                            cx.listener(|_this, _event, _window, cx| {
                                cx.stop_propagation();
                            }),
                        )
                    })
                    .child(card)
                    .on_prepaint(move |bounds, _, _| {
                        measure_height.set(bounds.size.height.as_f32());
                    })
                    .when(closing, |this| {
                        // Let input reach the shell beneath while the card
                        // leaves, except on the card itself.
                        this.capture_any_mouse_down(|_, _, cx| cx.stop_propagation())
                            .capture_any_mouse_up(|_, _, cx| cx.stop_propagation())
                            .child(
                                div()
                                    .absolute()
                                    .inset_0()
                                    .occlude()
                                    .on_any_mouse_down(|_, _, cx| cx.stop_propagation()),
                            )
                    }),
            )
            .into_any_element()
    }

    fn palette_card(&self, _window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let Some(state) = self.palette.as_ref() else {
            return div().into_any_element();
        };
        let weak = cx.entity().downgrade();
        let cancel = weak.clone();
        let query_app = weak.clone();
        let prefs = cx.global::<Prefs>().clone();
        let query = state.read(cx).query(cx);
        let workspace_root = self.current_space().map(|space| space.root.as_path());
        let path_candidate = if self.is_remote() {
            let lookup = &self.palette_remote_path;
            let query_text: &str = query.as_ref();
            (lookup.query.as_str() == query_text)
                .then(|| lookup.resolved.clone())
                .flatten()
                .map(|path| path.into_target(self.active_ws.clone()))
        } else {
            palette_file_path(&query, workspace_root).map(PaletteFileTarget::Local)
        };
        let mut items = Vec::with_capacity(COMMANDS.len() + usize::from(path_candidate.is_some()));
        let mut command = Command::new(state);
        let mut has_previous_group = false;
        if let Some(path) = path_candidate.as_ref() {
            let path_text = path.label_path();
            items.push(
                CommandItem::new()
                    .label(tr_args("打开文件：{path}", &[("path", path_text.clone())]))
                    .keywords([query.to_string(), path_text])
                    .icon(Icon::new(IconName::FileText)),
            );
        }
        if let Some(path_item) = items.into_iter().next() {
            command = command.group(CommandGroup::new().label(tr("建议")).item(path_item));
            has_previous_group = true;
        }
        for group in PALETTE_GROUPS {
            if has_previous_group {
                command = command.separator();
            }
            command = command.group(
                CommandGroup::new().label(group.label()).items(
                    group
                        .commands()
                        .iter()
                        .map(|cmd| palette_command_item(*cmd, &prefs)),
                ),
            );
            has_previous_group = true;
        }
        let path_offset = usize::from(path_candidate.is_some());
        let palette_path = path_candidate;

        v_flex()
            .id("v1-palette-card")
            .occlude()
            .w_full()
            .overflow_hidden()
            .child(
                command
                    .bordered(true)
                    .max_h(px(420.0))
                    .placeholder(tr("搜索命令，或输入文件路径…"))
                    .on_query(move |query, window, cx| {
                        let _ = query_app.update(cx, |this, cx| {
                            this.palette_query_changed(query, window, cx);
                        });
                    })
                    .on_confirm(move |path, window, cx| {
                        if path_offset == 1 && path.section == 0 && path.row == 0 {
                            if let Some(path) = palette_path.clone() {
                                let _ = weak.update(cx, |this, cx| {
                                    this.open_palette_file(path, window, cx);
                                });
                            }
                        } else if let Some(cmd) = PALETTE_GROUPS
                            .get(path.section.saturating_sub(path_offset))
                            .and_then(|group| group.commands().get(path.row))
                            .copied()
                        {
                            let _ = weak.update(cx, |this, cx| {
                                this.run_command(cmd, window, cx);
                            });
                        }
                    })
                    .on_cancel(move |window, cx| {
                        // Cancel runs inside the palette's own action
                        // dispatch; close from the next effect cycle so the
                        // entity is not dropped mid-update.
                        window.defer(cx, {
                            let weak = cancel.clone();
                            move |window, cx| {
                                let _ = weak.update(cx, |this, cx| {
                                    if this.palette_active() {
                                        this.close_overlays(window, cx);
                                    }
                                });
                            }
                        });
                    }),
            )
            .into_any_element()
    }

    fn add_workspace_card(&self, cx: &mut Context<Self>) -> AnyElement {
        let Some(input) = self.add_ws_input.clone() else {
            return div().into_any_element();
        };
        let is_remote = self.is_remote();
        let path_input = if is_remote {
            Input::new(&input).into_any_element()
        } else {
            h_flex()
                .w_full()
                .items_center()
                .gap_2()
                .child(div().flex_1().min_w_0().child(Input::new(&input)))
                .child(
                    Button::new("v1-add-ws-browse")
                        .ghost()
                        .icon(IconName::FolderOpen)
                        .tooltip(tr("选择文件夹…"))
                        .accessibility_label(tr("选择文件夹…"))
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.pick_local_workspace_folder(window, cx);
                        })),
                )
                .into_any_element()
        };
        let picker = is_remote.then(|| {
            (
                self.remote_picker.dirs.clone(),
                self.remote_picker.loading,
                self.remote_picker.error.clone(),
            )
        });
        let picker_view = picker.map(|(dirs, loading, error)| {
            let rows: Vec<AnyElement> = dirs
                .into_iter()
                .map(|entry| {
                    let path = entry.path.clone();
                    Button::new(SharedString::from(format!("v1-remote-dir-{}", entry.path)))
                        .ghost()
                        .small()
                        .w_full()
                        .child(
                            h_flex()
                                .w_full()
                                .items_center()
                                .gap_2()
                                .child(Icon::new(IconName::Folder).xsmall())
                                .child(Label::new(entry.name).text_sm()),
                        )
                        .on_click(cx.listener(move |this, _, window, cx| {
                            this.pick_remote_dir(&path, window, cx);
                        }))
                        .into_any_element()
                })
                .collect();
            v_flex()
                .items_start()
                .w_full()
                .max_h(px(190.0))
                .overflow_y_scrollbar()
                .children(rows)
                .children((loading || error.is_some()).then(|| {
                    Label::new(if loading {
                        tr("正在读取目录…").to_string()
                    } else {
                        error.unwrap_or_default().to_string()
                    })
                    .text_xs()
                    .text_color(cx.theme().danger)
                }))
        });
        let muted = cx.theme().muted_foreground;
        let recent_entries: Vec<RecentEntry> = self
            .add_ws_recent
            .entries()
            .iter()
            .filter(|entry| {
                recent_entry_matches_scope(entry, self.is_remote(), self.active_host.as_ref())
            })
            .cloned()
            .collect();
        let recent_empty = recent_entries.is_empty();
        let recent_rows: Vec<AnyElement> = recent_entries
            .into_iter()
            .enumerate()
            .map(|(index, entry)| {
                let is_ssh = entry.is_ssh();
                let display = entry.display();
                let can_open = recent_entry_input(&entry).is_some();
                let (open_entry, remove_entry) = (entry.clone(), entry);
                h_flex()
                    .w_full()
                    .items_center()
                    .gap_1()
                    .child(
                        Button::new(("v1-add-ws-recent-open", index))
                            .ghost()
                            .small()
                            .flex_1()
                            .min_w_0()
                            .disabled(!can_open)
                            .child(
                                h_flex()
                                    .w_full()
                                    .items_center()
                                    .gap_2()
                                    .child(
                                        Icon::new(if is_ssh {
                                            IconName::Server
                                        } else {
                                            IconName::FolderClock
                                        })
                                        .xsmall(),
                                    )
                                    .child(
                                        div().flex_1().min_w_0().truncate().child(
                                            Label::new(display)
                                                .id(("v1-add-ws-recent-label", index))
                                                .text_sm(),
                                        ),
                                    ),
                            )
                            .on_click(cx.listener(move |this, _, window, cx| {
                                let Some(path) = recent_entry_input(&open_entry) else {
                                    return;
                                };
                                let Some(input) = this.add_ws_input.clone() else {
                                    return;
                                };
                                input.update(cx, |state, cx| state.set_value(path, window, cx));
                                this.add_workspace_from_input(window, cx);
                            })),
                    )
                    .child(
                        Button::new(("v1-add-ws-recent-remove", index))
                            .ghost()
                            .xsmall()
                            .icon(IconName::Trash)
                            .text_color(muted)
                            .tooltip(tr("从历史中移除"))
                            .accessibility_label(tr("从历史中移除"))
                            .on_click(cx.listener(move |this, _, _window, cx| {
                                this.forget_recent_workspace(remove_entry.clone(), cx);
                            })),
                    )
                    .into_any_element()
            })
            .collect();
        let recent_view = v_flex()
            .items_start()
            .w_full()
            .gap_1()
            .child(Label::new(tr("最近打开")).text_xs().text_color(muted))
            .when(recent_empty, |this| {
                this.child(
                    Label::new(tr("还没有最近打开的工作区"))
                        .text_xs()
                        .text_color(muted),
                )
            })
            .children((!recent_empty).then(|| {
                v_flex()
                    .items_start()
                    .w_full()
                    .max_h(px(150.0))
                    .overflow_y_scrollbar()
                    .children(recent_rows)
            }));
        v_flex()
            .id("v1-add-workspace-card")
            .occlude()
            .w_full()
            .gap_3()
            .pt_4()
            .child(path_input)
            .children(picker_view)
            .child(recent_view)
            .child(
                h_flex().justify_end().child(
                    Button::new("v1-add-ws-confirm")
                        .primary()
                        .small()
                        .label(tr("添加"))
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.add_workspace_from_input(window, cx);
                        })),
                ),
            )
            .into_any_element()
    }

    fn prompt_card(&self, cx: &mut Context<Self>) -> AnyElement {
        let danger = cx.theme().danger;
        let Some(prompt) = &self.prompt else {
            return div().into_any_element();
        };
        let input = prompt.input.clone();
        let error = prompt.error.clone();
        v_flex()
            .id("v1-prompt-card")
            .occlude()
            .w_full()
            .gap_3()
            .pt_4()
            .child(Input::new(&input))
            .children(error.map(|error| Label::new(error).text_xs().text_color(danger)))
            .child(
                h_flex()
                    .justify_end()
                    .gap_2()
                    .child(
                        Button::new("v1-prompt-cancel").label(tr("取消")).on_click(
                            cx.listener(|this, _, window, cx| this.close_prompt(window, cx)),
                        ),
                    )
                    .child(
                        Button::new("v1-prompt-confirm")
                            .primary()
                            .label(tr("确定"))
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.confirm_prompt(window, cx);
                            })),
                    ),
            )
            .into_any_element()
    }

    fn ssh_form_card(&self, _window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let muted = cx.theme().muted_foreground;
        let danger = cx.theme().danger;
        let Some(form) = &self.ssh_form else {
            return div().into_any_element();
        };
        let connecting = form.connecting;
        let error = form.error.clone();
        let trust_new = form.trust_new;
        let auth = form.auth;
        let save_as_one_key = form.save_as_one_key;
        let history_sessions = form.saved_sessions.clone();
        let history_app = cx.entity().downgrade();
        let host_history = InputGroupButton::new("v1-ssh-host-history")
            .accessibility_label(tr("从历史主机填入"))
            .dropdown_caret(true)
            .tooltip(tr("从历史主机填入"))
            .disabled(connecting || history_sessions.is_empty())
            .dropdown_menu_with_anchor(
                gpui_kit::Anchor::TopRight,
                move |mut menu, _window, _cx| {
                    menu = menu.item(PopupMenuItem::label(tr("历史主机")));
                    if history_sessions.is_empty() {
                        return menu.item(PopupMenuItem::label(tr(
                            "还没有历史主机；连接成功后会自动出现在这里",
                        )));
                    }
                    for (index, session) in history_sessions.iter().cloned().enumerate() {
                        let label = session.display_label();
                        let delete_label = tr("删除历史主机");
                        let delete_app = history_app.clone();
                        let delete_id = session.id.clone();
                        let delete_host = label.clone();
                        let deleting = Rc::new(std::cell::Cell::new(false));
                        let delete_flag = deleting.clone();
                        let fill_flag = deleting;
                        let fill_app = history_app.clone();
                        menu = menu.item(
                            PopupMenuItem::element(move |_, cx| {
                                let delete_app = delete_app.clone();
                                let delete_id = delete_id.clone();
                                let delete_host = delete_host.clone();
                                let delete_label = delete_label.clone();
                                let delete_flag = delete_flag.clone();
                                h_flex()
                                    .flex_1()
                                    .min_w_0()
                                    .items_center()
                                    .justify_between()
                                    .gap_2()
                                    .child(div().flex_1().min_w_0().truncate().child(label.clone()))
                                    .child(
                                        Button::new(("v1-ssh-history-delete", index))
                                            .ghost()
                                            .xsmall()
                                            .icon(IconName::Trash)
                                            .text_color(cx.theme().muted_foreground)
                                            .tooltip(delete_label.clone())
                                            .accessibility_label(delete_label)
                                            .on_click(move |_, window, cx| {
                                                delete_flag.set(true);
                                                let app = delete_app.clone();
                                                let id = delete_id.clone();
                                                let host = delete_host.clone();
                                                window.defer(cx, move |window, cx| {
                                                    let _ = app.update(cx, |this, cx| {
                                                        this.request_forget_saved_ssh(
                                                            &id, &host, window, cx,
                                                        );
                                                    });
                                                });
                                            }),
                                    )
                            })
                            .on_click(move |_, window, cx| {
                                // The trash button sits inside this row; its
                                // click fires first and marks the row so the
                                // fill handler does not run for the same click.
                                if fill_flag.replace(false) {
                                    return;
                                }
                                let app = fill_app.clone();
                                let session = session.clone();
                                window.defer(cx, move |window, cx| {
                                    let _ = app.update(cx, |this, cx| {
                                        this.fill_saved_ssh(session, window, cx);
                                    });
                                });
                            }),
                        );
                    }
                    menu
                },
            );
        // Every field row focuses its own input on mouse down. gpui-kit's
        // Input also focuses itself, but the first click on a freshly created
        // row can land on the frame's auto-focus instead: the field paints, the
        // frame gets the ring, and typing or pasting does nothing until a
        // second click. Focusing the state from the row's own listener runs
        // last and makes the first click work.
        let host_input = form.host.clone();
        let port_input = form.port.clone();
        let user_input = form.user.clone();
        let password_input = form.password.clone();
        let key_path_input = form.key_path.clone();
        let passphrase_input = form.passphrase.clone();
        let one_key_label_input = form.one_key_label.clone();
        let auth_fields = match auth {
            SshAuthChoice::Password => v_flex()
                .gap_1()
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |_, _, window, cx| {
                        password_input.update(cx, |state, cx| state.focus(window, cx));
                    }),
                )
                .child(Label::new(tr("密码")).text_xs())
                .child(Input::new(&form.password).suffix(form.password_toggle.clone()))
                .into_any_element(),
            SshAuthChoice::Key => v_flex()
                .gap_3()
                .child(
                    v_flex()
                        .gap_1()
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |_, _, window, cx| {
                                key_path_input.update(cx, |state, cx| state.focus(window, cx));
                            }),
                        )
                        .child(Label::new(tr("私钥路径")).text_xs())
                        .child(Input::new(&form.key_path)),
                )
                .child(
                    v_flex()
                        .gap_1()
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |_, _, window, cx| {
                                passphrase_input.update(cx, |state, cx| state.focus(window, cx));
                            }),
                        )
                        .child(Label::new(tr("私钥口令（可选）")).text_xs())
                        .child(Input::new(&form.passphrase).suffix(form.passphrase_toggle.clone())),
                )
                .into_any_element(),
            SshAuthChoice::OneKey => v_flex()
                .gap_1()
                .child(Label::new(tr("选择 OneKey")).text_xs())
                .child(
                    div().w_full().child(
                        Select::new(&form.one_key_select)
                            .id("v1-ssh-one-key-select")
                            .accessibility_label(tr("选择 OneKey"))
                            .placeholder(if form.one_key_options.is_empty() {
                                tr("还没有 OneKey。可先用密码登录并开启“保存为 OneKey”。")
                            } else {
                                tr("请选择一个 OneKey")
                            })
                            .disabled(form.one_key_options.is_empty()),
                    ),
                )
                .into_any_element(),
        };
        let hint = match auth {
            SshAuthChoice::Password => tr("密码认证；首次连接需信任主机密钥"),
            SshAuthChoice::Key => tr("私钥认证；支持无口令或带口令的 OpenSSH 私钥"),
            SshAuthChoice::OneKey => tr("复用已加密保存的账号与密码"),
        };

        let card = v_flex()
            .id("v1-ssh-card")
            .occlude()
            .w_full()
            .gap_3()
            .pt_4()
            .child(
                h_flex()
                    .gap_2()
                    .child(
                        v_flex()
                            .flex_1()
                            .gap_1()
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(move |_, _, window, cx| {
                                    host_input.update(cx, |state, cx| state.focus(window, cx));
                                }),
                            )
                            .child(Label::new(tr("主机")).text_xs())
                            .child(
                                InputGroup::new("v1-ssh-host-group")
                                    .input(InputGroupInput::new(&form.host))
                                    .addon(
                                        InputGroupAddon::new("v1-ssh-host-history-addon")
                                            .align(InputGroupAddonAlignment::InlineEnd)
                                            .pr(px(0.0))
                                            .child(host_history),
                                    ),
                            ),
                    )
                    .child(
                        v_flex()
                            .w(px(90.0))
                            .gap_1()
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(move |_, _, window, cx| {
                                    port_input.update(cx, |state, cx| state.focus(window, cx));
                                }),
                            )
                            .child(Label::new(tr("端口")).text_xs())
                            .child(Input::new(&form.port)),
                    ),
            )
            .when(auth != SshAuthChoice::OneKey, |card| {
                card.child(
                    v_flex()
                        .gap_1()
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |_, _, window, cx| {
                                user_input.update(cx, |state, cx| state.focus(window, cx));
                            }),
                        )
                        .child(Label::new(tr("用户名")).text_xs())
                        .child(Input::new(&form.user)),
                )
            })
            .child(
                h_flex()
                    .gap_1()
                    .child(
                        Button::new("v1-ssh-auth-password")
                            .small()
                            .when(auth == SshAuthChoice::Password, |button| button.primary())
                            .when(auth != SshAuthChoice::Password, |button| button.ghost())
                            .label(tr("密码"))
                            .on_click(cx.listener(|this, _, window, cx| {
                                if let Some(form) = &mut this.ssh_form {
                                    form.auth = SshAuthChoice::Password;
                                    form.set_one_key_selection(None, window, cx);
                                }
                                cx.notify();
                            })),
                    )
                    .child(
                        Button::new("v1-ssh-auth-key")
                            .small()
                            .when(auth == SshAuthChoice::Key, |button| button.primary())
                            .when(auth != SshAuthChoice::Key, |button| button.ghost())
                            .label(tr("私钥"))
                            .on_click(cx.listener(|this, _, window, cx| {
                                if let Some(form) = &mut this.ssh_form {
                                    form.auth = SshAuthChoice::Key;
                                    form.set_one_key_selection(None, window, cx);
                                }
                                cx.notify();
                            })),
                    )
                    .child(
                        Button::new("v1-ssh-auth-one-key")
                            .small()
                            .when(auth == SshAuthChoice::OneKey, |button| button.primary())
                            .when(auth != SshAuthChoice::OneKey, |button| button.ghost())
                            .label("OneKey")
                            .on_click(cx.listener(move |this, _, window, cx| {
                                if let Some(form) = &mut this.ssh_form {
                                    form.auth = SshAuthChoice::OneKey;
                                    form.save_as_one_key = false;
                                    if form.one_key_id.is_none()
                                        && let Some(id) = form
                                            .one_key_options
                                            .first()
                                            .map(|option| option.id.clone())
                                    {
                                        form.set_one_key_selection(Some(id.clone()), window, cx);
                                        form.error = form
                                            .fill_one_key_credentials(&id, window, cx)
                                            .err()
                                            .map(Into::into);
                                    }
                                }
                                cx.notify();
                            })),
                    ),
            )
            .child(auth_fields)
            .when(auth == SshAuthChoice::Password, |card| {
                card.child(
                    Checkbox::new("v1-ssh-save-one-key")
                        .checked(save_as_one_key)
                        .label(tr("同时保存为 OneKey"))
                        .on_click(cx.listener(|this, checked: &bool, _, cx| {
                            if let Some(form) = &mut this.ssh_form {
                                form.save_as_one_key = *checked;
                            }
                            cx.notify();
                        })),
                )
                .when(save_as_one_key, |card| {
                    card.child(
                        v_flex()
                            .gap_1()
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(move |_, _, window, cx| {
                                    one_key_label_input
                                        .update(cx, |state, cx| state.focus(window, cx));
                                }),
                            )
                            .child(Label::new(tr("OneKey 名称")).text_xs())
                            .child(Input::new(&form.one_key_label)),
                    )
                })
            })
            .child(
                Checkbox::new("v1-ssh-trust")
                    .checked(trust_new)
                    .label(tr("信任并记住新的主机密钥"))
                    .on_click(cx.listener(|this, checked: &bool, _, cx| {
                        if let Some(form) = &mut this.ssh_form {
                            form.trust_new = *checked;
                        }
                        cx.notify();
                    })),
            )
            .children(error.map(|error| Label::new(error).text_xs().text_color(danger)))
            .child(
                h_flex()
                    .items_center()
                    .gap_2()
                    .child(
                        Label::new(if connecting {
                            tr("正在连接…")
                        } else {
                            hint
                        })
                        .text_xs()
                        .text_color(muted),
                    )
                    .child(div().flex_1())
                    .child(
                        Button::new("v1-ssh-connect")
                            .primary()
                            .small()
                            .label(tr("连接"))
                            .disabled(connecting)
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.connect_ssh(window, cx);
                            })),
                    ),
            );
        card.into_any_element()
    }
}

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
                        this.recording_shortcut = Some(action);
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

/// Settings pages in sidebar order; Ctrl+1..8 jump to them.
const SETTINGS_PAGE_COUNT: usize = 8;

/// Where the mounted Settings generation should put keyboard focus.
#[derive(Clone, Copy, PartialEq, Eq)]
enum SettingsFocusGoal {
    /// The search box.
    Search,
    /// The page list (keyboard navigation highlight).
    Nav,
    /// The first control of the active page.
    Content,
}

fn settings_page_shortcut(keystroke: &gpui_kit::Keystroke) -> Option<usize> {
    if !keystroke.modifiers.control
        || keystroke.modifiers.shift
        || keystroke.modifiers.alt
        || keystroke.modifiers.platform
    {
        return None;
    }
    let digit = keystroke.key.parse::<usize>().ok()?;
    if !(1..=SETTINGS_PAGE_COUNT).contains(&digit) {
        return None;
    }
    Some(digit - 1)
}

fn settings_view(
    app: WeakEntity<DeckApp>,
    page: usize,
    generation: u64,
    recording: Option<String>,
    agent_views: Vec<AgentView>,
    agents_scanning: bool,
    update_check: UpdateCheck,
    update_channel_select: Entity<UpdateChannelSelect>,
    update_download: UpdateDownload,
    terminal_title_button_editor: Entity<TerminalTitleButtonEditor>,
) -> Settings {
    let zh = !crate::i18n::is_english();
    let mut agent_views = agent_views;
    if agent_views.is_empty() {
        agent_views = resolve_registry(&[], &[])
            .into_iter()
            .map(|agent| AgentView {
                agent,
                installed: false,
                path: None,
                version: None,
                health: AgentHealth::Missing,
            })
            .collect();
    }
    let mut agent_items = agent_views
        .into_iter()
        .map(|view| {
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
                .icon(IconName::Settings)
                .description(tr("主题、字体、字号与语言；修改立即保存"))
                .default_open(true)
                .group(
                    SettingGroup::new().items([
                        SettingItem::new(
                            tr("主题"),
                            SettingField::dropdown(
                                theme_options(),
                                |cx| cx.global::<Prefs>().theme.clone(),
                                |id, cx| {
                                    prefs::update(cx, |prefs| prefs.theme = id);
                                },
                            ),
                        ),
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
                            "密码以系统加密存储（Windows DPAPI）；启动时用保存的会话恢复远程窗口",
                        )),
                        SettingItem::new(
                            tr("多主机窗口"),
                            SettingField::switch(
                                |cx| cx.global::<Prefs>().multi_host_window,
                                |value, cx| {
                                    prefs::update(cx, |prefs| prefs.multi_host_window = value);
                                },
                            ),
                        )
                        .description(tr(
                            "在远程窗口中连接新主机时加入当前窗口，而不是再开一个窗口",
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
                            "工作区超过该天数未打开时回收其远端会话，下次打开只恢复布局并提示",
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

/// The workspace opened when no saved state exists: the user's home directory
/// on every platform.
///
/// Launching the app from another directory (a shell in `System32`, an IDE, a
/// shortcut with a different start-in) must not silently make that directory
/// the workspace. `~` is the one path that is always meaningful.
fn default_local_root() -> PathBuf {
    dirs::home_dir()
        .filter(|dir| dir.is_dir())
        .or_else(|| std::env::current_dir().ok().filter(|dir| dir.is_dir()))
        .unwrap_or_else(|| PathBuf::from("."))
}

const BUNDLED_FONT: &str = "内置 Nerd Font";
const SYSTEM_UI_FONT: &str = "系统默认";

/// Theme choices for the settings dropdown: the id is the persisted value and
/// the label follows the interface language. Theme names are package data, not
/// translated UI copy, so a new theme needs no locale entry.
fn theme_options() -> Vec<(SharedString, SharedString)> {
    let english = crate::i18n::is_english();
    crate::theme::catalog()
        .iter()
        .map(|theme| {
            (
                SharedString::from(theme.id.clone()),
                SharedString::from(theme.label(english)),
            )
        })
        .collect()
}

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
