//! Transport and lifecycle adapter for the shared `cob-term-gpui` widget.
//!
//! Server session reconnects and pane status remain
//! application concerns. Keyboard, IME, selection, clipboard, search,
//! scrollback and history suggestions are owned by `cob-term-gpui`.

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use cob_agent::SessionStatus;
use cob_server_client::Client;
use cob_server_protocol::{SessionCreateParams, SessionLaunch};
use cob_session::{ProcessActivity, SessionHandle};
use cob_ssh::{SshConfig, SshControl};
use cob_term_gpui::{
    ResizePolicy, TerminalCommand, TerminalConfig, TerminalMiddleClickAction,
    TerminalRightClickAction, TerminalSelectionAction, TerminalShortcutResolver, TerminalStyle,
    TerminalView, TerminalViewEvent,
};
use gpui_kit::Focusable as _;
use gpui_kit::component::{
    ActiveTheme as _, Sizable as _,
    button::Button,
    label::Label,
    menu::{PopupMenu, PopupMenuItem},
    v_flex,
};
use gpui_kit::prelude::*;
use gpui_kit::{
    AnyElement, App, Context, DismissEvent, Entity, EventEmitter, FocusHandle, Pixels, Point,
    Render, SharedString, Subscription, Window, anchored, deferred, div, px,
};

use crate::command_history::CommandHistoryStore;
use crate::i18n::{tr, tr_args};
use crate::prefs::{self, Prefs};
use crate::server_session::{
    ServerSessionControl, ServerSessionEnd, ServerSessionRecord, ServerSessionScope,
    spawn_server_session,
};

/// Signal to the shell: title/status changed, the pane was activated, a turn
/// finished while hidden, or Ctrl+wheel requested a zoom step.
#[derive(Clone, Debug, PartialEq)]
pub enum PaneEvent {
    Changed,
    Activated,
    Finished {
        agent: SharedString,
    },
    Zoom(i32),
    /// A remote pane finished connecting and installed its terminal view.
    Connected,
    /// A remote pane asked to retry while its pooled control is down. The
    /// window must reconnect the host instead of reusing the dead pool.
    ReconnectRequested,
    /// A remote pane waiting for backend resolution failed and asked the
    /// window to retry the workspace backend.
    BackendRetryRequested,
    /// The pane's authoritative server session identity was created, replaced,
    /// or cleared; the window should persist layouts.
    ServerSessionChanged,
}

/// The snapshot the shell uses for status dots.
#[derive(Clone, Debug)]
pub struct PaneStatus {
    pub status: SessionStatus,
    pub agent_id: Option<SharedString>,
    pub agent: Option<SharedString>,
    pub finished_unread: bool,
    pub visible: bool,
}

impl EventEmitter<PaneEvent> for TerminalPane {}

#[derive(Clone)]
enum Transport {
    Local {
        token: String,
        client: Option<Arc<Client>>,
        cwd: PathBuf,
    },
    /// Remote pane created while the workspace backend was still resolving.
    PendingRemote {
        config: SshConfig,
        start_dir: Option<String>,
        control: SshControl,
        home: String,
    },
    /// Authoritative server session driven through a shared protocol client.
    Server {
        config: SshConfig,
        start_dir: Option<String>,
        control: SshControl,
        home: String,
        /// Shared client for a new session; `None` when this pane must
        /// establish a fresh handshake to resume an existing session.
        client: Option<Arc<Client>>,
    },
}

struct ServerStartResult {
    unclaimed: bool,
    handle: Arc<SessionHandle>,
    control: Arc<ServerSessionControl>,
    record: ServerSessionRecord,
    /// Client the attached session now uses; updating the transport keeps
    /// later retries off a stale connection.
    client: Arc<Client>,
}

impl Drop for ServerStartResult {
    fn drop(&mut self) {
        // A pane can disappear while session.create is in flight. Only a
        // brand-new, never published session belongs to the cancelled start.
        if self.unclaimed {
            self.control.mark_closing();
            let control = self.control.clone();
            crate::runtime::runtime().spawn(async move {
                let _ = control.close().await;
            });
        }
    }
}

struct TerminalContextMenu {
    menu: Entity<PopupMenu>,
    position: Point<Pixels>,
    _dismiss: Subscription,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct RemoteReconnect {
    armed_at: Option<std::time::Instant>,
}

impl RemoteReconnect {
    fn enter(&mut self) -> bool {
        if let Some(armed_at) = self.armed_at {
            if armed_at.elapsed() < Duration::from_millis(30) {
                return false;
            }
            self.armed_at = None;
            true
        } else {
            self.armed_at = Some(std::time::Instant::now());
            false
        }
    }

    fn reset(&mut self) {
        self.armed_at = None;
    }

    fn armed(self) -> bool {
        self.armed_at.is_some()
    }
}

pub struct TerminalPane {
    pane_id: String,
    session: Option<Arc<SessionHandle>>,
    transport: Transport,
    view: Option<Entity<TerminalView>>,
    _view_subscription: Option<Subscription>,
    focus: FocusHandle,
    base_title: SharedString,
    custom_title: Option<SharedString>,
    font_size: Pixels,
    palette: cob_term_core::Palette,
    line_timestamps: bool,
    history: Arc<CommandHistoryStore>,
    shortcut: TerminalShortcutResolver,
    visible: bool,
    exit: Option<Option<i32>>,
    connecting: bool,
    connect_error: Option<SharedString>,
    finished_unread: bool,
    remote_reconnect: RemoteReconnect,
    /// Invalidates a late connection result after a newer retry or a kill.
    remote_connect_generation: u64,
    /// Control side of the attached authoritative server session.
    server_control: Option<Arc<ServerSessionControl>>,
    /// Retained server session identity and latest resume state. Present while
    /// attached and after a disconnect so a retry resumes instead of creating.
    server_session: Option<ServerSessionRecord>,
    /// Runtime registry scope used to preserve resume state across pane
    /// rebuilds and host reconnects.
    server_scope: Option<ServerSessionScope>,
    /// At most one automatic replacement is attempted when a persisted server
    /// session identity returns `NotFound`.
    server_not_found_fallback_used: bool,
    /// A fallback SSH shell is opening or already interactive.
    plain_ssh: bool,
    /// The connecting placeholder was focused (or the user clicked retry), so
    /// the terminal view should take keyboard focus once the shell connects,
    /// unless focus has moved to another control in the meantime.
    focus_on_ready: bool,
    pending_context_menu: Option<Point<Pixels>>,
    /// Ordered input requested while the server is still creating a shell.
    pending_launch: Option<String>,
    context_menu: Option<TerminalContextMenu>,
    _task: gpui_kit::Task<()>,
}

impl TerminalPane {
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn new_local(
        cx: &mut Context<Self>,
        scope: ServerSessionScope,
        client: Option<Arc<Client>>,
        pane_id: String,
        cwd: PathBuf,
        font_size: Pixels,
        palette: cob_term_core::Palette,
        line_timestamps: bool,
    ) -> Self {
        let token = scope
            .get()
            .and_then(|record| crate::control::session_token(cx, &pane_id, &record.session_id))
            .unwrap_or_else(|| uuid::Uuid::new_v4().to_string());
        let transport = Transport::Local {
            cwd,
            client: client.clone(),
            token,
        };
        let history = CommandHistoryStore::load(prefs::local_history_path());
        let mut pane = Self::pending(
            cx,
            pane_id,
            transport,
            history,
            Some(scope),
            font_size,
            palette,
            line_timestamps,
        );
        if client.is_some() {
            pane.begin_server_start(client, cx);
        }
        pane
    }

    /// Wait for the workspace backend for both new and restored terminals.
    /// Only a failed deployment starts a fallback shell.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn new_remote_pending(
        cx: &mut Context<Self>,
        pane_id: String,
        config: SshConfig,
        control: SshControl,
        start_dir: Option<String>,
        home: String,
        scope: Option<ServerSessionScope>,
        font_size: Pixels,
        palette: cob_term_core::Palette,
        line_timestamps: bool,
    ) -> Self {
        let history = CommandHistoryStore::load(prefs::remote_history_path(
            &config.user,
            &config.host,
            config.port,
        ));
        let transport = Transport::PendingRemote {
            config,
            start_dir,
            control,
            home,
        };
        Self::pending(
            cx,
            pane_id,
            transport,
            history,
            scope,
            font_size,
            palette,
            line_timestamps,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn pending(
        cx: &mut Context<Self>,
        pane_id: String,
        transport: Transport,
        history: Arc<CommandHistoryStore>,
        scope: Option<ServerSessionScope>,
        font_size: Pixels,
        palette: cob_term_core::Palette,
        line_timestamps: bool,
    ) -> Self {
        let server_session = scope.as_ref().and_then(ServerSessionScope::get);
        let base_title = match transport {
            Transport::Local { .. } => SharedString::from(tr("终端")),
            _ => SharedString::from("ssh"),
        };
        Self {
            pane_id,
            session: None,
            transport,
            view: None,
            _view_subscription: None,
            focus: cx.focus_handle(),
            base_title,
            custom_title: None,
            font_size,
            palette,
            line_timestamps,
            history,
            shortcut: shortcut_resolver(cx),
            visible: false,
            exit: None,
            connecting: true,
            connect_error: None,
            finished_unread: false,
            remote_reconnect: RemoteReconnect::default(),
            remote_connect_generation: 1,
            server_control: None,
            server_session,
            server_scope: scope,
            server_not_found_fallback_used: false,
            plain_ssh: false,
            focus_on_ready: false,
            pending_context_menu: None,
            pending_launch: None,
            context_menu: None,
            _task: cx.spawn(async move |_, _| {}),
        }
    }

    /// A remote pane backed by a server-authoritative projection session.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn new_server(
        cx: &mut Context<Self>,
        pane_id: String,
        config: SshConfig,
        control: SshControl,
        start_dir: Option<String>,
        home: String,
        client: Arc<Client>,
        scope: Option<ServerSessionScope>,
        font_size: Pixels,
        palette: cob_term_core::Palette,
        line_timestamps: bool,
    ) -> Self {
        let history = CommandHistoryStore::load(prefs::remote_history_path(
            &config.user,
            &config.host,
            config.port,
        ));
        let shared_client = Arc::clone(&client);
        let transport = Transport::Server {
            config,
            start_dir,
            control,
            home,
            client: Some(client),
        };
        let mut pane = Self::pending(
            cx,
            pane_id,
            transport,
            history,
            scope,
            font_size,
            palette,
            line_timestamps,
        );
        pane.begin_server_start(Some(shared_client), cx);
        pane
    }

    fn install_view(&mut self, cx: &mut Context<Self>) {
        let Some(session) = self.session.clone() else {
            return;
        };
        if let Some(command)=self.pending_launch.take() {
            self.write_text(&command);
        }
        session.set_visible(self.visible);
        let config = TerminalConfig {
            history: self.history.clone(),
            search_placeholder: tr("搜索终端内容").into(),
            restart_on_enter: self.is_remote(),
            shortcut: Some(self.shortcut.clone()),
        };
        let view = cx.new(|cx| TerminalView::new(session, config, cx));
        let style = self.style(cx);
        let server_projection = self.is_server();
        view.update(cx, |view, cx| {
            if server_projection {
                // Projection sessions keep the authoritative geometry stable;
                // pane bounds only change the display viewport.
                view.set_resize_policy(ResizePolicy::Manual, cx);
            }
            view.apply_style(style, cx);
        });
        let source = view.clone();
        let subscription =
            cx.subscribe(&view, move |this, _view, event: &TerminalViewEvent, cx| {
                // A restart replaces the view before the old session actor has
                // necessarily delivered its final Exited event. Only the view
                // currently installed on this pane may change pane state.
                if this.view.as_ref() != Some(&source) {
                    return;
                }
                this.on_view_event(event, cx);
            });
        self.view = Some(view);
        self._view_subscription = Some(subscription);
    }

    fn style(&self, cx: &App) -> TerminalStyle {
        let prefs = cx.global::<Prefs>();
        let font_family = prefs::terminal_font_family(prefs, cx.theme().mono_font_family.clone());
        TerminalStyle::from_gpui_kit(
            cx.theme(),
            self.palette,
            crate::palette::selection_fill(cx),
            selection_action(prefs.terminal_selection),
            right_click_action(prefs.terminal_right_click),
            middle_click_action(prefs.terminal_middle_click),
        )
        .with_font_family(font_family)
        .with_font_size(f32::from(self.font_size))
        .with_padding(8.0)
        .with_line_timestamps(self.line_timestamps)
    }

    fn on_view_event(&mut self, event: &TerminalViewEvent, cx: &mut Context<Self>) {
        match event {
            TerminalViewEvent::MetaChanged => {
                self.sync_finished(cx);
                cx.emit(PaneEvent::Changed);
            }
            TerminalViewEvent::Activated => cx.emit(PaneEvent::Activated),
            TerminalViewEvent::Zoom(step) => cx.emit(PaneEvent::Zoom(*step)),
            TerminalViewEvent::ShowContextMenu { x, y, .. } => {
                self.pending_context_menu = Some(gpui_kit::point(px(*x), px(*y)));
            }
            TerminalViewEvent::Exited(code) => {
                let label = match &self.transport {
                    Transport::PendingRemote { config, .. } | Transport::Server { config, .. } => {
                        config.label()
                    }
                    Transport::Local { .. } => self.title().to_string(),
                };
                log::warn!("terminal pane {label}: terminal view exited ({code:?})");
                self.exit = Some(*code);
                self.remote_reconnect.reset();
                cx.emit(PaneEvent::Changed);
            }
            TerminalViewEvent::Error => {
                let label = match &self.transport {
                    Transport::PendingRemote { config, .. } | Transport::Server { config, .. } => {
                        config.label()
                    }
                    Transport::Local { .. } => self.title().to_string(),
                };
                log::warn!("terminal pane {label}: terminal view reported an error");
                cx.emit(PaneEvent::Changed);
            }
            TerminalViewEvent::RestartRequested => self.handle_remote_reconnect_enter(cx),
        }
        cx.notify();
    }

    fn sync_finished(&mut self, cx: &mut Context<Self>) {
        let Some(session) = &self.session else {
            return;
        };
        let meta = session.meta();
        if meta.finished_unread
            && !self.finished_unread
            && let Some(agent) = &meta.agent
        {
            cx.emit(PaneEvent::Finished {
                agent: SharedString::from(agent.name.clone()),
            });
        }
        let mut acknowledged = false;
        if meta.finished_unread && self.visible {
            // A visible pane is already being read. Acknowledge the turn at
            // once so the latch cannot survive until the pane is hidden and
            // then reappear as a green "unread" dot in the sidebar.
            session.mark_seen();
            acknowledged = true;
        }
        // The acknowledgement is asynchronous; treat the latch as consumed so
        // the local edge tracker does not stay stuck at `true` while waiting
        // for the actor's follow-up metadata event.
        self.finished_unread = meta.finished_unread && !acknowledged;
    }

    fn remote_label(&self) -> String {
        match &self.transport {
            Transport::PendingRemote { config, .. } | Transport::Server { config, .. } => {
                config.label()
            }
            Transport::Local { .. } => self.title().to_string(),
        }
    }

    fn is_server(&self) -> bool {
        matches!(
            self.transport,
            Transport::Server { .. } | Transport::Local { .. }
        )
    }

    /// Whether this pane is backed by an authoritative server session.
    pub(crate) fn is_server_session(&self) -> bool {
        self.is_server()
    }

    pub(crate) fn is_plain_ssh(&self) -> bool {
        self.plain_ssh
    }

    pub(crate) fn transport_label(&self) -> String {
        if self.connecting {
            return tr("连接中");
        }
        if self.session.is_none() || self.exit.is_some() {
            return tr("未连接");
        }
        match self.transport {
            Transport::Local { .. } => tr("本地终端"),
            Transport::PendingRemote { .. } => "SSH (PTY)".into(),
            Transport::Server { .. } => "Server (PTY)".into(),
        }
    }

    fn lookup_server_record(&self) -> Option<ServerSessionRecord> {
        self.server_scope.as_ref().and_then(ServerSessionScope::get)
    }

    /// Persisted identity of the server session owned by this pane, if any.
    ///
    /// Only the identity crosses into `layouts.json`; mirror frames and resume
    /// state stay runtime-only.
    pub(crate) fn server_session_identity(&self) -> Option<(&str, &str)> {
        self.server_session
            .as_ref()
            .map(|record| (record.session_id.as_str(), record.label.as_str()))
    }

    /// Copy the latest authoritative resume state into the pane record and
    /// the runtime registry before the control handle is dropped.
    pub(crate) fn capture_server_session_state(&mut self) {
        let Some(mut record) = self.server_session.clone() else {
            return;
        };
        if let Some(resume) = self
            .server_control
            .as_ref()
            .and_then(|control| control.resume_state())
        {
            record.resume = Some(resume);
        }
        if let Some(scope) = &self.server_scope {
            scope.put(record.clone());
        }
        self.server_session = Some(record);
    }

    fn clear_server_session_record(&mut self, cx: &mut Context<Self>) {
        if let Transport::Local { token, .. } = &mut self.transport
            && let Some(record) = &self.server_session
        {
            crate::control::set_session_token(cx, &self.pane_id, &record.session_id, None);
            *token = uuid::Uuid::new_v4().to_string();
        }
        let had_record = self.server_session.is_some()
            || self
                .server_scope
                .as_ref()
                .is_some_and(|scope| scope.get().is_some());
        if let Some(scope) = &self.server_scope {
            scope.remove();
        }
        self.server_session = None;
        if had_record {
            cx.emit(PaneEvent::ServerSessionChanged);
        }
    }

    /// Resolve a pending pane's backend to the shared server client and start
    /// (or resume) its authoritative session.
    pub(crate) fn attach_server_backend(&mut self, client: Arc<Client>, cx: &mut Context<Self>) {
        // Never replace an interactive shell (including one still opening)
        // when background deployment finishes: it may already contain input.
        if self.plain_ssh {
            return;
        }
        match &mut self.transport {
            Transport::Local { client: slot, .. } if client.is_local() => {
                if slot.as_ref().is_some_and(|c| !c.is_closed()) {
                    return;
                }
                *slot = Some(client.clone());
            }
            Transport::PendingRemote {
                config,
                start_dir,
                control,
                home,
            } if !client.is_local() => {
                self.transport = Transport::Server {
                    config: config.clone(),
                    start_dir: start_dir.clone(),
                    control: control.clone(),
                    home: home.clone(),
                    client: Some(client.clone()),
                };
            }
            _ => return,
        }
        if self.server_session.is_none() {
            self.server_session = self.lookup_server_record();
        }
        self.server_not_found_fallback_used = false;
        self.remote_connect_generation = self.remote_connect_generation.wrapping_add(1);
        self.connecting = true;
        self.connect_error = None;
        self.begin_server_start(Some(client), cx);
        cx.notify();
    }

    fn waiting_for_backend(&self) -> bool {
        !self.plain_ssh
            && matches!(
                self.transport,
                Transport::PendingRemote { .. } | Transport::Local { client: None, .. }
            )
            && self.session.is_none()
    }

    /// A live Server rejected the workspace. Retrying must go to that Server.
    pub(crate) fn workspace_failed(&mut self, error: SharedString, cx: &mut Context<Self>) {
        if !self.waiting_for_backend() {
            return;
        }
        self.connecting = false;
        self.connect_error = Some(error);
        cx.notify();
        cx.emit(PaneEvent::Changed);
    }

    /// Keep the saved identity available when deployment itself failed.
    pub(crate) fn deployment_failed(&mut self, error: &str, cx: &mut Context<Self>) {
        if !self.waiting_for_backend() {
            return;
        }
        self.remote_connect_generation = self.remote_connect_generation.wrapping_add(1);
        log::warn!(
            "SSH pane {}: Server unavailable, opening a plain shell: {error}",
            self.pane_id
        );
        self.plain_ssh = true;
        self.connecting = true;
        self.connect_error = None;
        self.begin_plain_ssh(cx);
        cx.notify();
        cx.emit(PaneEvent::Changed);
    }

    fn begin_plain_ssh(&mut self, cx: &mut Context<Self>) {
        let Transport::PendingRemote {
            config,
            control,
            start_dir,
            ..
        } = self.transport.clone()
        else {
            return;
        };
        let generation = self.remote_connect_generation;
        let (tx, rx) = async_channel::bounded(1);
        crate::runtime::runtime().spawn(async move {
            let result = cob_server_bootstrap::SshServerTransport::new(&control)
                .fallback_terminal(&config, start_dir.as_deref())
                .await
                .map(|shell| Arc::new(shell.terminal))
                .map_err(|error| format!("{error:#}"));
            let _ = tx.send(result).await;
        });
        self._task = cx.spawn(async move |this, cx| {
            let Ok(result) = rx.recv().await else { return };
            let _ = this.update(cx, |this, cx| {
                if generation != this.remote_connect_generation {
                    if let Ok(session) = result {
                        session.kill();
                    }
                    return;
                }
                this.connecting = false;
                match result {
                    Ok(session) => {
                        this.session = Some(session);
                        this.connect_error = None;
                        this.install_view(cx);
                        cx.emit(PaneEvent::Connected);
                    }
                    Err(error) => this.connect_error = Some(error.into()),
                }
                cx.notify();
                cx.emit(PaneEvent::Changed);
            });
        });
    }

    fn begin_server_start(&mut self, client: Option<Arc<Client>>, cx: &mut Context<Self>) {
        let (cwd, label, local, fallback) = match &self.transport {
            Transport::Local { cwd, token, .. } => (
                Some(cwd.display().to_string()),
                None,
                Some(crate::control::launch(cx, &self.pane_id, token)),
                None,
            ),
            Transport::Server {
                config,
                start_dir,
                control,
                home,
                ..
            } => (
                start_dir.clone().filter(|dir| dir.starts_with('/')),
                Some(config.label()),
                None,
                Some((control.clone(), home.clone())),
            ),
            Transport::PendingRemote { .. } => return,
        };
        let generation = self.remote_connect_generation;
        let record = self.server_session.clone();
        let (tx, rx) = async_channel::bounded(1);
        crate::runtime::runtime().spawn(async move {
            let outcome: Result<ServerStartResult, String> = async {
                let client = match (client, fallback) {
                    (Some(client), _) => client,
                    (None, Some((control, home))) => crate::remote_server::connect_server_client(&control, &home)
                        .await
                        .map_err(|error| format!("{error:#}"))?,
                    (None, None) => return Err("local server disconnected".into()),
                };
                let unclaimed = record.is_none();
                let record = if let Some(record) = record {
                    record
                } else {
                    let params = SessionCreateParams {
                        cwd,
                        label: label.clone(),
                        cols: crate::remote::DEFAULT_COLS,
                        rows: crate::remote::DEFAULT_ROWS,
                        scrollback: Some(crate::remote::SCROLLBACK),
                    };
                    let created = if let Some(control) = local {
                        client
                            .session_create_local(&SessionLaunch { params, control })
                            .await
                    } else {
                        client.session_create(&params).await
                    }
                    .map_err(|error| error.to_string())?;
                    ServerSessionRecord {
                        session_id: created.session.session_id,
                        label: label.unwrap_or(created.session.label),
                        resume: None,
                    }
                };
                let (handle, control) = spawn_server_session(
                    Arc::clone(&client),
                    record.session_id.clone(),
                    record.label.clone(),
                    record.resume.clone(),
                );
                Ok(ServerStartResult {
                    handle,
                    control: Arc::new(control),
                    record,
                    client,
                    unclaimed,
                })
            }
            .await;
            let _ = tx.send(outcome).await;
        });
        self._task = cx.spawn(async move |this, cx| {
            let Ok(outcome) = rx.recv().await else {
                return;
            };
            let _ = this.update(cx, |this, cx| {
                this.finish_server_start(outcome, generation, cx)
            });
        });
    }

    fn finish_server_start(
        &mut self,
        outcome: Result<ServerStartResult, String>,
        generation: u64,
        cx: &mut Context<Self>,
    ) {
        if self.remote_connect_generation != generation {
            if let Ok(started) = outcome {
                started.handle.kill();
            }
            return;
        }
        match outcome {
            Ok(mut started) => {
                started.unclaimed = false;
                self.connecting = false;
                self.connect_error = None;
                self.exit = None;
                self.finished_unread = false;
                self.remote_reconnect.reset();
                let identity_changed = self.server_session.as_ref().is_none_or(|current| {
                    current.session_id != started.record.session_id
                        || current.label != started.record.label
                });
                self.server_session = Some(started.record.clone());
                if let Some(scope) = &self.server_scope {
                    scope.put(started.record.clone());
                }
                self.server_control = Some(started.control.clone());
                if let Transport::Local { token, .. } = &self.transport {
                    self.base_title = started.record.label.clone().into();
                    crate::control::set_session_token(
                        cx,
                        &self.pane_id,
                        &started.record.session_id,
                        Some(token.clone()),
                    );
                }
                if let Transport::Server { client, .. } | Transport::Local { client, .. } =
                    &mut self.transport
                {
                    *client = Some(Arc::clone(&started.client));
                }
                self.session = Some(started.handle.clone());
                let label = self.remote_label();
                log::info!(
                    "terminal pane {} {label}: server session attached ({})",
                    self.pane_id,
                    started.record.session_id
                );
                self.install_view(cx);
                Self::spawn_server_end_watch(generation, started.control.clone(), cx);
                cx.notify();
                cx.emit(PaneEvent::Changed);
                if identity_changed {
                    cx.emit(PaneEvent::ServerSessionChanged);
                }
                if self.focus_on_ready && self.visible {
                    cx.emit(PaneEvent::Connected);
                } else {
                    self.focus_on_ready = false;
                }
            }
            Err(error) => {
                let label = self.remote_label();
                log::warn!(
                    "terminal pane {} {label}: server session failed: {error}",
                    self.pane_id
                );
                self.connecting = false;
                self.focus_on_ready = false;
                self.connect_error = Some(tr_args("连接失败：{error}", &[("error", error)]).into());
                cx.notify();
                cx.emit(PaneEvent::Changed);
            }
        }
    }

    fn spawn_server_end_watch(
        generation: u64,
        control: Arc<ServerSessionControl>,
        cx: &mut Context<Self>,
    ) {
        let (tx, rx) = async_channel::bounded(1);
        crate::runtime::runtime().spawn(async move {
            let end = control.wait().await;
            let _ = tx.send(end).await;
        });
        cx.spawn(async move |this, cx| {
            let Ok(end) = rx.recv().await else {
                return;
            };
            let _ = this.update(cx, |this, cx| {
                this.on_server_session_end(generation, end, cx)
            });
        })
        .detach();
    }

    fn on_server_session_end(
        &mut self,
        generation: u64,
        end: ServerSessionEnd,
        cx: &mut Context<Self>,
    ) {
        if self.remote_connect_generation != generation {
            return;
        }
        let label = self.remote_label();
        match end {
            ServerSessionEnd::Exited { code } => {
                log::info!(
                    "terminal pane {} {label}: server session exited ({code:?})",
                    self.pane_id
                );
                self.exit = Some(code);
                self.connecting = false;
                self.remote_reconnect.reset();
                self.server_control = None;
                self.clear_server_session_record(cx);
                cx.notify();
                cx.emit(PaneEvent::Changed);
            }
            ServerSessionEnd::Detached => {
                log::info!(
                    "terminal pane {} {label}: server session detached",
                    self.pane_id
                );
                self.finish_ended_server_session(cx);
            }
            ServerSessionEnd::Closed => {
                log::info!(
                    "terminal pane {} {label}: server session closed",
                    self.pane_id
                );
                self.finish_ended_server_session(cx);
            }
            ServerSessionEnd::Disconnected(message) => {
                let attach_not_found = self
                    .server_control
                    .as_ref()
                    .is_some_and(|control| control.attach_not_found());
                if attach_not_found && self.server_session.is_some() {
                    if !self.server_not_found_fallback_used {
                        log::info!(
                            "terminal pane {} {label}: server session missing; creating a replacement",
                            self.pane_id
                        );
                        self.server_not_found_fallback_used = true;
                        self.server_control = None;
                        self.clear_server_session_record(cx);
                        self.session = None;
                        self.view = None;
                        self._view_subscription = None;
                        self.context_menu = None;
                        self.pending_context_menu = None;
                        self.exit = None;
                        self.connecting = true;
                        self.focus_on_ready = false;
                        self.remote_reconnect.reset();
                        self.connect_error = None;
                        self.remote_connect_generation =
                            self.remote_connect_generation.wrapping_add(1);
                        let shared_client = match &self.transport {
                            Transport::Server { client, .. } | Transport::Local { client, .. } => {
                                client.clone().filter(|client| !client.is_closed())
                            }
                            _ => None,
                        };
                        self.begin_server_start(shared_client, cx);
                        cx.notify();
                        cx.emit(PaneEvent::Changed);
                        return;
                    }
                    self.clear_server_session_record(cx);
                }
                log::warn!(
                    "terminal pane {} {label}: server session disconnected: {message}",
                    self.pane_id
                );
                self.capture_server_session_state();
                self.server_control = None;
                self.session = None;
                self.view = None;
                self._view_subscription = None;
                self.context_menu = None;
                self.pending_context_menu = None;
                self.exit = None;
                self.connecting = false;
                self.focus_on_ready = false;
                self.remote_reconnect.reset();
                self.connect_error =
                    Some(tr_args("连接失败：{error}", &[("error", message)]).into());
                cx.notify();
                cx.emit(PaneEvent::Changed);
            }
        }
    }

    fn finish_ended_server_session(&mut self, cx: &mut Context<Self>) {
        self.server_control = None;
        self.clear_server_session_record(cx);
        self.session = None;
        self.view = None;
        self._view_subscription = None;
        self.context_menu = None;
        self.pending_context_menu = None;
        self.exit = None;
        self.connecting = false;
        self.connect_error = None;
        self.focus_on_ready = false;
        self.remote_reconnect.reset();
        cx.notify();
        cx.emit(PaneEvent::Changed);
    }

    /// Explicitly resize the authoritative server session.
    ///
    /// Pane bounds only change the display viewport of a projection session;
    /// this is the only path that changes its logical grid. Repeating the
    /// current size is a no-op and zero dimensions are ignored. It is kept as
    /// a deliberate API for explicit resize controls rather than automatic
    /// layout updates.
    pub(crate) fn resize_server_session(
        &mut self,
        cols: u16,
        rows: u16,
        cx: &mut Context<Self>,
    ) -> bool {
        if !self.is_server() {
            return false;
        }
        let Some(view) = self.view.clone() else {
            return false;
        };
        view.update(cx, |view, cx| view.resize_session(cols, rows, cx))
    }

    /// Explicitly close the authoritative server session with `session.close`.
    /// Ordinary pane/tab close and window shutdown only detach.
    pub(crate) fn close_server_session(&mut self, cx: &mut Context<Self>) {
        let Some(control) = self.server_control.take() else {
            return;
        };
        // Mark closing before the RPC starts so an immediate UI removal's
        // handle drop ends Closed instead of detaching the session.
        control.mark_closing();
        self.clear_server_session_record(cx);
        let generation = self.remote_connect_generation;
        let pane_id = self.pane_id.clone();
        let (tx, rx) = async_channel::bounded(1);
        crate::runtime::runtime().spawn(async move {
            let _ = tx.send(control.close().await).await;
        });
        self._task = cx.spawn(async move |this, cx| {
            let Ok(result) = rx.recv().await else {
                return;
            };
            if let Err(error) = result {
                let _ = this.update(cx, |this, cx| {
                    if this.remote_connect_generation != generation {
                        return;
                    }
                    log::warn!("terminal pane {pane_id}: close session failed: {error}");
                    this.connect_error =
                        Some(tr_args("连接失败：{error}", &[("error", error.to_string())]).into());
                    cx.notify();
                    cx.emit(PaneEvent::Changed);
                });
            }
        });
        cx.notify();
    }

    /// Retry resume on a freshly handshaken client without the SSH handshake
    /// step. Production reconnects call [`Self::begin_server_start`] with
    /// `None` to acquire that client through `connect_server_client`.
    #[cfg(test)]
    pub(crate) fn resume_server_session_with_client(
        &mut self,
        client: Arc<Client>,
        cx: &mut Context<Self>,
    ) -> bool {
        if !self.is_server() {
            return false;
        }
        if self.server_session.is_none() {
            self.server_session = self.lookup_server_record();
        }
        if self.server_session.is_none() {
            return false;
        }
        self.capture_server_session_state();
        self.release_session();
        self.server_control = None;
        self.view = None;
        self._view_subscription = None;
        self.context_menu = None;
        self.pending_context_menu = None;
        self.exit = None;
        self.finished_unread = false;
        self.remote_reconnect.reset();
        self.connect_error = None;
        self.connecting = true;
        self.remote_connect_generation = self.remote_connect_generation.wrapping_add(1);
        self.begin_server_start(Some(client), cx);
        true
    }

    pub fn title(&self) -> SharedString {
        let remote_shell = match (&self.transport, &self.session) {
            (Transport::Server { .. } | Transport::Local { .. }, Some(session)) => {
                session.shell_name()
            }
            _ => None,
        };
        match remote_shell {
            Some(name) => resolved_title(self.custom_title.as_ref(), &SharedString::from(name)),
            None => resolved_title(self.custom_title.as_ref(), &self.base_title),
        }
    }

    pub fn line_timestamps(&self) -> bool {
        self.line_timestamps
    }

    /// Change this terminal only. The global preference is consulted when a
    /// pane is created, never while an existing pane is styled.
    pub fn set_line_timestamps(&mut self, show: bool, cx: &mut Context<Self>) -> bool {
        if self.line_timestamps == show {
            return false;
        }
        self.line_timestamps = show;
        if let Some(view) = self.view.clone() {
            let style = self.style(cx);
            view.update(cx, |view, cx| {
                view.apply_style(style, cx);
            });
        }
        cx.notify();
        true
    }

    /// Set a user-facing pane title. The shell label remains the fallback for
    /// panes that have never been renamed.
    pub fn rename(&mut self, title: impl Into<SharedString>, cx: &mut Context<Self>) {
        let title = title.into();
        if title.is_empty() {
            return;
        }
        self.custom_title = Some(title);
        cx.notify();
        cx.emit(PaneEvent::Changed);
    }

    pub fn session_title(&self) -> Option<SharedString> {
        self.session
            .as_ref()
            .and_then(|session| session.meta().title.clone())
            .map(SharedString::from)
    }

    fn release_session(&mut self) {
        if let Some(session) = self.session.take() {
            session.kill();
        }
    }

    pub(crate) fn invalidate_local_projection(&mut self, cx: &mut Context<Self>) {
        self.kill(cx);
        self.clear_server_session_record(cx);
        if let Transport::Local { client, .. } = &mut self.transport {
            *client = None;
        }
    }

    pub fn kill(&mut self, cx: &mut Context<Self>) {
        log::info!("terminal pane {}: kill", self.pane_id);
        self.remote_connect_generation = self.remote_connect_generation.wrapping_add(1);
        // Capture the latest resume state before dropping the handle; a
        // projection handle's Kill only detaches the remote session.
        self.capture_server_session_state();
        self.release_session();
        self.server_control = None;
        self.view = None;
        self._view_subscription = None;
        // Dropping the visibility sender wakes a hidden remote watcher out of
        // `changed()` immediately instead of leaving its task alive.
        self.context_menu = None;
        self.pending_context_menu = None;
        self.connecting = false;
        self.connect_error = None;
        self.focus_on_ready = false;
        cx.notify();
    }

    pub fn status(&self) -> PaneStatus {
        let Some(session) = &self.session else {
            return PaneStatus {
                status: SessionStatus::Starting,
                agent_id: None,
                agent: None,
                finished_unread: false,
                visible: self.visible,
            };
        };
        let meta = session.meta();
        PaneStatus {
            status: meta.status,
            agent_id: meta
                .agent
                .as_ref()
                .map(|agent| SharedString::from(agent.id.clone())),
            agent: meta
                .agent
                .as_ref()
                .map(|agent| SharedString::from(agent.name.clone())),
            finished_unread: meta.finished_unread,
            visible: self.visible,
        }
    }

    /// Whether closing this pane would terminate work the user started.
    ///
    /// Both projections use the host's latest process observation. If the
    /// host cannot inspect processes, an active agent is the fallback.
    pub fn has_running_process(&self) -> bool {
        let Some(session) = &self.session else {
            return false;
        };
        let activity = session.process_activity();
        let meta = session.meta();
        process_means_running(
            activity,
            meta.status,
            meta.agent.is_some(),
            self.exit.is_some(),
        )
    }

    pub fn set_visible(&mut self, visible: bool, cx: &mut Context<Self>) {
        if self.visible == visible {
            return;
        }
        log::info!("terminal pane {}: visible={visible}", self.pane_id);
        self.visible = visible;
        if let Some(session) = &self.session {
            session.set_visible(visible);
            if visible {
                // Becoming visible is the acknowledgement point for panes
                // activated outside `sync_pane_visibility` (for example a
                // split leaf activated by the dock).
                session.mark_seen();
            }
        }
        if visible && let Some(view) = self.view.clone() {
            let pane_id = self.pane_id.clone();
            // Visibility is delivered to the actor through its command queue.
            // Pull again after it has had a chance to publish the current
            // screen, covering a wake that was consumed before this view
            // became active.
            cx.spawn(async move |_, cx| {
                cx.background_executor()
                    .timer(Duration::from_millis(50))
                    .await;
                view.update(cx, |view, cx| {
                    let before = frame_summary(view.frame.as_deref());
                    let pulled = view.pull_latest_frame(cx);
                    let after = frame_summary(view.frame.as_deref());
                    log::info!(
                        "terminal pane {pane_id}: frame refresh pulled={pulled} before={before} after={after}"
                    );
                });
            })
            .detach();
        }
    }

    pub fn mark_seen(&self) {
        if let Some(session) = &self.session {
            session.mark_seen();
        }
    }

    /// Pause PTY size synchronization while a layout drag is in flight.
    ///
    /// The grid keeps following the pointer so the UI stays responsive, but a
    /// program such as Claude Code only receives the settled size after the
    /// drag ends instead of replaying its transcript at every intermediate
    /// width.
    pub fn hold_pty(&self, held: bool) {
        if let Some(session) = &self.session {
            session.hold_pty(held);
        }
    }

    #[cfg(test)]
    pub(crate) fn test_token(&self) -> String {
        let Transport::Local { token, .. } = &self.transport else {
            panic!()
        };
        token.clone()
    }

    pub(crate) fn accepts_token(&self, supplied: &str) -> bool {
        matches!(&self.transport,Transport::Local{token,..} if token==supplied)
            && self
                .session
                .as_ref()
                .is_some_and(|s| !s.meta().status.is_terminal())
    }

    pub(crate) fn control_info(&self, is_self: bool) -> Option<cob_control_protocol::PaneInfo> {
        use cob_control_protocol::{AgentInfo, AgentState, AgentStatus, PaneInfo};
        if self.is_remote() {
            return None;
        }
        let meta = self.session.as_ref().map(|session| session.meta());
        if meta.is_none() && !self.connecting {
            return None;
        }
        let status = match meta
            .as_ref()
            .map(|m| m.status)
            .unwrap_or(SessionStatus::Starting)
        {
            SessionStatus::Starting => AgentStatus::Starting,
            SessionStatus::Unknown => AgentStatus::Unknown,
            SessionStatus::Working => AgentStatus::Working,
            SessionStatus::Thinking => AgentStatus::Thinking,
            SessionStatus::Waiting => AgentStatus::Waiting,
            SessionStatus::Blocked => AgentStatus::Blocked,
            SessionStatus::Idle => AgentStatus::Idle,
            SessionStatus::Exited => AgentStatus::Exited,
            SessionStatus::Error => AgentStatus::Error,
        };
        Some(PaneInfo {
            pane_id: self.pane_id.clone(),
            title: Some(self.title().to_string()),
            custom_title: self.custom_title.as_ref().map(ToString::to_string),
            cwd: self.working_dir().map(|p| p.display().to_string()),
            agent: AgentState {
                status,
                agent: meta.as_ref().and_then(|m| m.agent.as_ref()).map(|a| AgentInfo {
                    id: a.id.clone(),
                    name: a.name.clone(),
                    version: a.version.clone(),
                }),
                task: meta.as_ref().and_then(|m| m.task.clone()),
                exit_code: meta.as_ref().and_then(|m| m.exit_code),
            },
            is_self,
            created_by_caller: false,
            controllable: is_self,
        })
    }

    pub fn cwd_display(&self) -> String {
        match &self.transport {
            Transport::Local { cwd, .. } => cwd.display().to_string(),
            Transport::PendingRemote { start_dir, .. } | Transport::Server { start_dir, .. } => {
                start_dir.clone().unwrap_or_default()
            }
        }
    }

    pub fn working_dir(&self) -> Option<PathBuf> {
        self.session
            .as_ref()
            .and_then(|session| session.current_dir())
            .or_else(|| match &self.transport {
                Transport::Local { cwd, .. } => Some(cwd.clone()),
                Transport::PendingRemote { .. } | Transport::Server { .. } => None,
            })
    }

    pub fn is_remote(&self) -> bool {
        matches!(
            self.transport,
            Transport::PendingRemote { .. } | Transport::Server { .. }
        )
    }

    /// `(user, host, port)` of the remote transport, `None` for a local pane.
    pub fn remote_endpoint(&self) -> Option<(&str, &str, u16)> {
        match &self.transport {
            Transport::PendingRemote { config, .. } | Transport::Server { config, .. } => {
                Some((config.user.as_str(), config.host.as_str(), config.port))
            }
            Transport::Local { .. } => None,
        }
    }

    /// The host reconnect this pane was waiting for failed or was cancelled.
    /// Return to the retry state instead of staying on "connecting" forever.
    pub fn reconnect_aborted(&mut self, error: Option<SharedString>, cx: &mut Context<Self>) {
        if self.session.is_some() || !self.connecting || !self.is_remote() {
            return;
        }
        self.remote_connect_generation = self.remote_connect_generation.wrapping_add(1);
        self.connecting = false;
        self.focus_on_ready = false;
        if let Some(error) = error {
            self.connect_error = Some(error);
        }
        cx.notify();
        cx.emit(PaneEvent::Changed);
    }

    pub(crate) fn launch_agent(&mut self, command: &str) {
        self.write_text(&format!("{command}\r"));
    }

    pub fn write_text(&mut self, text: &str) {
        if text.is_empty() {
            return;
        }
        if let Some(session) = &self.session {
            session.write_text(text.to_string());
        } else if self.connecting {
            self.pending_launch
                .get_or_insert_with(String::new)
                .push_str(text);
        }
    }

    pub(crate) fn control_text(&self, cx: &App) -> String {
        self.session
            .as_ref()
            .and_then(|s| s.frames().peek())
            .or_else(|| self.view.as_ref()?.read(cx).frame.clone())
            .map(|frame| frame.visible_text())
            .unwrap_or_default()
    }

    /// The handle that receives terminal keystrokes: the terminal view once
    /// connected, otherwise the connecting placeholder.
    pub fn focus_handle(&self, cx: &App) -> FocusHandle {
        self.view
            .as_ref()
            .map(|view| view.read(cx).focus_handle.clone())
            .unwrap_or_else(|| self.focus.clone())
    }

    pub fn grab_focus(&mut self, window: &mut Window, cx: &mut App) {
        let focus = self.focus_handle(cx);
        window.focus(&focus, cx);
        // A remote pane still waiting for its shell only has the placeholder
        // to focus; move focus to the real terminal once it is installed.
        // Error placeholders are not connecting, so they never arm this.
        self.focus_on_ready = self.connecting && self.view.is_none();
    }

    /// Whether this pane is live and ready for keyboard input.
    pub fn is_connected(&self) -> bool {
        self.session.is_some() && !self.connecting
    }

    #[cfg(test)]
    pub fn connect_error_message(&self) -> Option<&str> {
        self.connect_error.as_deref()
    }

    /// Consume the pending "focus when connected" request. Returns true only
    /// when the window still holds focus on the connecting placeholder (or
    /// nothing), so a connection that finishes after the user moved on to
    /// another control cannot steal the keyboard.
    pub fn take_connect_focus(&mut self, window: &Window, cx: &App) -> bool {
        if !self.focus_on_ready {
            return false;
        }
        self.focus_on_ready = false;
        match window.focused(cx) {
            None => true,
            Some(focused) => focused == self.focus,
        }
    }

    pub(super) fn sync_shortcuts(&mut self, cx: &mut Context<Self>) {
        self.shortcut = shortcut_resolver(cx);
        if let Some(view) = &self.view {
            view.update(cx, |view, cx| view.set_shortcut(self.shortcut.clone(), cx));
        }
    }

    pub fn set_style(
        &mut self,
        font_size: Pixels,
        palette: cob_term_core::Palette,
        cx: &mut Context<Self>,
    ) {
        self.font_size = font_size;
        self.palette = palette;
        let style = self.style(cx);
        if let Some(view) = &self.view {
            view.update(cx, |view, cx| {
                view.apply_style(style, cx);
            });
        }
        cx.notify();
    }

    /// Retry/reconnect button handler: move focus off the clicked button to
    /// the connecting placeholder, then begin a fresh connection. The button
    /// disappears while connecting, so this keeps the focus handoff on a
    /// handle that survives until the terminal view is installed.
    pub(crate) fn restart_from_ui(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        window.focus(&self.focus, cx);
        // An explicit restart of a live local shell revokes its old control
        // token. Transport recovery below still resumes disconnected shells.
        if !self.is_remote() && self.server_control.is_some() {
            self.close_server_session(cx);
        }
        self.restart(cx);
    }

    fn restart(&mut self, cx: &mut Context<Self>) {
        // Preserve the latest resume state before dropping the old control.
        // A retry attaches the same server session on a fresh client instead
        // of creating a replacement session.
        self.capture_server_session_state();
        self.server_not_found_fallback_used = false;
        let server_record = self
            .server_session
            .clone()
            .or_else(|| self.lookup_server_record());
        self.release_session();
        self.server_control = None;
        self.view = None;
        self._view_subscription = None;
        self.context_menu = None;
        self.pending_context_menu = None;
        self.exit = None;
        self.finished_unread = false;
        self.remote_reconnect.reset();
        self.connect_error = None;
        self.focus_on_ready = false;
        match self.transport.clone() {
            Transport::Local { client, .. } => {
                self.server_session = server_record;
                self.remote_connect_generation = self.remote_connect_generation.wrapping_add(1);
                self.connecting = true;
                self.focus_on_ready = true;
                if let Some(client) = client.filter(|c| !c.is_closed()) {
                    self.begin_server_start(Some(client), cx);
                } else {
                    cx.emit(PaneEvent::BackendRetryRequested);
                }
            }
            Transport::PendingRemote { control, .. } => {
                self.remote_connect_generation = self.remote_connect_generation.wrapping_add(1);
                self.connecting = true;
                self.focus_on_ready = true;
                self.connect_error = None;
                self._task = cx.spawn(async move |_, _| {});
                if control.is_connected_now() {
                    if self.plain_ssh {
                        self.begin_plain_ssh(cx);
                    } else {
                        cx.emit(PaneEvent::BackendRetryRequested);
                    }
                } else {
                    cx.emit(PaneEvent::ReconnectRequested);
                }
            }
            Transport::Server {
                control, client, ..
            } => {
                self.server_session = server_record.or_else(|| self.lookup_server_record());
                self.remote_connect_generation = self.remote_connect_generation.wrapping_add(1);
                self.connecting = true;
                self.focus_on_ready = true;
                if !control.is_connected_now() {
                    // The pooled SSH control is down; only the host reconnect
                    // path can provide a new control/client.
                    self._task = cx.spawn(async move |_, _| {});
                    cx.emit(PaneEvent::ReconnectRequested);
                } else {
                    // A retained session always resumes on a fresh handshake
                    // client. A brand-new session may reuse the shared client
                    // while it is still open.
                    let shared_for_new = if self.server_session.is_none() {
                        client.filter(|client| !client.is_closed())
                    } else {
                        None
                    };
                    self.begin_server_start(shared_for_new, cx);
                }
            }
        }
        cx.notify();
        cx.emit(PaneEvent::Changed);
    }

    fn handle_remote_reconnect_enter(&mut self, cx: &mut Context<Self>) {
        if !self.is_remote() || self.exit.is_none() {
            return;
        }
        if self.remote_reconnect.enter() {
            self.restart(cx);
        } else {
            cx.notify();
        }
    }

    pub(crate) fn command_target(&self) -> Option<crate::quick_commands::Target> {
        self.view.as_ref().map(|view| {
            crate::quick_commands::Target::new(view, |view| view.exit.is_none())
        })
    }

    fn show_context_menu(
        &mut self,
        position: Point<Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(view) = self.view.clone() else {
            return;
        };
        let has_selection = view.read(cx).selection.is_some();
        let copy_view = view.clone();
        let paste_view = view.clone();
        let search_view = view.clone();
        let fit_size = view
            .read(cx)
            .measured_grid()
            .filter(|_| self.is_server() && self.is_connected());
        let pane = cx.weak_entity();
        let target = self.command_target();
        let menu = PopupMenu::build(window, cx, move |menu, _, _| {
            menu.item(
                PopupMenuItem::new(tr("复制"))
                    .disabled(!has_selection)
                    .on_click(move |_, _, cx| {
                        copy_view.update(cx, |view, cx| view.copy_visible(cx));
                    }),
            )
            .item(PopupMenuItem::new(tr("粘贴")).on_click(move |_, _, cx| {
                paste_view.update(cx, |view, cx| view.paste_clipboard(cx));
            }))
            .item(PopupMenuItem::new(tr("快捷命令")).on_click(move |_, window, cx| {
                let target = target.clone();
                window.defer(cx, move |window, cx| {
                    crate::quick_commands::open(target, window, cx);
                });
            }))
            .item(
                PopupMenuItem::new(tr("查找")).on_click(move |_, window, cx| {
                    search_view.update(cx, |view, cx| view.show_search(window, cx));
                }),
            )
            .item(
                PopupMenuItem::new(tr("将终端大小调整为当前窗格"))
                    .disabled(fit_size.is_none())
                    .on_click(move |_, _, cx| {
                        if let Some((cols, rows)) = fit_size {
                            let _ = pane
                                .update(cx, |pane, cx| pane.resize_server_session(cols, rows, cx));
                        }
                    }),
            )
        });
        menu.focus_handle(cx).focus(window, cx);
        let dismiss = cx.subscribe_in(&menu, window, |this, _, _: &DismissEvent, window, cx| {
            this.context_menu = None;
            let focus = this
                .view
                .as_ref()
                .map(|view| view.read(cx).focus_handle.clone())
                .unwrap_or_else(|| this.focus.clone());
            window.focus(&focus, cx);
            cx.notify();
        });
        self.context_menu = Some(TerminalContextMenu {
            menu,
            position,
            _dismiss: dismiss,
        });
        cx.notify();
    }
}

fn frame_summary(frame: Option<&cob_term_core::Frame>) -> String {
    let Some(frame) = frame else {
        return "none".to_string();
    };
    let first = frame
        .visible_text()
        .lines()
        .find(|line| !line.trim().is_empty())
        .unwrap_or_default()
        .chars()
        .take(40)
        .collect::<String>();
    format!("{}x{} first={first:?}", frame.cols, frame.rows)
}

fn selection_action(action: cob_config::TerminalSelectionAction) -> TerminalSelectionAction {
    match action {
        cob_config::TerminalSelectionAction::CopyAndClear => TerminalSelectionAction::CopyAndClear,
        cob_config::TerminalSelectionAction::CopyAndKeep => TerminalSelectionAction::CopyAndKeep,
        cob_config::TerminalSelectionAction::KeepOnly => TerminalSelectionAction::KeepOnly,
    }
}

fn shortcut_resolver(cx: &App) -> TerminalShortcutResolver {
    let shortcuts = cx.global::<Prefs>().shortcuts.clone();
    Arc::new(move |keystroke| {
        prefs::matching_terminal_shortcut(&shortcuts, keystroke)
            .and_then(TerminalCommand::from_shortcut)
    })
}

fn resolved_title(custom: Option<&SharedString>, fallback: &SharedString) -> SharedString {
    custom.cloned().unwrap_or_else(|| fallback.clone())
}

fn right_click_action(action: cob_config::TerminalRightClickAction) -> TerminalRightClickAction {
    match action {
        cob_config::TerminalRightClickAction::Paste => TerminalRightClickAction::Paste,
        cob_config::TerminalRightClickAction::CopyOrPaste => TerminalRightClickAction::CopyOrPaste,
        cob_config::TerminalRightClickAction::ShowMenu => TerminalRightClickAction::ShowMenu,
        cob_config::TerminalRightClickAction::None => TerminalRightClickAction::None,
    }
}

fn middle_click_action(action: cob_config::TerminalMiddleClickAction) -> TerminalMiddleClickAction {
    match action {
        cob_config::TerminalMiddleClickAction::None => TerminalMiddleClickAction::None,
        cob_config::TerminalMiddleClickAction::Paste => TerminalMiddleClickAction::Paste,
        cob_config::TerminalMiddleClickAction::CopyOrPaste => {
            TerminalMiddleClickAction::CopyOrPaste
        }
    }
}

impl Render for TerminalPane {
    #[allow(refining_impl_trait)]
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        if self.session.is_none() {
            let muted = cx.theme().muted_foreground;
            let danger = cx.theme().danger;
            let error = self.connect_error.clone();
            let had_error = error.is_some();
            let connecting = self.connecting;
            let display_title = self.title();
            return v_flex()
                .size_full()
                .items_center()
                .justify_center()
                .gap_2()
                .track_focus(&self.focus)
                .child(
                    Label::new(if connecting {
                        tr_args("正在连接 {label}…", &[("label", display_title.to_string())])
                    } else {
                        tr_args("{label} 未连接", &[("label", display_title.to_string())])
                    })
                    .text_sm(),
                )
                .children(error.map(|error| {
                    Label::new(error)
                        .text_xs()
                        .text_color(danger)
                        .max_w(px(460.0))
                }))
                .children((!connecting).then(|| {
                    Button::new("v1-remote-retry")
                        .xsmall()
                        .label(tr("重新连接"))
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.restart_from_ui(window, cx);
                        }))
                }))
                .children((connecting && !had_error).then(|| {
                    Label::new(tr("SSH 连接在后台打开，完成后自动进入终端"))
                        .text_xs()
                        .text_color(muted)
                }))
                .into_any_element();
        }

        if let Some(position) = self.pending_context_menu.take() {
            self.show_context_menu(position, window, cx);
        }

        let Some(view) = self.view.clone() else {
            return div().size_full().into_any_element();
        };
        let context_menu = self.context_menu.as_ref().map(|menu| {
            deferred(
                anchored()
                    .position(menu.position)
                    .snap_to_window_with_margin(px(8.0))
                    .child(menu.menu.clone()),
            )
            .with_priority(gpui_kit::base::POPUP_PRIORITY)
        });

        let remote_ended = self.is_remote() && self.exit.is_some();
        let reconnect_armed = self.remote_reconnect.armed();
        div()
            .size_full()
            .relative()
            .child(view)
            .children(context_menu)
            .children(remote_ended.then(|| {
                v_flex()
                    .absolute()
                    .left_0()
                    .right_0()
                    .bottom_0()
                    .p_2()
                    .items_center()
                    .bg(cx.theme().popover)
                    .gap_2()
                    .child(
                        Label::new(if reconnect_armed {
                            tr("再按一次 Enter 重新连接")
                        } else {
                            tr("按 Enter 确认重新连接")
                        })
                        .text_xs()
                        .text_color(cx.theme().warning),
                    )
                    .child(
                        Button::new("v1-remote-reconnect")
                            .xsmall()
                            .label(tr("重新连接"))
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.restart_from_ui(window, cx);
                            })),
                    )
            }))
            .into_any_element()
    }
}

fn process_means_running(
    activity: ProcessActivity,
    status: SessionStatus,
    has_agent: bool,
    exited: bool,
) -> bool {
    if exited || status.is_terminal() {
        return false;
    }
    if activity.observed {
        return activity.is_running();
    }
    matches!(
        status,
        SessionStatus::Working
            | SessionStatus::Thinking
            | SessionStatus::Waiting
            | SessionStatus::Blocked
            | SessionStatus::Unknown
    ) || (status == SessionStatus::Starting && has_agent)
}

#[cfg(test)]
mod tests {
    use super::{RemoteReconnect, TerminalPane, Transport, process_means_running, resolved_title};
    use crate::layout_store::ServerSessionIdentity;
    use crate::server_session::{
        ServerSessionKey, ServerSessionRegistry, ServerSessionScope,
        test_support::{
            SESSION_ID, TestServer, assert_frame_eq, delta_between, delta_message, event_message,
            session_frame, session_info, snapshot_attach_result, start_server,
            start_server_with_attach_script, start_server_with_create,
        },
    };
    use cob_agent::SessionStatus;
    use cob_server_protocol::{
        ErrorCode, METHOD_SESSION_ACK, METHOD_SESSION_ATTACH, METHOD_SESSION_CLOSE,
        METHOD_SESSION_CREATE, METHOD_SESSION_DETACH, METHOD_SESSION_INPUT, METHOD_SESSION_RESIZE,
        ProtocolError, SessionAckParams, SessionAttachMode, SessionAttachParams,
        SessionAttachResult, SessionCreateParams, SessionDetachParams, SessionEventDto,
        SessionInput, SessionInputParams, SessionResizeParams, TerminalDeltaEnvelope,
    };
    use cob_session::ProcessActivity;
    use cob_term_core::{Frame, Palette};
    use cob_term_gpui::ResizePolicy;
    use gpui_kit::{AppContext as _, SharedString, TestAppContext, px};
    use serde_json::Value;
    use std::cell::RefCell;
    use std::collections::HashMap;
    use std::path::PathBuf;
    use std::rc::Rc;
    use std::sync::Arc;
    use std::sync::atomic::Ordering;
    use std::time::{Duration, Instant};

    #[test]
    fn remote_reconnect_needs_two_enters() {
        let mut reconnect = RemoteReconnect::default();
        assert!(!reconnect.enter());
        assert!(reconnect.armed());
        std::thread::sleep(std::time::Duration::from_millis(35));
        assert!(reconnect.enter());
        assert!(!reconnect.armed());
    }

    #[test]
    fn a_renamed_terminal_keeps_its_title_over_the_shell_label() {
        let fallback = SharedString::from("PowerShell");
        let custom = SharedString::from("build");
        assert_eq!(resolved_title(Some(&custom), &fallback), custom);
        assert_eq!(resolved_title(None, &fallback), fallback);
    }

    #[test]
    fn running_descendants_protect_a_terminal_but_an_idle_shell_does_not() {
        assert!(process_means_running(
            ProcessActivity::observed(1),
            SessionStatus::Idle,
            false,
            false
        ));
        assert!(!process_means_running(
            ProcessActivity::observed(0),
            SessionStatus::Working,
            true,
            false
        ));
    }

    #[test]
    fn an_unobserved_remote_falls_back_to_active_agent_status() {
        assert!(process_means_running(
            ProcessActivity::default(),
            SessionStatus::Working,
            true,
            false
        ));
        assert!(!process_means_running(
            ProcessActivity::default(),
            SessionStatus::Idle,
            true,
            false
        ));
        assert!(!process_means_running(
            ProcessActivity::observed(1),
            SessionStatus::Exited,
            true,
            true
        ));
    }

    fn init_gpui(cx: &mut TestAppContext) {
        cx.update(|cx| {
            gpui_kit::init(cx);
            crate::prefs::install(cx);
        });
        cx.executor().allow_parking();
    }

    fn remote_config_and_control() -> (
        cob_ssh::test_support::TestSshServer,
        cob_ssh::SshConfig,
        cob_ssh::SshControl,
    ) {
        let (server, session) = crate::runtime::runtime().block_on(async {
            let server = cob_ssh::test_support::TestSshServer::start()
                .await
                .expect("test SSH server");
            let session = cob_ssh::connect_control(server.config.clone())
                .await
                .unwrap();
            (server, session)
        });
        let config = server.config.clone();
        let control = session.control.clone();
        (server, config, control)
    }

    fn add_pane<'a>(
        cx: &'a mut TestAppContext,
        build: impl FnOnce(&mut gpui_kit::Context<TerminalPane>) -> TerminalPane + 'static,
    ) -> (
        gpui_kit::Entity<TerminalPane>,
        &'a mut gpui_kit::VisualTestContext,
    ) {
        let slot = Rc::new(RefCell::new(None));
        let slot_for_view = slot.clone();
        let (_, cx) = cx.add_window_view(move |window, cx| {
            let pane = cx.new(|cx| build(cx));
            *slot_for_view.borrow_mut() = Some(pane.clone());
            gpui_kit::base::Root::new(pane, window, cx)
        });
        let pane = slot.borrow_mut().take().expect("pane entity");
        (pane, cx)
    }

    fn wait_request(
        server: &mut TestServer,
        method: &str,
        cx: &mut gpui_kit::VisualTestContext,
    ) -> Value {
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            cx.run_until_parked();
            if let Ok((actual, params)) = server.try_next_request() {
                assert_eq!(actual, method, "unexpected request {actual}: {params}");
                return params;
            }
            assert!(
                Instant::now() < deadline,
                "timed out waiting for request {method}"
            );
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    fn wait_for_pane(
        cx: &mut gpui_kit::VisualTestContext,
        pane: &gpui_kit::Entity<TerminalPane>,
        what: &str,
        mut ready: impl FnMut(&TerminalPane) -> bool,
    ) {
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            cx.run_until_parked();
            let done = cx.update(|_window, cx| {
                let pane = pane.read(cx);
                ready(&pane)
            });
            if done {
                return;
            }
            assert!(Instant::now() < deadline, "timed out waiting for {what}");
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    fn pane_frame(
        cx: &mut gpui_kit::VisualTestContext,
        pane: &gpui_kit::Entity<TerminalPane>,
    ) -> Option<Arc<Frame>> {
        cx.update(|_window, cx| {
            let view = pane.read(cx).view.clone();
            view.and_then(|view| view.read(cx).frame.clone())
        })
    }

    fn wait_for_frame_tokens(
        cx: &mut gpui_kit::VisualTestContext,
        pane: &gpui_kit::Entity<TerminalPane>,
        tokens: &[char],
    ) {
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            cx.run_until_parked();
            let frame = pane_frame(cx, pane);
            if frame.as_ref().is_some_and(|frame| {
                let text = frame.visible_text();
                tokens.iter().all(|token| text.contains(*token))
            }) {
                return;
            }
            assert!(
                Instant::now() < deadline,
                "timed out waiting for frame tokens {tokens:?}"
            );
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    #[gpui_kit::test]
    fn server_session_pane_projects_manual_resize_and_ordered_input(cx: &mut TestAppContext) {
        init_gpui(cx);
        let (mut ssh_server, config, control) = remote_config_and_control();
        let shells_before = ssh_server.shell_requests.load(Ordering::SeqCst);
        let frame0 = session_frame(&[], 10);
        let frame1 = session_frame(&[(0, 'A'), (1, 'B')], 11);
        let delta = delta_between(&frame0, &frame1);
        let attach_result = snapshot_attach_result(SESSION_ID, frame0.clone(), 5, 3);
        let (client, mut server) = crate::runtime::runtime().block_on(start_server_with_create(
            None,
            attach_result,
            HashMap::new(),
        ));
        let shared_client = Arc::new(client);
        let registry = ServerSessionRegistry::new();
        let key = ServerSessionKey {
            workspace_id: "ws-1".into(),
            pane_id: "p-1".into(),
        };
        let scope = ServerSessionScope {
            registry: registry.clone(),
            key: key.clone(),
        };
        let config_for_pane = config.clone();
        let control_for_pane = control.clone();
        let client_for_pane = Arc::clone(&shared_client);
        let (pane, cx) = add_pane(cx, move |cx| {
            TerminalPane::new_server(
                cx,
                "p-1".into(),
                config_for_pane,
                control_for_pane,
                Some("/srv/work".into()),
                "/home/tester".into(),
                client_for_pane,
                Some(scope),
                px(14.0),
                Palette::default(),
                false,
            )
        });

        let create: SessionCreateParams =
            serde_json::from_value(wait_request(&mut server, METHOD_SESSION_CREATE, cx))
                .expect("create params");
        assert_eq!(create.cwd.as_deref(), Some("/srv/work"));
        assert_eq!(create.label.as_deref(), Some(config.label().as_str()));
        assert_eq!(
            (create.cols, create.rows),
            (crate::remote::DEFAULT_COLS, crate::remote::DEFAULT_ROWS)
        );
        assert_eq!(create.scrollback, Some(crate::remote::SCROLLBACK));
        let attach: SessionAttachParams =
            serde_json::from_value(wait_request(&mut server, METHOD_SESSION_ATTACH, cx))
                .expect("attach params");
        assert_eq!(attach.session_id, SESSION_ID);
        assert_eq!((attach.last_acked_seq, attach.generation), (None, None));
        wait_for_pane(cx, &pane, "server session attached", |pane| {
            pane.view.is_some()
                && pane
                    .server_control
                    .as_ref()
                    .is_some_and(|control| control.resume_state().is_some())
        });

        cx.update(|_window, cx| {
            let pane = pane.read(cx);
            let Transport::Server {
                client: Some(stored),
                ..
            } = &pane.transport
            else {
                panic!("expected server transport");
            };
            assert!(
                Arc::ptr_eq(stored, &shared_client),
                "the pane must reuse the workspace shared client"
            );
            assert!(pane.is_remote());
            assert_eq!(
                pane.remote_endpoint(),
                Some((config.user.as_str(), config.host.as_str(), config.port))
            );
            assert_eq!(pane.cwd_display(), "/srv/work");
            assert_eq!(
                pane.view.as_ref().expect("view").read(cx).resize_policy(),
                ResizePolicy::Manual
            );
            assert_eq!(
                pane.session.as_ref().expect("session").label(),
                config.label().as_str()
            );
        });
        assert_eq!(
            ssh_server.shell_requests.load(Ordering::SeqCst),
            shells_before,
            "a server projection pane must not open an SSH shell channel"
        );

        server.push(delta_message(
            90,
            &TerminalDeltaEnvelope {
                session_id: SESSION_ID.into(),
                generation: 3,
                seq: 6,
                delta,
            },
        ));
        let ack: SessionAckParams =
            serde_json::from_value(wait_request(&mut server, METHOD_SESSION_ACK, cx))
                .expect("ack params");
        assert_eq!(ack.session_id, SESSION_ID);
        assert_eq!(ack.seq, 6);
        wait_for_frame_tokens(cx, &pane, &['A', 'B']);
        cx.update(|_window, cx| {
            let state = pane
                .read(cx)
                .server_control
                .as_ref()
                .expect("control")
                .resume_state()
                .expect("resume state");
            assert_eq!(state.generation, 3);
            assert_eq!(state.last_acked_seq, 6);
            assert_frame_eq(&state.frame, &frame1);
        });

        server.push(event_message(
            91,
            SESSION_ID,
            SessionEventDto::Meta {
                title: "build".into(),
                cwd: Some("/work".into()),
            },
        ));
        wait_for_pane(cx, &pane, "meta event", |pane| {
            pane.session_title().as_deref() == Some("build")
                && pane.working_dir() == Some(PathBuf::from("/work"))
        });

        // Pane bounds only change the display viewport; the marker input
        // proves no resize was queued ahead of it.
        cx.simulate_resize(gpui_kit::size(px(900.0), px(520.0)));
        cx.run_until_parked();
        cx.update(|_window, cx| {
            pane.update(cx, |pane, _| {
                pane.session.as_ref().expect("session").write(b"m1");
            });
        });
        let marker: SessionInputParams =
            serde_json::from_value(wait_request(&mut server, METHOD_SESSION_INPUT, cx))
                .expect("input params");
        assert_eq!(marker.input, SessionInput::bytes(b"m1"));

        cx.update(|_window, cx| {
            pane.update(cx, |pane, cx| {
                assert!(pane.resize_server_session(100, 30, cx));
            });
        });
        let resize: SessionResizeParams =
            serde_json::from_value(wait_request(&mut server, METHOD_SESSION_RESIZE, cx))
                .expect("resize params");
        assert_eq!(
            (resize.session_id.as_str(), resize.cols, resize.rows),
            (SESSION_ID, 100, 30)
        );
        cx.update(|_window, cx| {
            pane.update(cx, |pane, cx| {
                assert!(
                    !pane.resize_server_session(100, 30, cx),
                    "repeating the explicit size must be a no-op"
                );
                assert!(
                    !pane.resize_server_session(0, 24, cx),
                    "zero dimensions must be ignored"
                );
                pane.session.as_ref().expect("session").write(b"m2");
            });
        });
        let marker: SessionInputParams =
            serde_json::from_value(wait_request(&mut server, METHOD_SESSION_INPUT, cx))
                .expect("input params");
        assert_eq!(marker.input, SessionInput::bytes(b"m2"));

        cx.update(|window, cx| {
            pane.update(cx, |pane, cx| {
                let session = pane.session.as_ref().expect("session");
                session.write(b"a");
                session.write(b"b");
                session.write_text("t");
                session.paste("p");
                let target = pane.command_target().unwrap();
                assert!(!target.insert("pwd\r", window, cx));
                assert!(target.insert("git log --oneline", window, cx));
                session.write_pointer(b"q");
            });
        });
        for expected in [
            SessionInput::bytes(b"a"),
            SessionInput::bytes(b"b"),
            SessionInput::text("t"),
            SessionInput::paste("p"),
            SessionInput::text("git log --oneline"),
            SessionInput::pointer(b"q"),
        ] {
            let params: SessionInputParams =
                serde_json::from_value(wait_request(&mut server, METHOD_SESSION_INPUT, cx))
                    .expect("input params");
            assert_eq!(params.session_id, SESSION_ID);
            assert_eq!(params.input, expected);
        }
        server.disconnect();
        ssh_server.disconnect_all();
    }

    #[gpui_kit::test]
    fn server_pane_kill_detaches_without_closing(cx: &mut TestAppContext) {
        init_gpui(cx);
        let (mut ssh_server, config, control) = remote_config_and_control();
        let frame0 = session_frame(&[(0, 'K')], 10);
        let attach_result = snapshot_attach_result(SESSION_ID, frame0, 5, 3);
        let (client, mut server) =
            crate::runtime::runtime().block_on(start_server(attach_result, HashMap::new()));
        let registry = ServerSessionRegistry::new();
        let key = ServerSessionKey {
            workspace_id: "ws-1".into(),
            pane_id: "p-kill".into(),
        };
        let scope = ServerSessionScope {
            registry: registry.clone(),
            key: key.clone(),
        };
        let control_for_pane = control.clone();
        let (pane, cx) = add_pane(cx, move |cx| {
            TerminalPane::new_server(
                cx,
                "p-kill".into(),
                config,
                control_for_pane,
                Some("/srv".into()),
                "/home/tester".into(),
                Arc::new(client),
                Some(scope),
                px(14.0),
                Palette::default(),
                false,
            )
        });
        let _: SessionCreateParams =
            serde_json::from_value(wait_request(&mut server, METHOD_SESSION_CREATE, cx))
                .expect("create params");
        let _: SessionAttachParams =
            serde_json::from_value(wait_request(&mut server, METHOD_SESSION_ATTACH, cx))
                .expect("attach params");
        wait_for_frame_tokens(cx, &pane, &['K']);

        cx.update(|_window, cx| {
            pane.update(cx, |pane, cx| pane.kill(cx));
        });
        let detach: SessionDetachParams =
            serde_json::from_value(wait_request(&mut server, METHOD_SESSION_DETACH, cx))
                .expect("detach params");
        assert_eq!(detach.session_id, SESSION_ID);
        cx.run_until_parked();
        assert!(
            server.try_next_request().is_err(),
            "pane close must only detach, never session.close"
        );
        let record = registry.get(&key).expect("kill preserves resume state");
        assert_eq!(record.session_id, SESSION_ID);
        assert_eq!(
            record.resume.expect("snapshot resume state").last_acked_seq,
            5
        );
        server.disconnect();
        ssh_server.disconnect_all();
    }

    #[gpui_kit::test]
    fn server_pane_explicit_close_sends_session_close(cx: &mut TestAppContext) {
        init_gpui(cx);
        let (mut ssh_server, config, control) = remote_config_and_control();
        let frame0 = session_frame(&[(0, 'C')], 10);
        let attach_result = snapshot_attach_result(SESSION_ID, frame0, 5, 3);
        let (client, mut server) =
            crate::runtime::runtime().block_on(start_server(attach_result, HashMap::new()));
        let registry = ServerSessionRegistry::new();
        let key = ServerSessionKey {
            workspace_id: "ws-1".into(),
            pane_id: "p-close".into(),
        };
        let scope = ServerSessionScope {
            registry: registry.clone(),
            key,
        };
        let control_for_pane = control.clone();
        let (pane, cx) = add_pane(cx, move |cx| {
            TerminalPane::new_server(
                cx,
                "p-close".into(),
                config,
                control_for_pane,
                Some("/srv".into()),
                "/home/tester".into(),
                Arc::new(client),
                Some(scope),
                px(14.0),
                Palette::default(),
                false,
            )
        });
        let _: SessionCreateParams =
            serde_json::from_value(wait_request(&mut server, METHOD_SESSION_CREATE, cx))
                .expect("create params");
        let _: SessionAttachParams =
            serde_json::from_value(wait_request(&mut server, METHOD_SESSION_ATTACH, cx))
                .expect("attach params");
        wait_for_frame_tokens(cx, &pane, &['C']);

        cx.update(|_window, cx| {
            pane.update(cx, |pane, cx| pane.close_server_session(cx));
        });
        let close: cob_server_protocol::SessionCloseParams =
            serde_json::from_value(wait_request(&mut server, METHOD_SESSION_CLOSE, cx))
                .expect("close params");
        assert_eq!(close.session_id, SESSION_ID);
        wait_for_pane(cx, &pane, "closed pane state", |pane| {
            pane.session.is_none()
                && pane.view.is_none()
                && pane.server_control.is_none()
                && pane.connect_error.is_none()
                && pane.server_session.is_none()
                && pane.server_session_identity().is_none()
        });
        assert_eq!(registry.len(), 0);
        cx.run_until_parked();
        assert!(
            server.try_next_request().is_err(),
            "explicit close must not detach after session.close"
        );
        server.disconnect();
        ssh_server.disconnect_all();
    }

    #[gpui_kit::test]
    fn disconnected_server_pane_resumes_with_a_new_client(cx: &mut TestAppContext) {
        init_gpui(cx);
        let (mut ssh_server, config, control) = remote_config_and_control();
        let frame0 = session_frame(&[], 10);
        let frame1 = session_frame(&[(0, 'A')], 11);
        let frame2 = session_frame(&[(0, 'A'), (1, 'C')], 12);
        let attach_result = snapshot_attach_result(SESSION_ID, frame0.clone(), 5, 4);
        let (client, mut server) =
            crate::runtime::runtime().block_on(start_server(attach_result, HashMap::new()));
        let registry = ServerSessionRegistry::new();
        let key = ServerSessionKey {
            workspace_id: "ws-1".into(),
            pane_id: "p-resume".into(),
        };
        let scope = ServerSessionScope {
            registry: registry.clone(),
            key: key.clone(),
        };
        let config_for_pane = config.clone();
        let control_for_pane = control.clone();
        let (pane, cx) = add_pane(cx, move |cx| {
            TerminalPane::new_server(
                cx,
                "p-resume".into(),
                config_for_pane,
                control_for_pane,
                Some("/srv".into()),
                "/home/tester".into(),
                Arc::new(client),
                Some(scope),
                px(14.0),
                Palette::default(),
                false,
            )
        });
        let _: SessionCreateParams =
            serde_json::from_value(wait_request(&mut server, METHOD_SESSION_CREATE, cx))
                .expect("create params");
        let _: SessionAttachParams =
            serde_json::from_value(wait_request(&mut server, METHOD_SESSION_ATTACH, cx))
                .expect("attach params");
        wait_for_pane(cx, &pane, "server session attached", |pane| {
            pane.view.is_some()
                && pane
                    .server_control
                    .as_ref()
                    .is_some_and(|control| control.resume_state().is_some())
        });

        server.push(delta_message(
            90,
            &TerminalDeltaEnvelope {
                session_id: SESSION_ID.into(),
                generation: 4,
                seq: 6,
                delta: delta_between(&frame0, &frame1),
            },
        ));
        let ack: SessionAckParams =
            serde_json::from_value(wait_request(&mut server, METHOD_SESSION_ACK, cx)).expect("ack");
        assert_eq!(ack.seq, 6);
        wait_for_frame_tokens(cx, &pane, &['A']);

        server.disconnect();
        wait_for_pane(cx, &pane, "disconnected error state", |pane| {
            pane.session.is_none()
                && pane.view.is_none()
                && pane.connect_error.is_some()
                && pane
                    .server_session
                    .as_ref()
                    .and_then(|record| record.resume.as_ref())
                    .is_some_and(|resume| resume.generation == 4 && resume.last_acked_seq == 6)
        });
        let record = registry
            .get(&key)
            .expect("registry record after disconnect");
        assert_eq!(record.session_id, SESSION_ID);
        let resume = record.resume.expect("resume state");
        assert_eq!((resume.generation, resume.last_acked_seq), (4, 6));
        assert_frame_eq(&resume.frame, &frame1);
        assert_eq!(registry.len(), 1);

        let resume_result = SessionAttachResult {
            session: crate::server_session::test_support::session_info(SESSION_ID),
            mode: SessionAttachMode::Resume,
            snapshot: None,
            seq: 7,
            generation: 4,
            deltas: vec![TerminalDeltaEnvelope {
                session_id: SESSION_ID.into(),
                generation: 4,
                seq: 7,
                delta: delta_between(&frame1, &frame2),
            }],
        };
        let (new_client, mut new_server) = crate::runtime::runtime().block_on(
            start_server_with_create(None, resume_result, HashMap::new()),
        );
        cx.update(|_window, cx| {
            pane.update(cx, |pane, cx| {
                assert!(
                    pane.resume_server_session_with_client(Arc::new(new_client), cx),
                    "the retained session must resume"
                );
            });
        });
        let attach: SessionAttachParams =
            serde_json::from_value(wait_request(&mut new_server, METHOD_SESSION_ATTACH, cx))
                .expect("resume attach params");
        assert_eq!(attach.session_id, SESSION_ID);
        assert_eq!(attach.last_acked_seq, Some(6));
        assert_eq!(attach.generation, Some(4));
        wait_for_frame_tokens(cx, &pane, &['A', 'C']);
        cx.update(|_window, cx| {
            let pane = pane.read(cx);
            assert_eq!(
                pane.server_session.as_ref().expect("session").session_id,
                SESSION_ID
            );
            assert_eq!(
                pane.view.as_ref().expect("view").read(cx).resize_policy(),
                ResizePolicy::Manual
            );
            let state = pane
                .server_control
                .as_ref()
                .expect("control")
                .resume_state()
                .expect("resume state after resume attach");
            assert_eq!(state.generation, 4);
            assert_eq!(state.last_acked_seq, 7);
            assert_frame_eq(&state.frame, &frame2);
        });
        assert!(
            new_server.try_next_request().is_err(),
            "resume must not create a replacement session"
        );
        new_server.disconnect();
        server.disconnect();
        ssh_server.disconnect_all();
    }

    #[gpui_kit::test]
    fn restored_server_pane_attaches_snapshot_without_create(cx: &mut TestAppContext) {
        init_gpui(cx);
        let (mut ssh_server, config, control) = remote_config_and_control();
        let remote_label = config.label();
        let restored_id = "s-restored";
        let frame0 = session_frame(&[(0, 'R')], 10);
        let attach_result = snapshot_attach_result(restored_id, frame0, 9, 4);
        let (client, mut server) = crate::runtime::runtime().block_on(start_server_with_create(
            None,
            attach_result,
            HashMap::new(),
        ));
        let registry = ServerSessionRegistry::new();
        let key = ServerSessionKey {
            workspace_id: "ws-1".into(),
            pane_id: "p-restored".into(),
        };
        let scope = ServerSessionScope {
            registry: registry.clone(),
            key: key.clone(),
        };
        scope.seed(&ServerSessionIdentity::new(
            restored_id,
            remote_label.as_str(),
        ));
        let config_for_pane = config.clone();
        let control_for_pane = control.clone();
        let (pane, cx) = add_pane(cx, move |cx| {
            TerminalPane::new_server(
                cx,
                "p-restored".into(),
                config_for_pane,
                control_for_pane,
                Some("/srv".into()),
                "/home/tester".into(),
                Arc::new(client),
                Some(scope),
                px(14.0),
                Palette::default(),
                false,
            )
        });

        let attach: SessionAttachParams =
            serde_json::from_value(wait_request(&mut server, METHOD_SESSION_ATTACH, cx))
                .expect("attach params");
        assert_eq!(attach.session_id, restored_id);
        assert_eq!((attach.last_acked_seq, attach.generation), (None, None));
        wait_for_frame_tokens(cx, &pane, &['R']);
        cx.update(|_window, cx| {
            let pane = pane.read(cx);
            assert_eq!(
                pane.server_session_identity(),
                Some((restored_id, remote_label.as_str()))
            );
            let record = registry.get(&key).expect("seeded record");
            assert_eq!(record.session_id, restored_id);
            assert!(
                pane.server_control
                    .as_ref()
                    .expect("control")
                    .resume_state()
                    .is_some(),
                "snapshot attach publishes runtime resume state"
            );
        });
        assert!(
            server.try_next_request().is_err(),
            "restored pane must attach in snapshot mode without calling session.create"
        );
        server.disconnect();
        ssh_server.disconnect_all();
    }

    #[gpui_kit::test]
    fn stale_server_session_not_found_recreates_once(cx: &mut TestAppContext) {
        init_gpui(cx);
        let (mut ssh_server, config, control) = remote_config_and_control();
        let remote_label = config.label();
        let stale_id = "s-stale";
        let new_id = "s-new";
        let frame0 = session_frame(&[(0, 'N')], 12);
        let fallback_attach = snapshot_attach_result(new_id, frame0, 3, 2);
        let (client, mut server) =
            crate::runtime::runtime().block_on(start_server_with_attach_script(
                Some(session_info(new_id)),
                vec![Err(ProtocolError::new(ErrorCode::NotFound, "gone"))],
                fallback_attach,
                HashMap::new(),
            ));
        let registry = ServerSessionRegistry::new();
        let key = ServerSessionKey {
            workspace_id: "ws-1".into(),
            pane_id: "p-stale".into(),
        };
        let scope = ServerSessionScope {
            registry: registry.clone(),
            key: key.clone(),
        };
        scope.seed(&ServerSessionIdentity::new(stale_id, remote_label.as_str()));
        let config_for_pane = config.clone();
        let control_for_pane = control.clone();
        let (pane, cx) = add_pane(cx, move |cx| {
            TerminalPane::new_server(
                cx,
                "p-stale".into(),
                config_for_pane,
                control_for_pane,
                Some("/srv".into()),
                "/home/tester".into(),
                Arc::new(client),
                Some(scope),
                px(14.0),
                Palette::default(),
                false,
            )
        });

        let attach: SessionAttachParams =
            serde_json::from_value(wait_request(&mut server, METHOD_SESSION_ATTACH, cx))
                .expect("stale attach params");
        assert_eq!(attach.session_id, stale_id);
        assert_eq!((attach.last_acked_seq, attach.generation), (None, None));
        let create: SessionCreateParams =
            serde_json::from_value(wait_request(&mut server, METHOD_SESSION_CREATE, cx))
                .expect("replacement create params");
        assert_eq!(create.cwd.as_deref(), Some("/srv"));
        let attach: SessionAttachParams =
            serde_json::from_value(wait_request(&mut server, METHOD_SESSION_ATTACH, cx))
                .expect("replacement attach params");
        assert_eq!(attach.session_id, new_id);
        assert_eq!((attach.last_acked_seq, attach.generation), (None, None));
        wait_for_frame_tokens(cx, &pane, &['N']);
        cx.update(|_window, cx| {
            let pane = pane.read(cx);
            assert_eq!(
                pane.server_session_identity(),
                Some((new_id, remote_label.as_str()))
            );
            let record = registry.get(&key).expect("replacement record");
            assert_eq!(record.session_id, new_id);
            assert_eq!(record.label, remote_label);
            assert!(
                pane.server_control
                    .as_ref()
                    .expect("control")
                    .resume_state()
                    .is_some()
            );
        });
        cx.run_until_parked();
        assert!(
            server.try_next_request().is_err(),
            "stale NotFound must fall back to exactly one replacement session"
        );
        server.disconnect();
        ssh_server.disconnect_all();
    }

    #[gpui_kit::test]
    fn exited_server_session_clears_persisted_identity(cx: &mut TestAppContext) {
        init_gpui(cx);
        let (mut ssh_server, config, control) = remote_config_and_control();
        let remote_label = config.label();
        let frame0 = session_frame(&[(0, 'X')], 10);
        let attach_result = snapshot_attach_result(SESSION_ID, frame0, 5, 3);
        let (client, mut server) =
            crate::runtime::runtime().block_on(start_server(attach_result, HashMap::new()));
        let registry = ServerSessionRegistry::new();
        let key = ServerSessionKey {
            workspace_id: "ws-1".into(),
            pane_id: "p-exited".into(),
        };
        let scope = ServerSessionScope {
            registry: registry.clone(),
            key,
        };
        let config_for_pane = config.clone();
        let control_for_pane = control.clone();
        let (pane, cx) = add_pane(cx, move |cx| {
            TerminalPane::new_server(
                cx,
                "p-exited".into(),
                config_for_pane,
                control_for_pane,
                Some("/srv".into()),
                "/home/tester".into(),
                Arc::new(client),
                Some(scope),
                px(14.0),
                Palette::default(),
                false,
            )
        });
        let _: SessionCreateParams =
            serde_json::from_value(wait_request(&mut server, METHOD_SESSION_CREATE, cx))
                .expect("create params");
        let _: SessionAttachParams =
            serde_json::from_value(wait_request(&mut server, METHOD_SESSION_ATTACH, cx))
                .expect("attach params");
        wait_for_frame_tokens(cx, &pane, &['X']);
        cx.update(|_window, cx| {
            assert_eq!(
                pane.read(cx).server_session_identity(),
                Some((SESSION_ID, remote_label.as_str()))
            );
        });

        server.push(event_message(
            90,
            SESSION_ID,
            SessionEventDto::Exited { code: Some(0) },
        ));
        wait_for_pane(cx, &pane, "exited server pane", |pane| {
            pane.exit.is_some()
                && pane.server_control.is_none()
                && pane.server_session.is_none()
                && pane.server_session_identity().is_none()
        });
        cx.run_until_parked();
        assert_eq!(registry.len(), 0);
        server.disconnect();
        ssh_server.disconnect_all();
    }

    #[gpui_kit::test]
    fn first_remote_pane_waits_for_server_without_opening_an_ssh_shell(cx: &mut TestAppContext) {
        init_gpui(cx);
        let (mut ssh, config, control) = remote_config_and_control();
        let before = ssh.shell_requests.load(Ordering::SeqCst);
        let (pane, cx) = add_pane(cx, move |cx| {
            TerminalPane::new_remote_pending(
                cx,
                "p".into(),
                config,
                control,
                None,
                "/srv/work".into(),
                None,
                px(14.0),
                Palette::default(),
                false,
            )
        });
        let result = snapshot_attach_result(SESSION_ID, session_frame(&[], 1), 1, 1);
        let (client, mut server) =
            crate::runtime::runtime().block_on(start_server(result, HashMap::new()));
        cx.update(|_, cx| {
            assert!(pane.read(cx).connecting);
            assert!(!pane.read(cx).is_plain_ssh());
            pane.update(cx, |pane, cx| {
                pane.attach_server_backend(Arc::new(client), cx)
            });
        });
        wait_request(&mut server, METHOD_SESSION_CREATE, cx);
        wait_request(&mut server, METHOD_SESSION_ATTACH, cx);
        wait_for_pane(cx, &pane, "first Server terminal", |pane| {
            pane.view.is_some() && pane.is_server_session()
        });
        assert_eq!(ssh.shell_requests.load(Ordering::SeqCst), before);
        cx.update(|_, cx| pane.update(cx, |pane, cx| pane.kill(cx)));
        server.disconnect();
        ssh.disconnect_all();
    }

    #[gpui_kit::test]
    fn failed_backend_keeps_the_plain_ssh_shell_usable(cx: &mut TestAppContext) {
        backend_failure_fallback(cx, false);
    }

    #[gpui_kit::test]
    fn failed_backend_preserves_saved_session_while_opening_ssh(cx: &mut TestAppContext) {
        backend_failure_fallback(cx, true);
    }

    fn backend_failure_fallback(cx: &mut TestAppContext, saved_session: bool) {
        init_gpui(cx);
        let (mut ssh_server, config, control) = remote_config_and_control();
        let before = ssh_server.shell_requests.load(Ordering::SeqCst);
        let registry = ServerSessionRegistry::new();
        let scope = ServerSessionScope {
            registry,
            key: ServerSessionKey {
                workspace_id: "ws-1".into(),
                pane_id: "p-pending".into(),
            },
        };
        if saved_session {
            scope.seed(&ServerSessionIdentity::new(SESSION_ID, "saved"));
        }
        let saved_scope = scope.clone();
        let config_for_pane = config.clone();
        let control_for_pane = control.clone();
        let (pane, cx) = add_pane(cx, move |cx| {
            TerminalPane::new_remote_pending(
                cx,
                "p-pending".into(),
                config_for_pane,
                control_for_pane,
                None,
                "/srv/work".into(),
                Some(scope),
                px(14.0),
                Palette::default(),
                false,
            )
        });
        cx.update(|_window, cx| {
            let pane = pane.read(cx);
            assert!(pane.is_remote());
            assert!(matches!(pane.transport, Transport::PendingRemote { .. }));
        });
        cx.update(|_window, cx| {
            pane.update(cx, |pane, cx| pane.deployment_failed("unavailable", cx));
            assert_eq!(pane.read(cx).connect_error_message(), None);
        });
        wait_for_pane(cx, &pane, "plain SSH shell", |pane| {
            pane.session.is_some() && !pane.connecting
        });
        assert_eq!(ssh_server.shell_requests.load(Ordering::SeqCst), before + 1);
        cx.update(|_window, cx| {
            pane.update(cx, |pane, cx| pane.set_visible(true, cx));
            let session = pane.read(cx).session.clone().unwrap();
            session.write(b"still-usable\r".to_vec());
        });
        // TerminalView consumes the session's one-slot frame mailbox. Check
        // the displayed frame, rather than peeking at the drained mailbox.
        wait_for_frame_tokens(
            cx,
            &pane,
            &['E', 'C', 'H', 'O', 's', 't', 'i', 'l', 'u', 'a', 'b'],
        );
        let attach = snapshot_attach_result(SESSION_ID, session_frame(&[], 1), 1, 1);
        let (client, mut server) =
            crate::runtime::runtime().block_on(start_server(attach, HashMap::new()));
        cx.update(|_window, cx| {
            let original = pane.read(cx).session.clone().unwrap();
            pane.update(cx, |pane, cx| {
                pane.attach_server_backend(Arc::new(client), cx)
            });
            let pane = pane.read(cx);
            assert!(Arc::ptr_eq(pane.session.as_ref().unwrap(), &original));
            assert!(pane.plain_ssh);
            assert!(!pane.is_server_session());
        });
        assert!(
            server.try_next_request().is_err(),
            "deployment must not create or attach a replacement session"
        );
        assert_eq!(saved_scope.get().is_some(), saved_session);
        server.disconnect();
        cx.update(|_window, cx| {
            pane.update(cx, |pane, cx| pane.kill(cx));
        });
        ssh_server.disconnect_all();
    }
}
