use super::{Core, parse_params, to_value};
use cob_server_protocol::{ChatRequest, HostStatus, RuntimeRole};
use cob_server_protocol::{ErrorCode, ProtocolError};
use serde_json::Value;
use std::sync::Arc;
use std::time::{Duration, Instant};

impl Core {
    pub fn hosted_chat(&self, params: &Value, owner: &Arc<()>) -> Result<Value, ProtocolError> {
        let request: ChatRequest = parse_params(params)?;
        let reply = self.with_workspace(&request.workspace_id, |workspace| {
            workspace
                .chats
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .exchange_owned(&workspace.root, request.handle, request.action, Some(owner))
        })?;
        to_value(&reply)
    }

    pub fn is_stopping(&self) -> bool {
        self.manager().stopping
    }

    // A manual stop never queues a surprise shutdown for later.
    pub fn stop_service(&self) -> bool {
        let mut manager = self.manager();
        if self.role != RuntimeRole::Service || manager.clients != 1 || !self.upgrade_safe() {
            return false;
        }
        manager.stopping = true;
        true
    }

    pub fn host_status(&self) -> HostStatus {
        let manager = self.manager();
        self.task_snapshot(manager.clients)
    }

    fn task_snapshot(&self, clients: usize) -> HostStatus {
        let terminals = self
            .sessions()
            .list()
            .iter()
            .filter(|s| s.meta().ended_ms.is_none())
            .map(|s| s.id())
            .collect();
        let mut chats = Vec::new();
        for ws in &self.lock_inner().workspaces {
            let registry = ws.chats.lock().unwrap_or_else(|e| e.into_inner());
            chats.extend(
                registry
                    .live_handles()
                    .map(|(h, instance)| (ws.id.clone(), h.clone(), instance)),
            );
        }
        chats.sort();
        HostStatus {
            pid: std::process::id(),
            clients,
            terminals,
            chats,
        }
    }

    /// Only the connection that reviewed this exact set may request termination.
    /// Admission is serialized with the final check; the host never stops by PID.
    pub fn stop_host(&self, reviewed: HostStatus) -> Result<(), ProtocolError> {
        let mut manager = self.manager();
        if self.role != RuntimeRole::SessionHost
            || manager.clients != 1
            || self.task_snapshot(manager.clients) != reviewed
        {
            return Err(ProtocolError::new(
                ErrorCode::Conflict,
                "Clients or sessions changed; review again",
            ));
        }
        let mut workers = Vec::new();
        for ws in &self.lock_inner().workspaces {
            workers.extend(
                ws.chats
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .stop_all(),
            );
        }
        let handles = self.sessions().list();
        for handle in &handles {
            let _ = self.sessions().close(handle.id());
        }
        let mut next = manager.session.clone();
        for workspace in &mut next.workspaces {
            crate::manager::clear_terminals(workspace);
        }
        manager.commit(next)?;
        let deadline = Instant::now() + Duration::from_secs(8);
        while workers.iter().any(|worker| !worker.is_finished())
            || handles
                .iter()
                .any(|handle| handle.meta().ended_ms.is_none())
        {
            if Instant::now() >= deadline {
                return Err(ProtocolError::new(
                    ErrorCode::Internal,
                    "Not all session workers have stopped",
                ));
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        manager.stopping = true;
        Ok(())
    }
}
