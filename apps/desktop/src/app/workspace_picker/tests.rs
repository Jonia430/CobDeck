use super::{
    DeckApp, HostConnection, HostIdentity, HostSlot, HostState,
    collect_recent, recent_entry_input,
};
use crate::layout_store::LayoutStore;
use crate::last_session;
use cob_connections::RecentStore;
use cob_workspace::WorkspaceSet;
use std::collections::HashMap;
use super::super::Space;
use gpui_kit::TestAppContext;

#[test]
fn all_hosts_merge_by_visit_time_and_filter_by_account_path_or_host() {
    let dir = tempfile::tempdir().unwrap();
    let local = dir.path().join("recents.json");
    let remote = dir.path().join("remote");
    let mut store = RecentStore::default();
    store.record_local("/local/client".into());
    store.touch_front(20);
    store.save(&local).unwrap();
    let mut files = Vec::new();
    for (user, port, time) in [("dev", 22, 10), ("dev", 2222, 30), ("qa", 22, 40)] {
        let path = remote
            .join(format!("{user}@box-{port}"))
            .join("recents.json");
        let mut store = RecentStore::default();
        store.record_ssh(user, "box", port, "/srv/app", None);
        store.touch_front(time);
        store.save(&path).unwrap();
        files.push(path);
    }
    let rows = collect_recent(&local, &remote, files);
    let ids: Vec<_> = rows.iter().map(|r| r.host.id()).collect();
    assert_eq!(ids, ["qa@box:22", "dev@box:2222", "local", "dev@box:22"]);
    let host = HostIdentity::new("dev", "BOX", 22);
    assert_eq!(
        rows.iter().filter(|r| r.matches(Some(&host), "")).count(),
        1
    );
    assert_eq!(rows.iter().filter(|r| r.matches(None, "box")).count(), 3);
    assert_eq!(
        rows.iter().filter(|r| r.matches(None, "/srv/app")).count(),
        3
    );
    assert!(rows[2].matches(Some(&HostIdentity::Local), "client"));
    assert!(!rows[2].matches(Some(&host), "client"));
}

#[gpui_kit::test]
fn switching_the_picker_or_cancelling_never_activates_another_host(cx: &mut TestAppContext) {
    use super::super::deferred_restore_tests::*;
    init_gpui(cx);
    let (mut ssh, initial) = start_server_and_session();
    let (app, _, cx) = open_remote_app(cx, &ssh, initial, 1);
    let local = tempfile::tempdir().unwrap();
    let client = crate::local_server::test_client();
    cx.update(|window, cx| {
        app.update(cx, |app, cx| {
            let original = app.active_host_id();
            app.local_client = Some(client);
            app.open_add_workspace_on(HostIdentity::Local, window, cx);
            assert_eq!(app.active_host_id(), original);
            let picker = app.workspace_picker.as_ref().unwrap();
            assert_eq!(picker.target, HostIdentity::Local);
            let path = local.path().display().to_string();
            picker
                .input
                .update(cx, |state, cx| state.set_value(path, window, cx));
            app.add_workspace_from_input(window, cx);
            app.close_overlays(window, cx);
            assert!(app.workspace_picker.is_none());
        })
    });
    cx.run_until_parked();
    cx.update(|_, cx| {
        app.update(cx, |app, cx| {
            assert!(app.is_remote());
            assert_eq!(app.host_order.len(), 1);
            app.kill_all_sessions(cx);
        })
    });
    ssh.disconnect_all();
}

#[gpui_kit::test]
fn offline_recent_resumes_after_authentication_only_on_its_own_account(cx: &mut TestAppContext) {
    use super::super::deferred_restore_tests::*;
    use crate::server_session::test_support::{
        session_frame, snapshot_attach_result, start_server_with_responses,
    };
    use cob_server_protocol::{
        METHOD_HOST_CANONICAL_DIR, METHOD_TREE_ATTACH, METHOD_WORKSPACE_OPEN,
    };
    use serde_json::json;
    init_gpui(cx);
    let (mut first, initial) = start_server_and_session();
    let (mut ssh, login) = start_server_and_session();
    let (app, _, cx) = open_remote_app(cx, &first, initial, 1);
    let mut remote = remote_window(&ssh, &login);
    let target = HostIdentity::from_remote(&remote);
    let responses = HashMap::from([
        (
            METHOD_HOST_CANONICAL_DIR.to_owned(),
            json!({"path":"/srv/selected"}),
        ),
        (
            METHOD_TREE_ATTACH.to_owned(),
            json!({
                "session_id":"default", "revision":1,"idle_days":30,
                "workspaces":[{"id":"ws","root":"/srv/other","name":"other","attached":true,"last_active_at":1,"revision":1,"layout":null}]
            }),
        ),
        (
            METHOD_WORKSPACE_OPEN.to_owned(),
            json!({"id":"picked","root":"/srv/selected","name":"selected","generation":1}),
        ),
    ]);
    let (client, mut rpc) = crate::runtime::runtime().block_on(start_server_with_responses(
        snapshot_attach_result("existing", session_frame(&[], 1), 1, 1),
        responses,
        HashMap::new(),
    ));
    remote.client = Some(std::sync::Arc::new(client));
    cx.update(|window, cx| {
        app.update(cx, |app, cx| {
            let dir = app.test_state_dir.as_ref().unwrap().path().join("other");
            app.hosts.insert(
                target.id(),
                HostSlot {
                    identity: target.clone(),
                    connection: HostConnection::Disconnected,
                    error: None,
                    ever_connected: false,
                    state: HostState::from_disk(
                        WorkspaceSet::default(),
                        LayoutStore::default(),
                        dir.join("workspaces.json"),
                        dir.join("layouts.json"),
                    ),
                },
            );
            app.host_order.push(target.id());
            app.open_add_workspace(window, cx);
            let active = app.active_host.clone().unwrap();
            app.select_workspace_host(
                target.clone(),
                Some("/srv/selected".into()),
                None,
                window,
                cx,
            );
            assert!(app.ssh_form.is_some());
            assert_eq!(app.active_host.as_ref(), Some(&active));
            // A different account chosen on the credential form must not get the old path.
            app.picker_authenticated(app.host.remote.clone().unwrap(), window, cx);
            let picker = app.workspace_picker.as_ref().unwrap();
            assert_eq!(picker.target, active);
            assert_eq!(picker.input.read(cx).value().as_ref(), "~/");
            assert!(!picker.busy);
            app.select_workspace_host(
                target.clone(),
                Some("/srv/selected".into()),
                None,
                window,
                cx,
            );
            assert!(app.ssh_form.is_some());
            app.picker_authenticated(remote, window, cx);
        })
    });
    let mut verified = false;
    let mut opened = false;
    assert!(wait_for_app(cx, &app, |app| {
        while let Ok((method, params)) = rpc.try_next_request() {
            if method == METHOD_HOST_CANONICAL_DIR {
                assert_eq!(params["path"], "/srv/selected");
                verified = true;
            }
            if method == METHOD_WORKSPACE_OPEN {
                assert_eq!(params["root"], "/srv/selected");
                opened = true;
            }
        }
        verified && opened && app.active_host.as_ref() == Some(&target)
    }));
    cx.update(|_, cx| {
        app.update(cx, |app, cx| {
            assert!(app.workspace_picker.is_none());
            assert!(app.host.workspaces.find_remote("/srv/selected").is_some());
            assert!(app.host.workspaces.find_remote("/srv/work").is_none());
            app.kill_all_sessions(cx);
        })
    });
    rpc.disconnect();
    first.disconnect_all();
    ssh.disconnect_all();
}

#[gpui_kit::test]
fn global_recent_round_trip_preserves_live_local_and_ssh_panes(cx: &mut TestAppContext) {
    use super::super::deferred_restore_tests::*;
    use crate::server_session::test_support::{
        session_frame, snapshot_attach_result, start_server_with_responses,
    };
    use cob_server_protocol::{
        METHOD_HOST_CANONICAL_DIR, METHOD_TREE_ATTACH, METHOD_TREE_UPDATE, METHOD_WORKSPACE_OPEN,
        ServerSessionIdentity,
    };
    use serde_json::json;

    init_gpui(cx);
    let (mut ssh, initial) = start_server_and_session();
    let (_, mut layouts, id) = remote_fixture(&ssh, 1);
    let mut layout = layouts.workspaces.remove(&id).unwrap();
    layout.panes.get_mut("p0").unwrap().server_session =
        Some(ServerSessionIdentity::new("existing", "saved"));
    let responses = HashMap::from([
        (
            METHOD_TREE_ATTACH.to_owned(),
            json!({
                "session_id":"default", "revision":7,"idle_days":30,
                "workspaces":[{"id":"ws","root":"/srv/work","name":"remote","attached":true,"last_active_at":1,"revision":2,"layout":layout}]
            }),
        ),
        (METHOD_TREE_UPDATE.to_owned(), json!(3)),
        (
            METHOD_WORKSPACE_OPEN.to_owned(),
            json!({"id":"ws","root":"/srv/work","name":"remote","generation":1}),
        ),
        (
            METHOD_HOST_CANONICAL_DIR.to_owned(),
            json!({"path":"/srv/work"}),
        ),
    ]);
    let (client, rpc) = crate::runtime::runtime().block_on(start_server_with_responses(
        snapshot_attach_result("existing", session_frame(&[], 1), 1, 1),
        responses,
        HashMap::new(),
    ));
    let (app, _, cx) = open_remote_app_with_client(cx, &ssh, initial, 1, Some(client));
    assert!(wait_for_app(cx, &app, |app| app.host.tree.is_some()
        && app
            .current_space()
            .is_some_and(|s| s.panes.contains_key("p0"))));
    let local = tempfile::tempdir().unwrap();
    let local_path = local.path().display().to_string();
    let local_client = crate::local_server::test_client();
    let (remote, terminal) = cx.update(|window, cx| {
        app.update(cx, |app, cx| {
            let remote = app.active_host.clone().unwrap();
            let terminal = app.current_space().unwrap().panes["p0"]
                .terminal()
                .unwrap()
                .clone();
            let dir = app.test_state_dir.as_ref().unwrap().path().join("local");
            let mut workspaces = WorkspaceSet::default();
            workspaces.project_local(local.path().into());
            app.hosts.insert(
                "local".into(),
                HostSlot {
                    identity: HostIdentity::Local,
                    connection: HostConnection::Connected,
                    error: None,
                    ever_connected: true,
                    state: HostState::from_disk(
                        workspaces,
                        LayoutStore::default(),
                        dir.join("workspaces.json"),
                        dir.join("layouts.json"),
                    ),
                },
            );
            app.host_order.push("local".into());
            app.local_client = Some(local_client);
            app.open_add_workspace(window, cx);
            let picker = app.workspace_picker.as_ref().unwrap();
            assert_eq!(picker.target, remote);
            assert!(picker.recent.iter().any(|r| r.host == HostIdentity::Local));
            app.select_workspace_host(HostIdentity::Local, Some(local_path), None, window, cx);
            (remote, terminal)
        })
    });
    assert!(wait_for_app(cx, &app, |a| !a.is_remote()
        && a.current_space().and_then(Space::active_pane).is_some()));
    let local_terminal = cx.update(|window, cx| {
        app.update(cx, |app, cx| {
            let local_terminal = app
                .current_space()
                .unwrap()
                .active_pane()
                .unwrap()
                .terminal()
                .unwrap()
                .clone();
            assert!(app.hosts[&remote.id()].state.tree.is_some());
            let session = last_session::load(&app.last_session_path).unwrap();
            assert_eq!(
                session.into_hosts(),
                (
                    HostIdentity::Local,
                    vec![remote.clone(), HostIdentity::Local]
                )
            );
            app.open_add_workspace(window, cx);
            let picker = app.workspace_picker.as_ref().unwrap();
            let row = picker.recent.iter().find(|r| r.host == remote).unwrap();
            app.select_workspace_host(
                remote.clone(),
                recent_entry_input(&row.entry),
                None,
                window,
                cx,
            );
            local_terminal
        })
    });
    assert!(wait_for_app(cx, &app, |a| a.is_remote() && a.workspace_picker.is_none()));
    cx.update(|window, cx| {
        app.update(cx, |app, cx| {
            assert_eq!(
                app.current_space().unwrap().panes["p0"].terminal().unwrap(),
                &terminal
            );
            assert_eq!(
                app.host.workspaces
                    .workspaces()
                    .iter()
                    .filter(|w| w.remote_root() == Some("/srv/work"))
                    .count(),
                1
            );
            assert!(app.is_current_terminal("p0", &terminal));
            DeckApp::defer_terminal_action("p0", &terminal, window, cx, |_, _, _, _| {
                panic!("a queued action from SSH reached the local workspace");
            });
            app.open_host("local", window, cx);
            assert!(!app.is_current_terminal("p0", &terminal));
            assert_eq!(
                app.current_space()
                    .unwrap()
                    .active_pane()
                    .unwrap()
                    .terminal()
                    .unwrap(),
                &local_terminal
            );
        })
    });
    cx.run_until_parked();
    cx.update(|_, cx| app.update(cx, |app, cx| app.kill_all_sessions(cx)));
    rpc.disconnect();
    ssh.disconnect_all();
}
