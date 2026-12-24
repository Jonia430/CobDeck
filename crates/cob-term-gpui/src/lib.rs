//! `cob-term-gpui`: a reusable GPUI terminal widget.
//!
//! The widget owns terminal interaction and presentation, but not PTY/SSH
//! transport, workspace models, preferences or agent lifecycle. Applications
//! provide a session and a small backend/config contract, then map the
//! outgoing terminal events onto their own state.

use std::cell::RefCell;
use std::ops::Range;
use std::rc::Rc;
use std::sync::{Arc, Mutex};

use cob_agent::{AgentRef, SessionMeta, SessionStatus};
use cob_history::CommandSuggestion;
use cob_session::{ProcessActivity, SessionEvent, SessionHandle};
use cob_term_core::{
    Frame, GridRange, Key, Modes, Modifiers, MouseKind, Palette, SearchMatch, encode_key,
    encode_mouse,
};
use gpui::{
    App, Bounds, ClipboardItem, Context, CursorStyle, ElementInputHandler, Entity,
    EntityInputHandler, EventEmitter, FocusHandle, Font, KeyBinding, KeyDownEvent, MouseButton,
    Pixels, Point, Render, ScrollDelta, SharedString, UTF16Selection, Window, canvas, div, px,
    relative,
};
use gpui_kit::Focusable as _;
use gpui_kit::component::{
    ActiveTheme as _,
    input::{InputEvent, InputState},
};
use gpui_kit::prelude::*;

mod interaction;
mod renderer;
mod resize;

pub use interaction::*;
pub use renderer::*;
pub use resize::ResizePolicy;
use resize::{ResizeCommand, ResizeState};

/// Upper bound on scrollback matches; the session actor allocates the result.
const SEARCH_MATCH_LIMIT: usize = 2000;
/// Minimum spacing between scrollback rescans while output streams.
const SEARCH_REFRESH_INTERVAL: std::time::Duration = std::time::Duration::from_millis(250);
/// Resting scrollbar width. Hover and drag restore the theme's hit-band width.
const SCROLLBAR_LINE_WIDTH: f32 = 2.0;
/// Number of characters in `HH:MM:SS.fff`.
const TIMESTAMP_CHARS: f32 = 12.0;
/// Timestamps are secondary information and stay subordinate to output.
const TIMESTAMP_FONT_SCALE: f32 = 0.78;

type PendingBounds = Arc<Mutex<Option<(Bounds<Pixels>, f32, f32)>>>;

/// How a completed selection handles the clipboard and highlight.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum TerminalSelectionAction {
    /// Copy the selection and clear the highlight, matching native terminals.
    #[default]
    CopyAndClear,
    /// Copy the selection but keep it highlighted.
    CopyAndKeep,
    /// Keep the highlight until an explicit copy command.
    KeepOnly,
}

/// What a right-click does when terminal mouse reporting does not own it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum TerminalRightClickAction {
    #[default]
    Paste,
    CopyOrPaste,
    ShowMenu,
    None,
}

/// What a middle click does when terminal mouse reporting does not own it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum TerminalMiddleClickAction {
    #[default]
    None,
    Paste,
    CopyOrPaste,
}

/// Application-owned command history used by the passive completion hint.
///
/// Persistence and scope selection stay in the shell; this widget only asks
/// for the newest prefix match and records a submitted command.
pub trait TerminalHistory: Send + Sync + 'static {
    fn refresh_file(&self);
    fn cached_suggestion(&self, prefix: &str) -> Option<String>;
    fn record(&self, command: &str);
}

gpui_kit::actions!(terminal, [TerminalTab, TerminalTabPrev]);

/// Bind Tab inside terminal key contexts.
///
/// GPUI resolves keymap actions before normal key-down dispatch. Without this
/// binding, a focused terminal that is also a tab stop can lose Tab to focus
/// traversal, so the shell never receives completion or Shift+Tab.
pub fn bind_terminal_keys(cx: &mut App) {
    cx.bind_keys([
        KeyBinding::new("tab", TerminalTab, Some("Terminal")),
        KeyBinding::new("shift-tab", TerminalTabPrev, Some("Terminal")),
    ]);
}

/// Resolve a user binding to one of the widget's terminal actions.
pub type TerminalShortcutResolver =
    Arc<dyn Fn(&gpui::Keystroke) -> Option<TerminalCommand> + Send + Sync>;

mod ui {
    pub mod kit {
        use std::sync::{Arc, Mutex};

        use gpui::{
            AnyElement, App, Bounds, ClickEvent, MouseButton, Pixels, SharedString, Window, canvas,
            div, px,
        };
        use gpui_kit::component::Theme;
        use gpui_kit::prelude::*;

        pub type FindAction = Box<dyn Fn(&ClickEvent, &mut Window, &mut App) + 'static>;

        pub struct FindNav {
            pub id: &'static str,
            pub glyph: &'static str,
            pub enabled: bool,
            pub action: Option<FindAction>,
        }

        pub struct FindBar {
            pub id: &'static str,
            pub query: AnyElement,
            pub count: SharedString,
            pub prev: FindNav,
            pub next: FindNav,
            pub close: FindAction,
            pub expand: Option<(bool, FindAction)>,
            pub options: Vec<AnyElement>,
            pub replace: Option<AnyElement>,
            pub swallow_mouse: bool,
            pub bounds: Option<Arc<Mutex<Option<Bounds<Pixels>>>>>,
        }

        fn nav_button(theme: &Theme, nav: FindNav) -> AnyElement {
            let color = if nav.enabled {
                theme.foreground
            } else {
                theme.muted_foreground
            };
            let button = div()
                .id(nav.id)
                .px_1()
                .py_1()
                .rounded(theme.radius)
                .text_xs()
                .text_color(color);
            let button = match (nav.enabled, nav.action) {
                (true, Some(action)) => {
                    button.hover(|style| style.bg(theme.muted)).on_click(action)
                }
                _ => button,
            };
            button.child(nav.glyph).into_any_element()
        }

        pub fn find_bar(theme: &Theme, bar: FindBar) -> AnyElement {
            let FindBar {
                id,
                query,
                count,
                prev,
                next,
                close,
                expand,
                options,
                replace,
                swallow_mouse,
                bounds,
            } = bar;
            let mut row = div().flex().items_center().gap_1();
            if let Some((expanded, action)) = expand {
                row = row.child(
                    div()
                        .id(SharedString::from(format!("{id}-expand")))
                        .px_1()
                        .text_xs()
                        .text_color(theme.muted_foreground)
                        .on_click(action)
                        .child(if expanded { "▾" } else { "▸" }),
                );
            }
            row = row.child(div().flex_1().min_w(px(0.0)).child(query));
            for option in options {
                row = row.child(option);
            }
            row = row
                .child(
                    div()
                        .text_xs()
                        .text_color(theme.muted_foreground)
                        .child(count),
                )
                .child(nav_button(theme, prev))
                .child(nav_button(theme, next))
                .child(
                    div()
                        .id(SharedString::from(format!("{id}-close")))
                        .px_1()
                        .text_xs()
                        .text_color(theme.muted_foreground)
                        .on_click(close)
                        .child("×"),
                );

            let mut root = div()
                .id(id)
                .absolute()
                .top_2()
                .right_2()
                .w(px(360.0))
                .p_2()
                .rounded(theme.radius)
                .bg(theme.popover)
                .border_1()
                .border_color(theme.border)
                .flex()
                .flex_col()
                .gap_1()
                .when(swallow_mouse, |this| {
                    this.on_mouse_down(MouseButton::Left, |_event, _window, cx| {
                        cx.stop_propagation();
                    })
                })
                .child(row);
            if let Some(replace) = replace {
                root = root.child(replace);
            }
            if let Some(slot) = bounds {
                root = root.child(
                    canvas(
                        |_, _, _| (),
                        move |bounds, (), _, _| {
                            if let Ok(mut slot) = slot.lock() {
                                *slot = Some(bounds);
                            }
                        },
                    )
                    .absolute()
                    .inset_0(),
                );
            }
            root.into_any_element()
        }
    }
}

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
    /// Ctrl+wheel requested one terminal zoom step (+1 in, -1 out).
    Zoom(i32),
    /// The shell process ended with the optional exit code.
    Exited(Option<i32>),
    /// The session reported an error; the view exposes the message.
    Error,
    /// A consumer that owns restarts should restart after this key request.
    RestartRequested,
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
/// command streams output. Pending interactions and canonical program status
/// records stay in because the server pane's prompt bar and status rows only
/// refresh when a metadata change is published.
#[derive(Clone, Debug, PartialEq, Eq)]
struct MetaKey {
    agent: Option<AgentRef>,
    status: SessionStatus,
    title: Option<String>,
    /// The sidebar's workspace counts change when a finished turn is
    /// acknowledged, even if agent, status and title stay the same.
    finished_unread: bool,
    /// Pending interactions shown in the server pane's prompt bar.
    pending_interactions: Vec<cob_agent::PendingInteraction>,
    /// Canonical OSC 7501 records shown in the server pane's status rows.
    program_status: Vec<cob_agent::ProgramRecord>,
}

impl MetaKey {
    fn of(meta: &cob_agent::SessionMeta) -> Self {
        Self {
            agent: meta.agent.clone(),
            status: meta.status,
            title: meta.title.clone(),
            finished_unread: meta.finished_unread,
            pending_interactions: meta.pending_interactions.clone(),
            program_status: meta.program_status.clone(),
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
    /// The fill painted behind selected cells (`0xRRGGBB`). Derived from the
    /// theme and strengthened when the pane is opaque, where the selection has
    /// no translucent surface to stand out against.
    pub selection_bg: u32,
    /// Whether a drag copies immediately and whether the highlight survives.
    pub selection_action: TerminalSelectionAction,
    /// The action for a right-click not claimed by mouse reporting.
    pub right_click_action: TerminalRightClickAction,
    /// The action for a middle click not claimed by mouse reporting.
    pub middle_click_action: TerminalMiddleClickAction,
    /// Show a non-selectable wall-clock gutter beside each terminal line.
    pub line_timestamps: bool,
}

impl TerminalStyle {
    /// Derive terminal metrics from the application's gpui-kit theme.
    ///
    /// `palette` and `selection_bg` stay explicit because terminal cells need
    /// the 16 ANSI colours, which gpui-kit's chrome theme does not model.
    pub fn from_gpui_kit(
        theme: &gpui_kit::component::Theme,
        palette: Palette,
        selection_bg: u32,
        selection_action: TerminalSelectionAction,
        right_click_action: TerminalRightClickAction,
        middle_click_action: TerminalMiddleClickAction,
    ) -> Self {
        Self {
            palette,
            font_family: theme.mono_font_family.clone(),
            font_size: f32::from(theme.mono_font_size),
            padding: 6.0,
            scrollbar_width: 8.0,
            frosted_panes: false,
            behind: None,
            selection_bg,
            selection_action,
            right_click_action,
            middle_click_action,
            line_timestamps: false,
        }
    }

    /// The style before the application has applied its theme.
    fn process_default() -> Self {
        Self {
            palette: Palette::default(),
            font_family: ".SystemUIFont".into(),
            font_size: 14.0,
            padding: 6.0,
            scrollbar_width: 8.0,
            frosted_panes: false,
            behind: None,
            selection_bg: 0x35507a,
            selection_action: TerminalSelectionAction::default(),
            right_click_action: TerminalRightClickAction::default(),
            middle_click_action: TerminalMiddleClickAction::default(),
            line_timestamps: false,
        }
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
            selection: self.selection_bg != old.selection_bg,
            interaction: self.selection_action != old.selection_action
                || self.right_click_action != old.right_click_action
                || self.middle_click_action != old.middle_click_action,
            line_timestamps: self.line_timestamps != old.line_timestamps,
        }
    }
}

impl Default for TerminalStyle {
    fn default() -> Self {
        Self::process_default()
    }
}

impl TerminalStyle {
    pub fn with_font_size(mut self, font_size: f32) -> Self {
        self.font_size = font_size;
        self
    }

    pub fn with_font_family(mut self, font_family: impl Into<SharedString>) -> Self {
        self.font_family = font_family.into();
        self
    }

    pub fn with_padding(mut self, padding: f32) -> Self {
        self.padding = padding;
        self
    }

    pub fn with_line_timestamps(mut self, show: bool) -> Self {
        self.line_timestamps = show;
        self
    }
}

/// Stable session access expected by the widget.
///
/// Transport creation, retries, agent polling and window lifecycle remain in
/// the consuming application. A backend only exposes the actor handle whose
/// immutable frames the widget renders.
pub trait TerminalBackend {
    fn session(&self) -> &Arc<SessionHandle>;
}

impl TerminalBackend for Arc<SessionHandle> {
    fn session(&self) -> &Arc<SessionHandle> {
        self
    }
}

/// Application-provided services that are not part of the terminal backend.
#[derive(Clone)]
pub struct TerminalConfig {
    pub history: Arc<dyn TerminalHistory>,
    pub search_placeholder: SharedString,
    /// Emit [`TerminalViewEvent::RestartRequested`] on plain Enter after a
    /// shell exit. Transport retries remain the application's responsibility.
    pub restart_on_enter: bool,
    /// Optional user-configured terminal chords. Applications without their
    /// own shortcut dispatcher can inject the resolver here.
    pub shortcut: Option<TerminalShortcutResolver>,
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
    /// The selection fill changed with the material. Paint-only.
    selection: bool,
    /// Selection and right-click policy changed. No session or paint update is
    /// needed, but the view still owns the new values.
    interaction: bool,
    /// The timestamp gutter was toggled. This changes both the usable grid
    /// width and the metadata the actor attaches to frames.
    line_timestamps: bool,
}

impl StyleChange {
    fn is_none(self) -> bool {
        !self.palette
            && !self.metrics
            && !self.material
            && !self.behind
            && !self.selection
            && !self.interaction
            && !self.line_timestamps
    }
}

pub struct TerminalView {
    pub session: Arc<SessionHandle>,
    pub frame: Option<Arc<Frame>>,
    pub focus_handle: FocusHandle,
    /// Palette, font, inset and scrollbar width, replaced only by
    /// [`TerminalView::apply_style`].
    style: TerminalStyle,
    /// Effective presentation state: the pane preference minus Agent TUI and
    /// alternate-screen suppression.
    timestamps_visible: bool,
    /// Cell metrics for the current font. `metrics()` shapes a probe glyph, and
    /// pointer moves resolve a cell on every event, so the result is cached
    /// under `(font family, font size)` instead of re-shaped per hit test.
    metrics_cache: RefCell<Option<(SharedString, f32, Pixels, Pixels)>>,
    /// Resize policy and logical grid size last sent to the session actor.
    resize: ResizeState,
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
    pending_bounds: PendingBounds,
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
    ///
    /// It is display state only. Keys are never gated on a composition: the
    /// platform already routes a key the IME owns to the IME (gpui-fast drops
    /// `VK_PROCESSKEY` key-downs), so any `KeyDownEvent` that reaches this view
    /// belongs to the terminal. A composition flag used to gate them here, and
    /// a commit or cancel that left it set swallowed Backspace, Enter and the
    /// arrows until the next typed character cleared it.
    ime_preedit: String,
    /// UTF-16 caret range inside `ime_preedit`, as reported by the platform.
    ime_preedit_selection: Option<Range<usize>>,
    /// Ctrl+F search input; `Some` while the box is open. It keeps its own
    /// focus handle, so clicking the terminal returns typing to the shell
    /// without closing the box.
    search_field: Option<Entity<InputState>>,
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
    history: Arc<dyn TerminalHistory>,
    /// Mirror of the shell's editable line, used as the suggestion prefix and
    /// recorded when Enter submits it.
    input: InputLine,
    /// The passive history command suggestion shown at the prompt, if any.
    suggestion: Option<CommandSuggestion>,
    /// When the last frame was applied. An idle pane's frame is current, which
    /// is what makes the input-line anchor trustworthy.
    last_frame_at: std::time::Instant,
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
    restart_on_enter: bool,
    shortcut: Option<TerminalShortcutResolver>,
}

/// Keeps the focus listeners alive; dropping them removes the callbacks.
struct FocusWatch {
    _focus: gpui::Subscription,
    _blur: gpui::Subscription,
    _activation: gpui::Subscription,
}

impl TerminalView {
    pub fn new(
        backend: impl TerminalBackend,
        config: TerminalConfig,
        cx: &mut Context<Self>,
    ) -> Self {
        let session = backend.session().clone();
        let focus_handle = cx.focus_handle();
        let meta_key = Some(MetaKey::of(&session.meta()));

        let frames = session.frames().clone();
        let initial_frame = frames.peek();
        let wake = session.wake().clone();
        cx.spawn(async move |this, cx| {
            while wake.recv().await.is_ok() {
                // A wake is sent per published frame, but the actor may also
                // wake for a picture it decided was unchanged; there is
                // nothing to repaint then.
                let Some(frame) = frames.take() else {
                    continue;
                };
                let result = this.update(cx, |this, cx| this.accept_frame(frame, cx));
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
                            cx.emit(TerminalViewEvent::Exited(code));
                            true
                        }
                        SessionEvent::Error(message) => {
                            this.error = Some(message);
                            cx.emit(TerminalViewEvent::Error);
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
                                this.refresh_timestamp_visibility();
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
                                entity.update(cx, |this, cx| {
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
            frame: initial_frame,
            focus_handle,
            style: TerminalStyle::process_default(),
            timestamps_visible: false,
            metrics_cache: RefCell::new(None),
            resize: ResizeState::default(),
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
            ime_preedit_selection: None,
            search_field: None,
            search_placeholder: config.search_placeholder,
            paint_cache: Rc::new(RefCell::new(TerminalPaintCache::default())),
            meta_key,
            search_bounds: Arc::new(Mutex::new(None)),
            scrollbar_grab: None,
            scrollbar: ScrollbarBase::default(),
            history: config.history,
            input: InputLine::default(),
            suggestion: None,
            last_frame_at: std::time::Instant::now(),
            focus_watch: None,
            reported_focus: None,
            view_focused: false,
            focus_events_on: false,
            restart_on_enter: config.restart_on_enter,
            shortcut: config.shortcut,
        }
    }

    fn accept_frame(&mut self, frame: Arc<Frame>, cx: &mut Context<Self>) {
        self.note_focus_mode(frame.modes.focus_events);
        self.frame = Some(frame);
        self.last_frame_at = std::time::Instant::now();
        self.refresh_timestamp_visibility();
        // Output shifts scrollback line numbers; refresh an open search so its
        // matches and count stay honest.
        self.refresh_search_if_stale();
        // The suggestion is anchored to the live prompt; a program that took
        // over the screen, a scrollback view or the shell's own inline
        // prediction owns the line now.
        if self.suggestion.is_some()
            && (!self.shell_input_allowed() || self.shell_draws_prediction())
        {
            self.suggestion = None;
        }
        cx.notify();
    }

    /// Recover the current picture without waiting for the one-shot wake.
    /// A view can be created after the actor's first frame, and a hidden pane
    /// may have published while no frame loop was attached.
    pub fn pull_latest_frame(&mut self, cx: &mut Context<Self>) -> bool {
        let Some(frame) = self.session.frames().take() else {
            return false;
        };
        self.accept_frame(frame, cx);
        true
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

    fn refresh_timestamp_visibility(&mut self) {
        let alternate_screen = self
            .frame
            .as_ref()
            .is_some_and(|frame| frame.modes.alternate_screen);
        let visible = line_timestamps_can_show(
            self.style.line_timestamps,
            alternate_screen,
            agent_owns_screen(&self.session.meta()),
        );
        if visible == self.timestamps_visible {
            return;
        }
        self.timestamps_visible = visible;
        // Suppression changes the usable terminal width, like toggling the
        // preference. Force the next paint probe to resize the grid.
        *self
            .painted_bounds
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = None;
        self.resize.metrics_changed();
    }

    fn timestamp_width(&self, cell_width: Pixels) -> Pixels {
        if self.timestamps_visible {
            cell_width * TIMESTAMP_FONT_SCALE * TIMESTAMP_CHARS + px(2.0)
        } else {
            px(0.0)
        }
    }

    fn clear_ime_preedit(&mut self) {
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
        if !pane_is_measurable_with_left_inset(
            bounds,
            px(cell_width),
            px(line_height),
            px(self.style.padding),
            self.timestamp_width(px(cell_width)),
        ) {
            return;
        }
        // Under `ResizePolicy::Manual` (projection sessions) pane bounds only
        // change the display viewport; the authoritative grid stays put until
        // an explicit `resize_session`.
        if let Some(command) = self.resize.auto_resize(cols, rows) {
            self.send_resize(command);
            // Reflow moved the prompt; the grid anchor no longer names it.
            self.input.clear_anchor();
        }
    }

    /// Hand one ordered grid-resize command to the session actor, which
    /// applies it after draining output that arrived before the resize.
    fn send_resize(&self, command: ResizeCommand) {
        match command {
            ResizeCommand::Initial { cols, rows } => self.session.resize_initial(cols, rows),
            ResizeCommand::Resize { cols, rows } => self.session.resize(cols, rows),
        }
    }

    /// How pane measurements currently map to the session's logical grid.
    pub fn resize_policy(&self) -> ResizePolicy {
        self.resize.policy()
    }

    /// Switch between automatic pane sizing and explicit-only resizing.
    ///
    /// Projection sessions (`ResizePolicy::Manual`) must not resize their
    /// authoritative grid from client pane bounds; switching back to `Auto`
    /// forces the next paint to re-sync the grid with the pane.
    pub fn set_resize_policy(&mut self, policy: ResizePolicy, cx: &mut Context<Self>) {
        if self.resize.policy() == policy {
            return;
        }
        self.resize.set_policy(policy);
        *self
            .painted_bounds
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = None;
        cx.notify();
    }

    /// Explicitly change the session's logical grid size.
    ///
    /// This is the only path that changes geometry under
    /// [`ResizePolicy::Manual`]. Repeating the current size is a no-op so the
    /// final size is sent once, and the request is logged as a deliberate
    /// operation. Returns whether a resize command was issued.
    pub fn resize_session(&mut self, cols: u16, rows: u16, cx: &mut Context<Self>) -> bool {
        let Some(command) = self.resize.explicit_resize(cols, rows) else {
            return false;
        };
        log::info!(
            "explicit resize_session: session={} cols={cols} rows={rows} policy={:?}",
            self.session.id(),
            self.resize.policy(),
        );
        self.send_resize(command);
        self.input.clear_anchor();
        cx.notify();
        true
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
                .is_some_and(|field| field.read(cx).focus_handle(cx).is_focused(window))
    }

    pub fn palette(&self) -> Palette {
        self.style.palette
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
        self.refresh_timestamp_visibility();
        // The actor still only knows a palette; this is the single place that
        // decides when it needs a new one.
        if change.palette {
            self.session.set_palette(self.style.palette);
        }
        if change.line_timestamps {
            self.session.set_line_timestamps(self.style.line_timestamps);
        }
        if change.metrics || change.line_timestamps {
            *self
                .painted_bounds
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner()) = None;
            // Belt and braces: `apply_bounds` compares against these, so the
            // next paint always re-issues the resize under `Auto`; under
            // `Manual` the logical size stays intact.
            self.resize.metrics_changed();
        }
        if change.interaction
            && self.style.selection_action == TerminalSelectionAction::CopyAndClear
        {
            self.selection = None;
        }
        cx.notify();
        true
    }

    /// Replace the application's terminal shortcut table after a settings
    /// change without recreating the pane or its session.
    pub fn set_shortcut(&mut self, shortcut: TerminalShortcutResolver, _cx: &mut Context<Self>) {
        self.shortcut = Some(shortcut);
    }

    /// Whether shell history suggestions may run here. A full-screen program,
    /// a mouse-reporting application or a detected agent owns the input line;
    /// accepting a suggestion would send backspaces to whatever it is showing.
    ///
    /// A scrolled-back viewport is not a blocker: accepting a suggestion snaps
    /// the terminal to the newest line first, and the input mirror is the text
    /// the shell actually has.
    fn shell_input_allowed(&self) -> bool {
        self.shell_input_blocker().is_none()
    }

    /// Why history suggestions are off in this pane.
    fn shell_input_blocker(&self) -> Option<&'static str> {
        if self.exit.is_some() {
            return Some("the process exited");
        }
        if !self.ime_preedit.is_empty() {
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

    /// Remember where the prompt ended when this line starts. The anchor is
    /// only trustworthy while the pane is idle: a frame that is still arriving
    /// would place the cursor in the middle of the echo, not after the prompt.
    fn note_input_start(&mut self) {
        if self.input.active {
            return;
        }
        // Another window may have recorded a command since this window loaded
        // its copy. One read per prompt keeps per-keystroke matching in memory.
        self.history.refresh_file();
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
        frame.blank_from(frame.cursor.row as usize, frame.cursor.col as usize + 1)
    }

    /// Whether the shell's own line editor is already previewing a completion
    /// inline, starting at the cursor cell. PSReadLine's `InlineView`
    /// prediction (the PowerShell 7 default) and fish's autosuggestions paint
    /// the predicted text into the grid, so the pane must neither paint its
    /// own suffix over it (the two renderings drift apart at some font
    /// metrics and read as a double image) nor let Right accept a reminder
    /// different from the text on screen: without one, Right reaches the
    /// shell and accepts what the user is looking at.
    fn shell_draws_prediction(&self) -> bool {
        let Some(frame) = self.frame.as_ref() else {
            return false;
        };
        if frame.display_offset != 0 || !frame.cursor.visible {
            return false;
        }
        !frame.blank_from(frame.cursor.row as usize, frame.cursor.col as usize)
    }

    /// The line the shell currently has, or `None` when it cannot be known.
    /// Text adopted from the grid counts here: the suggestion wants the newest
    /// text, and adopting it never makes it authoritative.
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
    /// wrong: accepting a suggestion and recording the command Enter runs. The
    /// mirror wins when it replayed every edit; after a forwarded key (shell
    /// completion, history recall, inline prediction) the grid is the
    /// authority, because the text adopted for the suggestion can still be the
    /// line from before that key was echoed.
    fn confirmed_line(&mut self) -> Option<String> {
        if let Some(line) = self.input.known() {
            return Some(line.to_string());
        }
        if !self.cursor_at_line_end() {
            return None;
        }
        self.frame_input_line()
    }

    /// Show or refresh one command suggestion for the line as it is now.
    ///
    /// Called after every edit. It only *shows* the most recent match: the line
    /// keeps what the user typed, so Enter still runs it. Right accepts the
    /// suggestion. No-op while a program or an agent owns the input line.
    fn refresh_suggestion(&mut self) {
        if !self.shell_input_allowed() {
            self.suggestion = None;
            return;
        }
        let Some(line) = self.current_line() else {
            self.suggestion = None;
            return;
        };
        if line.trim().is_empty() {
            self.suggestion = None;
            return;
        }
        self.suggestion = self
            .history
            .cached_suggestion(&line)
            .and_then(|command| CommandSuggestion::new(command, &line));
    }

    /// Right: accept the single visible suggestion. The shell line must still
    /// be the one the reminder was built from, or the reminder is stale.
    fn accept_suggestion(&mut self) -> bool {
        let Some(suggestion) = self.suggestion.take() else {
            return false;
        };
        if !self.shell_input_allowed() {
            return false;
        }
        // The shell is previewing its own completion: Right must reach it so
        // the user accepts the text actually on screen, not a different
        // reminder that happened to be computed for the same line.
        if self.shell_draws_prediction() {
            return false;
        }
        let Some(line) = self.confirmed_line() else {
            return false;
        };
        let Some(command) = accepted_suggestion(&suggestion, &line) else {
            return false;
        };
        let command = command.to_string();
        self.replace_line(&line, &command);
        true
    }

    /// Replace the shell's input line: delete `current` with backspaces and
    /// type `new`. The mirror is updated to the text that was sent, so later
    /// suggestions do not depend on the echo having arrived yet.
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
        // The submitted line is the shell's next prompt; a reminder left open
        // would point at text that no longer exists.
        self.suggestion = None;
    }

    /// Apply a key that reached the shell to the input-line mirror. Keys whose
    /// effect cannot be replayed (shell completion, history recall, word
    /// motion, yank, ...) mark the mirror unknown; the next edit re-reads the
    /// line from the grid.
    fn track_input_edit(&mut self, key: Key, mods: Modifiers) {
        let plain = !mods.ctrl && !mods.alt && !mods.meta;
        match key {
            // Tab belongs to the shell and may complete or move through its own
            // candidates, so the mirrored line is no longer trustworthy.
            Key::Tab => self.input.forget(),
            // Enter and Escape do not edit the line on their own.
            Key::Enter | Key::Escape => {}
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
                self.suggestion = None;
            }
            Key::Char(ch) if plain && !ch.is_control() => {
                let mut buf = [0u8; 4];
                self.input.insert(ch.encode_utf8(&mut buf));
            }
            _ => self.input.forget(),
        }
    }

    fn on_terminal_tab(&mut self, shift: bool, cx: &mut Context<Self>) {
        if self.search_open || self.exit.is_some() {
            return;
        }
        let modes = self
            .frame
            .as_ref()
            .map(|frame| frame.modes)
            .unwrap_or_default();
        if let Some(bytes) = terminal_tab_bytes(shift, modes) {
            self.note_input_start();
            self.input.forget();
            self.suggestion = None;
            self.session.write(bytes);
            self.selection = None;
            cx.notify();
        }
    }

    fn on_key_down(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        // Auto-repeat events must be forwarded: Windows marks every repeat of a
        // held key with `is_held`, and control keys such as Backspace and the
        // arrows never reach the text input path, so dropping them would make
        // the terminal ignore key repeat entirely. Printable characters still
        // fall through to WM_CHAR below, so repeats are not inserted twice.
        //
        // A key the IME owns never arrives here: the platform sends it to the
        // IME first (gpui-fast does not restore `VK_PROCESSKEY`), so whatever
        // reaches this view belongs to the terminal. Never gate these keys on a
        // composition flag: a commit that left the flag set used to swallow
        // Backspace, Enter and the arrows until the next typed character.
        // `prefer_character_input` is the platform saying the key is text
        // input's (a dead key or an AltGr chord); that text arrives through
        // WM_CHAR, so the key itself is not forwarded.
        if event.prefer_character_input {
            return;
        }
        if self.restart_on_enter
            && self.exit.is_some()
            && event.keystroke.key == "enter"
            && !event.keystroke.modifiers.shift
            && !event.keystroke.modifiers.control
            && !event.keystroke.modifiers.alt
            && !event.keystroke.modifiers.platform
        {
            cx.emit(TerminalViewEvent::RestartRequested);
            cx.stop_propagation();
            return;
        }
        // The shell echoes a forwarded key in its next frame, and that frame
        // repaints the pane. Remember the only visible state the key can
        // change before the echo (the selection and the suggestion), so the
        // notify at the end of the write path only pays for a second
        // full-window pass when it really changed something. Under software
        // rasterization one such pass costs 100+ ms.
        let suggestion_before = self.suggestion.clone();
        let had_selection = self.selection.is_some();
        let keystroke = &event.keystroke;
        let mods = Modifiers {
            shift: keystroke.modifiers.shift,
            ctrl: keystroke.modifiers.control,
            alt: keystroke.modifiers.alt,
            meta: keystroke.modifiers.platform,
        };

        // Shift+Insert is the classic terminal paste chord and is not
        // configurable, so it works next to whatever Settings assigns.
        if keystroke.key == "insert"
            && mods.shift
            && !mods.ctrl
            && !mods.alt
            && !mods.meta
            && !(self.search_open && self.search_is_focused(window, cx))
        {
            self.paste_clipboard(cx);
            cx.stop_propagation();
            return;
        }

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

        if let Some(resolver) = self.shortcut.clone()
            && let Some(command) = resolver(keystroke)
        {
            self.execute_command(command, keystroke, cx);
            cx.stop_propagation();
            return;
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

        // A bare Right accepts the one visible history suggestion. Without a
        // suggestion every Right stays the shell's key, so Tab completion,
        // cursor motion and PSReadLine's inline prediction keep working.
        if keystroke.key == "right"
            && !mods.shift
            && !mods.ctrl
            && !mods.alt
            && !mods.meta
            && self.accept_suggestion()
        {
            cx.stop_propagation();
            cx.notify();
            return;
        }

        let (key, mods) = match translate_key(keystroke) {
            Some(value) => value,
            None => return,
        };
        // Any other forwarded key may change the shell line before the echo
        // arrives. Clear the reminder now; modelled edits rebuild it below and
        // shell-owned rewrites wait for the next typed character.
        self.suggestion = None;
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
            // An edit may have changed the prefix; keep the suggestion in step
            // with it. Up/Down and Tab hand the line back to the shell, and the
            // frame still shows the text from before that rewrite, so the next
            // typed character rebuilds the reminder from the new line.
            if key != Key::Enter && key != Key::Tab && !recalls_shell_history(key, mods) {
                self.refresh_suggestion();
            }
            // Everything else the key changed is internal; the echo frame
            // paints the grid. Repainting here as well would double the cost
            // of every Backspace, arrow or Enter.
            if had_selection || self.suggestion != suggestion_before {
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
        let suggestion_before = self.suggestion.clone();
        let had_selection = self.selection.is_some();
        if self
            .frame
            .as_ref()
            .is_some_and(|frame| frame.display_offset > 0)
        {
            self.session.scroll_to_bottom();
        }
        self.suggestion = None;
        self.note_input_start();
        self.track_input_edit(key, mods);
        self.session.write(bytes);
        self.selection = None;
        if !recalls_shell_history(key, mods) {
            self.refresh_suggestion();
        }
        if had_selection || self.suggestion != suggestion_before {
            cx.notify();
        }
    }

    pub fn copy_visible(&mut self, cx: &mut Context<Self>) {
        if let Some(frame) = &self.frame
            && frame.rows > 0
            && frame.cols > 0
        {
            let range = match self.selection {
                Some(selection) => GridRange {
                    start: selection.start,
                    end: selection.end,
                },
                None => {
                    let last_row = frame.rows.saturating_sub(1) as usize;
                    let last_col = frame.cols.saturating_sub(1) as usize;
                    GridRange {
                        start: (
                            Selection::viewport_row(0, frame.display_offset, frame.history_size),
                            0,
                        ),
                        end: (
                            Selection::viewport_row(
                                last_row,
                                frame.display_offset,
                                frame.history_size,
                            ),
                            last_col,
                        ),
                    }
                }
            };
            self.session.copy_range(range);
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
    fn copy_selection(&self) {
        let Some(selection) = self.selection else {
            return;
        };
        if !selection_spans_text(selection) {
            return;
        }
        self.session.copy_range(GridRange {
            start: selection.start,
            end: selection.end,
        });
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

    pub fn paste_clipboard(&mut self, cx: &mut Context<Self>) {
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
        self.suggestion = None;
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
            self.suggestion = None;
        } else {
            self.refresh_suggestion();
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
        self.suggestion = None;
        let placeholder = self.search_placeholder.clone();
        let field = cx.new(|cx| InputState::new(window, cx).placeholder(placeholder));
        let focus = field.read(cx).focus_handle(cx).clone();
        window.focus(&focus, cx);
        cx.subscribe(&field, |this, field, event: &InputEvent, cx| match event {
            InputEvent::Change => {
                let value = field.read(cx).value().to_string();
                if value != this.search_query {
                    this.search_query = value;
                    this.update_search();
                    cx.notify();
                }
            }
            InputEvent::PressEnter { shift, .. } => {
                this.step_search(!*shift);
                cx.notify();
            }
            InputEvent::Focus | InputEvent::Blur => {}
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
            let focus = field.read(cx).focus_handle(cx).clone();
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
            .is_some_and(|field| field.read(cx).focus_handle(cx).is_focused(window))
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
        if offset != frame.display_offset {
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
        let font = Font {
            family: self.style.font_family.clone(),
            ..Default::default()
        };
        let (cell_width, line_height) = self.cell_metrics(window, &font, px(self.style.font_size));
        let x = position.x
            - bounds.origin.x
            - px(self.style.padding)
            - self.timestamp_width(cell_width);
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
        self.suggestion = None;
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
        // the reminder would be describing the wrong line.
        if self.suggestion.take().is_some() {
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
        let (modes, display_offset, history_size) = self
            .frame
            .as_ref()
            .map(|frame| (frame.modes, frame.display_offset, frame.history_size))
            .unwrap_or_default();
        let Some((row, col)) = self.cell_at(event.position, window) else {
            return;
        };
        if (event.modifiers.control || event.modifiers.platform)
            && let Some(url) = self
                .frame
                .as_ref()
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
                self.session.write_pointer(bytes);
            }
            self.selecting = false;
            return;
        }
        self.selection = self.frame.as_ref().and_then(|frame| {
            selection_for_click(
                frame,
                row,
                col,
                event.click_count,
                display_offset,
                history_size,
            )
        });
        self.selecting = self.selection.is_some();
        if self.selection.is_some() {
            cx.notify();
        }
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
                None if modes.mouse_mode == cob_term_core::MouseMode::Motion => {
                    Some((cob_term_core::MouseButton::Left, MouseKind::Motion))
                }
                None => None,
            };
            if let Some((button, kind)) = motion
                && let Some((row, col)) = self.cell_at(event.position, window)
                && let Some(bytes) = encode_mouse(
                    button,
                    kind,
                    col as u16,
                    row as u16,
                    translate_modifiers(event.modifiers),
                    modes,
                )
            {
                self.session.write_pointer(bytes);
            }
            return;
        }
        if !self.selecting {
            return;
        }
        if let Some((row, col)) = self.cell_at(event.position, window) {
            let Some(frame) = self.frame.as_ref() else {
                return;
            };
            let content_row =
                Selection::viewport_row(row, frame.display_offset, frame.history_size);
            if let Some(selection) = self.selection.as_mut() {
                // Pointer events arrive far faster than cells change, and each
                // notify repaints the whole window on a software renderer.
                if selection.end != (content_row, col) {
                    selection.end = (content_row, col);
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
            if let Some(button) = translate_mouse_button(event.button)
                && let Some((row, col)) = self.cell_at(event.position, window)
                && let Some(bytes) = encode_mouse(
                    button,
                    MouseKind::Release,
                    col as u16,
                    row as u16,
                    translate_modifiers(event.modifiers),
                    modes,
                )
            {
                self.session.write_pointer(bytes);
            }
            self.selecting = false;
            self.suppress_click_move = false;
            return;
        }
        self.selecting = false;
        let selection_has_text = self
            .frame
            .as_deref()
            .is_some_and(|frame| selection_has_text(frame, self.selection));
        if was_selecting && selection_copies_on_release(self.style.selection_action) {
            self.copy_selection();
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
            && self.ime_preedit.is_empty()
            && self.exit.is_none();
        self.suppress_click_move = false;
        if click_moved && let Some((row, col, right_half)) = self.hit_cell(event.position, window) {
            self.move_caret_to(row, col, right_half);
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
            .is_some_and(|frame| selection_has_text(frame, self.selection));
        if selection_copies_on_release(self.style.selection_action) {
            self.copy_selection();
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
            .is_some_and(|frame| selection_has_text(frame, self.selection));
        let action = right_click_action(self.style.right_click_action, selection_has_text);
        self.on_aux_mouse_down(cob_term_core::MouseButton::Right, action, event, window, cx);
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
            .is_some_and(|frame| selection_has_text(frame, self.selection));
        let action = middle_click_action(self.style.middle_click_action, selection_has_text);
        self.on_aux_mouse_down(
            cob_term_core::MouseButton::Middle,
            action,
            event,
            window,
            cx,
        );
    }

    /// Right and middle clicks share focus, mouse-reporting and paste logic.
    /// Only the configured non-reporting action and encoded button differ.
    fn on_aux_mouse_down(
        &mut self,
        button: cob_term_core::MouseButton,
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
            cx.stop_propagation();
            return;
        }
        match action {
            AuxClickAction::None => {}
            AuxClickAction::Copy => {
                self.copy_selection();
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
        self.on_aux_mouse_up(cob_term_core::MouseButton::Right, event, window, cx);
    }

    fn on_middle_mouse_up(
        &mut self,
        event: &gpui::MouseUpEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.on_aux_mouse_up(cob_term_core::MouseButton::Middle, event, window, cx);
    }

    fn on_aux_mouse_up(
        &mut self,
        button: cob_term_core::MouseButton,
        event: &gpui::MouseUpEvent,
        window: &mut Window,
        _cx: &mut Context<Self>,
    ) {
        let modes = self
            .frame
            .as_ref()
            .map(|frame| frame.modes)
            .unwrap_or_default();
        if modes.mouse_reporting()
            && let Some((row, col)) = self.cell_at(event.position, window)
            && let Some(bytes) = encode_mouse(
                button,
                MouseKind::Release,
                col as u16,
                row as u16,
                translate_modifiers(event.modifiers),
                modes,
            )
        {
            self.session.write_pointer(bytes);
        }
    }

    fn on_wheel(&mut self, event: &gpui::ScrollEvent, window: &mut Window, cx: &mut Context<Self>) {
        if event.modifiers.control {
            let lines = wheel_scroll_lines(event.delta);
            if lines != 0.0 {
                cx.emit(TerminalViewEvent::Zoom(if lines > 0.0 { 1 } else { -1 }));
                cx.stop_propagation();
            }
            return;
        }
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
            .ime_preedit_selection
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
        ime_marked_range(&self.ime_preedit)
    }

    fn unmark_text(&mut self, _window: &mut Window, cx: &mut Context<Self>) {
        // Ending a composition with no inline text removes no pixel; the
        // repaint it used to force was a full extra window pass per keystroke.
        let drawn = !self.ime_preedit.is_empty();
        self.clear_ime_preedit();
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
        // suggestion changing. Notifying regardless painted the
        // unchanged grid once more on every typed key (100+ ms per extra
        // pass under software rasterization).
        let preedit_drawn = !self.ime_preedit.is_empty();
        let suggestion_before = self.suggestion.clone();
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
            self.suggestion = None;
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
                self.suggestion = None;
            } else {
                self.refresh_suggestion();
            }
        }
        self.clear_ime_preedit();
        if preedit_drawn || self.suggestion != suggestion_before {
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
        let suggestion_before = self.suggestion.clone();
        if self
            .frame
            .as_ref()
            .is_some_and(|frame| frame.display_offset > 0)
        {
            self.session.scroll_to_bottom();
        }
        // An empty composition string stays display-only, like ELYTerminal's
        // marked text: Sogou and similar IMEs can keep the pinyin in their own
        // popup and own Backspace/Enter there. No key is gated on this text.
        if self.ime_preedit.is_empty() {
            // A reminder left open before the IME started would cover the new
            // inline preedit and point at a prefix the user is about to
            // replace.
            self.suggestion = None;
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
        if preedit_before != self.ime_preedit || self.suggestion != suggestion_before {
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
        let font = Font {
            family: self.style.font_family.clone(),
            ..Default::default()
        };
        let (cell_width, line_height) = self.cell_metrics(window, &font, px(self.style.font_size));
        let padding = px(self.style.padding);
        // Chinese IMEs anchor the candidate window at the composition caret.
        // Pinyin is ASCII, so one cell per character places the candidate
        // immediately after the inline preedit.
        let advance = cell_width * self.ime_preedit.chars().count() as f32;
        let origin = gpui::point(
            element_bounds.origin.x
                + padding
                + self.timestamp_width(cell_width)
                + cell_width * frame.cursor.col as f32
                + advance,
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

        let theme = cx.theme();
        let palette = self.palette();
        let font = Font {
            family: self.style.font_family.clone(),
            ..Default::default()
        };
        let font_size = px(self.style.font_size);
        let padding = px(self.style.padding);
        let (cell_width, line_height) = self.cell_metrics(window, &font, font_size);
        let timestamp_width = self.timestamp_width(cell_width);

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
            let (cols, rows) = grid_size_with_left_inset(
                bounds,
                px(cell_w),
                px(line_h),
                padding,
                self.timestamp_width(px(cell_w)),
            );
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
            palette,
            selection: self.selection,
            selection_bg: self.style.selection_bg,
            cursor_shown: true,
            cursor_hollow: !self.view_focused,
            frosted: self.style.frosted_panes,
            behind: self.style.behind,
            cache: self.paint_cache.clone(),
            ime_preedit: (!self.ime_preedit.is_empty()).then(|| self.ime_preedit.clone()),
            suggestion: self
                .suggestion
                .as_ref()
                .map(|suggestion| suggestion.suffix().to_string()),
            timestamps: if self.timestamps_visible {
                frame
                    .row_timestamps
                    .iter()
                    .map(|timestamp| timestamp.map(format_line_timestamp))
                    .collect()
            } else {
                Vec::new()
            },
            timestamp_width,
            timestamp_font_size: font_size * TIMESTAMP_FONT_SCALE,
        };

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
        let expanded = dragging || hovered;
        let thumb_color = if dragging {
            theme.scrollbar_thumb_hover
        } else {
            theme.scrollbar_thumb
        };
        let scrollbar = (!frame.modes.mouse_reporting() && !frame.modes.alternate_screen)
            .then(|| scrollbar_thumb(frame.history_size, frame.display_offset, frame.rows))
            .flatten()
            .map(|(top, height)| {
                // Keep a hairline visible so scrollable history is discoverable;
                // hover and drag reveal the theme-sized target.
                div()
                    .absolute()
                    .top(relative(top))
                    .right(px(0.0))
                    .w(px(scrollbar_render_width(
                        self.style.scrollbar_width,
                        expanded,
                    )))
                    .h(relative(height))
                    .rounded(theme.radius)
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
            .key_context("Terminal")
            .cursor(CursorStyle::IBeam)
            .on_key_down(cx.listener(Self::on_key_down))
            .on_action(cx.listener(|this, _: &TerminalTab, _, cx| {
                this.on_terminal_tab(false, cx);
            }))
            .on_action(cx.listener(|this, _: &TerminalTabPrev, _, cx| {
                this.on_terminal_tab(true, cx);
            }))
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
                    .border_color(theme.primary)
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
                                    let (cols, rows) = grid_size_with_left_inset(
                                        bounds,
                                        px(cell_width),
                                        px(line_height),
                                        px(this.style.padding),
                                        this.timestamp_width(px(cell_width)),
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
            .when(self.search_open, |this| match search_field {
                Some(field) => {
                    let count = if self.search_matches.is_empty() {
                        "0/0".to_string()
                    } else {
                        format!("{}/{}", self.search_index + 1, self.search_matches.len())
                    };
                    // Same bar as the editor's Ctrl+F: query, count and the
                    // up/down jump buttons live in one shared component.
                    this.child(crate::ui::kit::find_bar(
                        theme,
                        crate::ui::kit::FindBar {
                            id: "terminal-search-bar",
                            query: field.into_any_element(),
                            count: count.into(),
                            prev: crate::ui::kit::FindNav {
                                id: "terminal-search-prev",
                                glyph: "↑",
                                enabled: !self.search_matches.is_empty(),
                                action: Some(Box::new(cx.listener(|this, _event, _window, cx| {
                                    this.step_search(false);
                                    cx.notify();
                                }))),
                            },
                            next: crate::ui::kit::FindNav {
                                id: "terminal-search-next",
                                glyph: "↓",
                                enabled: !self.search_matches.is_empty(),
                                action: Some(Box::new(cx.listener(|this, _event, _window, cx| {
                                    this.step_search(true);
                                    cx.notify();
                                }))),
                            },
                            close: Box::new(cx.listener(|this, _event, window, cx| {
                                this.close_search(window, cx);
                            })),
                            expand: None,
                            options: Vec::new(),
                            replace: None,
                            // The press must still reach the pane so clicking
                            // the box activates it; `search_bounds` keeps it
                            // out of click-to-position instead.
                            swallow_mouse: false,
                            bounds: Some(search_bounds.clone()),
                        },
                    ))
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
                        .rounded(theme.radius)
                        .bg(theme.danger)
                        .text_color(theme.danger_foreground)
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
                        .bg(theme.popover)
                        .text_color(theme.muted_foreground)
                        .text_sm()
                        .child(match self.exit {
                            Some(Some(code)) => format!("process exited with code {code}"),
                            _ => "process exited".to_string(),
                        }),
                )
            })
    }
}

fn format_line_timestamp(timestamp: std::time::SystemTime) -> SharedString {
    SharedString::from(cob_brand::time::beijing_clock_time(timestamp))
}

fn translate_mouse_button(button: gpui::MouseButton) -> Option<cob_term_core::MouseButton> {
    match button {
        MouseButton::Left => Some(cob_term_core::MouseButton::Left),
        MouseButton::Middle => Some(cob_term_core::MouseButton::Middle),
        MouseButton::Right => Some(cob_term_core::MouseButton::Right),
        _ => None,
    }
}

/// The range GPUI reports to the native IME: the visible preedit, like
/// ELYTerminal's marked text. Nothing is marked when the IME draws its pinyin
/// in its own popup, which is display state only and never gates keys.
fn ime_marked_range(preedit: &str) -> Option<Range<usize>> {
    (!preedit.is_empty()).then(|| 0..preedit.encode_utf16().count())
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

fn terminal_tab_bytes(shift: bool, modes: Modes) -> Option<Vec<u8>> {
    encode_key(
        Key::Tab,
        Modifiers {
            shift,
            ..Modifiers::NONE
        },
        modes,
    )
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

    // On layouts where the logical key differs from the typed character, the
    // typed character wins for printable input.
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

fn scrollbar_render_width(configured_width: f32, expanded: bool) -> f32 {
    if expanded {
        configured_width
    } else {
        configured_width.min(SCROLLBAR_LINE_WIDTH)
    }
}

/// What one wheel event means for the pane, decided from the terminal modes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum WheelAction {
    /// The program asked for mouse reporting: report the notch as a button.
    Mouse(cob_term_core::MouseButton),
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
            cob_term_core::MouseButton::WheelUp
        } else {
            cob_term_core::MouseButton::WheelDown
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

fn line_timestamps_can_show(
    enabled: bool,
    alternate_screen: bool,
    agent_owns_screen: bool,
) -> bool {
    enabled && !alternate_screen && !agent_owns_screen
}

/// Whether a command below the shell is consuming terminal input.
///
/// An unobserved process table must not disable suggestions: platforms without
/// a local process backend still rely on the screen-mode checks above.
fn child_process_owns_terminal(activity: ProcessActivity) -> bool {
    activity.observed && activity.is_running()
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

/// Whether the key asks the shell to recall a history entry. The mirror cannot
/// replay that edit, and the grid still shows the line from before the recall,
/// so the suggestion must not be rebuilt from it right away.
fn recalls_shell_history(key: Key, mods: Modifiers) -> bool {
    match key {
        Key::Up | Key::Down => !mods.ctrl && !mods.alt && !mods.meta,
        // PSReadLine runs in Emacs mode: C-p/C-n walk the shell's history.
        Key::Char('p') | Key::Char('n') => mods.ctrl && !mods.alt && !mods.meta,
        _ => false,
    }
}

/// The command Right should accept, but only while the shell still has the
/// exact line the reminder was built from.
fn accepted_suggestion<'a>(suggestion: &'a CommandSuggestion, line: &str) -> Option<&'a str> {
    (suggestion.original() == line).then_some(suggestion.command())
}

/// Mirror of the shell's editable input line.
///
/// The suggestion prefix must be the text the shell has, not the last keys the
/// pane sent: the shell can recall its own history, redraw the prompt or
/// complete a word itself. `anchor` records where the prompt ended when the
/// line began, so the line can be re-read from the grid after an edit the
/// mirror cannot replay. `text` is the fast path for the suggestion, and it is
/// what Enter records **only while the mirror replayed every edit**: text
/// adopted from the grid can still show the line as it was before a key the
/// shell has not echoed yet (see [`InputLine::adopted`]).
#[derive(Debug, Default)]
struct InputLine {
    /// Grid position of the prompt end when this line started.
    anchor: Option<(u16, u16)>,
    /// Our copy of the line; `None` after an edit that is not modelled.
    text: Option<String>,
    /// `text` was read back from the grid to build the suggestion, not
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
    /// empty mirror. Every key that edits the line updates this copy, so Enter
    /// does not have to wait for the echo to reach a frame.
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

    /// Take the line from the grid for the suggestion. Adopted text is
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
            palette: cob_term_core::Palette::default(),
            font_family: SharedString::from("Test Mono"),
            font_size: 14.0,
            padding: 6.0,
            scrollbar_width: 8.0,
            frosted_panes: false,
            behind: None,
            // Not read by the tests that build this style; a literal colour
            // here would fail `no_colour_literals_outside_theme`.
            selection_bg: 0x0,
            selection_action: TerminalSelectionAction::CopyAndClear,
            right_click_action: TerminalRightClickAction::Paste,
            middle_click_action: TerminalMiddleClickAction::None,
            line_timestamps: false,
        }
    }

    fn meta() -> SessionMeta {
        SessionMeta {
            name: "test".to_string(),
            title: Some("title".to_string()),
            task: None,
            status: SessionStatus::Working,
            started_at: std::time::Instant::now(),
            status_since_ms: 0,
            last_output_ms: None,
            last_input_ms: None,
            bytes_out: 0,
            activity: [0; cob_agent::ACTIVITY_BUCKETS],
            exit_code: None,
            ended_ms: None,
            agent: None,
            agent_source: None,
            finished_unread: false,
            diagnostics: Default::default(),
            program_status: Vec::new(),
            pending_interactions: Vec::new(),
        }
    }

    fn pending(
        id: &str,
        kind: Option<cob_agent::Kind>,
        msg: &str,
    ) -> cob_agent::PendingInteraction {
        cob_agent::PendingInteraction {
            id: id.to_string(),
            kind,
            progress: None,
            app: None,
            title: None,
            msg: Some(msg.to_string()),
        }
    }

    fn program(
        id: &str,
        state: cob_agent::ProgramState,
        progress: Option<u8>,
        title: Option<&str>,
        msg: Option<&str>,
    ) -> cob_agent::ProgramRecord {
        cob_agent::ProgramRecord {
            id: id.to_string(),
            record: cob_agent::Record {
                state,
                kind: None,
                progress,
                app: None,
                title: title.map(str::to_string),
                msg: msg.map(str::to_string),
            },
        }
    }

    #[test]
    fn meta_key_tracks_pending_interactions_and_program_status() {
        use cob_agent::{Kind, ProgramState};

        let base = meta();
        assert_eq!(MetaKey::of(&base), MetaKey::of(&base.clone()));

        let mut pending_added = base.clone();
        pending_added.pending_interactions = vec![pending("p1", Some(Kind::Permission), "Allow?")];
        assert_ne!(MetaKey::of(&base), MetaKey::of(&pending_added));

        let mut pending_removed = pending_added.clone();
        pending_removed.pending_interactions.clear();
        assert_ne!(MetaKey::of(&pending_added), MetaKey::of(&pending_removed));

        let mut kind_changed = pending_added.clone();
        kind_changed.pending_interactions[0].kind = Some(Kind::Question);
        assert_ne!(MetaKey::of(&pending_added), MetaKey::of(&kind_changed));

        let mut prompt_changed = pending_added.clone();
        prompt_changed.pending_interactions[0].msg = Some("Deny?".to_string());
        assert_ne!(MetaKey::of(&pending_added), MetaKey::of(&prompt_changed));

        let mut pending_same_two = pending_added.clone();
        pending_same_two.pending_interactions = vec![
            pending("p1", Some(Kind::Permission), "Allow?"),
            pending("p2", Some(Kind::Auth), "Second?"),
        ];
        let mut pending_reordered = pending_same_two.clone();
        pending_reordered.pending_interactions.swap(0, 1);
        assert_ne!(
            MetaKey::of(&pending_same_two),
            MetaKey::of(&pending_reordered)
        );

        let mut program_added = base.clone();
        program_added.program_status = vec![program(
            "a",
            ProgramState::Working,
            Some(10),
            Some("Build"),
            None,
        )];
        assert_ne!(MetaKey::of(&base), MetaKey::of(&program_added));

        let mut state_changed = program_added.clone();
        state_changed.program_status[0].record.state = ProgramState::Done;
        assert_ne!(MetaKey::of(&program_added), MetaKey::of(&state_changed));

        let mut progress_changed = program_added.clone();
        progress_changed.program_status[0].record.progress = Some(20);
        assert_ne!(MetaKey::of(&program_added), MetaKey::of(&progress_changed));

        let mut title_changed = program_added.clone();
        title_changed.program_status[0].record.title = Some("Test".to_string());
        assert_ne!(MetaKey::of(&program_added), MetaKey::of(&title_changed));

        let mut msg_changed = program_added.clone();
        msg_changed.program_status[0].record.msg = Some("Running".to_string());
        assert_ne!(MetaKey::of(&program_added), MetaKey::of(&msg_changed));

        let mut program_same_two = program_added.clone();
        program_same_two.program_status = vec![
            program("a", ProgramState::Working, Some(10), Some("Build"), None),
            program("b", ProgramState::Idle, None, None, None),
        ];
        let mut program_reordered = program_same_two.clone();
        program_reordered.program_status.swap(0, 1);
        assert_ne!(
            MetaKey::of(&program_same_two),
            MetaKey::of(&program_reordered)
        );

        // Non-rendered counters keep the key stable while output streams.
        let mut counters = base.clone();
        counters.bytes_out = 4096;
        counters.activity[0] = 12;
        counters.status_since_ms = 99;
        assert_eq!(MetaKey::of(&base), MetaKey::of(&counters));
    }

    #[test]
    fn timestamps_hide_for_agent_and_alternate_screen_views() {
        assert!(line_timestamps_can_show(true, false, false));
        assert!(!line_timestamps_can_show(false, false, false));
        assert!(!line_timestamps_can_show(true, true, false));
        assert!(!line_timestamps_can_show(true, false, true));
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
    fn the_marked_range_is_the_visible_ime_preedit() {
        // Only an inline preedit is marked: it has to sit at the shell caret
        // so the candidate window follows. When the IME draws its pinyin in
        // its own popup (Sogou) the preedit is empty, nothing is marked, and
        // the keys stay the platform's to route.
        assert_eq!(ime_marked_range("shijie"), Some(0..6));
        assert_eq!(ime_marked_range("中"), Some(0..1));
        assert_eq!(ime_marked_range(""), None);
    }

    /// Printable keys are the ones GPUI turns into WM_CHAR; everything else
    /// (Enter, Tab, Backspace, modified chords) must keep the key path. The
    /// suggestion leaves printable keys to the input handler, so the two paths
    /// must agree on what "printable" means.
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
        recoloured.palette.background = cob_term_core::Rgb::new(1, 2, 3);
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
        let theme = gpui_kit::component::Theme::default();
        let palette = Palette::default();
        let style = TerminalStyle::from_gpui_kit(
            &theme,
            palette,
            0,
            TerminalSelectionAction::default(),
            TerminalRightClickAction::default(),
            TerminalMiddleClickAction::default(),
        )
        .with_font_family("Test Mono")
        .with_font_size(13.0);
        assert_eq!(style.palette, palette);
        assert_eq!(style.font_family.as_ref(), "Test Mono");
        assert_eq!(style.font_size, 13.0);
        assert_eq!(style.scrollbar_width, 8.0);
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
                start: (-2, 4),
                end: (-2, 6),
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
    fn a_selection_anchor_follows_viewport_scroll_and_output() {
        let frame = frame_with(&["zero", "hello world", "second line"]);
        let history = 100;
        let anchor = Selection {
            start: (Selection::viewport_row(1, frame.display_offset, history), 6),
            end: (Selection::viewport_row(2, frame.display_offset, history), 5),
        };

        // Scrolling two lines up moves the same anchor down two viewport rows.
        // `history_size` is unchanged because no output arrived.
        let after_scroll = anchor.to_viewport(2, 100);
        assert_eq!(after_scroll.start.0, 3);
        assert_eq!(after_scroll.end.0, 4);

        // One output line moves the text into history and advances both offset
        // and history size by one; its viewport position must stay put.
        let after_output = anchor.to_viewport(3, 101);
        assert_eq!(after_output.start.0, 3);
        assert_eq!(after_output.end.0, 4);
    }

    #[test]
    fn selected_text_reads_the_same_cells_after_scrolling() {
        let mut frame = frame_with(&["older", "hello world", "second line", "prompt"]);
        frame.history_size = 4;
        frame.display_offset = 1;
        let selection = Selection {
            start: (4, 6),
            end: (5, 5),
        };
        assert_eq!(
            selected_text(&frame, selection).as_deref(),
            Some("world\nsecond")
        );

        let mut scrolled = frame_with(&["another", "older", "hello world", "second line"]);
        scrolled.history_size = 4;
        scrolled.display_offset = 2;
        assert_eq!(
            selected_text(&scrolled, selection).as_deref(),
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

        frame.modes.mouse_mode = cob_term_core::MouseMode::Click;
        assert_eq!(caret_move(&frame, 0, 3, false), None);
        frame.modes.mouse_mode = cob_term_core::MouseMode::Off;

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
            mouse_mode: cob_term_core::MouseMode::Click,
            ..Modes::default()
        };
        assert_eq!(
            wheel_action(notch(true), mouse),
            WheelAction::Mouse(cob_term_core::MouseButton::WheelUp)
        );
        assert_eq!(
            wheel_action(notch(false), mouse),
            WheelAction::Mouse(cob_term_core::MouseButton::WheelDown)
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
            mouse_mode: cob_term_core::MouseMode::Click,
            ..Modes::default()
        };
        assert_eq!(
            wheel_action(notch(true), alt_mouse),
            WheelAction::Mouse(cob_term_core::MouseButton::WheelUp)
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
    fn scrollbar_rests_as_a_hairline_and_expands_to_its_hit_band() {
        assert_eq!(scrollbar_render_width(8.0, false), 2.0);
        assert_eq!(scrollbar_render_width(8.0, true), 8.0);
        assert_eq!(scrollbar_render_width(1.5, false), 1.5);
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
            "the suggestion still uses the newest text"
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
    fn a_background_agent_does_not_block_shell_suggestions() {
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
    fn tab_is_always_encoded_for_the_shell() {
        let tab = gpui::Keystroke {
            modifiers: gpui::Modifiers::default(),
            key: "tab".to_string(),
            key_char: None,
        };
        assert_eq!(translate_key(&tab), Some((Key::Tab, Modifiers::NONE)));
        assert_eq!(
            encode_key(Key::Tab, Modifiers::NONE, Modes::default()).unwrap(),
            b"\t"
        );
        assert_eq!(
            encode_key(Key::Tab, Modifiers::shift(), Modes::default()).unwrap(),
            b"\x1b[Z"
        );
        assert_eq!(
            terminal_tab_bytes(false, Modes::default()).as_deref(),
            Some(b"\t".as_slice()),
            "the keymap action must send completion to the shell"
        );
        assert_eq!(
            terminal_tab_bytes(true, Modes::default()).as_deref(),
            Some(b"\x1b[Z".as_slice()),
            "Shift+Tab must reach reverse completion instead of moving focus"
        );
    }

    #[test]
    fn right_accepts_only_a_suggestion_for_the_current_line() {
        let suggestion = CommandSuggestion::new("git status".to_string(), "git s").unwrap();
        assert_eq!(
            accepted_suggestion(&suggestion, "git s"),
            Some("git status")
        );
        assert_eq!(accepted_suggestion(&suggestion, "git st"), None);
        assert_eq!(accepted_suggestion(&suggestion, ""), None);
    }

    #[test]
    fn history_recall_keys_are_recognised_for_the_suggestion_refresh() {
        let none = Modifiers::NONE;
        assert!(recalls_shell_history(Key::Up, none));
        assert!(recalls_shell_history(Key::Down, none));
        assert!(recalls_shell_history(Key::Char('p'), Modifiers::ctrl()));
        assert!(recalls_shell_history(Key::Char('n'), Modifiers::ctrl()));
        // Typing and modelled edits still refresh the suggestion.
        assert!(!recalls_shell_history(Key::Char('g'), none));
        assert!(!recalls_shell_history(Key::Backspace, none));
        // Ctrl+Up is not history recall; the chord belongs to the shell.
        assert!(!recalls_shell_history(Key::Up, Modifiers::ctrl()));
    }
}
