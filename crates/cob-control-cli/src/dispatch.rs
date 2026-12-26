//! Called on the window thread after F has authenticated a unique caller.
//! Use a fresh workspace listing on every poll, including long waits.
use cob_control_protocol::*;
use std::time::Duration;

fn invalid(message: &str) -> ControlError {
    ControlError::new(ControlErrorCode::InvalidRequest, message)
}
fn denied() -> ControlError {
    ControlError::new(
        ControlErrorCode::PermissionDenied,
        "target outside caller scope",
    )
}

pub fn target<'a>(
    list: &'a ListResult,
    caller: &str,
    id: Option<&str>,
) -> Result<(&'a TabInfo, &'a PaneInfo), ControlError> {
    let id = id.unwrap_or(caller);
    let mut matches = list
        .tabs
        .iter()
        .flat_map(|t| t.panes.iter().map(move |p| (t, p)))
        .filter(|(_, p)| p.pane_id == id);
    let (t, p) = matches.next().ok_or_else(denied)?;
    if matches.next().is_some()
        || !(id == caller && p.is_self || p.created_by_caller)
        || !p.controllable
    {
        return Err(denied());
    }
    Ok((t, p))
}

pub fn tab_target<'a>(
    list: &'a ListResult,
    caller: &str,
    id: Option<&str>,
) -> Result<&'a TabInfo, ControlError> {
    let (current, _) = target(list, caller, None)?;
    let id = id.unwrap_or(&current.tab_id);
    list.tabs
        .iter()
        .find(|t| t.tab_id == id && (t.tab_id == current.tab_id || t.created_by_caller))
        .ok_or_else(denied)
}

pub fn input(text: &str, enter: bool) -> String {
    let mut bytes = text.to_owned();
    if enter {
        bytes.push('\r')
    }
    bytes
}

/// One instance per request. None means reschedule outside the UI thread.
#[derive(Default)]
pub struct WaitState {
    busy: bool,
}
impl WaitState {
    pub fn poll(
        &mut self,
        w: &WaitParams,
        p: &PaneInfo,
        elapsed: Duration,
        visible: impl FnOnce() -> String,
    ) -> Result<Option<WaitResult>, ControlError> {
        let mut captured = None;
        let status = p.agent.status;
        let ready = match &w.condition {
            WaitCondition::Exit => status == AgentStatus::Exited,
            WaitCondition::Pattern { pattern } => {
                if pattern.is_empty() {
                    return Err(invalid("empty pattern"));
                }
                let text = visible();
                let found = text.contains(pattern);
                if found {
                    captured = Some(text)
                }
                found
            }
            WaitCondition::AgentIdle => {
                if p.agent.agent.is_none() {
                    return Err(invalid("no agent detected, use --exit or --pattern"));
                }
                self.busy |= matches!(
                    status,
                    AgentStatus::Working
                        | AgentStatus::Thinking
                        | AgentStatus::Waiting
                        | AgentStatus::Blocked
                );
                self.busy && status == AgentStatus::Idle
            }
        };
        if ready && (elapsed <= Duration::from_millis(w.timeout_ms) || elapsed.is_zero()) {
            return Ok(Some(WaitResult {
                pane_id: p.pane_id.clone(),
                condition: w.condition.clone(),
                exit_code: p.agent.exit_code,
                agent_status: Some(status),
                captured,
            }));
        }
        if elapsed >= Duration::from_millis(w.timeout_ms) {
            return Err(ControlError::new(
                ControlErrorCode::Timeout,
                "wait timed out",
            ));
        }
        Ok(None)
    }
}
