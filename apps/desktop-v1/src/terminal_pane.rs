//! One real shell — local PTY or SSH channel — rendered through the shared
//! `cob-terminal-ui` element. The pane owns the session handle, consumes
//! immutable frames, and routes keyboard, IME, wheel and clipboard input to
//! the session actor.
//!
//! A remote pane opens its own SSH connection (one connection, one login
//! shell) and shows a connecting state until `cob-ssh` attaches the stream
//! session. The window's control connection is only used for SFTP and GitHub;
//! keeping the shells separate is what lets agent probing see its own login
//! shell.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;
use std::time::{Duration, Instant};

use cob_agent::{SessionStatus, resolve_registry};
use cob_session::{ProcessActivity, SessionConfig, SessionEvent, SessionHandle, spawn_local};
use cob_ssh::{SshConfig, SshControl};
use cob_term::{
    Frame, Key, Modifiers, MouseButton as TermMouseButton, MouseKind, SearchMatch, encode_key,
    encode_mouse,
};
use cob_terminal_ui::{
    ScrollbarBase, Selection, TerminalElement, TerminalPaintCache, caret_move,
    copyable_selection_text, grid_size, line_bounds, link_at, match_scroll_offset, metrics,
    pane_is_measurable, scrollbar_hit, scrollbar_offset, scrollbar_thumb, selected_text,
    selection_for_match, word_bounds,
};
use gpui_kit::component::{
    ActiveTheme as _, Disableable as _, Sizable as _,
    button::{Button, ButtonVariants as _},
    label::Label,
    v_flex,
};
use gpui_kit::prelude::*;
use gpui_kit::{
    AnyElement, App, Bounds, ClipboardItem, Context, CursorStyle, DispatchPhase,
    ElementInputHandler, EntityInputHandler, EventEmitter, FocusHandle, Font, KeyDownEvent,
    MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent, Pixels, Point, Render, ScrollDelta,
    ScrollEvent, SharedString, UTF16Selection, Window, WindowId, canvas, div, px, relative,
};

use crate::i18n::{tr, tr_args};

/// Signal to the shell: the pane's title/status changed, the process exited,
/// or an agent turn finished while the pane was not being looked at.
#[derive(Clone, Debug, PartialEq)]
pub enum PaneEvent {
    Changed,
    Activated,
    /// The tracker raised `finished_unread` for this pane. The shell decides
    /// whether to notify: a visible pane is already being read.
    Finished {
        agent: SharedString,
    },
    /// Ctrl+wheel: a per-window terminal zoom step (+1 in, -1 out).
    Zoom(i32),
}

/// The snapshot the shell uses for status dots.
#[derive(Clone, Debug)]
pub struct PaneStatus {
    pub status: SessionStatus,
    /// The agent's display name; `None` for a bare shell.
    pub agent: Option<SharedString>,
    pub finished_unread: bool,
    /// The process ended (normal exit or error).
    pub exited: bool,
    /// The pane is on screen, so a finished result is being read.
    pub visible: bool,
}

impl EventEmitter<PaneEvent> for TerminalPane {}

/// The theme's terminal inset and scrollbar band, shared by painting and
/// pointer hit testing so the two cannot disagree.
const TERMINAL_PADDING: f32 = 4.0;
const SCROLLBAR_WIDTH: f32 = 8.0;
const CURSOR_BLINK: Duration = Duration::from_millis(600);

/// Keeps the focus/activation listeners alive; dropping them removes the
/// callbacks. A pane moved into another window registers them again there.
struct FocusWatch {
    _focus: gpui_kit::Subscription,
    _blur: gpui_kit::Subscription,
    _activation: gpui_kit::Subscription,
}

/// Where a pane's shell comes from.
#[derive(Clone)]
enum Transport {
    Local {
        cwd: PathBuf,
    },
    Remote {
        config: SshConfig,
        /// Directory the login shell should enter after connecting; `None`
        /// leaves it in the login directory.
        start_dir: Option<String>,
    },
}

pub struct TerminalPane {
    /// `None` while a remote connection is still opening.
    session: Option<Arc<SessionHandle>>,
    transport: Transport,
    frame: Option<Arc<Frame>>,
    focus: FocusHandle,
    base_title: SharedString,
    font_size: Pixels,
    palette: cob_term::Palette,
    paint_cache: Rc<RefCell<TerminalPaintCache>>,
    last_grid: Rc<Cell<Option<(u16, u16)>>>,
    ime_preedit: String,
    ime_selection: Option<Range<usize>>,
    exit: Option<Option<i32>>,
    bell_until: Option<Instant>,
    connecting: bool,
    connect_error: Option<SharedString>,
    /// A remote shell's transport ended. The first Enter arms a reconnect and
    /// the second one retries, so a stray key cannot silently replace a dead
    /// session.
    remote_reconnect: RemoteReconnect,
    /// Scrollback-stable selection. The anchor survives scrolling and output.
    selection: Option<Selection>,
    /// A mouse-down started a selection drag.
    selecting: bool,
    /// The cell under a plain press, kept so mouse-up can move the shell's
    /// caret there when the press did not become a drag.
    click_cell: Option<(usize, usize, bool)>,
    scrollbar: ScrollbarBase,
    /// Pointer offset inside the grabbed thumb while it is being dragged.
    scrollbar_grab: Option<f32>,
    /// Bounds measured by the paint probe. Pointer events resolve cells
    /// against the last painted pane instead of re-measuring layout.
    painted_bounds: Rc<Cell<Option<Bounds<Pixels>>>>,
    /// Cell metrics measured by the last paint, so pointer hit testing uses
    /// exactly the grid that is on screen.
    cell_size: Rc<Cell<Option<(Pixels, Pixels)>>>,
    /// Whether the blinking cursor is currently lit.
    cursor_blink_shown: bool,
    _blink_task: gpui_kit::Task<()>,
    /// Focus state last reported to the session actor (DECSET 1004).
    reported_focus: Option<bool>,
    /// This pane currently has keyboard focus in an active window.
    view_focused: bool,
    /// Last observed DECSET 1004 mode, so a program that enables it while the
    /// pane is already focused still receives one focus-in.
    focus_events_on: bool,
    focus_watch: Option<(WindowId, FocusWatch)>,
    /// Terminal scrollback search. The input is created when the bar opens and
    /// dropped when it closes.
    search_open: bool,
    search_query: String,
    search_matches: Vec<SearchMatch>,
    search_index: usize,
    /// The pane is painted in the active tab of the active workspace.
    visible: bool,
    /// Last observed `finished_unread`, so the Finished event fires once per
    /// turn rather than on every wake.
    finished_unread: bool,
    _task: gpui_kit::Task<()>,
    /// Session events have exactly one consumer. Search and metadata arrive
    /// without a frame wake, so a dedicated task drains them.
    _events_task: Option<gpui_kit::Task<()>>,
}

impl TerminalPane {
    pub fn new(
        cx: &mut Context<Self>,
        cwd: PathBuf,
        font_size: Pixels,
        palette: cob_term::Palette,
    ) -> Self {
        let (session, task) = Self::start_session(&cwd, palette, cx);
        let events = Self::events_task(&session, cx);
        let blink = Self::blink_task(cx);
        let base_title = SharedString::from(session.label().to_string());
        Self {
            session: Some(session),
            transport: Transport::Local { cwd },
            frame: None,
            focus: cx.focus_handle(),
            base_title,
            font_size,
            palette,
            paint_cache: Rc::new(RefCell::new(TerminalPaintCache::default())),
            last_grid: Rc::new(Cell::new(None)),
            ime_preedit: String::new(),
            ime_selection: None,
            selection: None,
            selecting: false,
            click_cell: None,
            scrollbar: ScrollbarBase::default(),
            scrollbar_grab: None,
            painted_bounds: Rc::new(Cell::new(None)),
            cell_size: Rc::new(Cell::new(None)),
            cursor_blink_shown: true,
            reported_focus: None,
            view_focused: false,
            focus_events_on: false,
            focus_watch: None,
            search_open: false,
            search_query: String::new(),
            search_matches: Vec::new(),
            search_index: 0,
            exit: None,
            bell_until: None,
            connecting: false,
            connect_error: None,
            remote_reconnect: RemoteReconnect::default(),
            visible: false,
            finished_unread: false,
            _task: task,
            _events_task: Some(events),
            _blink_task: blink,
        }
    }

    /// Open a remote pane. The SSH handshake runs on the Tokio runtime; the
    /// pane paints its connecting state until the session arrives.
    pub fn new_remote(
        cx: &mut Context<Self>,
        config: SshConfig,
        start_dir: Option<String>,
        font_size: Pixels,
        palette: cob_term::Palette,
    ) -> Self {
        let transport = Transport::Remote { config, start_dir };
        let base_title = SharedString::from(match &transport {
            Transport::Remote { config, .. } => config.label(),
            Transport::Local { .. } => String::new(),
        });
        let task = Self::start_remote(&transport, palette, cx);
        let blink = Self::blink_task(cx);
        Self {
            session: None,
            transport,
            frame: None,
            focus: cx.focus_handle(),
            base_title,
            font_size,
            palette,
            paint_cache: Rc::new(RefCell::new(TerminalPaintCache::default())),
            last_grid: Rc::new(Cell::new(None)),
            ime_preedit: String::new(),
            ime_selection: None,
            selection: None,
            selecting: false,
            click_cell: None,
            scrollbar: ScrollbarBase::default(),
            scrollbar_grab: None,
            painted_bounds: Rc::new(Cell::new(None)),
            cell_size: Rc::new(Cell::new(None)),
            cursor_blink_shown: true,
            reported_focus: None,
            view_focused: false,
            focus_events_on: false,
            focus_watch: None,
            search_open: false,
            search_query: String::new(),
            search_matches: Vec::new(),
            search_index: 0,
            exit: None,
            bell_until: None,
            connecting: true,
            connect_error: None,
            remote_reconnect: RemoteReconnect::default(),
            visible: false,
            finished_unread: false,
            _task: task,
            _events_task: None,
            _blink_task: blink,
        }
    }

    /// Adopt the window's startup SSH shell instead of opening a second
    /// connection for the active pane.
    pub fn from_remote_session(
        cx: &mut Context<Self>,
        config: SshConfig,
        start_dir: Option<String>,
        session: cob_ssh::SshSession,
        font_size: Pixels,
        palette: cob_term::Palette,
    ) -> Self {
        let control = session.control.clone();
        let handle = Arc::new(session.terminal);
        handle.set_palette(palette);
        Self::spawn_remote_agent_watch(handle.clone(), control);
        let task = Self::wake_task(&handle, cx);
        let base_title = SharedString::from(handle.label().to_string());
        if let Some(dir) = start_dir.as_deref().filter(|dir| dir.starts_with('/')) {
            handle.write_text(format!("cd -- {}\r", cob_session::posix_quote(dir)));
        }
        let events = Self::events_task(&handle, cx);
        let blink = Self::blink_task(cx);
        Self {
            session: Some(handle),
            transport: Transport::Remote { config, start_dir },
            frame: None,
            focus: cx.focus_handle(),
            base_title,
            font_size,
            palette,
            paint_cache: Rc::new(RefCell::new(TerminalPaintCache::default())),
            last_grid: Rc::new(Cell::new(None)),
            ime_preedit: String::new(),
            ime_selection: None,
            selection: None,
            selecting: false,
            click_cell: None,
            scrollbar: ScrollbarBase::default(),
            scrollbar_grab: None,
            painted_bounds: Rc::new(Cell::new(None)),
            cell_size: Rc::new(Cell::new(None)),
            cursor_blink_shown: true,
            reported_focus: None,
            view_focused: false,
            focus_events_on: false,
            focus_watch: None,
            search_open: false,
            search_query: String::new(),
            search_matches: Vec::new(),
            search_index: 0,
            exit: None,
            bell_until: None,
            connecting: false,
            connect_error: None,
            remote_reconnect: RemoteReconnect::default(),
            visible: false,
            finished_unread: false,
            _task: task,
            _events_task: Some(events),
            _blink_task: blink,
        }
    }

    fn start_session(
        cwd: &Path,
        palette: cob_term::Palette,
        cx: &mut Context<Self>,
    ) -> (Arc<SessionHandle>, gpui_kit::Task<()>) {
        let config = SessionConfig {
            cwd: Some(cwd.to_path_buf()),
            cols: 120,
            rows: 32,
            palette,
            label: String::new(),
            ..Default::default()
        };
        let session = Arc::new(
            spawn_local(config).expect("failed to start a local shell for the 1.0 workspace"),
        );
        let task = Self::wake_task(&session, cx);
        (session, task)
    }

    fn wake_task(session: &Arc<SessionHandle>, cx: &mut Context<Self>) -> gpui_kit::Task<()> {
        let wake = session.wake().clone();
        cx.spawn(async move |this, cx| {
            while wake.recv().await.is_ok() {
                if this.update(cx, |this, cx| this.on_wake(cx)).is_err() {
                    return;
                }
            }
        })
    }

    /// Toggle the cursor while the program asks for a blinking cursor and the
    /// pane is focused. A steady cursor leaves the task waking but repainting
    /// nothing.
    fn blink_task(cx: &mut Context<Self>) -> gpui_kit::Task<()> {
        cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(CURSOR_BLINK).await;
                let ticked = this.update(cx, |this, cx| {
                    if this.blink_active() {
                        this.cursor_blink_shown = !this.cursor_blink_shown;
                        cx.notify();
                    } else if !this.cursor_blink_shown {
                        this.cursor_blink_shown = true;
                    }
                });
                if ticked.is_err() {
                    return;
                }
            }
        })
    }

    fn blink_active(&self) -> bool {
        self.view_focused
            && self
                .frame
                .as_ref()
                .is_some_and(|frame| frame.cursor.visible && frame.cursor.blinking)
    }

    /// Drain the session's lifecycle events. `Search` and `Meta` do not wake
    /// the frame channel, so they need this consumer; the handle is cloned so
    /// the receiver stays owned by the task.
    fn events_task(session: &Arc<SessionHandle>, cx: &mut Context<Self>) -> gpui_kit::Task<()> {
        let session = session.clone();
        cx.spawn(async move |this, cx| {
            while let Ok(event) = session.events().recv().await {
                if this
                    .update(cx, |this, cx| this.on_session_event(event, cx))
                    .is_err()
                {
                    return;
                }
            }
        })
    }

    fn on_session_event(&mut self, event: SessionEvent, cx: &mut Context<Self>) {
        match event {
            SessionEvent::Clipboard(text) => {
                cx.write_to_clipboard(ClipboardItem::new_string(text));
            }
            SessionEvent::Bell => {
                self.bell_until = Some(Instant::now() + Duration::from_millis(140));
                cx.notify();
            }
            SessionEvent::Meta => {
                self.sync_finished(cx);
                cx.notify();
                cx.emit(PaneEvent::Changed);
            }
            SessionEvent::Search => {
                let snapshot = self
                    .session
                    .as_ref()
                    .map(|session| session.search_results())
                    .unwrap_or_default();
                self.apply_search_results(snapshot, cx);
            }
            SessionEvent::Exited { code } => {
                self.remote_reconnect.reset();
                self.exit = Some(code);
                cx.notify();
                cx.emit(PaneEvent::Changed);
            }
            SessionEvent::Error(message) => {
                log::warn!("terminal session error: {message}");
            }
        }
    }

    /// Raise the one-per-turn finished event and acknowledge a result the user
    /// is already looking at.
    fn sync_finished(&mut self, cx: &mut Context<Self>) {
        let Some(session) = &self.session else {
            return;
        };
        let meta = session.meta();
        if meta.finished_unread && !self.finished_unread {
            self.finished_unread = true;
            let agent = meta
                .agent
                .as_ref()
                .map(|agent| agent.name.clone())
                .unwrap_or_else(|| self.base_title.to_string());
            cx.emit(PaneEvent::Finished {
                agent: SharedString::from(agent),
            });
        } else if !meta.finished_unread {
            self.finished_unread = false;
        }
        if self.visible && meta.finished_unread {
            session.mark_seen();
        }
    }

    /// Connect on the Tokio runtime and hand the session back on its own
    /// channel. GPUI's executor has no reactor, so the connect future must
    /// never run on it.
    fn start_remote(
        transport: &Transport,
        palette: cob_term::Palette,
        cx: &mut Context<Self>,
    ) -> gpui_kit::Task<()> {
        let Transport::Remote { config, .. } = transport else {
            unreachable!("start_remote is only used by a remote pane");
        };
        let config = config.clone();
        let (tx, rx) = async_channel::bounded(1);
        crate::runtime::runtime().spawn(async move {
            let result = tokio::time::timeout(
                crate::remote::SSH_CONNECT_TIMEOUT,
                cob_ssh::connect_session(config),
            )
            .await;
            let _ = tx.send(result).await;
        });
        cx.spawn(async move |this, cx| {
            let Ok(result) = rx.recv().await else {
                return;
            };
            let _ = this.update(cx, |this, cx| this.finish_remote(result, palette, cx));
        })
    }

    fn finish_remote(
        &mut self,
        result: Result<Result<cob_ssh::SshSession, anyhow::Error>, tokio::time::error::Elapsed>,
        palette: cob_term::Palette,
        cx: &mut Context<Self>,
    ) {
        self.connecting = false;
        let session = match result {
            Ok(Ok(session)) => session,
            Ok(Err(error)) => {
                self.connect_error =
                    Some(tr_args("连接失败：{error}", &[("error", format!("{error:#}"))]).into());
                cx.notify();
                cx.emit(PaneEvent::Changed);
                return;
            }
            Err(_) => {
                self.connect_error = Some(tr("连接超时").into());
                cx.notify();
                cx.emit(PaneEvent::Changed);
                return;
            }
        };
        let control = session.control.clone();
        let handle = Arc::new(session.terminal);
        handle.set_palette(palette);
        Self::spawn_remote_agent_watch(handle.clone(), control);
        handle.set_visible(self.visible);
        self.session = Some(handle.clone());
        self._events_task = Some(Self::events_task(&handle, cx));
        self.base_title = SharedString::from(handle.label().to_string());
        self.connect_error = None;
        self.exit = None;
        self.remote_reconnect.reset();
        self.selection = None;
        self.search_open = false;
        self.search_query.clear();
        self.search_matches.clear();
        self.search_index = 0;
        self.reported_focus = None;
        self.focus_events_on = false;
        self.last_grid.set(None);
        self._task = Self::wake_task(&handle, cx);
        if let Transport::Remote {
            start_dir: Some(dir),
            ..
        } = &self.transport
            && dir.starts_with('/')
        {
            handle.write_text(format!("cd -- {}\r", cob_session::posix_quote(dir)));
        }
        cx.notify();
        cx.emit(PaneEvent::Changed);
    }

    fn spawn_remote_agent_watch(session: Arc<SessionHandle>, control: SshControl) {
        let weak = Arc::downgrade(&session);
        drop(session);
        let registry = resolve_registry(&[], &[]);
        crate::runtime::runtime().spawn(async move {
            let mut announced = None;
            let mut versions: HashMap<(String, u32), Option<String>> = HashMap::new();
            loop {
                if weak.strong_count() == 0 || !control.is_connected().await {
                    break;
                }
                if let Some(observation) = control
                    .probe_processes(&registry, Duration::from_secs(4), 512 * 1024)
                    .await
                {
                    let Some(handle) = weak.upgrade() else {
                        break;
                    };
                    if let Some(processes) = observation.running_processes {
                        handle.observe_process_activity(ProcessActivity::observed(processes));
                    }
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
                        let version_key = (found.agent.id.clone(), found.pid);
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
                    if let Some(shell_pid) = observation.shell_pid
                        && let Some(cwd) = control
                            .shell_cwd_for_pid(shell_pid, Duration::from_secs(4), 4096)
                            .await
                    {
                        handle.report_cwd(PathBuf::from(cwd));
                    }
                }
                tokio::time::sleep(Duration::from_secs(2)).await;
            }
        });
    }

    pub fn title(&self) -> SharedString {
        self.base_title.clone()
    }

    /// Close the shell now. Dropping the pane also kills it eventually, but a
    /// host disconnect clears the panes before the render tree drops them, so
    /// the shell must stop here.
    pub fn kill(&mut self, cx: &mut Context<Self>) {
        if let Some(session) = self.session.take() {
            session.kill();
            cx.notify();
        }
    }

    pub fn status(&self) -> PaneStatus {
        let Some(session) = &self.session else {
            return PaneStatus {
                status: SessionStatus::Starting,
                agent: None,
                finished_unread: false,
                exited: self.exit.is_some(),
                visible: self.visible,
            };
        };
        let meta = session.meta();
        PaneStatus {
            status: meta.status,
            agent: meta
                .agent
                .as_ref()
                .map(|agent| SharedString::from(agent.name.clone())),
            finished_unread: meta.finished_unread,
            exited: self.exit.is_some() || meta.status.is_terminal(),
            visible: self.visible,
        }
    }

    /// The pane is on screen. The session stops building frames while hidden
    /// and resumes at once when shown; the finish latch is acknowledged when
    /// the result is actually visible.
    pub fn set_visible(&mut self, visible: bool, _cx: &mut Context<Self>) {
        if self.visible == visible {
            return;
        }
        self.visible = visible;
        if let Some(session) = &self.session {
            session.set_visible(visible);
        }
    }

    /// Drop the "finished, unread" latch: the user has seen this pane.
    pub fn mark_seen(&self) {
        if let Some(session) = &self.session {
            session.mark_seen();
        }
    }

    /// The directory a new split should start in, in the form the backend
    /// understands: an OS path locally, a POSIX string remotely.
    pub fn cwd_display(&self) -> String {
        match &self.transport {
            Transport::Local { cwd } => cwd.display().to_string(),
            Transport::Remote { start_dir, .. } => start_dir.clone().unwrap_or_default(),
        }
    }

    /// The directory the interactive shell is in right now.
    ///
    /// A session reports its live cwd through the OS or an OSC prompt report.
    /// Remote panes receive the same report from the host-side process probe.
    /// The local spawn directory is only a fallback for platforms that cannot
    /// report a process cwd.
    pub fn working_dir(&self) -> Option<PathBuf> {
        self.session
            .as_ref()
            .and_then(|session| session.current_dir())
            .or_else(|| match &self.transport {
                Transport::Local { cwd } => Some(cwd.clone()),
                Transport::Remote { .. } => None,
            })
    }

    /// The pane's shell lives on an SSH host. A path dropped from a remote
    /// workspace only means something in this pane's shell.
    pub fn is_remote(&self) -> bool {
        matches!(self.transport, Transport::Remote { .. })
    }

    /// Send text straight to the shell (a dropped file path). Mirrors the IME
    /// commit path: scrolled-back panes jump to the bottom first, and the
    /// session actor encodes the text for the terminal mode in force.
    pub fn write_text(&self, text: &str) {
        let Some(session) = &self.session else {
            return;
        };
        if text.is_empty() {
            return;
        }
        if self
            .frame
            .as_ref()
            .is_some_and(|frame| frame.display_offset > 0)
        {
            session.scroll_to_bottom();
        }
        session.write_text(text.to_string());
    }

    /// Keep the program's PTY size stable while a splitter moves. The local
    /// grid continues to reflow against the live pane bounds.
    pub fn hold_pty(&self, held: bool) {
        if let Some(session) = &self.session {
            session.hold_pty(held);
        }
    }

    pub fn grab_focus(&self, window: &mut Window, cx: &mut App) {
        self.focus.focus(window, cx);
    }

    pub fn set_style(
        &mut self,
        font_size: Pixels,
        palette: cob_term::Palette,
        cx: &mut Context<Self>,
    ) {
        let palette_changed = self.palette != palette;
        self.font_size = font_size;
        self.palette = palette;
        if palette_changed && let Some(session) = &self.session {
            session.set_palette(self.palette);
        }
        cx.notify();
    }

    /// Report pane/window focus transitions to the program as DECSET 1004
    /// events. Agent TUIs hide their real cursor while they believe the
    /// terminal is unfocused and draw their own caret instead; following every
    /// transition keeps their idea of focus (and the IME anchor) truthful.
    fn sync_session_focus(&mut self, window: &Window) {
        let focused = self.focus.is_focused(window) && window.is_window_active();
        self.view_focused = focused;
        if self.reported_focus != Some(focused) {
            self.reported_focus = Some(focused);
            if let Some(session) = &self.session {
                session.focus(focused);
            }
        }
    }

    /// The program started (or stopped) asking for focus events. A focus-in
    /// queued before DECSET 1004 was on never reached it, so replay the current
    /// state once when the mode turns on and this pane is focused.
    fn note_focus_mode(&mut self, enabled: bool) {
        if enabled && !self.focus_events_on && self.view_focused {
            self.reported_focus = Some(true);
            if let Some(session) = &self.session {
                session.focus(true);
            }
        }
        self.focus_events_on = enabled;
    }

    /// Cell under the pointer plus which half of it was hit. The half matters
    /// for click-to-position, which is not part of this slice yet but keeps
    /// the helper ready for it.
    fn hit_cell(&self, position: Point<Pixels>) -> Option<(usize, usize, bool)> {
        let bounds = self.painted_bounds.get()?;
        let (cell_width, line_height) = self.cell_size.get()?;
        let x = position.x - bounds.origin.x - px(TERMINAL_PADDING);
        let y = position.y - bounds.origin.y - px(TERMINAL_PADDING);
        if x < px(0.0) || y < px(0.0) {
            return None;
        }
        let col = (x / cell_width).floor() as usize;
        let row = (y / line_height).floor() as usize;
        let frame = self.frame.as_ref()?;
        if col >= frame.cols as usize || row >= frame.rows as usize {
            return None;
        }
        let right_half = (x - cell_width * col as f32) * 2.0 > cell_width;
        Some((row, col, right_half))
    }

    fn pointer_inside(&self, position: Point<Pixels>) -> bool {
        self.painted_bounds
            .get()
            .is_some_and(|bounds| bounds.contains(&position))
    }

    /// Window-space scrollbar geometry: `(pane bounds, thumb top, thumb
    /// height, history size)`. Full-screen and mouse-reporting programs have
    /// no scrollback of their own, so they show no thumb.
    fn scrollbar_geometry(&self) -> Option<(Bounds<Pixels>, f32, f32, usize)> {
        let bounds = self.painted_bounds.get()?;
        let frame = self.frame.as_ref()?;
        if frame.modes.mouse_reporting() || frame.modes.alternate_screen {
            return None;
        }
        let (top, height) = scrollbar_thumb(frame.history_size, frame.display_offset, frame.rows)?;
        let track_top = f32::from(bounds.origin.y);
        let track_height = f32::from(bounds.size.height);
        Some((
            bounds,
            track_top + top * track_height,
            height * track_height,
            frame.history_size,
        ))
    }

    fn scrollbar_hover_at(&self, position: Point<Pixels>) -> bool {
        let Some((bounds, thumb_top, thumb_height, _)) = self.scrollbar_geometry() else {
            return false;
        };
        let right = f32::from(bounds.origin.x + bounds.size.width);
        let x = f32::from(position.x);
        let y = f32::from(position.y);
        scrollbar_hit(x, right, SCROLLBAR_WIDTH) && y >= thumb_top && y <= thumb_top + thumb_height
    }

    /// Move the thumb so `grab` stays under the pointer.
    fn scrollbar_scroll_to(&mut self, pointer: Point<Pixels>, grab: f32) {
        let Some((bounds, _, thumb_height, history)) = self.scrollbar_geometry() else {
            return;
        };
        let offset = scrollbar_offset(
            f32::from(pointer.y),
            f32::from(bounds.origin.y),
            f32::from(bounds.size.height),
            thumb_height,
            grab,
            history,
        );
        if let Some(session) = &self.session {
            session.scroll_to(offset);
        }
    }

    fn on_mouse_down(
        &mut self,
        event: &MouseDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.focus.focus(window, cx);
        cx.emit(PaneEvent::Activated);
        let Some(session) = self.session.clone() else {
            return;
        };
        let plain = !(event.modifiers.control
            || event.modifiers.platform
            || event.modifiers.shift
            || event.modifiers.alt);
        // The band overlays the last column, so a modified click (Ctrl for a
        // link, Shift to extend) always goes to the terminal instead.
        if plain && let Some((bounds, thumb_top, thumb_height, _)) = self.scrollbar_geometry() {
            let x = f32::from(event.position.x);
            let right = f32::from(bounds.origin.x + bounds.size.width);
            if x >= right - SCROLLBAR_WIDTH {
                let pointer = f32::from(event.position.y);
                let on_thumb = pointer >= thumb_top && pointer <= thumb_top + thumb_height;
                let grab = if on_thumb {
                    pointer - thumb_top
                } else {
                    thumb_height / 2.0
                };
                self.scrollbar_grab = Some(grab);
                self.scrollbar.set_dragging(true);
                if !on_thumb {
                    self.scrollbar_scroll_to(event.position, grab);
                }
                self.selecting = false;
                self.click_cell = None;
                cx.stop_propagation();
                cx.notify();
                return;
            }
        }
        let Some((row, col, right_half)) = self.hit_cell(event.position) else {
            return;
        };
        let (modes, display_offset, history_size) = self
            .frame
            .as_ref()
            .map(|frame| (frame.modes, frame.display_offset, frame.history_size))
            .unwrap_or_default();
        if (event.modifiers.control || event.modifiers.platform)
            && let Some(url) = self
                .frame
                .as_deref()
                .and_then(|frame| link_at(frame, row, col))
        {
            cx.open_url(&url);
            return;
        }
        if modes.mouse_reporting() {
            if let Some(button) = translate_mouse_button(event.button)
                && let Some(bytes) = encode_mouse(
                    button,
                    MouseKind::Press,
                    col as u16,
                    row as u16,
                    translate_modifiers(event.modifiers),
                    modes,
                )
            {
                session.write_pointer(bytes);
            }
            self.selecting = false;
            self.click_cell = None;
            cx.stop_propagation();
            return;
        }
        let content_row = Selection::viewport_row(row, display_offset, history_size);
        if event.modifiers.shift
            && let Some(selection) = self.selection.as_mut()
        {
            selection.end = (content_row, col);
            self.selecting = true;
            self.click_cell = None;
            cx.notify();
            cx.stop_propagation();
            return;
        }
        match event.click_count {
            2 => {
                if let Some((start, end)) = self
                    .frame
                    .as_deref()
                    .and_then(|frame| word_bounds(frame, row, col))
                {
                    self.selection = Some(Selection {
                        start: (content_row, start),
                        end: (content_row, end),
                    });
                }
                self.selecting = false;
                self.click_cell = None;
            }
            3 => {
                if let Some((start, end)) = self
                    .frame
                    .as_deref()
                    .and_then(|frame| line_bounds(frame, row))
                {
                    self.selection = Some(Selection {
                        start: (content_row, start),
                        end: (content_row, end),
                    });
                }
                self.selecting = false;
                self.click_cell = None;
            }
            _ => {
                self.selection = Some(Selection {
                    start: (content_row, col),
                    end: (content_row, col),
                });
                self.selecting = true;
                self.click_cell = Some((row, col, right_half));
            }
        }
        cx.notify();
        cx.stop_propagation();
    }

    fn on_mouse_move(
        &mut self,
        event: &MouseMoveEvent,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let hovered = self.scrollbar_grab.is_none() && self.scrollbar_hover_at(event.position);
        if self.scrollbar.set_hovered(hovered) {
            cx.notify();
        }
        if let Some(grab) = self.scrollbar_grab {
            self.scrollbar_scroll_to(event.position, grab);
            cx.notify();
            return;
        }
        let modes = self
            .frame
            .as_ref()
            .map(|frame| frame.modes)
            .unwrap_or_default();
        if modes.mouse_reporting() {
            let motion = match event.pressed_button.and_then(translate_mouse_button) {
                Some(button) => Some((button, MouseKind::Drag)),
                // DECSET 1003 also reports motion with no button held.
                None if modes.mouse_mode == cob_term::MouseMode::Motion => {
                    Some((TermMouseButton::Left, MouseKind::Motion))
                }
                None => None,
            };
            if let Some((button, kind)) = motion
                && let Some((row, col, _)) = self.hit_cell(event.position)
                && let Some(session) = &self.session
                && let Some(bytes) = encode_mouse(
                    button,
                    kind,
                    col as u16,
                    row as u16,
                    translate_modifiers(event.modifiers),
                    modes,
                )
            {
                session.write_pointer(bytes);
            }
            return;
        }
        if !self.selecting {
            return;
        }
        if let Some((row, col, _)) = self.hit_cell(event.position)
            && let Some(frame) = self.frame.as_ref()
        {
            let content_row =
                Selection::viewport_row(row, frame.display_offset, frame.history_size);
            if let Some(selection) = self.selection.as_mut()
                && selection.end != (content_row, col)
            {
                selection.end = (content_row, col);
                self.click_cell = None;
                cx.notify();
            }
        }
    }

    fn on_mouse_up(&mut self, event: &MouseUpEvent, _window: &mut Window, cx: &mut Context<Self>) {
        if self.scrollbar_grab.take().is_some() {
            self.scrollbar.set_dragging(false);
            cx.stop_propagation();
            cx.notify();
            return;
        }
        let modes = self
            .frame
            .as_ref()
            .map(|frame| frame.modes)
            .unwrap_or_default();
        if modes.mouse_reporting() {
            if let Some(button) = translate_mouse_button(event.button)
                && let Some((row, col, _)) = self.hit_cell(event.position)
                && let Some(session) = &self.session
                && let Some(bytes) = encode_mouse(
                    button,
                    MouseKind::Release,
                    col as u16,
                    row as u16,
                    translate_modifiers(event.modifiers),
                    modes,
                )
            {
                session.write_pointer(bytes);
            }
            self.selecting = false;
            self.click_cell = None;
            return;
        }
        self.selecting = false;
        let click = self.click_cell.take();
        let single = self
            .selection
            .is_some_and(|selection| selection.start == selection.end);
        // A plain click (no drag, no modifiers) inside the shell's editable
        // line moves its caret there, like Ghostty's click-to-move.
        if let Some((row, col, right_half)) = click
            && single
            && event.click_count == 1
            && !event.modifiers.control
            && !event.modifiers.alt
            && !event.modifiers.shift
            && !event.modifiers.platform
            && self.ime_preedit.is_empty()
            && self.exit.is_none()
        {
            self.move_caret_to(row, col, right_half);
        }
        self.copy_selection_if_configured(cx);
        // A single-cell selection is only the press anchor, never text the
        // user asked to keep.
        if single && self.selection.take().is_some() {
            cx.notify();
        }
    }

    /// A drag may end outside the pane. The regular mouse-up listener only runs
    /// while the pane is hovered, so finish the gesture here as well.
    fn on_mouse_up_out(
        &mut self,
        _event: &MouseUpEvent,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.scrollbar_grab.take().is_some() {
            self.scrollbar.set_dragging(false);
        }
        self.selecting = false;
        self.click_cell = None;
        self.copy_selection_if_configured(cx);
        if self
            .selection
            .is_some_and(|selection| selection.start == selection.end)
            && self.selection.take().is_some()
        {
            cx.notify();
        }
    }

    /// Copy-on-select: finishing a drag, word or line selection places its
    /// text on the clipboard when the setting is on.
    fn copy_selection_if_configured(&self, cx: &mut Context<Self>) {
        if !cx.global::<crate::prefs::Prefs>().copy_on_select {
            return;
        }
        let text = self
            .frame
            .as_deref()
            .and_then(|frame| copyable_selection_text(frame, self.selection));
        if let Some(text) = text {
            cx.write_to_clipboard(ClipboardItem::new_string(text));
        }
    }

    /// Move the shell line editor's caret to a clicked cell by sending it the
    /// arrow presses it already understands. This is what makes clicking
    /// inside the command line work for PowerShell, bash, zsh and cmd; the
    /// shell clamps the motion at its own buffer edges.
    fn move_caret_to(&mut self, row: usize, col: usize, right_half: bool) {
        let Some(frame) = self.frame.as_deref() else {
            return;
        };
        let Some((forward, steps)) = caret_move(frame, row, col, right_half) else {
            return;
        };
        let key = if forward { Key::Right } else { Key::Left };
        let Some(arrow) = encode_key(key, Modifiers::NONE, frame.modes) else {
            return;
        };
        let mut bytes = Vec::with_capacity(arrow.len() * steps);
        for _ in 0..steps {
            bytes.extend_from_slice(&arrow);
        }
        if let Some(session) = &self.session {
            session.write_pointer(bytes);
        }
    }

    fn on_aux_mouse_down(
        &mut self,
        button: TermMouseButton,
        event: &MouseDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.focus.focus(window, cx);
        cx.emit(PaneEvent::Activated);
        let modes = self
            .frame
            .as_ref()
            .map(|frame| frame.modes)
            .unwrap_or_default();
        if !modes.mouse_reporting() {
            return;
        }
        let Some((row, col, _)) = self.hit_cell(event.position) else {
            return;
        };
        if let Some(session) = &self.session
            && let Some(bytes) = encode_mouse(
                button,
                MouseKind::Press,
                col as u16,
                row as u16,
                translate_modifiers(event.modifiers),
                modes,
            )
        {
            session.write_pointer(bytes);
        }
    }

    fn on_aux_mouse_up(
        &mut self,
        button: TermMouseButton,
        event: &MouseUpEvent,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) {
        let modes = self
            .frame
            .as_ref()
            .map(|frame| frame.modes)
            .unwrap_or_default();
        if !modes.mouse_reporting() {
            return;
        }
        let Some((row, col, _)) = self.hit_cell(event.position) else {
            return;
        };
        if let Some(session) = &self.session
            && let Some(bytes) = encode_mouse(
                button,
                MouseKind::Release,
                col as u16,
                row as u16,
                translate_modifiers(event.modifiers),
                modes,
            )
        {
            session.write_pointer(bytes);
        }
    }

    fn open_search(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.search_open = true;
        self.focus.focus(window, cx);
        if !self.search_query.is_empty() {
            self.request_search(cx);
        }
        cx.notify();
    }

    fn close_search(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.search_open = false;
        self.search_query.clear();
        self.search_matches.clear();
        self.search_index = 0;
        self.selection = None;
        self.focus.focus(window, cx);
        cx.notify();
    }

    fn request_search(&mut self, cx: &mut Context<Self>) {
        let Some(session) = &self.session else {
            return;
        };
        if self.search_query.is_empty() {
            self.search_matches.clear();
            self.search_index = 0;
            self.selection = None;
        } else {
            session.search(self.search_query.clone(), 2000);
        }
        cx.notify();
    }

    fn apply_search_results(
        &mut self,
        snapshot: cob_session::SearchSnapshot,
        cx: &mut Context<Self>,
    ) {
        if !self.search_open || snapshot.query != self.search_query {
            return;
        }
        self.search_matches = snapshot.matches;
        if self.search_matches.is_empty() {
            self.search_index = 0;
            self.selection = None;
            cx.notify();
            return;
        }
        self.search_index = self.search_index.min(self.search_matches.len() - 1);
        self.focus_search_match();
        cx.notify();
    }

    fn focus_search_match(&mut self) {
        let Some(hit) = self.search_matches.get(self.search_index).copied() else {
            return;
        };
        let Some(frame) = self.frame.clone() else {
            return;
        };
        let offset = match_scroll_offset(&frame, hit);
        if offset != frame.display_offset
            && let Some(session) = &self.session
        {
            session.scroll_to(offset);
        }
        self.selection = selection_for_match(&frame, hit, offset);
    }

    fn step_search(&mut self, forward: bool) {
        if self.search_matches.is_empty() {
            return;
        }
        self.search_index = if forward {
            (self.search_index + 1) % self.search_matches.len()
        } else {
            (self.search_index + self.search_matches.len() - 1) % self.search_matches.len()
        };
        self.focus_search_match();
    }

    fn search_card(&self, cx: &mut Context<Self>) -> AnyElement {
        let count = if self.search_matches.is_empty() {
            "0/0".to_string()
        } else {
            format!("{}/{}", self.search_index + 1, self.search_matches.len())
        };
        let enabled = !self.search_matches.is_empty();
        let muted = cx.theme().muted_foreground;
        let border = cx.theme().border;
        let background = cx.theme().background;
        let empty = self.search_query.is_empty();
        let query = if empty {
            SharedString::from(tr("搜索终端内容"))
        } else {
            SharedString::from(self.search_query.clone())
        };
        let query_color = if empty { muted } else { cx.theme().foreground };
        gpui_kit::component::h_flex()
            .id("v1-term-search")
            .occlude()
            .absolute()
            .top(px(8.0))
            .right(px(12.0))
            .gap_1()
            .items_center()
            .p_1()
            .rounded_md()
            .bg(background)
            .border_1()
            .border_color(border)
            .child(
                gpui_kit::component::h_flex()
                    .w(px(240.0))
                    .h(px(24.0))
                    .px_1()
                    .gap(px(1.0))
                    .items_center()
                    .rounded_sm()
                    .border_1()
                    .border_color(border)
                    .child(Label::new(query).text_sm().text_color(query_color))
                    .child(div().w(px(1.0)).h(px(14.0)).bg(cx.theme().primary)),
            )
            .child(Label::new(count).text_xs().text_color(muted))
            .child(
                Button::new("v1-term-search-prev")
                    .ghost()
                    .xsmall()
                    .label("↑")
                    .disabled(!enabled)
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.step_search(false);
                        cx.notify();
                    })),
            )
            .child(
                Button::new("v1-term-search-next")
                    .ghost()
                    .xsmall()
                    .label("↓")
                    .disabled(!enabled)
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.step_search(true);
                        cx.notify();
                    })),
            )
            .child(
                Button::new("v1-term-search-close")
                    .ghost()
                    .xsmall()
                    .label("×")
                    .on_click(cx.listener(|this, _, window, cx| this.close_search(window, cx))),
            )
            .into_any_element()
    }

    fn on_wake(&mut self, cx: &mut Context<Self>) {
        let Some(session) = self.session.clone() else {
            return;
        };
        if let Some(frame) = session.frames().take() {
            self.frame = Some(frame);
        }
        if let Some(frame) = self.frame.as_ref() {
            self.note_focus_mode(frame.modes.focus_events);
        }
        // Session events are drained by their own task; a frame wake only has
        // to refresh the picture and the finished-turn latch.
        self.sync_finished(cx);
        cx.notify();
    }

    fn restart(&mut self, cx: &mut Context<Self>) {
        self.frame = None;
        self.exit = None;
        self.connecting = false;
        self.connect_error = None;
        self.remote_reconnect.reset();
        self.finished_unread = false;
        self.selection = None;
        self.selecting = false;
        self.scrollbar_grab = None;
        self.scrollbar = ScrollbarBase::default();
        self.search_open = false;
        self.search_query.clear();
        self.search_matches.clear();
        self.search_index = 0;
        self.reported_focus = None;
        self.focus_events_on = false;
        self.last_grid.set(None);
        *self.paint_cache.borrow_mut() = TerminalPaintCache::default();
        match self.transport.clone() {
            Transport::Local { cwd } => {
                let (session, task) = Self::start_session(&cwd, self.palette, cx);
                let events = Self::events_task(&session, cx);
                session.set_visible(self.visible);
                self.base_title = SharedString::from(session.label().to_string());
                self.session = Some(session);
                self._task = task;
                self._events_task = Some(events);
            }
            Transport::Remote { .. } => {
                self.session = None;
                self.connecting = true;
                self._task = Self::start_remote(&self.transport, self.palette, cx);
                self._events_task = None;
            }
        }
        cx.notify();
        cx.emit(PaneEvent::Changed);
    }

    fn remote_session_ended(&self) -> bool {
        matches!(self.transport, Transport::Remote { .. }) && self.exit.is_some()
    }

    fn handle_remote_reconnect_enter(&mut self, cx: &mut Context<Self>) {
        match self.remote_reconnect.enter() {
            RemoteReconnectAction::ShowPrompt => cx.notify(),
            RemoteReconnectAction::Reconnect => self.restart(cx),
        }
    }

    fn on_key_down(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        // A key the IME owns never arrives here; typed text reaches the pane
        // through `ElementInputHandler` below. Enter also arrives with
        // `prefer_character_input` (it has a WM_CHAR), but while search is open
        // it means "next match", not a character.
        if event.prefer_character_input {
            if self.search_open && event.keystroke.key == "enter" {
                self.step_search(!event.keystroke.modifiers.shift);
                cx.notify();
                cx.stop_propagation();
            } else if !event.is_held && self.remote_session_ended() && plain_enter(&event.keystroke)
            {
                self.handle_remote_reconnect_enter(cx);
                cx.stop_propagation();
            }
            return;
        }
        let keystroke = &event.keystroke;
        let mods = Modifiers {
            shift: keystroke.modifiers.shift,
            ctrl: keystroke.modifiers.control,
            alt: keystroke.modifiers.alt,
            meta: keystroke.modifiers.platform,
        };

        if mods.ctrl && !mods.shift && !mods.alt && !mods.meta && keystroke.key == "f" {
            self.open_search(window, cx);
            cx.stop_propagation();
            return;
        }
        // While the search bar is open it owns the keyboard: typed text reaches
        // `replace_text_in_range` through WM_CHAR, and everything else is
        // navigation instead of shell input.
        if self.search_open {
            match keystroke.key.as_str() {
                "escape" => {
                    self.close_search(window, cx);
                    cx.stop_propagation();
                    return;
                }
                "enter" => {
                    self.step_search(!mods.shift);
                    cx.notify();
                    cx.stop_propagation();
                    return;
                }
                "up" => {
                    self.step_search(false);
                    cx.notify();
                    cx.stop_propagation();
                    return;
                }
                "down" => {
                    self.step_search(true);
                    cx.notify();
                    cx.stop_propagation();
                    return;
                }
                "backspace" => {
                    if self.search_query.pop().is_some() {
                        self.request_search(cx);
                    }
                    cx.notify();
                    cx.stop_propagation();
                    return;
                }
                "v" if mods.ctrl && mods.shift => {
                    if let Some(text) = cx.read_from_clipboard().and_then(|item| item.text()) {
                        self.search_query.push_str(&text);
                        self.request_search(cx);
                    }
                    cx.stop_propagation();
                    return;
                }
                _ => {}
            }
            if is_plain_text_key(keystroke, &mods) {
                return;
            }
            cx.stop_propagation();
            return;
        }

        if self.remote_session_ended() {
            if !event.is_held && plain_enter(keystroke) {
                self.handle_remote_reconnect_enter(cx);
            } else {
                self.remote_reconnect.reset();
                cx.notify();
            }
            cx.stop_propagation();
            return;
        }

        // While a remote connection is still opening there is no session to
        // write to; the pane shows its connecting state.
        let Some(session) = self.session.clone() else {
            cx.stop_propagation();
            return;
        };

        // Ctrl+Shift+V: paste. Plain Ctrl+V stays with the shell because
        // readline uses it for quoted insert.
        if mods.ctrl && mods.shift && keystroke.key == "v" {
            if let Some(text) = cx.read_from_clipboard().and_then(|item| item.text()) {
                session.paste(text);
            }
            cx.stop_propagation();
            return;
        }
        // Ctrl+Shift+C: copy the selection. The chord is consumed so it cannot
        // reach the shell as Ctrl+C.
        if mods.ctrl && mods.shift && keystroke.key == "c" {
            let text = self.frame.as_deref().and_then(|frame| {
                self.selection
                    .and_then(|selection| selected_text(frame, selection))
            });
            if let Some(text) = text {
                cx.write_to_clipboard(ClipboardItem::new_string(text));
            }
            cx.stop_propagation();
            return;
        }

        // Printable text arrives through WM_CHAR / the IME handler.
        if is_plain_text_key(keystroke, &mods) {
            return;
        }

        let modes = self
            .frame
            .as_ref()
            .map(|frame| frame.modes)
            .unwrap_or_default();

        // While scrolled into scrollback the navigation keys move the view.
        let scrolled = self
            .frame
            .as_ref()
            .is_some_and(|frame| frame.display_offset > 0);
        if scrolled {
            let rows = self
                .frame
                .as_ref()
                .map(|frame| i32::from(frame.rows))
                .unwrap_or(1);
            let plain = !(mods.shift || mods.ctrl || mods.alt || mods.meta);
            if plain {
                match keystroke.key.as_str() {
                    "up" => {
                        session.scroll(1);
                        self.selection = None;
                        cx.stop_propagation();
                        cx.notify();
                        return;
                    }
                    "down" => {
                        session.scroll_to_bottom();
                        self.selection = None;
                        cx.stop_propagation();
                        cx.notify();
                        return;
                    }
                    "pageup" => {
                        session.scroll(rows.saturating_sub(1).max(1));
                        self.selection = None;
                        cx.stop_propagation();
                        cx.notify();
                        return;
                    }
                    "pagedown" => {
                        session.scroll(-rows.saturating_sub(1).max(1));
                        self.selection = None;
                        cx.stop_propagation();
                        cx.notify();
                        return;
                    }
                    _ => {}
                }
            }
            session.scroll_to_bottom();
        }

        let Some((key, mods)) = translate_key(keystroke) else {
            return;
        };
        let had_selection = self.selection.is_some();
        if let Some(bytes) = encode_key(key, mods, modes) {
            session.write(bytes);
            self.selection = None;
            if had_selection {
                cx.notify();
            }
        }
        cx.stop_propagation();
    }

    fn on_wheel(&mut self, event: &ScrollEvent, _window: &mut Window, cx: &mut Context<Self>) {
        let Some(session) = self.session.clone() else {
            return;
        };
        let modes = self
            .frame
            .as_ref()
            .map(|frame| frame.modes)
            .unwrap_or_default();
        let lines = match event.delta {
            ScrollDelta::Lines(delta) => delta.y,
            ScrollDelta::Pixels(delta) => f32::from(delta.y) / 18.0,
        }
        .round() as i32;
        if lines == 0 {
            return;
        }
        // Ctrl+wheel zooms the window's terminal font, like ELYTerminal.
        if event.modifiers.control {
            cx.emit(PaneEvent::Zoom(if lines > 0 { 1 } else { -1 }));
            cx.stop_propagation();
            cx.notify();
            return;
        }
        if modes.mouse_reporting() {
            // One notch is one button event whatever line distance the platform
            // reports; only the direction matters.
            let button = if lines > 0 {
                TermMouseButton::WheelUp
            } else {
                TermMouseButton::WheelDown
            };
            if let Some((row, col, _)) = self.hit_cell(event.position)
                && let Some(bytes) = encode_mouse(
                    button,
                    MouseKind::Press,
                    col as u16,
                    row as u16,
                    Modifiers::NONE,
                    modes,
                )
            {
                session.write_pointer(bytes);
            }
        } else if modes.alternate_screen {
            // Full-screen programs have no scrollback of their own; turn the
            // wheel into cursor keys, like xterm's alternateScroll.
            let key = if lines > 0 { Key::Up } else { Key::Down };
            for _ in 0..lines.unsigned_abs().min(10) {
                if let Some(bytes) = encode_key(key, Modifiers::NONE, modes) {
                    session.write(bytes);
                }
            }
        } else {
            session.scroll(lines * 3);
        }
        cx.stop_propagation();
        cx.notify();
    }
}

impl Render for TerminalPane {
    #[allow(refining_impl_trait)]
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        // A remote pane has no session until the SSH handshake completes.
        // Paint the connecting state instead of an empty grid so the pane
        // explains why keystrokes do nothing yet, and offer a retry on error.
        if self.session.is_none() {
            let muted = cx.theme().muted_foreground;
            let danger = cx.theme().danger;
            let error = self.connect_error.clone();
            let had_error = error.is_some();
            let connecting = self.connecting;
            return v_flex()
                .size_full()
                .items_center()
                .justify_center()
                .gap_2()
                .track_focus(&self.focus)
                .child(
                    Label::new(if connecting {
                        tr_args(
                            "正在连接 {label}…",
                            &[("label", self.base_title.to_string())],
                        )
                    } else {
                        tr_args("{label} 未连接", &[("label", self.base_title.to_string())])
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
                        .on_click(cx.listener(|this, _, _, cx| this.restart(cx)))
                }))
                .children((connecting && !had_error).then(|| {
                    Label::new(tr("SSH 连接在后台打开，完成后自动进入终端"))
                        .text_xs()
                        .text_color(muted)
                }))
                .into_any_element();
        }

        let window_id = window.window_handle().window_id();
        if self.focus_watch.as_ref().map(|(id, _)| *id) != Some(window_id) {
            let handle = self.focus.clone();
            self.focus_watch = Some((
                window_id,
                FocusWatch {
                    _focus: cx.on_focus(&handle, window, |this, window, _cx| {
                        this.sync_session_focus(window);
                    }),
                    _blur: cx.on_blur(&handle, window, |this, window, _cx| {
                        this.sync_session_focus(window);
                    }),
                    _activation: cx.observe_window_activation(window, |this, window, _cx| {
                        this.sync_session_focus(window);
                    }),
                },
            ));
        }
        self.sync_session_focus(window);

        let font = Font {
            family: crate::prefs::terminal_font_family(
                cx.global::<crate::prefs::Prefs>(),
                cx.theme().mono_font_family.clone(),
            ),
            ..Default::default()
        };
        let font_size = self.font_size;
        let (cell_width, line_height) = metrics(window, &font, font_size);
        self.cell_size.set(Some((cell_width, line_height)));
        let padding = px(TERMINAL_PADDING);
        let palette = self.palette;
        let frame = self
            .frame
            .clone()
            .unwrap_or_else(|| Arc::new(Frame::empty(120, 32)));

        let blink_active = self.blink_active();
        let element = TerminalElement {
            frame,
            font,
            font_size,
            cell_width,
            line_height,
            padding,
            palette,
            selection: self.selection,
            selection_bg: crate::palette::selection_fill(cx),
            cursor_shown: !blink_active || self.cursor_blink_shown,
            cursor_hollow: !self.view_focused,
            frosted: false,
            behind: None,
            cache: self.paint_cache.clone(),
            ime_preedit: None,
            suggestion: None,
        };

        // The thumb is read from the live frame; the terminal element owns the
        // frame only for painting.
        let dragging = self.scrollbar_grab.is_some();
        self.scrollbar.set_dragging(dragging);
        let hovered = !dragging
            && window.is_window_hovered()
            && self.scrollbar_hover_at(window.mouse_position());
        self.scrollbar.set_hovered(hovered);
        let scrollbar = self
            .scrollbar
            .is_visible()
            .then(|| {
                self.frame
                    .as_ref()
                    .filter(|frame| !frame.modes.mouse_reporting() && !frame.modes.alternate_screen)
                    .and_then(|frame| {
                        scrollbar_thumb(frame.history_size, frame.display_offset, frame.rows)
                    })
            })
            .flatten()
            .map(|(top, height)| {
                let color = if dragging {
                    cx.theme().scrollbar_thumb_hover
                } else {
                    cx.theme().scrollbar_thumb
                };
                div()
                    .absolute()
                    .top(relative(top))
                    .right(px(0.0))
                    .w(px(SCROLLBAR_WIDTH))
                    .h(relative(height))
                    .rounded_full()
                    .bg(color)
            });

        let entity = cx.entity();
        let focus = self.focus.clone();
        let session = self.session.clone();
        let last_grid = self.last_grid.clone();
        let painted_bounds = self.painted_bounds.clone();
        let accent = cx.theme().primary;
        let bell = self.bell_until.is_some_and(|until| until > Instant::now());
        let preedit = self.ime_preedit.clone();
        let exited = self.exit;
        let remote_ended = self.remote_session_ended();
        let reconnect_armed = self.remote_reconnect.armed();

        div()
            .size_full()
            .relative()
            .overflow_hidden()
            .track_focus(&self.focus)
            .cursor(CursorStyle::IBeam)
            .on_key_down(cx.listener(Self::on_key_down))
            .on_mouse_down(MouseButton::Left, cx.listener(Self::on_mouse_down))
            .on_mouse_move(cx.listener(Self::on_mouse_move))
            .on_mouse_up(MouseButton::Left, cx.listener(Self::on_mouse_up))
            .on_mouse_up_out(MouseButton::Left, cx.listener(Self::on_mouse_up_out))
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(|this, event, window, cx| {
                    this.on_aux_mouse_down(TermMouseButton::Right, event, window, cx);
                }),
            )
            .on_mouse_up(
                MouseButton::Right,
                cx.listener(|this, event, window, cx| {
                    this.on_aux_mouse_up(TermMouseButton::Right, event, window, cx);
                }),
            )
            .on_mouse_down(
                MouseButton::Middle,
                cx.listener(|this, event, window, cx| {
                    this.on_aux_mouse_down(TermMouseButton::Middle, event, window, cx);
                }),
            )
            .on_mouse_up(
                MouseButton::Middle,
                cx.listener(|this, event, window, cx| {
                    this.on_aux_mouse_up(TermMouseButton::Middle, event, window, cx);
                }),
            )
            .on_scroll(cx.listener(Self::on_wheel))
            .child(element)
            .child(
                canvas(
                    |_, _, _| (),
                    move |bounds, (), window, cx| {
                        painted_bounds.set(Some(bounds));
                        window.handle_input(
                            &focus,
                            ElementInputHandler::new(bounds, entity.clone()),
                            cx,
                        );
                        if !pane_is_measurable(bounds, cell_width, line_height, padding) {
                            return;
                        }
                        let (cols, rows) = grid_size(bounds, cell_width, line_height, padding);
                        let previous = last_grid.get();
                        if previous != Some((cols, rows)) {
                            last_grid.set(Some((cols, rows)));
                            let session = session.clone();
                            window.defer(cx, move |_window, _cx| {
                                let Some(session) = session.as_ref() else {
                                    return;
                                };
                                if previous.is_none() {
                                    session.resize_initial(cols, rows);
                                } else {
                                    session.resize(cols, rows);
                                }
                            });
                        }
                        // A grabbed thumb keeps following the pointer after it
                        // leaves the pane; the per-element move events stop at
                        // the hitbox edge, the platform does not.
                        if dragging {
                            window.on_mouse_event({
                                let entity = entity.clone();
                                move |event: &MouseUpEvent, phase, _, cx| {
                                    if phase != DispatchPhase::Bubble {
                                        return;
                                    }
                                    entity.update(cx, |this, cx| {
                                        if this.pointer_inside(event.position) {
                                            return;
                                        }
                                        if this.scrollbar_grab.take().is_some() {
                                            this.scrollbar.set_dragging(false);
                                            cx.notify();
                                        }
                                    });
                                }
                            });
                            window.on_mouse_event({
                                let entity = entity.clone();
                                move |event: &MouseMoveEvent, phase, _, cx| {
                                    if phase != DispatchPhase::Bubble {
                                        return;
                                    }
                                    let position = event.position;
                                    entity.update(cx, |this, cx| {
                                        if this.pointer_inside(position) {
                                            return;
                                        }
                                        if let Some(grab) = this.scrollbar_grab {
                                            this.scrollbar_scroll_to(position, grab);
                                            cx.notify();
                                        }
                                    });
                                }
                            });
                        }
                    },
                )
                .absolute()
                .inset_0(),
            )
            .when_some(scrollbar, |this, bar| this.child(bar))
            .children(self.search_open.then(|| self.search_card(cx)))
            .children(bell.then(|| div().absolute().inset_0().border_1().border_color(accent)))
            .children((!preedit.is_empty()).then(|| {
                div()
                    .absolute()
                    .left(px(8.0))
                    .bottom(px(8.0))
                    .px_2()
                    .py_1()
                    .rounded_md()
                    .bg(gpui_kit::rgba(0x000000cc))
                    .text_color(gpui_kit::rgb(0xffffff))
                    .text_sm()
                    .child(preedit.clone())
            }))
            .children(exited.map(|code| {
                div()
                    .absolute()
                    .left(px(0.0))
                    .right(px(0.0))
                    .bottom(px(0.0))
                    .px_3()
                    .py_2()
                    .bg(gpui_kit::rgba(0x000000cc))
                    .child(
                        gpui_kit::component::h_flex()
                            .items_center()
                            .gap_2()
                            .child(
                                gpui_kit::component::label::Label::new(if remote_ended {
                                    tr("SSH 连接已断开").to_string()
                                } else {
                                    match code {
                                        Some(code) => tr_args(
                                            "进程已退出（{code}）",
                                            &[("code", code.to_string())],
                                        ),
                                        None => tr("进程已退出").to_string(),
                                    }
                                })
                                .text_xs(),
                            )
                            .children(remote_ended.then(|| {
                                gpui_kit::component::label::Label::new(if reconnect_armed {
                                    tr("再按一次 Enter 重新连接")
                                } else {
                                    tr("按 Enter 确认重新连接")
                                })
                                .text_xs()
                                .text_color(gpui_kit::rgb(0xf2c077))
                            }))
                            .child(div().flex_1())
                            .child(
                                gpui_kit::component::button::Button::new("restart-pane")
                                    .xsmall()
                                    .label(tr("重新启动"))
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.restart(cx);
                                    })),
                            ),
                    )
            }))
            .into_any_element()
    }
}

impl EntityInputHandler for TerminalPane {
    fn text_for_range(
        &mut self,
        range_utf16: Range<usize>,
        adjusted_range: &mut Option<Range<usize>>,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<String> {
        if self.ime_preedit.is_empty() {
            return None;
        }
        let start = utf16_to_byte(&self.ime_preedit, range_utf16.start)?;
        let end = utf16_to_byte(&self.ime_preedit, range_utf16.end)?.max(start);
        *adjusted_range = Some(range_utf16);
        Some(self.ime_preedit[start..end].to_string())
    }

    fn selected_text_range(
        &mut self,
        _ignore_disabled_input: bool,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<UTF16Selection> {
        let range = self
            .ime_selection
            .clone()
            .filter(|_| !self.ime_preedit.is_empty())
            .unwrap_or(0..0);
        Some(UTF16Selection {
            range,
            reversed: false,
        })
    }

    fn marked_text_range(
        &self,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<Range<usize>> {
        (!self.ime_preedit.is_empty()).then(|| 0..self.ime_preedit.encode_utf16().count())
    }

    fn unmark_text(&mut self, _window: &mut Window, cx: &mut Context<Self>) {
        let drawn = !self.ime_preedit.is_empty();
        self.ime_preedit.clear();
        self.ime_selection = None;
        if drawn {
            cx.notify();
        }
    }

    fn replace_text_in_range(
        &mut self,
        _range_utf16: Option<Range<usize>>,
        text: &str,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let preedit_drawn = !self.ime_preedit.is_empty();
        if self.search_open {
            // On Windows Enter can reach the pane as committed text instead of
            // a key; in search mode it steps to the next match.
            if text.contains(['\r', '\n']) {
                self.step_search(true);
                self.ime_preedit.clear();
                self.ime_selection = None;
                cx.notify();
                return;
            }
            let text: String = text.chars().filter(|ch| !ch.is_control()).collect();
            if !text.is_empty() {
                self.search_query.push_str(&text);
                self.request_search(cx);
            }
            self.ime_preedit.clear();
            self.ime_selection = None;
            cx.notify();
            return;
        }
        if self.remote_session_ended() {
            // The key listener above owns Enter. This callback can carry the
            // same press (or a held-key repeat), so it must not advance the
            // two-step confirmation.
            if !text.contains(['\r', '\n']) {
                self.remote_reconnect.reset();
            }
            self.ime_preedit.clear();
            self.ime_selection = None;
            cx.notify();
            return;
        }
        if !text.is_empty()
            && let Some(session) = &self.session
        {
            if self
                .frame
                .as_ref()
                .is_some_and(|frame| frame.display_offset > 0)
            {
                session.scroll_to_bottom();
            }
            // The actor encodes the text for the terminal mode in force,
            // including the Win32 input record path (DECSET 9001).
            session.write_text(text.to_string());
        }
        self.ime_preedit.clear();
        self.ime_selection = None;
        if preedit_drawn {
            cx.notify();
        }
    }

    fn replace_and_mark_text_in_range(
        &mut self,
        _range_utf16: Option<Range<usize>>,
        new_text: &str,
        new_selected_range: Option<Range<usize>>,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.ime_preedit = new_text.to_string();
        self.ime_selection = new_selected_range;
        cx.notify();
    }

    fn bounds_for_range(
        &mut self,
        _range_utf16: Range<usize>,
        _bounds: Bounds<Pixels>,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<Bounds<Pixels>> {
        // The whole pane is the input element; the platform places the IME
        // candidate window against it.
        None
    }

    fn character_index_for_point(
        &mut self,
        _point: Point<Pixels>,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<usize> {
        None
    }
}

fn utf16_to_byte(text: &str, offset: usize) -> Option<usize> {
    if offset == 0 {
        return Some(0);
    }
    let mut utf16 = 0;
    for (byte, ch) in text.char_indices() {
        if utf16 == offset {
            return Some(byte);
        }
        utf16 += ch.len_utf16();
        if utf16 > offset {
            return None;
        }
    }
    (utf16 == offset).then_some(text.len())
}

fn is_plain_text_key(keystroke: &gpui_kit::Keystroke, mods: &Modifiers) -> bool {
    if mods.ctrl || mods.alt || mods.meta {
        return false;
    }
    keystroke.key_char.as_deref().is_some_and(|text| {
        let mut chars = text.chars();
        matches!((chars.next(), chars.next()), (Some(ch), None) if !ch.is_control())
    })
}

fn translate_key(keystroke: &gpui_kit::Keystroke) -> Option<(Key, Modifiers)> {
    let mods = Modifiers {
        shift: keystroke.modifiers.shift,
        ctrl: keystroke.modifiers.control,
        alt: keystroke.modifiers.alt,
        meta: keystroke.modifiers.platform,
    };

    let base = match keystroke.key.as_str() {
        "enter" => Key::Enter,
        "tab" => Key::Tab,
        "backspace" => Key::Backspace,
        "escape" => Key::Escape,
        "up" => Key::Up,
        "down" => Key::Down,
        "left" => Key::Left,
        "right" => Key::Right,
        "home" => Key::Home,
        "end" => Key::End,
        "pageup" => Key::PageUp,
        "pagedown" => Key::PageDown,
        "insert" => Key::Insert,
        "delete" => Key::Delete,
        "space" => Key::Char(' '),
        key if key.len() >= 2 && key.starts_with('f') => {
            let number: u8 = key[1..].parse().ok()?;
            Key::F(number)
        }
        key => {
            if let Some(text) = &keystroke.key_char
                && let Some(ch) = text.chars().next()
                && !ch.is_control()
            {
                return Some((Key::Char(ch), mods));
            }
            let mut chars = key.chars();
            let ch = chars.next()?;
            if chars.next().is_some() || ch.is_control() {
                return None;
            }
            Key::Char(ch)
        }
    };

    if let Key::Char(_) = base
        && let Some(text) = &keystroke.key_char
        && let Some(ch) = text.chars().next()
        && !ch.is_control()
        && text.chars().count() == 1
    {
        return Some((Key::Char(ch), mods));
    }
    Some((base, mods))
}

fn translate_mouse_button(button: MouseButton) -> Option<TermMouseButton> {
    match button {
        MouseButton::Left => Some(TermMouseButton::Left),
        MouseButton::Middle => Some(TermMouseButton::Middle),
        MouseButton::Right => Some(TermMouseButton::Right),
        _ => None,
    }
}

fn translate_modifiers(modifiers: gpui_kit::Modifiers) -> Modifiers {
    Modifiers {
        shift: modifiers.shift,
        ctrl: modifiers.control,
        alt: modifiers.alt,
        meta: modifiers.platform,
    }
}

fn plain_enter(keystroke: &gpui_kit::Keystroke) -> bool {
    keystroke.key == "enter"
        && !keystroke.modifiers.shift
        && !keystroke.modifiers.control
        && !keystroke.modifiers.alt
        && !keystroke.modifiers.platform
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct RemoteReconnect {
    armed_at: Option<Instant>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum RemoteReconnectAction {
    ShowPrompt,
    Reconnect,
}

impl RemoteReconnect {
    fn enter(&mut self) -> RemoteReconnectAction {
        self.enter_at(Instant::now())
    }

    fn enter_at(&mut self, now: Instant) -> RemoteReconnectAction {
        if let Some(armed_at) = self.armed_at {
            // Windows can deliver one physical Enter through both the key
            // event and the text-input handler. Treat callbacks this close as
            // one press, while a real second key press confirms the retry.
            if now.saturating_duration_since(armed_at) < Duration::from_millis(30) {
                return RemoteReconnectAction::ShowPrompt;
            }
            self.armed_at = None;
            RemoteReconnectAction::Reconnect
        } else {
            self.armed_at = Some(now);
            RemoteReconnectAction::ShowPrompt
        }
    }

    fn reset(&mut self) {
        self.armed_at = None;
    }

    fn armed(self) -> bool {
        self.armed_at.is_some()
    }
}

#[cfg(test)]
mod remote_reconnect_tests {
    use std::time::{Duration, Instant};

    use super::{RemoteReconnect, RemoteReconnectAction};

    #[test]
    fn two_enters_arm_then_reconnect() {
        let mut reconnect = RemoteReconnect::default();
        let now = Instant::now();
        assert_eq!(
            reconnect.enter_at(now),
            RemoteReconnectAction::ShowPrompt,
            "the first Enter must only show the confirmation"
        );
        assert_eq!(
            reconnect.enter_at(now + Duration::from_millis(100)),
            RemoteReconnectAction::Reconnect,
            "the second Enter must retry the SSH session"
        );
        assert_eq!(
            reconnect.enter_at(now + Duration::from_millis(200)),
            RemoteReconnectAction::ShowPrompt,
            "a third Enter starts a fresh confirmation"
        );
    }

    #[test]
    fn another_key_cancels_the_confirmation() {
        let mut reconnect = RemoteReconnect::default();
        assert_eq!(reconnect.enter(), RemoteReconnectAction::ShowPrompt);
        reconnect.reset();
        assert_eq!(
            reconnect.enter(),
            RemoteReconnectAction::ShowPrompt,
            "the next Enter must arm again after another key"
        );
    }

    #[test]
    fn the_same_enter_delivered_twice_does_not_reconnect() {
        let mut reconnect = RemoteReconnect::default();
        let now = Instant::now();
        assert_eq!(reconnect.enter_at(now), RemoteReconnectAction::ShowPrompt);
        assert_eq!(
            reconnect.enter_at(now + Duration::from_millis(5)),
            RemoteReconnectAction::ShowPrompt,
            "key and text callbacks from one press must not consume both steps"
        );
        assert!(reconnect.armed());
    }
}
