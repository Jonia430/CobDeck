//! Composer commands are resolved locally before a prompt is sent to the provider.
use super::*;
use cob_server_protocol::{ChatSessionSummary, CommandInfo};
use std::collections::HashMap;

#[derive(Default)]
pub(super) struct Sessions {
    pub items: Vec<ChatSessionSummary>,
    local: HashMap<String, String>,
    pub loading: bool,
    local_pending: bool,
    provider_pending: bool,
    pub error: Option<String>,
}

fn local_history(
    dir: &std::path::Path,
    workspace: &str,
    root: &str,
    agent: &str,
) -> Vec<(ChatSessionSummary, String)> {
    let Ok(files) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut paths: Vec<_> = files
        .flatten()
        .filter_map(|entry| {
            let path = entry.path();
            let id = path.file_stem()?.to_str()?;
            if path.extension()?.to_str()? != "json"
                || uuid::Uuid::parse_str(id).is_err()
                || !entry.file_type().ok()?.is_file()
            {
                return None;
            }
            let meta = entry.metadata().ok()?;
            (meta.len() <= 4 * 1024 * 1024).then_some((meta.modified().ok()?, path))
        })
        .collect();
    paths.sort_unstable_by_key(|(timestamp, _)| std::cmp::Reverse(*timestamp));
    paths
        .into_iter()
        .take(250)
        .filter_map(|(_, path)| {
            let h: History = serde_json::from_slice(&std::fs::read(&path).ok()?).ok()?;
            if h.workspace != workspace || h.root != root || h.agent != agent {
                return None;
            }
            let id = h.session.filter(|s| chat::valid_session_id(s))?;
            let title = chat::prompt_title(&h.turns.first()?.prompt);
            Some((
                ChatSessionSummary { id, title, metadata: None },
                path.file_stem()?.to_str()?.to_string(),
            ))
        })
        .collect()
}

impl ChatPane {
    pub(super) fn builtins(&self) -> Vec<CommandInfo> {
        let codex = self.record.agent == "codex";
        let mut commands = vec![
            ("/resume", tr("恢复当前工作区的历史会话")),
            ("/clear", tr("使用当前 Agent 开始新对话，保留原会话")),
            ("/model", tr("选择 Agent、模型和思考强度")),
            ("/permissions", tr("权限控制")),
            ("/status", if codex { tr("查看会话状态、模型、套餐和剩余额度") } else { tr("查看当前 Agent、模型和会话 ID") }),
            ("/usage", if codex { tr("查看 Token 用量和账户额度") } else { tr("查看 Agent 报告的 Token 用量") }),
        ];
        if matches!(
            chat::driver(&self.record.agent),
            Some(chat::Driver::Codex | chat::Driver::Claude | chat::Driver::Pi)
        ) {
            commands.push(("/compact", tr("压缩当前会话上下文")));
        }
        commands
            .into_iter()
            .map(|(name, description)| CommandInfo {
                name: name.into(),
                hint: String::new(),
                description,
            })
            .collect()
    }

    pub(crate) fn open_session(
        &self,
        agent: String,
        session: Option<String>,
        history: Option<String>,
        cx: &mut Context<Self>,
    ) {
        cx.emit(ChatPaneEvent::Switch(ChatRecord {
            agent,
            title: session.as_ref().and_then(|id| self.sessions.items.iter()
                .find(|item| &item.id == id && item.title != item.id && !item.title.trim().is_empty())
                .map(|item| item.title.clone())),
            session,
            history_id: history.unwrap_or_else(|| uuid::Uuid::new_v4().to_string()),
        }));
    }

    pub(crate) fn notice_text(&self) -> Option<String> {
        match self.notice.as_ref()? {
            Notice::Message(text) => Some(text.clone()),
            Notice::Usage => Some(self.usage
                .map(|(input, output)| format!("{} · ↑ {input} · ↓ {output} tokens", tr("最近一次用量报告")))
                .unwrap_or_else(|| tr("当前会话尚无用量报告"))),
            Notice::Status => {
                // The thread and model can arrive after the command was accepted.
                let state = if !self.approvals.is_empty() {
                    tr("等待授权")
                } else if self.stopping {
                    tr("正在停止…")
                } else if self.running() {
                    tr("正在处理…")
                } else if self.ready {
                    tr("已连接")
                } else if self.commands.is_some() {
                    tr("连接中")
                } else {
                    tr("未连接")
                };
                let model = self.models.iter()
                    .find(|m| Some(&m.id) == self.model.as_ref())
                    .map(|m| m.name.clone())
                    .or_else(|| self.model.clone())
                    .unwrap_or_else(|| tr("默认模型"));
                let id = self.record.session.as_deref().unwrap_or("—");
                Some(format!("/status  ·  {}  ·  {state}  ·  {model}  ·  ID {id}", self.title()))
            }
        }
    }

    pub(super) fn run_builtin(
        &mut self,
        text: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if !text.starts_with('/') {
            return false;
        }
        let cmd = text.split_whitespace().next().unwrap_or_default();
        if !self.builtins().iter().any(|c| c.name == cmd) {
            return false;
        }
        let read_only = matches!(cmd, "/status" | "/usage");
        if !read_only && (self.permissions.pending || self.stopping
            || (self.running() && cmd != "/permissions")) {
            return true;
        }
        let args = text[cmd.len()..].trim();
        if cmd == "/resume" {
            let value = format!("/resume {args}");
            self.input.update(cx, |s, cx| {
                s.set_value(value.clone(), window, cx);
                s.set_selected_range(value.len()..value.len(), cx);
            });
            self.focus(window, cx);
            self.show_sessions(args, cx);
            return true;
        }
        if !args.is_empty() {
            self.error = Some(format!("{cmd} · {}", tr("请从菜单选择选项")));
            cx.notify();
            return true;
        }
        self.completion.close();
        if !read_only {
            self.error = None;
        }
        self.notice = None;
        self.input.update(cx, |s, cx| s.set_value("", window, cx));
        match cmd {
            "/clear" => self.open_session(self.record.agent.clone(), None, None, cx),
            "/model" => {
                self.ensure_connected(cx);
                self.picker = true;
                self.search.update(cx, |s, cx| s.set_value("", window, cx));
                self.search.read(cx).focus_handle(cx).focus(window, cx);
            }
            "/permissions" => {
                self.ensure_connected(cx);
                self.permissions.open = true;
            }
            "/status" | "/usage" => {
                if cmd == "/status" {
                    self.ensure_connected(cx);
                }
                self.notice = Some(if cmd == "/status" { Notice::Status } else { Notice::Usage });
                self.refresh_account(cx);
            }
            "/compact" if self.ready && !self.turns.is_empty() => {
                if self.command(ChatInput::Compact, cx) {
                    self.turns.push(Turn {
                        prompt: cmd.to_string(),
                        interrupted: true,
                        ..Default::default()
                    });
                    self.busy_since = Some(Instant::now());
                    self.scroll.scroll_to_bottom();
                    cx.emit(ChatPaneEvent::Changed);
                }
            }
            "/compact" => self.notice = Some(Notice::Message(tr("请先完成一轮对话"))),
            _ => unreachable!(),
        }
        cx.notify();
        true
    }

    pub(super) fn show_sessions(&mut self, query: &str, cx: &mut Context<Self>) {
        if !self.completion.is_resume() {
            self.sessions = Sessions {
                loading: true,
                local_pending: true,
                provider_pending: true,
                ..Default::default()
            };
            self.ensure_connected(cx);
            if !self.command(ChatInput::ListSessions, cx) {
                return;
            }
            let generation = self.generation;
            let (workspace, root, agent) = (
                self.workspace.clone(),
                self.root.clone(),
                self.record.agent.clone(),
            );
            let dir = prefs::state_dir().join("chats");
            cx.spawn(async move |this, cx| {
                let rows = cx
                    .background_executor()
                    .spawn(async move { local_history(&dir, &workspace, &root, &agent) })
                    .await;
                let _ = this.update(cx, |this, cx| {
                    if generation != this.generation {
                        return;
                    }
                    for (row, history) in rows {
                        if this.sessions.local.contains_key(&row.id) {
                            continue;
                        }
                        this.sessions.local.insert(row.id.clone(), history);
                        if !this.sessions.items.iter().any(|v| v.id == row.id) {
                            this.sessions.items.push(row);
                        }
                    }
                    this.sessions.local_pending = false;
                    this.sessions.loading = this.sessions.provider_pending;
                    this.refresh_sessions();
                    cx.notify();
                });
            })
            .detach();
        }
        self.completion.begin_resume(query);
        self.refresh_sessions();
        cx.notify();
    }

    pub(super) fn session_results(
        &mut self,
        items: Vec<ChatSessionSummary>,
        error: Option<String>,
        cx: &mut Context<Self>,
    ) {
        // Keep provider titles and ordering even when the local scan finishes first.
        let mut seen = HashSet::new();
        self.sessions.items = items.into_iter()
            .chain(std::mem::take(&mut self.sessions.items))
            .filter(|row| chat::valid_session_id(&row.id) && seen.insert(row.id.clone()))
            .collect();
        self.sessions.error = error;
        self.sessions.provider_pending = false;
        self.sessions.loading = self.sessions.local_pending;
        self.refresh_sessions();
        cx.notify();
    }

    pub(super) fn resume_selected(
        &mut self,
        id: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.running() || !self.sessions.items.iter().any(|s| s.id == id) {
            return;
        }
        self.completion.close();
        self.input.update(cx, |s, cx| s.set_value("", window, cx));
        self.open_session(
            self.record.agent.clone(),
            Some(id.clone()),
            self.sessions.local.get(&id).cloned(),
            cx,
        );
        cx.notify();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn chat_resume_limits_saved_history_to_the_workspace_and_agent() {
        let dir = std::env::temp_dir().join(uuid::Uuid::new_v4().to_string());
        std::fs::create_dir(&dir).unwrap();
        let file = dir.join(format!("{}.json", uuid::Uuid::new_v4()));
        let h = History {
            workspace: "w".into(),
            root: "/repo".into(),
            agent: "claude".into(),
            session: Some("s1".into()),
            turns: vec![Turn {
                prompt: "title".into(),
                ..Default::default()
            }],
        };
        std::fs::write(&file, serde_json::to_vec(&h).unwrap()).unwrap();
        assert_eq!(local_history(&dir, "w", "/repo", "claude")[0].0.id, "s1");
        assert!(local_history(&dir, "w", "/repo", "codex").is_empty());
        assert!(local_history(&dir, "other", "/repo", "claude").is_empty());
        assert!(local_history(&dir, "w", "/other", "claude").is_empty());
        std::fs::remove_file(file).unwrap();
        std::fs::remove_dir(dir).unwrap();
    }
}
