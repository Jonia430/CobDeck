//! Recent-workspace picker, saved SSH sessions and their UI.
//!
//! This module is a child of `app`, so it can keep the connection stores and
//! the modal fragments together without making every field part of the shell.
//! The plaintext password only exists while the user edits the form or while a
//! connection is being established; the store always keeps ciphertext.

use super::*;

use cob_connections::{RecentEntry, RecentStore, SavedAuth, SavedSession, SavedSessions};

/// One saved session as the SSH picker and the connect form show it.
pub(crate) struct SavedSessionRow {
    pub(crate) session: SavedSession,
    /// `user@host` label. Stored once so painting a row does not format it
    /// again on every frame.
    pub(crate) label: SharedString,
}

/// Durable state owned by [`CobDeckApp`].
pub(crate) struct Connections {
    recent: RecentStore,
    saved: SavedSessions,
    /// Most recently used first. Both the SSH picker and the connect form are
    /// rebuilt on every frame, so sorting (and cloning) every profile per
    /// frame was pure waste; this is rebuilt only when the store changes.
    sorted: RefCell<Option<Rc<Vec<SavedSessionRow>>>>,
    recent_path: PathBuf,
    saved_path: PathBuf,
}

impl Connections {
    pub(crate) fn load(state_path: &Path) -> Self {
        Self {
            recent: RecentStore::load_or_default(&crate::storage::recents(state_path)),
            saved: SavedSessions::load_or_default(&crate::storage::ssh_sessions(state_path)),
            sorted: RefCell::new(None),
            recent_path: crate::storage::recents(state_path),
            saved_path: crate::storage::ssh_sessions(state_path),
        }
    }

    /// Seed the picker with the workspaces that already exist, then promote the
    /// active one. Running this on every launch makes the first open of the
    /// feature useful even when `recents.json` did not exist yet.
    pub(crate) fn seed(&mut self, workspaces: &WorkspaceSet) {
        if self.recent.is_empty() {
            for workspace in workspaces.workspaces().iter().rev() {
                self.recent.record_local(workspace.root.clone());
            }
        }
        if let Some(root) = workspaces.active_root() {
            self.recent.record_local(root);
        }
        self.save_recent();
    }

    pub(crate) fn recent_entries(&self) -> &[RecentEntry] {
        self.recent.entries()
    }

    pub(crate) fn saved_sessions(&self) -> &[SavedSession] {
        self.saved.sessions()
    }

    /// Saved sessions ordered by most recent use, ready to paint.
    pub(crate) fn sorted_sessions(&self) -> Rc<Vec<SavedSessionRow>> {
        if let Some(rows) = self.sorted.borrow().as_ref() {
            return rows.clone();
        }
        let mut sessions: Vec<&SavedSession> = self.saved_sessions().iter().collect();
        // Most recently used first; insertion order alone would hide the
        // session the user just reconnected to below older profiles.
        sessions.sort_by(|left, right| {
            right
                .updated_at
                .cmp(&left.updated_at)
                .then_with(|| left.host.cmp(&right.host))
        });
        let rows: Rc<Vec<SavedSessionRow>> = Rc::new(
            sessions
                .into_iter()
                .map(|session| SavedSessionRow {
                    label: session.display_label().into(),
                    session: session.clone(),
                })
                .collect(),
        );
        *self.sorted.borrow_mut() = Some(rows.clone());
        rows
    }

    pub(crate) fn find_saved(&self, host: &str, port: u16, user: &str) -> Option<&SavedSession> {
        self.saved.find(host, port, user)
    }

    pub(crate) fn secret(&self, id: &str) -> Result<Option<String>, String> {
        self.saved.secret(id).map_err(|error| error.to_string())
    }

    /// Another window shares these files. Re-read before every mutation so a
    /// whole-file write cannot erase entries that window added meanwhile.
    fn reload_recent(&mut self) {
        self.recent = RecentStore::load_or_default(&self.recent_path);
    }

    fn reload_saved(&mut self) {
        self.saved = SavedSessions::load_or_default(&self.saved_path);
        *self.sorted.borrow_mut() = None;
    }

    pub(crate) fn record_local(&mut self, root: &Path) {
        self.reload_recent();
        if self.recent.record_local(root.to_path_buf()) {
            self.save_recent();
        }
    }

    pub(crate) fn record_ssh(
        &mut self,
        user: &str,
        host: &str,
        port: u16,
        path: &str,
        ip: Option<&str>,
    ) {
        self.reload_recent();
        if self.recent.record_ssh(user, host, port, path, ip) {
            self.save_recent();
        }
    }

    /// Persist a successful connection. Passwords and key passphrases are
    /// encrypted by `cob-secret` before the file is written. Returns the id of
    /// the profile that was inserted or updated.
    pub(crate) fn remember(
        &mut self,
        config: &SshConfig,
        ip: Option<&str>,
    ) -> Result<String, String> {
        self.reload_saved();
        let auth = match &config.auth {
            SshAuth::Password(_) => SavedAuth::password(),
            SshAuth::Key { path, .. } => SavedAuth::key(path.clone()),
            SshAuth::Agent => SavedAuth::agent(),
        };
        let id = self.saved.upsert(
            &config.host,
            config.port,
            &config.user,
            config.accept_unknown_host_key,
            ip,
            auth,
        );
        let secret = match &config.auth {
            SshAuth::Password(password) if !password.is_empty() => Some(password.as_str()),
            SshAuth::Key {
                passphrase: Some(passphrase),
                ..
            } if !passphrase.is_empty() => Some(passphrase.as_str()),
            _ => None,
        };
        let mut secret_error = None;
        if let Some(secret) = secret {
            if let Err(error) = self.saved.set_secret(&id, secret) {
                // Do not keep an old password attached to a profile whose new
                // password could not be sealed.
                let _ = self.saved.clear_secret(&id);
                secret_error = Some(error.to_string());
            }
        }
        self.saved
            .save(&self.saved_path)
            .map_err(|error| error.to_string())?;
        match secret_error {
            Some(error) => Err(error),
            None => Ok(id),
        }
    }

    pub(crate) fn update_ip(&mut self, host: &str, port: u16, user: &str, ip: Option<&str>) {
        self.reload_saved();
        let Some(session) = self.saved.find(host, port, user) else {
            return;
        };
        let id = session.id.clone();
        if self.saved.set_ip(&id, ip) {
            if let Err(error) = self.saved.save(&self.saved_path) {
                log::warn!("could not save SSH session IP: {error}");
            }
        }
    }

    pub(crate) fn remove_saved(&mut self, id: &str) -> bool {
        self.reload_saved();
        if !self.saved.remove(id) {
            return false;
        }
        if let Err(error) = self.saved.save(&self.saved_path) {
            log::warn!("could not save SSH sessions: {error}");
        }
        true
    }

    fn save_recent(&mut self) {
        if let Err(error) = self.recent.save(&self.recent_path) {
            log::warn!("could not save recent workspaces: {error}");
        }
    }
}

impl CobDeckApp {
    pub(crate) fn seed_connections(&mut self) {
        self.connections.seed(&self.workspaces);
        if let Some(root) = self.workspaces.active_root() {
            self.connections.record_local(&root);
        }
    }

    pub(crate) fn record_local_workspace(&mut self) {
        // Remote roots look like `PathBuf`s but are POSIX strings; they must
        // never enter the local recents list.
        if self.is_remote() {
            return;
        }
        if let Some(root) = self.workspaces.active_root() {
            self.connections.record_local(&root);
        }
    }

    /// Add or activate a local folder. Kept separate from `commit_workspace`
    /// so recent rows can reuse the same error handling.
    pub(crate) fn open_local_workspace(
        &mut self,
        path: PathBuf,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let previous = self.workspaces.active_id().map(str::to_string);
        match self.workspaces.add_local(path) {
            Ok(workspace) => {
                if let Some(previous) = previous {
                    self.workspaces.activate(&previous);
                }
                self.workspace_input = None;
                self.workspace_error = None;
                self.switch_workspace(&workspace.id, window, cx);
            }
            Err(error) => {
                self.workspace_error = Some(error.to_string());
                cx.notify();
            }
        }
    }

    pub(crate) fn open_recent_entry(
        &mut self,
        entry: RecentEntry,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match entry {
            RecentEntry::Local { root } => {
                self.open_local_workspace(root, window, cx);
            }
            RecentEntry::Ssh {
                user, host, port, ..
            } => {
                let saved = self.connections.find_saved(&host, port, &user).cloned();
                match &saved {
                    Some(saved) => self.apply_saved_ssh(saved, cx),
                    None => {
                        self.fill_ssh_account(&user, &host, port, cx);
                        self.ssh.use_key = false;
                        self.ssh.use_agent = false;
                        self.ssh.trust_new = false;
                    }
                }
                self.workspace_input = None;
                self.workspace_error = None;
                self.show_ssh = true;
                self.ssh.error = None;
                cx.notify();

                let can_reconnect = saved
                    .as_ref()
                    .is_some_and(|saved| saved.is_key() || saved.is_agent() || saved.has_secret());
                if can_reconnect {
                    self.connect_ssh(cx);
                } else {
                    self.focus_ssh_secret(window, cx);
                }
            }
        }
    }

    pub(crate) fn apply_saved_ssh(&mut self, saved: &SavedSession, cx: &mut Context<Self>) {
        self.ssh
            .host
            .update(cx, |field, cx| field.set_value(saved.host.clone(), cx));
        self.ssh
            .port
            .update(cx, |field, cx| field.set_value(saved.port.to_string(), cx));
        self.ssh
            .user
            .update(cx, |field, cx| field.set_value(saved.user.clone(), cx));
        self.ssh.password.update(cx, |field, cx| field.clear(cx));
        match &saved.auth {
            SavedAuth::Key { path, .. } => {
                self.ssh.use_key = true;
                self.ssh.use_agent = false;
                self.ssh.key_path.update(cx, |field, cx| {
                    field.set_value(display_path(path), cx);
                });
            }
            SavedAuth::Password { .. } => {
                self.ssh.use_key = false;
                self.ssh.use_agent = false;
            }
            SavedAuth::Agent => {
                self.ssh.use_key = false;
                self.ssh.use_agent = true;
            }
        }
        self.ssh.trust_new = saved.accept_unknown_host_key;
        self.ssh.error = None;
    }

    pub(crate) fn fill_ssh_account(
        &mut self,
        user: &str,
        host: &str,
        port: u16,
        cx: &mut Context<Self>,
    ) {
        self.ssh
            .host
            .update(cx, |field, cx| field.set_value(host.to_string(), cx));
        self.ssh
            .port
            .update(cx, |field, cx| field.set_value(port.to_string(), cx));
        self.ssh
            .user
            .update(cx, |field, cx| field.set_value(user.to_string(), cx));
        self.ssh.password.update(cx, |field, cx| field.clear(cx));
    }

    pub(crate) fn focus_ssh_secret(&self, window: &mut Window, cx: &Context<Self>) {
        // The agent supplies its own key; there is no secret field to focus.
        let field = if self.ssh.use_agent {
            self.ssh.host.clone()
        } else if self.ssh.use_key {
            self.ssh.key_path.clone()
        } else {
            self.ssh.password.clone()
        };
        field.read(cx).focus(window);
    }

    pub(crate) fn close_ssh(&mut self, cx: &mut Context<Self>) {
        self.show_ssh = false;
        self.editing_saved_ssh = None;
        self.ssh.error = None;
        // Cancel any connection still in flight: it must not open a window
        // after the user dismissed the form.
        self.ssh.generation = self.ssh.generation.wrapping_add(1);
        self.ssh.busy = false;
        // Keep the password out of the form after the dialog is gone.
        self.ssh.password.update(cx, |field, cx| field.clear(cx));
    }

    /// Decrypt the saved password/passphrase for the current form values when
    /// the authentication method still matches. An explicit typed password
    /// always wins (the caller handles that part).
    pub(crate) fn saved_secret_for_form(
        &self,
        host: &str,
        port: u16,
        user: &str,
        use_key: bool,
        use_agent: bool,
    ) -> Result<Option<String>, String> {
        let Some(saved) = self.connections.find_saved(host, port, user) else {
            return Ok(None);
        };
        if saved.is_key() != use_key || saved.is_agent() != use_agent {
            return Ok(None);
        }
        self.connections.secret(&saved.id)
    }

    pub(crate) fn remember_connected_ssh(&mut self, config: &SshConfig, ip: Option<&str>) {
        self.connections
            .update_ip(&config.host, config.port, &config.user, ip);
        // Editing an existing profile is an explicit "save": it must update
        // that entry even when automatic saving is switched off.
        let editing = self.editing_saved_ssh.take();
        if !self.settings.remember_ssh_sessions && editing.is_none() {
            return;
        }
        match self.connections.remember(config, ip) {
            Ok(id) => {
                // Changing host/user/port makes `upsert` create a new profile;
                // remove the old identity so editing does not leave a stale
                // duplicate behind.
                if let Some(old_id) = editing
                    && old_id != id
                {
                    self.connections.remove_saved(&old_id);
                }
            }
            Err(error) => log::warn!("could not save SSH session: {error}"),
        }
    }

    pub(crate) fn record_connected_ssh(&mut self, pane_id: &str, root: &str) {
        let info = self.panes.get(pane_id).and_then(|pane| {
            let control = pane.ssh_control.as_ref()?;
            let config = control.config();
            Some((
                config.user.clone(),
                config.host.clone(),
                config.port,
                pane.ssh_ip.clone(),
            ))
        });
        let Some((user, host, port, ip)) = info else {
            return;
        };
        self.connections
            .record_ssh(&user, &host, port, root, ip.as_deref());
        self.connections
            .update_ip(&host, port, &user, ip.as_deref());
    }

    /// Rows shown under the folder field in the add-workspace dialog.
    pub(crate) fn workspace_recent_section(&self, cx: &mut Context<Self>) -> AnyElement {
        let entries = self.connections.recent_entries();
        if entries.is_empty() {
            return div().into_any_element();
        }
        let mut rows = Vec::with_capacity(entries.len());
        for (index, entry) in entries.iter().enumerate() {
            let is_ssh = entry.is_ssh();
            let entry_for_click = entry.clone();
            let (title, detail) = match entry {
                RecentEntry::Local { root } => (
                    root.file_name()
                        .and_then(|name| name.to_str())
                        .filter(|name| !name.is_empty())
                        .unwrap_or("workspace")
                        .to_string(),
                    display_path(root),
                ),
                RecentEntry::Ssh { .. } => (
                    entry.display(),
                    self.tr("SSH workspace", "SSH 工作区").to_string(),
                ),
            };
            rows.push(
                div()
                    .id(SharedString::from(format!("workspace-recent-{index}")))
                    .px_2()
                    .py_1()
                    .rounded_md()
                    .flex()
                    .items_center()
                    .gap_2()
                    .cursor_pointer()
                    .hover(|style| style.bg(rgba(theme::hover())))
                    .on_click(cx.listener(move |this, _event, window, cx| {
                        this.open_recent_entry(entry_for_click.clone(), window, cx);
                    }))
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
                                    .text_color(rgba(theme::text_secondary()))
                                    .child(title),
                            )
                            .child(
                                div()
                                    .truncate()
                                    .text_xs()
                                    .text_color(rgba(theme::dim()))
                                    .child(detail),
                            ),
                    )
                    .when(is_ssh, |this| {
                        this.child(
                            div()
                                .flex_shrink_0()
                                .px_1()
                                .rounded_sm()
                                .bg(rgba(theme::accent_bg()))
                                .text_xs()
                                .text_color(rgba(theme::accent()))
                                .child("SSH"),
                        )
                    })
                    .into_any_element(),
            );
        }

        div()
            .flex()
            .flex_col()
            .gap_1()
            .child(field_label_string(self.tr("RECENT", "最近打开")))
            .child(
                div()
                    .id("workspace-recents")
                    .max_h(px(244.0))
                    .overflow_y_scroll()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .children(rows),
            )
            .into_any_element()
    }

    /// Saved sessions, the encrypted-password hint and the remember toggle.
    pub(crate) fn ssh_saved_section(&self, cx: &mut Context<Self>) -> AnyElement {
        // Sorted and cached by `Connections`: this section is rebuilt on every
        // frame while it is open.
        let sessions = self.connections.sorted_sessions();
        let mut rows = Vec::with_capacity(sessions.len());
        for (index, row) in sessions.iter().enumerate() {
            let session = &row.session;
            let sessions_for_click = sessions.clone();
            let sessions_for_edit = sessions.clone();
            let sessions_for_delete = sessions.clone();
            let row_id = session.id.clone();
            let auth_label = if session.is_key() {
                self.tr("private key", "私钥").to_string()
            } else if session.has_secret() {
                self.tr("password saved", "已保存密码").to_string()
            } else {
                self.tr("no saved password", "未保存密码").to_string()
            };
            rows.push(
                div()
                    .id(SharedString::from(format!("saved-ssh-{row_id}")))
                    .px_2()
                    .py_1()
                    .rounded_md()
                    .flex()
                    .items_center()
                    .gap_2()
                    .cursor_pointer()
                    .hover(|style| style.bg(rgba(theme::hover())))
                    // A plain click on the row is "use this profile now".
                    // Only the pencil opens the form for editing.
                    .on_click(cx.listener(move |this, _event, window, cx| {
                        this.connect_saved_session(
                            sessions_for_click[index].session.clone(),
                            window,
                            cx,
                        );
                    }))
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
                                    .text_color(rgba(theme::text_secondary()))
                                    .child(row.label.clone()),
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
                            .id(SharedString::from(format!("edit-saved-ssh-{row_id}")))
                            .px_1()
                            .rounded_sm()
                            .text_xs()
                            .text_color(rgba(theme::muted()))
                            .cursor_pointer()
                            .hover(|style| {
                                style
                                    .bg(rgba(theme::hover()))
                                    .text_color(rgba(theme::text()))
                            })
                            .on_click(cx.listener(move |this, _event, window, cx| {
                                cx.stop_propagation();
                                this.edit_saved_ssh(
                                    sessions_for_edit[index].session.clone(),
                                    window,
                                    cx,
                                );
                            }))
                            // Mirrored pencil (tip to the lower left), the
                            // conventional edit icon; U+270E points the other
                            // way and reads as reversed.
                            .child("🖉"),
                    )
                    .child(
                        div()
                            .id(SharedString::from(format!("delete-saved-ssh-{row_id}")))
                            .px_1()
                            .rounded_sm()
                            .text_xs()
                            .text_color(rgba(theme::muted()))
                            .cursor_pointer()
                            .hover(|style| {
                                style
                                    .bg(rgba(theme::danger_bg()))
                                    .text_color(rgba(theme::danger()))
                            })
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

        let can_remember = cob_secret::is_available();
        let remember = self.settings.remember_ssh_sessions;
        let remember_label = if can_remember {
            self.tr(
                "Save this session (password encrypted)",
                "保存此会话（密码加密）",
            )
        } else {
            self.tr(
                "Save this session (password cannot be encrypted here)",
                "保存此会话（此平台无法加密密码）",
            )
        };

        let mut section = div().flex().flex_col().gap_2();
        if !rows.is_empty() {
            section = section
                .child(field_label_string(self.tr("SAVED SESSIONS", "已保存会话")))
                .child(
                    div()
                        .id("saved-ssh-list")
                        .max_h(px(126.0))
                        .overflow_y_scroll()
                        .flex()
                        .flex_col()
                        .gap_1()
                        .children(rows),
                );
        }
        section
            .child(
                div()
                    .id("remember-ssh")
                    .flex()
                    .items_center()
                    .gap_2()
                    .cursor_pointer()
                    .on_click(cx.listener(move |this, _event, _window, cx| {
                        this.settings.remember_ssh_sessions = !this.settings.remember_ssh_sessions;
                        this.save_settings();
                        cx.notify();
                    }))
                    .child(
                        div()
                            .text_sm()
                            .text_color(rgba(if remember {
                                theme::accent()
                            } else {
                                theme::muted()
                            }))
                            .child(if remember { "[x]" } else { "[ ]" }),
                    )
                    .child(
                        div()
                            .text_xs()
                            .text_color(rgba(theme::muted()))
                            .child(remember_label),
                    ),
            )
            .into_any_element()
    }

    pub(crate) fn ssh_password_hint(&self, cx: &Context<Self>) -> AnyElement {
        if !cob_secret::is_available() {
            return div().into_any_element();
        }
        let host = self.ssh.host.read(cx).value().trim().to_string();
        let port = self
            .ssh
            .port
            .read(cx)
            .value()
            .trim()
            .parse::<u16>()
            .unwrap_or(22);
        let user = self.ssh.user.read(cx).value().trim().to_string();
        let password_empty = self.ssh.password.read(cx).value().is_empty();
        let saved = self.connections.find_saved(&host, port, &user);
        let Some(saved) = saved else {
            return div().into_any_element();
        };
        if saved.is_key() != self.ssh.use_key
            || saved.is_agent() != self.ssh.use_agent
            || !password_empty
            || !saved.has_secret()
        {
            return div().into_any_element();
        }
        div()
            .text_xs()
            .text_color(rgba(theme::info()))
            .child(self.tr(
                "The encrypted secret saved for this session will be used.",
                "将使用此会话已加密保存的密码或口令。",
            ))
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_state(name: &str) -> PathBuf {
        static COUNTER: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let dir = std::env::temp_dir().join(format!(
            "cob-connections-{name}-{}-{}",
            std::process::id(),
            COUNTER.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        crate::storage::state(&dir)
    }

    fn config(host: &str) -> SshConfig {
        SshConfig {
            host: host.to_string(),
            port: 22,
            user: "dev".to_string(),
            auth: SshAuth::Password(String::new()),
            cols: 80,
            rows: 24,
            scrollback: 1000,
            accept_unknown_host_key: true,
            known_hosts_path: None,
            known_hosts_fallback_path: None,
        }
    }

    #[test]
    fn two_windows_keep_each_others_recent_workspaces() {
        let state = temp_state("recent-merge");
        // Both windows load before either writes, exactly like two app
        // instances sharing the config directory.
        let mut first = Connections::load(&state);
        let mut second = Connections::load(&state);
        first.record_local(Path::new("D:/work/one"));
        second.record_local(Path::new("D:/work/two"));

        let reloaded = Connections::load(&state);
        let roots: Vec<String> = reloaded
            .recent_entries()
            .iter()
            .filter_map(|entry| entry.local_root())
            .map(|root| root.display().to_string().replace('\\', "/"))
            .collect();
        assert!(roots.iter().any(|root| root.ends_with("one")), "{roots:?}");
        assert!(roots.iter().any(|root| root.ends_with("two")), "{roots:?}");
    }

    #[test]
    fn two_windows_keep_each_others_saved_sessions() {
        let state = temp_state("saved-merge");
        let mut first = Connections::load(&state);
        let mut second = Connections::load(&state);
        first.remember(&config("alpha"), None).unwrap();
        second.remember(&config("beta"), None).unwrap();

        let reloaded = Connections::load(&state);
        let hosts: Vec<&str> = reloaded
            .saved_sessions()
            .iter()
            .map(|session| session.host.as_str())
            .collect();
        assert!(hosts.contains(&"alpha"), "{hosts:?}");
        assert!(hosts.contains(&"beta"), "{hosts:?}");
        // Two profiles saved from two windows must not share an id.
        let mut ids: Vec<&str> = reloaded
            .saved_sessions()
            .iter()
            .map(|session| session.id.as_str())
            .collect();
        ids.sort_unstable();
        ids.dedup();
        assert_eq!(ids.len(), reloaded.saved_sessions().len());
    }
}
