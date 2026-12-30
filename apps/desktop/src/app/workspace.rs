//! Workspace state, activation, group membership and window handover.

use super::host::HostState;
use super::prompt::PromptKind;
use super::{
    DeckApp, FileTree, GitInfo, PaneItem, PaneKind, PaneKindTag, PendingRemotePane, PreviewKind,
    RemoteBackendError, SearchState, SearchTrigger, new_search_input, subscribe_search_input,
    unix_now_secs,
};
use crate::backend::Backend;
use crate::diff_pane::DiffPane;
use crate::editor::EditorPane;
use crate::file_ops::FileUndo;
use crate::i18n::{tr, tr_args};
use crate::layout_store::{LayoutStore, PaneRecord};
use crate::prefs;
use crate::remote::RemoteWindow;
use crate::search_model::{SearchMode, SearchQueryOptions};
use crate::server_session::{ServerSessionKey, ServerSessionRegistry, ServerSessionScope};
use crate::terminal_pane::TerminalPane;
use cob_layout::{Layout, PaneNode, TabLayout};
use cob_workspace::WorkspaceSet;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::dialog::DialogFooter;
use gpui_kit::component::input::InputState;
use gpui_kit::component::label::Label;
use gpui_kit::component::notification::Notification;
use gpui_kit::component::{TitleBar, WindowExt as _};
use gpui_kit::prelude::*;
use gpui_kit::*;
use gpui_kit::{WindowBounds, WindowOptions};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::time::Duration;

/// What the terminal header's quick-open-workspace button does.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum WorkspaceAction {
    /// The folder is already the active workspace.
    Noop,
    /// An existing workspace has this root.
    Switch(String),
    /// No workspace has this root yet.
    Create,
}

/// Keep quick-open idempotent: never duplicate a workspace and do not churn
/// the active workspace when the pane is already sitting at its root.
pub(super) fn workspace_action(
    existing: Option<String>,
    active_id: Option<&str>,
) -> WorkspaceAction {
    match existing {
        Some(id) if Some(id.as_str()) == active_id => WorkspaceAction::Noop,
        Some(id) => WorkspaceAction::Switch(id),
        None => WorkspaceAction::Create,
    }
}

/// Quiet time after a workspace switch before its Git status is reloaded.
const WORKSPACE_GIT_REFRESH_DELAY: Duration = Duration::from_millis(150);
/// Quiet time after a workspace switch before `workspaces.json` is written.
const WORKSPACE_SAVE_DELAY: Duration = Duration::from_millis(400);

pub(super) struct Space {
    /// Workspace root. A remote root is kept as a string in
    /// [`Self::remote_root`]; this path is then display-only and must never be
    /// handed to a local filesystem or Git call.
    pub(super) root: PathBuf,
    pub(super) remote_root: Option<String>,
    /// ID in the host's UI workspace set. Server RPCs use the opened backend's ID.
    pub(super) workspace_id: String,
    pub(super) registry: ServerSessionRegistry,
    /// None until workspace.open returns on the active server connection.
    pub(super) backend: Option<Backend>,
    /// A Server connect is in flight; a second activation must not open one.
    pub(super) backend_connecting: bool,
    /// Last failure of a server-selected backend plan, shown on pending panes.
    pub(super) remote_backend_error: Option<RemoteBackendError>,
    pub(super) layout: Layout,
    pub(super) panes: HashMap<String, PaneItem>,
    /// The single, replaceable file preview tab for this workspace.
    /// Runtime-only: unpinned preview tabs are not written to `layouts.json`.
    pub(super) preview_file_tab_id: Option<String>,
    /// The single, replaceable diff/comparison preview tab for this workspace.
    /// Runtime-only: unpinned preview tabs are not written to `layouts.json`.
    pub(super) preview_diff_tab_id: Option<String>,
    /// Invalidates an earlier async file read when the user opens another file
    /// before it finishes.
    pub(super) preview_open_generation: u64,
    /// Editor and diff panes waiting for the workspace's Server backend before
    /// their remote content can be read.
    pub(super) pending_remote_panes: HashMap<String, PendingRemotePane>,
    /// Restored remote terminal records stay dormant until the user activates
    /// that pane. This avoids opening every saved shell after a reconnect.
    pub(super) deferred_remote_terminals: HashMap<String, PaneRecord>,
    pub(super) files: FileTree,
    pub(super) git: GitInfo,
    pub(super) search: SearchState,
    /// Per-workspace SEARCH query box so switching workspaces keeps each
    /// workspace's own query, mode, toggles and result set.
    pub(super) search_input: Entity<InputState>,
    _search_sub: Subscription,
    pub(super) search_mode: SearchMode,
    pub(super) search_options: SearchQueryOptions,
    /// Inverse of the file mutations made in this workspace, newest last.
    pub(super) undo: Vec<FileUndo>,
    /// A commit is in flight; the GIT panel disables its buttons.
    pub(super) git_committing: bool,
    pub(super) git_operation: Option<SharedString>,
    /// The last commit failure, kept until the next successful commit.
    pub(super) git_message_error: Option<SharedString>,
}

impl Space {
    pub(super) fn new(
        window: &mut Window,
        cx: &mut Context<DeckApp>,
        workspace_id: String,
        registry: ServerSessionRegistry,
        root: String,
        remote: bool,
    ) -> Self {
        let label = if remote {
            root.trim_end_matches('/').rsplit('/').next()
        } else {
            Path::new(&root).file_name().and_then(|name| name.to_str())
        };
        let root_label = label
            .filter(|name| !name.is_empty())
            .unwrap_or("workspace")
            .to_owned();
        let files = FileTree::new(cx, root_label.into(), root.clone(), remote);
        let (search_input, search_sub) = new_search_input(window, cx);
        Self {
            root: PathBuf::from(&root),
            remote_root: remote.then_some(root),
            workspace_id,
            registry,
            backend: None,
            backend_connecting: false,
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
            git_operation: None,
            git_message_error: None,
        }
    }

    pub(super) fn scope(&self, pane_id: &str) -> ServerSessionScope {
        ServerSessionScope {
            registry: self.registry.clone(),
            key: ServerSessionKey {
                workspace_id: self.workspace_id.clone(),
                pane_id: pane_id.to_string(),
            },
        }
    }

    pub(super) fn is_remote(&self) -> bool {
        self.remote_root.is_some()
    }

    pub(super) fn root_display(&self) -> String {
        self.remote_root
            .clone()
            .unwrap_or_else(|| self.root.display().to_string())
    }

    pub(super) fn backend(&self) -> Option<&Backend> {
        self.backend.as_ref()
    }

    pub(super) fn active_tab(&self) -> Option<&TabLayout> {
        self.layout.active()
    }

    pub(super) fn active_pane_id(&self) -> Option<&str> {
        self.active_tab()?.active_pane.as_deref()
    }

    pub(super) fn active_pane(&self) -> Option<&PaneItem> {
        self.active_pane_id().and_then(|id| self.panes.get(id))
    }

    pub(super) fn pane_in_tab(&self, tab: &TabLayout) -> Option<&PaneItem> {
        tab.active_pane.as_deref().and_then(|id| self.panes.get(id))
    }

    fn preview_tab_id(&self, kind: PreviewKind) -> Option<&str> {
        match kind {
            PreviewKind::File => self.preview_file_tab_id.as_deref(),
            PreviewKind::Diff => self.preview_diff_tab_id.as_deref(),
        }
    }

    pub(super) fn set_preview_tab_id(&mut self, kind: PreviewKind, tab_id: Option<String>) {
        match kind {
            PreviewKind::File => self.preview_file_tab_id = tab_id,
            PreviewKind::Diff => self.preview_diff_tab_id = tab_id,
        }
    }

    pub(super) fn clear_preview_tab(&mut self, tab_id: &str) {
        if self.preview_file_tab_id.as_deref() == Some(tab_id) {
            self.preview_file_tab_id = None;
        }
        if self.preview_diff_tab_id.as_deref() == Some(tab_id) {
            self.preview_diff_tab_id = None;
        }
    }

    pub(super) fn is_preview_tab(&self, tab_id: &str) -> bool {
        self.preview_file_tab_id.as_deref() == Some(tab_id)
            || self.preview_diff_tab_id.as_deref() == Some(tab_id)
    }

    pub(super) fn reusable_preview_tab_id(&self, kind: PreviewKind, cx: &App) -> Option<String> {
        let expected = kind.pane_tag();
        reusable_preview_tab_id(self.preview_tab_id(kind), &self.layout, |pane_id| {
            self.panes
                .get(pane_id)
                .is_some_and(|pane| pane.kind_tag() == expected && !pane.is_dirty(cx))
        })
        .map(str::to_string)
    }

    /// Keep the preview tab in place, but replace its one pane.
    pub(super) fn replace_preview_file_pane(
        &mut self,
        tab_id: &str,
        pane_id: &str,
        title: &str,
    ) -> bool {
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
    pub(super) fn insert_tab_after_same_kind(&mut self, tab: TabLayout, kind: PaneKindTag) -> bool {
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

pub(super) fn reusable_preview_tab_id<'a>(
    preview_tab_id: Option<&'a str>,
    layout: &'a Layout,
    is_reusable_pane: impl FnOnce(&str) -> bool,
) -> Option<&'a str> {
    let tab_id = preview_tab_id?;
    let tab = layout.tab(tab_id)?;
    let leaves = tab.leaves();
    (leaves.len() == 1 && is_reusable_pane(leaves[0])).then_some(tab_id)
}

pub(super) fn insertion_after_last<T: PartialEq>(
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

impl DeckApp {
    /// Write this window's workspace changes over a fresh read of the file.
    ///
    /// A second window (including one opened by "move to new window") keeps
    /// its own workspaces and groups because only the difference from
    /// `workspaces_baseline` is applied.
    pub(super) fn save_workspaces(&mut self) {
        self.workspace_save_pending = false;
        if self.host.workspaces_path.as_os_str().is_empty() {
            return;
        }
        match self
            .host
            .workspaces
            .save_merging(&self.host.workspaces_path, &self.host.workspaces_baseline)
        {
            Ok(()) => self.host.workspaces_baseline = self.host.workspaces.clone(),
            Err(error) => log::warn!("1.0 workspaces: save failed: {error}"),
        }
    }

    /// Toggle plain terminal sessions in one workspace's sidebar section.
    /// Agent sessions remain visible; the choice is persisted in
    /// `workspaces.json`.
    pub(super) fn toggle_workspace_terminals(&mut self, id: &str, cx: &mut Context<Self>) {
        let Some(show) = self
            .host
            .workspaces
            .get(id)
            .map(|workspace| workspace.show_terminals)
        else {
            return;
        };
        if !self.host.workspaces.set_show_terminals(id, !show) {
            return;
        }
        self.save_workspaces();
        cx.notify();
    }

    pub(super) fn activate_workspace(
        &mut self,
        id: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // Offline row clicks route through open_workspace_on_host for authentication.
        if id.is_empty() || (self.is_remote() && !self.remote_connected()) {
            return;
        }
        if self.await_tree(id, window, cx) {
            return;
        }
        if !self.host.workspaces.activate(id) {
            return;
        }
        let previous_ws = self.host.active_ws.clone();
        let now = unix_now_secs();
        // The workspace that was active until now was in use, so switching away
        // must not make it look idle since its original opening.
        if !previous_ws.is_empty() && previous_ws != id {
            self.host.workspaces.touch_opened(&previous_ws, now);
        }
        self.host.workspaces.mark_opened(id, now);
        if previous_ws != id
            && let Some(workspace) = self.host.workspaces.get(id).cloned()
        {
            self.remember_recent_workspace(&workspace);
        }
        self.stop_file_updates();
        self.host.active_ws = id.to_string();
        if previous_ws != self.host.active_ws {
            self.cancel_search();
        }
        // Clicking through workspaces must not fsync `workspaces.json` per
        // click; only the workspace the user settles on is written.
        self.schedule_workspace_save(cx);
        self.ensure_space(id, window, cx);
        if self.host.tree.is_some() {
            for pane_id in self.visible_pane_ids() {
                self.restore_deferred_remote_terminal(&pane_id, window, cx);
            }
        }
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
        // A previous Server handshake may have failed or been dropped while the
        // workspace was in the background; opening it retries the backend.
        if let Some(root) = self
            .current_space()
            .filter(|space| {
                space
                    .backend
                    .as_ref()
                    .is_none_or(|backend| backend.client().is_closed())
            })
            .map(Space::root_display)
        {
            let ws_id = self.host.active_ws.clone();
            self.connect_server_backend(ws_id, root, window, cx);
        }
        // The dock owns all file-system loading. Start listening before the
        // first listing so a write between the snapshot and the watcher
        // registration is still observed.
        if self.tool_visible {
            self.restart_file_updates(window, cx);
        }
        // The watcher only reports changes from this point on, so a tree that
        // was loaded before this workspace went to the background can be stale
        // from the time it was inactive. Re-list the root and loaded expansions
        // after registering the watcher so changes during the switch are still
        // observed.
        if self.tool_visible && (files_unloaded || previous_ws != self.host.active_ws) {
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
        if previous_ws != self.host.active_ws {
            self.start_search(SearchTrigger::Immediate, cx);
        }
        cx.notify();
    }

    /// Refresh the active workspace's idle-retention timestamp.
    pub(super) fn touch_active_workspace(&mut self) -> bool {
        if self.host.active_ws.is_empty() {
            return false;
        }
        self.host
            .workspaces
            .touch_opened(&self.host.active_ws, unix_now_secs())
    }

    /// Persist the active workspace once switching has settled. Any other
    /// save in between already wrote the same state, so a late one is a
    /// harmless rewrite.
    pub(super) fn schedule_workspace_save(&mut self, cx: &mut Context<Self>) {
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

    fn ensure_space(&mut self, id: &str, window: &mut Window, cx: &mut Context<Self>) {
        if self.host.spaces.contains_key(id) {
            return;
        }
        if self.is_remote() && !self.remote_connected() {
            return;
        }
        let Some(workspace) = self.host.workspaces.get(id) else {
            return;
        };
        if workspace.is_remote() != self.is_remote() {
            return;
        }
        let root = workspace.root_display();
        let mut space = Space::new(
            window,
            cx,
            id.to_owned(),
            self.host.server_sessions.clone(),
            root.clone(),
            self.is_remote(),
        );
        if let Some(stored) = self.host.layouts.workspaces.get(id).cloned() {
            self.restore_space_layout(&mut space, id, stored, window, cx);
        }
        self.host.spaces.insert(id.to_string(), space);
        self.connect_server_backend(id.to_string(), root, window, cx);
    }

    pub(super) fn current_space(&self) -> Option<&Space> {
        self.host.spaces.get(&self.host.active_ws)
    }

    pub(super) fn current_space_mut(&mut self) -> Option<&mut Space> {
        self.host.spaces.get_mut(&self.host.active_ws)
    }

    pub(super) fn begin_rename_workspace(
        &mut self,
        id: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(name) = self
            .host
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

    pub(super) fn begin_new_group(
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

    pub(super) fn begin_rename_group(
        &mut self,
        id: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(name) = self
            .host
            .workspaces
            .group(id)
            .map(|group| group.name.clone())
        else {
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

    pub(super) fn dissolve_group(&mut self, id: &str, cx: &mut Context<Self>) {
        if !self.host.workspaces.dissolve_group(id) {
            return;
        }
        self.save_workspaces();
        self.refresh_tool_panels(cx);
        cx.notify();
    }

    pub(super) fn move_workspace_to_group(
        &mut self,
        id: &str,
        group_id: &str,
        cx: &mut Context<Self>,
    ) {
        if !self.host.workspaces.move_workspace_into_group(id, group_id) {
            return;
        }
        self.save_workspaces();
        self.refresh_tool_panels(cx);
        cx.notify();
    }

    pub(super) fn move_workspace_out_of_group(&mut self, id: &str, cx: &mut Context<Self>) {
        if !self.host.workspaces.move_workspace_to_top_level(id) {
            return;
        }
        self.save_workspaces();
        self.refresh_tool_panels(cx);
        cx.notify();
    }

    pub(super) fn open_add_workspace_in_group(
        &mut self,
        group_id: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.open_add_workspace(window, cx);
        if let Some(host) = self.active_host_id()
            && let Some(picker) = &mut self.workspace_picker
        {
            picker.group = Some((host, group_id.to_string()));
        }
    }

    pub(super) fn request_remove_workspace(
        &mut self,
        id: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(name) = self
            .host
            .workspaces
            .get(id)
            .map(|workspace| workspace.name.clone())
        else {
            return;
        };
        // A background workspace keeps its live buffers in `spaces`, so the
        // guard covers every open editor, not only the visible tab.
        if self
            .host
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
                        "删除「{name}」？将终止该工作区的全部会话并删除布局，保留磁盘文件。",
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

    /// Detach the workspace while preserving its server layout and sessions.
    pub(super) fn close_workspace(
        &mut self,
        id: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.host.workspaces.get(id).is_none() {
            return;
        }
        if self
            .host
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
        let was_active = self.host.active_ws == id;
        if was_active {
            // The workspace was in use until the moment it was closed.
            self.host.workspaces.mark_opened(id, now);
        }
        self.persist_layouts(cx);
        if let Some(space) = self.host.spaces.remove(id) {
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
        if let Some(tree) = self.host.tree.as_mut() {
            tree.detach(id);
        }
        if let Some(host) = self.active_host_id() {
            self.drop_workspace_pane_docks(&host, id);
        }
        if was_active {
            self.cancel_search();
            self.stop_file_updates();
            self.host.active_ws.clear();
        }
        self.host.workspaces.set_closed(id, true);
        self.save_workspaces();
        if was_active {
            let next = self
                .host
                .workspaces
                .workspaces()
                .iter()
                .find(|workspace| {
                    workspace.id != id
                        && !workspace.is_closed()
                        && !self.host.hidden_workspaces.contains(&workspace.id)
                })
                .map(|workspace| workspace.id.clone());
            if let Some(next) = next {
                self.activate_workspace(&next, window, cx);
            }
        }
        self.persist_layouts(cx);
        self.refresh_tool_panels(cx);
        self.reconcile_marks(cx);
        self.sync_pane_visibility(cx);
        cx.notify();
    }

    pub(super) fn remove_workspace_now(
        &mut self,
        id: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let host_id = self.active_host_id().unwrap_or_else(|| "local".to_string());
        let was_active = self.host.active_ws == id;
        if self.host.workspaces.remove(id).is_none() {
            return;
        }
        if was_active {
            self.cancel_search();
            self.stop_file_updates();
            self.host.active_ws.clear();
        }
        let mut deferred_ids = Vec::new();
        if let Some(space) = self.host.spaces.remove(id) {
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
        self.host.server_sessions.remove_workspace(id);
        if let Some(tree) = self.host.tree.as_mut() {
            tree.delete(id);
        }
        self.close_server_sessions_by_id(deferred_ids);
        self.drop_workspace_pane_docks(&host_id, id);
        self.host.layouts.workspaces.remove(id);
        self.host.removed_layouts.push(id.to_string());
        self.save_workspaces();
        if was_active {
            let next = self
                .host
                .workspaces
                .workspaces()
                .iter()
                .find(|workspace| {
                    !workspace.is_closed() && !self.host.hidden_workspaces.contains(&workspace.id)
                })
                .map(|workspace| workspace.id.clone());
            if let Some(next) = next {
                self.activate_workspace(&next, window, cx);
            }
        }
        self.persist_layouts(cx);
        self.refresh_tool_panels(cx);
        cx.notify();
    }

    pub(super) fn workspace_backend(&self, ws_id: &str) -> Option<Backend> {
        self.host
            .spaces
            .get(ws_id)
            .and_then(Space::backend)
            .cloned()
    }

    pub(super) fn workspace_is_remote(&self, ws_id: &str) -> bool {
        self.host.spaces.get(ws_id).is_some_and(Space::is_remote)
    }

    pub(super) fn finish_add_workspace(
        &mut self,
        workspace: cob_workspace::Workspace,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let id = workspace.id.clone();
        if self.host.active_ws == id {
            self.remember_recent_workspace(&workspace);
        }
        // A workspace created from a group's row joins it only on its original host.
        self.host.hidden_workspaces.remove(&id);
        if let Some((host, group)) = self.workspace_picker.as_mut().and_then(|p| p.group.take())
            && self.active_host_id().as_deref() == Some(&host)
        {
            self.host.workspaces.move_workspace_into_group(&id, &group);
        }
        self.save_workspaces();
        self.close_overlays(window, cx);
        self.activate_workspace(&id, window, cx);
        self.request_tree_workspace(&id);
    }

    pub(super) fn workspace_add_failed(
        &mut self,
        error: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        window.push_notification(
            Notification::error(tr_args("无法添加工作区：{error}", &[("error", error)])),
            cx,
        );
    }

    /// Open the workspace rooted at this terminal's live directory, or switch
    /// to it when it is already open. This is the same action as the 0.1 pane
    /// header button: a folder that is already active is a no-op.
    pub(super) fn open_workspace_at_pane(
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
                .host
                .workspaces
                .find_remote(root)
                .map(|workspace| workspace.id.clone()),
            None => self
                .host
                .workspaces
                .find_projected_local(&cwd)
                .map(|workspace| workspace.id.clone()),
        };
        match workspace_action(existing.clone(), self.host.workspaces.active_id()) {
            WorkspaceAction::Noop => {
                if let Some(workspace) = existing
                    .as_deref()
                    .and_then(|id| self.host.workspaces.get(id))
                    .cloned()
                {
                    self.remember_recent_workspace(&workspace);
                }
            }
            WorkspaceAction::Switch(id) => {
                self.activate_workspace(&id, window, cx);
            }
            WorkspaceAction::Create => {
                self.open_workspace_path(cwd.display().to_string(), window, cx);
            }
        }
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
        let mut host = HostState::from_disk(workspaces, layouts, workspaces_path, layouts_path);
        host.remote = remote;
        let mut app = Self::assemble(window, cx, host);
        app.host.server_sessions = server_sessions;
        // This window lists only the workspace it received; the rest of the
        // shared registry is hidden from its sidebar but stays in its set so
        // the merge never deletes them.
        app.host.hidden_workspaces = hidden;
        app.host.active_ws = space_id.clone();
        app.host.spaces.insert(space_id.clone(), space);
        if !app.is_remote() {
            app.local_host = Some(crate::local_server::LocalHost::for_app(cx));
            app.connect_local_server(&space_id, window, cx);
        }
        if let Some(space) = app.host.spaces.get_mut(&space_id) {
            // An in-flight workspace.open callback belongs to the old window.
            space.backend_connecting = false;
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
            app.restart_file_updates(window, cx);
            app.reload_files(window, cx);
            app.refresh_git(cx);
        }
        app.focus_active_tab(window, cx);
        app.record_last_session();
        app
    }

    /// Remove a workspace for transfer to another window, stopping any search
    /// that belonged to it before its state leaves this app context.
    pub(super) fn detach_space_for_handover(&mut self, id: &str) -> Option<Space> {
        let host_id = self.active_host_id().unwrap_or_else(|| "local".to_string());
        if self.host.active_ws == id {
            self.cancel_search();
        }
        let space = self.host.spaces.remove(id)?;
        // The destination window builds its own Dock panels. Keeping this
        // window's cached Dock would pin the transferred pane entities.
        self.drop_workspace_pane_docks(&host_id, id);
        Some(space)
    }

    /// Hand one workspace to a new window without restarting its shells: the
    /// live `Space` entities (and its dirty buffers) move to the new window,
    /// which adopts it as the active workspace.
    pub(super) fn pop_out_workspace(
        &mut self,
        id: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.is_remote() && !self.remote_connected() {
            return;
        }
        let visible = self
            .host
            .workspaces
            .workspaces()
            .iter()
            .filter(|workspace| {
                !workspace.is_closed() && !self.host.hidden_workspaces.contains(&workspace.id)
            })
            .count();
        if visible <= 1 {
            window.push_notification(Notification::error(tr("至少保留一个工作区")), cx);
            return;
        }
        self.ensure_space(id, window, cx);
        // Queue the current split and hand the live view to the new window.
        self.persist_layouts(cx);
        let Some(space) = self.detach_space_for_handover(id) else {
            return;
        };
        let mut handed = self.host.workspaces.clone();
        if !handed.activate(id) {
            self.host.spaces.insert(id.to_string(), space);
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
        let layouts = self.host.layouts.clone();
        let remote = self.host.remote.clone();
        let workspaces_path = self.host.workspaces_path.clone();
        let layouts_path = self.host.layouts_path.clone();
        let space_id = id.to_string();
        let registry = self.host.server_sessions.clone();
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
        let workspace_id = id.to_string();
        cx.spawn_in(window, async move |this, cx| match handle.await {
            Ok((handle, _)) => {
                let _ = this.update_in(cx, |this, window, cx| {
                    let _ = handle.update(cx, |_, window, _| window.activate_window());
                    this.host.hidden_workspaces.insert(workspace_id.clone());
                    if this.host.active_ws == workspace_id {
                        let next = this
                            .host
                            .workspaces
                            .workspaces()
                            .iter()
                            .find(|workspace| !this.host.hidden_workspaces.contains(&workspace.id))
                            .map(|workspace| workspace.id.clone());
                        if let Some(next) = next {
                            this.activate_workspace(&next, window, cx);
                        }
                    }
                    this.persist_layouts(cx);
                    this.refresh_tool_panels(cx);
                    cx.notify();
                });
            }
            Err(_error) => {
                let _ = this.update_in(cx, |this, window, cx| {
                    if let Some(space) = slot.borrow_mut().take() {
                        this.host.spaces.insert(workspace_id, space);
                    }
                    window.push_notification(
                        Notification::error(tr("无法打开新窗口，工作区保留在当前窗口")),
                        cx,
                    );
                });
            }
        })
        .detach();
    }

    /// Re-create the per-entity subscriptions a moved `Space` used to have in
    /// the old window's context. The entities themselves are untouched.
    pub(super) fn resubscribe_space(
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
        for pane in space.panes.values_mut() {
            if let PaneKind::Chat(chat) = &pane.kind {
                pane._sub = Some(Self::chat_subscription(chat, window, cx));
            }
        }
        let editors: Vec<(String, Entity<EditorPane>)> = space
            .panes
            .iter()
            .filter(|(_, pane)| pane.diff().is_none())
            .filter_map(|(pane_id, pane)| {
                pane.editor(cx)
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
}
