//! Synchronous RPC dispatch and DTO conversion after the handshake and runtime role checks.

use super::jobs::JobKind;
use super::{AttachedSession, Connection};
use cob_server_protocol::{
    AgentRespondParams, AgentRespondResult, AgentSnapshotParams, CAPABILITY_ECHO,
    CAPABILITY_HEALTH, ErrorCode, HealthResult, METHOD_AGENT_LIST, METHOD_AGENT_RESPOND,
    METHOD_AGENT_SEEN, METHOD_AGENT_SNAPSHOT, METHOD_EVENTS_SUBSCRIBE, METHOD_EVENTS_UNSUBSCRIBE,
    METHOD_SESSION_ACK, METHOD_SESSION_ATTACH, METHOD_SESSION_CLOSE, METHOD_SESSION_CREATE,
    METHOD_SESSION_DETACH, METHOD_SESSION_INPUT, METHOD_SESSION_LIST, METHOD_SESSION_RESIZE,
    METHOD_SESSION_SET_PALETTE, METHOD_TERMINAL_SNAPSHOT, OperationResult, ProtocolError,
    ServerMessage, SessionAckParams, SessionAttachParams, SessionCloseParams, SessionDetachParams,
    SessionInputParams, SessionLaunch, SessionResizeParams, SessionSetPaletteParams,
    SubscribeEventsParams, SubscribeEventsResult, TerminalSnapshotParams, UnsubscribeEventsParams,
    UnsubscribeEventsResult, echo_payload,
};

impl Connection {
    /// Dispatch one request. Returns `None` when the work was handed to a
    /// background worker; the response is written later when the worker
    /// finishes.
    pub(super) fn handle_request(
        &mut self,
        id: u64,
        method: &str,
        params: &serde_json::Value,
    ) -> Option<ServerMessage> {
        match method {
            CAPABILITY_HEALTH => {
                let uptime_ms = self.started.elapsed().as_millis() as u64;
                let result = HealthResult::ok(
                    self.config.server_version.clone(),
                    self.config.platform.clone(),
                    uptime_ms,
                );
                Some(match serde_json::to_value(result) {
                    Ok(value) => ServerMessage::response_ok(id, value),
                    Err(error) => ServerMessage::response_err(
                        id,
                        ProtocolError::new(ErrorCode::Internal, error.to_string()),
                    ),
                })
            }
            CAPABILITY_ECHO => Some(match echo_payload(params) {
                Ok(payload) => {
                    ServerMessage::response_ok(id, serde_json::json!({ "payload": payload }))
                }
                Err(error) => ServerMessage::response_err(id, error),
            }),
            cob_server_protocol::METHOD_FILES_OPEN_PARENT => {
                let params: cob_server_protocol::OpenWorkspaceParams =
                    match parse_session_params(id, params) {
                        Ok(params) => params,
                        Err(response) => return Some(response),
                    };
                let result = match self.file_parents.entry(params.root) {
                    std::collections::hash_map::Entry::Occupied(entry) => Ok(entry.get().clone()),
                    std::collections::hash_map::Entry::Vacant(entry) => self
                        .core
                        .open_file_parent(entry.key())
                        .map(|info| entry.insert(info).clone())
                        .map_err(ProtocolError::from),
                };
                Some(session_result(id, result))
            }
            METHOD_EVENTS_SUBSCRIBE => Some(self.subscribe_events(id, params)),
            METHOD_EVENTS_UNSUBSCRIBE => Some(self.unsubscribe_events(id, params)),
            METHOD_SESSION_CREATE => Some(self.create_session(id, params)),
            METHOD_SESSION_LIST => Some(self.list_sessions(id)),
            METHOD_SESSION_ATTACH => Some(self.attach_session(id, params)),
            METHOD_SESSION_DETACH => Some(self.detach_session(id, params)),
            METHOD_SESSION_CLOSE => Some(self.close_session(id, params)),
            METHOD_SESSION_INPUT => Some(self.session_input(id, params)),
            METHOD_SESSION_RESIZE => Some(self.session_resize(id, params)),
            METHOD_SESSION_ACK => Some(self.session_ack(id, params)),
            METHOD_SESSION_SET_PALETTE => Some(self.session_set_palette(id, params)),
            METHOD_TERMINAL_SNAPSHOT => Some(self.terminal_snapshot(id, params)),
            cob_server_protocol::METHOD_TERMINAL_VIEW => Some(self.terminal_view(id, params)),
            METHOD_AGENT_LIST => Some(self.agent_list(id)),
            METHOD_AGENT_SNAPSHOT => Some(self.agent_snapshot(id, params)),
            METHOD_AGENT_RESPOND => Some(self.agent_respond(id, params)),
            METHOD_AGENT_SEEN => Some(self.agent_seen(id, params)),
            cob_server_protocol::METHOD_TREE_ATTACH => Some(match self.core.call(method, params) {
                Ok(value) => {
                    self.tree_revision = value["revision"].as_u64();
                    ServerMessage::response_ok(id, value)
                }
                Err(error) => ServerMessage::response_err(id, error),
            }),
            other => match JobKind::for_method(other) {
                Some(kind) => self.start_job(id, kind, other, params),
                None => Some(match self.core.call(other, params) {
                    Ok(value) => ServerMessage::response_ok(id, value),
                    Err(error) => ServerMessage::response_err(id, error),
                }),
            },
        }
    }

    fn subscribe_events(&mut self, id: u64, params: &serde_json::Value) -> ServerMessage {
        let params: SubscribeEventsParams = match serde_json::from_value(params.clone()) {
            Ok(params) => params,
            Err(error) => {
                return ServerMessage::response_err(
                    id,
                    ProtocolError::new(
                        ErrorCode::InvalidParams,
                        format!("invalid subscribe parameters: {error}"),
                    ),
                );
            }
        };
        match self.core.workspace_position(&params.workspace_id) {
            Ok((generation, seq)) => {
                let result = SubscribeEventsResult {
                    workspace_id: params.workspace_id.clone(),
                    generation,
                    seq,
                };
                match serde_json::to_value(result) {
                    Ok(value) => {
                        self.ensure_event_stream();
                        self.subscriptions
                            .entry(params.workspace_id)
                            .or_default()
                            .merge(params.topics);
                        ServerMessage::response_ok(id, value)
                    }
                    Err(error) => ServerMessage::response_err(
                        id,
                        ProtocolError::new(ErrorCode::Internal, error.to_string()),
                    ),
                }
            }
            Err(error) => ServerMessage::response_err(id, error.into_protocol()),
        }
    }

    fn unsubscribe_events(&mut self, id: u64, params: &serde_json::Value) -> ServerMessage {
        let params: UnsubscribeEventsParams = match serde_json::from_value(params.clone()) {
            Ok(params) => params,
            Err(error) => {
                return ServerMessage::response_err(
                    id,
                    ProtocolError::new(
                        ErrorCode::InvalidParams,
                        format!("invalid unsubscribe parameters: {error}"),
                    ),
                );
            }
        };
        let (unsubscribed, removed_topics) = if params.topics.is_empty() {
            (
                self.subscriptions.remove(&params.workspace_id).is_some(),
                Vec::new(),
            )
        } else {
            let mut removed = Vec::new();
            let mut empty = false;
            if let Some(filter) = self.subscriptions.get_mut(&params.workspace_id) {
                let outcome = filter.remove(&params.topics);
                removed = outcome.0;
                empty = outcome.1;
            }
            if empty {
                self.subscriptions.remove(&params.workspace_id);
            }
            (empty, removed)
        };
        if self.subscriptions.is_empty() {
            // Drop the event stream so the broadcast stops queueing events
            // (and waking this connection) until it subscribes again.
            self.events_rx = None;
        }
        let result = UnsubscribeEventsResult {
            workspace_id: params.workspace_id,
            unsubscribed,
            removed_topics,
        };
        match serde_json::to_value(result) {
            Ok(value) => ServerMessage::response_ok(id, value),
            Err(error) => ServerMessage::response_err(
                id,
                ProtocolError::new(ErrorCode::Internal, error.to_string()),
            ),
        }
    }

    fn create_session(&self, id: u64, params: &serde_json::Value) -> ServerMessage {
        let launch: SessionLaunch = match parse_session_params(id, params) {
            Ok(params) => params,
            Err(response) => return response,
        };
        if launch.control.is_some()
            && !self
                .config
                .capabilities
                .iter()
                .any(|c| c == cob_server_protocol::CAPABILITY_LOCAL)
        {
            return ServerMessage::response_err(
                id,
                ProtocolError::new(
                    ErrorCode::InvalidParams,
                    "local control requires desktop IPC",
                ),
            );
        }
        session_result(
            id,
            self.core
                .sessions()
                .create_with_control(&launch.params, launch.control)
                .map_err(ProtocolError::from),
        )
    }

    fn terminal_view(&mut self, id: u64, params: &serde_json::Value) -> ServerMessage {
        let params: cob_server_protocol::TerminalViewParams = match parse_session_params(id, params)
        {
            Ok(params) => params,
            Err(response) => return response,
        };
        let Some(attached) = self.attached_sessions.get_mut(&params.session_id) else {
            return ServerMessage::response_err(
                id,
                ProtocolError::new(
                    ErrorCode::NotFound,
                    "terminal view requires an attached session",
                ),
            );
        };
        attached.view_active = true;
        session_result(
            id,
            self.core
                .sessions()
                .terminal_view(attached.session, params.action)
                .map_err(ProtocolError::from),
        )
    }

    fn list_sessions(&self, id: u64) -> ServerMessage {
        session_result(id, Ok(self.core.sessions().list_sessions()))
    }

    fn attach_session(&mut self, id: u64, params: &serde_json::Value) -> ServerMessage {
        let params: SessionAttachParams = match parse_session_params(id, params) {
            Ok(params) => params,
            Err(response) => return response,
        };
        let session_id = match parse_session_id(&params.session_id) {
            Ok(session_id) => session_id,
            Err(error) => return ServerMessage::response_err(id, error),
        };
        // Subscribe before attaching so pushes published while the attach
        // result is built are queued and can be filtered by sequence.
        self.ensure_session_stream();
        match self.core.sessions().attach(session_id, &params) {
            Ok(result) => {
                let previous = self.attached_sessions.insert(
                    result.session.session_id.clone(),
                    AttachedSession {
                        session: session_id,
                        generation: result.generation,
                        last_seq: result.seq,
                        view_active: false,
                        activity: None,
                    },
                );
                if previous.is_none() {
                    let _ = self.core.sessions().mark_attached(session_id);
                }
                session_result(id, Ok(result))
            }
            Err(error) => {
                if self.attached_sessions.is_empty() {
                    self.session_stream = None;
                }
                ServerMessage::response_err(id, error.into())
            }
        }
    }

    fn detach_session(&mut self, id: u64, params: &serde_json::Value) -> ServerMessage {
        let params: SessionDetachParams = match parse_session_params(id, params) {
            Ok(params) => params,
            Err(response) => return response,
        };
        let session_id = match parse_session_id(&params.session_id) {
            Ok(session_id) => session_id,
            Err(error) => return ServerMessage::response_err(id, error),
        };
        if self.core.sessions().get(session_id).is_none() {
            return ServerMessage::response_err(id, session_not_found(session_id));
        }
        if let Some(attached) = self.attached_sessions.remove(&session_id.to_string()) {
            self.core.sessions().mark_detached(attached.session);
        }
        if self.attached_sessions.is_empty() {
            self.session_stream = None;
        }
        session_result(id, Ok(OperationResult::ok()))
    }

    fn close_session(&mut self, id: u64, params: &serde_json::Value) -> ServerMessage {
        let params: SessionCloseParams = match parse_session_params(id, params) {
            Ok(params) => params,
            Err(response) => return response,
        };
        let session_id = match parse_session_id(&params.session_id) {
            Ok(session_id) => session_id,
            Err(error) => return ServerMessage::response_err(id, error),
        };
        match self.core.sessions().close(session_id) {
            Ok(()) => {
                self.attached_sessions.remove(&session_id.to_string());
                if self.attached_sessions.is_empty() {
                    self.session_stream = None;
                }
                session_result(id, Ok(OperationResult::ok()))
            }
            Err(error) => ServerMessage::response_err(id, error.into()),
        }
    }

    fn session_input(&self, id: u64, params: &serde_json::Value) -> ServerMessage {
        let params: SessionInputParams = match parse_session_params(id, params) {
            Ok(params) => params,
            Err(response) => return response,
        };
        let session_id = match parse_session_id(&params.session_id) {
            Ok(session_id) => session_id,
            Err(error) => return ServerMessage::response_err(id, error),
        };
        let result = self
            .core
            .sessions()
            .input(session_id, &params.input)
            .map(|()| OperationResult::ok())
            .map_err(ProtocolError::from);
        session_result(id, result)
    }

    fn session_resize(&self, id: u64, params: &serde_json::Value) -> ServerMessage {
        let params: SessionResizeParams = match parse_session_params(id, params) {
            Ok(params) => params,
            Err(response) => return response,
        };
        let session_id = match parse_session_id(&params.session_id) {
            Ok(session_id) => session_id,
            Err(error) => return ServerMessage::response_err(id, error),
        };
        let result = self
            .core
            .sessions()
            .resize(session_id, params.cols, params.rows)
            .map(|()| OperationResult::ok())
            .map_err(ProtocolError::from);
        session_result(id, result)
    }

    fn session_ack(&self, id: u64, params: &serde_json::Value) -> ServerMessage {
        let params: SessionAckParams = match parse_session_params(id, params) {
            Ok(params) => params,
            Err(response) => return response,
        };
        let session_id = match parse_session_id(&params.session_id) {
            Ok(session_id) => session_id,
            Err(error) => return ServerMessage::response_err(id, error),
        };
        let result = self
            .core
            .sessions()
            .ack(session_id, params.seq)
            .map(|()| OperationResult::ok())
            .map_err(ProtocolError::from);
        session_result(id, result)
    }

    fn session_set_palette(&self, id: u64, params: &serde_json::Value) -> ServerMessage {
        let params: SessionSetPaletteParams = match parse_session_params(id, params) {
            Ok(params) => params,
            Err(response) => return response,
        };
        let session_id = match parse_session_id(&params.session_id) {
            Ok(session_id) => session_id,
            Err(error) => return ServerMessage::response_err(id, error),
        };
        let result = self
            .core
            .sessions()
            .set_palette(session_id, params.palette)
            .map(|()| OperationResult::ok())
            .map_err(ProtocolError::from);
        session_result(id, result)
    }

    fn terminal_snapshot(&self, id: u64, params: &serde_json::Value) -> ServerMessage {
        let params: TerminalSnapshotParams = match parse_session_params(id, params) {
            Ok(params) => params,
            Err(response) => return response,
        };
        let session_id = match parse_session_id(&params.session_id) {
            Ok(session_id) => session_id,
            Err(error) => return ServerMessage::response_err(id, error),
        };
        let result = self
            .core
            .sessions()
            .snapshot(session_id)
            .map_err(ProtocolError::from);
        session_result(id, result)
    }

    fn agent_list(&mut self, id: u64) -> ServerMessage {
        self.ensure_agent_stream();
        let result = self.core.agents().list();
        self.note_agent_snapshots(&result.agents);
        session_result(id, Ok(result))
    }

    fn agent_snapshot(&mut self, id: u64, params: &serde_json::Value) -> ServerMessage {
        let params: AgentSnapshotParams = match parse_session_params(id, params) {
            Ok(params) => params,
            Err(response) => return response,
        };
        let session_id = match parse_session_id(&params.session_id) {
            Ok(session_id) => session_id,
            Err(error) => return ServerMessage::response_err(id, error),
        };
        self.ensure_agent_stream();
        match self.core.agents().snapshot(session_id) {
            Ok(snapshot) => {
                self.note_agent_snapshot(&snapshot);
                session_result(id, Ok(snapshot))
            }
            Err(error) => ServerMessage::response_err(id, error.into()),
        }
    }

    fn agent_respond(&mut self, id: u64, params: &serde_json::Value) -> ServerMessage {
        let params: AgentRespondParams = match parse_session_params(id, params) {
            Ok(params) => params,
            Err(response) => return response,
        };
        let session_id = match parse_session_id(&params.session_id) {
            Ok(session_id) => session_id,
            Err(error) => return ServerMessage::response_err(id, error),
        };
        self.ensure_agent_stream();
        let resolved =
            self.core
                .sessions()
                .respond_agent(session_id, &params.interaction_id, &params.input);
        // The resulting snapshot is also delivered as an `agent.changed` push,
        // so do not advance the delivered cursor for the RPC response.
        let result = resolved.map(|snapshot| AgentRespondResult { snapshot });
        session_result(id, result)
    }

    fn agent_seen(&mut self, id: u64, params: &serde_json::Value) -> ServerMessage {
        let params: AgentSnapshotParams = match parse_session_params(id, params) {
            Ok(params) => params,
            Err(response) => return response,
        };
        let session_id = match parse_session_id(&params.session_id) {
            Ok(session_id) => session_id,
            Err(error) => return ServerMessage::response_err(id, error),
        };
        self.ensure_agent_stream();
        let result = self
            .core
            .sessions()
            .mark_seen(session_id)
            .map(|()| OperationResult::ok())
            .map_err(ProtocolError::from);
        session_result(id, result)
    }
}

/// Parse one request payload as a typed session DTO, mapping failures to
/// `invalid_params` responses.
fn parse_session_params<T: serde::de::DeserializeOwned>(
    id: u64,
    params: &serde_json::Value,
) -> Result<T, ServerMessage> {
    serde_json::from_value(params.clone()).map_err(|error| {
        ServerMessage::response_err(
            id,
            ProtocolError::new(
                ErrorCode::InvalidParams,
                format!("invalid parameters: {error}"),
            ),
        )
    })
}

/// Encode one session RPC result or error as a response message.
fn session_result<T: serde::Serialize>(id: u64, result: Result<T, ProtocolError>) -> ServerMessage {
    match result {
        Ok(value) => match serde_json::to_value(value) {
            Ok(value) => ServerMessage::response_ok(id, value),
            Err(error) => ServerMessage::response_err(
                id,
                ProtocolError::new(ErrorCode::Internal, error.to_string()),
            ),
        },
        Err(error) => ServerMessage::response_err(id, error),
    }
}

fn parse_session_id(session_id: &str) -> Result<u64, ProtocolError> {
    session_id.parse::<u64>().map_err(|_| {
        ProtocolError::new(
            ErrorCode::NotFound,
            format!("session not found: {session_id}"),
        )
    })
}

fn session_not_found(session_id: u64) -> ProtocolError {
    ProtocolError::new(
        ErrorCode::NotFound,
        format!("session not found: {session_id}"),
    )
}
