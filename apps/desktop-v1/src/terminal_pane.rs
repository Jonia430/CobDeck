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
use cob_term::{Frame, Key, Modifiers, encode_key};
use cob_terminal_ui::{
    TerminalElement, TerminalPaintCache, grid_size, metrics, pane_is_measurable,
};
use gpui_kit::component::{ActiveTheme as _, Sizable as _, button::Button, label::Label, v_flex};
use gpui_kit::prelude::*;
use gpui_kit::{
    AnyElement, App, Bounds, ClipboardItem, Context, CursorStyle, ElementInputHandler,
    EntityInputHandler, EventEmitter, FocusHandle, Font, KeyDownEvent, MouseButton, MouseDownEvent,
    Pixels, Point, Render, ScrollDelta, ScrollEvent, SharedString, UTF16Selection, Window, canvas,
    div, px,
};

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
}

/// The snapshot the shell uses for status dots and the status bar.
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
    /// The pane is painted in the active tab of the active workspace.
    visible: bool,
    /// Last observed `finished_unread`, so the Finished event fires once per
    /// turn rather than on every wake.
    finished_unread: bool,
    _task: gpui_kit::Task<()>,
}

impl TerminalPane {
    pub fn new(
        cx: &mut Context<Self>,
        cwd: PathBuf,
        font_size: Pixels,
        palette: cob_term::Palette,
    ) -> Self {
        let (session, task) = Self::start_session(&cwd, palette, cx);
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
            exit: None,
            bell_until: None,
            connecting: false,
            connect_error: None,
            visible: false,
            finished_unread: false,
            _task: task,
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
            exit: None,
            bell_until: None,
            connecting: true,
            connect_error: None,
            visible: false,
            finished_unread: false,
            _task: task,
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
            exit: None,
            bell_until: None,
            connecting: false,
            connect_error: None,
            visible: false,
            finished_unread: false,
            _task: task,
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
                self.connect_error = Some(format!("连接失败：{error:#}").into());
                cx.notify();
                cx.emit(PaneEvent::Changed);
                return;
            }
            Err(_) => {
                self.connect_error = Some("连接超时".into());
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
        self.base_title = SharedString::from(handle.label().to_string());
        self.connect_error = None;
        self.exit = None;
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

    fn on_wake(&mut self, cx: &mut Context<Self>) {
        let Some(session) = self.session.clone() else {
            return;
        };
        if let Some(frame) = session.frames().take() {
            self.frame = Some(frame);
        }
        let mut changed = false;
        while let Ok(event) = session.events().try_recv() {
            match event {
                SessionEvent::Clipboard(text) => {
                    cx.write_to_clipboard(ClipboardItem::new_string(text));
                }
                SessionEvent::Bell => {
                    self.bell_until = Some(Instant::now() + Duration::from_millis(140));
                }
                SessionEvent::Meta => {
                    changed = true;
                }
                SessionEvent::Exited { code } => {
                    self.exit = Some(code);
                    changed = true;
                }
                SessionEvent::Error(message) => {
                    log::warn!("terminal session error: {message}");
                }
                _ => {}
            }
        }

        // A finished turn raises one event so the shell can notify about a
        // background tab. A visible pane acknowledges it immediately; the
        // event still fires first, and the shell's visibility check keeps it
        // from notifying.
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

        cx.notify();
        if changed {
            cx.emit(PaneEvent::Changed);
        }
    }

    fn restart(&mut self, cx: &mut Context<Self>) {
        self.frame = None;
        self.exit = None;
        self.connecting = false;
        self.connect_error = None;
        self.finished_unread = false;
        self.last_grid.set(None);
        *self.paint_cache.borrow_mut() = TerminalPaintCache::default();
        match self.transport.clone() {
            Transport::Local { cwd } => {
                let (session, task) = Self::start_session(&cwd, self.palette, cx);
                session.set_visible(self.visible);
                self.base_title = SharedString::from(session.label().to_string());
                self.session = Some(session);
                self._task = task;
            }
            Transport::Remote { .. } => {
                self.session = None;
                self.connecting = true;
                self._task = Self::start_remote(&self.transport, self.palette, cx);
            }
        }
        cx.notify();
        cx.emit(PaneEvent::Changed);
    }

    fn on_key_down(&mut self, event: &KeyDownEvent, _window: &mut Window, cx: &mut Context<Self>) {
        // A key the IME owns never arrives here; typed text reaches the pane
        // through `ElementInputHandler` below.
        if event.prefer_character_input {
            return;
        }
        let keystroke = &event.keystroke;
        let mods = Modifiers {
            shift: keystroke.modifiers.shift,
            ctrl: keystroke.modifiers.control,
            alt: keystroke.modifiers.alt,
            meta: keystroke.modifiers.platform,
        };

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
        // Ctrl+Shift+C: copy the selection. v1 has no terminal selection yet;
        // the chord is consumed so it cannot reach the shell as Ctrl+C.
        if mods.ctrl && mods.shift && keystroke.key == "c" {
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
                        cx.stop_propagation();
                        cx.notify();
                        return;
                    }
                    "down" => {
                        session.scroll_to_bottom();
                        cx.stop_propagation();
                        cx.notify();
                        return;
                    }
                    "pageup" => {
                        session.scroll(rows.saturating_sub(1).max(1));
                        cx.stop_propagation();
                        cx.notify();
                        return;
                    }
                    "pagedown" => {
                        session.scroll(-rows.saturating_sub(1).max(1));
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
        if let Some(bytes) = encode_key(key, mods, modes) {
            session.write(bytes);
        }
        cx.stop_propagation();
    }

    fn on_mouse_down(
        &mut self,
        _event: &MouseDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.focus.focus(window, cx);
        cx.emit(PaneEvent::Activated);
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
        if modes.alternate_screen {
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
                        format!("正在连接 {}…", self.base_title)
                    } else {
                        format!("{} 未连接", self.base_title)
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
                        .label("重新连接")
                        .on_click(cx.listener(|this, _, _, cx| this.restart(cx)))
                }))
                .children((connecting && !had_error).then(|| {
                    Label::new("SSH 连接在后台打开，完成后自动进入终端")
                        .text_xs()
                        .text_color(muted)
                }))
                .into_any_element();
        }

        let font = Font {
            family: cx.theme().mono_font_family.clone(),
            ..Default::default()
        };
        let font_size = self.font_size;
        let (cell_width, line_height) = metrics(window, &font, font_size);
        let padding = px(4.0);
        let palette = self.palette;
        let frame = self
            .frame
            .clone()
            .unwrap_or_else(|| Arc::new(Frame::empty(120, 32)));

        let element = TerminalElement {
            frame,
            font,
            font_size,
            cell_width,
            line_height,
            padding,
            palette,
            selection: None,
            selection_bg: 0,
            frosted: false,
            behind: None,
            cache: self.paint_cache.clone(),
            ime_preedit: None,
            suggestion: None,
        };

        let entity = cx.entity();
        let focus = self.focus.clone();
        let session = self.session.clone();
        let last_grid = self.last_grid.clone();
        let accent = cx.theme().primary;
        let bell = self.bell_until.is_some_and(|until| until > Instant::now());
        let preedit = self.ime_preedit.clone();
        let exited = self.exit;

        div()
            .size_full()
            .relative()
            .overflow_hidden()
            .track_focus(&self.focus)
            .cursor(CursorStyle::IBeam)
            .on_key_down(cx.listener(Self::on_key_down))
            .on_mouse_down(MouseButton::Left, cx.listener(Self::on_mouse_down))
            .on_scroll(cx.listener(Self::on_wheel))
            .child(element)
            .child(
                canvas(
                    |_, _, _| (),
                    move |bounds, (), window, cx| {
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
                    },
                )
                .absolute()
                .inset_0(),
            )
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
                                gpui_kit::component::label::Label::new(match code {
                                    Some(code) => format!("进程已退出（{code}）"),
                                    None => "进程已退出".to_string(),
                                })
                                .text_xs(),
                            )
                            .child(div().flex_1())
                            .child(
                                gpui_kit::component::button::Button::new("restart-pane")
                                    .xsmall()
                                    .label("重新启动")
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
