use super::*;
use cob_server_protocol::{ChatMode, CommandInfo};
use gpui_kit::assets::IconName;
use gpui_kit::component::{
    ActiveTheme as _, Disableable as _, Icon, Sizable as _, StyledExt as _,
    button::{Button, ButtonVariants as _},
    h_flex,
    label::Label,
    scroll::ScrollableElement as _,
    v_flex,
};
use gpui_kit::{AnyElement, div, px, relative};
use std::time::Duration;

#[derive(Default)]
pub(super) struct Permissions {
    pub open: bool,
    pub pending: bool,
    pub current: String,
    pub choices: Vec<ChatMode>,
}

#[derive(Default)]
pub(super) struct Completion {
    token: String,
    rows: Vec<CommandInfo>,
    selected: usize,
    scroll: ScrollHandle,
    pending: Option<cob_fs::Cancellation>,
    error: Option<String>,
}

fn token(text: &str, cursor: usize) -> Option<&str> {
    let before = text.get(..cursor)?;
    let start = before
        .rfind(char::is_whitespace)
        .map_or(0, |i| i + before[i..].chars().next().unwrap().len_utf8());
    let word = &before[start..];
    if start == 0 && word.starts_with(['/', '$']) {
        return Some(word);
    }
    let at = word.rfind('@')?;
    let prefix = &word[..at];
    // Chinese prose often has no space before a mention. Leave email addresses alone.
    if prefix.ends_with(|c: char| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.' | '/')) {
        return None;
    }
    let mention = &word[at..];
    (!mention.contains('"')).then_some(mention)
}

impl Completion {
    pub(super) fn is_resume(&self) -> bool {
        self.token.starts_with("/resume ")
    }
    pub(super) fn begin_resume(&mut self, query: &str) {
        self.close();
        self.token = format!("/resume {query}");
    }

    pub fn open(&self) -> bool {
        !self.token.is_empty()
    }
    pub fn close(&mut self) {
        if let Some(cancel) = self.pending.take() {
            cancel.cancel();
        }
        self.token.clear();
        self.rows.clear();
        self.error = None;
        self.selected = 0;
        self.scroll = ScrollHandle::new();
    }
}

async fn file_rows(
    backend: Backend,
    query: String,
    cancel: cob_fs::Cancellation,
) -> Result<Vec<CommandInfo>, String> {
    use cob_fs::EntryKind;
    let paths: Vec<_> = if query.is_empty() {
        let listing = backend
            .list("", true)
            .resolve()
            .await
            .map_err(|e| e.to_string())?;
        listing
            .entries
            .into_iter()
            .filter(|e| e.kind == EntryKind::File)
            .map(|e| e.path)
            .take(200)
            .collect()
    } else {
        let options = cob_search::SearchOptions {
            fuzzy: true,
            hidden: true,
            limit: 200,
            ..Default::default()
        };
        let found = backend
            .find_names(&query, options, Duration::from_secs(5), Some(cancel))
            .resolve()
            .await
            .map_err(|e| e.to_string())?;
        found
            .hits
            .into_iter()
            .filter(|h| h.kind == EntryKind::File)
            .map(|h| h.path)
            .collect()
    };
    Ok(paths
        .into_iter()
        .map(|name| CommandInfo {
            name,
            hint: String::new(),
            description: String::new(),
        })
        .collect())
}

fn session_hint(meta: &cob_server_protocol::ChatSessionMetadata) -> String {
    let mut parts = Vec::new();
    if let Some(time) = std::time::UNIX_EPOCH.checked_add(Duration::from_secs(meta.modified_secs))
        && let Some(stamp) = cob_brand::time::beijing_log_timestamp(time).get(..16)
    {
        parts.push(stamp.replace('T', " "));
    }
    if let Some(branch) = &meta.branch {
        parts.push(branch.clone());
    }
    let kb = meta.bytes as f64 / 1024.;
    parts.push(if kb >= 1024. {
        format!("{:.1} MB", kb / 1024.)
    } else {
        format!("{kb:.0} KB")
    });
    parts.join("  ·  ")
}

impl ChatPane {
    pub(super) fn update_completion(&mut self, cx: &mut Context<Self>) {
        cx.notify();
        let text = self.input.read(cx).value().to_string();
        if let Some(query) = text.strip_prefix("/resume ")
            && self.can_chat()
        {
            self.show_sessions(query, cx);
            return;
        }
        self.completion.close();
        let input = self.input.read(cx);
        let Some(word) = token(&text, input.cursor()) else {
            return;
        };
        if !self.can_chat() {
            return;
        }
        self.picker = false;
        self.permissions.open = false;
        self.completion.token = word.to_owned();
        if let Some(query) = word.strip_prefix('@') {
            let cancel = cob_fs::Cancellation::new();
            self.completion.pending = Some(cancel.clone());
            let backend = self.backend.clone();
            let query = query.to_owned();
            cx.spawn(async move |this, cx| {
                cx.background_executor()
                    .timer(Duration::from_millis(90))
                    .await;
                if cancel.is_cancelled() {
                    return;
                }
                let result = file_rows(backend, query, cancel.clone()).await;
                let _ = this.update(cx, |this, cx| {
                    if cancel.is_cancelled() {
                        return;
                    }
                    this.completion.pending = None;
                    match result {
                        Ok(rows) => this.completion.rows = rows,
                        Err(message) => this.completion.error = Some(message),
                    }
                    cx.notify();
                });
            })
            .detach();
        } else {
            self.ensure_connected(cx);
            self.refresh_commands();
        }
    }

    #[cfg(test)]
    pub(crate) fn completion_snapshot(&self, cx: &App) -> (String, usize, String, usize, usize) {
        let input = self.input.read(cx);
        (
            input.value().to_string(),
            input.cursor(),
            self.completion.token.clone(),
            self.completion.rows.len(),
            self.completion.selected,
        )
    }

    pub(super) fn refresh_sessions(&mut self) {
        let state = &mut self.completion;
        let Some(query) = state.token.strip_prefix("/resume ") else {
            return;
        };
        let query = query.trim().to_lowercase();
        state.rows = self
            .sessions
            .items
            .iter()
            .filter(|item| Some(&item.id) != self.record.session.as_ref())
            .filter(|item| {
                item.title.to_lowercase().contains(&query)
                    || item.id.to_lowercase().contains(&query)
            })
            .map(|item| CommandInfo {
                name: item.title.clone(),
                hint: item.metadata.as_ref().map(session_hint).unwrap_or_default(),
                description: item.id.clone(),
            })
            .collect();
        state.error = self.sessions.error.clone();
        state.selected = 0;
    }

    pub(super) fn refresh_commands(&mut self) {
        if self.completion.is_resume() || !self.completion.token.starts_with(['/', '$']) {
            return;
        }
        let builtins = if self.completion.token.starts_with('/') {
            self.builtins()
        } else {
            vec![]
        };
        let state = &mut self.completion;
        let query = state.token[1..].to_lowercase();
        let mut rows: Vec<_> = self
            .suggestions
            .iter()
            .filter(|s| !builtins.iter().any(|b| b.name == s.name))
            .cloned()
            .collect();
        rows.splice(..0,builtins);
        rows.retain(|s| {
            s.name
                .trim_start_matches(['/', '$'])
                .to_lowercase()
                .contains(&query)
        });
        if !query.is_empty() {
            rows.sort_by_key(|row| {
                let name = row.name.trim_start_matches(['/', '$']).to_lowercase();
                (name != query, !name.starts_with(&query))
            });
        }
        state.rows = rows;
        state.selected = 0;
    }

    pub(super) fn move_completion(&mut self, up: bool, cx: &mut Context<Self>) {
        let state = &mut self.completion;
        let count = state.rows.len();
        if count == 0 || self.input.read(cx).is_composing() {
            return;
        }
        state.selected = (state.selected + if up { count - 1 } else { 1 }) % count;
        state.scroll.scroll_to_item(state.selected);
        cx.stop_propagation();
        cx.notify();
    }

    pub(super) fn accept_selected(&mut self, w: &mut Window, cx: &mut Context<Self>) -> bool {
        let state = &self.completion;
        if state.is_resume() {
            if let Some(row) = state.rows.get(state.selected) {
                self.resume_selected(row.description.clone(), w, cx);
            }
            return true;
        }
        let Some(row) = state.rows.get(state.selected) else {
            return state.pending.is_some() || matches!(state.token.as_str(), "/" | "$" | "@");
        };
        let input = self.input.read(cx);
        let cursor = input.cursor();
        if input.is_composing() {
            return false;
        }
        if token(&input.value().to_string(), cursor) != Some(state.token.as_str()) {
            self.completion.close();
            cx.notify();
            return false;
        }
        let start = cursor - state.token.len();
        if start == 0 && cursor == input.value().len() && state.token.starts_with('/') {
            let name = row.name.clone();
            if self.builtins().iter().any(|b| b.name == name) {
                return self.run_builtin(&name, w, cx);
            }
        }
        let replacement = if state.token.starts_with('@') {
            let path = if row.name.contains(['"', '\\']) || row.name.contains(char::is_whitespace) {
                serde_json::to_string(&row.name).unwrap()
            } else {
                row.name.clone()
            };
            format!("@{path} ")
        } else {
            format!("{} ", row.name)
        };
        self.completion.close();
        self.input.update(cx, |s, cx| {
            s.set_selected_range(start..cursor, cx);
            s.replace(replacement, w, cx);
        });
        self.focus(w, cx);
        cx.notify();
        true
    }

    pub(super) fn completion_panel(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let state = &self.completion;
        if !state.open() {
            return None;
        }
        let files = state.token.starts_with('@');
        let muted = cx.theme().muted_foreground;
        let mut list = v_flex()
            .id("chat-suggestions")
            .overflow_y_scroll()
            .track_scroll(&state.scroll)
            .max_h(px(278.))
            .gap_1();
        if state.rows.is_empty() {
            let status = state.error.clone().unwrap_or_else(|| {
                if state.is_resume() {
                    if self.sessions.loading {
                        tr("正在加载…")
                    } else {
                        tr("未找到匹配的历史会话")
                    }
                } else if state.pending.is_some() || (!files && !self.ready) {
                    tr("正在加载…")
                } else if files {
                    tr("未找到文件")
                } else {
                    tr("没有匹配的命令")
                }
            });
            list = list.child(Label::new(status).text_sm().text_color(muted).p_2());
        }
        for (i, row) in state.rows.iter().enumerate() {
            let selected = i == state.selected;
            let mut item = v_flex()
                .id(("chat-suggestion", i))
                .flex_shrink_0()
                .cursor_pointer()
                .px_2()
                .py_1()
                .rounded_md()
                .border_1()
                .border_color(if selected {
                    cx.theme().border
                } else {
                    cx.theme().border.opacity(0.)
                })
                .when(selected, |v| v.bg(cx.theme().muted))
                .hover(|s| s.bg(cx.theme().muted))
                .on_mouse_down(
                    gpui_kit::MouseButton::Left,
                    cx.listener(move |this, _, w, cx| {
                        w.prevent_default();
                        this.completion.selected = i;
                        this.accept_selected(w, cx);
                    }),
                );
            if state.is_resume() {
                item = item
                    .child(Label::new(row.name.clone()).text_sm().font_semibold()
                        .w_full().whitespace_nowrap().overflow_hidden().text_ellipsis())
                    .child(Label::new(if row.hint.is_empty() { row.description.clone() } else { row.hint.clone() })
                        .text_xs().text_color(muted).w_full().whitespace_nowrap().overflow_hidden().text_ellipsis());
            } else if files {
                let (parent, name) = row.name.rsplit_once('/').unwrap_or(("", &row.name));
                let icon = match name.rsplit('.').next().unwrap_or_default() {
                    "rs" | "ts" | "tsx" | "js" | "py" | "go" | "json" | "toml" => {
                        IconName::FileCode
                    }
                    "png" | "jpg" | "jpeg" | "gif" | "webp" => IconName::Image,
                    _ => IconName::FileText,
                };
                item = item.child(
                    h_flex()
                        .h(px(25.))
                        .gap_2()
                        .items_center()
                        .child(Icon::new(icon).small().text_color(muted))
                        .child(
                            Label::new(name.to_owned())
                                .text_sm()
                                .whitespace_nowrap()
                                .overflow_hidden()
                                .text_ellipsis(),
                        )
                        .child(
                            Label::new(parent.to_owned())
                                .text_xs()
                                .text_color(muted)
                                .min_w_0()
                                .overflow_hidden()
                                .whitespace_nowrap()
                                .text_ellipsis(),
                        ),
                );
            } else {
                item = item
                    .child(
                        h_flex()
                            .gap_2()
                            .items_center()
                            .child(Label::new(row.name.clone()).font_semibold().text_sm())
                            .child(Label::new(row.hint.clone()).text_xs().text_color(muted)),
                    )
                    .when(!row.description.is_empty(), |v| {
                        v.child(
                            Label::new(row.description.clone())
                                .text_xs()
                                .whitespace_nowrap()
                                .overflow_hidden()
                                .text_ellipsis()
                                .text_color(muted),
                        )
                    });
            }
            list = list.child(item);
        }
        Some(
            v_flex()
                .absolute()
                .left_0()
                .right_0()
                .bottom(relative(1.))
                .mb_1()
                .p_1()
                .occlude()
                .rounded_lg()
                .border_1()
                .border_color(cx.theme().border)
                .bg(cx.theme().background)
                .shadow_lg()
                .on_mouse_down_out(cx.listener(|this, _, _, cx| {
                    this.completion.close();
                    cx.notify();
                }))
                .when(!files, |panel| {
                    panel.child(
                        Label::new(if state.is_resume() {
                            tr("历史会话")
                        } else {
                            tr("命令")
                        })
                        .px_2()
                        .py_1()
                        .font_semibold()
                        .text_xs()
                        .text_color(muted),
                    )
                })
                .child(div().child(list).vertical_scrollbar(&state.scroll))
                .into_any_element(),
        )
    }

    fn mode_label(&self, mode: &ChatMode) -> (String, IconName) {
        if matches!(chat::driver(&self.record.agent), Some(chat::Driver::Acp(_))) {
            return (mode.name.clone(), IconName::Shield);
        }
        match mode.id.as_str() {
            "default" => (tr("请求批准"), IconName::Hand),
            "acceptEdits" => (tr("接受编辑"), IconName::FilePen),
            "auto" => (tr("替我批准"), IconName::ShieldCheck),
            "bypassPermissions" => (tr("完全访问"), IconName::ShieldAlert),
            _ => (mode.name.clone(), IconName::Shield),
        }
    }

    fn next_turn_permissions(&self) -> bool {
        self.running() && matches!(chat::driver(&self.record.agent), Some(chat::Driver::Codex))
    }

    pub(super) fn permission_button(&self, cx: &mut Context<Self>) -> AnyElement {
        let state = &self.permissions;
        let (label, icon) = state
            .choices
            .iter()
            .find(|m| m.id == state.current)
            .map(|m| self.mode_label(m))
            .unwrap_or_else(|| (tr("权限控制"), IconName::Shield));
        Button::new("chat-permission")
            .small()
            .ghost()
            .icon(icon)
            .tooltip(if self.next_turn_permissions() {
                format!("{label} · {}", tr("权限更改从下一轮生效"))
            } else { label })
            .disabled(!self.can_chat() || self.stopping || state.pending)
            .on_click(cx.listener(|this, _, _, cx| {
                this.picker = false;
                this.completion.close();
                this.permissions.open = true;
                this.ensure_connected(cx);
                cx.notify();
            }))
            .into_any_element()
    }

    pub(super) fn permission_panel(&self, cx: &mut Context<Self>) -> AnyElement {
        let mut panel = v_flex()
            .absolute()
            .left(px(36.))
            .bottom(px(42.))
            .w(px(228.))
            .max_w(relative(1.))
            .rounded_lg()
            .bg(cx.theme().background)
            .border_1()
            .border_color(cx.theme().border)
            .shadow_lg()
            .p_1()
            .occlude()
            .on_mouse_down_out(cx.listener(|this, _, _, cx| {
                this.permissions.open = false;
                cx.notify();
            }));
        if self.next_turn_permissions() && !self.permissions.choices.is_empty() {
            panel = panel.child(Label::new(tr("权限更改从下一轮生效"))
                .p_2().text_xs().text_color(cx.theme().muted_foreground));
        }
        if self.permissions.choices.is_empty() {
            panel = panel.child(
                div()
                    .p_2()
                    .text_sm()
                    .text_color(cx.theme().muted_foreground)
                    .child(if self.ready {
                        tr("此 Agent 自行管理权限")
                    } else {
                        tr("正在加载…")
                    }),
            );
        }
        let mut rows = v_flex()
            .id("chat-modes")
            .max_h(px(230.))
            .overflow_y_scroll();
        for (ix, mode) in self.permissions.choices.iter().enumerate() {
            let (label, icon) = self.mode_label(mode);
            let id = mode.id.clone();
            let active = id == self.permissions.current;
            rows = rows.child(
                h_flex()
                    .id(("chat-mode", ix))
                    .debug_selector(move || format!("chat-mode-{ix}"))
                    .items_center()
                    .gap_2()
                    .h(px(34.))
                    .flex_shrink_0()
                    .rounded_md()
                    .px_2()
                    .cursor_pointer()
                    .hover(|s| s.bg(cx.theme().muted))
                    .child(
                        div()
                            .w(px(14.))
                            .when(active, |v| v.child(Icon::new(IconName::Check).xsmall())),
                    )
                    .when(id == "bypassPermissions", |v| {
                        v.text_color(cx.theme().danger)
                    })
                    .child(Icon::new(icon).small())
                    .child(
                        Label::new(label)
                            .text_sm()
                            .overflow_hidden()
                            .whitespace_nowrap()
                            .text_ellipsis(),
                    )
                    .on_click(cx.listener(move |this, _, w, cx| {
                        this.permissions.open = false;
                        if this.permissions.current != id
                            && !this.stopping && !this.permissions.pending
                            && this.command(ChatInput::SetMode { id: id.clone() }, cx)
                        {
                            this.permissions.pending = true;
                        }
                        this.focus(w, cx);
                        cx.notify();
                    })),
            );
        }
        panel.child(rows).into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn chat_completion_only_uses_the_current_word() {
        for (text, expected) in [
            ("/pl", Some("/pl")),
            ("$help", Some("$help")),
            ("解释 @src/main.rs", Some("@src/main.rs")),
            ("前文　@中文", Some("@中文")),
            ("a@b", None),
            ("看看@main", Some("@main")),
            ("/cmd arg", None),
            ("a /cmd", None),
            ("@", Some("@")),
            ("@file ", None),
        ] {
            assert_eq!(token(text, text.len()), expected);
        }
        assert_eq!(token("see @src later", 8), Some("@src"));
    }

    #[test]
    fn chat_file_candidates_use_workspace_root_and_nested_index() {
        let root = std::env::temp_dir().join(format!("chat-search-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(root.join("src")).unwrap();
        let root_file = root.join(".gitignore");
        let nested = root.join("src/main.rs");
        std::fs::write(&root_file, "").unwrap();
        std::fs::write(&nested, "").unwrap();
        let backend = Backend::local(&root).unwrap();
        runtime::runtime().block_on(async {
            let rows = file_rows(backend.clone(), String::new(), Default::default())
                .await
                .unwrap();
            assert!(rows.iter().any(|row| row.name == ".gitignore"));
            let rows = file_rows(backend, "main".into(), Default::default())
                .await
                .unwrap();
            assert!(rows.iter().any(|row| row.name == "src/main.rs"));
        });
        std::fs::remove_file(nested).unwrap();
        std::fs::remove_file(root_file).unwrap();
        std::fs::remove_dir(root.join("src")).unwrap();
        std::fs::remove_dir(root).unwrap();
    }
}
