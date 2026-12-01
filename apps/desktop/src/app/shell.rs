//! Application shell rendering: sidebar, tab bar, panes and title bar.
//!
//! Child module of `app`. Methods were moved out of `app.rs` mechanically and
//! still take `CobDeckApp`; they share the state defined in the parent module.

use super::pane_icons::{
    NEW_WORKSPACE_ICON, SIDEBAR_COLLAPSE_ICON, SIDEBAR_EXPAND_ICON, SPLIT_COLUMN_ICON,
    SPLIT_ROW_ICON, SvgPathCommand, TIP_ICON, TITLEBAR_CLOSE_ICON, TITLEBAR_MAXIMIZE_ICON,
    TITLEBAR_MINIMIZE_ICON, TITLEBAR_RESTORE_ICON, WORKSPACE_ICON, ZOOM_IN_ICON, ZOOM_OUT_ICON,
    pane_icon, svg_path_icon, svg_path_stroke_icon,
};
use super::*;
use crate::ui::motion::StatusMotion;
use crate::ui::status_mark::StatusMarkSpec;

/// Horizontal chrome inside a workspace row: the row's outer margins, inner
/// padding, status dot, count badge and three inter-item gaps. The nested
/// host indent is accounted for separately.
const WORKSPACE_ROW_CHROME_WIDTH: f32 = 82.0;
const WORKSPACE_HOST_INDENT: f32 = 16.0;
/// Left padding of a workspace row before its status dot.
const WORKSPACE_ROW_PADDING_LEFT: f32 = 10.0;
/// Left padding of a group row. Its dot comes after the disclosure chevron
/// (`kit::disclosure`, 12 px) and the row's `gap_2` (8 px).
const GROUP_ROW_PADDING_LEFT: f32 = 8.0;
const GROUP_DISCLOSURE_WIDTH: f32 = 12.0;
const ROW_GAP: f32 = 8.0;
/// Extra indent for the rows inside a group, so a member's status dot and
/// name line up with the group's own dot and name instead of sitting to the
/// left of them.
const GROUP_MEMBER_INDENT: f32 =
    GROUP_ROW_PADDING_LEFT + GROUP_DISCLOSURE_WIDTH + ROW_GAP - WORKSPACE_ROW_PADDING_LEFT;
/// Keep at least a short workspace name visible when a long tag uses the
/// remaining width.
const WORKSPACE_NAME_MIN_WIDTH: f32 = 48.0;
const WORKSPACE_TAG_MIN_WIDTH: f32 = 48.0;

/// A tag normally keeps its intrinsic width. A long tag is capped by the live
/// sidebar width so widening the workspace column reveals more of it while
/// still leaving room for the workspace name and row controls.
fn workspace_tag_width_limit(sidebar_width: f32, nested_under_host: bool) -> f32 {
    let fixed = WORKSPACE_ROW_CHROME_WIDTH
        + WORKSPACE_NAME_MIN_WIDTH
        + if nested_under_host {
            WORKSPACE_HOST_INDENT
        } else {
            0.0
        };
    (sidebar_width - fixed).max(WORKSPACE_TAG_MIN_WIDTH)
}

/// A tab's status colour and motion. Attention is red and steady, a
/// finished-and-unread result is steady green, a working tab pulses yellow,
/// and a quiet tab (no agent, or an idle agent with nothing unread) uses the
/// muted marker. A finished result outranks a working sibling because it is
/// waiting to be read. Pure so the precedence and the one blinking rule are
/// testable without a window.
pub(super) fn tab_indicator(
    attention: bool,
    working: bool,
    blinking: bool,
    finished: bool,
    panes: usize,
    exited: usize,
) -> (theme::Tone, StatusMotion) {
    let tone = if attention {
        theme::Tone::Danger
    } else if finished {
        theme::Tone::Success
    } else if working {
        theme::Tone::Warn
    } else if panes > 0 && exited == panes {
        theme::Tone::Danger
    } else {
        theme::Tone::Muted
    };
    // Only the working tone may blink; a green finished mark must stay steady
    // even when a sibling pane is still working.
    let motion = if tone == theme::Tone::Warn && tab_indicator_blinks(attention, blinking) {
        StatusMotion::WORKING
    } else {
        StatusMotion::Steady
    };
    (tone, motion)
}

fn sidebar_targets_match(left: &SidebarDropTarget, right: &SidebarDropTarget) -> bool {
    match (left, right) {
        (SidebarDropTarget::Host { id: left, .. }, SidebarDropTarget::Host { id: right, .. }) => {
            left == right
        }
        (
            SidebarDropTarget::Workspace {
                host: left_host,
                id: left,
                ..
            },
            SidebarDropTarget::Workspace {
                host: right_host,
                id: right,
                ..
            },
        ) => left_host == right_host && left == right,
        (
            SidebarDropTarget::Group {
                host: left_host,
                id: left,
            },
            SidebarDropTarget::Group {
                host: right_host,
                id: right,
            },
        ) => left_host == right_host && left == right,
        (
            SidebarDropTarget::GroupOrder {
                host: left_host,
                id: left,
                ..
            },
            SidebarDropTarget::GroupOrder {
                host: right_host,
                id: right,
                ..
            },
        ) => left_host == right_host && left == right,
        (
            SidebarDropTarget::Session {
                workspace_id: left_workspace,
                pane_id: left,
                ..
            },
            SidebarDropTarget::Session {
                workspace_id: right_workspace,
                pane_id: right,
                ..
            },
        ) => left_workspace == right_workspace && left == right,
        _ => false,
    }
}

fn sidebar_target_with_after(target: SidebarDropTarget, after_target: bool) -> SidebarDropTarget {
    match target {
        SidebarDropTarget::Host { id, .. } => SidebarDropTarget::Host { id, after_target },
        SidebarDropTarget::Workspace { host, id, .. } => SidebarDropTarget::Workspace {
            host,
            id,
            after_target,
        },
        // A group row always appends the dragged workspace; it has no
        // before/after edge.
        SidebarDropTarget::Group { host, id } => SidebarDropTarget::Group { host, id },
        SidebarDropTarget::GroupOrder {
            host,
            id,
            after_target: _,
        } => SidebarDropTarget::GroupOrder {
            host,
            id,
            after_target,
        },
        SidebarDropTarget::Session {
            workspace_id,
            pane_id,
            ..
        } => SidebarDropTarget::Session {
            workspace_id,
            pane_id,
            after_target,
        },
    }
}

impl CobDeckApp {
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

    fn clear_sidebar_drop_target_for(
        &mut self,
        target: &SidebarDropTarget,
        cx: &mut Context<Self>,
    ) {
        if self
            .sidebar_drop_target
            .as_ref()
            .is_some_and(|current| sidebar_targets_match(current, target))
        {
            self.set_sidebar_drop_target(None, cx);
        }
    }

    /// Drop a group-order insertion preview. A group dragged over a row that
    /// does not accept groups (a workspace, host or session row) must not leave
    /// the previous group's insertion line painted.
    fn clear_group_order_preview(&mut self, cx: &mut Context<Self>) {
        if matches!(
            self.sidebar_drop_target,
            Some(SidebarDropTarget::GroupOrder { .. })
        ) {
            self.set_sidebar_drop_target(None, cx);
        }
    }

    fn drop_sidebar_drag_on(
        &mut self,
        drag: &SidebarDragItem,
        target: SidebarDropTarget,
        cx: &mut Context<Self>,
    ) {
        let target = self
            .sidebar_drop_target
            .take()
            .filter(|preview| sidebar_targets_match(preview, &target))
            .unwrap_or_else(|| {
                let after_target = self.fallback_sidebar_drop_after(drag, &target);
                sidebar_target_with_after(target, after_target)
            });
        match (drag, &target) {
            (
                SidebarDragItem::Host { id, .. },
                SidebarDropTarget::Host {
                    id: target_id,
                    after_target,
                },
            ) => {
                self.move_host_order(id, target_id, *after_target);
            }
            (
                SidebarDragItem::Workspace { host, id, .. },
                SidebarDropTarget::Workspace {
                    host: target_host,
                    id: target_id,
                    after_target,
                },
            ) if host == target_host => {
                self.move_workspace_on_host(host.as_deref(), id, target_id, *after_target);
            }
            (
                SidebarDragItem::Workspace { host, id, .. },
                SidebarDropTarget::Group {
                    host: target_host,
                    id: group_id,
                },
            ) if host == target_host => {
                self.move_workspace_into_group_on_host(host.as_deref(), id, group_id, cx);
            }
            (
                SidebarDragItem::Group { host, id, .. },
                SidebarDropTarget::GroupOrder {
                    host: target_host,
                    id: target_id,
                    after_target,
                },
            ) if host == target_host => {
                self.move_group_on_host(host.as_deref(), id, target_id, *after_target, cx);
            }
            (
                SidebarDragItem::Session {
                    workspace_id,
                    pane_id,
                    ..
                },
                SidebarDropTarget::Session {
                    workspace_id: target_workspace,
                    pane_id: target_pane,
                    after_target,
                },
            ) if workspace_id == target_workspace => {
                self.move_sidebar_session(workspace_id, pane_id, target_pane, *after_target);
            }
            _ => {}
        }
        cx.notify();
    }

    /// A row remains a complete drop target even when GPUI sends the release
    /// before a drag-move frame has painted the insertion preview. In that
    /// case, use drag direction: moving down inserts after the target row,
    /// moving up inserts before it.
    fn fallback_sidebar_drop_after(
        &self,
        drag: &SidebarDragItem,
        target: &SidebarDropTarget,
    ) -> bool {
        match (drag, target) {
            (SidebarDragItem::Host { id, .. }, SidebarDropTarget::Host { id: target_id, .. }) => {
                let source = self.host_order.iter().position(|candidate| candidate == id);
                let target = self
                    .host_order
                    .iter()
                    .position(|candidate| candidate == target_id);
                drag_prefers_after(source, target)
            }
            (
                SidebarDragItem::Workspace { host, id, .. },
                SidebarDropTarget::Workspace {
                    host: target_host,
                    id: target_id,
                    ..
                },
            ) if host == target_host => {
                let workspaces = match host.as_deref() {
                    None => Some(&self.workspaces),
                    Some(host_id) if self.active_host_id().as_deref() == Some(host_id) => {
                        Some(&self.workspaces)
                    }
                    Some(host_id) => self.hosts.get(host_id).map(|slot| &slot.state.workspaces),
                };
                workspaces.is_some_and(|workspaces| {
                    let source = workspaces
                        .workspaces()
                        .iter()
                        .position(|candidate| &candidate.id == id);
                    let target = workspaces
                        .workspaces()
                        .iter()
                        .position(|candidate| &candidate.id == target_id);
                    drag_prefers_after(source, target)
                })
            }
            // A group row appends; there is no insertion edge to infer.
            (SidebarDragItem::Workspace { .. }, SidebarDropTarget::Group { .. }) => false,
            (
                SidebarDragItem::Group { host, id, .. },
                SidebarDropTarget::GroupOrder {
                    host: target_host,
                    id: target_id,
                    ..
                },
            ) if host == target_host => {
                self.workspaces_for_host(host.as_deref())
                    .is_some_and(|set| {
                        let groups: Vec<&str> = set
                            .sidebar_nodes()
                            .iter()
                            .filter_map(|node| match node {
                                SidebarNode::Group { id } => Some(id.as_str()),
                                SidebarNode::Workspace { .. } => None,
                            })
                            .collect();
                        let source = groups.iter().position(|candidate| *candidate == id);
                        let target = groups.iter().position(|candidate| *candidate == target_id);
                        drag_prefers_after(source, target)
                    })
            }
            (
                SidebarDragItem::Session {
                    workspace_id,
                    pane_id,
                    ..
                },
                SidebarDropTarget::Session {
                    workspace_id: target_workspace,
                    pane_id: target_pane,
                    ..
                },
            ) if workspace_id == target_workspace => {
                let sessions = self.active_workspace_sessions();
                let source = sessions
                    .iter()
                    .position(|session| &session.pane_id == pane_id);
                let target = sessions
                    .iter()
                    .position(|session| &session.pane_id == target_pane);
                drag_prefers_after(source, target)
            }
            _ => false,
        }
    }

    fn sidebar_insertion_line(&self, after_target: bool) -> AnyElement {
        div()
            .absolute()
            .left(px(6.0))
            .right(px(6.0))
            .h(px(2.0))
            .rounded_full()
            .bg(rgba(self.theme.accent))
            .when(after_target, |this| this.bottom_0())
            .when(!after_target, |this| this.top_0())
            .into_any_element()
    }

    /// The round signal shared by the collapsed rail's workspace and session
    /// rows; it matches the tab and session status dots.
    fn status_dot(colour: u32) -> AnyElement {
        div()
            .size(px(6.0))
            .flex_shrink_0()
            .rounded_full()
            .bg(rgba(colour))
            .into_any_element()
    }

    fn workspace_status_indicator(&self, tone: theme::Tone) -> AnyElement {
        Self::status_dot(self.theme.tone(tone))
    }

    fn session_status_indicator(
        &self,
        status: SessionStatus,
        finished_unread: bool,
        pane_id: &str,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let tone = session_status_tone(status, finished_unread);
        let motion = if status_blinks(status) {
            StatusMotion::working(crate::gpu::is_software())
        } else {
            StatusMotion::Steady
        };
        let mark = self.columns.session_marks.borrow().get(pane_id).cloned();
        if let Some(mark) = mark {
            mark.update(cx, |view, cx| {
                view.set(
                    StatusMarkSpec::dot(tone, motion, self.theme.revision, 6.0),
                    self.status_pulse_allowed(),
                    cx,
                )
            });
            return div().flex_shrink_0().child(mark).into_any_element();
        }
        // `reconcile_marks` creates the entity before the row renders; keep a
        // static dot if a row ever outruns it.
        div()
            .size(px(6.0))
            .flex_shrink_0()
            .rounded_full()
            .bg(rgba(self.theme.tone(tone)))
            .into_any_element()
    }

    fn attention_badge(&self, count: usize, tone: theme::Tone) -> AnyElement {
        let colour = self.theme.tone(tone);
        div()
            .flex_shrink_0()
            .text_size(crate::ui::ui_size(11.0))
            .font_weight(gpui::FontWeight::SEMIBOLD)
            .text_color(rgba(colour))
            .child(count.to_string())
            .into_any_element()
    }

    /// Fixed-width slot at the right end of a sidebar row. Workspace and group
    /// rows share it, so their counts sit in one column whatever the digits'
    /// widths are.
    fn count_slot(badge: AnyElement) -> AnyElement {
        div()
            .w(px(18.0))
            .flex_shrink_0()
            .flex()
            .items_center()
            .justify_center()
            .child(badge)
            .into_any_element()
    }

    /// The dot before a tab label. It folds the tab's Agent panes into the
    /// same priority as a workspace row — blocked (red, steady) > finished and
    /// unread (green, steady) > working (yellow; Work blinks, Thinking stays
    /// lit) — and keeps the muted marker for a quiet tab (no agent, or an idle
    /// agent), or the red "every pane exited" marker.
    fn tab_status_indicator(&self, tab: &TabLayout, cx: &mut Context<Self>) -> AnyElement {
        let mut attention = false;
        let mut working = false;
        let mut blinking = false;
        let mut finished = false;
        let mut panes = 0usize;
        let mut exited = 0usize;
        for pane_id in tab.leaves() {
            let Some(pane) = self.panes.get(pane_id) else {
                continue;
            };
            panes += 1;
            if pane.view.read(cx).exit.is_some() {
                exited += 1;
            }
            let meta = pane.session.meta();
            if meta.agent.is_none() {
                continue;
            }
            match meta.status {
                SessionStatus::Waiting | SessionStatus::Blocked | SessionStatus::Error => {
                    attention = true;
                }
                SessionStatus::Working => {
                    working = true;
                    blinking = true;
                }
                SessionStatus::Thinking => working = true,
                _ => {}
            }
            // A pane on screen is acknowledged by `sync_pane_visibility`; the
            // `!visible` check only avoids a one-frame flash before the actor
            // processes `mark_seen`.
            if meta.finished_unread && !pane.visible {
                finished = true;
            }
        }
        let (tone, motion) = tab_indicator(attention, working, blinking, finished, panes, exited);
        // The pure indicator names the pulse; the renderer picks its cadence.
        let motion = if motion == StatusMotion::WORKING {
            StatusMotion::working(crate::gpu::is_software())
        } else {
            motion
        };
        let mark = self.columns.tab_marks.borrow().get(&tab.id).cloned();
        if let Some(mark) = mark {
            mark.update(cx, |view, cx| {
                view.set(
                    StatusMarkSpec::dot(tone, motion, self.theme.revision, 6.0),
                    self.status_pulse_allowed(),
                    cx,
                )
            });
            return div().flex_shrink_0().child(mark).into_any_element();
        }
        div()
            .size(px(6.0))
            .flex_shrink_0()
            .rounded_full()
            .bg(rgba(self.theme.tone(tone)))
            .into_any_element()
    }

    /// Paint one host's grouped workspace tree. Group members are indented
    /// under their group and hidden while it is collapsed. `row_index` is the
    /// keyboard cursor position and advances in `sidebar_rows()` order.
    #[allow(clippy::too_many_arguments)]
    fn workspace_node_rows(
        &self,
        host: Option<&HostSummary>,
        nodes: &[WorkspaceNode],
        active_workspace_id: Option<&str>,
        host_active: bool,
        enabled: bool,
        cursor: Option<usize>,
        row_index: &mut usize,
        cx: &mut Context<Self>,
    ) -> Vec<AnyElement> {
        let mut rows = Vec::new();
        for node in nodes {
            match node {
                WorkspaceNode::Workspace(summary) => {
                    let focused = cursor == Some(*row_index);
                    *row_index += 1;
                    let is_active = host_active && active_workspace_id == Some(summary.id.as_str());
                    rows.push(self.workspace_row(host, summary, is_active, enabled, focused, cx));
                }
                WorkspaceNode::Group(group) => {
                    let focused = cursor == Some(*row_index);
                    *row_index += 1;
                    rows.push(self.group_row(host, group, focused, cx));
                    if group.collapsed {
                        continue;
                    }
                    let mut children = Vec::new();
                    for summary in &group.members {
                        let focused = cursor == Some(*row_index);
                        *row_index += 1;
                        let is_active =
                            host_active && active_workspace_id == Some(summary.id.as_str());
                        children.push(
                            self.workspace_row(host, summary, is_active, enabled, focused, cx),
                        );
                    }
                    if !children.is_empty() {
                        rows.push(
                            div()
                                .ml(px(GROUP_MEMBER_INDENT))
                                .border_l_1()
                                .border_color(rgba(self.theme.border))
                                .flex()
                                .flex_col()
                                .gap_1()
                                // The indent strip is part of the group, not a
                                // blank drop area; consume a row dropped here
                                // instead of moving it to the top level.
                                .on_drop(
                                    cx.listener(|_this, _drag: &SidebarDragItem, _window, _cx| {}),
                                )
                                .children(children)
                                .into_any_element(),
                        );
                    }
                }
            }
        }
        rows
    }

    /// One workspace row, optionally nested under a host row. The workspace
    /// name and its terminal toggle are read from the row's own host, so a
    /// background host's rows are accurate without installing it.
    fn workspace_row(
        &self,
        host: Option<&HostSummary>,
        summary: &WorkspaceSummary,
        is_active: bool,
        enabled: bool,
        focused: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let background_host = host
            .filter(|host| !host.active)
            .map(|host| host.identity.id());
        let workspace = match background_host.as_deref() {
            Some(host_id) => self
                .hosts
                .get(host_id)
                .and_then(|slot| slot.state.workspaces.get(&summary.id)),
            None => self.workspaces.get(&summary.id),
        };
        let Some(workspace) = workspace else {
            return div().into_any_element();
        };
        let workspace_id = summary.id.clone();
        let workspace_id_for_click = workspace_id.clone();
        let workspace_id_for_menu = workspace_id.clone();
        let host_id = host.map(|host| host.identity.id());
        let host_id_for_click = host_id.clone();
        let host_id_for_menu = host_id.clone();
        let id_key = match &host_id {
            Some(host_id) => format!("{host_id}:{}", summary.id),
            None => summary.id.clone(),
        };
        let workspace_name = workspace.name.clone();
        let workspace_tag = workspace.tag().map(str::to_string);
        let tag_width_limit =
            workspace_tag_width_limit(self.settings.sidebar_width, host.is_some());
        let drop_target = self
            .sidebar_drop_target
            .as_ref()
            .filter(|_| cx.has_active_drag())
            .and_then(|target| match target {
                SidebarDropTarget::Workspace {
                    host: target_host,
                    id,
                    after_target,
                } if target_host == &host_id && id == &summary.id => Some(*after_target),
                _ => None,
            });
        let is_drop_target = drop_target.is_some();
        let drop_after = drop_target;
        let drag = SidebarDragItem::Workspace {
            host: host_id.clone(),
            id: workspace_id.clone(),
            label: SharedString::from(match workspace_tag.as_deref() {
                Some(tag) => format!("{workspace_name} · {tag}"),
                None => workspace_name.clone(),
            }),
        };
        let drag_theme = self.theme.clone();
        let drag_entity = cx.entity().downgrade();
        let drop_entity = cx.entity().downgrade();
        let target_host = host_id.clone();
        let target_workspace = workspace_id.clone();
        let row_target = SidebarDropTarget::Workspace {
            host: target_host.clone(),
            id: target_workspace.clone(),
            after_target: false,
        };
        let drop_target_host = host_id.clone();
        let drop_target_workspace = workspace_id.clone();

        // The same single signal as the collapsed rail: the worst live agent
        // state, or a faint dot on a disconnected host.
        let status_colour = if enabled {
            self.theme.tone(summary.tone)
        } else {
            self.theme.faint
        };
        let badge = if summary.attention > 0 {
            self.attention_badge(summary.attention, summary.tone)
        } else {
            div()
                .flex_shrink_0()
                .text_size(crate::ui::ui_size(11.0))
                .text_color(rgba(self.theme.dim))
                .child(summary.total.to_string())
                .into_any_element()
        };

        let name_colour = if !enabled {
            self.theme.disabled
        } else if is_active {
            self.theme.text
        } else {
            self.theme.text_secondary
        };
        let row = kit::row(
            div().id(self.element_id("workspace", &id_key)),
            &self.theme,
            kit::RowProps {
                padding_left: WORKSPACE_ROW_PADDING_LEFT,
                padding_right: 8.0,
                clickable: enabled,
                ..kit::RowProps::list().selected(is_active || focused)
            },
        )
        .mx_2()
        .rounded(px(self.theme.metrics().radius_sm))
        .relative()
        .gap_2()
        .when(is_drop_target, |this| {
            this.bg(rgba(self.theme.accent_bg_dim))
        })
        .on_drag(drag, move |drag, _offset, _window, cx| {
            let _ = drag_entity.update(cx, |this, cx| {
                this.set_sidebar_drop_target(None, cx);
            });
            cx.new(|_| SidebarDragGhost {
                label: drag.label().clone(),
                theme: drag_theme.clone(),
            })
        })
        .on_drag_move::<SidebarDragItem>(move |event, _window, cx| {
            let over_target = event.bounds.contains(&event.event.position);
            let target = match event.drag(cx) {
                SidebarDragItem::Workspace { host, id, .. }
                    if over_target && host == &target_host && id != &target_workspace =>
                {
                    Some(SidebarDropTarget::Workspace {
                        host: target_host.clone(),
                        id: target_workspace.clone(),
                        after_target: event.event.position.y >= event.bounds.center().y,
                    })
                }
                _ => None,
            };
            let _ = drop_entity.update(cx, |this, cx| match target {
                Some(target) => this.set_sidebar_drop_target(Some(target), cx),
                None => {
                    this.clear_sidebar_drop_target_for(&row_target, cx);
                    // The listener fires for every row, not just the hovered
                    // one, so only the row under the pointer may clear another
                    // row's group-order preview.
                    if over_target {
                        this.clear_group_order_preview(cx);
                    }
                }
            });
        })
        .on_drop(
            cx.listener(move |this, drag: &SidebarDragItem, _window, cx| {
                this.drop_sidebar_drag_on(
                    drag,
                    SidebarDropTarget::Workspace {
                        host: drop_target_host.clone(),
                        id: drop_target_workspace.clone(),
                        after_target: false,
                    },
                    cx,
                );
            }),
        )
        .child(Self::status_dot(status_colour))
        .child(
            div()
                .flex_1()
                .min_w(px(WORKSPACE_NAME_MIN_WIDTH))
                .overflow_hidden()
                .truncate()
                .text_sm()
                .text_color(rgba(name_colour))
                .child(workspace_name),
        )
        .when_some(workspace_tag, |this, tag| {
            let tooltip_tag = tag.clone();
            let tooltip_theme = self.theme.clone();
            this.child(
                div()
                    // Fluent tooltips are provided by `StatefulInteractiveElement`,
                    // so the tag needs an id before `.tooltip`.
                    .id(self.element_id("workspace-tag", &workspace_id))
                    .flex_shrink_0()
                    .max_w(px(tag_width_limit))
                    .overflow_hidden()
                    .truncate()
                    .px_1()
                    .rounded(px(self.theme.metrics().radius_sm))
                    .bg(rgba(self.theme.accent_bg_dim))
                    .text_xs()
                    .text_color(rgba(self.theme.accent))
                    .tooltip(move |_window, cx| {
                        cx.new(|_| {
                            TextTooltip::new(tooltip_theme.clone(), vec![tooltip_tag.clone()])
                        })
                        .into()
                    })
                    .child(tag),
            )
        })
        .child(Self::count_slot(badge))
        .when_some(drop_after, |this, after_target| {
            this.child(self.sidebar_insertion_line(after_target))
        });
        let row = row.on_mouse_down(
            MouseButton::Right,
            cx.listener(move |this, event: &gpui::MouseDownEvent, window, cx| {
                cx.stop_propagation();
                this.open_context_menu(
                    ContextMenuTarget::Workspace {
                        host: host_id_for_menu.clone(),
                        id: workspace_id_for_menu.clone(),
                    },
                    f32::from(event.position.x),
                    f32::from(event.position.y),
                    window,
                    cx,
                );
            }),
        );
        if !enabled {
            // A disconnected host keeps its rows non-navigable, but the tag
            // menu remains available so duplicate folders can be identified
            // before the host reconnects.
            return row.into_any_element();
        }
        row.on_click(
            cx.listener(move |this, _event, window, cx| match &host_id_for_click {
                Some(host_id) => {
                    this.open_workspace_on_host(host_id, &workspace_id_for_click, window, cx)
                }
                None => this.switch_workspace(&workspace_id_for_click, window, cx),
            }),
        )
        .into_any_element()
    }

    /// One group row: a disclosure triangle, the group name and its pending
    /// count (member count when nothing needs attention). Clicking the row or
    /// the triangle toggles it; a workspace dropped on it joins the group.
    fn group_row(
        &self,
        host: Option<&HostSummary>,
        group: &WorkspaceGroupSummary,
        focused: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let host_id = host.map(|host| host.identity.id());
        let key = match &host_id {
            Some(host_id) => format!("{host_id}:{}", group.id),
            None => group.id.clone(),
        };
        // A workspace hovers this row to join the group (background
        // highlight); another group hovers it to take its place in the group
        // block (insertion line).
        let (is_drop_target, order_target) = self
            .sidebar_drop_target
            .as_ref()
            .filter(|_| cx.has_active_drag())
            .map_or((false, None), |target| match target {
                SidebarDropTarget::Group { host, id } if host == &host_id && id == &group.id => {
                    (true, None)
                }
                SidebarDropTarget::GroupOrder {
                    host,
                    id,
                    after_target,
                } if host == &host_id && id == &group.id => (false, Some(*after_target)),
                _ => (false, None),
            });
        let drag_entity = cx.entity().downgrade();
        let drop_entity = cx.entity().downgrade();
        let drag = SidebarDragItem::Group {
            host: host_id.clone(),
            id: group.id.clone(),
            label: SharedString::from(group.name.clone()),
        };
        let drag_theme = self.theme.clone();
        let target_host = host_id.clone();
        let target_group = group.id.clone();
        let row_target = SidebarDropTarget::Group {
            host: target_host.clone(),
            id: target_group.clone(),
        };
        let order_row_target = SidebarDropTarget::GroupOrder {
            host: target_host.clone(),
            id: target_group.clone(),
            after_target: false,
        };
        let drop_host = host_id.clone();
        let drop_group = group.id.clone();
        let click_host = host_id.clone();
        let click_group = group.id.clone();
        let menu_host = host_id.clone();
        let menu_group = group.id.clone();
        let toggle_host = host_id.clone();
        let toggle_group = group.id.clone();
        let badge = if group.attention > 0 {
            self.attention_badge(group.attention, group.tone)
        } else {
            div()
                .flex_shrink_0()
                .text_size(crate::ui::ui_size(11.0))
                .text_color(rgba(self.theme.dim))
                .child(group.members.len().to_string())
                .into_any_element()
        };

        kit::row(
            div().id(self.element_id("group", &key)),
            &self.theme,
            kit::RowProps {
                padding_left: GROUP_ROW_PADDING_LEFT,
                padding_right: 8.0,
                ..kit::RowProps::list().selected(focused)
            },
        )
        .mx_2()
        .rounded(px(self.theme.metrics().radius_sm))
        .relative()
        .gap_2()
        .when(is_drop_target, |this| {
            this.bg(rgba(self.theme.accent_bg_dim))
        })
        .on_drag(drag, move |drag, _offset, _window, cx| {
            let _ = drag_entity.update(cx, |this, cx| {
                this.set_sidebar_drop_target(None, cx);
            });
            cx.new(|_| SidebarDragGhost {
                label: drag.label().clone(),
                theme: drag_theme.clone(),
            })
        })
        .on_drag_move::<SidebarDragItem>(move |event, _window, cx| {
            let over_target = event.bounds.contains(&event.event.position);
            let target = match event.drag(cx) {
                // A workspace joins the group; another group takes this row's
                // place in the group block. Both only inside their own host:
                // the lists are independent.
                SidebarDragItem::Workspace { host, .. } if over_target && host == &target_host => {
                    Some(SidebarDropTarget::Group {
                        host: target_host.clone(),
                        id: target_group.clone(),
                    })
                }
                SidebarDragItem::Group { host, id, .. }
                    if over_target && host == &target_host && id != &target_group =>
                {
                    Some(SidebarDropTarget::GroupOrder {
                        host: target_host.clone(),
                        id: target_group.clone(),
                        after_target: event.event.position.y >= event.bounds.center().y,
                    })
                }
                _ => None,
            };
            let _ = drop_entity.update(cx, |this, cx| match target {
                Some(target) => this.set_sidebar_drop_target(Some(target), cx),
                None => {
                    this.clear_sidebar_drop_target_for(&row_target, cx);
                    this.clear_sidebar_drop_target_for(&order_row_target, cx);
                }
            });
        })
        .on_drop(
            cx.listener(move |this, drag: &SidebarDragItem, _window, cx| {
                let target = match drag {
                    SidebarDragItem::Group { .. } => SidebarDropTarget::GroupOrder {
                        host: drop_host.clone(),
                        id: drop_group.clone(),
                        after_target: false,
                    },
                    _ => SidebarDropTarget::Group {
                        host: drop_host.clone(),
                        id: drop_group.clone(),
                    },
                };
                this.drop_sidebar_drag_on(drag, target, cx);
            }),
        )
        .on_click(cx.listener(move |this, _event, _window, cx| {
            this.toggle_group_collapsed_on(click_host.as_deref(), &click_group, cx);
        }))
        .on_mouse_down(
            MouseButton::Right,
            cx.listener(move |this, event: &gpui::MouseDownEvent, window, cx| {
                cx.stop_propagation();
                this.open_context_menu(
                    ContextMenuTarget::Group {
                        host: menu_host.clone(),
                        id: menu_group.clone(),
                    },
                    f32::from(event.position.x),
                    f32::from(event.position.y),
                    window,
                    cx,
                );
            }),
        )
        .child(
            kit::disclosure(div().id(self.element_id("group-arrow", &key)), &self.theme)
                .child(if group.collapsed { "▸" } else { "▾" })
                .on_click(cx.listener(move |this, _event, _window, cx| {
                    cx.stop_propagation();
                    this.toggle_group_collapsed_on(toggle_host.as_deref(), &toggle_group, cx);
                })),
        )
        .child(self.workspace_status_indicator(group.tone))
        .child(
            div()
                .flex_1()
                .min_w(px(0.0))
                .overflow_hidden()
                .truncate()
                .text_sm()
                .text_color(rgba(self.theme.text_secondary))
                .child(group.name.clone()),
        )
        .child(Self::count_slot(badge))
        .when_some(order_target, |this, after_target| {
            this.child(self.sidebar_insertion_line(after_target))
        })
        .into_any_element()
    }

    /// One host row: disclosure, address, pending-count capsule. It only
    /// appears in a window with more than one host.
    fn host_row(&self, host: &HostSummary, focused: bool, cx: &mut Context<Self>) -> AnyElement {
        let host_id = host.identity.id();
        let connected = host.connection.is_connected();
        let address = host.identity.address();
        let name_colour = match host.connection {
            HostConnection::Connected if host.active => self.theme.text,
            HostConnection::Connected | HostConnection::Connecting => self.theme.text_secondary,
            _ => self.theme.muted,
        };
        // Connecting is a hollow Info ring; a failure or a host the user
        // disconnected is the solid Danger dot. A host that was never
        // connected shows no dot at all (`offline · N workspaces` says it).
        let dot = match host.connection {
            HostConnection::Connecting => Some((self.theme.info, true)),
            HostConnection::Failed => Some((self.theme.danger, false)),
            HostConnection::Disconnected if host.ever_connected => Some((self.theme.danger, false)),
            _ => None,
        };
        let collapsed = host.collapsed;
        let workspace_count = host.workspaces.len();
        let right = match host.connection {
            HostConnection::Connecting => div()
                .flex_shrink_0()
                .text_size(crate::ui::ui_size(11.0))
                .text_color(rgba(self.theme.info))
                .child(self.tr("connecting…", "连接中…"))
                .into_any_element(),
            HostConnection::Failed => div()
                .flex_shrink_0()
                .text_size(crate::ui::ui_size(11.0))
                .text_color(rgba(self.theme.danger))
                .child(self.tr("connection failed", "连接失败"))
                .into_any_element(),
            HostConnection::Disconnected => div()
                .flex_shrink_0()
                .text_size(crate::ui::ui_size(11.0))
                .text_color(rgba(self.theme.muted))
                .child(match self.settings.language {
                    Language::En => format!(
                        "offline · {} workspace{}",
                        workspace_count,
                        if workspace_count == 1 { "" } else { "s" }
                    ),
                    Language::Zh => {
                        format!("未连接 · {} 个工作区", workspace_count)
                    }
                })
                .into_any_element(),
            HostConnection::Connected if collapsed => div()
                .flex_shrink_0()
                .text_size(crate::ui::ui_size(11.0))
                .text_color(rgba(self.theme.dim))
                .child(match self.settings.language {
                    Language::En => format!(
                        "{} workspace{}",
                        workspace_count,
                        if workspace_count == 1 { "" } else { "s" }
                    ),
                    Language::Zh => format!("{} 个工作区", workspace_count),
                })
                .into_any_element(),
            HostConnection::Connected if workspace_count == 0 => div()
                .flex_shrink_0()
                .text_size(crate::ui::ui_size(11.0))
                .text_color(rgba(self.theme.dim))
                .child(self.tr("empty", "空"))
                .into_any_element(),
            HostConnection::Connected => div().flex_shrink_0().into_any_element(),
        };
        let badge = (host.attention > 0).then(|| self.attention_badge(host.attention, host.tone));
        let drop_target = self
            .sidebar_drop_target
            .as_ref()
            .filter(|_| cx.has_active_drag())
            .and_then(|target| match target {
                SidebarDropTarget::Host { id, after_target } if id == &host_id => {
                    Some(*after_target)
                }
                _ => None,
            });
        let is_drop_target = drop_target.is_some();
        let drop_after = drop_target;
        let drag = SidebarDragItem::Host {
            id: host_id.clone(),
            label: SharedString::from(address.clone()),
        };
        let drag_theme = self.theme.clone();
        let drag_entity = cx.entity().downgrade();
        let drop_entity = cx.entity().downgrade();
        let target_host = host_id.clone();
        let row_target = SidebarDropTarget::Host {
            id: target_host.clone(),
            after_target: false,
        };
        let drop_target_host = host_id.clone();

        let disclosure_host = host_id.clone();
        let click_host = host_id.clone();
        let menu_host = host_id.clone();
        let arrow = if connected {
            kit::disclosure(
                div().id(self.element_id("host-arrow", &host_id)),
                &self.theme,
            )
            .child(if collapsed { "▸" } else { "▾" })
            .on_click(cx.listener(move |this, _event, _window, cx| {
                cx.stop_propagation();
                this.toggle_host_collapsed(&disclosure_host, cx);
            }))
            .into_any_element()
        } else {
            div().w(px(12.0)).flex_shrink_0().into_any_element()
        };

        kit::row(
            div().id(self.element_id("host", &host_id)),
            &self.theme,
            kit::RowProps {
                padding_left: 8.0,
                padding_right: 8.0,
                ..kit::RowProps::list().selected(focused)
            },
        )
        .mx_2()
        .rounded(px(self.theme.metrics().radius_sm))
        .relative()
        .gap_2()
        .when(is_drop_target, |this| {
            this.bg(rgba(self.theme.accent_bg_dim))
        })
        .on_drag(drag, move |drag, _offset, _window, cx| {
            let _ = drag_entity.update(cx, |this, cx| {
                this.set_sidebar_drop_target(None, cx);
            });
            cx.new(|_| SidebarDragGhost {
                label: drag.label().clone(),
                theme: drag_theme.clone(),
            })
        })
        .on_drag_move::<SidebarDragItem>(move |event, _window, cx| {
            let over_target = event.bounds.contains(&event.event.position);
            let target = match event.drag(cx) {
                SidebarDragItem::Host { id, .. } if over_target && id != &target_host => {
                    Some(SidebarDropTarget::Host {
                        id: target_host.clone(),
                        after_target: event.event.position.y >= event.bounds.center().y,
                    })
                }
                _ => None,
            };
            let _ = drop_entity.update(cx, |this, cx| match target {
                Some(target) => this.set_sidebar_drop_target(Some(target), cx),
                None => {
                    this.clear_sidebar_drop_target_for(&row_target, cx);
                    if over_target {
                        this.clear_group_order_preview(cx);
                    }
                }
            });
        })
        .on_drop(
            cx.listener(move |this, drag: &SidebarDragItem, _window, cx| {
                this.drop_sidebar_drag_on(
                    drag,
                    SidebarDropTarget::Host {
                        id: drop_target_host.clone(),
                        after_target: false,
                    },
                    cx,
                );
            }),
        )
        .on_click(cx.listener(move |this, _event, window, cx| {
            this.open_host(&click_host, window, cx);
        }))
        .on_mouse_down(
            MouseButton::Right,
            cx.listener(move |this, event: &gpui::MouseDownEvent, window, cx| {
                cx.stop_propagation();
                this.open_context_menu(
                    ContextMenuTarget::Host(menu_host.clone()),
                    f32::from(event.position.x),
                    f32::from(event.position.y),
                    window,
                    cx,
                );
            }),
        )
        .child(arrow)
        .when_some(dot, |this, (colour, hollow)| {
            this.child(
                div()
                    .size(px(6.0))
                    .flex_shrink_0()
                    .rounded_full()
                    .when(hollow, |this| this.border_1().border_color(rgba(colour)))
                    .when(!hollow, |this| this.bg(rgba(colour))),
            )
        })
        .child(
            div()
                .flex_1()
                .min_w(px(0.0))
                .overflow_hidden()
                .truncate()
                .font(gpui::font(self.terminal_font.clone()))
                .text_size(crate::ui::ui_size(11.5))
                .text_color(rgba(name_colour))
                .child(address),
        )
        .children(badge)
        .child(right)
        .when_some(drop_after, |this, after_target| {
            this.child(self.sidebar_insertion_line(after_target))
        })
        .into_any_element()
    }

    /// The left column is one entity. The shell still owns the splitter beside
    /// it, while workspace/session hover and scrolling invalidate this view
    /// rather than the whole window.
    pub(super) fn render_workspace_column(
        &self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        if self.sidebar_open {
            self.sidebar(window, cx).into_any_element()
        } else {
            self.collapsed_sidebar(window, cx)
        }
    }

    /// The collapsed sidebar keeps the right dock rail's width. Workspace and
    /// session rows lose their labels entirely; their status dots remain as
    /// the only navigation and monitoring signal.
    pub(super) fn collapsed_sidebar(
        &self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let active_workspace_id = self.workspaces.active_id().map(str::to_string);
        let active_host_id = self.active_host_id();
        let sidebar_height = (logical_window_size(window).1 - TITLEBAR_HEIGHT).max(0.0);
        let workspace_max = (sidebar_height
            - TOP_BAR_HEIGHT
            - SIDEBAR_SECTION_SPLITTER
            - SIDEBAR_SESSION_HEADER
            - SIDEBAR_TOGGLE_HEIGHT
            - MIN_SESSION_PANEL)
            .max(MIN_WORKSPACE_LIST);
        let workspace_height = self
            .settings
            .sidebar_workspaces_height
            .clamp(MIN_WORKSPACE_LIST, workspace_max);
        let hosts = self.host_summaries();
        let multi_host = hosts.len() > 1;
        let mut workspace_signals = Vec::new();

        if hosts.is_empty() {
            for summary in self.workspace_summaries() {
                let workspace_id = summary.id.clone();
                let workspace_id_for_click = workspace_id.clone();
                let workspace_id_for_menu = workspace_id.clone();
                let is_active = active_workspace_id.as_deref() == Some(workspace_id.as_str());
                let name = self
                    .workspaces
                    .get(&workspace_id)
                    .map(|workspace| match workspace.tag() {
                        Some(tag) => format!("{} · {tag}", workspace.name),
                        None => workspace.name.clone(),
                    })
                    .unwrap_or_else(|| workspace_id.clone());
                let theme = self.theme.clone();
                workspace_signals.push(
                    kit::rail_button(
                        div()
                            .id(self.element_id("collapsed-workspace", &workspace_id))
                            .w(px(38.0))
                            .h(px(26.0))
                            .flex()
                            .items_center()
                            .justify_center()
                            .rounded(px(self.theme.metrics().radius_sm)),
                        &self.theme,
                        is_active,
                    )
                    .tooltip(move |_window, cx| {
                        cx.new(|_| TextTooltip::new(theme.clone(), vec![name.clone()]))
                            .into()
                    })
                    .on_click(cx.listener(move |this, _event, window, cx| {
                        this.switch_workspace(&workspace_id_for_click, window, cx);
                    }))
                    .on_mouse_down(
                        MouseButton::Right,
                        cx.listener(move |this, event: &gpui::MouseDownEvent, window, cx| {
                            cx.stop_propagation();
                            this.open_context_menu(
                                ContextMenuTarget::Workspace {
                                    host: None,
                                    id: workspace_id_for_menu.clone(),
                                },
                                f32::from(event.position.x),
                                f32::from(event.position.y),
                                window,
                                cx,
                            );
                        }),
                    )
                    .child(self.workspace_status_indicator(summary.tone))
                    .into_any_element(),
                );
            }
        } else {
            for host in &hosts {
                let host_id = host.identity.id();
                let enabled = host.connection.is_connected();
                for summary in &host.workspaces {
                    let workspace_id = summary.id.clone();
                    let host_id_for_click = host_id.clone();
                    let workspace_id_for_click = workspace_id.clone();
                    let host_id_for_menu = host_id.clone();
                    let workspace_id_for_menu = workspace_id.clone();
                    let is_active = host.active
                        && active_workspace_id.as_deref() == Some(workspace_id.as_str());
                    let key = if multi_host {
                        format!("{host_id}:{workspace_id}")
                    } else {
                        workspace_id.clone()
                    };
                    let name = if active_host_id.as_deref() == Some(host_id.as_str()) {
                        self.workspaces
                            .get(&workspace_id)
                            .map(|workspace| match workspace.tag() {
                                Some(tag) => {
                                    format!(
                                        "{} · {} · {tag}",
                                        host.identity.address(),
                                        workspace.name
                                    )
                                }
                                None => {
                                    format!("{} · {}", host.identity.address(), workspace.name)
                                }
                            })
                    } else {
                        self.hosts.get(&host_id).and_then(|slot| {
                            slot.state.workspaces.get(&workspace_id).map(
                                |workspace| match workspace.tag() {
                                    Some(tag) => format!(
                                        "{} · {} · {tag}",
                                        host.identity.address(),
                                        workspace.name
                                    ),
                                    None => {
                                        format!("{} · {}", host.identity.address(), workspace.name)
                                    }
                                },
                            )
                        })
                    }
                    .unwrap_or_else(|| host.identity.address());
                    let theme = self.theme.clone();
                    let dot_colour = if enabled {
                        self.theme.tone(summary.tone)
                    } else {
                        self.theme.faint
                    };
                    workspace_signals.push(
                        kit::rail_button(
                            div()
                                .id(self.element_id("collapsed-workspace", &key))
                                .w(px(38.0))
                                .h(px(26.0))
                                .flex()
                                .items_center()
                                .justify_center()
                                .rounded(px(self.theme.metrics().radius_sm)),
                            &self.theme,
                            is_active,
                        )
                        .tooltip(move |_window, cx| {
                            cx.new(|_| TextTooltip::new(theme.clone(), vec![name.clone()]))
                                .into()
                        })
                        .on_mouse_down(
                            MouseButton::Right,
                            cx.listener(move |this, event: &gpui::MouseDownEvent, window, cx| {
                                cx.stop_propagation();
                                this.open_context_menu(
                                    ContextMenuTarget::Workspace {
                                        host: Some(host_id_for_menu.clone()),
                                        id: workspace_id_for_menu.clone(),
                                    },
                                    f32::from(event.position.x),
                                    f32::from(event.position.y),
                                    window,
                                    cx,
                                );
                            }),
                        )
                        .when(enabled, |button| {
                            button.on_click(cx.listener(move |this, _event, window, cx| {
                                this.open_workspace_on_host(
                                    &host_id_for_click,
                                    &workspace_id_for_click,
                                    window,
                                    cx,
                                );
                            }))
                        })
                        .child(if enabled {
                            self.workspace_status_indicator(summary.tone)
                        } else {
                            Self::status_dot(dot_colour)
                        })
                        .into_any_element(),
                    );
                }
            }
        }

        let sessions = self.active_workspace_sessions();
        let mut session_signals = Vec::new();
        for session in &sessions {
            let workspace_id = session.workspace_id.clone();
            let tab_id = session.tab_id.clone();
            let pane_id = session.pane_id.clone();
            let menu_workspace_id = workspace_id.clone();
            let menu_tab_id = tab_id.clone();
            let menu_pane_id = pane_id.clone();
            let pane_id_for_click = pane_id.clone();
            let status = session.status;
            let finished_unread = session.finished_unread;
            let title = session.title.clone();
            let detail = self.tr_status(status).to_string();
            let theme = self.theme.clone();
            session_signals.push(
                kit::rail_button(
                    div()
                        .id(self.element_id("collapsed-session", &pane_id))
                        .w(px(38.0))
                        .h(px(26.0))
                        .flex()
                        .items_center()
                        .justify_center()
                        .rounded(px(self.theme.metrics().radius_sm)),
                    &self.theme,
                    session.active,
                )
                .tooltip(move |_window, cx| {
                    cx.new(|_| TextTooltip::new(theme.clone(), vec![title.clone(), detail.clone()]))
                        .into()
                })
                .on_click(cx.listener(move |this, _event, window, cx| {
                    if this.workspaces.active_id() != Some(workspace_id.as_str()) {
                        this.switch_workspace(&workspace_id, window, cx);
                    }
                    if this.layout.activate_tab(&tab_id) {
                        this.activate_pane(&tab_id, &pane_id_for_click, window, cx);
                    }
                }))
                .on_mouse_down(
                    MouseButton::Right,
                    cx.listener(move |this, event: &gpui::MouseDownEvent, window, cx| {
                        // The row menu only exists inside the active workspace.
                        // Another workspace's row is reached by its left click,
                        // so a right click there consumes the event and shows
                        // nothing rather than the blank-area menu behind it.
                        cx.stop_propagation();
                        if this.workspaces.active_id() != Some(menu_workspace_id.as_str()) {
                            return;
                        }
                        this.open_context_menu(
                            ContextMenuTarget::Session {
                                workspace_id: menu_workspace_id.clone(),
                                tab_id: menu_tab_id.clone(),
                                pane_id: menu_pane_id.clone(),
                            },
                            f32::from(event.position.x),
                            f32::from(event.position.y),
                            window,
                            cx,
                        );
                    }),
                )
                .child(self.session_status_indicator(status, finished_unread, &pane_id, cx))
                .into_any_element(),
            );
        }

        let section_group = SharedString::from("collapsed-sidebar-section-splitter");
        div()
            .id("collapsed-sidebar")
            .w(px(DOCK_RAIL_WIDTH))
            .h_full()
            .flex_shrink_0()
            .flex()
            .flex_col()
            .items_center()
            .bg(self.chrome_bg(self.theme.panel))
            .border_r_1()
            .border_color(rgba(self.theme.border))
            .on_drag_move::<SidebarSectionDrag>(cx.listener(
                |this, event: &gpui::DragMoveEvent<SidebarSectionDrag>, window, cx| {
                    let available = (logical_window_size(window).1 - TITLEBAR_HEIGHT).max(0.0);
                    let max = (available
                        - TOP_BAR_HEIGHT
                        - SIDEBAR_SECTION_SPLITTER
                        - SIDEBAR_SESSION_HEADER
                        - SIDEBAR_TOGGLE_HEIGHT
                        - MIN_SESSION_PANEL)
                        .max(MIN_WORKSPACE_LIST);
                    let height = (f32::from(event.event.position.y - event.bounds.origin.y)
                        - TOP_BAR_HEIGHT)
                        .clamp(MIN_WORKSPACE_LIST, max);
                    if height != this.settings.sidebar_workspaces_height {
                        this.settings.sidebar_workspaces_height = height;
                        cx.notify();
                    }
                },
            ))
            .child(
                div()
                    .relative()
                    .w_full()
                    .h(px(TOP_BAR_HEIGHT))
                    .flex_shrink_0()
                    .flex()
                    .items_center()
                    .justify_center()
                    .child(
                        kit::rail_button(
                            div()
                                .id("collapsed-add-workspace")
                                .w(px(28.0))
                                .h(px(24.0))
                                .flex()
                                .items_center()
                                .justify_center()
                                .rounded(px(self.theme.metrics().radius_sm)),
                            &self.theme,
                            false,
                        )
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(|this, event: &gpui::MouseDownEvent, window, cx| {
                                cx.stop_propagation();
                                this.open_context_menu(
                                    ContextMenuTarget::WorkspaceArea,
                                    f32::from(event.position.x),
                                    f32::from(event.position.y),
                                    window,
                                    cx,
                                );
                            }),
                        )
                        .child(svg_path_icon(
                            NEW_WORKSPACE_ICON,
                            self.theme.muted,
                            16.0,
                        )),
                    )
                    .child(self.chrome_rule(self.theme.border)),
            )
            .child(
                div()
                    .id("collapsed-workspace-scroll")
                    .h(px(workspace_height))
                    .w_full()
                    .flex_shrink_0()
                    .overflow_y_scroll()
                    .flex()
                    .flex_col()
                    .items_center()
                    .gap_1()
                    .py_1()
                    .children(workspace_signals),
            )
            .child(
                div()
                    .id("collapsed-sidebar-section-splitter")
                    .relative()
                    .h(px(SIDEBAR_SECTION_SPLITTER))
                    .w_full()
                    .flex_shrink_0()
                    .group(section_group.clone())
                    .cursor(CursorStyle::ResizeUpDown)
                    .on_drag(SidebarSectionDrag, |_, _, _, cx| {
                        cx.new(|_| HorizontalDragGhost)
                    })
                    .on_click(cx.listener(|this, event: &ClickEvent, _window, cx| {
                        let is_double = matches!(
                            event,
                            ClickEvent::Mouse(MouseClickEvent { down, .. }) if down.click_count >= 2
                        );
                        if is_double {
                            this.settings.sidebar_workspaces_height =
                                cob_config::DEFAULT_SIDEBAR_WORKSPACES_HEIGHT;
                            this.save_settings();
                            cx.notify();
                        }
                    }))
                    .on_mouse_up(
                        MouseButton::Left,
                        cx.listener(|this, _event, _window, cx| {
                            this.save_settings();
                            cx.notify();
                        }),
                    )
                    .on_mouse_up_out(
                        MouseButton::Left,
                        cx.listener(|this, _event, _window, cx| {
                            this.save_settings();
                            cx.notify();
                        }),
                    )
                    .child(
                        div()
                            .absolute()
                            .inset_0()
                            .flex()
                            .items_center()
                            .child(kit::hline(&self.theme, section_group.clone())),
                    ),
            )
            .child(div().h(px(SIDEBAR_SESSION_HEADER)).w_full().flex_shrink_0())
            .child(
                div()
                    .id("collapsed-session-scroll")
                    .flex_1()
                    .min_h(px(0.0))
                    .w_full()
                    .overflow_y_scroll()
                    .flex()
                    .flex_col()
                    .items_center()
                    .gap_1()
                    .py_1()
                    .children(session_signals),
            )
            .child(
                kit::rail_button(
                    div()
                        .id("expand-sidebar-bottom")
                        .w_full()
                        .h(px(SIDEBAR_TOGGLE_HEIGHT))
                        .flex_shrink_0()
                        .flex()
                        .items_center()
                        .justify_center()
                        .border_t_1()
                        .border_color(rgba(self.theme.border))
                        .text_color(rgba(self.theme.muted)),
                    &self.theme,
                    false,
                )
                // The button sits on the sidebar's bottom edge, above the
                // border-top rule: a rounded top would cut into the rule and
                // read as a floating chip in the collapsed rail.
                .rounded_tl(px(0.0))
                .rounded_tr(px(0.0))
                .on_click(cx.listener(|this, _event, _window, cx| {
                    this.sidebar_open = true;
                    cx.notify();
                }))
                .child(svg_path_icon(SIDEBAR_EXPAND_ICON, self.theme.muted, 16.0)),
            )
            .into_any_element()
    }

    pub(super) fn sidebar(&self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let active_workspace_id = self.workspaces.active_id().map(str::to_string);
        let show_terminals = self
            .workspaces
            .active()
            .map(|workspace| workspace.show_terminals)
            .unwrap_or(false);
        // A multi-host window grows one host level over the same workspace
        // rows. A single-host window (local or remote) keeps the flat list:
        // the host row only exists once there is a second host to tell apart.
        let hosts = self.host_summaries();
        let multi_host = hosts.len() > 1;
        let summaries_flat: Vec<WorkspaceSummary> = if multi_host {
            Vec::new()
        } else if let Some(host) = hosts.first() {
            host.workspaces.clone()
        } else {
            self.workspace_summaries()
        };
        let workspaces_empty = if hosts.is_empty() {
            self.workspaces.workspaces().is_empty()
        } else {
            hosts.iter().all(|host| host.workspaces.is_empty())
        };
        let attention_total: usize = if hosts.is_empty() {
            summaries_flat.iter().map(|summary| summary.attention).sum()
        } else {
            hosts.iter().map(|host| host.attention).sum()
        };
        let attention_tone = if hosts
            .iter()
            .any(|host| host.attention > 0 && host.tone == theme::Tone::Danger)
            || summaries_flat
                .iter()
                .any(|summary| summary.attention > 0 && summary.tone == theme::Tone::Danger)
        {
            theme::Tone::Danger
        } else {
            theme::Tone::Warn
        };

        // The workspace section keeps a fixed height; the session section takes
        // whatever is left. Clamp against the live window so a short window
        // still shows at least a few workspace rows and a usable session list.
        let sidebar_height = (logical_window_size(window).1 - TITLEBAR_HEIGHT).max(0.0);
        let workspace_max = (sidebar_height
            - TOP_BAR_HEIGHT
            - SIDEBAR_SECTION_SPLITTER
            - SIDEBAR_SESSION_HEADER
            - SIDEBAR_TOGGLE_HEIGHT
            - MIN_SESSION_PANEL)
            .max(MIN_WORKSPACE_LIST);
        let workspace_height = self
            .settings
            .sidebar_workspaces_height
            .clamp(MIN_WORKSPACE_LIST, workspace_max);

        // The SESSIONS section normally lists only the active workspace; the
        // right-click menu can widen it to every workspace of this host.
        let sessions = self.sidebar_sessions(self.sessions_show_all);

        // The cursor indexes `sidebar_rows()`; both walk the hosts and their
        // workspaces in this exact order.
        // The cursor is only visible while the list owns the keyboard.
        let cursor = if self.workspace_focus.is_focused(window) {
            self.workspace_nav.cursor()
        } else {
            None
        };
        let mut row_index = 0usize;
        let mut workspace_rows: Vec<AnyElement> = Vec::new();
        if multi_host {
            for host in &hosts {
                let focused = cursor == Some(row_index);
                row_index += 1;
                workspace_rows.push(self.host_row(host, focused, cx));
                if host.collapsed || !(host.connection.is_connected() || host.ever_connected) {
                    continue;
                }
                let enabled = host.connection.is_connected();
                let children = self.workspace_node_rows(
                    Some(host),
                    &host.nodes,
                    active_workspace_id.as_deref(),
                    host.active,
                    enabled,
                    cursor,
                    &mut row_index,
                    cx,
                );
                workspace_rows.push(
                    div()
                        .ml(px(16.0))
                        .border_l_1()
                        .border_color(rgba(self.theme.border))
                        .flex()
                        .flex_col()
                        .gap_1()
                        .children(children)
                        .into_any_element(),
                );
            }
        } else {
            let host = hosts.first();
            let enabled = host
                .map(|host| host.connection.is_connected())
                .unwrap_or(true);
            let host_active = host.map(|host| host.active).unwrap_or(true);
            let flat_nodes: Vec<WorkspaceNode> = match host {
                Some(host) => host.nodes.clone(),
                None => hosts::workspace_nodes(&self.workspaces, &summaries_flat),
            };
            let rows = self.workspace_node_rows(
                host,
                &flat_nodes,
                active_workspace_id.as_deref(),
                host_active,
                enabled,
                cursor,
                &mut row_index,
                cx,
            );
            workspace_rows.extend(rows);
        }
        let _ = row_index;

        let attention_summary = (attention_total > 0).then(|| {
            let tone = self.theme.tone(attention_tone);
            let lines = vec![
                format!(
                    "{} {}",
                    attention_total,
                    self.tr("sessions need attention", "个会话需要处理")
                ),
                self.tr(
                    "Click to switch to the next workspace that needs attention",
                    "点击切换到下一个需要处理的工作区",
                )
                .to_string(),
            ];
            kit::text_action(
                div()
                    .id("workspace-attention")
                    .flex()
                    .flex_shrink_0()
                    .items_center()
                    .gap_1()
                    .px_1()
                    .rounded(px(self.theme.metrics().radius_sm)),
                &self.theme,
                kit::ActionTone::Inherit,
            )
            .tooltip({
                let theme = self.theme.clone();
                move |_window, cx| {
                    cx.new(|_| TextTooltip::new(theme.clone(), lines.clone()))
                        .into()
                }
            })
            .on_click(cx.listener(|this, _event, window, cx| {
                this.switch_to_next_attention_workspace(window, cx);
            }))
            .child(
                div()
                    .text_size(crate::ui::ui_size(11.0))
                    .font_weight(gpui::FontWeight::SEMIBOLD)
                    .text_color(rgba(tone))
                    .child(attention_total.to_string()),
            )
            .into_any_element()
        });

        let workspace_header = div()
            .relative()
            .h(px(TOP_BAR_HEIGHT))
            .px_4()
            .flex()
            .items_center()
            .gap_2()
            .child(
                div()
                    .flex_1()
                    .text_size(crate::ui::ui_size(11.0))
                    .font_weight(gpui::FontWeight::SEMIBOLD)
                    .text_color(rgba(self.theme.faint))
                    .child(self.tr("WORKSPACE", "工作区")),
            )
            .children(attention_summary)
            .child(
                kit::rail_button(
                    div()
                        .id("add-workspace")
                        .w(px(18.0))
                        .h(px(18.0))
                        .flex()
                        .items_center()
                        .justify_center()
                        .rounded(px(self.theme.metrics().radius_sm))
                        .text_color(rgba(self.theme.muted)),
                    &self.theme,
                    false,
                )
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|this, event: &gpui::MouseDownEvent, window, cx| {
                        cx.stop_propagation();
                        this.open_context_menu(
                            ContextMenuTarget::WorkspaceArea,
                            f32::from(event.position.x),
                            f32::from(event.position.y),
                            window,
                            cx,
                        );
                    }),
                )
                .child(svg_path_icon(NEW_WORKSPACE_ICON, self.theme.muted, 16.0)),
            )
            .child(self.chrome_rule(self.theme.border));

        let workspace_empty = workspaces_empty.then(|| {
            div()
                .px_4()
                .py_3()
                .flex()
                .flex_col()
                .items_start()
                .gap_2()
                .child(
                    div()
                        .text_xs()
                        .text_color(rgba(self.theme.dim))
                        .child(self.tr("no workspace", "没有工作区")),
                )
                .into_any_element()
        });

        // Vertical splitter between the two sections. It only changes the
        // sidebar's internal proportion: pane sizes and PTY sizes do not move,
        // so this deliberately does not touch `HoldResize`/`HoldPty`.
        let section_group = SharedString::from("sidebar-section-splitter");
        let section_splitter = div()
            .id("sidebar-section-splitter")
            .relative()
            .h(px(SIDEBAR_SECTION_SPLITTER))
            .flex_shrink_0()
            .group(section_group.clone())
            .cursor(CursorStyle::ResizeUpDown)
            .on_drag(SidebarSectionDrag, |_, _, _, cx| {
                cx.new(|_| HorizontalDragGhost)
            })
            .on_click(cx.listener(|this, event: &ClickEvent, _window, cx| {
                let is_double = matches!(
                    event,
                    ClickEvent::Mouse(MouseClickEvent { down, .. }) if down.click_count >= 2
                );
                if is_double {
                    this.settings.sidebar_workspaces_height =
                        cob_config::DEFAULT_SIDEBAR_WORKSPACES_HEIGHT;
                    this.save_settings();
                    cx.notify();
                }
            }))
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(|this, _event, _window, cx| {
                    this.save_settings();
                    cx.notify();
                }),
            )
            .on_mouse_up_out(
                MouseButton::Left,
                cx.listener(|this, _event, _window, cx| {
                    this.save_settings();
                    cx.notify();
                }),
            )
            .child(
                div()
                    .absolute()
                    .inset_0()
                    .flex()
                    .items_center()
                    .child(kit::hline(&self.theme, section_group.clone())),
            );

        let session_header = div()
            .h(px(SIDEBAR_SESSION_HEADER))
            .px_4()
            .flex_shrink_0()
            .flex()
            .items_center()
            .gap_2()
            .child(
                div()
                    .flex_1()
                    .min_w(px(0.0))
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(
                        div()
                            .text_size(crate::ui::ui_size(11.0))
                            .font_weight(gpui::FontWeight::SEMIBOLD)
                            .text_color(rgba(self.theme.faint))
                            .child(self.tr("SESSIONS", "会话")),
                    ),
            )
            .child(
                kit::text_action(
                    div()
                        .id("agent-status-help")
                        .w(px(18.0))
                        .h(px(18.0))
                        .flex()
                        .items_center()
                        .justify_center()
                        .rounded(px(self.theme.metrics().radius_sm)),
                    &self.theme,
                    kit::ActionTone::Inherit,
                )
                .tooltip({
                    let theme = self.theme.clone();
                    let line = self.tr("Status colours", "指示灯颜色").to_string();
                    move |_window, cx| {
                        cx.new(|_| TextTooltip::new(theme.clone(), vec![line.clone()]))
                            .into()
                    }
                })
                .on_click(cx.listener(|this, event: &ClickEvent, window, cx| {
                    this.open_context_menu(
                        ContextMenuTarget::AgentStatusLegend,
                        f32::from(event.position().x),
                        f32::from(event.position().y) + 4.0,
                        window,
                        cx,
                    );
                }))
                .child(svg_path_icon(TIP_ICON, self.theme.muted, 14.0)),
            );

        let mut session_rows = Vec::new();
        let show_all = self.sessions_show_all;
        for session in &sessions {
            let workspace_id = session.workspace_id.clone();
            let tab_id = session.tab_id.clone();
            let pane_id = session.pane_id.clone();
            let menu_workspace_id = workspace_id.clone();
            let menu_tab_id = tab_id.clone();
            let menu_pane_id = pane_id.clone();
            let active = session.active;
            let status = session.status;
            let finished_unread = session.finished_unread;
            let tab_index = session.tab_index;
            // While the list spans workspaces it is a navigation view, not the
            // session reorder surface: dragging between workspaces is not a
            // meaningful move, so rows do not accept drops at all.
            let drop_target = if show_all {
                None
            } else {
                self.sidebar_drop_target
                    .as_ref()
                    .filter(|_| cx.has_active_drag())
                    .and_then(|target| match target {
                        SidebarDropTarget::Session {
                            workspace_id,
                            pane_id,
                            after_target,
                        } if workspace_id == &session.workspace_id
                            && pane_id == &session.pane_id =>
                        {
                            Some(*after_target)
                        }
                        _ => None,
                    })
            };
            let is_drop_target = drop_target.is_some();
            let drop_after = drop_target;
            let drag = SidebarDragItem::Session {
                workspace_id: workspace_id.clone(),
                pane_id: pane_id.clone(),
                label: SharedString::from(session.title.clone()),
            };
            let drag_theme = self.theme.clone();
            let drag_entity = cx.entity().downgrade();
            let drop_entity = cx.entity().downgrade();
            let target_workspace = workspace_id.clone();
            let target_pane = pane_id.clone();
            let row_target = SidebarDropTarget::Session {
                workspace_id: target_workspace.clone(),
                pane_id: target_pane.clone(),
                after_target: false,
            };
            let drop_target_workspace = workspace_id.clone();
            let drop_target_pane = pane_id.clone();
            let agent_badge = session.agent_tag.clone().map(|(name, color)| {
                div()
                    .flex_shrink_0()
                    .whitespace_nowrap()
                    .px_1()
                    .rounded(px(self.theme.metrics().radius_sm))
                    .text_xs()
                    .text_color(rgba(color))
                    .child(name)
            });
            // The whole-host view marks every row with its workspace, so a
            // session can be found without switching workspaces first.
            let workspace_name = self
                .workspaces
                .get(&workspace_id)
                .map(|workspace| workspace.name.clone());
            let workspace_label = if show_all {
                workspace_name.clone()
            } else {
                None
            };

            session_rows.push(
                kit::row(
                    div().id(self.element_id("session", &session.pane_id)),
                    &self.theme,
                    kit::RowProps {
                        padding_left: 6.0,
                        ..kit::RowProps::list().selected(active)
                    },
                )
                .mx_1()
                .rounded(px(self.theme.metrics().radius_sm))
                .relative()
                .gap_2()
                .when(is_drop_target, |this| {
                    this.bg(rgba(self.theme.accent_bg_dim))
                })
                .when(!show_all, |row| {
                    row.on_drag(drag, move |drag, _offset, _window, cx| {
                        let _ = drag_entity.update(cx, |this, cx| {
                            this.set_sidebar_drop_target(None, cx);
                        });
                        cx.new(|_| SidebarDragGhost {
                            label: drag.label().clone(),
                            theme: drag_theme.clone(),
                        })
                    })
                    .on_drag_move::<SidebarDragItem>(move |event, _window, cx| {
                        let over_target = event.bounds.contains(&event.event.position);
                        let target = match event.drag(cx) {
                            SidebarDragItem::Session {
                                workspace_id,
                                pane_id,
                                ..
                            } if over_target
                                && workspace_id == &target_workspace
                                && pane_id != &target_pane =>
                            {
                                Some(SidebarDropTarget::Session {
                                    workspace_id: target_workspace.clone(),
                                    pane_id: target_pane.clone(),
                                    after_target: event.event.position.y >= event.bounds.center().y,
                                })
                            }
                            _ => None,
                        };
                        let _ = drop_entity.update(cx, |this, cx| match target {
                            Some(target) => this.set_sidebar_drop_target(Some(target), cx),
                            None => {
                                this.clear_sidebar_drop_target_for(&row_target, cx);
                                if over_target {
                                    this.clear_group_order_preview(cx);
                                }
                            }
                        });
                    })
                    .on_drop(cx.listener(
                        move |this, drag: &SidebarDragItem, _window, cx| {
                            this.drop_sidebar_drag_on(
                                drag,
                                SidebarDropTarget::Session {
                                    workspace_id: drop_target_workspace.clone(),
                                    pane_id: drop_target_pane.clone(),
                                    after_target: false,
                                },
                                cx,
                            );
                        },
                    ))
                })
                .tooltip({
                    // The row truncates a long agent topic; the tooltip carries
                    // the full title so nothing is lost. Scrolling the title
                    // would animate a list row, which this app deliberately
                    // does not do.
                    let title = session.title.clone();
                    let detail = match workspace_name.as_deref() {
                        Some(workspace) if show_all => format!(
                            "{workspace} · {} {} · {}",
                            self.tr("Tab", "标签"),
                            tab_index,
                            self.tr_status(status)
                        ),
                        _ => format!(
                            "{} {} · {}",
                            self.tr("Tab", "标签"),
                            tab_index,
                            self.tr_status(status)
                        ),
                    };
                    let tooltip_theme = self.theme.clone();
                    move |_window, cx| {
                        let lines = vec![title.clone(), detail.clone()];
                        cx.new(|_| TextTooltip::new(tooltip_theme.clone(), lines))
                            .into()
                    }
                })
                .on_click(cx.listener(move |this, _event, window, cx| {
                    if this.workspaces.active_id() != Some(workspace_id.as_str()) {
                        this.switch_workspace(&workspace_id, window, cx);
                    }
                    if this.layout.activate_tab(&tab_id) {
                        this.activate_pane(&tab_id, &pane_id, window, cx);
                    }
                }))
                .on_mouse_down(
                    MouseButton::Right,
                    cx.listener(move |this, event: &gpui::MouseDownEvent, window, cx| {
                        // The row menu only exists inside the active workspace.
                        // Another workspace's row is reached by its left click,
                        // so a right click there consumes the event and shows
                        // nothing rather than the blank-area menu behind it.
                        cx.stop_propagation();
                        if this.workspaces.active_id() != Some(menu_workspace_id.as_str()) {
                            return;
                        }
                        this.open_context_menu(
                            ContextMenuTarget::Session {
                                workspace_id: menu_workspace_id.clone(),
                                tab_id: menu_tab_id.clone(),
                                pane_id: menu_pane_id.clone(),
                            },
                            f32::from(event.position.x),
                            f32::from(event.position.y),
                            window,
                            cx,
                        );
                    }),
                )
                .child(self.session_status_indicator(status, finished_unread, &session.pane_id, cx))
                .child(
                    div()
                        .w(px(10.0))
                        .flex_shrink_0()
                        .text_size(crate::ui::ui_size(10.0))
                        .text_color(rgba(self.theme.dim))
                        .child(tab_index.to_string()),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w(px(0.0))
                        .truncate()
                        .text_sm()
                        .text_color(if active {
                            rgba(self.theme.text)
                        } else {
                            rgba(self.theme.text_secondary)
                        })
                        .child(session.title.clone()),
                )
                .children(agent_badge)
                .when_some(workspace_label, |this, label| {
                    this.child(
                        div()
                            .flex_shrink_0()
                            .max_w(px(64.0))
                            .overflow_hidden()
                            .truncate()
                            .text_xs()
                            .text_color(rgba(self.theme.dim))
                            .child(label),
                    )
                })
                .when_some(drop_after, |this, after_target| {
                    this.child(self.sidebar_insertion_line(after_target))
                })
                .into_any_element(),
            );
        }

        let has_panes = self.layout.tabs.iter().any(|tab| !tab.leaves().is_empty())
            || (self.sessions_show_all
                && self
                    .spaces
                    .values()
                    .any(|space| space.layout.tabs.iter().any(|tab| !tab.leaves().is_empty())));
        // The whole-host view lists Agent sessions only, so its empty state is
        // always the quiet "panes exist but no agent" form.
        let shows_terminals = !self.sessions_show_all && show_terminals;
        let session_empty = if active_workspace_id.is_none() {
            Some(
                div()
                    .px_4()
                    .py_3()
                    .text_xs()
                    .text_color(rgba(self.theme.dim))
                    .child(self.tr("no workspace", "没有工作区"))
                    .into_any_element(),
            )
        } else if sessions.is_empty() && !shows_terminals && has_panes {
            None
        } else if sessions.is_empty() {
            Some(
                div()
                    .px_4()
                    .py_3()
                    .flex()
                    .flex_col()
                    .items_start()
                    .gap_2()
                    .child(div().text_xs().text_color(rgba(self.theme.dim)).child(
                        if self.sessions_show_all {
                            self.tr("No sessions on this host yet.", "该主机还没有会话。")
                        } else {
                            self.tr(
                                "This workspace has no sessions yet.",
                                "这个工作区还没有会话。",
                            )
                        },
                    ))
                    .child(
                        kit::button(
                            div().id("new-session-empty"),
                            &self.theme,
                            kit::ButtonKind::Ghost,
                            kit::ButtonSize::Compact,
                        )
                        .on_click(cx.listener(|this, _event, window, cx| {
                            this.open_new_tab_dialog(window, cx);
                        }))
                        .child(self.tr("New session", "新建会话")),
                    )
                    .into_any_element(),
            )
        } else {
            None
        };

        div()
            .id("sidebar")
            .w(px(self.settings.sidebar_width))
            .h_full()
            .flex_shrink_0()
            .flex()
            .flex_col()
            .bg(self.chrome_bg(self.theme.panel))
            .on_drag_move::<SidebarResizeDrag>(cx.listener(
                |this, event: &gpui::DragMoveEvent<SidebarResizeDrag>, _window, cx| {
                    let width = f32::from(event.event.position.x - event.bounds.origin.x);
                    let width = width.clamp(200.0, 360.0);
                    // Clamped moves change nothing; do not repaint for them.
                    if width != this.settings.sidebar_width {
                        this.settings.sidebar_width = width;
                        cx.notify();
                    }
                },
            ))
            .on_drag_move::<SidebarSectionDrag>(cx.listener(
                |this, event: &gpui::DragMoveEvent<SidebarSectionDrag>, window, cx| {
                    let available = (logical_window_size(window).1 - TITLEBAR_HEIGHT).max(0.0);
                    let max = (available
                        - TOP_BAR_HEIGHT
                        - SIDEBAR_SECTION_SPLITTER
                        - SIDEBAR_SESSION_HEADER
                        - SIDEBAR_TOGGLE_HEIGHT
                        - MIN_SESSION_PANEL)
                        .max(MIN_WORKSPACE_LIST);
                    let height = (f32::from(event.event.position.y - event.bounds.origin.y)
                        - TOP_BAR_HEIGHT)
                        .clamp(MIN_WORKSPACE_LIST, max);
                    // Clamped moves change nothing; do not repaint for them.
                    if height != this.settings.sidebar_workspaces_height {
                        this.settings.sidebar_workspaces_height = height;
                        cx.notify();
                    }
                },
            ))
            .child(workspace_header)
            .child(
                div()
                    .id("workspace-scroll")
                    .h(px(workspace_height))
                    .flex_shrink_0()
                    .overflow_y_scroll()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .py_1()
                    .track_focus(&self.workspace_focus)
                    // Clicking the list gives it the keyboard so arrows and
                    // Enter drive the tree; activating a workspace still moves
                    // focus to its terminal.
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|this, _event, window, cx| {
                            this.workspace_focus.focus(window, cx);
                            cx.notify();
                        }),
                    )
                    // The blank part of the list (and the empty state) offers
                    // the same "new window / workspace / SSH" menu as the
                    // header `+`.
                    // Rows stop propagation, so their own menu still wins.
                    .on_mouse_down(
                        MouseButton::Right,
                        cx.listener(|this, event: &gpui::MouseDownEvent, window, cx| {
                            cx.stop_propagation();
                            this.open_context_menu(
                                ContextMenuTarget::WorkspaceArea,
                                f32::from(event.position.x),
                                f32::from(event.position.y),
                                window,
                                cx,
                            );
                        }),
                    )
                    // Dropping on the blank part of the list moves the row out
                    // of its group to the end of the top level. Row handlers
                    // consume their own drops first.
                    .on_drop(cx.listener(|this, drag: &SidebarDragItem, _window, cx| {
                        if let SidebarDragItem::Workspace { host, id, .. } = drag {
                            let host = host.clone();
                            let id = id.clone();
                            this.move_workspace_to_top_level_on_host(host.as_deref(), &id, cx);
                        }
                    }))
                    .children(workspace_rows)
                    .children(workspace_empty),
            )
            .child(section_splitter)
            .child(session_header)
            .child(
                div()
                    .id("session-scroll")
                    .flex_1()
                    .min_h(px(0.0))
                    .overflow_y_scroll()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .py_1()
                    // Blank-area menu: widen the list to the whole host or
                    // narrow it back to the current workspace. Session rows
                    // stop propagation, so their own menu still wins.
                    .on_mouse_down(
                        MouseButton::Right,
                        cx.listener(|this, event: &gpui::MouseDownEvent, window, cx| {
                            cx.stop_propagation();
                            this.open_context_menu(
                                ContextMenuTarget::SessionArea,
                                f32::from(event.position.x),
                                f32::from(event.position.y),
                                window,
                                cx,
                            );
                        }),
                    )
                    .children(session_rows)
                    .children(session_empty),
            )
            .when(self.error.is_some(), |this| {
                this.child(
                    div()
                        .id("error-banner")
                        .mx_3()
                        .mb_2()
                        .p_2()
                        .rounded(px(self.theme.metrics().radius_md))
                        .bg(rgba(self.theme.danger_bg))
                        .text_xs()
                        .text_color(rgba(self.theme.danger_text))
                        .flex()
                        .items_start()
                        .gap_2()
                        // A stale background failure (for example an SFTP
                        // timeout that a retry already recovered from) must not
                        // pin the sidebar forever: clicking the banner
                        // dismisses it.
                        .on_click(cx.listener(|this, _: &gpui::ClickEvent, _window, cx| {
                            this.error = None;
                            cx.notify();
                        }))
                        .child(div().flex_1().child(self.error.clone().unwrap_or_default()))
                        .child(div().child("×")),
                )
            })
            .child(
                kit::rail_button(
                    div()
                        .id("collapse-sidebar-bottom")
                        .w_full()
                        .h(px(SIDEBAR_TOGGLE_HEIGHT))
                        .flex_shrink_0()
                        .flex()
                        .items_center()
                        .border_t_1()
                        .border_color(rgba(self.theme.border))
                        .text_size(crate::ui::ui_size(11.0))
                        .text_color(rgba(self.theme.muted)),
                    &self.theme,
                    false,
                )
                .rounded_tl(px(0.0))
                .rounded_tr(px(0.0))
                .on_click(cx.listener(|this, _event, _window, cx| {
                    this.sidebar_open = false;
                    cx.notify();
                }))
                .child(
                    div()
                        .w(px(DOCK_RAIL_WIDTH))
                        .h_full()
                        .flex_shrink_0()
                        .flex()
                        .items_center()
                        .justify_center()
                        .child(svg_path_icon(SIDEBAR_COLLAPSE_ICON, self.theme.muted, 16.0)),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w(px(0.0))
                        .truncate()
                        .child(self.tr("Collapse workspace sidebar", "折叠工作区侧栏")),
                ),
            )
    }
    pub(super) fn sidebar_gutter(&self, cx: &mut Context<Self>) -> AnyElement {
        let group = SharedString::from("sidebar-splitter");
        div()
            .relative()
            .w(px(SPLITTER_WIDTH))
            .h_full()
            .flex_shrink_0()
            // The seam fills its 1px layout column, and its base is painted
            // one pixel wider: GPUI can leave a one-device-pixel crack after a
            // 1px flex item at fractional scaling, and the window is
            // composited over the desktop while the material is on (the root
            // no longer paints a background, see
            // docs/PERF-NO-GPU-2026-11-12.md). The well (painted after this
            // seam) hides the overlap; the sidebar side needs no overlap
            // because it is painted before the seam.
            .child(
                div()
                    .absolute()
                    .top_0()
                    .left_0()
                    .w(px(SPLITTER_WIDTH * 2.0))
                    .h_full()
                    .bg(self.splitter_bg()),
            )
            .child(
                div()
                    .id("sidebar-resizer")
                    // Extends over the sidebar content; keep its clicks from
                    // selecting rows underneath.
                    .occlude()
                    .group(group.clone())
                    .absolute()
                    .top_0()
                    .left(px(-(SPLITTER_GRAB_WIDTH - SPLITTER_WIDTH)))
                    .w(px(SPLITTER_GRAB_WIDTH))
                    .h_full()
                    .cursor(CursorStyle::ResizeLeftRight)
                    .on_drag(SidebarResizeDrag, |_, _, _, cx| cx.new(|_| DragGhost))
                    .on_mouse_up(
                        MouseButton::Left,
                        cx.listener(|this, _event, _window, cx| {
                            this.save_settings();
                            cx.notify();
                        }),
                    )
                    .on_mouse_up_out(
                        MouseButton::Left,
                        cx.listener(|this, _event, _window, cx| {
                            this.save_settings();
                            cx.notify();
                        }),
                    )
                    .child(
                        kit::vline(&self.theme, group.clone())
                            .absolute()
                            .top_0()
                            .right_0(),
                    ),
            )
            .into_any_element()
    }

    /// The centre column owns the tab bar and pane well. Terminal entities
    /// remain children of this view, so their output still repaints only the
    /// terminal that produced it.
    pub(super) fn render_terminal_workspace(
        &self,
        pane_tabs_scroll: ScrollHandle,
        pane_tabs_active_seen: &RefCell<Option<String>>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let covering_modal = crate::gpu::is_software() && self.keyboard_owner().covers_window();
        let content = if covering_modal {
            div().size_full().into_any_element()
        } else {
            let active_root = self.layout.active().and_then(|tab| {
                // A zoomed pane replaces the whole split tree for painting; the
                // layout itself keeps every pane so unzoom restores it.
                match tab.zoomed_pane() {
                    Some(pane_id) => Some((tab.id.clone(), PaneNode::leaf(pane_id))),
                    None => tab.root.clone().map(|root| (tab.id.clone(), root)),
                }
            });
            if let Some((tab_id, root)) = active_root {
                self.render_node(&tab_id, &root, window, cx)
            } else if self.is_remote() {
                let no_workspace = self.workspaces.active().is_none();
                div()
                    .size_full()
                    .flex()
                    .flex_col()
                    .items_center()
                    .justify_center()
                    .gap_3()
                    .text_color(rgba(self.theme.muted))
                    .child(if no_workspace {
                        self.tr("No remote folder is open.", "还没有打开远程目录。")
                    } else {
                        self.tr("Opening the remote workspace…", "正在打开远程工作区…")
                    })
                    .when(no_workspace, |this| {
                        this.child(
                            kit::button(
                                div().id("open-remote-folder"),
                                &self.theme,
                                kit::ButtonKind::Primary,
                                kit::ButtonSize::Dialog,
                            )
                            .on_click(cx.listener(|this, _event, window, cx| {
                                this.open_workspace_modal(window, cx);
                            }))
                            .child(self.tr("Open Remote Folder…", "打开远程目录…")),
                        )
                    })
                    .into_any_element()
            } else {
                div()
                    .size_full()
                    .flex()
                    .items_center()
                    .justify_center()
                    .text_color(rgba(self.theme.muted))
                    .child(self.tr(
                        "No session. Press + in the tab bar.",
                        "没有会话。点击标签栏的 + 新建。",
                    ))
                    .into_any_element()
            }
        };
        let tab_bar = if covering_modal {
            div().into_any_element()
        } else {
            self.tab_bar(&pane_tabs_scroll, pane_tabs_active_seen, window, cx)
                .into_any_element()
        };
        div()
            .relative()
            .flex_grow_1()
            .flex_shrink_1()
            .flex_basis(px(0.0))
            .min_w(px(0.0))
            .min_h(px(0.0))
            .flex()
            .flex_col()
            .overflow_hidden()
            .child(tab_bar)
            .child(
                // The pane well matches the pane surface. With frosted panes it
                // is the same translucent content plane, so the p_2 gutter
                // cannot show a darker seam; otherwise it stays the opaque
                // window background.
                div()
                    .flex_grow_1()
                    .flex_shrink_1()
                    .flex_basis(px(0.0))
                    .min_h(px(0.0))
                    .relative()
                    // Pulled up one logical pixel under the tab bar. At
                    // 125%/150% scaling the bar's bottom edge and this plane's
                    // top edge land on the same fractional device pixel, and
                    // the row between them is painted by neither. The overlap
                    // makes this plane's own background own that row.
                    .mt(px(-1.0))
                    .overflow_hidden()
                    .p_2()
                    .bg(self.pane_well_bg())
                    .child(self.chrome_rule_top(self.theme.border))
                    .child(content),
            )
            .into_any_element()
    }

    pub(super) fn tab_bar(
        &self,
        pane_tabs_scroll: &ScrollHandle,
        pane_tabs_active_seen: &RefCell<Option<String>>,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let pane_tabs_scroll = pane_tabs_scroll.clone();
        let mut tabs = Vec::new();
        let active = self.layout.active_tab.clone();
        // The strip scrolls sideways once the tabs outgrow the window, so the
        // active tab must be brought back into view. Every activation source
        // (click, shortcut, sidebar, a new tab, a restored layout) ends up in
        // `Layout::active_tab`, so comparing it here covers all of them.
        let active_changed = pane_tabs_active_seen.borrow().as_deref() != active.as_deref();
        if active_changed {
            if let Some(index) = active
                .as_deref()
                .and_then(|id| self.layout.tabs.iter().position(|tab| tab.id == id))
            {
                pane_tabs_scroll.scroll_to_item(index);
            }
            *pane_tabs_active_seen.borrow_mut() = active.clone();
        }
        let tab_drag_target = self
            .tab_drag_target
            .clone()
            .filter(|_| cx.has_active_drag());
        for tab in &self.layout.tabs {
            let is_active = active.as_deref() == Some(tab.id.as_str());
            let title = tab.title.clone();
            let title_for_label = title.clone();
            let title_for_rename = title.clone();
            // A zoomed pane keeps its split layout alive behind the zoom, so
            // the tab advertises the state next to its name.
            let tab_zoomed = tab.is_zoomed();
            let tab_id = tab.id.clone();
            let tab_id_for_close = tab.id.clone();
            let tab_id_for_rename = tab.id.clone();
            let tab_id_for_menu = tab.id.clone();
            let tab_id_for_drag_target = tab.id.clone();
            let tab_id_for_drag_drop = tab.id.clone();
            let tab_drag = TabDrag {
                tab_id: tab.id.clone(),
                label: SharedString::from(title.clone()),
            };
            let tab_drag_theme = self.theme.clone();
            let tab_drag_entity = cx.entity().downgrade();
            let drop_target_entity = cx.entity().downgrade();
            let drop_after = tab_drag_target
                .as_ref()
                .filter(|target| target.tab_id == tab.id)
                .map(|target| target.after_target);
            let is_drop_target = drop_after.is_some();
            let tab_status = self.tab_status_indicator(tab, cx);
            tabs.push(
                kit::editor_tab(
                    div().id(self.element_id("tab", &tab_id)),
                    &self.theme,
                    is_active,
                )
                // The strip scrolls instead of shrinking the tabs: keep the
                // natural width so the overflow has somewhere to go.
                .flex_shrink_0()
                .relative()
                .when(is_drop_target, |this| {
                    this.bg(rgba(self.theme.accent_bg_dim))
                })
                .on_drag(tab_drag, move |drag, _offset, _window, cx| {
                    let _ = tab_drag_entity.update(cx, |this, cx| {
                        this.set_tab_drag_target(None, cx);
                    });
                    cx.new(|_| TabDragGhost {
                        label: drag.label.clone(),
                        theme: tab_drag_theme.clone(),
                    })
                })
                .on_drag_move::<TabDrag>(move |event, _window, cx| {
                    let over_target = event.bounds.contains(&event.event.position)
                        && event.drag(cx).tab_id != tab_id_for_drag_target;
                    let target = over_target.then(|| TabDropTarget {
                        tab_id: tab_id_for_drag_target.clone(),
                        after_target: event.event.position.x >= event.bounds.center().x,
                    });
                    let _ = drop_target_entity.update(cx, |this, cx| match target {
                        Some(target) => this.set_tab_drag_target(Some(target), cx),
                        None => this.clear_tab_drag_target_for(&tab_id_for_drag_target, cx),
                    });
                })
                .on_drop(cx.listener(move |this, drag: &TabDrag, _window, cx| {
                    this.drop_tab_drag(drag, &tab_id_for_drag_drop, cx);
                }))
                .on_mouse_down(
                    MouseButton::Right,
                    cx.listener(move |this, event: &gpui::MouseDownEvent, window, cx| {
                        cx.stop_propagation();
                        this.open_context_menu(
                            ContextMenuTarget::Tab(tab_id_for_menu.clone()),
                            f32::from(event.position.x),
                            f32::from(event.position.y),
                            window,
                            cx,
                        );
                    }),
                )
                .on_click(cx.listener(move |this, event, window, cx| {
                    let is_double = matches!(
                        event,
                        ClickEvent::Mouse(MouseClickEvent { down, .. })
                            if down.click_count >= 2
                    );
                    if is_double {
                        this.begin_rename(
                            RenameTarget::Tab(tab_id_for_rename.clone()),
                            &title_for_rename,
                            window,
                            cx,
                        );
                    } else {
                        this.activate_tab(&tab_id, window, cx);
                    }
                }))
                .child(tab_status)
                .child(kit::editor_tab_label(div(), &self.theme, is_active).child(title_for_label))
                .when(tab_zoomed, |this| {
                    this.child(kit::zoom_marker(div(), &self.theme).child("Z"))
                })
                .child(
                    kit::tab_close(
                        div().id(self.element_id("close-tab", &tab_id_for_close)),
                        &self.theme,
                    )
                    .on_mouse_down(MouseButton::Left, |_event, _window, cx| {
                        cx.stop_propagation();
                    })
                    .on_click(cx.listener(move |this, _event, _window, cx| {
                        this.close_tab(&tab_id_for_close, cx);
                    }))
                    .child("×"),
                )
                .when_some(drop_after, |this, after_target| {
                    let edge = if after_target {
                        div()
                            .absolute()
                            .top_0()
                            .bottom_0()
                            .right_0()
                            .w(px(2.0))
                            .bg(rgba(self.theme.accent))
                    } else {
                        div()
                            .absolute()
                            .top_0()
                            .bottom_0()
                            .left_0()
                            .w(px(2.0))
                            .bg(rgba(self.theme.accent))
                    };
                    this.child(edge)
                }),
            );
        }

        div()
            .relative()
            .h(px(TOP_BAR_HEIGHT))
            .flex()
            .items_center()
            .bg(self.chrome_bg(self.theme.panel))
            .child(
                // The tabs live in their own horizontal scroll container. It
                // sizes to its content and shrinks to the available width, so
                // the `+` button stays reachable no matter how many tabs are
                // open, and a vertical wheel over the row scrolls it sideways.
                div()
                    .id("pane-tabs-scroll")
                    .min_w(px(0.0))
                    .h_full()
                    .flex()
                    .items_center()
                    .overflow_x_scroll()
                    .track_scroll(&pane_tabs_scroll)
                    .on_scroll({
                        let handle = pane_tabs_scroll.clone();
                        cx.listener(move |_this, event: &gpui::ScrollEvent, _window, cx| {
                            let delta = event.delta.pixel_delta(px(20.0));
                            let offset = handle.offset();
                            let max_x = f32::from(handle.max_offset().x);
                            let next =
                                (f32::from(offset.x) + f32::from(delta.x) + f32::from(delta.y))
                                    .clamp(-max_x, 0.0);
                            if px(next) != offset.x {
                                handle.set_offset(Point {
                                    x: px(next),
                                    y: px(0.0),
                                });
                                cx.notify();
                            }
                            cx.stop_propagation();
                        })
                    })
                    .children(tabs),
            )
            .child(
                kit::icon_button(
                    div()
                        .id("new-tab")
                        .px_3()
                        .h_full()
                        .flex()
                        .items_center()
                        .flex_shrink_0()
                        .text_color(rgba(self.theme.muted)),
                    &self.theme,
                )
                .on_click(cx.listener(|this, _event, window, cx| {
                    this.open_new_tab_dialog(window, cx);
                }))
                .child("+"),
            )
            .child(div().flex_1())
            // The rule is a child, not a border; see `chrome_rule`. A border
            // leaves a transparent 1px crack between the tab bar and the pane
            // well below it at fractional scaling.
            .child(self.chrome_rule(self.theme.border))
    }

    /// A splitter drag started: hold both grid reflow and PTY size syncs in
    /// every pane of the active workspace, so the grid (and the program) never
    /// sees intermediate widths while the divider moves. The pane may clip
    /// the old grid until release. Each hold releases on its own after a
    /// timeout of inactivity, so a drag that dies without a mouse-up cannot
    /// leave the terminal size stale.
    fn begin_split_drag(&mut self, cx: &gpui::App) {
        for pane in self.panes.values() {
            let session = &pane.view.read(cx).session;
            session.hold_resize(true);
            session.hold_pty(true);
        }
    }

    /// A splitter drag ended: apply the newest held grid size once, then
    /// release the PTY holds so each pane flushes its settled size
    /// immediately instead of waiting for the settle window.
    fn end_split_drag(&mut self, cx: &gpui::App) {
        for pane in self.panes.values() {
            let session = &pane.view.read(cx).session;
            session.hold_resize(false);
            session.hold_pty(false);
        }
    }

    pub(super) fn render_node(
        &self,
        tab_id: &str,
        node: &PaneNode,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        match node {
            PaneNode::Leaf { pane_id } => self.render_pane(tab_id, pane_id, window, cx),
            PaneNode::Split {
                split_id,
                direction,
                ratio,
                first,
                second,
            } => {
                let first_el = self.render_node(tab_id, first, window, cx);
                let second_el = self.render_node(tab_id, second, window, cx);
                let entity = cx.entity();
                let drag = SplitDrag {
                    tab_id: tab_id.to_string(),
                    split_id: split_id.clone(),
                };
                let reset_entity = entity.clone();
                let reset_tab = tab_id.to_string();
                let reset_split = split_id.clone();
                // The visible divider is a 1px line; the grab area is a wider
                // transparent overlay painted after both panes, so the mouse
                // can grab it from either side without stealing layout space.
                let group_name = self.element_id("split-handle", &split_id);
                let handle = div()
                    .id(self.element_id("split", &split_id))
                    // The grab area overlaps the neighbouring pane; occlude so
                    // its clicks never reach that pane's terminal (which would
                    // start a selection and move the shell caret).
                    .occlude()
                    .group(group_name.clone())
                    .cursor(match direction {
                        SplitDirection::Row => CursorStyle::ResizeLeftRight,
                        SplitDirection::Column => CursorStyle::ResizeUpDown,
                    })
                    .on_click(move |event, _window, cx| {
                        let is_double = matches!(
                            event,
                            ClickEvent::Mouse(MouseClickEvent { down, .. })
                                if down.click_count >= 2
                        );
                        if is_double {
                            let _ = reset_entity.update(cx, |this, cx| {
                                this.layout.set_ratio(&reset_tab, &reset_split, 0.5);
                                this.persist_layouts(cx);
                                cx.notify();
                            });
                        }
                    })
                    .on_mouse_up(
                        MouseButton::Left,
                        cx.listener(|this, _event, _window, cx| {
                            this.persist_layouts(cx);
                            this.end_split_drag(cx);
                            cx.notify();
                        }),
                    )
                    .on_mouse_up_out(
                        MouseButton::Left,
                        cx.listener(|this, _event, _window, cx| {
                            this.persist_layouts(cx);
                            this.end_split_drag(cx);
                            cx.notify();
                        }),
                    )
                    .on_drag(drag, {
                        let hold_entity = entity.clone();
                        move |_value, _point, _window, cx| {
                            // Hold every pane's PTY sync while the divider is
                            // dragged, so the programs never re-render at
                            // intermediate widths (see docs/RESIZE.md).
                            let _ = hold_entity.update(cx, |this, cx| {
                                this.begin_split_drag(cx);
                            });
                            cx.new(|_| DragGhost)
                        }
                    });
                let container = match direction {
                    SplitDirection::Row => div()
                        .relative()
                        .flex()
                        .flex_row()
                        .size_full()
                        .child(
                            div()
                                .w(relative(*ratio))
                                .h_full()
                                .overflow_hidden()
                                .child(first_el),
                        )
                        .child(div().w(px(1.0)).h_full())
                        .child(div().flex_1().h_full().overflow_hidden().child(second_el))
                        .child(
                            // The grab area lives on the second pane's side so
                            // it never covers the first pane's terminal
                            // scrollbar at the right edge.
                            handle
                                .absolute()
                                .top_0()
                                .left(relative(*ratio))
                                .w(px(SPLITTER_GRAB_WIDTH))
                                .h_full()
                                .child(
                                    kit::vline(&self.theme, group_name.clone())
                                        .absolute()
                                        .top_0()
                                        .left_0(),
                                ),
                        ),
                    SplitDirection::Column => div()
                        .relative()
                        .flex()
                        .flex_col()
                        .size_full()
                        .child(
                            div()
                                .h(relative(*ratio))
                                .w_full()
                                .overflow_hidden()
                                .child(first_el),
                        )
                        .child(div().w_full().h(px(1.0)))
                        .child(div().flex_1().w_full().overflow_hidden().child(second_el))
                        .child(
                            // Same as the row split: grab inside the second
                            // pane, away from the first pane's scrollbar.
                            handle
                                .absolute()
                                .top(relative(*ratio))
                                .left_0()
                                .w_full()
                                .h(px(SPLITTER_GRAB_WIDTH))
                                .child(
                                    kit::hline(&self.theme, group_name.clone())
                                        .absolute()
                                        .top_0()
                                        .left_0(),
                                ),
                        ),
                };
                let split_direction = *direction;
                let listen_split_id = split_id.clone();
                container
                    .on_drag_move::<SplitDrag>(move |event, _window, cx| {
                        let drag = event.drag(cx).clone();
                        if drag.split_id != listen_split_id {
                            return;
                        }
                        let ratio = match split_direction {
                            SplitDirection::Row => {
                                (event.event.position.x - event.bounds.origin.x)
                                    / event.bounds.size.width
                            }
                            SplitDirection::Column => {
                                (event.event.position.y - event.bounds.origin.y)
                                    / event.bounds.size.height
                            }
                        };
                        let _ = entity.update(cx, |this, cx| {
                            // The divider stops at MIN_RATIO/MAX_RATIO while the
                            // pointer keeps moving; a repaint there would cost a
                            // whole window for no visual change.
                            let clamped = ratio.clamp(cob_layout::MIN_RATIO, cob_layout::MAX_RATIO);
                            if this.layout.split_ratio(&drag.tab_id, &drag.split_id)
                                != Some(clamped)
                            {
                                this.layout.set_ratio(&drag.tab_id, &drag.split_id, clamped);
                                cx.notify();
                            }
                        });
                    })
                    .into_any_element()
            }
        }
    }

    pub(super) fn render_pane(
        &self,
        tab_id: &str,
        pane_id: &str,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let Some(pane) = self.panes.get(pane_id) else {
            if self.pending_panes.contains(pane_id) {
                // Keep the split's header height so the neighbouring live
                // pane does not jump when the session lands. The header keeps
                // a close button: on a loaded server the handshake can sit in
                // "connecting…" until the timeout, and closing the reserved
                // half also aborts that connection.
                let message = self.tr("connecting…", "连接中…");
                let active = self
                    .layout
                    .tab(tab_id)
                    .and_then(|tab| tab.active_pane.as_deref())
                    == Some(pane_id);
                let pane_id_close = pane_id.to_string();
                return div()
                    .size_full()
                    .flex()
                    .flex_col()
                    .overflow_hidden()
                    .child(
                        div()
                            .h(px(27.0))
                            .px_2()
                            .flex()
                            .items_center()
                            .gap_2()
                            .bg(self.pane_header_bg(active, false))
                            .border_b_2()
                            .border_color(rgba(if active {
                                self.theme.accent_border
                            } else {
                                self.theme.border
                            }))
                            .child(
                                div()
                                    .flex_1()
                                    .min_w(px(0.0))
                                    .truncate()
                                    .text_xs()
                                    .text_color(rgba(self.theme.muted))
                                    .child(message),
                            )
                            .child(
                                kit::toolbar_button(
                                    div()
                                        .id(self.element_id("close-pending-pane", pane_id))
                                        .px_1()
                                        .rounded(px(self.theme.metrics().radius_sm))
                                        .text_xs()
                                        .text_color(rgba(self.theme.muted)),
                                    &self.theme,
                                )
                                .on_click(cx.listener(move |this, _event, _window, cx| {
                                    // Cancel the connection this half is
                                    // waiting on, then drop its layout node.
                                    cx.stop_propagation();
                                    this.close_pane(&pane_id_close, cx);
                                }))
                                .child("×"),
                            ),
                    )
                    .child(
                        div()
                            .flex_grow_1()
                            .flex_shrink_1()
                            .flex_basis(px(0.0))
                            .flex()
                            .items_center()
                            .justify_center()
                            .text_xs()
                            .text_color(rgba(self.theme.muted))
                            .child(message),
                    )
                    .into_any_element();
            }
            return div()
                .size_full()
                .flex()
                .items_center()
                .justify_center()
                .text_xs()
                .text_color(rgba(self.theme.muted))
                .child(self.tr("pane unavailable", "窗格不可用"))
                .into_any_element();
        };
        let active = self
            .layout
            .tab(tab_id)
            .and_then(|tab| tab.active_pane.as_deref())
            == Some(pane_id);
        let zoomed = self
            .layout
            .tab(tab_id)
            .is_some_and(|tab| tab.zoomed_pane() == Some(pane_id));
        // A dragged pane header is over this pane: releasing swaps the two.
        // The drag check keeps a target that outlived its drag (a release
        // over the splitter, which occludes the pane) from painting a hint.
        let is_drag_target =
            cx.has_active_drag() && self.pane_drag_target.as_deref() == Some(pane_id);
        // A single-pane tab is already full-area, so the button is inert.
        let can_zoom = self.layout.tab(tab_id).is_some_and(|tab| tab.can_zoom());
        let zoom_color = if zoomed {
            self.theme.accent
        } else if can_zoom {
            self.theme.muted
        } else {
            self.theme.border_strong
        };
        // The header stays a shell label: agent names/status live in the
        // sidebar, and the host is already in the title bar and the OS
        // caption. A user rename still wins so double-click rename remains
        // visible. Rename starts from the label that is on screen (`bash`),
        // not from the generated `user@host` title behind it.
        let title_for_label = self.pane_header_label(pane);
        let title_for_rename = title_for_label.clone();
        let view = pane.view.clone();
        let tab_id_owned = tab_id.to_string();
        let pane_id_owned = pane_id.to_string();
        let pane_id_close = pane_id.to_string();
        let pane_id_rename = pane_id.to_string();
        let pane_id_for_menu = pane_id.to_string();
        let tab_id_for_menu = tab_id.to_string();
        // The title text and the empty middle before the buttons are drag
        // handles. A click still activates the pane and a double-click renames
        // it through the header's handlers.
        let drag_payload = PaneDrag {
            tab_id: tab_id.to_string(),
            pane_id: pane_id.to_string(),
            label: SharedString::from(title_for_label.clone()),
        };
        let drag_ghost_hint =
            SharedString::from(self.tr("Drop it on another pane", "拖到另一个窗格上"));
        let drag_theme = self.theme.clone();
        let drag_entity = cx.entity().downgrade();
        let title_drag_payload = drag_payload.clone();
        let title_drag_ghost_hint = drag_ghost_hint.clone();
        let title_drag_theme = drag_theme.clone();
        let title_drag_entity = drag_entity.clone();

        let header = div()
            .id(self.element_id("pane-header", pane_id))
            .h(px(27.0))
            .px_2()
            .flex()
            .items_center()
            .gap_2()
            .bg(self.pane_header_bg(active, is_drag_target))
            // The active pane gets a 2 px accent underline; the height is the
            // same in every state, so switching panes never nudges the header.
            .border_b_2()
            .border_color(rgba(if is_drag_target {
                self.theme.accent
            } else if active {
                self.theme.accent_border
            } else {
                self.theme.border
            }))
            // No pointer cursor on the header itself: it would be painted
            // after the children and override the drag handle's grab cursor
            // (and the cursor the drag uses while moving). The label keeps it.
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, _event, window, cx| {
                    this.activate_pane(&tab_id_owned, &pane_id_owned, window, cx);
                }),
            )
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(move |this, event: &gpui::MouseDownEvent, window, cx| {
                    cx.stop_propagation();
                    this.open_context_menu(
                        ContextMenuTarget::Pane {
                            tab_id: tab_id_for_menu.clone(),
                            pane_id: pane_id_for_menu.clone(),
                        },
                        f32::from(event.position.x),
                        f32::from(event.position.y),
                        window,
                        cx,
                    );
                }),
            )
            .on_click(cx.listener(move |this, event, window, cx| {
                let is_double = matches!(
                    event,
                    ClickEvent::Mouse(MouseClickEvent { down, .. })
                        if down.click_count >= 2
                );
                if is_double {
                    this.begin_rename(
                        RenameTarget::Pane(pane_id_rename.clone()),
                        &title_for_rename,
                        window,
                        cx,
                    );
                }
            }))
            .child(
                kit::text_action(
                    div()
                        .id(self.element_id("pane-title-drag", pane_id))
                        .text_xs()
                        .on_drag(title_drag_payload, move |drag, _offset, _window, cx| {
                            // Match the empty-middle handle so a drag can start
                            // on the pane name without changing rename or
                            // activation.
                            let _ = title_drag_entity
                                .update(cx, |this, cx| this.set_pane_drag_target(None, cx));
                            let label = drag.label.clone();
                            let hint = title_drag_ghost_hint.clone();
                            cx.new(|_| PaneDragGhost {
                                label,
                                hint,
                                theme: title_drag_theme.clone(),
                            })
                        }),
                    &self.theme,
                    kit::ActionTone::Muted,
                )
                .text_color(rgba(if active {
                    self.theme.text
                } else {
                    self.theme.muted
                }))
                .cursor(CursorStyle::OpenHand)
                .child(title_for_label),
            )
            .when(active && self.prefix_active, |this| {
                // The prefix is keyboard mode, not window state: it belongs to
                // the pane that will receive the next key, so it is painted
                // here instead of in a status bar.
                this.child(
                    div()
                        .flex_shrink_0()
                        .whitespace_nowrap()
                        .px_1()
                        .rounded(px(self.theme.metrics().radius_sm))
                        .bg(rgba(self.theme.accent_bg))
                        .text_size(crate::ui::ui_size(10.0))
                        .text_color(rgba(self.theme.accent))
                        .child(self.prefix_hint()),
                )
            })
            .child(
                // Pressing the empty part of the title row and moving swaps
                // this pane with the pane it is dropped on. The title label
                // carries the same drag payload; keeping this filler separate
                // preserves the buttons' own interactions.
                div()
                    .id(self.element_id("pane-drag", pane_id))
                    .flex_1()
                    .h_full()
                    .cursor(CursorStyle::OpenHand)
                    .on_drag(drag_payload, move |drag, _offset, _window, cx| {
                        // A stale target from the previous drag must not paint
                        // a hint before the pointer has moved.
                        let _ =
                            drag_entity.update(cx, |this, cx| this.set_pane_drag_target(None, cx));
                        let label = drag.label.clone();
                        let hint = drag_ghost_hint.clone();
                        cx.new(|_| PaneDragGhost {
                            label,
                            hint,
                            theme: drag_theme.clone(),
                        })
                    }),
            )
            .child(
                // Zoom sits left of the split buttons: it only changes how the
                // pane area is painted, never the session or the split tree.
                // With a single pane it is disabled, since that pane already
                // fills the tab.
                div()
                    .id(self.element_id("zoom-pane", pane_id))
                    // Same box as the split buttons (their `text_xs` line box),
                    // so the header buttons line up and are equally easy
                    // to click; the glyph is centred in it.
                    .w(px(19.0))
                    .h(px(19.0))
                    .flex()
                    .items_center()
                    .justify_center()
                    .rounded(px(self.theme.metrics().radius_sm))
                    // Zoom only changes the painting; it must not run the
                    // header's activation (which refreshes the FILES/GIT
                    // panels with blocking subprocesses) on the way down.
                    .on_mouse_down(MouseButton::Left, move |_, _, cx| {
                        if can_zoom {
                            cx.stop_propagation();
                        }
                    })
                    .when(can_zoom, |this| kit::toolbar_button(this, &self.theme))
                    .on_click(cx.listener({
                        let tab_id = tab_id.to_string();
                        let pane_id = pane_id.to_string();
                        move |this, _event, _window, cx| {
                            // Keep a fast double click from reaching the
                            // header's rename-on-double-click handler.
                            cx.stop_propagation();
                            this.toggle_pane_zoom(&tab_id, &pane_id, cx);
                        }
                    }))
                    .child(pane_icon(
                        if zoomed { ZOOM_IN_ICON } else { ZOOM_OUT_ICON },
                        zoom_color,
                    )),
            )
            .child(
                kit::toolbar_button(
                    div()
                        .id(self.element_id("split-row", pane_id))
                        .px_1()
                        .rounded(px(self.theme.metrics().radius_sm))
                        .text_xs()
                        .text_color(rgba(self.theme.muted)),
                    &self.theme,
                )
                .on_click(cx.listener({
                    let tab_id = tab_id.to_string();
                    let pane_id = pane_id.to_string();
                    move |this, _event, window, cx| {
                        this.split_pane(
                            tab_id.clone(),
                            pane_id.clone(),
                            SplitDirection::Row,
                            window,
                            cx,
                        );
                    }
                }))
                .child(pane_icon(SPLIT_ROW_ICON, self.theme.muted)),
            )
            .child(
                kit::toolbar_button(
                    div()
                        .id(self.element_id("split-col", pane_id))
                        .px_1()
                        .rounded(px(self.theme.metrics().radius_sm))
                        .text_xs()
                        .text_color(rgba(self.theme.muted)),
                    &self.theme,
                )
                .on_click(cx.listener({
                    let tab_id = tab_id.to_string();
                    let pane_id = pane_id.to_string();
                    move |this, _event, window, cx| {
                        this.split_pane(
                            tab_id.clone(),
                            pane_id.clone(),
                            SplitDirection::Column,
                            window,
                            cx,
                        );
                    }
                }))
                .child(pane_icon(SPLIT_COLUMN_ICON, self.theme.muted)),
            )
            .child(
                // The pane's live directory as a workspace. The header already
                // carries split and close; this one is about the folder, and
                // switches to that workspace when it is already open instead
                // of adding a duplicate entry.
                kit::toolbar_button(
                    div()
                        .id(self.element_id("open-workspace", pane_id))
                        .px_1()
                        .rounded(px(self.theme.metrics().radius_sm))
                        .text_xs()
                        .text_color(rgba(self.theme.muted)),
                    &self.theme,
                )
                .tooltip({
                    let theme = self.theme.clone();
                    let label = self
                        .tr(
                            "Open or switch to this folder's workspace",
                            "打开或切换到该目录的工作区",
                        )
                        .to_string();
                    move |_window, cx| {
                        let lines = vec![label.clone()];
                        cx.new(|_| TextTooltip::new(theme.clone(), lines)).into()
                    }
                })
                .on_click(cx.listener({
                    let pane_id = pane_id.to_string();
                    move |this, _event, window, cx| {
                        // Keep the click off the header's activate/rename
                        // handlers: the button opens a workspace, nothing else.
                        cx.stop_propagation();
                        this.open_workspace_at_pane(&pane_id, window, cx);
                    }
                }))
                .child(pane_icon(WORKSPACE_ICON, self.theme.muted)),
            )
            .child(
                kit::toolbar_button(
                    div()
                        .id(self.element_id("close-pane", pane_id))
                        .px_1()
                        .rounded(px(self.theme.metrics().radius_sm))
                        .text_xs()
                        .text_color(rgba(self.theme.muted)),
                    &self.theme,
                )
                .on_click(cx.listener(move |this, _event, _window, cx| {
                    // The close request owns this click. Do not also activate
                    // or begin renaming the pane through its header handler.
                    cx.stop_propagation();
                    this.close_pane(&pane_id_close, cx);
                }))
                .child("×"),
            );

        // Dropping a file from FILES/GIT hands its path to this shell/agent.
        let drop_view = cx.entity().downgrade();
        let drop_tab_id = tab_id.to_string();
        let drop_pane_id = pane_id.to_string();

        // The pane a dragged header is over becomes the swap target. Each
        // pane judges by its own bounds, so exactly one of them answers yes
        // and moving off every pane clears the hint.
        let move_entity = cx.entity().downgrade();
        let move_tab_id = tab_id.to_string();
        let move_pane_id = pane_id.to_string();
        // A drop lands on the pane under the pointer, whatever element of it
        // the pointer is over.
        let swap_pane_id = pane_id.to_string();
        let swap_hint = SharedString::from(self.tr("Release to swap", "松开可交换位置"));
        let relative = div().relative();

        relative
            .size_full()
            .flex()
            .flex_col()
            .overflow_hidden()
            .on_drop::<FileDrag>(move |drag, window, cx| {
                let _ = drop_view.update(cx, |this, cx| {
                    this.insert_dropped_paths(&drop_tab_id, &drop_pane_id, drag.clone(), window, cx)
                });
            })
            .on_drag_move::<PaneDrag>(move |event, _window, cx| {
                let (drag_tab, drag_pane) = {
                    let drag = event.drag(cx);
                    (drag.tab_id.clone(), drag.pane_id.clone())
                };
                let over_this_pane = Self::pane_is_drag_target(
                    event.event.position,
                    event.bounds,
                    &drag_tab,
                    &drag_pane,
                    &move_tab_id,
                    &move_pane_id,
                );
                let target = over_this_pane.then(|| move_pane_id.clone());
                let _ = move_entity.update(cx, |this, cx| this.set_pane_drag_target(target, cx));
            })
            .on_drop(cx.listener(move |this, drag: &PaneDrag, window, cx| {
                this.drop_pane_drag(drag, &swap_pane_id, window, cx);
            }))
            .child(header)
            .child(
                div()
                    .flex_grow_1()
                    .flex_shrink_1()
                    .flex_basis(px(0.0))
                    .overflow_hidden()
                    .child(view),
            )
            .when(is_drag_target, |this| {
                // Painted over the terminal only while this pane is the drop
                // target; it carries no listener, so it cannot eat input.
                this.child(
                    div()
                        .absolute()
                        .bottom(px(14.0))
                        .left_0()
                        .right_0()
                        .flex()
                        .justify_center()
                        .child(
                            div()
                                .px_3()
                                .py_1()
                                .rounded(px(self.theme.metrics().radius_md))
                                .bg(rgba(self.theme.panel_alt))
                                .border_1()
                                .border_color(rgba(self.theme.accent_border))
                                .text_xs()
                                .text_color(rgba(self.theme.text))
                                .child(swap_hint),
                        ),
                )
            })
            .into_any_element()
    }

    /// Pane headers name the shell (`bash`, `fish`, `PowerShell 7`, …) instead
    /// of repeating the host. A manual pane rename still takes precedence.
    pub(super) fn pane_header_label(&self, pane: &PaneRuntime) -> String {
        // SSH panes are named after the remote shell, so `bash #2` must be
        // measured against the same base the title was generated from; the
        // host identity lives in the window title and the host row.
        let default_title = match pane.kind {
            SessionKind::Local => pane.session.label().to_string(),
            SessionKind::Ssh => self.remote_shell_title(),
        };
        if !default_title.is_empty() && !is_generated_pane_title(&pane.title, &default_title) {
            return pane.title.clone();
        }
        default_title
    }

    /// Back / forward buttons that float in the middle of the title bar. The
    /// mouse equivalent of Alt+Left / Alt+Right: greyed out and inert until the
    /// jump history has somewhere to go.
    pub(super) fn titlebar_nav_button(
        &self,
        id: &'static str,
        glyph: &'static str,
        enabled: bool,
        forward: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        div()
            .id(id)
            .w(px(TITLEBAR_NAV_BUTTON))
            .h(px(22.0))
            .flex()
            .items_center()
            .justify_center()
            .rounded(px(self.theme.metrics().radius_sm))
            .text_sm()
            .text_color(rgba(if enabled {
                self.theme.text_secondary
            } else {
                self.theme.disabled
            }))
            .when(enabled, |this| {
                kit::toolbar_button(this, &self.theme).on_click(cx.listener(
                    move |this, _event, _window, cx| {
                        if forward {
                            this.navigate_forward(cx);
                        } else {
                            this.navigate_back(cx);
                        }
                    },
                ))
            })
            .child(glyph)
            .into_any_element()
    }

    /// One caption button on the titlebar. Its glyph is a painted path, so a
    /// hover style cannot recolour it: the hover state lives in the app, the
    /// glyph and the kit's fill are both painted from it, and entering or
    /// leaving asks for one repaint.
    fn titlebar_caption_button(
        &self,
        id: &'static str,
        icon: &'static [SvgPathCommand],
        area: WindowControlArea,
        danger: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let hovered = self.titlebar_hover == Some(id);
        let colour = if !hovered {
            self.theme.muted
        } else if danger {
            // Over the solid danger fill the glyph takes the window
            // background, the kit's danger-button convention.
            self.theme.bg
        } else {
            self.theme.text
        };
        kit::caption_button(
            div()
                .id(id)
                .w(px(TITLEBAR_CAPTION_WIDTH))
                .h_full()
                .flex()
                .items_center()
                .justify_center(),
            &self.theme,
            danger,
            hovered,
        )
        .window_control_area(area)
        .on_hover(cx.listener(move |this, hovered: &bool, _window, cx| {
            let next = hovered.then_some(id);
            if this.titlebar_hover != next {
                this.titlebar_hover = next;
                cx.notify();
            }
        }))
        .child(svg_path_stroke_icon(
            icon,
            colour,
            TITLEBAR_CAPTION_ICON,
            TITLEBAR_CAPTION_STROKE,
        ))
        .into_any_element()
    }

    pub(super) fn titlebar(&self, window: &Window, cx: &mut Context<Self>) -> AnyElement {
        let maximized = window.is_maximized();
        let can_back = !self.nav.back.is_empty();
        let can_forward = !self.nav.forward.is_empty();
        let show_nav = self.settings.navigation_enabled;
        // The jump buttons sit at the exact centre of the window. The title bar
        // is split into two drag regions around them instead of one full-width
        // region: Windows treats a "drag" hitbox as the caption, which would
        // swallow the button clicks and turn a double click into maximise. The
        // left region is as wide as the centre plus the right region so the
        // buttons land on the window's vertical centre line.
        let (window_width, _) = logical_window_size(window);
        let nav_width = if show_nav {
            TITLEBAR_NAV_BUTTON * 2.0 + TITLEBAR_NAV_GAP
        } else {
            0.0
        };
        let left_width = ((window_width - nav_width) / 2.0).max(0.0);

        div()
            .relative()
            .h(px(TITLEBAR_HEIGHT))
            .w_full()
            .flex_shrink_0()
            .flex()
            .items_center()
            .bg(self.chrome_bg(self.theme.panel))
            .child(
                div()
                    .id("titlebar-drag")
                    .w(px(left_width))
                    .flex_shrink_0()
                    .h_full()
                    .pl_4()
                    .flex()
                    .items_center()
                    .gap_2()
                    .window_control_area(WindowControlArea::Drag)
                    .child(img(TITLEBAR_LOGO.clone()).flex_shrink_0().size(px(16.0)))
                    .child(
                        div()
                            .text_sm()
                            .text_color(rgba(self.theme.text))
                            .child(cob_brand::NAME),
                    )
                    // Host identity belongs to the window, not to a pane: the
                    // caption text sits in the drag region but is not
                    // interactive, so dragging and double-click still work.
                    .when_some(self.window_host_label(), |this, host| {
                        this.child(
                            div()
                                .min_w(px(0.0))
                                .overflow_hidden()
                                .truncate()
                                .text_xs()
                                .text_color(rgba(self.theme.muted))
                                .child(host),
                        )
                    }),
            )
            .when(show_nav, |this| {
                this.child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(TITLEBAR_NAV_GAP))
                        .flex_shrink_0()
                        .child(self.titlebar_nav_button("titlebar-back", "←", can_back, false, cx))
                        .child(self.titlebar_nav_button(
                            "titlebar-forward",
                            "→",
                            can_forward,
                            true,
                            cx,
                        )),
                )
            })
            .child(
                div()
                    .id("titlebar-drag-right")
                    .flex_1()
                    .h_full()
                    .window_control_area(WindowControlArea::Drag),
            )
            .child(self.titlebar_caption_button(
                "titlebar-min",
                TITLEBAR_MINIMIZE_ICON,
                WindowControlArea::Min,
                false,
                cx,
            ))
            .child(self.titlebar_caption_button(
                "titlebar-max",
                if maximized {
                    TITLEBAR_RESTORE_ICON
                } else {
                    TITLEBAR_MAXIMIZE_ICON
                },
                WindowControlArea::Max,
                false,
                cx,
            ))
            .child(self.titlebar_caption_button(
                "titlebar-close",
                TITLEBAR_CLOSE_ICON,
                WindowControlArea::Close,
                true,
                cx,
            ))
            .child(self.chrome_rule(self.theme.border))
            .into_any_element()
    }
}

/// `unique_title` appends ` #2`, ` #3`, … when several panes share a default
/// title. Those are machine-generated, not user renames.
fn is_generated_pane_title(title: &str, default: &str) -> bool {
    if title == default {
        return true;
    }
    let Some(rest) = title.strip_prefix(default) else {
        return false;
    };
    // The generated suffix is always " #<n>". Requiring the `#` keeps a user
    // rename such as "bash 2" visible instead of being mistaken for "#2".
    let Some(rest) = rest.strip_prefix(" #") else {
        return false;
    };
    !rest.is_empty() && rest.chars().all(|ch| ch.is_ascii_digit())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn generated_pane_titles_are_not_user_renames() {
        assert!(is_generated_pane_title("PowerShell", "PowerShell"));
        assert!(is_generated_pane_title("PowerShell #2", "PowerShell"));
        assert!(is_generated_pane_title("PowerShell #12", "PowerShell"));
        assert!(!is_generated_pane_title("my shell", "PowerShell"));
        assert!(!is_generated_pane_title("PowerShell #", "PowerShell"));
        // A name the user typed that happens to end in digits is not a
        // generated suffix, with or without a space.
        assert!(!is_generated_pane_title("PowerShell2", "PowerShell"));
        assert!(!is_generated_pane_title("bash2", "bash"));
        assert!(!is_generated_pane_title("PowerShell 12", "PowerShell"));
        assert!(!is_generated_pane_title("bash 2", "bash"));
        assert!(!is_generated_pane_title("PowerShell #2x", "PowerShell"));
    }

    #[test]
    fn workspace_tag_width_follows_the_sidebar() {
        let compact = workspace_tag_width_limit(200.0, false);
        let default_width = workspace_tag_width_limit(248.0, false);
        let wide = workspace_tag_width_limit(360.0, false);

        assert_eq!(compact, 70.0);
        assert_eq!(default_width, 118.0);
        assert_eq!(wide, 230.0);
        assert!(
            default_width > compact,
            "widening the sidebar must reveal more of a long tag"
        );
        assert!(
            wide > default_width,
            "a wide sidebar must keep revealing the tag"
        );
        assert_eq!(
            workspace_tag_width_limit(360.0, true),
            wide - WORKSPACE_HOST_INDENT,
            "a host-nested row must reserve its indent"
        );
        assert_eq!(
            workspace_tag_width_limit(100.0, true),
            WORKSPACE_TAG_MIN_WIDTH,
            "the cap must stay usable at the minimum sidebar width"
        );
    }
}
