//! gpui-kit DockArea panels backed by snapshots of the active workspace.
//!
//! A panel never updates `DeckApp` while rendering. It reads its own snapshot
//! and reaches the shell through a weak handle only from input handlers, which
//! keeps DockArea's child rendering outside the root entity's active update.

use std::collections::{HashMap, HashSet};
use std::rc::Rc;
use std::sync::Arc;

use cob_fs::FindHit;
use gpui_kit::component::{
    ActiveTheme as _, Disableable as _, Icon, IndexPath, Sizable as _, StyledExt as _,
    button::{Button, ButtonVariants as _, DropdownButton},
    dock::{BasePanel, Panel, PanelEvent},
    empty::{Empty, EmptyDescription, EmptyHeader, EmptyTitle},
    h_flex,
    input::{Input, InputState},
    label::Label,
    list::{List, ListDelegate, ListItem, ListState},
    menu::{ContextMenuExt as _, DropdownMenu as _, PopupMenu, PopupMenuItem},
    scroll::ScrollableElement as _,
    v_flex,
};
use gpui_kit::prelude::*;
use gpui_kit::{
    AnyElement, App, ClipboardItem, Context, Entity, EventEmitter, FocusHandle, Focusable,
    MouseButton, Render, SharedString, UniformListScrollHandle, WeakEntity, Window, div, px,
    uniform_list,
};

use crate::app::{
    CopySelectedFile, CutSelectedFile, DeckApp, DeleteSelectedFile, FileTreeRow, PasteSelectedFile,
    RefreshGit, ToolKind,
};
use crate::file_ops::{FileClipboard, FileDrag, FileDragGhost, clipboard_path, parent_of};
use crate::i18n::{tr, tr_args};
use crate::prefs::Prefs;
use crate::app::repository::{Intent, Section};
use crate::backend::RepoCommand;
use cob_server_protocol::{ConflictResolution, GitAction, GitIntegrationAction};
use crate::search_model::{ContentFileRow, SearchMode, SearchQueryOptions, SearchToggle};

const GIT_GRAPH_HEIGHT: f32 = 180.0;

#[derive(Clone)]
pub(crate) struct FilesToolData {
    pub ws_id: String,
    pub root: String,
    pub root_label: SharedString,
    pub rows: Arc<Vec<FileTreeRow>>,
    /// Visible non-root paths in tree order, for batch operations and drags.
    pub selected_paths: Arc<Vec<String>>,
    /// Left/right selected files when exactly two file rows are selected.
    pub comparison_paths: Option<(String, String)>,
    pub scroll_handle: UniformListScrollHandle,
    pub focus_handle: FocusHandle,
    /// The window's file clipboard, so Paste is disabled when it holds a path
    /// from another backend.
    pub clipboard: Option<FileClipboard>,
    /// This workspace's backend is remote; drags and clipboard entries from the
    /// other backend are refused by the shell.
    pub remote: bool,
    /// The same Git snapshot as the GIT panel, reduced to the one-letter
    /// decoration the file tree paints.
    pub git: FilesGitData,
    /// Whether dotfiles and dot-directories are listed.
    pub show_hidden: bool,
}

#[derive(Clone, Debug, Default)]
pub(crate) struct FilesGitData {
    pub repository: bool,
    pub files: Vec<FilesGitFile>,
    pub ignored: Vec<String>,
}

#[derive(Clone, Debug)]
pub(crate) struct FilesGitFile {
    pub path: String,
    pub label: char,
}

#[derive(Default)]
struct FilesGitIndex {
    file_labels: HashMap<String, char>,
    directory_labels: HashMap<String, char>,
    ignored_exact: HashSet<String>,
    ignored_directories: Vec<String>,
}

impl FilesGitIndex {
    fn new(data: &FilesGitData) -> Self {
        let mut index = Self::default();
        if !data.repository {
            return index;
        }
        for file in &data.files {
            index.add_file_marker(file.path.clone(), file.label);
            let mut parent = file.path.as_str();
            while let Some((directory, _)) = parent.rsplit_once('/') {
                index.add_directory_marker(directory.to_string(), file.label);
                parent = directory;
            }
            index.add_directory_marker(String::new(), file.label);
        }
        for path in &data.ignored {
            if let Some(directory) = path.strip_suffix('/') {
                if !directory.is_empty() {
                    index.ignored_directories.push(directory.to_string());
                }
            } else if !path.is_empty() {
                index.ignored_exact.insert(path.clone());
            }
        }
        index
    }

    fn add_file_marker(&mut self, path: String, label: char) {
        Self::add_marker(&mut self.file_labels, path, label);
    }

    fn add_directory_marker(&mut self, path: String, label: char) {
        Self::add_marker(&mut self.directory_labels, path, label);
    }

    fn add_marker(markers: &mut HashMap<String, char>, path: String, label: char) {
        markers
            .entry(path)
            .and_modify(|current| {
                if git_label_rank(label) < git_label_rank(*current) {
                    *current = label;
                }
            })
            .or_insert(label);
    }

    fn marker(&self, path: &str, is_dir: bool) -> Option<char> {
        if is_dir {
            self.directory_labels.get(path).copied()
        } else {
            self.file_labels.get(path).copied()
        }
    }

    fn is_ignored(&self, path: &str) -> bool {
        !path.is_empty()
            && (self.ignored_exact.contains(path)
                || self.ignored_directories.iter().any(|directory| {
                    path == directory
                        || path
                            .strip_prefix(directory)
                            .is_some_and(|rest| rest.starts_with('/'))
                }))
    }
}

fn git_label_rank(label: char) -> u8 {
    match label {
        '!' => 0,
        'D' => 1,
        'M' => 2,
        'T' => 3,
        'R' => 4,
        'C' => 5,
        'A' => 6,
        'U' | '?' => 7,
        'I' => 8,
        _ => 9,
    }
}

#[derive(Clone)]
pub(crate) struct SearchToolData {
    pub ws_id: String,
    pub input: Entity<InputState>,
    /// The query these rows belong to. The panel resets per-file folding when
    /// a new query or mode replaces the previous result set.
    pub query: String,
    pub mode: SearchMode,
    pub options: SearchQueryOptions,
    pub status: SharedString,
    pub searching: bool,
    pub error: Option<SharedString>,
    /// File-name matches, painted when `mode == Names`.
    pub hits: Vec<FindHit>,
    /// Grouped content matches, painted when `mode == Content`.
    pub files: Vec<ContentFileRow>,
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct GitToolFile {
    pub path: String,
    pub code: char,
    pub orig_path: Option<String>,
    /// The row belongs to the staged section; clicking opens the HEAD → index
    /// diff instead of the index → working-tree one.
    pub staged: bool,
}

/// How the GIT panel paints one section: nested directories or one flat row
/// per changed file.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum GitViewMode {
    #[default]
    Tree,
    List,
}

/// One visible row of the GIT panel's per-section file list.
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum GitTreeRow {
    Directory {
        path: String,
        name: String,
        depth: usize,
        collapsed: bool,
        /// Highest-priority status code among the files below this directory.
        code: char,
        /// Every file below the directory is deleted, so the directory name is
        /// struck through like its files.
        all_deleted: bool,
    },
    File {
        name: String,
        depth: usize,
        file: GitToolFile,
    },
}

struct GitTreeDir {
    path: String,
    dirs: std::collections::BTreeMap<String, GitTreeDir>,
    files: Vec<GitToolFile>,
}

impl GitTreeDir {
    fn new(path: String) -> Self {
        Self {
            path,
            dirs: std::collections::BTreeMap::new(),
            files: Vec::new(),
        }
    }
}

struct GitTreeSummary {
    code: Option<char>,
    all_deleted: bool,
}

impl GitTreeSummary {
    fn visit(&mut self, dir: &GitTreeDir) {
        for child in dir.dirs.values() {
            self.visit(child);
        }
        for file in &dir.files {
            if file.code != 'D' {
                self.all_deleted = false;
            }
            self.code = Some(match self.code {
                Some(current) if git_label_rank(current) <= git_label_rank(file.code) => current,
                _ => file.code,
            });
        }
    }
}

/// Flatten one section's changed files into visible tree rows. Directories sort
/// before files at each level; a collapsed directory keeps its own row and
/// hides its descendants.
fn build_git_tree(
    files: &[&GitToolFile],
    staged: bool,
    collapsed: &HashSet<(bool, String)>,
) -> Vec<GitTreeRow> {
    let mut root = GitTreeDir::new(String::new());
    for file in files {
        let parts: Vec<&str> = file
            .path
            .split('/')
            .filter(|part| !part.is_empty())
            .collect();
        let Some((_, dir_parts)) = parts.split_last() else {
            continue;
        };
        let mut node = &mut root;
        let mut prefix = String::new();
        for part in dir_parts {
            if !prefix.is_empty() {
                prefix.push('/');
            }
            prefix.push_str(part);
            let child_prefix = prefix.clone();
            node = node
                .dirs
                .entry((*part).to_string())
                .or_insert_with(|| GitTreeDir::new(child_prefix));
        }
        node.files.push((*file).clone());
    }
    sort_git_tree(&mut root);
    let mut rows = Vec::new();
    flatten_git_tree(&root, 0, staged, collapsed, &mut rows);
    rows
}

fn build_git_rows(
    files: &[&GitToolFile],
    staged: bool,
    collapsed: &HashSet<(bool, String)>,
    mode: GitViewMode,
) -> Vec<GitTreeRow> {
    match mode {
        GitViewMode::Tree => build_git_tree(files, staged, collapsed),
        GitViewMode::List => files
            .iter()
            .map(|file| GitTreeRow::File {
                name: file.path.clone(),
                depth: 0,
                file: (*file).clone(),
            })
            .collect(),
    }
}

fn sort_git_tree(dir: &mut GitTreeDir) {
    dir.files.sort_by(|a, b| {
        let a_name = a.path.rsplit('/').next().unwrap_or(&a.path);
        let b_name = b.path.rsplit('/').next().unwrap_or(&b.path);
        a_name
            .to_lowercase()
            .cmp(&b_name.to_lowercase())
            .then_with(|| a_name.cmp(b_name))
            .then_with(|| a.path.cmp(&b.path))
    });
    for child in dir.dirs.values_mut() {
        sort_git_tree(child);
    }
}

fn flatten_git_tree(
    dir: &GitTreeDir,
    depth: usize,
    staged: bool,
    collapsed: &HashSet<(bool, String)>,
    rows: &mut Vec<GitTreeRow>,
) {
    for (name, child) in &dir.dirs {
        let is_collapsed = collapsed.contains(&(staged, child.path.clone()));
        let mut summary = GitTreeSummary {
            code: None,
            all_deleted: !child.dirs.is_empty() || !child.files.is_empty(),
        };
        summary.visit(child);
        rows.push(GitTreeRow::Directory {
            path: child.path.clone(),
            name: name.clone(),
            depth,
            collapsed: is_collapsed,
            code: summary.code.unwrap_or('M'),
            all_deleted: summary.all_deleted,
        });
        if !is_collapsed {
            flatten_git_tree(child, depth + 1, staged, collapsed, rows);
        }
    }
    for file in &dir.files {
        let name = file
            .path
            .rsplit('/')
            .next()
            .unwrap_or(file.path.as_str())
            .to_string();
        rows.push(GitTreeRow::File {
            name,
            depth,
            file: file.clone(),
        });
    }
}

fn git_code_color(
    code: char,
    success: gpui_kit::Hsla,
    danger: gpui_kit::Hsla,
    warning: gpui_kit::Hsla,
) -> gpui_kit::Hsla {
    match code {
        'A' | 'U' | '?' => success,
        'D' | '!' => danger,
        _ => warning,
    }
}

fn git_action_button(
    id: SharedString,
    icon: gpui_kit::assets::IconName,
    tooltip: String,
    handler: impl Fn(&gpui_kit::ClickEvent, &mut Window, &mut App) + 'static,
) -> Button {
    Button::new(id)
        .ghost()
        .xsmall()
        .icon(Icon::new(icon))
        .tooltip(tooltip)
        .on_click(handler)
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct GitFileSelection {
    path: String,
    staged: bool,
}

#[derive(Clone)]
pub(crate) struct GitToolCommit {
    pub hash: String,
    pub date: String,
    pub subject: String,
}

#[derive(Clone)]
pub(crate) struct GitToolData {
    pub operation: String,
    pub running: Option<SharedString>,
    pub upstream: Option<String>,
    pub ws_id: String,
    pub repo: bool,
    pub branch: SharedString,
    pub ahead: u32,
    pub behind: u32,
    pub commits: Vec<GitToolCommit>,
    pub more_history: bool,
    pub loading_history: bool,
    pub files: Vec<GitToolFile>,
    pub error: Option<SharedString>,
    /// The commit-message input; Enter in it commits.
    pub message: Entity<InputState>,
    pub committing: bool,
    pub message_error: Option<SharedString>,
}

fn reconcile_git_selection(
    files: &[GitToolFile],
    selected: Option<GitFileSelection>,
) -> Option<GitFileSelection> {
    let selected = selected?;
    if files
        .iter()
        .any(|file| file.path == selected.path && file.staged == selected.staged)
    {
        return Some(selected);
    }
    files
        .iter()
        .find(|file| file.path == selected.path)
        .map(|file| GitFileSelection {
            path: file.path.clone(),
            staged: file.staged,
        })
}

#[derive(Default)]
struct GitCommitList {
    commits: Vec<GitToolCommit>,
    selected: Option<IndexPath>,
    owner: Option<WeakEntity<DeckApp>>,
    ws_id: String,
}

impl GitCommitList {
    fn set_commits(&mut self, commits: Vec<GitToolCommit>) {
        self.commits = commits;
        self.selected = None;
    }
}

impl ListDelegate for GitCommitList {
    type Item = ListItem;

    fn items_count(&self, _section: usize, _cx: &App) -> usize {
        self.commits.len()
    }

    fn render_item(
        &mut self,
        ix: IndexPath,
        _window: &mut Window,
        cx: &mut Context<ListState<Self>>,
    ) -> Option<Self::Item> {
        let commit = self.commits.get(ix.row)?;
        let muted = cx.theme().muted_foreground;
        Some(
            ListItem::new(ix)
                .h(px(30.0))
                .px_3()
                .cursor_pointer()
                .child(
                    h_flex()
                        .w_full()
                        .min_w_0()
                        .gap_2()
                        .items_center()
                        .child(
                            Label::new(commit.hash.clone())
                                .id(("v1-git-commit-hash", ix.row))
                                .text_xs()
                                .font_semibold()
                                .text_color(cx.theme().foreground),
                        )
                        .child(
                            Label::new(commit.subject.clone())
                                .id(("v1-git-commit-subject", ix.row))
                                .flex_1()
                                .min_w_0()
                                .text_xs()
                                .overflow_hidden()
                                .whitespace_nowrap()
                                .text_ellipsis(),
                        )
                        .child(
                            Label::new(commit.date.clone())
                                .id(("v1-git-commit-date", ix.row))
                                .flex_shrink_0()
                                .text_xs()
                                .text_color(muted),
                        ),
                )
                .selected(self.selected == Some(ix)),
        )
    }

    fn set_selected_index(
        &mut self,
        ix: Option<IndexPath>,
        _window: &mut Window,
        cx: &mut Context<ListState<Self>>,
    ) {
        self.selected = ix;
        cx.notify();
    }

    fn confirm(
        &mut self,
        _secondary: bool,
        window: &mut Window,
        cx: &mut Context<ListState<Self>>,
    ) {
        let Some(ix) = self.selected else {
            return;
        };
        let Some(commit) = self.commits.get(ix.row).cloned() else {
            return;
        };
        let Some(owner) = self.owner.clone() else {
            return;
        };
        let ws_id = self.ws_id.clone();
        window.defer(cx, move |window, cx| {
            let _ = owner.update(cx, |this, cx| {
                this.open_commit(&ws_id, &commit.hash, window, cx);
            });
        });
    }

    fn render_empty(
        &mut self,
        _window: &mut Window,
        _cx: &mut Context<ListState<Self>>,
    ) -> impl IntoElement {
        div()
            .size_full()
            .flex()
            .items_center()
            .justify_center()
            .child(Label::new(tr("没有提交")).id("v1-git-no-commits"))
    }
}

struct FilesMenuTarget {
    /// Backend-relative target: `None` is blank tree area, `Some("")` is the
    /// workspace root row, and `Some("src")` is a child row.
    path: Option<String>,
    /// Actual local or remote path for display and path-copy actions. `None`
    /// is the blank tree area, which falls back to the workspace root.
    display_path: Option<String>,
    is_dir: bool,
    selected_paths: Vec<String>,
    row_selected: bool,
}

impl FilesMenuTarget {
    fn workspace() -> Self {
        Self {
            path: None,
            display_path: None,
            is_dir: true,
            selected_paths: Vec::new(),
            row_selected: false,
        }
    }

    fn row(
        path: &str,
        display_path: &str,
        is_dir: bool,
        selected_paths: &[String],
        row_selected: bool,
    ) -> Self {
        Self {
            path: Some(path.to_string()),
            display_path: Some(display_path.to_string()),
            is_dir,
            selected_paths: selected_paths.to_vec(),
            row_selected,
        }
    }
}

fn file_path_copy_enabled(is_workspace_target: bool, count: usize, relative: bool) -> bool {
    if relative {
        !is_workspace_target && count == 1
    } else {
        is_workspace_target || count == 1
    }
}

fn copied_file_path(
    workspace_root: &str,
    remote: bool,
    target: &FilesMenuTarget,
    relative: bool,
) -> String {
    if relative {
        clipboard_path(
            workspace_root,
            remote,
            target.path.as_deref().unwrap_or(""),
            true,
        )
    } else {
        target
            .display_path
            .clone()
            .unwrap_or_else(|| workspace_root.to_string())
    }
}

/// Compare Selected follows the current selection. Right-clicking a row
/// outside that selection first selects only that row, so it must not expose
/// the previous two-file comparison.
fn comparison_paths_for_target(
    target: &FilesMenuTarget,
    selected: Option<&(String, String)>,
) -> Option<(String, String)> {
    if target.path.as_deref().is_some_and(|path| !path.is_empty()) && !target.row_selected {
        return None;
    }
    selected.cloned()
}

struct FilesMenuContext {
    weak: WeakEntity<DeckApp>,
    ws_id: String,
    workspace_root: String,
    remote: bool,
    clipboard: Option<FileClipboard>,
    show_hidden: bool,
    comparison_paths: Option<(String, String)>,
}

impl FilesMenuContext {
    fn can_paste(&self) -> bool {
        self.clipboard.as_ref().is_some_and(|clipboard| {
            clipboard.remote == self.remote
                && clipboard.ws == self.ws_id
                && !clipboard.paths.is_empty()
        })
    }

    fn new_entry_items(&self, mut menu: PopupMenu, target_dir: &str) -> PopupMenu {
        for (label, is_new_dir, icon) in [
            (tr("新建文件"), false, gpui_kit::assets::IconName::FilePlus),
            (tr("新建目录"), true, gpui_kit::assets::IconName::FolderPlus),
        ] {
            let weak = self.weak.clone();
            let ws = self.ws_id.clone();
            let dir = target_dir.to_string();
            menu = menu.item(PopupMenuItem::new(label).icon(Icon::new(icon)).on_click(
                move |_, window, cx| {
                    let weak = weak.clone();
                    let ws = ws.clone();
                    let dir = dir.clone();
                    window.defer(cx, move |window, cx| {
                        let _ = weak.update(cx, |this, cx| {
                            this.begin_new_path(&ws, &dir, is_new_dir, window, cx);
                        });
                    });
                },
            ));
        }
        menu
    }

    fn paste_item(&self, menu: PopupMenu, target_dir: &str) -> PopupMenu {
        let weak = self.weak.clone();
        let ws = self.ws_id.clone();
        let dir = target_dir.to_string();
        menu.item(
            PopupMenuItem::new(tr("粘贴"))
                .disabled(!self.can_paste())
                .action(Box::new(PasteSelectedFile))
                .on_click(move |_, window, cx| {
                    let weak = weak.clone();
                    let ws = ws.clone();
                    let dir = dir.clone();
                    window.defer(cx, move |window, cx| {
                        let _ = weak.update(cx, |this, cx| {
                            this.paste_clipboard(&ws, &dir, window, cx);
                        });
                    });
                }),
        )
    }

    fn refresh_item(&self, menu: PopupMenu, dir: Option<&str>) -> PopupMenu {
        let weak = self.weak.clone();
        let ws = self.ws_id.clone();
        let dir = dir.map(str::to_string);
        menu.item(
            PopupMenuItem::new(tr("刷新"))
                .icon(Icon::new(gpui_kit::assets::IconName::RefreshCw))
                .on_click(move |_, window, cx| {
                    let weak = weak.clone();
                    let ws = ws.clone();
                    let dir = dir.clone();
                    window.defer(cx, move |window, cx| {
                        let _ = weak.update(cx, |this, cx| {
                            if let Some(dir) = &dir {
                                this.reload_dir(&ws, dir, window, cx);
                            } else {
                                this.reload_files(window, cx);
                            }
                        });
                    });
                }),
        )
    }

    fn hidden_files_item(&self, menu: PopupMenu) -> PopupMenu {
        let weak = self.weak.clone();
        let ws = self.ws_id.clone();
        let label = if self.show_hidden {
            format!("✓ {}", tr("显示隐藏文件"))
        } else {
            tr("显示隐藏文件")
        };
        menu.item(PopupMenuItem::new(label).on_click(move |_, window, cx| {
            let weak = weak.clone();
            let ws = ws.clone();
            window.defer(cx, move |window, cx| {
                let _ = weak.update(cx, |this, cx| {
                    this.toggle_hidden_files(&ws, window, cx);
                });
            });
        }))
    }

    /// The one FILES context menu. Blank area, workspace root and file rows
    /// all render the same items; only target availability changes.
    fn menu(&self, menu: PopupMenu, target: FilesMenuTarget) -> PopupMenu {
        let clicked_path = target.path.as_deref();
        let is_workspace_target = clicked_path.is_none_or(str::is_empty);
        let targets: Vec<String> = match clicked_path {
            Some(path)
                if !path.is_empty() && target.row_selected && !target.selected_paths.is_empty() =>
            {
                target.selected_paths.clone()
            }
            Some(path) if !path.is_empty() => vec![path.to_string()],
            _ => Vec::new(),
        };
        let count = targets.len();
        let suffix = if count > 1 {
            format!(" ({count})")
        } else {
            String::new()
        };
        let target_dir = match clicked_path {
            Some(path) if !path.is_empty() && target.is_dir => path.to_string(),
            Some(path) if !path.is_empty() => parent_of(path).to_string(),
            _ => String::new(),
        };
        let has_targets = count > 0;
        let can_rename = !is_workspace_target && count == 1;
        let can_open_location = !self.remote && (is_workspace_target || count == 1);
        let can_delete = has_targets;
        let comparison_paths = comparison_paths_for_target(&target, self.comparison_paths.as_ref());

        let mut menu = self.new_entry_items(menu, &target_dir);
        menu = menu.item(PopupMenuItem::separator());

        for cut in [false, true] {
            let weak = self.weak.clone();
            let ws = self.ws_id.clone();
            let paths = targets.clone();
            let verb = if cut { tr("剪切") } else { tr("复制") };
            menu = menu.item(
                PopupMenuItem::new(format!("{verb}{suffix}"))
                    .disabled(!has_targets)
                    .action(if cut {
                        Box::new(CutSelectedFile)
                    } else {
                        Box::new(CopySelectedFile)
                    })
                    .on_click(move |_, window, cx| {
                        let weak = weak.clone();
                        let ws = ws.clone();
                        let paths = paths.clone();
                        window.defer(cx, move |_window, cx| {
                            let _ = weak.update(cx, |this, cx| {
                                this.set_file_clipboard(&ws, paths, cut, cx);
                            });
                        });
                    }),
            );
        }

        menu = self.paste_item(menu, &target_dir);
        {
            let weak = self.weak.clone();
            let ws = self.ws_id.clone();
            let paths = comparison_paths.clone();
            menu = menu.item(
                PopupMenuItem::new(tr("对比选中"))
                    .icon(Icon::new(gpui_kit::assets::IconName::GitCompareArrows))
                    .disabled(paths.is_none())
                    .on_click(move |_, window, cx| {
                        let Some((left, right)) = paths.clone() else {
                            return;
                        };
                        let weak = weak.clone();
                        let ws = ws.clone();
                        window.defer(cx, move |window, cx| {
                            let _ = weak.update(cx, |this, cx| {
                                this.open_file_comparison(&ws, &left, &right, window, cx);
                            });
                        });
                    }),
            );
        }
        menu = menu.item(PopupMenuItem::separator());

        {
            let weak = self.weak.clone();
            let ws = self.ws_id.clone();
            let path = targets.first().cloned().unwrap_or_default();
            menu = menu.item(
                PopupMenuItem::new(tr("重命名…"))
                    .icon(Icon::new(gpui_kit::assets::IconName::Pencil))
                    .disabled(!can_rename)
                    .on_click(move |_, window, cx| {
                        let weak = weak.clone();
                        let ws = ws.clone();
                        let path = path.clone();
                        window.defer(cx, move |window, cx| {
                            let _ = weak.update(cx, |this, cx| {
                                this.begin_rename_path(&ws, &path, window, cx);
                            });
                        });
                    }),
            );
        }

        // Path copying is only for the workspace root or one selected row;
        // batch path copying is intentionally not offered.
        for (label, relative) in [(tr("复制路径"), false), (tr("复制相对路径"), true)] {
            let root = self.workspace_root.clone();
            let remote = self.remote;
            let enabled = file_path_copy_enabled(is_workspace_target, count, relative);
            let text = if enabled {
                copied_file_path(&root, remote, &target, relative)
            } else {
                String::new()
            };
            menu = menu.item(
                PopupMenuItem::new(format!("{label}{suffix}"))
                    .icon(Icon::new(gpui_kit::assets::IconName::Copy))
                    .disabled(!enabled)
                    .on_click(move |_, _window, cx| {
                        cx.write_to_clipboard(ClipboardItem::new_string(text.clone()));
                    }),
            );
        }

        {
            let weak = self.weak.clone();
            let ws = self.ws_id.clone();
            let path = if is_workspace_target {
                String::new()
            } else {
                targets.first().cloned().unwrap_or_default()
            };
            let is_dir = is_workspace_target || target.is_dir;
            menu = menu.item(
                PopupMenuItem::new(tr("打开文件位置"))
                    .icon(Icon::new(gpui_kit::assets::IconName::FolderOpen))
                    .disabled(!can_open_location)
                    .on_click(move |_, window, cx| {
                        let weak = weak.clone();
                        let ws = ws.clone();
                        let path = path.clone();
                        window.defer(cx, move |_window, cx| {
                            let _ = weak.update(cx, |this, cx| {
                                this.open_file_location(&ws, &path, is_dir);
                                cx.notify();
                            });
                        });
                    }),
            );
        }

        {
            let weak = self.weak.clone();
            let ws = self.ws_id.clone();
            let paths = targets.clone();
            let delete_label = format!("{}{suffix}", tr("删除…"));
            menu = menu.item(
                PopupMenuItem::element(move |_, cx| {
                    h_flex()
                        .flex_1()
                        .min_w_0()
                        .items_center()
                        .justify_between()
                        .child(delete_label.clone())
                        .child(
                            Label::new("Del")
                                .text_xs()
                                .text_color(cx.theme().muted_foreground),
                        )
                })
                .icon(Icon::new(gpui_kit::assets::IconName::Trash))
                .disabled(!can_delete)
                .action(Box::new(DeleteSelectedFile))
                .on_click(move |_, window, cx| {
                    let weak = weak.clone();
                    let ws = ws.clone();
                    let paths = paths.clone();
                    window.defer(cx, move |window, cx| {
                        let _ = weak.update(cx, |this, cx| {
                            this.request_delete_paths(&ws, paths, window, cx);
                        });
                    });
                }),
            );
        }

        menu = menu.item(PopupMenuItem::separator());
        let refresh_dir = (!is_workspace_target).then_some(target_dir.as_str());
        menu = self.refresh_item(menu, refresh_dir);
        self.hidden_files_item(menu)
    }
}

fn git_commit_menu(mut menu: PopupMenu, owner: &WeakEntity<DeckApp>, ws: &str) -> PopupMenu {
    use gpui_kit::assets::IconName;
    menu = menu.min_w(px(190.));
    for (index, (label, icon, action)) in [
        (tr("提交"), IconName::Check, Intent::Commit { push: false }),
        (
            tr("提交并推送"),
            IconName::CircleCheck,
            Intent::Commit { push: true },
        ),
        (
            tr("抓取"),
            IconName::RefreshCw,
            Intent::Run(RepoCommand::Action(GitAction::Fetch)),
        ),
        (
            tr("快进拉取"),
            IconName::ArrowDown,
            Intent::Run(RepoCommand::Action(GitAction::Pull)),
        ),
        (
            tr("推送"),
            IconName::ArrowUp,
            Intent::Run(RepoCommand::Push),
        ),
        (
            tr("储藏"),
            IconName::Inbox,
            Intent::Manage(Section::Stashes),
        ),
        (
            tr("工作树"),
            IconName::GitBranch,
            Intent::Manage(Section::Worktrees),
        ),
    ]
    .into_iter()
    .enumerate()
    {
        if matches!(index, 2 | 5) {
            menu = menu.item(PopupMenuItem::separator());
        }
        let owner = owner.clone();
        let ws = ws.to_owned();
        menu = menu.item(PopupMenuItem::new(label).icon(Icon::new(icon)).on_click(
            move |_, window, cx| {
                let (owner, ws, action) = (owner.clone(), ws.clone(), action.clone());
                window.defer(cx, move |window, cx| {
                    let _ = owner.update(cx, |app, cx| app.git_intent(&ws, action, window, cx));
                });
            },
        ));
    }
    menu
}

pub struct ToolPanel {
    owner: WeakEntity<DeckApp>,
    kind: ToolKind,
    focus_handle: FocusHandle,
    files: Option<FilesToolData>,
    search: Option<SearchToolData>,
    git: Option<GitToolData>,
    git_commits: Option<Entity<ListState<GitCommitList>>>,
    git_graph_open: bool,
    git_staged_collapsed: bool,
    git_changes_collapsed: bool,
    /// Collapsed directory rows, keyed by section and directory path.
    git_collapsed_dirs: HashSet<(bool, String)>,
    git_view_mode: GitViewMode,
    git_selected_file: Option<GitFileSelection>,
    search_collapsed_files: HashSet<String>,
    search_context: Option<(String, SearchMode, String)>,
}

impl ToolPanel {
    pub fn new(
        owner: WeakEntity<DeckApp>,
        kind: ToolKind,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let git_commits = matches!(kind, ToolKind::Git).then(|| {
            cx.new(|cx| {
                ListState::new(
                    GitCommitList {
                        owner: Some(owner.clone()),
                        ..GitCommitList::default()
                    },
                    window,
                    cx,
                )
            })
        });
        Self {
            owner,
            kind,
            focus_handle: cx.focus_handle(),
            files: None,
            search: None,
            git: None,
            git_commits,
            git_graph_open: false,
            git_staged_collapsed: false,
            git_changes_collapsed: false,
            git_collapsed_dirs: HashSet::new(),
            git_view_mode: GitViewMode::default(),
            git_selected_file: None,
            search_collapsed_files: HashSet::new(),
            search_context: None,
        }
    }

    pub fn set_files(&mut self, data: FilesToolData, cx: &mut Context<Self>) {
        self.files = Some(data);
        cx.notify();
    }

    pub fn set_search(&mut self, data: SearchToolData, cx: &mut Context<Self>) {
        let context = (data.ws_id.clone(), data.mode, data.query.clone());
        if self.search_context.as_ref() != Some(&context) {
            self.search_collapsed_files.clear();
            self.search_context = Some(context);
        }
        self.search = Some(data);
        cx.notify();
    }

    pub fn set_git(&mut self, data: GitToolData, cx: &mut Context<Self>) {
        if let Some(list) = &self.git_commits {
            let commits = data.commits.clone();
            let ws_id = data.ws_id.clone();
            list.update(cx, |list, cx| {
                let delegate = list.delegate_mut();
                delegate.set_commits(commits);
                delegate.ws_id = ws_id;
                cx.notify();
            });
        }
        self.git_selected_file =
            reconcile_git_selection(&data.files, self.git_selected_file.take());
        self.git = Some(data);
        cx.notify();
    }

    /// Drop the painted data. Used when the window switches to a host with no
    /// live workspace, so the previous host's rows cannot be clicked.
    pub fn clear(&mut self, cx: &mut Context<Self>) {
        self.files = None;
        self.search = None;
        self.git = None;
        self.git_collapsed_dirs.clear();
        self.git_selected_file = None;
        self.search_collapsed_files.clear();
        self.search_context = None;
        if let Some(list) = &self.git_commits {
            list.update(cx, |list, cx| {
                let delegate = list.delegate_mut();
                delegate.set_commits(Vec::new());
                delegate.ws_id.clear();
                cx.notify();
            });
        }
        cx.notify();
    }

    fn files_menu_context(&self, data: &FilesToolData) -> Rc<FilesMenuContext> {
        Rc::new(FilesMenuContext {
            weak: self.owner.clone(),
            ws_id: data.ws_id.clone(),
            workspace_root: data.root.clone(),
            remote: data.remote,
            clipboard: data.clipboard.clone(),
            show_hidden: data.show_hidden,
            comparison_paths: data.comparison_paths.clone(),
        })
    }

    fn files_view(&self, cx: &mut Context<Self>) -> AnyElement {
        use gpui_kit::assets::IconName;

        let Some(data) = &self.files else {
            return div().size_full().into_any_element();
        };
        let searching = self.kind == ToolKind::Search;
        let showing_results = searching && self.search.as_ref()
            .is_some_and(|search| !search.input.read(cx).value().trim().is_empty());
        let menu = self.files_menu_context(data);
        let context = menu.clone();
        let search = self.owner.clone();
        let collapse = self.owner.clone();
        let refresh = self.owner.clone();
        let toolbar = h_flex()
            .id("files-workspace-header")
            .w_full()
            .h(px(36.0))
            .flex_shrink_0()
            .items_center()
            .pl_3()
            .pr_1()
            .gap_1()
            .child(
                Label::new(data.root_label.clone())
                    .flex_1()
                    .min_w_0()
                    .text_sm()
                    .font_semibold()
                    .overflow_hidden()
                    .whitespace_nowrap()
                    .text_ellipsis(),
            )
            .child(
                Button::new("files-search-toggle")
                    .ghost()
                    .small()
                    .icon(if searching { IconName::Close } else { IconName::Search })
                    .tooltip(if searching { tr("关闭搜索") } else { tr("搜索") })
                    .on_click(move |_, window, cx| {
                        let search = search.clone();
                        window.defer(cx, move |window, cx| {
                            let _ = search.update(cx, |app, cx| app.toggle_files_search(window, cx));
                        });
                    }),
            )
            .child(
                Button::new("files-collapse")
                    .ghost()
                    .small()
                    .icon(IconName::ListCollapse)
                    .tooltip(tr("全部折叠"))
                    .disabled(showing_results || !data.rows.iter().any(|row| row.expanded))
                    .on_click(move |_, window, cx| {
                        let collapse = collapse.clone();
                        window.defer(cx, move |_, cx| {
                            let _ = collapse.update(cx, |app, cx| app.collapse_files(cx));
                        });
                    }),
            )
            .child(
                Button::new("files-refresh")
                    .ghost()
                    .small()
                    .icon(IconName::RefreshCw)
                    .tooltip(tr("刷新"))
                    .on_click(move |_, window, cx| {
                        let refresh = refresh.clone();
                        window.defer(cx, move |window, cx| {
                            let _ = refresh.update(cx, |app, cx| {
                                app.reload_files(window, cx);
                                if showing_results {
                                    app.run_search(cx);
                                }
                            });
                        });
                    }),
            )
            .child(
                Button::new("files-more")
                    .ghost()
                    .small()
                    .icon(IconName::Ellipsis)
                    .tooltip(tr("更多"))
                    .dropdown_menu(move |popup, _, _| menu.menu(popup, FilesMenuTarget::workspace())),
            )
            .context_menu(move |popup, _, _| context.menu(popup, FilesMenuTarget::workspace()));

        let content = if searching { self.search_panel(cx) } else { self.files_panel(cx) };
        v_flex()
            .size_full()
            .child(toolbar)
            .child(div().flex_1().min_h_0().overflow_hidden().child(content))
            .into_any_element()
    }

    fn files_panel(&self, _cx: &mut Context<Self>) -> AnyElement {
        let Some(data) = &self.files else {
            return div().size_full().into_any_element();
        };
        let weak = self.owner.clone();
        let ws_id = data.ws_id.clone();
        let rows = data.rows.clone();
        let selected_paths = data.selected_paths.clone();
        let selected_set: Arc<HashSet<String>> = Arc::new(selected_paths.iter().cloned().collect());
        let scroll_handle = data.scroll_handle.clone();
        let focus_handle = data.focus_handle.clone();
        let remote = data.remote;
        let git = FilesGitIndex::new(&data.git);
        let menu_context = self.files_menu_context(data);

        let list_rows = rows.clone();
        let row_weak = weak.clone();
        let row_ws = ws_id.clone();
        let row_selected_paths = selected_paths.clone();
        let row_selected_set = selected_set.clone();
        let row_focus_handle = focus_handle.clone();
        let row_menu_context = menu_context.clone();
        let list = uniform_list("v1-files-list", rows.len(), move |range, _window, cx| {
            range
                .map(|ix| {
                    let row = list_rows[ix].clone();
                    let relative_path = row.relative_path.clone();
                    let path = row.path.clone();
                    let is_dir = row.is_dir;
                    let selected = row_selected_set.contains(&relative_path);
                    let ignored = git.is_ignored(&relative_path);
                    let marker = git.marker(&relative_path, is_dir);
                    let icon = if is_dir {
                        if row.expanded {
                            gpui_kit::assets::IconName::FolderOpen
                        } else {
                            gpui_kit::assets::IconName::Folder
                        }
                    } else if has_code_extension(&row.label) {
                        gpui_kit::assets::IconName::FileCode
                    } else {
                        gpui_kit::assets::IconName::FileText
                    };
                    let muted = cx.theme().muted_foreground;
                    let icon_color = cx.global::<Prefs>().theme_package().icon_color(cx.theme());
                    let color = if ignored {
                        muted
                    } else if is_dir {
                        icon_color
                    } else {
                        muted
                    };
                    let text_color = if ignored {
                        muted
                    } else {
                        cx.theme().foreground
                    };
                    let marker_color = match marker {
                        Some('A' | 'U') => cx.theme().success,
                        Some('D' | '!') => cx.theme().danger,
                        Some('M' | 'T') => cx.theme().warning,
                        Some('R' | 'C') => cx.theme().accent,
                        _ => muted,
                    };
                    let drag_paths = if selected && row_selected_paths.len() > 1 {
                        row_selected_paths.as_ref().clone()
                    } else {
                        vec![relative_path.clone()]
                    };
                    let drag = FileDrag {
                        ws: row_ws.clone(),
                        paths: drag_paths,
                        label: row.label.clone(),
                        remote,
                    };
                    let drop_target = if is_dir {
                        relative_path.clone()
                    } else {
                        parent_of(&relative_path).to_string()
                    };
                    let drop_weak = row_weak.clone();
                    let drop_ws = row_ws.clone();
                    let click_weak = row_weak.clone();
                    let click_ws = row_ws.clone();
                    let click_path = relative_path.clone();

                    let mut item =
                        ListItem::new(SharedString::from(format!("v1-files-row:{relative_path}")))
                            .selected(selected)
                            .w_full()
                            .h(px(26.0))
                            .pl(px(10.0 + row.depth as f32 * 14.0))
                            .child(
                                h_flex()
                                    .w_full()
                                    .gap_2()
                                    .items_center()
                                    .child(Icon::new(icon).xsmall().text_color(color))
                                    .child(
                                        Label::new(row.label.clone())
                                            .flex_1()
                                            .min_w_0()
                                            .overflow_hidden()
                                            .whitespace_nowrap()
                                            .text_ellipsis()
                                            .text_xs()
                                            .text_color(text_color),
                                    )
                                    .when_some(marker, |this, marker| {
                                        this.child(
                                            Label::new(marker.to_string())
                                                .flex_shrink_0()
                                                .w(px(12.0))
                                                .text_xs()
                                                .font_semibold()
                                                .text_color(marker_color),
                                        )
                                    }),
                            )
                            .on_drag(drag, |drag, _, _, cx| {
                                let label = if drag.paths.len() > 1 {
                                    SharedString::from(format!(
                                        "{} (+{})",
                                        drag.label,
                                        drag.paths.len() - 1
                                    ))
                                } else {
                                    drag.label.clone()
                                };
                                cx.new(|_| FileDragGhost { label })
                            })
                            .on_drop::<FileDrag>(move |drag, window, cx| {
                                let copy =
                                    window.modifiers().control || window.modifiers().platform;
                                let weak = drop_weak.clone();
                                let ws = drop_ws.clone();
                                let target = drop_target.clone();
                                let drag = drag.clone();
                                window.defer(cx, move |window, cx| {
                                    let _ = weak.update(cx, |this, cx| {
                                        this.drop_file(&ws, &drag, &target, copy, window, cx);
                                    });
                                });
                            })
                            .on_click(move |event, window, cx| {
                                let modifiers = event.modifiers();
                                let control = modifiers.control || modifiers.platform;
                                let shift = modifiers.shift;
                                let click_count = event.click_count();
                                cx.stop_propagation();
                                let weak = click_weak.clone();
                                let ws = click_ws.clone();
                                let path = click_path.clone();
                                window.defer(cx, move |window, cx| {
                                    let _ = weak.update(cx, |this, cx| {
                                        this.click_file_row(
                                            &ws,
                                            &path,
                                            is_dir,
                                            control,
                                            shift,
                                            click_count,
                                            window,
                                            cx,
                                        );
                                    });
                                });
                            });

                    let context_weak = row_weak.clone();
                    let context_ws = row_ws.clone();
                    let context_path = relative_path.clone();
                    let context_focus = row_focus_handle.clone();
                    let context_selects = !relative_path.is_empty() && !selected;
                    item = item.on_mouse_down(MouseButton::Right, move |_, window, cx| {
                        context_focus.focus(window, cx);
                        if context_selects {
                            let weak = context_weak.clone();
                            let ws = context_ws.clone();
                            let path = context_path.clone();
                            window.defer(cx, move |window, cx| {
                                let _ = weak.update(cx, |this, cx| {
                                    this.select_file_row_for_context(&ws, &path, window, cx);
                                });
                            });
                        }
                    });

                    let menu_ctx = row_menu_context.clone();
                    let menu_path = relative_path.clone();
                    let menu_display_path = path;
                    let menu_selected_paths = row_selected_paths.clone();
                    div()
                        .id(SharedString::from(format!(
                            "v1-files-row-wrap:{relative_path}"
                        )))
                        .w_full()
                        .child(item)
                        .context_menu(move |menu, window, cx| {
                            if !menu_path.is_empty() && !selected {
                                let weak = menu_ctx.weak.clone();
                                let ws = menu_ctx.ws_id.clone();
                                let path = menu_path.clone();
                                window.defer(cx, move |window, cx| {
                                    let _ = weak.update(cx, |this, cx| {
                                        this.select_file_row_for_context(&ws, &path, window, cx);
                                    });
                                });
                            }
                            menu_ctx.menu(
                                menu,
                                FilesMenuTarget::row(
                                    &menu_path,
                                    &menu_display_path,
                                    is_dir,
                                    menu_selected_paths.as_slice(),
                                    selected,
                                ),
                            )
                        })
                        .into_any_element()
                })
                .collect::<Vec<_>>()
        })
        .size_full()
        .track_scroll(&scroll_handle);

        let blank_weak = weak.clone();
        let blank_ws = ws_id.clone();
        let blank_menu = menu_context.clone();
        v_flex()
            .id("v1-files-tree")
            .size_full()
            .track_focus(&focus_handle)
            .key_context("Tree")
            .on_click(move |_, window, cx| {
                let weak = blank_weak.clone();
                let ws = blank_ws.clone();
                window.defer(cx, move |window, cx| {
                    let _ = weak.update(cx, |this, cx| {
                        this.clear_file_selection(&ws, window, cx);
                    });
                });
            })
            .context_menu(move |menu, _window, _cx| {
                blank_menu.menu(menu, FilesMenuTarget::workspace())
            })
            .child(
                div().flex_1().min_h_0().py_2().child(
                    div()
                        .size_full()
                        .child(list)
                        .vertical_scrollbar(&scroll_handle),
                ),
            )
            .into_any_element()
    }

    fn search_panel(&self, cx: &mut Context<Self>) -> AnyElement {
        let Some(data) = &self.search else {
            return div().size_full().into_any_element();
        };
        let muted = cx.theme().muted_foreground;
        let accent = cx.theme().accent;
        let danger = cx.theme().danger;
        let weak = self.owner.clone();
        let ws_id = data.ws_id.clone();
        let input = data.input.clone();
        let mode = data.mode;
        let options = data.options;

        let mode_button = |label: SharedString, target: SearchMode, id: &'static str| {
            let weak = weak.clone();
            let button = Button::new(id)
                .xsmall()
                .label(label)
                .on_click(move |_, window, cx| {
                    let weak = weak.clone();
                    window.defer(cx, move |window, cx| {
                        let _ = weak.update(cx, |this, cx| {
                            this.set_search_mode(target, window, cx);
                        });
                    });
                });
            if mode == target {
                button.primary()
            } else {
                button.ghost()
            }
        };

        let option_button = |id: &'static str,
                             icon: gpui_kit::assets::IconName,
                             label: SharedString,
                             active: bool,
                             toggle: SearchToggle| {
            let weak = weak.clone();
            let button = Button::new(id)
                .xsmall()
                .icon(Icon::new(icon))
                .tooltip(label.clone())
                .accessibility_label(label)
                .toggled(active);
            let button = if active {
                button.primary()
            } else {
                button.ghost()
            };
            button.on_click(move |_, window, cx| {
                let weak = weak.clone();
                window.defer(cx, move |_, cx| {
                    let _ = weak.update(cx, |this, cx| this.toggle_search_option(toggle, cx));
                });
            })
        };

        let mut results = v_flex()
            .id("v1-search-hits")
            .flex_1()
            .min_h_0()
            .gap_1()
            .overflow_y_scrollbar();

        match mode {
            SearchMode::Names => {
                results = results.children(data.hits.iter().enumerate().map(|(ix, hit)| {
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
                                .child(Icon::new(gpui_kit::assets::IconName::FileCode).xsmall())
                                .child(Label::new(name).text_sm()),
                        )
                        .on_click(move |_, window, cx| {
                            let ws_id = ws_id.clone();
                            let path = path.clone();
                            let weak = weak.clone();
                            window.defer(cx, move |window, cx| {
                                let _ = weak.update(cx, |this, cx| {
                                    this.open_file(&ws_id, &path, window, cx);
                                });
                            });
                        })
                }));
            }
            SearchMode::Content => {
                for (file_ix, file) in data.files.iter().enumerate() {
                    let weak = weak.clone();
                    let ws_id = ws_id.clone();
                    let path = file.path.clone();
                    let name = file.name().to_string();
                    let folder = file.folder().to_string();
                    let count = file.hits.len();
                    let collapsed = self.search_collapsed_files.contains(&file.path);
                    results = results.child(
                        v_flex()
                            .id(("v1-search-file", file_ix))
                            .px_2()
                            .pt_2()
                            .gap_0p5()
                            .child(
                                v_flex()
                                    .w_full()
                                    .min_w_0()
                                    .gap_0p5()
                                    .child(
                                        h_flex()
                                            .w_full()
                                            .min_w_0()
                                            .gap_0p5()
                                            .items_center()
                                            .child(
                                                div()
                                                    .id(SharedString::from(format!(
                                                        "v1-search-file-toggle-{file_ix}"
                                                    )))
                                                    .w(px(14.0))
                                                    .h(px(16.0))
                                                    .flex_shrink_0()
                                                    .flex()
                                                    .items_center()
                                                    .justify_center()
                                                    .cursor_pointer()
                                                    .child(
                                                        Icon::new(if collapsed {
                                                            gpui_kit::assets::IconName::ChevronRight
                                                        } else {
                                                            gpui_kit::assets::IconName::ChevronDown
                                                        })
                                                        .xsmall(),
                                                    )
                                                    .on_click(cx.listener({
                                                        let path = file.path.clone();
                                                        move |this, _, _, cx| {
                                                            if !this
                                                                .search_collapsed_files
                                                                .remove(&path)
                                                            {
                                                                this.search_collapsed_files
                                                                    .insert(path.clone());
                                                            }
                                                            cx.stop_propagation();
                                                            cx.notify();
                                                        }
                                                    })),
                                            )
                                            .child(
                                                Label::new(if folder.is_empty() {
                                                    name.clone()
                                                } else {
                                                    format!("{folder}/{name}")
                                                })
                                                .flex_1()
                                                .min_w_0()
                                                .text_xs()
                                                .font_semibold()
                                                .overflow_hidden()
                                                .whitespace_nowrap()
                                                .text_ellipsis(),
                                            ),
                                    )
                                    .children((!collapsed).then(|| {
                                        Label::new(tr_args(
                                            "{count} 个匹配",
                                            &[("count", count.to_string())],
                                        ))
                                        .pl(px(16.0))
                                        .text_xs()
                                        .text_color(muted)
                                    })),
                            )
                            .on_click({
                                // The rows below still need `weak` and
                                // `ws_id` for their own handlers, so the
                                // click closure captures copies.
                                let weak = weak.clone();
                                let ws_id = ws_id.clone();
                                let path = path.clone();
                                move |_, window, cx| {
                                    let ws_id = ws_id.clone();
                                    let path = path.clone();
                                    let weak = weak.clone();
                                    window.defer(cx, move |window, cx| {
                                        let _ = weak.update(cx, |this, cx| {
                                            this.open_file(&ws_id, &path, window, cx);
                                        });
                                    });
                                }
                            }),
                    );
                    let rows: Vec<_> = file
                        .hits
                        .iter()
                        .enumerate()
                        .map(|(hit_ix, hit)| {
                            let weak = weak.clone();
                            let ws_id = ws_id.clone();
                            let path = file.path.clone();
                            let preview = hit.preview.clone();
                            let line = hit.line;
                            h_flex()
                                .id(("v1-search-hit", file_ix * 1000 + hit_ix))
                                .px_2()
                                .py_0p5()
                                .gap_2()
                                .items_center()
                                .rounded_md()
                                .hover(move |this| this.bg(accent))
                                .cursor_pointer()
                                .child(Label::new(line.to_string()).text_xs().text_color(muted))
                                .child(
                                    Label::new(preview)
                                        .text_xs()
                                        .overflow_hidden()
                                        .whitespace_nowrap()
                                        .text_ellipsis(),
                                )
                                .on_click(move |_, window, cx| {
                                    let ws_id = ws_id.clone();
                                    let path = path.clone();
                                    let weak = weak.clone();
                                    window.defer(cx, move |window, cx| {
                                        let _ = weak.update(cx, |this, cx| {
                                            this.open_file_at(
                                                &ws_id,
                                                &path,
                                                Some(line),
                                                window,
                                                cx,
                                            );
                                        });
                                    });
                                })
                                .into_any_element()
                        })
                        .collect();
                    if !collapsed {
                        results = results.child(v_flex().gap_0p5().children(rows));
                    }
                }
            }
        }

        v_flex()
            .size_full()
            .p_3()
            .gap_2()
            .child(Input::new(&input))
            .child(
                h_flex()
                    .w_full()
                    .gap_1()
                    .items_center()
                    .justify_between()
                    .child(
                        h_flex()
                            .gap_1()
                            .items_center()
                            .child(mode_button(
                                SearchMode::Names.label().into(),
                                SearchMode::Names,
                                "v1-search-mode-names",
                            ))
                            .child(mode_button(
                                SearchMode::Content.label().into(),
                                SearchMode::Content,
                                "v1-search-mode-content",
                            )),
                    )
                    .child(
                        h_flex()
                            .gap_0p5()
                            .items_center()
                            .child(option_button(
                                "v1-search-option-case",
                                gpui_kit::assets::IconName::CaseSensitive,
                                tr("区分大小写").into(),
                                options.case_sensitive,
                                SearchToggle::CaseSensitive,
                            ))
                            .child(option_button(
                                "v1-search-option-word",
                                gpui_kit::assets::IconName::WholeWord,
                                tr("全字匹配").into(),
                                options.whole_word,
                                SearchToggle::WholeWord,
                            ))
                            .child(option_button(
                                "v1-search-option-regex",
                                gpui_kit::assets::IconName::Regex,
                                tr("使用正则表达式").into(),
                                options.regex,
                                SearchToggle::Regex,
                            )),
                    ),
            )
            .child(
                h_flex()
                    .w_full()
                    .min_w_0()
                    .gap_2()
                    .items_center()
                    .child(
                        Label::new(data.status.clone())
                            .flex_1()
                            .min_w_0()
                            .text_xs()
                            .text_color(muted),
                    )
                    .children(data.searching.then(|| {
                        let weak = weak.clone();
                        Button::new("v1-search-cancel")
                            .xsmall()
                            .label(tr("取消"))
                            .on_click(move |_, window, cx| {
                                let weak = weak.clone();
                                window.defer(cx, move |_, cx| {
                                    let _ = weak.update(cx, |this, cx| {
                                        this.cancel_search_now(cx);
                                    });
                                });
                            })
                    })),
            )
            .children(
                data.error
                    .as_ref()
                    .map(|error| Label::new(error.clone()).text_xs().text_color(danger)),
            )
            .child(if data.input.read(cx).value().trim().is_empty() {
                div().flex_1().min_h_0().child(self.files_panel(cx)).into_any_element()
            } else {
                results.into_any_element()
            })
            .into_any_element()
    }

    fn repo_button(&self, data: &GitToolData, id: impl Into<gpui_kit::ElementId>, label: impl Into<SharedString>, intent: Intent) -> Button {
        let owner = self.owner.clone();
        let ws = data.ws_id.clone();
        Button::new(id).ghost().xsmall().label(label).disabled(data.running.is_some() || data.committing || !data.repo)
            .on_click(move |_, window, cx| {
                let (owner, ws, intent) = (owner.clone(),ws.clone(),intent.clone());
                window.defer(cx, move |window,cx| {
                    let _ = owner.update(cx, |app,cx|app.git_intent(&ws,intent,window,cx));
                });
            })
    }

    fn repo_toolbar(&self, data:&GitToolData, cx:&mut Context<Self>) -> AnyElement {
        let mut bar = v_flex().px_3().pb_2().gap_1();
        if let Some(label) = &data.running {
            bar = bar.child(Label::new(format!("{label}…")).text_xs().text_color(cx.theme().muted_foreground));
        }
        if !data.operation.is_empty() {
            let action = |action|Intent::Run(RepoCommand::Integrate {
                operation:data.operation.clone(),action,target:None,
            });
            bar = bar.child(h_flex().gap_2()
                .child(Label::new(data.operation.clone()).text_xs().text_color(cx.theme().warning))
                .child(div().flex_1())
                .child(self.repo_button(data,"git-resume",tr("继续"),action(GitIntegrationAction::Continue)))
                .child(self.repo_button(data,"git-abort",tr("中止"),action(GitIntegrationAction::Abort))));
        }
        bar.into_any_element()
    }

    fn conflict_rows(&self, data:&GitToolData, cx:&mut Context<Self>) -> Vec<AnyElement> {
        let mut seen = HashSet::new();
        data.files.iter().filter(|file|file.code == '!' && seen.insert(&file.path))
            .enumerate().map(|(ix,file)| {
                let resolve = |resolution|Intent::Run(RepoCommand::Action(GitAction::Resolve {path:file.path.clone(),resolution}));
                v_flex().gap_1().px_2().py_1()
                    .child(div().text_xs().text_color(cx.theme().warning).truncate().child(format!("!  {}",file.path)))
                    .child(h_flex().gap_1()
                        .child(self.repo_button(data,("resolve-edit",ix),tr("编辑"),Intent::OpenFile(file.path.clone())))
                        .child(self.repo_button(data,("resolve-ours",ix),"Ours",resolve(ConflictResolution::Ours)).tooltip(tr("采用 ours 并暂存")))
                        .child(self.repo_button(data,("resolve-theirs",ix),"Theirs",resolve(ConflictResolution::Theirs)).tooltip(tr("采用 theirs 并暂存")))
                        .child(self.repo_button(data,("resolve-now",ix),tr("已解决"),resolve(ConflictResolution::MarkResolved))))
                    .into_any_element()
            }).collect()
    }

    fn git_panel(&self, cx: &mut Context<Self>) -> AnyElement {
        let Some(data) = &self.git else {
            return div().size_full().into_any_element();
        };
        let muted = cx.theme().muted_foreground;
        let border = cx.theme().border;
        let success = cx.theme().success;
        let danger = cx.theme().danger;
        let warning = cx.theme().warning;
        let weak = self.owner.clone();
        let ws_id = data.ws_id.clone();
        let branch = data.branch.clone();
        let ahead = data.ahead;
        let behind = data.behind;
        let commit_count = data.commits.len();
        let history_owner = self.owner.clone();
        let message = data.message.clone();
        let committing = data.committing;
        let graph_open = self.git_graph_open;
        let commit_list = self.git_commits.as_ref();
        let selected_file = self.git_selected_file.clone();
        let panel = cx.entity().downgrade();

        let staged: Vec<&GitToolFile> = data.files.iter().filter(|file| file.staged && file.code != '!').collect();
        let changes: Vec<&GitToolFile> = data.files.iter().filter(|file| !file.staged && file.code != '!').collect();
        let collapsed_dirs = &self.git_collapsed_dirs;
        let view_mode = self.git_view_mode;

        let rows = |files: &[&GitToolFile], section_staged: bool| {
            let section_key = if section_staged { "staged" } else { "changes" };
            build_git_rows(files, section_staged, collapsed_dirs, view_mode)
                .into_iter()
                .enumerate()
                .map(|(ix, row)| {
                    let row_id = SharedString::from(format!("v1-git-row-{section_key}-{ix}"));
                    let stage_id = SharedString::from(format!("v1-git-stage-{section_key}-{ix}"));
                    let discard_id =
                        SharedString::from(format!("v1-git-discard-{section_key}-{ix}"));
                    match row {
                        GitTreeRow::Directory {
                            path: dir_path,
                            name,
                            depth,
                            collapsed,
                            code,
                            all_deleted,
                        } => {
                            let color = git_code_color(code, success, danger, warning);
                            let prefix = format!("{dir_path}/");
                            let paths: Vec<String> = files
                                .iter()
                                .filter(|file| file.path.starts_with(&prefix))
                                .map(|file| file.path.clone())
                                .collect();
                            let toggle_panel = panel.clone();
                            let toggle_key = (section_staged, dir_path.clone());
                            let stage_weak = weak.clone();
                            let stage_ws = ws_id.clone();
                            let stage_paths = paths.clone();
                            let discard_weak = weak.clone();
                            let discard_ws = ws_id.clone();
                            let discard_paths = paths;
                            let name_label = Label::new(name)
                                .flex_1()
                                .min_w_0()
                                .text_xs()
                                .overflow_hidden()
                                .whitespace_nowrap()
                                .text_ellipsis();
                            let name_label = if all_deleted {
                                name_label.line_through()
                            } else {
                                name_label
                            };
                            let icon = if collapsed {
                                gpui_kit::assets::IconName::Folder
                            } else {
                                gpui_kit::assets::IconName::FolderOpen
                            };
                            ListItem::new(row_id)
                                .selected(false)
                                .h(px(30.0))
                                .pl(px(12.0 + depth as f32 * 14.0))
                                .pr(px(12.0))
                                .child(
                                    h_flex()
                                        .w_full()
                                        .gap_2()
                                        .items_center()
                                        .child(
                                            Label::new(if collapsed { "▸" } else { "▾" })
                                                .text_xs()
                                                .text_color(muted),
                                        )
                                        .child(Icon::new(icon).xsmall().text_color(muted))
                                        .child(name_label)
                                        .child(
                                            Label::new(code.to_string())
                                                .flex_shrink_0()
                                                .w(px(10.0))
                                                .text_xs()
                                                .text_color(color),
                                        )
                                        .child(git_action_button(
                                            stage_id,
                                            if section_staged {
                                                gpui_kit::assets::IconName::Undo2
                                            } else {
                                                gpui_kit::assets::IconName::Plus
                                            },
                                            if section_staged {
                                                tr("取消暂存目录")
                                            } else {
                                                tr("暂存目录")
                                            },
                                            move |_, window, cx| {
                                                cx.stop_propagation();
                                                let Some(weak) = stage_weak.upgrade() else {
                                                    return;
                                                };
                                                let ws = stage_ws.clone();
                                                let paths = stage_paths.clone();
                                                window.defer(cx, move |window, cx| {
                                                    let paths = paths.clone();
                                                    let _ = weak.update(cx, |this, cx| {
                                                        this.toggle_git_files(
                                                            &ws,
                                                            paths,
                                                            section_staged,
                                                            window,
                                                            cx,
                                                        );
                                                    });
                                                });
                                            },
                                        ))
                                        .child(git_action_button(
                                            discard_id,
                                            gpui_kit::assets::IconName::RotateCcw,
                                            tr("丢弃更改"),
                                            move |_, window, cx| {
                                                cx.stop_propagation();
                                                let Some(weak) = discard_weak.upgrade() else {
                                                    return;
                                                };
                                                let ws = discard_ws.clone();
                                                let paths = discard_paths.clone();
                                                window.defer(cx, move |window, cx| {
                                                    let paths = paths.clone();
                                                    let _ = weak.update(cx, |this, cx| {
                                                        this.request_discard_git(
                                                            &ws,
                                                            paths,
                                                            section_staged,
                                                            window,
                                                            cx,
                                                        );
                                                    });
                                                });
                                            },
                                        )),
                                )
                                .on_click(move |_, window, cx| {
                                    cx.stop_propagation();
                                    let panel = toggle_panel.clone();
                                    let key = toggle_key.clone();
                                    window.defer(cx, move |_window, cx| {
                                        let _ = panel.update(cx, |panel, cx| {
                                            if !panel.git_collapsed_dirs.remove(&key) {
                                                panel.git_collapsed_dirs.insert(key.clone());
                                            }
                                            cx.notify();
                                        });
                                    });
                                })
                        }
                        GitTreeRow::File { name, depth, file } => {
                            let path = file.path.clone();
                            let orig_path = file.orig_path.clone();
                            let code = file.code;
                            let color = git_code_color(code, success, danger, warning);
                            let click_weak = weak.clone();
                            let click_ws = ws_id.clone();
                            let click_path = path.clone();
                            let click_orig_path = orig_path.clone();
                            let click_panel = panel.clone();
                            let stage_weak = weak.clone();
                            let stage_ws = ws_id.clone();
                            let stage_paths = vec![path.clone()];
                            let stage_panel = panel.clone();
                            let discard_weak = weak.clone();
                            let discard_ws = ws_id.clone();
                            let discard_paths = vec![path.clone()];
                            let selection = GitFileSelection {
                                path: path.clone(),
                                staged: section_staged,
                            };
                            let selected = selected_file.as_ref() == Some(&selection);
                            let stage_selection = selection.clone();
                            let name_label = Label::new(name)
                                .flex_1()
                                .min_w_0()
                                .text_xs()
                                .overflow_hidden()
                                .whitespace_nowrap()
                                .text_ellipsis();
                            let name_label = if code == 'D' {
                                name_label.line_through()
                            } else {
                                name_label
                            };
                            ListItem::new(row_id)
                                .selected(selected)
                                .h(px(30.0))
                                .pl(px(12.0 + depth as f32 * 14.0))
                                .pr(px(12.0))
                                .child(
                                    h_flex()
                                        .w_full()
                                        .gap_2()
                                        .items_center()
                                        .child(
                                            Label::new(code.to_string())
                                                .flex_shrink_0()
                                                .w(px(10.0))
                                                .text_xs()
                                                .text_color(color),
                                        )
                                        .child(
                                            Icon::new(gpui_kit::assets::IconName::FileText)
                                                .xsmall()
                                                .text_color(muted),
                                        )
                                        .child(name_label)
                                        .child(git_action_button(
                                            stage_id,
                                            if section_staged {
                                                gpui_kit::assets::IconName::Undo2
                                            } else {
                                                gpui_kit::assets::IconName::Plus
                                            },
                                            if section_staged {
                                                tr("取消暂存文件")
                                            } else {
                                                tr("暂存文件")
                                            },
                                            move |_, window, cx| {
                                                cx.stop_propagation();
                                                let Some(weak) = stage_weak.upgrade() else {
                                                    return;
                                                };
                                                let ws = stage_ws.clone();
                                                let paths = stage_paths.clone();
                                                let panel = stage_panel.clone();
                                                let selection = stage_selection.clone();
                                                window.defer(cx, move |window, cx| {
                                                    let _ = panel.update(cx, |panel, cx| {
                                                        panel.git_selected_file =
                                                            Some(selection.clone());
                                                        cx.notify();
                                                    });
                                                    let paths = paths.clone();
                                                    let _ = weak.update(cx, |this, cx| {
                                                        this.toggle_git_files(
                                                            &ws,
                                                            paths,
                                                            section_staged,
                                                            window,
                                                            cx,
                                                        );
                                                    });
                                                });
                                            },
                                        ))
                                        .child(git_action_button(
                                            discard_id,
                                            gpui_kit::assets::IconName::RotateCcw,
                                            tr("丢弃更改"),
                                            move |_, window, cx| {
                                                cx.stop_propagation();
                                                let Some(weak) = discard_weak.upgrade() else {
                                                    return;
                                                };
                                                let ws = discard_ws.clone();
                                                let paths = discard_paths.clone();
                                                window.defer(cx, move |window, cx| {
                                                    let paths = paths.clone();
                                                    let _ = weak.update(cx, |this, cx| {
                                                        this.request_discard_git(
                                                            &ws,
                                                            paths,
                                                            section_staged,
                                                            window,
                                                            cx,
                                                        );
                                                    });
                                                });
                                            },
                                        )),
                                )
                                .on_click(move |_, window, cx| {
                                    let Some(weak) = click_weak.upgrade() else {
                                        return;
                                    };
                                    let ws_id = click_ws.clone();
                                    let path = click_path.clone();
                                    let orig_path = click_orig_path.clone();
                                    let panel_weak = click_panel.clone();
                                    let selection = selection.clone();
                                    window.defer(cx, move |window, cx| {
                                        let _ = panel_weak.update(cx, |panel, cx| {
                                            panel.git_selected_file = Some(selection.clone());
                                            cx.notify();
                                        });
                                        weak.update(cx, |this, cx| {
                                            this.open_diff(
                                                &ws_id,
                                                &path,
                                                orig_path.as_deref(),
                                                section_staged,
                                                window,
                                                cx,
                                            );
                                        });
                                    });
                                })
                        }
                    }
                })
                .collect::<Vec<_>>()
        };

        let section = |title: SharedString,
                       count: usize,
                       section_staged: bool,
                       collapsed: bool,
                       rows: Vec<ListItem>,
                       cx: &mut Context<Self>| {
            let hover_group = if section_staged {
                "v1-git-staged-section"
            } else {
                "v1-git-changes-section"
            };
            let bulk_weak = weak.clone();
            let section = v_flex().gap_0p5().child(
                h_flex()
                    .id(("v1-git-section-header", section_staged as usize))
                    .px_3()
                    .py_1()
                    .gap_2()
                    .items_center()
                    .group(hover_group)
                    .cursor_pointer()
                    .on_click(cx.listener(move |this, _, _, cx| {
                        if section_staged {
                            this.git_staged_collapsed = !this.git_staged_collapsed;
                        } else {
                            this.git_changes_collapsed = !this.git_changes_collapsed;
                        }
                        cx.notify();
                    }))
                    .child(
                        Label::new(if collapsed { "▸" } else { "▾" })
                            .id(("v1-git-section-chevron", section_staged as usize))
                            .text_xs()
                            .text_color(muted),
                    )
                    .child(
                        Label::new(title)
                            .id(("v1-git-section-title", section_staged as usize))
                            .text_xs()
                            .font_bold()
                            .text_color(muted),
                    )
                    .child(
                        Label::new(count.to_string())
                            .id(("v1-git-section-count", section_staged as usize))
                            .text_xs()
                            .text_color(muted),
                    )
                    .child(div().flex_1())
                    .child(
                        Button::new(if section_staged {
                            "v1-unstage-all"
                        } else {
                            "v1-stage-all"
                        })
                        .ghost()
                        .xsmall()
                        .icon(Icon::new(if section_staged {
                            gpui_kit::assets::IconName::Undo2
                        } else {
                            gpui_kit::assets::IconName::Plus
                        }))
                        .tooltip(if section_staged {
                            tr("取消暂存全部")
                        } else {
                            tr("暂存全部")
                        })
                        .invisible()
                        .group_hover(hover_group, |this| this.visible())
                        .on_click(move |_, window, cx| {
                            cx.stop_propagation();
                            let Some(weak) = bulk_weak.upgrade() else {
                                return;
                            };
                            window.defer(cx, move |_, cx| {
                                let _ = weak.update(cx, |this, cx| {
                                    if section_staged {
                                        this.unstage_all(cx);
                                    } else {
                                        this.stage_all(cx);
                                    }
                                });
                            });
                        }),
                    ),
            );
            if collapsed {
                section
            } else {
                section.children(rows)
            }
        };

        let has_files = !data.files.is_empty();

        v_flex()
            .size_full()
            .context_menu(move |menu, _, _| {
                menu.item(
                    PopupMenuItem::new(tr("刷新文件树与 Git"))
                        .icon(Icon::new(gpui_kit::assets::IconName::RefreshCw))
                        .action(Box::new(RefreshGit)),
                )
            })
            .child(
                h_flex()
                    .px_3()
                    .py_2()
                    .gap_2()
                    .items_center()
                    .child(div().min_w_0().flex_shrink(1.).overflow_hidden()
                        .child(self.repo_button(data,"git-branches",branch,Intent::Manage(Section::Branches))
                            .icon(gpui_kit::assets::IconName::GitBranch)
                            .tooltip(data.upstream.clone().unwrap_or_else(||tr("管理 Git 仓库")))))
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
                        Label::new(tr_args(
                            "更改 ({count})",
                            &[("count", data.files.len().to_string())],
                        ))
                        .text_xs()
                        .text_color(muted),
                    )
                    .child({
                        let (icon, tooltip, next_mode) = match view_mode {
                            GitViewMode::Tree => (
                                gpui_kit::assets::IconName::ListTree,
                                tr("切换到列表视图"),
                                GitViewMode::List,
                            ),
                            GitViewMode::List => (
                                gpui_kit::assets::IconName::List,
                                tr("切换到树形视图"),
                                GitViewMode::Tree,
                            ),
                        };
                        Button::new("v1-git-view-toggle")
                            .ghost()
                            .xsmall()
                            .icon(Icon::new(icon))
                            .tooltip(tooltip)
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.git_view_mode = next_mode;
                                cx.notify();
                            }))
                    }),
            )
            .children(
                (data.repo && (data.running.is_some() || !data.operation.is_empty()))
                    .then(|| self.repo_toolbar(data, cx)),
            )
            .children(data.error.as_ref().map(|error| {
                div()
                    .px_3()
                    .py_2()
                    .text_xs()
                    .text_color(danger)
                    .child(error.clone())
            }))
            .children((!data.repo).then(|| {
                div()
                    .px_3()
                    .py_2()
                    .text_xs()
                    .text_color(muted)
                    .child(tr("当前工作区不是 Git 仓库"))
            }))
            .child(
                v_flex()
                    .px_3()
                    .pb_2()
                    .gap_1()
                    .child(Input::new(&message))
                    .children(
                        data.message_error
                            .as_ref()
                            .map(|error| Label::new(error.clone()).text_xs().text_color(danger)),
                    )
                    .child(
                        h_flex()
                            .w_full()
                            .gap_2()
                            .items_center()
                            .child(div().flex_1().min_w_0().child({
                                let button_weak = weak.clone();
                                let menu_weak = weak.clone();
                                let menu_ws = ws_id.clone();
                                DropdownButton::new("v1-git-commit-actions")
                                    .w_full()
                                    .button(
                                        Button::new("v1-git-commit")
                                            .flex_1()
                                            .min_w_0()
                                            .label(tr("提交"))
                                            .disabled(committing || data.running.is_some() || !data.repo)
                                            .on_click(move |_, window, cx| {
                                                let weak = button_weak.clone();
                                                window.defer(cx, move |window, cx| {
                                                    let _ = weak.update(cx, |this, cx| {
                                                        this.commit_git(false, window, cx);
                                                    });
                                                });
                                            }),
                                    )
                                    .primary()
                                    .disabled(committing || data.running.is_some() || !data.repo)
                                    .menu_accessibility_label(tr("更多提交选项"))
                                    .dropdown_menu(move |menu, _, _| {
                                        git_commit_menu(menu, &menu_weak, &menu_ws)
                                    })
                            }))
                            .children(
                                committing
                                    .then(|| Label::new(tr("提交中…")).text_xs().text_color(muted)),
                            ),
                    ),
            )
            .child(
                v_flex()
                    .id("v1-git-rows")
                    .flex_1()
                    .min_h_0()
                    .gap_1()
                    .overflow_y_scroll()
                    .children(self.conflict_rows(data,cx))
                    .children((!staged.is_empty()).then(|| {
                        section(
                            tr("已暂存").into(),
                            staged.len(),
                            true,
                            self.git_staged_collapsed,
                            rows(&staged, true),
                            cx,
                        )
                    }))
                    .children((!changes.is_empty()).then(|| {
                        section(
                            tr("更改").into(),
                            changes.len(),
                            false,
                            self.git_changes_collapsed,
                            rows(&changes, false),
                            cx,
                        )
                    }))
                    .children((data.repo && !has_files && data.error.is_none()).then(|| {
                        Empty::new().header(
                            EmptyHeader::new()
                                .title(EmptyTitle::new().child(tr("工作区没有更改")))
                                .description(
                                    EmptyDescription::new()
                                        .child(tr("工作区和暂存区都没有待处理的文件")),
                                ),
                        )
                    })),
            )
            .child(
                h_flex()
                    .id("v1-git-graph-header")
                    .px_3()
                    .py_1()
                    .gap_2()
                    .items_center()
                    .border_t_1()
                    .border_color(border)
                    .cursor_pointer()
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.git_graph_open = !this.git_graph_open;
                        cx.notify();
                    }))
                    .child(
                        Label::new(if graph_open { "▾" } else { "▸" })
                            .id("v1-git-graph-chevron")
                            .text_xs()
                            .text_color(muted),
                    )
                    .child(
                        Label::new(tr("提交历史"))
                            .id("v1-git-graph-title")
                            .text_xs()
                            .font_bold()
                            .text_color(muted),
                    )
                    .child(div().flex_1())
                    .child(
                        Label::new(if data.more_history { format!("{commit_count}+") } else { commit_count.to_string() })
                            .id("v1-git-graph-count")
                            .text_xs()
                            .text_color(muted),
                    ),
            )
            .children(graph_open.then_some(commit_list).flatten().map(|list| {
                div()
                    .h(px(GIT_GRAPH_HEIGHT))
                    .flex_shrink_0()
                    .child(List::new(list).size_full())
            }))
            .when(graph_open && data.more_history, |panel| {
                panel.child(
                    Button::new("git-more-history")
                        .small()
                        .ghost()
                        .label(tr("加载更多提交"))
                        .disabled(data.loading_history)
                        .on_click(move |_, _, cx| {
                            let _ = history_owner.update(cx, |app, cx| app.load_more_history(cx));
                        }),
                )
            })
            .into_any_element()
    }
}

impl EventEmitter<PanelEvent> for ToolPanel {}

impl BasePanel for ToolPanel {
    fn panel_name(&self) -> &'static str {
        self.kind.panel_name()
    }

    fn closable(&self, _: &App) -> bool {
        false
    }

    fn zoomable(&self, _: &App) -> bool {
        false
    }
}

impl Panel for ToolPanel {
    fn title(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let active = cx.theme().foreground;
        let muted = cx.theme().muted_foreground;
        h_flex()
            .gap_2()
            .items_center()
            .text_color(active)
            .child(Icon::new(self.kind.icon()).xsmall().text_color(muted))
            .child(Label::new(self.kind.title()).text_xs().font_semibold())
    }

    fn inner_padding(&self, _: &App) -> bool {
        false
    }

    fn title_bar(&self, _: &App) -> bool {
        true
    }
}

impl Focusable for ToolPanel {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl Render for ToolPanel {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        match self.kind {
            ToolKind::Files | ToolKind::Search => self.files_view(cx),
            ToolKind::Git => self.git_panel(cx),
        }
    }
}

fn has_code_extension(name: &str) -> bool {
    matches!(
        name.rsplit_once('.').map(|(_, extension)| extension),
        Some(
            "rs" | "toml"
                | "json"
                | "md"
                | "ts"
                | "tsx"
                | "js"
                | "jsx"
                | "css"
                | "html"
                | "py"
                | "go"
                | "c"
                | "h"
                | "cpp"
                | "hpp"
                | "sh"
                | "ps1"
        )
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn git_selection_follows_a_file_between_sections_and_clears_when_gone() {
        let selected = GitFileSelection {
            path: "src/lib.rs".to_string(),
            staged: false,
        };
        let moved = vec![GitToolFile {
            path: "src/lib.rs".to_string(),
            code: 'M',
            orig_path: None,
            staged: true,
        }];
        assert_eq!(
            reconcile_git_selection(&moved, Some(selected.clone())),
            Some(GitFileSelection {
                path: "src/lib.rs".to_string(),
                staged: true,
            })
        );
        assert_eq!(reconcile_git_selection(&[], Some(selected)), None);
    }

    fn git_data(files: &[(&str, char)], ignored: &[&str]) -> FilesGitData {
        FilesGitData {
            repository: true,
            files: files
                .iter()
                .map(|(path, label)| FilesGitFile {
                    path: (*path).to_string(),
                    label: *label,
                })
                .collect(),
            ignored: ignored.iter().map(|path| (*path).to_string()).collect(),
        }
    }

    #[test]
    fn files_show_one_letter_status_and_directories_aggregate_children() {
        let index = FilesGitIndex::new(&git_data(
            &[
                ("src/main.rs", 'M'),
                ("src/new.rs", 'U'),
                ("src/deep/deleted.rs", 'D'),
                ("src/conflict.rs", '!'),
            ],
            &[],
        ));

        assert_eq!(index.marker("src/main.rs", false), Some('M'));
        assert_eq!(index.marker("src/new.rs", false), Some('U'));
        assert_eq!(index.marker("src", true), Some('!'));
        assert_eq!(index.marker("src/deep", true), Some('D'));
        assert_eq!(index.marker("", true), Some('!'));
        assert_eq!(index.marker("unchanged", false), None);
    }

    #[test]
    fn ignored_directories_gray_their_descendants_but_not_siblings() {
        let index = FilesGitIndex::new(&git_data(
            &[],
            &["target/", "debug.log", "packages/generated/"],
        ));

        assert!(index.is_ignored("target"));
        assert!(index.is_ignored("target/debug/app.exe"));
        assert!(index.is_ignored("debug.log"));
        assert!(index.is_ignored("packages/generated"));
        assert!(index.is_ignored("packages/generated/api.rs"));
        assert!(!index.is_ignored("targets"));
        assert!(!index.is_ignored("packages/source.rs"));
    }

    #[test]
    fn path_copy_actions_only_allow_one_file_or_the_workspace_root() {
        assert!(file_path_copy_enabled(true, 0, false));
        assert!(!file_path_copy_enabled(true, 0, true));
        assert!(file_path_copy_enabled(false, 1, false));
        assert!(file_path_copy_enabled(false, 1, true));
        assert!(!file_path_copy_enabled(false, 2, false));
        assert!(!file_path_copy_enabled(false, 2, true));
    }

    #[test]
    fn copying_a_root_row_uses_its_real_workspace_path() {
        let root_row = FilesMenuTarget::row("", "/workspace/project", true, &[], false);
        assert_eq!(
            copied_file_path("/fallback", false, &root_row, false),
            "/workspace/project"
        );

        let child_row = FilesMenuTarget::row(
            "src/main.rs",
            "/workspace/project/src/main.rs",
            false,
            &[],
            true,
        );
        assert_eq!(
            copied_file_path("/workspace/project", false, &child_row, false),
            "/workspace/project/src/main.rs"
        );
        assert_eq!(
            copied_file_path("/workspace/project", false, &child_row, true),
            "src/main.rs"
        );

        let blank = FilesMenuTarget::workspace();
        assert_eq!(
            copied_file_path("/workspace/project", false, &blank, false),
            "/workspace/project"
        );
    }

    #[test]
    fn compare_selected_is_disabled_for_an_unselected_row_target() {
        let selected = ("a.txt".to_string(), "b.txt".to_string());
        let selected_row = FilesMenuTarget::row("a.txt", "/workspace/a.txt", false, &[], true);
        let unselected_row = FilesMenuTarget::row("c.txt", "/workspace/c.txt", false, &[], false);

        assert_eq!(
            comparison_paths_for_target(&selected_row, Some(&selected)),
            Some(selected.clone())
        );
        assert_eq!(
            comparison_paths_for_target(&FilesMenuTarget::workspace(), Some(&selected)),
            Some(selected.clone())
        );
        assert_eq!(
            comparison_paths_for_target(&unselected_row, Some(&selected)),
            None
        );
        assert_eq!(comparison_paths_for_target(&selected_row, None), None);
    }

    #[test]
    fn a_non_repository_never_paints_git_state() {
        let mut data = git_data(&[("src/main.rs", 'M')], &["target/"]);
        data.repository = false;
        let index = FilesGitIndex::new(&data);

        assert_eq!(index.marker("src/main.rs", false), None);
        assert_eq!(index.marker("src", true), None);
        assert!(!index.is_ignored("target"));
    }

    fn tree_file(path: &str, code: char, staged: bool) -> GitToolFile {
        GitToolFile {
            path: path.to_string(),
            code,
            orig_path: None,
            staged,
        }
    }

    fn tree_rows(
        files: &[GitToolFile],
        staged: bool,
        collapsed: &HashSet<(bool, String)>,
    ) -> Vec<GitTreeRow> {
        let refs: Vec<&GitToolFile> = files.iter().collect();
        build_git_tree(&refs, staged, collapsed)
    }

    #[test]
    fn git_tree_groups_paths_by_directory_and_collapses_sections_independently() {
        let files = vec![
            tree_file("README.md", 'M', false),
            tree_file("src/main.rs", 'M', false),
            tree_file("src/ui/mod.rs", 'M', false),
        ];
        let rows = tree_rows(&files, false, &HashSet::new());
        assert_eq!(
            rows.iter()
                .map(|row| match row {
                    GitTreeRow::Directory {
                        path, depth, name, ..
                    } => (format!("dir:{name}"), *depth, path.as_str()),
                    GitTreeRow::File { name, depth, .. } => {
                        (format!("file:{name}"), *depth, "")
                    }
                })
                .collect::<Vec<_>>(),
            vec![
                ("dir:src".to_string(), 0, "src"),
                ("dir:ui".to_string(), 1, "src/ui"),
                ("file:mod.rs".to_string(), 2, ""),
                ("file:main.rs".to_string(), 1, ""),
                ("file:README.md".to_string(), 0, ""),
            ]
        );

        let mut collapsed = HashSet::new();
        collapsed.insert((false, "src/ui".to_string()));
        let rows = tree_rows(&files, false, &collapsed);
        assert!(matches!(rows[0], GitTreeRow::Directory { .. }));
        assert!(matches!(
            &rows[1],
            GitTreeRow::Directory {
                path,
                collapsed: true,
                ..
            } if path == "src/ui"
        ));
        assert!(matches!(&rows[2], GitTreeRow::File { name, .. } if name == "main.rs"));
        assert_eq!(rows.len(), 4);

        // Collapse state is per section: the staged list stays expanded.
        let rows = tree_rows(&files, true, &collapsed);
        assert!(
            rows.iter()
                .any(|row| matches!(row, GitTreeRow::File { name, .. } if name == "mod.rs"))
        );
    }

    #[test]
    fn git_tree_marks_deleted_files_and_fully_deleted_directories() {
        let files = vec![
            tree_file("gone/a.txt", 'D', false),
            tree_file("gone/b.txt", 'D', false),
            tree_file("mixed/c.txt", 'D', false),
            tree_file("mixed/d.txt", 'M', false),
        ];
        let rows = tree_rows(&files, false, &HashSet::new());
        let gone = rows
            .iter()
            .find(|row| matches!(row, GitTreeRow::Directory { name, .. } if name == "gone"));
        let mixed = rows
            .iter()
            .find(|row| matches!(row, GitTreeRow::Directory { name, .. } if name == "mixed"));
        assert!(matches!(
            gone,
            Some(GitTreeRow::Directory {
                code: 'D',
                all_deleted: true,
                ..
            })
        ));
        assert!(matches!(
            mixed,
            Some(GitTreeRow::Directory {
                code: 'D',
                all_deleted: false,
                ..
            })
        ));
        assert!(
            rows.iter()
                .any(|row| matches!(row, GitTreeRow::File { file, .. } if file.code == 'D'))
        );
    }

    #[test]
    fn git_view_mode_switches_between_tree_and_flat_list() {
        let files = vec![
            tree_file("src/ui/mod.rs", 'D', false),
            tree_file("README.md", 'M', false),
        ];
        let refs: Vec<&GitToolFile> = files.iter().collect();
        let collapsed = HashSet::new();

        let tree = build_git_rows(&refs, false, &collapsed, GitViewMode::Tree);
        assert!(matches!(tree[0], GitTreeRow::Directory { .. }));

        let list = build_git_rows(&refs, false, &collapsed, GitViewMode::List);
        assert_eq!(list.len(), 2);
        assert!(matches!(
            &list[0],
            GitTreeRow::File { name, depth: 0, file }
                if name == "src/ui/mod.rs" && file.code == 'D'
        ));
        assert!(matches!(
            &list[1],
            GitTreeRow::File { name, depth: 0, file }
                if name == "README.md" && file.code == 'M'
        ));
        assert_eq!(GitViewMode::default(), GitViewMode::Tree);
    }

    #[test]
    fn git_tree_keeps_root_files_at_depth_zero() {
        let files = vec![
            tree_file("b.txt", 'A', false),
            tree_file("a.txt", 'M', false),
        ];
        let rows = tree_rows(&files, false, &HashSet::new());
        assert_eq!(
            rows.iter()
                .map(|row| match row {
                    GitTreeRow::File { name, depth, .. } => (name.as_str(), *depth),
                    GitTreeRow::Directory { .. } => unreachable!(),
                })
                .collect::<Vec<_>>(),
            vec![("a.txt", 0), ("b.txt", 0)]
        );
    }
}
