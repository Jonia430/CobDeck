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
use cob_session::{ProcessActivity, SessionConfig, SessionHandle, spawn_local};
use cob_ssh::{ShellAnchor, ShellLink, SshConfig, SshControl};
use cob_term_gpui::{
    TerminalCommand, TerminalConfig, TerminalMiddleClickAction, TerminalRightClickAction,
    TerminalSelectionAction, TerminalShortcutResolver, TerminalStyle, TerminalView,
    TerminalViewEvent,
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
            focus_on_ready: false,
            pending_context_menu: None,
            context_menu: None,
            _task: task,
        }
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
        view.update(cx, |view, cx| {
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
                cx.emit(PaneEvent::Changed);
            }
            TerminalViewEvent::Activated => cx.emit(PaneEvent::Activated),
            TerminalViewEvent::Zoom(step) => cx.emit(PaneEvent::Zoom(*step)),
            TerminalViewEvent::ShowContextMenu { x, y, .. } => {
                self.pending_context_menu = Some(gpui_kit::point(px(*x), px(*y)));
            }
            TerminalViewEvent::Exited(code) => {
                let label = match &self.transport {
                    Transport::Remote { config, .. } => config.label(),
                    Transport::Local { .. } => self.title().to_string(),
                };
                log::warn!("1.0 SSH pane {label}: terminal view exited ({code:?})");
                self.exit = Some(*code);
                self.remote_reconnect.reset();
                cx.emit(PaneEvent::Changed);
            }
            TerminalViewEvent::Error => {
                let label = match &self.transport {
                    Transport::Remote { config, .. } => config.label(),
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
        let label = match &self.transport {
            Transport::Remote { config, .. } => config.label(),
            Transport::Local { .. } => self.title().to_string(),
        };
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
                let server_limit =
                    cob_ssh::server_limit_error(&error).map(|limit| limit.detail().to_string());
                let error = format!("{error:#}");
                log::warn!(
                    "1.0 SSH pane {} {label}: reconnect failed: {error}",
                    self.pane_id
                );
                self.connect_error = Some(match server_limit {
                    Some(detail) => tr_args(
                        "SSH 服务端限制：{detail}。关闭不再使用的终端后重试。",
                        &[("detail", detail)],
                    )
                    .into(),
                    None => tr_args("连接失败：{error}", &[("error", error)]).into(),
                });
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
            (Transport::Remote { .. }, Some(session)) => session.shell_name(),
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
        if let Some(session) = self.session.take() {
            session.kill();
        }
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
            Transport::Remote { start_dir, .. } => start_dir.clone().unwrap_or_default(),
        }
    }

    pub fn working_dir(&self) -> Option<PathBuf> {
        self.session
            .as_ref()
            .and_then(|session| session.current_dir())
            .or_else(|| match &self.transport {
                Transport::Local { cwd } => Some(cwd.clone()),
                Transport::Remote { .. } => None,
            })
    }

    pub fn is_remote(&self) -> bool {
        matches!(self.transport, Transport::Remote { .. })
    }

    /// `(user, host, port)` of the remote transport, `None` for a local pane.
    pub fn remote_endpoint(&self) -> Option<(&str, &str, u16)> {
        match &self.transport {
            Transport::Remote { config, .. } => {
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
        if let Some(session) = self.session.take() {
            session.kill();
        }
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
    use super::{RemoteReconnect, TerminalPane, process_means_running, resolved_title};
    use cob_agent::SessionStatus;
    use cob_session::ProcessActivity;
    use gpui_kit::{AppContext as _, SharedString, TestAppContext, px};
    use std::cell::RefCell;
    use std::rc::Rc;
    use std::sync::atomic::Ordering;
    use std::time::Duration;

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
        let (_, cx) = cx.add_window_view(move |window, cx| {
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
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        while server.shell_requests.load(Ordering::SeqCst) < 2
            && std::time::Instant::now() < deadline
        {
            std::thread::sleep(Duration::from_millis(20));
            cx.run_until_parked();
        }
        assert_eq!(
            server.shell_requests.load(Ordering::SeqCst),
            2,
            "the new shell request must stay pending on the hung server"
        );
        pane.update(cx, |pane, cx| {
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
        pane.update(cx, |pane, cx| {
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
        pane.update(cx, |pane, cx| {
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
                assert!(pane.focus_on_ready);
                pane.exit = Some(Some(0));
            });
        });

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
}
