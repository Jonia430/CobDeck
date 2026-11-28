//! Recent-workspace picker, saved SSH sessions and their UI.
//!
//! This module is a child of `app`, so it can keep the connection stores and
//! the modal fragments together without making every field part of the shell.
//! The plaintext password only exists while the user edits the form or while a
//! connection is being established; the store always keeps ciphertext.

use super::*;

use cob_connections::{
    LoadWarning, RecentEntry, RecentStore, SavedAuth, SavedOneKey, SavedSession, SavedSessions,
};

pub(crate) struct OneKeySave {
    pub(crate) label: String,
    pub(crate) user: String,
    pub(crate) password: cob_secret::SecretString,
}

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
    /// Corrupt files that were backed up during load. The app shows them once
    /// so a user who lost their connection list knows where the copy went.
    warnings: Vec<LoadWarning>,
}

impl Connections {
    pub(crate) fn load(state_path: &Path) -> Self {
        let recent_path = crate::storage::recents(state_path);
        let saved_path = crate::storage::ssh_sessions(state_path);
        let recent = RecentStore::load(&recent_path);
        let saved = SavedSessions::load(&saved_path);
        let warnings = recent.warnings.into_iter().chain(saved.warnings).collect();
        Self {
            recent: recent.store,
            saved: saved.store,
            sorted: RefCell::new(None),
            recent_path,
            saved_path,
            warnings,
        }
    }

    /// Take the load warnings so they are reported exactly once.
    pub(crate) fn take_warnings(&mut self) -> Vec<LoadWarning> {
        std::mem::take(&mut self.warnings)
    }

    /// Seed the picker with the workspaces that already exist, then promote the
    /// active one. Running this on every launch makes the first open of the
    /// feature useful even when `recents.json` did not exist yet.
    pub(crate) fn seed(&mut self, workspaces: &WorkspaceSet) {
        if self.recent.is_empty() {
            for workspace in workspaces.workspaces().iter().rev() {
                if let Some(root) = workspace.local_root() {
                    self.recent.record_local(root.to_path_buf());
                }
            }
        }
        if let Some(root) = workspaces.active_local_root() {
            self.recent.record_local(root.to_path_buf());
        }
        self.save_recent();
    }

    pub(crate) fn recent_entries(&self) -> &[RecentEntry] {
        self.recent.entries()
    }

    pub(crate) fn saved_sessions(&self) -> &[SavedSession] {
        self.saved.sessions()
    }

    pub(crate) fn one_keys(&self) -> &[SavedOneKey] {
        self.saved.one_keys()
    }

    pub(crate) fn find_one_key(&self, id: &str) -> Option<&SavedOneKey> {
        self.saved.one_key(id)
    }

    pub(crate) fn one_key_secret(&self, id: &str) -> Result<Option<String>, String> {
        self.saved
            .one_key_secret(id)
            .map_err(|error| error.to_string())
    }

    pub(crate) fn latest_one_key_id(&self) -> Option<&str> {
        self.saved
            .one_keys()
            .iter()
            .max_by_key(|key| key.updated_at)
            .map(|key| key.id.as_str())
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

    pub(crate) fn can_connect_saved(&self, session: &SavedSession) -> bool {
        match &session.auth {
            SavedAuth::Password { .. } => session.has_secret(),
            SavedAuth::Key { .. } => true,
            SavedAuth::OneKey { key_id } => self
                .find_one_key(key_id)
                .is_some_and(SavedOneKey::has_secret),
        }
    }

    /// Resolve the reusable authentication row into the transport's concrete
    /// password or key form. A OneKey also owns the remote user.
    pub(crate) fn auth_for_saved(
        &self,
        session: &SavedSession,
    ) -> Result<(String, SshAuth), String> {
        let secret = self
            .secret(&session.id)
            .map_err(|error| format!("{error}"))?;
        match &session.auth {
            SavedAuth::Password { .. } => {
                let password = secret
                    .filter(|secret| !secret.is_empty())
                    .ok_or_else(|| "the saved password is not available".to_string())?;
                Ok((session.user.clone(), SshAuth::Password(password.into())))
            }
            SavedAuth::Key { path, .. } => Ok((
                session.user.clone(),
                SshAuth::Key {
                    path: path.clone(),
                    passphrase: secret.filter(|secret| !secret.is_empty()).map(Into::into),
                },
            )),
            SavedAuth::OneKey { key_id } => {
                let key = self
                    .find_one_key(key_id)
                    .ok_or_else(|| "the saved OneKey is not available".to_string())?;
                let password = self
                    .one_key_secret(key_id)?
                    .filter(|secret| !secret.is_empty())
                    .ok_or_else(|| "the saved OneKey password is not available".to_string())?;
                Ok((key.user.clone(), SshAuth::Password(password.into())))
            }
        }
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

    /// Remove one recent workspace or SSH target. Used by the row's × button;
    /// without it a deleted folder or retired host stays in the list forever.
    pub(crate) fn forget_recent(&mut self, entry: &RecentEntry) -> bool {
        self.reload_recent();
        if self.recent.forget(entry) {
            self.save_recent();
            true
        } else {
            false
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
    /// encrypted by `cob-secret` before the file is written. A supplied auth
    /// record lets the session reference a reusable OneKey instead of copying
    /// its password. Returns the id of the inserted or updated profile.
    pub(crate) fn remember_with_auth(
        &mut self,
        config: &SshConfig,
        ip: Option<&str>,
        auth_override: Option<SavedAuth>,
    ) -> Result<String, String> {
        self.reload_saved();
        let auth = auth_override.unwrap_or_else(|| match &config.auth {
            SshAuth::Password(_) => SavedAuth::password(),
            SshAuth::Key { path, .. } => SavedAuth::key(path.clone()),
        });
        let uses_one_key = matches!(auth, SavedAuth::OneKey { .. });
        let id = self
            .saved
            .upsert(
                &config.host,
                config.port,
                &config.user,
                config.accept_unknown_host_key,
                ip,
                auth,
            )
            .map_err(|error| error.to_string())?;
        let secret = if uses_one_key {
            None
        } else {
            match &config.auth {
                SshAuth::Password(password) if !password.is_empty() => Some(password.as_str()),
                SshAuth::Key {
                    passphrase: Some(passphrase),
                    ..
                } if !passphrase.is_empty() => Some(passphrase.as_str()),
                _ => None,
            }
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

    pub(crate) fn save_one_key(
        &mut self,
        label: &str,
        user: &str,
        password: &str,
    ) -> Result<String, String> {
        self.reload_saved();
        let id = self
            .saved
            .save_one_key(label, user, password)
            .map_err(|error| error.to_string())?;
        self.saved
            .save(&self.saved_path)
            .map_err(|error| error.to_string())?;
        Ok(id)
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
        if let Some(root) = self.workspaces.active_local_root() {
            self.connections.record_local(root);
        }
    }

    pub(crate) fn record_local_workspace(&mut self) {
        // Remote roots are POSIX strings; they must never enter the local
        // recents list.
        if self.is_remote() {
            return;
        }
        if let Some(root) = self.workspaces.active_local_root() {
            self.connections.record_local(root);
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
                self.attach_new_workspace_to_group(&workspace.id, cx);
                self.switch_workspace(&workspace.id, window, cx);
            }
            Err(error) => {
                self.workspace_error = Some(error.to_string());
                cx.notify();
            }
        }
    }

    fn forget_recent_entry(&mut self, entry: RecentEntry, cx: &mut Context<Self>) {
        if self.connections.forget_recent(&entry) {
            cx.notify();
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
                        self.ssh.use_one_key = false;
                        self.ssh.selected_one_key = None;
                    }
                }
                self.workspace_input = None;
                self.workspace_error = None;
                self.clear_pending_workspace_group();
                self.show_ssh = true;
                self.ssh.error = None;
                cx.notify();

                let can_reconnect = saved
                    .as_ref()
                    .is_some_and(|saved| self.connections.can_connect_saved(saved));
                if can_reconnect {
                    self.connect_ssh(window, cx);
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
                self.ssh.use_one_key = false;
                self.ssh.selected_one_key = None;
                self.ssh.key_path.update(cx, |field, cx| {
                    field.set_value(display_path(path), cx);
                });
            }
            SavedAuth::Password { .. } => {
                self.ssh.use_key = false;
                self.ssh.use_one_key = false;
                self.ssh.selected_one_key = None;
            }
            SavedAuth::OneKey { key_id } => {
                self.ssh.use_key = false;
                self.ssh.use_one_key = true;
                self.ssh.selected_one_key = Some(key_id.clone());
                if let Some(key) = self.connections.find_one_key(key_id) {
                    self.ssh.user.update(cx, |field, cx| {
                        field.set_value(key.user.clone(), cx);
                    });
                }
            }
        }
        self.ssh.one_key_picker_open = false;
        self.ssh.save_as_one_key = false;
        self.ssh.trust_new = saved.accept_unknown_host_key;
        self.ssh.error = None;
    }

    pub(crate) fn apply_one_key(&mut self, id: &str, cx: &mut Context<Self>) {
        let Some(key) = self.connections.find_one_key(id) else {
            self.ssh.selected_one_key = None;
            return;
        };
        let user = key.user.clone();
        self.ssh.selected_one_key = Some(id.to_string());
        self.ssh.use_key = false;
        self.ssh.use_one_key = true;
        self.ssh.user.update(cx, |field, cx| {
            field.set_value(user, cx);
        });
        self.ssh.password.update(cx, |field, cx| {
            field.clear(cx);
        });
    }

    pub(crate) fn fill_ssh_account(
        &mut self,
        user: &str,
        host: &str,
        port: u16,
        cx: &mut Context<Self>,
    ) {
        // A host without a saved profile gets the fresh-form default even
        // when an earlier SSH form left the toggle off.
        self.ssh.trust_new = true;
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

    pub(crate) fn focus_ssh_secret(&self, window: &mut Window, cx: &mut Context<Self>) {
        // A OneKey owns its account and secret, so there is no editable secret
        // field to focus until the form switches back to password auth.
        let field = if self.ssh.use_one_key {
            self.ssh.host.clone()
        } else if self.ssh.use_key {
            self.ssh.key_path.clone()
        } else {
            self.ssh.password.clone()
        };
        let focus = field.read(cx).focus_handle().clone();
        window.focus(&focus, cx);
    }

    pub(crate) fn close_ssh(&mut self, cx: &mut Context<Self>) {
        // A host row that was waiting on this form must not keep a stale
        // "connecting" dot after the user dismisses it.
        let host = self.ssh.host.read(cx).value().trim().to_string();
        let user = self.ssh.user.read(cx).value().trim().to_string();
        if let Ok(port) = self.ssh.port.read(cx).value().trim().parse::<u16>() {
            let id = HostIdentity::new(&user, &host, port).id();
            if self.host_connection(&id) == Some(HostConnection::Connecting) {
                self.set_host_connection(&id, HostConnection::Disconnected, None);
            }
        }
        self.show_ssh = false;
        self.editing_saved_ssh = None;
        self.ssh.error = None;
        // Cancel any connection still in flight: it must not open a window
        // after the user dismissed the form.
        self.ssh.generation = self.ssh.generation.wrapping_add(1);
        self.ssh.busy = false;
        self.ssh.one_key_picker_open = false;
        self.ssh.save_as_one_key = false;
        self.ssh.one_key_label.update(cx, |field, cx| {
            field.clear(cx);
        });
        // Keep the password out of the form after the dialog is gone, and
        // start the next visit masked.
        self.ssh.password.update(cx, |field, cx| {
            field.clear(cx);
            field.set_masked(true, cx);
        });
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
    ) -> Result<Option<String>, String> {
        let Some(saved) = self.connections.find_saved(host, port, user) else {
            return Ok(None);
        };
        if saved.is_key() != use_key || saved.is_one_key() {
            return Ok(None);
        }
        self.connections.secret(&saved.id)
    }

    pub(crate) fn remember_connected_ssh(
        &mut self,
        config: &SshConfig,
        ip: Option<&str>,
        auth_override: Option<SavedAuth>,
        one_key_save: Option<OneKeySave>,
    ) {
        self.connections
            .update_ip(&config.host, config.port, &config.user, ip);
        // Saving a reusable OneKey is independent from remembering this host.
        let saved_one_key = one_key_save.and_then(|draft| {
            match self
                .connections
                .save_one_key(&draft.label, &draft.user, draft.password.as_str())
            {
                Ok(id) => Some(SavedAuth::one_key(id)),
                Err(error) => {
                    log::warn!("could not save OneKey: {error}");
                    None
                }
            }
        });
        let auth_override = saved_one_key.or(auth_override);
        // Editing an existing profile is an explicit "save": it must update
        // that entry even when automatic saving is switched off.
        let editing = self.editing_saved_ssh.take();
        if !self.settings.remember_ssh_sessions && editing.is_none() {
            return;
        }
        match self
            .connections
            .remember_with_auth(config, ip, auth_override)
        {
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
        let fallback_title = self.tr("workspace", "工作区");
        let mut rows = Vec::with_capacity(entries.len());
        for (index, entry) in entries.iter().enumerate() {
            let is_ssh = entry.is_ssh();
            let entry_for_click = entry.clone();
            let entry_for_forget = entry.clone();
            let (title, detail) = match entry {
                RecentEntry::Local { root } => (
                    root.file_name()
                        .and_then(|name| name.to_str())
                        .filter(|name| !name.is_empty())
                        .unwrap_or(fallback_title)
                        .to_string(),
                    display_path(root),
                ),
                RecentEntry::Ssh { .. } => (
                    entry.display(),
                    self.tr("SSH workspace", "SSH 工作区").to_string(),
                ),
            };
            rows.push(
                kit::row(
                    div().id(SharedString::from(format!("workspace-recent-{index}"))),
                    &self.theme,
                    kit::RowProps {
                        // A recent entry is two lines (name above, full path
                        // below). The default single-line row height clipped
                        // the second line, so the dialog looked cut off.
                        height: 40.0,
                        ..kit::RowProps::list()
                    },
                )
                .rounded(px(self.theme.metrics().radius_md))
                .gap_2()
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
                                .text_color(rgba(self.theme.text_secondary))
                                .child(title),
                        )
                        .child(
                            div()
                                .truncate()
                                .text_xs()
                                .text_color(rgba(self.theme.dim))
                                .child(detail),
                        ),
                )
                .when(is_ssh, |this| {
                    this.child(
                        div()
                            .flex_shrink_0()
                            .px_1()
                            .rounded(px(self.theme.metrics().radius_sm))
                            .bg(rgba(self.theme.accent_bg))
                            .text_xs()
                            .text_color(rgba(self.theme.accent))
                            .child("SSH"),
                    )
                })
                .child(
                    kit::row_action(
                        div()
                            .id(SharedString::from(format!("workspace-recent-x-{index}")))
                            .flex_shrink_0()
                            .rounded(px(self.theme.metrics().radius_sm)),
                        &self.theme,
                        kit::ActionTone::Inherit,
                    )
                    .text_color(rgba(self.theme.dim))
                    .on_click(cx.listener(move |this, _event, _window, cx| {
                        // The row itself opens the entry; forgetting
                        // must not also activate it.
                        cx.stop_propagation();
                        this.forget_recent_entry(entry_for_forget.clone(), cx);
                    }))
                    .child("×"),
                )
                .into_any_element(),
            );
        }

        div()
            .flex()
            .flex_col()
            .gap_1()
            .child(field_label_string(
                &self.theme,
                self.tr("RECENT", "最近打开"),
            ))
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

    /// "Save this session" toggle shown in the SSH form. Saved profiles are
    /// listed by the host picker before the form opens, so the form itself
    /// stays a pure connect form.
    pub(crate) fn ssh_remember_toggle(&self, cx: &mut Context<Self>) -> AnyElement {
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
        kit::row(
            div().id("remember-ssh"),
            &self.theme,
            kit::RowProps {
                padding_left: 0.0,
                padding_right: 0.0,
                ..kit::RowProps::list()
            },
        )
        .gap_2()
        .on_click(cx.listener(move |this, _event, _window, cx| {
            this.settings.remember_ssh_sessions = !this.settings.remember_ssh_sessions;
            this.save_settings();
            cx.notify();
        }))
        .child(kit::toggle(div(), &self.theme, remember))
        .child(
            div()
                .text_xs()
                .text_color(rgba(self.theme.muted))
                .child(remember_label),
        )
        .into_any_element()
    }

    pub(crate) fn ssh_password_hint(&self, cx: &Context<Self>) -> AnyElement {
        if self.ssh.use_one_key {
            let label = self
                .ssh
                .selected_one_key
                .as_deref()
                .and_then(|id| self.connections.find_one_key(id))
                .map(|key| format!("{} ({})", key.label, key.user));
            if let Some(label) = label {
                return div()
                    .text_xs()
                    .text_color(rgba(self.theme.info))
                    .child(match self.settings.language {
                        Language::En => format!("{label} will be used for this connection."),
                        Language::Zh => format!("将使用 OneKey「{label}」连接该主机。"),
                    })
                    .into_any_element();
            }
        }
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
            || saved.is_one_key() != self.ssh.use_one_key
            || !password_empty
            || !saved.has_secret()
        {
            return div().into_any_element();
        }
        div()
            .text_xs()
            .text_color(rgba(self.theme.info))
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
            auth: SshAuth::Password(String::new().into()),
            cols: 80,
            rows: 24,
            scrollback: 1000,
            accept_unknown_host_key: true,
            known_hosts_path: None,
            known_hosts_fallback_path: None,
            inactivity_timeout: None,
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
        first
            .remember_with_auth(&config("alpha"), None, None)
            .unwrap();
        second
            .remember_with_auth(&config("beta"), None, None)
            .unwrap();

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
