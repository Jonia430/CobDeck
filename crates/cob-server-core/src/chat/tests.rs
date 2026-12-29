use super::*;
use protocol::{Protocol, Output};
use cob_server_protocol::ChatEvent as Event;
use serde_json::{Value, json};

fn take(protocol:&mut Protocol) -> (Vec<Value>,Vec<Event>) {
    let (mut writes,mut events) = (Vec::new(),Vec::new());
    for out in protocol.drain() {
        match out { Output::Write(v)=>writes.push(v), Output::Emit(e)=>events.push(e) }
    }
    (writes,events)
}

mod account {
    use super::*;
    use cob_server_protocol::{ChatAccountIssue as Issue, ChatAccountUsage, ChatRateWindow};

    fn connected() -> Protocol {
        let mut p = Protocol::new(Driver::Codex, "/work".into(), None);
        p.receive(&json!({"id":2,"result":{"thread":{"id":"session"}}})).unwrap();
        take(&mut p);
        p
    }

    fn request_id(p: &mut Protocol, method: &str) -> Value {
        let (writes, _) = take(p);
        assert_eq!(writes.len(), 1);
        assert_eq!(writes[0]["method"], method);
        if method == "account/rateLimits/read" {
            assert_eq!(writes[0]["params"]["threadId"], "session");
        }
        writes[0]["id"].clone()
    }

    fn usage(p: &mut Protocol) -> ChatAccountUsage {
        let (writes, mut events) = take(p);
        assert!(writes.is_empty());
        assert_eq!(events.len(), 1);
        let event = events.pop().unwrap();
        let bytes = serde_json::to_string(&event).unwrap();
        assert!(!bytes.contains("private"));
        assert_eq!(serde_json::from_str::<Event>(&bytes).unwrap(), event);
        let Event::AccountUsage { usage } = event else { panic!("Expected a usage report") };
        usage
    }

    #[test]
    fn codex_usage_waits_for_thread_coalesces_and_maps_reversed_windows() {
        let mut p = Protocol::new(Driver::Codex, "/work".into(), None);
        take(&mut p);
        p.input(ChatInput::AccountUsage).unwrap();
        assert!(take(&mut p).0.is_empty());
        p.receive(&json!({"id":2,"result":{"thread":{"id":"session"}}})).unwrap();
        let id = request_id(&mut p, "account/read");
        p.input(ChatInput::AccountUsage).unwrap();
        p.receive(&json!({"id":id,"result":{"account":{
            "type":"chatgpt","planType":"plus","email":"private@example.org"
        }}})).unwrap();
        let limits = request_id(&mut p, "account/rateLimits/read");
        p.receive(&json!({"id":limits,"result":{
            "accountId":"private",
            "rateLimits":{"limitId":"review","primary":{"usedPercent":95}},
            "rateLimitsByLimitId":{"codex":{
                "primary":{"usedPercent":25,"windowDurationMins":10079,"resetsAt":1797366241},
                "secondary":{"usedPercent":42,"windowDurationMins":301},
                "credits":{"hasCredits":true,"balance":"12.50"}
            }}
        }})).unwrap();
        let report = usage(&mut p);
        assert_eq!(report.plan.as_deref(), Some("plus"));
        assert_eq!(report.credits.as_deref(), Some("12.5"));
        assert_eq!(report.issue, None);
        assert_eq!(report.windows, [
            ChatRateWindow { minutes: 300, remaining_percent: 58, resets_at: None },
            ChatRateWindow { minutes: 10080, remaining_percent: 75, resets_at: Some(1797366241) },
        ]);
    }

    #[test]
    fn codex_usage_skips_rate_limits_when_not_signed_in_with_chatgpt() {
        let mut p = connected();
        for (account, issue) in [
            (json!({"type":"apiKey"}), Issue::ApiKey),
            (Value::Null, Issue::SignedOut),
            (json!({"type":"gcp"}), Issue::Unsupported),
        ] {
            p.input(ChatInput::AccountUsage).unwrap();
            let id = request_id(&mut p, "account/read");
            p.receive(&json!({"id":id,"result":{"account":account}})).unwrap();
            assert_eq!(usage(&mut p).issue, Some(issue));
        }
    }

    #[test]
    fn codex_usage_failures_and_late_replies_do_not_interrupt_turns() {
        let mut p = connected();
        p.input(ChatInput::Prompt { text: "go".into() }).unwrap();
        request_id(&mut p, "turn/start");
        p.input(ChatInput::AccountUsage).unwrap();
        let expired = request_id(&mut p, "account/read");
        p.expire_account_read(Instant::now() + Duration::from_secs(11));
        assert_eq!(usage(&mut p).issue, Some(Issue::TimedOut));
        p.input(ChatInput::AccountUsage).unwrap();
        let id = request_id(&mut p, "account/read");
        assert_ne!(expired, id);
        p.receive(&json!({"id":expired,"error":{"message":"private"}})).unwrap();
        assert!(take(&mut p).1.is_empty());
        p.receive(&json!({"id":id,"result":{"account":{"type":"chatgpt","planType":"pro"}}})).unwrap();
        let limits = request_id(&mut p, "account/rateLimits/read");
        p.receive(&json!({"id":limits,"error":{"message":"private"}})).unwrap();
        let report = usage(&mut p);
        assert_eq!(report.issue, Some(Issue::Unavailable));
        assert_eq!(report.plan.as_deref(), Some("pro"));
        p.receive(&json!({"method":"item/agentMessage/delta","params":{"delta":"still working"}})).unwrap();
        assert_eq!(take(&mut p).1, [Event::Text { text: "still working".into() }]);
    }
}

#[test]
fn codex_long_command_preserves_every_byte_and_only_approves_once() {
    let mut p = Protocol::new(Driver::Codex, "/work".into(), None);
    let params = json!({"command":"echo 你好\n".repeat(9000) + "END", "cwd":"/work"});
    p.receive(&json!({"id":42, "method":"item/commandExecution/requestApproval",
        "params":params})).unwrap();
    let (_, events) = take(&mut p);
    let Event::Permission { ticket, detail, can_allow, .. } = events.last().unwrap() else { panic!() };
    assert!(*can_allow);
    assert_eq!(serde_json::from_str::<Value>(detail).unwrap(), params);
    for _ in 0..2 {
        p.input(ChatInput::Permission { ticket:*ticket, allow:true }).unwrap();
    }
    let writes = take(&mut p).0;
    assert_eq!(writes.len(), 1);
    assert_eq!(writes[0]["result"]["decision"], "accept");
}

#[test]
fn oversized_permission_stays_deny_only() {
    let mut p = Protocol::new(Driver::Codex, "/work".into(), None);
    p.receive(&json!({"id":43, "method":"item/commandExecution/requestApproval",
        "params":{"command":"a".repeat(1024 * 1024)}})).unwrap();
    let (_, events) = take(&mut p);
    assert!(matches!(events.last(), Some(Event::Permission {can_allow:false, ..})));
}

#[test]
fn acp_negotiates_then_prompts_and_only_approves_once() {
    let mut p = Protocol::new(Driver::Acp(&[]),"/work".into(),None);
    let prompt = "你好\n\"$(touch sentinel)\"";
    p.input(ChatInput::Prompt{text:prompt.into()}).unwrap();
    assert_eq!(take(&mut p).0[0]["method"],"initialize");
    p.receive(&json!({"id":1,"result":{"protocolVersion":1}})).unwrap();
    let requests = take(&mut p).0;
    assert_eq!(requests[0]["method"],"session/new");
    assert_eq!(requests[0]["params"]["cwd"],"/work");
    p.receive(&json!({"id":2,"result":{"sessionId":"s1","models":{"availableModels":[{"modelId":"m","name":"Model"}]}}})).unwrap();
    let (requests,events) = take(&mut p);
    assert!(matches!(&events[0], Event::Models{choices} if choices.len()==1));
    assert_eq!(requests[0]["params"]["prompt"][0]["text"],prompt);
    p.receive(&json!({"method":"session/update","params":{"sessionId":"s1","update":{"sessionUpdate":"agent_message_chunk","content":{"type":"text","text":"a"}}}})).unwrap();
    p.receive(&json!({"method":"session/request_permission","id":"approve","params":{"toolCall":{"title":"Edit","rawInput":{"file":"main.rs"}},"options":[
        {"kind":"allow_always","optionId":"always"},{"kind":"allow_once","optionId":"once"}]}})).unwrap();
    let (requests,events) = take(&mut p);
    assert!(requests.is_empty());
    assert_eq!(events[0],Event::Text{text:"a".into()});
    let Event::Permission{ticket,can_allow:true,..}=events[1] else {panic!()};
    p.input(ChatInput::Permission{ticket,allow:true}).unwrap();
    p.input(ChatInput::Permission{ticket,allow:true}).unwrap();
    let requests = take(&mut p).0;
    assert_eq!(requests.len(),1);
    assert_eq!(requests[0]["result"]["outcome"]["optionId"],"once");
    p.input(ChatInput::Cancel).unwrap();
    assert_eq!(take(&mut p).0[0]["method"],"session/cancel");
    p.receive(&json!({"id":3,"result":{"stopReason":"cancelled"}})).unwrap();
    assert_eq!(take(&mut p).1,vec![Event::Finished{cancelled:true}]);
}

#[test]
fn acp_resume_never_silently_loses_history_or_replays_it_as_new_output() {
    let mut p=Protocol::new(Driver::Acp(&[]),"/work".into(),Some("prior".into()));
    assert!(p.receive(&json!({"id":1,"result":{"protocolVersion":1}})).is_err());
    p.receive(&json!({"id":1,"result":{"protocolVersion":1,"agentCapabilities":{"loadSession":true}}})).unwrap();
    assert_eq!(take(&mut p).0[1]["method"],"session/load");
    p.receive(&json!({"method":"session/update","params":{"sessionId":"prior","update":{"sessionUpdate":"agent_message_chunk","content":{"text":"old"}}}})).unwrap();
    p.receive(&json!({"id":2,"result":{}})).unwrap();
    assert!(matches!(&take(&mut p).1[..], [Event::Ready{session:Some(s),..}] if s=="prior"));
}

#[test]
fn codex_late_events_cannot_append_to_or_finish_a_different_turn() {
    let mut p = Protocol::new(Driver::Codex, "/work".into(), None);
    p.receive(&json!({"id":2,"result":{"thread":{"id":"same"}}})).unwrap();
    p.input(ChatInput::Prompt { text: "go".into() }).unwrap();
    p.receive(&json!({"method":"turn/started","params":{"threadId":"same","turn":{"id":"new"}}})).unwrap();
    take(&mut p);
    p.receive(&json!({"method":"item/agentMessage/delta","params":{"threadId":"same","turnId":"old","delta":"late"}})).unwrap();
    p.receive(&json!({"method":"turn/completed","params":{"threadId":"same","turn":{"id":"old","status":"failed"}}})).unwrap();
    p.receive(&json!({"method":"item/completed","params":{"threadId":"same","turnId":"new","item":{"type":"agentMessage","text":"ok"}}})).unwrap();
    p.receive(&json!({"method":"turn/completed","params":{"threadId":"same","turn":{"id":"new","status":"completed"}}})).unwrap();
    assert_eq!(take(&mut p).1, vec![
        Event::Text { text: "ok".into() },
        Event::Finished { cancelled: false },
    ]);
}

#[test]
fn codex_interrupt_waits_for_turn_id_and_ignores_other_threads() {
    let mut p=Protocol::new(Driver::Codex,"/work".into(),Some("prior".into()));
    p.receive(&json!({"id":1,"result":{}})).unwrap();
    let writes=take(&mut p).0;
    assert_eq!(writes[2]["method"],"thread/resume");
    assert_eq!(writes[2]["params"]["threadId"],"prior");
    p.receive(&json!({"id":2,"result":{"thread":{"id":"prior"}}})).unwrap();
    p.input(ChatInput::Prompt{text:"go".into()}).unwrap();
    p.receive(&json!({"method":"item/agentMessage/delta","params":{"threadId":"other","delta":"wrong"}})).unwrap();
    p.receive(&json!({"method":"item/agentMessage/delta","params":{"threadId":"prior","delta":"hi"}})).unwrap();
    p.receive(&json!({"method":"item/completed","params":{"item":{"type":"agentMessage","text":"hi"}}})).unwrap();
    p.input(ChatInput::Cancel).unwrap();
    p.receive(&json!({"id":3,"result":{"turn":{"id":"turn1"}}})).unwrap();
    let (writes,events)=take(&mut p);
    assert_eq!(writes.len(),2);
    assert_eq!(writes[1]["params"]["turnId"],"turn1");
    assert_eq!(events.iter().filter(|e|matches!(e,Event::Text{..})).count(),1);
}

#[test]
fn claude_stream_is_not_duplicated_by_final_messages_and_requests_can_be_denied() {
    let mut p=Protocol::new(Driver::Claude,"/work".into(),None);
    p.input(ChatInput::Prompt{text:"hello".into()}).unwrap();
    p.receive(&json!({"type":"control_response","response":{"request_id":"init","subtype":"success"}})).unwrap();
    p.receive(&json!({"type":"system","subtype":"init","session_id":"s1"})).unwrap();
    p.receive(&json!({"type":"stream_event","event":{"delta":{"type":"text_delta","text":"hello"}}})).unwrap();
    p.receive(&json!({"type":"assistant","message":{"content":[{"type":"text","text":"hello"}]}})).unwrap();
    p.receive(&json!({"type":"control_request","request_id":"r1","request":{"subtype":"can_use_tool","tool_name":"Edit","input":{"path":"file"}}})).unwrap();
    p.input(ChatInput::Permission{ticket:1,allow:false}).unwrap();
    p.receive(&json!({"type":"result","result":"hello","is_error":false})).unwrap();
    let (writes,events)=take(&mut p);
    assert_eq!(writes[2]["response"]["response"]["behavior"],"deny");
    assert_eq!(events.iter().filter(|e|matches!(e,Event::Text{..})).count(),1);
    assert_eq!(events.last(), Some(&Event::Finished{cancelled:false}));
}

#[test]
fn pi_waits_for_agent_end_and_reports_errors() {
    let mut p=Protocol::new(Driver::Pi,"/work".into(),None);
    p.receive(&json!({"type":"response","command":"get_state","data":{"sessionId":"s"}})).unwrap();
    p.input(ChatInput::Prompt{text:"test".into()}).unwrap();
    p.receive(&json!({"type":"response","command":"prompt","success":true})).unwrap();
    p.receive(&json!({"type":"message_update","assistantMessageEvent":{"type":"text_delta","delta":"a"}})).unwrap();
    assert_eq!(take(&mut p).1.last(),Some(&Event::Text{text:"a".into()}));
    p.receive(&json!({"type":"agent_end"})).unwrap();
    assert_eq!(take(&mut p).1,vec![Event::Finished{cancelled:false}]);
    assert!(p.receive(&json!({"type":"response","command":"prompt","success":false,"error":"offline"})).is_err());
}

#[test]
fn server_rejects_unknown_program_and_malicious_resume_without_launching() {
    let mut chats=Chats::default();
    for (agent,resume) in [("cmd.exe",None), ("claude",Some("--help".into())),("pi", Some("../work".into()))] {
        assert!(chats.exchange(Path::new("."),"test".into(),ChatAction::Open{agent:agent.into(),resume}).is_err());
    }
    assert!(chats.0.is_empty());
}

#[test]
fn chat_codex_resolves_skill_and_validates_effort_and_images() {
    let mut p = Protocol::new(Driver::Codex, "/work".into(), None);
    p.receive(&json!({"id":2,"result":{"thread":{"id":"chat1"},"model":"first"}}))
        .unwrap();
    p.receive(&json!({"id":5,"result":{"data":[{"id":"first","supportedReasoningEfforts":[{"reasoningEffort":"high"}]},{"id":"second"}]}})).unwrap();
    p.receive(&json!({"id":8,"result":{"data":[{"skills":[{"name":"review","path":"/skills/review/SKILL.md"},{"name":"hidden","enabled":false,"path":"x"}]}]}})).unwrap();
    let (_, events) = take(&mut p);
    assert!(matches!(events.last(),Some(Event::Commands{names,..}) if names==&["$review"]));
    assert!(
        p.input(ChatInput::Effort {
            level: "max".into()
        })
        .is_err()
    );
    p.input(ChatInput::Effort {
        level: "high".into(),
    })
    .unwrap();
    p.input(ChatInput::WithImages {
        text: "$review now".into(),
        images: vec![cob_server_protocol::ChatImage {
            mime: "image/png".into(),
            data: "YWJj".into(),
        }],
    })
    .unwrap();
    let writes = take(&mut p).0;
    let params = &writes[0]["params"];
    assert_eq!(params["effort"], "high");
    assert_eq!(params["input"][1]["path"], "/skills/review/SKILL.md");
    assert_eq!(params["input"][2]["url"], "data:image/png;base64,YWJj");
    p.receive(&json!({"method":"turn/completed","params":{"turn":{"status":"completed"}}}))
        .unwrap();
    p.input(ChatInput::Model {
        id: "second".into(),
    })
    .unwrap();
    p.input(ChatInput::Prompt {
        text: "test".into(),
    })
    .unwrap();
    assert!(take(&mut p).0[0]["params"].get("effort").is_none());
}

#[test]
fn chat_claude_queued_image_and_command_discovery() {
    let mut p = Protocol::new(Driver::Claude, "/work".into(), None);
    p.input(ChatInput::WithImages {
        text: "/check".into(),
        images: vec![cob_server_protocol::ChatImage {
            mime: "image/png".into(),
            data: "YWJj".into(),
        }],
    })
    .unwrap();
    p.receive(&json!({"type":"control_response","response":{"request_id":"init","response":{"commands":[{"name":"check"}]}}})).unwrap();
    let (writes, events) = take(&mut p);
    assert!(matches!(&events[0],Event::Commands{names,..} if names==&["/check"]));
    assert_eq!(
        writes[1]["message"]["content"][1]["source"]["media_type"],
        "image/png"
    );
}

#[test]
fn chat_claude_changes_mode_without_resolving_a_pending_approval() {
    let mut p = Protocol::new(Driver::Claude, "/work".into(), None);
    p.receive(&json!({"type":"control_response","response":{"request_id":"init","response":{}}})).unwrap();
    p.input(ChatInput::Prompt { text: "go".into() }).unwrap();
    p.receive(&json!({"type":"control_request","request_id":"tool","request":{
        "subtype":"can_use_tool","tool_name":"Edit","input":{"file":"a"}
    }})).unwrap();
    let ticket = take(&mut p).1.into_iter().find_map(|e| match e {
        Event::Permission { ticket, .. } => Some(ticket),
        _ => None,
    }).unwrap();
    p.input(ChatInput::SetMode { id: "acceptEdits".into() }).unwrap();
    let (writes, events) = take(&mut p);
    assert!(events.is_empty());
    assert_eq!(writes.len(), 1);
    assert_eq!(writes[0]["request"]["subtype"], "set_permission_mode");
    p.receive(&json!({"type":"control_response","response":{"request_id":"mode","subtype":"success"}})).unwrap();
    assert!(matches!(&take(&mut p).1[..], [Event::Modes { current, error: None, .. }] if current == "acceptEdits"));
    p.input(ChatInput::Permission { ticket, allow: false }).unwrap();
    assert_eq!(take(&mut p).0[0]["response"]["request_id"], "tool");
}

#[test]
fn chat_codex_mode_change_during_a_turn_applies_at_next_start() {
    let mut p = Protocol::new(Driver::Codex, "/work".into(), None);
    p.receive(&json!({"id":2,"result":{"thread":{"id":"t"}}})).unwrap();
    p.input(ChatInput::Prompt { text:"one".into() }).unwrap();
    take(&mut p);
    p.input(ChatInput::SetMode { id:"acceptEdits".into() }).unwrap();
    let (writes, events) = take(&mut p);
    assert!(writes.is_empty());
    assert!(matches!(&events[..], [Event::Modes { current, error: None, .. }] if current == "acceptEdits"));
    p.receive(&json!({"method":"turn/completed","params":{"turn":{"status":"completed"}}})).unwrap();
    p.input(ChatInput::Prompt { text:"two".into() }).unwrap();
    assert_eq!(take(&mut p).0[0]["params"]["sandboxPolicy"]["type"], "workspaceWrite");
}

#[test]
fn codex_permission_changes_explicitly_restore_sandbox_and_reviewer() {
    let mut p=Protocol::new(Driver::Codex,"/work".into(),None);
    p.receive(&json!({"id":2,"result":{"thread":{"id":"t"}}})).unwrap();
    take(&mut p);
    for (id,sandbox,approval,reviewer) in [
        ("auto","workspaceWrite","on-request","auto_review"),
        ("acceptEdits","workspaceWrite","on-request","user"),
        ("bypassPermissions","dangerFullAccess","never","user"),
        ("default","readOnly","on-request","user"),
    ]{
        p.input(ChatInput::SetMode{id:id.into()}).unwrap();
        p.input(ChatInput::Prompt{text:"go".into()}).unwrap();
        let writes=take(&mut p).0;
        let params=&writes[0]["params"];
        assert_eq!(params["sandboxPolicy"]["type"],sandbox);
        assert_eq!(params["approvalPolicy"],approval);
        assert_eq!(params["approvalsReviewer"],reviewer);
        p.receive(&json!({"method":"turn/completed","params":{"turn":{"status":"completed"}}})).unwrap();
    }
}

#[test]
fn claude_rejected_permission_mode_keeps_previous_setting() {
    let mut p=Protocol::new(Driver::Claude,"/work".into(),None);
    p.receive(&json!({"type":"control_response","response":{"request_id":"init","response":{"commands":[{"name":"review","argumentHint":"<path>","description":"Review code"}]}}})).unwrap();
    let (_,events)=take(&mut p);
    assert!(matches!(&events[0],Event::Commands{details,..} if details[0].hint=="<path>" && details[0].description=="Review code"));
    p.input(ChatInput::SetMode{id:"bypassPermissions".into()}).unwrap();
    assert_eq!(take(&mut p).0[0]["request"]["subtype"],"set_permission_mode");
    p.receive(&json!({"type":"control_response","response":{"request_id":"mode","subtype":"error","error":"denied"}})).unwrap();
    assert!(matches!(&take(&mut p).1[0],Event::Modes{current,error:Some(_),..} if current=="default"));
}

#[test]
fn acp_uses_only_advertised_modes_and_waits_for_reply(){
    let mut p=Protocol::new(Driver::Acp(&[]),"/work".into(),None);
    p.receive(&json!({"id":2,"result":{"sessionId":"s","modes":{"currentModeId":"ask","availableModes":[{"id":"ask","name":"Ask"},{"id":"edit","name":"Edit"}]}}})).unwrap();
    take(&mut p);
    p.input(ChatInput::SetMode{id:"bypassPermissions".into()}).unwrap();
    assert!(take(&mut p).0.is_empty());
    p.input(ChatInput::Prompt { text: "go".into() }).unwrap();
    take(&mut p);
    p.input(ChatInput::SetMode{id:"edit".into()}).unwrap();
    let (writes,events)=take(&mut p);
    assert!(events.is_empty());
    assert_eq!(writes[0]["method"],"session/set_mode");
    p.receive(&json!({"method":"session/update","params":{"sessionId":"s","update":{
        "sessionUpdate":"current_mode_update","currentModeId":"edit"
    }}})).unwrap();
    assert!(take(&mut p).1.is_empty());
    p.receive(&json!({"id":9,"result":{}})).unwrap();
    assert!(matches!(&take(&mut p).1[0],Event::Modes{current,error:None,..} if current=="edit"));
}

#[test]
fn chat_codex_waits_for_thread_before_publishing_early_models() {
    let mut p=Protocol::new(Driver::Codex,"/work".into(),None);
    take(&mut p);
    p.receive(&json!({"id":5,"result":{"data":[{"id":"gpt"}]}})).unwrap();
    p.input(ChatInput::ListSessions).unwrap();
    assert!(take(&mut p).1.is_empty());
    assert!(p.initializing());
    p.receive(&json!({"id":2,"result":{"thread":{"id":"thread1"},"model":"gpt"}})).unwrap();
    let (writes,events)=take(&mut p);
    assert!(matches!(events.last(),Some(Event::Models{choices}) if choices[0].id=="gpt"));
    assert_eq!(writes[0]["method"],"thread/list");
    p.input(ChatInput::Compact).unwrap();
    assert_eq!(take(&mut p).0[0]["method"],"thread/compact/start");
}

#[test]
fn chat_deepseek_group_keeps_provider_id_and_efforts() {
    let mut p=Protocol::new(Driver::Acp(&[]),"/work".into(),None);
    let model=r#"["deepseek-official","deepseek-v4-flash"]"#;
    p.receive(&json!({"id":2,"result":{"sessionId":"acp","configOptions":[
        {"id":"model","category":"model","currentValue":model,"options":[{"group":"deepseek-official","options":[{"value":model,"name":"deepseek-v4-flash"}]}]},
        {"id":"reasoning_effort","category":"thought_level","options":[{"value":"high"}]}
    ]}})).unwrap();
    let (_,events)=take(&mut p);
    assert!(matches!(&events[0],Event::Models{choices} if choices[0].name=="deepseek-v4-flash" && choices[0].id==model && choices[0].efforts==["high"]));
    p.input(ChatInput::Model{id:model.into()}).unwrap();
    assert_eq!(take(&mut p).0[0]["params"]["value"],model);
}

#[cfg(windows)]
#[test]
fn chat_windows_cli_root_uses_drive_path() {
    assert_eq!(agent_root(PathBuf::from(r"\\?\D:\my project")),PathBuf::from(r"D:\my project"));
}

#[test]
#[ignore = "requires both CLIs and isolated CODEX_HOME and DSH_HOME"]
fn chat_installed_cli_handshake() {
    for key in ["CODEX_HOME","DSH_HOME"]{
        assert!(std::env::var_os(key).is_some());
    }
    for id in ["codex","dsh"] {
        let root=tempfile::tempdir().unwrap();
        let chat=Session::open(root.path().canonicalize().unwrap(),id,None,false).unwrap();
        chat.send(ChatInput::ListSessions).unwrap();
        let (mut ready,mut models,mut sessions)=(false,false,false);
        let start=Instant::now();
        while !(ready && models && sessions){
            let reply=chat.read();
            for event in reply.events{
                match event{
                    Event::Ready{session:Some(_),..}=>ready=true,
                    Event::Models{choices}=>models=!choices.is_empty(),
                    Event::Sessions{error,..}=>{assert!(error.is_none(),"{id}: {error:?}");sessions=true;}
                    Event::Error{message}=>panic!("{id} {message}"),
                    _=>{}
                }
            }
            assert!(!reply.closed && start.elapsed()<Duration::from_secs(30),"{id} ready={ready} models={models} list={sessions}");
            std::thread::sleep(Duration::from_millis(50));
        }
    }
}

#[test]
fn chat_acp_permission_select_works_across_catalog() {
    let mut tested = 0;
    for agent in cob_agent::builtin_catalog() {
        let Some(driver @ Driver::Acp(_)) = cob_agent::chat::driver(&agent.id) else { continue };
        tested += 1;
        let mut p = Protocol::new(driver, "/work".into(), None);
        let config = |current: &str| json!([
            {"category":"mode","type":"select","id":"workflow","currentValue":"plan","options":[{"value":"plan"}]},
            {"category":"permissions","type":"select","id":"policy","currentValue":current,
             "options":[{"group":"tools","options":[{"value":"ask","name":"Ask"},{"value":"edit"}]},{"value":"ask"}]}
        ]);
        p.receive(&json!({"id":2,"result":{"sessionId":"s","configOptions":config("ask")}})).unwrap();
        assert!(take(&mut p).1.iter().any(|e| matches!(e, Event::Modes{choices,current,..}
            if choices.len()==2 && current=="ask")));
        p.input(ChatInput::Prompt{text:"go".into()}).unwrap();
        take(&mut p);
        p.input(ChatInput::SetMode{id:"edit".into()}).unwrap();
        let (writes, events) = take(&mut p);
        assert!(events.is_empty());
        assert_eq!(writes[0]["method"], "session/set_config_option");
        assert_eq!(writes[0]["params"], json!({"sessionId":"s","configId":"policy","value":"edit"}));
        p.receive(&json!({"id":9,"result":{"configOptions":config("ask")}})).unwrap();
        assert!(matches!(&take(&mut p).1[0], Event::Modes{current,..} if current=="ask"));
        for session in ["other","s"] {
            p.receive(&json!({"method":"session/update","params":{"sessionId":session,"update":{
                "sessionUpdate":"config_option_update","configOptions":config("edit")
            }}})).unwrap();
            assert_eq!(take(&mut p).1.len(), usize::from(session=="s"));
        }
        p.input(ChatInput::SetMode{id:"ask".into()}).unwrap();
        take(&mut p);
        p.receive(&json!({"id":9,"error":{"message":"denied"}})).unwrap();
        assert!(matches!(&take(&mut p).1[0], Event::Modes{current,error:Some(_),..} if current=="edit"));
    }
    assert!(tested > 0);
}

#[test]
fn chat_acp_permission_config_can_arrive_after_startup() {
    let mut p = Protocol::new(Driver::Acp(&[]), "/work".into(), None);
    p.receive(&json!({"id":2,"result":{"sessionId":"s","configOptions":[
        {"id":"model","category":"model","type":"select","currentValue":"m","options":[{"value":"m"}]}
    ]}})).unwrap();
    take(&mut p);
    p.input(ChatInput::SetMode{id:"edit".into()}).unwrap();
    assert!(take(&mut p).0.is_empty());
    let update = json!({"method":"session/update","params":{"sessionId":"s","update":{
        "sessionUpdate":"config_option_update","configOptions":[
            {"category":"mode","type":"select","id":"custom","currentValue":"ask",
             "options":[{"value":"ask"},{"value":"edit"}]}
        ]
    }}});
    p.receive(&update).unwrap();
    assert!(matches!(&take(&mut p).1[0], Event::Modes{current,..} if current=="ask"));
    p.input(ChatInput::SetMode{id:"edit".into()}).unwrap();
    assert_eq!(take(&mut p).0[0]["params"]["configId"], "custom");
    p.receive(&update).unwrap();
    assert!(take(&mut p).1.is_empty());
    p.receive(&json!({"id":9,"result":{}})).unwrap();
    assert!(matches!(&take(&mut p).1[0], Event::Modes{current,..} if current=="ask"));
}
