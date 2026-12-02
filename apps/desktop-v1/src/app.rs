//! The CobDeck 1.0 shell: workspaces, tabs, terminal panes, the FILES /
//! SEARCH / GIT dock, settings and the command palette.
//!
//! All chrome is gpui-kit (`Sidebar`, `TabBar`, `Tree`, `Input`, `StatusBar`,
//! `Settings`, `Button`); all data is real and comes from the `cob-*` crates.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::time::Duration;

use cob_agent::SessionStatus;
use cob_fs::{Entry, EntryKind, FindHit, LocalFs};
use cob_git::GitRepo;
use cob_workspace::WorkspaceSet;
use gpui_kit::assets::IconName;
use gpui_kit::component::{
    ActiveTheme as _, Disableable as _, Icon, Sizable as _, StyledExt as _, TitleBar,
    WindowExt as _,
    button::{Button, ButtonVariants as _},
    command::{Command, CommandItem, CommandState},
    dialog::DialogFooter,
    h_flex,
    input::{Input, InputEvent, InputState},
    label::Label,
    list::ListItem,
    notification::Notification,
    setting::{NumberFieldOptions, SettingField, SettingGroup, SettingItem, SettingPage, Settings},
    sidebar::{
        Sidebar, SidebarCollapsible, SidebarFooter, SidebarGroup, SidebarHeader, SidebarMenu,
        SidebarMenuItem, SidebarToggleButton,
    },
    status_bar::StatusBar,
    tab::{Tab, TabBar},
    tree::{Tree, TreeEntry, TreeEvent, TreeItem, TreeState},
    v_flex,
};
use gpui_kit::prelude::*;
use gpui_kit::*;

use crate::editor::{EditorEvent, EditorPane};
use crate::palette::terminal_palette;
use crate::prefs::{self, Prefs};
use crate::terminal_pane::{PaneEvent, TerminalPane};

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
        ToggleDock,
        ToggleSidebar,
        RefreshGit,
        SaveFile
    ]
);

pub fn bind_keys(cx: &mut App) {
    cx.bind_keys([
        KeyBinding::new("ctrl-shift-p", TogglePalette, None),
        KeyBinding::new("ctrl-shift-o", ToggleSettings, None),
        KeyBinding::new("ctrl-shift-t", NewTab, None),
        KeyBinding::new("ctrl-shift-w", CloseTab, None),
        KeyBinding::new("ctrl-shift-e", ToggleDock, None),
        KeyBinding::new("ctrl-shift-b", ToggleSidebar, None),
        KeyBinding::new("ctrl-shift-r", RefreshGit, None),
        // Only inside the code editor: a terminal's Ctrl+S belongs to the
        // shell, and gpui-kit's editor adds the `mode=editor` context.
        KeyBinding::new("ctrl-s", SaveFile, Some("Input && mode == editor")),
    ]);
}

// ---------------------------------------------------------------------------
// Model
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum DockTab {
    Files,
    Search,
    Git,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Cmd {
    NewTab,
    CloseTab,
    ToggleDock,
    ToggleSidebar,
    ToggleTheme,
    Settings,
    AddWorkspace,
    Refresh,
}

const COMMANDS: &[Cmd] = &[
    Cmd::NewTab,
    Cmd::CloseTab,
    Cmd::ToggleDock,
    Cmd::ToggleSidebar,
    Cmd::ToggleTheme,
    Cmd::Settings,
    Cmd::AddWorkspace,
    Cmd::Refresh,
];

fn command_text(cmd: Cmd) -> (&'static str, &'static str) {
    match cmd {
        Cmd::NewTab => ("新建终端标签页", "Ctrl+Shift+T"),
        Cmd::CloseTab => ("关闭当前标签页", "Ctrl+Shift+W"),
        Cmd::ToggleDock => ("显示 / 隐藏右侧面板", "Ctrl+Shift+E"),
        Cmd::ToggleSidebar => ("折叠 / 展开工作区侧栏", "Ctrl+Shift+B"),
        Cmd::ToggleTheme => ("切换深色 / 浅色主题", ""),
        Cmd::Settings => ("打开设置", "Ctrl+Shift+O"),
        Cmd::AddWorkspace => ("添加工作区…", ""),
        Cmd::Refresh => ("刷新文件树与 Git 状态", "Ctrl+Shift+R"),
    }
}

fn command_icon(cmd: Cmd) -> IconName {
    match cmd {
        Cmd::NewTab => IconName::SquareTerminal,
        Cmd::CloseTab => IconName::Close,
        Cmd::ToggleDock => IconName::PanelLeft,
        Cmd::ToggleSidebar => IconName::PanelLeft,
        Cmd::ToggleTheme => IconName::Sun,
        Cmd::Settings => IconName::Settings,
        Cmd::AddWorkspace => IconName::Folder,
        Cmd::Refresh => IconName::RefreshCw,
    }
}

enum TabKind {
    Terminal(Entity<TerminalPane>),
    Editor(Entity<EditorPane>),
}

struct TabItem {
    kind: TabKind,
    _sub: Option<Subscription>,
}

impl TabItem {
    fn title(&self, cx: &App) -> SharedString {
        match &self.kind {
            TabKind::Terminal(pane) => pane.read(cx).title(),
            TabKind::Editor(editor) => editor.read(cx).title(),
        }
    }

    fn icon(&self) -> IconName {
        match self.kind {
            TabKind::Terminal(_) => IconName::SquareTerminal,
            TabKind::Editor(_) => IconName::FileText,
        }
    }

    fn terminal(&self) -> Option<&Entity<TerminalPane>> {
        match &self.kind {
            TabKind::Terminal(pane) => Some(pane),
            TabKind::Editor(_) => None,
        }
    }

    fn editor(&self) -> Option<&Entity<EditorPane>> {
        match &self.kind {
            TabKind::Editor(editor) => Some(editor),
            TabKind::Terminal(_) => None,
        }
    }

    fn is_dirty(&self, cx: &App) -> bool {
        self.editor()
            .is_some_and(|editor| editor.read(cx).is_dirty())
    }
}

struct GitFileRow {
    path: String,
    name: String,
    folder: String,
    code: char,
}

struct GitInfo {
    repo: bool,
    branch: SharedString,
    ahead: u32,
    behind: u32,
    files: Vec<GitFileRow>,
    error: Option<SharedString>,
}

impl Default for GitInfo {
    fn default() -> Self {
        Self {
            repo: false,
            branch: "—".into(),
            ahead: 0,
            behind: 0,
            files: Vec::new(),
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
        Ok(status) => GitInfo {
            repo: true,
            branch: if status.branch.is_empty() {
                "HEAD".into()
            } else {
                status.branch.clone().into()
            },
            ahead: status.ahead,
            behind: status.behind,
            files: status
                .files
                .iter()
                .map(|file| {
                    let code = if file.index != ' ' {
                        file.index
                    } else {
                        file.worktree
                    };
                    let (folder, name) = match file.path.rsplit_once('/') {
                        Some((folder, name)) => (folder.to_string(), name.to_string()),
                        None => (String::new(), file.path.clone()),
                    };
                    GitFileRow {
                        path: file.path.clone(),
                        name,
                        folder,
                        code,
                    }
                })
                .collect(),
            error: None,
        },
        Err(error) => GitInfo {
            repo: true,
            error: Some(error.message().to_string().into()),
            ..GitInfo::default()
        },
    }
}

struct FileTree {
    tree: Entity<TreeState>,
    children: HashMap<String, Vec<Entry>>,
    dirs: HashSet<String>,
    expanded: HashSet<String>,
    root_label: SharedString,
    _sub: Option<Subscription>,
}

impl FileTree {
    fn build_items(&self) -> Vec<TreeItem> {
        vec![self.build_dir("", &self.root_label)]
    }

    fn build_dir(&self, path: &str, label: &str) -> TreeItem {
        let mut item = TreeItem::new(path.to_string(), label.to_string());
        if let Some(entries) = self.children.get(path) {
            let children: Vec<TreeItem> = entries
                .iter()
                .map(|entry| self.build_entry(entry))
                .collect();
            item = item
                .expanded(path.is_empty() || self.expanded.contains(path))
                .children(children);
        }
        item
    }

    fn build_entry(&self, entry: &Entry) -> TreeItem {
        if entry.kind == EntryKind::Dir {
            self.build_dir(&entry.path, &entry.name)
        } else {
            TreeItem::new(entry.path.clone(), entry.name.clone())
        }
    }

    fn rebuild(&mut self, cx: &mut App) {
        let items = self.build_items();
        self.tree.update(cx, |state, cx| state.set_items(items, cx));
    }

    fn insert_children(&mut self, path: &str, entries: Vec<Entry>) {
        for entry in &entries {
            if entry.kind == EntryKind::Dir {
                self.dirs.insert(entry.path.clone());
            }
        }
        self.children.insert(path.to_string(), entries);
    }

    fn reload(&mut self, fs: &LocalFs, cx: &mut App) {
        self.children.clear();
        self.dirs.clear();
        self.expanded.clear();
        if let Ok(listing) = fs.list("", false) {
            self.insert_children("", listing.entries);
        }
        self.rebuild(cx);
    }
}

struct Space {
    root: PathBuf,
    fs: LocalFs,
    tabs: Vec<TabItem>,
    active: usize,
    files: FileTree,
    git: GitInfo,
    search_hits: Vec<FindHit>,
}

impl Space {
    fn new(
        window: &mut Window,
        cx: &mut Context<DeckApp>,
        id: String,
        root: PathBuf,
    ) -> Option<Self> {
        let fs = LocalFs::new(&root).ok()?;
        let root_label: SharedString = root
            .file_name()
            .and_then(|name| name.to_str())
            .unwrap_or("workspace")
            .to_string()
            .into();

        let mut children = HashMap::new();
        let mut dirs = HashSet::new();
        if let Ok(listing) = fs.list("", false) {
            for entry in &listing.entries {
                if entry.kind == EntryKind::Dir {
                    dirs.insert(entry.path.clone());
                }
            }
            children.insert(String::new(), listing.entries);
        }

        let mut files = FileTree {
            tree: cx.new(|cx| TreeState::new(cx)),
            children,
            dirs,
            expanded: HashSet::new(),
            root_label,
            _sub: None,
        };
        let items = files.build_items();
        files
            .tree
            .update(cx, |state, cx| state.set_items(items, cx));
        let event_id = id.clone();
        let sub = cx.subscribe_in(
            &files.tree,
            window,
            move |this, _tree, event: &TreeEvent, _window, cx| {
                this.on_tree_event(&event_id, event, cx);
            },
        );
        files._sub = Some(sub);

        Some(Self {
            root,
            fs,
            tabs: Vec::new(),
            active: 0,
            files,
            git: GitInfo::default(),
            search_hits: Vec::new(),
        })
    }

    fn add_terminal(&mut self, window: &mut Window, cx: &mut Context<DeckApp>) {
        let palette = terminal_palette(cx.theme());
        let font_size = px(cx.global::<Prefs>().terminal_font_size);
        let title = format!("终端 {}", self.tabs.len() + 1);
        let cwd = self.root.clone();
        let pane = cx.new(|cx| TerminalPane::new(cx, cwd, title, font_size, palette));
        let sub = cx.subscribe_in(
            &pane,
            window,
            |_this, _pane, _event: &PaneEvent, _window, cx| {
                cx.notify();
            },
        );
        pane.update(cx, |pane, cx| pane.grab_focus(window, cx));
        let pane_for_focus = pane.clone();
        cx.defer_in(window, move |_this, window, cx| {
            pane_for_focus.update(cx, |pane, cx| pane.grab_focus(window, cx));
        });
        self.tabs.push(TabItem {
            kind: TabKind::Terminal(pane),
            _sub: Some(sub),
        });
        self.active = self.tabs.len() - 1;
    }

    fn focus_active(&self, window: &mut Window, cx: &mut App) {
        if let Some(tab) = self.tabs.get(self.active)
            && let TabKind::Terminal(pane) = &tab.kind
        {
            pane.update(cx, |pane, cx| pane.grab_focus(window, cx));
        }
    }

    fn active_terminal(&self) -> Option<&Entity<TerminalPane>> {
        self.tabs.get(self.active).and_then(TabItem::terminal)
    }
}

pub struct DeckApp {
    workspaces: WorkspaceSet,
    active_ws: String,
    spaces: HashMap<String, Space>,
    root_focus: FocusHandle,
    dock: DockTab,
    dock_visible: bool,
    sidebar_collapsed: bool,
    search: Entity<InputState>,
    search_generation: u64,
    /// The gpui-kit command palette. `Some` while the overlay is open; the
    /// entity owns the query, filtering and keyboard navigation.
    palette: Option<Entity<CommandState>>,
    settings_open: bool,
    add_ws_open: bool,
    add_ws_input: Option<Entity<InputState>>,
    _search_sub: Subscription,
    _add_ws_sub: Option<Subscription>,
    _prefs_sub: Subscription,
    _activation_sub: Subscription,
    next_id: u64,
}

impl DeckApp {
    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let state_path = prefs::workspaces_path();
        let fallback = std::env::current_dir()
            .ok()
            .filter(|dir| dir.is_dir())
            .or_else(dirs::home_dir)
            .unwrap_or_else(|| PathBuf::from("."));
        let mut workspaces = WorkspaceSet::load_or_default(&state_path, fallback);
        workspaces.validate_active();
        let active_ws = workspaces.active_id().unwrap_or_default().to_string();

        let search = cx.new(|cx| InputState::new(window, cx).placeholder("搜索文件名…"));
        let search_sub = cx.subscribe_in(
            &search,
            window,
            |this, _input, event: &InputEvent, window, cx| match event {
                InputEvent::Change => this.run_search(cx),
                InputEvent::PressEnter { .. } => this.open_first_search_hit(window, cx),
                _ => {}
            },
        );
        let prefs_sub = cx.observe_global::<Prefs>(|this, cx| this.apply_prefs(cx));
        // External edits are noticed when the user returns to the window, not
        // by a watcher; stat is cheap and only the active workspace is read.
        let activation_sub = cx.observe_window_activation(window, |this, window, cx| {
            if window.is_window_active() {
                this.check_open_editors(window, cx);
            }
        });

        let mut app = Self {
            workspaces,
            active_ws,
            spaces: HashMap::new(),
            root_focus: cx.focus_handle(),
            dock: DockTab::Files,
            dock_visible: true,
            sidebar_collapsed: false,
            search,
            search_generation: 0,
            palette: None,
            settings_open: false,
            add_ws_open: false,
            add_ws_input: None,
            _search_sub: search_sub,
            _add_ws_sub: None,
            _prefs_sub: prefs_sub,
            _activation_sub: activation_sub,
            next_id: 1,
        };
        let active = app.active_ws.clone();
        app.activate_workspace(&active, window, cx);
        app
    }

    // -- workspaces ------------------------------------------------------

    fn save_workspaces(&self) {
        if let Err(error) = self.workspaces.save(&prefs::workspaces_path()) {
            log::warn!("1.0 workspaces: save failed: {error}");
        }
    }

    fn activate_workspace(&mut self, id: &str, window: &mut Window, cx: &mut Context<Self>) {
        if !self.workspaces.activate(id) {
            return;
        }
        self.active_ws = id.to_string();
        self.save_workspaces();
        self.ensure_space(id, window, cx);
        let needs_tab = self
            .current_space()
            .is_none_or(|space| space.tabs.is_empty());
        if needs_tab && let Some(space) = self.current_space_mut() {
            space.add_terminal(window, cx);
        }
        self.refresh_git(cx);
        self.focus_active_tab(window, cx);
        cx.notify();
    }

    fn ensure_space(&mut self, id: &str, window: &mut Window, cx: &mut Context<Self>) {
        if self.spaces.contains_key(id) {
            return;
        }
        let Some(root) = self
            .workspaces
            .get(id)
            .and_then(|workspace| workspace.local_root().map(Path::to_path_buf))
        else {
            return;
        };
        let Some(space) = Space::new(window, cx, id.to_string(), root.clone()) else {
            window.push_notification(
                Notification::error(format!("无法打开工作区 {}", root.display())),
                cx,
            );
            return;
        };
        self.spaces.insert(id.to_string(), space);
    }

    fn current_space(&self) -> Option<&Space> {
        self.spaces.get(&self.active_ws)
    }

    fn current_space_mut(&mut self) -> Option<&mut Space> {
        self.spaces.get_mut(&self.active_ws)
    }

    // -- tabs ------------------------------------------------------------

    fn new_tab(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(space) = self.current_space_mut() else {
            return;
        };
        space.add_terminal(window, cx);
        cx.notify();
    }

    /// Close a tab, refusing to drop unsaved edits without an explicit choice.
    fn close_tab(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        let editor = self
            .current_space()
            .and_then(|space| space.tabs.get(index))
            .and_then(|tab| match &tab.kind {
                TabKind::Editor(editor) => Some(editor.clone()),
                TabKind::Terminal(_) => None,
            });
        if let Some(editor) = editor
            && editor.read(cx).is_dirty()
        {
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
        let Some(space) = self.current_space_mut() else {
            return;
        };
        if index >= space.tabs.len() {
            return;
        }
        space.tabs.remove(index);
        if space.tabs.is_empty() {
            space.active = 0;
        } else if space.active >= space.tabs.len() {
            space.active = space.tabs.len() - 1;
        } else if index < space.active {
            space.active -= 1;
        }
        self.focus_active_tab(window, cx);
        cx.notify();
    }

    /// Close the tab that shows `editor`, identified by entity rather than
    /// index so a dialog cannot close a different tab after a reorder.
    fn close_editor_tab(
        &mut self,
        editor: &Entity<EditorPane>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(index) = self.current_space().and_then(|space| {
            space.tabs.iter().position(|tab| {
                tab.editor()
                    .is_some_and(|open| open.entity_id() == editor.entity_id())
            })
        }) else {
            return;
        };
        self.close_tab_now(index, window, cx);
    }

    fn select_tab(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(space) = self.current_space_mut() else {
            return;
        };
        if index < space.tabs.len() {
            space.active = index;
            if let Some(editor) = space.tabs[index].editor().cloned() {
                editor.update(cx, |pane, cx| pane.check_external(window, cx));
            }
            self.focus_active_tab(window, cx);
            cx.notify();
        }
    }

    /// Give focus to the active control: the terminal, the editor, or the
    /// shell itself when no tab is open.
    fn focus_active_tab(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(tab) = self
            .current_space()
            .and_then(|space| space.tabs.get(space.active))
        else {
            self.root_focus.focus(window, cx);
            return;
        };
        match &tab.kind {
            TabKind::Terminal(_) => {
                if let Some(space) = self.current_space() {
                    space.focus_active(window, cx);
                }
            }
            TabKind::Editor(editor) => editor.update(cx, |pane, cx| pane.focus(window, cx)),
        }
    }

    /// Save the active editor. Returns whether the file was written.
    fn save_active_editor(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let Some(editor) = self
            .current_space()
            .and_then(|space| space.tabs.get(space.active))
            .and_then(TabItem::editor)
            .cloned()
        else {
            return false;
        };
        editor.update(cx, |pane, cx| pane.save(window, cx, false))
    }

    /// `stat` every editor tab in the active workspace after the window
    /// becomes active again.
    fn check_open_editors(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let editors: Vec<Entity<EditorPane>> = self
            .current_space()
            .map(|space| {
                space
                    .tabs
                    .iter()
                    .filter_map(|tab| tab.editor().cloned())
                    .collect()
            })
            .unwrap_or_default();
        for editor in editors {
            editor.update(cx, |pane, cx| pane.check_external(window, cx));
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
                .title("未保存的更改")
                .w(px(460.0))
                .child(Label::new(format!("「{title}」有未保存的更改。")).text_sm())
                .footer(
                    DialogFooter::new()
                        .child(Button::new("v1-close-cancel").label("取消").on_click(
                            move |_, window, cx| {
                                window.close_dialog(cx);
                            },
                        ))
                        .child(
                            Button::new("v1-close-discard")
                                .danger()
                                .label("不保存")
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
                                .label("保存")
                                .on_click(move |_, window, cx| {
                                    window.close_dialog(cx);
                                    let _ = save.update(cx, |this, cx| {
                                        let saved = save_editor
                                            .update(cx, |pane, cx| pane.save(window, cx, false));
                                        if saved {
                                            this.close_editor_tab(&save_editor, window, cx);
                                        } else {
                                            // A conflict or I/O error leaves
                                            // the tab open with its banner.
                                            this.refresh_git(cx);
                                        }
                                    });
                                }),
                        ),
                )
        });
    }

    // -- FILES -----------------------------------------------------------

    fn reload_files(&mut self, cx: &mut Context<Self>) {
        let skip = self
            .current_space()
            .map_or(HashSet::new(), |space| space.files.expanded.clone());
        let fs = self.current_space().map(|space| space.fs.clone());
        let Some(space) = self.current_space_mut() else {
            return;
        };
        space.files.expanded = skip;
        if let Some(fs) = fs {
            space.files.reload(&fs, cx);
        }
        cx.notify();
    }

    fn on_tree_event(&mut self, ws_id: &str, event: &TreeEvent, cx: &mut Context<Self>) {
        let Some(space) = self.spaces.get_mut(ws_id) else {
            return;
        };
        match event {
            TreeEvent::Expanded(id) => {
                space.files.expanded.insert(id.to_string());
                let path = id.to_string();
                if !space.files.children.contains_key(&path) {
                    let fs = space.fs.clone();
                    if let Ok(listing) = fs.list(&path, false) {
                        space.files.insert_children(&path, listing.entries);
                        space.files.rebuild(cx);
                    }
                }
            }
            TreeEvent::Collapsed(id) => {
                space.files.expanded.remove(id.as_ref());
            }
        }
        cx.notify();
    }

    fn load_dir(&mut self, ws_id: &str, path: &str, cx: &mut Context<Self>) {
        let Some(space) = self.spaces.get_mut(ws_id) else {
            return;
        };
        if space.files.children.contains_key(path) {
            return;
        }
        let fs = space.fs.clone();
        match fs.list(path, false) {
            Ok(listing) => {
                space.files.insert_children(path, listing.entries);
                space.files.rebuild(cx);
                cx.notify();
            }
            Err(error) => {
                log::warn!("1.0 files: cannot list {path}: {error:?}");
            }
        }
    }

    fn open_file(&mut self, ws_id: &str, path: &str, window: &mut Window, cx: &mut Context<Self>) {
        let Some(space) = self.spaces.get_mut(ws_id) else {
            return;
        };
        for (index, tab) in space.tabs.iter().enumerate() {
            if let TabKind::Editor(editor) = &tab.kind
                && editor.read(cx).path().as_ref() == path
            {
                space.active = index;
                let editor = editor.clone();
                editor.update(cx, |pane, cx| pane.check_external(window, cx));
                self.focus_active_tab(window, cx);
                cx.notify();
                return;
            }
        }
        let fs = space.fs.clone();
        match space.fs.read_file(path) {
            Ok(content) => {
                let editor = cx.new(|cx| EditorPane::new(window, cx, &content, fs));
                let sub = cx.subscribe_in(
                    &editor,
                    window,
                    |this, _editor, event: &EditorEvent, _window, cx| {
                        if matches!(event, EditorEvent::Saved) {
                            this.refresh_git(cx);
                        }
                        // The tab title paints the dirty marker here.
                        cx.notify();
                    },
                );
                space.tabs.push(TabItem {
                    kind: TabKind::Editor(editor),
                    _sub: Some(sub),
                });
                space.active = space.tabs.len() - 1;
                self.focus_active_tab(window, cx);
                cx.notify();
            }
            Err(error) => {
                window.push_notification(
                    Notification::error(format!("无法打开 {path}：{error}")),
                    cx,
                );
            }
        }
    }

    fn activate_path(
        &mut self,
        ws_id: &str,
        path: &str,
        is_dir: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if is_dir {
            self.load_dir(ws_id, path, cx);
        } else {
            self.open_file(ws_id, path, window, cx);
        }
    }

    // -- SEARCH ----------------------------------------------------------

    fn run_search(&mut self, cx: &mut Context<Self>) {
        let query = self.search.read(cx).value().trim().to_string();
        let ws_id = self.active_ws.clone();
        if query.is_empty() {
            if let Some(space) = self.spaces.get_mut(&ws_id) {
                space.search_hits.clear();
            }
            cx.notify();
            return;
        }
        let Some(space) = self.spaces.get(&ws_id) else {
            return;
        };
        let fs = space.fs.clone();
        let generation = self.next_id;
        self.next_id += 1;
        self.search_generation = generation;
        cx.spawn(async move |this, cx| {
            let query_for_walk = query.clone();
            let hits = cx
                .background_executor()
                .spawn(async move {
                    fs.find_with_timeout(&query_for_walk, 80, Duration::from_millis(800))
                        .unwrap_or_default()
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                if this.search_generation != generation {
                    return;
                }
                if let Some(space) = this.spaces.get_mut(&ws_id) {
                    space.search_hits = hits;
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn open_first_search_hit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let ws_id = self.active_ws.clone();
        let Some(path) = self
            .spaces
            .get(&ws_id)
            .and_then(|space| space.search_hits.first())
            .map(|hit| hit.path.clone())
        else {
            return;
        };
        self.open_file(&ws_id, &path, window, cx);
    }

    // -- GIT -------------------------------------------------------------

    fn refresh_git(&mut self, cx: &mut Context<Self>) {
        let Some(space) = self.current_space_mut() else {
            return;
        };
        space.git = load_git(&space.root);
        cx.notify();
    }

    fn stage_all(&mut self, cx: &mut Context<Self>) {
        let Some(space) = self.current_space() else {
            return;
        };
        let Ok(repo) = GitRepo::new(&space.root) else {
            return;
        };
        if let Err(error) = repo.stage_all() {
            log::warn!("1.0 git: stage all failed: {error}");
        }
        self.refresh_git(cx);
    }

    // -- preferences -----------------------------------------------------

    fn apply_prefs(&mut self, cx: &mut Context<Self>) {
        let palette = terminal_palette(cx.theme());
        let font_size = px(cx.global::<Prefs>().terminal_font_size);
        for space in self.spaces.values() {
            for tab in &space.tabs {
                if let Some(pane) = tab.terminal() {
                    pane.update(cx, |pane, cx| {
                        pane.set_style(font_size, palette, cx);
                    });
                }
            }
        }
        cx.notify();
    }

    // -- overlays --------------------------------------------------------

    fn open_palette(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let state = cx.new(|cx| CommandState::new(window, cx));
        state.update(cx, |state, cx| state.focus(window, cx));
        self.palette = Some(state);
        self.settings_open = false;
        self.add_ws_open = false;
        self.add_ws_input = None;
        self._add_ws_sub = None;
        cx.notify();
    }

    fn open_settings(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.settings_open = true;
        self.palette = None;
        self.add_ws_open = false;
        self.add_ws_input = None;
        self._add_ws_sub = None;
        self.root_focus.focus(window, cx);
        cx.notify();
    }

    fn open_add_workspace(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let input = cx.new(|cx| InputState::new(window, cx).placeholder("工作区目录的绝对路径…"));
        let sub = cx.subscribe_in(
            &input,
            window,
            |this, _input, event: &InputEvent, window, cx| {
                if matches!(event, InputEvent::PressEnter { .. }) {
                    this.add_workspace_from_input(window, cx);
                }
            },
        );
        input.update(cx, |state, cx| state.focus(window, cx));
        self.add_ws_input = Some(input);
        self._add_ws_sub = Some(sub);
        self.add_ws_open = true;
        self.palette = None;
        self.settings_open = false;
        cx.notify();
    }

    fn close_overlays(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.settings_open = false;
        self.palette = None;
        self.add_ws_open = false;
        self.add_ws_input = None;
        self._add_ws_sub = None;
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
        let mut path = PathBuf::from(&raw);
        if path.is_relative() {
            path = std::env::current_dir().unwrap_or_default().join(path);
        }
        match self.workspaces.add_local(path) {
            Ok(workspace) => {
                let id = workspace.id.clone();
                self.save_workspaces();
                self.close_overlays(window, cx);
                self.activate_workspace(&id, window, cx);
            }
            Err(error) => {
                window
                    .push_notification(Notification::error(format!("无法添加工作区：{error}")), cx);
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
                let index = self.current_space().map(|space| space.active).unwrap_or(0);
                self.close_tab(index, window, cx);
            }
            Cmd::ToggleDock => {
                self.dock_visible = !self.dock_visible;
                cx.notify();
            }
            Cmd::ToggleSidebar => {
                self.sidebar_collapsed = !self.sidebar_collapsed;
                cx.notify();
            }
            Cmd::ToggleTheme => {
                prefs::update(cx, |prefs| {
                    prefs.theme = if prefs.mode() == gpui_kit::component::ThemeMode::Light {
                        "深色".into()
                    } else {
                        "浅色".into()
                    };
                });
            }
            Cmd::Settings => self.open_settings(window, cx),
            Cmd::AddWorkspace => self.open_add_workspace(window, cx),
            Cmd::Refresh => {
                self.reload_files(cx);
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
        if event.keystroke.key == "escape" && (self.settings_open || self.add_ws_open) {
            self.close_overlays(window, cx);
            cx.stop_propagation();
        }
    }

    fn workspace_dot(&self, id: &str, cx: &App) -> Option<Hsla> {
        let space = self.spaces.get(id)?;
        let mut best = 0u8;
        let mut found = false;
        for tab in &space.tabs {
            let Some(pane) = tab.terminal() else {
                continue;
            };
            let (status, agent) = pane.read(cx).status();
            if agent.is_none() {
                continue;
            }
            found = true;
            let rank = match status {
                SessionStatus::Working | SessionStatus::Thinking => 3,
                SessionStatus::Waiting | SessionStatus::Blocked => 2,
                SessionStatus::Error => 1,
                _ => 0,
            };
            best = best.max(rank);
        }
        if !found {
            return None;
        }
        let theme = cx.theme();
        Some(match best {
            3 => theme.success,
            2 => theme.warning,
            1 => theme.danger,
            _ => theme.muted_foreground,
        })
    }

    fn active_status_text(&self, cx: &App) -> Option<(String, Hsla)> {
        let space = self.current_space()?;
        let pane = space.active_terminal()?;
        let (status, agent) = pane.read(cx).status();
        let agent = agent?;
        let color = match status {
            SessionStatus::Working | SessionStatus::Thinking => cx.theme().success,
            SessionStatus::Waiting | SessionStatus::Blocked => cx.theme().warning,
            SessionStatus::Error => cx.theme().danger,
            _ => cx.theme().muted_foreground,
        };
        Some((format!("{agent} · {}", status.label()), color))
    }
}

impl Render for DeckApp {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let bg = cx.theme().background;
        let fg = cx.theme().foreground;

        let mut root = v_flex()
            .size_full()
            .bg(bg)
            .text_color(fg)
            .track_focus(&self.root_focus)
            .on_key_down(cx.listener(Self::on_root_key_down))
            .on_action(cx.listener(|this, _: &TogglePalette, window, cx| {
                if this.palette.is_some() {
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
            .on_action(cx.listener(|this, _: &CloseTab, window, cx| {
                let index = this.current_space().map(|space| space.active).unwrap_or(0);
                this.close_tab(index, window, cx);
            }))
            .on_action(cx.listener(|this, _: &ToggleDock, _window, cx| {
                this.dock_visible = !this.dock_visible;
                cx.notify();
            }))
            .on_action(cx.listener(|this, _: &ToggleSidebar, _window, cx| {
                this.sidebar_collapsed = !this.sidebar_collapsed;
                cx.notify();
            }))
            .on_action(cx.listener(|this, _: &RefreshGit, _window, cx| {
                this.reload_files(cx);
                this.refresh_git(cx);
            }))
            .on_action(cx.listener(|this, _: &SaveFile, window, cx| {
                this.save_active_editor(window, cx);
            }))
            .child(self.title_bar(cx))
            .child(
                h_flex()
                    .flex_1()
                    .min_h_0()
                    .child(self.sidebar(window, cx))
                    .child(
                        v_flex()
                            .flex_1()
                            .min_w_0()
                            .h_full()
                            .child(self.tab_bar(window, cx))
                            .child(self.main_area(window, cx))
                            .child(self.terminal_status(cx)),
                    )
                    .children(self.dock_visible.then(|| self.dock(cx))),
            )
            .child(self.status_bar(cx));

        if self.settings_open {
            root = root.child(self.overlay_layer(Overlay::Settings, window, cx));
        }
        if self.palette.is_some() {
            root = root.child(self.overlay_layer(Overlay::Palette, window, cx));
        }
        if self.add_ws_open {
            root = root.child(self.overlay_layer(Overlay::AddWorkspace, window, cx));
        }
        root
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
}

impl DeckApp {
    fn title_bar(&self, cx: &Context<Self>) -> impl IntoElement {
        let muted = cx.theme().muted_foreground;
        let primary = cx.theme().primary;
        let current = self
            .workspaces
            .get(&self.active_ws)
            .map(|workspace| workspace.root_display())
            .unwrap_or_default();

        TitleBar::new().child(
            h_flex()
                .flex_1()
                .gap_2()
                .items_center()
                .child(Icon::new(IconName::SquareTerminal).text_color(primary))
                .child(Label::new("CobDeck").text_sm().font_semibold())
                .child(Label::new("1.0").text_xs().text_color(muted))
                .child(div().w(px(1.0)).h(px(14.0)).bg(cx.theme().border))
                .child(Label::new(current).text_xs().text_color(muted))
                .child(div().flex_1()),
        )
    }

    fn sidebar(&self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let muted = cx.theme().muted_foreground;
        let rows: Vec<SidebarMenuItem> = self
            .workspaces
            .workspaces()
            .iter()
            .map(|workspace| {
                let id = workspace.id.clone();
                let active = id == self.active_ws;
                let dot = self.workspace_dot(&id, cx);
                let mut item = SidebarMenuItem::new(workspace.name.clone())
                    .icon(IconName::Folder)
                    .active(active)
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.activate_workspace(&id, window, cx);
                    }));
                if let Some(color) = dot {
                    item = item.suffix(move |_, _| div().size(px(6.0)).rounded_full().bg(color));
                }
                item
            })
            .collect();

        Sidebar::<SidebarGroup<SidebarMenu>>::new("v1-workspaces")
            .collapsible(SidebarCollapsible::Icon)
            .collapsed(self.sidebar_collapsed)
            .header(
                SidebarHeader::new().child(
                    h_flex()
                        .w_full()
                        .items_center()
                        .justify_between()
                        .child(Label::new("工作区").text_xs().text_color(muted))
                        .child(
                            Button::new("v1-add-workspace")
                                .ghost()
                                .xsmall()
                                .icon(IconName::Plus)
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.open_add_workspace(window, cx);
                                })),
                        ),
                ),
            )
            .child(
                SidebarGroup::<SidebarMenu>::new("本机").child(SidebarMenu::new().children(rows)),
            )
            .footer(
                SidebarFooter::new().child(
                    Button::new("v1-settings-footer")
                        .ghost()
                        .small()
                        .icon(IconName::Settings)
                        .label("设置")
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.open_settings(window, cx);
                        })),
                ),
            )
    }

    fn tab_bar(&self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let bg = cx.theme().tab_bar;
        let border = cx.theme().border;
        let muted = cx.theme().muted_foreground;
        let dark = cx.theme().is_dark();
        let active_index = self.current_space().map(|space| space.active).unwrap_or(0);

        let tabs: Vec<Tab> = self
            .current_space()
            .map(|space| {
                space
                    .tabs
                    .iter()
                    .enumerate()
                    .map(|(index, tab)| {
                        let title = if tab.is_dirty(cx) {
                            SharedString::from(format!("{} •", tab.title(cx)))
                        } else {
                            tab.title(cx)
                        };
                        Tab::new()
                            .label(title)
                            .prefix(Icon::new(tab.icon()).xsmall())
                            .suffix(
                                Button::new(("v1-close-tab", index))
                                    .ghost()
                                    .xsmall()
                                    .icon(IconName::Close)
                                    .text_color(muted)
                                    .on_click(cx.listener(move |this, _, window, cx| {
                                        this.close_tab(index, window, cx);
                                    })),
                            )
                    })
                    .collect()
            })
            .unwrap_or_default();

        div()
            .flex_shrink_0()
            .bg(bg)
            .border_b_1()
            .border_color(border)
            .child(
                TabBar::new("v1-main-tabs")
                    .folder()
                    .selected_index(active_index)
                    .on_click(cx.listener(|this, index: &usize, window, cx| {
                        this.select_tab(*index, window, cx);
                    }))
                    .children(tabs)
                    .suffix(
                        h_flex()
                            .px_2()
                            .gap_1()
                            .child(
                                Button::new("v1-new-tab")
                                    .ghost()
                                    .xsmall()
                                    .icon(IconName::Plus)
                                    .tooltip("新建终端（Ctrl+Shift+T）")
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.new_tab(window, cx);
                                    })),
                            )
                            .child(div().w(px(1.0)).h(px(18.0)).bg(border))
                            .child(
                                Button::new("v1-palette")
                                    .ghost()
                                    .xsmall()
                                    .icon(IconName::Command)
                                    .tooltip("命令面板（Ctrl+Shift+P）")
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.open_palette(window, cx);
                                    })),
                            )
                            .child(
                                Button::new("v1-theme")
                                    .ghost()
                                    .xsmall()
                                    .icon(if dark { IconName::Sun } else { IconName::Moon })
                                    .tooltip("切换主题")
                                    .on_click(cx.listener(|_this, _, _window, cx| {
                                        prefs::update(cx, |prefs| {
                                            prefs.theme = if prefs.mode()
                                                == gpui_kit::component::ThemeMode::Light
                                            {
                                                "深色".into()
                                            } else {
                                                "浅色".into()
                                            };
                                        });
                                    })),
                            )
                            .child(
                                Button::new("v1-dock-toggle")
                                    .ghost()
                                    .xsmall()
                                    .icon(IconName::PanelLeft)
                                    .tooltip("显示 / 隐藏右侧面板（Ctrl+Shift+E）")
                                    .on_click(cx.listener(|this, _, _window, cx| {
                                        this.dock_visible = !this.dock_visible;
                                        cx.notify();
                                    })),
                            )
                            .child(
                                Button::new("v1-settings")
                                    .ghost()
                                    .xsmall()
                                    .icon(IconName::Settings)
                                    .tooltip("设置（Ctrl+Shift+O）")
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.open_settings(window, cx);
                                    })),
                            )
                            .child(
                                SidebarToggleButton::new()
                                    .collapsed(self.sidebar_collapsed)
                                    .on_click(cx.listener(|this, _, _window, cx| {
                                        this.sidebar_collapsed = !this.sidebar_collapsed;
                                        cx.notify();
                                    })),
                            ),
                    ),
            )
    }

    fn main_area(&self, _window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let Some(space) = self.current_space() else {
            return div().flex_1().into_any_element();
        };
        let Some(tab) = space.tabs.get(space.active) else {
            let muted = cx.theme().muted_foreground;
            return v_flex()
                .flex_1()
                .min_h_0()
                .items_center()
                .justify_center()
                .gap_3()
                .child(Label::new("这个工作区还没有标签页").text_sm())
                .child(
                    Label::new("按 Ctrl+Shift+T 打开一个新的终端")
                        .text_xs()
                        .text_color(muted),
                )
                .into_any_element();
        };
        match &tab.kind {
            TabKind::Terminal(pane) => div()
                .flex_1()
                .min_h_0()
                .child(pane.clone())
                .into_any_element(),
            TabKind::Editor(editor) => div()
                .flex_1()
                .min_h_0()
                .child(editor.clone())
                .into_any_element(),
        }
    }

    fn terminal_status(&self, cx: &Context<Self>) -> impl IntoElement {
        let muted = cx.theme().muted_foreground;
        let bg = cx.theme().tab_bar;
        let border = cx.theme().border;
        let status = self.active_status_text(cx);
        let has_status = status.is_some();
        let cwd = self
            .current_space()
            .and_then(|space| space.active_terminal())
            .map(|pane| pane.read(cx).cwd().display().to_string())
            .unwrap_or_default();

        h_flex()
            .h(px(26.0))
            .flex_shrink_0()
            .px_3()
            .gap_2()
            .items_center()
            .bg(bg)
            .border_t_1()
            .border_color(border)
            .children(status.map(|(label, color)| {
                h_flex()
                    .gap_2()
                    .items_center()
                    .child(div().size(px(6.0)).rounded_full().bg(color))
                    .child(Label::new(label).text_xs())
            }))
            .children((!has_status).then(|| Label::new("本地终端").text_xs().text_color(muted)))
            .child(Label::new(cwd).text_xs().text_color(muted))
            .child(div().flex_1())
            .child(
                Label::new("CobDeck 1.0 · 第一版")
                    .text_xs()
                    .text_color(muted),
            )
    }

    fn dock(&mut self, cx: &mut Context<Self>) -> impl IntoElement {
        let bg = cx.theme().sidebar;
        let border = cx.theme().border;
        v_flex()
            .w(px(330.0))
            .h_full()
            .flex_shrink_0()
            .bg(bg)
            .border_l_1()
            .border_color(border)
            .child(self.dock_tabs(cx))
            .child(match self.dock {
                DockTab::Files => self.files_panel(cx).into_any_element(),
                DockTab::Search => self.search_panel(cx).into_any_element(),
                DockTab::Git => self.git_panel(cx).into_any_element(),
            })
    }

    fn dock_tabs(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let border = cx.theme().border;
        h_flex()
            .h(px(38.0))
            .flex_shrink_0()
            .items_center()
            .gap_0p5()
            .px_2()
            .border_b_1()
            .border_color(border)
            .children(
                [
                    (DockTab::Files, "FILES"),
                    (DockTab::Search, "SEARCH"),
                    (DockTab::Git, "GIT"),
                ]
                .into_iter()
                .map(|(tab, label)| {
                    Button::new(SharedString::from(format!("v1-dock-{label}")))
                        .ghost()
                        .xsmall()
                        .label(label)
                        .when(self.dock == tab, |this| this.secondary())
                        .on_click(cx.listener(move |this, _, _window, cx| {
                            this.dock = tab;
                            if tab == DockTab::Git {
                                this.refresh_git(cx);
                            }
                            cx.notify();
                        }))
                }),
            )
            .child(div().flex_1())
            .child(
                Button::new("v1-dock-refresh")
                    .ghost()
                    .xsmall()
                    .icon(IconName::RefreshCw)
                    .on_click(cx.listener(|this, _, _window, cx| match this.dock {
                        DockTab::Files => this.reload_files(cx),
                        DockTab::Git => this.refresh_git(cx),
                        DockTab::Search => this.run_search(cx),
                    })),
            )
    }

    fn files_panel(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let Some(space) = self.current_space() else {
            return div().flex_1().into_any_element();
        };
        let ws_id = self.active_ws.clone();
        let weak = cx.entity().downgrade();
        let dirs = space.files.dirs.clone();
        let tree = space.files.tree.clone();
        div()
            .flex_1()
            .min_h_0()
            .py_2()
            .child(Tree::new(
                &tree,
                move |_ix, entry: &TreeEntry, selected, _window, cx| {
                    let path = entry.item().id.to_string();
                    let is_dir = dirs.contains(&path);
                    let icon = if is_dir {
                        if entry.is_expanded() {
                            IconName::FolderOpen
                        } else {
                            IconName::Folder
                        }
                    } else if has_code_extension(&entry.item().label) {
                        IconName::FileCode
                    } else {
                        IconName::FileText
                    };
                    let color = if is_dir {
                        cx.theme().primary
                    } else {
                        cx.theme().muted_foreground
                    };
                    let weak = weak.clone();
                    let ws_id = ws_id.clone();
                    let path_for_click = path.clone();
                    ListItem::new(entry.item().id.clone())
                        .selected(selected)
                        .h(px(26.0))
                        .pl(px(10.0 + entry.depth() as f32 * 14.0))
                        .child(
                            h_flex()
                                .w_full()
                                .gap_2()
                                .items_center()
                                .child(Icon::new(icon).xsmall().text_color(color))
                                .child(Label::new(entry.item().label.clone()).text_xs()),
                        )
                        .on_click(move |_, window, cx| {
                            let ws_id = ws_id.clone();
                            let path = path_for_click.clone();
                            let _ = weak.update(cx, |this, cx| {
                                this.activate_path(&ws_id, &path, is_dir, window, cx);
                            });
                        })
                },
            ))
            .into_any_element()
    }

    fn search_panel(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let muted = cx.theme().muted_foreground;
        let theme = cx.theme();
        let accent = theme.accent;
        let hits = self
            .current_space()
            .map(|space| space.search_hits.clone())
            .unwrap_or_default();
        let ws_id = self.active_ws.clone();
        let weak = cx.entity().downgrade();

        v_flex()
            .flex_1()
            .min_h_0()
            .p_3()
            .gap_3()
            .child(
                v_flex().gap_2().child(Input::new(&self.search)).child(
                    Label::new(format!("{} 个匹配（按文件名）", hits.len()))
                        .text_xs()
                        .text_color(muted),
                ),
            )
            .child(
                v_flex()
                    .id("v1-search-hits")
                    .flex_1()
                    .min_h_0()
                    .gap_1()
                    .overflow_y_scroll()
                    .children(hits.into_iter().enumerate().map(|(ix, hit)| {
                        let weak = weak.clone();
                        let ws_id = ws_id.clone();
                        let path = hit.path.clone();
                        let name = hit.name.clone();
                        let folder = hit.path.rsplit_once('/').map(|(f, _)| f.to_string());
                        v_flex()
                            .id(("v1-hit", ix))
                            .px_2()
                            .py_1()
                            .gap_0p5()
                            .rounded_md()
                            .hover(move |this| this.bg(accent))
                            .cursor_pointer()
                            .child(
                                Label::new(folder.unwrap_or_default())
                                    .text_xs()
                                    .text_color(muted),
                            )
                            .child(
                                h_flex()
                                    .gap_1()
                                    .items_center()
                                    .child(Icon::new(IconName::FileCode).xsmall())
                                    .child(Label::new(name).text_sm()),
                            )
                            .on_click(move |_, window, cx| {
                                let ws_id = ws_id.clone();
                                let path = path.clone();
                                let _ = weak.update(cx, |this, cx| {
                                    this.open_file(&ws_id, &path, window, cx);
                                });
                            })
                    })),
            )
            .into_any_element()
    }

    fn git_panel(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let muted = cx.theme().muted_foreground;
        let border = cx.theme().border;
        let success = cx.theme().success;
        let danger = cx.theme().danger;
        let warning = cx.theme().warning;
        let accent = cx.theme().accent;
        let Some(space) = self.current_space() else {
            return div().flex_1().into_any_element();
        };
        let git = &space.git;
        let ws_id = self.active_ws.clone();
        let weak = cx.entity().downgrade();
        let branch = git.branch.clone();
        let ahead = git.ahead;
        let behind = git.behind;

        let rows = git.files.iter().enumerate().map(|(ix, file)| {
            let color = match file.code {
                'A' | '?' => success,
                'D' => danger,
                _ => warning,
            };
            let weak = weak.clone();
            let ws_id = ws_id.clone();
            let path = file.path.clone();
            ListItem::new(("v1-git-row", ix))
                .h(px(30.0))
                .px_3()
                .child(
                    h_flex()
                        .w_full()
                        .gap_2()
                        .items_center()
                        .child(
                            Label::new(file.code.to_string())
                                .text_xs()
                                .text_color(color),
                        )
                        .child(Icon::new(IconName::FileText).xsmall().text_color(muted))
                        .child(Label::new(file.name.clone()).text_xs())
                        .child(div().flex_1())
                        .child(Label::new(file.folder.clone()).text_xs().text_color(muted)),
                )
                .on_click(move |_, window, cx| {
                    let ws_id = ws_id.clone();
                    let path = path.clone();
                    let _ = weak.update(cx, |this, cx| {
                        this.open_file(&ws_id, &path, window, cx);
                    });
                })
        });

        v_flex()
            .flex_1()
            .min_h_0()
            .child(
                h_flex()
                    .px_3()
                    .py_2()
                    .gap_2()
                    .items_center()
                    .child(Icon::new(IconName::GitBranch).xsmall().text_color(muted))
                    .child(Label::new(branch).text_xs().font_semibold())
                    .children((ahead > 0).then(|| {
                        Label::new(format!("↑{ahead}"))
                            .text_xs()
                            .text_color(success)
                    }))
                    .children((behind > 0).then(|| {
                        Label::new(format!("↓{behind}"))
                            .text_xs()
                            .text_color(warning)
                    }))
                    .child(div().flex_1())
                    .child(
                        Label::new(format!("更改 ({})", git.files.len()))
                            .text_xs()
                            .text_color(muted),
                    ),
            )
            .children(git.error.as_ref().map(|error| {
                div()
                    .px_3()
                    .py_2()
                    .text_xs()
                    .text_color(danger)
                    .child(error.clone())
            }))
            .children((!git.repo).then(|| {
                div()
                    .px_3()
                    .py_2()
                    .text_xs()
                    .text_color(muted)
                    .child("当前工作区不是 Git 仓库")
            }))
            .child(
                div()
                    .id("v1-git-rows")
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .children(rows.collect::<Vec<_>>()),
            )
            .child(
                h_flex()
                    .px_3()
                    .py_2()
                    .gap_2()
                    .border_t_1()
                    .border_color(border)
                    .child(
                        Button::new("v1-stage-all")
                            .primary()
                            .small()
                            .icon(IconName::GitBranch)
                            .label("暂存全部")
                            .disabled(git.files.is_empty())
                            .on_click(cx.listener(|this, _, _window, cx| this.stage_all(cx))),
                    )
                    .child(div().flex_1())
                    .child(
                        Button::new("v1-git-refresh")
                            .ghost()
                            .small()
                            .icon(IconName::RefreshCw)
                            .on_click(cx.listener(|this, _, _window, cx| this.refresh_git(cx))),
                    ),
            )
            .child(div().h(px(1.0)).bg(accent).opacity(0.0))
            .into_any_element()
    }

    fn status_bar(&self, cx: &Context<Self>) -> impl IntoElement {
        let muted = cx.theme().muted_foreground;
        let branch = self
            .current_space()
            .map(|space| space.git.branch.clone())
            .unwrap_or_else(|| "—".into());
        let workspace = self
            .workspaces
            .get(&self.active_ws)
            .map(|workspace| workspace.name.clone())
            .unwrap_or_default();
        let terminal_count = self
            .current_space()
            .map(|space| space.tabs.len())
            .unwrap_or(0);

        StatusBar::new()
            .left(
                h_flex()
                    .gap_3()
                    .items_center()
                    .child(
                        h_flex()
                            .gap_1()
                            .items_center()
                            .child(Icon::new(IconName::GitBranch))
                            .child(Label::new(branch).text_xs()),
                    )
                    .child(Label::new(workspace).text_xs())
                    .child(
                        Label::new(format!("{terminal_count} 个标签"))
                            .text_xs()
                            .text_color(muted),
                    ),
            )
            .right(
                h_flex()
                    .gap_3()
                    .items_center()
                    .child(Label::new("UTF-8").text_xs().text_color(muted))
                    .child(Label::new("gpui-kit 0.11").text_xs().text_color(muted))
                    .child(Label::new("v1.0.0").text_xs().text_color(muted)),
            )
    }

    fn overlay_layer(
        &self,
        overlay: Overlay,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let card = match overlay {
            Overlay::Settings => self.settings_card(cx).into_any_element(),
            Overlay::Palette => self.palette_card(window, cx).into_any_element(),
            Overlay::AddWorkspace => self.add_workspace_card(cx).into_any_element(),
        };
        div()
            .absolute()
            .inset_0()
            .child(
                div()
                    .id("v1-overlay-backdrop")
                    .absolute()
                    .inset_0()
                    .bg(gpui_kit::rgba(0x00000073))
                    .occlude()
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|this, _, window, cx| this.close_overlays(window, cx)),
                    ),
            )
            .child(
                v_flex()
                    .absolute()
                    .inset_0()
                    .items_center()
                    .justify_center()
                    .child(card),
            )
    }

    fn settings_card(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let bg = cx.theme().background;
        let border = cx.theme().border;
        v_flex()
            .id("v1-settings-card")
            .occlude()
            .w(px(900.0))
            .h(px(600.0))
            .bg(bg)
            .border_1()
            .border_color(border)
            .rounded_lg()
            .p_4()
            .gap_3()
            .child(
                h_flex()
                    .items_center()
                    .gap_2()
                    .child(Label::new("设置").text_lg().font_semibold())
                    .child(div().flex_1())
                    .child(
                        Button::new("v1-settings-close")
                            .ghost()
                            .xsmall()
                            .icon(IconName::Close)
                            .on_click(
                                cx.listener(|this, _, window, cx| this.close_overlays(window, cx)),
                            ),
                    ),
            )
            .child(div().flex_1().min_h_0().child(settings_view()))
    }

    /// The gpui-kit command palette: `CommandState` owns the query field,
    /// filtering, selection and Enter/Esc/arrow keys; this only supplies the
    /// command list and runs the confirmed row.
    fn palette_card(&self, _window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let bg = cx.theme().background;
        let border = cx.theme().border;
        let Some(state) = self.palette.as_ref() else {
            return div().into_any_element();
        };
        let weak = cx.entity().downgrade();
        let cancel = weak.clone();
        let items: Vec<CommandItem> = COMMANDS
            .iter()
            .map(|cmd| {
                let (label, _hint) = command_text(*cmd);
                CommandItem::new()
                    .label(label)
                    .icon(Icon::new(command_icon(*cmd)))
            })
            .collect();

        v_flex()
            .id("v1-palette-card")
            .occlude()
            .w(px(560.0))
            .bg(bg)
            .border_1()
            .border_color(border)
            .rounded_lg()
            .overflow_hidden()
            .child(
                Command::new(state)
                    .bordered(false)
                    .max_h(px(420.0))
                    .placeholder("输入命令…")
                    .items(items)
                    .on_confirm(move |path, window, cx| {
                        if let Some(cmd) = COMMANDS.get(path.row).copied() {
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
                                    if this.palette.is_some() {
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
        let bg = cx.theme().background;
        let border = cx.theme().border;
        let muted = cx.theme().muted_foreground;
        let Some(input) = self.add_ws_input.clone() else {
            return div().into_any_element();
        };
        v_flex()
            .id("v1-add-workspace-card")
            .occlude()
            .w(px(560.0))
            .bg(bg)
            .border_1()
            .border_color(border)
            .rounded_lg()
            .p_4()
            .gap_3()
            .child(
                h_flex()
                    .items_center()
                    .gap_2()
                    .child(Label::new("添加工作区").text_lg().font_semibold())
                    .child(div().flex_1())
                    .child(
                        Button::new("v1-add-ws-close")
                            .ghost()
                            .xsmall()
                            .icon(IconName::Close)
                            .on_click(
                                cx.listener(|this, _, window, cx| this.close_overlays(window, cx)),
                            ),
                    ),
            )
            .child(Input::new(&input))
            .child(
                Label::new("输入一个存在的本地目录；Enter 添加并打开")
                    .text_xs()
                    .text_color(muted),
            )
            .child(
                h_flex().justify_end().child(
                    Button::new("v1-add-ws-confirm")
                        .primary()
                        .small()
                        .label("添加")
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.add_workspace_from_input(window, cx);
                        })),
                ),
            )
            .into_any_element()
    }
}

fn has_code_extension(name: &SharedString) -> bool {
    const EXTENSIONS: &[&str] = &[
        "rs", "toml", "json", "md", "ts", "tsx", "js", "jsx", "py", "go", "c", "h", "cpp", "hpp",
        "java", "kt", "swift", "sh", "ps1", "css", "html", "yml", "yaml", "sql",
    ];
    name.rsplit_once('.')
        .is_some_and(|(_, extension)| EXTENSIONS.contains(&extension.to_lowercase().as_str()))
}

fn settings_view() -> Settings {
    Settings::new("v1-settings").page(
        SettingPage::new("外观")
            .icon(IconName::Settings)
            .description("主题与字号；修改立即保存")
            .default_open(true)
            .group(
                SettingGroup::new().title("主题").items([
                    SettingItem::new(
                        "配色模式",
                        SettingField::dropdown(
                            vec![
                                (SharedString::from("深色"), SharedString::from("深色")),
                                (SharedString::from("浅色"), SharedString::from("浅色")),
                            ],
                            |cx| cx.global::<Prefs>().theme.clone(),
                            |name, cx| {
                                prefs::update(cx, |prefs| prefs.theme = name);
                            },
                        ),
                    ),
                    SettingItem::new(
                        "终端字号",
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
                    .description("只影响终端网格"),
                    SettingItem::new(
                        "界面字号",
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
                    .description("16 为设计基准，界面按 rem 缩放"),
                ]),
            ),
    )
}
