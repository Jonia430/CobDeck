//! File tree, selection, navigation, loaded directories and panel data.

use super::{DeckApp, Space, ToolKind};
use crate::file_ops::{clipboard_path, is_within, parent_of};
use crate::i18n::{tr, tr_args};
use crate::prefs;
use crate::prefs::Prefs;
use crate::tool_panel::FilesToolData;
use cob_fs::{Entry, EntryKind};
use gpui_kit::component::WindowExt as _;
use gpui_kit::component::notification::Notification;
use gpui_kit::prelude::*;
use gpui_kit::*;
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;

/// Destination for pasting next to the current FILES selection. Directories
/// receive the paste inside themselves; a selected file's parent receives it.
pub(super) fn file_paste_dir(path: &str, is_dir: bool) -> String {
    if path.is_empty() || is_dir {
        path.to_string()
    } else {
        parent_of(path).to_string()
    }
}

/// Collapse a selection before a batch file operation: drop the workspace
/// root and duplicate entries, and skip descendants of selected directories
/// because deleting or moving the parent already moves them.
pub(super) fn normalized_file_paths(paths: impl IntoIterator<Item = String>) -> Vec<String> {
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

pub(super) fn file_location_directory(root: &Path, path: &str, is_dir: bool) -> PathBuf {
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

pub(super) struct FileTree {
    pub(super) children: HashMap<String, Vec<Entry>>,
    pub(super) dirs: HashSet<String>,
    expanded: HashSet<String>,
    root_label: SharedString,
    workspace_root: String,
    remote: bool,
    rows: Arc<Vec<FileTreeRow>>,
    selection: FileSelection,
    scroll_handle: UniformListScrollHandle,
    pub(super) focus_handle: FocusHandle,
}

impl FileTree {
    pub(super) fn new(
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
        self.push_rows("", 0, &mut rows);
        self.selection.retain_visible(&rows);
        self.rows = Arc::new(rows);
    }

    pub(super) fn rebuild(&mut self, _cx: &mut App) {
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
        if path.is_empty() || !self.dirs.contains(path) {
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

    pub(super) fn selected_paths(&self) -> Vec<String> {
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

    pub(super) fn active_path(&self) -> Option<&str> {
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

    pub(super) fn insert_children(&mut self, path: &str, entries: Vec<Entry>) {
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
    pub(super) fn rename_prefix(&mut self, from: &str, to: &str) {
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

    pub(super) fn forget_subtree(&mut self, path: &str) {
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

impl DeckApp {
    /// Toggle hidden entries for the FILES tree and refresh every loaded tree
    /// so the choice applies immediately. The preference is persisted.
    pub(crate) fn toggle_hidden_files(
        &mut self,
        ws_id: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.host.active_ws != ws_id {
            return;
        }
        prefs::update(cx, |prefs| {
            prefs.show_hidden_files = !prefs.show_hidden_files;
        });
        for space in self.host.spaces.values_mut() {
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
            // A failed Server handshake leaves the workspace without a backend;
            // Refresh retries it instead of leaving FILES empty forever.
            if let Some(root) = self.current_space().map(Space::root_display) {
                let ws_id = self.host.active_ws.clone();
                self.connect_server_backend(ws_id, root, window, cx);
            }
            return;
        };
        let ws_id = self.host.active_ws.clone();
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
                    || this.host.active_ws != ws_id
                    || this.files_generation != files_generation
                {
                    return;
                }
                let Some(space) = this.host.spaces.get_mut(&ws_id) else {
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
        let Some(backend) = self
            .host
            .spaces
            .get(&ws_id)
            .and_then(Space::backend)
            .cloned()
        else {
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
                        if let Some(space) = this.host.spaces.get_mut(&ws_id) {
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
            .host
            .spaces
            .get(ws_id)
            .is_some_and(|space| space.files.children.contains_key(path));
        if loaded {
            return;
        }
        self.load_children(ws_id.to_string(), path.to_string(), window, cx);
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
            let Some(space) = self.host.spaces.get_mut(ws_id) else {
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
            let Some(space) = self.host.spaces.get_mut(ws_id) else {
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
            let Some(space) = self.host.spaces.get_mut(ws_id) else {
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
        if let Some(space) = self.host.spaces.get(ws_id) {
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
            let Some(space) = self.host.spaces.get_mut(ws_id) else {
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
    pub(super) fn activate_selected_file(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let ws_id = self.host.active_ws.clone();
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

    pub(super) fn move_file_selection(
        &mut self,
        forward: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let ws_id = self.host.active_ws.clone();
        let Some(space) = self.host.spaces.get_mut(&ws_id) else {
            return;
        };
        let len = space.files.rows.len();
        if len == 0 {
            return;
        }
        let current = space
            .files
            .active_path()
            .and_then(|path| space.files.row_index(path));
        let next = match current {
            Some(ix) if forward => (ix + 1).min(len - 1),
            Some(ix) => ix.saturating_sub(1),
            None if forward => 0,
            None => len - 1,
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

    pub(super) fn expand_file_selection(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let ws_id = self.host.active_ws.clone();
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

    pub(super) fn collapse_file_selection(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let ws_id = self.host.active_ws.clone();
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
        let Some(space) = self.host.spaces.get_mut(&ws_id) else {
            return;
        };
        if let Some(ix) = space.files.row_index(&parent) {
            space.files.selection.select_only(&parent);
            space
                .files
                .scroll_handle
                .scroll_to_item(ix, gpui_kit::ScrollStrategy::Nearest);
        }
        space.files.focus_handle.focus(window, cx);
        self.refresh_files_panel(cx);
        cx.notify();
    }

    pub(super) fn select_all_files(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let ws_id = self.host.active_ws.clone();
        let Some(space) = self.host.spaces.get_mut(&ws_id) else {
            return;
        };
        let rows = space.files.rows.clone();
        space.files.selection.select_all(&rows);
        space.files.focus_handle.focus(window, cx);
        self.refresh_files_panel(cx);
        cx.notify();
    }

    /// Re-list one directory after a mutation. Cached listings below it are
    /// dropped so a renamed or deleted entry cannot linger in the tree.
    pub(crate) fn reload_dir(
        &mut self,
        ws_id: &str,
        dir: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(space) = self.host.spaces.get_mut(ws_id) {
            space.files.clear_children(dir);
        }
        self.load_children(ws_id.to_string(), dir.to_string(), window, cx);
    }

    fn current_file_path(&self, cx: &App) -> Option<String> {
        let pane = self.current_space()?.active_pane()?;
        if let Some(diff) = pane.diff() {
            return Some(diff.read(cx).path().to_owned());
        }
        let editor = pane.editor(cx)?.read(cx);
        (!editor.is_external()).then(|| editor.path().to_string())
    }

    pub(crate) fn locate_current_file(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(path) = self.current_file_path(cx) else {
            window.push_notification(Notification::info(tr("当前没有可定位的工作区文件")), cx);
            return;
        };
        let ws = self.host.active_ws.clone();
        let Some(backend) = self.workspace_backend(&ws) else {
            return;
        };
        let Some(space) = self.current_space() else {
            return;
        };
        // Only fetch missing links in the path, especially on SSH.
        let dirs = dirs_to_reveal_file("", &path);
        let missing: Vec<_> = dirs
            .iter()
            .zip(dirs.iter().skip(1).chain([&path]))
            .filter(|(dir, child)| {
                !space
                    .files
                    .children
                    .get(*dir)
                    .is_some_and(|entries| entries.iter().any(|e| &e.path == *child))
            })
            .map(|(dir, _)| dir.clone())
            .collect();
        self.set_tool_tab(ToolKind::Files, cx);
        let generation = self.host_generation;
        let hidden = cx.global::<Prefs>().show_hidden_files;
        cx.spawn_in(window, async move |this, cx| {
            let mut loaded = Vec::new();
            let mut failure = None;
            for dir in missing {
                match backend.list(&dir, hidden).resolve().await {
                    Ok(listing) => loaded.push((dir, listing.entries)),
                    Err(error) => {
                        failure = Some((dir, error));
                        break;
                    }
                }
            }
            let _ = this.update_in(cx, |this, window, cx| {
                if this.host_generation != generation
                    || this.host.active_ws != ws
                    || !this.tool_visible
                    || this.tool_tab != ToolKind::Files
                    || this.current_file_path(cx).as_ref() != Some(&path)
                    || cx.global::<Prefs>().show_hidden_files != hidden
                {
                    return;
                }
                if let Some((dir, error)) = failure {
                    window.push_notification(
                        Notification::error(tr_args(
                            "无法列出 {path}：{error}",
                            &[("path", dir), ("error", error.to_string())],
                        )),
                        cx,
                    );
                    return;
                }
                let Some(space) = this.current_space_mut() else {
                    return;
                };
                for (dir, entries) in loaded {
                    space.files.insert_children(&dir, entries);
                }
                if space.files.reveal_file(&path) {
                    space.files.focus_handle.focus(window, cx);
                } else {
                    window.push_notification(
                        Notification::info(tr("当前文件已隐藏或不在文件树中")),
                        cx,
                    );
                }
                this.refresh_files_panel(cx);
                cx.notify();
            });
        })
        .detach();
    }

    /// Refresh the directory containing a newly created file, load any
    /// intermediate directories from a sub-path, then reveal and open it.
    pub(super) fn reload_dir_and_reveal_file(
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
        if let Some(space) = self.host.spaces.get_mut(ws_id) {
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
                if let Some(space) = this.host.spaces.get_mut(&ws_id) {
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

    pub(crate) fn collapse_files(&mut self, cx: &mut Context<Self>) {
        if let Some(space) = self.host.spaces.get_mut(&self.host.active_ws) {
            space.files.expanded.retain(String::is_empty);
            space.files.rebuild_rows();
            self.refresh_files_panel(cx);
        }
    }
    pub(super) fn files_tool_data(&self, space: &Space, cx: &mut Context<Self>) -> FilesToolData {
        FilesToolData {
            ws_id: self.host.active_ws.clone(),
            root: space.root_display(),
            root_label: space.files.root_label.clone(),
            rows: space.files.rows.clone(),
            selected_paths: Arc::new(space.files.selected_paths()),
            comparison_paths: space.files.comparison_paths(),
            scroll_handle: space.files.scroll_handle.clone(),
            focus_handle: space.files.focus_handle.clone(),
            clipboard: self.host.file_clipboard.clone(),
            remote: space.is_remote(),
            git: space.git.file_badges(),
            show_hidden: cx.global::<Prefs>().show_hidden_files,
        }
    }

    // Both file views can display the tree when the search query is empty.
    pub(super) fn refresh_files_panel(&mut self, cx: &mut Context<Self>) {
        let files = self
            .current_space()
            .map(|space| self.files_tool_data(space, cx));
        for kind in [ToolKind::Files, ToolKind::Search] {
            if let Some(panel) = self.tool_panels.get(kind.index()) {
                panel.update(cx, |panel, cx| match &files {
                    Some(data) => panel.set_files(data.clone(), cx),
                    None => panel.clear(cx),
                });
            }
        }
    }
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
    fn tree_starts_with_root_children_and_only_folders_collapse(cx: &mut TestAppContext) {
        let mut tree = cx.update(|cx| {
            gpui_kit::init(cx);
            FileTree::new(cx, "root".into(), "/workspace", false)
        });
        tree.insert_children("", vec![dir_entry("src")]);
        tree.rebuild_rows();

        assert_eq!(tree.rows.len(), 1);
        assert_eq!(tree.rows[0].relative_path, "src");
        assert_eq!(tree.rows[0].depth, 0);
        assert_eq!(tree.toggle_directory(""), None);
        tree.insert_children("src", vec![file_entry("src/main.rs")]);
        assert_eq!(tree.toggle_directory("src"), Some(true));
        assert_eq!(tree.rows[1].relative_path, "src/main.rs");
        assert_eq!(tree.rows[1].depth, 1);
        assert_eq!(tree.toggle_directory("src"), Some(false));
        assert_eq!(tree.rows.len(), 1);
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
