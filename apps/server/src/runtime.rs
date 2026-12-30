//! Dispatch restricted to the role negotiated on this IPC channel.
use super::{Connection, Progress};
use cob_server_protocol::{
    CAPABILITY_ECHO, CAPABILITY_HEALTH, ErrorCode, METHOD_CHAT, METHOD_HOST_STATUS,
    METHOD_HOST_STOP, METHOD_SERVICE_STOP, METHOD_WORKSPACE_CLOSE, ProtocolError, RuntimeRole,
    ServerMessage, session_method,
};

impl Connection {
    /// None means the ordinary request handler owns this method.
    pub(super) fn runtime_request(
        &mut self,
        id: u64,
        method: &str,
        params: &serde_json::Value,
    ) -> Option<(ServerMessage, Progress)> {
        let role = self.core.role();
        if role == RuntimeRole::Combined {
            return None;
        }
        let mut progress = Progress::Continue;
        let response = match (role, method) {
            (RuntimeRole::SessionHost, METHOD_CHAT) => {
                self.core.hosted_chat(params, &self.chat_owner)
            }
            (RuntimeRole::SessionHost, METHOD_HOST_STATUS) => {
                Ok(serde_json::json!(self.core.host_status()))
            }
            (RuntimeRole::SessionHost, METHOD_HOST_STOP) => {
                match serde_json::from_value(params.clone()) {
                    Ok(review) => self.core.stop_host(review).map(|()| {
                        progress = Progress::Close;
                        true.into()
                    }),
                    Err(_) => Err(ProtocolError::new(
                        ErrorCode::InvalidParams,
                        "Expected reviewed task list",
                    )),
                }
            }
            (RuntimeRole::Service, METHOD_SERVICE_STOP) => {
                let ready = self.pending.is_empty() && self.core.stop_service();
                if ready {
                    progress = Progress::Close;
                }
                Ok(ready.into())
            }
            (_, CAPABILITY_HEALTH | CAPABILITY_ECHO) => return None,
            (RuntimeRole::SessionHost, _) if session_method(method) => return None,
            (RuntimeRole::Service, METHOD_WORKSPACE_CLOSE) => return None,
            (RuntimeRole::Service, _) if !session_method(method) => return None,
            _ => Err(ProtocolError::new(
                ErrorCode::InvalidParams,
                "Method belongs to another runtime role",
            )),
        };
        Some((
            match response {
                Ok(value) => ServerMessage::response_ok(id, value),
                Err(error) => ServerMessage::response_err(id, error),
            },
            progress,
        ))
    }
}
