//! The same event stream feeds the pane for a local worker or a workspace
//! hosted by cobdeck-server. Dropping the sender closes only this conversation.
use async_channel::{Receiver, Sender};
use cob_server_protocol::{ChatAction, ChatEvent, ChatInput, ChatRecord, ChatReply, ChatRequest, METHOD_CHAT};
use std::time::Duration;

use crate::{backend::Backend, runtime, server_backend::ServerFs};

pub(super) fn connect(backend: Backend, record: ChatRecord) -> (Sender<ChatInput>, Receiver<ChatEvent>) {
    let (tx,input) = async_channel::bounded(32);
    let (output,rx) = async_channel::bounded(256);
    runtime::runtime().spawn(async move {
        let result = match backend {
            Backend::Local(fs) => {
                match cob_server_core::chat::Session::open(fs.root().to_path_buf(), &record.agent, record.session, false) {
                    Ok(session) => loop {
                        tokio::select! {
                            command = input.recv() => {
                                let Ok(command)=command else {break Ok(())};
                                if let Err(error)=session.send(command) {break Err(error.message);}
                            }
                            event = session.next() => {
                                let Some(event)=event else { break Ok(()) };
                                if output.send(event).await.is_err() {break Ok(());}
                            }
                        }
                    },
                    Err(error) => Err(error.message),
                }
            }
            Backend::Server(server) => remote(&server, record, input, &output).await,
        };
        if let Err(message)=result { let _=output.send(ChatEvent::Error{message}).await; }
    });
    (tx,rx)
}

async fn remote(server:&ServerFs, record:ChatRecord, input:Receiver<ChatInput>, output:&Sender<ChatEvent>) -> Result<(),String> {
    let client = server.client();
    let handle = if client.is_session_host() {
        record.history_id.clone()
    } else {
        uuid::Uuid::new_v4().to_string()
    };
    let exchange=|action| {
        let request=ChatRequest{workspace_id:server.workspace().id.clone(),handle:handle.clone(),action};
        let client=client.clone();
        async move { client.request_typed::<_,ChatReply>(METHOD_CHAT,&request).await.map_err(|e|e.to_string()) }
    };
    let mut action = ChatAction::Open{agent:record.agent,resume:record.session};
    let mut busy=true;
    // A turn and an account read can complete in either order. Neither
    // should put the other on the 45-second idle polling interval.
    let mut account_pending = false;
    let mut mode_pending = false;
    let result = 'connection: loop {
        if matches!(action, ChatAction::Send { input: ChatInput::AccountUsage }) {
            account_pending = true;
        }
        if matches!(action, ChatAction::Send { input: ChatInput::SetMode { .. } }) {
            mode_pending = true;
        }
        if matches!(action, ChatAction::Send{input: ChatInput::Prompt{..} | ChatInput::WithImages{..} | ChatInput::Compact | ChatInput::ListSessions | ChatInput::Model{..}}) { busy=true; }
        let reply=match exchange(action).await {Ok(reply)=>reply,Err(error)=>break Err(error)};
        let backlog=reply.events.len()==32;
        for event in reply.events {
            if matches!(event, ChatEvent::Modes { .. }) {
                mode_pending = false;
            }
            if matches!(event, ChatEvent::AccountUsage { .. }) {
                account_pending = false;
            }
            if matches!(event, ChatEvent::Finished{..}|ChatEvent::Error{..}|ChatEvent::Sessions{..}) { busy=false; }
            if output.send(event).await.is_err() {break 'connection Ok(());}
        }
        if reply.closed {return Ok(());}
        let delay=if backlog {Duration::ZERO} else if busy || account_pending || mode_pending {Duration::from_millis(80)} else {Duration::from_secs(45)};
        action=match tokio::time::timeout(delay,input.recv()).await {
            Ok(Ok(input))=>ChatAction::Send{input},
            Ok(Err(_))=>break Ok(()),
            Err(_)=>ChatAction::Read,
        };
    };
    // An interrupted exchange must leave the hosted worker available for
    // this pane to reclaim after reconnecting.
    if result.is_ok() || !client.is_session_host() {
        let _=exchange(ChatAction::Close).await;
    }
    result
}
