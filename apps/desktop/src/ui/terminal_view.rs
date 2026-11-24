//! A terminal pane view: owns the session handle, consumes frames, and routes
//! keyboard, wheel and clipboard events to the session actor.

use std::cell::RefCell;
use std::ops::Range;
use std::rc::Rc;
use std::sync::{Arc, LazyLock, Mutex};

use cob_config::{TerminalMiddleClickAction, TerminalRightClickAction, TerminalSelectionAction};
use cob_session::{ProcessActivity, SessionEvent, SessionHandle};
use cob_term::{
    Frame, Key, Modes, Modifiers, MouseKind, Palette, SearchMatch, encode_key, encode_mouse,
};
use gpui::prelude::*;
use gpui::{
    Bounds, ClipboardItem, Context, CursorStyle, ElementInputHandler, Entity, EntityInputHandler,
    EventEmitter, FocusHandle, Font, KeyDownEvent, MouseButton, Pixels, Point, Render, ScrollDelta,
    SharedString, UTF16Selection, Window, canvas, div, px, relative,
};
use regex::Regex;

use cob_agent::{AgentRef, SessionMeta, SessionStatus};
use cob_history::{CompletionState, MAX_CANDIDATES};

use crate::command_history::CommandHistoryStore;

static LINK_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r#"https?://[^\s<>()\[\]{}"']+"#).expect("url regex"));

/// Upper bound on scrollback matches; the session actor allocates the result.
const SEARCH_MATCH_LIMIT: usize = 2000;
/// Minimum spacing between scrollback rescans while output streams.
const SEARCH_REFRESH_INTERVAL: std::time::Duration = std::time::Duration::from_millis(250);

use crate::ui::scrollbar::ScrollbarBase;
use crate::ui::terminal::{
    Selection, TerminalElement, TerminalPaintCache, grid_size, metrics, pane_is_measurable,
};
use crate::ui::text_field::TextField;

/// Something the app shell paints from a session changed. The terminal view
/// consumes `SessionEvent::Meta` itself; the shell (sidebar agent list, status
/// dots and labels) lives in the root view, so the root must be told to
/// repaint. Without this, an agent that starts after the pane was opened never
/// appears until some unrelated interaction repaints the window.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum TerminalViewEvent {
    /// A visible session change; the root repaints its sidebar.
    MetaChanged,
    /// The user pressed the mouse inside the terminal area. The view already
    /// took keyboard focus; the shell still has to adopt the pane as the
    /// layout's active one, or the FILES/SEARCH/GIT panels and every shortcut
    /// that targets the active pane keep naming the pane the user left.
    Activated,
    /// Open the pane context menu at a terminal-body click. The viewport is
    /// captured here because the parent subscribes without a `Window`.
    ShowContextMenu {
        x: f32,
        y: f32,
        viewport_width: f32,
        viewport_height: f32,
    },
}

impl EventEmitter<TerminalViewEvent> for TerminalView {}

/// Configurable terminal actions exposed by Settings. These mirror the
/// readline chords a focused pane already forwards, plus copy and paste.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TerminalCommand {
    Copy,
    Paste,
    BeginningOfLine,
    EndOfLine,
    DeleteToStart,
    DeleteToEnd,
    DeleteWord,
    ReverseSearch,
    ClearScreen,
    Yank,
}

impl TerminalCommand {
    pub fn from_shortcut(action: &str) -> Option<Self> {
        match action {
            "terminal_copy" => Some(Self::Copy),
            "terminal_paste" => Some(Self::Paste),
            "terminal_beginning_of_line" => Some(Self::BeginningOfLine),
            "terminal_end_of_line" => Some(Self::EndOfLine),
            "terminal_delete_to_start" => Some(Self::DeleteToStart),
            "terminal_delete_to_end" => Some(Self::DeleteToEnd),
            "terminal_delete_word" => Some(Self::DeleteWord),
            "terminal_reverse_search" => Some(Self::ReverseSearch),
            "terminal_clear_screen" => Some(Self::ClearScreen),
            "terminal_yank" => Some(Self::Yank),
            _ => None,
        }
    }

    fn control_key(self) -> Option<char> {
        match self {
            Self::Copy | Self::Paste => None,
            Self::BeginningOfLine => Some('a'),
            Self::EndOfLine => Some('e'),
            Self::DeleteToStart => Some('u'),
            Self::DeleteToEnd => Some('k'),
            Self::DeleteWord => Some('w'),
            Self::ReverseSearch => Some('r'),
            Self::ClearScreen => Some('l'),
            Self::Yank => Some('y'),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum AuxClickAction {
    None,
    Copy,
    Paste,
    ShowMenu,
}

/// The subset of `SessionMeta` the shell renders. `SessionMeta` also carries
/// byte/activity counters that change with every output chunk; comparing the
/// whole snapshot would repaint the root several times a second while a
/// command streams output.
#[derive(Clone, PartialEq, Eq)]
struct MetaKey {
    agent: Option<AgentRef>,
    status: SessionStatus,
    title: Option<String>,
    /// The sidebar's workspace counts change when a finished turn is
    /// acknowledged, even if agent, status and title stay the same.
    finished_unread: bool,
}

impl MetaKey {
    fn of(meta: &cob_agent::SessionMeta) -> Self {
        Self {
            agent: meta.agent.clone(),
            status: meta.status,
            title: meta.title.clone(),
            finished_unread: meta.finished_unread,
        }
    }
}

/// Everything a terminal pane takes from the theme, applied together.
///
/// The kernel only ever receives [`Palette`]; the rest stays in the view. One
/// call means a theme change cannot produce a frame with the old cursor or the
/// old inset next to the new text colour.
#[derive(Clone, Debug, PartialEq)]
pub struct TerminalStyle {
    pub palette: Palette,
    pub font_family: SharedString,
    pub font_size: f32,
    /// Inset between the pane edge and the first cell.
    pub padding: f32,
    /// Width of the scrollback thumb's hit area while hovered or dragged.
    pub scrollbar_width: f32,
    /// The frosted pane surface, when the user asked for one. `None` keeps the
    /// terminal on its opaque theme background.
    pub frosted_panes: bool,
    /// The opaque colour already painted behind this pane (`0xRRGGBB`), from
    /// the pane well. When it is exactly the terminal background, filling the
    /// pane again would blend a whole pane of pixels to change nothing, so the
    /// element skips that fill. `None` means the surface behind is translucent
    /// and the pane must paint itself.
    pub behind: Option<u32>,
    /// Whether a drag copies immediately and whether the highlight survives.
    pub selection_action: TerminalSelectionAction,
    /// The action for a right-click not claimed by mouse reporting.
    pub right_click_action: TerminalRightClickAction,
    /// The action for a middle click not claimed by mouse reporting.
    pub middle_click_action: TerminalMiddleClickAction,
}

impl TerminalStyle {
    /// The style `theme` asks for. `font_family` is already resolved by the
    /// caller (the app falls back when the theme's family is not installed).
    pub fn from_theme(
        theme: &crate::theme::ThemeSnapshot,
        font_family: impl Into<SharedString>,
        font_size: f32,
    ) -> Self {
        let metrics = theme.metrics();
        Self {
            palette: theme.terminal(),
            font_family: font_family.into(),
            font_size,
            padding: metrics.terminal_padding,
            scrollbar_width: metrics.scrollbar_width,
            // The app turns this on when the settings ask for a frosted pane;
            // a theme on its own never changes how the pane is composited.
            frosted_panes: false,
            behind: None,
            selection_action: TerminalSelectionAction::default(),
            right_click_action: TerminalRightClickAction::default(),
            middle_click_action: TerminalMiddleClickAction::default(),
        }
    }

    /// The style before the app has applied one: the process default theme and
    /// the bundled font.
    fn process_default() -> Self {
        Self::from_theme(
            &crate::theme::snapshot(),
            crate::fonts::TERMINAL_FONT_FAMILY,
            14.0,
        )
    }

    /// What applying this style over `old` would have to redo. The palette
    /// goes to the session actor; the metrics invalidate the pane's cached
    /// grid. Splitting them keeps a palette-only change from triggering a
    /// pointless resize (and a font change from being forgotten).
    fn change_from(&self, old: &Self) -> StyleChange {
        StyleChange {
            palette: self.palette != old.palette,
            metrics: self.font_family != old.font_family
                || self.font_size != old.font_size
                || self.padding != old.padding
                || self.scrollbar_width != old.scrollbar_width,
            material: self.frosted_panes != old.frosted_panes,
            behind: self.behind != old.behind,
            interaction: self.selection_action != old.selection_action
                || self.right_click_action != old.right_click_action
                || self.middle_click_action != old.middle_click_action,
        }
    }
}

/// The parts of a [`TerminalStyle`] change that are not plain assignments.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct StyleChange {
    palette: bool,
    metrics: bool,
    /// The frosted surface changed: repaint, but do not touch the session.
    material: bool,
    /// The colour behind the pane changed, so a pane fill that was elided may
    /// have to come back (or the other way round). Paint-only.
    behind: bool,
    /// Selection and right-click policy changed. No session or paint update is
    /// needed, but the view still owns the new values.
    interaction: bool,
}

impl StyleChange {
    fn is_none(self) -> bool {
        !self.palette && !self.metrics && !self.material && !self.behind && !self.interaction
    }
}

pub struct TerminalView {
    pub session: Arc<SessionHandle>,
    pub frame: Option<Arc<Frame>>,
    pub focus_handle: FocusHandle,
    /// Palette, font, inset and scrollbar width, replaced only by
    /// [`TerminalView::apply_style`].
    style: TerminalStyle,
    /// Cell metrics for the current font. `metrics()` shapes a probe glyph, and
    /// pointer moves resolve a cell on every event, so the result is cached
    /// under `(font family, font size)` instead of re-shaped per hit test.
    metrics_cache: RefCell<Option<(SharedString, f32, Pixels, Pixels)>>,
    /// Cell grid last sent to the session actor.
    last_size: (u16, u16),
    /// Cell metrics last sent to the session actor, in device-independent
    /// pixels. Programs query them with CSI 14 t / 16 t.
    last_cell_size: (u16, u16),
    /// A visual bell is showing until this instant. BEL arrives as a session
    /// event, so a dropped frame cannot swallow it.
    bell_until: Option<std::time::Instant>,
    pub exit: Option<Option<i32>>,
    pub error: Option<String>,
    pub selection: Option<Selection>,
    selecting: bool,
    /// The click only focused an inactive pane; it must not also move the
    /// shell caret (the first click in a window only focuses).
    suppress_click_move: bool,
    /// Bounds the pane was last rendered at. The paint probe writes measured
    /// bounds into `pending_bounds`; `render` consumes them, so this is one
    /// frame behind the paint that produced them.
    bounds: Option<Bounds<Pixels>>,
    /// Bounds measured by the paint-time sizing probe, handed to `render`
    /// instead of mutating the view mid-paint (which re-enters the entity and
    /// can drop the resize of that frame).
    pending_bounds: Arc<Mutex<Option<(Bounds<Pixels>, f32, f32)>>>,
    /// Element bounds of the last paint. Comparing against it keeps the sizing
    /// probe idempotent: repainting the same geometry never re-sends a resize.
    painted_bounds: Arc<Mutex<Option<Bounds<Pixels>>>>,
    search_open: bool,
    search_query: String,
    /// Matches in grid coordinates (negative lines are scrollback), because a
    /// search spans history the viewport does not show.
    search_matches: Vec<SearchMatch>,
    search_index: usize,
    /// Terminal generation the matches were computed against. Output moves
    /// history line indices, so a stale snapshot is refreshed in the
    /// background instead of being trusted.
    search_generation: u64,
    /// When the last search request was sent; bounded so a streaming command
    /// cannot re-run the whole scrollback scan every frame.
    search_requested: std::time::Instant,
    /// IME composition text that has not been committed. It is rendered at the
    /// shell cursor but never written to the PTY: the shell must receive only
    /// the final selected characters.
    ime_preedit: String,
    /// The platform IME still owns input. Some Windows IMEs, including Sogou,
    /// draw the pinyin in their own popup and report an empty composition
    /// string here. The empty string must not end the composition, or Backspace
    /// is forwarded to the shell and deletes already committed text.
    ime_composition_active: bool,
    /// UTF-16 caret range inside `ime_preedit`, as reported by the platform.
    ime_preedit_selection: Option<Range<usize>>,
    /// Ctrl+F search input; `Some` while the box is open. It keeps its own
    /// focus handle, so clicking the terminal returns typing to the shell
    /// without closing the box.
    search_field: Option<Entity<TextField>>,
    /// Localized placeholder for the search box. The view cannot reach the
    /// app's language state, so its owner passes the string in.
    search_placeholder: SharedString,
    /// Shape cache shared with the painted [`TerminalElement`]; it keeps the
    /// per-row `ShapedLine`s so a repaint only re-shapes changed rows.
    paint_cache: Rc<RefCell<TerminalPaintCache>>,
    /// Agent/status/title last reported to the shell. Only a change in this
    /// subset emits [`TerminalViewEvent::MetaChanged`].
    meta_key: Option<MetaKey>,
    /// Last painted bounds of the search box, used to keep a click inside it
    /// from being treated as a terminal click.
    search_bounds: Arc<Mutex<Option<Bounds<Pixels>>>>,
    /// Pointer offset inside the scrollbar thumb while it is being dragged.
    scrollbar_grab: Option<f32>,
    /// Shared hover/drag visibility state for the scrollback thumb.
    scrollbar: ScrollbarBase,
    /// Shell command history shared by every pane.
    history: Arc<CommandHistoryStore>,
    /// Mirror of the shell's editable line, used as the completion prefix and
    /// recorded when Enter submits it.
    input: InputLine,
    /// The open history completion menu, if any.
    completion: Option<CompletionState>,
    /// When the last frame was applied. An idle pane's frame is current, which
    /// is what makes the input-line anchor trustworthy.
    last_frame_at: std::time::Instant,
    /// A failed Tab in this pane has already been logged; the flag clears on
    /// a successful completion.
    completion_block_logged: bool,
    /// Focus/activation listeners kept alive for the lifetime of the pane,
    /// tagged with the window that owns them. A pop-out handover moves the
    /// view into a new window, where these callbacks are dead and the
    /// listeners must be registered again.
    focus_watch: Option<(gpui::WindowId, FocusWatch)>,
    /// Focus state last reported to the session actor. Transitions send one
    /// DECSET 1004 event each instead of repeating the current state.
    reported_focus: Option<bool>,
    /// Whether this pane currently has keyboard focus in an active window.
    view_focused: bool,
    /// Last observed DECSET 1004 state. A program that starts asking for focus
    /// reporting after the pane already gained focus still needs focus-in
    /// once; the actor dropped the report it received before the mode was on.
    focus_events_on: bool,
}

/// Keeps the focus listeners alive; dropping them removes the callbacks.
struct FocusWatch {
    _focus: gpui::Subscription,
    _blur: gpui::Subscription,
    _activation: gpui::Subscription,
}

impl TerminalView {
    pub fn new(
        session: Arc<SessionHandle>,
        history: Arc<CommandHistoryStore>,
        search_placeholder: impl Into<SharedString>,
        cx: &mut Context<Self>,
    ) -> Self {
        let focus_handle = cx.focus_handle();
        let meta_key = Some(MetaKey::of(&session.meta()));

        let frames = session.frames().clone();
        let wake = session.wake().clone();
        cx.spawn(async move |this, cx| {
            while wake.recv().await.is_ok() {
                // A wake is sent per published frame, but the actor may also
                // wake for a picture it decided was unchanged; there is
                // nothing to repaint then.
                let Some(frame) = frames.take() else {
                    continue;
                };
                let result = this.update(cx, |this, cx| {
                    this.note_focus_mode(frame.modes.focus_events);
                    this.frame = Some(frame);
                    this.last_frame_at = std::time::Instant::now();
                    // Output shifts scrollback line numbers; refresh an
                    // open search so its matches and count stay honest.
                    this.refresh_search_if_stale();
                    // The menu is anchored to the live prompt; a program
                    // that took over the screen or a scrollback view owns
                    // the keys now.
                    if this.completion.is_some() && !this.shell_input_allowed() {
                        this.completion = None;
                    }
                    cx.notify();
                });
                if result.is_err() {
                    break;
                }
            }
        })
        .detach();

        // Events are single-consumer: hold the handle, not a cloned receiver.
        let events = session.clone();
        cx.spawn(async move |this, cx| {
            while let Ok(event) = events.events().recv().await {
                let result = this.update(cx, |this, cx| {
                    let repaint = match event {
                        SessionEvent::Exited { code } => {
                            this.exit = Some(code);
                            true
                        }
                        SessionEvent::Error(message) => {
                            this.error = Some(message);
                            true
                        }
                        SessionEvent::Clipboard(text) => {
                            cx.write_to_clipboard(ClipboardItem::new_string(text));
                            false
                        }
                        // Metadata lives in the handle's mutex; the event only
                        // wakes the view so it repaints with the new snapshot.
                        // A visible change must also reach the root shell, or
                        // the sidebar keeps showing stale agent badges.
                        SessionEvent::Meta => {
                            let key = MetaKey::of(&this.session.meta());
                            if this.meta_key.as_ref() != Some(&key) {
                                this.meta_key = Some(key);
                                cx.emit(TerminalViewEvent::MetaChanged);
                                true
                            } else {
                                false
                            }
                        }
                        SessionEvent::Search => {
                            let snapshot = this.session.search_results();
                            this.apply_search_results(snapshot);
                            true
                        }
                        SessionEvent::Bell => {
                            this.bell_until = Some(
                                std::time::Instant::now() + std::time::Duration::from_millis(120),
                            );
                            let entity = cx.entity();
                            cx.spawn(async move |_, cx| {
                                cx.background_executor()
                                    .timer(std::time::Duration::from_millis(140))
                                    .await;
                                let _ = entity.update(cx, |this, cx| {
                                    if this
                                        .bell_until
                                        .is_some_and(|until| until <= std::time::Instant::now())
                                    {
                                        this.bell_until = None;
                                        cx.notify();
                                    }
                                });
                            })
                            .detach();
                            true
                        }
                    };
                    if repaint {
                        cx.notify();
                    }
                });
                if result.is_err() {
                    break;
                }
            }
        })
        .detach();

        Self {
            session,
            frame: None,
            focus_handle,
            style: TerminalStyle::process_default(),
            metrics_cache: RefCell::new(None),
            last_size: (0, 0),
            last_cell_size: (0, 0),
            bell_until: None,
            exit: None,
            error: None,
            selection: None,
            selecting: false,
            suppress_click_move: false,
            bounds: None,
            pending_bounds: Arc::new(Mutex::new(None)),
            painted_bounds: Arc::new(Mutex::new(None)),
            search_open: false,
            search_query: String::new(),
            search_matches: Vec::new(),
            search_index: 0,
            search_generation: 0,
            search_requested: std::time::Instant::now(),
            ime_preedit: String::new(),
            ime_composition_active: false,
            ime_preedit_selection: None,
            search_field: None,
            search_placeholder: search_placeholder.into(),
            paint_cache: Rc::new(RefCell::new(TerminalPaintCache::default())),
            meta_key,
            search_bounds: Arc::new(Mutex::new(None)),
            scrollbar_grab: None,
            scrollbar: ScrollbarBase::default(),
            history,
            input: InputLine::default(),
            completion: None,
            last_frame_at: std::time::Instant::now(),
            completion_block_logged: false,
            focus_watch: None,
            reported_focus: None,
            view_focused: false,
            focus_events_on: false,
        }
    }

    /// Report pane/window focus changes to the program as DECSET 1004 focus
    /// events. Agent TUIs (Claude Code, Codex, ...) hide their real cursor
    /// while they believe the terminal is unfocused and draw their own caret
    /// instead; ConPTY then never reports where that hidden cursor went, and
    /// the IME composition is anchored at a stale cell (the end of the input
    /// box). Following every transition — click, keyboard focus change,
    /// window activation — keeps the program's idea of focus truthful.
    fn sync_session_focus(&mut self, window: &Window) {
        let focused = self.focus_handle.is_focused(window) && window.is_window_active();
        self.view_focused = focused;
        if self.reported_focus != Some(focused) {
            self.reported_focus = Some(focused);
            self.session.focus(focused);
        }
    }

    /// The program started (or stopped) asking for focus events. The report
    /// queued before DECSET 1004 was on never reached it, so replay the
    /// current state once when the mode turns on and the pane is focused.
    fn note_focus_mode(&mut self, enabled: bool) {
        if enabled && !self.focus_events_on && self.view_focused {
            self.reported_focus = Some(true);
            self.session.focus(true);
        }
        self.focus_events_on = enabled;
    }

    /// Cell metrics for the current font, shaped once per font instead of once
    /// per frame and once per pointer event.
    fn cell_metrics(&self, window: &Window, font: &Font, font_size: Pixels) -> (Pixels, Pixels) {
        let cached = self.metrics_cache.borrow().clone();
        if let Some((family, cached_size, cell_width, line_height)) = cached
            && family == self.style.font_family
            && cached_size == self.style.font_size
        {
            return (cell_width, line_height);
        }
        let (cell_width, line_height) = metrics(window, font, font_size);
        *self.metrics_cache.borrow_mut() = Some((
            self.style.font_family.clone(),
            self.style.font_size,
            cell_width,
            line_height,
        ));
        (cell_width, line_height)
    }

    fn ime_composing(&self) -> bool {
        self.ime_composition_active || !self.ime_preedit.is_empty()
    }

    fn clear_ime_composition(&mut self) {
        self.ime_composition_active = false;
        self.ime_preedit.clear();
        self.ime_preedit_selection = None;
    }

    pub fn focus_handle(&self) -> &FocusHandle {
        &self.focus_handle
    }

    /// Record the painted bounds and hand a changed cell grid to the session
    /// actor. This consumes the paint-time sizing probe (via `pending_bounds`)
    /// during `render`, not from the frame painter: `TerminalElement` never
    /// sees the session, and paint never re-enters this entity.
    fn apply_bounds(
        &mut self,
        bounds: Bounds<Pixels>,
        cols: u16,
        rows: u16,
        cell_width: f32,
        line_height: f32,
    ) {
        self.bounds = Some(bounds);
        *self
            .painted_bounds
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(bounds);
        let cell_size = (
            cell_width.round().max(1.0) as u16,
            line_height.round().max(1.0) as u16,
        );
        if self.last_cell_size != cell_size {
            self.last_cell_size = cell_size;
            self.session.set_cell_size(cell_size.0, cell_size.1);
        }
        // A minimized, hidden or not-yet-laid-out window measures zero bounds;
        // `grid_size` would return its 2×1 floor, which reflows the scrollback
        // into two columns and is then synced to the program. Keep the grid at
        // its last real size until the pane is measured again.
        if !pane_is_measurable(
            bounds,
            px(cell_width),
            px(line_height),
            px(self.style.padding),
        ) {
            return;
        }
        if self.last_size != (cols, rows) {
            self.last_size = (cols, rows);
            // Ordered command: the actor applies this after draining output
            // that arrived before the resize.
            self.session.resize(cols, rows);
            // Reflow moved the prompt; the grid anchor no longer names it.
            self.input.clear_anchor();
        }
    }

    /// Whether this pane owns the keyboard. The terminal search box is a real
    /// text field, so while it is focused the terminal's own handle no longer
    /// is; app-level shortcut guards must still count the pane as focused so
    /// configured terminal actions and find stay scoped to this pane.
    pub fn owns_keyboard(&self, window: &Window, cx: &gpui::App) -> bool {
        self.focus_handle.is_focused(window)
            || self
                .search_field
                .as_ref()
                .is_some_and(|field| field.read(cx).is_focused(window))
    }

    pub fn palette(&self) -> Palette {
        self.style.palette.clone()
    }

    /// Replace palette, font, inset and scrollbar width in one step and push
    /// the palette to the session actor.
    ///
    /// Returns whether anything changed. A metric change forces the next paint
    /// through the sizing probe, so a padding change reflows the grid even
    /// though the pane itself did not resize.
    pub fn apply_style(&mut self, style: TerminalStyle, cx: &mut Context<Self>) -> bool {
        let change = style.change_from(&self.style);
        if change.is_none() {
            return false;
        }
        self.style = style;
        // The actor still only knows a palette; this is the single place that
        // decides when it needs a new one.
        if change.palette {
            self.session.set_palette(self.style.palette.clone());
        }
        if change.metrics {
            *self
                .painted_bounds
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner()) = None;
            // Belt and braces: `apply_bounds` compares against these, so the
            // next paint always re-issues the resize.
            self.last_size = (0, 0);
        }
        if change.interaction
            && self.style.selection_action == TerminalSelectionAction::CopyAndClear
        {
            self.selection = None;
        }
        cx.notify();
        true
    }

    /// Whether shell history completion may run here. A full-screen program, a
    /// mouse-reporting application or a detected agent owns the input line;
    /// sending it backspaces would corrupt whatever it is showing.
    ///
    /// A scrolled-back viewport is not a blocker: the Tab handler snaps the
    /// terminal to the newest line before asking, and the input mirror is the
    /// text the shell actually has.
    fn shell_input_allowed(&self) -> bool {
        self.shell_input_blocker().is_none()
    }

    /// Why completion is off in this pane, for the log.
    fn shell_input_blocker(&self) -> Option<&'static str> {
        if self.exit.is_some() {
            return Some("the process exited");
        }
        if self.ime_composing() {
            return Some("an IME composition is active");
        }
        let Some(frame) = self.frame.as_ref() else {
            return Some("no frame yet");
        };
        if frame.modes.alternate_screen {
            return Some("a full-screen program owns the terminal");
        }
        if frame.modes.mouse_reporting() {
            return Some("the program reports mouse events");
        }
        if agent_owns_screen(&self.session.meta()) {
            return Some("the agent UI is on screen");
        }
        // A normal-screen interactive program such as `npx`, `npm init`, a
        // REPL, or an installer prompt still owns the terminal even though it
        // has no alternate screen or mouse mode. Its descendants run below the
        // shell, so process activity is the terminal-neutral signal that the
        // shell's line editor is not the input owner.
        if child_process_owns_terminal(self.session.process_activity()) {
            return Some("a child process is using the terminal");
        }
        None
    }

    /// One failure line per pane. A shell prompt with no matching history is
    /// normal, so a per-Tab log would flood the file; a successful completion
    /// clears the flag and lets a later, different failure be reported.
    fn log_completion_failure(&mut self, message: String) {
        if self.completion_block_logged {
            return;
        }
        self.completion_block_logged = true;
        log::info!("{message}");
    }

    /// Remember where the prompt ended when this line starts. The anchor is
    /// only trustworthy while the pane is idle: a frame that is still arriving
    /// would place the cursor in the middle of the echo, not after the prompt.
    fn note_input_start(&mut self) {
        if self.input.active {
            return;
        }
        // The first key of a line is the point where an interactive program
        // can appear before the background watcher's next poll. Refresh once
        // here so suggestions do not briefly mistake that program for the
        // shell; later keys use the watcher's cached snapshot.
        self.session.refresh_process_activity();
        let idle = self.last_frame_at.elapsed() >= std::time::Duration::from_millis(40);
        let frame = if idle { self.frame.as_ref() } else { None };
        let anchor = frame
            .filter(|frame| frame.cursor.visible && frame.display_offset == 0)
            .map(|frame| (frame.cursor.row, frame.cursor.col));
        self.input.begin(anchor);
    }

    /// The current input line as it appears on the grid, read from the anchor
    /// recorded when the line started up to the cursor. Used to resync after an
    /// edit this view cannot replay and when Enter records the command.
    fn frame_input_line(&self) -> Option<String> {
        let frame = self.frame.as_ref()?;
        if frame.display_offset != 0 || !frame.cursor.visible {
            return None;
        }
        line_from_frame(frame, self.input.anchor?)
    }

    /// Whether nothing but blanks follows the cursor on its row. A line read
    /// with the caret in the middle would only be the prefix, and replacing it
    /// would leave the tail behind.
    fn cursor_at_line_end(&self) -> bool {
        let Some(frame) = self.frame.as_ref() else {
            return false;
        };
        let row = frame.cursor.row as usize;
        let after = frame.cursor.col as usize + 1;
        (after..frame.cols as usize).all(|col| {
            frame
                .cell(row, col)
                .is_none_or(|cell| cell.spacer || (cell.ch == ' ' && cell.zero.is_empty()))
        })
    }

    /// The line the shell currently has, or `None` when it cannot be known.
    /// Text adopted from the grid counts here: the suggestion list wants the
    /// newest text, and adopting it never makes it authoritative.
    fn current_line(&mut self) -> Option<String> {
        if let Some(line) = self.input.text_at_end() {
            return Some(line.to_string());
        }
        if !self.cursor_at_line_end() {
            return None;
        }
        let line = self.frame_input_line()?;
        self.input.adopt(&line);
        Some(line)
    }

    /// The line the shell really has, for the two places that must not be
    /// wrong: the prefix Tab replaces and the command Enter records. The mirror
    /// wins when it replayed every edit; after a forwarded key (shell
    /// completion, history recall, inline prediction) the grid is the
    /// authority, because the text adopted for the suggestion list can still be
    /// the line from before that key was echoed.
    fn confirmed_line(&mut self) -> Option<String> {
        if let Some(line) = self.input.known() {
            return Some(line.to_string());
        }
        if !self.cursor_at_line_end() {
            return None;
        }
        self.frame_input_line()
    }

    /// Show or refresh the suggestion list for the line as it is now.
    ///
    /// Called after every edit. It only *shows* matches: the line keeps what
    /// the user typed, so Enter still runs it; Tab or the arrow keys insert a
    /// candidate. No-op while a program or an agent owns the input line.
    fn refresh_suggestions(&mut self) {
        if !self.shell_input_allowed() {
            self.completion = None;
            return;
        }
        let Some(line) = self.current_line() else {
            self.completion = None;
            return;
        };
        if line.trim().is_empty() {
            self.completion = None;
            return;
        }
        let candidates = self.history.cached_matches(&line, MAX_CANDIDATES);
        self.completion = CompletionState::suggest(candidates, &line);
    }

    /// Tab: replace the typed line with the most recent history entry that
    /// starts with it and open the menu of every match. Returns `false` when
    /// the shell should keep the key (no match, or a program owns the line).
    fn try_history_completion(&mut self) -> bool {
        if self.completion.is_some() {
            return false;
        }
        // Tab is infrequent and must never be stolen from an interactive
        // program during the watcher's polling gap. Local sessions take a fresh
        // process snapshot here; stream sessions reuse the newest remote probe.
        self.session.refresh_process_activity();
        if let Some(reason) = self.shell_input_blocker() {
            let meta = self.session.meta();
            self.log_completion_failure(format!(
                "history completion disabled in this pane: {reason} \
                 (agent={:?}, status={:?}, rule={:?})",
                meta.agent.as_ref().map(|agent| agent.id.as_str()),
                meta.status,
                meta.diagnostics.screen_rule
            ));
            return false;
        }
        let Some(line) = self.confirmed_line() else {
            self.log_completion_failure(
                "history completion skipped: input line is unknown".to_string(),
            );
            return false;
        };
        if line.trim().is_empty() {
            return false;
        }
        let candidates = self.history.matches(&line, MAX_CANDIDATES);
        let Some(state) = CompletionState::begin(candidates, &line) else {
            self.log_completion_failure(format!("history completion: no match for {line:?}"));
            return false;
        };
        self.completion_block_logged = false;
        let first = state.inserted().to_string();
        self.completion = Some(state);
        self.replace_line(&line, &first);
        true
    }

    /// Replace the shell's input line: delete `current` with backspaces and
    /// type `new`. The mirror is updated to the text that was sent, so a
    /// following Tab does not depend on the echo having arrived yet.
    fn replace_line(&mut self, current: &str, new: &str) {
        if current == new {
            return;
        }
        let modes = self
            .frame
            .as_ref()
            .map(|frame| frame.modes)
            .unwrap_or_default();
        let Some(backspace) = encode_key(Key::Backspace, Modifiers::NONE, modes) else {
            return;
        };
        let mut bytes = Vec::with_capacity(backspace.len() * current.chars().count());
        for _ in 0..current.chars().count() {
            bytes.extend_from_slice(&backspace);
        }
        self.session.write(bytes);
        // The replacement is typed text: the actor encodes it for the current
        // input mode (a Win32 input-mode program needs records, not raw UTF-8).
        self.session.write_text(new);
        self.input.set(new);
        self.input.active = true;
    }

    /// Enter: record the line about to run. Skipped while a program owns the
    /// screen, and the mirror is reset either way because the shell starts a
    /// new prompt.
    fn record_pending_command(&mut self) {
        if let Some(reason) = self.shell_input_blocker() {
            log::debug!("history record: skipped ({reason})");
        } else if let Some(line) = self.confirmed_line() {
            log::debug!("history record: {line:?}");
            self.history.record(&line);
        }
        self.input.reset();
        // The submitted line is the shell's next prompt; a suggestion menu
        // left open would point at text that no longer exists.
        self.completion = None;
    }

    /// Apply a key that reached the shell to the input-line mirror. Keys whose
    /// effect cannot be replayed (history recall, word motion, yank, ...) mark
    /// the mirror unknown; the next Tab re-reads the line from the grid.
    fn track_input_edit(&mut self, key: Key, mods: Modifiers) {
        let plain = !mods.ctrl && !mods.alt && !mods.meta;
        match key {
            // Enter, Tab and Escape are handled by the caller or do not edit
            // the line on their own.
            Key::Enter | Key::Tab | Key::Escape => {}
            Key::Backspace if plain => self.input.backspace(),
            Key::Delete if plain => self.input.delete(),
            Key::Left if plain => self.input.left(),
            // Right/End at the end of the line accept PSReadLine's inline
            // prediction, appending text this mirror never saw.
            Key::Right if plain => {
                if self.input.at_end() {
                    self.input.forget();
                } else {
                    self.input.right();
                }
            }
            Key::Home if plain => self.input.home(),
            Key::End if plain => {
                if self.input.at_end() {
                    self.input.forget();
                } else {
                    self.input.end();
                }
            }
            // Emacs-mode readline chords (PSReadLine is started in that mode).
            Key::Char('a') if mods.ctrl && !mods.alt => self.input.home(),
            Key::Char('e') if mods.ctrl && !mods.alt => self.input.end(),
            Key::Char('k') if mods.ctrl && !mods.alt => self.input.kill_to_end(),
            Key::Char('u') if mods.ctrl && !mods.alt => self.input.kill_to_start(),
            Key::Char('w') if mods.ctrl && !mods.alt => self.input.kill_word(),
            Key::Char('c') if mods.ctrl => self.input.reset(),
            // Ctrl+L clears the screen and repaints the prompt at the top.
            Key::Char('l') if mods.ctrl => {
                self.input.clear_anchor();
                self.completion = None;
            }
            Key::Char(ch) if plain && !ch.is_control() => {
                let mut buf = [0u8; 4];
                self.input.insert(ch.encode_utf8(&mut buf));
            }
            _ => self.input.forget(),
        }
    }

    fn on_key_down(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        // Auto-repeat events must be forwarded: Windows marks every repeat of a
        // held key with `is_held`, and control keys such as Backspace and the
        // arrows never reach the text input path, so dropping them would make
        // the terminal ignore key repeat entirely. Printable characters still
        // fall through to WM_CHAR below, so repeats are not inserted twice.
        if self.ime_composing() {
            return;
        }
        // The shell echoes a forwarded key in its next frame, and that frame
        // repaints the pane. Remember the only visible state the key can
        // change before the echo (the selection and the suggestion menu), so
        // the notify at the end of the write path only pays for a second
        // full-window pass when it really changed something. Under software
        // rasterization one such pass costs 100+ ms.
        let completion_before = self.completion.clone();
        let had_selection = self.selection.is_some();
        let keystroke = &event.keystroke;
        let mods = Modifiers {
            shift: keystroke.modifiers.shift,
            ctrl: keystroke.modifiers.control,
            alt: keystroke.modifiers.alt,
            meta: keystroke.modifiers.platform,
        };

        // While the search field has focus it owns editing keys (arrows,
        // Backspace, clipboard) and text input. Only the keys it leaves
        // unhandled reach this point; none of them go to the shell.
        if self.search_open && self.search_is_focused(window, cx) {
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
                _ => {}
            }
            // Printable text must reach the field through WM_CHAR. GPUI only
            // translates a keydown into WM_CHAR when the keydown was not
            // marked as handled (`stop_propagation` sets that flag), so text
            // keys return here without stopping propagation.
            let mut chars = keystroke.key_char.as_deref().unwrap_or("").chars();
            if matches!((chars.next(), chars.next()), (Some(ch), None) if !ch.is_control()) {
                return;
            }
            cx.stop_propagation();
            return;
        }

        // The completion menu owns its navigation keys. Any other key closes
        // it; the edit that follows re-opens it for the new prefix. Printable
        // keys leave the closing to the WM_CHAR handler below, which rebuilds
        // the list for the new prefix and repaints once if it changed.
        if self.completion.is_some() {
            let selected = self
                .completion
                .as_ref()
                .is_some_and(|state| state.selected().is_some());
            let solo = self
                .completion
                .as_ref()
                .is_some_and(|state| state.candidates().len() == 1);
            if let Some(action) = completion_action(&keystroke.key, mods, selected, solo) {
                match action {
                    CompletionAction::Next | CompletionAction::Previous => {
                        let change = self.completion.as_mut().and_then(|state| {
                            let previous = state.inserted().to_string();
                            state
                                .step(action == CompletionAction::Previous)
                                .map(|next| (previous, next.to_string()))
                        });
                        if let Some((previous, next)) = change {
                            self.replace_line(&previous, &next);
                        }
                    }
                    // The highlighted row is already on the line; Right closes
                    // the menu and leaves it there to be run by Enter.
                    CompletionAction::Accept => self.completion = None,
                    CompletionAction::Cancel => {
                        let restore = self.completion.as_ref().map(|state| {
                            (state.inserted().to_string(), state.original().to_string())
                        });
                        self.completion = None;
                        if let Some((current, original)) = restore {
                            self.replace_line(&current, &original);
                        }
                    }
                }
                cx.stop_propagation();
                cx.notify();
                return;
            }
            // A list that only appeared while typing has no highlighted row and
            // must not own Up/Down: the key falls through to the shell, which
            // recalls its own history line by line. Close the popup so it does
            // not follow the recalled line.
            //
            // A printable key is the exception: its WM_CHAR rebuilds the list
            // for the new prefix, and that handler compares before/after. If
            // this closed the menu without a repaint and the new prefix had no
            // matches, the stale popup would stay on screen until the shell
            // echoed (longer than a tick over SSH).
            if !is_plain_text_key(keystroke, &mods) {
                self.completion = None;
            }
        }

        // Printable text is delivered through WM_CHAR and the input handler so
        // IME commits and plain typing follow the same path.
        if is_plain_text_key(keystroke, &mods) {
            return;
        }

        // While the viewport is scrolled into the scrollback, the navigation
        // keys move the view instead of the shell. Down returns straight to
        // the newest line, which is the usual terminal behaviour after
        // reading history.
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
            if let Some(action) = scrollback_action(&keystroke.key, plain, rows) {
                match action {
                    ScrollAction::Older(lines) => self.session.scroll(lines),
                    ScrollAction::Newer(lines) => self.session.scroll(-lines),
                    ScrollAction::Bottom => self.session.scroll_to_bottom(),
                }
                self.selection = None;
                cx.stop_propagation();
                cx.notify();
                return;
            }
            // Any other key goes to the shell; snap back so its effect is
            // visible instead of happening off-screen.
            self.session.scroll_to_bottom();
        }

        // Tab completes the typed line from shell history. Without a match the
        // shell keeps the key, but its own completion may rewrite the line in
        // a way this mirror cannot replay, so re-read it on the next Tab.
        if keystroke.key == "tab" && !mods.shift && !mods.ctrl && !mods.alt && !mods.meta {
            if self.try_history_completion() {
                cx.stop_propagation();
                cx.notify();
                return;
            }
            self.input.forget();
        }

        let (key, mods) = match translate_key(keystroke) {
            Some(value) => value,
            None => return,
        };
        let modes = self
            .frame
            .as_ref()
            .map(|frame| frame.modes)
            .unwrap_or_default();
        if let Some(bytes) = encode_key(key, mods, modes) {
            // Enter submits the line; record it before the shell echoes the
            // next prompt over the grid.
            if key == Key::Enter && !mods.alt && !mods.ctrl {
                self.record_pending_command();
            } else {
                self.note_input_start();
            }
            self.track_input_edit(key, mods);
            self.session.write(bytes);
            self.selection = None;
            // An edit may have changed the prefix; keep the suggestion list in
            // step with it. Up/Down hand the line back to the shell's own
            // history recall, and the frame still shows the text from before
            // that recall, so rebuilding the list now would describe a line the
            // shell no longer has. The next typed character builds it again
            // from the recalled line.
            if key != Key::Enter && !recalls_shell_history(key, mods) {
                self.refresh_suggestions();
            }
            // Everything else the key changed is internal; the echo frame
            // paints the grid. Repainting here as well would double the cost
            // of every Backspace, arrow or Enter.
            if had_selection || self.completion != completion_before {
                cx.notify();
            }
        }
        cx.stop_propagation();
    }

    /// Run a terminal action configured in Settings. Default readline chords
    /// are intercepted by the app's shortcut dispatcher, so their PTY bytes and
    /// input-line mirror must be updated here exactly as in `on_key_down`.
    pub fn execute_command(
        &mut self,
        command: TerminalCommand,
        keystroke: &gpui::Keystroke,
        cx: &mut Context<Self>,
    ) {
        match command {
            TerminalCommand::Copy => self.copy_visible(cx),
            TerminalCommand::Paste => {
                // Keep Ctrl+V conservative in full-screen programs. A distinct
                // user-assigned paste chord remains an explicit paste.
                let primary_ctrl_v = !cfg!(target_os = "macos")
                    && keystroke.key.eq_ignore_ascii_case("v")
                    && keystroke.modifiers.control
                    && !keystroke.modifiers.shift
                    && !keystroke.modifiers.alt
                    && !keystroke.modifiers.platform;
                if primary_ctrl_v && !self.ctrl_v_pastes() {
                    self.write_control_key('v', cx);
                } else {
                    self.paste_clipboard(cx);
                }
            }
            command => {
                if let Some(key) = command.control_key() {
                    self.write_control_key(key, cx);
                }
            }
        }
    }

    fn write_control_key(&mut self, key: char, cx: &mut Context<Self>) {
        let key = Key::Char(key);
        let mods = Modifiers::ctrl();
        let modes = self
            .frame
            .as_ref()
            .map(|frame| frame.modes)
            .unwrap_or_default();
        let Some(bytes) = encode_key(key, mods, modes) else {
            return;
        };
        // Same rule as `on_key_down`: the shell echoes the sequence into its
        // next frame, which repaints the pane. Only pixels this call changes
        // itself need a repaint before the echo.
        let completion_before = self.completion.clone();
        let had_selection = self.selection.is_some();
        if self
            .frame
            .as_ref()
            .is_some_and(|frame| frame.display_offset > 0)
        {
            self.session.scroll_to_bottom();
        }
        self.completion = None;
        self.note_input_start();
        self.track_input_edit(key, mods);
        self.session.write(bytes);
        self.selection = None;
        if !recalls_shell_history(key, mods) {
            self.refresh_suggestions();
        }
        if had_selection || self.completion != completion_before {
            cx.notify();
        }
    }

    fn copy_visible(&mut self, cx: &mut Context<Self>) {
        if let Some(frame) = &self.frame {
            let text = self
                .selection
                .and_then(|selection| selected_text(frame, selection))
                .unwrap_or_else(|| frame.visible_text());
            cx.write_to_clipboard(ClipboardItem::new_string(text));
        }
        if self.style.selection_action == TerminalSelectionAction::CopyAndClear
            && self.selection.take().is_some()
        {
            cx.notify();
        }
    }

    /// Copy-on-select: finishing a mouse drag puts the selected text on the
    /// clipboard, matching the default behaviour of native terminal panes.
    /// A plain click selects one cell and leaves the clipboard untouched.
    fn copy_selection(&self, cx: &mut Context<Self>) {
        let Some(frame) = self.frame.as_deref() else {
            return;
        };
        if let Some(text) = copyable_selection_text(frame, self.selection) {
            cx.write_to_clipboard(ClipboardItem::new_string(text));
        }
    }

    /// Whether a bare `Ctrl+V` pastes in this pane instead of reaching the
    /// running program as `^V`. A full-screen program (alternate screen) owns
    /// the key, so vim, less and emacs keep their own meaning; a shell prompt
    /// and an inline agent UI turn it into paste.
    fn ctrl_v_pastes(&self) -> bool {
        let alternate = self
            .frame
            .as_ref()
            .is_some_and(|frame| frame.modes.alternate_screen);
        ctrl_v_is_paste(alternate, self.session.meta().agent.is_some())
    }

    fn paste_clipboard(&mut self, cx: &mut Context<Self>) {
        if let Some(text) = cx.read_from_clipboard().and_then(|item| item.text()) {
            self.write_paste(&text);
        }
    }

    fn write_paste(&mut self, text: &str) {
        if self
            .frame
            .as_ref()
            .is_some_and(|frame| frame.display_offset > 0)
        {
            self.session.scroll_to_bottom();
        }
        self.completion = None;
        self.note_input_start();
        // A pasted newline submits the line (or several commands), so the
        // mirror cannot follow it; the next line starts clean.
        let multiline = text.contains(['\r', '\n']);
        if !multiline {
            self.input.insert(text);
        }
        // The actor wraps this for the bracketed-paste and input modes that
        // are current when the command is handled, not when the frame painted.
        self.session.paste(text.to_string());
        if multiline {
            self.input.reset();
            self.completion = None;
        } else {
            self.refresh_suggestions();
        }
    }

    pub fn show_search(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.search_open {
            self.focus_search(window, cx);
        } else {
            self.open_search(window, cx);
        }
    }

    fn open_search(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.completion = None;
        let placeholder = self.search_placeholder.clone();
        let field = cx.new(|cx| TextField::new("", placeholder, false, cx));
        let focus = field.read(cx).focus_handle().clone();
        window.focus(&focus, cx);
        // The field owns the text; mirror it into the query so matches and
        // the count follow every keystroke, paste and IME commit.
        cx.observe(&field, |this, field, cx| {
            let value = field.read(cx).value().to_string();
            if value != this.search_query {
                this.search_query = value;
                this.update_search();
                cx.notify();
            }
        })
        .detach();
        self.search_field = Some(field);
        self.search_open = true;
        self.search_query.clear();
        self.search_matches.clear();
        self.search_index = 0;
        self.search_generation = 0;
        self.selection = None;
        cx.notify();
    }

    fn focus_search(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(field) = &self.search_field {
            let focus = field.read(cx).focus_handle().clone();
            window.focus(&focus, cx);
            cx.notify();
        } else {
            self.open_search(window, cx);
        }
    }

    fn close_search(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.search_open = false;
        self.search_field = None;
        self.search_query.clear();
        self.search_matches.clear();
        self.search_index = 0;
        self.search_generation = 0;
        self.selection = None;
        if let Ok(mut bounds) = self.search_bounds.lock() {
            *bounds = None;
        }
        window.focus(&self.focus_handle, cx);
        cx.notify();
    }

    /// Whether the search box (not the terminal) currently owns the keyboard.
    fn search_is_focused(&self, window: &Window, cx: &Context<Self>) -> bool {
        self.search_field
            .as_ref()
            .is_some_and(|field| field.read(cx).is_focused(window))
    }

    /// Search runs on the session actor because only it owns the scrollback.
    fn update_search(&mut self) {
        self.search_matches.clear();
        self.search_index = 0;
        self.search_generation = 0;
        self.selection = None;
        if self.search_query.is_empty() {
            return;
        }
        self.request_search();
    }

    fn request_search(&mut self) {
        self.search_requested = std::time::Instant::now();
        self.session
            .search(self.search_query.clone(), SEARCH_MATCH_LIMIT);
    }

    /// Re-run an open search when output moved the grid. Throttled: the actor
    /// scans the whole scrollback, and a streaming command must not turn that
    /// into a per-frame cost.
    fn refresh_search_if_stale(&mut self) {
        if !self.search_open || self.search_query.is_empty() {
            return;
        }
        let Some(frame) = self.frame.as_ref() else {
            return;
        };
        if frame.generation == self.search_generation
            || self.search_requested.elapsed() < SEARCH_REFRESH_INTERVAL
        {
            return;
        }
        self.request_search();
    }

    fn apply_search_results(&mut self, snapshot: cob_session::SearchSnapshot) {
        if !self.search_open || snapshot.query != self.search_query {
            return;
        }
        self.search_matches = snapshot.matches;
        self.search_generation = snapshot.generation;
        if self.search_matches.is_empty() {
            self.search_index = 0;
            self.selection = None;
            return;
        }
        self.search_index = self.search_index.min(self.search_matches.len() - 1);
        self.focus_search_match(self.search_index);
    }

    /// Scroll the match into view (if needed) and make it the painted
    /// selection. Grid lines are converted with the frame's display offset.
    fn focus_search_match(&mut self, index: usize) {
        let Some(hit) = self.search_matches.get(index).copied() else {
            return;
        };
        let Some(frame) = self.frame.clone() else {
            return;
        };
        let offset = match_scroll_offset(&frame, hit);
        if offset != frame.display_offset as usize {
            self.session.scroll_to(offset);
        }
        self.selection = selection_for_match(&frame, hit, offset);
    }

    fn step_search(&mut self, forward: bool) {
        if self.search_matches.is_empty() {
            return;
        }
        if forward {
            self.search_index = (self.search_index + 1) % self.search_matches.len();
        } else {
            self.search_index =
                (self.search_index + self.search_matches.len() - 1) % self.search_matches.len();
        }
        self.focus_search_match(self.search_index);
    }

    /// Cell under the pointer plus which half of it was hit. The half matters
    /// for click-to-position: the caret goes before a character when its left
    /// half is clicked and after it when the right half is clicked.
    fn hit_cell(
        &self,
        position: gpui::Point<Pixels>,
        window: &Window,
    ) -> Option<(usize, usize, bool)> {
        let bounds = self.bounds?;
        let font = crate::fonts::code_font(self.style.font_family.clone());
        let (cell_width, line_height) = self.cell_metrics(window, &font, px(self.style.font_size));
        let x = position.x - bounds.origin.x - px(self.style.padding);
        let y = position.y - bounds.origin.y - px(self.style.padding);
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

    fn cell_at(&self, position: gpui::Point<Pixels>, window: &Window) -> Option<(usize, usize)> {
        self.hit_cell(position, window)
            .map(|(row, col, _)| (row, col))
    }

    /// Move the shell's own line editor caret to a clicked cell by sending it
    /// the arrow-key presses it already understands. This is what makes
    /// "click inside the command I just typed" work for PowerShell, bash, zsh,
    /// cmd and anything else with a readline-style editor; a shell is free to
    /// clamp the motion at the start/end of its buffer.
    fn move_caret_to(&mut self, row: usize, col: usize, right_half: bool) -> bool {
        let Some(frame) = self.frame.as_deref() else {
            return false;
        };
        let Some((forward, steps)) = caret_move(frame, row, col, right_half) else {
            return false;
        };
        let key = if forward { Key::Right } else { Key::Left };
        let Some(arrow) = encode_key(key, Modifiers::NONE, frame.modes) else {
            return false;
        };
        let mut bytes = Vec::with_capacity(arrow.len() * steps);
        for _ in 0..steps {
            bytes.extend_from_slice(&arrow);
        }
        // The caret no longer sits at the end of the mirror's line.
        self.input.forget();
        self.completion = None;
        self.session.write_pointer(bytes);
        true
    }

    fn on_mouse_down(
        &mut self,
        event: &gpui::MouseDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // A press anywhere in the pane area means "work in this pane": the
        // shell mirrors it into the layout so the active-pane indicators and
        // the active-pane-scoped panels follow the click, exactly like a click
        // on the pane header. The Ctrl+F box belongs to this shell too, so it
        // is emitted before that box takes the click. The view cannot know
        // whether it already is the active pane (the layout owns that), so the
        // shell does the comparison.
        cx.emit(TerminalViewEvent::Activated);
        // A click inside the Ctrl+F box belongs to its TextField, which
        // already focused itself; the terminal must not steal focus or start
        // a selection under the overlay.
        if self
            .search_bounds
            .lock()
            .ok()
            .and_then(|bounds| *bounds)
            .is_some_and(|bounds| bounds.contains(&event.position))
        {
            return;
        }
        self.suppress_click_move = !self.focus_handle.is_focused(window);
        window.focus(&self.focus_handle, cx);
        // The focus listener (`FocusWatch`) reports the transition to the
        // program as DECSET 1004 focus-in; a click into an already focused
        // pane is not a transition and stays silent.
        // A click moves the shell's caret somewhere this mirror cannot track;
        // the menu would be highlighting the wrong line.
        if self.completion.take().is_some() {
            cx.notify();
        }
        // Scrollbar: grab the thumb, or jump when the track is clicked. The
        // band overlays the last column, so a modified click (Ctrl for links,
        // Shift for selection, Alt for column select) always goes to the
        // terminal instead of the scrollbar.
        let plain_click = !(event.modifiers.control
            || event.modifiers.platform
            || event.modifiers.shift
            || event.modifiers.alt);
        if plain_click && let Some((bounds, thumb_top, thumb_height, _)) = self.scrollbar_geometry()
        {
            let x = f32::from(event.position.x);
            let right = f32::from(bounds.origin.x + bounds.size.width);
            if x >= right - self.style.scrollbar_width {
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
                cx.stop_propagation();
                cx.notify();
                return;
            }
        }
        let modes = self
            .frame
            .as_ref()
            .map(|frame| frame.modes)
            .unwrap_or_default();
        let Some((row, col)) = self.cell_at(event.position, window) else {
            return;
        };
        if event.modifiers.control || event.modifiers.platform {
            if let Some(url) = self
                .frame
                .as_ref()
                .and_then(|frame| link_at(frame, row, col))
            {
                cx.open_url(&url);
                return;
            }
        }
        if modes.mouse_reporting() {
            if let Some(button) = translate_mouse_button(event.button) {
                if let Some(bytes) = encode_mouse(
                    button,
                    MouseKind::Press,
                    col as u16,
                    row as u16,
                    translate_modifiers(event.modifiers),
                    modes,
                ) {
                    self.session.write_pointer(bytes);
                }
            }
            self.selecting = false;
            return;
        }
        self.selection = Some(Selection {
            start: (row, col),
            end: (row, col),
        });
        self.selecting = true;
        cx.notify();
    }

    fn on_mouse_move(
        &mut self,
        event: &gpui::MouseMoveEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // Scrollbar hover and drag. This element-level event is the only per-move
        // signal a pane needs while the pointer is inside it; the window-level
        // listener exists only while the thumb is grabbed, and only for moves that
        // leave the pane. Hover is painted from the pointer in `render`, so only a
        // flip has to request the next frame.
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
                // DECSET 1003 also reports motion with no button held; the
                // encoder ignores the button for `Motion`.
                None if modes.mouse_mode == cob_term::MouseMode::Motion => {
                    Some((cob_term::MouseButton::Left, MouseKind::Motion))
                }
                None => None,
            };
            if let Some((button, kind)) = motion {
                if let Some((row, col)) = self.cell_at(event.position, window) {
                    if let Some(bytes) = encode_mouse(
                        button,
                        kind,
                        col as u16,
                        row as u16,
                        translate_modifiers(event.modifiers),
                        modes,
                    ) {
                        self.session.write_pointer(bytes);
                    }
                }
            }
            return;
        }
        if !self.selecting {
            return;
        }
        if let Some((row, col)) = self.cell_at(event.position, window) {
            if let Some(selection) = self.selection.as_mut() {
                // Pointer events arrive far faster than cells change, and each
                // notify repaints the whole window on a software renderer.
                if selection.end != (row, col) {
                    selection.end = (row, col);
                    cx.notify();
                }
            }
        }
    }

    fn on_mouse_up(
        &mut self,
        event: &gpui::MouseUpEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.scrollbar_grab.take().is_some() {
            self.scrollbar.set_dragging(false);
            self.suppress_click_move = false;
            cx.stop_propagation();
            cx.notify();
            return;
        }
        let modes = self
            .frame
            .as_ref()
            .map(|frame| frame.modes)
            .unwrap_or_default();
        let was_selecting = self.selecting;
        let single_cell = self
            .selection
            .is_some_and(|selection| selection.start == selection.end);
        if modes.mouse_reporting() {
            if let Some(button) = translate_mouse_button(event.button) {
                if let Some((row, col)) = self.cell_at(event.position, window) {
                    if let Some(bytes) = encode_mouse(
                        button,
                        MouseKind::Release,
                        col as u16,
                        row as u16,
                        translate_modifiers(event.modifiers),
                        modes,
                    ) {
                        self.session.write_pointer(bytes);
                    }
                }
            }
            self.selecting = false;
            self.suppress_click_move = false;
            return;
        }
        self.selecting = false;
        let selection_has_text = self
            .frame
            .as_deref()
            .and_then(|frame| copyable_selection_text(frame, self.selection))
            .is_some();
        if was_selecting && selection_copies_on_release(self.style.selection_action) {
            self.copy_selection(cx);
        }
        // A plain click inside the input line places the shell caret where the
        // click landed. Drags (selections) and focus-only clicks stay inert.
        let click_moved = was_selecting
            && single_cell
            && event.click_count == 1
            && !event.modifiers.control
            && !event.modifiers.alt
            && !event.modifiers.shift
            && !event.modifiers.platform
            && !self.suppress_click_move
            && !self.ime_composing()
            && self.exit.is_none();
        self.suppress_click_move = false;
        if click_moved {
            if let Some((row, col, right_half)) = self.hit_cell(event.position, window) {
                self.move_caret_to(row, col, right_half);
            }
        }
        // Keep a useful selection when the user asked for it. A single-cell
        // selection is only the left-click caret gesture and is always cleared.
        let keep_selection =
            selection_keeps_after_release(self.style.selection_action, selection_has_text);
        if !keep_selection && self.selection.take().is_some() {
            cx.notify();
        }
    }

    /// A drag may end outside the pane (over the sidebar, the dock or even
    /// another window). The regular mouse-up listener only runs while the pane
    /// is hovered, so finish the selection here as well.
    fn on_mouse_up_out(
        &mut self,
        _event: &gpui::MouseUpEvent,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.scrollbar_grab.take().is_some() {
            self.scrollbar.set_dragging(false);
            self.suppress_click_move = false;
            cx.notify();
            return;
        }
        self.suppress_click_move = false;
        if !self.selecting {
            return;
        }
        self.selecting = false;
        let selection_has_text = self
            .frame
            .as_deref()
            .and_then(|frame| copyable_selection_text(frame, self.selection))
            .is_some();
        if selection_copies_on_release(self.style.selection_action) {
            self.copy_selection(cx);
        }
        if !selection_keeps_after_release(self.style.selection_action, selection_has_text) {
            self.selection = None;
        }
        cx.notify();
    }

    fn on_right_mouse_down(
        &mut self,
        event: &gpui::MouseDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let selection_has_text = self
            .frame
            .as_deref()
            .and_then(|frame| copyable_selection_text(frame, self.selection))
            .is_some();
        let action = right_click_action(self.style.right_click_action, selection_has_text);
        self.on_aux_mouse_down(cob_term::MouseButton::Right, action, event, window, cx);
    }

    fn on_middle_mouse_down(
        &mut self,
        event: &gpui::MouseDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let selection_has_text = self
            .frame
            .as_deref()
            .and_then(|frame| copyable_selection_text(frame, self.selection))
            .is_some();
        let action = middle_click_action(self.style.middle_click_action, selection_has_text);
        self.on_aux_mouse_down(cob_term::MouseButton::Middle, action, event, window, cx);
    }

    /// Right and middle clicks share focus, mouse-reporting and paste logic.
    /// Only the configured non-reporting action and encoded button differ.
    fn on_aux_mouse_down(
        &mut self,
        button: cob_term::MouseButton,
        action: AuxClickAction,
        event: &gpui::MouseDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // An auxiliary press activates the pane even when its configured
        // action is None. The Ctrl+F box still keeps its own click.
        cx.emit(TerminalViewEvent::Activated);
        if self
            .search_bounds
            .lock()
            .ok()
            .and_then(|bounds| *bounds)
            .is_some_and(|bounds| bounds.contains(&event.position))
        {
            return;
        }
        window.focus(&self.focus_handle, cx);
        // Focus-in is reported by the `FocusWatch` listeners, not here.
        let modes = self
            .frame
            .as_ref()
            .map(|frame| frame.modes)
            .unwrap_or_default();
        if modes.mouse_reporting() {
            if let Some((row, col)) = self.cell_at(event.position, window) {
                if let Some(bytes) = encode_mouse(
                    button,
                    MouseKind::Press,
                    col as u16,
                    row as u16,
                    translate_modifiers(event.modifiers),
                    modes,
                ) {
                    self.session.write_pointer(bytes);
                }
            }
            cx.stop_propagation();
            return;
        }
        match action {
            AuxClickAction::None => {}
            AuxClickAction::Copy => {
                self.copy_selection(cx);
                cx.notify();
            }
            AuxClickAction::Paste => {
                if let Some(text) = cx.read_from_clipboard().and_then(|item| item.text())
                    && !text.is_empty()
                {
                    self.selection = None;
                    self.write_paste(&text);
                    cx.notify();
                }
            }
            AuxClickAction::ShowMenu => {
                let viewport = window.viewport_size();
                cx.emit(TerminalViewEvent::ShowContextMenu {
                    x: f32::from(event.position.x),
                    y: f32::from(event.position.y),
                    viewport_width: f32::from(viewport.width),
                    viewport_height: f32::from(viewport.height),
                });
            }
        }
        cx.stop_propagation();
    }

    fn on_right_mouse_up(
        &mut self,
        event: &gpui::MouseUpEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.on_aux_mouse_up(cob_term::MouseButton::Right, event, window, cx);
    }

    fn on_middle_mouse_up(
        &mut self,
        event: &gpui::MouseUpEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.on_aux_mouse_up(cob_term::MouseButton::Middle, event, window, cx);
    }

    fn on_aux_mouse_up(
        &mut self,
        button: cob_term::MouseButton,
        event: &gpui::MouseUpEvent,
        window: &mut Window,
        _cx: &mut Context<Self>,
    ) {
        let modes = self
            .frame
            .as_ref()
            .map(|frame| frame.modes)
            .unwrap_or_default();
        if modes.mouse_reporting() {
            if let Some((row, col)) = self.cell_at(event.position, window) {
                if let Some(bytes) = encode_mouse(
                    button,
                    MouseKind::Release,
                    col as u16,
                    row as u16,
                    translate_modifiers(event.modifiers),
                    modes,
                ) {
                    self.session.write_pointer(bytes);
                }
            }
        }
    }

    fn on_wheel(
        &mut self,
        event: &gpui::ScrollEvent,
        window: &mut Window,
        _cx: &mut Context<Self>,
    ) {
        let modes = self
            .frame
            .as_ref()
            .map(|frame| frame.modes)
            .unwrap_or_default();
        match wheel_action(event.delta, modes) {
            WheelAction::Mouse(button) => {
                if let Some((row, col)) = self.cell_at(event.position, window)
                    && let Some(bytes) = encode_mouse(
                        button,
                        MouseKind::Press,
                        col as u16,
                        row as u16,
                        translate_modifiers(event.modifiers),
                        modes,
                    )
                {
                    self.session.write_pointer(bytes);
                }
            }
            WheelAction::AlternateScroll { up, lines } => {
                // Send the same sequence a real Up/Down key produces, so an
                // application-cursor-key program (vim, less) sees what it
                // expects. One wheel notch reports ~3 lines, matching the
                // scrollback speed below.
                let key = if up { Key::Up } else { Key::Down };
                if let Some(sequence) = encode_key(key, Modifiers::NONE, modes) {
                    let mut bytes = Vec::with_capacity(sequence.len() * lines as usize);
                    for _ in 0..lines {
                        bytes.extend_from_slice(&sequence);
                    }
                    self.session.write_pointer(bytes);
                }
            }
            WheelAction::Scrollback(lines) => self.session.scroll(lines),
            WheelAction::Nothing => {}
        }
    }

    /// Window-space scrollbar geometry for the current frame:
    /// `(terminal bounds, thumb top, thumb height, history size)`.
    /// Whether `position` is inside the scrollbar thumb's hover area.
    fn scrollbar_hover_at(&self, position: Point<Pixels>) -> bool {
        let Some((bounds, thumb_top, thumb_height, _)) = self.scrollbar_geometry() else {
            return false;
        };
        let right = f32::from(bounds.origin.x + bounds.size.width);
        let x = f32::from(position.x);
        let y = f32::from(position.y);
        scrollbar_hit(x, right, self.style.scrollbar_width)
            && y >= thumb_top
            && y <= thumb_top + thumb_height
    }

    fn pointer_inside(&self, position: Point<Pixels>) -> bool {
        self.bounds.is_some_and(|bounds| bounds.contains(&position))
    }

    fn scrollbar_geometry(&self) -> Option<(Bounds<Pixels>, f32, f32, usize)> {
        let bounds = self.bounds?;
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
        self.session.scroll_to(offset);
    }
}

impl EntityInputHandler for TerminalView {
    fn text_for_range(
        &mut self,
        range_utf16: Range<usize>,
        adjusted_range: &mut Option<Range<usize>>,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<String> {
        if !self.ime_composing() {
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
            .ime_preedit_selection
            .clone()
            .filter(|_| self.ime_composing())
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
        ime_marked_range(self.ime_composing(), &self.ime_preedit)
    }

    fn unmark_text(&mut self, _window: &mut Window, cx: &mut Context<Self>) {
        // Ending a composition with no inline text removes no pixel; the
        // repaint it used to force was a full extra window pass per keystroke.
        let drawn = !self.ime_preedit.is_empty();
        self.clear_ime_composition();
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
        // The shell echoes committed text in its next frame, and that frame
        // repaints the pane. Only the pixels this call changes by itself need
        // a notify before the echo: the inline preedit going away, or the
        // suggestion menu changing. Notifying regardless painted the
        // unchanged grid once more on every typed key (100+ ms per extra
        // pass under software rasterization).
        let preedit_drawn = !self.ime_preedit.is_empty();
        let completion_before = self.completion.clone();
        if !text.is_empty() {
            // Text that reaches the terminal always belongs to the shell: when
            // the search field has focus, its own input handler is the one
            // registered with the window, so search text never arrives here.
            // Typing from the scrollback returns to the live screen so the
            // command is visible while it is entered.
            if self
                .frame
                .as_ref()
                .is_some_and(|frame| frame.display_offset > 0)
            {
                self.session.scroll_to_bottom();
            }
            self.completion = None;
            self.note_input_start();
            let multiline = text.contains(['\r', '\n']);
            if !multiline {
                self.input.insert(text);
            }
            // A typed string (an IME commit, a WM_CHAR run). The actor encodes
            // it for the current terminal mode: Win32 input mode (DECSET 9001)
            // makes ConPTY drop some non-ASCII characters from raw UTF-8.
            self.session.write_text(text.to_string());
            if multiline {
                self.input.reset();
                self.completion = None;
            } else {
                self.refresh_suggestions();
            }
        }
        self.clear_ime_composition();
        if preedit_drawn || self.completion != completion_before {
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
        // A composition that draws no inline preedit changes no pixel. Sogou
        // and similar IMEs can keep the pinyin in their own popup for every
        // keystroke; repainting the whole pane each time they update the empty
        // composition was pure overhead (100+ ms under software rendering).
        let preedit_before = self.ime_preedit.clone();
        let completion_before = self.completion.clone();
        if self
            .frame
            .as_ref()
            .is_some_and(|frame| frame.display_offset > 0)
        {
            self.session.scroll_to_bottom();
        }
        // An empty composition string is still a live composition. Sogou and
        // similar IMEs can keep the pinyin in their own popup, leaving this
        // text empty while they still own Backspace, Enter and Escape.
        self.ime_composition_active = true;
        if self.ime_preedit.is_empty() {
            // A completion list left open before the IME started would cover
            // the new inline preedit and point at a prefix the user is about
            // to replace.
            self.completion = None;
        }
        self.ime_preedit.clear();
        self.ime_preedit.push_str(new_text);
        self.ime_preedit_selection =
            new_selected_range
                .filter(|_| !new_text.is_empty())
                .map(|range| {
                    let len = self.ime_preedit.encode_utf16().count();
                    range.start.min(len)..range.end.min(len)
                });
        if preedit_before != self.ime_preedit || self.completion != completion_before {
            cx.notify();
        }
    }

    fn bounds_for_range(
        &mut self,
        _range_utf16: Range<usize>,
        element_bounds: Bounds<Pixels>,
        window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<Bounds<Pixels>> {
        let frame = self.frame.as_ref()?;
        if frame.display_offset != 0 {
            return Some(element_bounds);
        }
        let font = crate::fonts::code_font(self.style.font_family.clone());
        let (cell_width, line_height) = self.cell_metrics(window, &font, px(self.style.font_size));
        let padding = px(self.style.padding);
        // Chinese IMEs anchor the candidate window at the composition caret.
        // Pinyin is ASCII, so one cell per character places the candidate
        // immediately after the inline preedit.
        let advance = cell_width * self.ime_preedit.chars().count() as f32;
        let origin = gpui::point(
            element_bounds.origin.x + padding + cell_width * frame.cursor.col as f32 + advance,
            element_bounds.origin.y + padding + line_height * frame.cursor.row as f32,
        );
        Some(Bounds::new(origin, gpui::size(cell_width, line_height)))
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

impl Render for TerminalView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        // Focus reporting is registered once and then reconciled on every
        // paint, so a pane focused before its first render still tells the
        // program, and a transition that happened without a repaint is not
        // lost. See `sync_session_focus`.
        let window_id = window.window_handle().window_id();
        if self.focus_watch.as_ref().map(|(id, _)| *id) != Some(window_id) {
            let handle = self.focus_handle.clone();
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

        let theme = crate::theme::snapshot();
        let palette = self.palette();
        let font: Font = crate::fonts::code_font(self.style.font_family.clone());
        let font_size = px(self.style.font_size);
        let padding = px(self.style.padding);
        let (cell_width, line_height) = self.cell_metrics(window, &font, font_size);

        // The paint probe writes the measured bounds into the mutex instead of
        // updating the view mid-paint; consume it here so the grid resize (and
        // the first paint's cell metrics) are ordered before this frame's
        // paint. A bounds change always comes with a re-render of this view,
        // so nothing is missed when no new frame arrives.
        let pending = self
            .pending_bounds
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .take();
        if let Some((bounds, cell_w, line_h)) = pending {
            let (cols, rows) = grid_size(bounds, px(cell_w), px(line_h), padding);
            self.apply_bounds(bounds, cols, rows, cell_w, line_h);
        }

        let frame = self
            .frame
            .clone()
            .unwrap_or_else(|| Arc::new(Frame::empty(100, 30)));

        let element = TerminalElement {
            frame: frame.clone(),
            font,
            font_size,
            cell_width,
            line_height,
            padding,
            palette: palette.clone(),
            selection: self.selection,
            frosted: self.style.frosted_panes,
            behind: self.style.behind,
            cache: self.paint_cache.clone(),
            ime_preedit: (!self.ime_preedit.is_empty()).then(|| self.ime_preedit.clone()),
        };

        // The history completion menu hangs below the shell's caret and flips
        // above it near the bottom edge, so it never covers the line being
        // completed.
        let popup = self
            .completion
            .as_ref()
            .filter(|_| {
                !frame.modes.alternate_screen
                    && !frame.modes.mouse_reporting()
                    && frame.display_offset == 0
            })
            .and_then(|state| {
                let bounds = self.bounds?;
                let count = state.candidates().len();
                if count == 0 {
                    return None;
                }
                let cell_w = f32::from(cell_width);
                let line_h = f32::from(line_height);
                let pane_w = f32::from(bounds.size.width);
                let pane_h = f32::from(bounds.size.height);
                let width = (cell_w * 26.0)
                    .clamp(240.0, 640.0)
                    .min(pane_w - 8.0)
                    .max(1.0);
                let row_height = 22.0;
                let height = count as f32 * row_height + 8.0;
                // The caret is in grid space; the menu is positioned in pane
                // space, so the theme's inset is added here too.
                let inset = f32::from(padding);
                let x = (inset + frame.cursor.col as f32 * cell_w)
                    .min((pane_w - width).max(0.0))
                    .max(0.0);
                let mut y = inset + (frame.cursor.row as f32 + 1.0) * line_h;
                if y + height > pane_h {
                    y = (inset + frame.cursor.row as f32 * line_h - height).max(0.0);
                }
                let rows: Vec<_> = state
                    .candidates()
                    .iter()
                    .enumerate()
                    .map(|(index, candidate)| {
                        let selected = state.selected() == Some(index);
                        div()
                            .px_2()
                            .h(px(row_height))
                            .flex()
                            .items_center()
                            .truncate()
                            .text_xs()
                            .text_color(gpui::rgb(if selected {
                                theme.text
                            } else {
                                theme.text_secondary
                            }))
                            .when(selected, |this| this.bg(gpui::rgb(theme.selected)))
                            .child(candidate.clone())
                    })
                    .collect();
                Some(
                    div()
                        .absolute()
                        .left(px(x))
                        .top(px(y))
                        .w(px(width))
                        .py_1()
                        .rounded(px(theme.metrics().radius_md))
                        .bg(gpui::rgb(theme.panel_alt))
                        .border_1()
                        .border_color(gpui::rgb(theme.border_strong))
                        .flex()
                        .flex_col()
                        .overflow_hidden()
                        .children(rows),
                )
            });

        // A thin scrollback thumb on the right edge. Full-screen programs and
        // mouse-reporting apps have no scrollback of their own, so they keep
        // the wheel for the program.
        let search_field = self.search_field.clone();
        let search_bounds = self.search_bounds.clone();
        let dragging = self.scrollbar_grab.is_some();
        self.scrollbar.set_dragging(dragging);
        // Read the hovered state from the live pointer rather than keeping it in a
        // window-level listener: the listener ran for every mouse event of every pane,
        // while this derivation costs one hit test per painted pane. `on_mouse_move`
        // requests the frame when the value flips, and any frame requested for another
        // reason already paints the right width.
        let hovered = !dragging
            && window.is_window_hovered()
            && self.scrollbar_hover_at(window.mouse_position());
        self.scrollbar.set_hovered(hovered);
        let visible = self.scrollbar.is_visible();
        let thumb_color = if dragging {
            gpui::rgb(theme.muted)
        } else {
            gpui::rgb(theme.faint)
        };
        let scrollbar =
            (visible && !frame.modes.mouse_reporting() && !frame.modes.alternate_screen)
                .then(|| scrollbar_thumb(frame.history_size, frame.display_offset, frame.rows))
                .flatten()
                .map(|(top, height)| {
                    // The hit band stays wide while the thumb is visible, so the
                    // pointer never has to find a hairline target.
                    div()
                        .absolute()
                        .top(relative(top))
                        .right(px(0.0))
                        .w(px(self.style.scrollbar_width))
                        .h(relative(height))
                        .rounded(px(theme.metrics().radius_sm))
                        .bg(thumb_color)
                });

        let exited = self.exit.is_some();
        let bell = self
            .bell_until
            .is_some_and(|until| until > std::time::Instant::now());
        let focus = self.focus_handle.clone();
        let entity = cx.entity();
        let pending_bounds = self.pending_bounds.clone();
        let painted_bounds = self.painted_bounds.clone();
        div()
            .size_full()
            .relative()
            .overflow_hidden()
            .track_focus(&self.focus_handle)
            .cursor(CursorStyle::IBeam)
            .on_key_down(cx.listener(Self::on_key_down))
            .on_mouse_down(MouseButton::Left, cx.listener(Self::on_mouse_down))
            .on_mouse_move(cx.listener(Self::on_mouse_move))
            .on_mouse_up(MouseButton::Left, cx.listener(Self::on_mouse_up))
            .on_mouse_up_out(MouseButton::Left, cx.listener(Self::on_mouse_up_out))
            .on_mouse_down(MouseButton::Right, cx.listener(Self::on_right_mouse_down))
            .on_mouse_up(MouseButton::Right, cx.listener(Self::on_right_mouse_up))
            .on_mouse_down(MouseButton::Middle, cx.listener(Self::on_middle_mouse_down))
            .on_mouse_up(MouseButton::Middle, cx.listener(Self::on_middle_mouse_up))
            .on_scroll(cx.listener(Self::on_wheel))
            .child(element)
            .children(bell.then(|| {
                // Visual bell: a short accent border, drawn as an overlay so
                // the grid does not shift by a pixel while it shows.
                div()
                    .absolute()
                    .top(px(0.0))
                    .left(px(0.0))
                    .size_full()
                    .border_1()
                    .border_color(gpui::rgb(theme.accent))
            }))
            .child(
                canvas(
                    |_, _, _| (),
                    move |bounds, (), window, cx| {
                        window.handle_input(
                            &focus,
                            ElementInputHandler::new(bounds, entity.clone()),
                            cx,
                        );
                        // The sizing probe: the painted element only draws the
                        // frame, while the view owns the session. Paint must not
                        // re-enter the entity, so the measured bounds go through
                        // `pending_bounds` and a `defer` applies them right after
                        // this draw.
                        //
                        // `Window::refresh` is ignored while a window is drawing.
                        // An earlier version relied on it and therefore waited for
                        // the next unrelated repaint: zooming a pane grew the pane
                        // area, but the terminal kept the old row/column count
                        // until something else happened to paint.
                        let resized = {
                            let mut painted = painted_bounds
                                .lock()
                                .unwrap_or_else(|poisoned| poisoned.into_inner());
                            let resized = *painted != Some(bounds);
                            if resized {
                                *painted = Some(bounds);
                            }
                            resized
                        };
                        if resized {
                            *pending_bounds
                                .lock()
                                .unwrap_or_else(|poisoned| poisoned.into_inner()) =
                                Some((bounds, cell_width.into(), line_height.into()));
                            // Apply the grid resize after this draw, so the
                            // session starts reflowing before the next frame
                            // instead of waiting for an unrelated repaint. The
                            // view is a weak handle: the pane can close first.
                            let view = entity.downgrade();
                            let slot = pending_bounds.clone();
                            window.defer(cx, move |_window, cx| {
                                let pending = slot
                                    .lock()
                                    .unwrap_or_else(|poisoned| poisoned.into_inner())
                                    .take();
                                let Some((bounds, cell_width, line_height)) = pending else {
                                    return;
                                };
                                let _ = view.update(cx, |this, _cx| {
                                    let (cols, rows) = grid_size(
                                        bounds,
                                        px(cell_width),
                                        px(line_height),
                                        px(this.style.padding),
                                    );
                                    this.apply_bounds(bounds, cols, rows, cell_width, line_height);
                                });
                            });
                        }
                        // A grabbed scrollbar thumb keeps following the pointer
                        // after it leaves the pane (or the window): GPUI's
                        // per-element move events stop at the hitbox edge, the
                        // platform does not. Both listeners exist only while the
                        // thumb is grabbed; registering them every frame made the
                        // move handler run for every mouse event of every pane,
                        // drag or not.
                        //
                        // GPUI invokes window listeners in both the capture and
                        // bubble phases, so each listener acts on bubble only;
                        // without the filter every move ran twice (two scroll
                        // commands per drag step) and the capture-phase mouse-up
                        // cleared the grab before `on_mouse_up` could see it.
                        if dragging {
                            window.on_mouse_event({
                                let entity = entity.clone();
                                move |event: &gpui::MouseUpEvent, phase, _, cx| {
                                    if phase != gpui::DispatchPhase::Bubble {
                                        return;
                                    }
                                    entity.update(cx, |this, cx| {
                                        // Releases over the pane belong to
                                        // `on_mouse_up` / `on_mouse_up_out`; this
                                        // only ends a drag whose release never
                                        // reached the pane (pointer outside it).
                                        if this.pointer_inside(event.position) {
                                            return;
                                        }
                                        if this.scrollbar_grab.take().is_some() {
                                            this.scrollbar.set_dragging(false);
                                            this.suppress_click_move = false;
                                            cx.notify();
                                        }
                                    });
                                }
                            });
                            window.on_mouse_event({
                                let entity = entity.clone();
                                move |event: &gpui::MouseMoveEvent, phase, _, cx| {
                                    if phase != gpui::DispatchPhase::Bubble {
                                        return;
                                    }
                                    let position = event.position;
                                    entity.update(cx, |this, cx| {
                                        // Moves over the pane belong to
                                        // `on_mouse_move`, which already scrolled
                                        // and asked for the frame.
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
                .top_0()
                .left_0()
                .size_full(),
            )
            .when_some(scrollbar, |this, bar| this.child(bar))
            .children(popup)
            .when(self.search_open, |this| match search_field {
                Some(field) => {
                    let count = if self.search_matches.is_empty() {
                        "0/0".to_string()
                    } else {
                        format!("{}/{}", self.search_index + 1, self.search_matches.len())
                    };
                    this.child(
                        div()
                            .absolute()
                            .top_2()
                            .right_2()
                            .w(px(380.0))
                            .flex()
                            .items_center()
                            .gap_2()
                            .text_xs()
                            .child(div().flex_1().min_w(px(0.0)).child(field))
                            .child(div().text_color(gpui::rgb(theme.muted)).child(count))
                            .child(
                                div()
                                    .id("terminal-search-close")
                                    .px_1()
                                    .text_sm()
                                    .text_color(gpui::rgb(theme.muted))
                                    .cursor_pointer()
                                    .hover(|style| style.text_color(gpui::rgb(theme.text)))
                                    .on_click(cx.listener(|this, _event, window, cx| {
                                        this.close_search(window, cx);
                                    }))
                                    .child("×"),
                            )
                            .child(
                                canvas(
                                    |_, _, _| (),
                                    move |bounds, (), _, _| {
                                        if let Ok(mut slot) = search_bounds.lock() {
                                            *slot = Some(bounds);
                                        }
                                    },
                                )
                                .absolute()
                                .top_0()
                                .left_0()
                                .size_full(),
                            ),
                    )
                }
                None => this,
            })
            .when(self.error.is_some(), |this| {
                this.child(
                    div()
                        .absolute()
                        .left_2()
                        .right_2()
                        .bottom_2()
                        .p_2()
                        .rounded(px(theme.metrics().radius_md))
                        .bg(gpui::rgb(theme.danger_bg))
                        .text_color(gpui::rgb(theme.danger_text))
                        .text_sm()
                        .child(self.error.clone().unwrap_or_default()),
                )
            })
            .when(exited, |this| {
                this.child(
                    div()
                        .absolute()
                        .left_0()
                        .right_0()
                        .bottom_0()
                        .p_2()
                        .flex()
                        .justify_center()
                        .bg(theme.bg_overlay())
                        .text_color(gpui::rgb(theme.muted))
                        .text_sm()
                        .child(match self.exit {
                            Some(Some(code)) => format!("process exited with code {code}"),
                            _ => "process exited".to_string(),
                        }),
                )
            })
    }
}

fn translate_mouse_button(button: gpui::MouseButton) -> Option<cob_term::MouseButton> {
    match button {
        MouseButton::Left => Some(cob_term::MouseButton::Left),
        MouseButton::Middle => Some(cob_term::MouseButton::Middle),
        MouseButton::Right => Some(cob_term::MouseButton::Right),
        _ => None,
    }
}

/// The range GPUI reports to the native IME. A live composition is marked even
/// when its preedit is empty, so Windows keeps editing keys in the IME.
fn ime_marked_range(composing: bool, preedit: &str) -> Option<Range<usize>> {
    composing.then(|| 0..preedit.encode_utf16().count())
}

/// Convert a UTF-16 offset from the platform input handler to a UTF-8 byte
/// boundary. An offset inside a surrogate pair is invalid rather than silently
/// rounding to a nearby character.
fn utf16_to_byte(text: &str, index: usize) -> Option<usize> {
    if index == 0 {
        return Some(0);
    }
    let mut utf16 = 0;
    for (byte, ch) in text.char_indices() {
        utf16 += ch.len_utf16();
        if utf16 == index {
            return Some(byte + ch.len_utf8());
        }
        if utf16 > index {
            return None;
        }
    }
    (utf16 == index).then_some(text.len())
}

fn link_at(frame: &Frame, row: usize, col: usize) -> Option<String> {
    // An explicit OSC 8 span wins over guessing a URL from the text: the
    // visible label need not look like a URL at all.
    if let Some(uri) = frame.hyperlink(row, col) {
        return Some(uri.to_string());
    }
    let text = frame.row_text(row);
    for found in LINK_RE.find_iter(&text) {
        let start = text[..found.start()].chars().count();
        let end = text[..found.end()].chars().count();
        if col >= start && col < end {
            return Some(
                found
                    .as_str()
                    .trim_end_matches(['.', ',', ';', ':', ')', ']', '}'])
                    .to_string(),
            );
        }
    }
    None
}

/// Whether a selection covers more than the single cell placed on mouse-down.
/// A drag that starts and ends on the same cell must not overwrite the
/// clipboard.
fn selection_spans_text(selection: Selection) -> bool {
    let selection = selection.normalized();
    selection.start != selection.end
}

/// The text a copy-on-select drag should place on the clipboard, or `None`
/// when the drag did not select anything worth copying (no selection, a single
/// cell, or only cell padding).
fn copyable_selection_text(frame: &Frame, selection: Option<Selection>) -> Option<String> {
    let selection = selection?;
    if !selection_spans_text(selection) {
        return None;
    }
    let text = selected_text(frame, selection)?;
    (!text.is_empty()).then_some(text)
}

fn selection_copies_on_release(action: TerminalSelectionAction) -> bool {
    action != TerminalSelectionAction::KeepOnly
}

fn selection_keeps_after_release(
    action: TerminalSelectionAction,
    selection_has_text: bool,
) -> bool {
    selection_has_text && action != TerminalSelectionAction::CopyAndClear
}

fn right_click_action(
    action: TerminalRightClickAction,
    selection_has_text: bool,
) -> AuxClickAction {
    match action {
        TerminalRightClickAction::Paste => AuxClickAction::Paste,
        TerminalRightClickAction::CopyOrPaste if selection_has_text => AuxClickAction::Copy,
        TerminalRightClickAction::CopyOrPaste => AuxClickAction::Paste,
        TerminalRightClickAction::ShowMenu => AuxClickAction::ShowMenu,
        TerminalRightClickAction::None => AuxClickAction::None,
    }
}

fn middle_click_action(
    action: TerminalMiddleClickAction,
    selection_has_text: bool,
) -> AuxClickAction {
    match action {
        TerminalMiddleClickAction::None => AuxClickAction::None,
        TerminalMiddleClickAction::Paste => AuxClickAction::Paste,
        TerminalMiddleClickAction::CopyOrPaste if selection_has_text => AuxClickAction::Copy,
        TerminalMiddleClickAction::CopyOrPaste => AuxClickAction::Paste,
    }
}

/// Viewport selection for a scrollback match at the given display offset, or
/// `None` when the match is entirely outside the painted viewport.
///
/// The Ghostty backend reports matches that span a soft-wrapped row boundary;
/// such a match covers every row it touches, clamped to the viewport.
fn selection_for_match(frame: &Frame, hit: SearchMatch, offset: usize) -> Option<Selection> {
    let rows = frame.rows as usize;
    let cols = frame.cols as usize;
    if rows == 0 || cols == 0 {
        return None;
    }
    let start_row = hit.line + offset as i32;
    let end_row = hit.end_line.max(hit.line) + offset as i32;
    if end_row < 0 || start_row >= rows as i32 {
        return None;
    }
    let start = if start_row < 0 {
        (0, 0)
    } else {
        (start_row as usize, hit.start_col.min(cols - 1))
    };
    let end = if end_row >= rows as i32 {
        (rows - 1, cols - 1)
    } else {
        (end_row as usize, hit.end_col.min(cols - 1))
    };
    Some(Selection { start, end })
}

/// Display offset that makes a match visible. A line already in view keeps the
/// current offset (no surprise jump); a history line gets a third of the
/// viewport as context above it.
fn match_scroll_offset(frame: &Frame, hit: SearchMatch) -> usize {
    let rows = frame.rows as i32;
    let row = hit.line + frame.display_offset as i32;
    if row >= 0 && row < rows {
        return frame.display_offset as usize;
    }
    if hit.line >= 0 {
        return 0;
    }
    ((-hit.line - rows.max(1) / 3).max(0) as usize).min(frame.history_size as usize)
}

fn selected_text(frame: &Frame, selection: Selection) -> Option<String> {
    let selection = selection.normalized();
    let mut rows = Vec::new();
    for row in selection.start.0..=selection.end.0 {
        if row >= frame.rows as usize {
            break;
        }
        let start = if row == selection.start.0 {
            selection.start.1
        } else {
            0
        };
        let end = if row == selection.end.0 {
            selection.end.1
        } else {
            frame.cols.saturating_sub(1) as usize
        };
        let mut line = String::new();
        for col in start..=end {
            if let Some(cell) = frame.cell(row, col) {
                line.push_str(&cell.text());
            }
        }
        rows.push(line.trim_end().to_string());
    }
    (!rows.is_empty()).then(|| rows.join("\n"))
}

/// One arrow-key move per typed character. `right_half` places the caret after
/// the clicked character instead of before it, which is what makes clicking
/// the right side of a glyph feel like a text editor.
///
/// Only the cursor row is editable this way: clicks on output belong to text
/// selection, and the pane refuses to edit while a full-screen or
/// mouse-reporting program owns the terminal.
fn caret_move(frame: &Frame, row: usize, col: usize, right_half: bool) -> Option<(bool, usize)> {
    if frame.modes.mouse_reporting() || frame.modes.alternate_screen || frame.display_offset != 0 {
        return None;
    }
    if !frame.cursor.visible || row != frame.cursor.row as usize || col >= frame.cols as usize {
        return None;
    }
    let boundary = (col + usize::from(right_half)).min(row_content_end(frame, row));
    let target = char_index(frame, row, boundary);
    let current = char_index(frame, row, frame.cursor.col as usize);
    match target.cmp(&current) {
        std::cmp::Ordering::Greater => Some((true, target - current)),
        std::cmp::Ordering::Less => Some((false, current - target)),
        std::cmp::Ordering::Equal => None,
    }
}

/// One past the last non-blank cell of a row, but never before the cursor:
/// clicks in the empty space to the right of the input must land at the end of
/// the line instead of counting padding cells as characters.
fn row_content_end(frame: &Frame, row: usize) -> usize {
    let cols = frame.cols as usize;
    let last_text = (0..cols)
        .rev()
        .find(|col| {
            frame
                .cell(row, *col)
                .is_some_and(|cell| !cell.spacer && (cell.ch != ' ' || !cell.zero.is_empty()))
        })
        .map(|col| col + 1)
        .unwrap_or(0);
    last_text.max((frame.cursor.col as usize).min(cols))
}

/// Number of characters whose left edge is before `boundary`. The right half
/// of a double-width character is a spacer and must not be counted twice.
fn char_index(frame: &Frame, row: usize, boundary: usize) -> usize {
    (0..boundary.min(frame.cols as usize))
        .filter(|col| frame.cell(row, *col).is_some_and(|cell| !cell.spacer))
        .count()
}

/// Whether a bare `Ctrl+V` pastes instead of being sent as `^V`.
///
/// The conservative rule: a program that switched the pane to the alternate
/// screen (vim, less, nano, emacs, tmux, ...) owns `Ctrl+V`, because that is
/// its own binding. A shell prompt is not in the alternate screen and pastes.
/// A detected agent (Claude Code, Codex, ...) stays on the normal screen and
/// expects pasted text, so it keeps paste even if its UI does switch screens.
fn ctrl_v_is_paste(alternate_screen: bool, agent_running: bool) -> bool {
    !alternate_screen || agent_running
}

/// GPUI's modifier set to the terminal encoder's copy.
fn translate_modifiers(modifiers: gpui::Modifiers) -> Modifiers {
    Modifiers {
        shift: modifiers.shift,
        ctrl: modifiers.control,
        alt: modifiers.alt,
        meta: modifiers.platform,
    }
}

fn translate_key(keystroke: &gpui::Keystroke) -> Option<(Key, Modifiers)> {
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
            if let Some(text) = &keystroke.key_char {
                if let Some(ch) = text.chars().next() {
                    if !ch.is_control() {
                        return Some((Key::Char(ch), mods));
                    }
                }
            }
            let mut chars = key.chars();
            let ch = chars.next()?;
            if chars.next().is_some() || ch.is_control() {
                return None;
            }
            Key::Char(ch)
        }
    };

    // On layouts where the logical key differs from the typed character, the
    // typed character wins for printable input.
    if let Key::Char(_) = base {
        if let Some(text) = &keystroke.key_char {
            if let Some(ch) = text.chars().next() {
                if !ch.is_control() && text.chars().count() == 1 {
                    return Some((Key::Char(ch), mods));
                }
            }
        }
    }
    Some((base, mods))
}

#[derive(Debug, PartialEq, Eq)]
enum ScrollAction {
    Older(i32),
    Newer(i32),
    Bottom,
}

/// Navigation keys while the viewport is scrolled up. `plain` means no
/// modifier is held: modified arrows stay with the shell.
fn scrollback_action(key: &str, plain: bool, rows: i32) -> Option<ScrollAction> {
    if !plain {
        return None;
    }
    let page = rows.saturating_sub(1).max(1);
    match key {
        "up" => Some(ScrollAction::Older(1)),
        "down" => Some(ScrollAction::Bottom),
        "pageup" => Some(ScrollAction::Older(page)),
        "pagedown" => Some(ScrollAction::Newer(page)),
        _ => None,
    }
}

/// Wheel lines to scroll for one event. Positive means "towards the top of
/// the scrollback"; every platform maps wheel-up to a positive y delta.
fn wheel_scroll_lines(delta: ScrollDelta) -> f32 {
    match delta {
        ScrollDelta::Lines(delta) => delta.y,
        ScrollDelta::Pixels(delta) => f32::from(delta.y) / 18.0,
    }
}

/// What one wheel event means for the pane, decided from the terminal modes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum WheelAction {
    /// The program asked for mouse reporting: report the notch as a button.
    Mouse(cob_term::MouseButton),
    /// A full-screen program without mouse reporting. The alternate screen
    /// has no scrollback to move, so the wheel becomes cursor keys, matching
    /// xterm's `alternateScroll` and every mainstream terminal.
    AlternateScroll {
        up: bool,
        lines: i32,
    },
    /// The normal screen: move this pane's scrollback viewport.
    Scrollback(i32),
    Nothing,
}

fn wheel_action(delta: ScrollDelta, modes: Modes) -> WheelAction {
    let lines = wheel_scroll_lines(delta).round() as i32;
    if lines == 0 {
        // A horizontal-only or sub-line event must not become wheel-down:
        // some platforms send `y == 0` for a sideways gesture.
        return WheelAction::Nothing;
    }
    if modes.mouse_reporting() {
        // One notch is one button event whatever line distance the platform
        // reports; only the direction matters.
        let button = if lines > 0 {
            cob_term::MouseButton::WheelUp
        } else {
            cob_term::MouseButton::WheelDown
        };
        return WheelAction::Mouse(button);
    }
    if modes.alternate_screen {
        // Cap a single event so a fast trackpad flick cannot flood the
        // session with hundreds of key sequences.
        return WheelAction::AlternateScroll {
            up: lines > 0,
            lines: lines.abs().min(10),
        };
    }
    WheelAction::Scrollback(lines * 3)
}

/// Shortest thumb, as a fraction of the terminal height, so a very long
/// scrollback still leaves something to grab.
const MIN_SCROLLBAR_THUMB: f32 = 0.06;

/// Whether `x` is inside the scrollbar's hover/click band of a pane whose
/// right edge is `right`. The band is `width` pixels wide, which is the
/// theme's `scrollbar_width`; the thumb is painted exactly that wide while
/// hovered or dragged, so the visible target and the click target agree. The
/// band must stop at the pane edge: a lower bound alone kept the thumb widened
/// after the pointer crossed into the pane to the right.
fn scrollbar_hit(x: f32, right: f32, width: f32) -> bool {
    x >= right - width && x <= right
}

/// `(top, height)` of the scrollback thumb, both as fractions of the terminal
/// height. `display_offset` counts lines scrolled up from the live screen.
fn scrollbar_thumb(history_size: usize, display_offset: usize, rows: u16) -> Option<(f32, f32)> {
    if history_size == 0 || rows == 0 {
        return None;
    }
    let total = (history_size + rows as usize) as f32;
    let height = (rows as f32 / total).clamp(MIN_SCROLLBAR_THUMB, 1.0);
    let scrolled = history_size.saturating_sub(display_offset) as f32 / history_size as f32;
    Some(((1.0 - height) * scrolled, height))
}

/// Display offset for a pointer on the scrollbar track. `grab` is the
/// pointer's offset inside the thumb, in pixels; the thumb's top follows the
/// pointer minus `grab`, clamped to the track.
fn scrollbar_offset(
    pointer_y: f32,
    track_top: f32,
    track_height: f32,
    thumb_height: f32,
    grab: f32,
    history: usize,
) -> usize {
    if history == 0 {
        return 0;
    }
    let travel = track_height - thumb_height;
    if travel <= 0.0 {
        return 0;
    }
    let thumb_top = (pointer_y - track_top - grab).clamp(0.0, travel);
    let fraction = thumb_top / travel;
    ((history as f32 * (1.0 - fraction)).round() as usize).min(history)
}

/// Whether a detected agent is actually showing its UI.
///
/// The process probe can attribute an agent that is running in the background
/// (or one that a multiplexed server exposed through our session's subtree);
/// the pane is then a plain shell prompt and Tab belongs to the shell. Screen
/// evidence tells the two cases apart. An agent without a screen manifest has
/// no evidence to consult, so it keeps owning the line.
fn agent_owns_screen(meta: &SessionMeta) -> bool {
    if meta.agent.is_none() {
        return false;
    }
    let evidence = &meta.diagnostics;
    !evidence.has_manifest
        || evidence.screen_rule.is_some()
        || evidence.visible_idle
        || evidence.visible_blocker
        || evidence.visible_working
        || evidence.integration.is_some()
}

/// Whether a command below the shell is consuming terminal input.
///
/// An unobserved process table must not disable completion: platforms without
/// a local process backend still rely on the screen-mode checks above.
fn child_process_owns_terminal(activity: ProcessActivity) -> bool {
    activity.observed && activity.is_running()
}

/// What `completion_action` returns for a key.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum CompletionAction {
    Next,
    Previous,
    Accept,
    Cancel,
}

/// Whether the key carries printable text, which reaches the pane through
/// WM_CHAR instead of the key handler. `key_char` is GPUI's one-character text
/// for the key; control characters (Enter, Tab, Backspace) must not count or
/// the pane would never forward them. Modified chords belong to the shell or
/// the app, not to text input.
fn is_plain_text_key(keystroke: &gpui::Keystroke, mods: &Modifiers) -> bool {
    if mods.ctrl || mods.alt || mods.meta {
        return false;
    }
    keystroke.key_char.as_deref().is_some_and(|text| {
        let mut chars = text.chars();
        matches!((chars.next(), chars.next()), (Some(ch), None) if !ch.is_control())
    })
}

/// Navigation a key means inside the completion menu.
///
/// `selected` says whether a row is already highlighted. A list that only
/// appeared while typing has none: it never takes Up/Down (those recall the
/// shell's own history). Tab starts navigating a list, Right accepts the
/// highlighted row, and Escape dismisses it. Enter is never a menu key: the
/// highlighted row is already on the line, so Enter always runs the line.
///
/// `solo` says the menu holds a single candidate, so there is no list to choose
/// from: Tab then accepts that row exactly like Right, instead of staying open
/// with nothing to move to.
///
/// Menu keys are bare: with Ctrl, Alt or Cmd the chord belongs to the shell or
/// to an app shortcut.
fn completion_action(
    key: &str,
    mods: Modifiers,
    selected: bool,
    solo: bool,
) -> Option<CompletionAction> {
    if mods.ctrl || mods.alt || mods.meta {
        return None;
    }
    match key {
        "tab" if selected && solo => Some(CompletionAction::Accept),
        "tab" if mods.shift => Some(CompletionAction::Previous),
        "tab" => Some(CompletionAction::Next),
        "down" => selected.then_some(CompletionAction::Next),
        "up" => selected.then_some(CompletionAction::Previous),
        "right" => selected.then_some(CompletionAction::Accept),
        "escape" => Some(CompletionAction::Cancel),
        _ => None,
    }
}

/// Whether the key asks the shell to recall a history entry. The mirror cannot
/// replay that edit, and the grid still shows the line from before the recall,
/// so the suggestion list must not be rebuilt from it right away.
fn recalls_shell_history(key: Key, mods: Modifiers) -> bool {
    match key {
        Key::Up | Key::Down => !mods.ctrl && !mods.alt && !mods.meta,
        // PSReadLine runs in Emacs mode: C-p/C-n walk the shell's history.
        Key::Char('p') | Key::Char('n') => mods.ctrl && !mods.alt && !mods.meta,
        _ => false,
    }
}

/// Mirror of the shell's editable input line.
///
/// The completion prefix must be the text the shell has, not the last keys the
/// pane sent: the shell can recall its own history, redraw the prompt or
/// complete a word itself. `anchor` records where the prompt ended when the
/// line began, so the line can be re-read from the grid after an edit the
/// mirror cannot replay. `text` is the fast path for the suggestion list, and
/// it is what Enter records **only while the mirror replayed every edit**: text
/// adopted from the grid can still show the line as it was before a key the
/// shell has not echoed yet (see [`InputLine::adopted`]).
#[derive(Debug, Default)]
struct InputLine {
    /// Grid position of the prompt end when this line started.
    anchor: Option<(u16, u16)>,
    /// Our copy of the line; `None` after an edit that is not modelled.
    text: Option<String>,
    /// `text` was read back from the grid to build the suggestion list, not
    /// replayed from our own keys. The shell may not have echoed a forwarded
    /// key yet, so the grid can still show the previous line: entering it as
    /// the command would record `cd sc` after Tab completed it to
    /// `cd .\scripts`.
    adopted: bool,
    /// Caret position as a char index into `text`.
    caret: usize,
    /// A line has been started (input was sent) since the last Enter/interrupt.
    active: bool,
}

impl InputLine {
    fn reset(&mut self) {
        *self = Self::default();
    }

    /// Forget where the prompt was, keeping the tracked text (a resize or a
    /// screen clear moves the prompt but not the line).
    fn clear_anchor(&mut self) {
        self.anchor = None;
    }

    /// The first input of a new line: remember the prompt end and start an
    /// empty mirror. Every key that edits the line updates this copy, so Tab
    /// and Enter do not have to wait for the echo to reach a frame.
    fn begin(&mut self, anchor: Option<(u16, u16)>) {
        if self.active {
            return;
        }
        self.active = true;
        self.anchor = anchor;
        self.text = Some(String::new());
        self.adopted = false;
        self.caret = 0;
    }

    /// Mark the tracked text unknown while keeping the line active.
    fn forget(&mut self) {
        self.text = None;
        self.adopted = false;
        self.caret = 0;
    }

    /// The text this pane sent itself: it is the line's authority for Enter.
    fn set(&mut self, text: &str) {
        self.text = Some(text.to_string());
        self.adopted = false;
        self.caret = text.chars().count();
    }

    /// Take the line from the grid for the suggestion list. Adopted text is
    /// never recorded: the grid lags the keys this pane forwards, so right
    /// after Tab or an arrow key it still shows the line from before.
    fn adopt(&mut self, text: &str) {
        self.text = Some(text.to_string());
        self.adopted = true;
        self.caret = text.chars().count();
    }

    /// The tracked line with the caret at its end, whoever built it.
    fn text_at_end(&self) -> Option<&str> {
        let text = self.text.as_deref()?;
        (self.caret == text.chars().count()).then_some(text)
    }

    /// The tracked line, but only when the mirror replayed every edit and the
    /// caret sits at its end: a prefix read with the caret in the middle would
    /// leave the tail behind on replace. Adopted text is excluded because its
    /// caret says nothing about what the shell actually holds.
    fn known(&self) -> Option<&str> {
        if self.adopted {
            return None;
        }
        self.text_at_end()
    }

    /// Whether the tracked caret sits at the end (or there is no line yet).
    fn at_end(&self) -> bool {
        self.text
            .as_ref()
            .is_none_or(|text| self.caret == text.chars().count())
    }

    fn insert(&mut self, text: &str) {
        let Some(line) = &mut self.text else {
            return;
        };
        let at = byte_index(line, self.caret);
        line.insert_str(at, text);
        self.caret += text.chars().count();
    }

    fn backspace(&mut self) {
        let Some(line) = &mut self.text else {
            return;
        };
        if self.caret == 0 {
            return;
        }
        let from = byte_index(line, self.caret - 1);
        let to = byte_index(line, self.caret);
        line.replace_range(from..to, "");
        self.caret -= 1;
    }

    fn delete(&mut self) {
        let Some(line) = &mut self.text else {
            return;
        };
        if self.caret >= line.chars().count() {
            return;
        }
        let from = byte_index(line, self.caret);
        let to = byte_index(line, self.caret + 1);
        line.replace_range(from..to, "");
    }

    fn left(&mut self) {
        self.caret = self.caret.saturating_sub(1);
    }

    fn right(&mut self) {
        if let Some(line) = &self.text {
            self.caret = (self.caret + 1).min(line.chars().count());
        }
    }

    fn home(&mut self) {
        self.caret = 0;
    }

    fn end(&mut self) {
        self.caret = self.text.as_ref().map_or(0, |line| line.chars().count());
    }

    fn kill_to_end(&mut self) {
        if let Some(line) = &mut self.text {
            let at = byte_index(line, self.caret);
            line.truncate(at);
        }
    }

    fn kill_to_start(&mut self) {
        if let Some(line) = &mut self.text {
            let at = byte_index(line, self.caret);
            line.replace_range(..at, "");
            self.caret = 0;
        }
    }

    /// Ctrl+W: trailing whitespace, then the word before the caret.
    fn kill_word(&mut self) {
        let Some(line) = &mut self.text else {
            return;
        };
        let chars: Vec<char> = line.chars().collect();
        let mut start = self.caret.min(chars.len());
        while start > 0 && chars[start - 1].is_whitespace() {
            start -= 1;
        }
        while start > 0 && !chars[start - 1].is_whitespace() {
            start -= 1;
        }
        let from = byte_index(line, start);
        let to = byte_index(line, self.caret.min(chars.len()));
        line.replace_range(from..to, "");
        self.caret = start;
    }
}

/// Byte offset of a char index, clamped to the end of the string.
fn byte_index(text: &str, char_index: usize) -> usize {
    text.char_indices()
        .nth(char_index)
        .map(|(offset, _)| offset)
        .unwrap_or(text.len())
}

/// The text between a recorded prompt end and the cursor, joining wrapped
/// rows. `None` when the anchor cannot describe the cursor row.
fn line_from_frame(frame: &Frame, anchor: (u16, u16)) -> Option<String> {
    let (anchor_row, anchor_col) = anchor;
    let cursor_row = frame.cursor.row;
    if anchor_row > cursor_row {
        return None;
    }
    let mut line = String::new();
    for row in anchor_row..=cursor_row {
        let start = if row == anchor_row {
            anchor_col as usize
        } else {
            0
        };
        let end = if row == cursor_row {
            frame.cursor.col as usize
        } else {
            frame.cols as usize
        };
        if start > end || end > frame.cols as usize {
            return None;
        }
        for col in start..end {
            if let Some(cell) = frame.cell(row as usize, col) {
                cell.push_text_into(&mut line);
            }
        }
    }
    Some(line)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn style() -> TerminalStyle {
        TerminalStyle {
            palette: cob_term::Palette::default(),
            font_family: SharedString::from("Test Mono"),
            font_size: 14.0,
            padding: 6.0,
            scrollbar_width: 8.0,
            frosted_panes: false,
            behind: None,
            selection_action: TerminalSelectionAction::CopyAndClear,
            right_click_action: TerminalRightClickAction::Paste,
            middle_click_action: TerminalMiddleClickAction::None,
        }
    }

    #[test]
    fn ime_utf16_ranges_land_on_utf8_character_boundaries() {
        let text = "ni好🙂";
        assert_eq!(utf16_to_byte(text, 0), Some(0));
        assert_eq!(utf16_to_byte(text, 2), Some(2));
        assert_eq!(utf16_to_byte(text, 3), Some(5));
        assert_eq!(utf16_to_byte(text, 5), Some(text.len()));
        assert_eq!(utf16_to_byte(text, 4), None, "inside a surrogate pair");
        assert_eq!(utf16_to_byte(text, 6), None, "past the preedit");
    }

    #[test]
    fn an_empty_ime_composition_keeps_editing_and_commit_keys_marked() {
        // Sogou can own the pinyin in its own popup and leave the application
        // preedit empty. Reporting no marked range here sends Backspace to the
        // shell and lets Enter submit the agent prompt instead of committing
        // the pinyin through the IME.
        assert_eq!(ime_marked_range(true, ""), Some(0..0));
        assert_eq!(ime_marked_range(true, "shijie"), Some(0..6));
        assert_eq!(ime_marked_range(false, ""), None);
        assert_eq!(ime_marked_range(false, "shijie"), None);
    }

    /// Printable keys are the ones GPUI turns into WM_CHAR; everything else
    /// (Enter, Tab, Backspace, modified chords) must keep the key path. The
    /// completion menu now leaves printable keys to the input handler, so the
    /// two paths must agree on what "printable" means.
    #[test]
    fn a_key_with_printable_text_is_left_to_the_input_handler() {
        fn key(key: &str, key_char: Option<&str>) -> gpui::Keystroke {
            gpui::Keystroke {
                modifiers: gpui::Modifiers::default(),
                key: key.to_string(),
                key_char: key_char.map(str::to_string),
            }
        }
        let plain = Modifiers::default();
        assert!(is_plain_text_key(&key("a", Some("a")), &plain));
        assert!(is_plain_text_key(&key("space", Some(" ")), &plain));
        assert!(!is_plain_text_key(&key("enter", Some("\r")), &plain));
        assert!(
            !is_plain_text_key(&key("a", None), &plain),
            "a key without text (Backspace, arrows) is forwarded by the key path"
        );
        let ctrl = Modifiers {
            ctrl: true,
            ..Modifiers::default()
        };
        assert!(
            !is_plain_text_key(&key("a", Some("a")), &ctrl),
            "a modified chord belongs to the shell or an app shortcut"
        );
    }

    /// P4-5: the style splits into "push the palette" and "invalidate the
    /// grid", and neither fires when nothing changed.
    #[test]
    fn a_style_change_is_split_into_palette_and_metrics() {
        let base = style();
        assert!(base.change_from(&base).is_none());

        let mut recoloured = base.clone();
        // Decimal components: a hex literal here would trip the
        // "no colour literals outside theme.rs" audit.
        recoloured.palette.background = cob_term::Rgb::new(1, 2, 3);
        let change = recoloured.change_from(&base);
        assert!(change.palette, "palette change detected");
        assert!(!change.metrics, "a colour does not resize the grid");

        for mutate in [
            (|style: &mut TerminalStyle| style.font_size = 15.0) as fn(&mut TerminalStyle),
            |style: &mut TerminalStyle| style.padding = 10.0,
            |style: &mut TerminalStyle| style.scrollbar_width = 12.0,
            |style: &mut TerminalStyle| style.font_family = SharedString::from("Other Mono"),
        ] {
            let mut changed = base.clone();
            mutate(&mut changed);
            let change = changed.change_from(&base);
            assert!(change.metrics, "metric change must re-measure the grid");
            assert!(!change.palette, "metrics do not touch the actor palette");
        }

        // The frosted surface is a paint-only change: no palette push and no
        // resize, but the view must repaint.
        // The colour behind the pane decides whether the pane fill is elided,
        // so a change there must repaint even though the palette is identical.
        let mut moved = base.clone();
        moved.behind = Some((10 << 16) | (14 << 8) | 20);
        let change = moved.change_from(&base);
        assert!(change.behind, "the surface behind the pane changed");
        assert!(!change.palette && !change.metrics && !change.material);

        let mut frosted = base.clone();
        frosted.frosted_panes = true;
        let change = frosted.change_from(&base);
        assert!(change.material, "a frosted surface must repaint");
        assert!(!change.palette && !change.metrics);

        let mut interaction = base.clone();
        interaction.selection_action = TerminalSelectionAction::CopyAndKeep;
        interaction.right_click_action = TerminalRightClickAction::CopyOrPaste;
        interaction.middle_click_action = TerminalMiddleClickAction::Paste;
        let change = interaction.change_from(&base);
        assert!(change.interaction, "terminal mouse policy changed");
        assert!(!change.palette && !change.metrics && !change.material && !change.behind);
    }

    #[test]
    fn the_style_reads_metrics_from_the_snapshot() {
        let theme = crate::theme::snapshot();
        let style = TerminalStyle::from_theme(&theme, "Test Mono", 13.0);
        assert_eq!(style.palette, theme.terminal());
        assert_eq!(style.padding, theme.metrics().terminal_padding);
        assert_eq!(style.scrollbar_width, theme.metrics().scrollbar_width);
        assert_eq!(style.font_size, 13.0);
    }

    fn frame_with(lines: &[&str]) -> Frame {
        let cols = lines
            .iter()
            .map(|line| line.chars().count())
            .max()
            .unwrap_or(0)
            .max(1) as u16;
        let rows = lines.len().max(1) as u16;
        let mut frame = Frame::empty(cols, rows);
        for (row, line) in lines.iter().enumerate() {
            for (col, ch) in line.chars().enumerate() {
                frame.cells[row * cols as usize + col].ch = ch;
            }
        }
        frame
    }

    #[test]
    fn a_search_match_maps_through_the_scroll_offset() {
        let frame = Frame::empty(20, 10);
        let hit = SearchMatch {
            line: -2,
            start_col: 4,
            end_line: -2,
            end_col: 6,
        };
        assert_eq!(
            selection_for_match(&frame, hit, 5),
            Some(Selection {
                start: (3, 4),
                end: (3, 6),
            })
        );
        // Outside the painted viewport.
        assert_eq!(selection_for_match(&frame, hit, 0), None);
    }

    #[test]
    fn a_wrapped_search_match_covers_every_row_it_touches() {
        let frame = Frame::empty(20, 10);
        let hit = SearchMatch {
            line: 2,
            start_col: 15,
            end_line: 3,
            end_col: 4,
        };
        assert_eq!(
            selection_for_match(&frame, hit, 0),
            Some(Selection {
                start: (2, 15),
                end: (3, 4),
            })
        );

        // A match that begins above the viewport is clamped to its first row,
        // and one that continues past the bottom ends at the last cell.
        let hit = SearchMatch {
            line: -1,
            start_col: 10,
            end_line: 20,
            end_col: 5,
        };
        assert_eq!(
            selection_for_match(&frame, hit, 0),
            Some(Selection {
                start: (0, 0),
                end: (9, 19),
            })
        );
    }

    #[test]
    fn a_search_match_scrolls_into_view_only_when_needed() {
        let mut frame = Frame::empty(20, 4);
        frame.history_size = 100;
        frame.display_offset = 0;

        // A live-screen line is already visible: keep the offset.
        let live = SearchMatch {
            line: 1,
            start_col: 0,
            end_line: 1,
            end_col: 1,
        };
        assert_eq!(match_scroll_offset(&frame, live), 0);

        // A history line far above gets a third of the viewport as context.
        let history = SearchMatch {
            line: -50,
            start_col: 0,
            end_line: -50,
            end_col: 1,
        };
        assert_eq!(match_scroll_offset(&frame, history), 49);

        // Already visible while scrolled up: do not move the viewport.
        frame.display_offset = 50;
        assert_eq!(match_scroll_offset(&frame, history), 50);
    }

    #[test]
    fn selected_text_covers_partial_and_full_rows() {
        let frame = frame_with(&["hello world", "second line"]);
        let selection = Selection {
            start: (0, 6),
            end: (1, 5),
        };
        assert_eq!(
            selected_text(&frame, selection).as_deref(),
            Some("world\nsecond")
        );

        let reversed = Selection {
            start: (1, 5),
            end: (0, 6),
        };
        assert_eq!(
            selected_text(&frame, reversed).as_deref(),
            Some("world\nsecond")
        );
    }

    #[test]
    fn plain_clicks_do_not_replace_the_clipboard() {
        let frame = frame_with(&["hello"]);
        assert_eq!(copyable_selection_text(&frame, None), None);
        assert_eq!(
            copyable_selection_text(
                &frame,
                Some(Selection {
                    start: (3, 7),
                    end: (3, 7),
                })
            ),
            None
        );
        assert!(!selection_spans_text(Selection {
            start: (3, 7),
            end: (3, 7),
        }));
        assert!(selection_spans_text(Selection {
            start: (0, 1),
            end: (0, 2),
        }));
        assert!(selection_spans_text(Selection {
            start: (2, 4),
            end: (1, 0),
        }));

        // Backwards drags still copy from the normalized range.
        assert_eq!(
            copyable_selection_text(
                &frame,
                Some(Selection {
                    start: (0, 3),
                    end: (0, 1),
                })
            )
            .as_deref(),
            Some("ell")
        );
    }

    #[test]
    fn selection_and_auxiliary_click_policies_are_explicit() {
        use TerminalMiddleClickAction::{
            CopyOrPaste as MiddleCopyOrPaste, None as MiddleNone, Paste as MiddlePaste,
        };
        use TerminalRightClickAction::{CopyOrPaste, None as RightNone, Paste, ShowMenu};
        use TerminalSelectionAction::{CopyAndClear, CopyAndKeep, KeepOnly};

        assert!(selection_copies_on_release(CopyAndClear));
        assert!(selection_copies_on_release(CopyAndKeep));
        assert!(!selection_copies_on_release(KeepOnly));

        assert!(!selection_keeps_after_release(CopyAndClear, true));
        assert!(selection_keeps_after_release(CopyAndKeep, true));
        assert!(selection_keeps_after_release(KeepOnly, true));
        assert!(!selection_keeps_after_release(CopyAndKeep, false));
        assert!(!selection_keeps_after_release(KeepOnly, false));

        assert_eq!(right_click_action(Paste, true), AuxClickAction::Paste);
        assert_eq!(right_click_action(CopyOrPaste, true), AuxClickAction::Copy);
        assert_eq!(
            right_click_action(CopyOrPaste, false),
            AuxClickAction::Paste
        );
        assert_eq!(right_click_action(ShowMenu, true), AuxClickAction::ShowMenu);
        assert_eq!(right_click_action(RightNone, true), AuxClickAction::None);

        assert_eq!(middle_click_action(MiddleNone, true), AuxClickAction::None);
        assert_eq!(
            middle_click_action(MiddlePaste, false),
            AuxClickAction::Paste
        );
        assert_eq!(
            middle_click_action(MiddleCopyOrPaste, true),
            AuxClickAction::Copy
        );
        assert_eq!(
            middle_click_action(MiddleCopyOrPaste, false),
            AuxClickAction::Paste
        );
    }

    #[test]
    fn whitespace_only_drags_do_not_clear_the_clipboard() {
        let frame = frame_with(&["   "]);
        assert_eq!(
            copyable_selection_text(
                &frame,
                Some(Selection {
                    start: (0, 0),
                    end: (0, 2),
                })
            ),
            None
        );
    }

    /// A frame wide enough to place the shell caret after the end of the text.
    fn caret_frame(lines: &[&str], cols: u16) -> Frame {
        let mut frame = Frame::empty(cols, lines.len().max(1) as u16);
        for (row, line) in lines.iter().enumerate() {
            for (col, ch) in line.chars().enumerate() {
                frame.cells[row * cols as usize + col].ch = ch;
            }
        }
        frame.cursor.visible = true;
        frame
    }

    #[test]
    fn clicking_the_input_line_moves_the_shell_caret() {
        let mut frame = caret_frame(&["PS D:\\> echo abc"], 40);
        frame.cursor.col = 16; // after "abc"

        // The left half of a cell puts the caret before that character; the
        // right half puts it after.
        assert_eq!(caret_move(&frame, 0, 8, false), Some((false, 8)));
        assert_eq!(caret_move(&frame, 0, 8, true), Some((false, 7)));
        assert_eq!(caret_move(&frame, 0, 12, false), Some((false, 4)));
        assert_eq!(caret_move(&frame, 0, 12, true), Some((false, 3)));

        // Empty space to the right of the input means "end of the line".
        assert_eq!(caret_move(&frame, 0, 30, false), None);
        assert_eq!(caret_move(&frame, 0, 16, false), None);

        // Clicking output on another row is selection, not caret placement.
        let mut frame = caret_frame(&["PS D:\\> echo abc", "done"], 40);
        frame.cursor.col = 16;
        assert_eq!(caret_move(&frame, 1, 2, false), None);

        // Moving forward uses right arrows.
        let mut frame = caret_frame(&["PS> echo abc"], 40);
        frame.cursor.col = 8; // after "echo"
        assert_eq!(caret_move(&frame, 0, 10, false), Some((true, 2)));
    }

    #[test]
    fn clicking_a_wide_character_counts_it_once() {
        let mut frame = Frame::empty(40, 1);
        for (col, ch) in "PS> ".chars().enumerate() {
            frame.cells[col].ch = ch;
        }
        // 中 and 文 occupy two cells each; the right cell is a spacer.
        frame.cells[4].ch = '中';
        frame.cells[4].wide = true;
        frame.cells[5].spacer = true;
        frame.cells[6].ch = '文';
        frame.cells[6].wide = true;
        frame.cells[7].spacer = true;
        frame.cells[8].ch = 'a';
        frame.cells[9].ch = 'b';
        frame.cells[10].ch = 'c';
        frame.cursor.visible = true;
        frame.cursor.col = 11; // after "abc"

        // Columns: 4/5 are 中, 6/7 are 文, 8/9/10 are a/b/c.
        assert_eq!(caret_move(&frame, 0, 4, false), Some((false, 5)));
        assert_eq!(caret_move(&frame, 0, 5, false), Some((false, 4)));
        assert_eq!(caret_move(&frame, 0, 7, false), Some((false, 3)));
        assert_eq!(caret_move(&frame, 0, 9, false), Some((false, 2)));
    }

    #[test]
    fn click_to_position_yields_to_full_screen_programs() {
        let mut frame = caret_frame(&["PS> echo"], 40);
        frame.cursor.col = 8;
        assert_eq!(caret_move(&frame, 0, 3, false), Some((false, 5)));

        frame.modes.alternate_screen = true;
        assert_eq!(caret_move(&frame, 0, 3, false), None);
        frame.modes.alternate_screen = false;

        frame.modes.mouse_mode = cob_term::MouseMode::Click;
        assert_eq!(caret_move(&frame, 0, 3, false), None);
        frame.modes.mouse_mode = cob_term::MouseMode::Off;

        frame.display_offset = 3;
        assert_eq!(caret_move(&frame, 0, 3, false), None);
        frame.display_offset = 0;

        frame.cursor.visible = false;
        assert_eq!(caret_move(&frame, 0, 3, false), None);
    }

    #[test]
    fn wheel_up_scrolls_into_the_scrollback() {
        assert!(wheel_scroll_lines(ScrollDelta::Lines(Point { x: 0.0, y: 3.0 })) > 0.0);
        assert!(wheel_scroll_lines(ScrollDelta::Lines(Point { x: 0.0, y: -3.0 })) < 0.0);
        assert!(
            wheel_scroll_lines(ScrollDelta::Pixels(Point {
                x: px(0.0),
                y: px(18.0)
            })) > 0.0
        );
    }

    /// One wheel notch, as Windows reports it.
    fn notch(up: bool) -> ScrollDelta {
        ScrollDelta::Lines(Point {
            x: 0.0,
            y: if up { 3.0 } else { -3.0 },
        })
    }

    #[test]
    fn the_wheel_follows_the_program_and_the_screen() {
        // Normal screen, no mouse: scroll this pane's history.
        assert_eq!(
            wheel_action(notch(true), Modes::default()),
            WheelAction::Scrollback(9)
        );
        // A zero vertical delta is not a wheel-down.
        assert_eq!(
            wheel_action(
                ScrollDelta::Lines(Point { x: 3.0, y: 0.0 }),
                Modes::default()
            ),
            WheelAction::Nothing
        );
        // Mouse-reporting program: one button event per notch.
        let mouse = Modes {
            mouse_mode: cob_term::MouseMode::Click,
            ..Modes::default()
        };
        assert_eq!(
            wheel_action(notch(true), mouse),
            WheelAction::Mouse(cob_term::MouseButton::WheelUp)
        );
        assert_eq!(
            wheel_action(notch(false), mouse),
            WheelAction::Mouse(cob_term::MouseButton::WheelDown)
        );
        // Full-screen program without mouse (vim's default, less, htop):
        // there is no scrollback to move, so the wheel becomes cursor keys.
        let alt = Modes {
            alternate_screen: true,
            ..Modes::default()
        };
        assert_eq!(
            wheel_action(notch(true), alt),
            WheelAction::AlternateScroll { up: true, lines: 3 }
        );
        assert_eq!(
            wheel_action(notch(false), alt),
            WheelAction::AlternateScroll {
                up: false,
                lines: 3
            }
        );
        // Mouse reporting wins over the alternate screen: vim with
        // `set mouse=a` gets mouse events, not arrows.
        let alt_mouse = Modes {
            alternate_screen: true,
            mouse_mode: cob_term::MouseMode::Click,
            ..Modes::default()
        };
        assert_eq!(
            wheel_action(notch(true), alt_mouse),
            WheelAction::Mouse(cob_term::MouseButton::WheelUp)
        );
        // A fast trackpad flick is capped so one event cannot flood the PTY.
        let flick = ScrollDelta::Lines(Point { x: 0.0, y: 80.0 });
        assert_eq!(
            wheel_action(flick, alt),
            WheelAction::AlternateScroll {
                up: true,
                lines: 10
            }
        );
    }

    #[test]
    fn scrollbar_thumb_tracks_history_and_viewport() {
        assert_eq!(scrollbar_thumb(0, 0, 24), None);

        let (top, height) = scrollbar_thumb(100, 0, 24).unwrap();
        assert!((top + height - 1.0).abs() < 1e-6, "bottom-aligned");
        assert!(height >= 0.06);

        let (top, _) = scrollbar_thumb(100, 100, 24).unwrap();
        assert!(top.abs() < 1e-6, "top-aligned");

        let (top, height) = scrollbar_thumb(100, 50, 24).unwrap();
        assert!(top > 0.0 && top + height < 1.0);
    }

    #[test]
    fn scrollbar_hover_stops_at_the_pane_edge() {
        // The band covers six pixels inside the right edge...
        assert!(super::scrollbar_hit(94.0, 100.0, 6.0));
        assert!(super::scrollbar_hit(100.0, 100.0, 6.0));
        assert!(!super::scrollbar_hit(93.0, 100.0, 6.0));
        // ...and ends there: the pane to the right must not keep it widened.
        assert!(!super::scrollbar_hit(100.5, 100.0, 6.0));
        assert!(!super::scrollbar_hit(140.0, 100.0, 6.0));
        // The width is the theme's `scrollbar_width`, not a constant.
        assert!(super::scrollbar_hit(92.0, 100.0, 8.0));
        assert!(!super::scrollbar_hit(91.0, 100.0, 8.0));
    }

    #[test]
    fn scrollbar_pointer_maps_to_a_history_offset() {
        // 100 lines of history, a 100 px track and a 10 px thumb.
        assert_eq!(scrollbar_offset(0.0, 0.0, 100.0, 10.0, 5.0, 100), 100);
        assert_eq!(scrollbar_offset(100.0, 0.0, 100.0, 10.0, 5.0, 100), 0);
        assert_eq!(scrollbar_offset(50.0, 0.0, 100.0, 10.0, 5.0, 100), 50);
        // Grabbing the thumb keeps the pointer offset stable.
        assert_eq!(scrollbar_offset(20.0, 0.0, 100.0, 10.0, 2.0, 100), 80);
        // Without history, or with a thumb filling the track, nothing moves.
        assert_eq!(scrollbar_offset(40.0, 0.0, 100.0, 10.0, 5.0, 0), 0);
        assert_eq!(scrollbar_offset(40.0, 0.0, 100.0, 100.0, 5.0, 10), 0);
    }

    #[test]
    fn settings_terminal_actions_map_to_pane_commands() {
        for (action, command) in [
            ("terminal_copy", TerminalCommand::Copy),
            ("terminal_paste", TerminalCommand::Paste),
            (
                "terminal_beginning_of_line",
                TerminalCommand::BeginningOfLine,
            ),
            ("terminal_end_of_line", TerminalCommand::EndOfLine),
            ("terminal_delete_to_start", TerminalCommand::DeleteToStart),
            ("terminal_delete_to_end", TerminalCommand::DeleteToEnd),
            ("terminal_delete_word", TerminalCommand::DeleteWord),
            ("terminal_reverse_search", TerminalCommand::ReverseSearch),
            ("terminal_clear_screen", TerminalCommand::ClearScreen),
            ("terminal_yank", TerminalCommand::Yank),
        ] {
            assert_eq!(TerminalCommand::from_shortcut(action), Some(command));
        }
        assert_eq!(TerminalCommand::from_shortcut("save"), None);
        assert_eq!(TerminalCommand::DeleteToStart.control_key(), Some('u'));
        assert_eq!(TerminalCommand::DeleteToEnd.control_key(), Some('k'));
        assert_eq!(TerminalCommand::Paste.control_key(), None);
    }

    #[test]
    fn ctrl_v_is_conservative_inside_full_screen_programs() {
        // Shell prompt and inline agent output: paste.
        assert!(ctrl_v_is_paste(false, false));
        assert!(ctrl_v_is_paste(false, true));
        // A full-screen program owns `^V` (vim visual block, less next page).
        assert!(!ctrl_v_is_paste(true, false));
        // Detected agents expect pasted text even inside a full-screen UI.
        assert!(ctrl_v_is_paste(true, true));
    }

    #[test]
    fn scrollback_keys_navigate_the_view() {
        assert_eq!(
            scrollback_action("down", true, 24),
            Some(ScrollAction::Bottom)
        );
        assert_eq!(
            scrollback_action("up", true, 24),
            Some(ScrollAction::Older(1))
        );
        assert_eq!(
            scrollback_action("pageup", true, 24),
            Some(ScrollAction::Older(23))
        );
        assert_eq!(
            scrollback_action("pagedown", true, 24),
            Some(ScrollAction::Newer(23))
        );
        // Modified arrows belong to the shell, and other keys are not
        // navigation at all.
        assert_eq!(scrollback_action("down", false, 24), None);
        assert_eq!(scrollback_action("enter", true, 24), None);
    }

    #[test]
    fn the_input_mirror_follows_edits_and_keeps_the_caret_in_range() {
        let mut line = InputLine::default();
        line.begin(Some((0, 6)));
        assert_eq!(line.known(), Some(""), "a new line starts empty");

        line.set("git ch");
        line.insert("e");
        assert_eq!(line.known(), Some("git che"));
        line.backspace();
        assert_eq!(line.known(), Some("git ch"));
        line.left();
        assert_eq!(
            line.known(),
            None,
            "a caret inside the line is not a prefix"
        );
        // The caret sits between "git c" and the final "h".
        line.delete();
        assert_eq!(line.text.as_deref(), Some("git c"));
        line.end();
        assert_eq!(line.known(), Some("git c"));

        line.home();
        line.insert("> ");
        line.end();
        assert_eq!(line.known(), Some("> git c"));

        // At the end there is nothing to kill; from the middle it truncates.
        line.kill_to_end();
        assert_eq!(line.known(), Some("> git c"));
        line.home();
        line.right();
        line.right();
        line.kill_to_end();
        assert_eq!(line.known(), Some("> "));
        line.kill_to_start();
        assert_eq!(line.known(), Some(""));
    }

    #[test]
    fn text_adopted_from_the_grid_is_never_recorded_as_the_command() {
        let mut line = InputLine::default();
        line.begin(Some((0, 6)));
        line.insert("cd sc");
        assert_eq!(line.known(), Some("cd sc"), "typed keys are authoritative");

        // Tab went to the shell: the mirror forgets the line, and the
        // suggestion refresh reads the grid, which still shows the text from
        // before the shell echoed its completion.
        line.forget();
        line.adopt("cd sc");
        assert_eq!(
            line.text_at_end(),
            Some("cd sc"),
            "the suggestion list still uses the newest text"
        );
        assert_eq!(
            line.known(),
            None,
            "entering the adopted text would record `cd sc` instead of the completed line"
        );

        // A completion this pane wrote itself is authoritative again: the
        // mirror knows exactly what it sent.
        line.set("cd .\\scripts");
        assert_eq!(line.known(), Some("cd .\\scripts"));
        line.forget();
        assert_eq!(line.known(), None);
        assert_eq!(line.text_at_end(), None);
    }

    #[test]
    fn ctrl_w_deletes_the_word_before_the_caret() {
        let mut line = InputLine::default();
        line.begin(None);
        line.set("cargo test --workspace ");
        line.kill_word();
        assert_eq!(line.known(), Some("cargo test "));
        line.kill_word();
        assert_eq!(line.known(), Some("cargo "));
        line.kill_word();
        assert_eq!(line.known(), Some(""));
    }

    #[test]
    fn a_line_read_from_the_grid_stops_at_the_cursor() {
        let mut frame = caret_frame(&["PS D:\\> git commit -m x"], 40);
        frame.cursor.col = 12;
        assert_eq!(line_from_frame(&frame, (0, 8)).as_deref(), Some("git "));
        // The anchor after the cursor cannot describe a line.
        assert_eq!(line_from_frame(&frame, (0, 13)), None);
        assert_eq!(line_from_frame(&frame, (1, 0)), None);
    }

    #[test]
    fn a_wrapped_line_is_joined_across_rows() {
        let mut frame = caret_frame(&["PS> git commit", " -m message"], 14);
        frame.cursor.row = 1;
        frame.cursor.col = 11;
        // The prompt ends after "PS> " on the first row.
        assert_eq!(
            line_from_frame(&frame, (0, 4)).as_deref(),
            Some("git commit -m message")
        );
    }

    #[test]
    fn a_background_agent_does_not_block_shell_completion() {
        let mut tracker = cob_agent::StatusTracker::new("bash", 0);
        tracker.set_agent(
            Some(cob_agent::AgentRef::new(
                "claude",
                "Claude Code",
                "claude",
                "#d97757",
            )),
            None,
        );
        // A plain shell prompt: the agent is attributed from the process tree,
        // but none of its screen rules match what the pane shows.
        let screen = cob_agent::Screen {
            title: "bash".to_string(),
            lines: vec!["root@host:~# ls".to_string(), "root@host:~#".to_string()],
        };
        tracker.observe_screen(&screen, 100);
        let meta = tracker.snapshot();
        assert!(meta.agent.is_some());
        assert!(meta.diagnostics.has_manifest);
        assert!(
            !agent_owns_screen(&meta),
            "a background agent must not own the shell prompt"
        );
    }

    #[test]
    fn a_running_child_process_blocks_shell_history_input() {
        assert!(child_process_owns_terminal(ProcessActivity::observed(1)));
        assert!(child_process_owns_terminal(ProcessActivity::observed(4)));
        assert!(!child_process_owns_terminal(ProcessActivity::observed(0)));
        assert!(
            !child_process_owns_terminal(ProcessActivity::default()),
            "an unavailable process probe must fall back to the screen checks"
        );
    }

    #[test]
    fn completion_keys_are_bare_and_ordered() {
        let none = Modifiers::NONE;
        assert_eq!(
            completion_action("tab", none, true, false),
            Some(CompletionAction::Next)
        );
        assert_eq!(
            completion_action("tab", Modifiers::shift(), true, false),
            Some(CompletionAction::Previous)
        );
        assert_eq!(
            completion_action("down", none, true, false),
            Some(CompletionAction::Next)
        );
        assert_eq!(
            completion_action("up", none, true, false),
            Some(CompletionAction::Previous)
        );
        assert_eq!(
            completion_action("right", none, true, false),
            Some(CompletionAction::Accept)
        );
        // Enter is never a menu key: it always runs the line on the screen.
        assert_eq!(completion_action("enter", none, true, false), None);
        assert_eq!(
            completion_action("escape", none, true, false),
            Some(CompletionAction::Cancel)
        );
        // Modified chords belong to the shell or to an app shortcut.
        assert_eq!(
            completion_action("tab", Modifiers::ctrl(), true, false),
            None
        );
        assert_eq!(
            completion_action("enter", Modifiers::ctrl(), true, false),
            None
        );
        assert_eq!(completion_action("a", none, true, false), None);
    }

    #[test]
    fn a_list_that_only_appeared_while_typing_leaves_the_arrows_to_the_shell() {
        let none = Modifiers::NONE;
        // Nothing is selected, so Up/Down recall the shell's own history and
        // Enter still runs the typed line.
        assert_eq!(completion_action("up", none, false, false), None);
        assert_eq!(completion_action("down", none, false, false), None);
        assert_eq!(completion_action("enter", none, false, false), None);
        assert_eq!(completion_action("right", none, false, false), None);
        // Tab enters the list; Escape dismisses it.
        assert_eq!(
            completion_action("tab", none, false, false),
            Some(CompletionAction::Next)
        );
        assert_eq!(
            completion_action("tab", Modifiers::shift(), false, false),
            Some(CompletionAction::Previous)
        );
        assert_eq!(
            completion_action("escape", none, false, false),
            Some(CompletionAction::Cancel)
        );
        // Arrows are menu keys only once Tab (or an earlier arrow) selected a
        // row; the step itself is covered by `cob-history`.
        assert_eq!(
            completion_action("up", none, true, false),
            Some(CompletionAction::Previous)
        );
        assert_eq!(
            completion_action("down", none, true, false),
            Some(CompletionAction::Next)
        );
        assert_eq!(
            completion_action("right", none, true, false),
            Some(CompletionAction::Accept)
        );
    }

    #[test]
    fn enter_runs_the_line_and_right_accepts_a_highlighted_row() {
        let none = Modifiers::NONE;
        // A highlighted candidate is already on the shell's line, so Enter must
        // fall through and execute it instead of being consumed by the menu.
        assert_eq!(completion_action("enter", none, true, false), None);
        // Right accepts it: the menu closes and the line stays as it is.
        assert_eq!(
            completion_action("right", none, true, false),
            Some(CompletionAction::Accept)
        );
        // Without a highlighted row Right belongs to the shell (inline
        // prediction, caret motion), not to the menu.
        assert_eq!(completion_action("right", none, false, false), None);
    }

    #[test]
    fn tab_accepts_a_one_row_menu_exactly_like_right() {
        let none = Modifiers::NONE;
        // A single candidate is a highlighted row, not a list to choose from:
        // Tab closes it instead of sitting there with nothing to move to.
        assert_eq!(
            completion_action("tab", none, true, true),
            Some(CompletionAction::Accept)
        );
        assert_eq!(
            completion_action("tab", Modifiers::shift(), true, true),
            Some(CompletionAction::Accept)
        );
        // A real list still navigates with Tab.
        assert_eq!(
            completion_action("tab", none, true, false),
            Some(CompletionAction::Next)
        );
        // With nothing highlighted yet, Tab inserts the only candidate.
        assert_eq!(
            completion_action("tab", none, false, true),
            Some(CompletionAction::Next)
        );
    }

    #[test]
    fn history_recall_keys_are_recognised_for_the_suggestion_refresh() {
        let none = Modifiers::NONE;
        assert!(recalls_shell_history(Key::Up, none));
        assert!(recalls_shell_history(Key::Down, none));
        assert!(recalls_shell_history(Key::Char('p'), Modifiers::ctrl()));
        assert!(recalls_shell_history(Key::Char('n'), Modifiers::ctrl()));
        // Typing and modelled edits still refresh the list.
        assert!(!recalls_shell_history(Key::Char('g'), none));
        assert!(!recalls_shell_history(Key::Backspace, none));
        // Ctrl+Up is not history recall; the chord belongs to the shell.
        assert!(!recalls_shell_history(Key::Up, Modifiers::ctrl()));
    }
}
