use crate::{i18n::tr, prefs};
use cob_term_gpui::TerminalView;
use gpui_kit::component::{
    ActiveTheme as _, Sizable as _, WindowExt as _,
    button::{Button, ButtonVariants as _},
    h_flex,
    input::{Input, InputEvent, InputState},
    v_flex,
};
use gpui_kit::prelude::*;
use gpui_kit::{
    App, Context, Entity, Focusable as _, Render, Subscription, WeakEntity, Window, div, px,
};
use std::path::Path;

#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
struct Command {
    name: String,
    text: String,
}

impl Command {
    fn matches(&self, query: &str) -> bool {
        let content = format!("{} {}", self.name, self.text).to_lowercase();
        query
            .split_whitespace()
            .all(|word| content.contains(&word.to_lowercase()))
    }

    fn validate(&self) -> Result<(), String> {
        if self.text.trim().is_empty() || self.text.chars().any(char::is_control) {
            return Err(tr("请填写单行命令，不能包含控制字符"));
        }
        Ok(())
    }
}

fn load(path: &Path) -> Result<Vec<Command>, String> {
    match std::fs::read(path) {
        Ok(bytes) => serde_json::from_slice(&bytes).map_err(|e| e.to_string()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(vec![]),
        Err(e) => Err(e.to_string()),
    }
}

fn save(path: &Path, previous: &[Command], commands: &[Command]) -> Result<(), String> {
    if load(path)? != previous {
        return Err(tr("命令列表已更改，请重新打开"));
    }
    let bytes = serde_json::to_vec_pretty(commands).map_err(|e| e.to_string())?;
    cob_persist::write_atomic(path, &bytes).map_err(|e| e.to_string())
}

struct Picker {
    target: Option<WeakEntity<TerminalView>>,
    commands: Vec<Command>,
    query: Entity<InputState>,
    name: Entity<InputState>,
    text: Entity<InputState>,
    editing: Option<usize>,
    deleting: bool,
    error: Option<String>,
    _search: Subscription,
}

fn path() -> std::path::PathBuf {
    prefs::ensure_state_dir().join("quick-commands.json")
}

pub(crate) fn open(target: Option<WeakEntity<TerminalView>>, window: &mut Window, cx: &mut App) {
    let picker =
        cx.new(|cx: &mut Context<Picker>| {
            let query = cx.new(|cx| InputState::new(window, cx).placeholder(tr("搜索名称或命令")));
            let name = cx.new(|cx| InputState::new(window, cx).placeholder(tr("命令名称（可选）")));
            let text = cx.new(|cx| InputState::new(window, cx).placeholder(tr("输入单行命令")));
            let search =
                cx.subscribe_in(&query, window, |this, _, event: &InputEvent, window, cx| {
                    match event {
                        InputEvent::Change => cx.notify(),
                        InputEvent::PressEnter { .. } if this.editing.is_none() => {
                            let query = this.query.read(cx).value();
                            if let Some(index) =
                                this.commands.iter().position(|cmd| cmd.matches(&query))
                            {
                                this.insert(index, window, cx);
                            }
                        }
                        _ => {}
                    }
                });
            let (commands, error) = match load(&path()) {
                Ok(commands) => (commands, None),
                Err(e) => (vec![], Some(e)),
            };
            Picker {
                target,
                commands,
                query,
                name,
                text,
                editing: None,
                deleting: false,
                error,
                _search: search,
            }
        });
    let focus = picker.read(cx).query.read(cx).focus_handle(cx);
    window.open_dialog(cx, move |dialog, _, _| {
        dialog
            .w(px(620.))
            .title(tr("快捷命令"))
            // The search field handles Enter. A miss must leave the dialog open.
            .on_ok(|_, _, _| false)
            .child(picker.clone())
    });
    window.focus(&focus, cx);
}

impl Picker {
    fn insert(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(command) = self.commands.get(index) else {
            return;
        };
        let focus = self.target.as_ref().and_then(|target| {
            target
                .update(cx, |view, cx| {
                    view.insert_command(&command.text, cx)
                        .then(|| view.focus_handle.clone())
                })
                .ok()
                .flatten()
        });
        if let Some(focus) = focus {
            window.close_dialog(cx);
            window.focus(&focus, cx);
        } else {
            self.error = Some(tr("请先切换到空闲的终端提示符"));
            cx.notify();
        }
    }

    fn edit(&mut self, index: Option<usize>, window: &mut Window, cx: &mut Context<Self>) {
        self.editing = index;
        self.deleting = false;
        self.error = None;
        let command = index.and_then(|i| self.commands.get(i));
        self.name.update(cx, |input, cx| {
            input.set_value(
                command.map(|c| c.name.clone()).unwrap_or_default(),
                window,
                cx,
            )
        });
        self.text.update(cx, |input, cx| {
            input.set_value(
                command.map(|c| c.text.clone()).unwrap_or_default(),
                window,
                cx,
            )
        });
        let field = if index.is_some() {
            &self.name
        } else {
            &self.query
        };
        window.focus(&field.read(cx).focus_handle(cx), cx);
        cx.notify();
    }

    fn commit(&mut self, delete: bool, window: &mut Window, cx: &mut Context<Self>) {
        let Some(index) = self.editing else { return };
        let mut next = self.commands.clone();
        if delete {
            if !self.deleting {
                self.deleting = true;
                cx.notify();
                return;
            }
            next.remove(index);
        } else {
            let command = Command {
                name: self.name.read(cx).value().trim().to_owned(),
                text: self.text.read(cx).value().to_string(),
            };
            if let Err(e) = command.validate() {
                self.error = Some(e);
                cx.notify();
                return;
            }
            if index == next.len() {
                next.insert(0, command)
            } else {
                next[index] = command
            }
        }
        if let Err(e) = save(&path(), &self.commands, &next) {
            self.error = Some(e);
            cx.notify();
            return;
        }
        self.commands = next;
        self.query
            .update(cx, |input, cx| input.set_value("", window, cx));
        self.edit(None, window, cx);
    }
}

impl Render for Picker {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let muted = cx.theme().muted_foreground;
        let hover = cx.theme().muted;
        let body = v_flex().gap_3().w_full().text_sm();
        let body = if let Some(index) = self.editing {
            body.child(Input::new(&self.name))
                .child(Input::new(&self.text))
                .child(
                    div()
                        .text_xs()
                        .text_color(muted)
                        .child(tr("命令以明文保存在本机，请勿保存密码或密钥")),
                )
                .child(
                    h_flex()
                        .gap_2()
                        .when(index < self.commands.len(), |row| {
                            row.child(
                                Button::new("delete-command")
                                    .danger()
                                    .label(if self.deleting {
                                        tr("确认删除")
                                    } else {
                                        tr("删除")
                                    })
                                    .on_click(
                                        cx.listener(|this, _, w, cx| this.commit(true, w, cx)),
                                    ),
                            )
                        })
                        .child(div().flex_1())
                        .child(
                            Button::new("cancel-command")
                                .label(tr("取消"))
                                .on_click(cx.listener(|this, _, w, cx| this.edit(None, w, cx))),
                        )
                        .child(
                            Button::new("save-command")
                                .primary()
                                .label(tr("保存"))
                                .on_click(cx.listener(|this, _, w, cx| this.commit(false, w, cx))),
                        ),
                )
        } else {
            let query = self.query.read(cx).value();
            let mut list = v_flex()
                .id("quick-command-list")
                .h(px(300.))
                .overflow_y_scroll();
            let mut empty = true;
            for (i, cmd) in self
                .commands
                .iter()
                .enumerate()
                .filter(|(_, cmd)| cmd.matches(&query))
            {
                empty = false;
                let entry = v_flex()
                    .id(("insert-command", i))
                    .flex_1()
                    .min_w_0()
                    .p_2()
                    .rounded_md()
                    .cursor_pointer()
                    .hover(move |el| el.bg(hover))
                    .when(!cmd.name.is_empty(), |el| {
                        el.child(div().truncate().child(cmd.name.clone()))
                    })
                    .child(div().truncate().text_color(muted).child(cmd.text.clone()))
                    .on_click(cx.listener(move |this, _, w, cx| this.insert(i, w, cx)));
                list = list.child(
                    h_flex().flex_shrink_0().gap_2().child(entry).child(
                        Button::new(("edit-command", i))
                            .ghost()
                            .small()
                            .label(tr("编辑"))
                            .on_click(cx.listener(move |this, _, w, cx| this.edit(Some(i), w, cx))),
                    ),
                );
            }
            if empty {
                list = list.child(div().p_3().text_color(muted).child(
                    if self.commands.is_empty() {
                        tr("暂无快捷命令")
                    } else {
                        tr("未找到匹配的命令")
                    },
                ));
            }
            body.child(
                h_flex()
                    .gap_2()
                    .child(div().flex_1().min_w_0().child(Input::new(&self.query)))
                    .child(
                        Button::new("add-command")
                            .primary()
                            .label(tr("新增命令"))
                            .on_click(cx.listener(|this, _, w, cx| {
                                this.edit(Some(this.commands.len()), w, cx)
                            })),
                    ),
            )
            .child(list)
            .child(
                div()
                    .text_xs()
                    .text_color(muted)
                    .child(tr("点击命令或按回车填入首条结果，不自动执行")),
            )
        };
        body.children(
            self.error
                .clone()
                .map(|e| div().text_color(cx.theme().danger).child(e)),
        )
    }
}
#[cfg(test)]
mod tests {
    use super::*;

    fn sample() -> Command {
        Command {
            name: "部署 API".into(),
            text: r#"docker compose -f "dev config.yml" up -d"#.into(),
        }
    }

    #[test]
    fn filter_matches_name_and_command_in_any_order() {
        assert!(sample().matches(""));
        assert!(sample().matches("COMPOSE 部署 api"));
        assert!(!sample().matches("部署 prod"));
    }

    #[test]
    fn reject_submission_and_terminal_controls() {
        assert!(sample().validate().is_ok());
        for text in ["  ", "pwd\r", "pwd\nwhoami", "\x1b[A", "pwd\t"] {
            assert!(
                Command {
                    text: text.into(),
                    ..sample()
                }
                .validate()
                .is_err()
            );
        }
    }

    #[test]
    fn persist_edits_and_deletion_without_overwriting_stale_or_invalid_data() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("commands.json");
        assert!(load(&path).unwrap().is_empty());
        let first = [sample()];
        save(&path, &[], &first).unwrap();
        assert_eq!(load(&path).unwrap(), first);
        let edited = [Command {
            text: "pwd".into(),
            ..sample()
        }];
        save(&path, &first, &edited).unwrap();
        assert!(save(&path, &first, &[]).is_err());
        assert_eq!(load(&path).unwrap(), edited);
        save(&path, &edited, &[]).unwrap();
        assert!(load(&path).unwrap().is_empty());
        std::fs::write(&path, "{").unwrap();
        assert!(save(&path, &[], &first).is_err());
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "{");
    }
}
