use super::*;
use cob_server_protocol::ChatRecord;

impl DeckApp {
    pub(super) fn new_chat(&mut self, split:Option<(&str,&str)>, title:Option<String>, window:&mut Window,cx:&mut Context<Self>)->Option<Entity<ChatPane>> {
        let Some(backend)=self.current_space().and_then(Space::backend).cloned() else {
            window.push_notification(Notification::info(tr("请先连接工作区")),cx);
            return None;
        };
        if let Backend::Server(fs)=&backend {
            let client=fs.client();
            if !client.is_closed()
                && !client.welcome().capabilities.iter().any(|c|c==cob_server_protocol::CAPABILITY_CHAT)
            {
                window.push_notification(Notification::warning(tr("远程 Server 不支持 Agent 对话，请更新 Server")),cx);
                return None;
            }
        }
        let ws=self.active_ws.clone();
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
        let chat=Self::install_chat(space,&ws,pane,backend,None,window,cx);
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
                let Some((ws, tab, pane)) = this.spaces.iter().find_map(|(id, space)| {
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
                        if let Some(space) = this.spaces.get_mut(&ws)
                            && let Some(current) = space.layout.pane_tab(&pane)
                            && current.leaves().len() == 1
                            && current.title == tr("Agent 对话")
                        {
                            let topic = chat.read(cx).topic();
                            if topic != chat.read(cx).title().as_ref() {
                                space.layout.rename_tab(&tab, &topic);
                            }
                        }
                        this.persist_layouts(cx);
                        if matches!(event, ChatPaneEvent::Finished) && ws == this.active_ws {
                            this.refresh_git(cx);
                            this.check_open_editors(window, cx);
                        }
                        cx.notify();
                    }
                    _ if ws != this.active_ws => {}
                    ChatPaneEvent::Close => this.close_pane(&pane, window, cx),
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
                    ChatPaneEvent::Review => {
                        if !this.tool_visible {
                            this.toggle_tool_dock(window, cx);
                        }
                        this.set_tool_tab(ToolKind::Git, cx);
                        this.refresh_git(cx);
                    }
                    ChatPaneEvent::Diff { path, staged } => {
                        let orig = this
                            .current_space()
                            .and_then(|space| {
                                space
                                    .git
                                    .files
                                    .iter()
                                    .find(|f| f.path == *path && f.staged == *staged)
                            })
                            .and_then(|row| row.orig_path.clone());
                        this.open_diff(&ws, path, orig.as_deref(), *staged, window, cx);
                    }
                }
            },
        )
    }

    pub(super) fn update_chat_git(space:&Space,cx:&mut Context<Self>){
        for chat in space.panes.values().filter_map(PaneItem::chat) {
            chat.update(cx,|chat,cx|{
                chat.set_git(space.git.branch.clone(),space.git.files.iter().map(|f|(f.path.clone(),f.staged)).collect(),cx);
            });
        }
    }
}
