use std::fmt::Debug;
use std::io::{self, BufRead, Cursor, Read, Write};

use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::json;

use super::*;

fn request(id: u64, command: ControlCommand) -> Envelope {
    Envelope::Request(Request::new(id, command))
}

fn round_trip<T>(value: &T)
where
    T: Serialize + DeserializeOwned + PartialEq + Debug,
{
    let line = encode_line(value).unwrap();
    assert_eq!(*line.last().unwrap(), b'\n');
    let decoded: T = decode_line(&line).unwrap();
    assert_eq!(&decoded, value);
}

fn sample_agent_state() -> AgentState {
    AgentState {
        status: AgentStatus::Blocked,
        agent: Some(AgentInfo {
            id: "claude".into(),
            name: "Claude Code".into(),
            version: Some("1.2.3".into()),
        }),
        task: Some("fix failing test".into()),
        exit_code: None,
    }
}

fn sample_pane(id: &str, is_self: bool, created: bool) -> PaneInfo {
    PaneInfo {
        pane_id: id.into(),
        title: Some(format!("pane {id}")),
        custom_title: (!is_self).then(|| "worker".into()),
        cwd: Some("D:/workspace/project".into()),
        agent: sample_agent_state(),
        is_self,
        created_by_caller: created,
        controllable: is_self || created,
    }
}

#[test]
fn agent_status_round_trips_snake_case() {
    let cases = [
        (AgentStatus::Starting, "starting"),
        (AgentStatus::Unknown, "unknown"),
        (AgentStatus::Working, "working"),
        (AgentStatus::Thinking, "thinking"),
        (AgentStatus::Waiting, "waiting"),
        (AgentStatus::Blocked, "blocked"),
        (AgentStatus::Idle, "idle"),
        (AgentStatus::Exited, "exited"),
        (AgentStatus::Error, "error"),
    ];
    for (status, wire) in cases {
        assert_eq!(serde_json::to_value(status).unwrap(), json!(wire));
        let decoded: AgentStatus = serde_json::from_value(json!(wire)).unwrap();
        assert_eq!(decoded, status);
        assert_eq!(status.as_str(), wire);
    }
    assert!(AgentStatus::Exited.is_terminal());
    assert!(AgentStatus::Error.is_terminal());
    assert!(!AgentStatus::Idle.is_terminal());
    assert_eq!(AgentStatus::default(), AgentStatus::Starting);
}

#[test]
fn agent_state_metadata_round_trips() {
    let full = sample_agent_state();
    round_trip(&full);
    let value = serde_json::to_value(&full).unwrap();
    assert_eq!(value["status"], "blocked");
    assert_eq!(value["agent"]["id"], "claude");
    assert_eq!(value["agent"]["version"], "1.2.3");
    assert_eq!(value["task"], "fix failing test");

    let shell = AgentState {
        status: AgentStatus::Starting,
        agent: None,
        task: None,
        exit_code: None,
    };
    round_trip(&shell);
    let value = serde_json::to_value(&shell).unwrap();
    let object = value.as_object().unwrap();
    assert!(!object.contains_key("agent"));
    assert!(!object.contains_key("task"));
    assert!(!object.contains_key("exit_code"));

    let exited = AgentState {
        status: AgentStatus::Exited,
        agent: None,
        task: None,
        exit_code: Some(2),
    };
    round_trip(&exited);
    assert_eq!(serde_json::to_value(&exited).unwrap()["exit_code"], 2);
}

#[test]
fn whoami_metadata_round_trips() {
    let result = WhoamiResult {
        pane_id: "pane-1".into(),
        tab_id: "tab-1".into(),
        workspace_id: "ws-1".into(),
        cwd: Some("D:/workspace/project".into()),
        title: Some("main".into()),
        agent: sample_agent_state(),
        host: HostInfo {
            kind: HostKind::Local,
            name: "workstation".into(),
        },
    };
    round_trip(&result);
    let envelope = Envelope::Response(Response::ok(3, ControlResult::Whoami(result.clone())));
    round_trip(&envelope);
    let value = serde_json::to_value(&envelope).unwrap();
    assert_eq!(value["type"], "response");
    assert_eq!(value["id"], 3);
    assert_eq!(value["result"]["command"], "whoami");
    assert_eq!(value["result"]["pane_id"], "pane-1");
    assert_eq!(value["result"]["workspace_id"], "ws-1");
    assert_eq!(value["result"]["host"]["kind"], "local");
    assert_eq!(value["result"]["agent"]["agent"]["name"], "Claude Code");

    for (kind, wire) in [
        (HostKind::Local, "local"),
        (HostKind::Ssh, "ssh"),
        (HostKind::Server, "server"),
    ] {
        assert_eq!(serde_json::to_value(kind).unwrap(), json!(wire));
    }
}

#[test]
fn list_metadata_round_trips() {
    let result = ListResult {
        workspace_id: "ws-1".into(),
        tabs: vec![
            TabInfo {
                tab_id: "tab-1".into(),
                title: "main".into(),
                active: true,
                created_by_caller: false,
                panes: vec![
                    sample_pane("pane-1", true, false),
                    sample_pane("pane-2", false, true),
                ],
            },
            TabInfo {
                tab_id: "tab-2".into(),
                title: "review".into(),
                active: false,
                created_by_caller: true,
                panes: vec![sample_pane("pane-3", false, false)],
            },
        ],
    };
    round_trip(&result);
    let envelope = Envelope::Response(Response::ok(4, ControlResult::List(result)));
    round_trip(&envelope);
    let value = serde_json::to_value(&envelope).unwrap();
    let tabs = value["result"]["tabs"].as_array().unwrap();
    assert_eq!(tabs.len(), 2);
    assert_eq!(tabs[0]["panes"][0]["is_self"], true);
    assert_eq!(tabs[0]["panes"][0]["controllable"], true);
    assert_eq!(tabs[0]["panes"][1]["created_by_caller"], true);
    assert_eq!(tabs[1]["panes"][0]["controllable"], false);
    assert_eq!(tabs[1]["created_by_caller"], true);
}

#[test]
fn split_params_round_trip_and_defaults() {
    let full = SplitParams {
        direction: SplitDirection::Row,
        pane_id: Some("pane-2".into()),
        cwd: Some("D:/workspace/project".into()),
        cmd: Some("codex".into()),
        title: Some("worker".into()),
        ratio: Some(0.5),
        no_focus: true,
    };
    let envelope = request(10, ControlCommand::Split(full.clone()));
    round_trip(&envelope);
    let value = serde_json::to_value(&envelope).unwrap();
    assert_eq!(value["type"], "request");
    assert_eq!(value["id"], 10);
    assert_eq!(value["command"], "split");
    assert_eq!(value["direction"], "row");
    assert_eq!(value["no_focus"], true);

    let minimal: Envelope =
        decode_line(br#"{"type":"request","id":11,"command":"split","direction":"column"}"#)
            .unwrap();
    let Envelope::Request(Request {
        id: 11,
        command: ControlCommand::Split(params),
    }) = minimal
    else {
        panic!("expected split request");
    };
    assert_eq!(params.direction, SplitDirection::Column);
    assert_eq!(params.pane_id, None);
    assert_eq!(params.cwd, None);
    assert_eq!(params.cmd, None);
    assert_eq!(params.title, None);
    assert_eq!(params.ratio, None);
    assert!(!params.no_focus);
    let value = serde_json::to_value(ControlCommand::Split(params)).unwrap();
    assert_eq!(value, json!({"command": "split", "direction": "column"}));

    let result = SplitResult {
        pane_id: "pane-3".into(),
        tab_id: "tab-1".into(),
    };
    round_trip(&result);
}

#[test]
fn new_tab_round_trips_and_omits_defaults() {
    let full = NewTabParams {
        title: Some("agents".into()),
        cwd: Some("D:/workspace/project".into()),
        cmd: Some("claude".into()),
        no_focus: true,
    };
    let envelope = request(20, ControlCommand::NewTab(full));
    round_trip(&envelope);
    let value = serde_json::to_value(&envelope).unwrap();
    assert_eq!(value["command"], "new-tab");
    assert_eq!(value["no_focus"], true);

    let minimal: Envelope =
        decode_line(br#"{"type":"request","id":21,"command":"new-tab"}"#).unwrap();
    let Envelope::Request(Request {
        command: ControlCommand::NewTab(params),
        ..
    }) = minimal
    else {
        panic!("expected new-tab request");
    };
    assert_eq!(params.title, None);
    assert_eq!(params.cwd, None);
    assert_eq!(params.cmd, None);
    assert!(!params.no_focus);
    assert_eq!(
        serde_json::to_value(ControlCommand::NewTab(params)).unwrap(),
        json!({"command": "new-tab"})
    );

    let result = NewTabResult {
        tab_id: "tab-2".into(),
        pane_id: "pane-4".into(),
    };
    round_trip(&result);
}

#[test]
fn rename_pane_and_tab_round_trip() {
    let pane = RenamePaneParams {
        pane_id: Some("pane-2".into()),
        title: "builder".into(),
    };
    round_trip(&request(30, ControlCommand::RenamePane(pane)));
    let default_pane: Envelope =
        decode_line(br#"{"type":"request","id":31,"command":"rename-pane","title":"self"}"#)
            .unwrap();
    assert_eq!(
        default_pane,
        request(
            31,
            ControlCommand::RenamePane(RenamePaneParams {
                pane_id: None,
                title: "self".into(),
            })
        )
    );
    round_trip(&RenamePaneResult {
        pane_id: "pane-2".into(),
        title: "builder".into(),
    });

    let tab = RenameTabParams {
        tab_id: Some("tab-2".into()),
        title: "review".into(),
    };
    round_trip(&request(32, ControlCommand::RenameTab(tab)));
    let default_tab: Envelope =
        decode_line(br#"{"type":"request","id":33,"command":"rename-tab","title":"mine"}"#)
            .unwrap();
    let Envelope::Request(Request {
        command: ControlCommand::RenameTab(params),
        ..
    }) = default_tab
    else {
        panic!("expected rename-tab request");
    };
    assert!(params.tab_id.is_none());
    assert_eq!(params.title, "mine");
    round_trip(&RenameTabResult {
        tab_id: "tab-2".into(),
        title: "review".into(),
    });
}

#[test]
fn send_defaults_to_enter_and_no_enter_round_trips() {
    let default_send: Envelope =
        decode_line(br#"{"type":"request","id":40,"command":"send","text":"ls"}"#).unwrap();
    let Envelope::Request(Request {
        command: ControlCommand::Send(params),
        ..
    }) = default_send
    else {
        panic!("expected send request");
    };
    assert_eq!(params.pane_id, None);
    assert_eq!(params.text, "ls");
    assert!(params.enter);
    let value = serde_json::to_value(ControlCommand::Send(params)).unwrap();
    assert_eq!(value, json!({"command": "send", "text": "ls"}));
    assert!(!value.to_string().contains("\"enter\""));

    let no_enter = SendParams {
        pane_id: Some("pane-2".into()),
        text: "partial".into(),
        enter: false,
    };
    let envelope = request(41, ControlCommand::Send(no_enter));
    round_trip(&envelope);
    let value = serde_json::to_value(&envelope).unwrap();
    assert_eq!(value["enter"], false);
    assert_eq!(value["pane_id"], "pane-2");

    round_trip(&SendResult {
        pane_id: "pane-2".into(),
        bytes: 8,
    });
}

#[test]
fn capture_kill_and_focus_round_trip() {
    let capture = request(
        50,
        ControlCommand::Capture(CaptureParams {
            pane_id: Some("pane-2".into()),
        }),
    );
    round_trip(&capture);
    round_trip(&CaptureResult {
        pane_id: "pane-2".into(),
        text: "done\n$ ".into(),
    });
    assert_eq!(
        decode_line::<Envelope>(br#"{"type":"request","id":51,"command":"capture"}"#).unwrap(),
        request(51, ControlCommand::Capture(CaptureParams { pane_id: None }))
    );

    round_trip(&request(
        52,
        ControlCommand::Kill(KillParams {
            pane_id: Some("pane-2".into()),
        }),
    ));
    round_trip(&KillResult {
        pane_id: "pane-2".into(),
        killed: true,
    });

    round_trip(&request(
        53,
        ControlCommand::Focus(FocusParams {
            pane_id: Some("pane-1".into()),
        }),
    ));
    assert_eq!(
        decode_line::<Envelope>(br#"{"type":"request","id":54,"command":"focus"}"#).unwrap(),
        request(54, ControlCommand::Focus(FocusParams { pane_id: None }))
    );
    round_trip(&FocusResult {
        pane_id: "pane-1".into(),
        tab_id: "tab-1".into(),
    });
}

#[test]
fn wait_conditions_and_timeout_round_trip() {
    let conditions = [
        (WaitCondition::AgentIdle, json!({"kind": "agent-idle"})),
        (WaitCondition::Exit, json!({"kind": "exit"})),
        (
            WaitCondition::Pattern {
                pattern: "READY".into(),
            },
            json!({"kind": "pattern", "pattern": "READY"}),
        ),
    ];
    for (condition, wire) in &conditions {
        assert_eq!(&serde_json::to_value(condition).unwrap(), wire);
        round_trip(condition);
    }

    let default_wait: Envelope = decode_line(
        br#"{"type":"request","id":60,"command":"wait","condition":{"kind":"agent-idle"}}"#,
    )
    .unwrap();
    let Envelope::Request(Request {
        command: ControlCommand::Wait(params),
        ..
    }) = default_wait
    else {
        panic!("expected wait request");
    };
    assert_eq!(params.pane_id, None);
    assert_eq!(params.condition, WaitCondition::AgentIdle);
    assert_eq!(params.timeout_ms, DEFAULT_WAIT_TIMEOUT_MS);
    let value = serde_json::to_value(ControlCommand::Wait(params)).unwrap();
    assert!(!value.to_string().contains("timeout_ms"));

    let explicit = WaitParams {
        pane_id: Some("pane-2".into()),
        condition: WaitCondition::Pattern {
            pattern: "error".into(),
        },
        timeout_ms: 1_500,
    };
    round_trip(&request(61, ControlCommand::Wait(explicit)));
    let value = serde_json::to_value(request(
        62,
        ControlCommand::Wait(WaitParams {
            pane_id: None,
            condition: WaitCondition::Exit,
            timeout_ms: 2_500,
        }),
    ))
    .unwrap();
    assert_eq!(value["timeout_ms"], 2_500);

    for condition in conditions.into_iter().map(|(condition, _)| condition) {
        round_trip(&WaitResult {
            pane_id: "pane-2".into(),
            condition,
            exit_code: Some(0),
            agent_status: Some(AgentStatus::Idle),
            captured: Some("READY".into()),
        });
    }
}

#[test]
fn every_command_round_trips_through_envelopes() {
    let split = SplitParams {
        direction: SplitDirection::Row,
        pane_id: None,
        cwd: None,
        cmd: None,
        title: None,
        ratio: Some(0.25),
        no_focus: false,
    };
    let commands = vec![
        (
            "whoami",
            ControlCommand::Whoami,
            ControlResult::Whoami(WhoamiResult {
                pane_id: "p1".into(),
                tab_id: "t1".into(),
                workspace_id: "w1".into(),
                cwd: None,
                title: None,
                agent: AgentState::default(),
                host: HostInfo {
                    kind: HostKind::Local,
                    name: "host".into(),
                },
            }),
        ),
        (
            "list",
            ControlCommand::List,
            ControlResult::List(ListResult {
                workspace_id: "w1".into(),
                tabs: Vec::new(),
            }),
        ),
        (
            "split",
            ControlCommand::Split(split),
            ControlResult::Split(SplitResult {
                pane_id: "p2".into(),
                tab_id: "t1".into(),
            }),
        ),
        (
            "new-tab",
            ControlCommand::NewTab(NewTabParams {
                title: None,
                cwd: None,
                cmd: None,
                no_focus: true,
            }),
            ControlResult::NewTab(NewTabResult {
                tab_id: "t2".into(),
                pane_id: "p3".into(),
            }),
        ),
        (
            "rename-pane",
            ControlCommand::RenamePane(RenamePaneParams {
                pane_id: None,
                title: "a".into(),
            }),
            ControlResult::RenamePane(RenamePaneResult {
                pane_id: "p2".into(),
                title: "a".into(),
            }),
        ),
        (
            "rename-tab",
            ControlCommand::RenameTab(RenameTabParams {
                tab_id: None,
                title: "b".into(),
            }),
            ControlResult::RenameTab(RenameTabResult {
                tab_id: "t1".into(),
                title: "b".into(),
            }),
        ),
        (
            "send",
            ControlCommand::Send(SendParams {
                pane_id: None,
                text: "hi".into(),
                enter: true,
            }),
            ControlResult::Send(SendResult {
                pane_id: "p1".into(),
                bytes: 3,
            }),
        ),
        (
            "capture",
            ControlCommand::Capture(CaptureParams { pane_id: None }),
            ControlResult::Capture(CaptureResult {
                pane_id: "p1".into(),
                text: "screen".into(),
            }),
        ),
        (
            "wait",
            ControlCommand::Wait(WaitParams {
                pane_id: None,
                condition: WaitCondition::Exit,
                timeout_ms: DEFAULT_WAIT_TIMEOUT_MS,
            }),
            ControlResult::Wait(WaitResult {
                pane_id: "p1".into(),
                condition: WaitCondition::Exit,
                exit_code: Some(0),
                agent_status: None,
                captured: None,
            }),
        ),
        (
            "kill",
            ControlCommand::Kill(KillParams { pane_id: None }),
            ControlResult::Kill(KillResult {
                pane_id: "p1".into(),
                killed: false,
            }),
        ),
        (
            "focus",
            ControlCommand::Focus(FocusParams { pane_id: None }),
            ControlResult::Focus(FocusResult {
                pane_id: "p1".into(),
                tab_id: "t1".into(),
            }),
        ),
    ];
    assert_eq!(commands.len(), 11);
    for (index, (name, command, result)) in commands.into_iter().enumerate() {
        let id = index as u64 + 1;
        let req = request(id, command);
        round_trip(&req);
        let req_value = serde_json::to_value(&req).unwrap();
        assert_eq!(req_value["type"], "request");
        assert_eq!(req_value["command"], name);

        let resp = Envelope::Response(Response::ok(id, result));
        round_trip(&resp);
        let resp_value = serde_json::to_value(&resp).unwrap();
        assert_eq!(resp_value["type"], "response");
        assert_eq!(resp_value["result"]["command"], name);
        let Envelope::Response(response) = &resp else {
            unreachable!();
        };
        assert_eq!(response.result.as_ref().unwrap().command_name(), name);
        assert_eq!(resp_value["result"]["command"], name);
    }
}

#[test]
fn response_helpers_omit_absent_fields() {
    let ok = Response::ok(
        1,
        ControlResult::Focus(FocusResult {
            pane_id: "p".into(),
            tab_id: "t".into(),
        }),
    );
    assert!(ok.is_ok());
    assert!(!ok.is_err());
    let value = serde_json::to_value(&ok).unwrap();
    assert!(value.get("result").is_some());
    assert!(value.get("error").is_none());

    let err = Response::err(
        2,
        ControlError::new(
            ControlErrorCode::PermissionDenied,
            "pane belongs to another agent",
        ),
    );
    assert!(err.is_err());
    assert!(!err.is_ok());
    let value = serde_json::to_value(&err).unwrap();
    assert!(value.get("result").is_none());
    assert_eq!(value["error"]["code"], "permission_denied");
    assert_eq!(value["error"]["message"], "pane belongs to another agent");
    round_trip(&Envelope::Response(err));
}

#[test]
fn error_codes_and_unsupported_serialize_stably() {
    let codes = [
        (ControlErrorCode::InvalidRequest, "invalid_request"),
        (ControlErrorCode::NotFound, "not_found"),
        (ControlErrorCode::PermissionDenied, "permission_denied"),
        (ControlErrorCode::Unsupported, "unsupported"),
        (ControlErrorCode::Timeout, "timeout"),
        (ControlErrorCode::Internal, "internal"),
    ];
    for (code, wire) in codes {
        assert_eq!(serde_json::to_value(code).unwrap(), json!(wire));
        assert_eq!(code.as_str(), wire);
        assert_eq!(code.to_string(), wire);
    }

    let unsupported = ControlError::unsupported("remote panes are not supported yet");
    assert_eq!(unsupported.code, ControlErrorCode::Unsupported);
    assert_eq!(
        unsupported.to_string(),
        "unsupported: remote panes are not supported yet"
    );
    let envelope = Envelope::Response(Response::err(8, unsupported.clone()));
    round_trip(&envelope);
    let value = serde_json::to_value(&envelope).unwrap();
    assert_eq!(value["error"]["code"], "unsupported");
    assert_eq!(
        value["error"]["message"],
        "remote panes are not supported yet"
    );

    let boxed: Box<dyn std::error::Error> = Box::new(unsupported);
    assert_eq!(
        boxed.to_string(),
        "unsupported: remote panes are not supported yet"
    );
}

#[test]
fn event_envelope_round_trips() {
    let event = Event::new(
        7,
        "pane.changed",
        json!({"pane_id": "p1", "title": "worker"}),
    );
    let envelope = Envelope::Event(event);
    round_trip(&envelope);
    let value = serde_json::to_value(&envelope).unwrap();
    assert_eq!(value["type"], "event");
    assert_eq!(value["seq"], 7);
    assert_eq!(value["topic"], "pane.changed");
    assert_eq!(value["payload"]["pane_id"], "p1");

    let default_payload: Envelope =
        decode_line(br#"{"type":"event","seq":1,"topic":"tick"}"#).unwrap();
    assert_eq!(
        default_payload,
        Envelope::Event(Event {
            seq: 1,
            topic: "tick".into(),
            payload: serde_json::Value::Null,
        })
    );
}

#[test]
fn unknown_and_invalid_requests_are_rejected() {
    let cases = [
        (
            br#"{"type":"request","id":1,"command":"teleport"}"#.as_slice(),
            "unknown command",
        ),
        (
            br#"{"type":"request","id":1,"command":"split","direction":"diagonal"}"#.as_slice(),
            "invalid split direction",
        ),
        (
            br#"{"type":"request","command":"whoami"}"#.as_slice(),
            "missing id",
        ),
        (
            br#"{"type":"request","id":"one","command":"whoami"}"#.as_slice(),
            "string id",
        ),
        (
            br#"{"type":"request","id":1,"command":"split","direction":"row","bogus":true}"#
                .as_slice(),
            "unknown parameter",
        ),
        (
            br#"{"type":"request","id":1,"command":"wait"}"#.as_slice(),
            "missing wait condition",
        ),
        (
            br#"{"type":"request","id":1,"command":"wait","condition":{"kind":"forever"}}"#
                .as_slice(),
            "unknown wait condition",
        ),
        (
            br#"{"type":"request","id":1,"command":"wait","condition":{"kind":"pattern"}}"#
                .as_slice(),
            "pattern without value",
        ),
        (
            br#"{"type":"telemetry","id":1}"#.as_slice(),
            "unknown envelope type",
        ),
        (
            br#"{"type":"response","id":1,"result":{"command":"whoami","pane_id":"p"}}"#.as_slice(),
            "whoami result missing fields",
        ),
    ];
    for (line, label) in cases {
        let error = decode_line::<Envelope>(line).unwrap_err();
        assert!(
            matches!(error, CodecError::TypeMismatch(_)),
            "{label}: expected TypeMismatch, got {error:?}"
        );
    }

    let error = decode_line::<Envelope>(b"not json").unwrap_err();
    assert!(matches!(error, CodecError::InvalidJson(_)), "{error:?}");

    let error = decode_line::<Envelope>(br#"{"type":"request","id":1"#).unwrap_err();
    assert!(matches!(error, CodecError::Eof(_)), "{error:?}");

    let error = decode_line::<Envelope>(br#"{"type":"request","id":1,"command":"whoami"} tail"#)
        .unwrap_err();
    assert!(matches!(error, CodecError::InvalidJson(_)), "{error:?}");
}

#[test]
fn ndjson_batch_round_trips() {
    let messages = vec![
        request(1, ControlCommand::Whoami),
        Envelope::Response(Response::ok(
            1,
            ControlResult::Whoami(WhoamiResult {
                pane_id: "p1".into(),
                tab_id: "t1".into(),
                workspace_id: "w1".into(),
                cwd: None,
                title: None,
                agent: AgentState::default(),
                host: HostInfo {
                    kind: HostKind::Local,
                    name: "host".into(),
                },
            }),
        )),
        Envelope::Response(Response::err(
            2,
            ControlError::new(ControlErrorCode::NotFound, "no such pane"),
        )),
        Envelope::Event(Event::new(
            5,
            "workspace.changed",
            json!({"workspace_id": "w1"}),
        )),
    ];
    let mut wire = Vec::new();
    for message in &messages {
        write_line(&mut wire, message).unwrap();
    }
    let newlines = wire.iter().filter(|&&byte| byte == b'\n').count();
    assert_eq!(newlines, messages.len());
    assert_eq!(wire.last(), Some(&b'\n'));
    for chunk in wire.split(|&byte| byte == b'\n') {
        assert!(!chunk.contains(&b'\r'));
        assert!(chunk.is_empty() || chunk.starts_with(b"{"));
    }

    let mut reader = Cursor::new(wire);
    for expected in &messages {
        let decoded: Envelope = read_message(&mut reader).unwrap().unwrap();
        assert_eq!(&decoded, expected);
    }
    assert!(read_message::<_, Envelope>(&mut reader).unwrap().is_none());
}

#[test]
fn ndjson_skips_blank_lines_and_rejects_blank_single_line() {
    let mut input = Vec::new();
    input.extend_from_slice(b"\n\r\n   \n");
    input.extend_from_slice(&encode_line(&request(1, ControlCommand::Whoami)).unwrap());
    input.extend_from_slice(b"\n\t \n");
    input.extend_from_slice(&encode_line(&request(2, ControlCommand::List)).unwrap());
    input.extend_from_slice(b"\n  \n");
    let mut reader = Cursor::new(input);
    assert_eq!(
        read_message::<_, Envelope>(&mut reader).unwrap().unwrap(),
        request(1, ControlCommand::Whoami)
    );
    assert_eq!(
        read_message::<_, Envelope>(&mut reader).unwrap().unwrap(),
        request(2, ControlCommand::List)
    );
    assert!(read_message::<_, Envelope>(&mut reader).unwrap().is_none());

    let mut only_blanks = Cursor::new(b"\n  \r\n\t\n".to_vec());
    assert!(read_line(&mut only_blanks).unwrap().is_none());
    assert!(matches!(
        decode_line::<Envelope>(b""),
        Err(CodecError::EmptyLine)
    ));
    assert!(matches!(
        decode_line::<Envelope>(b" \t "),
        Err(CodecError::EmptyLine)
    ));
    assert!(matches!(
        decode_line::<Envelope>(b"  \r\n"),
        Err(CodecError::EmptyLine)
    ));
}

#[test]
fn ndjson_malformed_and_multiline_lines_are_rejected() {
    let mut input = Vec::new();
    input.extend_from_slice(b"{not-json}\n");
    input.extend_from_slice(&encode_line(&request(9, ControlCommand::Whoami)).unwrap());
    input.extend_from_slice(b"{\"type\":\"request\",\"id\":10");
    let mut reader = Cursor::new(input);
    assert!(matches!(
        read_message::<_, Envelope>(&mut reader),
        Err(CodecError::InvalidJson(_))
    ));
    assert_eq!(
        read_message::<_, Envelope>(&mut reader).unwrap().unwrap(),
        request(9, ControlCommand::Whoami)
    );
    assert!(matches!(
        read_message::<_, Envelope>(&mut reader),
        Err(CodecError::Eof(_))
    ));

    let multiline = b"{\"type\":\"request\",\n\"id\":1,\"command\":\"whoami\"}";
    assert!(matches!(
        decode_line::<Envelope>(multiline),
        Err(CodecError::InvalidJson(_))
    ));
    let double_terminated = format!(
        "{}\n",
        String::from_utf8(encode_line(&request(1, ControlCommand::Whoami)).unwrap()).unwrap()
    );
    assert!(matches!(
        decode_line::<Envelope>(double_terminated.as_bytes()),
        Err(CodecError::InvalidJson(_))
    ));
}

#[test]
fn ndjson_overlong_lines_are_rejected_and_drained() {
    let mut input = vec![b'x'; MAX_LINE_LEN + 17];
    input.push(b'\n');
    input.extend_from_slice(
        &encode_line(&request(
            4,
            ControlCommand::Focus(FocusParams { pane_id: None }),
        ))
        .unwrap(),
    );

    let mut reader = Cursor::new(input);
    let error = read_message::<_, Envelope>(&mut reader).unwrap_err();
    assert!(
        matches!(error, CodecError::LineTooLong { limit } if limit == MAX_LINE_LEN),
        "{error:?}"
    );
    assert_eq!(
        read_message::<_, Envelope>(&mut reader).unwrap().unwrap(),
        request(4, ControlCommand::Focus(FocusParams { pane_id: None }))
    );
    assert!(read_message::<_, Envelope>(&mut reader).unwrap().is_none());

    let oversized = request(
        5,
        ControlCommand::Send(SendParams {
            pane_id: None,
            text: "x".repeat(MAX_LINE_LEN),
            enter: true,
        }),
    );
    let error = encode_line(&oversized).unwrap_err();
    assert!(
        matches!(error, CodecError::LineTooLong { limit } if limit == MAX_LINE_LEN),
        "{error:?}"
    );

    let mut unterminated = Cursor::new(vec![b'y'; MAX_LINE_LEN + 1]);
    assert!(matches!(
        read_line(&mut unterminated),
        Err(CodecError::LineTooLong { .. })
    ));

    let exact_crlf = {
        let mut bytes = vec![b'z'; MAX_LINE_LEN];
        bytes.extend_from_slice(b"\r\n");
        bytes
    };
    let mut reader = Cursor::new(exact_crlf);
    let line = read_line(&mut reader).unwrap().unwrap();
    assert_eq!(line.len(), MAX_LINE_LEN);
}

#[test]
fn ndjson_encode_escapes_newlines_into_a_single_line() {
    let envelope = request(
        6,
        ControlCommand::Send(SendParams {
            pane_id: Some("pane-2".into()),
            text: "line one\nline two\r\nline three".into(),
            enter: false,
        }),
    );
    let line = encode_line(&envelope).unwrap();
    assert_eq!(line.last(), Some(&b'\n'));
    assert_eq!(line.iter().filter(|&&byte| byte == b'\n').count(), 1);
    assert!(!line[..line.len() - 1].contains(&b'\r'));
    let text = String::from_utf8(line.clone()).unwrap();
    assert!(text.contains("line one\\nline two\\r\\nline three"));
    assert_eq!(decode_line::<Envelope>(&line).unwrap(), envelope);
}

#[test]
fn ndjson_io_and_flush_errors_are_distinct() {
    struct FailingReader;

    impl Read for FailingReader {
        fn read(&mut self, _buf: &mut [u8]) -> io::Result<usize> {
            Err(io::Error::other("read failed"))
        }
    }

    impl BufRead for FailingReader {
        fn fill_buf(&mut self) -> io::Result<&[u8]> {
            Err(io::Error::other("read failed"))
        }

        fn consume(&mut self, _amount: usize) {}
    }

    let mut reader = FailingReader;
    assert!(matches!(read_line(&mut reader), Err(CodecError::Io(_))));

    struct FailingWriter;

    impl Write for FailingWriter {
        fn write(&mut self, _buf: &[u8]) -> io::Result<usize> {
            Err(io::Error::other("write failed"))
        }

        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    let mut writer = FailingWriter;
    assert!(matches!(
        write_line(&mut writer, &request(1, ControlCommand::Whoami)),
        Err(CodecError::Io(_))
    ));

    struct FlushFailingWriter(Vec<u8>);

    impl Write for FlushFailingWriter {
        fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
            self.0.extend_from_slice(buf);
            Ok(buf.len())
        }

        fn flush(&mut self) -> io::Result<()> {
            Err(io::Error::other("flush failed"))
        }
    }

    let mut writer = FlushFailingWriter(Vec::new());
    assert!(matches!(
        write_line(&mut writer, &request(1, ControlCommand::Whoami)),
        Err(CodecError::Io(_))
    ));
    assert!(writer.0.ends_with(b"\n"));
}

#[test]
fn protocol_types_are_send_and_sync() {
    fn assert_send_sync<T: Send + Sync>() {}

    assert_send_sync::<AgentStatus>();
    assert_send_sync::<AgentInfo>();
    assert_send_sync::<AgentState>();
    assert_send_sync::<ControlErrorCode>();
    assert_send_sync::<ControlError>();
    assert_send_sync::<ControlCommand>();
    assert_send_sync::<ControlResult>();
    assert_send_sync::<Request>();
    assert_send_sync::<Response>();
    assert_send_sync::<Event>();
    assert_send_sync::<Envelope>();
    assert_send_sync::<CodecError>();
    assert_send_sync::<WhoamiResult>();
    assert_send_sync::<ListResult>();
    assert_send_sync::<SplitParams>();
    assert_send_sync::<WaitParams>();
    assert_send_sync::<CaptureResult>();
}
