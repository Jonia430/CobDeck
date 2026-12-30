use super::{
    DeckApp, PaneKindTag, Space, TabDrag, TabLayoutDropPreview, pane_dock_key,
};
use cob_layout::{Layout, PaneNode, SplitDirection, TabLayout};
use cob_workspace::WorkspaceSet;
use crate::layout_store::LayoutStore;
use crate::pane_dock::{PaneDockContent, PaneDockLab, PaneDockSeed, PaneDockSnapshot};
use crate::prefs::{self, Prefs};
use gpui_kit::SharedString;
use crate::editor::EditorPane;
use gpui_kit::{AppContext as _, Entity, TestAppContext, VisualTestContext};
use std::{cell::RefCell, rc::Rc};
use tempfile::TempDir;

struct TestShell<'a> {
    app: Entity<DeckApp>,
    workspace_a: String,
    workspace_b: String,
    cx: &'a mut VisualTestContext,
    _dirs: [TempDir; 3],
}

fn open_shell<'a>(cx: &'a mut TestAppContext) -> TestShell<'a> {
    cx.update(|cx| {
        gpui_kit::init(cx);
        super::bind_keys(cx);
        prefs::install(cx);
        let mut prefs = cx.global::<Prefs>().clone();
        prefs.auto_check_updates = false;
        prefs.remember_ssh_sessions = false;
        cx.set_global(prefs);
    });

    let root_a_dir = tempfile::tempdir().expect("workspace a");
    let root_b_dir = tempfile::tempdir().expect("workspace b");
    let state_dir = tempfile::tempdir().expect("state");
    let mut workspaces = WorkspaceSet::new_default(root_a_dir.path().to_path_buf()).unwrap();
    let workspace_a = workspaces.active_id().unwrap().to_string();
    let workspace_b = workspaces
        .add_local(root_b_dir.path().to_path_buf())
        .unwrap()
        .id;
    workspaces.activate(&workspace_a);

    let root_a = workspaces
        .get(&workspace_a)
        .unwrap()
        .local_root()
        .unwrap()
        .to_path_buf();
    let root_b = workspaces
        .get(&workspace_b)
        .unwrap()
        .local_root()
        .unwrap()
        .to_path_buf();
    let workspaces_path = state_dir.path().join("workspaces.json");
    let layouts_path = state_dir.path().join("layouts.json");
    let workspace_a_for_app = workspace_a.clone();
    let workspace_b_for_app = workspace_b.clone();
    let slot = Rc::new(RefCell::new(None));
    let slot_for_view = slot.clone();
    let (_, cx) = cx.add_window_view(move |window, cx| {
        let app = cx.new(|cx| {
            let host = super::HostState::from_disk(
                workspaces, LayoutStore::default(), workspaces_path, layouts_path,
            );
            let mut app = DeckApp::assemble(window, cx, host);
            app.tool_visible = false;
            let client = crate::local_server::test_client();
            for (id, root) in [
                (workspace_a_for_app.clone(), root_a.clone()),
                (workspace_b_for_app.clone(), root_b.clone()),
            ] {
                let mut space = Space::new(
                    window,
                    cx,
                    id.clone(),
                    app.host.server_sessions.clone(),
                    root.display().to_string(),
                    false,
                );
                space.backend =
                    Some(crate::backend::Backend::fixture(client.clone(), &root).unwrap());
                app.host.spaces.insert(id, space);
            }
            app
        });
        *slot_for_view.borrow_mut() = Some(app.clone());
        gpui_kit::base::Root::new(app, window, cx)
    });
    let app = slot.borrow_mut().take().expect("DeckApp entity");
    TestShell {
        app,
        workspace_a,
        workspace_b,
        cx,
        _dirs: [root_a_dir, root_b_dir, state_dir],
    }
}

#[track_caller]
fn wait_for_projection(
    shell: &mut TestShell<'_>,
    ready: impl Fn(&DeckApp, &gpui_kit::App) -> bool,
) {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(15);
    loop {
        shell.cx.run_until_parked();
        if shell.cx.update(|_, cx| ready(shell.app.read(cx), cx)) {
            return;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "server projection timed out"
        );
        std::thread::sleep(std::time::Duration::from_millis(4));
    }
}

#[gpui_kit::test]
fn ssh_reconnect_keeps_unsaved_editor_until_the_new_tree_can_be_applied(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let mut shell = open_shell(cx);
    let workspace = shell.workspace_a.clone();
    std::fs::write(shell._dirs[0].path().join("keep.txt"), "before").unwrap();
    let mut layout = Layout::new();
    layout.add_tab(TabLayout::new("t1", "keep.txt", "editor"));
    set_layout(&mut shell, &workspace, layout);
    let editor = shell.cx.update(|window, cx| {
        cx.global_mut::<Prefs>().auto_save = cob_config::AutoSaveMode::Off;
        shell.app.update(cx, |app, cx| {
            let space = app.host.spaces.get_mut(&workspace).unwrap();
            let backend = space.backend.clone().unwrap();
            let content = backend.read_file("keep.txt").fixture();
            let editor = cx.new(|cx| EditorPane::new(window, cx, &content, backend));
            DeckApp::install_editor(space, "editor".into(), editor.clone(), window, cx);
            editor.read(cx).diff_state().update(cx, |input, cx| input.focus(window, cx));
            editor
        })
    });
    draw_settings(&mut shell);
    shell.cx.simulate_input("dirty");
    draw_settings(&mut shell);
    shell.cx.update(|_, cx| {
        shell.app.update(cx, |app, cx| {
            assert!(editor.read(cx).is_dirty());
            app.persist_layouts(cx);
            DeckApp::prepare_ssh_reconnect(&mut app.host.spaces, &app.host.layouts, cx);
            assert_eq!(app.host.spaces.len(), 1);
            let space = app.host.spaces.get(&workspace).unwrap();
            assert!(space.backend.is_none());
            assert_eq!(space.panes["editor"].editor(cx), Some(&editor));
            assert!(editor.read(cx).is_dirty());
        });
    });
}

#[gpui_kit::test]
fn local_tree_reconnect_keeps_dirty_editor_and_saves_over_new_ipc(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let mut shell = open_shell(cx);
    let state = shell._dirs[2].path().join("isolated");
    let host = crate::local_server::LocalHost::new(state.clone());
    let ws = shell.workspace_a.clone();
    let file = shell._dirs[0].path().join("keep.txt");
    std::fs::write(&file, "before").unwrap();
    shell.cx.update(|window, cx| {
        cx.global_mut::<Prefs>().auto_save = cob_config::AutoSaveMode::Off;
        shell.app.update(cx, |app, cx| {
            app.host.spaces.clear();
            app.local_host = Some(host.clone());
            app.activate_workspace(&ws, window, cx);
        });
    });
    wait_for_projection(&mut shell, |app, cx| {
        app.current_space()
            .and_then(Space::active_pane)
            .and_then(super::PaneItem::terminal)
            .is_some_and(|p| p.read(cx).is_connected())
    });
    shell.cx.update(|window, cx| {
        shell
            .app
            .update(cx, |app, cx| app.open_file(&ws, "keep.txt", window, cx));
    });
    wait_for_projection(&mut shell, |app, cx| {
        app.current_space()
            .and_then(Space::active_pane)
            .and_then(|p| p.editor(cx))
            .is_some()
    });
    let (editor, old) = shell.cx.update(|window, cx| {
        let app = shell.app.read(cx);
        let old = app.server_client().unwrap();
        let editor = app
            .current_space()
            .unwrap()
            .active_pane()
            .unwrap()
            .editor(cx)
            .unwrap()
            .clone();
        let input = editor.read(cx).diff_state();
        input.update(cx, |input, cx| input.focus(window, cx));
        (editor, old)
    });
    draw_settings(&mut shell);
    shell.cx.simulate_keystrokes("ctrl-a");
    shell.cx.simulate_input("unsaved");
    draw_settings(&mut shell);
    wait_for_projection(&mut shell, |_, cx| editor.read(cx).is_dirty());
    crate::runtime::runtime().spawn(async move { host.shutdown_child().await });
    wait_for_projection(&mut shell, |app, _| {
        old.is_closed()
            && app
                .current_space()
                .and_then(Space::backend)
                .is_some_and(|fs| !fs.client().is_closed())
    });
    shell.cx.update(|window, cx| {
        let app = shell.app.read(cx);
        assert_eq!(
            app.current_space()
                .unwrap()
                .active_pane()
                .unwrap()
                .editor(cx),
            Some(&editor)
        );
        assert!(editor.read(cx).is_dirty());
        editor.update(cx, |editor, cx| editor.save(window, cx, false));
    });
    wait_for_projection(&mut shell, |_, cx| !editor.read(cx).is_dirty());
    assert_eq!(std::fs::read_to_string(file).unwrap(), "unsaved");
    assert!(
        state
            .join("local-server/state/sessions/default.json")
            .is_file()
    );
    assert!(
        LayoutStore::load(&shell._dirs[2].path().join("layouts.json"))
            .workspaces
            .is_empty()
    );
}

fn three_pane_layout() -> Layout {
    let mut layout = Layout::new();
    layout.add_tab(TabLayout::new("tab1", "Tab 1", "a"));
    assert!(layout.split_pane("tab1", "a", SplitDirection::Row, "s1", "b", 0.5));
    assert!(layout.split_pane("tab1", "b", SplitDirection::Row, "s2", "c", 0.5));
    assert!(layout.set_active_pane("tab1", "a"));
    layout
}

fn snapshot_for(layout: &Layout, tab_id: &str, active: &str) -> PaneDockSnapshot {
    let tab = layout.tab(tab_id).expect("tab layout");
    let seeds = tab
        .leaves()
        .into_iter()
        .map(|pane_id| {
            let label = SharedString::from(pane_id.to_string());
            PaneDockSeed::new(
                pane_id.to_string(),
                label.clone(),
                PaneDockContent::Missing(label),
            )
        })
        .collect();
    PaneDockSnapshot {
        root: tab.root.clone(),
        active: Some(active.to_string()),
        zoomed: tab.zoomed_pane().map(str::to_string),
        seeds,
    }
}

fn set_layout(shell: &mut TestShell<'_>, workspace_id: &str, layout: Layout) {
    shell.cx.update(|_, cx| {
        shell.app.update(cx, |app, _| {
            app.host.spaces.get_mut(workspace_id).unwrap().layout = layout;
        });
    });
}

fn install_dock(
    shell: &mut TestShell<'_>,
    workspace_id: &str,
    tab_id: &str,
    snapshot: PaneDockSnapshot,
) -> String {
    let key = pane_dock_key("local", workspace_id, tab_id);
    let dock_key = key.clone();
    let tab_id = tab_id.to_string();
    shell.cx.update(|window, cx| {
        shell.app.update(cx, |app, cx| {
            let owner = cx.entity().downgrade();
            let dock = cx.new(|cx| {
                PaneDockLab::new(owner, dock_key.clone().into(), tab_id, snapshot, window, cx)
            });
            app.pane_docks.insert(dock_key, dock);
        });
    });
    key
}

fn install_zoomed_dock(
    shell: &mut TestShell<'_>,
    workspace_id: &str,
    tab_id: &str,
    mut snapshot: PaneDockSnapshot,
    zoomed_pane: &str,
) -> String {
    snapshot.zoomed = Some(zoomed_pane.to_string());
    let key = install_dock(shell, workspace_id, tab_id, snapshot);
    shell.cx.update(|_, cx| {
        assert!(shell.app.read(cx).pane_docks[&key].read(cx).is_zoomed(cx));
    });
    key
}

#[gpui_kit::test]
fn dropping_a_tab_on_a_pane_merges_it_as_a_split(cx: &mut TestAppContext) {
    let mut shell = open_shell(cx);
    let workspace_id = shell.workspace_a.clone();
    let mut layout = Layout::new();
    layout.add_tab(TabLayout::new("t1", "1", "p1"));
    layout.add_tab(TabLayout::new("t2", "2", "p2"));
    set_layout(&mut shell, &workspace_id, layout);

    shell.cx.update(|window, cx| {
        shell.app.update(cx, |app, cx| {
            app.tabs.layout_drop = Some(TabLayoutDropPreview {
                source_tab_id: "t1".into(),
                target_tab_id: "t2".into(),
                target_pane_id: "p2".into(),
                placement: gpui_kit::base::Placement::Left,
                left: 0.0,
                top: 0.0,
                width: 100.0,
                height: 100.0,
            });
            let drag = TabDrag {
                tab_id: "t1".into(),
                source_index: 0,
                title: "1".into(),
            };
            app.drop_tab_into_pane(&drag, window, cx);
        });
    });

    shell.cx.update(|_, cx| {
        let space = &shell.app.read(cx).host.spaces[&workspace_id];
        assert!(space.layout.tab("t1").is_none());
        assert_eq!(space.layout.active_tab.as_deref(), Some("t2"));
        let tab = space.layout.tab("t2").unwrap();
        assert_eq!(tab.leaves(), vec!["p1", "p2"]);
        assert_eq!(tab.active_pane.as_deref(), Some("p1"));
        assert!(matches!(
            tab.root.as_ref(),
            Some(PaneNode::Split {
                direction: SplitDirection::Row,
                ..
            })
        ));
    });
}

#[gpui_kit::test]
fn collaboration_isolated_local_panes(cx: &mut TestAppContext) {
    use cob_control_protocol::{ControlErrorCode as Code, ControlResult as R};
    use std::time::Duration;
    cx.executor().allow_parking();
    let dir = tempfile::tempdir().unwrap();
    cx.update(|cx| crate::control::install_in(cx, dir.path().to_owned()));
    let path = std::fs::read_dir(dir.path())
        .unwrap()
        .next()
        .unwrap()
        .unwrap()
        .path();
    let data: serde_json::Value =
        serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap();
    let endpoint = data["endpoint"].as_str().unwrap().parse().unwrap();
    let mut shell = open_shell(cx);
    let (caller, token, peer) = shell.cx.update(|window, cx| {
        shell.app.update(cx, |app, cx| {
            app.create_terminal_tab(None, window, cx);
            let peer = app
                .current_space()
                .unwrap()
                .layout
                .active()
                .unwrap()
                .active_pane
                .clone()
                .unwrap();
            app.create_terminal_tab(None, window, cx);
            let space = app.current_space().unwrap();
            let id = space.layout.active().unwrap().active_pane.clone().unwrap();
            let token = space.panes[&id].terminal().unwrap().read(cx).test_token();
            (id, token, peer)
        })
    });
    wait_for_projection(&mut shell, |app, cx| {
        app.current_space()
            .unwrap()
            .panes
            .values()
            .filter_map(super::PaneItem::terminal)
            .all(|p| p.read(cx).is_connected())
    });
    let start = |args: &[&str]| {
        let id = caller.clone();
        let token = token.clone();
        let args: Vec<std::ffi::OsString> = std::iter::once("ctl")
            .chain(args.iter().copied())
            .map(Into::into)
            .collect();
        std::thread::spawn(move || {
            cob_control_cli::run_pane(endpoint, &id, &token, args).unwrap()
        })
    };
    let run = |cx: &gpui_kit::VisualTestContext, args: &[&str]| {
        let task = start(args);
        while !task.is_finished() {
            cx.run_until_parked();
            std::thread::sleep(Duration::from_millis(2));
        }
        task.join().unwrap()
    };
    let Some(R::Whoami(me)) = run(shell.cx, &["whoami"]).result else {
        panic!()
    };
    assert_eq!(me.pane_id, caller);
    for cmd in [
        "send",
        "capture",
        "wait",
        "kill",
        "focus",
        "split",
        "rename-pane",
    ] {
        let mut args = vec![cmd, "--pane", &peer];
        match cmd {
            "send" => args.push("denied"),
            "wait" => args.push("--exit"),
            "rename-pane" => args.extend(["--title", "denied"]),
            _ => {}
        }
        assert_eq!(
            run(shell.cx, &args).error.unwrap().code,
            Code::PermissionDenied
        );
    }
    let Some(R::Split(child)) = run(
        shell.cx,
        &[
            "split",
            "--direction",
            "row",
            "--ratio",
            "0.4",
            "--no-focus",
        ],
    )
    .result
    else {
        panic!()
    };
    shell.cx.update(|_, cx| {
        let app = shell.app.read(cx);
        let active = app.current_space().unwrap().layout.active().unwrap();
        assert_eq!(active.active_pane.as_deref(), Some(caller.as_str()));
    });
    let id = child.pane_id.as_str();
    assert!(
        run(
            shell.cx,
            &["rename-pane", "--pane", id, "--title", "worker"]
        )
        .is_ok()
    );
    let Some(R::List(list)) = run(shell.cx, &["list"]).result else {
        panic!()
    };
    let info = list
        .tabs
        .iter()
        .flat_map(|t| &t.panes)
        .find(|p| p.pane_id == id)
        .unwrap();
    assert!(info.created_by_caller && info.controllable);
    assert_eq!(info.custom_title.as_deref(), Some("worker"));
    let pending = start(&[
        "wait",
        "--pane",
        id,
        "--pattern",
        "\nG_READY",
        "--timeout-ms",
        "10000",
    ]);
    let Some(R::Send(sent)) = run(shell.cx, &["send", "--pane", id, "echo G_READY"]).result
    else {
        panic!()
    };
    assert_eq!(sent.bytes, 13);
    while !pending.is_finished() {
        assert!(run(shell.cx, &["whoami"]).is_ok());
        std::thread::sleep(Duration::from_millis(25));
    }
    let waited = pending.join().unwrap();
    assert!(matches!(waited.result, Some(R::Wait(_))), "{waited:?}");
    let Some(R::Capture(capture)) = run(shell.cx, &["capture", "--pane", id]).result else {
        panic!()
    };
    assert!(
        capture.text.lines().any(|line| line.trim() == "G_READY"),
        "{:?}",
        capture.text
    );
    assert_eq!(
        run(
            shell.cx,
            &[
                "wait",
                "--pane",
                id,
                "--pattern",
                "G_ABSENT",
                "--timeout-ms",
                "5100"
            ]
        )
        .error
        .unwrap()
        .code,
        Code::Timeout
    );
    assert_eq!(
        run(shell.cx, &["wait", "--pane", id, "--agent-idle"])
            .error
            .unwrap()
            .code,
        Code::InvalidRequest
    );
    let Some(R::NewTab(tab)) =
        run(shell.cx, &["new-tab", "--title", "work", "--no-focus"]).result
    else {
        panic!()
    };
    assert!(
        run(
            shell.cx,
            &["rename-tab", "--tab", &tab.tab_id, "--title", "build"]
        )
        .is_ok()
    );
    shell.cx.update(|_, cx| {
        let app = shell.app.read(cx);
        assert_eq!(
            app.current_space()
                .unwrap()
                .layout
                .active()
                .unwrap()
                .active_pane
                .as_ref(),
            Some(&caller)
        );
    });
    assert!(run(shell.cx, &["focus", "--pane", &tab.pane_id]).is_ok());
    let Some(R::List(list)) = run(shell.cx, &["list"]).result else {
        panic!()
    };
    assert!(
        list.tabs
            .iter()
            .any(|t| t.active && t.created_by_caller && t.title == "build")
    );
    assert!(run(shell.cx, &["focus"]).is_ok());
    assert!(run(shell.cx, &["kill", "--pane", &tab.pane_id]).is_ok());
    assert!(run(shell.cx, &["send", "--pane", id, "exit"]).is_ok());
    let exited = run(
        shell.cx,
        &["wait", "--pane", id, "--exit", "--timeout-ms", "10000"],
    );
    assert!(matches!(exited.result, Some(R::Wait(_))), "{exited:?}");
    shell.cx.update(|window, cx| {
        let app = shell.app.read(cx);
        let space = app.current_space().unwrap();
        let active = space.layout.active().unwrap();
        assert!(
            space.panes[&caller]
                .terminal()
                .unwrap()
                .read(cx)
                .focus_handle(cx)
                .is_focused(window)
        );
        assert_eq!(active.active_pane.as_ref(), Some(&caller));
    });
}

#[gpui_kit::test]
fn dragging_a_pane_to_the_tab_bar_creates_a_new_tab(cx: &mut TestAppContext) {
    let mut shell = open_shell(cx);
    let workspace_id = shell.workspace_a.clone();
    let mut layout = Layout::new();
    layout.add_tab(TabLayout::new("t1", "Tab 1", "a"));
    assert!(layout.split_pane("t1", "a", SplitDirection::Row, "s1", "b", 0.5));
    layout.add_tab(TabLayout::new("t2", "Tab 2", "c"));
    assert!(layout.activate_tab("t1"));
    set_layout(&mut shell, &workspace_id, layout);

    shell.cx.update(|window, cx| {
        shell.app.update(cx, |app, cx| {
            app.detach_pane_into_new_tab("b", Some(1), window, cx);
        });
    });

    shell.cx.update(|_, cx| {
        let space = &shell.app.read(cx).host.spaces[&workspace_id];
        let ids: Vec<&str> = space
            .layout
            .tabs
            .iter()
            .map(|tab| tab.id.as_str())
            .collect();
        assert_eq!(ids.len(), 3);
        assert_eq!(ids[0], "t1");
        assert_eq!(ids[2], "t2");
        let new_id = ids[1];
        let new_tab = space.layout.tab(new_id).unwrap();
        assert_eq!(new_tab.leaves(), vec!["b"]);
        assert_eq!(space.layout.active_tab.as_deref(), Some(new_id));
        assert_eq!(space.layout.tab("t1").unwrap().leaves(), vec!["a"]);
    });
}

#[gpui_kit::test]
fn dragging_the_only_pane_out_removes_the_source_tab_and_its_dock(cx: &mut TestAppContext) {
    let mut shell = open_shell(cx);
    let workspace_id = shell.workspace_a.clone();
    let mut layout = Layout::new();
    layout.add_tab(TabLayout::new("t1", "1", "a"));
    layout.add_tab(TabLayout::new("t2", "2", "b"));
    set_layout(&mut shell, &workspace_id, layout.clone());
    let key = install_dock(
        &mut shell,
        &workspace_id,
        "t2",
        snapshot_for(&layout, "t2", "b"),
    );

    shell.cx.update(|window, cx| {
        shell.app.update(cx, |app, cx| {
            app.detach_pane_into_new_tab("b", Some(2), window, cx);
        });
    });

    shell.cx.update(|_, cx| {
        let app = shell.app.read(cx);
        let space = &app.host.spaces[&workspace_id];
        let ids: Vec<&str> = space
            .layout
            .tabs
            .iter()
            .map(|tab| tab.id.as_str())
            .collect();
        assert_eq!(ids.len(), 2);
        assert_eq!(ids[0], "t1");
        assert_ne!(ids[1], "t1");
        assert!(space.layout.tab("t2").is_none());
        let new_tab = space.layout.tab(ids[1]).unwrap();
        assert_eq!(new_tab.title, "2");
        assert_eq!(new_tab.leaves(), vec!["b"]);
        assert_eq!(space.layout.active_tab.as_deref(), Some(ids[1]));
        assert!(!app.pane_docks.contains_key(&key));
    });
}

#[gpui_kit::test]
fn dragging_a_pane_out_of_a_split_tab_releases_the_source_dock(cx: &mut TestAppContext) {
    let mut shell = open_shell(cx);
    let workspace_id = shell.workspace_a.clone();
    let mut layout = Layout::new();
    layout.add_tab(TabLayout::new("t1", "1", "a"));
    assert!(layout.split_pane("t1", "a", SplitDirection::Row, "s1", "b", 0.5));
    set_layout(&mut shell, &workspace_id, layout.clone());
    let key = install_dock(
        &mut shell,
        &workspace_id,
        "t1",
        snapshot_for(&layout, "t1", "a"),
    );

    shell.cx.update(|window, cx| {
        shell.app.update(cx, |app, cx| {
            app.detach_pane_into_new_tab("b", Some(1), window, cx);
        });
    });

    shell.cx.update(|_, cx| {
        let app = shell.app.read(cx);
        let space = &app.host.spaces[&workspace_id];
        let source = space.layout.tab("t1").expect("source tab survives");
        assert_eq!(source.leaves(), vec!["a"]);
        let new_tab = space
            .layout
            .tabs
            .iter()
            .find(|tab| tab.id != "t1")
            .expect("pane moved into a new tab");
        assert_eq!(new_tab.leaves(), vec!["b"]);
        assert!(
            !app.pane_docks.contains_key(&key),
            "the surviving source tab must not keep a stale Dock for the moved pane"
        );
    });
}

#[gpui_kit::test]
fn replacing_a_preview_file_pane_releases_its_cached_dock(cx: &mut TestAppContext) {
    let mut shell = open_shell(cx);
    let workspace_id = shell.workspace_a.clone();
    let root = shell
        .cx
        .update(|_, cx| shell.app.read(cx).host.spaces[&workspace_id].root.clone());
    std::fs::write(root.join("one.rs"), "fn one() {}\n").expect("write one.rs");
    std::fs::write(root.join("two.rs"), "fn two() {}\n").expect("write two.rs");

    let mut layout = Layout::new();
    layout.add_tab(TabLayout::new("preview", "Preview", "old"));
    set_layout(&mut shell, &workspace_id, layout.clone());
    let key = install_dock(
        &mut shell,
        &workspace_id,
        "preview",
        snapshot_for(&layout, "preview", "old"),
    );

    shell.cx.update(|window, cx| {
        shell.app.update(cx, |app, cx| {
            {
                let space = app.host.spaces.get_mut(&workspace_id).expect("workspace a");
                let backend = space.backend.clone().expect("local backend");
                let content = backend.read_file("one.rs").fixture();
                let editor =
                    cx.new(|cx| EditorPane::new(window, cx, &content, backend.clone()));
                DeckApp::install_editor(space, "old".to_string(), editor, window, cx);
                space.preview_file_tab_id = Some("preview".to_string());
                let content = backend.read_file("two.rs").fixture();
                let editor = cx.new(|cx| EditorPane::new(window, cx, &content, backend));
                DeckApp::install_editor(space, "new".to_string(), editor, window, cx);
            }
            assert!(app.place_file_tab(
                &workspace_id,
                "two.rs".to_string(),
                "new".to_string(),
                PaneKindTag::Editor,
                cx,
            ));
            assert!(
                !app.pane_docks.contains_key(&key),
                "replacing the preview pane must drop its cached Dock"
            );
        });
    });

    shell.cx.update(|_, cx| {
        let space = &shell.app.read(cx).host.spaces[&workspace_id];
        let tab = space.layout.tab("preview").expect("preview tab");
        assert_eq!(tab.leaves(), vec!["new"]);
        assert!(!space.panes.contains_key("old"));
    });
}

#[gpui_kit::test]
fn closing_a_tab_releases_its_cached_pane_dock(cx: &mut TestAppContext) {
    let mut shell = open_shell(cx);
    let workspace_id = shell.workspace_a.clone();
    let mut layout = Layout::new();
    layout.add_tab(TabLayout::new("t1", "1", "p1"));
    layout.add_tab(TabLayout::new("t2", "2", "p2"));
    set_layout(&mut shell, &workspace_id, layout.clone());
    let key = install_dock(
        &mut shell,
        &workspace_id,
        "t1",
        snapshot_for(&layout, "t1", "p1"),
    );

    shell.cx.update(|window, cx| {
        shell.app.update(cx, |app, cx| {
            app.close_tabs_now(&["t1".to_string()], window, cx);
        });
    });

    shell.cx.update(|_, cx| {
        let app = shell.app.read(cx);
        assert!(app.host.spaces[&workspace_id].layout.tab("t1").is_none());
        assert!(!app.pane_docks.contains_key(&key));
    });
}

#[gpui_kit::test]
fn closing_the_last_pane_releases_its_cached_pane_dock(cx: &mut TestAppContext) {
    let mut shell = open_shell(cx);
    let workspace_id = shell.workspace_a.clone();
    let mut layout = Layout::new();
    layout.add_tab(TabLayout::new("t1", "1", "p1"));
    set_layout(&mut shell, &workspace_id, layout.clone());
    let key = install_dock(
        &mut shell,
        &workspace_id,
        "t1",
        snapshot_for(&layout, "t1", "p1"),
    );

    shell.cx.update(|window, cx| {
        shell.app.update(cx, |app, cx| {
            app.close_pane_now("p1", window, cx);
        });
    });

    shell.cx.update(|_, cx| {
        let app = shell.app.read(cx);
        assert!(app.host.spaces[&workspace_id].layout.tab("t1").is_none());
        assert!(!app.pane_docks.contains_key(&key));
    });
}

#[gpui_kit::test]
fn deleting_a_workspace_releases_its_cached_pane_docks(cx: &mut TestAppContext) {
    let mut shell = open_shell(cx);
    let workspace_id = shell.workspace_b.clone();
    let mut layout = Layout::new();
    layout.add_tab(TabLayout::new("t1", "1", "p1"));
    let key = install_dock(
        &mut shell,
        &workspace_id,
        "t1",
        snapshot_for(&layout, "t1", "p1"),
    );

    shell.cx.update(|window, cx| {
        shell.app.update(cx, |app, cx| {
            app.remove_workspace_now(&workspace_id, window, cx);
        });
    });

    shell.cx.update(|_, cx| {
        let app = shell.app.read(cx);
        assert!(app.host.workspaces.get(&workspace_id).is_none());
        assert!(!app.host.spaces.contains_key(&workspace_id));
        assert!(!app.pane_docks.contains_key(&key));
    });
}

#[gpui_kit::test]
fn control_routes_live_layout_and_revokes_restarted_pane(cx: &mut TestAppContext) {
    // Real TCP and PTY events wake GPUI from the Tokio worker threads.
    cx.executor().allow_parking();
    use cob_control_protocol::{
        ControlCommand, ControlErrorCode, ControlResult, Envelope, Request,
    };
    let dir = tempfile::tempdir().unwrap();
    cx.update(|cx| crate::control::install_in(cx, dir.path().to_owned()));
    let path = std::fs::read_dir(dir.path())
        .unwrap()
        .next()
        .unwrap()
        .unwrap()
        .path();
    let discovery: serde_json::Value =
        serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap();
    let endpoint = discovery["endpoint"].as_str().unwrap();
    assert!(endpoint.starts_with("127.0.0.1:"));
    let mut shell = open_shell(cx);
    let ws = shell.workspace_b.clone();
    let mut layout = Layout::new();
    layout.add_tab(TabLayout::new("control-tab", "test", "control-pane"));
    set_layout(&mut shell, &ws, layout);
    let pane = shell.cx.update(|window, cx| {
        shell.app.update(cx, |app, cx| {
            let space = app.host.spaces.get_mut(&ws).unwrap();
            DeckApp::install_local_terminal(
                space,
                "control-pane".into(),
                space.root.clone(),
                window,
                cx,
            )
        })
    });
    wait_for_projection(&mut shell, |_, cx| pane.read(cx).is_connected());
    let token = shell.cx.update(|_, cx| pane.read(cx).test_token());
    let exchange = |shell: &mut TestShell<'_>, token: &str, scope: Option<&str>, command| {
        let frame = serde_json::json!({"caller":"control-pane","token":token,"workspace_id":scope,
            "request":Envelope::Request(Request::new(42,command))});
        let mut socket = std::net::TcpStream::connect(endpoint).unwrap();
        socket
            .set_read_timeout(Some(std::time::Duration::from_secs(6)))
            .unwrap();
        cob_control_protocol::write_line(&mut socket, &frame).unwrap();
        let reader = std::thread::spawn(move || {
            cob_control_protocol::read_message::<_, Envelope>(&mut std::io::BufReader::new(
                socket,
            ))
            .unwrap()
            .unwrap()
        });
        while !reader.is_finished() {
            shell.cx.run_until_parked();
            std::thread::sleep(std::time::Duration::from_millis(2));
        }
        let Envelope::Response(response) = reader.join().unwrap() else {
            panic!()
        };
        assert_eq!(response.id, 42);
        response
    };
    let me = exchange(&mut shell, &token, None, ControlCommand::Whoami);
    let Some(ControlResult::Whoami(me)) = me.result else {
        panic!("{:?}", me.error)
    };
    assert_eq!(me.workspace_id, ws);
    assert_eq!(me.tab_id, "control-tab");
    let other = shell.workspace_a.clone();
    let refused = exchange(&mut shell, &token, Some(&other), ControlCommand::List);
    assert_eq!(
        refused.error.unwrap().code,
        ControlErrorCode::PermissionDenied
    );
    let mut moved = Layout::new();
    moved.add_tab(TabLayout::new("moved", "new", "control-pane"));
    set_layout(&mut shell, &ws, moved);
    let list = exchange(&mut shell, &token, None, ControlCommand::List);
    let Some(ControlResult::List(list)) = list.result else {
        panic!()
    };
    assert_eq!(list.tabs.len(), 1);
    assert_eq!(list.tabs[0].tab_id, "moved");
    assert!(list.tabs[0].panes[0].is_self);
    shell
        .cx
        .update(|window, cx| pane.update(cx, |pane, cx| pane.restart_from_ui(window, cx)));
    let stale = exchange(&mut shell, &token, None, ControlCommand::Whoami);
    assert_eq!(
        stale.error.unwrap().code,
        ControlErrorCode::PermissionDenied
    );
    let admin = discovery["admin_token"].as_str().unwrap();
    shell.cx.update(|_, cx| {
        shell.app.update(cx, |app, _| {
            app.host.spaces.get_mut(&ws).unwrap().remote_root = Some("/remote".into());
        })
    });
    let remote = exchange(&mut shell, admin, None, ControlCommand::List);
    assert_eq!(remote.error.unwrap().code, ControlErrorCode::Unsupported);
}

#[gpui_kit::test]
fn deleting_a_workspace_kills_its_terminals(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let mut shell = open_shell(cx);
    let workspace_id = shell.workspace_b.clone();
    let mut layout = Layout::new();
    layout.add_tab(TabLayout::new("t1", "1", "p1"));
    set_layout(&mut shell, &workspace_id, layout.clone());
    let key = install_dock(
        &mut shell,
        &workspace_id,
        "t1",
        snapshot_for(&layout, "t1", "p1"),
    );
    let terminal = shell.cx.update(|window, cx| {
        shell.app.update(cx, |app, cx| {
            let root = app.host.spaces[&workspace_id].root.clone();
            let space = app.host.spaces.get_mut(&workspace_id).expect("workspace b");
            super::DeckApp::install_local_terminal(space, "p1".to_string(), root, window, cx)
        })
    });
    wait_for_projection(&mut shell, |_, cx| terminal.read(cx).is_connected());
    shell.cx.update(|_, cx| {
        assert!(
            terminal.read(cx).is_connected(),
            "local pane starts with a live session"
        );
    });

    shell.cx.update(|window, cx| {
        shell.app.update(cx, |app, cx| {
            app.remove_workspace_now(&workspace_id, window, cx);
        });
    });

    shell.cx.update(|_, cx| {
        let app = shell.app.read(cx);
        assert!(app.host.workspaces.get(&workspace_id).is_none());
        assert!(!app.host.spaces.contains_key(&workspace_id));
        assert!(!app.pane_docks.contains_key(&key));
        // The test keeps its own Entity handle: dropping the Space alone
        // leaves the pane's session alive, so this only clears after the
        // workspace deletion explicitly killed the terminal.
        assert!(
            !terminal.read(cx).is_connected(),
            "deleting a workspace must kill its terminals"
        );
    });
}

fn stress_count(name: &str, default: usize) -> usize {
    std::env::var(name)
        .ok()
        .and_then(|value| value.parse().ok())
        .filter(|value| *value > 0)
        .unwrap_or(default)
}

fn pane_tree_depth(node: Option<&PaneNode>) -> usize {
    match node {
        None => 0,
        Some(PaneNode::Leaf { .. }) => 1,
        Some(PaneNode::Split { first, second, .. }) => {
            1 + pane_tree_depth(Some(first)).max(pane_tree_depth(Some(second)))
        }
    }
}

#[gpui_kit::test]
#[ignore = "opt-in stress test: spawns local shells; set COBDECK_STRESS_LOCAL_PANES to scale"]
fn local_pane_creation_stress(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let mut shell = open_shell(cx);
    let workspace_id = shell.workspace_a.clone();
    let count = stress_count("COBDECK_STRESS_LOCAL_PANES", 16);
    let created = std::time::Instant::now();
    shell.cx.update(|window, cx| {
        shell.app.update(cx, |app, cx| {
            app.create_terminal_tab(Some("stress".into()), window, cx);
            for _ in 1..count {
                app.split_active(SplitDirection::Row, false, window, cx);
            }
        });
    });
    wait_for_projection(&mut shell, |app, cx| {
        app.host.spaces[&workspace_id]
            .panes
            .values()
            .filter_map(super::PaneItem::terminal)
            .filter(|p| p.read(cx).is_connected())
            .count()
            == count
    });
    let creation = created.elapsed();
    let render_started = std::time::Instant::now();
    shell.cx.run_until_parked();
    let render = render_started.elapsed();
    shell.cx.update(|_, cx| {
        let app = shell.app.read(cx);
        let space = &app.host.spaces[&workspace_id];
        assert_eq!(space.panes.len(), count);
        let connected = space
            .panes
            .values()
            .filter_map(super::PaneItem::terminal)
            .filter(|pane| pane.read(cx).is_connected())
            .count();
        assert_eq!(connected, count, "every local shell must reach ready state");
        let depth =
            pane_tree_depth(space.layout.tabs.first().and_then(|tab| tab.root.as_ref()));
        assert_eq!(depth, count, "active-pane splits form a linear chain");
        println!(
            "local pane stress: {count} panes in {creation:?} ({:.1} ms/pane), \
                 skewed tree depth {depth}, one render pass {render:?}",
            creation.as_secs_f64() * 1000.0 / count as f64
        );
    });
    let tab_ids: Vec<String> = shell.cx.update(|_, cx| {
        shell.app.read(cx).host.spaces[&workspace_id]
            .layout
            .tabs
            .iter()
            .map(|tab| tab.id.clone())
            .collect()
    });
    shell.cx.update(|window, cx| {
        shell.app.update(cx, |app, cx| {
            app.close_tabs_now(&tab_ids, window, cx);
        });
    });
    shell.cx.run_until_parked();
    shell.cx.update(|_, cx| {
        let app = shell.app.read(cx);
        let space = &app.host.spaces[&workspace_id];
        assert!(space.panes.is_empty(), "closed panes must leave the space");
        assert!(
            app.pane_docks.is_empty(),
            "closed tabs must release their cached Dock and pane entities"
        );
    });
}

fn ctrl_key(key: &str) -> gpui_kit::Keystroke {
    gpui_kit::Keystroke {
        modifiers: gpui_kit::Modifiers {
            control: true,
            ..Default::default()
        },
        key: key.to_string(),
        key_char: None,
    }
}

#[gpui_kit::test]
fn pane_zoom_shortcut_reconciles_the_dock(cx: &mut TestAppContext) {
    let mut shell = open_shell(cx);
    let workspace_id = shell.workspace_a.clone();
    set_layout(&mut shell, &workspace_id, three_pane_layout());

    // Exercise the same profile-selected binding the shell uses, including
    // a user override of the default chord.
    shell.cx.update(|_, cx| {
        let mut prefs = cx.global::<Prefs>().clone();
        prefs
            .shortcuts
            .insert("toggle_pane_zoom".to_string(), "Ctrl+M".to_string());
        cx.set_global(prefs);
    });

    let key = pane_dock_key("local", &workspace_id, "tab1");
    shell.cx.update(|window, cx| {
        shell.app.update(cx, |app, cx| {
            let _ = app.pane_dock_area(window, cx);
        });
    });
    shell.cx.update(|_, cx| {
        assert!(!shell.app.read(cx).pane_docks[&key].read(cx).is_zoomed(cx));
    });

    shell.cx.update(|window, cx| {
        shell.app.update(cx, |app, cx| {
            assert!(app.intercept_shortcut(&ctrl_key("m"), window, cx));
            let _ = app.pane_dock_area(window, cx);
            assert!(app.pane_docks[&key].read(cx).is_zoomed(cx));
            assert_eq!(
                app.host.spaces[&workspace_id]
                    .layout
                    .tab("tab1")
                    .unwrap()
                    .zoomed_pane(),
                Some("a")
            );
        });
    });

    shell.cx.update(|window, cx| {
        shell.app.update(cx, |app, cx| {
            assert!(app.intercept_shortcut(&ctrl_key("m"), window, cx));
            let _ = app.pane_dock_area(window, cx);
            assert!(!app.pane_docks[&key].read(cx).is_zoomed(cx));
            assert!(
                app.host.spaces[&workspace_id]
                    .layout
                    .tab("tab1")
                    .unwrap()
                    .zoomed_pane()
                    .is_none()
            );
        });
    });
}

#[gpui_kit::test]
fn session_jump_to_another_tab_clears_that_tabs_zoom(cx: &mut TestAppContext) {
    let mut shell = open_shell(cx);
    let workspace_id = shell.workspace_a.clone();
    let mut layout = three_pane_layout();
    layout.add_tab(TabLayout::new("tab2", "Tab 2", "d"));
    assert_eq!(layout.active_tab.as_deref(), Some("tab2"));
    set_layout(&mut shell, &workspace_id, layout.clone());

    let key = install_zoomed_dock(
        &mut shell,
        &workspace_id,
        "tab1",
        snapshot_for(&layout, "tab1", "a"),
        "c",
    );

    shell.cx.update(|window, cx| {
        shell.app.update(cx, |app, cx| {
            app.activate_session_pane(&workspace_id, "tab1", "a", window, cx);
        });
    });

    shell.cx.update(|_, cx| {
        shell.app.update(cx, |app, cx| {
            assert!(
                !app.pane_docks[&key].read(cx).is_zoomed(cx),
                "clicking a session in another tab must clear that tab's cached Dock zoom"
            );
            let layout = &app.host.spaces[&workspace_id].layout;
            assert_eq!(layout.active_tab.as_deref(), Some("tab1"));
            assert_eq!(
                layout.tab("tab1").unwrap().active_pane.as_deref(),
                Some("a")
            );
        });
    });
}

#[gpui_kit::test]
fn session_jump_to_another_workspace_clears_that_tabs_zoom(cx: &mut TestAppContext) {
    let mut shell = open_shell(cx);
    let workspace_a = shell.workspace_a.clone();
    let workspace_b = shell.workspace_b.clone();
    let layout_a = three_pane_layout();
    set_layout(&mut shell, &workspace_a, layout_a.clone());

    let mut layout_b = Layout::new();
    layout_b.add_tab(TabLayout::new("tab-b", "Tab B", "x"));
    set_layout(&mut shell, &workspace_b, layout_b);
    shell.cx.update(|_, cx| {
        shell.app.update(cx, |app, _| {
            app.host.active_ws = workspace_b.clone();
            assert!(app.host.workspaces.activate(&workspace_b));
        });
    });

    let key = install_zoomed_dock(
        &mut shell,
        &workspace_a,
        "tab1",
        snapshot_for(&layout_a, "tab1", "a"),
        "c",
    );

    shell.cx.update(|window, cx| {
        shell.app.update(cx, |app, cx| {
            app.activate_session_pane(&workspace_a, "tab1", "a", window, cx);
        });
    });

    shell.cx.update(|_, cx| {
        shell.app.update(cx, |app, cx| {
            assert_eq!(app.host.active_ws, workspace_a);
            assert!(
                !app.pane_docks[&key].read(cx).is_zoomed(cx),
                "clicking a session in another workspace must clear that tab's cached Dock zoom"
            );
            let layout = &app.host.spaces[&workspace_a].layout;
            assert_eq!(layout.active_tab.as_deref(), Some("tab1"));
            assert_eq!(
                layout.tab("tab1").unwrap().active_pane.as_deref(),
                Some("a")
            );
        });
    });
}

#[gpui_kit::test]
fn settings_connection_card_refresh(cx: &mut TestAppContext) {
    let mut shell = open_shell(cx);
    shell.cx.update(|window, cx| {
        shell.app.update(cx, |app, cx| {
            app.settings.agents_scanning = true;
            app.open_settings(window, cx);
            app.settings.connection_rows.extend([
                ("SSH".into(), "test@example".into()),
                ("Server RPC".into(), "ok".into()),
                ("Server".into(), "linux / x86_64".into()),
            ]);
        });
    });
    draw_settings(&mut shell);
    shell.cx.simulate_keystrokes("ctrl-4");
    draw_settings(&mut shell);
    let bounds = shell.cx.debug_bounds("connection-status-card").unwrap();
    assert!(bounds.size.height > gpui_kit::px(0.));
    shell.cx.update(|_, cx| {
        shell.app.update(cx, |app, cx| {
            app.refresh_connection_status(cx);
            assert!(!app.settings.connection_rows.iter().any(|(k, _)| k == "Server RPC"));
        });
    });
    draw_settings(&mut shell);
}

#[gpui_kit::test]
fn title_controls_adapt_to_the_window_and_open_the_git_dock(cx: &mut TestAppContext) {
    use gpui_kit::base::test_support::find;
    use gpui_kit::{px, size};

    cx.executor().allow_parking();
    let mut shell = open_shell(cx);
    shell.cx.simulate_resize(size(px(980.), px(620.)));
    shell.cx.update(|window, cx| {
        shell.app.update(cx, |app, cx| {
            app.init_tool_dock(window, cx);
            let git = &mut app.current_space_mut().unwrap().git;
            git.repo = true;
            git.branch =
                "feature/a-very-long-branch-name-that-cannot-fit-in-the-caption".into();
            cx.notify();
        });
    });
    draw_settings(&mut shell);
    shell.cx.update(|window, _| {
        assert!(find(window, &[], &"v1-branch".into()).is_none());
        assert!(find(window, &[], &"v1-palette".into()).is_some());
        assert!(find(window, &[], &"v1-empty-new-tab".into()).is_some());
    });

    shell.cx.simulate_resize(size(px(1380.), px(800.)));
    draw_settings(&mut shell);
    let branch = shell.cx.update(|window, _| {
        let button = find(window, &[], &"v1-branch".into()).unwrap().bounds();
        let settings = find(window, &[], &"v1-settings".into()).unwrap().bounds();
        assert!(button.right() < settings.left());
        button.center()
    });
    shell.cx.simulate_click(branch, Default::default());
    shell.cx.update(|_, cx| {
        let app = shell.app.read(cx);
        assert!(app.tool_visible);
        assert_eq!(app.tool_tab, super::ToolKind::Git);
    });
}

#[gpui_kit::test]
fn overflowing_tabs_reveal_a_new_selection_but_keep_manual_scroll(cx: &mut TestAppContext) {
    use gpui_kit::{point, px, size};

    let mut shell = open_shell(cx);
    shell.cx.simulate_resize(size(px(980.), px(620.)));
    let workspace = shell.workspace_a.clone();
    let other = shell.workspace_b.clone();
    let mut layout = Layout::new();
    for index in 0..8 {
        assert!(layout.add_tab(TabLayout::new(
            format!("tab-{index}"),
            format!("A long filename that should be shortened {index}.rs"),
            format!("pane-{index}"),
        )));
    }
    set_layout(&mut shell, &other, layout.clone());
    set_layout(&mut shell, &workspace, layout);
    draw_settings(&mut shell);
    let scroll = shell
        .cx
        .update(|_, cx| shell.app.read(cx).tabs.scroll.clone());
    let assert_selected_visible = || {
        let selected = scroll.bounds_for_item(7).unwrap();
        assert!(scroll.offset().x < px(0.));
        assert!(selected.right() + scroll.offset().x <= scroll.bounds().right() + px(1.));
    };
    assert_selected_visible();
    scroll.set_offset(point(px(0.), px(0.)));
    draw_settings(&mut shell);
    assert_eq!(scroll.offset().x, px(0.));

    // Restored workspaces can have identical tab ids and selection indices.
    shell.cx.update(|window, cx| {
        shell.app.update(cx, |app, cx| {
            app.activate_workspace(&other, window, cx);
        });
    });
    draw_settings(&mut shell);
    assert_selected_visible();

    // A second preview file takes over the same slot, even in the same workspace.
    shell.cx.update(|_, cx| {
        shell.app.update(cx, |app, _| {
            app.current_space_mut().unwrap().preview_file_tab_id = Some("tab-7".into());
        });
    });
    draw_settings(&mut shell);
    scroll.set_offset(point(px(0.), px(0.)));
    shell.cx.update(|_, cx| {
        shell.app.update(cx, |app, _| {
            app.current_space_mut().unwrap().layout.tabs[7] =
                TabLayout::new("tab-7", "next.rs", "pane-next");
        });
    });
    draw_settings(&mut shell);
    assert_selected_visible();
}

#[gpui_kit::test]
fn empty_sessions_only_offers_to_reveal_hidden_terminals(cx: &mut TestAppContext) {
    use gpui_kit::base::test_support::find;
    use gpui_kit::{px, size};

    cx.executor().allow_parking();
    let mut shell = open_shell(cx);
    shell.cx.simulate_resize(size(px(1280.), px(800.)));
    draw_settings(&mut shell);
    shell.cx.update(|window, cx| {
        assert!(find(window, &[], &"v1-show-terminals".into()).is_none());
        shell.app.update(cx, |app, cx| {
            app.create_terminal_tab(None, window, cx);
            let list = app.session_sidebar_rows_for_mode(super::SessionSortMode::Default, cx);
            assert!(list.rows.is_empty() && list.hidden_here);
        });
    });
    draw_settings(&mut shell);
    let reveal = shell.cx.update(|window, _| {
        find(window, &[], &"v1-show-terminals".into())
            .expect("hidden terminal action")
            .bounds()
            .center()
    });
    shell.cx.simulate_click(reveal, Default::default());
    draw_settings(&mut shell);
    shell.cx.update(|window, cx| {
        assert!(find(window, &[], &"v1-show-terminals".into()).is_none());
        shell.app.update(cx, |app, cx| {
            let list = app.session_sidebar_rows_for_mode(super::SessionSortMode::Default, cx);
            assert!(!list.hidden_here);
            assert_eq!(list.rows.len(), 1);
            assert!(
                app.host.workspaces
                    .get(&shell.workspace_a)
                    .unwrap()
                    .show_terminals
            );
            assert!(
                !app.host.workspaces
                    .get(&shell.workspace_b)
                    .unwrap()
                    .show_terminals
            );
        });
    });
}

#[gpui_kit::test]
fn settings_dialog_keyboard_and_mouse_navigation(cx: &mut TestAppContext) {
    let mut shell = open_shell(cx);
    shell.cx.update(|_, cx| {
        shell.app.update(cx, |app, _| {
            // Keep the agent PATH scan out of the GPUI test scheduler.
            app.settings.agents_scanning = true;
        });
    });
    shell.cx.update(|window, cx| {
        shell
            .app
            .update(cx, |app, cx| app.open_settings(window, cx));
    });
    draw_settings(&mut shell);
    shell.cx.simulate_input("no-such-setting");
    shell.cx.update(|window, cx| {
        window.draw(cx).clear(cx);
    });
    assert!(
        shell.cx.debug_bounds("settings-no-results").is_some(),
        "opening settings focuses its search box"
    );

    shell.cx.simulate_keystrokes("ctrl-2");
    shell.cx.update(|_, cx| {
        let app = shell.app.read(cx);
        assert_eq!(app.settings.page, 1);
        assert!(app.settings.open);
    });
    draw_settings(&mut shell);
    shell.cx.simulate_input("no-such-setting");
    shell.cx.update(|window, cx| {
        window.draw(cx).clear(cx);
    });
    assert!(
        shell.cx.debug_bounds("settings-no-results").is_some(),
        "a page shortcut remounts settings with the search focused"
    );

    // Return to the search box on page 0 with an empty query.
    shell.cx.simulate_keystrokes("ctrl-1");
    draw_settings(&mut shell);
    shell.cx.update(|window, cx| {
        let app = shell.app.read(cx);
        assert_eq!(app.settings.page, 0);
        assert_eq!(app.settings.nav, None);
        assert!(
            app.settings_search_focus_handle()
                .expect("search handle")
                .is_focused(window)
        );
    });

    // Opening Tab enters the sidebar at the first page; Tab and arrows
    // traverse the page list and switch the page shown on the right.
    shell.cx.simulate_keystrokes("tab");
    draw_settings(&mut shell);
    shell.cx.update(|window, cx| {
        let app = shell.app.read(cx);
        assert_eq!(app.settings.nav, Some(0));
        assert_eq!(app.settings.page, 0);
        assert!(app.settings.focus.is_focused(window));
    });
    shell.cx.simulate_keystrokes("tab");
    draw_settings(&mut shell);
    shell.cx.update(|_, cx| {
        let app = shell.app.read(cx);
        assert_eq!(app.settings.nav, Some(1));
        assert_eq!(app.settings.page, 1);
    });
    shell.cx.simulate_keystrokes("shift-tab");
    draw_settings(&mut shell);
    shell.cx.update(|_, cx| {
        let app = shell.app.read(cx);
        assert_eq!(app.settings.nav, Some(0));
        assert_eq!(app.settings.page, 0);
    });
    shell.cx.simulate_keystrokes("shift-tab");
    draw_settings(&mut shell);
    shell.cx.update(|window, cx| {
        let app = shell.app.read(cx);
        assert_eq!(app.settings.nav, None);
        assert!(
            app.settings_search_focus_handle()
                .expect("search handle")
                .is_focused(window)
        );
    });

    // An empty search box also goes to the sidebar with Left.
    shell.cx.simulate_keystrokes("left");
    draw_settings(&mut shell);
    shell.cx.update(|window, cx| {
        let app = shell.app.read(cx);
        assert_eq!(app.settings.nav, Some(0));
        assert_eq!(app.settings.page, 0);
        assert!(app.settings.focus.is_focused(window));
    });

    // Up/Down select pages in the sidebar; Right enters page content.
    shell.cx.simulate_keystrokes("down");
    draw_settings(&mut shell);
    shell.cx.update(|_, cx| {
        let app = shell.app.read(cx);
        assert_eq!(app.settings.nav, Some(1));
        assert_eq!(app.settings.page, 1);
    });
    shell.cx.simulate_keystrokes("up");
    draw_settings(&mut shell);
    shell.cx.update(|_, cx| {
        let app = shell.app.read(cx);
        assert_eq!(app.settings.nav, Some(0));
        assert_eq!(app.settings.page, 0);
    });
    shell.cx.simulate_keystrokes("down");
    draw_settings(&mut shell);
    shell.cx.simulate_keystrokes("right");
    draw_settings(&mut shell);
    let page_one_first = shell.cx.update(|window, cx| {
        let app = shell.app.read(cx);
        assert_eq!(app.settings.nav, None);
        assert_eq!(app.settings.page, 1);
        assert!(app.settings_content_focused(window, cx));
        window.focused(cx).expect("first page control")
    });

    // Tab and Up/Down both move through the page controls in order.
    shell.cx.simulate_keystrokes("tab");
    draw_settings(&mut shell);
    let tabbed_control = shell.cx.update(|window, cx| {
        let app = shell.app.read(cx);
        assert!(app.settings_content_focused(window, cx));
        let focused = window.focused(cx).expect("second page control");
        assert_ne!(focused, page_one_first);
        focused
    });
    shell.cx.simulate_keystrokes("shift-tab");
    draw_settings(&mut shell);
    shell.cx.update(|window, cx| {
        assert_eq!(window.focused(cx), Some(page_one_first.clone()));
    });
    shell.cx.simulate_keystrokes("down");
    draw_settings(&mut shell);
    shell.cx.update(|window, cx| {
        assert_eq!(window.focused(cx), Some(tabbed_control.clone()));
    });
    shell.cx.simulate_keystrokes("up");
    draw_settings(&mut shell);
    shell.cx.update(|window, cx| {
        assert_eq!(window.focused(cx), Some(page_one_first.clone()));
    });
    shell.cx.simulate_keystrokes("up");
    draw_settings(&mut shell);
    shell.cx.update(|window, cx| {
        assert_eq!(window.focused(cx), Some(page_one_first.clone()));
    });

    // Left returns to the sidebar; Enter opens the selected page again.
    shell.cx.simulate_keystrokes("left");
    draw_settings(&mut shell);
    shell.cx.update(|window, cx| {
        let app = shell.app.read(cx);
        assert_eq!(app.settings.nav, Some(1));
        assert!(app.settings.focus.is_focused(window));
    });
    shell.cx.simulate_keystrokes("enter");
    draw_settings(&mut shell);
    shell.cx.update(|window, cx| {
        let app = shell.app.read(cx);
        assert_eq!(app.settings.nav, None);
        assert!(app.settings_content_focused(window, cx));
    });

    // Tab past the last page enters that page's content.
    shell.cx.simulate_keystrokes("ctrl-1");
    draw_settings(&mut shell);
    shell.cx.simulate_keystrokes("tab");
    draw_settings(&mut shell);
    shell.cx.simulate_keystrokes("end");
    draw_settings(&mut shell);
    shell.cx.update(|_, cx| {
        assert_eq!(
            shell.app.read(cx).settings.nav,
            Some(crate::app::settings::SETTINGS_PAGE_COUNT - 1)
        );
    });
    shell.cx.simulate_keystrokes("tab");
    draw_settings(&mut shell);
    shell.cx.update(|window, cx| {
        let app = shell.app.read(cx);
        assert_eq!(app.settings.nav, None);
        assert!(app.settings_content_focused(window, cx));
    });

    // Mouse selection still switches pages and leaves keyboard nav.
    shell.cx.simulate_keystrokes("ctrl-1");
    draw_settings(&mut shell);
    shell.cx.simulate_keystrokes("left");
    draw_settings(&mut shell);
    shell.cx.update(|_, cx| {
        assert_eq!(shell.app.read(cx).settings.nav, Some(0));
    });
    let card = shell
        .cx
        .debug_bounds("v1-settings-card")
        .expect("settings card bounds");
    let pos = gpui_kit::point(
        card.origin.x + gpui_kit::px(80.0),
        card.origin.y + gpui_kit::px(110.0),
    );
    shell.cx.simulate_click(pos, Default::default());
    draw_settings(&mut shell);
    assert!(
        shell
            .cx
            .debug_bounds("settings-terminal-title-buttons")
            .is_some(),
        "clicking the terminal page row shows the terminal page"
    );
    shell.cx.update(|_, cx| {
        let app = shell.app.read(cx);
        assert_eq!(app.settings.nav, None);
        assert!(app.settings.open);
    });

    // A filtered search sends Tab to the matching content, not the list.
    shell.cx.simulate_keystrokes("ctrl-1");
    draw_settings(&mut shell);
    shell.cx.simulate_input("SSH");
    draw_settings(&mut shell);
    shell.cx.simulate_keystrokes("tab");
    draw_settings(&mut shell);
    shell.cx.update(|window, cx| {
        let app = shell.app.read(cx);
        assert_eq!(
            app.settings.nav, None,
            "a filtered search tab goes to the matching content, not the page list"
        );
        assert!(app.settings_content_focused(window, cx));
    });

    // Enter reaches the selected control: the first Appearance control is
    // a dropdown, so Enter opens its popup instead of moving selection.
    shell.cx.simulate_keystrokes("ctrl-1");
    draw_settings(&mut shell);
    shell.cx.simulate_keystrokes("tab");
    draw_settings(&mut shell);
    shell.cx.simulate_keystrokes("right");
    draw_settings(&mut shell);
    shell.cx.update(|window, cx| {
        assert!(shell.app.read(cx).settings_content_focused(window, cx));
    });
    shell.cx.simulate_keystrokes("enter");
    draw_settings(&mut shell);
    shell.cx.update(|window, cx| {
        let app = shell.app.read(cx);
        assert!(app.settings.open);
        assert!(
            !app.settings_content_focused(window, cx),
            "Enter on the dropdown moves focus to its popup menu"
        );
        use gpui_kit::base::test_support::find;
        let selected = cx.global::<Prefs>().theme_package();
        for (index, theme) in crate::theme::catalog().iter().enumerate() {
            let item =
                find(window, &[], &("theme-choice", index).into()).expect("theme choice");
            assert_eq!(item.label(), Some(theme.label(crate::i18n::is_english())));
            assert_eq!(item.selected(), Some(theme.id == selected.id));
        }
    });
    assert!(shell.cx.debug_bounds("theme-grid").is_some());
    // Arrow keys belong to the theme picker, not the page list.
    let original = shell
        .cx
        .update(|_, cx| cx.global::<Prefs>().theme_package());
    assert!(shell.cx.debug_bounds("theme-preview-current").is_some());
    shell.cx.simulate_keystrokes("down");
    draw_settings(&mut shell);
    assert!(shell.cx.debug_bounds("theme-preview-candidate").is_some());
    shell.cx.update(|window, cx| {
        let app = shell.app.read(cx);
        assert_eq!(app.settings.nav, None);
        assert!(!app.settings_content_focused(window, cx));
        assert_eq!(cx.global::<Prefs>().theme_package().id, original.id);
    });
    shell.cx.simulate_keystrokes("escape");
    draw_settings(&mut shell);
    assert!(shell.cx.debug_bounds("theme-grid").is_none());
    shell.cx.update(|window, cx| {
        let app = shell.app.read(cx);
        assert!(app.settings.open);
        assert!(app.settings_content_focused(window, cx));
        assert_eq!(cx.global::<Prefs>().theme_package().id, original.id);
    });

    // A dismissed preview is not restored when the picker reopens.
    shell.cx.simulate_keystrokes("enter");
    draw_settings(&mut shell);
    assert!(shell.cx.debug_bounds("theme-preview-current").is_some());
    let other_column = if original.is_dark() { "right" } else { "left" };
    shell.cx.simulate_keystrokes(other_column);
    draw_settings(&mut shell);
    assert!(shell.cx.debug_bounds("theme-preview-candidate").is_some());
    shell.cx.simulate_keystrokes("escape");
    draw_settings(&mut shell);
    assert!(shell.cx.debug_bounds("theme-grid").is_none());
}

fn press_settings_key(shell: &mut TestShell<'_>, key: &str) {
    let os = shell.cx.update(|_, cx| cx.platform_info().os);
    let keystroke = gpui_kit::Keystroke::parse_with_os(key, os).unwrap();
    shell.cx.simulate_event(gpui_kit::KeyDownEvent {
        keystroke: keystroke.clone(),
        is_held: false,
        prefer_character_input: false,
    });
    shell.cx.simulate_event(gpui_kit::KeyUpEvent { keystroke });
    draw_settings(shell);
}

#[gpui_kit::test]
fn settings_enter_toggles_focused_switch(cx: &mut TestAppContext) {
    let mut shell = open_shell(cx);
    shell.cx.update(|_, cx| {
        shell.app.update(cx, |app, _| {
            app.settings.agents_scanning = true;
        });
    });
    shell.cx.update(|window, cx| {
        shell
            .app
            .update(cx, |app, cx| app.open_settings(window, cx));
    });
    draw_settings(&mut shell);
    // The editor page starts with auto-save, cursor navigation, then preview tabs.
    shell.cx.simulate_keystrokes("ctrl-3");
    draw_settings(&mut shell);
    shell.cx.simulate_keystrokes("left");
    draw_settings(&mut shell);
    shell.cx.simulate_keystrokes("right");
    draw_settings(&mut shell);
    shell.cx.simulate_keystrokes("down");
    draw_settings(&mut shell);
    shell.cx.simulate_keystrokes("down");
    draw_settings(&mut shell);
    let focused = shell.cx.update(|window, cx| {
        let app = shell.app.read(cx);
        assert_eq!(app.settings.page, 2);
        assert!(app.settings_content_focused(window, cx));
        window.focused(cx).expect("switch control")
    });
    let before = shell.cx.update(|_, cx| cx.global::<Prefs>().preview_tabs);
    press_settings_key(&mut shell, "enter");
    shell.cx.update(|window, cx| {
        let app = shell.app.read(cx);
        assert_eq!(
            window.focused(cx),
            Some(focused.clone()),
            "Enter keeps focus on the switch"
        );
        assert_eq!(
            cx.global::<Prefs>().preview_tabs,
            !before,
            "Enter toggles the focused switch like a click"
        );
        assert!(app.settings.open);
    });
    // Toggle back so the shared prefs file keeps its original value.
    press_settings_key(&mut shell, "enter");
    shell.cx.update(|_, cx| {
        assert_eq!(cx.global::<Prefs>().preview_tabs, before);
    });
}

#[gpui_kit::test]
fn clicking_the_zoomed_session_keeps_its_zoom(cx: &mut TestAppContext) {
    let mut shell = open_shell(cx);
    let workspace_a = shell.workspace_a.clone();
    let workspace_b = shell.workspace_b.clone();
    let mut layout_a = three_pane_layout();
    assert!(layout_a.toggle_zoom("tab1", "c"));
    layout_a.add_tab(TabLayout::new("tab2", "Tab 2", "d"));
    assert_eq!(layout_a.active_tab.as_deref(), Some("tab2"));
    set_layout(&mut shell, &workspace_a, layout_a.clone());

    let mut layout_b = Layout::new();
    layout_b.add_tab(TabLayout::new("tab-b", "Tab B", "x"));
    set_layout(&mut shell, &workspace_b, layout_b);

    let key = install_zoomed_dock(
        &mut shell,
        &workspace_a,
        "tab1",
        snapshot_for(&layout_a, "tab1", "a"),
        "c",
    );

    // Cross-tab: clicking c's session row keeps c zoomed and also survives
    // the subsequent render sync that reports c as the active pane.
    shell.cx.update(|window, cx| {
        shell.app.update(cx, |app, cx| {
            app.activate_session_pane(&workspace_a, "tab1", "c", window, cx);
        });
    });
    let synced = snapshot_for(&layout_a, "tab1", "c");
    shell.cx.update(|window, cx| {
        shell.app.update(cx, |app, cx| {
            app.pane_docks[&key].update(cx, |dock, cx| dock.sync(synced, window, cx));
            assert!(app.pane_docks[&key].read(cx).is_zoomed(cx));
            let layout = &app.host.spaces[&workspace_a].layout;
            assert_eq!(layout.active_tab.as_deref(), Some("tab1"));
            assert_eq!(
                layout.tab("tab1").unwrap().active_pane.as_deref(),
                Some("c")
            );
        });
    });

    // Same-tab: the layout's active pane can remain a while c is zoomed.
    // Clicking c must still keep the zoom.
    shell.cx.update(|_, cx| {
        shell.app.update(cx, |app, _| {
            let tab = app.host
                .spaces
                .get_mut(&workspace_a)
                .unwrap()
                .layout
                .tab_mut("tab1")
                .unwrap();
            tab.active_pane = Some("a".to_string());
            assert_eq!(tab.zoomed_pane(), Some("c"));
        });
    });
    shell.cx.update(|window, cx| {
        shell.app.update(cx, |app, cx| {
            app.activate_session_pane(&workspace_a, "tab1", "c", window, cx);
            assert!(app.pane_docks[&key].read(cx).is_zoomed(cx));
        });
    });

    // Cross-workspace: switching back to c from another workspace also
    // preserves the zoom on c.
    shell.cx.update(|_, cx| {
        shell.app.update(cx, |app, _| {
            app.host.active_ws = workspace_b.clone();
            assert!(app.host.workspaces.activate(&workspace_b));
        });
    });
    shell.cx.update(|window, cx| {
        shell.app.update(cx, |app, cx| {
            app.activate_session_pane(&workspace_a, "tab1", "c", window, cx);
            assert_eq!(app.host.active_ws, workspace_a);
            assert!(
                app.pane_docks[&key].read(cx).is_zoomed(cx),
                "clicking the zoomed session itself must keep its zoom in every scenario"
            );
            let layout = &app.host.spaces[&workspace_a].layout;
            assert_eq!(layout.active_tab.as_deref(), Some("tab1"));
            assert_eq!(
                layout.tab("tab1").unwrap().active_pane.as_deref(),
                Some("c")
            );
        });
    });
}

#[gpui_kit::test]
fn workspace_picker_host_dropdown_and_history_controls_are_reachable(cx: &mut TestAppContext) {
    use crate::i18n::tr;
    use gpui_kit::{MouseButton, base::test_support::find, px, size};
    let mut shell = open_shell(cx);
    shell.cx.simulate_resize(size(px(980.), px(620.)));
    shell.cx.update(|window, cx| {
        shell.app.update(cx, |app, cx| {
            app.init_tool_dock(window, cx);
            app.open_add_workspace(window, cx);
        })
    });
    draw_settings(&mut shell);
    let button = shell.cx.update(|window, _| {
        for id in [
            "v1-recent-all",
            "v1-recent-scoped",
            "v1-add-ws-browse",
            "v1-add-ws-confirm",
        ] {
            let item = find(window, &[], &id.into()).unwrap_or_else(|| panic!("missing {id}"));
            assert!(
                item.visible() && item.bounds().bottom() <= window.viewport_size().height,
                "{id}"
            );
        }
        find(window, &[], &"v1-add-ws-host".into())
            .unwrap()
            .bounds()
            .center()
    });
    shell
        .cx
        .simulate_mouse_down(button, MouseButton::Left, Default::default());
    draw_settings(&mut shell);
    shell.cx.update(|window, _| {
        let menu = find(window, &[], &"popup-menu".into()).expect("host picker menu");
        let first = find(window, menu.path(), &0usize.into()).unwrap();
        assert_eq!(first.label(), Some(tr("本地").as_str()));
        assert_eq!(first.checked(), Some(true));
    });
}

#[gpui_kit::test]
fn local_add_workspace_uses_the_native_folder_picker(cx: &mut TestAppContext) {
    let shell = open_shell(cx);
    shell.cx.update(|window, cx| {
        shell.app.update(cx, |app, cx| {
            app.open_add_workspace(window, cx);
        });
    });

    // Cancelling the picker leaves the typed path untouched.
    shell.cx.update(|window, cx| {
        shell.app.update(cx, |app, cx| {
            let input = app.workspace_picker.as_ref().expect("picker").input.clone();
            input.update(cx, |state, cx| state.set_value("typed", window, cx));
            app.pick_local_workspace_folder(window, cx);
        });
    });
    assert!(shell.cx.did_prompt_for_paths());
    shell.cx.simulate_path_prompt_response(|options| {
        assert!(!options.files);
        assert!(options.directories);
        assert!(!options.multiple);
        None
    });
    shell.cx.cx.run_until_parked();
    shell.cx.update(|_, cx| {
        let input = shell
            .app
            .read(cx)
            .workspace_picker
            .as_ref()
            .expect("picker")
            .input
            .clone();
        assert_eq!(input.read(cx).value().as_ref(), "typed");
    });

    // A chosen folder fills the field for confirmation.
    shell.cx.update(|window, cx| {
        shell.app.update(cx, |app, cx| {
            app.pick_local_workspace_folder(window, cx);
        });
    });
    assert!(shell.cx.did_prompt_for_paths());
    let chosen = shell._dirs[1].path().to_path_buf();
    let expected = chosen.clone();
    shell
        .cx
        .simulate_path_prompt_response(move |_| Some(vec![expected.clone()]));
    shell.cx.cx.run_until_parked();
    shell.cx.update(|_, cx| {
        let input = shell
            .app
            .read(cx)
            .workspace_picker
            .as_ref()
            .expect("picker")
            .input
            .clone();
        assert_eq!(
            input.read(cx).value().as_ref(),
            chosen.to_string_lossy().as_ref()
        );
    });
}

fn draw_command_palette_frame(shell: &mut TestShell<'_>) {
    shell.cx.run_until_parked();
    shell.cx.update(|window, cx| {
        window.draw(cx).clear(cx);
        window.simulate_next_frame(cx);
        window.draw(cx).clear(cx);
    });
    shell.cx.run_until_parked();
}

#[gpui_kit::test]
fn closing_the_command_palette_plays_its_exit_transition_before_unmounting(
    cx: &mut TestAppContext,
) {
    let mut shell = open_shell(cx);
    shell.cx.update(|_, cx| cx.set_reduce_motion(false));
    shell.cx.update(|window, cx| {
        shell.app.update(cx, |app, cx| app.open_palette(window, cx));
    });
    draw_command_palette_frame(&mut shell);
    assert!(shell.cx.update(|_, cx| shell.app.read(cx).palette_active()));

    // Let the entrance settle at rest.
    shell
        .cx
        .background_executor
        .advance_clock(std::time::Duration::from_millis(260));
    draw_command_palette_frame(&mut shell);
    let resting_top = shell
        .cx
        .debug_bounds("v1-palette-inline-card")
        .expect("palette card painted")
        .top();

    shell.cx.update(|window, cx| {
        shell
            .app
            .update(cx, |app, cx| app.close_overlays(window, cx));
    });
    draw_command_palette_frame(&mut shell);
    // Logically closed, but the entity stays mounted to fade out.
    shell.cx.update(|_, cx| {
        let app = shell.app.read(cx);
        assert!(!app.palette_active());
        assert!(app.palette.command.is_some());
    });

    // Halfway through, the card is still mounted and sliding back toward
    // the window top, matching the dialog's SlideDown entrance.
    shell
        .cx
        .background_executor
        .advance_clock(std::time::Duration::from_millis(125));
    draw_command_palette_frame(&mut shell);
    shell.cx.update(|_, cx| {
        assert!(shell.app.read(cx).palette.command.is_some());
    });
    let halfway_top = shell
        .cx
        .debug_bounds("v1-palette-inline-card")
        .expect("closing card painted")
        .top();
    assert!(
        halfway_top < resting_top,
        "closing card should slide upward: resting {resting_top:?}, halfway {halfway_top:?}"
    );

    // Once the transition ends, the palette entity is released.
    shell
        .cx
        .background_executor
        .advance_clock(std::time::Duration::from_millis(140));
    draw_command_palette_frame(&mut shell);
    shell.cx.update(|_, cx| {
        assert!(shell.app.read(cx).palette.command.is_none());
    });
}

#[gpui_kit::test]
fn agent_settings_offer_installed_chat_agents_after_discovery(cx: &mut TestAppContext) {
    use crate::i18n::tr;
    use gpui_kit::base::test_support::{find, snapshots};
    let mut shell = open_shell(cx);
    shell
        .cx
        .simulate_resize(gpui_kit::size(gpui_kit::px(1380.), gpui_kit::px(840.)));
    shell.cx.update(|window, cx| {
        cx.global_mut::<Prefs>().default_chat_agent = "gemini".into();
        shell.app.update(cx, |app, cx| {
            app.settings.agents_scanning = true;
            app.open_settings(window, cx);
        });
    });
    draw_settings(&mut shell);
    shell.cx.simulate_keystrokes("ctrl-5");
    draw_settings(&mut shell);
    let title = tr("默认对话 Agent");
    let picker = |window: &gpui_kit::Window| {
        snapshots(window)
            .into_iter()
            .find(|entry| entry.label().is_some_and(|label| label.starts_with(&title)))
            .expect("the default agent dropdown is visible")
    };
    shell.cx.update(|window, cx| {
        assert!(picker(window).label().unwrap().ends_with(&tr("默认")));
        shell.app.update(cx, |app, cx| {
            app.settings.agent_views = cob_agent::resolve_registry(&[], &[])
                .into_iter()
                .map(|agent| {
                    let installed =
                        matches!(agent.definition.id.as_str(), "claude" | "codex" | "gemini");
                    super::settings::SettingsAgent {
                        chat_available: installed && agent.definition.id != "claude",
                        view: cob_agent::AgentView {
                            agent,
                            installed,
                            path: None,
                            version: None,
                            health: if installed {
                                cob_agent::AgentHealth::Ok
                            } else {
                                cob_agent::AgentHealth::Missing
                            },
                        },
                    }
                })
                .collect();
            app.settings.agents_scanning = false;
            cx.notify();
        });
    });
    draw_settings(&mut shell);
    let button = shell.cx.update(|window, _| {
        let button = picker(window);
        assert!(button.label().unwrap().ends_with("Gemini CLI"));
        button.bounds().center()
    });
    shell
        .cx
        .simulate_mouse_down(button, gpui_kit::MouseButton::Left, Default::default());
    draw_settings(&mut shell);
    shell.cx.update(|window, _| {
        let menu = find(window, &[], &"popup-menu".into()).expect("agent dropdown menu");
        for (index, label) in [tr("默认"), "Codex".into(), "Gemini CLI".into()]
            .into_iter()
            .enumerate()
        {
            let item = find(window, menu.path(), &index.into()).unwrap();
            assert_eq!(item.label(), Some(label.as_str()));
            assert_eq!(item.checked().unwrap_or(false), index == 2);
        }
        assert!(find(window, menu.path(), &3usize.into()).is_none());
    });
}

#[gpui_kit::test]
fn workspace_search_debounces_edits_and_opens_the_selected_occurrence(cx: &mut TestAppContext) {
    use super::{SearchMode, ToolKind};
    use std::time::{Duration, Instant};
    cx.executor().allow_parking();
    let mut shell = open_shell(cx);
    std::fs::write(
        shell._dirs[0].path().join("SearchModel.txt"),
        "first\n你好 needle needle",
    )
    .unwrap();
    shell
        .cx
        .simulate_resize(gpui_kit::size(gpui_kit::px(1280.), gpui_kit::px(800.)));
    shell.cx.update(|window, cx| {
        shell.app.update(cx, |app, cx| {
            app.init_tool_dock(window, cx);
            app.tool_width = super::MIN_TOOL_WIDTH;
        });
    });
    draw_settings(&mut shell);
    shell.cx.simulate_keystrokes("ctrl-shift-f");
    draw_settings(&mut shell);
    shell
        .cx
        .background_executor
        .advance_clock(super::TOOL_DOCK_TRANSITION_DURATION + Duration::from_millis(50));
    draw_settings(&mut shell);
    shell.cx.update(|window, cx| {
        let app = shell.app.read(cx);
        assert!(app.tool_visible);
        assert_eq!(app.tool_tab, ToolKind::Search);
        let space = app.current_space().unwrap();
        assert_eq!(space.search_mode, SearchMode::Content);
        assert!(
            gpui_kit::Focusable::focus_handle(space.search_input.read(cx), cx)
                .is_focused(window)
        );
    });
    shell.cx.simulate_input("need");
    draw_settings(&mut shell);
    let old = shell
        .cx
        .update(|_, cx| shell.app.read(cx).search_generation);
    shell.cx.simulate_input("le");
    draw_settings(&mut shell);
    shell.cx.update(|_, cx| {
        shell.app.update(cx, |app, cx| {
            assert_ne!(old, app.search_generation);
            assert!(app.search_cancel.is_none(), "no RPC while typing");
            app.apply_search_result(
                &shell.workspace_a,
                old,
                super::SearchOutcome::Failed("obsolete".into()),
                Duration::ZERO,
                cx,
            );
            let state = &app.current_space().unwrap().search;
            assert!(state.searching && state.error.is_none());
            assert_eq!(state.query, "needle");
        });
    });
    shell
        .cx
        .background_executor
        .advance_clock(Duration::from_millis(200));
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        draw_settings(&mut shell);
        if shell
            .cx
            .update(|_, cx| shell.app.read(cx).current_space().unwrap().search.searched)
        {
            break;
        }
        assert!(Instant::now() < deadline, "live search never completed");
        std::thread::sleep(Duration::from_millis(5));
    }
    shell.cx.update(|_, cx| {
        let app = shell.app.read(cx);
        let state = &app.current_space().unwrap().search;
        assert_eq!(state.content.len(), 1, "{:?}", state.error);
        assert_eq!(state.content[0].hits.len(), 2);
    });
    for folded in [true, false] {
        let center = shell.cx.update(|window, _| {
            gpui_kit::base::test_support::find(window, &[], &"files-collapse".into())
                .unwrap()
                .bounds()
                .center()
        });
        shell
            .cx
            .simulate_click(center, gpui_kit::Modifiers::default());
        draw_settings(&mut shell);
        shell.cx.update(|_, cx| {
            let app = shell.app.read(cx);
            let panel = app.tool_panels[ToolKind::Search.index()].read(cx);
            assert_eq!(panel.selected_search_target().is_none(), folded);
        });
    }
    shell.cx.simulate_keystrokes("down enter");
    wait_for_projection(&mut shell, |app, cx| {
        app.current_space()
            .and_then(super::Space::active_pane)
            .and_then(|p| p.editor(cx))
            .is_some()
    });
    draw_settings(&mut shell);
    shell.cx.update(|_, cx| {
        let app = shell.app.read(cx);
        let pane = app
            .current_space()
            .unwrap()
            .active_pane()
            .expect("opened editor");
        let editor = pane.editor(cx).unwrap().read(cx);
        assert_eq!(editor.path().as_ref(), "SearchModel.txt");
        assert_eq!(editor.diff_state().read(cx).selected_range(), 20..26);
    });
    let locate = shell.cx.update(|window, _| {
        gpui_kit::base::test_support::find(window, &[], &"files-locate-current".into())
            .unwrap().bounds().center()
    });
    shell.cx.simulate_click(locate, gpui_kit::Modifiers::default());
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        draw_settings(&mut shell);
        if shell.cx.update(|_, cx| {
            let app = shell.app.read(cx);
            app.tool_tab == ToolKind::Files && app.current_space().unwrap().files.active_path() == Some("SearchModel.txt")
        }) { break; }
        assert!(Instant::now() < deadline, "current file was not revealed");
        std::thread::sleep(Duration::from_millis(5));
    }
    shell.cx.simulate_keystrokes("ctrl-alt-p");
    draw_settings(&mut shell);
    shell.cx.simulate_input("smdl");
    shell.cx.simulate_keystrokes("enter");
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        draw_settings(&mut shell);
        if shell.cx.update(|_, cx| {
            let space = shell.app.read(cx).current_space().unwrap();
            assert_eq!(space.search_mode, SearchMode::Names);
            space
                .search
                .names
                .iter()
                .any(|hit| hit.path == "SearchModel.txt")
        }) {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "fuzzy file search never completed"
        );
        std::thread::sleep(Duration::from_millis(5));
    }
    shell.cx.simulate_keystrokes("escape");
    draw_settings(&mut shell);
    shell.cx.update(|_, cx| {
        let app = shell.app.read(cx);
        assert_eq!(app.tool_tab, ToolKind::Search);
        assert!(app.current_space().unwrap().search.query.is_empty());
    });
    shell.cx.simulate_input("xyznomatch");
    shell.cx.simulate_keystrokes("enter");
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        draw_settings(&mut shell);
        if shell.cx.update(|_, cx| {
            let state = &shell.app.read(cx).current_space().unwrap().search;
            state.searched && state.names.is_empty() && state.error.is_none()
        }) {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "no-result search never completed"
        );
        std::thread::sleep(Duration::from_millis(5));
    }
    shell.cx.simulate_keystrokes("escape escape");
    draw_settings(&mut shell);
    shell
        .cx
        .update(|_, cx| assert_eq!(shell.app.read(cx).tool_tab, ToolKind::Files));
}

#[gpui_kit::test]
fn workspace_search_refreshes_edited_files_without_losing_selection(cx: &mut TestAppContext) {
    use super::ToolKind;
    use crate::server_events::{ServerEventAction, WatchBatch};
    use std::time::{Duration, Instant};
    cx.executor().allow_parking();
    let mut shell = open_shell(cx);
    let root = shell._dirs[0].path().to_owned();
    std::fs::write(root.join("B.rs"), "needle").unwrap();
    std::fs::write(root.join("C.rs"), "needle").unwrap();
    shell.cx.update(|window, cx| {
        shell.app.update(cx, |app, cx| {
            // Exercise pushed batches deterministically. Native watcher
            // delivery is covered separately in cob-server-core.
            app.tool_visible = true;
            app.init_tool_dock(window, cx);
            app.open_search(super::SearchMode::Content, window, cx);
            app.stop_file_updates();
        });
    });
    draw_settings(&mut shell);
    shell.cx.simulate_input("needle");
    shell.cx.simulate_keystrokes("enter");
    let wait_for_files = |shell: &mut TestShell<'_>, count: usize| {
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            draw_settings(shell);
            if shell.cx.update(|_, cx| {
                let state = &shell.app.read(cx).current_space().unwrap().search;
                state.searched && !state.searching && state.content.len() == count
            }) {
                break;
            }
            assert!(Instant::now() < deadline, "expected {count} matching files");
            std::thread::sleep(Duration::from_millis(5));
        }
    };
    wait_for_files(&mut shell, 2);
    shell.cx.simulate_keystrokes("down");
    draw_settings(&mut shell);
    std::fs::write(root.join("A.rs"), "needle").unwrap();
    shell.cx.update(|window, cx| {
        shell.app.update(cx, |app, cx| {
            let before = app.search_generation;
            app.refresh_search_after_changes(
                &WatchBatch {
                    paths: vec!["target/out".into(), ".git/index.lock".into()],
                    ..Default::default()
                },
                cx,
            );
            assert_eq!(before, app.search_generation);
            let batch = WatchBatch {
                paths: vec!["A.rs".into()],
                ..Default::default()
            };
            app.apply_server_event_action(ServerEventAction::Files(batch.clone()), window, cx);
            assert!(app.current_space().unwrap().search.searching);
            let generation = app.search_generation;
            app.refresh_search_after_changes(&batch, cx);
            assert_eq!(generation, app.search_generation);
            assert!(app.current_space().unwrap().search.refresh_pending);
        })
    });
    wait_for_files(&mut shell, 3);
    shell.cx.update(|_, cx| {
        let app = shell.app.read(cx);
        let panel = app.tool_panels[ToolKind::Search.index()].read(cx);
        assert_eq!(panel.selected_search_target().unwrap().0, "C.rs");
    });
    std::fs::write(root.join("C.rs"), "changed").unwrap();
    shell.cx.update(|window, cx| {
        shell.app.update(cx, |app, cx| {
            app.handle_watch_batch(
                WatchBatch {
                    paths: vec!["C.rs".into()],
                    ..Default::default()
                },
                window,
                cx,
            );
        })
    });
    wait_for_files(&mut shell, 2);
    shell.cx.update(|_, cx| {
        let app = shell.app.read(cx);
        let panel = app.tool_panels[ToolKind::Search.index()].read(cx);
        assert_eq!(panel.selected_search_target().unwrap().0, "A.rs");
    });
}

#[gpui_kit::test]
fn git_panel_groups_repository_actions_in_the_commit_menu(cx: &mut TestAppContext) {
    use crate::i18n::tr;
    use gpui_kit::base::test_support::{find, scope};
    let mut shell = open_shell(cx);
    shell
        .cx
        .simulate_resize(gpui_kit::size(gpui_kit::px(1380.), gpui_kit::px(800.)));
    shell.cx.update(|window, cx| {
        shell.app.update(cx, |app, cx| {
            app.current_space_mut().unwrap().git.repo = true;
            app.tool_visible = true;
            app.init_tool_dock(window, cx);
            app.set_tool_tab(super::ToolKind::Git, cx);
            app.refresh_tool_panels(cx);
            cx.notify();
        })
    });
    draw_settings(&mut shell);
    shell.cx.background_executor.advance_clock(
        super::TOOL_DOCK_TRANSITION_DURATION + std::time::Duration::from_millis(50),
    );
    draw_settings(&mut shell);
    let popup = shell.cx.update(|window, _| {
        for id in [
            "git-fetch",
            "git-pull",
            "git-push",
            "git-stashes",
            "git-worktrees",
        ] {
            assert!(
                find(window, &[], &id.into()).is_none(),
                "{id} must not have a duplicate toolbar button"
            );
        }
        assert!(find(window, &[], &"v1-git-commit".into()).is_some());
        let commit = scope(window, &[], &"v1-git-commit-actions".into());
        let button = find(window, &commit, &"popup".into()).unwrap();
        assert!(
            button.visible()
                && button.disabled() != Some(true)
                && button.bounds().center().x < window.viewport_size().width,
            "{button:?}"
        );
        button.bounds().center()
    });
    shell
        .cx
        .simulate_mouse_down(popup, gpui_kit::MouseButton::Left, Default::default());
    draw_settings(&mut shell);
    shell.cx.update(|window, _| {
        let menu = find(window, &[], &"popup-menu".into()).expect("commit dropdown menu");
        let mut top = gpui_kit::px(0.);
        for (index, action) in [
            (0usize, tr("提交")),
            (1, tr("提交并推送")),
            (3, tr("抓取")),
            (4, tr("快进拉取")),
            (5, tr("推送")),
            (7, tr("储藏")),
            (8, tr("工作树")),
        ] {
            let item = find(window, menu.path(), &index.into())
                .unwrap_or_else(|| panic!("missing menu action {action}"));
            assert_eq!(item.label(), Some(action.as_str()));
            assert!(item.bounds().top() > top);
            top = item.bounds().top();
        }
    });
}

#[gpui_kit::test]
fn chat_header_closes_just_its_pane_then_the_last_tab(cx: &mut TestAppContext) {
    use gpui_kit::{ElementId, Modifiers, base::test_support::find_all};
    fn click(shell: &mut TestShell<'_>, id: &str, count: usize) {
        draw_settings(shell);
        let center = shell.cx.update(|window, _| {
            let buttons = find_all(window, &[], &ElementId::from(id.to_string()));
            assert_eq!(buttons.len(), count, "{id}");
            buttons
                .into_iter()
                .map(|b| b.bounds().center())
                .max_by(|a, b| a.x.partial_cmp(&b.x).unwrap())
                .unwrap()
        });
        shell.cx.simulate_click(center, Modifiers::default());
        draw_settings(shell);
    }
    cx.executor().allow_parking();
    let mut shell = open_shell(cx);
    shell
        .cx
        .simulate_resize(gpui_kit::size(gpui_kit::px(1450.), gpui_kit::px(880.)));
    let ws = shell.workspace_a.clone();
    let before = shell
        .cx
        .update(|_, cx| shell.app.read(cx).host.spaces[&ws].layout.tabs.len());
    click(&mut shell, "v1-new-tab", 1);
    shell.cx.simulate_input("讨论");
    shell.cx.update(|window, _| {
        use gpui_kit::base::test_support::find;
        let terminal =
            find(window, &[], &"v1-new-tab-kind-terminal".into()).expect("terminal option");
        assert_eq!(terminal.checked(), Some(true));
        let chat = find(window, &[], &"v1-new-tab-kind-chat".into()).expect("chat option");
        assert_eq!(chat.checked(), Some(false));
    });
    shell.cx.update(|_, cx| {
        let prompt = shell.app.read(cx).prompt.as_ref().expect("new tab prompt");
        assert_eq!(prompt.input.read(cx).value().to_string(), "讨论");
    });
    click(&mut shell, "v1-new-tab-kind-chat", 1);
    shell.cx.update(|window, _| {
        let chat =
            gpui_kit::base::test_support::find(window, &[], &"v1-new-tab-kind-chat".into())
                .expect("chat option");
        assert_eq!(chat.checked(), Some(true));
    });
    click(&mut shell, "v1-prompt-confirm", 1);
    let (tab_id, first) = shell.cx.update(|_, cx| {
        let space = &shell.app.read(cx).host.spaces[&ws];
        assert_eq!(space.layout.tabs.len(), before + 1);
        assert!(space.active_pane().unwrap().chat().is_some());
        assert_eq!(space.active_tab().unwrap().title, "讨论");
        (
            space.active_tab().unwrap().id.clone(),
            space.active_pane_id().unwrap().to_owned(),
        )
    });
    let commands=shell.cx.update(|_,cx|{
        let pane=shell.app.read(cx).host.spaces[&ws].active_pane().unwrap().chat().unwrap().clone();
        pane.update(cx, |pane,cx|pane.mock_picker(cx))
    });
    click(&mut shell, "chat-model", 1);
    let effort = shell.cx.update(|window, cx| {
        let pane = shell.app.read(cx).host.spaces[&ws].active_pane().unwrap().chat().unwrap();
        let slider = pane.read(cx).effort_slider.entity_id();
        let bounds = find_all(window, &[], &ElementId::from(("slider", slider)))[0].bounds();
        gpui_kit::point(bounds.right() - gpui_kit::px(4.), bounds.center().y)
    });
    shell.cx.simulate_click(effort,Modifiers::default());
    draw_settings(&mut shell);
    assert!(matches!(commands.try_recv(),Ok(cob_server_protocol::ChatInput::Effort{level}) if level=="high"));
    click(&mut shell, "chat-split", 1);
    let split = shell.cx.update(|_, cx| {
        let space = &shell.app.read(cx).host.spaces[&ws];
        space
            .layout
            .tab(&tab_id)
            .unwrap()
            .leaves()
            .into_iter()
            .find(|pane_id| *pane_id != first.as_str())
            .map(str::to_string)
            .expect("split chat pane")
    });
    click(&mut shell, &format!("chat-close-{split}"), 1);
    shell.cx.update(|_, cx| {
        let space = &shell.app.read(cx).host.spaces[&ws];
        assert_eq!(space.active_tab().unwrap().id, tab_id);
        assert_eq!(space.active_pane_id(), Some(first.as_str()));
        assert_eq!(space.active_tab().unwrap().leaves().len(), 1);
    });
    click(&mut shell, &format!("chat-close-{first}"), 1);
    shell.cx.update(|_, cx| {
        let space = &shell.app.read(cx).host.spaces[&ws];
        assert_eq!(space.layout.tabs.len(), before);
        assert!(!space.panes.contains_key(&first));
        assert!(!space.layout.tabs.iter().any(|t| t.id == tab_id));
    });
}

#[gpui_kit::test]
fn editor_header_closes_its_pane(cx: &mut TestAppContext) {
    use gpui_kit::{ElementId, Modifiers, base::test_support::find_all};
    cx.executor().allow_parking();
    let mut shell = open_shell(cx);
    shell
        .cx
        .simulate_resize(gpui_kit::size(gpui_kit::px(1450.), gpui_kit::px(880.)));
    let workspace_id = shell.workspace_a.clone();
    let root = shell
        .cx
        .update(|_, cx| shell.app.read(cx).host.spaces[&workspace_id].root.clone());
    std::fs::write(root.join("one.rs"), "fn one() {}\n").expect("write one.rs");
    let mut layout = Layout::new();
    layout.add_tab(TabLayout::new("t1", "one.rs", "e1"));
    set_layout(&mut shell, &workspace_id, layout);
    shell.cx.update(|window, cx| {
        shell.app.update(cx, |app, cx| {
            let space = app.host.spaces.get_mut(&workspace_id).expect("workspace a");
            let backend = space.backend.clone().expect("local backend");
            let content = backend.read_file("one.rs").fixture();
            let editor = cx.new(|cx| EditorPane::new(window, cx, &content, backend));
            DeckApp::install_editor(space, "e1".to_string(), editor, window, cx);
        });
    });
    draw_settings(&mut shell);
    let center = shell.cx.update(|window, _| {
        let buttons = find_all(
            window,
            &[],
            &ElementId::from("editor-pane-close-e1".to_string()),
        );
        assert_eq!(buttons.len(), 1, "editor pane close button");
        buttons[0].bounds().center()
    });
    shell.cx.simulate_click(center, Modifiers::default());
    draw_settings(&mut shell);
    shell.cx.update(|_, cx| {
        let space = &shell.app.read(cx).host.spaces[&workspace_id];
        assert!(!space.panes.contains_key("e1"));
        assert!(!space.layout.tabs.iter().any(|tab| tab.id == "t1"));
    });
}

#[gpui_kit::test]
fn chat_permissions_are_selectable_during_generation(cx: &mut TestAppContext) {
    use cob_server_protocol::{ChatEvent, ChatInput, ChatMode};
    use gpui_kit::{Modifiers, base::test_support::find};
    cx.executor().allow_parking();
    let mut shell = open_shell(cx);
    let (chat, commands) = shell.cx.update(|window, cx| {
        let chat = shell.app.update(cx, |app, cx| app.new_chat(None, None, window, cx).unwrap());
        let commands = chat.update(cx, |pane, cx| {
            let commands = pane.mock_picker(cx);
            pane.mock_event(ChatEvent::Modes {
                choices: ["default", "acceptEdits"].map(|id| ChatMode {
                    id: id.into(), name: id.into(),
                }).to_vec(),
                current: "default".into(), error: None,
            }, cx);
            pane.focus(window, cx);
            commands
        });
        (chat, commands)
    });
    draw_settings(&mut shell);
    shell.cx.simulate_input("hello");
    shell.cx.simulate_keystrokes("enter");
    draw_settings(&mut shell);
    assert!(matches!(commands.try_recv(), Ok(ChatInput::Prompt { .. })));
    shell.cx.update(|window, cx| {
        assert!(chat.read(cx).running());
        let button = find(window, &[], &"chat-permission".into()).unwrap();
        assert_ne!(button.disabled(), Some(true));
    });
    shell.cx.simulate_input("/permissions");
    shell.cx.simulate_keystrokes("enter");
    draw_settings(&mut shell);
    let center = shell.cx.debug_bounds("chat-mode-1").unwrap().center();
    shell.cx.simulate_click(center, Modifiers::default());
    draw_settings(&mut shell);
    assert!(matches!(commands.try_recv(), Ok(ChatInput::SetMode { id }) if id == "acceptEdits"));
    assert!(commands.is_empty());
    shell.cx.update(|_, cx| assert!(chat.read(cx).running()));
}

#[gpui_kit::test]
fn chat_long_approval_accepts_one_click(cx: &mut TestAppContext) {
    use gpui_kit::{Modifiers, base::test_support::find};
    cx.executor().allow_parking();
    let mut shell = open_shell(cx);
    let commands = shell.cx.update(|window, cx| {
        let chat = shell.app.update(cx, |app, cx| app.new_chat(None, None, window, cx).unwrap());
        chat.update(cx, |pane, cx| pane.mock_approval(cx))
    });
    draw_settings(&mut shell);
    let center = shell.cx.update(|window, _| {
        let button = find(window, &[], &"chat-allow".into()).unwrap();
        assert_ne!(button.disabled(), Some(true));
        button.bounds().center()
    });
    shell.cx.simulate_click(center, Modifiers::default());
    draw_settings(&mut shell);
    assert!(matches!(commands.try_recv(), Ok(cob_server_protocol::ChatInput::Permission {
        ticket: 42, allow: true,
    })));
    assert!(commands.is_empty());
}

#[gpui_kit::test]
fn chat_builtins_route_without_sending_prompts(cx: &mut TestAppContext) {
    use cob_server_protocol::{ChatAccountUsage, ChatEvent, ChatInput, ChatRateWindow};
    use gpui_kit::base::test_support::find_all;

    cx.executor().allow_parking();
    let mut shell = open_shell(cx);
    let (chat, commands) = shell.cx.update(|window, cx| {
        let chat = shell.app.update(cx, |app, cx| app.new_chat(None, None, window, cx).unwrap());
        let commands = chat.update(cx, |pane, cx| {
            pane.focus(window, cx);
            pane.mock_picker(cx)
        });
        (chat, commands)
    });
    draw_settings(&mut shell);
    shell.cx.simulate_input("/status");
    shell.cx.simulate_keystrokes("enter");
    draw_settings(&mut shell);
    shell.cx.update(|_, cx| {
        let notice = chat.read(cx).notice_text().unwrap();
        assert!(notice.contains("/status") && notice.contains("Demo"), "{notice}");
    });
    assert!(shell.cx.debug_bounds("chat-notice").unwrap().size.height > gpui_kit::px(0.));
    assert!(matches!(commands.try_recv(), Ok(ChatInput::AccountUsage)));
    shell.cx.update(|_, cx| chat.update(cx, |pane, cx| {
        pane.mock_event(ChatEvent::AccountUsage {
            usage: ChatAccountUsage {
                plan: Some("plus".into()),
                windows: vec![ChatRateWindow {
                    minutes: 300, remaining_percent: 63, resets_at: Some(1797366241),
                }],
                ..Default::default()
            },
        }, cx);
        assert_eq!(pane.account_summary().as_deref(), Some("ChatGPT Plus"));
    }));
    draw_settings(&mut shell);
    let refresh = shell.cx.update(|window, _| {
        find_all(window, &[], &"chat-usage-refresh".into())[0].bounds().center()
    });
    shell.cx.simulate_click(refresh, gpui_kit::Modifiers::default());
    draw_settings(&mut shell);
    assert!(matches!(commands.try_recv(), Ok(ChatInput::AccountUsage)));
    shell.cx.update(|window, cx| {
        assert!(!chat.read(cx).account_summary().unwrap().contains("Plus"));
        chat.update(cx, |pane, cx| {
            pane.mock_event(ChatEvent::Usage { input: 342, output: 51 }, cx);
            pane.focus(window, cx);
        });
    });
    assert!(commands.is_empty());
    shell.cx.simulate_input("/usage");
    shell.cx.simulate_keystrokes("enter");
    draw_settings(&mut shell);
    assert!(matches!(commands.try_recv(), Ok(ChatInput::AccountUsage)));
    shell.cx.update(|_, cx| {
        let text = chat.read(cx).notice_text().unwrap();
        assert!(text.contains("342") && text.contains("51"));
        assert!(!chat.read(cx).has_conversation());
    });
    shell.cx.simulate_input("/resume");
    shell.cx.simulate_keystrokes("enter");
    draw_settings(&mut shell);
    let state = shell.cx.update(|_, cx| chat.read(cx).completion_snapshot(cx));
    assert_eq!(state.2, "/resume ");
    assert!(matches!(commands.try_recv(), Ok(cob_server_protocol::ChatInput::ListSessions)));
    assert!(commands.is_empty());
}

#[gpui_kit::test]
fn chat_commands_complete_before_sending(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let mut shell = open_shell(cx);
    let (chat, commands) = shell.cx.update(|window, cx| {
        let chat = shell.app.update(cx, |app, cx| {
            app.new_chat(None, None, window, cx).unwrap()
        });
        let commands = chat.update(cx, |pane, cx| {
            pane.focus(window, cx);
            pane.mock_picker(cx)
        });
        (chat, commands)
    });
    draw_settings(&mut shell);
    shell.cx.simulate_input("$");
    draw_settings(&mut shell);
    let opened = shell.cx.update(|_, cx| chat.read(cx).completion_snapshot(cx));
    shell.cx.simulate_keystrokes("down");
    let moved = shell.cx.update(|_, cx| chat.read(cx).completion_snapshot(cx));
    shell.cx.simulate_keystrokes("enter");
    let completed = shell.cx.update(|_, cx| chat.read(cx).completion_snapshot(cx));
    assert_eq!(opened.2, "$");
    assert!(opened.3 >= 2);
    assert_eq!(moved.4, 1);
    assert_eq!(completed, ("$beta ".into(), 6, String::new(), 0, 0));
    assert!(commands.is_empty());
    draw_settings(&mut shell);
    shell.cx.simulate_input("hello");
    draw_settings(&mut shell);
    let draft = shell.cx.update(|_,cx| chat.read(cx).completion_snapshot(cx));
    assert_eq!(draft.0, "$beta hello", "{draft:?}");
    shell.cx.simulate_keystrokes("enter");
    draw_settings(&mut shell);
    let result = commands.try_recv();
    let sent = shell.cx.update(|_,cx| chat.read(cx).completion_snapshot(cx));
    assert!(matches!(&result, Ok(cob_server_protocol::ChatInput::Prompt{text}) if text=="$beta hello"), "{result:?} {sent:?}");
    shell.cx.update(|_, cx| {
        let title = &shell.app.read(cx).current_space().unwrap().active_tab().unwrap().title;
        assert_eq!(title.as_str(), crate::i18n::tr("Agent 对话").as_str());
    });
}

#[gpui_kit::test]
fn chat_prompt_copy_uses_the_clicked_turn(cx: &mut TestAppContext) {
    use gpui_kit::{ElementId, Modifiers, base::test_support::find_all};
    cx.executor().allow_parking();
    let mut shell = open_shell(cx);
    shell.cx.update(|window, cx| {
        let chat = shell.app.update(cx, |app, cx| app.new_chat(None, None, window, cx).unwrap());
        chat.update(cx, |pane, cx| {
            pane.mock_transcript(cx);
            assert_eq!(pane.topic(), "prompt 0");
        });
    });
    draw_settings(&mut shell);
    let center = shell.cx.update(|window, _| {
        find_all(window, &[], &ElementId::from(("chat-copy-prompt", 29usize)))[0].bounds().center()
    });
    shell.cx.simulate_click(center, Modifiers::default());
    shell.cx.update(|_, cx| {
        assert_eq!(cx.read_from_clipboard().and_then(|c| c.text()).as_deref(), Some("prompt 29"));
    });
}

#[gpui_kit::test]
fn chat_has_status_marks_and_returns_to_latest_turn(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let mut shell = open_shell(cx);
    let (tab, pane, scroll) = shell.cx.update(|window, cx| {
        shell.app.update(cx, |app, cx| {
            let chat = app.new_chat(None, None, window, cx).unwrap();
            let scroll = chat.update(cx, |chat, cx| chat.mock_transcript(cx));
            let space = app.current_space().unwrap();
            let tab = space.active_tab().unwrap().id.clone();
            let pane = space.active_pane_id().unwrap().to_owned();
            assert!(app.session_marks.contains_key(&pane));
            assert!(app.tab_marks.contains_key(&tab));
            (tab, pane, scroll)
        })
    });
    draw_settings(&mut shell);
    assert!(scroll.max_offset().y > gpui_kit::px(0.));
    scroll.set_offset(Default::default());
    shell.cx.update(|window, cx| shell.app.update(cx, |app, cx| {
        app.new_chat(None, None, window, cx).unwrap();
    }));
    draw_settings(&mut shell);
    shell.cx.update(|window, cx| shell.app.update(cx, |app, cx| {
        app.activate_pane(&tab, &pane, window, cx);
    }));
    draw_settings(&mut shell);
    assert_eq!(scroll.offset().y, -scroll.max_offset().y);
}

#[gpui_kit::test]
fn chat_clear_starts_fresh_in_the_same_pane(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let mut shell = open_shell(cx);
    let (tab, pane, count, old, commands) = shell.cx.update(|window, cx| {
        let chat = shell.app.update(cx, |app, cx| {
            app.new_chat(None, Some("讨论".into()), window, cx).unwrap()
        });
        let commands = chat.update(cx, |chat, cx| {
            chat.mock_transcript(cx);
            chat.focus(window, cx);
            chat.mock_picker(cx)
        });
        let space = shell.app.read(cx).current_space().unwrap();
        (space.active_tab().unwrap().id.clone(), space.active_pane_id().unwrap().to_owned(),
         space.layout.tabs.len(), chat.read(cx).record(), commands)
    });
    draw_settings(&mut shell);
    shell.cx.simulate_input("/clear");
    shell.cx.simulate_keystrokes("enter");
    draw_settings(&mut shell);
    assert!(commands.is_empty());
    shell.cx.update(|_, cx| {
        let space = shell.app.read(cx).current_space().unwrap();
        assert_eq!(space.layout.tabs.len(), count);
        assert_eq!(space.active_tab().unwrap().id, tab);
        assert_eq!(space.active_tab().unwrap().title, "讨论");
        assert_eq!(space.active_pane_id(), Some(pane.as_str()));
        let chat = space.active_pane().unwrap().chat().unwrap().read(cx);
        assert!(!chat.has_conversation());
        assert_eq!(chat.record().agent, old.agent);
        assert_ne!(chat.record().history_id, old.history_id);
        assert!(chat.record().session.is_none());
    });
}

#[gpui_kit::test]
fn resuming_a_session_reuses_the_current_chat_tab_and_name(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let mut shell = open_shell(cx);
    let (chat, tab_id, pane_id, before) = shell.cx.update(|window, cx| {
        let before = shell.app.read(cx).current_space().unwrap().layout.tabs.len();
        let chat = shell.app.update(cx, |app, cx| {
            app.new_chat(None, Some("讨论".into()), window, cx)
                .unwrap()
        });
        let space = shell.app.read(cx).current_space().unwrap();
        (
            chat,
            space.active_tab().unwrap().id.clone(),
            space.active_pane_id().unwrap().to_owned(),
            before,
        )
    });
    shell.cx.update(|_, cx| {
        chat.update(cx, |pane, cx| {
            pane.mock_event(cob_server_protocol::ChatEvent::Sessions {
                items: vec![cob_server_protocol::ChatSessionSummary {
                    id: "sess".into(), title: "Git 代码提交".into(), metadata: None,
                }],
                error: None,
            }, cx);
            pane.open_session("aider".into(), Some("sess".into()), None, cx)
        });
    });
    draw_settings(&mut shell);
    shell.cx.update(|_, cx| {
        let space = shell.app.read(cx).current_space().unwrap();
        assert_eq!(space.layout.tabs.len(), before + 1);
        let tab = space.active_tab().unwrap();
        assert_eq!(tab.id, tab_id);
        assert_eq!(tab.title, "讨论");
        assert_eq!(space.active_pane_id(), Some(pane_id.as_str()));
        let pane = space
            .active_pane()
            .unwrap()
            .chat()
            .expect("resumed session stays in the same chat pane");
        let record = pane.read(cx).record();
        assert_eq!(record.agent, "aider");
        assert_eq!(record.session.as_deref(), Some("sess"));
        assert_eq!(pane.read(cx).topic(), "Git 代码提交");
    });
}

#[gpui_kit::test]
fn chat_header_opens_a_plain_terminal_on_the_right(cx: &mut TestAppContext) {
    use gpui_kit::{ElementId, Modifiers, base::test_support::find_all};
    cx.executor().allow_parking();
    let mut shell = open_shell(cx);
    shell
        .cx
        .simulate_resize(gpui_kit::size(gpui_kit::px(1450.), gpui_kit::px(880.)));
    let ws = shell.workspace_a.clone();
    shell.cx.update(|window, cx| {
        shell.app.update(cx, |app, cx| {
            app.new_chat(None, Some("讨论".into()), window, cx);
        });
    });
    draw_settings(&mut shell);
    let center = shell.cx.update(|window, _| {
        let buttons = find_all(window, &[], &ElementId::from("chat-new-terminal"));
        assert_eq!(buttons.len(), 1);
        assert_ne!(buttons[0].disabled(), Some(true));
        buttons[0].bounds().center()
    });
    shell.cx.simulate_click(center, Modifiers::default());
    draw_settings(&mut shell);
    shell.cx.update(|_, cx| {
        let space = &shell.app.read(cx).host.spaces[&ws];
        let tab = space.active_tab().expect("chat tab");
        assert_eq!(tab.title, "讨论");
        assert_eq!(tab.leaves().len(), 2);
        assert!(space.panes.values().any(|pane| pane.chat().is_some()));
        let active = space.active_pane().expect("new terminal is active");
        assert!(active.terminal().is_some(), "new split is a plain terminal");
    });
}

#[gpui_kit::test]
fn review_editor_saves_stages_unstages_and_discards_inline(cx: &mut TestAppContext) {
    use gpui_kit::{ElementId, Modifiers, Point, Pixels};
    use std::time::{Duration, Instant};
    fn button(shell: &mut TestShell<'_>, id: impl Into<ElementId>) -> Point<Pixels> {
        let id = id.into();
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            draw_settings(shell);
            if let Some(center) = shell.cx.update(|window,_| {
                gpui_kit::base::test_support::find_all(window,&[],&id).into_iter().next().map(|element|element.bounds().center())
            }) { return center; }
            assert!(Instant::now() < deadline, "missing {id:?}");
            std::thread::sleep(Duration::from_millis(10));
        }
    }
    cx.executor().allow_parking();
    let mut shell = open_shell(cx);
    let ws = shell.workspace_a.clone();
    let root = shell._dirs[0].path().to_path_buf();
    let git = |args: &[&str]| {
        let output = std::process::Command::new("git").current_dir(&root).args(args).output().unwrap();
        assert!(output.status.success(), "git {args:?} failed");
        String::from_utf8(output.stdout).unwrap()
    };
    git(&["init", "--quiet"]);
    git(&["config", "user.name", "CobDeck"]);
    git(&["config", "user.email", "test@cobdeck.invalid"]);
    git(&["config", "core.autocrlf", "false"]);
    std::fs::write(root.join("example.rs"), "before\n").unwrap();
    git(&["add", "example.rs"]);
    git(&["commit", "--quiet", "-m", "baseline"]);
    std::fs::write(root.join("example.rs"), "after\n").unwrap();
    shell
        .cx
        .simulate_resize(gpui_kit::size(gpui_kit::px(1450.), gpui_kit::px(880.)));
    shell.cx.update(|window, cx| {
        cx.global_mut::<Prefs>().diff_mode = crate::prefs::DiffViewMode::Split;
        cx.global_mut::<Prefs>().auto_save = crate::prefs::AutoSaveMode::Off;
        shell.app.update(cx, |app, cx| {
            app.open_diff(&ws, "example.rs", None, false, window, cx)
        })
    });
    button(&mut shell, ("hunk-stage", 0usize));
    let input = shell.cx.update(|window, cx| {
        for id in ["diff-edit", "diff-review", "diff-save"] {
            assert!(gpui_kit::base::test_support::find_all(window, &[], &id.into()).is_empty());
        }
        let pane = shell.app.read(cx).host.spaces[&ws]
            .active_pane()
            .unwrap()
            .diff()
            .unwrap()
            .read(cx);
        let state = pane.editor().unwrap().read(cx).diff_state();
        state.read(cx).row_bounds(0).unwrap().center()
    });
    shell.cx.simulate_click(input, Modifiers::default());
    shell.cx.simulate_keystrokes("home");
    shell.cx.simulate_input("changed ");
    draw_settings(&mut shell);
    shell.cx.update(|_,cx| {
        let space = &shell.app.read(cx).host.spaces[&ws];
        assert!(space.active_pane().unwrap().is_dirty(cx));
        assert!(space.preview_diff_tab_id.is_none());
    });
    let save = button(&mut shell,"diff-save");
    shell.cx.simulate_click(save,Modifiers::default());
    draw_settings(&mut shell);
    assert_eq!(std::fs::read_to_string(root.join("example.rs")).unwrap(),"changed after\n");
    let deadline = Instant::now()+Duration::from_secs(10);
    while !shell.cx.update(|_,cx| {
        shell.app.read(cx).host.spaces[&ws].active_pane().unwrap().diff().unwrap().read(cx).patch_contains("changed after")
    }) {
        draw_settings(&mut shell);
        assert!(Instant::now()<deadline,"saving refreshes the diff");
        std::thread::sleep(Duration::from_millis(10));
    }
    let state = shell.cx.update(|_, cx| {
        let pane = shell.app.read(cx).host.spaces[&ws]
            .active_pane()
            .unwrap()
            .diff()
            .unwrap()
            .read(cx);
        pane.editor().unwrap().read(cx).diff_state()
    });
    shell
        .cx
        .update(|window, cx| state.update(cx, |s, cx| s.focus(window, cx)));
    shell.cx.simulate_keystrokes("ctrl-z");
    draw_settings(&mut shell);
    shell.cx.update(|_, cx| {
        assert_eq!(
            state.read(cx).text().to_string(),
            "after\n",
            "save preserves undo history"
        )
    });
    shell.cx.simulate_keystrokes("ctrl-s");
    draw_settings(&mut shell);
    assert_eq!(
        std::fs::read_to_string(root.join("example.rs")).unwrap(),
        "after\n"
    );
    shell.cx.simulate_keystrokes("home");
    shell.cx.simulate_input("changed ");
    shell.cx.simulate_keystrokes("ctrl-s");
    draw_settings(&mut shell);
    assert_eq!(
        std::fs::read_to_string(root.join("example.rs")).unwrap(),
        "changed after\n"
    );
    let stage = button(&mut shell, ("hunk-stage", 0usize));
    shell.cx.simulate_click(stage, Modifiers::default());
    let deadline = Instant::now() + Duration::from_secs(10);
    while git(&["show", ":example.rs"]) != "changed after\n" {
        draw_settings(&mut shell);
        assert!(Instant::now()<deadline,"hunk added to index");
        std::thread::sleep(Duration::from_millis(30));
    }
    shell.cx.update(|window, cx| {
        shell.app.update(cx, |app, cx| {
            app.open_diff(&ws, "example.rs", None, true, window, cx)
        })
    });
    let unstage = button(&mut shell, ("hunk-stage", 0usize));
    shell.cx.update(|window, cx| {
        assert!(
            shell.app.read(cx).host.spaces[&ws]
                .active_pane()
                .unwrap()
                .diff()
                .unwrap()
                .read(cx)
                .editor()
                .is_none()
        );
        assert!(
            gpui_kit::base::test_support::find_all(
                window,
                &[],
                &("hunk-revert", 0usize).into()
            )
            .is_empty()
        );
    });
    shell.cx.simulate_click(unstage, Modifiers::default());
    let deadline = Instant::now() + Duration::from_secs(10);
    while git(&["show", ":example.rs"]) != "before\n" {
        draw_settings(&mut shell);
        assert!(Instant::now() < deadline, "unstage restores the index");
        std::thread::sleep(Duration::from_millis(30));
    }
    assert_eq!(
        std::fs::read_to_string(root.join("example.rs")).unwrap(),
        "changed after\n"
    );
    shell.cx.update(|window, cx| {
        shell.app.update(cx, |app, cx| {
            app.open_diff(&ws, "example.rs", None, false, window, cx)
        })
    });
    let discard = button(&mut shell, ("hunk-revert", 0usize));
    shell.cx.simulate_click(discard, Modifiers::default());
    let cancel = button(&mut shell, "hunk-cancel");
    shell.cx.simulate_click(cancel, Modifiers::default());
    draw_settings(&mut shell);
    assert_eq!(
        std::fs::read_to_string(root.join("example.rs")).unwrap(),
        "changed after\n"
    );
    let discard = button(&mut shell, ("hunk-revert", 0usize));
    shell.cx.simulate_click(discard, Modifiers::default());
    let confirm = button(&mut shell, "hunk-confirm");
    shell.cx.simulate_click(confirm, Modifiers::default());
    let deadline = Instant::now() + Duration::from_secs(10);
    while std::fs::read_to_string(root.join("example.rs")).unwrap() != "before\n" {
        draw_settings(&mut shell);
        assert!(
            Instant::now() < deadline,
            "discard restores only the worktree hunk"
        );
        std::thread::sleep(Duration::from_millis(30));
    }
}

fn draw_settings(shell: &mut TestShell<'_>) {
    shell.cx.run_until_parked();
    shell.cx.update(|window, cx| {
        window.draw(cx).clear(cx);
        window.simulate_next_frame(cx);
        window.draw(cx).clear(cx);
        window.simulate_next_frame(cx);
        window.draw(cx).clear(cx);
    });
}
