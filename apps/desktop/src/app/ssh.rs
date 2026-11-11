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
        // The first saved host is the keyboard cursor, so Enter reconnects the
        // last-used host without touching the mouse.
        self.ssh_picker_index = (!self.connections.sorted_sessions().is_empty()).then_some(0);
        cx.notify();
    }

    pub(super) fn close_ssh_picker(&mut self, cx: &mut Context<Self>) {
        self.show_ssh_picker = false;
        self.ssh_picker_index = None;
        cx.notify();
    }

    /// Keyboard semantics for the saved-host list, shared with the other lists
    /// through `kit::row`: arrows move the cursor, Enter connects.
    pub(super) fn handle_ssh_picker_key(
        &mut self,
        key: kit::RowKey,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let sessions = self.connections.sorted_sessions();
        if sessions.is_empty() {
            return;
        }
        let current = self
            .ssh_picker_index
            .filter(|index| *index < sessions.len());
        let mut nav = kit::RowNav::new();
        nav.set_cursor(current);
        let Some(transition) = nav.handle(key, sessions.len()) else {
            return;
        };
        match transition {
            kit::RowTransition::Move(next) => {
                self.ssh_picker_index = Some(next);
                cx.notify();
            }
            kit::RowTransition::Activate(index) => {
                self.connect_saved_session(sessions[index].session.clone(), window, cx);
            }
            kit::RowTransition::ContextMenu(_) | kit::RowTransition::Toggle(_, _) => {}
        }
    }

    /// Ask before removing a saved profile: deleting it also drops its
    /// encrypted password/passphrase, which is not recoverable.
    pub(super) fn request_delete_saved_ssh(
        &mut self,
        session: SavedSession,
        cx: &mut Context<Self>,
    ) {
        self.pending_ssh_delete = Some(session);
        cx.notify();
    }

    pub(super) fn cancel_delete_saved_ssh(&mut self, cx: &mut Context<Self>) {
        self.pending_ssh_delete = None;
        cx.notify();
    }

    pub(super) fn confirm_delete_saved_ssh(&mut self, cx: &mut Context<Self>) {
        let Some(session) = self.pending_ssh_delete.take() else {
            return;
        };
        self.connections.remove_saved(&session.id);
        cx.notify();
    }

    pub(super) fn open_ssh(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.show_ssh_picker = false;
        self.show_ssh = true;
        self.editing_saved_ssh = None;
        self.ssh.error = None;
        // A fresh form never starts with the secret revealed.
        self.ssh.password.update(cx, |field, cx| {
            field.clear(cx);
            field.set_masked(true, cx);
        });
        let host = self.ssh.host.clone();
        host.read(cx).focus(window);
        cx.notify();
    }

    /// Open the full form for an existing saved profile. The password field is
    /// cleared so "leave it empty" keeps the sealed secret and typing a new
    /// one replaces it; changing host/user/port moves the profile on connect.
    pub(super) fn edit_saved_ssh(
        &mut self,
        saved: cob_connections::SavedSession,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.ssh.busy {
            return;
        }
        self.show_ssh_picker = false;
        self.show_ssh = true;
        self.apply_saved_ssh(&saved, cx);
        self.editing_saved_ssh = Some(saved.id.clone());
        self.ssh.error = None;
        // Edits usually change the secret, so start there. The passphrase field
        // is rendered for key profiles too.
        self.ssh.password.read(cx).focus(window);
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
        self.editing_saved_ssh = None;
        self.apply_saved_ssh(&saved, cx);
        if saved.is_key() || saved.has_secret() {
            // The saved profile is the whole input: connect directly instead
            // of flashing the config form on the way. A failed attempt reopens
            // the form, so its error still has somewhere to land.
            self.show_ssh = false;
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
        // An unparsable port used to fall back to 22 silently, connecting to
        // the wrong server while the form showed something else.
        let port = match self.ssh.port.read(cx).value().trim().parse::<u16>() {
            Ok(port) if port > 0 => port,
            _ => {
                self.ssh.error = Some(
                    self.tr(
                        "Port must be a number between 1 and 65535.",
                        "端口必须是 1 到 65535 之间的数字。",
                    )
                    .to_string(),
                );
                cx.notify();
                return;
            }
        };
        if host.is_empty() || user.is_empty() {
            self.ssh.error = Some(
                self.tr("Host and user are required.", "主机和用户名不能为空。")
                    .to_string(),
            );
            cx.notify();
            return;
        }

        let use_agent = self.ssh.use_agent;
        let typed_secret = self.ssh.password.read(cx).value().to_string();
        let saved_secret = if use_agent || !typed_secret.is_empty() {
            None
        } else {
            match self.saved_secret_for_form(&host, port, &user, self.ssh.use_key, use_agent) {
                Ok(secret) => secret,
                Err(error) => {
                    self.ssh.error = Some(format!(
                        "{error}{}",
                        self.tr(". Enter the password again.", "。请重新输入密码。")
                    ));
                    cx.notify();
                    return;
                }
            }
        };
        let secret = if typed_secret.is_empty() {
            saved_secret.unwrap_or_default()
        } else {
            typed_secret
        };
        // Password auth with an empty secret is almost always the result of
        // editing host/user/port away from the saved identity: the lookup no
        // longer matches, and connecting anyway either fails obscurely or
        // stores a profile with no secret. Key auth keeps allowing an empty
        // passphrase for unencrypted keys, and the agent supplies its own.
        if !self.ssh.use_key && !use_agent && secret.is_empty() {
            self.ssh.error = Some(
                self.tr("Enter the password for this host.", "请输入该主机的密码。")
                    .to_string(),
            );
            cx.notify();
            return;
        }

        let auth = if use_agent {
            SshAuth::Agent
        } else if self.ssh.use_key {
            let raw = self.ssh.key_path.read(cx).value().trim().to_string();
            let path = if raw.is_empty() {
                default_key_path()
            } else {
                expand_tilde(&raw)
            };
            SshAuth::Key {
                path,
                passphrase: (!secret.is_empty()).then(|| secret.into()),
            }
        } else {
            SshAuth::Password(secret.into())
        };

        let config = SshConfig {
            host,
            port,
            user,
            auth,
            cols: SSH_TERMINAL_COLS,
            rows: SSH_TERMINAL_ROWS,
            scrollback: 10_000,
            accept_unknown_host_key: self.ssh.trust_new,
            known_hosts_path: None,
            known_hosts_fallback_path: Some(self.known_hosts_fallback.clone()),
            inactivity_timeout: self.ssh_inactivity_timeout(),
        };
        // `~/.ssh/config` may map the typed alias to a real host, user and
        // port. Resolve on a copy so the saved profile keeps the alias the
        // user typed instead of silently turning into the target address.
        let mut connect_config = config.clone();
        connect_config.resolve_alias();
        let config_for_save = config;
        let log_target = format!(
            "{}@{}:{}",
            config_for_save.user, config_for_save.host, config_for_save.port
        );
        // Never log the credential itself; the method tells a failed login
        // apart from a server that refused that kind of auth.
        let auth_label = if use_agent {
            "agent"
        } else if self.ssh.use_key {
            "key"
        } else {
            "password"
        };
        self.ssh.busy = true;
        self.ssh.error = None;
        let generation = self.ssh.generation;
        cx.notify();

        let timeout_message = self
            .tr(
                "The connection timed out after 20 seconds.",
                "连接在 20 秒后超时。",
            )
            .to_string();
        let (tx, rx) = async_channel::bounded(1);
        runtime::runtime().spawn(async move {
            // A black-holed host or a stalled authentication used to keep the
            // form busy forever; every step already renders, so nothing else
            // bounds the total time.
            let result = match tokio::time::timeout(
                SSH_CONNECT_TIMEOUT,
                cob_ssh::connect_session(connect_config),
            )
            .await
            {
                Ok(result) => result.map_err(|error| format!("{error:#}")),
                Err(_) => Err(timeout_message),
            };
            let _ = tx.send(result).await;
        });

        cx.spawn(async move |this, cx| {
            let Ok(result) = rx.recv().await else {
                return;
            };
            // Dropping the session closes it; nothing opens a window once the
            // form was cancelled.
            if this
                .update(cx, |this, _| this.ssh.generation != generation)
                .unwrap_or(true)
            {
                return;
            }
            let session = match result {
                Ok(session) => {
                    log::info!("SSH connection to {log_target} established ({auth_label})");
                    session
                }
                Err(error) => {
                    log::warn!("SSH connection to {log_target} failed ({auth_label}): {error}");
                    let _ = this.update(cx, |this, cx| {
                        this.ssh.busy = false;
                        this.ssh.error = Some(error);
                        // A direct connect from the saved-host picker keeps
                        // the form hidden; a failure needs it to show why.
                        this.show_ssh = true;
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
            let shell_control = control.clone();
            let (probe_tx, probe_rx) = async_channel::bounded(1);
            runtime::runtime().spawn(async move {
                // Independent execs: run them concurrently so the window opens
                // after one round trip instead of two.
                let (pwd_output, shell) = tokio::join!(
                    control.exec("pwd", Duration::from_secs(6), 4096),
                    super::remote::probe_remote_shell(&shell_control),
                );
                let pwd = pwd_output
                    .ok()
                    .map(|output| output.stdout_text().trim().to_string())
                    .filter(|pwd| pwd.starts_with('/'));
                let _ = probe_tx.send((pwd, shell)).await;
            });
            let (pwd, shell) = probe_rx.recv().await.unwrap_or((None, "sh".to_string()));
            let Some(pwd) = pwd else {
                session.terminal.kill();
                let _ = this.update(cx, |this, cx| {
                    this.ssh.busy = false;
                    this.ssh.error = Some(
                        this.tr(
                            "remote pwd did not return an absolute path",
                            "远程 pwd 没有返回绝对路径",
                        )
                        .to_string(),
                    );
                    this.show_ssh = true;
                    cx.notify();
                });
                return;
            };
            let _ = this.update(cx, |this, cx| {
                this.ssh.busy = false;
                // The probing above also takes time; the form may have been
                // cancelled in the meantime.
                if this.ssh.generation != generation {
                    session.terminal.kill();
                    return;
                }
                this.remember_connected_ssh(&config_for_save, ip.as_deref());
                match this.open_remote_window(cx, session, config_for_save.clone(), pwd, shell) {
                    Ok(()) => {
                        this.close_ssh(cx);
                    }
                    Err(error) => {
                        this.ssh.error = Some(error);
                        this.show_ssh = true;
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
            // Consecutive "no agent on the host" probes. A pane that has been
            // idle for a minute does not need a remote `ps` every two seconds;
            // any agent appearance resets the backoff.
            let mut idle_probes = 0u32;
            let base_interval = if crate::gpu::is_software() {
                Duration::from_secs(5)
            } else {
                Duration::from_secs(2)
            };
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
                        idle_probes = 0;
                        handle.set_agent_from_process(Some(found.agent));
                    }
                    ProcessProbe::Snapshot(None) => {
                        // Publish every empty result: the actor uses it to
                        // expire a typed command that never started. A
                        // confirmed agent clears immediately.
                        announced = None;
                        idle_probes = idle_probes.saturating_add(1);
                        let Some(handle) = weak.upgrade() else {
                            break;
                        };
                        handle.set_agent_from_process(None);
                    }
                    // A failed or truncated probe says nothing about the
                    // agent. Only a process can attribute one, so keep the
                    // current badge and wait for the next probe.
                    ProcessProbe::Unavailable => {}
                }
                let interval = if idle_probes >= 30 {
                    Duration::from_secs(15)
                } else {
                    base_interval
                };
                tokio::time::sleep(interval).await;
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
            .active_local_root()
            .map(|root| root.to_path_buf())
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

    /// Explicit refresh from Settings → Agents. Unlike the automatic scan this
    /// clears the previous result, so an agent installed while the app was
    /// running is picked up immediately.
    pub(super) fn rescan_agents(&mut self, cx: &mut Context<Self>) {
        if self.is_remote() || self.active_remote_git().is_some() {
            self.remote_agents_scanning = false;
            self.remote_agents_root = None;
            self.remote_agents.clear();
        } else {
            self.agents_scanning = false;
        }
        self.scan_agents(cx);
        cx.notify();
    }

    /// Fingerprint of the resolved registry: enough to notice an agent being
    /// enabled, disabled, renamed or added without re-probing on every tab
    /// switch.
    fn registry_signature(registry: &[RegistryAgent]) -> u64 {
        use std::hash::{Hash, Hasher};
        let mut hasher = std::collections::hash_map::DefaultHasher::new();
        for agent in registry {
            agent.definition.id.hash(&mut hasher);
            agent.definition.bin.hash(&mut hasher);
            agent.enabled.hash(&mut hasher);
        }
        hasher.finish()
    }

    pub(super) fn scan_remote_agents(&mut self, cx: &mut Context<Self>) {
        // A remote window has a control channel before its first folder is
        // chosen; the PATH probe does not need a workspace root.
        let target = self
            .active_remote_git()
            .map(|remote| (remote.control, Some(remote.root)))
            .or_else(|| {
                self.remote
                    .as_ref()
                    .map(|remote| (remote.control.clone(), None))
            });
        let Some((control, root)) = target else {
            return;
        };
        if self.remote_agents_scanning {
            return;
        }
        let registry = resolve_registry(&self.settings.agents, &self.settings.disabled_agents);
        let signature = Self::registry_signature(&registry);
        if self.remote_agents_root == root
            && self.remote_agents_signature == signature
            && !self.remote_agents.is_empty()
        {
            return;
        }
        self.remote_agents_scanning = true;
        self.remote_agents_root = root;
        self.remote_agents_signature = signature;
        // Probe aliases too, so a CLI installed under a renamed binary
        // (`kiro` for `kiro-cli`) is reported as installed on both sides.
        let mut probe: Vec<&str> = Vec::new();
        for agent in &registry {
            for bin in searchable_bins(&agent.definition) {
                if !probe.contains(&bin) {
                    probe.push(bin);
                }
            }
        }
        let bins = probe.into_iter().map(shq).collect::<Vec<_>>().join(" ");
        let script = format!(
            "for b in {bins}; do p=$(command -v \"$b\" 2>/dev/null) || p=\"\"; printf '%s\\t%s\\n' \"$b\" \"$p\"; done"
        );
        let (tx, rx) = async_channel::bounded(1);
        runtime::runtime().spawn(async move {
            let result = control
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
                        let path = searchable_bins(&agent.definition)
                            .into_iter()
                            .find_map(|bin| paths.get(bin).cloned());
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

    /// Keep the password field's reveal-eye tooltip in the current language.
    /// The field is created once at startup, so a language switch has to push
    /// the new text in; the eye itself lives inside the field.
    pub(super) fn sync_ssh_secret_tooltip(&mut self, cx: &mut Context<Self>) {
        let tooltip = self.tr("Show / hide password", "显示 / 隐藏密码");
        self.ssh.password.update(cx, |field, cx| {
            field.set_secret_tooltip(tooltip, cx);
        });
    }

    pub(super) fn ssh_modal(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let host = self.ssh.host.clone();
        let port = self.ssh.port.clone();
        let user = self.ssh.user.clone();
        let password = self.ssh.password.clone();
        let key_path = self.ssh.key_path.clone();
        let use_key = self.ssh.use_key;
        let use_agent = self.ssh.use_agent;
        let trust_new = self.ssh.trust_new;
        let busy = self.ssh.busy;
        let error = self.ssh.error.clone();
        let password_hint = self.ssh_password_hint(cx);

        let auth_field = if use_agent {
            div()
                .flex()
                .flex_col()
                .gap_1()
                .child(field_label_string(&self.theme, self.tr("SSH AGENT", "SSH AGENT")))
                .child(
                    div()
                        .text_xs()
                        .text_color(rgba(self.theme.faint))
                        .child(self.tr(
                            "Uses the keys already loaded in OpenSSH's agent (or Pageant on Windows). No password is stored.",
                            "使用 OpenSSH agent（Windows 上可回退 Pageant）中已加载的密钥；不会保存密码。",
                        )),
                )
                .into_any_element()
        } else if use_key {
            div()
                .flex()
                .flex_col()
                .gap_1()
                .child(field_label_string(
                    &self.theme,
                    self.tr("PRIVATE KEY", "私钥"),
                ))
                .child(key_path)
                .child(
                    div()
                        .text_xs()
                        .text_color(rgba(self.theme.faint))
                        .child(self.tr(
                            "Leave blank for ~/.ssh/id_ed25519",
                            "留空使用 ~/.ssh/id_ed25519",
                        )),
                )
                .child(field_label_string(
                    &self.theme,
                    self.tr("PASSPHRASE (OPTIONAL)", "口令（可选）"),
                ))
                .child(password)
                .into_any_element()
        } else {
            div()
                .flex()
                .flex_col()
                .gap_1()
                .child(field_label_string(
                    &self.theme,
                    self.tr("PASSWORD", "密码 / 口令"),
                ))
                .child(password)
                .into_any_element()
        };

        let panel = div()
            .w(px(520.0))
            .rounded_lg()
            .bg(rgba(self.theme.panel))
            .border_1()
            .border_color(rgba(self.theme.border_strong))
            .p_5()
            .flex()
            .flex_col()
            .gap_3()
            .child(
                div()
                    .text_lg()
                    .font_weight(gpui::FontWeight::BOLD)
                    .text_color(rgba(self.theme.text))
                    .child(if self.editing_saved_ssh.is_some() {
                        self.tr("Edit SSH session", "编辑 SSH 会话")
                    } else {
                        self.tr("Connect to SSH", "连接 SSH")
                    }),
            )
            .child(
                div()
                    .text_xs()
                    .text_color(rgba(self.theme.muted))
                    .child(self.tr(
                        "A dedicated remote window opens for this host; it never mixes local and remote panes.",
                        "连接后会为该主机打开独立的远程窗口，本地与远程窗格不会混在一起。",
                    )),
            )
            .child(self.ssh_remember_toggle(cx))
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
                            .child(field_label_string(&self.theme, self.tr("HOST", "主机")))
                            .child(host),
                    )
                    .child(
                        div()
                            .w(px(86.0))
                            .flex()
                            .flex_col()
                            .gap_1()
                            .child(field_label_string(&self.theme, self.tr("PORT", "端口")))
                            .child(port),
                    ),
            )
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .child(field_label_string(&self.theme, self.tr("USER", "用户")))
                    .child(user),
            )
            .child(
                div()
                    .flex()
                    .gap_1()
                    .child(seg_button(&self.theme,
                        self.tr("Password", "密码"),
                        !use_key && !use_agent,
                        cx.listener(|this, _event, _window, cx| {
                            this.ssh.use_key = false;
                            this.ssh.use_agent = false;
                            cx.notify();
                        }),
                    ))
                    .child(seg_button(&self.theme,
                        self.tr("Private key", "私钥"),
                        use_key,
                        cx.listener(|this, _event, _window, cx| {
                            this.ssh.use_key = true;
                            this.ssh.use_agent = false;
                            cx.notify();
                        }),
                    ))
                    .child(seg_button(&self.theme,
                        self.tr("SSH agent", "SSH Agent"),
                        use_agent,
                        cx.listener(|this, _event, _window, cx| {
                            this.ssh.use_key = false;
                            this.ssh.use_agent = true;
                            cx.notify();
                        }),
                    )),
            )
            .child(auth_field)
            .child(password_hint)
            .when(self.editing_saved_ssh.is_some(), |this| {
                this.child(
                    div()
                        .text_xs()
                        .text_color(rgba(self.theme.info))
                        .child(self.tr(
                            "Editing a saved session: leave the password/passphrase empty to keep it, or type a new one to replace it. Connecting saves the change.",
                            "正在编辑已保存会话：密码/口令留空表示保留原值，输入新值则替换；连接成功后会写回该会话。",
                        )),
                )
            })
            .child(
                kit::row(
                    div().id("trust-new-host"),
                    &self.theme,
                    kit::RowProps {
                        padding_left: 0.0,
                        padding_right: 0.0,
                        ..kit::RowProps::list()
                    },
                )
                    .gap_2()
                    .on_click(cx.listener(|this, _event, _window, cx| {
                        this.ssh.trust_new = !this.ssh.trust_new;
                        cx.notify();
                    }))
                    .child(kit::toggle(div(), &self.theme, trust_new))
                    .child(
                        div()
                            .text_xs()
                            .text_color(rgba(self.theme.muted))
                            .child(self.tr("Trust a new host key", "信任新主机密钥")),
                    ),
            )
            .when(error.is_some(), |this| {
                this.child(
                    div()
                        .p_2()
                        .rounded_md()
                        .bg(rgba(self.theme.danger_bg))
                        .text_xs()
                        .text_color(rgba(self.theme.danger_text))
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
                        kit::button(
                            div().id("ssh-cancel"),
                            &self.theme,
                            kit::ButtonKind::Secondary,
                            kit::ButtonSize::Dialog,
                        )
                            .on_click(cx.listener(|this, _event, _window, cx| {
                                this.close_ssh(cx);
                                cx.notify();
                            }))
                            .child(self.tr("Cancel", "取消")),
                    )
                    .child(
                        kit::button(
                            div().id("ssh-connect"),
                            &self.theme,
                            kit::ButtonKind::Primary,
                            kit::ButtonSize::Dialog,
                        )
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

        kit::centered(kit::backdrop(&self.theme, true, self.enter_animation()))
            .child(kit::fade_body(panel, self.enter_animation()))
    }

    /// VS Code's remote host picker: saved hosts first, then "Connect to
    /// Host…". In a remote window it also offers a separate local window.
    pub(super) fn ssh_picker_modal(&self, cx: &mut Context<Self>) -> AnyElement {
        // Sorted and cached by `Connections`; this modal repaints every frame.
        let sessions = self.connections.sorted_sessions();

        let mut rows = Vec::new();
        if self.is_remote() {
            rows.push(
                kit::row(
                    div().id("ssh-picker-local-window"),
                    &self.theme,
                    kit::RowProps {
                        height: 32.0,
                        ..kit::RowProps::list()
                    },
                )
                .rounded(px(self.theme.metrics().radius_md))
                .gap_3()
                .on_click(cx.listener(|this, _event, _window, cx| {
                    this.close_ssh_picker(cx);
                    if let Err(error) = this.open_local_window(cx) {
                        this.error = Some(error);
                    }
                    cx.notify();
                }))
                .child(
                    div()
                        .w(px(18.0))
                        .text_color(rgba(self.theme.accent))
                        .child("▣"),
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
                                .text_color(rgba(self.theme.text))
                                .child(self.tr("Open Local Window…", "打开本地窗口…")),
                        )
                        .child(
                            div()
                                .text_xs()
                                .text_color(rgba(self.theme.dim))
                                .child(self.tr(
                                    "A separate local window, independent of this SSH host",
                                    "一个独立的本地窗口，与该 SSH 主机互不影响",
                                )),
                        ),
                )
                .into_any_element(),
            );
        }
        rows.push(
            kit::row(
                div().id("ssh-picker-new"),
                &self.theme,
                kit::RowProps {
                    height: 32.0,
                    ..kit::RowProps::list()
                },
            )
            .rounded(px(self.theme.metrics().radius_md))
            .gap_3()
            .on_click(cx.listener(|this, _event, window, cx| {
                this.open_ssh(window, cx);
            }))
            .child(
                div()
                    .w(px(18.0))
                    .text_color(rgba(self.theme.accent))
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
                            .text_color(rgba(self.theme.text))
                            .child(self.tr("Connect to Host…", "连接到主机…")),
                    )
                    .child(
                        div()
                            .text_xs()
                            .text_color(rgba(self.theme.dim))
                            .child(self.tr(
                                "Enter host, user, port and authentication",
                                "输入主机、用户、端口和认证方式",
                            )),
                    ),
            )
            .into_any_element(),
        );

        for (index, row) in sessions.iter().enumerate() {
            let session = &row.session;
            let sessions_for_connect = sessions.clone();
            let sessions_for_edit = sessions.clone();
            let sessions_for_delete = sessions.clone();
            let label = row.label.clone();
            let auth_label = if session.is_key() {
                if session.has_secret() {
                    self.tr("private key + saved passphrase", "私钥 + 已保存口令")
                } else {
                    self.tr("private key (passphrase required)", "私钥（需要口令）")
                }
                .to_string()
            } else if session.is_agent() {
                self.tr("SSH agent", "SSH Agent").to_string()
            } else if session.has_secret() {
                self.tr("saved password", "已保存密码").to_string()
            } else {
                self.tr("password required", "需要密码").to_string()
            };
            let can_connect = session.is_key() || session.has_secret();
            let row_id = format!("ssh-picker-{}", session.id);
            let selected = self.ssh_picker_index == Some(index);
            rows.push(
                kit::row(
                    div().id(SharedString::from(row_id)),
                    &self.theme,
                    kit::RowProps {
                        height: 32.0,
                        ..kit::RowProps::list().selected(selected)
                    },
                )
                .rounded(px(self.theme.metrics().radius_md))
                .gap_3()
                .on_click(cx.listener(move |this, _event, window, cx| {
                    window.focus(&this.ssh_picker_focus);
                    this.ssh_picker_index = Some(index);
                    this.connect_saved_session(
                        sessions_for_connect[index].session.clone(),
                        window,
                        cx,
                    );
                }))
                .child(
                    div()
                        .w(px(18.0))
                        .text_color(rgba(if can_connect {
                            self.theme.accent
                        } else {
                            self.theme.muted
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
                                .text_color(rgba(self.theme.text))
                                .child(label),
                        )
                        .child(
                            div()
                                .truncate()
                                .text_xs()
                                .text_color(rgba(self.theme.dim))
                                .child(auth_label),
                        ),
                )
                .child(
                    kit::icon_button(
                        div()
                            .id(SharedString::from(format!(
                                "ssh-picker-edit-{}",
                                session.id
                            )))
                            .w(px(20.0))
                            .h(px(20.0))
                            .flex()
                            .items_center()
                            .justify_center()
                            .rounded(px(self.theme.metrics().radius_sm))
                            .text_xs()
                            .text_color(rgba(self.theme.muted)),
                        &self.theme,
                    )
                    .on_click(cx.listener(move |this, _event, window, cx| {
                        cx.stop_propagation();
                        this.edit_saved_ssh(sessions_for_edit[index].session.clone(), window, cx);
                    }))
                    // Same mirrored pencil as the form's saved list.
                    .child("🖉"),
                )
                .child(
                    kit::window_control_button(
                        div()
                            .id(SharedString::from(format!(
                                "ssh-picker-delete-{}",
                                session.id
                            )))
                            .w(px(20.0))
                            .h(px(20.0))
                            .flex()
                            .items_center()
                            .justify_center()
                            .rounded(px(self.theme.metrics().radius_sm))
                            .text_xs()
                            .text_color(rgba(self.theme.muted)),
                        &self.theme,
                        true,
                    )
                    .on_click(cx.listener(move |this, _event, _window, cx| {
                        cx.stop_propagation();
                        this.request_delete_saved_ssh(
                            sessions_for_delete[index].session.clone(),
                            cx,
                        );
                    }))
                    .child("×"),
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
                    .text_color(rgba(self.theme.faint))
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
            .bg(rgba(self.theme.panel))
            .border_1()
            .border_color(rgba(self.theme.border_strong))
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
                            .text_color(rgba(self.theme.text))
                            .child(self.tr("Remote", "远程")),
                    )
                    .child(
                        kit::icon_button(
                            div()
                                .id("ssh-picker-close")
                                .px_2()
                                .py_1()
                                .rounded(px(self.theme.metrics().radius_sm))
                                .text_xs()
                                .text_color(rgba(self.theme.muted)),
                            &self.theme,
                        )
                            .on_click(cx.listener(|this, _event, _window, cx| {
                                this.close_ssh_picker(cx);
                            }))
                            .child(self.tr("Close", "关闭")),
                    ),
            )
            .child(
                div()
                    .text_xs()
                    .text_color(rgba(self.theme.muted))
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
                    .track_focus(&self.ssh_picker_focus)
                    .children(rows),
            )
            .child(
                div()
                    .text_xs()
                    .text_color(rgba(self.theme.faint))
                    .child(self.tr(
                        "Saved passwords are encrypted on Windows (DPAPI).",
                        "已保存密码在 Windows 上通过 DPAPI 加密。",
                    )),
            );

        kit::centered(kit::backdrop(&self.theme, true, self.enter_animation()))
            .child(kit::fade_body(panel, self.enter_animation()))
            .into_any_element()
    }

    /// Confirmation for removing a saved SSH profile. The encrypted
    /// password/passphrase is deleted with it; the key file is untouched.
    pub(super) fn ssh_delete_modal(&self, cx: &mut Context<Self>) -> AnyElement {
        let Some(session) = &self.pending_ssh_delete else {
            return div().into_any_element();
        };
        let label = session.display_label();
        self.confirm_dialog(
            cx,
            460.0,
            vec![
                div()
                    .text_lg()
                    .font_weight(gpui::FontWeight::BOLD)
                    .text_color(rgba(self.theme.text))
                    .child(self.tr("Delete SSH session", "删除 SSH 会话"))
                    .into_any_element(),
                div()
                    .text_sm()
                    .text_color(rgba(self.theme.text_secondary))
                    .child(match self.settings.language {
                        Language::En => format!("Remove \"{label}\"?"),
                        Language::Zh => format!("要删除“{label}”吗？"),
                    })
                    .into_any_element(),
                div()
                    .text_xs()
                    .text_color(rgba(self.theme.muted))
                    .child(self.tr(
                        "The saved password or key passphrase will be deleted. The key file itself is not touched.",
                        "已保存的密码或私钥口令会一并删除；私钥文件本身不会被删除。",
                    ))
                    .into_any_element(),
            ],
            "ssh-delete-cancel",
            self.tr("Cancel", "取消"),
            |this, _event, _window, cx| this.cancel_delete_saved_ssh(cx),
            "ssh-delete-confirm",
            self.tr("Delete", "删除"),
            true,
            |this, _event, _window, cx| this.confirm_delete_saved_ssh(cx),
        )
            .into_any_element()
    }
}
