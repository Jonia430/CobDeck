//! Live pane types, splits, activation, focus and dock layout callbacks.

use super::prompt::PromptKind;
use super::{DeckApp, Space, deferred_remote_title, remote_pane_context_from};
use crate::chat_pane::ChatPane;
use crate::diff_pane::DiffPane;
use crate::editor::EditorPane;
use crate::file_ops::{FileDrag, dropped_path_line, shell_kind_for};
use crate::i18n::tr;
use crate::pane_dock::{PaneDockContent, PaneDockLab, PaneDockSeed, PaneDockSnapshot};
use crate::server_session::ServerSessionKey;
use crate::terminal_pane::TerminalPane;
use cob_layout::{PaneNode, SplitDirection};
use gpui_kit::assets::IconName;
use gpui_kit::component::notification::Notification;
use gpui_kit::component::WindowExt as _;
use gpui_kit::prelude::*;
use gpui_kit::*;
use std::collections::HashSet;
use std::path::PathBuf;
use std::time::{Duration, Instant};

pub(super) enum PaneKind {
    Terminal(Entity<TerminalPane>),
    Chat(Entity<ChatPane>),
    Editor(Entity<EditorPane>),
    Diff(Entity<DiffPane>),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum PaneKindTag {
    Terminal,
    Chat,
    Editor,
    Diff,
}

/// Preview slots are tracked per kind so switching among files does not
/// replace an open diff preview and vice versa.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum PreviewKind {
    File,
    Diff,
}

impl PreviewKind {
    pub(super) fn for_tag(tag: PaneKindTag) -> Option<Self> {
        match tag {
            PaneKindTag::Editor => Some(Self::File),
            PaneKindTag::Diff => Some(Self::Diff),
            PaneKindTag::Terminal | PaneKindTag::Chat => None,
        }
    }

    pub(super) fn pane_tag(self) -> PaneKindTag {
        match self {
            Self::File => PaneKindTag::Editor,
            Self::Diff => PaneKindTag::Diff,
        }
    }
}

pub(super) struct PaneItem {
    pub(super) kind: PaneKind,
    pub(super) _sub: Option<Subscription>,
}

impl PaneItem {
    pub(super) fn title(&self, cx: &App) -> SharedString {
        match &self.kind {
            PaneKind::Terminal(pane) => pane.read(cx).title(),
            PaneKind::Chat(chat) => chat.read(cx).title(),
            PaneKind::Editor(editor) => editor.read(cx).title(),
            PaneKind::Diff(diff) => diff.read(cx).title(),
        }
    }

    pub(super) fn icon(&self) -> IconName {
        match self.kind {
            PaneKind::Terminal(_) => IconName::SquareTerminal,
            PaneKind::Chat(_) => IconName::Bot,
            PaneKind::Editor(_) => IconName::FileText,
            PaneKind::Diff(_) => IconName::GitBranch,
        }
    }

    pub(super) fn kind_tag(&self) -> PaneKindTag {
        match self.kind {
            PaneKind::Terminal(_) => PaneKindTag::Terminal,
            PaneKind::Chat(_) => PaneKindTag::Chat,
            PaneKind::Editor(_) => PaneKindTag::Editor,
            PaneKind::Diff(_) => PaneKindTag::Diff,
        }
    }

    pub(super) fn terminal(&self) -> Option<&Entity<TerminalPane>> {
        match &self.kind {
            PaneKind::Terminal(pane) => Some(pane),
            _ => None,
        }
    }

    pub(super) fn chat(&self) -> Option<&Entity<ChatPane>> {
        match &self.kind {
            PaneKind::Chat(chat) => Some(chat),
            _ => None,
        }
    }

    pub(super) fn is_session(&self) -> bool {
        matches!(self.kind, PaneKind::Terminal(_) | PaneKind::Chat(_))
    }

    pub(super) fn session_status(&self, cx: &App) -> Option<crate::terminal_pane::PaneStatus> {
        match &self.kind {
            PaneKind::Terminal(pane) => Some(pane.read(cx).status()),
            PaneKind::Chat(chat) => Some(chat.read(cx).status()),
            _ => None,
        }
    }

    pub(super) fn editor<'a>(&'a self, cx: &'a App) -> Option<&'a Entity<EditorPane>> {
        match &self.kind {
            PaneKind::Editor(editor) => Some(editor),
            PaneKind::Diff(diff) => diff.read(cx).editor(),
            _ => None,
        }
    }

    pub(super) fn diff(&self) -> Option<&Entity<DiffPane>> {
        match &self.kind {
            PaneKind::Diff(diff) => Some(diff),
            _ => None,
        }
    }

    pub(super) fn is_file(&self) -> bool {
        matches!(self.kind, PaneKind::Editor(_) | PaneKind::Diff(_))
    }

    pub(super) fn is_dirty(&self, cx: &App) -> bool {
        self.editor(cx)
            .is_some_and(|editor| editor.read(cx).is_dirty())
    }
}

/// Refresh the session actor's 2s drag-hold timeout well before it expires.
const PTY_DRAG_HOLD_REFRESH: Duration = Duration::from_millis(500);

pub(super) fn pane_dock_key(host_id: &str, workspace_id: &str, tab_id: &str) -> String {
    format!("{host_id}:{workspace_id}:{tab_id}")
}

impl DeckApp {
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

    pub(super) fn split_active(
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

    pub(super) fn split_pane(
        &mut self,
        tab_id: &str,
        pane_id: &str,
        direction: SplitDirection,
        new_first: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(cwd) = self.current_space().and_then(|space| {
            let pane = space.panes.get(pane_id)?;
            pane.terminal()
                .map(|terminal| terminal.read(cx).cwd_display())
                .or_else(|| pane.chat().map(|_| space.root_display()))
        }) else {
            return;
        };
        let remote = self.host.remote.clone();
        let registry = self.host.server_sessions.clone();
        let workspace_id = self.host.active_ws.clone();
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
            Self::install_remote_terminal(space, pane.clone(), context, start, window, cx);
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

    pub(super) fn drop_pane_dock(&mut self, host_id: &str, workspace_id: &str, tab_id: &str) {
        self.pane_docks
            .remove(&pane_dock_key(host_id, workspace_id, tab_id));
    }

    pub(super) fn drop_workspace_pane_docks(&mut self, host_id: &str, workspace_id: &str) {
        let prefix = format!("{host_id}:{workspace_id}:");
        self.pane_docks.retain(|key, _| !key.starts_with(&prefix));
    }

    pub(super) fn drop_host_pane_docks(&mut self, host_id: &str) {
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

    pub(super) fn activate_session_pane(
        &mut self,
        workspace_id: &str,
        tab_id: &str,
        pane_id: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.clear_pane_dock_zoom(workspace_id, tab_id, pane_id, window, cx);
        if self.host.active_ws != workspace_id {
            self.activate_workspace(workspace_id, window, cx);
        }
        self.activate_pane(tab_id, pane_id, window, cx);
    }

    pub(super) fn activate_pane(
        &mut self,
        tab_id: &str,
        pane_id: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let host_id = self.active_host_id();
        let workspace_id = self.host.active_ws.clone();
        self.restore_deferred_remote_terminal(pane_id, window, cx);
        let still_deferred = self
            .host
            .spaces
            .get(&workspace_id)
            .is_some_and(|space| space.deferred_remote_terminals.contains_key(pane_id));
        let Some(space) = self.current_space_mut() else {
            return;
        };
        if !space.layout.activate_tab(tab_id) || !space.layout.set_active_pane(tab_id, pane_id) {
            return;
        }
        if let Some(editor) = space
            .panes
            .get(pane_id)
            .and_then(|pane| pane.editor(cx))
            .cloned()
        {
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
            .host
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
        terminal.update(cx, |pane, _| pane.write_text(&line));
    }

    pub(super) fn focus_next_pane(
        &mut self,
        forward: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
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

    /// A remote terminal finished connecting. Move keyboard focus into its
    /// view only if it is still the active pane and the user has not moved
    /// focus to another control since asking to connect.
    pub(super) fn focus_connected_terminal(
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
    pub(super) fn focus_active_tab(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(pane) = self.current_space().and_then(Space::active_pane) else {
            self.root_focus.focus(window, cx);
            return;
        };
        match &pane.kind {
            PaneKind::Chat(chat) => chat.update(cx, |chat, cx| chat.focus(window, cx)),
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

    /// The panes painted right now: the active tab's leaves, or only the
    /// zoomed pane when one fills the tab.
    pub(super) fn visible_pane_ids(&self) -> HashSet<String> {
        let Some(tab) = self.current_space().and_then(Space::active_tab) else {
            return HashSet::new();
        };
        if let Some(zoomed) = tab.zoomed_pane() {
            return std::iter::once(zoomed.to_string()).collect();
        }
        tab.leaves().into_iter().map(str::to_string).collect()
    }

    pub(super) fn pane_is_visible(&self, pane_id: &str) -> bool {
        self.visible_pane_ids().contains(pane_id)
    }

    /// Tell every session what is on screen. A hidden pane stops building
    /// frames; a visible one acknowledges its finished turn. Called whenever
    /// the active workspace, tab, zoom or pane set changes.
    pub(super) fn sync_pane_visibility(&mut self, cx: &mut Context<Self>) {
        let active = self.host.active_ws.clone();
        let visible = self.visible_pane_ids();
        for (ws_id, space) in &self.host.spaces {
            for (pane_id, pane) in &space.panes {
                let shown = ws_id == &active && visible.contains(pane_id);
                if let Some(chat) = pane.chat() {
                    chat.update(cx, |chat, cx| chat.set_visible(shown, cx));
                }
                let Some(terminal) = pane.terminal() else {
                    continue;
                };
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
    pub(super) fn sync_pty_resize_hold(&mut self, held: bool, cx: &App) {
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

        for space in self.host.spaces.values() {
            for pane in space.panes.values().filter_map(PaneItem::terminal) {
                pane.read(cx).hold_pty(held);
            }
        }
    }

    pub(super) fn pane_dock_area(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let host_id = self.active_host_id().unwrap_or_else(|| "local".to_string());
        let active_ws = self.host.active_ws.clone();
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
                    Some(PaneKind::Chat(chat)) => PaneDockContent::Chat(chat.clone()),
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
        self.tab_drop_area(area, cx)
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

    pub(super) fn toggle_terminal_line_timestamps(
        &mut self,
        pane_id: &str,
        cx: &mut Context<Self>,
    ) {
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

    pub(super) fn toggle_pane_zoom(&mut self, tab_id: &str, pane_id: &str, cx: &mut Context<Self>) {
        let Some(space) = self.current_space_mut() else {
            return;
        };
        if space.layout.toggle_zoom(tab_id, pane_id) || space.layout.tab(tab_id).is_some() {
            self.sync_pane_visibility(cx);
            self.persist_layouts(cx);
            cx.notify();
        }
    }
}
