//! Transport and lifecycle adapter for the shared `cob-term-gpui` widget.
//!
//! PTY/SSH creation, remote reconnects, Agent polling and pane status remain
//! application concerns. Keyboard, IME, selection, clipboard, search,
//! scrollback and history suggestions are owned by `cob-term-gpui`.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use cob_agent::{SessionStatus, resolve_registry};
use cob_server_client::Client;
use cob_server_protocol::SessionCreateParams;
use cob_session::{ProcessActivity, SessionConfig, SessionHandle, spawn_local};
use cob_ssh::{ShellAnchor, ShellLink, SshConfig, SshControl};
use cob_term_gpui::{
    ResizePolicy, TerminalCommand, TerminalConfig, TerminalMiddleClickAction,
    TerminalRightClickAction, TerminalSelectionAction, TerminalShortcutResolver, TerminalStyle,
    TerminalView, TerminalViewEvent,
};
use gpui_kit::Focusable as _;
use gpui_kit::component::{
    ActiveTheme as _, Sizable as _,
    button::Button,
    input::{InputEvent, InputState},
    label::Label,
    menu::{PopupMenu, PopupMenuItem},
    v_flex,
};
use gpui_kit::prelude::*;
use gpui_kit::{
    AnyElement, App, Context, DismissEvent, Entity, EventEmitter, FocusHandle, KeyDownEvent,
    Pixels, Point, Render, SharedString, Subscription, Window, anchored, deferred, div, px,
};

use crate::command_history::CommandHistoryStore;
use crate::i18n::{tr, tr_args};
use crate::prefs::{self, Prefs};
use crate::server_session::{
    ServerSessionControl, ServerSessionEnd, ServerSessionRecord, ServerSessionScope,
    spawn_server_session,
};
use crate::ui::agent_prompt::{self, PendingPromptState};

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
        cwd: PathBuf,
    },
    Remote {
        config: SshConfig,
        start_dir: Option<String>,
        control: SshControl,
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
    handle: Arc<SessionHandle>,
    control: Arc<ServerSessionControl>,
    record: ServerSessionRecord,
    /// Client the attached session now uses; updating the transport keeps
    /// later retries off a stale connection.
    client: Arc<Client>,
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
    /// Tells the remote process watcher whether this pane is on screen. Hidden
    /// panes stop their 2-second probe loop; a known background agent keeps a
    /// slow 15-second check so completion can still be noticed.
    remote_visibility: Option<tokio::sync::watch::Sender<bool>>,
    exit: Option<Option<i32>>,
    connecting: bool,
    connect_error: Option<SharedString>,
    finished_unread: bool,
    remote_reconnect: RemoteReconnect,
    /// Invalidates a late connection result after a newer retry or a kill.
    remote_connect_generation: u64,
    /// Dropping or signalling this closes the old Tokio handshake instead of
    /// leaving it alive after the UI entity has moved on.
    remote_connect_cancel: Option<async_channel::Sender<()>>,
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
    /// Selection, in-flight reply and error state of the server prompt bar.
    agent_prompt: PendingPromptState,
    /// Single-line reply input, created lazily once a window is available.
    agent_prompt_input: Option<Entity<InputState>>,
    _agent_prompt_input_sub: Option<Subscription>,
    /// Watches one in-flight `agent.respond` result; dropped on reset.
    _agent_prompt_task: gpui_kit::Task<()>,
    /// Initial SSH shell adopted when a pending pane falls back to SFTP.
    pending_shell: Option<cob_ssh::SshSession>,
    /// The connecting placeholder was focused (or the user clicked retry), so
    /// the terminal view should take keyboard focus once the shell connects,
    /// unless focus has moved to another control in the meantime.
    focus_on_ready: bool,
    pending_context_menu: Option<Point<Pixels>>,
    context_menu: Option<TerminalContextMenu>,
    _task: gpui_kit::Task<()>,
}

impl TerminalPane {
    pub fn new(
        cx: &mut Context<Self>,
        pane_id: String,
        cwd: PathBuf,
        font_size: Pixels,
        palette: cob_term_core::Palette,
        line_timestamps: bool,
    ) -> Self {
        let session = Self::start_session(&cwd, palette);
        let history = CommandHistoryStore::load(prefs::local_history_path());
        let base_title = SharedString::from(session.label().to_string());
        Self::with_session(
            pane_id,
            Transport::Local { cwd },
            session,
            history,
            base_title,
            font_size,
            palette,
            line_timestamps,
            cx,
        )
    }

    pub fn new_remote(
        cx: &mut Context<Self>,
        pane_id: String,
        config: SshConfig,
        control: SshControl,
        start_dir: Option<String>,
        font_size: Pixels,
        palette: cob_term_core::Palette,
        line_timestamps: bool,
    ) -> Self {
        let history = CommandHistoryStore::load(prefs::remote_history_path(
            &config.user,
            &config.host,
            config.port,
        ));
        let transport = Transport::Remote {
            config: config.clone(),
            start_dir,
            control,
        };
        let base_title = SharedString::from("ssh");
        let (visibility_tx, _) = tokio::sync::watch::channel(false);
        let (task, cancel) = Self::start_remote(&pane_id, &transport, palette, 1, cx);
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
            remote_visibility: Some(visibility_tx),
            exit: None,
            connecting: true,
            connect_error: None,
            finished_unread: false,
            remote_reconnect: RemoteReconnect::default(),
            remote_connect_generation: 1,
            remote_connect_cancel: Some(cancel),
            server_control: None,
            server_session: None,
            server_scope: None,
            server_not_found_fallback_used: false,
            agent_prompt: PendingPromptState::default(),
            agent_prompt_input: None,
            _agent_prompt_input_sub: None,
            _agent_prompt_task: cx.spawn(async move |_, _| {}),
            pending_shell: None,
            focus_on_ready: false,
            pending_context_menu: None,
            context_menu: None,
            _task: task,
        }
    }

    /// A remote pane whose workspace backend has not resolved yet. It stays
    /// on the connecting placeholder until the window resolves the backend
    /// and calls [`Self::attach_server_backend`] or
    /// [`Self::attach_sftp_backend`].
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn new_remote_pending(
        cx: &mut Context<Self>,
        pane_id: String,
        config: SshConfig,
        control: SshControl,
        start_dir: Option<String>,
        home: String,
        pending_shell: Option<cob_ssh::SshSession>,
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
        let server_session = scope.as_ref().and_then(ServerSessionScope::get);
        let transport = Transport::PendingRemote {
            config,
            start_dir,
            control,
            home,
        };
        Self {
            pane_id,
            session: None,
            transport,
            view: None,
            _view_subscription: None,
            focus: cx.focus_handle(),
            base_title: SharedString::from("ssh"),
            custom_title: None,
            font_size,
            palette,
            line_timestamps,
            history,
            shortcut: shortcut_resolver(cx),
            visible: false,
            remote_visibility: None,
            exit: None,
            connecting: true,
            connect_error: None,
            finished_unread: false,
            remote_reconnect: RemoteReconnect::default(),
            remote_connect_generation: 1,
            remote_connect_cancel: None,
            server_control: None,
            server_session,
            server_scope: scope,
            server_not_found_fallback_used: false,
            agent_prompt: PendingPromptState::default(),
            agent_prompt_input: None,
            _agent_prompt_input_sub: None,
            _agent_prompt_task: cx.spawn(async move |_, _| {}),
            pending_shell,
            focus_on_ready: false,
            pending_context_menu: None,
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
        let server_session = scope.as_ref().and_then(ServerSessionScope::get);
        let shared_client = Arc::clone(&client);
        let transport = Transport::Server {
            config,
            start_dir,
            control,
            home,
            client: Some(client),
        };
        let mut pane = Self {
            pane_id,
            session: None,
            transport,
            view: None,
            _view_subscription: None,
            focus: cx.focus_handle(),
            base_title: SharedString::from("ssh"),
            custom_title: None,
            font_size,
            palette,
            line_timestamps,
            history,
            shortcut: shortcut_resolver(cx),
            visible: false,
            remote_visibility: None,
            exit: None,
            connecting: true,
            connect_error: None,
            finished_unread: false,
            remote_reconnect: RemoteReconnect::default(),
            remote_connect_generation: 1,
            remote_connect_cancel: None,
            server_control: None,
            server_session,
            server_scope: scope,
            server_not_found_fallback_used: false,
            agent_prompt: PendingPromptState::default(),
            agent_prompt_input: None,
            _agent_prompt_input_sub: None,
            _agent_prompt_task: cx.spawn(async move |_, _| {}),
            pending_shell: None,
            focus_on_ready: false,
            pending_context_menu: None,
            context_menu: None,
            _task: cx.spawn(async move |_, _| {}),
        };
        pane.begin_server_start(Some(shared_client), cx);
        pane
    }

    pub fn from_remote_session(
        cx: &mut Context<Self>,
        pane_id: String,
        config: SshConfig,
        start_dir: Option<String>,
        session: cob_ssh::SshSession,
        font_size: Pixels,
        palette: cob_term_core::Palette,
        line_timestamps: bool,
    ) -> Self {
        let history = CommandHistoryStore::load(prefs::remote_history_path(
            &config.user,
            &config.host,
            config.port,
        ));
        let control = session.control.clone();
        let shell_link = session.link.clone();
        let handle = Arc::new(session.terminal);
        handle.set_palette(palette);
        let (visibility_tx, visibility_rx) = tokio::sync::watch::channel(false);
        Self::spawn_remote_agent_watch(
            handle.clone(),
            control.clone(),
            shell_link,
            Some(visibility_rx),
        );
        let base_title = SharedString::from("ssh");
        if let Some(dir) = start_dir.as_deref().filter(|dir| dir.starts_with('/')) {
            handle.write_text(format!("cd -- {}\r", cob_session::posix_quote(dir)));
        }
        let mut pane = Self::with_session(
            pane_id,
            Transport::Remote {
                config,
                start_dir,
                control,
            },
            handle,
            history,
            base_title,
            font_size,
            palette,
            line_timestamps,
            cx,
        );
        pane.remote_visibility = Some(visibility_tx);
        pane
    }

    fn with_session(
        pane_id: String,
        transport: Transport,
        session: Arc<SessionHandle>,
        history: Arc<CommandHistoryStore>,
        base_title: SharedString,
        font_size: Pixels,
        palette: cob_term_core::Palette,
        line_timestamps: bool,
        cx: &mut Context<Self>,
    ) -> Self {
        let mut this = Self {
            pane_id,
            session: Some(session),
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
            remote_visibility: None,
            exit: None,
            connecting: false,
            connect_error: None,
            finished_unread: false,
            remote_reconnect: RemoteReconnect::default(),
            remote_connect_generation: 0,
            remote_connect_cancel: None,
            server_control: None,
            server_session: None,
            server_scope: None,
            server_not_found_fallback_used: false,
            agent_prompt: PendingPromptState::default(),
            agent_prompt_input: None,
            _agent_prompt_input_sub: None,
            _agent_prompt_task: cx.spawn(async move |_, _| {}),
            pending_shell: None,
            focus_on_ready: false,
            pending_context_menu: None,
            context_menu: None,
            _task: cx.spawn(async move |_, _| {}),
        };
        this.install_view(cx);
        this
    }

    fn start_session(cwd: &std::path::Path, palette: cob_term_core::Palette) -> Arc<SessionHandle> {
        let config = SessionConfig {
            cwd: Some(cwd.to_path_buf()),
            cols: 120,
            rows: 32,
            palette,
            label: String::new(),
            ..Default::default()
        };
        Arc::new(spawn_local(config).expect("failed to start a local shell for the 1.0 workspace"))
    }

    fn install_view(&mut self, cx: &mut Context<Self>) {
        self.reset_agent_prompt(cx);
        let Some(session) = self.session.clone() else {
            return;
        };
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
        .with_padding(4.0)
        .with_line_timestamps(self.line_timestamps)
    }

    fn on_view_event(&mut self, event: &TerminalViewEvent, cx: &mut Context<Self>) {
        match event {
            TerminalViewEvent::MetaChanged => {
                self.sync_finished(cx);
                self.sync_agent_prompt();
                cx.emit(PaneEvent::Changed);
            }
            TerminalViewEvent::Activated => cx.emit(PaneEvent::Activated),
            TerminalViewEvent::Zoom(step) => cx.emit(PaneEvent::Zoom(*step)),
            TerminalViewEvent::ShowContextMenu { x, y, .. } => {
                self.pending_context_menu = Some(gpui_kit::point(px(*x), px(*y)));
            }
            TerminalViewEvent::Exited(code) => {
                let label = match &self.transport {
                    Transport::Remote { config, .. }
                    | Transport::PendingRemote { config, .. }
                    | Transport::Server { config, .. } => config.label(),
                    Transport::Local { .. } => self.title().to_string(),
                };
                log::warn!("1.0 SSH pane {label}: terminal view exited ({code:?})");
                self.exit = Some(*code);
                self.remote_reconnect.reset();
                cx.emit(PaneEvent::Changed);
            }
            TerminalViewEvent::Error => {
                let label = match &self.transport {
                    Transport::Remote { config, .. }
                    | Transport::PendingRemote { config, .. }
                    | Transport::Server { config, .. } => config.label(),
                    Transport::Local { .. } => self.title().to_string(),
                };
                log::warn!("1.0 SSH pane {label}: terminal view reported an error");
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

    fn reset_agent_prompt(&mut self, cx: &mut Context<Self>) {
        self.agent_prompt.reset();
        self.agent_prompt_input = None;
        self._agent_prompt_input_sub = None;
        self._agent_prompt_task = cx.spawn(async move |_, _| {});
    }

    fn drop_agent_prompt_input(&mut self) {
        self.agent_prompt_input = None;
        self._agent_prompt_input_sub = None;
    }

    fn sync_agent_prompt(&mut self) {
        let Some(session) = &self.session else {
            self.agent_prompt.reset();
            self.drop_agent_prompt_input();
            return;
        };
        let pending = session.meta().pending_interactions.clone();
        if self.agent_prompt.sync_queue(&pending).is_none() {
            self.drop_agent_prompt_input();
        }
    }

    fn ensure_agent_prompt_input(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Entity<InputState> {
        if let Some(input) = &self.agent_prompt_input {
            return input.clone();
        }
        let input = cx.new(|cx| InputState::new(window, cx).placeholder(tr("输入回复…")));
        let subscription = cx.subscribe_in(
            &input,
            window,
            |this, _input, event: &InputEvent, _window, cx| match event {
                InputEvent::PressEnter { .. } => this.submit_agent_reply(cx),
                InputEvent::Change => {
                    let current = this.session.as_ref().and_then(|session| {
                        let pending = session.meta().pending_interactions.clone();
                        agent_prompt::current_pending(&pending, this.agent_prompt.selected)
                            .map(|item| item.id.clone())
                    });
                    this.agent_prompt.draft_for = current;
                    cx.notify();
                }
                InputEvent::Focus | InputEvent::Blur => {}
            },
        );
        self.agent_prompt_input = Some(input.clone());
        self._agent_prompt_input_sub = Some(subscription);
        input
    }

    fn step_agent_prompt(&mut self, forward: bool, window: &mut Window, cx: &mut Context<Self>) {
        let pending = self
            .session
            .as_ref()
            .map(|session| session.meta().pending_interactions.clone())
            .unwrap_or_default();
        if pending.is_empty() {
            return;
        }
        let moved = if forward {
            self.agent_prompt.select_next(pending.len())
        } else {
            self.agent_prompt.select_previous(pending.len())
        };
        if !moved {
            return;
        }
        self.agent_prompt.error = None;
        self.agent_prompt.draft_for = pending
            .get(self.agent_prompt.selected)
            .map(|item| item.id.clone());
        if let Some(input) = self.agent_prompt_input.clone() {
            input.update(cx, |state, cx| state.set_value("", window, cx));
        }
        cx.notify();
    }

    fn agent_prompt_escape(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if event.keystroke.key != "escape" {
            return;
        }
        let Some(input) = &self.agent_prompt_input else {
            return;
        };
        if window.focused(cx).as_ref() != Some(&input.focus_handle(cx)) {
            return;
        }
        cx.stop_propagation();
        let target = self.focus_handle(cx);
        window.focus(&target, cx);
    }

    fn submit_agent_reply(&mut self, cx: &mut Context<Self>) {
        if !self.is_server() || self.agent_prompt.is_sending() {
            return;
        }
        let Some(control) = self.server_control.clone() else {
            return;
        };
        let pending = self
            .session
            .as_ref()
            .map(|session| session.meta().pending_interactions.clone())
            .unwrap_or_default();
        let Some(current) = agent_prompt::current_pending(&pending, self.agent_prompt.selected)
        else {
            return;
        };
        let interaction_id = current.id.clone();
        let text = self
            .agent_prompt_input
            .as_ref()
            .map(|input| input.read(cx).value().to_string())
            .unwrap_or_default();
        let Some(input) = agent_prompt::reply_input(&text) else {
            return;
        };
        if !self.agent_prompt.begin_send(&interaction_id) {
            return;
        }
        let generation = self.remote_connect_generation;
        let (tx, rx) = async_channel::bounded(1);
        let reply_id = interaction_id.clone();
        crate::runtime::runtime().spawn(async move {
            let result = control
                .respond_interaction(&reply_id, input)
                .await
                .map(|_| ())
                .map_err(|error| error.to_string());
            let _ = tx.send(result).await;
        });
        self._agent_prompt_task = cx.spawn(async move |this, cx| {
            let Ok(result) = rx.recv().await else {
                return;
            };
            let _ = this.update_in(cx, |this, window, cx| {
                this.finish_agent_reply(generation, &interaction_id, result, window, cx);
            });
        });
        cx.notify();
    }

    fn finish_agent_reply(
        &mut self,
        generation: u64,
        interaction_id: &str,
        result: Result<(), String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.remote_connect_generation != generation
            || !self.is_server()
            || self.server_control.is_none()
        {
            self.agent_prompt.abort_send(interaction_id);
            return;
        }
        let succeeded = result.is_ok();
        if !self.agent_prompt.finish_send(interaction_id, result.err()) {
            return;
        }
        if succeeded && let Some(input) = self.agent_prompt_input.clone() {
            let had_focus = window.focused(cx).as_ref() == Some(&input.focus_handle(cx));
            input.update(cx, |state, cx| state.set_value("", window, cx));
            if had_focus {
                let target = self.focus_handle(cx);
                window.focus(&target, cx);
            }
        }
        cx.notify();
        cx.emit(PaneEvent::Changed);
    }

    fn start_remote(
        pane_id: &str,
        transport: &Transport,
        palette: cob_term_core::Palette,
        generation: u64,
        cx: &mut Context<Self>,
    ) -> (gpui_kit::Task<()>, async_channel::Sender<()>) {
        let Transport::Remote {
            config, control, ..
        } = transport
        else {
            unreachable!("start_remote is only used by a remote pane");
        };
        let config = config.clone();
        let control = control.clone();
        let label = config.label();
        log::info!("1.0 SSH pane {pane_id} {label}: opening shell (generation {generation})");
        let log_pane_id = pane_id.to_string();
        let (tx, rx) = async_channel::bounded(1);
        let (cancel_tx, cancel_rx) = async_channel::bounded(1);
        crate::runtime::runtime().spawn(async move {
            let open = control.open_shell(&config);
            tokio::pin!(open);
            // Do not drop a half-open shell future on cancellation: the SSH
            // channel may already exist on the pool, and the server would only
            // learn about it through CHANNEL_CLOSE. Let the open settle briefly
            // and close the resulting shell instead of leaking a session slot.
            let open_result = tokio::select! {
                _ = cancel_rx.recv() => {
                    log::info!("1.0 SSH pane {log_pane_id} {label}: shell open cancelled");
                    None
                }
                result = tokio::time::timeout(
                    crate::remote::SSH_SHELL_OPEN_TIMEOUT,
                    open.as_mut(),
                ) => Some(result),
            };
            let result = match open_result {
                Some(result) => result,
                None => {
                    match tokio::time::timeout(Duration::from_secs(5), open.as_mut()).await {
                        Ok(Ok(session)) => {
                            session.terminal.kill();
                            log::info!(
                                "1.0 SSH pane {log_pane_id} {label}: cancelled shell closed"
                            );
                        }
                        Ok(Err(error)) => {
                            log::debug!(
                                "1.0 SSH pane {log_pane_id} {label}: cancelled shell open ended: {error:#}"
                            );
                        }
                        Err(_) => {
                            log::warn!(
                                "1.0 SSH pane {log_pane_id} {label}: cancelled shell open did not settle within 5s"
                            );
                        }
                    }
                    return;
                }
            };
            let _ = tx.send(result).await;
        });
        let task = cx.spawn(async move |this, cx| {
            let Ok(result) = rx.recv().await else {
                return;
            };
            let _ = this.update(cx, |this, cx| {
                this.finish_remote(result, palette, generation, cx)
            });
        });
        (task, cancel_tx)
    }

    fn finish_remote(
        &mut self,
        result: Result<Result<cob_ssh::SshSession, anyhow::Error>, tokio::time::error::Elapsed>,
        palette: cob_term_core::Palette,
        generation: u64,
        cx: &mut Context<Self>,
    ) {
        let label = self.remote_label();
        log::info!(
            "1.0 SSH pane {} {label}: shell result arrived (generation {generation})",
            self.pane_id
        );
        if self.remote_connect_generation != generation {
            log::info!(
                "1.0 SSH pane {} {label}: discarded stale shell result (current generation {})",
                self.pane_id,
                self.remote_connect_generation
            );
            if let Ok(Ok(session)) = result {
                session.terminal.kill();
            }
            return;
        }
        self.remote_connect_cancel = None;
        self.connecting = false;
        let session = match result {
            Ok(Ok(session)) => session,
            Ok(Err(error)) => {
                let error = format!("{error:#}");
                log::warn!(
                    "1.0 SSH pane {} {label}: reconnect failed: {error}",
                    self.pane_id
                );
                self.connect_error = Some(tr_args("连接失败：{error}", &[("error", error)]).into());
                self.focus_on_ready = false;
                cx.notify();
                cx.emit(PaneEvent::Changed);
                return;
            }
            Err(_) => {
                log::warn!("1.0 SSH pane {} {label}: reconnect timed out", self.pane_id);
                self.connect_error = Some(tr("连接超时").into());
                self.focus_on_ready = false;
                cx.notify();
                cx.emit(PaneEvent::Changed);
                return;
            }
        };
        self.finish_remote_session(session, palette, cx);
    }

    /// Install an already-open SFTP shell session (initial connect, retry, or
    /// a pending pane's fallback).
    fn finish_remote_session(
        &mut self,
        session: cob_ssh::SshSession,
        palette: cob_term_core::Palette,
        cx: &mut Context<Self>,
    ) {
        let label = self.remote_label();
        let control = session.control.clone();
        let shell_link = session.link.clone();
        let handle = Arc::new(session.terminal);
        handle.set_palette(palette);
        Self::spawn_remote_agent_watch(
            handle.clone(),
            control,
            shell_link,
            self.remote_visibility
                .as_ref()
                .map(|sender| sender.subscribe()),
        );
        self.remote_connect_cancel = None;
        self.connecting = false;
        self.palette = palette;
        self.session = Some(handle.clone());
        self.base_title = SharedString::from("ssh");
        self.connect_error = None;
        self.exit = None;
        self.remote_reconnect.reset();
        if let Transport::Remote {
            start_dir: Some(dir),
            ..
        } = &self.transport
            && dir.starts_with('/')
        {
            handle.write_text(format!("cd -- {}\r", cob_session::posix_quote(dir)));
        }
        log::info!("1.0 SSH pane {} {label}: shell connected", self.pane_id);
        self.install_view(cx);
        cx.notify();
        cx.emit(PaneEvent::Changed);
        if self.focus_on_ready && self.visible {
            cx.emit(PaneEvent::Connected);
        } else {
            self.focus_on_ready = false;
        }
    }

    fn remote_label(&self) -> String {
        match &self.transport {
            Transport::Remote { config, .. }
            | Transport::PendingRemote { config, .. }
            | Transport::Server { config, .. } => config.label(),
            Transport::Local { .. } => self.title().to_string(),
        }
    }

    fn is_server(&self) -> bool {
        matches!(self.transport, Transport::Server { .. })
    }

    /// Whether this pane is backed by an authoritative server session.
    pub(crate) fn is_server_session(&self) -> bool {
        self.is_server()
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
        let Transport::PendingRemote {
            config,
            start_dir,
            control,
            home,
        } = self.transport.clone()
        else {
            return;
        };
        if let Some(shell) = self.pending_shell.take() {
            shell.terminal.kill();
        }
        self.transport = Transport::Server {
            config,
            start_dir,
            control,
            home,
            client: Some(Arc::clone(&client)),
        };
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

    /// Resolve a pending pane's backend to the existing SFTP shell path.
    /// A pane that already retained a server session resumes that session
    /// instead of opening a new shell.
    pub(crate) fn attach_sftp_backend(&mut self, cx: &mut Context<Self>) {
        let Transport::PendingRemote {
            config,
            start_dir,
            control,
            home,
        } = self.transport.clone()
        else {
            return;
        };
        let resume_record = self
            .server_session
            .clone()
            .or_else(|| self.lookup_server_record());
        if let Some(record) = resume_record {
            if let Some(shell) = self.pending_shell.take() {
                shell.terminal.kill();
            }
            self.transport = Transport::Server {
                config,
                start_dir,
                control,
                home,
                client: None,
            };
            self.server_session = Some(record);
            self.server_not_found_fallback_used = false;
            self.remote_connect_generation = self.remote_connect_generation.wrapping_add(1);
            self.connecting = true;
            self.connect_error = None;
            self.begin_server_start(None, cx);
            cx.notify();
            return;
        }
        self.transport = Transport::Remote {
            config,
            start_dir,
            control,
        };
        self.remote_connect_generation = self.remote_connect_generation.wrapping_add(1);
        self.connect_error = None;
        if let Some(session) = self.pending_shell.take() {
            let (visibility_tx, _) = tokio::sync::watch::channel(self.visible);
            self.remote_visibility = Some(visibility_tx);
            self.finish_remote_session(session, self.palette, cx);
        } else {
            self.connecting = true;
            let generation = self.remote_connect_generation;
            let (task, cancel) =
                Self::start_remote(&self.pane_id, &self.transport, self.palette, generation, cx);
            self._task = task;
            self.remote_connect_cancel = Some(cancel);
            cx.notify();
        }
    }

    /// Show a backend-resolution error on a pending pane so the user can
    /// retry instead of staying on the connecting placeholder forever.
    pub(crate) fn backend_failed(&mut self, error: SharedString, cx: &mut Context<Self>) {
        if !matches!(self.transport, Transport::PendingRemote { .. }) || self.session.is_some() {
            return;
        }
        self.remote_connect_generation = self.remote_connect_generation.wrapping_add(1);
        self.connecting = false;
        self.focus_on_ready = false;
        self.connect_error = Some(error);
        cx.notify();
        cx.emit(PaneEvent::Changed);
    }

    fn begin_server_start(&mut self, client: Option<Arc<Client>>, cx: &mut Context<Self>) {
        let Transport::Server {
            config,
            start_dir,
            control,
            home,
            ..
        } = self.transport.clone()
        else {
            return;
        };
        self.reset_agent_prompt(cx);
        let generation = self.remote_connect_generation;
        let record = self.server_session.clone();
        let label = config.label();
        let (tx, rx) = async_channel::bounded(1);
        crate::runtime::runtime().spawn(async move {
            let outcome: Result<ServerStartResult, String> = async {
                let client = match client {
                    Some(client) => client,
                    None => crate::remote_server::connect_server_client(&control, &home)
                        .await
                        .map_err(|error| format!("{error:#}"))?,
                };
                if let Some(record) = record {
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
                    })
                } else {
                    let created = client
                        .session_create(&SessionCreateParams {
                            cwd: start_dir.filter(|dir| dir.starts_with('/')),
                            label: Some(label.clone()),
                            cols: crate::remote::DEFAULT_COLS,
                            rows: crate::remote::DEFAULT_ROWS,
                            scrollback: Some(crate::remote::SCROLLBACK),
                        })
                        .await
                        .map_err(|error| error.to_string())?;
                    let session_id = created.session.session_id;
                    let (handle, control) = spawn_server_session(
                        Arc::clone(&client),
                        session_id.clone(),
                        label.clone(),
                        None,
                    );
                    Ok(ServerStartResult {
                        handle,
                        control: Arc::new(control),
                        record: ServerSessionRecord {
                            session_id,
                            label,
                            resume: None,
                        },
                        client,
                    })
                }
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
        self.remote_connect_cancel = None;
        match outcome {
            Ok(started) => {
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
                if let Transport::Server { client, .. } = &mut self.transport {
                    *client = Some(Arc::clone(&started.client));
                }
                self.session = Some(started.handle.clone());
                let label = self.remote_label();
                log::info!(
                    "1.0 SSH pane {} {label}: server session attached ({})",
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
                    "1.0 SSH pane {} {label}: server session failed: {error}",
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
        self.reset_agent_prompt(cx);
        let label = self.remote_label();
        match end {
            ServerSessionEnd::Exited { code } => {
                log::info!(
                    "1.0 SSH pane {} {label}: server session exited ({code:?})",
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
                    "1.0 SSH pane {} {label}: server session detached",
                    self.pane_id
                );
                self.finish_ended_server_session(cx);
            }
            ServerSessionEnd::Closed => {
                log::info!(
                    "1.0 SSH pane {} {label}: server session closed",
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
                            "1.0 SSH pane {} {label}: server session missing; creating a replacement",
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
                        self.remote_connect_cancel = None;
                        self.connect_error = None;
                        self.remote_connect_generation =
                            self.remote_connect_generation.wrapping_add(1);
                        let shared_client = match &self.transport {
                            Transport::Server { client, .. } => {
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
                    "1.0 SSH pane {} {label}: server session disconnected: {message}",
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
                self.remote_connect_cancel = None;
                self.connect_error =
                    Some(tr_args("连接失败：{error}", &[("error", message)]).into());
                cx.notify();
                cx.emit(PaneEvent::Changed);
            }
        }
    }

    fn finish_ended_server_session(&mut self, cx: &mut Context<Self>) {
        self.reset_agent_prompt(cx);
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
        self.remote_connect_cancel = None;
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
    #[cfg_attr(not(test), allow(dead_code))]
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
        self.reset_agent_prompt(cx);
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
                    log::warn!("1.0 SSH pane {pane_id}: close session failed: {error}");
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
        if let Some(session) = self.session.take() {
            session.kill();
        }
        self.reset_agent_prompt(cx);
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

    fn spawn_remote_agent_watch(
        session: Arc<SessionHandle>,
        control: SshControl,
        shell_link: ShellLink,
        mut visibility: Option<tokio::sync::watch::Receiver<bool>>,
    ) {
        let weak = Arc::downgrade(&session);
        drop(session);
        let registry = resolve_registry(&[], &[]);
        crate::runtime::runtime().spawn(async move {
            let mut anchor: Option<ShellAnchor> = None;
            let mut announced = None;
            let mut versions: HashMap<(String, u32, Option<String>), Option<String>> =
                HashMap::new();
            let mut visible = visibility.as_ref().is_none_or(|rx| *rx.borrow());
            let mut busy = false;
            // Run one immediate snapshot to learn the shell identity even if
            // this pane starts hidden; later hidden/idle panes stay quiet.
            let mut force_probe = true;
            loop {
                let Some(handle) = weak.upgrade() else {
                    break;
                };
                if handle.meta().exit_code.is_some() || !control.is_connected().await {
                    break;
                }
                drop(handle);
                if !visible && !busy && !force_probe {
                    match visibility.as_mut() {
                        Some(rx) => match rx.changed().await {
                            Ok(()) => {
                                visible = *rx.borrow();
                                force_probe = true;
                                continue;
                            }
                            Err(_) => break,
                        },
                        None => {
                            visible = true;
                            force_probe = true;
                            continue;
                        }
                    }
                }
                let mut observation = control
                    .probe_processes_for_shell(
                        &shell_link,
                        anchor.as_ref(),
                        &registry,
                        Duration::from_secs(4),
                        512 * 1024,
                    )
                    .await;
                if observation.is_none() && anchor.is_some() {
                    let fresh = control
                        .probe_processes_for_shell(
                            &shell_link,
                            None,
                            &registry,
                            Duration::from_secs(4),
                            512 * 1024,
                        )
                        .await;
                    if let Some(fresh) = fresh {
                        // The anchored shell disappeared (for example a nested
                        // shell exited, or the first snapshot caught a
                        // transient subshell). Re-learn on this connection.
                        anchor = None;
                        observation = Some(fresh);
                        log::debug!(
                            "ssh pane: anchored process probe failed; re-learning shell identity"
                        );
                    }
                }
                if let Some(observation) = observation {
                    if let Some(identity) = observation.anchor_identity.clone() {
                        let next = ShellAnchor::from(identity);
                        if anchor.as_ref() != Some(&next) {
                            log::debug!(
                                "ssh pane: promoted shell anchor from process snapshot (pid {})",
                                next.pid
                            );
                            anchor = Some(next);
                        }
                    }
                    let Some(handle) = weak.upgrade() else {
                        break;
                    };
                    if let Some(processes) = observation.running_processes {
                        handle.observe_process_activity(ProcessActivity::observed(processes));
                    }
                    busy = observation.agent.is_some()
                        || observation.running_processes.is_some_and(|count| count > 0);
                    if let Some(mut found) = observation.agent {
                        if announced.as_deref() != Some(found.agent.id.as_str()) {
                            log::debug!(
                                "ssh pane: agent {} attributed from remote process {} (pid {})",
                                found.agent.id,
                                found.name,
                                found.pid
                            );
                        }
                        announced = Some(found.agent.id.clone());
                        let version_key =
                            (found.agent.id.clone(), found.pid, found.started_at.clone());
                        if let Some(Some(version)) = versions.get(&version_key) {
                            found.agent.version = Some(version.clone());
                        }
                        handle.set_agent_from_process(Some(found.agent.clone()));
                        if let std::collections::hash_map::Entry::Vacant(entry) =
                            versions.entry(version_key)
                        {
                            let version = control
                                .probe_agent_version(
                                    &found.agent.command,
                                    Duration::from_secs(4),
                                    64 * 1024,
                                )
                                .await;
                            entry.insert(version.clone());
                            if version.is_some()
                                && let Some(handle) = weak.upgrade()
                            {
                                found.agent.version = version;
                                handle.set_agent_from_process(Some(found.agent));
                            }
                        }
                    } else {
                        announced = None;
                        handle.set_agent_from_process(None);
                    }
                    if let Some(shell) = observation.shell_identity.as_ref() {
                        if !shell.name.is_empty() {
                            handle.report_shell_name(shell.name.clone());
                        }
                        // Current-directory probes only matter while the pane
                        // is on screen; hidden panes refresh on next activation.
                        if visible
                            && let Some(cwd) = control
                                .shell_cwd_for_pid(shell, Duration::from_secs(4), 4096)
                                .await
                        {
                            handle.report_cwd(PathBuf::from(cwd));
                        }
                    }
                }
                force_probe = false;
                // Keep the 2-second cadence whenever the pane is visible or
                // has a live agent/foreground process, so hidden agents notify
                // promptly. Idle hidden panes stop probing until shown again.
                let interval = if visible || busy {
                    Some(Duration::from_secs(2))
                } else {
                    None
                };
                match (visibility.as_mut(), interval) {
                    (Some(rx), Some(interval)) => {
                        tokio::select! {
                            _ = tokio::time::sleep(interval) => {}
                            changed = rx.changed() => {
                                if changed.is_err() {
                                    break;
                                }
                                visible = *rx.borrow();
                                force_probe = true;
                            }
                        }
                    }
                    (None, Some(interval)) => {
                        tokio::time::sleep(interval).await;
                    }
                    (Some(_), None) => {
                        // The next iteration blocks on `visibility.changed()`.
                    }
                    (None, None) => {
                        visible = true;
                        force_probe = true;
                    }
                }
            }
        });
    }

    pub fn title(&self) -> SharedString {
        let remote_shell = match (&self.transport, &self.session) {
            (Transport::Remote { .. } | Transport::Server { .. }, Some(session)) => {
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

    pub fn kill(&mut self, cx: &mut Context<Self>) {
        log::info!("1.0 SSH pane {}: kill", self.pane_id);
        self.remote_connect_generation = self.remote_connect_generation.wrapping_add(1);
        if let Some(cancel) = self.remote_connect_cancel.take() {
            let _ = cancel.try_send(());
        }
        // Capture the latest resume state before dropping the handle; a
        // projection handle's Kill only detaches the remote session.
        self.capture_server_session_state();
        if let Some(session) = self.session.take() {
            session.kill();
        }
        self.reset_agent_prompt(cx);
        self.server_control = None;
        self.pending_shell = None;
        self.view = None;
        self._view_subscription = None;
        // Dropping the visibility sender wakes a hidden remote watcher out of
        // `changed()` immediately instead of leaving its task alive.
        self.remote_visibility = None;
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
    /// Refresh a local process tree at the moment of the close so a script
    /// started within the watcher's polling interval is not missed. SSH panes
    /// use their latest asynchronous probe result; if that probe could not
    /// observe the remote process table, an active Agent status is the
    /// conservative fallback.
    pub fn has_running_process(&self) -> bool {
        let Some(session) = &self.session else {
            return false;
        };
        let activity = session.refresh_process_activity();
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
        log::info!("1.0 SSH pane {}: visible={visible}", self.pane_id);
        self.visible = visible;
        if let Some(visibility) = &self.remote_visibility {
            visibility.send_replace(visible);
        }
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
                        "1.0 SSH pane {pane_id}: frame refresh pulled={pulled} before={before} after={after}"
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

    pub fn cwd_display(&self) -> String {
        match &self.transport {
            Transport::Local { cwd } => cwd.display().to_string(),
            Transport::Remote { start_dir, .. }
            | Transport::PendingRemote { start_dir, .. }
            | Transport::Server { start_dir, .. } => start_dir.clone().unwrap_or_default(),
        }
    }

    pub fn working_dir(&self) -> Option<PathBuf> {
        self.session
            .as_ref()
            .and_then(|session| session.current_dir())
            .or_else(|| match &self.transport {
                Transport::Local { cwd } => Some(cwd.clone()),
                Transport::Remote { .. }
                | Transport::PendingRemote { .. }
                | Transport::Server { .. } => None,
            })
    }

    pub fn is_remote(&self) -> bool {
        matches!(
            self.transport,
            Transport::Remote { .. } | Transport::PendingRemote { .. } | Transport::Server { .. }
        )
    }

    /// `(user, host, port)` of the remote transport, `None` for a local pane.
    pub fn remote_endpoint(&self) -> Option<(&str, &str, u16)> {
        match &self.transport {
            Transport::Remote { config, .. }
            | Transport::PendingRemote { config, .. }
            | Transport::Server { config, .. } => {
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

    pub fn write_text(&self, text: &str) {
        if !text.is_empty()
            && let Some(session) = &self.session
        {
            session.write_text(text.to_string());
        }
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
    #[cfg(test)]
    pub fn is_connected(&self) -> bool {
        self.session.is_some() && !self.connecting
    }

    #[cfg(test)]
    pub fn is_connecting(&self) -> bool {
        self.connecting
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

    pub fn set_style(
        &mut self,
        font_size: Pixels,
        palette: cob_term_core::Palette,
        cx: &mut Context<Self>,
    ) {
        self.font_size = font_size;
        self.palette = palette;
        self.shortcut = shortcut_resolver(cx);
        if let Some(view) = &self.view {
            view.update(cx, |view, cx| view.set_shortcut(self.shortcut.clone(), cx));
        }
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
        self.restart(cx);
    }

    fn restart(&mut self, cx: &mut Context<Self>) {
        if let Some(cancel) = self.remote_connect_cancel.take() {
            let _ = cancel.try_send(());
        }
        // Preserve the latest resume state before dropping the old control.
        // A retry attaches the same server session on a fresh client instead
        // of creating a replacement session.
        self.capture_server_session_state();
        self.server_not_found_fallback_used = false;
        let server_record = self
            .server_session
            .clone()
            .or_else(|| self.lookup_server_record());
        if let Some(session) = self.session.take() {
            session.kill();
        }
        self.reset_agent_prompt(cx);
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
            Transport::Local { cwd } => {
                let session = Self::start_session(&cwd, self.palette);
                self.base_title = SharedString::from(session.label().to_string());
                self.session = Some(session);
                self.connecting = false;
                self.install_view(cx);
            }
            Transport::PendingRemote { control, .. } => {
                self.remote_connect_generation = self.remote_connect_generation.wrapping_add(1);
                self.connecting = true;
                self.focus_on_ready = true;
                self.connect_error = None;
                self.remote_connect_cancel = None;
                self._task = cx.spawn(async move |_, _| {});
                if control.is_connected_now() {
                    cx.emit(PaneEvent::BackendRetryRequested);
                } else {
                    cx.emit(PaneEvent::ReconnectRequested);
                }
            }
            Transport::Remote { control, .. } if !control.is_connected_now() => {
                // Retrying against the same dead control can never succeed;
                // ask the window to run the host reconnect path instead.
                self.remote_connect_generation = self.remote_connect_generation.wrapping_add(1);
                self.connecting = true;
                self.focus_on_ready = true;
                self.connect_error = None;
                self.remote_connect_cancel = None;
                self._task = cx.spawn(async move |_, _| {});
                cx.emit(PaneEvent::ReconnectRequested);
            }
            Transport::Remote { .. } => {
                self.remote_connect_generation = self.remote_connect_generation.wrapping_add(1);
                self.connecting = true;
                self.focus_on_ready = true;
                let (task, cancel) = Self::start_remote(
                    &self.pane_id,
                    &self.transport,
                    self.palette,
                    self.remote_connect_generation,
                    cx,
                );
                self._task = task;
                self.remote_connect_cancel = Some(cancel);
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
                    self.remote_connect_cancel = None;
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
            .item(
                PopupMenuItem::new(tr("查找")).on_click(move |_, window, cx| {
                    search_view.update(cx, |view, cx| view.show_search(window, cx));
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
        let agent_meta = self.session.as_ref().map(|session| session.meta());
        let is_server = self.is_server();
        let has_server_control = self.server_control.is_some();
        let show_agent_prompt = agent_meta.as_ref().is_some_and(|meta| {
            agent_prompt::should_show_prompt_bar(
                is_server,
                has_server_control,
                &meta.pending_interactions,
                &meta.program_status,
            )
        });
        let prompt_input = if show_agent_prompt
            && agent_meta
                .as_ref()
                .is_some_and(|meta| !meta.pending_interactions.is_empty())
        {
            Some(self.ensure_agent_prompt_input(window, cx))
        } else {
            None
        };
        let agent_prompt_bar = if show_agent_prompt {
            let meta = agent_meta.as_ref().expect("agent metadata checked");
            let can_send = prompt_input
                .as_ref()
                .is_some_and(|input| !input.read(cx).value().trim().is_empty());
            let bar = agent_prompt::PromptBarView {
                pending: &meta.pending_interactions,
                selected: self.agent_prompt.selected,
                input: prompt_input.as_ref(),
                can_send,
                sending: self.agent_prompt.is_sending(),
                error: self.agent_prompt.error.as_deref(),
                program_status: &meta.program_status,
            };
            let actions = agent_prompt::PromptBarActions {
                previous: cx.listener(|this, _: &gpui_kit::ClickEvent, window, cx| {
                    this.step_agent_prompt(false, window, cx)
                }),
                next: cx.listener(|this, _: &gpui_kit::ClickEvent, window, cx| {
                    this.step_agent_prompt(true, window, cx)
                }),
                send: cx.listener(|this, _: &gpui_kit::ClickEvent, _window, cx| {
                    this.submit_agent_reply(cx)
                }),
                escape: cx.listener(|this, event: &KeyDownEvent, window, cx| {
                    this.agent_prompt_escape(event, window, cx)
                }),
            };
            Some(agent_prompt::render_prompt_bar(bar, actions, cx))
        } else {
            None
        };
        let bottom_overlay = remote_ended || agent_prompt_bar.is_some();
        div()
            .size_full()
            .relative()
            .child(view)
            .children(context_menu)
            .children(bottom_overlay.then(|| {
                v_flex()
                    .absolute()
                    .left_0()
                    .right_0()
                    .bottom_0()
                    .children(remote_ended.then(|| {
                        v_flex()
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
                    .children(agent_prompt_bar)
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
            AgentScript, SESSION_ID, TestServer, assert_frame_eq, delta_between, delta_message,
            event_message, session_frame, session_info, snapshot_attach_result, start_server,
            start_server_with_agent, start_server_with_attach_script, start_server_with_create,
        },
    };
    use cob_agent::SessionStatus;
    use cob_server_protocol::{
        AgentRespondParams, ErrorCode, METHOD_AGENT_RESPOND, METHOD_AGENT_SNAPSHOT,
        METHOD_SESSION_ACK, METHOD_SESSION_ATTACH, METHOD_SESSION_CLOSE, METHOD_SESSION_CREATE,
        METHOD_SESSION_DETACH, METHOD_SESSION_INPUT, METHOD_SESSION_RESIZE, ProtocolError,
        SessionAckParams, SessionAttachMode, SessionAttachParams, SessionAttachResult,
        SessionCreateParams, SessionDetachParams, SessionEventDto, SessionInput,
        SessionInputParams, SessionResizeParams, TerminalDeltaEnvelope,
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

    #[gpui_kit::test]
    fn dead_control_retry_requests_host_reconnect_and_cancel_returns_to_retry(
        cx: &mut TestAppContext,
    ) {
        cx.update(|cx| {
            gpui_kit::init(cx);
            crate::prefs::install(cx);
        });
        cx.executor().allow_parking();
        let (mut server, initial) = crate::runtime::runtime().block_on(async {
            let server = cob_ssh::test_support::TestSshServer::start()
                .await
                .expect("test server");
            let session = server.connect().await.expect("initial shell");
            (server, session)
        });
        let control = initial.control.clone();
        let pane_control = control.clone();
        let config = server.config.clone();
        initial.terminal.kill();
        // Keep the transport alive but leave the new shell request pending so
        // the pane remains in its connecting state.
        server.hang_shells.store(true, Ordering::SeqCst);
        let slot = Rc::new(RefCell::new(None));
        let slot_for_view = slot.clone();
        // `add_window` does not park GPUI's executor, so the shell result
        // stays pending until this test deliberately pumps it.
        let window = cx.add_window(move |window, cx| {
            let pane = cx.new(|cx| {
                TerminalPane::new_remote(
                    cx,
                    "p1".to_string(),
                    config.clone(),
                    pane_control.clone(),
                    None,
                    px(14.0),
                    cob_term_core::Palette::default(),
                    false,
                )
            });
            *slot_for_view.borrow_mut() = Some(pane.clone());
            gpui_kit::base::Root::new(pane, window, cx)
        });
        let pane = slot.borrow_mut().take().expect("pane entity");
        let mut cx = gpui_kit::VisualTestContext::from_window(*window, cx);
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        // `open_shell` returns after sending the shell request, not after the
        // server answers. Do not park the GPUI executor here, so the connect
        // result stays pending and the pane remains in its connecting state.
        while server.shell_requests.load(Ordering::SeqCst) < 2
            && std::time::Instant::now() < deadline
        {
            std::thread::sleep(Duration::from_millis(20));
        }
        assert_eq!(
            server.shell_requests.load(Ordering::SeqCst),
            2,
            "the new shell request must stay pending on the hung server"
        );
        pane.update(&mut cx, |pane, cx| {
            assert!(pane.connecting);
            pane.reconnect_aborted(Some("连接失败".into()), cx);
            assert!(
                !pane.connecting,
                "cancel/failure must restore the retry state"
            );
            assert_eq!(pane.connect_error.as_deref(), Some("连接失败"));
        });
        cx.update(|window, cx| {
            pane.update(cx, |pane, cx| {
                pane.grab_focus(window, cx);
                assert!(
                    !pane.take_connect_focus(window, cx),
                    "an error placeholder must not arm connect focus"
                );
            });
        });

        // With the pool closed, retry must request a host reconnect rather
        // than opening another shell on the dead control.
        let requests_before = server.shell_requests.load(Ordering::SeqCst);
        crate::runtime::runtime().block_on(control.shutdown());
        pane.update(&mut cx, |pane, cx| {
            pane.restart(cx);
            assert!(pane.connecting);
            assert!(pane.session.is_none());
        });
        std::thread::sleep(Duration::from_millis(100));
        cx.run_until_parked();
        assert_eq!(
            server.shell_requests.load(Ordering::SeqCst),
            requests_before,
            "retry against a dead control must not open a shell on it"
        );
        pane.update(&mut cx, |pane, cx| {
            pane.reconnect_aborted(None, cx);
            assert!(!pane.connecting);
        });
        server.disconnect_all();
    }

    #[gpui_kit::test]
    fn enter_reconnect_accepts_lost_focus_after_the_old_view_is_dropped(cx: &mut TestAppContext) {
        cx.update(|cx| {
            gpui_kit::init(cx);
            crate::prefs::install(cx);
        });
        cx.executor().allow_parking();
        let (mut server, initial) = crate::runtime::runtime().block_on(async {
            let server = cob_ssh::test_support::TestSshServer::start()
                .await
                .expect("test server");
            let session = server.connect().await.expect("initial shell");
            (server, session)
        });
        let control = initial.control.clone();
        let config = server.config.clone();
        initial.terminal.kill();
        let slot = Rc::new(RefCell::new(None));
        let slot_for_view = slot.clone();
        let (_, cx) = cx.add_window_view(move |window, cx| {
            let pane = cx.new(|cx| {
                TerminalPane::new_remote(
                    cx,
                    "p1".to_string(),
                    config.clone(),
                    control.clone(),
                    None,
                    px(14.0),
                    cob_term_core::Palette::default(),
                    false,
                )
            });
            *slot_for_view.borrow_mut() = Some(pane.clone());
            gpui_kit::base::Root::new(pane, window, cx)
        });
        let pane = slot.borrow_mut().take().expect("pane entity");
        let wait_connected = |cx: &mut gpui_kit::VisualTestContext| -> bool {
            let deadline = std::time::Instant::now() + Duration::from_secs(10);
            loop {
                cx.run_until_parked();
                let connected = cx.update(|_window, cx| {
                    pane.update(cx, |pane, _| pane.session.is_some() && !pane.connecting)
                });
                if connected || std::time::Instant::now() >= deadline {
                    return connected;
                }
                std::thread::sleep(Duration::from_millis(20));
            }
        };
        assert!(wait_connected(cx), "the remote shell did not connect");
        cx.update(|window, cx| {
            pane.update(cx, |pane, cx| {
                pane.set_visible(true, cx);
                pane.grab_focus(window, cx);
                let focus = pane.focus_handle(cx);
                assert_eq!(window.focused(cx), Some(focus));
                assert!(
                    !pane.focus_on_ready,
                    "a connected terminal does not arm connect focus"
                );
                pane.exit = Some(Some(0));
            });
        });
        // `set_visible(true)` schedules a short frame refresh that keeps a
        // clone of the current terminal view alive. Advance the test clock
        // past it so the reconnect really drops the old view and clears its
        // focus handle.
        cx.executor().advance_clock(Duration::from_millis(60));
        cx.run_until_parked();

        // First Enter arms the confirm prompt; the second restarts the pane
        // and destroys the old terminal view.
        cx.update(|_window, cx| {
            pane.update(cx, |pane, cx| pane.handle_remote_reconnect_enter(cx));
        });
        std::thread::sleep(Duration::from_millis(35));
        cx.update(|_window, cx| {
            pane.update(cx, |pane, cx| pane.handle_remote_reconnect_enter(cx));
        });
        assert!(wait_connected(cx), "the reconnected shell did not connect");
        cx.update(|window, cx| {
            pane.update(cx, |pane, cx| {
                assert_eq!(
                    window.focused(cx),
                    None,
                    "dropping the old view must clear its focus handle"
                );
                assert!(pane.focus_on_ready);
                assert!(
                    pane.take_connect_focus(window, cx),
                    "losing the old focus handle must still hand focus to the new view"
                );
                pane.grab_focus(window, cx);
                let focus = pane.focus_handle(cx);
                assert_eq!(window.focused(cx), Some(focus));
            });
        });
        server.disconnect_all();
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
            let session = server.connect().await.expect("initial shell");
            (server, session)
        });
        let config = server.config.clone();
        let control = session.control.clone();
        // Wait for the initial shell request to be counted so tests that
        // compare shell counts start from a settled baseline.
        let deadline = Instant::now() + Duration::from_secs(5);
        while server.shell_requests.load(Ordering::SeqCst) == 0 && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(
            server.shell_requests.load(Ordering::SeqCst) > 0,
            "test SSH server did not accept the initial shell request"
        );
        session.terminal.kill();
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

        cx.update(|_window, cx| {
            pane.update(cx, |pane, _| {
                let session = pane.session.as_ref().expect("session");
                session.write(b"a");
                session.write(b"b");
                session.write_text("t");
                session.paste("p");
                session.write_pointer(b"q");
            });
        });
        for expected in [
            SessionInput::bytes(b"a"),
            SessionInput::bytes(b"b"),
            SessionInput::text("t"),
            SessionInput::paste("p"),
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
    fn pending_remote_pane_falls_back_to_sftp_shell(cx: &mut TestAppContext) {
        init_gpui(cx);
        let (mut ssh_server, config, control) = remote_config_and_control();
        let before = ssh_server.shell_requests.load(Ordering::SeqCst);
        let registry = ServerSessionRegistry::new();
        let scope = ServerSessionScope {
            registry,
            key: ServerSessionKey {
                workspace_id: "ws-1".into(),
                pane_id: "p-sftp".into(),
            },
        };
        let config_for_pane = config.clone();
        let control_for_pane = control.clone();
        let (pane, cx) = add_pane(cx, move |cx| {
            TerminalPane::new_remote_pending(
                cx,
                "p-sftp".into(),
                config_for_pane,
                control_for_pane,
                None,
                "/srv/work".into(),
                None,
                Some(scope),
                px(14.0),
                Palette::default(),
                false,
            )
        });
        cx.update(|_window, cx| {
            let pane = pane.read(cx);
            assert!(pane.connecting);
            assert!(pane.session.is_none());
            assert!(pane.is_remote());
            assert!(matches!(pane.transport, Transport::PendingRemote { .. }));
        });
        assert_eq!(
            ssh_server.shell_requests.load(Ordering::SeqCst),
            before,
            "a pane must not open a shell before its backend resolves"
        );

        cx.update(|_window, cx| {
            pane.update(cx, |pane, cx| pane.attach_sftp_backend(cx));
        });
        wait_for_pane(cx, &pane, "sftp shell connected", |pane| {
            pane.is_connected() && pane.view.is_some()
        });
        assert_eq!(ssh_server.shell_requests.load(Ordering::SeqCst), before + 1);
        cx.update(|_window, cx| {
            let pane = pane.read(cx);
            assert!(matches!(pane.transport, Transport::Remote { .. }));
            assert!(pane.server_session.is_none());
            assert_eq!(
                pane.view.as_ref().expect("view").read(cx).resize_policy(),
                ResizePolicy::Auto,
                "SFTP shells keep automatic pane resizing"
            );
        });
        cx.update(|_window, cx| {
            pane.update(cx, |pane, cx| pane.kill(cx));
        });
        ssh_server.disconnect_all();
    }

    #[gpui_kit::test]
    fn server_pane_prompt_bar_shows_pending_interaction_and_sends_reply(cx: &mut TestAppContext) {
        init_gpui(cx);
        let (mut ssh_server, config, control) = remote_config_and_control();
        let frame0 = session_frame(&[(0, 'P')], 10);
        let attach_result = snapshot_attach_result(SESSION_ID, frame0, 5, 3);
        let baseline = serde_json::json!({
            "session_id": SESSION_ID,
            "seq": 1,
            "status": "blocked",
            "agent": { "id": "claude", "version": "2.1.0" },
            "task": "approve edit",
            "running": true,
            "pending": [
                { "id": "p-1", "kind": "permission", "prompt": "Allow edit?", "created_seq": 1 }
            ]
        });
        let after = serde_json::json!({
            "session_id": SESSION_ID,
            "seq": 2,
            "status": "working",
            "agent": { "id": "claude", "version": "2.1.0" },
            "running": true
        });
        let script =
            AgentScript::snapshot(baseline).with_respond(serde_json::json!({ "snapshot": after }));
        let (client, mut server) = crate::runtime::runtime().block_on(start_server_with_agent(
            attach_result,
            HashMap::new(),
            script,
        ));
        let registry = ServerSessionRegistry::new();
        let scope = ServerSessionScope {
            registry,
            key: ServerSessionKey {
                workspace_id: "ws-1".into(),
                pane_id: "p-prompt".into(),
            },
        };
        let control_for_pane = control.clone();
        let (pane, cx) = add_pane(cx, move |cx| {
            TerminalPane::new_server(
                cx,
                "p-prompt".into(),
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
        let _: cob_server_protocol::AgentSnapshotParams =
            serde_json::from_value(wait_request(&mut server, METHOD_AGENT_SNAPSHOT, cx))
                .expect("agent.snapshot params");
        wait_for_pane(cx, &pane, "pending interaction projection", |pane| {
            pane.session
                .as_ref()
                .is_some_and(|session| session.meta().pending_interactions.len() == 1)
                && pane.server_control.is_some()
                && pane.view.is_some()
        });

        cx.run_until_parked();
        cx.update(|window, cx| window.draw(cx).clear(cx));
        assert!(
            cx.debug_bounds("v1-agent-prompt-bar").is_some(),
            "a pending interaction must render the prompt bar"
        );

        cx.update(|window, cx| {
            pane.update(cx, |pane, cx| {
                let input = pane
                    .agent_prompt_input
                    .clone()
                    .expect("prompt input created on render");
                input.update(cx, |state, cx| {
                    state.set_value("yes", window, cx);
                    state.focus(window, cx);
                });
                cx.notify();
            });
        });
        cx.run_until_parked();
        cx.update(|window, cx| window.draw(cx).clear(cx));
        cx.simulate_keystrokes("enter");
        let respond: AgentRespondParams =
            serde_json::from_value(wait_request(&mut server, METHOD_AGENT_RESPOND, cx))
                .expect("agent.respond params");
        assert_eq!(respond.session_id, SESSION_ID);
        assert_eq!(respond.interaction_id, "p-1");
        assert_eq!(respond.input, SessionInput::text("yes\r"));
        wait_for_pane(cx, &pane, "reply settled", |pane| {
            !pane.agent_prompt.is_sending()
        });
        cx.update(|_window, cx| {
            let pane = pane.read(cx);
            let input = pane
                .agent_prompt_input
                .as_ref()
                .expect("prompt input stays mounted");
            assert_eq!(input.read(cx).value().as_ref(), "");
            assert!(pane.agent_prompt.error.is_none());
        });

        server.disconnect();
        ssh_server.disconnect_all();
        wait_for_pane(cx, &pane, "server pane disconnected", |pane| {
            pane.session.is_none() && pane.server_control.is_none()
        });
        cx.run_until_parked();
        cx.update(|window, cx| window.draw(cx).clear(cx));
        assert!(
            cx.debug_bounds("v1-agent-prompt-bar").is_none(),
            "the prompt bar must disappear once the server session ends"
        );
    }
}
