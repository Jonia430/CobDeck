//! Sidebar drop previews, manual ordering and per-host reorder operations.
use cob_workspace::{SidebarNode, WorkspaceSet};
use gpui_kit::{App, Context};
use std::collections::HashSet;

use super::{
    DeckApp, SessionKey, SessionSidebarItem, SessionSortMode, SidebarDropTarget, SidebarRowDrag,
    SidebarRowPreview, SidebarRowTarget,
};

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
pub(super) fn session_workspace_ids(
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
pub(super) fn sort_session_rows<T>(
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

impl DeckApp {
    pub(super) fn set_sidebar_drop_target(
        &mut self,
        target: Option<SidebarDropTarget>,
        cx: &mut Context<Self>,
    ) {
        if self.sidebar_drop_target != target {
            self.sidebar_drop_target = target;
            cx.notify();
        }
    }

    pub(super) fn sidebar_row_preview_for(
        &self,
        target: &SidebarRowTarget,
        cx: &App,
    ) -> SidebarRowPreview {
        if cx.has_active_drag() {
            sidebar_row_preview(self.sidebar_drop_target.as_ref(), target)
        } else {
            SidebarRowPreview::default()
        }
    }

    pub(in crate::app) fn workspaces_on_host(
        &self,
        host_id: Option<&str>,
    ) -> Option<&WorkspaceSet> {
        match host_id {
            None => Some(&self.host.workspaces),
            Some(host_id) if self.active_host_id().as_deref() == Some(host_id) => {
                Some(&self.host.workspaces)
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
            if !update(&mut self.host.workspaces) {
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

    pub(super) fn move_workspace_to_top_level_on_host(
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

    pub(super) fn toggle_session_sort_mode(&mut self, cx: &mut Context<Self>) {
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
        let workspace_ids: Vec<String> = self.host
            .workspaces
            .workspaces()
            .iter()
            .map(|workspace| workspace.id.clone())
            .collect();
        let mut changed = false;
        for workspace_id in workspace_ids {
            let Some(old_order) = self.host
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
                self.host.workspaces.set_session_order(&workspace_id, next);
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
        let sessions = self.session_sidebar_rows_for_mode(SessionSortMode::Default, cx);
        let mut keys: Vec<SessionKey> = sessions.rows.iter().map(SessionSidebarItem::key).collect();
        let source = SessionKey::new(workspace_id, pane_id);
        let target = SessionKey::new(target_workspace_id, target_pane_id);
        if !move_session_key_order(&mut keys, &source, &target, after_target) {
            return false;
        }

        if self.sessions_show_all {
            let mut manual = keys.clone();
            for previous in &self.host.session_manual_order {
                if !manual.contains(previous) {
                    manual.push(previous.clone());
                }
            }
            let changed = self.sync_workspace_session_orders(&keys);
            self.host.session_manual_order = manual;
            if changed {
                self.save_workspaces();
            }
            cx.notify();
            return true;
        }

        let Some(old_order) = self.host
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
        if changed && !self.host.session_manual_order.is_empty() {
            replace_workspace_session_order(&mut self.host.session_manual_order, workspace_id, &next);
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

    pub(super) fn toggle_group_collapsed_on_host(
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
                let source = sessions.rows.iter().position(|item| {
                    &item.workspace_id == workspace_id && &item.pane_id == pane_id
                });
                let target = sessions.rows.iter().position(|item| {
                    &item.workspace_id == target_workspace && &item.pane_id == target_pane
                });
                sidebar_drag_prefers_after(source, target)
            }
            _ => false,
        }
    }

    pub(super) fn drop_sidebar_row(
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
}

#[cfg(test)]
mod tests {
    use super::{
        SessionKey, SessionSortMode, SidebarDropTarget, SidebarRowTarget, move_id_order,
        move_session_key_order, replace_workspace_session_order, session_workspace_ids,
        sidebar_drag_prefers_after, sidebar_row_preview, sort_session_rows,
    };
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
}
