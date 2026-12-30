use super::{DeckApp, PaneItem, PaneKind, PaneKindTag, Space};
use crate::backend::Backend;
use crate::i18n::tr;
use cob_layout::{SplitDirection, TabLayout};
use gpui_kit::component::{WindowExt as _, notification::Notification};
use gpui_kit::prelude::*;
use gpui_kit::*;
use std::collections::HashSet;
use crate::chat_pane::{ChatPane, ChatPaneEvent};
use cob_server_protocol::ChatRecord;

impl DeckApp {
    pub(super) fn new_chat(&mut self, split:Option<(&str,&str)>, title:Option<String>, window:&mut Window,cx:&mut Context<Self>)->Option<Entity<ChatPane>> {
        self.open_chat_record(split,title,None,window,cx)
    }

    fn open_chat_record(&mut self,split:Option<(&str,&str)>,title:Option<String>,record:Option<ChatRecord>,window:&mut Window,cx:&mut Context<Self>)->Option<Entity<ChatPane>> {
        let Some(backend)=self.current_space().and_then(Space::backend).cloned() else {
            window.push_notification(Notification::info(tr("请先连接工作区")),cx);
            return None;
        };
        {
            let client = backend.client();
            if !client.is_closed()
                && !client.welcome().capabilities.iter().any(|c|c==cob_server_protocol::CAPABILITY_CHAT)
            {
                window.push_notification(Notification::warning(tr("远程 Server 不支持 Agent 对话，请更新 Server")),cx);
                return None;
            }
        }
        let ws=self.host.active_ws.clone();
        let pane=self.fresh_id('p');
        let id=self.fresh_id(if split.is_some(){'s'}else{'t'});
        let space=self.current_space_mut()?;
        if let Some((tab,source))=split {
            if !space.layout.split_pane(tab,source,SplitDirection::Row,id,pane.clone(),0.5) {return None;}
            space.layout.set_active_pane(tab,&pane);
        } else {
            let title = title
                .map(|title| title.trim().to_string())
                .filter(|title| !title.is_empty())
                .unwrap_or_else(|| tr("Agent 对话"));
            let tab=TabLayout::new(id,title,pane.clone());
            space.insert_tab_after_same_kind(tab,PaneKindTag::Chat);
        }
        let chat=Self::install_chat(space,&ws,pane,backend,record,window,cx);
        self.focus_active_tab(window,cx);
        self.reconcile_marks(cx);
        self.sync_pane_visibility(cx);
        self.persist_layouts(cx);
        self.reload_git_info(cx);
        cx.notify();
        Some(chat)
    }

    pub(super) fn install_chat(
        space: &mut Space,
        ws: &str,
        pane_id: String,
        backend: Backend,
        saved: Option<ChatRecord>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Entity<ChatPane> {
        let chat = cx.new(|cx| ChatPane::new(backend, ws.to_owned(), saved, window, cx));
        let sub = Self::chat_subscription(&chat, window, cx);
        space.panes.insert(
            pane_id,
            PaneItem {
                kind: PaneKind::Chat(chat.clone()),
                _sub: Some(sub),
            },
        );
        Self::update_chat_git(space, cx);
        chat
    }

    pub(super) fn chat_subscription(
        chat: &Entity<ChatPane>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Subscription {
        cx.subscribe_in(
            chat,
            window,
            |this, chat, event: &ChatPaneEvent, window, cx| {
                let Some((ws, tab, pane)) = this.host.spaces.iter().find_map(|(id, space)| {
                    let pane = space
                        .panes
                        .iter()
                        .find(|(_, item)| item.chat() == Some(&chat))?
                        .0;
                    Some((
                        id.clone(),
                        space.layout.pane_tab(pane)?.id.clone(),
                        pane.clone(),
                    ))
                }) else {
                    return;
                };
                match event {
                    ChatPaneEvent::Changed | ChatPaneEvent::Finished => {
                        this.persist_layouts(cx);
                        if matches!(event, ChatPaneEvent::Finished) && ws == this.host.active_ws {
                            this.refresh_git(cx);
                            this.check_open_editors(window, cx);
                        }
                        cx.notify();
                    }
                    _ if ws != this.host.active_ws => {}
                    ChatPaneEvent::Switch(record) => {
                        let existing=this.current_space().and_then(|space|space.panes.iter().find_map(|(id,pane)|{
                            let open=pane.chat()?.read(cx).record();
                            if record.session.is_some() && open.agent==record.agent && open.session==record.session {
                                Some((space.layout.pane_tab(id)?.id.clone(),id.clone()))
                            }else{None}
                        }));
                        if let Some((tab,id))=existing {
                            if let Some(title) = &record.title
                                && let Some(target) = this.current_space()
                                    .and_then(|s| s.panes.get(&id)).and_then(PaneItem::chat)
                            {
                                target.update(cx, |pane, cx| pane.set_session_title(title.clone(), cx));
                            }
                            this.activate_pane(&tab,&id,window,cx);
                        } else if record.session.is_some() || chat.read(cx).record().agent == record.agent {
                            // /resume and /clear replace only this leaf. A new
                            // history writer keeps the previous session intact.
                            let Some(backend)=this.host.spaces.get(&ws).and_then(|space|space.backend.clone()) else {
                                return;
                            };
                            let Some(space)=this.host.spaces.get_mut(&ws) else { return; };
                            let pane=Self::install_chat(space,&ws,pane.clone(),backend,Some(record.clone()),window,cx);
                            this.focus_active_tab(window,cx);
                            this.reconcile_marks(cx);
                            this.sync_pane_visibility(cx);
                            this.persist_layouts(cx);
                            if record.session.is_some() {
                                pane.update(cx, |pane, cx| {
                                    pane.ensure_connected(cx);
                                    cx.notify();
                                });
                            }
                            cx.notify();
                        } else if let Some(pane)=this.open_chat_record(None,None,Some(record.clone()),window,cx) {
                            pane.update(cx, |pane, cx| {
                                pane.picker = true;
                                cx.notify();
                            });
                        }
                    }
                    ChatPaneEvent::Split => {
                        this.new_chat(Some((&tab, &pane)), None, window, cx);
                    }
                    ChatPaneEvent::NewTerminal => {
                        this.split_pane(&tab, &pane, SplitDirection::Row, false, window, cx);
                    }
                    ChatPaneEvent::Terminal { title, command } => {
                        // Only target the pane created for this click. A failed split
                        // must never type a launch string into an existing session.
                        let before = this
                            .current_space()
                            .map(|s| s.panes.keys().cloned().collect::<HashSet<_>>())
                            .unwrap_or_default();
                        this.split_pane(&tab, &pane, SplitDirection::Row, false, window, cx);
                        if let Some(space) = this.current_space()
                            && let Some(id) = space.active_pane_id()
                            && !before.contains(id)
                            && let Some(terminal) = space.active_pane().and_then(PaneItem::terminal)
                        {
                            terminal.update(cx, |terminal, cx| {
                                terminal.rename(title.clone(), cx);
                                terminal.launch_agent(command);
                            });
                        }
                    }
                }
            },
        )
    }

    pub(super) fn update_chat_git(space:&Space,cx:&mut Context<Self>){
        for chat in space.panes.values().filter_map(PaneItem::chat) {
            chat.update(cx,|chat,cx|{
                chat.set_git(space.git.branch.clone(),cx);
            });
        }
    }
}
