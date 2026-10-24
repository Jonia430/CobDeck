//! The application shell: sidebar, tabs, terminal pane and status bar.

use std::path::PathBuf;
use std::sync::Arc;

use gpui::prelude::*;
use gpui::{Context, Entity, Render, Rgba, SharedString, Window, div, px, rgb};
use hive_session::{SessionConfig, SessionHandle, SessionKind, spawn_local};
use hive_ssh::{SshAuth, SshConfig};

use crate::runtime;
use crate::ui::terminal_view::TerminalView;
use crate::ui::text_field::TextField;

const BG: u32 = 0x080a0d;
const PANEL: u32 = 0x0d1117;
const PANEL_ALT: u32 = 0x111821;
const BORDER: u32 = 0x1c2430;
const TEXT: u32 = 0xd6dbe2;
const MUTED: u32 = 0x8b95a5;
const ACCENT: u32 = 0xc8f56a;
const DANGER: u32 = 0xff6b6b;

struct Tab {
    handle: Arc<SessionHandle>,
    view: Entity<TerminalView>,
    label: String,
    kind: SessionKind,
    exited: bool,
}

struct SshForm {
    host: Entity<TextField>,
    port: Entity<TextField>,
    user: Entity<TextField>,
    password: Entity<TextField>,
    key_path: Entity<TextField>,
    use_key: bool,
    trust_new: bool,
    error: Option<String>,
    busy: bool,
}

pub struct HiveApp {
    tabs: Vec<Tab>,
    active: usize,
    error: Option<String>,
    ssh: SshForm,
    show_ssh: bool,
    focus_pending: bool,
}

impl HiveApp {
    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let ssh = SshForm {
            host: cx.new(|cx| TextField::new("", "hostname or IP", false, cx)),
            port: cx.new(|cx| TextField::new("22", "22", false, cx)),
            user: cx.new(|cx| TextField::new(default_user(), "user", false, cx)),
            password: cx.new(|cx| TextField::new("", "password or key passphrase", true, cx)),
            key_path: cx.new(|cx| TextField::new("", "~/.ssh/id_ed25519", false, cx)),
            use_key: false,
            trust_new: false,
            error: None,
            busy: false,
        };
        let mut app = Self {
            tabs: Vec::new(),
            active: 0,
            error: None,
            ssh,
            show_ssh: false,
            focus_pending: false,
        };
        app.spawn_shell(window, cx);
        app
    }

    fn spawn_shell(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let cwd = std::env::current_dir().ok();
        let config = SessionConfig {
            cwd,
            cols: 110,
            rows: 32,
            label: String::new(),
            ..SessionConfig::default()
        };
        match spawn_local(config) {
            Ok(handle) => {
                let handle = Arc::new(handle);
                let label = handle.label.clone();
                let kind = handle.kind;
                let view = cx.new(|cx| TerminalView::new(handle.clone(), cx));
                view.read(cx).focus(window);
                self.tabs.push(Tab {
                    handle,
                    view,
                    label,
                    kind,
                    exited: false,
                });
                self.active = self.tabs.len() - 1;
                self.error = None;
            }
            Err(error) => {
                self.error = Some(format!("failed to start shell: {error}"));
            }
        }
        cx.notify();
    }

    fn activate(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        if index >= self.tabs.len() {
            return;
        }
        self.active = index;
        self.tabs[index].view.read(cx).focus(window);
        cx.notify();
    }

    fn close_tab(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        if index >= self.tabs.len() {
            return;
        }
        let tab = self.tabs.remove(index);
        tab.handle.kill();
        drop(tab.view);
        if self.tabs.is_empty() {
            self.active = 0;
        } else if self.active >= self.tabs.len() {
            self.active = self.tabs.len() - 1;
        } else if index < self.active {
            self.active -= 1;
        }
        if let Some(tab) = self.tabs.get(self.active) {
            tab.view.read(cx).focus(window);
        }
        cx.notify();
    }

    fn refresh_exit_state(&mut self, cx: &mut Context<Self>) {
        for tab in &mut self.tabs {
            tab.exited = tab.view.read(cx).exit.is_some();
        }
    }

    fn open_ssh(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.show_ssh = true;
        self.ssh.error = None;
        let host = self.ssh.host.clone();
        host.read(cx).focus(window);
        cx.notify();
    }

    fn connect_ssh(&mut self, cx: &mut Context<Self>) {
        if self.ssh.busy {
            return;
        }
        let host = self.ssh.host.read(cx).value().trim().to_string();
        let user = self.ssh.user.read(cx).value().trim().to_string();
        let port = self
            .ssh
            .port
            .read(cx)
            .value()
            .trim()
            .parse::<u16>()
            .unwrap_or(22);
        if host.is_empty() || user.is_empty() {
            self.ssh.error = Some("Host and user are required.".to_string());
            cx.notify();
            return;
        }

        let auth = if self.ssh.use_key {
            let raw = self.ssh.key_path.read(cx).value().trim().to_string();
            let path = if raw.is_empty() {
                default_key_path()
            } else {
                expand_tilde(&raw)
            };
            let passphrase = self.ssh.password.read(cx).value().to_string();
            SshAuth::Key {
                path,
                passphrase: (!passphrase.is_empty()).then_some(passphrase),
            }
        } else {
            SshAuth::Password(self.ssh.password.read(cx).value().to_string())
        };

        let config = SshConfig {
            host,
            port,
            user,
            auth,
            cols: 110,
            rows: 32,
            scrollback: 10_000,
            accept_unknown_host_key: self.ssh.trust_new,
            known_hosts_path: None,
        };
        self.ssh.busy = true;
        self.ssh.error = None;
        cx.notify();

        let (tx, rx) = async_channel::bounded(1);
        runtime::runtime().spawn(async move {
            let result = hive_ssh::connect(config)
                .await
                .map_err(|error| format!("{error:#}"));
            let _ = tx.send(result).await;
        });

        cx.spawn(async move |this, cx| {
            let Ok(result) = rx.recv().await else {
                return;
            };
            let _ = this.update(cx, |this, cx| {
                this.ssh.busy = false;
                match result {
                    Ok(handle) => {
                        this.add_ssh_tab(handle, cx);
                        this.show_ssh = false;
                        this.focus_pending = true;
                    }
                    Err(error) => {
                        this.ssh.error = Some(error);
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn add_ssh_tab(&mut self, handle: SessionHandle, cx: &mut Context<Self>) {
        let handle = Arc::new(handle);
        let label = handle.label.clone();
        let view = cx.new(|cx| TerminalView::new(handle.clone(), cx));
        self.tabs.push(Tab {
            handle,
            view,
            label,
            kind: SessionKind::Ssh,
            exited: false,
        });
        self.active = self.tabs.len() - 1;
    }

    fn ssh_modal(&mut self, cx: &mut Context<Self>) -> impl IntoElement {
        let host = self.ssh.host.clone();
        let port = self.ssh.port.clone();
        let user = self.ssh.user.clone();
        let password = self.ssh.password.clone();
        let key_path = self.ssh.key_path.clone();
        let use_key = self.ssh.use_key;
        let trust_new = self.ssh.trust_new;
        let busy = self.ssh.busy;
        let error = self.ssh.error.clone();

        let auth_field = if use_key {
            div()
                .flex()
                .flex_col()
                .gap_1()
                .child(field_label("PRIVATE KEY"))
                .child(key_path)
                .child(
                    div()
                        .text_xs()
                        .text_color(rgba(0x667080))
                        .child("Leave blank for ~/.ssh/id_ed25519"),
                )
                .into_any_element()
        } else {
            div()
                .flex()
                .flex_col()
                .gap_1()
                .child(field_label("PASSWORD"))
                .child(password)
                .into_any_element()
        };

        let panel = div()
            .w(px(480.0))
            .rounded_lg()
            .bg(rgba(0x0d1117))
            .border_1()
            .border_color(rgba(0x263241))
            .p_5()
            .flex()
            .flex_col()
            .gap_3()
            .child(
                div()
                    .text_lg()
                    .font_weight(gpui::FontWeight::BOLD)
                    .text_color(rgba(TEXT))
                    .child("Connect to SSH"),
            )
            .child(
                div()
                    .text_xs()
                    .text_color(rgba(MUTED))
                    .child("The remote shell runs on the same terminal core as local sessions."),
            )
            .child(
                div()
                    .flex()
                    .gap_2()
                    .child(
                        div()
                            .flex_1()
                            .flex()
                            .flex_col()
                            .gap_1()
                            .child(field_label("HOST"))
                            .child(host),
                    )
                    .child(
                        div()
                            .w(px(86.0))
                            .flex()
                            .flex_col()
                            .gap_1()
                            .child(field_label("PORT"))
                            .child(port),
                    ),
            )
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .child(field_label("USER"))
                    .child(user),
            )
            .child(
                div()
                    .flex()
                    .gap_1()
                    .child(seg_button(
                        "Password",
                        !use_key,
                        cx.listener(|this, _event, _window, cx| {
                            this.ssh.use_key = false;
                            cx.notify();
                        }),
                    ))
                    .child(seg_button(
                        "Private key",
                        use_key,
                        cx.listener(|this, _event, _window, cx| {
                            this.ssh.use_key = true;
                            cx.notify();
                        }),
                    )),
            )
            .child(auth_field)
            .child(
                div()
                    .id("trust-new-host")
                    .flex()
                    .items_center()
                    .gap_2()
                    .cursor_pointer()
                    .on_click(cx.listener(|this, _event, _window, cx| {
                        this.ssh.trust_new = !this.ssh.trust_new;
                        cx.notify();
                    }))
                    .child(
                        div()
                            .text_sm()
                            .text_color(rgba(if trust_new { ACCENT } else { MUTED }))
                            .child(if trust_new { "[x]" } else { "[ ]" }),
                    )
                    .child(
                        div()
                            .text_xs()
                            .text_color(rgba(MUTED))
                            .child("Trust a new host key (appended to ~/.ssh/known_hosts)"),
                    ),
            )
            .when(error.is_some(), |this| {
                this.child(
                    div()
                        .p_2()
                        .rounded_md()
                        .bg(rgba(0x3a1518))
                        .text_xs()
                        .text_color(rgba(0xffb4b4))
                        .child(error.clone().unwrap_or_default()),
                )
            })
            .child(
                div()
                    .flex()
                    .justify_end()
                    .gap_2()
                    .pt_1()
                    .child(
                        div()
                            .id("ssh-cancel")
                            .px_3()
                            .py_2()
                            .rounded_md()
                            .bg(rgba(0x141b24))
                            .border_1()
                            .border_color(rgba(0x25303d))
                            .text_sm()
                            .cursor_pointer()
                            .hover(|style| style.bg(rgba(0x202a37)))
                            .on_click(cx.listener(|this, _event, _window, cx| {
                                this.show_ssh = false;
                                cx.notify();
                            }))
                            .child("Cancel"),
                    )
                    .child(
                        div()
                            .id("ssh-connect")
                            .px_3()
                            .py_2()
                            .rounded_md()
                            .bg(rgba(0x1d2a1c))
                            .border_1()
                            .border_color(rgba(0x3a4a2a))
                            .text_sm()
                            .text_color(rgba(ACCENT))
                            .cursor_pointer()
                            .hover(|style| style.bg(rgba(0x26351f)))
                            .on_click(cx.listener(|this, _event, _window, cx| {
                                this.connect_ssh(cx);
                            }))
                            .child(if busy { "Connecting…" } else { "Connect" }),
                    ),
            );

        div()
            .absolute()
            .top_0()
            .left_0()
            .size_full()
            .flex()
            .items_center()
            .justify_center()
            .bg(gpui::rgba(0x05070bcc))
            .child(panel)
    }

    fn sidebar(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.refresh_exit_state(cx);
        let mut items = Vec::new();
        for (index, tab) in self.tabs.iter().enumerate() {
            let active = index == self.active;
            let label = tab.label.clone();
            let kind = tab.kind;
            let exited = tab.exited;
            items.push(
                div()
                    .id(SharedString::from(format!("session-{index}")))
                    .mx_2()
                    .px_2()
                    .py_2()
                    .rounded_md()
                    .flex()
                    .items_center()
                    .gap_2()
                    .cursor_pointer()
                    .when(active, |this| this.bg(rgba(0x1a2330)))
                    .hover(|style| style.bg(rgba(0x151d27)))
                    .on_click(cx.listener(move |this, _event, window, cx| {
                        this.activate(index, window, cx);
                    }))
                    .child(div().size_2().rounded_full().bg(if exited {
                        rgba(DANGER)
                    } else {
                        rgba(ACCENT)
                    }))
                    .child(
                        div()
                            .flex_1()
                            .overflow_hidden()
                            .text_sm()
                            .text_color(if active { rgba(TEXT) } else { rgba(0xb8c0cc) })
                            .child(label),
                    )
                    .child(
                        div()
                            .px_1()
                            .rounded_sm()
                            .text_xs()
                            .text_color(rgba(MUTED))
                            .child(match kind {
                                SessionKind::Local => "local",
                                SessionKind::Ssh => "ssh",
                            }),
                    ),
            );
        }

        div()
            .w(px(232.0))
            .h_full()
            .flex()
            .flex_col()
            .bg(rgba(PANEL))
            .border_r_1()
            .border_color(rgba(BORDER))
            .child(
                div()
                    .px_4()
                    .pt_4()
                    .pb_3()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(div().size_2().rounded_full().bg(rgba(ACCENT)))
                    .child(
                        div()
                            .text_color(rgba(TEXT))
                            .text_lg()
                            .font_weight(gpui::FontWeight::BOLD)
                            .child("hive-deck"),
                    )
                    .child(div().text_xs().text_color(rgba(MUTED)).child("native")),
            )
            .child(
                div()
                    .px_5()
                    .pt_2()
                    .pb_1()
                    .text_xs()
                    .text_color(rgba(0x667080))
                    .child("SESSIONS"),
            )
            .child(
                div()
                    .flex_1()
                    .overflow_hidden()
                    .flex()
                    .flex_col()
                    .children(items),
            )
            .when(self.error.is_some(), |this| {
                this.child(
                    div()
                        .mx_3()
                        .mb_2()
                        .p_2()
                        .rounded_md()
                        .bg(rgba(0x3a1518))
                        .text_xs()
                        .text_color(rgba(0xffb4b4))
                        .child(self.error.clone().unwrap_or_default()),
                )
            })
            .child(
                div()
                    .p_3()
                    .flex()
                    .flex_col()
                    .gap_2()
                    .border_t_1()
                    .border_color(rgba(BORDER))
                    .child(self.action_button(
                        "+  New shell",
                        true,
                        move |this, window, cx| {
                            this.spawn_shell(window, cx);
                        },
                        cx,
                    ))
                    .child(self.action_button(
                        "⇄  Connect SSH",
                        false,
                        move |this, window, cx| {
                            this.open_ssh(window, cx);
                        },
                        cx,
                    )),
            )
            .child(
                div()
                    .px_4()
                    .py_3()
                    .border_t_1()
                    .border_color(rgba(BORDER))
                    .text_xs()
                    .text_color(rgba(0x5f6a7a))
                    .child("v0.1 · gpui · ghostty-style resize"),
            )
    }

    fn action_button(
        &self,
        label: &'static str,
        primary: bool,
        action: impl Fn(&mut Self, &mut Window, &mut Context<Self>) + 'static,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let background = if primary { 0x1d2a1c } else { 0x141b24 };
        let text = if primary { ACCENT } else { TEXT };
        div()
            .id(SharedString::from(label))
            .px_3()
            .py_2()
            .rounded_md()
            .bg(rgba(background))
            .border_1()
            .border_color(rgba(0x25303d))
            .text_sm()
            .text_color(rgba(text))
            .cursor_pointer()
            .hover(|style| style.bg(rgba(0x202a37)))
            .on_click(cx.listener(move |this, _event, window, cx| {
                action(this, window, cx);
                cx.notify();
            }))
            .child(label)
    }

    fn tab_bar(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let mut tabs = Vec::new();
        for (index, tab) in self.tabs.iter().enumerate() {
            let active = index == self.active;
            let label = tab.label.clone();
            let exited = tab.view.read(cx).exit.is_some();
            tabs.push(
                div()
                    .id(SharedString::from(format!("tab-{index}")))
                    .h_full()
                    .px_3()
                    .flex()
                    .items_center()
                    .gap_2()
                    .border_r_1()
                    .border_color(rgba(BORDER))
                    .cursor_pointer()
                    .when(active, |this| this.bg(rgba(PANEL_ALT)))
                    .hover(|style| style.bg(rgba(0x151d27)))
                    .on_click(cx.listener(move |this, _event, window, cx| {
                        this.activate(index, window, cx);
                    }))
                    .child(div().size(px(6.0)).rounded_full().bg(if exited {
                        rgba(DANGER)
                    } else {
                        rgba(ACCENT)
                    }))
                    .child(
                        div()
                            .text_sm()
                            .text_color(if active { rgba(TEXT) } else { rgba(MUTED) })
                            .child(label),
                    )
                    .child(
                        div()
                            .id(SharedString::from(format!("close-{index}")))
                            .px_1()
                            .rounded_sm()
                            .text_xs()
                            .text_color(rgba(MUTED))
                            .hover(|style| style.text_color(rgba(TEXT)).bg(rgba(0x293545)))
                            .cursor_pointer()
                            .on_click(cx.listener(move |this, _event, window, cx| {
                                this.close_tab(index, window, cx);
                            }))
                            .child("×"),
                    ),
            );
        }

        div()
            .h(px(38.0))
            .flex()
            .items_center()
            .bg(rgba(PANEL))
            .border_b_1()
            .border_color(rgba(BORDER))
            .children(tabs)
            .child(
                div()
                    .id("new-tab")
                    .px_3()
                    .h_full()
                    .flex()
                    .items_center()
                    .text_color(rgba(MUTED))
                    .cursor_pointer()
                    .hover(|style| style.bg(rgba(0x151d27)).text_color(rgba(TEXT)))
                    .on_click(cx.listener(|this, _event, window, cx| {
                        this.spawn_shell(window, cx);
                    }))
                    .child("+"),
            )
            .child(div().flex_1())
            .child(
                div()
                    .px_3()
                    .text_xs()
                    .text_color(rgba(0x5f6a7a))
                    .child("native · gpu"),
            )
    }

    fn status_bar(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let active = self.tabs.get(self.active);
        let (size, title, kind) = if let Some(tab) = active {
            let view = tab.view.read(cx);
            let frame = view.frame.as_ref();
            let size = frame
                .map(|frame| format!("{}×{}", frame.cols, frame.rows))
                .unwrap_or_else(|| "—".to_string());
            let title = frame
                .map(|frame| {
                    if frame.title.is_empty() {
                        tab.label.clone()
                    } else {
                        frame.title.clone()
                    }
                })
                .unwrap_or_else(|| tab.label.clone());
            let kind = match tab.kind {
                SessionKind::Local => "local",
                SessionKind::Ssh => "ssh",
            };
            (size, title, kind)
        } else {
            ("—".to_string(), "no session".to_string(), "local")
        };

        div()
            .h(px(26.0))
            .px_3()
            .flex()
            .items_center()
            .gap_3()
            .bg(rgba(PANEL))
            .border_t_1()
            .border_color(rgba(BORDER))
            .text_xs()
            .text_color(rgba(MUTED))
            .child(div().text_color(rgba(ACCENT)).child("●"))
            .child(div().child(size))
            .child(div().flex_1().overflow_hidden().child(title))
            .child(div().child(kind))
    }
}

impl Render for HiveApp {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if self.focus_pending {
            if let Some(tab) = self.tabs.get(self.active) {
                tab.view.read(cx).focus(window);
            }
            self.focus_pending = false;
        }

        let content = if let Some(tab) = self.tabs.get(self.active) {
            tab.view.clone().into_any_element()
        } else {
            div()
                .size_full()
                .flex()
                .items_center()
                .justify_center()
                .text_color(rgba(MUTED))
                .child("No session. Press + New shell.")
                .into_any_element()
        };

        let sidebar = self.sidebar(window, cx).into_any_element();
        let tab_bar = self.tab_bar(window, cx).into_any_element();
        let status = self.status_bar(cx).into_any_element();
        let modal = if self.show_ssh {
            Some(self.ssh_modal(cx).into_any_element())
        } else {
            None
        };

        div()
            .relative()
            .flex()
            .size_full()
            .bg(rgba(BG))
            .text_color(rgba(TEXT))
            .font_family("Segoe UI")
            .child(sidebar)
            .child(
                div()
                    .flex_1()
                    .h_full()
                    .flex()
                    .flex_col()
                    .overflow_hidden()
                    .child(tab_bar)
                    .child(
                        div()
                            .flex_grow()
                            .flex_shrink()
                            .flex_basis(px(0.0))
                            .overflow_hidden()
                            .p_2()
                            .child(content),
                    )
                    .child(status),
            )
            .children(modal)
    }
}

fn rgba(hex: u32) -> Rgba {
    rgb(hex)
}

fn field_label(text: &'static str) -> impl IntoElement {
    div().text_xs().text_color(rgba(0x667080)).child(text)
}

fn seg_button(
    label: &'static str,
    active: bool,
    on_click: impl Fn(&gpui::ClickEvent, &mut Window, &mut gpui::App) + 'static,
) -> impl IntoElement {
    div()
        .id(SharedString::from(label))
        .px_3()
        .py_1()
        .rounded_md()
        .bg(rgba(if active { 0x1d2a1c } else { 0x141b24 }))
        .border_1()
        .border_color(rgba(if active { 0x3a4a2a } else { 0x25303d }))
        .text_xs()
        .text_color(rgba(if active { ACCENT } else { MUTED }))
        .cursor_pointer()
        .on_click(on_click)
        .child(label)
}

fn default_user() -> String {
    std::env::var("USERNAME")
        .or_else(|_| std::env::var("USER"))
        .unwrap_or_default()
}

fn default_key_path() -> PathBuf {
    dirs::home_dir()
        .unwrap_or_else(|| PathBuf::from("."))
        .join(".ssh")
        .join("id_ed25519")
}

fn expand_tilde(raw: &str) -> PathBuf {
    if let Some(rest) = raw.strip_prefix("~/").or_else(|| raw.strip_prefix("~\\")) {
        if let Some(home) = dirs::home_dir() {
            return home.join(rest);
        }
    }
    PathBuf::from(raw)
}
