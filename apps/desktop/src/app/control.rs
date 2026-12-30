use super::{DeckApp, Space};
use crate::control::{Query, denied};
use cob_control_protocol::*;
use gpui_kit::App;

impl DeckApp {
    /// Read-only routing probe. Mutations use the authenticated workspace snapshot.
    pub(crate) fn control_snapshot(
        &self,
        q: &Query,
        cx: &App,
    ) -> Option<Result<ControlResult, ControlError>> {
        let mut found = None;
        for (workspace, space) in self.host
            .spaces
            .iter()
            .chain(self.hosts.values().flat_map(|h| h.state.spaces.iter()))
        {
            let Some(pane) = space.panes.get(&q.caller).and_then(|item| item.terminal()) else {
                continue;
            };
            let pane = pane.read(cx);
            if let Some(token) = &q.token
                && !pane.accepts_token(token)
            {
                continue;
            }
            if found.is_some() {
                return Some(Err(denied()));
            }
            found = Some(answer(
                q,
                workspace,
                space.remote_root.is_some() || pane.is_remote(),
                || self.control_tabs(workspace, space, q, cx),
            ));
        }
        found
    }
}

impl DeckApp {
    fn control_tabs(&self, workspace: &str, space: &Space, q: &Query, cx: &App) -> Vec<TabInfo> {
        let Some(owner) = space
            .panes
            .get(&q.caller)
            .and_then(|item| item.terminal())
            .map(|t| t.entity_id())
        else {
            return vec![];
        };
        space
            .layout
            .tabs
            .iter()
            .map(|tab| TabInfo {
                tab_id: tab.id.clone(),
                title: tab.title.clone(),
                active: space.layout.active_tab.as_ref() == Some(&tab.id),
                created_by_caller: self
                    .collaboration
                    .tabs
                    .get(&(workspace.to_owned(), tab.id.clone()))
                    == Some(&owner),
                panes: tab
                    .leaves()
                    .into_iter()
                    .filter_map(|id| {
                        let pane = space.panes.get(id)?.terminal()?;
                        let mut info = pane.read(cx).control_info(id == q.caller)?;
                        info.created_by_caller =
                            self.collaboration.panes.get(&pane.entity_id()) == Some(&owner);
                        info.controllable = info.is_self || info.created_by_caller;
                        Some(info)
                    })
                    .collect(),
            })
            .collect()
    }
}
fn answer(
    q: &Query,
    workspace: &str,
    remote: bool,
    load: impl FnOnce() -> Vec<TabInfo>,
) -> Result<ControlResult, ControlError> {
    if remote {
        return Err(ControlError::unsupported("remote pane"));
    }
    if q.workspace_id.as_deref().is_some_and(|id| id != workspace) {
        return Err(denied());
    }
    let tabs = load();
    let (tab, pane) = tabs
        .iter()
        .find_map(|tab| tab.panes.iter().find(|p| p.is_self).map(|p| (tab, p)))
        .ok_or_else(denied)?;
    match q.command {
        ControlCommand::Whoami => Ok(ControlResult::Whoami(WhoamiResult {
            pane_id: pane.pane_id.clone(),
            tab_id: tab.tab_id.clone(),
            workspace_id: workspace.into(),
            cwd: pane.cwd.clone(),
            title: pane.title.clone(),
            agent: pane.agent.clone(),
            host: HostInfo {
                kind: HostKind::Local,
                name: "localhost".into(),
            },
        })),
        _ => Ok(ControlResult::List(ListResult {
            workspace_id: workspace.into(),
            tabs,
        })),
    }
}
