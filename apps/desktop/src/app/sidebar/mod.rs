//! Host and workspace tree, session list and resize handle.
mod order;

use std::collections::HashSet;

use cob_workspace::{SidebarNode, Workspace, WorkspaceSet};
use gpui_kit::assets::IconName;
use gpui_kit::component::{
    ActiveTheme as _, Collapsible, Icon, Sizable as _, StyledExt as _,
    button::{Button, ButtonVariants as _},
    h_flex,
    label::Label,
    menu::{ContextMenuExt as _, DropdownMenu as _, PopupMenu, PopupMenuItem},
    resizable::{HandleEdge, resizable_panel, resize_handle, v_resizable},
    sidebar::{
        Sidebar, SidebarCollapsible, SidebarGroup, SidebarHeader, SidebarItem, SidebarMenuItem,
    },
    v_flex,
};
use gpui_kit::prelude::*;
use gpui_kit::*;

use self::order::{session_workspace_ids, sort_session_rows};
use super::{
    DeckApp, HostAction, HostConnection, ResizeDragGhost, STATUS_MARK_DIAMETER, TAB_HOVER_HEIGHT,
    TAB_STRIP_INSET, TITLEBAR_HEIGHT, indicator_color, menu_action, tab_strip_height,
};
use crate::i18n::{tr, tr_args};
use crate::last_session::HostIdentity;
use crate::prefs::{self, Prefs};
use crate::ui::agent_icon::session_icon as session_identity_icon;
use crate::ui::chrome;
use crate::ui::status::{self, Indicator};
use crate::ui::status_mark::{StatusMarkSpec, StatusMarkView};
#[cfg(test)]
use crate::ui::{motion::StatusMotion, status::StatusTone};

/// Extra left inset for workspaces and groups nested under a host row.
const SIDEBAR_HOST_INDENT: f32 = 16.0;
/// Extra left inset for workspaces nested under a group row.
const SIDEBAR_GROUP_INDENT: f32 = 24.0;

/// Top and bottom padding around the sidebar's virtualized content.
const SIDEBAR_SECTION_PADDING: f32 = 24.0;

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

#[derive(Clone)]
pub(super) struct SidebarDrag;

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
pub(super) struct SessionKey {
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
pub(super) enum SessionSortMode {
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
pub(super) enum SidebarDropTarget {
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
pub(super) struct SidebarRow {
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

fn is_shell_session_title(title: &str) -> bool {
    // Windows shells may publish the full executable path after a command.
    // Keep the pane's readable title instead of a clipped System32 path.
    let lower = title.to_ascii_lowercase();
    let name = if lower.ends_with(".exe") {
        lower.rsplit(['/', '\\']).next().unwrap_or(&lower)
    } else {
        &lower
    };
    matches!(
        name,
        "windows powershell"
            | "powershell"
            | "powershell.exe"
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

/// The workspace-area actions shared by the sidebar header `+` dropdown and
/// the blank-area right-click menu.
fn workspace_area_menu(menu: PopupMenu, weak: WeakEntity<DeckApp>) -> PopupMenu {
    let new_workspace = weak.clone();
    let new_group = weak;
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
}

#[derive(Clone)]
struct SidebarSections {
    workspace_rows: Vec<SidebarRow>,
    sessions: SessionSidebarList,
    width: f32,
    workspace_ratio: f32,
    collapsed: bool,
    sessions_show_all: bool,
    show_terminals: bool,
    session_sort_mode: SessionSortMode,
    app: WeakEntity<DeckApp>,
}

#[derive(Clone, Default)]
pub(super) struct SessionSidebarList {
    pub(super) rows: Vec<SessionSidebarItem>,
    /// The visibility command always targets the active workspace, even
    /// when the list includes sessions from the entire host.
    pub(super) hidden_here: bool,
}

#[derive(Clone)]
pub(super) struct SessionSidebarItem {
    item: SidebarMenuItem,
    status_lamp: Option<SidebarStatusLamp>,
    workspace_id: String,
    pane_id: String,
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
            workspace_id,
            pane_id,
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

    fn key(&self) -> SessionKey {
        SessionKey::new(&self.workspace_id, &self.pane_id)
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
            .gap_1()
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
        let empty = (self.sessions.rows.is_empty() && !collapsed)
            .then(|| session_empty_state(self.sessions.hidden_here, self.app.clone(), cx));
        let compact_sort = self.width < cx.global::<Prefs>().ui_font_size * 14.0;
        let session_group = SidebarGroup::<SessionSidebarItem>::new(tr("会话"))
            .collapsed(collapsed)
            .suffix(move |_, _| {
                session_sort_button(
                    "v1-session-sort",
                    session_sort_mode,
                    compact_sort,
                    sort_weak.clone(),
                )
            })
            .children(self.sessions.rows)
            .render("v1-sidebar-sessions", window, cx)
            .into_any_element();
        // The kit `Sidebar` renders its content through an intrinsic-height
        // list item. Give the split an explicit height for the space below
        // the title bar, sidebar header and content padding; otherwise the
        // divider can only travel to the initial content height.
        let available_section_height = (window.viewport_size().height.as_f32()
            - TITLEBAR_HEIGHT
            - tab_strip_height(cx)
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
                                        .child(session_group)
                                        .children(empty),
                                ),
                        ),
                    ),
            )
    }
}

fn session_empty_state(hidden_here: bool, app: WeakEntity<DeckApp>, cx: &App) -> AnyElement {
    let muted = cx.theme().muted_foreground;
    v_flex()
        .w_full()
        .py_5()
        .items_center()
        .gap_1()
        .child(chrome::empty_icon(IconName::Bot, muted, cx))
        .child(
            Label::new(if hidden_here {
                tr("暂无 Agent 会话")
            } else {
                tr("暂无会话")
            })
            .text_xs()
            .text_color(muted),
        )
        .when(hidden_here, |this| {
            this.child(
                Button::new("v1-show-terminals")
                    .ghost()
                    .small()
                    .icon(IconName::SquareTerminal)
                    .label(tr("显示终端"))
                    .text_color(cx.theme().primary)
                    .on_click(move |_, _, cx| {
                        let _ = app.update(cx, |app, cx| {
                            let id = app.active_ws.clone();
                            app.toggle_workspace_terminals(&id, cx);
                        });
                    }),
            )
        })
        .into_any_element()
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
    workspace_count: Option<usize>,
    cx: &App,
) -> impl IntoElement {
    let header_inset = if collapsed {
        SIDEBAR_HEADER_INSET_COLLAPSED
    } else {
        SIDEBAR_HEADER_INSET
    };
    // The collapsed kit inserts an 8px gap below the header. Shorten the
    // layout band by that amount so the list starts on the same Y as expanded.
    let header_band_height = if collapsed {
        tab_strip_height(cx) - SIDEBAR_ICON_RAIL_GAP
    } else {
        tab_strip_height(cx)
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
                            header.justify_between().child(
                                h_flex()
                                    .min_w_0()
                                    .gap_2()
                                    .child(
                                        Label::new(tr("工作区"))
                                            .text_xs()
                                            .font_semibold()
                                            .text_color(cx.theme().sidebar_foreground),
                                    )
                                    .children(workspace_count.map(|n| chrome::count(n, cx))),
                            )
                        })
                        .child(
                            Button::new("v1-add-workspace")
                                .ghost()
                                .small()
                                .icon(IconName::Plus)
                                .tooltip(tr("新建工作区 / 分组"))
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
    cx: &App,
) -> SidebarMenuItem {
    let icon = Icon::new(workspace_sidebar_icon(active))
        .small()
        .text_color(if active {
            cx.theme().primary
        } else {
            cx.theme().muted_foreground
        });
    let item = item.icon(icon);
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

impl DeckApp {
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
            let workspaces_enabled = connection != HostConnection::Connecting;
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
                .filter(|workspace| {
                    !workspace.is_closed()
                        && !hidden.is_some_and(|hidden| hidden.contains(&workspace.id))
                })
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
            let is_local = identity == HostIdentity::Local;
            let mut item = SidebarMenuItem::new(identity.label())
                .icon(if is_local {
                    IconName::SquareTerminal
                } else {
                    IconName::Server
                })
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
                    if collapsible {
                        this.toggle_host_collapsed(&host_for_click, cx);
                    } else {
                        this.open_host(&host_for_click, window, cx);
                    }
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
                                    if let Some(identity) = this.host_identity(&host) {
                                        this.open_add_workspace_on(identity, window, cx);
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
                    let host = menu_host.clone();
                    menu = menu.item(menu_action(
                        tr("重新连接"),
                        connection == HostConnection::Disconnected,
                        move |window, cx| {
                            let weak = weak.clone();
                            let host = host.clone();
                            window.defer(cx, move |window, cx| {
                                let _ =
                                    weak.update(cx, |this, cx| this.open_host(&host, window, cx));
                            });
                        },
                    ));
                }
                menu = menu.item(PopupMenuItem::separator());
                {
                    let weak = weak.clone();
                    let host = menu_host.clone();
                    let name = menu_name.clone();
                    menu = menu.item(menu_action(
                        tr("断开连接"),
                        !is_local && connection != HostConnection::Connecting,
                        move |window, cx| {
                            let weak = weak.clone();
                            let host = host.clone();
                            let name = name.clone();
                            window.defer(cx, move |window, cx| {
                                let _ = weak.update(cx, |this, cx| {
                                    this.confirm_host_action(
                                        HostAction::Detach,
                                        host,
                                        name,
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

    /// The grouped workspace rows of the active host. The model normalizes the
    /// top level to ungrouped workspaces followed by groups; group members are
    /// flattened below their group so every row can be its own drop target.
    pub(super) fn workspace_rows(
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
                    if self.workspaces.get(&id).is_some_and(Workspace::is_closed) {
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
                            let workspace =
                                self.workspaces.get(member).filter(|ws| !ws.is_closed())?;
                            Some(self.workspace_sidebar_row(
                                workspace.id.clone(),
                                workspace.name.clone(),
                                true,
                                nested_under_host,
                                host.clone(),
                                enabled,
                                cx,
                            ))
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
        let is_hidden = |id: &str| {
            hidden.is_some_and(|hidden| hidden.contains(id))
                || workspaces.get(id).is_some_and(Workspace::is_closed)
        };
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
                    item = style_workspace_sidebar_item(item, self.sidebar_collapsed, false, cx);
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
                            item = style_workspace_sidebar_item(
                                item,
                                self.sidebar_collapsed,
                                false,
                                cx,
                            );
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
    pub(super) fn session_sidebar_rows_for_mode(
        &self,
        sort_mode: SessionSortMode,
        cx: &mut Context<Self>,
    ) -> SessionSidebarList {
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
        let mut hidden_here = false;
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
                    let Some(pane) = space.panes.get(pane_id) else {
                        continue;
                    };
                    let Some(pane_status) = pane.session_status(cx) else {
                        continue;
                    };
                    let has_agent = pane_status.agent.is_some();
                    if !sidebar_session_visible(show_terminals, has_agent) {
                        hidden_here |= workspace_id == self.active_ws;
                        continue;
                    }
                    let title = if let Some(chat) = pane.chat() {
                        chat.read(cx).topic()
                    } else {
                        let terminal = pane.terminal().unwrap().read(cx);
                        sidebar_session_label(
                            pane_status.agent.as_deref(),
                            terminal.session_title().as_deref(),
                            terminal.title().as_ref(),
                        )
                    };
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
                        .icon(session_identity.small())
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
                    session_order
                        .iter()
                        .position(|id| id == &item.pane_id)
                        .unwrap_or(usize::MAX)
                });
            }
        }
        sort_session_rows(
            &mut rows,
            sort_mode,
            &self.session_manual_order,
            |item| Some(item.key()),
            SessionSidebarItem::priority_rank,
        );
        SessionSidebarList { rows, hidden_here }
    }

    pub(super) fn sidebar(&self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let show_hosts = self.host_order.len() > 1 || self.is_remote();
        let workspace_count = (!show_hosts).then(|| {
            self.workspaces
                .workspaces()
                .iter()
                .filter(|workspace| {
                    !workspace.is_closed() && !self.hidden_workspaces.contains(&workspace.id)
                })
                .count()
        });
        // A local-only window keeps the compact list. A lone SSH row still needs reconnect actions.
        let rows: Vec<SidebarRow> = if show_hosts {
            self.host_sidebar_rows(cx)
        } else {
            self.workspace_rows(false, true, cx)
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
                        workspace_count,
                        cx,
                    ))
                    .child(SidebarSections {
                        workspace_rows: rows,
                        sessions: self.session_sidebar_rows_for_mode(self.session_sort_mode, cx),
                        width: self.sidebar_width,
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
        let drag_label = name.clone();
        let indicator = self
            .spaces
            .get(&id)
            .and_then(|space| self.space_indicator(space, cx));
        let mark = indicator
            .and_then(|indicator| self.mark_parts(&self.workspace_marks, &id, indicator, cx));
        let weak = cx.entity().downgrade();
        let activate_id = id.clone();
        let activate_host = host.clone();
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
            if let Some(host) = &activate_host {
                this.open_workspace_on_host(host, &activate_id, window, cx);
            } else {
                this.activate_workspace(&activate_id, window, cx);
            }
        }));
        item = style_workspace_sidebar_item(item, self.sidebar_collapsed, active, cx);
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
            .filter(|workspace| {
                !workspace.is_closed() && !self.hidden_workspaces.contains(&workspace.id)
            })
            .count();
        let can_delete = !self.is_remote() || self.server_client().is_some();
        let can_pop_out = visible_count > 1 && (!self.is_remote() || self.remote_connected());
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
                menu = menu.item(menu_action(
                    tr("关闭工作区"),
                    true,
                    move |window, cx| {
                        let weak = weak.clone();
                        let id = id.clone();
                        window.defer(cx, move |window, cx| {
                            let _ = weak.update(cx, |this, cx| {
                                this.close_workspace(&id, window, cx);
                            });
                        });
                    },
                ));
            }
            {
                let weak = weak.clone();
                let id = id.clone();
                menu = menu.item(menu_action(
                    tr("删除工作区…"),
                    can_delete,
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
        assert_eq!(
            sidebar_session_label(
                None,
                Some(r"C:\WINDOWS\System32\WindowsPowerShell\v1.0\powershell.exe"),
                "Windows PowerShell",
            ),
            "Windows PowerShell"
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
