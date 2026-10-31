//! SSH connections, remote workspaces and the connect modal.
//!
//! Child module of `app`. Methods were moved out of `app.rs` mechanically and
//! still take `CobDeckApp`; they share the state defined in the parent module.

use super::*;

impl CobDeckApp {
    /// The bottom-left remote button opens this list first, the way VS Code
    /// shows its remote host picker. The full form is one click away and is
    /// still the place to edit a host or enter a password.
    pub(super) fn open_ssh_picker(&mut self, cx: &mut Context<Self>) {
        self.show_ssh_picker = true;
        self.show_ssh = false;
        self.ssh.error = None;
        cx.notify();
    }

    pub(super) fn close_ssh_picker(&mut self, cx: &mut Context<Self>) {
        self.show_ssh_picker = false;
        cx.notify();
    }

    pub(super) fn open_ssh(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.show_ssh_picker = false;
        self.show_ssh = true;
        self.ssh.error = None;
        self.ssh.password.update(cx, |field, cx| field.clear(cx));
        let host = self.ssh.host.clone();
        host.read(cx).focus(window);
        cx.notify();
    }

    /// Pick a saved host from the remote quick pick. Known credentials connect
    /// immediately; otherwise the form opens at the secret field. This mirrors
    /// VS Code: choosing a host is the action, not filling a form first.
    pub(super) fn connect_saved_session(
        &mut self,
        saved: cob_connections::SavedSession,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.show_ssh_picker = false;
        self.apply_saved_ssh(&saved, cx);
        if saved.is_key() || saved.has_secret() {
            // Keep the form visible while the connection is in flight so a
            // refused password or host key error has somewhere to land.
            self.show_ssh = true;
            self.connect_ssh(cx);
        } else {
            self.show_ssh = true;
            self.ssh.error = None;
            self.focus_ssh_secret(window, cx);
            cx.notify();
        }
    }

    pub(super) fn connect_ssh(&mut self, cx: &mut Context<Self>) {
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

        let typed_secret = self.ssh.password.read(cx).value().to_string();
        let saved_secret = if typed_secret.is_empty() {
            match self.saved_secret_for_form(&host, port, &user, self.ssh.use_key) {
                Ok(secret) => secret,
                Err(error) => {
                    self.ssh.error = Some(format!("{error}. Enter the password again."));
                    cx.notify();
                    return;
                }
            }
        } else {
            None
        };
        let secret = if typed_secret.is_empty() {
            saved_secret.unwrap_or_default()
        } else {
            typed_secret
        };

        let auth = if self.ssh.use_key {
            let raw = self.ssh.key_path.read(cx).value().trim().to_string();
            let path = if raw.is_empty() {
                default_key_path()
            } else {
                expand_tilde(&raw)
            };
            SshAuth::Key {
                path,
                passphrase: (!secret.is_empty()).then_some(secret),
            }
        } else {
            SshAuth::Password(secret)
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
            start_dir: None,
        };
        let config_for_save = config.clone();
        self.ssh.busy = true;
        self.ssh.error = None;
        cx.notify();

        let (tx, rx) = async_channel::bounded(1);
        runtime::runtime().spawn(async move {
            let result = cob_ssh::connect_session(config)
                .await
                .map_err(|error| format!("{error:#}"));
            let _ = tx.send(result).await;
        });

        cx.spawn(async move |this, cx| {
            let Ok(result) = rx.recv().await else {
                return;
            };
            let session = match result {
                Ok(session) => session,
                Err(error) => {
                    let _ = this.update(cx, |this, cx| {
                        this.ssh.busy = false;
                        this.ssh.error = Some(error);
                        cx.notify();
                    });
                    return;
                }
            };
            let ip = session.remote_ip.clone();
            // The remote window suggests the shell's `pwd` as the first
            // folder. `SshControl` uses Tokio primitives internally, so this
            // must run on the process runtime; awaiting it directly on GPUI's
            // foreground executor panics with "there is no reactor running".
            let control = session.control.clone();
            let (pwd_tx, pwd_rx) = async_channel::bounded(1);
            runtime::runtime().spawn(async move {
                let pwd = control
                    .exec("pwd", Duration::from_secs(6), 4096)
                    .await
                    .ok()
                    .map(|output| output.stdout_text().trim().to_string())
                    .filter(|pwd| pwd.starts_with('/'));
                let _ = pwd_tx.send(pwd).await;
            });
            let pwd = pwd_rx.recv().await.ok().flatten();
            let Some(pwd) = pwd else {
                session.terminal.kill();
                let _ = this.update(cx, |this, cx| {
                    this.ssh.busy = false;
                    this.ssh.error = Some("remote pwd did not return an absolute path".to_string());
                    cx.notify();
                });
                return;
            };
            let _ = this.update(cx, |this, cx| {
                this.ssh.busy = false;
                this.remember_connected_ssh(&config_for_save, ip.as_deref());
                match this.open_remote_window(cx, session, config_for_save.clone(), pwd) {
                    Ok(()) => {
                        this.close_ssh(cx);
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

    /// Probe the remote process tree so an agent started through a wrapper, a
    /// restored layout or a renamed binary still gets attributed. Windows
    /// ConPTY and SSH share the same matching rules; only the enumeration
    /// differs (`ps` here, Toolhelp/`/proc` locally).
    ///
    /// The task holds a weak session so closing the pane stops the probe as
    /// soon as the runtime handle is released.
    pub(super) fn spawn_remote_agent_watch(
        session: Arc<SessionHandle>,
        control: SshControl,
        registry: Vec<RegistryAgent>,
    ) {
        let weak = Arc::downgrade(&session);
        drop(session);
        runtime::runtime().spawn(async move {
            // Only clear a badge this probe published; a typed command or the
            // screen manifest may own the current agent.
            let mut announced: Option<String> = None;
            loop {
                // Check ownership before probing: an `Unavailable` result does
                // not upgrade the weak handle, and without this check the task
                // (and its SSH connection clone) would outlive the pane.
                if weak.strong_count() == 0 {
                    break;
                }
                if !control.is_connected().await {
                    break;
                }
                match control
                    .probe_agent(&registry, Duration::from_secs(4), 512 * 1024)
                    .await
                {
                    ProcessProbe::Snapshot(Some(found)) => {
                        let Some(handle) = weak.upgrade() else {
                            break;
                        };
                        if announced.as_deref() != Some(found.agent.id.as_str()) {
                            log::debug!(
                                "ssh pane: agent {} attributed from remote process {} (pid {})",
                                found.agent.id,
                                found.name,
                                found.pid
                            );
                        }
                        // Re-assert every probe; the actor ignores a same-id
                        // update, and this corrects a line editor that saw an
                        // agent name typed into the running agent's prompt.
                        announced = Some(found.agent.id.clone());
                        handle.set_agent_from_process(Some(found.agent));
                    }
                    ProcessProbe::Snapshot(None) => {
                        if announced.take().is_some() {
                            let Some(handle) = weak.upgrade() else {
                                break;
                            };
                            handle.set_agent_from_process(None);
                        }
                    }
                    // A failed or truncated probe says nothing about the agent.
                    ProcessProbe::Unavailable => {}
                }
                tokio::time::sleep(Duration::from_secs(2)).await;
            }
        });
    }

    pub(super) fn scan_agents(&mut self, cx: &mut Context<Self>) {
        // A remote window monitors the remote host only, even before its
        // first RemoteFs finishes connecting.
        if self.is_remote() || self.active_remote_git().is_some() {
            self.scan_remote_agents(cx);
            return;
        }
        if self.agents_scanning {
            return;
        }
        self.agents_scanning = true;
        let registry = resolve_registry(&self.settings.agents, &self.settings.disabled_agents);
        let root = self
            .workspaces
            .active_root()
            .or_else(|| self.active_pane().and_then(|pane| pane.cwd.clone()))
            .or_else(|| std::env::current_dir().ok());
        let (tx, rx) = async_channel::bounded(1);
        std::thread::spawn(move || {
            let views = discover_local(
                &registry,
                DiscoveryOptions {
                    project_root: root.as_deref(),
                    extra_path: None,
                },
            );
            let _ = tx.send_blocking(views);
        });
        cx.spawn(async move |this, cx| {
            let Ok(views) = rx.recv().await else {
                return;
            };
            let _ = this.update(cx, |this, cx| {
                this.agents = views;
                this.agents_scanning = false;
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    pub(super) fn scan_remote_agents(&mut self, cx: &mut Context<Self>) {
        let Some(remote) = self.active_remote_git() else {
            return;
        };
        if self.remote_agents_scanning {
            return;
        }
        if self.remote_agents_root.as_deref() == Some(remote.root.as_str())
            && !self.remote_agents.is_empty()
        {
            return;
        }
        self.remote_agents_scanning = true;
        self.remote_agents_root = Some(remote.root.clone());
        let registry = resolve_registry(&self.settings.agents, &self.settings.disabled_agents);
        let bins = registry
            .iter()
            .map(|agent| shq(&agent.definition.bin))
            .collect::<Vec<_>>()
            .join(" ");
        let script = format!(
            "for b in {bins}; do p=$(command -v \"$b\" 2>/dev/null) || p=\"\"; printf '%s\\t%s\\n' \"$b\" \"$p\"; done"
        );
        let (tx, rx) = async_channel::bounded(1);
        runtime::runtime().spawn(async move {
            let result = remote
                .control
                .exec(&script, Duration::from_secs(8), 512 * 1024)
                .await;
            let _ = tx.send(result).await;
        });
        cx.spawn(async move |this, cx| {
            let Ok(result) = rx.recv().await else {
                return;
            };
            let _ = this.update(cx, |this, cx| {
                this.remote_agents_scanning = false;
                let paths: HashMap<String, String> = result
                    .ok()
                    .map(|output| {
                        output
                            .stdout_text()
                            .lines()
                            .filter_map(|line| line.split_once('\t'))
                            .filter_map(|(bin, path)| {
                                let path = path.trim();
                                (!path.is_empty()).then(|| (bin.to_string(), path.to_string()))
                            })
                            .collect()
                    })
                    .unwrap_or_default();
                this.remote_agents = registry
                    .iter()
                    .map(|agent| {
                        let path = paths.get(&agent.definition.bin).cloned();
                        let installed = path.is_some();
                        AgentView {
                            agent: agent.clone(),
                            installed,
                            path: path.map(PathBuf::from),
                            version: None,
                            health: if installed {
                                AgentHealth::Ok
                            } else {
                                AgentHealth::Missing
                            },
                        }
                    })
                    .collect();
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    pub(super) fn ssh_modal(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let host = self.ssh.host.clone();
        let port = self.ssh.port.clone();
        let user = self.ssh.user.clone();
        let password = self.ssh.password.clone();
        let key_path = self.ssh.key_path.clone();
        let use_key = self.ssh.use_key;
        let trust_new = self.ssh.trust_new;
        let busy = self.ssh.busy;
        let error = self.ssh.error.clone();
        let saved_section = self.ssh_saved_section(cx);
        let password_hint = self.ssh_password_hint(cx);

        let auth_field = if use_key {
            div()
                .flex()
                .flex_col()
                .gap_1()
                .child(field_label_string(self.tr("PRIVATE KEY", "私钥")))
                .child(key_path)
                .child(
                    div()
                        .text_xs()
                        .text_color(rgba(theme::faint()))
                        .child(self.tr(
                            "Leave blank for ~/.ssh/id_ed25519",
                            "留空使用 ~/.ssh/id_ed25519",
                        )),
                )
                .into_any_element()
        } else {
            div()
                .flex()
                .flex_col()
                .gap_1()
                .child(field_label_string(self.tr("PASSWORD", "密码 / 口令")))
                .child(password)
                .into_any_element()
        };

        let panel = div()
            .w(px(520.0))
            .rounded_lg()
            .bg(rgba(theme::panel()))
            .border_1()
            .border_color(rgba(theme::border_strong()))
            .p_5()
            .flex()
            .flex_col()
            .gap_3()
            .child(
                div()
                    .text_lg()
                    .font_weight(gpui::FontWeight::BOLD)
                    .text_color(rgba(theme::text()))
                    .child(self.tr("Connect to SSH", "连接 SSH")),
            )
            .child(
                div()
                    .text_xs()
                    .text_color(rgba(theme::muted()))
                    .child(self.tr(
                        "A dedicated remote window opens for this host; it never mixes local and remote panes.",
                        "连接后会为该主机打开独立的远程窗口，本地与远程窗格不会混在一起。",
                    )),
            )
            .child(saved_section)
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
                            .child(field_label_string(self.tr("HOST", "主机")))
                            .child(host),
                    )
                    .child(
                        div()
                            .w(px(86.0))
                            .flex()
                            .flex_col()
                            .gap_1()
                            .child(field_label_string(self.tr("PORT", "端口")))
                            .child(port),
                    ),
            )
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .child(field_label_string(self.tr("USER", "用户")))
                    .child(user),
            )
            .child(
                div()
                    .flex()
                    .gap_1()
                    .child(seg_button(
                        self.tr("Password", "密码"),
                        !use_key,
                        cx.listener(|this, _event, _window, cx| {
                            this.ssh.use_key = false;
                            cx.notify();
                        }),
                    ))
                    .child(seg_button(
                        self.tr("Private key", "私钥"),
                        use_key,
                        cx.listener(|this, _event, _window, cx| {
                            this.ssh.use_key = true;
                            cx.notify();
                        }),
                    )),
            )
            .child(auth_field)
            .child(password_hint)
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
                            .text_color(rgba(if trust_new {
                                theme::accent()
                            } else {
                                theme::muted()
                            }))
                            .child(if trust_new { "[x]" } else { "[ ]" }),
                    )
                    .child(
                        div()
                            .text_xs()
                            .text_color(rgba(theme::muted()))
                            .child(self.tr(
                                "Trust a new host key (appended to ~/.ssh/known_hosts)",
                                "信任新主机密钥（追加到 ~/.ssh/known_hosts）",
                            )),
                    ),
            )
            .when(error.is_some(), |this| {
                this.child(
                    div()
                        .p_2()
                        .rounded_md()
                        .bg(rgba(theme::danger_bg()))
                        .text_xs()
                        .text_color(rgba(theme::danger_text()))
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
                            .bg(rgba(theme::input_bg()))
                            .border_1()
                            .border_color(rgba(theme::border_soft()))
                            .text_sm()
                            .cursor_pointer()
                            .hover(|style| style.bg(rgba(theme::hover_strong())))
                            .on_click(cx.listener(|this, _event, _window, cx| {
                                this.close_ssh(cx);
                                cx.notify();
                            }))
                            .child(self.tr("Cancel", "取消")),
                    )
                    .child(
                        div()
                            .id("ssh-connect")
                            .px_3()
                            .py_2()
                            .rounded_md()
                            .bg(rgba(theme::accent_bg()))
                            .border_1()
                            .border_color(rgba(theme::accent_border()))
                            .text_sm()
                            .text_color(rgba(theme::accent()))
                            .cursor_pointer()
                            .hover(|style| style.bg(rgba(theme::accent_hover())))
                            .on_click(cx.listener(|this, _event, _window, cx| {
                                this.connect_ssh(cx);
                            }))
                            .child(if busy {
                                self.tr("Connecting…", "连接中…")
                            } else {
                                self.tr("Connect", "连接")
                            }),
                    ),
            );

        div()
            .absolute()
            .occlude()
            .top_0()
            .left_0()
            .size_full()
            .flex()
            .items_center()
            .justify_center()
            .bg(theme::overlay())
            .child(panel)
    }

    /// VS Code's remote host picker: saved hosts first, then "Connect to
    /// Host…". In a remote window it also offers the folder picker.
    pub(super) fn ssh_picker_modal(&self, cx: &mut Context<Self>) -> AnyElement {
        let mut sessions = self.connections.saved_sessions().to_vec();
        sessions.sort_by(|left, right| {
            right
                .updated_at
                .cmp(&left.updated_at)
                .then_with(|| left.host.cmp(&right.host))
        });

        let mut rows = Vec::new();
        if self.is_remote() {
            rows.push(
                div()
                    .id("ssh-picker-folder")
                    .px_2()
                    .py_2()
                    .rounded_md()
                    .flex()
                    .items_center()
                    .gap_3()
                    .cursor_pointer()
                    .hover(|style| style.bg(rgba(theme::hover())))
                    .on_click(cx.listener(|this, _event, window, cx| {
                        this.close_ssh_picker(cx);
                        this.open_workspace_modal(window, cx);
                    }))
                    .child(
                        div()
                            .w(px(18.0))
                            .text_color(rgba(theme::accent()))
                            .child("▤"),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(0.0))
                            .flex()
                            .flex_col()
                            .child(
                                div()
                                    .text_sm()
                                    .text_color(rgba(theme::text()))
                                    .child(self.tr("Open Remote Folder…", "打开远程目录…")),
                            )
                            .child(div().text_xs().text_color(rgba(theme::dim())).child(
                                self.tr("Browse folders on this host", "浏览此主机上的目录"),
                            )),
                    )
                    .into_any_element(),
            );
        }
        rows.push(
            div()
                .id("ssh-picker-new")
                .px_2()
                .py_2()
                .rounded_md()
                .flex()
                .items_center()
                .gap_3()
                .cursor_pointer()
                .hover(|style| style.bg(rgba(theme::hover())))
                .on_click(cx.listener(|this, _event, window, cx| {
                    this.open_ssh(window, cx);
                }))
                .child(
                    div()
                        .w(px(18.0))
                        .text_color(rgba(theme::accent()))
                        .child("+"),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w(px(0.0))
                        .flex()
                        .flex_col()
                        .child(
                            div()
                                .text_sm()
                                .text_color(rgba(theme::text()))
                                .child(self.tr("Connect to Host…", "连接到主机…")),
                        )
                        .child(
                            div()
                                .text_xs()
                                .text_color(rgba(theme::dim()))
                                .child(self.tr(
                                    "Enter host, user, port and authentication",
                                    "输入主机、用户、端口和认证方式",
                                )),
                        ),
                )
                .into_any_element(),
        );

        for session in &sessions {
            let saved = session.clone();
            let label = session.display_label();
            let auth_label = if session.is_key() {
                self.tr("private key", "私钥").to_string()
            } else if session.has_secret() {
                self.tr("saved password", "已保存密码").to_string()
            } else {
                self.tr("password required", "需要密码").to_string()
            };
            let can_connect = session.is_key() || session.has_secret();
            let row_id = format!("ssh-picker-{}", session.id);
            rows.push(
                div()
                    .id(SharedString::from(row_id))
                    .px_2()
                    .py_2()
                    .rounded_md()
                    .flex()
                    .items_center()
                    .gap_3()
                    .cursor_pointer()
                    .hover(|style| style.bg(rgba(theme::hover())))
                    .on_click(cx.listener(move |this, _event, window, cx| {
                        this.connect_saved_session(saved.clone(), window, cx);
                    }))
                    .child(
                        div()
                            .w(px(18.0))
                            .text_color(rgba(if can_connect {
                                theme::accent()
                            } else {
                                theme::muted()
                            }))
                            .child("⇄"),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(0.0))
                            .flex()
                            .flex_col()
                            .child(
                                div()
                                    .truncate()
                                    .text_sm()
                                    .text_color(rgba(theme::text()))
                                    .child(label),
                            )
                            .child(
                                div()
                                    .truncate()
                                    .text_xs()
                                    .text_color(rgba(theme::dim()))
                                    .child(auth_label),
                            ),
                    )
                    .child(
                        div()
                            .text_xs()
                            .text_color(rgba(theme::faint()))
                            .child(if can_connect { "→" } else { "…" }),
                    )
                    .into_any_element(),
            );
        }

        if sessions.is_empty() {
            rows.push(
                div()
                    .px_2()
                    .py_2()
                    .text_xs()
                    .text_color(rgba(theme::faint()))
                    .child(self.tr(
                        "No saved hosts yet. Connect once and choose Save this session.",
                        "还没有已保存主机。连接一次并勾选“保存此会话”即可。",
                    ))
                    .into_any_element(),
            );
        }

        let panel = div()
            .w(px(520.0))
            .rounded_lg()
            .bg(rgba(theme::panel()))
            .border_1()
            .border_color(rgba(theme::border_strong()))
            .p_5()
            .flex()
            .flex_col()
            .gap_3()
            .child(
                div()
                    .flex()
                    .items_center()
                    .child(
                        div()
                            .flex_1()
                            .text_lg()
                            .font_weight(gpui::FontWeight::BOLD)
                            .text_color(rgba(theme::text()))
                            .child(self.tr("Remote", "远程")),
                    )
                    .child(
                        div()
                            .id("ssh-picker-close")
                            .px_2()
                            .py_1()
                            .rounded_sm()
                            .text_xs()
                            .text_color(rgba(theme::muted()))
                            .cursor_pointer()
                            .hover(|style| style.bg(rgba(theme::hover())))
                            .on_click(cx.listener(|this, _event, _window, cx| {
                                this.close_ssh_picker(cx);
                            }))
                            .child(self.tr("Close", "关闭")),
                    ),
            )
            .child(
                div()
                    .text_xs()
                    .text_color(rgba(theme::muted()))
                    .child(self.tr(
                        "A connection opens its own window. Pick a saved host to reconnect, or enter a new one.",
                        "连接会在独立窗口打开。选择已保存主机可直接重连，或输入新主机。",
                    )),
            )
            .child(
                div()
                    .id("ssh-picker-list")
                    .max_h(px(330.0))
                    .overflow_y_scroll()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .children(rows),
            )
            .child(
                div()
                    .text_xs()
                    .text_color(rgba(theme::faint()))
                    .child(self.tr(
                        "Saved passwords are encrypted on Windows (DPAPI).",
                        "已保存密码在 Windows 上通过 DPAPI 加密。",
                    )),
            );

        div()
            .absolute()
            .occlude()
            .top_0()
            .left_0()
            .size_full()
            .flex()
            .items_center()
            .justify_center()
            .bg(theme::overlay())
            .child(panel)
            .into_any_element()
    }
}
