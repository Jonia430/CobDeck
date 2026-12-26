use super::*;
use dispatch::*;
fn parse(args: &str) -> ControlCommand {
    command(&cli().try_get_matches_from(args.split_whitespace()).unwrap())
}

#[test]
fn all_commands_round_trip() {
    for s in [
        "whoami",
        "list",
        "split --direction column --ratio 0.4 --no-focus --cwd dir --cmd pwd --title hi",
        "new-tab --no-focus",
        "rename-pane --title 工作",
        "rename-tab --tab t --title work",
        "send --pane p hello",
        "capture",
        "wait --exit",
        "wait --agent-idle",
        "wait --pattern done --timeout-ms 5",
        "kill --pane p",
        "focus",
    ] {
        let cmd = parse(&format!("ctl {s}"));
        assert_eq!(
            decode_line::<ControlCommand>(&encode_line(&cmd).unwrap()).unwrap(),
            cmd
        );
    }
    assert!(matches!(
        parse("ctl send hi --no-enter"),
        ControlCommand::Send(SendParams { enter: false, .. })
    ));
    assert_eq!(input("你好", true), "你好\r");
    assert_eq!(input("hi", false), "hi");
}

#[test]
fn rejects_ambiguous_or_invalid_input() {
    for s in [
        "ctl wait",
        "ctl wait --exit --agent-idle",
        "ctl split --ratio NaN",
        "ctl split --ratio 2",
        "ctl kill --tab t",
        "ctl --caller x list",
        "ctl send",
    ] {
        assert!(
            cli().try_get_matches_from(s.split_whitespace()).is_err(),
            "{s}"
        );
    }
    assert!(
        exchange(
            "192.0.2.1:1".parse().unwrap(),
            "p",
            "token",
            ControlCommand::List
        )
        .is_err()
    );
}

#[test]
fn isolated_loopback_frame_and_reply() {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let server = std::thread::spawn(move || {
        let (mut socket, _) = listener.accept().unwrap();
        let frame: serde_json::Value = read_message(&mut BufReader::new(&socket)).unwrap().unwrap();
        assert_eq!(frame["caller"], "p");
        assert_eq!(frame["token"], "test");
        let request: Envelope = serde_json::from_value(frame["request"].clone()).unwrap();
        assert_eq!(
            request,
            Envelope::Request(Request::new(1, ControlCommand::List))
        );
        write_line(
            &mut socket,
            &Envelope::Response(Response::err(
                1,
                ControlError::new(ControlErrorCode::PermissionDenied, "denied"),
            )),
        )
        .unwrap();
    });
    let r = exchange(addr, "p", "test", ControlCommand::List).unwrap();
    assert_eq!(r.error.unwrap().code, ControlErrorCode::PermissionDenied);
    server.join().unwrap();
}

fn pane(id: &str) -> PaneInfo {
    PaneInfo {
        pane_id: id.into(),
        title: None,
        custom_title: None,
        cwd: None,
        agent: AgentState::default(),
        is_self: id == "me",
        created_by_caller: id == "child",
        controllable: true,
    }
}

#[test]
fn restrict_targets_even_if_list_marks_unrelated_controllable() {
    let tab = |id: &str, panes| TabInfo {
        tab_id: id.into(),
        title: id.into(),
        active: false,
        created_by_caller: id == "mine",
        panes,
    };
    let list = ListResult {
        workspace_id: "a".into(),
        tabs: vec![
            tab("current", vec![pane("me"), pane("peer")]),
            tab("mine", vec![pane("child")]),
            tab("other", vec![]),
        ],
    };
    assert!(target(&list, "me", None).is_ok());
    assert!(target(&list, "me", Some("child")).is_ok());
    for id in ["peer", "outside"] {
        assert!(target(&list, "me", Some(id)).is_err())
    }
    assert!(tab_target(&list, "me", None).is_ok());
    assert!(tab_target(&list, "me", Some("mine")).is_ok());
    assert!(tab_target(&list, "me", Some("other")).is_err());
}

#[test]
fn idle_requires_agent_and_a_busy_transition() {
    let mut p = pane("child");
    let mut state = WaitState::default();
    let ControlCommand::Wait(w) = parse("ctl wait --agent-idle") else {
        panic!()
    };
    let mut poll = |p: &PaneInfo| state.poll(&w, p, Duration::ZERO, || panic!());
    assert!(poll(&p).is_err());
    p.agent.agent = Some(AgentInfo {
        id: "a".into(),
        name: "test".into(),
        version: None,
    });
    for status in [
        AgentStatus::Idle,
        AgentStatus::Working,
        AgentStatus::Thinking,
    ] {
        p.agent.status = status;
        assert!(poll(&p).unwrap().is_none());
    }
    p.agent.status = AgentStatus::Idle;
    assert!(poll(&p).unwrap().is_some());
}

#[test]
fn pattern_exit_and_timeout() {
    let mut p = pane("child");
    let mut state = WaitState::default();
    let ControlCommand::Wait(w) = parse("ctl wait --pattern done --timeout-ms 10") else {
        panic!()
    };
    assert_eq!(
        state
            .poll(&w, &p, Duration::ZERO, || "done!".into())
            .unwrap()
            .unwrap()
            .captured
            .unwrap(),
        "done!"
    );
    assert_eq!(
        state
            .poll(&w, &p, Duration::from_millis(10), String::new)
            .unwrap_err()
            .code,
        ControlErrorCode::Timeout
    );
    let ControlCommand::Wait(w) = parse("ctl wait --exit") else {
        panic!()
    };
    p.agent.status = AgentStatus::Exited;
    p.agent.exit_code = Some(7);
    assert_eq!(
        state
            .poll(&w, &p, Duration::ZERO, String::new)
            .unwrap()
            .unwrap()
            .exit_code,
        Some(7)
    );
}
