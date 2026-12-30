//! SSH account selection, form validation and connection requests.

use super::DeckApp;
use super::overlays::Overlay;
use crate::connections::SavedLoginAuth;
use crate::i18n::{tr, tr_args};
use crate::last_session::HostIdentity;
use crate::prefs;
use crate::prefs::Prefs;
use crate::remote::{SshFormAuth, SshFormData};
use crate::ui::password_toggle::PasswordToggle;
use gpui_kit::assets::IconName;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::checkbox::Checkbox;
use gpui_kit::component::dialog::DialogFooter;
use gpui_kit::component::input::{
    Input, InputGroup, InputGroupAddon, InputGroupAddonAlignment, InputGroupButton,
    InputGroupInput, InputState,
};
use gpui_kit::component::label::Label;
use gpui_kit::component::menu::{DropdownMenu as _, PopupMenu, PopupMenuItem};
use gpui_kit::component::notification::Notification;
use gpui_kit::component::searchable_list::SearchableVec;
use gpui_kit::component::select::{Select, SelectEvent, SelectState};
use gpui_kit::component::{
    ActiveTheme as _, Disableable as _, IndexPath, Sizable as _, WindowExt as _, h_flex, v_flex,
};
use gpui_kit::prelude::*;
use gpui_kit::*;
use std::path::PathBuf;
use std::rc::Rc;

/// One SSH form. The fields are gpui-kit inputs; the window owns them while
/// the overlay is open.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum SshAuthChoice {
    Password,
    Key,
    OneKey,
}

/// One entry in the SSH form's KIT select. The stored value is the stable
/// OneKey id, while the title is the label and user shown to the operator.
#[derive(Clone)]
struct SshOneKeyOption {
    id: String,
    title: SharedString,
}

impl SshOneKeyOption {
    fn from_saved(key: cob_connections::SavedOneKey) -> Self {
        let title = SharedString::from(format!("{} ({})", key.label, key.user));
        Self { id: key.id, title }
    }
}

impl gpui_kit::component::searchable_list::SearchableListItem for SshOneKeyOption {
    type Value = String;

    fn title(&self) -> SharedString {
        self.title.clone()
    }

    fn value(&self) -> &Self::Value {
        &self.id
    }
}

type SshOneKeySelect = SelectState<SearchableVec<SshOneKeyOption>>;

fn sorted_ssh_one_keys() -> Vec<SshOneKeyOption> {
    let mut one_keys = crate::connections::one_keys();
    one_keys.sort_by(|left, right| {
        right
            .updated_at
            .cmp(&left.updated_at)
            .then_with(|| left.label.to_lowercase().cmp(&right.label.to_lowercase()))
    });
    one_keys
        .into_iter()
        .map(SshOneKeyOption::from_saved)
        .collect()
}

fn one_key_select_index(
    options: &[SshOneKeyOption],
    one_key_id: Option<&str>,
) -> Option<IndexPath> {
    one_key_id.and_then(|id| {
        options
            .iter()
            .position(|option| option.id == id)
            .map(IndexPath::new)
    })
}

fn saved_login_password(auth: &SavedLoginAuth) -> Option<&str> {
    match auth {
        SavedLoginAuth::Password(password) | SavedLoginAuth::OneKey { password, .. } => {
            Some(password)
        }
        SavedLoginAuth::Key { .. } => None,
    }
}

pub(super) struct SshForm {
    saved_sessions: Vec<cob_connections::SavedSession>,
    pub(super) host: Entity<InputState>,
    pub(super) port: Entity<InputState>,
    pub(super) user: Entity<InputState>,
    pub(super) password: Entity<InputState>,
    password_toggle: Entity<PasswordToggle>,
    pub(super) auth: SshAuthChoice,
    key_path: Entity<InputState>,
    passphrase: Entity<InputState>,
    passphrase_toggle: Entity<PasswordToggle>,
    one_key_options: Vec<SshOneKeyOption>,
    one_key_select: Entity<SshOneKeySelect>,
    _one_key_sub: Subscription,
    one_key_id: Option<String>,
    save_as_one_key: bool,
    one_key_label: Entity<InputState>,
    pub(super) trust_new: bool,
    connecting: bool,
    /// Host id of the in-flight connection attempt, for scoped cancellation.
    connecting_host: Option<String>,
    error: Option<SharedString>,
}

impl SshForm {
    fn set_one_key_selection(
        &mut self,
        one_key_id: Option<String>,
        window: &mut Window,
        cx: &mut Context<DeckApp>,
    ) {
        let selected_index = one_key_select_index(&self.one_key_options, one_key_id.as_deref());
        self.one_key_id = one_key_id;
        self.one_key_select.update(cx, |state, cx| {
            state.set_selected_index(selected_index, window, cx);
        });
    }

    /// Mirror the selected OneKey's decrypted account into the ordinary
    /// username/password inputs. Switching back to password auth then keeps
    /// the saved credential visible instead of presenting an empty field.
    fn fill_one_key_credentials(
        &mut self,
        one_key_id: &str,
        window: &mut Window,
        cx: &mut Context<DeckApp>,
    ) -> Result<(), String> {
        let Some((user, password)) = crate::connections::one_key_login(one_key_id)? else {
            return Err(tr("所选 OneKey 已不存在或没有可用的密码"));
        };
        self.user
            .update(cx, |state, cx| state.set_value(user, window, cx));
        self.password
            .update(cx, |state, cx| state.set_value(password, window, cx));
        Ok(())
    }
}

#[cfg(test)]
mod ssh_one_key_select_tests {
    use super::{SavedLoginAuth, SshOneKeyOption, one_key_select_index, saved_login_password};
    use gpui_kit::component::IndexPath;
    use gpui_kit::component::searchable_list::SearchableListItem as _;

    fn option(id: &str, title: &str) -> SshOneKeyOption {
        SshOneKeyOption {
            id: id.to_string(),
            title: title.into(),
        }
    }

    #[test]
    fn saved_one_keys_use_the_id_as_value_and_show_label_and_user() {
        let option = SshOneKeyOption::from_saved(cob_connections::SavedOneKey {
            id: "k7".to_string(),
            label: "Production".to_string(),
            user: "deploy".to_string(),
            secret: None,
            updated_at: 0,
        });

        assert_eq!(option.value().as_str(), "k7");
        assert_eq!(option.title().to_string(), "Production (deploy)");
    }

    #[test]
    fn saved_one_key_selection_only_matches_an_existing_option() {
        let options = vec![
            option("k2", "Staging (release)"),
            option("k1", "Production (deploy)"),
        ];

        assert_eq!(
            one_key_select_index(&options, Some("k2")),
            Some(IndexPath::new(0))
        );
        assert_eq!(
            one_key_select_index(&options, Some("k1")),
            Some(IndexPath::new(1))
        );
        assert_eq!(one_key_select_index(&options, Some("missing")), None);
        assert_eq!(one_key_select_index(&options, None), None);
    }

    #[test]
    fn one_key_sessions_mirror_their_password_into_the_password_input() {
        let auth = SavedLoginAuth::OneKey {
            user: "deploy".into(),
            password: "hunter2".into(),
        };

        assert_eq!(saved_login_password(&auth), Some("hunter2"));
    }
}

impl DeckApp {
    pub(super) fn open_ssh_form(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let host = cx.new(|cx| InputState::new(window, cx).placeholder(tr("主机名或 IP")));
        let port = cx.new(|cx| InputState::new(window, cx).placeholder("22"));
        let user = cx.new(|cx| InputState::new(window, cx).placeholder(tr("用户名")));
        let password = cx.new(|cx| InputState::new(window, cx).placeholder(tr("密码")));
        password.update(cx, |state, cx| state.set_masked(true, window, cx));
        let password_toggle =
            cx.new(|cx| PasswordToggle::new("v1-toggle-password", password.clone(), cx));
        let key_path = cx.new(|cx| {
            InputState::new(window, cx).placeholder(tr("私钥路径（例如 ~/.ssh/id_ed25519）"))
        });
        let passphrase =
            cx.new(|cx| InputState::new(window, cx).placeholder(tr("私钥口令（可选）")));
        passphrase.update(cx, |state, cx| state.set_masked(true, window, cx));
        let passphrase_toggle =
            cx.new(|cx| PasswordToggle::new("v1-toggle-passphrase", passphrase.clone(), cx));
        let one_key_label = cx.new(|cx| {
            InputState::new(window, cx).placeholder(tr("OneKey 名称（例如 公司跳板机）"))
        });
        let one_key_options = sorted_ssh_one_keys();
        let one_key_select = cx.new(|cx| {
            SelectState::new(
                SearchableVec::new(one_key_options.clone()),
                None,
                window,
                cx,
            )
        });
        let one_key_sub = cx.subscribe_in(
            &one_key_select,
            window,
            |this, _, event: &SelectEvent<SearchableVec<SshOneKeyOption>>, window, cx| {
                let SelectEvent::Confirm(selected) = event;
                let Some(form) = &mut this.ssh_form else {
                    return;
                };
                let Some(id) = selected else {
                    form.one_key_id = None;
                    cx.notify();
                    return;
                };
                form.one_key_id = Some(id.clone());
                form.error = form
                    .fill_one_key_credentials(id, window, cx)
                    .err()
                    .map(Into::into);
                cx.notify();
            },
        );
        self.ssh_form = Some(SshForm {
            saved_sessions: crate::connections::saved_sessions(),
            host: host.clone(),
            port,
            user,
            password,
            password_toggle,
            auth: SshAuthChoice::Password,
            key_path,
            passphrase,
            passphrase_toggle,
            one_key_options,
            one_key_select,
            _one_key_sub: one_key_sub,
            one_key_id: None,
            save_as_one_key: false,
            one_key_label,
            trust_new: false,
            connecting: false,
            connecting_host: None,
            error: None,
        });
        self.settings.open = false;
        self.drop_palette();
        self.show_overlay(Overlay::SshForm, window, cx);
        window.defer(cx, move |window, cx| {
            host.update(cx, |state, cx| state.focus(window, cx));
        });
        cx.notify();
    }

    /// Ask before dropping a saved SSH profile from the history dropdown.
    fn request_forget_saved_ssh(
        &mut self,
        id: &str,
        label: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let weak = cx.entity().downgrade();
        let id = id.to_string();
        let message = tr_args("确定删除「{label}」？", &[("label", label.to_string())]);
        window.open_dialog(cx, move |dialog, _window, _cx| {
            let confirm_weak = weak.clone();
            let confirm_id = id.clone();
            dialog
                .title(tr("删除历史主机"))
                .w(px(420.0))
                .child(Label::new(message.clone()).text_sm())
                .footer(
                    DialogFooter::new()
                        .child(
                            Button::new("v1-ssh-history-delete-cancel")
                                .label(tr("取消"))
                                .on_click(|_, window, cx| {
                                    window.close_dialog(cx);
                                }),
                        )
                        .child(
                            Button::new("v1-ssh-history-delete-confirm")
                                .danger()
                                .label(tr("删除"))
                                .on_click(move |_, window, cx| {
                                    window.close_dialog(cx);
                                    let weak = confirm_weak.clone();
                                    let id = confirm_id.clone();
                                    window.defer(cx, move |window, cx| {
                                        let _ = weak.update(cx, |this, cx| {
                                            this.forget_saved_ssh(&id, window, cx);
                                        });
                                    });
                                }),
                        ),
                )
        });
    }

    /// Drop one saved SSH profile from the history dropdown.
    fn forget_saved_ssh(&mut self, id: &str, window: &mut Window, cx: &mut Context<Self>) {
        match crate::connections::forget_saved_session(id) {
            Ok(_) => {
                if let Some(form) = &mut self.ssh_form {
                    form.saved_sessions.retain(|session| session.id != id);
                }
                self.refresh_picker_hosts();
            }
            Err(error) => {
                if let Some(form) = &mut self.ssh_form {
                    form.error =
                        Some(tr_args("无法删除已保存会话：{error}", &[("error", error)]).into());
                } else {
                    window.push_notification(
                        Notification::error(tr_args(
                            "无法删除已保存会话：{error}",
                            &[("error", error)],
                        )),
                        cx,
                    );
                }
            }
        }
        cx.notify();
    }

    /// Fill the SSH form from a saved profile. Credentials stay encrypted
    /// until this selection resolves them; connecting remains an explicit
    /// second action so the user can change a rotated password first.
    fn fill_saved_ssh(
        &mut self,
        session: cob_connections::SavedSession,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(form) = &mut self.ssh_form else {
            return;
        };
        // A row click scheduled before the profile was removed must not fill
        // it.
        if !form
            .saved_sessions
            .iter()
            .any(|saved| saved.id == session.id)
        {
            return;
        }
        form.host
            .update(cx, |state, cx| state.set_value(&session.host, window, cx));
        form.port.update(cx, |state, cx| {
            state.set_value(session.port.to_string(), window, cx)
        });
        form.user
            .update(cx, |state, cx| state.set_value(&session.user, window, cx));
        form.password
            .update(cx, |state, cx| state.set_value("", window, cx));
        form.passphrase
            .update(cx, |state, cx| state.set_value("", window, cx));
        form.trust_new = session.accept_unknown_host_key;
        form.set_one_key_selection(None, window, cx);
        form.error = None;
        match &session.auth {
            cob_connections::SavedAuth::Password { .. } => {
                form.auth = SshAuthChoice::Password;
            }
            cob_connections::SavedAuth::Key { path, .. } => {
                form.auth = SshAuthChoice::Key;
                let path = path.to_string_lossy().into_owned();
                form.key_path
                    .update(cx, |state, cx| state.set_value(path, window, cx));
            }
            cob_connections::SavedAuth::OneKey { key_id } => {
                form.auth = SshAuthChoice::OneKey;
                form.set_one_key_selection(Some(key_id.clone()), window, cx);
            }
        }

        let login = match crate::connections::saved_login(
            &session.user,
            &session.host,
            session.port,
        ) {
            Ok(Some(login)) => login,
            Ok(None) => {
                if let Some(form) = &mut self.ssh_form {
                    form.error = Some(
                            tr("该已保存会话没有可用的凭据；主机和用户已填入，请重新输入密码或选择认证方式。")
                                .into(),
                        );
                    match form.auth {
                        SshAuthChoice::Password => {
                            form.password
                                .update(cx, |state, cx| state.focus(window, cx));
                        }
                        SshAuthChoice::Key => {
                            form.passphrase
                                .update(cx, |state, cx| state.focus(window, cx));
                        }
                        SshAuthChoice::OneKey => {}
                    }
                }
                cx.notify();
                return;
            }
            Err(error) => {
                if let Some(form) = &mut self.ssh_form {
                    form.error = Some(
                        tr_args(
                            "无法读取已保存会话：{error}",
                            &[("error", error.to_string())],
                        )
                        .into(),
                    );
                }
                cx.notify();
                return;
            }
        };

        form.user
            .update(cx, |state, cx| state.set_value(&login.user, window, cx));
        form.trust_new = login.accept_unknown_host_key;
        form.error = None;
        if let Some(password) = saved_login_password(&login.auth) {
            // Keep the masked field ready when an auth tab is switched back to password.
            form.password
                .update(cx, |state, cx| state.set_value(password, window, cx));
        }
        match login.auth {
            SavedLoginAuth::Password(_) => {
                form.auth = SshAuthChoice::Password;
                form.set_one_key_selection(None, window, cx);
            }
            SavedLoginAuth::Key { path, passphrase } => {
                form.auth = SshAuthChoice::Key;
                form.set_one_key_selection(None, window, cx);
                let path = path.to_string_lossy().into_owned();
                form.key_path
                    .update(cx, |state, cx| state.set_value(path, window, cx));
                form.passphrase.update(cx, |state, cx| {
                    state.set_value(passphrase.unwrap_or_default(), window, cx)
                });
            }
            SavedLoginAuth::OneKey { .. } => {
                form.auth = SshAuthChoice::OneKey;
                let cob_connections::SavedAuth::OneKey { key_id } = &session.auth else {
                    form.error = Some(tr("该已保存会话的 OneKey 已不可用。").into());
                    cx.notify();
                    return;
                };
                form.set_one_key_selection(Some(key_id.clone()), window, cx);
            }
        }
        match form.auth {
            SshAuthChoice::Password => {
                form.password
                    .update(cx, |state, cx| state.focus(window, cx));
            }
            SshAuthChoice::Key => {
                form.passphrase
                    .update(cx, |state, cx| state.focus(window, cx));
            }
            SshAuthChoice::OneKey => {}
        }
        cx.notify();
    }

    /// Drop the SSH form and invalidate any connection still opening for it.
    pub(super) fn dismiss_ssh(&mut self, cx: &mut Context<Self>) {
        if let Some(form) = self.ssh_form.take() {
            self.ssh_generation = self.ssh_generation.wrapping_add(1);
            self.pending_deferred_activation = None;
            if let Some(host_id) = form.connecting_host {
                self.abort_remote_reconnect_waiters(
                    &host_id,
                    Some(tr("SSH 连接已断开").to_string()),
                    cx,
                );
            }
        }
    }

    /// Open the SSH form with an account already filled in. Used by the
    /// restore fallback and the SSH picker's edit action.
    pub(super) fn fill_ssh_account(
        &mut self,
        user: &str,
        host: &str,
        port: u16,
        error: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.open_ssh_form(window, cx);
        if let Some(form) = &mut self.ssh_form {
            form.host
                .update(cx, |state, cx| state.set_value(host, window, cx));
            form.port.update(cx, |state, cx| {
                state.set_value(port.to_string(), window, cx)
            });
            form.user
                .update(cx, |state, cx| state.set_value(user, window, cx));
            form.error = error.map(Into::into);
            form.password
                .update(cx, |state, cx| state.focus(window, cx));
        }
        cx.notify();
    }

    pub(super) fn connect_ssh(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(form) = &mut self.ssh_form else {
            return;
        };
        if form.connecting {
            return;
        }
        let host = form.host.read(cx).value().to_string();
        let port = form.port.read(cx).value().to_string();
        let mut user = form.user.read(cx).value().to_string();
        let password = form.password.read(cx).value().to_string();
        let key_path = form.key_path.read(cx).value().to_string();
        let passphrase = form.passphrase.read(cx).value().to_string();
        let selected_one_key = form.one_key_id.clone();
        let save_as_one_key = form.save_as_one_key;
        let one_key_label = form.one_key_label.read(cx).value().to_string();
        let trust_new = form.trust_new;
        let auth = match form.auth {
            SshAuthChoice::Password => SshFormAuth::Password {
                password: password.clone(),
            },
            SshAuthChoice::Key => SshFormAuth::Key {
                path: PathBuf::from(key_path.trim()),
                passphrase: passphrase.clone(),
            },
            SshAuthChoice::OneKey => {
                let Some(id) = selected_one_key.as_deref() else {
                    form.error = Some(tr("请选择一个 OneKey").into());
                    cx.notify();
                    return;
                };
                let login = match crate::connections::one_key_login(id) {
                    Ok(Some(login)) => login,
                    Ok(None) => {
                        form.error = Some(tr("所选 OneKey 已不存在或没有可用的密码").into());
                        cx.notify();
                        return;
                    }
                    Err(error) => {
                        form.error = Some(
                            tr_args("无法读取 OneKey：{error}", &[("error", error.to_string())])
                                .into(),
                        );
                        cx.notify();
                        return;
                    }
                };
                user = login.0;
                SshFormAuth::OneKey { password: login.1 }
            }
        };
        let data = SshFormData {
            host,
            port,
            user: user.clone(),
            auth,
            trust_new,
        };
        if data.trimmed_host().is_empty() || data.trimmed_user().is_empty() {
            form.error = Some(tr("请填写主机和用户名").into());
            cx.notify();
            return;
        }
        let needs_password = matches!(
            &data.auth,
            SshFormAuth::Password { password } | SshFormAuth::OneKey { password }
                if password.is_empty()
        );
        if needs_password {
            form.error = Some(tr("请输入密码").into());
            cx.notify();
            return;
        }
        if save_as_one_key && one_key_label.trim().is_empty() {
            form.error = Some(tr("请填写 OneKey 名称").into());
            cx.notify();
            return;
        }
        if matches!(&data.auth, SshFormAuth::Key { path, .. } if path.as_os_str().is_empty()) {
            form.error = Some(tr("请填写私钥路径").into());
            cx.notify();
            return;
        }
        let one_key_save = (save_as_one_key && matches!(form.auth, SshAuthChoice::Password))
            .then_some((one_key_label, user, password));
        let one_key_override = (form.auth == SshAuthChoice::OneKey)
            .then_some(selected_one_key)
            .flatten();
        let mut config = crate::remote::config_from_form(&data, prefs::known_hosts_fallback());
        // An OpenSSH `Host` alias resolves to the real host name before the
        // connection and the known_hosts check.
        config.resolve_alias();
        let attempt_host =
            HostIdentity::new(config.user.clone(), config.host.clone(), config.port).id();
        form.connecting = true;
        form.connecting_host = Some(attempt_host.clone());
        form.error = None;
        self.ssh_generation = self.ssh_generation.wrapping_add(1);
        let generation = self.ssh_generation;
        let (tx, rx) = async_channel::bounded(1);
        #[cfg(test)]
        let fixture_home = self.transport_fixture_home.clone();
        crate::runtime::runtime().spawn(async move {
            let _ = tx
                .send(
                    crate::remote::connect(
                        config,
                        #[cfg(test)]
                        fixture_home,
                    )
                    .await,
                )
                .await;
        });
        cx.spawn_in(window, async move |this, cx| {
            let Ok(result) = rx.recv().await else {
                return;
            };
            match result {
                Ok(start) => {
                    let _ = this.update_in(cx, |this, window, cx| {
                        if this.ssh_generation != generation {
                            return;
                        }
                        if let Some(form) = &mut this.ssh_form {
                            form.connecting = false;
                            form.connecting_host = None;
                        }
                        // Remember the login for the next launch's remote
                        // restore (a platform without DPAPI skips it).
                        if cx.global::<Prefs>().remember_ssh_sessions {
                            let auth_override = if let Some((label, user, password)) =
                                one_key_save.clone()
                            {
                                match crate::connections::save_one_key(&label, &user, &password) {
                                    Ok(id) => Some(cob_connections::SavedAuth::one_key(id)),
                                    Err(error) => {
                                        window.push_notification(
                                            Notification::error(tr_args(
                                                "OneKey 保存失败：{error}",
                                                &[("error", error.to_string())],
                                            )),
                                            cx,
                                        );
                                        None
                                    }
                                }
                            } else {
                                one_key_override
                                    .clone()
                                    .map(cob_connections::SavedAuth::one_key)
                            };
                            crate::connections::remember(
                                &start.config,
                                start.session.remote_ip.as_deref(),
                                auth_override,
                            );
                        }
                        if this.workspace_picker.is_some() {
                            this.picker_authenticated(start.into(), window, cx);
                            return;
                        }
                        let identity = HostIdentity::new(
                            start.config.user.clone(),
                            start.config.host.clone(),
                            start.config.port,
                        );
                        let host_id = identity.id();
                        match this.join_host(start, window, cx) {
                            Ok(()) => this.close_overlays(window, cx),
                            Err(error) => {
                                this.abort_remote_reconnect_waiters(
                                    &host_id,
                                    Some(error.clone()),
                                    cx,
                                );
                                if let Some(form) = &mut this.ssh_form {
                                    form.error = Some(error.into());
                                }
                            }
                        }
                        cx.notify();
                    });
                }
                Err(error) => {
                    let _ = this.update_in(cx, |this, _window, cx| {
                        if this.ssh_generation != generation {
                            return;
                        }
                        this.abort_remote_reconnect_waiters(&attempt_host, Some(error.clone()), cx);
                        if let Some(form) = &mut this.ssh_form {
                            form.connecting = false;
                            form.connecting_host = None;
                            form.error = Some(error.into());
                        }
                        cx.notify();
                    });
                }
            }
        })
        .detach();
        cx.notify();
    }

    pub(super) fn ssh_history_menu(
        mut menu: PopupMenu,
        history_sessions: &[cob_connections::SavedSession],
        history_app: &WeakEntity<DeckApp>,
    ) -> PopupMenu {
        menu = menu.item(PopupMenuItem::label(tr("历史主机")));
        if history_sessions.is_empty() {
            return menu.item(PopupMenuItem::label(tr(
                "还没有历史主机；连接成功后会自动出现在这里",
            )));
        }
        for (index, session) in history_sessions.iter().cloned().enumerate() {
            let label = session.display_label();
            let delete_label = tr("删除历史主机");
            let delete_app = history_app.clone();
            let delete_id = session.id.clone();
            let delete_host = label.clone();
            let deleting = Rc::new(std::cell::Cell::new(false));
            let delete_flag = deleting.clone();
            let fill_flag = deleting;
            let fill_app = history_app.clone();
            menu = menu.item(
                PopupMenuItem::element(move |_, cx| {
                    let delete_app = delete_app.clone();
                    let delete_id = delete_id.clone();
                    let delete_host = delete_host.clone();
                    let delete_label = delete_label.clone();
                    let delete_flag = delete_flag.clone();
                    h_flex()
                        .flex_1()
                        .min_w_0()
                        .items_center()
                        .justify_between()
                        .gap_2()
                        .child(div().flex_1().min_w_0().truncate().child(label.clone()))
                        .child(
                            Button::new(("v1-ssh-history-delete", index))
                                .ghost()
                                .xsmall()
                                .icon(IconName::Trash)
                                .text_color(cx.theme().muted_foreground)
                                .tooltip(delete_label.clone())
                                .accessibility_label(delete_label)
                                .on_click(move |_, window, cx| {
                                    delete_flag.set(true);
                                    let app = delete_app.clone();
                                    let id = delete_id.clone();
                                    let host = delete_host.clone();
                                    window.defer(cx, move |window, cx| {
                                        let _ = app.update(cx, |this, cx| {
                                            this.request_forget_saved_ssh(&id, &host, window, cx);
                                        });
                                    });
                                }),
                        )
                })
                .on_click(move |_, window, cx| {
                    // The trash button sits inside this row; its
                    // click fires first and marks the row so the
                    // fill handler does not run for the same click.
                    if fill_flag.replace(false) {
                        return;
                    }
                    let app = fill_app.clone();
                    let session = session.clone();
                    window.defer(cx, move |window, cx| {
                        let _ = app.update(cx, |this, cx| {
                            if this.ssh_form.is_none() && this.workspace_picker.is_some() {
                                this.open_ssh_form(window, cx);
                            }
                            this.fill_saved_ssh(session, window, cx);
                        });
                    });
                }),
            );
        }
        menu
    }

    pub(super) fn ssh_form_card(&self, _window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let muted = cx.theme().muted_foreground;
        let danger = cx.theme().danger;
        let Some(form) = &self.ssh_form else {
            return div().into_any_element();
        };
        let connecting = form.connecting;
        let error = form.error.clone();
        let trust_new = form.trust_new;
        let auth = form.auth;
        let save_as_one_key = form.save_as_one_key;
        let history_sessions = form.saved_sessions.clone();
        let history_app = cx.entity().downgrade();
        let host_history = InputGroupButton::new("v1-ssh-host-history")
            .accessibility_label(tr("从历史主机填入"))
            .dropdown_caret(true)
            .tooltip(tr("从历史主机填入"))
            .disabled(connecting || history_sessions.is_empty())
            .dropdown_menu_with_anchor(gpui_kit::Anchor::TopRight, move |menu, _window, _cx| {
                Self::ssh_history_menu(menu, &history_sessions, &history_app)
            });
        // Every field row focuses its own input on mouse down. gpui-kit's
        // Input also focuses itself, but the first click on a freshly created
        // row can land on the frame's auto-focus instead: the field paints, the
        // frame gets the ring, and typing or pasting does nothing until a
        // second click. Focusing the state from the row's own listener runs
        // last and makes the first click work.
        let host_input = form.host.clone();
        let port_input = form.port.clone();
        let user_input = form.user.clone();
        let password_input = form.password.clone();
        let key_path_input = form.key_path.clone();
        let passphrase_input = form.passphrase.clone();
        let one_key_label_input = form.one_key_label.clone();
        let auth_fields = match auth {
            SshAuthChoice::Password => v_flex()
                .gap_1()
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |_, _, window, cx| {
                        password_input.update(cx, |state, cx| state.focus(window, cx));
                    }),
                )
                .child(Label::new(tr("密码")).text_xs())
                .child(Input::new(&form.password).suffix(form.password_toggle.clone()))
                .into_any_element(),
            SshAuthChoice::Key => v_flex()
                .gap_3()
                .child(
                    v_flex()
                        .gap_1()
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |_, _, window, cx| {
                                key_path_input.update(cx, |state, cx| state.focus(window, cx));
                            }),
                        )
                        .child(Label::new(tr("私钥路径")).text_xs())
                        .child(Input::new(&form.key_path)),
                )
                .child(
                    v_flex()
                        .gap_1()
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |_, _, window, cx| {
                                passphrase_input.update(cx, |state, cx| state.focus(window, cx));
                            }),
                        )
                        .child(Label::new(tr("私钥口令（可选）")).text_xs())
                        .child(Input::new(&form.passphrase).suffix(form.passphrase_toggle.clone())),
                )
                .into_any_element(),
            SshAuthChoice::OneKey => v_flex()
                .gap_1()
                .child(Label::new(tr("选择 OneKey")).text_xs())
                .child(
                    div().w_full().child(
                        Select::new(&form.one_key_select)
                            .id("v1-ssh-one-key-select")
                            .accessibility_label(tr("选择 OneKey"))
                            .placeholder(if form.one_key_options.is_empty() {
                                tr("还没有 OneKey。可先用密码登录并开启“保存为 OneKey”。")
                            } else {
                                tr("请选择一个 OneKey")
                            })
                            .disabled(form.one_key_options.is_empty()),
                    ),
                )
                .into_any_element(),
        };
        let hint = match auth {
            SshAuthChoice::Password => tr("密码认证；首次连接需信任主机密钥"),
            SshAuthChoice::Key => tr("私钥认证；支持无口令或带口令的 OpenSSH 私钥"),
            SshAuthChoice::OneKey => tr("复用已加密保存的账号与密码"),
        };

        let card = v_flex()
            .id("v1-ssh-card")
            .occlude()
            .w_full()
            .gap_3()
            .pt_4()
            .child(
                h_flex()
                    .gap_2()
                    .child(
                        v_flex()
                            .flex_1()
                            .gap_1()
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(move |_, _, window, cx| {
                                    host_input.update(cx, |state, cx| state.focus(window, cx));
                                }),
                            )
                            .child(Label::new(tr("主机")).text_xs())
                            .child(
                                InputGroup::new("v1-ssh-host-group")
                                    .input(InputGroupInput::new(&form.host))
                                    .addon(
                                        InputGroupAddon::new("v1-ssh-host-history-addon")
                                            .align(InputGroupAddonAlignment::InlineEnd)
                                            .pr(px(0.0))
                                            .child(host_history),
                                    ),
                            ),
                    )
                    .child(
                        v_flex()
                            .w(px(90.0))
                            .gap_1()
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(move |_, _, window, cx| {
                                    port_input.update(cx, |state, cx| state.focus(window, cx));
                                }),
                            )
                            .child(Label::new(tr("端口")).text_xs())
                            .child(Input::new(&form.port)),
                    ),
            )
            .when(auth != SshAuthChoice::OneKey, |card| {
                card.child(
                    v_flex()
                        .gap_1()
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |_, _, window, cx| {
                                user_input.update(cx, |state, cx| state.focus(window, cx));
                            }),
                        )
                        .child(Label::new(tr("用户名")).text_xs())
                        .child(Input::new(&form.user)),
                )
            })
            .child(
                h_flex()
                    .gap_1()
                    .child(
                        Button::new("v1-ssh-auth-password")
                            .small()
                            .when(auth == SshAuthChoice::Password, |button| button.primary())
                            .when(auth != SshAuthChoice::Password, |button| button.ghost())
                            .label(tr("密码"))
                            .on_click(cx.listener(|this, _, window, cx| {
                                if let Some(form) = &mut this.ssh_form {
                                    form.auth = SshAuthChoice::Password;
                                    form.set_one_key_selection(None, window, cx);
                                }
                                cx.notify();
                            })),
                    )
                    .child(
                        Button::new("v1-ssh-auth-key")
                            .small()
                            .when(auth == SshAuthChoice::Key, |button| button.primary())
                            .when(auth != SshAuthChoice::Key, |button| button.ghost())
                            .label(tr("私钥"))
                            .on_click(cx.listener(|this, _, window, cx| {
                                if let Some(form) = &mut this.ssh_form {
                                    form.auth = SshAuthChoice::Key;
                                    form.set_one_key_selection(None, window, cx);
                                }
                                cx.notify();
                            })),
                    )
                    .child(
                        Button::new("v1-ssh-auth-one-key")
                            .small()
                            .when(auth == SshAuthChoice::OneKey, |button| button.primary())
                            .when(auth != SshAuthChoice::OneKey, |button| button.ghost())
                            .label("OneKey")
                            .on_click(cx.listener(move |this, _, window, cx| {
                                if let Some(form) = &mut this.ssh_form {
                                    form.auth = SshAuthChoice::OneKey;
                                    form.save_as_one_key = false;
                                    if form.one_key_id.is_none()
                                        && let Some(id) = form
                                            .one_key_options
                                            .first()
                                            .map(|option| option.id.clone())
                                    {
                                        form.set_one_key_selection(Some(id.clone()), window, cx);
                                        form.error = form
                                            .fill_one_key_credentials(&id, window, cx)
                                            .err()
                                            .map(Into::into);
                                    }
                                }
                                cx.notify();
                            })),
                    ),
            )
            .child(auth_fields)
            .when(auth == SshAuthChoice::Password, |card| {
                card.child(
                    Checkbox::new("v1-ssh-save-one-key")
                        .checked(save_as_one_key)
                        .label(tr("同时保存为 OneKey"))
                        .on_click(cx.listener(|this, checked: &bool, _, cx| {
                            if let Some(form) = &mut this.ssh_form {
                                form.save_as_one_key = *checked;
                            }
                            cx.notify();
                        })),
                )
                .when(save_as_one_key, |card| {
                    card.child(
                        v_flex()
                            .gap_1()
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(move |_, _, window, cx| {
                                    one_key_label_input
                                        .update(cx, |state, cx| state.focus(window, cx));
                                }),
                            )
                            .child(Label::new(tr("OneKey 名称")).text_xs())
                            .child(Input::new(&form.one_key_label)),
                    )
                })
            })
            .child(
                Checkbox::new("v1-ssh-trust")
                    .checked(trust_new)
                    .label(tr("信任并记住新的主机密钥"))
                    .on_click(cx.listener(|this, checked: &bool, _, cx| {
                        if let Some(form) = &mut this.ssh_form {
                            form.trust_new = *checked;
                        }
                        cx.notify();
                    })),
            )
            .children(error.map(|error| Label::new(error).text_xs().text_color(danger)))
            .child(
                h_flex()
                    .items_center()
                    .gap_2()
                    .child(
                        Label::new(if connecting {
                            tr("正在连接…")
                        } else {
                            hint
                        })
                        .text_xs()
                        .text_color(muted),
                    )
                    .child(div().flex_1())
                    .when(self.workspace_picker.is_some(), |row| {
                        row.child(
                            Button::new("v1-ssh-back")
                                .small()
                                .label(tr("返回"))
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.return_to_picker(window, cx)
                                })),
                        )
                    })
                    .child(
                        Button::new("v1-ssh-connect")
                            .primary()
                            .small()
                            .label(tr("连接"))
                            .disabled(connecting)
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.connect_ssh(window, cx);
                            })),
                    ),
            );
        card.into_any_element()
    }
}
