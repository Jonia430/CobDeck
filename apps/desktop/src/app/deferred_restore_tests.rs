use super::{
    DeckApp, HostConnection, HostIdentity, HostSlot, HostState, SshAuthChoice,
};
use super::session::{deferred_remote_title, should_defer_remote_terminal, take_deferred_remote_terminal};
use crate::layout_store::{LayoutStore, PaneKind as PersistedPaneKind, PaneRecord, WorkspaceLayout};
use crate::remote::RemoteWindow;
use cob_layout::{Layout, TabLayout};
use std::collections::HashMap;
use crate::prefs::{self, Prefs};
use crate::search_model::SearchMode;
use cob_ssh::SshControl;
use cob_ssh::test_support::TestSshServer;
use cob_workspace::WorkspaceSet;
use gpui_kit::{AppContext as _, Entity, TestAppContext};
use std::cell::RefCell;
use std::collections::BTreeMap;
use std::rc::Rc;
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

#[test]
fn remote_restore_defers_all_terminals_and_activates_only_the_requested_pane() {
    let mut layout = Layout::new();
    let mut deferred = HashMap::new();
    for index in 0..100 {
        let pane_id = format!("p{index}");
        layout.add_tab(TabLayout::new(
            format!("t{index}"),
            format!("Terminal {index}"),
            pane_id.clone(),
        ));
        let record = PaneRecord::terminal(format!("Pane {index}"), format!("/srv/{index}"));
        assert!(should_defer_remote_terminal(true, &record));
        assert_eq!(record.kind, PersistedPaneKind::Terminal);
        deferred.insert(pane_id, record);
    }
    assert_eq!(
        deferred.len(),
        100,
        "restoring a 100-terminal layout must not create live panes"
    );

    let activated = take_deferred_remote_terminal(&mut deferred, &layout, "p42")
        .expect("the activated pane");
    assert_eq!(activated.title, "Pane 42");
    assert_eq!(deferred.len(), 99);
    assert!(!deferred.contains_key("p42"));
    assert!(deferred.contains_key("p41"));
    assert!(deferred.contains_key("p43"));
    assert!(take_deferred_remote_terminal(&mut deferred, &layout, "missing").is_none());

    assert!(!should_defer_remote_terminal(
        true,
        &PaneRecord::editor("main.rs", "/srv/main.rs")
    ));
    assert!(!should_defer_remote_terminal(
        false,
        &PaneRecord::terminal("local", "/tmp")
    ));
}

#[test]
fn pending_remote_file_panes_keep_their_record_and_icon() {
    use super::{IconName, PendingRemotePane};

    let editor = PaneRecord::editor("main.rs", "src/main.rs");
    let pending = PendingRemotePane::Editor(editor.clone());
    assert_eq!(pending.record(), &editor);
    assert_eq!(pending.icon(), IconName::FileText);

    let diff = PaneRecord::diff("main.rs", "src/main.rs", true, None);
    let pending = PendingRemotePane::Diff(diff.clone());
    assert_eq!(pending.record(), &diff);
    assert_eq!(pending.icon(), IconName::GitBranch);

    let comparison = PaneRecord::comparison("a ↔ b", "a", "b");
    let pending = PendingRemotePane::Comparison(comparison.clone());
    assert_eq!(pending.record(), &comparison);
    assert_eq!(pending.icon(), IconName::GitBranch);
}

#[test]
fn deferred_placeholder_prefers_the_saved_title() {
    let saved = PaneRecord::terminal("Build shell", "/srv/app");
    assert_eq!(
        deferred_remote_title(&saved, || "Terminal 1".into()),
        "Build shell"
    );
    let untitled = PaneRecord::terminal("", "/srv/app");
    assert_eq!(
        deferred_remote_title(&untitled, || "Terminal 1".into()),
        "Terminal 1"
    );
}

pub(super) fn init_gpui(cx: &mut TestAppContext) {
    cx.update(|cx| {
        gpui_kit::init(cx);
        prefs::install(cx);
        // Never write test logins into the shared state directory.
        let mut prefs = cx.global::<Prefs>().clone();
        prefs.remember_ssh_sessions = false;
        cx.set_global(prefs);
    });
    // The SSH session and test server run on CobDeck's Tokio runtime, so
    // their wakeups are real cross-thread I/O, not deterministic test ticks.
    cx.executor().allow_parking();
}

pub(super) fn remote_fixture(
    server: &TestSshServer,
    count: usize,
) -> (WorkspaceSet, LayoutStore, String) {
    let local = tempfile::tempdir().expect("local fallback root");
    let mut workspaces =
        WorkspaceSet::new_default(local.path().to_path_buf()).expect("workspace set");
    let remote = workspaces
        .add_remote("/srv/work")
        .expect("remote workspace");
    let mut layout = Layout::new();
    let mut records = BTreeMap::new();
    for index in 0..count {
        let tab_id = format!("t{index}");
        let pane_id = format!("p{index}");
        layout.add_tab(TabLayout::new(
            tab_id,
            format!("Terminal {index}"),
            pane_id.clone(),
        ));
        records.insert(
            pane_id,
            PaneRecord::terminal(format!("Pane {index}"), format!("/srv/work/{index}")),
        );
    }
    let _ = server;
    let mut store = LayoutStore::default();
    store.workspaces.insert(
        remote.id.clone(),
        WorkspaceLayout {
            layout,
            panes: records,
        },
    );
    (workspaces, store, remote.id)
}

pub(super) fn start_server_and_session() -> (TestSshServer, cob_ssh::SshConnection) {
    crate::runtime::runtime().block_on(async {
        let server = TestSshServer::start().await.expect("test SSH server");
        let session = cob_ssh::connect_control(server.config.clone())
            .await
            .unwrap();
        (server, session)
    })
}

fn restart_server(server: TestSshServer) -> TestSshServer {
    crate::runtime::runtime().block_on(async {
        let listener = server
            .stop_and_take_listener()
            .await
            .expect("listener returned");
        TestSshServer::start_on(listener)
            .await
            .expect("restarted test server")
    })
}

pub(super) fn remote_window(
    server: &TestSshServer,
    session: &cob_ssh::SshConnection,
) -> RemoteWindow {
    RemoteWindow {
        user: server.config.user.clone(),
        host: server.config.host.clone(),
        port: server.config.port,
        home: "/srv/work".to_string(),
        config: server.config.clone(),
        client: None,
        server_connect: Default::default(),
        control: session.control.clone(),
    }
}

pub(super) fn open_remote_app<'a>(
    cx: &'a mut TestAppContext,
    server: &TestSshServer,
    initial: cob_ssh::SshConnection,
    count: usize,
) -> (Entity<DeckApp>, String, &'a mut gpui_kit::VisualTestContext) {
    open_remote_app_with_client(cx, server, initial, count, None)
}

pub(super) fn open_remote_app_with_client<'a>(
    cx: &'a mut TestAppContext,
    server: &TestSshServer,
    initial: cob_ssh::SshConnection,
    count: usize,
    client: Option<cob_server_client::Client>,
) -> (Entity<DeckApp>, String, &'a mut gpui_kit::VisualTestContext) {
    let (workspaces, layouts, workspace_id) = remote_fixture(server, count);
    let remote = remote_window(server, &initial);
    // A new login has no client until the shared deployment finishes.
    *remote.server_connect.try_lock().unwrap() = client.map(std::sync::Arc::new);
    let (app, cx) = open_remote_window(cx, remote, workspaces, layouts);
    (app, workspace_id, cx)
}

pub(super) fn open_remote_window(
    cx: &mut TestAppContext,
    remote: RemoteWindow,
    workspaces: WorkspaceSet,
    layouts: LayoutStore,
) -> (Entity<DeckApp>, &mut gpui_kit::VisualTestContext) {
    let state_dir = tempfile::tempdir().expect("temp app state");
    let workspaces_path = state_dir.path().join("workspaces.json");
    let layouts_path = state_dir.path().join("layouts.json");
    let last_session_path = state_dir.path().join("last-session.json");
    let mut state_dir = Some(state_dir);
    let app_slot = Rc::new(RefCell::new(None));
    let slot = app_slot.clone();
    let (_, cx) = cx.add_window_view(move |window, cx| {
        let app = cx.new(|cx| {
            let mut host = super::HostState::from_disk(
                workspaces, layouts, workspaces_path, layouts_path,
            );
            host.remote = Some(remote);
            let mut app = DeckApp::assemble(window, cx, host);
            app.last_session_path = last_session_path;
            app.test_state_dir = state_dir.take();
            app.reconcile_marks(cx);
            app.init_tool_dock(window, cx);
            let active = app.host.active_ws.clone();
            app.activate_workspace(&active, window, cx);
            app
        });
        *slot.borrow_mut() = Some(app.clone());
        gpui_kit::base::Root::new(app, window, cx)
    });
    let app = app_slot.borrow_mut().take().expect("DeckApp entity");
    (app, cx)
}

fn wait_until_down(control: &SshControl) {
    let deadline = Instant::now() + Duration::from_secs(10);
    while crate::runtime::runtime().block_on(control.connection_state())
        != cob_ssh::ConnectionState::Down
        && Instant::now() < deadline
    {
        std::thread::sleep(Duration::from_millis(25));
    }
    assert_eq!(
        crate::runtime::runtime().block_on(control.connection_state()),
        cob_ssh::ConnectionState::Down
    );
}

pub(super) fn wait_for_app(
    cx: &mut gpui_kit::VisualTestContext,
    app: &Entity<DeckApp>,
    mut ready: impl FnMut(&DeckApp) -> bool,
) -> bool {
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        cx.run_until_parked();
        let done = cx.update(|_, cx| app.update(cx, |app, _| ready(app)));
        if done {
            return true;
        }
        if Instant::now() >= deadline {
            return false;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
}

fn click_deferred_pane(
    app: &Entity<DeckApp>,
    cx: &mut gpui_kit::VisualTestContext,
    tab_id: &str,
    pane_id: &str,
) {
    cx.update(|window, cx| {
        app.update(cx, |app, cx| {
            app.dock_pane_activate(tab_id, pane_id, window, cx);
        });
    });
}

fn arm_active_search(app: &mut DeckApp, query: &str) -> cob_fs::Cancellation {
    let token = cob_fs::Cancellation::new();
    let ws_id = app.host.active_ws.clone();
    let space = app.host.spaces.get_mut(&ws_id).expect("active workspace space");
    space.search.begin(SearchMode::Content, query.to_string());
    app.search_cancel = Some(token.clone());
    app.search_generation = app.search_generation.wrapping_add(1);
    token
}

#[gpui_kit::test]
fn settings_connection_repair_needs_only_ssh_and_rejects_stale_hosts(cx: &mut TestAppContext) {
    init_gpui(cx);
    let (mut server, initial) = start_server_and_session();
    let (app, _, cx) = open_remote_app(cx, &server, initial, 1);
    cx.update(|window, cx| {
        app.update(cx, |app, cx| {
            assert!(app.host.remote.as_ref().unwrap().client.is_none());
            let generation = app.host_generation;
            app.reinstall_server(generation.wrapping_add(1), window, cx);
            assert!(!app.settings.reinstalling_server);
            app.reinstall_server(generation, window, cx);
            assert!(app.settings.reinstalling_server);
        });
    });
    // The SSH fixture has no Server asset support. A failed repair must allow retry.
    assert!(wait_for_app(cx, &app, |app| !app.settings.reinstalling_server));
    server.disconnect_all();
}

#[gpui_kit::test]
fn switching_hosts_cancels_the_running_search_before_stashing_space(cx: &mut TestAppContext) {
    init_gpui(cx);
    let (mut server, initial) = start_server_and_session();
    let (app, _workspace, cx) = open_remote_app(cx, &server, initial, 1);
    let target_identity = HostIdentity::new("other", "127.0.0.1", 2222);
    let target_id = target_identity.id();

    cx.update(|window, cx| {
        app.update(cx, |app, cx| {
            let token = arm_active_search(app, "needle");
            let state_dir = app
                .test_state_dir
                .as_ref()
                .expect("test state directory")
                .path();
            let target_state = HostState {
                file_clipboard: None,
                tree: None,
                remote: None,
                workspaces: WorkspaceSet::default(),
                active_ws: String::new(),
                spaces: HashMap::new(),
                layouts: LayoutStore::default(),
                workspaces_path: state_dir.join("other-workspaces.json"),
                layouts_path: state_dir.join("other-layouts.json"),
                workspaces_baseline: WorkspaceSet::default(),
                hidden_workspaces: Default::default(),
                session_manual_order: Vec::new(),
                removed_layouts: Vec::new(),
                server_sessions: crate::server_session::ServerSessionRegistry::new(),
            };
            app.hosts.insert(
                target_id.clone(),
                HostSlot {
                    identity: target_identity.clone(),
                    connection: HostConnection::Disconnected,
                    error: None,
                    ever_connected: false,
                    state: target_state,
                },
            );
            app.host_order.push(target_id.clone());

            app.switch_host(&target_id, window, cx);

            assert!(token.is_cancelled());
            assert!(app.search_cancel.is_none());
            let stashed = app
                .hosts
                .values()
                .flat_map(|slot| slot.state.spaces.values())
                .find(|space| space.search.query == "needle")
                .expect("previous host keeps its workspace");
            assert!(!stashed.search.searching);
            assert!(!stashed.search.searched);
        });
    });
    server.disconnect_all();
}

#[gpui_kit::test]
fn workspace_detach_hides_last_row_and_preserves_layout(cx: &mut TestAppContext) {
    init_gpui(cx);
    let (mut server, initial) = start_server_and_session();
    let (app, id, cx) = open_remote_app(cx, &server, initial, 1);
    cx.update(|window, cx| {
        app.update(cx, |app, cx| {
            for workspace in app.host.workspaces.workspaces() {
                if workspace.id != id {
                    app.host.hidden_workspaces.insert(workspace.id.clone());
                }
            }
            app.close_workspace(&id, window, cx);
            assert!(app.host.active_ws.is_empty());
            assert!(app.workspace_rows(true, true, cx).is_empty());
            assert!(app.host.workspaces.get(&id).unwrap().is_closed());
            assert!(app.host.layouts.workspaces.contains_key(&id));
            assert!(!app.host.spaces.contains_key(&id));

            app.activate_workspace(&id, window, cx);
            assert_eq!(app.host.active_ws, id);
            assert_eq!(app.workspace_rows(true, true, cx).len(), 1);
            app.remove_workspace_now(&id, window, cx);
            assert!(app.host.workspaces.get(&id).is_none());
            assert!(!app.host.layouts.workspaces.contains_key(&id));
            assert!(app.workspace_rows(true, true, cx).is_empty());
        });
    });
    server.disconnect_all();
}

#[gpui_kit::test]
fn detaching_a_workspace_for_pop_out_cancels_its_search(cx: &mut TestAppContext) {
    init_gpui(cx);
    let (mut server, initial) = start_server_and_session();
    let (app, workspace_id, cx) = open_remote_app(cx, &server, initial, 1);

    cx.update(|_window, cx| {
        app.update(cx, |app, _| {
            let token = arm_active_search(app, "needle");
            let space = app
                .detach_space_for_handover(&workspace_id)
                .expect("active space detached");

            assert!(token.is_cancelled());
            assert!(app.search_cancel.is_none());
            assert_eq!(space.search.query, "needle");
            assert!(!space.search.searching);
            assert!(!space.search.searched);
        });
    });
    server.disconnect_all();
}

#[gpui_kit::test]
fn first_server_connection_restores_the_tree_before_starting_a_terminal(
    cx: &mut TestAppContext,
) {
    use crate::server_session::test_support::{
        session_frame, snapshot_attach_result, start_server_with_responses,
    };
    use cob_server_protocol::{
        METHOD_SESSION_ATTACH, METHOD_SESSION_CREATE, METHOD_TREE_ATTACH, METHOD_TREE_UPDATE,
        METHOD_WORKSPACE_OPEN, ServerSessionIdentity,
    };
    use serde_json::json;

    init_gpui(cx);
    let (mut ssh, initial) = start_server_and_session();
    let (_, mut layouts, id) = remote_fixture(&ssh, 1);
    let mut saved = layouts.workspaces.remove(&id).unwrap();
    saved.panes.get_mut("p0").unwrap().server_session =
        Some(ServerSessionIdentity::new("existing", "saved"));
    let responses = HashMap::from([
        (
            METHOD_TREE_ATTACH.to_owned(),
            json!({
                "session_id":"default", "revision":7, "idle_days":30,
                "workspaces":[{"id":"ws", "root":"/srv/work", "name":"remote",
                    "attached":true, "last_active_at":1, "revision":2, "layout":saved}]
            }),
        ),
        (METHOD_TREE_UPDATE.to_owned(), json!(3)),
        (
            METHOD_WORKSPACE_OPEN.to_owned(),
            json!({
                "id":"ws", "root":"/srv/work", "name":"remote", "generation":1
            }),
        ),
    ]);
    let attach = snapshot_attach_result("existing", session_frame(&[], 1), 1, 1);
    let (client, mut rpc) = crate::runtime::runtime().block_on(start_server_with_responses(
        attach,
        responses,
        HashMap::new(),
    ));
    let (app, _, cx) = open_remote_app_with_client(cx, &ssh, initial, 100, Some(client));
    let mut calls = Vec::new();
    assert!(
        wait_for_app(cx, &app, |_| {
            while let Ok((method, params)) = rpc.try_next_request() {
                if method == METHOD_SESSION_ATTACH {
                    assert_eq!(params["session_id"], "existing");
                }
                calls.push(method);
            }
            calls.iter().any(|m| m == METHOD_SESSION_ATTACH)
        }),
        "expected a resume, got {calls:?}"
    );
    let startup = calls
        .iter()
        .map(String::as_str)
        .filter(|m| {
            matches!(
                *m,
                METHOD_TREE_ATTACH
                    | METHOD_WORKSPACE_OPEN
                    | METHOD_SESSION_CREATE
                    | METHOD_SESSION_ATTACH
            )
        })
        .collect::<Vec<_>>();
    assert_eq!(
        startup,
        [
            METHOD_TREE_ATTACH,
            METHOD_WORKSPACE_OPEN,
            METHOD_SESSION_ATTACH
        ]
    );
    assert_eq!(ssh.shell_requests.load(Ordering::SeqCst), 0);
    cx.update(|_, cx| {
        app.update(cx, |app, cx| {
            let space = app.current_space().unwrap();
            assert_eq!(space.layout.tabs.len(), 1);
            assert!(space.deferred_remote_terminals.is_empty());
            assert!(
                space.panes["p0"]
                    .terminal()
                    .unwrap()
                    .read(cx)
                    .is_server_session()
            );
            app.kill_all_sessions(cx);
        })
    });
    rpc.disconnect();
    ssh.disconnect_all();
}

#[gpui_kit::test]
fn denied_workspace_is_retryable_without_falling_back_to_ssh(cx: &mut TestAppContext) {
    use crate::server_session::test_support::{
        session_frame, snapshot_attach_result, start_server_with_responses,
    };
    use cob_server_protocol::{
        ErrorCode, METHOD_TREE_ATTACH, METHOD_WORKSPACE_OPEN, ProtocolError,
    };

    init_gpui(cx);
    let (mut ssh, initial) = start_server_and_session();
    let responses = HashMap::from([(
        METHOD_TREE_ATTACH.to_owned(),
        serde_json::json!({
            "session_id":"default", "revision":0, "idle_days":30, "workspaces":[]
        }),
    )]);
    let errors = HashMap::from([(
        METHOD_WORKSPACE_OPEN.to_owned(),
        ProtocolError::new(ErrorCode::PermissionDenied, "access denied"),
    )]);
    let attach = snapshot_attach_result("unused", session_frame(&[], 1), 1, 1);
    let (client, mut rpc) = crate::runtime::runtime()
        .block_on(start_server_with_responses(attach, responses, errors));
    let (app, _, cx) = open_remote_app_with_client(cx, &ssh, initial, 0, Some(client));
    let mut attempts = 0;
    for expected in 1..=2 {
        assert!(wait_for_app(cx, &app, |app| {
            while let Ok((method, _)) = rpc.try_next_request() {
                if method == METHOD_WORKSPACE_OPEN {
                    attempts += 1;
                }
            }
            attempts == expected
                && app.current_space().is_some_and(|s| {
                    matches!(
                        s.remote_backend_error,
                        Some(super::RemoteBackendError::Workspace(_))
                    )
                })
        }));
        cx.update(|_, cx| {
            app.update(cx, |app, cx| {
                let terminal = app
                    .current_space()
                    .unwrap()
                    .active_pane()
                    .unwrap()
                    .terminal()
                    .unwrap();
                assert!(
                    terminal
                        .read(cx)
                        .connect_error_message()
                        .unwrap()
                        .contains("access denied")
                );
                assert!(!terminal.read(cx).is_plain_ssh());
                if expected == 1 {
                    terminal
                        .update(cx, |_, cx| cx.emit(crate::terminal_pane::PaneEvent::BackendRetryRequested));
                } else {
                    app.kill_all_sessions(cx);
                }
            })
        });
    }
    assert_eq!(ssh.shell_requests.load(Ordering::SeqCst), 0);
    rpc.disconnect();
    ssh.disconnect_all();
}

#[gpui_kit::test]
fn remote_restore_opens_plain_ssh_only_for_activated_panes(cx: &mut TestAppContext) {
    init_gpui(cx);
    let (mut server, initial) = start_server_and_session();
    let (app, _workspace, cx) = open_remote_app(cx, &server, initial, 100);

    assert_eq!(
        server.shell_requests.load(Ordering::SeqCst),
        0,
        "login must not open a shell"
    );
    cx.update(|window, cx| {
        app.update(cx, |app, cx| {
            let space = app.current_space().expect("active remote workspace");
            assert_eq!(space.deferred_remote_terminals.len(), 100);
            assert!(
                space.panes.is_empty(),
                "restoring a remote layout must not create shells"
            );
            app.dock_pane_activate("t42", "p42", window, cx);
            let space = app.current_space().expect("active remote workspace");
            assert_eq!(space.deferred_remote_terminals.len(), 99);
            assert_eq!(space.panes.len(), 1);
            assert!(!space.deferred_remote_terminals.contains_key("p42"));
            assert!(space.deferred_remote_terminals.contains_key("p43"));
        });
    });
    assert!(
        wait_for_app(cx, &app, |app| server.shell_requests.load(Ordering::SeqCst)
            == 1
            && app
                .current_space()
                .is_some_and(|s| s.remote_backend_error.is_some())),
        "activation must open SSH after deployment fails"
    );

    click_deferred_pane(&app, cx, "t43", "p43");
    assert!(
        wait_for_app(cx, &app, |_| server.shell_requests.load(Ordering::SeqCst)
            == 2),
        "only the two activated panes should open SSH shells"
    );
    cx.update(|_window, cx| {
        app.update(cx, |app, cx| {
            let space = app.current_space().expect("active remote workspace");
            assert_eq!(space.panes.len(), 2);
            assert_eq!(space.deferred_remote_terminals.len(), 98);
            app.kill_all_sessions(cx);
        });
    });
    server.disconnect_all();
}

#[gpui_kit::test]
fn ssh_form_submission_reconnects_the_host_and_activates_the_pending_pane(
    cx: &mut TestAppContext,
) {
    init_gpui(cx);
    let (server, initial) = start_server_and_session();
    let (app, workspace_id, cx) = open_remote_app(cx, &server, initial, 2);
    // TestSshServer supports shell channels only, without Server deployment.
    cx.update(|_, cx| {
        app.update(cx, |app, _| {
            app.transport_fixture_home = Some("/srv/work".into())
        })
    });
    let host_id = HostIdentity::new(
        server.config.user.clone(),
        server.config.host.clone(),
        server.config.port,
    )
    .id();
    let control = cx.update(|_, cx| {
        app.update(cx, |app, _| {
            app.host.remote.as_ref().expect("remote window").control.clone()
        })
    });

    // Drop the transport pool and wait until the client observes it.
    let mut server = server;
    server.disconnect_all();
    wait_until_down(&control);
    click_deferred_pane(&app, cx, "t1", "p1");
    cx.update(|_window, cx| {
        app.update(cx, |app, _| {
            assert!(!app.remote_connected());
            assert_eq!(
                app.host_connection(&host_id),
                Some(HostConnection::Disconnected)
            );
            let space = app.current_space().expect("active remote workspace");
            assert_eq!(space.deferred_remote_terminals.len(), 2);
            assert!(space.panes.is_empty());
            assert_eq!(
                app.pending_deferred_activation
                    .as_ref()
                    .map(|pending| (pending.host_id.as_str(), pending.pane_id.as_str())),
                Some((host_id.as_str(), "p1"))
            );
            assert!(
                app.ssh_form.is_some(),
                "a host with no saved credentials must open the reconnect form"
            );
        });
    });

    // Restart the same endpoint on the same port, then submit the real
    // SSH form against it.
    let port = server.config.port;
    let mut server = restart_server(server);
    assert_eq!(server.config.port, port);
    let login = server.config.clone();
    cx.update(|window, cx| {
        app.update(cx, |app, cx| {
            let form = app.ssh_form.as_mut().expect("reconnect form");
            form.auth = SshAuthChoice::Password;
            form.trust_new = true;
            let host = form.host.clone();
            let port = form.port.clone();
            let user = form.user.clone();
            let password = form.password.clone();
            host.update(cx, |state, cx| {
                state.set_value(login.host.clone(), window, cx)
            });
            port.update(cx, |state, cx| {
                state.set_value(login.port.to_string(), window, cx)
            });
            user.update(cx, |state, cx| {
                state.set_value(login.user.clone(), window, cx)
            });
            password.update(cx, |state, cx| state.set_value("secret", window, cx));
            app.connect_ssh(window, cx);
        });
    });
    assert!(
        wait_for_app(cx, &app, |app| {
            app.remote_connected()
                && app.pending_deferred_activation.is_none()
                && app.ssh_form.is_none()
        }),
        "the SSH form did not reconnect the host"
    );
    assert!(wait_for_app(cx, &app, |_| server
        .shell_requests
        .load(Ordering::SeqCst)
        == 1));
    cx.run_until_parked();
    cx.update(|_window, cx| {
        app.update(cx, |app, cx| {
            assert!(app.remote_connected());
            assert_eq!(
                app.host_connection(&host_id),
                Some(HostConnection::Connected)
            );
            assert!(app.pending_deferred_activation.is_none());
            let space = app.host.spaces.get(&workspace_id).expect("rebuilt workspace");
            assert_eq!(space.deferred_remote_terminals.len(), 1);
            assert!(space.deferred_remote_terminals.contains_key("p0"));
            assert_eq!(space.panes.len(), 1);
            app.kill_all_sessions(cx);
        });
    });
    assert_eq!(
        server.shell_requests.load(Ordering::SeqCst),
        1,
        "reconnecting opens only the requested pane's SSH shell"
    );
    server.disconnect_all();
}

#[gpui_kit::test]
fn cancelling_the_ssh_form_clears_the_pending_activation(cx: &mut TestAppContext) {
    init_gpui(cx);
    let (server, initial) = start_server_and_session();
    let (app, _workspace, cx) = open_remote_app(cx, &server, initial, 2);
    let control = cx.update(|_, cx| {
        app.update(cx, |app, _| {
            app.host.remote.as_ref().expect("remote window").control.clone()
        })
    });
    let mut server = server;
    server.disconnect_all();
    wait_until_down(&control);
    click_deferred_pane(&app, cx, "t0", "p0");
    cx.update(|_window, cx| {
        app.update(cx, |app, cx| {
            assert!(app.pending_deferred_activation.is_some());
            assert!(app.ssh_form.is_some());
            app.dismiss_ssh(cx);
            assert!(app.pending_deferred_activation.is_none());
            assert!(app.ssh_form.is_none());
            let space = app.current_space().expect("active remote workspace");
            assert_eq!(space.deferred_remote_terminals.len(), 2);
            assert!(space.panes.is_empty());
        });
    });
    // The placeholder remains retryable after cancellation.
    click_deferred_pane(&app, cx, "t0", "p0");
    cx.update(|_window, cx| {
        app.update(cx, |app, _| {
            assert!(app.pending_deferred_activation.is_some());
            assert!(app.ssh_form.is_some());
        });
    });
    server.disconnect_all();
}

#[gpui_kit::test]
fn saved_reconnect_path_activates_the_pending_pane(cx: &mut TestAppContext) {
    init_gpui(cx);
    let (server, initial) = start_server_and_session();
    let (app, workspace_id, cx) = open_remote_app(cx, &server, initial, 2);
    // TestSshServer supports shell channels only, without Server deployment.
    cx.update(|_, cx| {
        app.update(cx, |app, _| {
            app.transport_fixture_home = Some("/srv/work".into())
        })
    });
    let identity = HostIdentity::new(
        server.config.user.clone(),
        server.config.host.clone(),
        server.config.port,
    );
    let host_id = identity.id();
    let control = cx.update(|_, cx| {
        app.update(cx, |app, _| {
            app.host.remote.as_ref().expect("remote window").control.clone()
        })
    });
    let mut server = server;
    server.disconnect_all();
    wait_until_down(&control);
    click_deferred_pane(&app, cx, "t1", "p1");
    cx.update(|_window, cx| {
        app.update(cx, |app, _| {
            assert_eq!(
                app.pending_deferred_activation
                    .as_ref()
                    .map(|pending| pending.pane_id.as_str()),
                Some("p1")
            );
            // Drop the fallback form; the saved-credential path drives the
            // reconnect instead.
            app.ssh_form = None;
        });
    });
    let mut server = restart_server(server);
    let config = server.config.clone();
    cx.update(|window, cx| {
        app.update(cx, |app, cx| {
            app.start_saved_host_reconnect(identity.ssh().unwrap().clone(), config, window, cx);
        });
    });
    assert!(
        wait_for_app(cx, &app, |app| {
            app.remote_connected() && app.pending_deferred_activation.is_none()
        }),
        "the saved reconnect path did not finish"
    );
    assert!(wait_for_app(cx, &app, |_| server
        .shell_requests
        .load(Ordering::SeqCst)
        == 1));
    cx.run_until_parked();
    cx.update(|_window, cx| {
        app.update(cx, |app, cx| {
            assert!(app.remote_connected());
            assert_eq!(
                app.host_connection(&host_id),
                Some(HostConnection::Connected)
            );
            let space = app.host.spaces.get(&workspace_id).expect("rebuilt workspace");
            assert_eq!(space.deferred_remote_terminals.len(), 1);
            assert!(space.deferred_remote_terminals.contains_key("p0"));
            assert_eq!(space.panes.len(), 1);
            app.kill_all_sessions(cx);
        });
    });
    assert_eq!(server.shell_requests.load(Ordering::SeqCst), 1);
    server.disconnect_all();
}
