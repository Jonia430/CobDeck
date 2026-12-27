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
