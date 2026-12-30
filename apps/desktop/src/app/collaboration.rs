//! Mutable half of local control. Invoke only AFTER unique window routing.
//! Keep one Collaboration per window, and one WaitState per in-flight request.
use super::{DeckApp, PaneKindTag, next_numbered_title};
use cob_layout::{SplitDirection, TabLayout};
use crate::control::{Query, denied};
use api::{
    ControlCommand as C, ControlError as Error, ControlErrorCode as Code, ControlResult as R,
};
use cob_control_cli::dispatch::{self, WaitState};
use cob_control_protocol as api;
use gpui_kit::{Context, EntityId, Window};
use std::{collections::HashMap, path::PathBuf, time::Duration};

#[derive(Default)]
pub(crate) struct Collaboration {
    pub(super) panes: HashMap<EntityId, EntityId>,
    pub(super) tabs: HashMap<(String, String), EntityId>,
}

fn invalid(message: &str) -> Error {
    Error::new(Code::InvalidRequest, message)
}
fn title(value: &str) -> Result<String, Error> {
    let s = value.trim();
    if s.is_empty() {
        return Err(invalid("expected a title"));
    }
    Ok(s.into())
}

impl DeckApp {
    pub(crate) fn control_directory(
        &self,
        q: &Query,
        list: &api::ListResult,
    ) -> Result<(std::sync::Arc<cob_server_client::Client>, PathBuf), Error> {
        if list.workspace_id != self.host.active_ws || self.is_remote() {
            return Err(denied());
        }
        let (target, cwd) = match &q.command {
            C::Split(s) => (s.pane_id.as_deref(), &s.cwd),
            C::NewTab(n) => (None, &n.cwd),
            _ => return Err(denied()),
        };
        let (_, pane) = dispatch::target(list, &q.caller, target)?;
        let space = self.current_space().ok_or_else(denied)?;
        let client = space.backend().ok_or_else(denied)?.client();
        let base = pane
            .cwd
            .as_ref()
            .map(PathBuf::from)
            .unwrap_or_else(|| space.root.clone());
        Ok((
            client,
            cwd.as_ref().map(|dir| base.join(dir)).unwrap_or(base),
        ))
    }

    pub(crate) fn collaborate(
        &mut self,
        q: &Query,
        list: api::ListResult,
        directory: Option<PathBuf>,
        wait: &mut WaitState,
        elapsed: Duration,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Result<Option<R>, Error> {
        if list.workspace_id != self.host.active_ws || self.host.remote.is_some() {
            return Err(denied());
        }
        let space = self.current_space().ok_or_else(denied)?;
        let terminal = |id: &str| {
            space
                .panes
                .get(id)
                .and_then(|p| p.terminal())
                .cloned()
                .ok_or_else(denied)
        };
        let owner = terminal(&q.caller)?.entity_id();
        let id = match &q.command {
            C::List | C::Whoami => unreachable!("read-only requests finish during routing"),
            C::RenameTab(p) => {
                let tab_id = dispatch::tab_target(&list, &q.caller, p.tab_id.as_deref())?
                    .tab_id
                    .clone();
                let title = title(&p.title)?;
                self.current_space_mut()
                    .ok_or_else(denied)?
                    .layout
                    .tabs
                    .iter_mut()
                    .find(|t| t.id == tab_id)
                    .ok_or_else(denied)?
                    .title = title.clone();
                self.persist_layouts(cx);
                cx.notify();
                return Ok(Some(R::RenameTab(api::RenameTabResult { tab_id, title })));
            }
            C::Split(p) => p.pane_id.as_deref(),
            C::NewTab(_) => None,
            C::RenamePane(p) => p.pane_id.as_deref(),
            C::Send(p) => p.pane_id.as_deref(),
            C::Capture(p) => p.pane_id.as_deref(),
            C::Wait(p) => p.pane_id.as_deref(),
            C::Kill(p) => p.pane_id.as_deref(),
            C::Focus(p) => p.pane_id.as_deref(),
        };
        let (tab, p) = dispatch::target(&list, &q.caller, id)?;
        let pane_id = p.pane_id.clone();
        let tab_id = tab.tab_id.clone();
        let pane = terminal(&pane_id)?;
        let result = match &q.command {
            C::Send(s) => {
                let text = dispatch::input(&s.text, s.enter);
                pane.update(cx, |pane, _| pane.write_text(&text));
                R::Send(api::SendResult {
                    pane_id,
                    bytes: text.len() as u64,
                })
            }
            C::Capture(_) => R::Capture(api::CaptureResult {
                pane_id,
                text: pane.read(cx).control_text(cx),
            }),
            C::Wait(w) => {
                return wait
                    .poll(w, p, elapsed, || pane.read(cx).control_text(cx))
                    .map(|r| r.map(R::Wait));
            }
            C::Kill(_) => {
                pane.update(cx, |pane, cx| {
                    pane.close_server_session(cx);
                    pane.kill(cx);
                });
                self.collaboration.panes.remove(&pane.entity_id());
                R::Kill(api::KillResult {
                    pane_id,
                    killed: true,
                })
            }
            C::Focus(_) => {
                self.activate_pane(&tab_id, &pane_id, window, cx);
                R::Focus(api::FocusResult { pane_id, tab_id })
            }
            C::RenamePane(r) => {
                let title = title(&r.title)?;
                pane.update(cx, |pane, cx| pane.rename(title.clone(), cx));
                self.persist_layouts(cx);
                R::RenamePane(api::RenamePaneResult { pane_id, title })
            }
            C::Split(_) | C::NewTab(_) => {
                let (cmd, name, no_focus, split) = match &q.command {
                    C::Split(s) => (&s.cmd, &s.title, s.no_focus, Some(s)),
                    C::NewTab(n) => (&n.cmd, &n.title, n.no_focus, None),
                    _ => unreachable!(),
                };
                let name = name.as_deref().map(title).transpose()?;
                let cwd = directory.ok_or_else(|| invalid("invalid working directory"))?;
                let child = self.fresh_id('p');
                let mut layout = space.layout.clone();
                let previous = layout.active_tab.clone();
                let dest = if let Some(s) = split {
                    let ratio = s.ratio.unwrap_or(0.5);
                    let direction = match s.direction {
                        api::SplitDirection::Row => SplitDirection::Row,
                        api::SplitDirection::Column => SplitDirection::Column,
                    };
                    if !(0.0..=1.0).contains(&ratio)
                        || !layout.split_pane(
                            &tab_id,
                            &pane_id,
                            direction,
                            self.fresh_id('s'),
                            child.clone(),
                            ratio,
                        )
                    {
                        return Err(invalid("invalid split"));
                    }
                    if no_focus {
                        let t = layout
                            .tabs
                            .iter_mut()
                            .find(|t| t.id == tab_id)
                            .ok_or_else(denied)?;
                        t.active_pane = space
                            .layout
                            .tabs
                            .iter()
                            .find(|t| t.id == tab_id)
                            .and_then(|t| t.active_pane.clone());
                    }
                    tab_id
                } else {
                    self.fresh_id('t')
                };
                let space = self.current_space_mut().ok_or_else(denied)?;
                let new = Self::install_local_terminal(space, child.clone(), cwd, window, cx);
                if split.is_some() {
                    space.layout = layout;
                    if let Some(name) = name {
                        new.update(cx, |p, cx| p.rename(name, cx))
                    }
                } else {
                    let name = name.unwrap_or_else(|| {
                        next_numbered_title(space.layout.tabs.iter().map(|t| t.title.as_str()))
                    });
                    space.insert_tab_after_same_kind(
                        TabLayout::new(dest.clone(), name, child.clone()),
                        PaneKindTag::Terminal,
                    );
                }

                if let Some(cmd) = cmd {
                    new.update(cx, |pane, _| pane.launch_agent(cmd));
                }
                if no_focus {
                    space.layout.active_tab = previous;
                    self.sync_pane_visibility(cx);
                    self.persist_layouts(cx);
                    cx.notify()
                } else {
                    self.activate_pane(&dest, &child, window, cx)
                }
                if split.is_none() {
                    self.collaboration
                        .tabs
                        .insert((list.workspace_id, dest.clone()), owner);
                }
                self.collaboration.panes.insert(new.entity_id(), owner);
                self.reconcile_marks(cx);
                if split.is_some() {
                    R::Split(api::SplitResult {
                        tab_id: dest,
                        pane_id: child,
                    })
                } else {
                    R::NewTab(api::NewTabResult {
                        tab_id: dest,
                        pane_id: child,
                    })
                }
            }
            _ => unreachable!(),
        };
        Ok(Some(result))
    }
}
