//! A split client owns a stable session transport. Service requests borrow a
//! replaceable second connection. Stop waits for in-flight filesystem writes
//! but never takes a lock on the PTY, chat or session-tree request path.
use super::{Client, ClientError, DEFAULT_REQUEST_TIMEOUT, decode_result, protocol_violation};
use cob_server_protocol::{
    CAPABILITY_SERVICE, CAPABILITY_SESSION_HOST, HostStatus, ListWorkspacesResult,
    METHOD_HOST_STATUS, METHOD_HOST_STOP, METHOD_SERVICE_BIND, METHOD_SERVICE_STOP,
    METHOD_WORKSPACE_CLOSE, METHOD_WORKSPACE_LIST, METHOD_WORKSPACE_OPEN,
};
use serde_json::Value;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::Duration;

impl Client {
    pub fn is_session_host(&self) -> bool {
        self.welcome
            .capabilities
            .iter()
            .any(|c| c == CAPABILITY_SESSION_HOST)
    }

    /// A subscription belongs to one service generation. Do not unsubscribe
    /// from its successor when the old subscription is dropped.
    pub fn workspace_channel(self: &Arc<Self>) -> Option<Arc<Client>> {
        if !self.is_session_host() {
            return Some(self.clone());
        }
        self.service
            .try_read()
            .ok()?
            .as_ref()
            .filter(|c| !c.is_closed())
            .cloned()
    }

    pub async fn host_status(&self) -> Result<HostStatus, ClientError> {
        self.request_typed(METHOD_HOST_STATUS, &()).await
    }

    pub async fn stop_host(&self, reviewed: &HostStatus) -> Result<(), ClientError> {
        if !self.is_session_host() || self.service.read().await.is_some() {
            return Err(protocol_violation("Stop the service before the host"));
        }
        let stopped: bool = self.request_typed(METHOD_HOST_STOP, reviewed).await?;
        if !stopped {
            return Err(protocol_violation("Session host refused to stop"));
        }
        self.closed.store(true, Ordering::SeqCst);
        Ok(())
    }

    pub async fn bind_service(&self, service: Arc<Client>) -> Result<(), ClientError> {
        if !self.is_session_host()
            || service.is_session_host()
            || !service
                .welcome
                .capabilities
                .iter()
                .any(|c| c == CAPABILITY_SERVICE)
        {
            return Err(protocol_violation("Mismatched runtime roles"));
        }
        let mut slot = self.service.write().await;
        if slot.as_ref().is_some_and(|s| !s.is_closed()) {
            return Err(protocol_violation("Service is already connected"));
        }
        let rows = self
            .wire_request(
                METHOD_WORKSPACE_LIST,
                Value::Null,
                DEFAULT_REQUEST_TIMEOUT,
                std::future::pending(),
            )
            .await?;
        let workspaces: ListWorkspacesResult =
            decode_result(METHOD_WORKSPACE_LIST, rows.ok_or(ClientError::Closed)?)?;
        for workspace in workspaces.workspaces {
            let params = serde_json::to_value(workspace)
                .map_err(|e| ClientError::Malformed(e.to_string()))?;
            service
                .wire_request(
                    METHOD_SERVICE_BIND,
                    params,
                    DEFAULT_REQUEST_TIMEOUT,
                    std::future::pending(),
                )
                .await?;
        }
        *slot = Some(service);
        Ok(())
    }

    pub async fn stop_service(&self) -> Result<bool, ClientError> {
        if !self.is_session_host() {
            return Err(protocol_violation("Session Host required"));
        }
        let mut slot = self.service.write().await;
        if let Some(channel) = slot.as_ref().filter(|s| !s.is_closed()) {
            let reply = channel
                .wire_request(
                    METHOD_SERVICE_STOP,
                    Value::Null,
                    DEFAULT_REQUEST_TIMEOUT,
                    std::future::pending(),
                )
                .await?;
            if reply != Some(Value::Bool(true)) {
                return Ok(false);
            }
        }
        *slot = None;
        Ok(true)
    }

    pub(super) async fn routed_request(
        &self,
        method: &str,
        params: Value,
        timeout: Duration,
        cancelled: impl std::future::Future<Output = ()>,
    ) -> Result<Option<Value>, ClientError> {
        if !self.is_session_host() {
            return self.wire_request(method, params, timeout, cancelled).await;
        }
        if matches!(method, METHOD_WORKSPACE_OPEN | METHOD_WORKSPACE_CLOSE) {
            let slot = self.service.read().await;
            let endpoint = slot.as_ref().ok_or(ClientError::Closed)?;
            let result = self
                .wire_request(method, params.clone(), timeout, cancelled)
                .await?;
            if let Some(info) = &result {
                if method == METHOD_WORKSPACE_OPEN {
                    return endpoint
                        .wire_request(
                            METHOD_SERVICE_BIND,
                            info.clone(),
                            timeout,
                            std::future::pending(),
                        )
                        .await;
                }
                if info["closed"] == true {
                    endpoint
                        .wire_request(method, params, timeout, std::future::pending())
                        .await?;
                }
            }
            return Ok(result);
        }
        if cob_server_protocol::session_method(method) {
            return self.wire_request(method, params, timeout, cancelled).await;
        }
        let slot = self.service.read().await;
        slot.as_ref()
            .ok_or(ClientError::Closed)?
            .wire_request(method, params, timeout, cancelled)
            .await
    }
}
