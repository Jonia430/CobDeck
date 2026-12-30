//! Each list has one menu. Resolve a row against its owning host again when
//! the deferred action runs, as another host can use the same workspace ID.
use gpui_kit::component::menu::{PopupMenu, PopupMenuItem};
use gpui_kit::{App, Context, WeakEntity, Window};

use super::{DeckApp, HostConnection, SessionKey, SidebarRowTarget, menu_action};
use crate::app::HostAction;
use crate::i18n::{tr, tr_args};
use crate::last_session::HostIdentity;

#[derive(Clone)]
enum Action {
    AddWorkspace,
    AddGroup,
    Reconnect,
    Disconnect,
    Terminals,
    RenameWorkspace,
    RenameGroup,
    GroupWorkspace,
    MoveTo(String),
    Ungroup,
    Dissolve,
    PopOut,
    Close,
    Delete,
}

enum Target {
    Blank,
    Host {
        id: String,
        identity: HostIdentity,
        connection: HostConnection,
    },
    Group(String),
    Workspace {
        id: String,
        group: Option<String>,
        show_terminals: bool,
        can_pop_out: bool,
        can_delete: bool,
    },
    Unavailable,
}

impl Target {
    fn resolve(app: &DeckApp, row: Option<&SidebarRowTarget>) -> Self {
        match row {
            None => Self::Blank,
            Some(SidebarRowTarget::Host { id }) => {
                let Some(identity) = app.host_identity(id) else {
                    return Self::Unavailable;
                };
                Self::Host {
                    id: id.clone(),
                    identity,
                    connection: app
                        .host_connection(id)
                        .unwrap_or(HostConnection::Disconnected),
                }
            }
            Some(SidebarRowTarget::Group { host, id })
                if *host == app.active_host_id() && app.host.workspaces.group(id).is_some() =>
            {
                Self::Group(id.clone())
            }
            Some(SidebarRowTarget::Workspace { host, id }) if *host == app.active_host_id() => {
                let Some(workspace) = app.host
                    .workspaces
                    .get(id)
                    .filter(|ws| !ws.is_closed() && !app.host.hidden_workspaces.contains(id))
                else {
                    return Self::Unavailable;
                };
                let has_other = app.host.workspaces.workspaces().iter().any(|ws| {
                    ws.id != *id && !ws.is_closed() && !app.host.hidden_workspaces.contains(&ws.id)
                });
                Self::Workspace {
                    id: id.clone(),
                    group: app.host.workspaces.group_of(id).map(str::to_string),
                    show_terminals: workspace.show_terminals,
                    can_pop_out: has_other && (!app.is_remote() || app.remote_connected()),
                    can_delete: !app.is_remote() || app.server_client().is_some(),
                }
            }
            _ => Self::Unavailable,
        }
    }

    fn allows(&self, action: &Action) -> bool {
        use Action::*;
        match self {
            Self::Blank => matches!(action, AddWorkspace | AddGroup),
            Self::Host {
                identity,
                connection,
                ..
            } => match action {
                AddWorkspace | AddGroup | PopOut => true,
                Reconnect => *connection == HostConnection::Disconnected,
                Disconnect => {
                    *identity != HostIdentity::Local && *connection != HostConnection::Connecting
                }
                _ => false,
            },
            Self::Group(_) => matches!(action, AddWorkspace | RenameGroup | Dissolve),
            Self::Workspace {
                group,
                can_pop_out,
                can_delete,
                ..
            } => match action {
                Terminals | RenameWorkspace | GroupWorkspace | Close => true,
                MoveTo(id) => group.as_ref() != Some(id),
                Ungroup => group.is_some(),
                PopOut => *can_pop_out,
                Delete => *can_delete,
                _ => false,
            },
            Self::Unavailable => false,
        }
    }

    fn run(
        self,
        action: Action,
        app: &mut DeckApp,
        window: &mut Window,
        cx: &mut Context<DeckApp>,
    ) {
        if !self.allows(&action) {
            return;
        }
        use Action::*;
        match self {
            Self::Blank => match action {
                AddWorkspace => app.open_add_workspace(window, cx),
                AddGroup => app.begin_new_group(None, window, cx),
                _ => {}
            },
            Self::Host { id, identity, .. } => match action {
                AddWorkspace => app.open_add_workspace_on(identity, window, cx),
                AddGroup => {
                    if app.active_host_id().as_ref() != Some(&id) {
                        app.switch_host(&id, window, cx);
                    }
                    if app.active_host_id().as_ref() == Some(&id) {
                        app.begin_new_group(None, window, cx);
                    }
                }
                Reconnect => app.open_host(&id, window, cx),
                Disconnect | PopOut => {
                    let op = if matches!(action, Disconnect) {
                        HostAction::Detach
                    } else {
                        HostAction::PopOut
                    };
                    app.confirm_host_action(op, id, identity.label(), window, cx);
                }
                _ => {}
            },
            Self::Group(id) => match action {
                AddWorkspace => app.open_add_workspace_in_group(&id, window, cx),
                RenameGroup => app.begin_rename_group(&id, window, cx),
                Dissolve => app.dissolve_group(&id, cx),
                _ => {}
            },
            Self::Workspace { id, .. } => match action {
                Terminals => app.toggle_workspace_terminals(&id, cx),
                RenameWorkspace => app.begin_rename_workspace(&id, window, cx),
                GroupWorkspace => app.begin_new_group(Some(id), window, cx),
                MoveTo(group) if app.host.workspaces.group(&group).is_some() => {
                    app.move_workspace_to_group(&id, &group, cx);
                }
                Ungroup => app.move_workspace_out_of_group(&id, cx),
                PopOut => app.pop_out_workspace(&id, window, cx),
                Close => app.close_workspace(&id, window, cx),
                Delete => app.request_remove_workspace(&id, window, cx),
                _ => {}
            },
            Self::Unavailable => {}
        }
    }
}

pub(super) fn workspace(
    menu: PopupMenu,
    weak: &WeakEntity<DeckApp>,
    row: Option<&SidebarRowTarget>,
    cx: &App,
) -> PopupMenu {
    let Some(entity) = weak.upgrade() else {
        return menu;
    };
    let app = entity.read(cx);
    let target = Target::resolve(app, row);
    let generation = app.host_generation;
    let item = |label: String, action: Action| {
        let weak = weak.clone();
        let row = row.cloned();
        menu_action(label, target.allows(&action), move |window, cx| {
            let weak = weak.clone();
            let row = row.clone();
            let action = action.clone();
            window.defer(cx, move |window, cx| {
                let _ = weak.update(cx, |app, cx| {
                    if app.host_generation == generation {
                        Target::resolve(app, row.as_ref()).run(action, app, window, cx);
                    }
                });
            });
        })
    };

    use Action::*;
    let mut menu = menu
        .item(item(tr("新建工作区…"), AddWorkspace))
        .item(item(tr("新建分组…"), AddGroup))
        .item(PopupMenuItem::separator())
        .item(item(tr("重新连接"), Reconnect))
        .item(item(tr("断开连接"), Disconnect))
        .item(PopupMenuItem::separator())
        .item(item(tr("显示终端"), Terminals).checked(matches!(
            target,
            Target::Workspace {
                show_terminals: true,
                ..
            }
        )))
        .item(item(tr("重命名…"), RenameWorkspace))
        .item(item(tr("重命名分组…"), RenameGroup))
        .item(item(tr("新建分组并移入…"), GroupWorkspace));
    // The active host's complete group list, including the current group.
    for group in app.host.workspaces.groups() {
        let label = tr_args(
            "移入分组「{group_name}」",
            &[("group_name", group.name.clone())],
        );
        menu = menu.item(item(label, MoveTo(group.id.clone())));
    }
    menu.item(item(tr("移出分组"), Ungroup))
        .item(item(tr("解散分组"), Dissolve))
        .item(PopupMenuItem::separator())
        .item(item(tr("移动到新窗口"), PopOut))
        .item(item(tr("关闭工作区"), Close))
        .item(item(tr("删除工作区…"), Delete))
}

fn close_target<'a>(row: Option<&'a SessionKey>, active: &str) -> Option<&'a str> {
    row.filter(|key| key.workspace_id == active)
        .map(|key| key.pane_id.as_str())
}

pub(super) fn session(
    menu: PopupMenu,
    weak: &WeakEntity<DeckApp>,
    row: Option<&SessionKey>,
    cx: &App,
) -> PopupMenu {
    let Some(entity) = weak.upgrade() else {
        return menu;
    };
    let app = entity.read(cx);
    let active = app.host.active_ws.clone();
    let workspace = app.host.workspaces.get(&active);
    let show_terminals = workspace.is_some_and(|workspace| workspace.show_terminals);
    let show_all = app.sessions_show_all;
    let generation = app.host_generation;
    let pane = close_target(row, &active).map(str::to_owned);
    let terminal_weak = weak.clone();
    let scope_weak = weak.clone();
    let close_weak = weak.clone();
    let terminal_workspace = active.clone();
    menu.item(
        menu_action(
            tr("显示终端"),
            workspace.is_some(),
            move |_window, cx| {
                let _ = terminal_weak.update(cx, |app, cx| {
                    if app.host_generation == generation && app.host.active_ws == terminal_workspace {
                        app.toggle_workspace_terminals(&terminal_workspace, cx);
                    }
                });
            },
        )
        .checked(show_terminals),
    )
    .item(PopupMenuItem::separator())
    .item(
        menu_action(tr("显示主机全部会话"), true, move |_window, cx| {
            let _ = scope_weak.update(cx, |app, cx| {
                app.sessions_show_all = !show_all;
                cx.notify();
            });
        })
        .checked(show_all),
    )
    .item(PopupMenuItem::separator())
    .item(menu_action(
        tr("关闭会话"),
        pane.is_some(),
        move |window, cx| {
            let Some(pane) = pane.clone() else { return };
            let weak = close_weak.clone();
            let active = active.clone();
            window.defer(cx, move |window, cx| {
                let _ = weak.update(cx, |app, cx| {
                    if app.host_generation == generation && app.host.active_ws == active {
                        app.close_session_pane(&pane, window, cx);
                    }
                });
            });
        },
    ))
}

#[cfg(test)]
mod tests {
    use super::{Action::*, HostConnection, HostIdentity, SessionKey, Target, close_target};

    #[test]
    fn workspace_and_group_actions_are_scoped_to_the_target() {
        let group = Target::Group("g".into());
        let ungrouped = Target::Workspace {
            id: "ws".into(),
            group: None,
            show_terminals: false,
            can_pop_out: false,
            can_delete: false,
        };
        let grouped = Target::Workspace {
            id: "ws".into(),
            group: Some("g".into()),
            show_terminals: true,
            can_pop_out: true,
            can_delete: true,
        };
        assert!(Target::Blank.allows(&AddWorkspace) && Target::Blank.allows(&AddGroup));
        assert!(!Target::Blank.allows(&Close));
        assert!(group.allows(&AddWorkspace) && group.allows(&Dissolve));
        assert!(!group.allows(&RenameWorkspace));
        assert!(!ungrouped.allows(&Ungroup));
        assert!(!ungrouped.allows(&PopOut) && !ungrouped.allows(&Delete));
        assert!(grouped.allows(&Ungroup) && grouped.allows(&Delete));
        assert!(!grouped.allows(&MoveTo("g".into())));
        assert!(grouped.allows(&MoveTo("other".into())));
        assert!(!grouped.allows(&Dissolve));
        assert!(!Target::Unavailable.allows(&Delete));
    }

    #[test]
    fn connection_actions_follow_the_host_type_and_connection_state() {
        let local = Target::Host {
            id: "local".into(),
            identity: HostIdentity::Local,
            connection: HostConnection::Connected,
        };
        assert!(local.allows(&PopOut));
        assert!(!local.allows(&Disconnect));
        assert!(!local.allows(&Reconnect));
        assert!(!local.allows(&Delete));
        let remote = |connection| Target::Host {
            id: "ssh".into(),
            identity: HostIdentity::new("dev", "host", 22),
            connection,
        };
        assert!(remote(HostConnection::Disconnected).allows(&Reconnect));
        assert!(remote(HostConnection::Connected).allows(&Disconnect));
        assert!(!remote(HostConnection::Connecting).allows(&Disconnect));
        assert!(!remote(HostConnection::Connecting).allows(&Reconnect));
    }

    #[test]
    fn closing_a_session_requires_a_row_in_the_active_workspace() {
        let key = SessionKey::new("a", "pane");
        assert_eq!(close_target(Some(&key), "a"), Some("pane"));
        assert_eq!(close_target(Some(&key), "b"), None);
        assert_eq!(close_target(None, "a"), None);
    }
}
