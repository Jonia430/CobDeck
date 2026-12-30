//! Convert between live panes and stored workspace layouts. Keep preview tabs ephemeral.

use super::session::{
    master_record_restore, remote_pane_context_from, should_defer_remote_terminal,
};
use super::{DeckApp, PaneItem, PaneKind, Space, next_numbered_title};
use crate::i18n::tr;
use crate::layout_store::{
    LayoutStore, PaneKind as PersistedPaneKind, PaneRecord, WorkspaceLayout,
};
use cob_layout::{Layout, TabLayout};
use gpui_kit::prelude::*;
use gpui_kit::*;
use std::sync::atomic::{AtomicU64, Ordering};

static LAYOUT_ID_COUNTER: AtomicU64 = AtomicU64::new(1);

/// Layout written to disk excludes runtime preview tabs. Only pinned tabs and
/// regular terminal tabs are restored on the next launch; an unpinned preview
/// tab is ephemeral and must not come back as a regular tab.
pub(super) fn persisted_layout_without_preview_tabs(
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

impl DeckApp {
    pub(super) fn fresh_id(&self, prefix: char) -> String {
        let mut serial = LAYOUT_ID_COUNTER.fetch_add(1, Ordering::Relaxed);
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_millis();
        loop {
            let id = format!("{prefix}{now:x}_{serial:x}");
            let occupied = self.host.spaces.values().any(|space| {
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

    pub(super) fn restore_space_layout(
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
        let remote = self.host.remote.as_ref().map(|remote| {
            remote_pane_context_from(space, remote, &self.host.server_sessions, workspace_id)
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
                workspace_id,
                &pane_id,
                record,
                remote.clone(),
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
                Self::install_remote_terminal(space, pane_id.clone(), context, start, window, cx);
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

    pub(super) fn persist_layouts(&mut self, cx: &App) {
        // A window that just handed its host to another window has no paths
        // until the next host is installed.
        if self.host.layouts_path.as_os_str().is_empty() {
            return;
        }
        let mut workspaces = std::collections::BTreeMap::new();
        for (id, space) in &self.host.spaces {
            let layout = persisted_layout_without_preview_tabs(&space.layout, |tab_id| {
                space.is_preview_tab(tab_id)
            });
            let mut panes = std::collections::BTreeMap::new();
            for tab in &layout.tabs {
                for pane_id in tab.leaves() {
                    let record = if let Some(pane) = space.panes.get(pane_id) {
                        match &pane.kind {
                            PaneKind::Chat(chat) => {
                                let chat = chat.read(cx);
                                PaneRecord::chat(chat.title().to_string(), chat.record())
                            }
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
        if let Some(tree) = self.host.tree.as_mut() {
            for (id, layout) in &workspaces {
                tree.save(id, layout);
            }
        }
        self.host.layouts.update_open_workspaces(workspaces.clone());
        self.host.layouts.sidebar.width = self.sidebar_width;
        self.host.layouts.tool.width = self.tool_width;
        self.host.layouts.tool.visible = self.tool_visible;
        if !self.is_remote() {
            let ui = LayoutStore {
                sidebar: self.host.layouts.sidebar.clone(),
                tool: self.host.layouts.tool.clone(),
                ..Default::default()
            };
            if let Err(error) = ui.save(&self.host.layouts_path) {
                log::warn!("saving local dock preferences: {error}");
            }
            self.host.removed_layouts.clear();
            return;
        }
        match self.host.layouts.save_merged(
            &self.host.layouts_path,
            &workspaces,
            &self.host.removed_layouts,
        ) {
            Ok(()) => self.host.removed_layouts.clear(),
            Err(error) => log::warn!("1.0 layouts: save failed: {error}"),
        }
    }
}
