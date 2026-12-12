//! The application shell: workspaces sidebar, tabs, recursive split panes and
//! the SSH connection form.

use std::cell::{Cell, RefCell};
use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::{Arc, LazyLock};
use std::time::{Duration, Instant};

use cob_agent::{
    AgentDefinition, AgentHealth, AgentView, DiscoveryOptions, RegistryAgent, SessionStatus,
    ShellKind, discover_local, resolve_registry, searchable_bins, tokenize_args,
    validate_definition,
};
use cob_config::{
    AppSettings, AutoSaveMode, EditorMode, ExplorerSortOrder, FontChoice, Language,
    PostCommitCommand, SmartCommitChanges, TerminalMiddleClickAction, TerminalRightClickAction,
    TerminalSelectionAction, ThemeId, UntrackedChanges,
};
use cob_connections::SavedSession;
use cob_explorer::{
    BadgeRule, ExplorerEntry, ExplorerKind, ExplorerNode, ExplorerState, FileUndo, NestingConfig,
    SortOrder, UndoStack,
};
use cob_fs::{
    DeleteOutcome, Entry, EntryKind, FileContent, FsError, LineEnding, Listing, LocalFs,
    TextEncoding, WriteResult,
};
use cob_git::{
    CommitOptions, ConflictSide, DiffRow, DiffRowKind, FileDiff, GitBranch, GitCommit, GitDiff,
    GitFile, GitOperation, GitRepo, GitStash, GitStatus, parse_branches, parse_log, parse_status,
};
use cob_layout::{Layout, PaneNode, SplitDirection, TabLayout};
use cob_remote::{RemoteDirEntry, RemoteFs, RemoteFsError};
use cob_scm::{
    ScmOptions, ScmSectionKind, ScmSnapshot, ScmViewState, SmartCommitPlan, UntrackedMode,
    ValidationSeverity, validate_commit_message,
};
use cob_search::SearchOptions;
use cob_session::{ProcessActivity, SessionConfig, SessionHandle, SessionKind, spawn_local};
use cob_ssh::{SshAuth, SshConfig, SshControl, SshSession};
use cob_workspace::{SidebarNode, WorkspaceSet};
use gpui::prelude::*;
use gpui::{
    AnyElement, Bounds, ClickEvent, ClipboardItem, Context, Corners, CursorStyle,
    ElementInputHandler, Entity, EntityInputHandler, HighlightStyle, Hsla, ImgResourceLoader,
    KeyDownEvent, ListHorizontalSizingBehavior, MouseButton, MouseClickEvent, MouseDownEvent,
    NavigationDirection, Pixels, Point, Render, Resource, Rgba, ScrollDelta, ScrollHandle,
    ScrollStrategy, SharedString, Size, StyledText, UTF16Selection, UniformListScrollHandle,
    Window, WindowControlArea, canvas, div, img, px, relative, rgb, uniform_list,
};
use notify::{RecommendedWatcher, RecursiveMode, Watcher};

mod columns;
mod connections;
mod context_menu;
mod dock;
mod editor;
mod editor_drawer;
mod editor_model;
mod files;
mod hosts;
mod ids;
mod image_info;
mod image_model;
mod keys;
mod modals;
mod nav;
mod palette;
mod pane_icons;
mod panes;
mod remote;
mod scm;
mod search;
mod settings;
mod shell;
mod ssh;
mod workspaces;

use self::columns::{ColumnViews, FilesUiState};
use self::connections::Connections;
use self::editor::EditorLineIndex;
use self::editor_model::*;
use self::image_model::*;
use self::nav::*;

use crate::command_history::CommandHistoryStore;
use crate::fonts::TERMINAL_FONT_FAMILY;
use crate::markdown;
use crate::runtime;
use crate::storage;
use crate::theme;
use crate::ui::kit;
use crate::ui::rem_scope::dialog as dialog_scope;
use crate::ui::scrollbar::ScrollbarBase;
use crate::ui::terminal_view::{
    TerminalCommand, TerminalConfig, TerminalStyle, TerminalView, TerminalViewEvent,
};
use crate::ui::text_field::TextField;
use crate::ui::tooltip::TextTooltip;

/// Every SSH entry point (login form, startup restore, new tab/split) asks for
/// the same initial terminal size and uses the same connect deadline, so the
/// three flows cannot drift apart.
pub(super) const SSH_TERMINAL_COLS: u16 = 110;
pub(super) const SSH_TERMINAL_ROWS: u16 = 32;
pub(super) const SSH_CONNECT_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(20);

const TITLEBAR_HEIGHT: f32 = 30.0;
const TITLEBAR_NAV_BUTTON: f32 = 30.0;
const TITLEBAR_NAV_GAP: f32 = 4.0;
/// A caption button's width, matching ELYTerminal's 46 px and Windows' own
/// caption metrics; the three sit flush with no gap.
const TITLEBAR_CAPTION_WIDTH: f32 = 46.0;
/// A caption glyph's box and stroke: the lucide set ELYTerminal draws, whose
/// 2 px stroke on a 24-unit box scales with the icon.
const TITLEBAR_CAPTION_ICON: f32 = 14.0;
const TITLEBAR_CAPTION_STROKE: f32 = 1.2;

/// The mark shown before the app name. A 128 px PNG is downscaled into the
/// titlebar's 16 px slot. It deliberately uses a bitmap: GPUI 0.2.2's embedded
/// SVG path in `ImageSource::Image` skips the RGBA->BGRA conversion and would
/// render the lime accent as teal.
static TITLEBAR_LOGO: LazyLock<Arc<gpui::Image>> = LazyLock::new(|| {
    Arc::new(gpui::Image::from_bytes(
        gpui::ImageFormat::Png,
        include_bytes!("../assets/icon-titlebar.png").to_vec(),
    ))
});

const DOCK_RAIL_WIDTH: f32 = 46.0;
/// Height of the window's top chrome: the terminal tab bar, the sidebar's
/// WORKSPACE header, the editor's file tabs and the dock's path row. All four
/// share this height so their bottom rules form one continuous line across
/// the window.
const TOP_BAR_HEIGHT: f32 = 34.0;
/// Header of the sidebar's session section. It is one line of small text, not
/// a kit row, so it is shorter than the workspace header.
const SIDEBAR_SESSION_HEADER: f32 = 28.0;
/// Grab area of the vertical splitter between the workspace and session
/// sections. The visible seam is 1 px; the rest is a transparent hit area.
const SIDEBAR_SECTION_SPLITTER: f32 = kit::splitter::HIT;
/// Bottom control that switches between the full sidebar and its status rail.
const SIDEBAR_TOGGLE_HEIGHT: f32 = 32.0;
/// The workspace list never shrinks below three rows while the session list
/// always keeps this much room, whatever the saved height says.
const MIN_WORKSPACE_LIST: f32 = 96.0;
const MIN_SESSION_PANEL: f32 = 120.0;

/// Visible width of every splitter (sidebar, editor, dock). The drag handle is
/// a wider transparent overlay so a 1px line stays easy to grab.
const SPLITTER_WIDTH: f32 = kit::splitter::LINE;
/// Transparent hit area of a sidebar/editor/dock splitter. It extends toward
/// the panel being resized, which is painted before the handle. Matches
/// elyterminal's resize handle so every seam is equally easy to catch.
const SPLITTER_GRAB_WIDTH: f32 = kit::splitter::HIT;
// Width the shell keeps when the editor or dock splitter is dragged. It is a
// floor, not a preferred size: users can trade shell width for editor/diff
// space down to this point.
const MIN_TERMINAL_WIDTH: f32 = 160.0;
// Painted geometry of the plain-text editor. The editor layout is intentionally
// simple (one fixed-height row per line), so these constants are also what maps
// a mouse position back to a line/column.
const EDITOR_LINE_HEIGHT: f32 = 18.0;
const EDITOR_PADDING: f32 = 8.0;
const EDITOR_GUTTER: f32 = 44.0;
const EDITOR_CHAR_WIDTH: f32 = 7.2;

// Row heights of the virtualised dock lists. A painted row and the empty
// placeholder a `uniform_list` uses for an out-of-range index must share one
// value, or the list measures item 0 at one height and paints the rest at
// another. Both lists now take their height from the kit, which owns row
// density (docs/THEMING.md §5.4); the editor/diff rows use
// `EDITOR_LINE_HEIGHT`.
const LIST_ROW_HEIGHT: f32 = kit::ROW_HEIGHT;

struct PaneRuntime {
    session: Arc<SessionHandle>,
    view: Entity<TerminalView>,
    /// The root shell's subscription to this view. It is held rather than
    /// detached because "move host to a new window" hands the pane to another
    /// `CobDeckApp`: the old root must drop its subscription before the new
    /// root subscribes, or the moved pane would notify a dead window.
    subscription: Option<gpui::Subscription>,
    title: String,
    kind: SessionKind,
    cwd: Option<PathBuf>,
    program: Option<String>,
    args: Vec<String>,
    ssh_control: Option<SshControl>,
    /// Peer address resolved when this SSH pane connected, used by recents.
    ssh_ip: Option<String>,
    remote_fs: Option<RemoteFs>,
    remote_root: Option<String>,
    /// Whether this pane is on screen; the session stops building frames while
    /// it is false. New panes start hidden so the first visibility sync always
    /// sends the real state instead of assuming one.
    visible: bool,
}

struct SpaceRuntime {
    layout: Layout,
    panes: HashMap<String, PaneRuntime>,
    /// Open editor tabs are per workspace. They are kept in memory while the
    /// user switches between spaces and mirrored to `workspace-state.json`.
    editors: Vec<OpenFile>,
    active_editor: usize,
    /// Alt+Left/Right history. A jump recorded in one workspace must not try
    /// to reopen that file under another workspace's root.
    nav: NavigationHistory,
}

impl SpaceRuntime {
    /// Move the active workspace's runtime out of the shell. Every field that
    /// belongs to a workspace must be taken and installed together; a partial
    /// swap is what let one workspace show another's panes or editors.
    fn take_active(app: &mut CobDeckApp) -> Self {
        let mut space = Self {
            layout: std::mem::take(&mut app.layout),
            panes: std::mem::take(&mut app.panes),
            editors: std::mem::take(&mut app.editors),
            active_editor: std::mem::take(&mut app.active_editor),
            nav: std::mem::take(&mut app.nav),
        };
        // A workspace that leaves the screen must stop building frames;
        // `sync_pane_visibility` shows its panes again when it returns.
        space.hide_panes();
        space
    }

    fn hide_panes(&mut self) {
        for pane in self.panes.values_mut() {
            pane.visible = false;
            pane.session.set_visible(false);
        }
    }

    fn install(self, app: &mut CobDeckApp) {
        app.layout = self.layout;
        app.panes = self.panes;
        app.editors = self.editors;
        app.active_editor = self.active_editor;
        app.nav = self.nav;
    }
}

/// The surface that currently owns the keyboard, in the same priority order
/// as the key handler.
///
/// This is the only list of dialogs, menus and popups. Both the FILES key
/// handling and the global shortcut dispatch are gated on
/// [`CobDeckApp::keyboard_owner`]; adding a surface here automatically keeps
/// keys from reaching the layout underneath it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum KeyboardOwner {
    Layout,
    AppCloseConfirm,
    TerminalCloseConfirm,
    NewTabInput,
    SshDeleteConfirm,
    SshPicker,
    SshForm,
    WorkspaceInput,
    InlineFileEdit,
    FileDialog,
    WorkspaceCloseConfirm,
    HostActionConfirm,
    DiscardConfirm,
    SettingsResetConfirm,
    MoveConflictConfirm,
    ContextMenu,
    Palette,
    Rename,
    AgentExplain,
    Settings,
    CustomAgentForm,
    StartupRemote,
    SettingsDropdown,
    BranchInput,
    ShortcutRecording,
}

impl KeyboardOwner {
    /// Whether a dialog, menu or popup owns the keyboard. `Layout` is the only
    /// value that leaves global shortcuts and FILES keys active.
    pub(super) fn is_modal(self) -> bool {
        self != Self::Layout
    }

    /// Whether this surface paints a full-window scrim and therefore hides the
    /// shell behind it.
    ///
    /// Only scrim-backed dialogs qualify. Context menus, the settings/branch
    /// dropdowns and the inline rename field float over live content and must
    /// keep it visible. The match is exhaustive on purpose: a new surface has
    /// to choose a side instead of defaulting into the wrong one.
    pub(super) fn covers_window(self) -> bool {
        use KeyboardOwner::*;
        match self {
            Layout | ContextMenu | SettingsDropdown | BranchInput | InlineFileEdit => false,
            AppCloseConfirm
            | TerminalCloseConfirm
            | NewTabInput
            | SshDeleteConfirm
            | SshPicker
            | SshForm
            | WorkspaceInput
            | FileDialog
            | WorkspaceCloseConfirm
            | HostActionConfirm
            | DiscardConfirm
            | SettingsResetConfirm
            | MoveConflictConfirm
            | Palette
            | Rename
            | AgentExplain
            | Settings
            | CustomAgentForm
            | StartupRemote
            | ShortcutRecording => true,
        }
    }
}

/// The surfaces that can own the keyboard, in the order `capture_key` checks
/// them.
///
/// Keeping the decision in a plain value makes the priority table testable:
/// `CobDeckApp::keyboard_owner` only packs live state into these flags, and
/// [`Self::owner`] is the one place that decides which surface wins when two
/// are open at once. This must stay in sync with the early returns in
/// `app/keys.rs`.
#[derive(Clone, Copy, Debug, Default)]
pub(super) struct ModalSurfaces {
    pub startup_remote: bool,
    pub app_close: bool,
    pub terminal_close: bool,
    pub palette: bool,
    pub settings_reset: bool,
    pub shortcut_recording: bool,
    pub agent_explain: bool,
    pub discard: bool,
    pub move_conflict: bool,
    pub workspace_close: bool,
    pub host_action: bool,
    pub new_tab_input: bool,
    pub ssh_delete: bool,
    pub ssh_picker: bool,
    pub ssh_form: bool,
    pub workspace_input: bool,
    pub inline_file_edit: bool,
    pub file_dialog: bool,
    pub context_menu: bool,
    pub custom_agent_form: bool,
    pub rename: bool,
    pub settings_dropdown: bool,
    pub settings: bool,
    pub branch_input: bool,
}

impl ModalSurfaces {
    /// The surface that owns Escape and Enter right now.
    ///
    /// The palette is checked very early because it is a top-level overlay and
    /// must keep Escape even when a dialog left stale state behind; the
    /// startup remote restore and the app-close confirmation sit above even
    /// that because they swallow every key until they are answered.
    pub(super) fn owner(self) -> KeyboardOwner {
        use KeyboardOwner::*;
        if self.startup_remote {
            StartupRemote
        } else if self.app_close {
            AppCloseConfirm
        } else if self.terminal_close {
            TerminalCloseConfirm
        } else if self.palette {
            Palette
        } else if self.settings_reset {
            SettingsResetConfirm
        } else if self.shortcut_recording {
            ShortcutRecording
        } else if self.agent_explain {
            AgentExplain
        } else if self.discard {
            DiscardConfirm
        } else if self.move_conflict {
            MoveConflictConfirm
        } else if self.workspace_close {
            WorkspaceCloseConfirm
        } else if self.host_action {
            HostActionConfirm
        } else if self.new_tab_input {
            NewTabInput
        } else if self.ssh_delete {
            SshDeleteConfirm
        } else if self.ssh_picker {
            SshPicker
        } else if self.ssh_form {
            SshForm
        } else if self.workspace_input {
            WorkspaceInput
        } else if self.inline_file_edit {
            InlineFileEdit
        } else if self.file_dialog {
            FileDialog
        } else if self.context_menu {
            ContextMenu
        } else if self.custom_agent_form {
            CustomAgentForm
        } else if self.rename {
            Rename
        } else if self.settings_dropdown {
            SettingsDropdown
        } else if self.settings {
            Settings
        } else if self.branch_input {
            BranchInput
        } else {
            Layout
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, serde::Serialize, serde::Deserialize)]
struct WorkspaceEditorState {
    #[serde(default)]
    open: Vec<StoredEditor>,
    #[serde(default)]
    active: usize,
}

#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
struct StoredEditor {
    path: String,
    #[serde(default)]
    remote: bool,
    #[serde(default)]
    cursor: usize,
}

#[derive(Clone, Debug, Default, PartialEq, serde::Serialize, serde::Deserialize)]
struct WorkspaceStateStore {
    #[serde(default)]
    version: u32,
    #[serde(default)]
    workspaces: HashMap<String, WorkspaceEditorState>,
}

/// A dirty buffer written to `backups/` on exit.
#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
struct BackupEntry {
    path: String,
    text: String,
    original: String,
    #[serde(default)]
    etag: String,
    #[serde(default)]
    mtime: u64,
    #[serde(default)]
    size: u64,
    #[serde(default)]
    cursor: usize,
    #[serde(default)]
    encoding: TextEncoding,
    #[serde(default)]
    eol: LineEnding,
}

#[derive(Clone, Debug, Default, serde::Serialize, serde::Deserialize)]
struct BackupFile {
    #[serde(default)]
    entries: Vec<BackupEntry>,
}

#[derive(Clone)]
struct RemoteGit {
    control: SshControl,
    root: String,
}

/// The dock's file tree. A window is either local or remote, so one tree
/// serves both backends; `FilesService` decides where its entries come from.
#[derive(Default)]
struct TreeState {
    explorer: ExplorerState,
    error: Option<String>,
    loading: bool,
    generation: u64,
    /// Backend root the current tree was loaded from. It drops a tree that
    /// belongs to a previous workspace and is part of the FILES row-model
    /// cache key: two freshly reset trees report the same explorer revision,
    /// so without this a switch could paint the previous workspace's rows.
    root: Option<String>,
    /// Directories whose listing hit the 2,000-entry cap. Their tail is not
    /// in the tree, and the panel says so instead of silently truncating.
    truncated_dirs: std::collections::HashSet<String>,
}

impl TreeState {
    /// The single selected path; multi-selection is handled by the explorer
    /// model, but rename/delete dialogs still require exactly one target.
    fn selected_path(&self) -> Option<&str> {
        self.explorer.single_selection()
    }

    /// Empty the tree for a new backend root.
    ///
    /// `generation` keeps counting up across workspaces: a listing dispatched
    /// for the previous root carries its old generation and must be dropped
    /// when it arrives (a fresh counter restarted at zero let it match), and a
    /// new explorer starts its revision at zero again, so `root` is what tells
    /// the FILES row-model cache that these rows belong to another workspace.
    fn reset(&mut self, root: Option<String>) {
        let generation = self.generation.wrapping_add(1);
        *self = Self {
            root,
            generation,
            ..Self::default()
        };
    }
}

fn explorer_node(entry: Entry) -> ExplorerNode {
    let kind = match entry.kind {
        EntryKind::File => ExplorerKind::File,
        EntryKind::Dir => ExplorerKind::Dir,
        EntryKind::Symlink => ExplorerKind::Symlink,
        EntryKind::Other => ExplorerKind::Other,
    };
    let mut item = ExplorerEntry::new(entry.path, entry.name, kind);
    item.mtime = entry.mtime;
    item.has_children = entry.has_children;
    ExplorerNode::new(item)
}

#[derive(Clone, Debug)]
enum FileSearchHit {
    File {
        path: String,
        name: String,
    },
    Content {
        path: String,
        line: usize,
        preview: String,
        start: usize,
        end: usize,
        context_before: Vec<String>,
        context_after: Vec<String>,
    },
}

impl FileSearchHit {
    fn path(&self) -> &str {
        match self {
            Self::File { path, .. } | Self::Content { path, .. } => path,
        }
    }

    fn line(&self) -> Option<usize> {
        match self {
            Self::File { .. } => None,
            Self::Content { line, .. } => Some(*line),
        }
    }
}

/// Grouped rows of the SEARCH panel.
///
/// Grouping and flattening are O(results) with per-hit string work, so they are
/// rebuilt only when the hits or the collapsed set change; a repaint reuses the
/// previous model.
#[derive(Default)]
struct SearchRowsCache {
    revision: u64,
    valid: bool,
    content_hits: usize,
    groups: Rc<Vec<search::SearchGroup>>,
    rows: Rc<Vec<search::SearchListRow>>,
    /// Per-result display strings, in the same order as `results`.
    hits: Rc<Vec<search::SearchHitText>>,
}

/// Everything that decides whether the SEARCH panel must restart its walk.
///
/// Compared field by field against the live inputs (borrowed), so a frame with
/// unchanged inputs allocates nothing; the owned copy is only written when the
/// search actually restarts.
#[derive(Clone, Debug, PartialEq, Eq)]
struct FileSearchSignature {
    query: String,
    include: String,
    exclude: String,
    options: FileSearchOptionsKey,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct FileSearchOptionsKey {
    case_sensitive: bool,
    whole_word: bool,
    regex: bool,
    preserve_case: bool,
    smart_case: bool,
    multiline: bool,
    context_lines: usize,
    max_results: usize,
}

struct FileSearchState {
    input: Entity<TextField>,
    replace: Entity<TextField>,
    include: Entity<TextField>,
    exclude: Entity<TextField>,
    replace_open: bool,
    options_open: bool,
    case_sensitive: bool,
    whole_word: bool,
    regex: bool,
    preserve_case: bool,
    smart_case: bool,
    multiline: bool,
    context_lines: usize,
    max_results: usize,
    /// Last started query.
    query: String,
    /// Inputs plus option toggles the running search was started for. `None`
    /// forces the next sync to restart.
    signature: Option<FileSearchSignature>,
    /// Cancel flag of the walk that signature started. A new query flips it so
    /// the old traversal stops between entries instead of running to its
    /// timeout.
    cancel: Option<cob_fs::Cancellation>,
    /// Root/transport the current results belong to, so switching workspace or
    /// SSH pane cannot show stale hits from another tree.
    context: String,
    results: Vec<FileSearchHit>,
    /// Bumped whenever `results` or `collapsed_files` change, so the render
    /// path can reuse the grouped row model instead of rebuilding it.
    view_revision: u64,
    index: usize,
    busy: bool,
    error: Option<String>,
    notice: Option<String>,
    truncated: bool,
    timed_out: bool,
    generation: u64,
    /// Files whose match list is folded in the grouped SEARCH view.
    collapsed_files: HashSet<String>,
    /// A Replace All batch that can be rolled back from the notice row.
    replace_undo: Option<ReplaceUndoBatch>,
}

#[derive(Clone, Debug)]
struct ReplaceUndoBatch {
    remote: bool,
    /// Previous on-disk content for every file the batch touched.
    entries: Vec<ReplaceUndoEntry>,
}

#[derive(Clone, Debug)]
struct ReplaceUndoEntry {
    path: String,
    text: String,
    encoding: TextEncoding,
    eol: LineEnding,
}

/// A discard waiting for the confirmation dialog: discarding work-tree changes
/// is irreversible, so the ↺ buttons only open the dialog.
#[derive(Clone)]
struct PendingDiscard {
    /// Files the confirmation will discard. A file row passes one path; a
    /// folder row passes every changed file under it.
    paths: Vec<String>,
    /// What the dialog names: the file path, or the folder prefix.
    label: String,
    /// `true` when the entries came from the staged list: unstage them as well.
    staged: bool,
}

/// A tab or pane close waiting for the user to acknowledge that terminal
/// processes will be terminated.
#[derive(Clone, Debug, PartialEq, Eq)]
struct PendingTerminalClose {
    target: TerminalCloseTarget,
    title: String,
    running_panes: usize,
    running_processes: usize,
    agent_names: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum TerminalCloseTarget {
    Tab(String),
    Tabs {
        tab_ids: Vec<String>,
        /// The right-clicked tab is brought back into focus after a scope
        /// close; `None` for Close all.
        activate_after: Option<String>,
    },
    Pane(String),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum TabCloseScope {
    This,
    Others,
    Right,
    Left,
    All,
}

/// The state of the editor's find/replace bar.
#[derive(Clone, Copy, PartialEq, Eq)]
enum FindOption {
    Case,
    Word,
    Regex,
    PreserveCase,
}

struct FindState {
    open: bool,
    /// The replace row is visible under the find row.
    replace_open: bool,
    query: Entity<TextField>,
    replacement: Entity<TextField>,
    case_sensitive: bool,
    whole_word: bool,
    regex: bool,
    preserve_case: bool,
    /// Byte ranges of the current matches in the active buffer.
    matches: Vec<Range<usize>>,
    /// Why the pattern could not be compiled, shown in place of a match count.
    error: Option<String>,
    /// Which match is highlighted and targeted by replace.
    index: Option<usize>,
    /// How many occurrences the last Replace All changed, shown until the
    /// query or document changes again.
    replaced: Option<usize>,
    /// What `matches` was computed for; a mismatch means it must be rescanned.
    signature: Option<FindSignature>,
    /// Diff-side matches, in visible row order, when the active tab is a
    /// side-by-side diff. `matches` stays empty for a diff so the editor's
    /// per-line highlighter never reads a range from another target.
    diff_matches: Vec<DiffFindMatch>,
    /// Per-line ranges for painting a diff side, keyed by `(side, line)`.
    diff_lines: HashMap<(DiffSide, usize), Vec<Range<usize>>>,
    diff_signature: Option<DiffFindSignature>,
}

#[derive(Clone, PartialEq)]
struct FindSignature {
    path: String,
    version: u64,
    len: usize,
    query: String,
    case_sensitive: bool,
    whole_word: bool,
    regex: bool,
    preserve_case: bool,
}

/// The byte range an IME composition currently owns, tagged with the buffer
/// state it was written into.
///
/// One composition arrives as several updates, each replacing the previous
/// range, and Windows ends it with a message gpui-fast does not forward to
/// `InputHandler::unmark_text`. The mark can therefore outlive the text it
/// describes: a tab switch, a reload from disk or an edit between two updates
/// would leave the range pointing into unrelated characters. Every read checks
/// `tab` and `version` and drops a mark that no longer matches, instead of
/// writing the composition over whatever now sits at those offsets.
#[derive(Debug)]
struct EditorImeMark {
    /// `OpenFile::id` of the tab the range belongs to.
    tab: u64,
    /// `OpenFile::version` after the update that produced the range.
    version: u64,
    range: Range<usize>,
}

impl EditorImeMark {
    fn new(file: &OpenFile, range: Range<usize>) -> Self {
        Self {
            tab: file.id,
            version: file.version,
            range,
        }
    }

    /// The marked range, if `file` is still the buffer state it was recorded
    /// against.
    fn range_in(&self, file: &OpenFile) -> Option<Range<usize>> {
        (self.tab == file.id && self.version == file.version).then(|| self.range.clone())
    }
}

#[derive(Clone, Debug)]
struct FileClipboard {
    paths: Vec<String>,
    cut: bool,
    remote: bool,
}

struct FileDialog {
    /// One entry for a row-menu/shortcut delete, several when the FILES
    /// selection has more than one row.
    paths: Vec<String>,
    remote: bool,
    busy: bool,
    /// Local delete: the host can reach the system trash. The modal promises a
    /// restore only in that case, because a sandboxed host permanently deletes.
    recyclable: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum InlineFileAction {
    NewFile,
    NewDir,
    Rename { path: String },
}

/// Inline create/rename box rendered inside the FILES tree, replacing the
/// modal path input. Delete keeps the confirmation dialog.
struct InlineFileEdit {
    /// Distinguishes a reopened editor from an older async operation.
    generation: u64,
    action: InlineFileAction,
    input: Entity<TextField>,
    remote: bool,
    parent: String,
    /// Row after which a new-file box is inserted. `None` puts it at the top.
    anchor: Option<String>,
    error: Option<String>,
    busy: bool,
    /// Set after a focus-loss auto-commit so an invalid name is not retried
    /// on every frame; cleared when the field is focused again.
    auto_commit_attempted: bool,
}

struct CustomAgentForm {
    id: Entity<TextField>,
    name: Entity<TextField>,
    bin: Entity<TextField>,
    args: Entity<TextField>,
    error: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum DockTab {
    Files,
    Search,
    Git,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SettingsTab {
    Appearance,
    Terminal,
    Editor,
    Remote,
    Agents,
    Shortcuts,
    About,
}

/// The settings-page select whose menu is open. Only one can be open at a
/// time, so a second toggle cannot leave two floating menus on screen.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SettingsDropdown {
    Language,
    Theme,
    CodeFont,
    UiFont,
    AutoSave,
    SshIdleTimeout,
    TerminalSelection,
    TerminalRightClick,
    TerminalMiddleClick,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SettingsToggle {
    WindowMaterial,
    WindowBlur,
    ClearAcrylic,
    FrostedPanes,
    FrostedEditor,
    MultiHostWindow,
    EditorDrawer,
    NavigationArrows,
}

/// Restore-default actions that ask for confirmation first.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SettingsReset {
    Shortcuts,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum GitRemote {
    Fetch,
    Pull,
    Push,
}

#[derive(Clone, Debug)]
struct ConflictState {
    current_etag: String,
    mtime: u64,
    size: u64,
}

#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
struct StoredPane {
    title: String,
    local: bool,
    cwd: Option<PathBuf>,
    program: Option<String>,
    #[serde(default)]
    args: Vec<String>,
    #[serde(default)]
    ssh: Option<StoredSsh>,
}

#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
struct StoredSsh {
    host: String,
    port: u16,
    user: String,
    key_path: PathBuf,
    accept_unknown_host_key: bool,
}

#[derive(Clone, Debug, Default, PartialEq, serde::Serialize, serde::Deserialize)]
struct StoredSpace {
    layout: Layout,
    panes: HashMap<String, StoredPane>,
}

#[derive(Clone, Debug, Default, serde::Serialize, serde::Deserialize)]
struct LayoutStore {
    #[serde(default)]
    version: u32,
    #[serde(default)]
    spaces: HashMap<String, StoredSpace>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PaletteCommand {
    NewLocalWindow,
    NewWorkspace,
    NewShell,
    SplitRight,
    SplitDown,
    ToggleFiles,
    Git,
    ConnectSsh,
    RefreshAgents,
    ExplainAgent,
    Settings,
}

#[derive(Clone, Debug)]
enum PaletteItem {
    Command {
        command: PaletteCommand,
        label: String,
        detail: String,
    },
    File {
        path: String,
        line: Option<usize>,
    },
    Content {
        path: String,
        line: usize,
        column: usize,
        preview: String,
    },
}

impl PaletteItem {
    fn label(&self) -> String {
        match self {
            Self::Command { label, .. } => label.clone(),
            Self::File { path, .. } => path.clone(),
            Self::Content {
                path, line, column, ..
            } => format!("{path}:{line}:{column}"),
        }
    }

    fn detail(&self) -> String {
        match self {
            Self::Command { detail, .. } => detail.clone(),
            Self::File { .. } => "file".to_string(),
            Self::Content { preview, .. } => preview.clone(),
        }
    }
}

struct SshForm {
    host: Entity<TextField>,
    port: Entity<TextField>,
    user: Entity<TextField>,
    password: Entity<TextField>,
    key_path: Entity<TextField>,
    one_key_label: Entity<TextField>,
    use_key: bool,
    use_one_key: bool,
    selected_one_key: Option<String>,
    one_key_picker_open: bool,
    save_as_one_key: bool,
    trust_new: bool,
    error: Option<String>,
    busy: bool,
    /// Bumped when the form is cancelled. A connection that finishes after
    /// that no longer opens a window.
    generation: u64,
}

/// One SSH host bound to one window. A remote window never contains local
/// panes and a local window never contains SSH panes: connecting pops a new
/// window, like VS Code's remote windows. The auth material stays in memory
/// (`SshConfig` redacts it in `Debug`) so every tab can open its own SSH
/// connection and keep per-pane agent probing exact.
pub(super) struct RemoteWindow {
    pub(super) host: String,
    pub(super) port: u16,
    pub(super) user: String,
    /// Directory the login shell reported (`pwd`). Used as the first
    /// workspace root and as the `~` base in the remote folder picker.
    pub(super) home: String,
    /// Login shell basename (`bash`, `fish`, `zsh`, …), shown in pane headers
    /// instead of repeating the host name.
    pub(super) shell: String,
    /// The first connection's control channel. Kept for folder lookups and
    /// validation while a newly switched workspace is still opening its first
    /// tab.
    pub(super) control: SshControl,
    pub(super) config: SshConfig,
}

impl RemoteWindow {
    pub(super) fn identity(&self) -> HostIdentity {
        HostIdentity::new(&self.user, &self.host, self.port)
    }
}

/// Stable identity of one SSH host inside a (possibly multi-host) window.
///
/// The registry key always includes the port: `me@10.0.0.1:22` and
/// `me@10.0.0.1:2222` are different machines. Two hosts with the same address
/// and different users are different hosts too, because credentials and the
/// login shell differ.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(super) struct HostIdentity {
    pub(super) user: String,
    pub(super) host: String,
    pub(super) port: u16,
}

impl HostIdentity {
    pub(super) fn new(user: impl Into<String>, host: impl Into<String>, port: u16) -> Self {
        Self {
            user: user.into(),
            host: host.into(),
            port,
        }
    }

    pub(super) fn id(&self) -> String {
        format!("{}@{}:{}", self.user, self.host, self.port)
    }

    /// `user@host:port`, used in tooltips and confirmations.
    pub(super) fn label(&self) -> String {
        format!("{}@{}", self.user, self.host)
    }

    /// The address the host row paints: `10.0.0.24`, or `10.0.0.24:2222`
    /// when the port is not the default.
    pub(super) fn address(&self) -> String {
        if self.port == 22 {
            self.host.clone()
        } else {
            format!("{}:{}", self.host, self.port)
        }
    }

    pub(super) fn ref_json(&self) -> HostRef {
        HostRef {
            user: self.user.clone(),
            host: self.host.clone(),
            port: self.port,
        }
    }
}

/// One host in `last-session.json`. Serialized without the registry key so a
/// reader can rebuild the identity from its parts.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub(crate) struct HostRef {
    pub user: String,
    pub host: String,
    pub port: u16,
}

impl HostRef {
    pub(super) fn identity(&self) -> HostIdentity {
        HostIdentity::new(&self.user, &self.host, self.port)
    }
}

/// Connection lifecycle of one host in a remote window.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum HostConnection {
    Connected,
    Disconnected,
    Connecting,
    Failed,
}

impl HostConnection {
    pub(super) fn is_connected(self) -> bool {
        matches!(self, Self::Connected)
    }
}

/// Everything a window remembers for one host that is not the active host.
///
/// The active host's copies live in the flat `CobDeckApp` fields, exactly as
/// they did in a single-host window. Switching hosts takes this whole struct
/// out and installs the next host's, so every existing code path keeps reading
/// `self.workspaces`, `self.spaces`, `self.state_path`, … unchanged.
struct HostState {
    /// Connection material. `None` while the host is disconnected: the control
    /// channel is dropped, but the workspaces and layouts stay in memory.
    remote: Option<RemoteWindow>,
    state_path: PathBuf,
    workspaces: WorkspaceSet,
    workspaces_baseline: WorkspaceSet,
    stored_layouts: LayoutStore,
    layouts_flushed: LayoutStore,
    spaces: HashMap<String, SpaceRuntime>,
    workspace_states: WorkspaceStateStore,
    workspace_states_saved: WorkspaceStateStore,
    workspace_state_path: PathBuf,
    command_history: Arc<CommandHistoryStore>,
    remote_history_imported: bool,
    remote_agents: Vec<AgentView>,
    remote_agents_root: Option<String>,
    remote_agents_signature: u64,
}

/// A host in the window's registry while another host is active.
pub(crate) struct HostSlot {
    identity: HostIdentity,
    connection: HostConnection,
    /// Last connection failure, shown in the row's tooltip until a retry.
    error: Option<String>,
    /// Whether this window ever had live panes for the host. A never-connected
    /// row shows only `offline · N workspaces`; a host that disconnected after
    /// being used keeps its greyed-out workspace rows.
    ever_connected: bool,
    state: HostState,
}

/// What the sidebar asked to happen once a host finishes connecting.
#[derive(Clone, Debug, PartialEq, Eq)]
enum HostRequest {
    /// Only reconnect/activate; the connection opens the host's workspace.
    Activate,
    /// Open the remote folder picker on the connected host. A group id means
    /// the new workspace joins that group once it exists.
    NewWorkspace { group: Option<String> },
    /// Activate this workspace after the connection lands.
    OpenWorkspace(String),
}

/// A per-workspace action whose target host is not necessarily the active one.
#[derive(Clone, Debug, PartialEq, Eq)]
struct PendingWorkspaceClose {
    /// `None` for a local window; the active host's id otherwise.
    host: Option<String>,
    id: String,
}

/// A host menu action that must be confirmed first.
#[derive(Clone, Debug, PartialEq, Eq)]
enum PendingHostAction {
    Disconnect(String),
    CloseAll(String),
    PopOut(String),
}

/// One host row of the workspace tree, with its workspaces aggregated.
struct HostSummary {
    identity: HostIdentity,
    connection: HostConnection,
    active: bool,
    collapsed: bool,
    ever_connected: bool,
    attention: usize,
    /// Aggregate colour: Danger > Warn > Muted, exactly like a workspace row.
    tone: theme::Tone,
    /// Flat member list in paint order, for the totals and the collapsed rail.
    workspaces: Vec<WorkspaceSummary>,
    /// The grouped tree the sidebar paints.
    nodes: Vec<WorkspaceNode>,
}

/// One top-level row of the workspace list: a workspace or a group.
#[derive(Clone, Debug)]
enum WorkspaceNode {
    Workspace(WorkspaceSummary),
    Group(WorkspaceGroupSummary),
}

/// A group row with its members aggregated. A group has no agent of its own,
/// so its dot is the worst member tone (Danger > Success > Warn > Muted).
#[derive(Clone, Debug)]
struct WorkspaceGroupSummary {
    id: String,
    name: String,
    collapsed: bool,
    attention: usize,
    tone: theme::Tone,
    members: Vec<WorkspaceSummary>,
}

/// State of the remote folder picker shown by the add-workspace dialog.
#[derive(Default)]
struct RemotePickerState {
    /// Last text field value that was listed, to avoid a request per frame.
    query: String,
    generation: u64,
    loading: bool,
    validating: bool,
    dirs: Vec<RemoteDirEntry>,
    error: Option<String>,
}

/// The mode of the last active window, written to `last-session.json` and
/// replayed on the next launch. Remote restore reconnects with the saved
/// session credentials and opens the host's last active workspace.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub(crate) enum LastSession {
    Local,
    Remote {
        user: String,
        host: String,
        port: u16,
        /// Every host this window had, including the active one. Written by
        /// multi-host windows only; a v1 file omits it and restores the single
        /// host in `user`/`host`/`port`.
        #[serde(default)]
        hosts: Vec<HostRef>,
    },
}

/// A remote window that is being restored at startup. While this is present
/// the window shows a full-screen "restoring" overlay instead of local tabs.
#[derive(Clone)]
struct StartupRemote {
    user: String,
    host: String,
    port: u16,
    /// The other hosts the saved window had. They are registered as
    /// disconnected rows and connect only when the user picks them.
    hosts: Vec<HostIdentity>,
}

#[derive(Clone, Debug)]
enum RenameTarget {
    Tab(String),
    Pane(String),
    /// `host` is `None` in a local window and `Some` for a host workspace.
    WorkspaceTag {
        host: Option<String>,
        id: String,
    },
    /// Rename a group row. `host` has the same `None`-means-local meaning.
    GroupName {
        host: Option<String>,
        id: String,
    },
}

struct RenameState {
    target: RenameTarget,
    input: Entity<TextField>,
}

#[derive(Clone, Debug)]
enum ContextMenuTarget {
    Tab(String),
    /// Right click on a workspace row. `host` is `None` in a local window and
    /// `Some` when the row belongs to a host in a multi-host window.
    Workspace {
        host: Option<String>,
        id: String,
    },
    /// Right click on a session row. `workspace_id` identifies the row's
    /// workspace, which is not necessarily the active one while the SESSIONS
    /// section shows every workspace.
    Session {
        workspace_id: String,
        tab_id: String,
        pane_id: String,
    },
    /// Right click on the blank part of the SESSIONS list: switch between
    /// showing the active workspace's sessions and the whole host's.
    SessionArea,
    /// Right click on a group row. `host` is `None` in a local window.
    Group {
        host: Option<String>,
        id: String,
    },
    /// Right click on the empty part of the workspace list (or its header
    /// `+`): new window, workspace and SSH entries.
    WorkspaceArea,
    /// Right click on a host row.
    Host(String),
    /// The `?` button in the session header explains the status dot colours.
    AgentStatusLegend,
    /// Right click on an editor tab. The path identifies the tab because its
    /// index shifts when other tabs close.
    EditorTab(String),
    /// The open-editors list at the right end of the editor tab row.
    EditorTabList,
    Pane {
        tab_id: String,
        pane_id: String,
    },
    /// Right click on the workspace path above the FILES tree.
    FilesHeader,
    Files {
        remote: bool,
        /// The row that was right-clicked, if any. Used as the paste target.
        target: Option<String>,
    },
    GitCommit,
    /// The `⋯` dropdown in the GIT panel header: fetch, pull, push, stash.
    GitActions,
    GitResource {
        section: ScmSectionKind,
        path: String,
    },
}

struct ContextMenuState {
    x: f32,
    y: f32,
    target: ContextMenuTarget,
    /// Keyboard-highlighted row. `None` until an arrow key is pressed, so the
    /// mouse-only path paints exactly as before.
    selected: Option<usize>,
}

/// One row of the context menu, captured while the menu is built so the
/// keyboard handler can run the same action a mouse click would.
struct ContextMenuAction {
    enabled: bool,
    run: Rc<dyn Fn(&mut CobDeckApp, &mut Window, &mut Context<CobDeckApp>)>,
}

/// A move that would overwrite existing entries. Copy conflicts auto-rename;
/// moves ask first, matching VS Code's drag-and-drop behavior.
#[derive(Clone, Debug)]
struct PendingMoveConflict {
    clipboard: FileClipboard,
    target_dir: String,
    clear_cut: bool,
    /// The conflict came from an SFTP listing; overwrite deletes the remote
    /// target permanently instead of moving it to a recycle bin.
    remote: bool,
}

/// One navigable row of the workspace tree. The order must match what the
/// sidebar paints, because `kit::RowNav` indexes this list.
#[derive(Clone, Debug, PartialEq, Eq)]
enum SidebarRow {
    Host(String),
    /// A group row, collapsed or expanded. Its members are separate rows
    /// directly after it while it is expanded.
    Group {
        /// `None` in a local window.
        host: Option<String>,
        id: String,
    },
    Workspace {
        /// `None` in a local window.
        host: Option<String>,
        id: String,
    },
}

struct SidebarSession {
    workspace_id: String,
    tab_id: String,
    pane_id: String,
    title: String,
    /// 1-based position of the session's tab in the workspace. Split panes of
    /// one tab share it; the sidebar uses it to distinguish their rows.
    tab_index: usize,
    status: SessionStatus,
    /// The agent finished while this pane was not on screen. Green is reserved
    /// for this unread result; ordinary idle sessions use a neutral dot.
    finished_unread: bool,
    active: bool,
    /// Agent name and brand colour, shown as a badge when `title` is the
    /// session topic rather than the agent name itself. The colour comes from
    /// the `cob-agent` catalogue, not the theme, so it is deliberately carried
    /// as RGB instead of a `Tone`.
    agent_tag: Option<(String, u32)>,
}

/// What the workspace list needs from one workspace, aggregated over its
/// sessions. Both sidebar forms paint one dot by priority (Danger > Success >
/// Warn > Muted); the expanded row also shows the attention count, or the
/// session total when nothing needs attention. The session section never
/// affects another workspace's row.
#[derive(Clone, Debug)]
struct WorkspaceSummary {
    id: String,
    /// Waiting + blocked + error sessions. Only these raise a capsule.
    attention: usize,
    total: usize,
    /// Aggregate colour: Danger (needs input/blocked) > Success (finished,
    /// results ready) > Warn (working or thinking) > Muted. Selection is a
    /// row background, never this colour.
    tone: theme::Tone,
}

/// Per-status counters used to aggregate a workspace row. Kept separate from
/// `SessionStatus` so the precedence rule has one testable home.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct StatusTally {
    total: usize,
    waiting: usize,
    blocked: usize,
    working: usize,
    finished: usize,
}

impl StatusTally {
    fn add(&mut self, status: SessionStatus) {
        self.total += 1;
        match status {
            SessionStatus::Waiting => self.waiting += 1,
            // An error needs the same attention as a blocked agent and is the
            // most severe thing a workspace row can show.
            SessionStatus::Blocked | SessionStatus::Error => self.blocked += 1,
            SessionStatus::Working | SessionStatus::Thinking => self.working += 1,
            SessionStatus::Starting
            | SessionStatus::Unknown
            | SessionStatus::Idle
            | SessionStatus::Exited => {}
        }
    }

    /// Count an agent pane whose last turn ended and whose result the UI has
    /// not acknowledged yet. Orthogonal to `add`: the pane is also counted in
    /// its current (Idle) status bucket, which contributes no other number.
    fn add_finished(&mut self) {
        self.finished += 1;
    }

    fn attention(self) -> usize {
        self.waiting + self.blocked
    }

    fn tone(self) -> theme::Tone {
        // A finished-unread result outranks a working pane: the result is
        // waiting to be read, while working needs nothing from the user yet.
        if self.blocked > 0 || self.waiting > 0 {
            theme::Tone::Danger
        } else if self.finished > 0 {
            theme::Tone::Success
        } else if self.working > 0 {
            theme::Tone::Warn
        } else {
            theme::Tone::Muted
        }
    }
}

/// A decoration painted before the file name: a one-letter badge with its
/// semantic tone and an optional hover tooltip (full Git status, path, rename
/// source). The tone is resolved to a colour at paint time, so a badge in a
/// cached row model survives a theme switch.
#[derive(Clone)]
struct FileBadge {
    label: String,
    tone: theme::Tone,
    /// A directory badge that aggregates its descendants; painted dimmed so it
    /// reads as inherited rather than tracked for the directory itself.
    inherited: bool,
    tooltip: Option<String>,
}

/// Inputs of [`CobDeckApp::build_file_rows`] that are not part of
/// `ExplorerState`. Two edits with the same placement produce the same rows,
/// so the text field entity itself is deliberately not part of the key.
#[derive(Clone, Debug, PartialEq, Eq)]
struct InlineRowsKey {
    remote: bool,
    parent: String,
    anchor: Option<String>,
    /// 0 = new file, 1 = new directory, 2 = rename.
    action: u8,
    rename_path: String,
}

/// Everything the flattened FILES row model is built from. Any new input read
/// by `build_file_rows` must be added here, or the dock keeps painting a stale
/// model.
#[derive(Clone, Debug, PartialEq, Eq)]
struct FileRowsKey {
    remote: bool,
    root: String,
    explorer_revision: u64,
    git_status_revision: u64,
    language: Language,
    inline: Option<InlineRowsKey>,
}

#[derive(Clone)]
enum FileListRow {
    InlineNew {
        parent: String,
        directory: bool,
        ignored: bool,
    },
    Tree {
        /// Shared, so the four closures that need the path (click, context
        /// menu, nested disclosure, drop target) bump a refcount instead of
        /// copying the path — and copying it again is what a repaint used to
        /// do for every visible row.
        path: SharedString,
        name: String,
        depth: usize,
        kind: ExplorerKind,
        expanded: bool,
        has_error: bool,
        has_nested: bool,
        badge: Option<FileBadge>,
        ignored: bool,
        editing: bool,
        ordered: Rc<Vec<String>>,
    },
}

/// The selection snapshot every FILES row painted in one frame shares.
///
/// Selection used to be baked into the row model, so a click or an arrow key
/// rebuilt the whole flatten. Rows now resolve `selected` and build their drag
/// payload from this snapshot, which is rebuilt only when the selection, the
/// root or the backend actually changes.
#[derive(Clone)]
struct FilesSelection {
    remote: bool,
    revision: u64,
    root: Rc<String>,
    paths: Rc<Vec<String>>,
    label: Option<String>,
}

enum GitTreeRow<'a> {
    Dir {
        depth: usize,
        name: String,
        key: String,
        path_prefix: String,
        count: usize,
        collapsed: bool,
    },
    File {
        depth: usize,
        name: String,
        file: &'a GitFile,
    },
}

/// One row of the virtualized SCM list. Keeping the rows owned (paths instead
/// of `&GitFile`) lets the list render only the visible slice; the old code
/// built an element for every changed path on every frame, which made resizing
/// the editor janky in a repository with thousands of changes.
enum GitPanelRow {
    Section {
        kind: ScmSectionKind,
        count: usize,
        empty: bool,
        open: bool,
    },
    Empty,
    Folder {
        section: ScmSectionKind,
        depth: usize,
        name: String,
        key: String,
        path_prefix: String,
        count: usize,
        collapsed: bool,
        ordered: Rc<Vec<String>>,
    },
    File {
        section: ScmSectionKind,
        depth: usize,
        name: String,
        /// The file itself, so painting a row never rescans the whole status
        /// list (that was O(rows × files) every frame).
        file: Rc<GitFile>,
        /// Status marker resolved with the row model, including its tooltip.
        badge: FileBadge,
        /// Path and element ids of the row and its inline actions, formatted
        /// with the row model instead of on every repaint.
        ids: GitRowIds,
        /// Every path of the row's section, shared with all its rows; only
        /// shift-click range selection needs it.
        ordered: Rc<Vec<String>>,
        /// Drag payload, built with the row model so a selection of N paths
        /// is collected once per section instead of once per painted row.
        drag: Rc<FileDrag>,
    },
}

/// Path and element ids of one GIT row, built with the row model.
///
/// The row and each of its inline actions are separate interactive elements, so
/// each needs its own id. Formatting them from the path on every repaint both
/// allocated and re-hashed a long path six times per visible row per frame; the
/// model now holds them and a repaint only bumps refcounts.
struct GitRowIds {
    /// Shared with every listener of the row instead of one `String` clone per
    /// closure.
    path: SharedString,
    row: SharedString,
    /// The file's status marker; separate from the row id so its tooltip can
    /// target the marker without duplicating the row's element id.
    badge: SharedString,
    /// `stage` for an unstaged row, `unstage` for a staged one.
    primary: SharedString,
    discard: SharedString,
    /// Resolve buttons, painted only on a merge-conflict row.
    ours: Option<SharedString>,
    theirs: Option<SharedString>,
}

impl GitRowIds {
    fn new(kind: ScmSectionKind, path: &str) -> Self {
        let section = kind.id();
        let merge = kind == ScmSectionKind::Merge;
        let (primary, discard) = if kind == ScmSectionKind::Staged {
            (
                format!("git-unstage-{path}"),
                format!("git-discard-staged-{path}"),
            )
        } else {
            (
                format!("git-stage-{section}-{path}"),
                format!("git-discard-{section}-{path}"),
            )
        };
        Self {
            path: SharedString::new(path),
            row: SharedString::new(format!("git-{section}-{path}")),
            badge: SharedString::new(format!("git-status-{section}-{path}")),
            primary: SharedString::new(primary),
            discard: SharedString::new(discard),
            ours: merge.then(|| SharedString::new(format!("git-ours-{path}"))),
            theirs: merge.then(|| SharedString::new(format!("git-theirs-{path}"))),
        }
    }
}

fn git_tree_rows<'a>(
    files: &[&'a GitFile],
    section: &str,
    collapsed: &HashSet<String>,
) -> Vec<GitTreeRow<'a>> {
    let mut rows = Vec::new();
    collect_git_tree_rows(files, "", 0, section, collapsed, &mut rows);
    rows
}

fn collect_git_tree_rows<'a>(
    files: &[&'a GitFile],
    prefix: &str,
    depth: usize,
    section: &str,
    collapsed: &HashSet<String>,
    rows: &mut Vec<GitTreeRow<'a>>,
) {
    let mut dirs: BTreeMap<&str, Vec<&'a GitFile>> = BTreeMap::new();
    let mut direct: Vec<&'a GitFile> = Vec::new();
    for file in files {
        // A collapsed untracked directory arrives as `node_modules/`. Treat
        // the trailing slash as noise so the row still has a visible name.
        let display_path = file.path.trim_end_matches('/');
        let rest = display_path.strip_prefix(prefix).unwrap_or(display_path);
        if let Some((head, tail)) = rest.split_once('/') {
            if !head.is_empty() && !tail.is_empty() {
                dirs.entry(head).or_default().push(*file);
                continue;
            }
        }
        direct.push(*file);
    }
    for (name, group) in dirs {
        let key = format!("{section}:{prefix}{name}");
        let is_collapsed = collapsed.contains(&key);
        rows.push(GitTreeRow::Dir {
            depth,
            name: name.to_string(),
            key,
            path_prefix: format!("{prefix}{name}/"),
            count: group.len(),
            collapsed: is_collapsed,
        });
        if !is_collapsed {
            let child_prefix = format!("{prefix}{name}/");
            collect_git_tree_rows(&group, &child_prefix, depth + 1, section, collapsed, rows);
        }
    }
    direct.sort_by(|a, b| a.path.cmp(&b.path));
    for file in direct {
        let display_path = file.path.trim_end_matches('/');
        let name = display_path
            .rsplit('/')
            .next()
            .unwrap_or(display_path)
            .to_string();
        rows.push(GitTreeRow::File { depth, name, file });
    }
}

/// Paths in one section below a tree directory. This uses the section's
/// already-shared path list, so a folder action does not need another copy of
/// every descendant path in the row model.
fn git_paths_under_directory(paths: &[String], prefix: &str) -> Vec<String> {
    paths
        .iter()
        .filter(|path| path.starts_with(prefix))
        .cloned()
        .collect()
}

#[derive(Clone, Debug)]
struct SplitDrag {
    tab_id: String,
    split_id: String,
}

/// Payload of a pane-header drag.
///
/// Swapping is limited to panes of one tab, so the payload names the tab it
/// came from as well as the pane; the label is only there for the ghost. The
/// type also keeps this drag apart from a `FileDrag` from FILES/GIT, so neither
/// drop handler can see the other's payload.
#[derive(Clone, Debug)]
struct PaneDrag {
    tab_id: String,
    pane_id: String,
    label: SharedString,
}

/// Payload for reordering the terminal tab strip. The stable id survives
/// concurrent closes while the drag is in flight; the label only paints the
/// translucent tab under the pointer.
#[derive(Clone, Debug)]
struct TabDrag {
    tab_id: String,
    label: SharedString,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct TabDropTarget {
    tab_id: String,
    after_target: bool,
}

struct TabDragGhost {
    label: SharedString,
    theme: Arc<theme::ThemeSnapshot>,
}

impl Render for TabDragGhost {
    fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .px_3()
            .h(px(TOP_BAR_HEIGHT))
            .flex()
            .items_center()
            .rounded(px(self.theme.metrics().radius_sm))
            .border_1()
            .border_color(rgba(self.theme.accent_border))
            .bg(rgba(self.theme.panel_alt))
            .opacity(0.82)
            .text_sm()
            .text_color(rgba(self.theme.text))
            .child(self.label.clone())
    }
}

/// A host, workspace or session row dragged inside the sidebar. One payload
/// type lets every row clear the same insertion preview, while the variants
/// keep drops strictly within their own list.
#[derive(Clone, Debug)]
enum SidebarDragItem {
    Host {
        id: String,
        label: SharedString,
    },
    /// A group row being reordered among the other groups.
    Group {
        host: Option<String>,
        id: String,
        label: SharedString,
    },
    Workspace {
        host: Option<String>,
        id: String,
        label: SharedString,
    },
    Session {
        workspace_id: String,
        pane_id: String,
        label: SharedString,
    },
}

impl SidebarDragItem {
    fn label(&self) -> &SharedString {
        match self {
            Self::Host { label, .. }
            | Self::Group { label, .. }
            | Self::Workspace { label, .. }
            | Self::Session { label, .. } => label,
        }
    }
}

/// When a release arrives before the insertion preview can update, dropping on
/// a later item inserts after it and dropping on an earlier item inserts
/// before it. Sessions use this vertically; terminal tabs use it horizontally.
fn drag_prefers_after(source: Option<usize>, target: Option<usize>) -> bool {
    source
        .zip(target)
        .is_some_and(|(source, target)| source < target)
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum SidebarDropTarget {
    Host {
        id: String,
        after_target: bool,
    },
    Workspace {
        host: Option<String>,
        id: String,
        after_target: bool,
    },
    /// A group row as a drop target for a workspace: the workspace joins the
    /// group.
    Group {
        host: Option<String>,
        id: String,
    },
    /// A group row as a drop target for another group: insert the dragged
    /// group before or after this row.
    GroupOrder {
        host: Option<String>,
        id: String,
        after_target: bool,
    },
    Session {
        workspace_id: String,
        pane_id: String,
        after_target: bool,
    },
}

/// A compact stand-in that follows the pointer while a sidebar row is moved.
struct SidebarDragGhost {
    label: SharedString,
    theme: Arc<theme::ThemeSnapshot>,
}

impl Render for SidebarDragGhost {
    fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .w(px(210.0))
            .h(px(26.0))
            .px_2()
            .flex()
            .items_center()
            .rounded(px(self.theme.metrics().radius_sm))
            .border_1()
            .border_color(rgba(self.theme.accent_border))
            .bg(rgba(self.theme.panel_alt))
            .opacity(0.76)
            .text_xs()
            .text_color(rgba(self.theme.text))
            .child(
                div()
                    .min_w(px(0.0))
                    .overflow_hidden()
                    .truncate()
                    .child(self.label.clone()),
            )
    }
}

/// Translucent stand-in that follows the cursor while a pane is dragged. The
/// original pane stays where it is: only the release swaps the two panes.
struct PaneDragGhost {
    label: SharedString,
    hint: SharedString,
    theme: Arc<theme::ThemeSnapshot>,
}

impl Render for PaneDragGhost {
    fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .w(px(260.0))
            .h(px(150.0))
            .flex()
            .flex_col()
            .overflow_hidden()
            .rounded(px(self.theme.metrics().radius_md))
            .border_1()
            .border_color(rgba(self.theme.accent_border))
            .bg(rgba(self.theme.panel))
            .opacity(0.75)
            .child(
                // Same shape as the real pane header, so the ghost reads as
                // "this pane" rather than as a generic drag chip.
                div()
                    .h(px(27.0))
                    .px_2()
                    .flex()
                    .items_center()
                    .bg(rgba(self.theme.tab_active_bg))
                    .border_b_1()
                    .border_color(rgba(self.theme.border))
                    .text_xs()
                    .text_color(rgba(self.theme.text))
                    .child(self.label.clone()),
            )
            .child(
                div()
                    .flex_grow_1()
                    .flex_shrink_1()
                    .flex_basis(px(0.0))
                    .flex()
                    .items_center()
                    .justify_center()
                    .text_xs()
                    .text_color(rgba(self.theme.muted))
                    .child(self.hint.clone()),
            )
    }
}

#[derive(Clone, Debug)]
struct SidebarResizeDrag;

/// Vertical splitter between the sidebar's workspace and session sections.
#[derive(Clone, Debug)]
struct SidebarSectionDrag;

#[derive(Clone, Debug)]
struct EditorResizeDrag;

#[derive(Clone, Debug)]
struct DockResizeDrag;

/// GPUI requires a renderable view as the drag image. Resize splitters use a
/// zero-sized one: the native resize cursor already identifies the drag, and a
/// pointer-following image would keep moving after the ratio reaches its clamp.
struct DragGhost;

/// Drag payload for a file row.
///
/// Rows are rebuilt every frame, and a drop clones the payload again, so the
/// root and the selected-path list are shared rather than copied: a selection
/// of N paths stays one allocation no matter how many selected rows carry it.
#[derive(Clone, Debug)]
struct FileDrag {
    remote: bool,
    /// Absolute root the paths are relative to (workspace root or Git repo
    /// root), so a drop can build a path even outside the pane's workspace.
    root: Rc<String>,
    paths: Rc<Vec<String>>,
    label: String,
}

/// Translucent stand-in that follows the cursor while a FILES/GIT row is
/// dragged, like the shell's own drag image.
struct FileDragGhost {
    label: String,
    theme: Arc<theme::ThemeSnapshot>,
}

impl Render for FileDragGhost {
    fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .max_w(px(300.0))
            .px_2()
            .py_1()
            .flex()
            .items_center()
            .gap_1()
            .rounded(px(self.theme.metrics().radius_sm))
            .bg(rgba(self.theme.panel))
            .border_1()
            .border_color(rgba(self.theme.accent_border))
            .opacity(0.82)
            .child(
                div()
                    .flex_shrink_0()
                    .text_sm()
                    .text_color(rgba(self.theme.accent))
                    .child("▤"),
            )
            .child(
                div()
                    .min_w(px(0.0))
                    .overflow_hidden()
                    .truncate()
                    .text_xs()
                    .text_color(rgba(self.theme.text))
                    .child(self.label.clone()),
            )
    }
}

impl Render for DragGhost {
    fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        div().w(px(0.0)).h(px(0.0))
    }
}

/// Horizontal counterpart retained so section drags still carry their own
/// payload without painting a pointer-following image.
struct HorizontalDragGhost;

impl Render for HorizontalDragGhost {
    fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        div().w(px(0.0)).h(px(0.0))
    }
}

/// The sidebar works as an agent monitor: ordinary terminal panes are hidden
/// unless the workspace opts in. Stored panes (a workspace that is not open in
/// this window) have no live agent state, so they only appear when terminals
/// are shown.
fn sidebar_session_visible(show_terminals: bool, has_agent: bool) -> bool {
    show_terminals || has_agent
}

/// Default tab titles are the lowest free positive number ("1", "2", ...),
/// matching Herdr's numbered tabs. User-renamed titles simply occupy their
/// number.
fn next_numbered_title<'a>(titles: impl Iterator<Item = &'a str>) -> String {
    let used: std::collections::HashSet<&str> = titles.collect();
    let mut number = 1usize;
    loop {
        let candidate = number.to_string();
        if !used.contains(candidate.as_str()) {
            return candidate;
        }
        number += 1;
    }
}

/// Agents prefix their terminal title with a status glyph ("✳ topic",
/// "◐ topic", "⠋ topic"). The title is the conversation topic; the glyph is
/// not part of it.
fn strip_session_status_glyph(title: &str) -> &str {
    let mut rest = title.trim();
    while let Some(first) = rest.chars().next() {
        if is_session_status_glyph(first) {
            rest = &rest[first.len_utf8()..];
        } else {
            break;
        }
    }
    rest.trim()
}

fn is_session_status_glyph(ch: char) -> bool {
    matches!(
        ch,
        '\u{2800}'..='\u{28FF}' | '\u{25D0}'..='\u{25D3}' | '✳' | '✻' | '✽' | '✶' | '✢' | '·' | '*'
    )
}

/// A shell/terminal default title; an agent pane must not show it as a topic.
fn is_shell_window_title(title: &str) -> bool {
    matches!(
        title.to_ascii_lowercase().as_str(),
        "windows powershell"
            | "powershell"
            | "powershell 7"
            | "pwsh"
            | "pwsh.exe"
            | "cmd"
            | "cmd.exe"
            | "command prompt"
            | "windows terminal"
            | "bash"
            | "zsh"
            | "fish"
            | "sh"
            | "dash"
            | "ksh"
            | "tcsh"
            | "ssh"
            | "login"
    )
}

/// Sidebar label for an agent pane: the conversation topic the agent publishes
/// as its terminal title, else the agent name. The pane's own title stays the
/// shell name forever, so it must never win here.
fn sidebar_agent_label(agent_name: &str, session_title: Option<&str>, pane_title: &str) -> String {
    let topic = session_title
        .map(strip_session_status_glyph)
        .unwrap_or_default();
    if topic.is_empty()
        || topic.eq_ignore_ascii_case(agent_name)
        || topic.eq_ignore_ascii_case(pane_title)
        || is_shell_window_title(topic)
    {
        agent_name.to_string()
    } else {
        topic.to_string()
    }
}

fn collect_sidebar_sessions(
    theme: &theme::ThemeSnapshot,
    workspace_id: &str,
    layout: &Layout,
    panes: Option<&HashMap<String, PaneRuntime>>,
    stored: Option<&StoredSpace>,
    session_order: &[String],
    active_workspace: bool,
    show_terminals: bool,
) -> Vec<SidebarSession> {
    let mut sessions = Vec::new();
    for (tab_position, tab) in layout.tabs.iter().enumerate() {
        for pane_id in tab.leaves() {
            let (title, status, finished_unread, has_agent, agent_tag) =
                if let Some(pane) = panes.and_then(|panes| panes.get(pane_id)) {
                    let meta = pane.session.meta();
                    let agent = meta.agent.as_ref();
                    let title = match agent {
                        Some(agent) => {
                            sidebar_agent_label(&agent.name, meta.title.as_deref(), &pane.title)
                        }
                        None => pane.title.clone(),
                    };
                    let agent_tag = agent.and_then(|agent| {
                        (title != agent.name).then(|| {
                            (
                                agent.name.clone(),
                                parse_hex_color(&agent.color).unwrap_or(theme.muted),
                            )
                        })
                    });
                    (
                        title,
                        meta.status,
                        meta.finished_unread,
                        agent.is_some(),
                        agent_tag,
                    )
                } else if let Some(pane) = stored.and_then(|space| space.panes.get(pane_id)) {
                    (pane.title.clone(), SessionStatus::Idle, false, false, None)
                } else {
                    continue;
                };
            if !sidebar_session_visible(show_terminals, has_agent) {
                continue;
            }
            sessions.push(SidebarSession {
                workspace_id: workspace_id.to_string(),
                tab_id: tab.id.clone(),
                pane_id: pane_id.to_string(),
                title,
                tab_index: tab_position + 1,
                status,
                finished_unread,
                active: active_workspace
                    && layout.active_tab.as_deref() == Some(tab.id.as_str())
                    && tab.active_pane.as_deref() == Some(pane_id),
                agent_tag,
            });
        }
    }
    sort_sidebar_sessions(&mut sessions, session_order);
    sessions
}

fn sort_sidebar_sessions(sessions: &mut [SidebarSession], session_order: &[String]) {
    if session_order.is_empty() {
        return;
    }
    sessions.sort_by_key(|session| {
        session_order
            .iter()
            .position(|pane_id| pane_id == &session.pane_id)
            .unwrap_or(usize::MAX)
    });
}

pub struct CobDeckApp {
    /// Long-lived entities for the left, centre and right columns. Their
    /// local interaction invalidates the owning view instead of this root.
    columns: ColumnViews,
    /// The window's IME end-of-composition hook is installed. Windows-only in
    /// effect; the field lets `render` skip the subclass check every frame.
    ime_hook_installed: bool,
    /// The window restored at startup: only it owns the saved startup size in
    /// `settings.window_width/height`. Windows opened later use the default
    /// size and must not overwrite that record.
    primary_window: bool,
    layout: Layout,
    panes: HashMap<String, PaneRuntime>,
    /// Layout leaves whose session is still opening (an SSH split reserves its
    /// half of the split immediately and fills it when the connection lands).
    pending_panes: HashSet<String>,
    /// Aborting handles for those connections, keyed by the reserved pane id.
    /// Closing the half-open pane drops the handshake future instead of
    /// waiting out the connection timeout on a loaded server.
    pending_connections: HashMap<String, remote::PendingConnection>,
    /// Pane currently under a dragged pane header. It is the drop target: the
    /// release swaps the two panes and the pane paints the "release to swap"
    /// hint while this names it. `None` means "no valid target".
    pane_drag_target: Option<String>,
    /// Terminal tab under a dragged tab and whether the insertion line is on
    /// its right half.
    tab_drag_target: Option<TabDropTarget>,
    /// Row under a dragged host, workspace or session and whether the
    /// horizontal insertion line sits below it.
    sidebar_drop_target: Option<SidebarDropTarget>,
    ssh: SshForm,
    show_ssh: bool,
    /// VS Code-style remote quick pick: saved hosts plus "Connect to Host…".
    show_ssh_picker: bool,
    /// A saved SSH profile waiting for the delete confirmation dialog.
    pending_ssh_delete: Option<SavedSession>,
    /// Id of the saved profile being edited in the SSH form. A successful
    /// connection updates that profile in place (and moves it if the host,
    /// user or port changed) instead of creating a duplicate.
    editing_saved_ssh: Option<String>,
    /// `Some` when the window's *active* host has a live control channel. All
    /// panes in the window are remote and the workspace roots are POSIX paths.
    remote: Option<RemoteWindow>,
    /// Identity of the active host. Unlike `remote` this survives a
    /// disconnect, so a remote window whose host is offline still behaves as a
    /// remote window (no local shells, remote file/cwd rules) until it is
    /// closed.
    active_host: Option<HostIdentity>,
    /// Whether this window was opened as a remote (SSH) window. Derived from
    /// the constructor, not from the live connection: a remote window with
    /// every host offline must not fall back to local-shell behaviour.
    remote_window: bool,
    /// Lifecycle of the active host. `remote.is_some()` means `Connected`;
    /// the other states (disconnected, connecting, failed) keep their entry.
    active_connection: HostConnection,
    active_connection_error: Option<String>,
    /// Other hosts of this remote window, keyed by [`HostIdentity::id`]. The
    /// active host is never in this map; its state lives in the flat fields.
    hosts: HashMap<String, HostSlot>,
    /// Display order of every host in the window, active included. Stable for
    /// the window's lifetime so a switch does not reshuffle the sidebar.
    host_order: Vec<String>,
    /// Hosts folded in the sidebar. Session-only, like a file tree.
    collapsed_hosts: HashSet<String>,
    /// A host action waiting for the shared confirmation dialog.
    pending_host_action: Option<PendingHostAction>,
    /// What to do once a host finishes connecting from a sidebar action.
    pending_host_request: Option<(String, HostRequest)>,
    /// Root state directory (settings, recents, `history/`). Remote workspace
    /// state lives under a per-host subtree; this field lets a host be loaded
    /// lazily when it joins the window.
    global_state_path: PathBuf,
    /// Startup-only: the local window is a loading screen while this remote
    /// host is reconnected and its last workspace restored.
    startup_remote: Option<StartupRemote>,
    startup_generation: u64,
    /// The reconnect starts on the first frame, when the window is fully
    /// attached (opening windows from inside `build_root_view` is too early).
    startup_started: bool,
    /// The connection that opened this remote window. Its shell becomes the
    /// first tab of the first remote folder the user opens, so connecting does
    /// not create a workspace or a second SSH connection.
    pending_remote_session: Option<SshSession>,
    remote_picker: RemotePickerState,
    /// Bumped whenever a remote folder is chosen, so a late automatic
    /// home-directory adoption cannot create a second workspace.
    remote_home_generation: u64,
    /// Bumped when the active host's connections are torn down or replaced.
    /// `remote_home_generation` cannot serve: choosing a folder bumps it too,
    /// which would drop a legitimate backend resolution.
    remote_backend_generation: u64,
    /// Pane whose `RemoteFs` is being resolved, so repeated frames do not
    /// open the same SFTP channel twice.
    remote_fs_pending: Option<String>,
    /// Bounded retry state for the first SFTP connection to a pane. A flaky
    /// network or a server that is still starting the subsystem must not leave
    /// FILES/GIT unavailable until the user switches panes.
    remote_fs_retries: u32,
    remote_fs_retry_pane: Option<String>,
    remote_fs_retry_generation: u64,
    /// The SFTP error currently shown in the sidebar banner, so a later
    /// successful (retried) connection can clear only its own message instead
    /// of an unrelated error.
    remote_fs_error: Option<String>,
    rename: Option<RenameState>,
    context_menu: Option<ContextMenuState>,
    focus_pending: Option<String>,
    error: Option<String>,
    prefix_active: bool,
    prefix_chord: Option<String>,
    prefix_since: Instant,
    sidebar_open: bool,
    /// The SESSIONS section lists every workspace of the active host instead
    /// of only the active workspace. Runtime-only: every launch starts with
    /// the current workspace, matching the rest of the sidebar.
    sessions_show_all: bool,
    /// A group waiting for the workspace modal to create its next member.
    /// `(host, group id)`; `None` for a local window. Cleared on cancel and
    /// consumed by the creation paths.
    pending_workspace_group: Option<(Option<String>, String)>,
    agents: Vec<AgentView>,
    agents_scanning: bool,
    remote_agents: Vec<AgentView>,
    remote_agents_scanning: bool,
    remote_agents_root: Option<String>,
    /// Fingerprint of the agent registry the last remote scan used. A newly
    /// enabled or edited agent changes it, so the cached list is re-probed
    /// without waiting for a manual Refresh.
    remote_agents_signature: u64,
    workspaces: WorkspaceSet,
    /// Workspace list as this window last loaded or wrote it. `persist_state`
    /// diffs against it so a second window's changes are not overwritten.
    workspaces_baseline: WorkspaceSet,
    /// Last string handed to the operating system. A remote window puts its
    /// host in the caption; the platform call only runs when this changes.
    os_title: Option<String>,
    /// Recent workspaces and saved SSH sessions.
    connections: Connections,
    spaces: HashMap<String, SpaceRuntime>,
    state_path: PathBuf,
    /// Shell command history shared by every pane in every window.
    command_history: Arc<CommandHistoryStore>,
    /// The remote window imported its host's shell history once; later tabs
    /// and splits reuse the shared store.
    remote_history_imported: bool,
    /// App-owned known_hosts used when `~/.ssh/known_hosts` is not writable
    /// (antivirus, a managed profile, a locked file). Keeping it beside the
    /// other state files means trust survives even though the standard file
    /// cannot be appended to.
    known_hosts_fallback: PathBuf,
    workspace_input: Option<Entity<TextField>>,
    workspace_error: Option<String>,
    pending_workspace_close: Option<PendingWorkspaceClose>,
    /// A tab/pane close waiting because one of its terminals still has work.
    pending_terminal_close: Option<PendingTerminalClose>,
    /// A discard click waiting for confirmation in the modal.
    pending_discard: Option<PendingDiscard>,
    pending_move_conflict: Option<PendingMoveConflict>,
    fs: Option<LocalFs>,
    files_watcher: Option<RecommendedWatcher>,
    /// Focus target and keyboard cursor of the sidebar's workspace tree.
    workspace_focus: gpui::FocusHandle,
    workspace_nav: kit::RowNav,
    /// Focus target of the GIT / SEARCH / SSH-picker lists, so the shared
    /// `kit::Row` key semantics can drive selection without per-row focus.
    git_focus: gpui::FocusHandle,
    search_focus: gpui::FocusHandle,
    ssh_picker_focus: gpui::FocusHandle,
    /// Keyboard cursor of the SSH picker; `None` until the first arrow key.
    ssh_picker_index: Option<usize>,
    tree: TreeState,
    file_clipboard: Option<FileClipboard>,
    file_undo: UndoStack,
    file_search: FileSearchState,
    file_dialog: Option<FileDialog>,
    custom_agent_form: Option<CustomAgentForm>,
    file_error: Option<String>,
    focus_editor_pending: bool,
    /// How many frames the pending editor focus has been retried. A focus
    /// request can fail when the editor is not mounted yet; retrying forever
    /// turns a lost request into a permanent idle wake-up.
    focus_editor_attempts: u8,
    show_dock: bool,
    dock_tab: DockTab,
    editors: Vec<OpenFile>,
    active_editor: usize,
    nav: NavigationHistory,
    editor_focus: gpui::FocusHandle,
    /// Horizontal scroll of the editor tab strip. Tabs past the right edge are
    /// hidden until the wheel or the overflow list brings them into view.
    editor_tabs_scroll: ScrollHandle,
    /// Scroll state of the context menu panel, for long menus such as the
    /// open-editors list.
    context_menu_scroll: ScrollHandle,
    /// Actions collected by the last context-menu paint, in visual order.
    context_menu_actions: std::cell::RefCell<Vec<ContextMenuAction>>,
    /// Scroll state of the virtualized side-by-side diff row list.
    diff_scroll: UniformListScrollHandle,
    /// The last hunk revert, so a diff tab can undo it. `load_diff` replaces
    /// the whole `DiffView`, so this record lives on the app instead.
    diff_revert_undo: Option<DiffRevertUndo>,
    /// Scroll state of the virtualized plain-text editor line list.
    editor_lines_scroll: UniformListScrollHandle,
    /// Overview-scrollbar thumb grab. Shared by the plain editor and diff
    /// lists because only the active tab can receive a drag.
    editor_scrollbar_drag: Option<EditorScrollbarDrag>,
    /// Shared hover/drag visibility state for the active editor list.
    editor_scrollbar_vertical: ScrollbarBase,
    editor_scrollbar_horizontal: ScrollbarBase,
    /// Last vertical/horizontal offsets observed for the active editor list.
    /// A change reveals only the axis that moved, then a timer hides it again
    /// unless the pointer is still hovering the scrollbar or dragging it.
    editor_scrollbar_observed: Option<(EditorScrollbarTarget, f32, f32)>,
    editor_scrollbar_vertical_generation: u64,
    editor_scrollbar_horizontal_generation: u64,
    /// Source and per-theme code highlighter for the Markdown preview. The
    /// parsed document itself is cached inside the `TextView` element state.
    markdown_cache: markdown::PreviewCache,
    find: FindState,
    /// The byte range the active IME composition owns, tagged with the buffer
    /// state it was written into; see [`EditorImeMark`].
    editor_ime_marked: Option<EditorImeMark>,
    editor_fullscreen: bool,
    /// The drawer is a runtime surface. Its open state is intentionally not
    /// persisted, so startup restores tabs without covering the terminal.
    editor_drawer_open: bool,
    /// Keeps the drawer mounted for its exit transition.
    editor_drawer_closing: bool,
    /// Invalidates a closing timer when the drawer reopens or the workspace
    /// changes before that timer fires.
    editor_drawer_close_generation: u64,
    /// Mouse position and image pan when the current image pan drag started.
    image_drag_origin: Option<(Point<Pixels>, Point<Pixels>)>,
    image_animation: Rc<RefCell<ImageAnimation>>,
    autosave_generation: u64,
    git: Option<GitRepo>,
    git_status: Option<GitStatus>,
    /// Local Git processes share one serialized worker. Status reads and
    /// mutations must not race each other or block the UI event loop.
    local_git_worker: scm::LocalGitWorker,
    /// Identity of the repository context that owns queued local work.
    git_context_key: String,
    /// Bumped when the active repository context changes; stale worker
    /// completions still release their queue slot but do not update this UI.
    git_context_generation: u64,
    /// Number of user-requested local Git mutations awaiting a UI result.
    git_operation_pending: usize,
    /// Virtualized SCM list scroll position.
    /// Cached flattened SCM rows. Dragging the editor splitter re-renders the
    /// dock every frame; rebuilding a tree for thousands of paths on each
    /// frame is what made resizing feel sluggish.
    git_rows_revision: u64,
    git_rows_cache: RefCell<(u64, Rc<Vec<GitPanelRow>>)>,
    /// Bounds of the GIT list as of the last prepaint. Hover is derived from
    /// the pointer and the list's scroll offset, so the per-row action buttons
    /// are built only for the row under the pointer instead of for every
    /// painted row. A cell rather than a field mutation: the bounds are
    /// captured during prepaint, where re-entering the entity is unsafe.
    git_list_bounds: std::rc::Rc<std::cell::Cell<Option<Bounds<Pixels>>>>,
    /// Cached grouped SEARCH rows, keyed by `FileSearchState::view_revision`.
    search_rows_cache: RefCell<SearchRowsCache>,
    /// Cached FILES rows. A 100k-file tree flattened to rows costs about
    /// 10 ms per rebuild, and the dock re-renders on every notify; the key
    /// covers every input `build_file_rows` reads.
    file_rows_cache: RefCell<Option<(FileRowsKey, Rc<Vec<FileListRow>>)>>,
    /// Selection + drag root shared by the painted FILES rows; see
    /// [`FilesSelection`].
    /// Element ids for chrome painted every frame (workspaces, tabs, panes and
    /// their header buttons). GPUI ids are `SharedString`s, so formatting one
    /// per frame allocates on every paint; the string is built on first use and
    /// the `SharedString` (an `Arc`) is cloned afterwards. Keys are model ids,
    /// so the cache stays bounded by the window's workspace/tab/pane count.
    element_ids: RefCell<
        std::collections::HashMap<&'static str, std::collections::HashMap<String, SharedString>>,
    >,
    /// Bumped whenever `git_status` is replaced, so the FILES row cache and
    /// the Git badges cannot go stale behind a repository refresh.
    git_status_revision: u64,
    /// Flattened rows of the diff being painted; see [`DiffRowsCache`].
    diff_rows_cache: DiffRowsCache,
    quick_diff_marks: HashMap<String, Vec<QuickDiffMark>>,
    /// Index copy of the active file, compared against the buffer in process.
    quick_diff_baseline: Option<QuickDiffBaseline>,
    /// `(path, buffer version, git status revision)` the marks were computed
    /// for. An equal key means there is nothing to recompute.
    quick_diff_key: Option<(String, u64, u64)>,
    /// Ticket for the worker that fetches the baseline.
    quick_diff_generation: u64,
    /// Ticket for the debounced gutter refresh after an edit.
    quick_diff_schedule: u64,
    /// Ticket for the debounced SEARCH walk.
    search_debounce: u64,
    git_error: Option<String>,
    git_message: Entity<TextField>,
    git_branches: Vec<String>,
    git_branch_details: Vec<GitBranch>,
    git_log: Vec<GitCommit>,
    git_stashes: Vec<GitStash>,
    git_stashes_open: bool,
    show_branches: bool,
    git_amend: bool,
    branch_input: Option<Entity<TextField>>,
    branch_error: Option<String>,
    scm: ScmViewState,
    git_refresh_generation: u64,
    git_async_generation: u64,
    git_graph_open: bool,
    git_tree_view: bool,
    git_tree_collapsed: HashSet<String>,
    remote_git: Option<RemoteGit>,
    remote_git_generation: u64,
    palette_open: bool,
    palette_input: Entity<TextField>,
    palette_query: String,
    palette_results: Vec<PaletteItem>,
    palette_index: usize,
    palette_error: Option<String>,
    palette_generation: u64,
    palette_busy: bool,
    /// Debounce token for the palette's content search (`?term`): typing must
    /// start at most one walk after a short pause.
    palette_debounce: u64,
    /// Cancel flag of the palette walk that is currently running.
    palette_cancel: Option<cob_fs::Cancellation>,
    /// Read-only "Explain agent state" overlay for the active pane.
    agent_explain_open: bool,
    stored_layouts: LayoutStore,
    /// The layout store as this window last wrote it. Debounced writes diff
    /// against this to merge only the entries this window changed.
    layouts_flushed: LayoutStore,
    /// Bumped for every scheduled layout write; a stale timer does nothing.
    layouts_write_generation: u64,
    workspace_states: WorkspaceStateStore,
    /// Editor state as this window last flushed, for delta writes.
    workspace_states_saved: WorkspaceStateStore,
    workspace_state_path: PathBuf,
    settings: AppSettings,
    /// Settings as this window last loaded or saved them; a save merges
    /// changes other windows made in the meantime.
    settings_baseline: AppSettings,
    /// The applied theme. Every colour this window paints is read from here;
    /// `apply_theme` is the only place that replaces it.
    theme: Arc<theme::ThemeSnapshot>,
    /// What the platform was last told about the window backdrop: whether the
    /// material is on, whether the legacy clear-acrylic path was requested, and
    /// whether the backdrop blurs. `render` compares it with the wanted triple
    /// so the DWM/NSWindow call only runs when the state actually changes.
    window_material_applied: (bool, bool, bool),
    /// Whether the platform actually made the window translucent. The
    /// backdrop is chosen per OS (DWM system backdrop on Windows 11 22H2+, the
    /// legacy accent policy on Windows 10, vibrancy on macOS), so chrome must
    /// paint opaque planes when the platform says no.
    backdrop_active: bool,
    /// Which titlebar caption button the pointer is over (`titlebar-min`,
    /// `titlebar-max`, `titlebar-close`). Kept here because the glyph is a
    /// painted path: a hover style cannot recolour it, so the button repaints
    /// on enter/leave instead.
    titlebar_hover: Option<&'static str>,
    /// The resolved code font shared by terminal, editor, diff and Markdown.
    /// `Auto` follows the theme, and any unavailable family falls back to the
    /// bundled Nerd Font.
    terminal_font: SharedString,
    /// Set when code settings asked for a family that is not installed; the
    /// settings page shows it so the fallback is not silent.
    code_font_missing: Option<SharedString>,
    /// Resolved interface font used by the root element.
    ui_font: SharedString,
    /// A missing UI family is reported beside its picker.
    ui_font_missing: Option<SharedString>,
    /// Installed families cached for the Settings pickers. Rescanning
    /// DirectWrite on every frame would make an open menu needlessly expensive.
    font_catalog: Vec<SharedString>,
    /// Search text shared by the code and interface font pickers.
    font_search: Entity<TextField>,
    font_search_query: String,
    settings_path: PathBuf,
    show_settings: bool,
    settings_tab: SettingsTab,
    /// Which settings select (theme, auto save, idle timeout) has its menu
    /// open. `None` means every menu is closed.
    settings_dropdown: Option<SettingsDropdown>,
    /// A restore-defaults click waiting for confirmation.
    pending_settings_reset: Option<SettingsReset>,
    /// The window's close button was pressed and the app is waiting for the
    /// quit confirmation.
    pending_app_close: bool,
    /// The theme diagnostics banner is expanded to show per-file errors.
    theme_details_open: bool,
    new_tab_input: Option<Entity<TextField>>,
    recording_shortcut: Option<String>,
    /// Focus target of the Settings dialog card. The dialog has no text field
    /// on most tabs, and the software renderer stops building the shell while
    /// a covering modal is open, so the previously focused pane leaves the
    /// render tree. Without a focusable node inside the dialog GPUI cannot
    /// resolve a key path and every key (Esc, the settings chord, shortcut
    /// recording) is dropped; the card holding focus keeps keys flowing.
    settings_focus: gpui::FocusHandle,
    last_window_size: Option<(f32, f32)>,
    last_window_save: Instant,
    /// When the window size was last sampled. `remember_window_size` runs in
    /// the render prologue; asking the platform for `IsZoomed` and the window
    /// rect on every frame is pure syscall tax when the size changes at most a
    /// few times a second.
    last_window_size_check: Instant,
    /// Last observed activation state, for `on_window_change` auto save.
    last_window_active: bool,
    /// Rolling window of root-render construction times (debug builds, or a
    /// release build with `COBDECK_FRAME_BUDGET=1`).
    frame_budget: FrameBudget,
    /// Motion was turned off automatically because construction exceeded the
    /// frame gate for a whole window (see `record_frame_time`). It stops both
    /// the enter transitions and the status pulse, which is why it starts
    /// `false` even on a software renderer. Sticky for the process: a
    /// threshold that was missed once should not be re-tested by re-enabling
    /// animation every 300 frames.
    motion_degraded: bool,
    /// Cached line index of the last buffer painted, keyed by path. The index
    /// carries the `(tab, revision)` it was built for, so a repaint compares two
    /// integers instead of re-scanning the buffer to decide whether to reuse it.
    editor_lines_cache: RefCell<Option<(String, Rc<EditorLineIndex>)>>,
    /// Whether this window is active. The remote-editor poll slows to a
    /// 10-second idle cadence in the background; activation checks the active
    /// tab immediately.
    remote_editor_window_active: bool,
    /// Keeps the window-activation observer for the remote-editor poll alive.
    remote_editor_activation: Option<gpui::Subscription>,
    /// Actual advance and row height of the selected code font at the
    /// editor's 12px text size. Click mapping, virtual-row geometry and diff
    /// hit testing all use these instead of assuming the bundled font's width.
    editor_char_width: f32,
    editor_line_height: f32,
    editor_metrics_key: Option<(SharedString, u32)>,
    /// Monotonic ticket for a user-requested editor open. An async load that
    /// completes after a newer request must not steal the active tab or
    /// revive a tab the user closed.
    editor_open_seq: u64,
}

/// Rolling window of root-render construction times. Layout and paint happen
/// inside GPUI after `Render::render` returns and are not visible here.
///
/// `samples` is also the input to the motion gate: a P95 above
/// `ui::motion::FRAME_BUDGET_MS` turns transitions off for the rest of the
/// process.
#[derive(Default)]
struct FrameBudget {
    frames: u32,
    total: Duration,
    max: Duration,
    samples: VecDeque<Duration>,
    /// Timestamp of the previous root render. The gap between consecutive
    /// renders is the only in-app view of the full frame: element construction
    /// is ~0.1 ms, while layout, paint and a software present happen inside
    /// GPUI after `render` returns.
    last_render: Option<Instant>,
    /// Recent active-frame gaps. A gap above `MAX_ACTIVE_FRAME_GAP` means the
    /// window was idle, not that a frame took that long.
    intervals: VecDeque<Duration>,
    /// UI-thread CPU clock at the previous render start. The difference to the
    /// next sample is the CPU cost of the whole previous frame (construction,
    /// layout, paint). A large wall interval with a small CPU delta means the
    /// thread was waiting or preempted, not rasterizing.
    last_cpu: Option<Duration>,
    cpu_total: Duration,
    cpu_max: Duration,
    cpu_samples: VecDeque<Duration>,
}

/// How many frames one summary covers, and how many samples the gate keeps.
const FRAME_BUDGET_WINDOW: usize = 300;

/// Gaps above this are idle time, not a frame cost.
const MAX_ACTIVE_FRAME_GAP: Duration = Duration::from_secs(1);

/// Debug builds always collect frame counters; a release build needs
/// `COBDECK_FRAME_BUDGET=1`. The counters feed the motion budget gate and the
/// optional per-frame trace, so a normal release run pays nothing.
fn frame_stats_enabled() -> bool {
    static ENABLED: LazyLock<bool> = LazyLock::new(|| {
        cfg!(debug_assertions) || std::env::var_os(cob_brand::FRAME_BUDGET_ENV).is_some()
    });
    *ENABLED
}

/// One `frame trace:` line per frame, for burst analysis; see
/// [`CobDeckApp::record_frame_time`]. Off unless explicitly asked for, and
/// resolved once so a normal frame pays nothing.
fn trace_frames_enabled() -> bool {
    static ENABLED: LazyLock<bool> =
        LazyLock::new(|| std::env::var_os(cob_brand::FRAME_TRACE_ENV).is_some());
    *ENABLED
}

/// Nearest-rank P95 of a sample window.
fn frame_p95(samples: &VecDeque<Duration>) -> Duration {
    if samples.is_empty() {
        return Duration::ZERO;
    }
    let mut sorted: Vec<Duration> = samples.iter().copied().collect();
    sorted.sort_unstable();
    let rank = (sorted.len() * 95).div_ceil(100).saturating_sub(1);
    sorted[rank.min(sorted.len() - 1)]
}

impl CobDeckApp {
    fn files_ui_state(&self, _cx: &gpui::App) -> FilesUiState {
        self.columns.files_ui.clone()
    }

    /// Interface scale relative to [`cob_config::DEFAULT_UI_FONT_SIZE`]. Every
    /// relative UI size is rem-based, so setting the window's rem base to
    /// `16 * ui_scale()` makes `text_sm` (0.875 rem) equal `ui_font_size` and
    /// scales the chrome, lists, editor and diff together. The terminal keeps
    /// its own `font_size`, which is pushed through `TerminalStyle`.
    pub(super) fn ui_scale(&self) -> f32 {
        (self.settings.ui_font_size / cob_config::DEFAULT_UI_FONT_SIZE).clamp(
            cob_config::MIN_UI_FONT_SIZE / cob_config::DEFAULT_UI_FONT_SIZE,
            cob_config::MAX_UI_FONT_SIZE / cob_config::DEFAULT_UI_FONT_SIZE,
        )
    }

    /// A fixed UI size written for the default rem base, scaled with the
    /// interface font. Used where a `Pixels` value is needed (hit testing,
    /// virtual-list geometry) rather than a cascading text style.
    pub(super) fn ui_px(&self, base: f32) -> Pixels {
        px(base * self.ui_scale())
    }

    /// Open the root of a window. `primary` marks the window restored at
    /// startup: only it owns the saved startup size; windows created later
    /// open at the default size and must not overwrite that record.
    pub fn new(window: &mut Window, cx: &mut Context<Self>, primary: bool) -> Self {
        Self::build(window, cx, None, None, None, Vec::new(), None, primary)
    }

    /// Startup root view: the window is local until the saved SSH host is
    /// reconnected, then it is replaced by the remote window. `hosts` carries
    /// the rest of the saved window's hosts, which come back as disconnected
    /// rows instead of extra reconnects.
    pub(crate) fn new_restoring_remote(
        window: &mut Window,
        cx: &mut Context<Self>,
        user: String,
        host: String,
        port: u16,
        hosts: Vec<HostRef>,
    ) -> Self {
        let hosts = hosts.into_iter().map(|host| host.identity()).collect();
        Self::build(
            window,
            cx,
            None,
            None,
            Some(StartupRemote {
                user,
                host,
                port,
                hosts,
            }),
            Vec::new(),
            None,
            true,
        )
    }

    /// Root view of a remote window. The connection is already authenticated;
    /// `install_pending_remote_session` puts its shell into the first tab of
    /// the host's last workspace, or into `~` when the host has none yet.
    /// `hosts` registers the window's other saved hosts as disconnected rows.
    pub(super) fn new_remote(
        window: &mut Window,
        cx: &mut Context<Self>,
        remote: RemoteWindow,
        session: SshSession,
        hosts: Vec<HostIdentity>,
    ) -> Self {
        Self::build(
            window,
            cx,
            Some(remote),
            Some(session),
            None,
            hosts,
            None,
            false,
        )
    }

    /// Root view of a window that takes over a whole host from another
    /// window ("move host to a new window"). Every `SpaceRuntime` in the slot
    /// is live: the sessions, views and editor buffers move, not reconnects.
    pub(super) fn new_handover(
        window: &mut Window,
        cx: &mut Context<Self>,
        slot: HostSlot,
    ) -> Self {
        Self::build(window, cx, None, None, None, Vec::new(), Some(slot), false)
    }

    /// Aggregate every workspace's sessions for the sidebar's workspace rows.
    ///
    /// The active workspace and the spaces stashed in this window hold live
    /// `SessionHandle`s, so their statuses are current. A workspace that only
    /// exists in `layouts.json` is reported with `known: false`: its stored
    /// pane count is all we can say, and the row must not invent a status.
    fn workspace_summaries(&self) -> Vec<WorkspaceSummary> {
        hosts::summaries_for(
            &self.workspaces,
            self.workspaces.active_id(),
            Some((&self.layout, &self.panes)),
            &self.spaces,
            &self.stored_layouts,
        )
    }

    /// Session rows for the active workspace, in the user's saved sidebar
    /// order. Unknown pane ids keep their layout order after listed rows.
    fn active_workspace_sessions(&self) -> Vec<SidebarSession> {
        let Some(workspace) = self.workspaces.active() else {
            return Vec::new();
        };
        collect_sidebar_sessions(
            &self.theme,
            &workspace.id,
            &self.layout,
            Some(&self.panes),
            None,
            workspace.session_order(),
            true,
            workspace.show_terminals,
        )
    }

    /// Session rows for the SESSIONS section. With `all`, the stashed
    /// workspaces of the active host follow the active workspace's rows in
    /// sidebar order, and **only Agent sessions** are listed: the list is an
    /// agent monitor, so plain terminal panes stay out even in workspaces that
    /// have "show terminals" turned on. Their panes are live but off screen,
    /// and a row is navigation-only (left click switches workspace).
    /// Background hosts keep no live panes and are not included.
    fn sidebar_sessions(&self, all: bool) -> Vec<SidebarSession> {
        if !all {
            return self.active_workspace_sessions();
        }
        let Some(active) = self.workspaces.active() else {
            return Vec::new();
        };
        // `show_terminals = false` for every workspace: plain panes never enter
        // the whole-host view, whatever each workspace's toggle says.
        let mut sessions = collect_sidebar_sessions(
            &self.theme,
            &active.id,
            &self.layout,
            Some(&self.panes),
            None,
            active.session_order(),
            true,
            false,
        );
        let active_id = active.id.clone();
        for workspace in self.workspaces.workspaces() {
            if workspace.id == active_id {
                continue;
            }
            let Some(space) = self.spaces.get(&workspace.id) else {
                continue;
            };
            let mut more = collect_sidebar_sessions(
                &self.theme,
                &workspace.id,
                &space.layout,
                Some(&space.panes),
                None,
                workspace.session_order(),
                false,
                false,
            );
            sessions.append(&mut more);
        }
        sessions
    }

    /// `· user@host[:port]` for the active host of a remote window, `None`
    /// locally. Host identity is the window's, not a pane's; a multi-host
    /// window shows the host it is currently displaying.
    pub(super) fn window_host_label(&self) -> Option<String> {
        self.remote
            .as_ref()
            .map(|remote| format!("· {}", remote.config.label()))
            .or_else(|| {
                self.active_host
                    .as_ref()
                    .map(|host| format!("· {}@{}:{}", host.user, host.host, host.port))
            })
    }

    fn build(
        window: &mut Window,
        cx: &mut Context<Self>,
        remote: Option<RemoteWindow>,
        session: Option<SshSession>,
        startup_remote: Option<StartupRemote>,
        startup_hosts: Vec<HostIdentity>,
        handover: Option<HostSlot>,
        primary: bool,
    ) -> Self {
        // Settings, recents and saved sessions stay global. Only workspace and
        // layout state is scoped to the remote connection.
        let global_state_path = app_state_path();
        let active_identity = remote
            .as_ref()
            .map(RemoteWindow::identity)
            .or_else(|| handover.as_ref().map(|slot| slot.identity.clone()));
        let state_path = match (&remote, &handover) {
            (Some(remote), _) => storage::remote_state_path(
                &global_state_path,
                &remote.config.user,
                &remote.config.host,
                remote.config.port,
            ),
            (None, Some(slot)) => slot.state.state_path.clone(),
            (None, None) => global_state_path.clone(),
        };
        let fallback_root = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
        let is_remote_window = active_identity.is_some();
        let workspaces = if let Some(slot) = &handover {
            slot.state.workspaces.clone()
        } else {
            match &remote {
                // A remote window starts with no open folder: the folder picker
                // fills it, seeded by the last workspace for this host or `pwd`.
                Some(_) => WorkspaceSet::load_remote(&state_path).unwrap_or_default(),
                None => WorkspaceSet::load_or_default(&state_path, fallback_root),
            }
        };
        let connections = Connections::load(&global_state_path);
        let stored_layouts = handover
            .as_ref()
            .map(|slot| slot.state.stored_layouts.clone())
            .unwrap_or_else(|| load_layout_store(&state_path));
        let workspace_state_path = handover
            .as_ref()
            .map(|slot| slot.state.workspace_state_path.clone())
            .unwrap_or_else(|| storage::workspace_state(&state_path));
        let workspace_states = handover
            .as_ref()
            .map(|slot| slot.state.workspace_states.clone())
            .unwrap_or_else(|| load_workspace_states(&workspace_state_path));
        let settings_path = cob_config::settings_path(&global_state_path);
        let known_hosts_fallback = storage::known_hosts(&global_state_path);
        // Shell history is scoped to what it belongs to: one list for this
        // machine and one per SSH host. Both live in the app's own state
        // directory (`history/`), never in the shell's own configuration.
        storage::migrate_command_history(&global_state_path);
        let history_path = match &active_identity {
            Some(identity) => storage::history_file(
                &global_state_path,
                &identity.user,
                &identity.host,
                identity.port,
            ),
            None => storage::local_history_file(&global_state_path),
        };
        let command_history = match &handover {
            Some(slot) => Arc::clone(&slot.state.command_history),
            None => CommandHistoryStore::load(history_path),
        };
        if !is_remote_window {
            // Suggestions are useful from the first prompt: seed them with the
            // commands the user already typed in PowerShell, not just this
            // session's.
            crate::command_history::seed_local_history(&command_history, &global_state_path);
        }
        let settings = AppSettings::load_or_default(&settings_path);
        // Automation and screenshot runs can point the app at a scratch theme
        // directory; otherwise user themes live beside `settings.json`.
        let theme_dir = std::env::var_os(cob_brand::THEME_DIR_ENV)
            .map(PathBuf::from)
            .unwrap_or_else(|| storage::themes_dir(&global_state_path));
        theme::set_radius_override(settings.corner_radius);
        theme::configure(&theme_dir, &settings.theme);
        // Resolve code and UI fonts before the first pane is created, so the
        // startup window already uses the saved choices.
        let theme_snapshot = theme::snapshot();
        let font_catalog = crate::fonts::available_families(cx);
        let (terminal_font, code_font_missing) =
            crate::fonts::resolve_code_font(&settings.code_font, &theme_snapshot, cx);
        let (ui_font, ui_font_missing) = crate::fonts::resolve_ui_font(&settings.ui_font, cx);
        let font_search =
            cx.new(|cx| TextField::new("", "Search installed fonts", false, cx).compact());

        // The reveal eye's tooltip is localised, but the field is created
        // before the app exists; `sync_ssh_secret_tooltip` fills it in below
        // and the language buttons refresh it.
        let ssh = SshForm {
            host: cx.new(|cx| TextField::new("", "IP", false, cx)),
            port: cx.new(|cx| TextField::new("22", "22", false, cx)),
            user: cx.new(|cx| TextField::new(default_user(), "user", false, cx)),
            password: cx.new(|cx| {
                TextField::new("", "password or key passphrase", true, cx)
                    .secret()
                    .ascii_only()
            }),
            key_path: cx.new(|cx| TextField::new("", "~/.ssh/id_ed25519", false, cx)),
            one_key_label: cx.new(|cx| TextField::new("", "", false, cx)),
            use_key: false,
            use_one_key: false,
            selected_one_key: None,
            one_key_picker_open: false,
            save_as_one_key: false,
            trust_new: true,
            error: None,
            busy: false,
            generation: 0,
        };
        let workspace_focus = cx.focus_handle();
        let git_focus = cx.focus_handle();
        let search_focus = cx.focus_handle();
        let ssh_picker_focus = cx.focus_handle();
        let settings_focus = cx.focus_handle();
        let editor_focus = cx.focus_handle();
        let diff_scroll = UniformListScrollHandle::new();
        let editor_lines_scroll = UniformListScrollHandle::new();
        let git_message = cx.new(|cx| TextField::new("", "commit message", false, cx).multiline());
        git_message.update(cx, |field, cx| {
            field.set_wrap_width((settings.dock_width - 16.0).max(120.0), cx);
        });
        let palette_input = cx.new(|cx| TextField::new("", "search files · ?content", false, cx));
        let file_search_placeholder = match settings.language {
            Language::En => "Search",
            Language::Zh => "搜索",
        };
        let file_search_input = cx.new(|cx| TextField::new("", file_search_placeholder, false, cx));
        let file_search_replace = cx.new(|cx| TextField::new("", "replace with", false, cx));
        let search_include = cx.new(|cx| {
            TextField::new(
                settings.search.include.join(", "),
                "files to include",
                false,
                cx,
            )
        });
        let search_exclude = cx.new(|cx| {
            TextField::new(
                settings.search.exclude.join(", "),
                "files to exclude",
                false,
                cx,
            )
        });
        let find_query = cx.new(|cx| TextField::new("", "find", false, cx).select_all_on_type());
        let find_replacement = cx.new(|cx| TextField::new("", "replace with", false, cx));
        let (window_width, window_height) = logical_window_size(window);
        let scale = window.scale_factor();
        log::info!(
            "window: {window_width:.0}x{window_height:.0} logical @ {scale:.2}x ({}x{} device)",
            (window_width * scale).round() as i32,
            (window_height * scale).round() as i32,
        );
        crate::gpu::observe_window(window);
        if crate::gpu::is_software() {
            log::warn!(
                "renderer: software rendering ({}); terminal frames are capped at 30 fps, enter transitions are off and the status pulse samples every 150 ms",
                crate::gpu::name().unwrap_or_else(|| "WARP".to_string())
            );
        } else {
            log::info!(
                "renderer: hardware rendering ({})",
                crate::gpu::name().unwrap_or_else(|| "unknown adapter".to_string())
            );
        }
        let active_connection = if remote.is_some() {
            HostConnection::Connected
        } else {
            HostConnection::Disconnected
        };
        let mut host_order = Vec::new();
        for identity in &startup_hosts {
            let id = identity.id();
            if !host_order.contains(&id) {
                host_order.push(id);
            }
        }
        if let Some(identity) = &active_identity {
            let id = identity.id();
            if !host_order.contains(&id) {
                host_order.insert(0, id);
            }
        }
        let columns = ColumnViews::new(cx);
        let mut app = Self {
            columns,
            ime_hook_installed: false,
            primary_window: primary,
            layout: Layout::new(),
            panes: HashMap::new(),
            pending_panes: HashSet::new(),
            pending_connections: HashMap::new(),
            pane_drag_target: None,
            tab_drag_target: None,
            sidebar_drop_target: None,
            ssh,
            show_ssh: false,
            show_ssh_picker: false,
            pending_ssh_delete: None,
            editing_saved_ssh: None,
            remote,
            active_host: active_identity.clone(),
            remote_window: active_identity.is_some(),
            active_connection,
            active_connection_error: None,
            hosts: HashMap::new(),
            host_order,
            collapsed_hosts: HashSet::new(),
            pending_host_action: None,
            pending_host_request: None,
            global_state_path: global_state_path.clone(),
            startup_remote,
            startup_generation: 0,
            startup_started: false,
            pending_remote_session: session,
            remote_picker: RemotePickerState::default(),
            remote_home_generation: 0,
            remote_backend_generation: 0,
            remote_fs_pending: None,
            remote_fs_retries: 0,
            remote_fs_retry_pane: None,
            remote_fs_retry_generation: 0,
            remote_fs_error: None,
            rename: None,
            context_menu: None,
            context_menu_actions: std::cell::RefCell::new(Vec::new()),
            focus_pending: None,
            error: None,
            prefix_active: false,
            prefix_chord: None,
            prefix_since: Instant::now(),
            sidebar_open: true,
            sessions_show_all: false,
            pending_workspace_group: None,
            agents: Vec::new(),
            agents_scanning: false,
            remote_agents: Vec::new(),
            remote_agents_scanning: false,
            remote_agents_root: None,
            remote_agents_signature: 0,
            workspaces_baseline: workspaces.clone(),
            workspaces,
            os_title: None,
            connections,
            spaces: HashMap::new(),
            state_path,
            command_history,
            remote_history_imported: false,
            known_hosts_fallback,
            workspace_input: None,
            workspace_error: None,
            pending_workspace_close: None,
            pending_terminal_close: None,
            pending_discard: None,
            pending_move_conflict: None,
            fs: None,
            files_watcher: None,
            workspace_focus,
            workspace_nav: kit::RowNav::new(),
            git_focus,
            search_focus,
            ssh_picker_focus,
            ssh_picker_index: None,
            tree: TreeState::default(),
            file_clipboard: None,
            file_undo: UndoStack::default(),
            file_search: FileSearchState {
                input: file_search_input,
                replace: file_search_replace,
                include: search_include,
                exclude: search_exclude,
                replace_open: false,
                options_open: false,
                case_sensitive: settings.search.case_sensitive,
                whole_word: settings.search.whole_word,
                regex: settings.search.regex,
                preserve_case: settings.search.preserve_case,
                smart_case: settings.search.smart_case,
                multiline: settings.search.multiline,
                context_lines: settings.search.context_lines,
                max_results: settings.search.max_results,
                query: String::new(),
                signature: None,
                cancel: None,
                context: String::new(),
                results: Vec::new(),
                view_revision: 0,
                index: 0,
                busy: false,
                error: None,
                notice: None,
                truncated: false,
                timed_out: false,
                generation: 0,
                collapsed_files: HashSet::new(),
                replace_undo: None,
            },
            file_dialog: None,
            custom_agent_form: None,
            file_error: None,
            focus_editor_pending: false,
            focus_editor_attempts: 0,
            show_dock: true,
            dock_tab: DockTab::Files,
            editors: Vec::new(),
            active_editor: 0,
            nav: NavigationHistory::default(),
            editor_focus,
            editor_tabs_scroll: ScrollHandle::new(),
            context_menu_scroll: ScrollHandle::new(),
            diff_scroll,
            diff_revert_undo: None,
            editor_lines_scroll,
            editor_scrollbar_drag: None,
            editor_scrollbar_vertical: ScrollbarBase::default(),
            editor_scrollbar_horizontal: ScrollbarBase::default(),
            editor_scrollbar_observed: None,
            editor_scrollbar_vertical_generation: 0,
            editor_scrollbar_horizontal_generation: 0,
            markdown_cache: markdown::PreviewCache::default(),
            editor_lines_cache: RefCell::new(None),
            remote_editor_window_active: false,
            remote_editor_activation: None,
            editor_char_width: EDITOR_CHAR_WIDTH,
            editor_line_height: EDITOR_LINE_HEIGHT,
            editor_metrics_key: None,
            editor_open_seq: 0,
            frame_budget: FrameBudget::default(),
            // Starting un-degraded is what keeps a software renderer's status
            // pulse alive: `enter_animation` excludes WARP on its own, while
            // only a measured P95 above the gate stops the pulse. A machine
            // that cannot afford motion still degrades within 300 frames.
            motion_degraded: false,
            find: FindState {
                open: false,
                replace_open: false,
                query: find_query,
                replacement: find_replacement,
                case_sensitive: false,
                whole_word: false,
                regex: settings.editor.find_regex,
                preserve_case: settings.editor.find_preserve_case,
                matches: Vec::new(),
                error: None,
                index: None,
                replaced: None,
                signature: None,
                diff_matches: Vec::new(),
                diff_lines: HashMap::new(),
                diff_signature: None,
            },
            editor_ime_marked: None,
            editor_fullscreen: false,
            editor_drawer_open: false,
            editor_drawer_closing: false,
            editor_drawer_close_generation: 0,
            image_drag_origin: None,
            image_animation: Rc::new(RefCell::new(ImageAnimation::default())),
            autosave_generation: 0,
            git: None,
            git_status: None,
            local_git_worker: scm::LocalGitWorker::new(),
            git_context_key: String::new(),
            git_context_generation: 0,
            git_operation_pending: 0,
            git_rows_revision: 1,
            git_rows_cache: RefCell::new((0, Rc::new(Vec::new()))),
            git_list_bounds: std::rc::Rc::new(std::cell::Cell::new(None)),
            search_rows_cache: RefCell::new(SearchRowsCache::default()),
            file_rows_cache: RefCell::new(None),
            element_ids: RefCell::new(std::collections::HashMap::new()),
            git_status_revision: 0,
            diff_rows_cache: RefCell::new(None),
            quick_diff_marks: HashMap::new(),
            quick_diff_baseline: None,
            quick_diff_key: None,
            quick_diff_generation: 0,
            quick_diff_schedule: 0,
            search_debounce: 0,
            git_error: None,
            git_message,
            git_branches: Vec::new(),
            git_branch_details: Vec::new(),
            git_log: Vec::new(),
            git_stashes: Vec::new(),
            git_stashes_open: false,
            show_branches: false,
            git_amend: false,
            branch_input: None,
            branch_error: None,
            scm: ScmViewState::default(),
            git_refresh_generation: 0,
            git_async_generation: 0,
            git_graph_open: true,
            git_tree_view: true,
            git_tree_collapsed: HashSet::new(),
            remote_git: None,
            remote_git_generation: 0,
            palette_open: false,
            palette_input,
            palette_query: String::new(),
            palette_results: Vec::new(),
            palette_index: 0,
            palette_error: None,
            palette_generation: 0,
            palette_busy: false,
            palette_debounce: 0,
            palette_cancel: None,
            agent_explain_open: false,
            layouts_flushed: stored_layouts.clone(),
            layouts_write_generation: 0,
            stored_layouts,
            workspace_states_saved: workspace_states.clone(),
            workspace_states,
            workspace_state_path,
            settings_baseline: settings.clone(),
            settings,
            theme: theme_snapshot,
            window_material_applied: (false, false, false),
            backdrop_active: false,
            titlebar_hover: None,
            terminal_font,
            code_font_missing,
            ui_font,
            ui_font_missing,
            font_catalog,
            font_search,
            font_search_query: String::new(),
            settings_path,
            show_settings: false,
            settings_tab: SettingsTab::Appearance,
            settings_dropdown: None,
            settings_focus,
            pending_settings_reset: None,
            pending_app_close: false,
            theme_details_open: false,
            new_tab_input: None,
            recording_shortcut: None,
            last_window_size: None,
            last_window_save: Instant::now() - Duration::from_secs(1),
            last_window_size_check: Instant::now() - Duration::from_secs(1),
            last_window_active: true,
        };
        // Startup installs the snapshot directly (no `install_theme`), so the
        // component library's globals need the same push here.
        markdown::install_base_theme(&app.theme, cx);
        let font_search = app.font_search.clone();
        cx.observe(&font_search, |this, field, cx| {
            let query = field.read(cx).value().to_string();
            if query != this.font_search_query {
                this.font_search_query = query;
                cx.notify();
            }
        })
        .detach();
        if let Some(warning) = app.connections.take_warnings().into_iter().next() {
            app.error = Some(match warning.backup {
                Some(backup) => format!("{} ({})", warning.message, backup.display()),
                None => warning.message,
            });
        }
        if let Some(slot) = handover {
            app.install_handover(slot, window, cx);
        } else if app.is_remote() {
            // Other saved hosts come back as disconnected rows; only the
            // active host reconnects at startup.
            app.register_startup_hosts(startup_hosts);
            // A host key that could not be persisted is reported even while
            // the folder picker is open; the session itself is usable. Keep a
            // connection-store warning when the host itself has none.
            app.error = app
                .pending_remote_session
                .as_ref()
                .and_then(|session| session.warning.clone())
                .or(app.error.take());
            app.apply_font_size(cx);
            app.record_last_session();
            // Reuse this host's existing workspace; a host that has never
            // been opened lands in `~`. The folder picker is a fallback only.
            app.open_remote_start_workspace(window, cx);
        } else if app.startup_remote.is_some() {
            // The local window is only a loading screen. Keep local layouts,
            // editors and recents untouched until the remote attempt either
            // succeeds (this window is removed) or fails (local content is
            // initialized by `finish_remote_restore_failure`). The attempt
            // starts on the first render, not inside `build_root_view`.
            app.apply_font_size(cx);
        } else {
            app.initialize_local_session(window, cx);
        }
        app.sync_ssh_secret_tooltip(cx);
        // The window's close button asks before dropping every session. A
        // second close while the dialog is open means "yes".
        let view = cx.entity().downgrade();
        window.on_window_should_close(cx, move |_window, cx| {
            view.update(cx, |this, cx| {
                // The startup window is a loading screen that replaces itself;
                // do not put a confirmation in front of it.
                if this.startup_remote.is_some() || this.pending_app_close {
                    return true;
                }
                this.pending_app_close = true;
                cx.notify();
                false
            })
            .unwrap_or(true)
        });
        // Create the first rows' status-mark entities here, outside any
        // `Render`: a child created during its parent's render would make the
        // parent rebuild on every pulse.
        app.columns.reconcile_marks(&app, cx);
        // SFTP has no watcher; this window polls its open remote tabs so an
        // agent or another program editing the file refreshes the editor.
        app.start_remote_editor_watch(window, cx);
        app
    }

    fn tr(&self, en: &'static str, zh: &'static str) -> &'static str {
        match self.settings.language {
            Language::En => en,
            Language::Zh => zh,
        }
    }

    /// A stable element id for chrome that is painted every frame.
    ///
    /// The first call for `(kind, key)` formats `"kind-key"` once; later frames
    /// clone the `SharedString` (an `Arc`) instead of allocating. Callers pass
    /// model ids (`Tab::id`, pane id, workspace id), so the cache cannot grow
    /// with the workspace contents.
    fn element_id(&self, kind: &'static str, key: &str) -> SharedString {
        let mut ids = self.element_ids.borrow_mut();
        let group = ids.entry(kind).or_default();
        if let Some(id) = group.get(key) {
            return id.clone();
        }
        let id = SharedString::from(format!("{kind}-{key}"));
        group.insert(key.to_string(), id.clone());
        id
    }

    fn tr_status(&self, status: SessionStatus) -> &'static str {
        let (en, zh) = match status {
            SessionStatus::Starting => ("starting", "启动中"),
            SessionStatus::Unknown => ("unknown", "未适配"),
            SessionStatus::Working => ("working", "工作中"),
            SessionStatus::Thinking => ("thinking", "思考中"),
            SessionStatus::Waiting => ("waiting", "等待输入"),
            SessionStatus::Blocked => ("blocked", "被阻塞"),
            SessionStatus::Idle => ("idle", "空闲"),
            SessionStatus::Exited => ("exited", "已退出"),
            SessionStatus::Error => ("error", "错误"),
        };
        self.tr(en, zh)
    }

    fn tr_command(&self, command: PaletteCommand) -> &'static str {
        let (en, zh) = palette_command_labels(command);
        self.tr(en, zh)
    }

    /// Record how long building the root element tree took, the wall gap since
    /// the previous render, and how much CPU the UI thread burned in between.
    /// Construction is only one part: GPUI runs layout, paint and the swap-chain
    /// present after `Render::render` returns. Comparing the wall interval with
    /// the UI CPU time separates a CPU-bound redraw (software rasterization,
    /// shaping) from waiting/preemption (vsync, the compositor, too few cores).
    /// Enable `RUST_LOG=debug` or a release build with `COBDECK_FRAME_BUDGET=1`.
    ///
    /// Once per window the P95 is compared with the motion budget. If it is
    /// too high and transitions are in use, motion is turned off for the rest
    /// of the process; this returns `true` so the caller can repaint.
    ///
    /// `COBDECK_FRAME_TRACE=1` additionally logs one line per frame with the
    /// gap since the previous frame and the UI-thread CPU that frame used.
    /// The rolling summary above is the right tool for a steady workload, but
    /// it cannot tell "one expensive frame" from "several frames painted per
    /// input event", because it only knows the average. A slow pause that
    /// contains six frames is a very different bug from a pause that contains
    /// one, and only the per-frame trace separates them.
    fn record_frame_time(
        &mut self,
        started: Instant,
        cpu_started: Option<Duration>,
        elapsed: Duration,
    ) -> bool {
        let enabled = frame_stats_enabled();
        let budget = &mut self.frame_budget;
        budget.frames += 1;
        budget.total += elapsed;
        budget.max = budget.max.max(elapsed);
        if trace_frames_enabled() {
            let interval = budget.last_render.map(|last| started.duration_since(last));
            let cpu = match (budget.last_cpu, cpu_started) {
                (Some(previous), Some(current)) => Some(current.saturating_sub(previous)),
                _ => None,
            };
            log::debug!("frame trace: interval {interval:?} ui-cpu {cpu:?} build {elapsed:?}");
        }
        if budget.samples.len() == FRAME_BUDGET_WINDOW {
            budget.samples.pop_front();
        }
        budget.samples.push_back(elapsed);
        // The wall-clock gap since the previous render is the closest in-app
        // measure of the full frame (construction + layout + paint + present).
        if enabled && let Some(previous) = budget.last_render {
            let gap = started.saturating_duration_since(previous);
            if gap <= MAX_ACTIVE_FRAME_GAP {
                if budget.intervals.len() == FRAME_BUDGET_WINDOW {
                    budget.intervals.pop_front();
                }
                budget.intervals.push_back(gap);
            }
        }
        budget.last_render = Some(started);
        // How much CPU the UI thread actually burned during that frame. A big
        // wall gap with a small CPU delta is waiting/preemption, not paint.
        if enabled && let (Some(previous), Some(current)) = (budget.last_cpu, cpu_started) {
            let used = current.saturating_sub(previous);
            budget.cpu_total += used;
            budget.cpu_max = budget.cpu_max.max(used);
            if budget.cpu_samples.len() == FRAME_BUDGET_WINDOW {
                budget.cpu_samples.pop_front();
            }
            budget.cpu_samples.push_back(used);
        }
        budget.last_cpu = cpu_started;
        if budget.frames < FRAME_BUDGET_WINDOW as u32 {
            return false;
        }

        let average = budget.total.as_secs_f64() * 1000.0 / budget.frames as f64;
        let max = budget.max.as_secs_f64() * 1000.0;
        let p95 = frame_p95(&budget.samples);
        let interval_avg = if budget.intervals.is_empty() {
            Duration::ZERO
        } else {
            budget.intervals.iter().sum::<Duration>() / budget.intervals.len() as u32
        };
        let interval_p95 = frame_p95(&budget.intervals);
        let cpu_avg = if budget.cpu_samples.is_empty() {
            Duration::ZERO
        } else {
            budget.cpu_total / budget.cpu_samples.len() as u32
        };
        let cpu_p95 = frame_p95(&budget.cpu_samples);
        if enabled {
            log::debug!(
                "frame budget: render avg {average:.2} ms, P95 {:.2} ms, max {max:.2} ms over {frames} frames; frame interval avg {:.2} ms, P95 {:.2} ms ({intervals} samples); ui cpu avg {:.2} ms, P95 {:.2} ms ({cpu} samples)",
                p95.as_secs_f64() * 1000.0,
                interval_avg.as_secs_f64() * 1000.0,
                interval_p95.as_secs_f64() * 1000.0,
                cpu_avg.as_secs_f64() * 1000.0,
                cpu_p95.as_secs_f64() * 1000.0,
                frames = budget.frames,
                intervals = budget.intervals.len(),
                cpu = budget.cpu_samples.len(),
            );
        }
        budget.frames = 0;
        budget.total = Duration::ZERO;
        budget.max = Duration::ZERO;
        budget.intervals.clear();
        budget.cpu_total = Duration::ZERO;
        budget.cpu_max = Duration::ZERO;
        budget.cpu_samples.clear();

        // The gate only matters when there is motion to remove: a theme that
        // already disables it, or a user who asked for reduced motion, has
        // nothing to degrade.
        if self.motion_degraded
            || !self.theme.motion().enabled
            || crate::ui::motion::reduced_motion()
            || p95.as_secs_f64() * 1000.0 <= crate::ui::motion::FRAME_BUDGET_MS
        {
            return false;
        }
        self.motion_degraded = true;
        log::warn!(
            "frame budget: render P95 {:.2} ms exceeds {:.0} ms, motion disabled",
            p95.as_secs_f64() * 1000.0,
            crate::ui::motion::FRAME_BUDGET_MS,
        );
        true
    }

    /// The theme's enter animation, or `None` when the theme, the operating
    /// system, the renderer or the frame gate turned motion off.
    pub(super) fn enter_animation(&self) -> Option<gpui::Animation> {
        if !crate::ui::motion::transitions_allowed(
            crate::ui::motion::reduced_motion(),
            crate::gpu::is_software(),
            self.motion_degraded,
        ) {
            return None;
        }
        crate::ui::motion::animation(self.theme.motion())
    }

    /// Whether status marks may pulse. Unlike an enter transition, the pulse is
    /// the only signal that an agent is busy, so a software rasterizer keeps it
    /// (a Windows VM on WARP blinks the working dot); see
    /// `ui::motion::status_motion_allowed` for the two gates that still apply,
    /// plus the theme's own motion switch.
    pub(super) fn status_pulse_allowed(&self) -> bool {
        crate::ui::motion::motion_enabled(self.theme.motion())
            && crate::ui::motion::status_motion_allowed(
                crate::ui::motion::reduced_motion(),
                self.motion_degraded,
            )
    }

    /// The chrome alpha in effect: the user's per-machine opacity override,
    /// else the theme's `[material].window_alpha`. `None` when the theme does
    /// not request a material.
    pub(super) fn material_alpha(&self) -> Option<u8> {
        match self.settings.window_opacity {
            Some(_) => self.theme.window_alpha_with(self.settings.window_opacity),
            None => self.theme.window_alpha(),
        }
    }

    /// Whether the theme's translucent window is in effect. The setting is the
    /// user's per-machine override; a theme without `[material]` stays solid
    /// regardless, and a platform without a backdrop effect (Linux today)
    /// never reports active.
    ///
    /// A software rasterizer keeps the material: DWM or the window server
    /// composites it, not GPUI, so a WARP machine shows the same acrylic. That
    /// costs a full-window blur/composite on every frame there, which is what
    /// the switch is for — turning it off is the user's choice, not a policy
    /// this function enforces.
    pub(super) fn glass_active(&self) -> bool {
        self.settings.window_material
            && self.material_alpha().is_some_and(|alpha| alpha < 255)
            && self.backdrop_active
    }

    /// The material alpha this window's paints treat as active, or `None` for
    /// the solid window. Kit state fills read it through `theme.glass()`.
    fn glass_alpha(&self) -> Option<u8> {
        if self.glass_active() {
            self.material_alpha()
        } else {
            None
        }
    }

    /// Keep this window's theme snapshot in step with the material that is
    /// actually active. Every other field of the snapshot is shared, so this
    /// only replaces the `Arc` when the glass state changed.
    fn sync_theme_glass(&mut self) {
        let selection_opaque = self.editor_surface().is_none() || !self.settings.window_blur;
        self.theme = self
            .theme
            .with_material(self.glass_alpha(), selection_opaque);
    }

    /// Chrome background: the theme colour, made translucent while the window
    /// material is active. Terminal and editor content follow independently
    /// through [`Self::pane_surface`] and [`Self::editor_surface`].
    pub(super) fn chrome_bg(&self, colour: u32) -> Rgba {
        match self.material_alpha() {
            Some(alpha) if self.glass_active() => self.theme.translucent(colour, alpha),
            _ => rgba(colour),
        }
    }

    /// Whether terminal panes follow the frosted window. Separate from
    /// `glass_active`: the user may want frosted chrome while the content stays
    /// solid.
    pub(super) fn pane_glass_active(&self) -> bool {
        self.settings.frosted_panes && self.glass_active()
    }

    /// The pane tint and its opacity, or `None` for the opaque content plane.
    /// The tint is `editor_bg`, the palette's existing content-plane colour,
    /// so a frosted pane reads as the same family as the chrome without
    /// becoming as light as the sidebar.
    pub(super) fn pane_surface(&self) -> Option<(u32, u8)> {
        if !self.pane_glass_active() {
            return None;
        }
        Some((self.theme.editor_bg, self.material_alpha()?))
    }

    /// Whether the file editor follows the frosted window independently of
    /// the terminal panes.
    pub(super) fn editor_glass_active(&self) -> bool {
        self.settings.frosted_editor && self.glass_active()
    }

    /// The editor tint and its opacity, or `None` for the opaque editor plane.
    pub(super) fn editor_surface(&self) -> Option<(u32, u8)> {
        if !self.editor_glass_active() {
            return None;
        }
        Some((self.theme.editor_bg, self.material_alpha()?))
    }

    /// The pane header is part of the same glass sheet as the pane body. While
    /// frosted it adds only a small state wash over the pane well; painting the
    /// full state colour at the pane alpha would stack a second translucent
    /// layer and make the header nearly opaque.
    pub(super) fn pane_header_bg(&self, active: bool, drag: bool) -> Rgba {
        if self.pane_surface().is_none() {
            return rgba(if drag {
                self.theme.accent_bg
            } else if active {
                self.theme.tab_active_bg
            } else {
                self.theme.tab_inactive_bg
            });
        }
        if drag {
            self.theme.translucent(self.theme.accent_bg, 44)
        } else if active {
            self.theme.translucent(self.theme.tab_active_bg, 28)
        } else {
            self.theme.translucent(self.theme.tab_active_bg, 0)
        }
    }

    /// The terminal pane surface, or `opaque` when frosted panes are off.
    pub(super) fn pane_surface_bg(&self, opaque: u32) -> Rgba {
        match self.pane_surface() {
            Some((tint, alpha)) => self.theme.translucent(tint, alpha),
            None => rgba(opaque),
        }
    }

    /// The editor surface, or `opaque` when the frosted editor is off.
    pub(super) fn editor_surface_bg(&self, opaque: u32) -> Rgba {
        match self.editor_surface() {
            Some((tint, alpha)) => self.theme.translucent(tint, alpha),
            None => rgba(opaque),
        }
    }

    /// The pane well behind every terminal pane. It matches the translucent
    /// pane surface so the p_2 gutter cannot show a darker seam around it.
    pub(super) fn pane_well_bg(&self) -> Rgba {
        self.pane_surface_bg(self.theme.bg)
    }

    /// A 1px rule on the bottom edge of a chrome bar. The titlebar and the four
    /// top bars (terminal tabs, WORKSPACE header, editor tabs, dock path row)
    /// paint the same rule so it forms one continuous line across the window.
    ///
    /// It is a child, not `border_b_1`: with a border GPUI insets the bar's own
    /// background by one logical pixel, and at fractional scaling (150%: 1.5
    /// device pixels) the row next to the rule is left uncovered. The window is
    /// composited over the desktop, so that row is a transparent 1px crack
    /// between the bar and the plane below it — the "pane does not sit flush
    /// under the tab strip" gap. Painting the rule as a child keeps the bar's
    /// background covering its full height and the rule covering its own row.
    pub(super) fn chrome_rule(&self, colour: u32) -> AnyElement {
        div()
            .absolute()
            .left_0()
            .right_0()
            .bottom_0()
            .h(px(1.0))
            .bg(rgba(colour))
            .into_any_element()
    }

    /// The same 1px rule, on the **top** edge of the plane under a chrome bar.
    ///
    /// The plane below a bar is pulled up one logical pixel so that its own
    /// background owns the fractional row the bar leaves uncovered (see the
    /// pane well in `render`). It paints after the bar, so it covers the bar's
    /// rule; it repaints that rule here, at the same place, on top of its own
    /// background.
    pub(super) fn chrome_rule_top(&self, colour: u32) -> AnyElement {
        div()
            .absolute()
            .left_0()
            .right_0()
            .top_0()
            .h(px(1.0))
            .bg(rgba(colour))
            .into_any_element()
    }

    /// The base colour of a 1px splitter seam (sidebar, editor, dock). The
    /// root paints no background (see `PERF-NO-GPU-2026-11-12.md`), so a
    /// seam has to fill its own layout column. It uses the content-plane
    /// colour, not a chrome or border colour: in the solid theme it is the
    /// opaque window background, and with frosted panes it is the same
    /// translucent sheet as the panes, so the seam never reads as a cut
    /// through the content. The visible `border` line is painted on top of
    /// this base by `ui::kit::splitter`; the base exists because GPUI can
    /// leave a one-device-pixel crack after a 1px flex item at fractional
    /// scaling, and the window is composited over the desktop while the
    /// material is on. Each seam paints this colour wider than its own 1px
    /// column (see `render_dock` and `sidebar_gutter`).
    pub(super) fn splitter_bg(&self) -> Rgba {
        self.pane_well_bg()
    }

    /// Push the backdrop state to the platform only when it changed: `render`
    /// runs every frame and the DWM/NSWindow call is not free.
    ///
    /// `wanted` is what the theme and the user asked for; the platform picks
    /// how to deliver it (see [`crate::backdrop`]). `backdrop_active` records
    /// what it actually did, and that is what chrome painting reads.
    /// Push the window material and report whether the result changed. The
    /// terminal style (frosted surface, selection fill) depends on the *actual*
    /// backdrop result, which is only known after the platform call here, so
    /// the caller must re-push styles when this returns true.
    fn sync_window_material(&mut self, window: &Window) -> bool {
        // At 100% the planes are opaque, so the platform backdrop would be
        // invisible work (and on Windows keeps the acrylic path off the fast
        // flip model). Matching ELY: full opacity means no blur. A platform
        // without a backdrop (`material_support`, also what Settings reads to
        // disable the switch) never gets here with `on` set, but the renderer
        // does not matter: the material is composited by DWM, so WARP shows it.
        let on = self.settings.window_material
            && self.material_alpha().is_some_and(|alpha| alpha < 255)
            && crate::backdrop::material_support();
        // `clear` picks the legacy acrylic look and is meaningless without
        // blur, so it is suppressed while blur is off; the stored choice is
        // kept and shown disabled, and resumes when blur comes back.
        let blur = on && self.settings.window_blur && crate::backdrop::material_support();
        let wanted = (on, blur && self.settings.clear_acrylic, blur);
        if self.window_material_applied != wanted {
            self.backdrop_active = crate::backdrop::apply(window, wanted.0, wanted.1, wanted.2);
            self.window_material_applied = wanted;
        }
        // After the platform call, so chrome painting and kit state fills both
        // follow what the window actually got rather than what was requested.
        let glass_before = self.theme.glass();
        self.sync_theme_glass();
        glass_before != self.theme.glass()
    }
}

fn editor_utf16_len(text: &str) -> usize {
    text.encode_utf16().count()
}

fn editor_floor_char_boundary(text: &str, mut offset: usize) -> usize {
    offset = offset.min(text.len());
    while offset > 0 && !text.is_char_boundary(offset) {
        offset -= 1;
    }
    offset
}

fn editor_utf16_to_byte(text: &str, offset: usize) -> usize {
    let mut utf16 = 0;
    for (byte, ch) in text.char_indices() {
        if utf16 >= offset {
            return byte;
        }
        utf16 += ch.len_utf16();
        if utf16 > offset {
            return byte;
        }
    }
    text.len()
}

fn editor_byte_to_utf16(text: &str, offset: usize) -> usize {
    editor_utf16_len(&text[..editor_floor_char_boundary(text, offset)])
}

impl Drop for CobDeckApp {
    fn drop(&mut self) {
        // A startup loading window never initialized local sessions; writing
        // its empty editor list would erase the real local workspace state.
        if self.startup_remote.is_some() {
            return;
        }
        // A save requested in the final frames runs on a worker so the UI never
        // waits for `fsync`; wait for the last one so it still reaches the disk.
        crate::fs_service::wait_for_pending_writes(Duration::from_secs(3));
        // Hot exit: keep dirty buffers in `backups/` for the next launch.
        if self.settings.editor.hot_exit {
            self.write_hot_exit_backups();
            self.write_stashed_host_backups();
        }
        // Background hosts have no debounce timer; land their snapshots now.
        self.flush_stashed_hosts();
        // Delta write: another local window may have flushed its own
        // workspaces to the shared file in the meantime.
        self.capture_active_editor_state();
        self.flush_workspace_states();
        // A debounced layout write may still be pending; the process is going
        // away, so land it now.
        self.flush_layouts();
    }
}

impl EntityInputHandler for CobDeckApp {
    fn text_for_range(
        &mut self,
        range_utf16: Range<usize>,
        adjusted_range: &mut Option<Range<usize>>,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<String> {
        let file = self.active_file()?;
        let start = editor_utf16_to_byte(&file.text, range_utf16.start);
        let end = editor_utf16_to_byte(&file.text, range_utf16.end).max(start);
        *adjusted_range = Some(range_utf16);
        Some(file.text[start..end].to_string())
    }

    fn selected_text_range(
        &mut self,
        _ignore_disabled_input: bool,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<UTF16Selection> {
        let file = self.active_file()?;
        let range = file
            .selection_range()
            .map(|selection| {
                editor_byte_to_utf16(&file.text, selection.start)
                    ..editor_byte_to_utf16(&file.text, selection.end)
            })
            .unwrap_or_else(|| {
                let caret = editor_byte_to_utf16(&file.text, file.cursor);
                caret..caret
            });
        Some(UTF16Selection {
            range,
            // The caret sits at the start when the anchor is after it.
            reversed: file
                .selection_anchor
                .is_some_and(|anchor| anchor > file.cursor),
        })
    }

    fn marked_text_range(
        &self,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<Range<usize>> {
        let file = self.active_file()?;
        self.editor_ime_marked
            .as_ref()
            .and_then(|mark| mark.range_in(file))
            .map(|range| {
                editor_byte_to_utf16(&file.text, range.start)
                    ..editor_byte_to_utf16(&file.text, range.end)
            })
    }

    fn unmark_text(&mut self, _window: &mut Window, cx: &mut Context<Self>) {
        self.editor_ime_marked = None;
        cx.notify();
    }

    fn replace_text_in_range(
        &mut self,
        range_utf16: Option<Range<usize>>,
        text: &str,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let (range, marked) = self.editor_ime_target(range_utf16);
        if self
            .editor_replace_ime_range(range, text, marked.is_none())
            .is_some()
        {
            self.reveal_editor_cursor();
            self.schedule_after_edit(cx);
        }
        cx.notify();
    }

    fn replace_and_mark_text_in_range(
        &mut self,
        range_utf16: Option<Range<usize>>,
        new_text: &str,
        _new_selected_range: Option<Range<usize>>,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let (range, marked) = self.editor_ime_target(range_utf16);
        // Only the first update of a composition records history; the rest are
        // intermediate spellings of the same input.
        let record_history = marked.is_none();
        if let Some(replaced) = self.editor_replace_ime_range(range, new_text, record_history) {
            self.editor_ime_marked = self
                .active_file()
                .map(|file| EditorImeMark::new(file, replaced));
        }
        self.reveal_editor_cursor();
        cx.notify();
    }

    fn bounds_for_range(
        &mut self,
        _range_utf16: Range<usize>,
        element_bounds: Bounds<Pixels>,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<Bounds<Pixels>> {
        Some(element_bounds)
    }

    fn character_index_for_point(
        &mut self,
        _point: Point<Pixels>,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<usize> {
        let file = self.active_file()?;
        Some(editor_byte_to_utf16(&file.text, file.cursor))
    }
}

impl Render for CobDeckApp {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.columns.record_shell_render();
        // gpui-fast does not forward WM_IME_ENDCOMPOSITION on Windows. The
        // hook is installed once per window; text fields compare its
        // generation with the one they recorded when their composition began.
        if !self.ime_hook_installed {
            crate::platform::install_ime_end_hook(window);
            self.ime_hook_installed = true;
        }
        // The interface font size is a window-wide rem scale: every relative
        // text size in the app follows it, while the terminal keeps its own
        // style font. Set it before anything is measured this frame.
        window.set_rem_size(px(cob_config::UI_REM_BASE * self.ui_scale()));
        let frame_started = Instant::now();
        let cpu_started = frame_stats_enabled()
            .then(crate::perf::thread_cpu_time)
            .flatten();
        self.remember_window_size(window);
        // A window belongs to one host, so the caption is window identity:
        // remote windows name the host, local windows stay the bare brand.
        // The platform call runs only when the text changes.
        let os_title = match &self.remote {
            Some(remote) => format!("{} — {}", cob_brand::NAME, remote.config.label()),
            None => match &self.active_host {
                Some(host) => format!(
                    "{} — {}@{}:{}",
                    cob_brand::NAME,
                    host.user,
                    host.host,
                    host.port
                ),
                None => cob_brand::NAME.to_string(),
            },
        };
        if self.os_title.as_deref() != Some(os_title.as_str()) {
            window.set_window_title(&os_title);
            self.os_title = Some(os_title);
        }
        if self.sync_window_material(window) {
            // The terminal style depends on whether the backdrop actually took
            // effect, which is only known after the platform call above. Push
            // it after this frame instead of mutating child views mid-render.
            let app = cx.entity().downgrade();
            cx.defer(move |cx| {
                if let Some(app) = app.upgrade() {
                    let _ = app.update(cx, |this, cx| this.apply_terminal_style(cx));
                }
            });
        }
        self.handle_window_autosave(window, cx);
        self.refresh_editor_metrics(window);
        self.sync_editor_scrollbar_activity(cx);
        if self.startup_remote.is_some() && !self.startup_started {
            self.startup_started = true;
            self.start_remote_restore(window, cx);
        }
        self.sync_palette(cx);
        self.sync_file_search(cx);
        self.sync_find(cx);
        self.sync_remote_workspace_picker(cx);
        self.sync_inline_file_edit(window, cx);
        self.sync_pane_visibility();
        let (root_width, root_height) = logical_window_size(window);
        if let Some(pane_id) = self.focus_pending.take() {
            if let Some(pane) = self.panes.get(&pane_id) {
                let focus = pane.view.read(cx).focus_handle().clone();
                window.focus(&focus, cx);
            }
        }
        if self.focus_editor_pending {
            if self.editor_focus.is_focused(window) {
                self.focus_editor_pending = false;
                self.focus_editor_attempts = 0;
            } else if self.focus_editor_attempts < 3 {
                // The editor panel may not be mounted on the frame that asked
                // for focus; retry a couple of frames, then stop instead of
                // waking the window forever.
                self.focus_editor_attempts += 1;
                let focus = self.editor_focus.clone();
                window.on_next_frame(move |window, cx| window.focus(&focus, cx));
            } else {
                self.focus_editor_pending = false;
                self.focus_editor_attempts = 0;
            }
        }

        // A software renderer pays per rasterized pixel, so a scrim-backed
        // dialog that hides the shell should also stop building it. Chrome
        // (titlebar, tab bar, dock rail) stays: it is cheap, and keeping it
        // means closing the dialog does not make the window jump.
        let covering_modal = crate::gpu::is_software() && self.keyboard_owner().covers_window();

        // Each column is a cached child view. A local hover only marks its
        // owning entity dirty; the shell marks all three when shared state
        // changes so their retained copies are rebuilt with fresh data.
        let sidebar = (!covering_modal).then(|| self.columns.workspace.clone());
        let sidebar_gutter =
            (!covering_modal && self.sidebar_open).then(|| self.sidebar_gutter(cx));
        let editor_panel = (!covering_modal
            && self.settings.editor_mode == EditorMode::Classic
            && !self.editors.is_empty()
            && !self.editor_fullscreen)
            .then(|| self.render_editor_panel(window, cx).into_any_element());
        let editor_drawer = (!covering_modal
            && self.settings.editor_mode == EditorMode::Drawer
            && !self.editors.is_empty()
            && !self.editor_fullscreen)
            .then(|| self.render_editor_drawer(window, cx));
        let editor_overlay =
            (!covering_modal && self.editor_fullscreen && !self.editors.is_empty())
                .then(|| self.render_editor_fullscreen(window, cx));
        let dock = (!covering_modal).then(|| self.columns.dock.clone());
        let ssh_modal = self.show_ssh.then(|| self.ssh_modal(cx).into_any_element());
        let ssh_picker_modal = self.show_ssh_picker.then(|| self.ssh_picker_modal(cx));
        let ssh_delete_modal = self
            .pending_ssh_delete
            .as_ref()
            .map(|_| self.ssh_delete_modal(cx));
        let rename_modal = self.rename.is_some().then(|| self.rename_modal(cx));
        let workspace_modal = self
            .workspace_input
            .is_some()
            .then(|| self.workspace_modal(cx));
        let new_tab_modal = self.new_tab_input.is_some().then(|| self.new_tab_modal(cx));
        let close_workspace_modal = self
            .pending_workspace_close
            .is_some()
            .then(|| self.close_workspace_modal(cx));
        let host_action_modal = self
            .pending_host_action
            .is_some()
            .then(|| self.host_action_modal(cx));
        let terminal_close_modal = self
            .pending_terminal_close
            .is_some()
            .then(|| self.terminal_close_modal(cx));
        let discard_modal = self
            .pending_discard
            .is_some()
            .then(|| self.discard_modal(cx));
        let move_conflict_modal = self
            .pending_move_conflict
            .is_some()
            .then(|| self.move_conflict_modal(cx));
        let palette_modal = self.palette_open.then(|| self.palette_modal(cx));
        let file_dialog_modal = self
            .file_dialog
            .is_some()
            .then(|| self.file_dialog_modal(cx));
        let custom_agent_modal = self
            .custom_agent_form
            .is_some()
            .then(|| self.custom_agent_modal(cx));
        let settings_modal = self.show_settings.then(|| self.settings_modal(window, cx));
        let reset_settings_modal = self
            .pending_settings_reset
            .is_some()
            .then(|| self.settings_reset_modal(cx));
        let explain_modal = self
            .agent_explain_open
            .then(|| self.explain_agent_modal(cx));
        let context_menu = self
            .context_menu
            .as_ref()
            .map(|_| self.render_context_menu(window, cx));
        let startup_overlay = self
            .startup_remote
            .as_ref()
            .map(|_| self.startup_remote_overlay(cx));
        let app_close_modal = self.pending_app_close.then(|| self.app_close_modal(cx));

        // The root itself paints nothing. Every top-level region (titlebar,
        // sidebar, content well, editor, dock) fills its own area
        // opaquely, and the well owns the base colour the pane gutters show, so
        // a full-window fill underneath all of them would be pure overdraw: on a
        // software rasterizer one blended full-window layer is ~23 ms of the
        // frame (measured on a 2400x1300 WARP window, see
        // docs/PERF-NO-GPU-2026-11-12.md). While the window material is active
        // the regions paint translucent planes instead, which is why the root
        // must stay transparent in that mode too.
        let root_background = self.theme.translucent(self.theme.bg, 0);
        let root = div()
            .id("cobdeck-root")
            .relative()
            .flex()
            .flex_col()
            .w(px(root_width))
            .h(px(root_height))
            .bg(root_background)
            .text_color(rgba(self.theme.text))
            .font(gpui::font(self.ui_font.clone()))
            .capture_key_down(cx.listener(Self::capture_key))
            // The editor resizer drag is tracked on the root: the pointer can
            // move past the splitter (in either direction), so a handler on
            // the editor panel alone stops receiving events mid-drag. This
            // also keeps the divider draggable while a diff tab is active.
            .on_drag_move::<EditorResizeDrag>(cx.listener(
                |this, event: &gpui::DragMoveEvent<EditorResizeDrag>, window, cx| {
                    let viewport_width = logical_window_size(window).0;
                    let dock = DOCK_RAIL_WIDTH
                        + if this.show_dock {
                            this.dock_panel_width(viewport_width) + SPLITTER_WIDTH
                        } else {
                            0.0
                        };
                    let right = viewport_width - dock;
                    let width = (right - f32::from(event.event.position.x))
                        .clamp(320.0, this.editor_width_max(viewport_width));
                    // A clamped drag keeps sending moves after the divider has
                    // stopped moving. Repainting for those is the most
                    // expensive possible no-op on a software rasterizer (one
                    // full-window pass), so only notify when the width moved.
                    if width != this.settings.editor_width {
                        this.settings.editor_width = width;
                        cx.notify();
                    }
                },
            ))
            .on_mouse_down(
                MouseButton::Navigate(NavigationDirection::Back),
                cx.listener(|this, _event, _window, cx| this.navigate_back(cx)),
            )
            .on_mouse_down(
                MouseButton::Navigate(NavigationDirection::Forward),
                cx.listener(|this, _event, _window, cx| this.navigate_forward(cx)),
            )
            .child(self.titlebar(window, cx))
            .child(
                div()
                    .relative()
                    .flex_1()
                    .min_h(px(0.0))
                    .w(px(root_width))
                    .flex()
                    .flex_row()
                    .overflow_hidden()
                    .when_some(sidebar, |this, sidebar| {
                        this.child(sidebar).children(sidebar_gutter)
                    })
                    .child(self.columns.terminal.clone())
                    .children(editor_panel)
                    .children(dock),
            )
            .children(editor_drawer)
            .children(editor_overlay)
            // Dialogs and popups keep the reference interface size: their
            // cards have fixed pixel geometry, and the Settings dialog must
            // not reflow while the user is changing that very size. Only the
            // shell (sidebar, tabs, dock, editor, terminal) scales.
            .children(ssh_modal.map(dialog_scope))
            .children(ssh_picker_modal.map(dialog_scope))
            .children(ssh_delete_modal.map(dialog_scope))
            .children(rename_modal.map(dialog_scope))
            .children(workspace_modal.map(dialog_scope))
            .children(new_tab_modal.map(dialog_scope))
            .children(close_workspace_modal.map(dialog_scope))
            .children(host_action_modal.map(dialog_scope))
            .children(terminal_close_modal.map(dialog_scope))
            .children(discard_modal.map(dialog_scope))
            .children(move_conflict_modal.map(dialog_scope))
            .children(file_dialog_modal.map(dialog_scope))
            .children(settings_modal.map(dialog_scope))
            .children(reset_settings_modal.map(dialog_scope))
            .children(explain_modal.map(dialog_scope))
            .children(custom_agent_modal.map(dialog_scope))
            .children(palette_modal.map(dialog_scope))
            .children(context_menu.map(dialog_scope))
            .children(startup_overlay.map(dialog_scope))
            .children(app_close_modal.map(dialog_scope));
        if self.record_frame_time(frame_started, cpu_started, frame_started.elapsed()) {
            // Motion was degraded; repaint once so the frame without
            // transitions is what the user sees next.
            cx.notify();
        }
        root
    }
}

fn logical_window_size(window: &Window) -> (f32, f32) {
    let size = window.viewport_size();
    (f32::from(size.width), f32::from(size.height))
}

/// Byte ranges of the differing middle of two modified lines. Keeping the
/// real characters (including spaces and tabs) is what lets the caller paint a
/// stronger background instead of substituting marker glyphs.
fn changed_char_ranges(old: &str, new: &str) -> (Range<usize>, Range<usize>) {
    let old_chars: Vec<(usize, char)> = old.char_indices().collect();
    let new_chars: Vec<(usize, char)> = new.char_indices().collect();
    let mut prefix = 0usize;
    while prefix < old_chars.len()
        && prefix < new_chars.len()
        && old_chars[prefix].1 == new_chars[prefix].1
    {
        prefix += 1;
    }
    let mut suffix = 0usize;
    while suffix < old_chars.len().saturating_sub(prefix)
        && suffix < new_chars.len().saturating_sub(prefix)
        && old_chars[old_chars.len() - 1 - suffix].1 == new_chars[new_chars.len() - 1 - suffix].1
    {
        suffix += 1;
    }
    let old_start = old_chars
        .get(prefix)
        .map(|(offset, _)| *offset)
        .unwrap_or(old.len());
    let old_end = if suffix == 0 {
        old.len()
    } else {
        old_chars[old_chars.len() - suffix].0
    };
    let new_start = new_chars
        .get(prefix)
        .map(|(offset, _)| *offset)
        .unwrap_or(new.len());
    let new_end = if suffix == 0 {
        new.len()
    } else {
        new_chars[new_chars.len() - suffix].0
    };
    (old_start..old_end, new_start..new_end)
}

fn rgba(hex: u32) -> Rgba {
    rgb(hex)
}

/// The semantic colour of a session row. Idle is green only while it carries
/// an unread finished result; after the result has been seen, idle returns to
/// the neutral tone. Resolved by the caller, so the row model holds no colour.
fn session_status_tone(status: SessionStatus, finished_unread: bool) -> theme::Tone {
    match status {
        SessionStatus::Starting | SessionStatus::Unknown => theme::Tone::Muted,
        SessionStatus::Working => theme::Tone::Warn,
        SessionStatus::Thinking => theme::Tone::Warn,
        SessionStatus::Waiting => theme::Tone::Danger,
        SessionStatus::Blocked => theme::Tone::Danger,
        SessionStatus::Idle if finished_unread => theme::Tone::Success,
        SessionStatus::Idle => theme::Tone::Muted,
        SessionStatus::Exited => theme::Tone::Muted,
        SessionStatus::Error => theme::Tone::Danger,
    }
}

fn status_blinks(status: SessionStatus) -> bool {
    matches!(status, SessionStatus::Working)
}

/// A tab aggregates several panes. Red attention outranks yellow working, so
/// a mixed tab is red and must stay steady; only an otherwise actual Work
/// (not Thinking) tab pulses.
fn tab_indicator_blinks(attention: bool, blinking: bool) -> bool {
    blinking && !attention
}

/// True when the side of a file that a generated Git view represents no
/// longer has any changes in the current status.
fn git_side_is_stale(status: &GitStatus, path: &str, staged: bool) -> bool {
    match status.files.iter().find(|file| file.path == path) {
        None => true,
        Some(file) => {
            if staged {
                !file.staged
            } else {
                !file.unstaged
            }
        }
    }
}

/// Pick the most important status among files below a directory. VS Code
/// colors a folder by its contents without printing a per-file letter; a
/// single aggregate letter is the closest compact equivalent here.
fn git_directory_badge<'a>(files: &'a [GitFile], path: &str) -> Option<&'a GitFile> {
    let prefix = format!("{path}/");
    files
        .iter()
        .filter(|file| file.path.starts_with(&prefix))
        .min_by_key(|file| git_label_rank(&file.label))
}

fn git_label_rank(label: &str) -> u8 {
    match label {
        "!" => 0,
        "D" => 1,
        "M" => 2,
        "T" => 3,
        "R" => 4,
        "C" => 5,
        "A" => 6,
        "U" => 7,
        "I" => 8,
        _ => 9,
    }
}

/// The semantic colour of a one-letter Git status. Pure, so it can live in a
/// cached row model; the paint resolves it with `theme.tone(..)`.
fn git_tone(label: &str) -> theme::Tone {
    match label {
        "!" | "D" => theme::Tone::Danger,
        "M" | "T" => theme::Tone::Warn,
        "R" | "C" => theme::Tone::Info,
        "A" => theme::Tone::Accent,
        "U" => theme::Tone::Success,
        _ => theme::Tone::Muted,
    }
}

fn snapshot_space(layout: &Layout, panes: &HashMap<String, PaneRuntime>) -> StoredSpace {
    let panes = panes
        .iter()
        .map(|(id, pane)| {
            (
                id.clone(),
                StoredPane {
                    title: pane.title.clone(),
                    local: pane.kind == SessionKind::Local,
                    // A remote pane has no local process cwd; the SSH agent
                    // probe reports the interactive shell's directory. Store
                    // it so a restored pane starts where the user left it.
                    cwd: if pane.ssh_control.is_some() {
                        pane.session.current_dir()
                    } else {
                        pane.cwd.clone()
                    },
                    program: pane.program.clone(),
                    args: pane.args.clone(),
                    ssh: pane.ssh_control.as_ref().and_then(|control| {
                        let config = control.config();
                        let SshAuth::Key { path, .. } = &config.auth else {
                            return None;
                        };
                        Some(StoredSsh {
                            host: config.host.clone(),
                            port: config.port,
                            user: config.user.clone(),
                            key_path: path.clone(),
                            accept_unknown_host_key: config.accept_unknown_host_key,
                        })
                    }),
                },
            )
        })
        .collect();
    StoredSpace {
        layout: layout.clone(),
        panes,
    }
}

fn load_layout_store(state_path: &Path) -> LayoutStore {
    let path = storage::layouts(state_path);
    let Ok(text) = std::fs::read_to_string(path) else {
        return LayoutStore::default();
    };
    serde_json::from_str(&text).unwrap_or_default()
}

/// Write through the shared atomic helper: a per-write temp name (two windows
/// must not collide) and a rename straight over the target (a crash must not
/// leave the store missing). See `cob-persist`.
fn write_atomic(path: &Path, text: &str) -> Result<(), String> {
    cob_persist::write_atomic(path, text.as_bytes()).map_err(|error| error.to_string())
}

fn save_layout_store(state_path: &Path, store: &LayoutStore) -> Result<(), String> {
    let mut store = store.clone();
    store.version = 1;
    let text = serde_json::to_string_pretty(&store).map_err(|error| error.to_string())?;
    write_atomic(&storage::layouts(state_path), &text)
}

fn load_workspace_states(path: &Path) -> WorkspaceStateStore {
    let Ok(text) = std::fs::read_to_string(path) else {
        return WorkspaceStateStore::default();
    };
    serde_json::from_str(&text).unwrap_or_default()
}

fn save_workspace_states(path: &Path, store: &WorkspaceStateStore) -> Result<(), String> {
    let mut store = store.clone();
    store.version = 1;
    let text = serde_json::to_string_pretty(&store).map_err(|error| error.to_string())?;
    write_atomic(path, &text)
}

pub(crate) fn default_state_path() -> PathBuf {
    app_state_path()
}

/// Last window mode, read by the launch path before any window exists.
pub(crate) fn load_last_session(state_path: &Path) -> Option<LastSession> {
    let path = storage::last_session(state_path);
    let text = std::fs::read_to_string(path).ok()?;
    serde_json::from_str(&text).ok()
}

fn save_last_session(state_path: &Path, session: &LastSession) {
    let path = storage::last_session(state_path);
    let Ok(text) = serde_json::to_string_pretty(session) else {
        return;
    };
    if let Err(error) = write_atomic(&path, &text) {
        log::warn!("could not save the last session: {error}");
    }
}

fn app_state_path() -> PathBuf {
    storage::state_path()
}

fn display_path(path: &Path) -> String {
    let text = path.display().to_string();
    // `\\?\UNC\server\share` is the extended-length spelling of a UNC path;
    // dropping only the `\\?\` leaves a meaningless relative-looking
    // `UNC\server\share`. Restore the `\\server\share` form instead.
    if let Some(rest) = text.strip_prefix(r"\\?\UNC\") {
        return format!(r"\\{rest}");
    }
    if let Some(rest) = text.strip_prefix(r"\\?\") {
        return rest.to_string();
    }
    text
}

/// Quote one argument for a remote POSIX shell. Kept as a short local name;
/// the rule itself lives in `cob-session` so the shell integration scripts and
/// every `git -C`/grep command built here cannot drift apart.
fn shq(value: &str) -> String {
    cob_session::posix_quote(value)
}

/// Whether `git show <rev>:<path>` failed only because the path does not exist
/// on that side of the diff (a newly added or deleted file).
fn remote_show_missing(stderr: &str) -> bool {
    stderr.contains("does not exist")
        || stderr.contains("exists on disk, but not in")
        || stderr.contains("unknown revision")
        || stderr.contains("not in the working tree")
}

fn format_shortcut(keystroke: &gpui::Keystroke) -> String {
    let mut parts = Vec::new();
    if keystroke.modifiers.control || keystroke.modifiers.platform {
        parts.push("Ctrl".to_string());
    }
    if keystroke.modifiers.alt {
        parts.push("Alt".to_string());
    }
    if keystroke.modifiers.shift {
        parts.push("Shift".to_string());
    }
    // A space character would make the chord look like a prefix chord
    // ("Ctrl+B c"), which the dispatcher skips, so Ctrl+Space could never
    // fire. Use the key name instead.
    let key = if keystroke.key.eq_ignore_ascii_case("space") {
        "SPACE"
    } else {
        keystroke
            .key_char
            .as_deref()
            .filter(|text| text.chars().count() == 1)
            .unwrap_or(keystroke.key.as_str())
    };
    parts.push(key.to_uppercase());
    parts.join("+")
}

/// Chords a readline-style shell interprets as line editing. Ctrl+Space sets
/// the mark; Ctrl+A..Z cover beginning/end of line, kill/yank and history.
fn is_readline_control_key(key: &str) -> bool {
    key == "space" || (key.len() == 1 && key.as_bytes()[0].is_ascii_alphabetic())
}

/// `Ctrl+V` in Settings represents Cmd+V on macOS for the default paste
/// action. The physical Control chord remains quoted-insert in the shell.
fn terminal_shortcut_applies(action: &str, keystroke: &gpui::Keystroke) -> bool {
    if action != "terminal_paste" || !cfg!(target_os = "macos") {
        return true;
    }
    !(keystroke.modifiers.control
        && !keystroke.modifiers.platform
        && !keystroke.modifiers.shift
        && !keystroke.modifiers.alt)
}

/// Where a fresh local shell starts: the active workspace, then the directory
/// the pane was created with, then home. Kept separate from
/// [`CobDeckApp::shell_cwd`] so the precedence can be tested without a window.
fn preferred_shell_cwd(
    workspace_root: Option<PathBuf>,
    pane_cwd: Option<PathBuf>,
    home_dir: Option<PathBuf>,
) -> Option<PathBuf> {
    workspace_root.or(pane_cwd).or(home_dir)
}

fn chord_matches(chord: &str, keystroke: &gpui::Keystroke) -> bool {
    let mut ctrl = false;
    let mut shift = false;
    let mut alt = false;
    let mut key = "";
    for part in chord.split('+') {
        match part.to_ascii_lowercase().as_str() {
            "ctrl" | "control" | "cmd" | "command" | "meta" => ctrl = true,
            "shift" => shift = true,
            "alt" | "option" => alt = true,
            _ => key = part,
        }
    }
    if ctrl != (keystroke.modifiers.control || keystroke.modifiers.platform)
        || shift != keystroke.modifiers.shift
        || alt != keystroke.modifiers.alt
    {
        return false;
    }
    let key = key.to_ascii_lowercase();
    let typed = keystroke.key.to_ascii_lowercase();
    let character = keystroke
        .key_char
        .as_deref()
        .map(str::to_ascii_lowercase)
        .unwrap_or_default();
    key == typed || key == character
}

fn parent_path(path: &str) -> String {
    path.rsplit_once('/')
        .map(|(parent, _)| parent.to_string())
        .unwrap_or_default()
}

/// New path for an open editor after renaming `from` to `to`. Renaming a
/// directory also moves the paths of every file open below it.

fn renamed_path(path: &str, from: &str, to: &str) -> Option<String> {
    if path == from {
        return Some(to.to_string());
    }
    path.strip_prefix(from)
        .filter(|rest| rest.starts_with('/'))
        .map(|rest| format!("{to}{rest}"))
}

/// Whether `path` is `parent` itself or one of its descendants.
fn path_is_under(path: &str, parent: &str) -> bool {
    path == parent
        || path
            .strip_prefix(parent)
            .is_some_and(|rest| rest.starts_with('/'))
}

/// Delete targets from a multi-row FILES selection. Deleting a selected
/// folder already removes everything under it, so a selected descendant is
/// dropped instead of being deleted a second time and failing.
fn top_level_delete_targets(paths: &[String]) -> Vec<String> {
    let mut targets: Vec<String> = paths
        .iter()
        .filter(|path| {
            !paths
                .iter()
                .any(|other| other != *path && path_is_under(path, other))
        })
        .cloned()
        .collect();
    targets.sort();
    targets
}

/// Folder a new inline entry belongs to: inside the selected folder, or beside
/// the selected file. An empty selection creates at the workspace root.
fn inline_new_parent(selected: &str, selected_is_dir: bool) -> String {
    if selected.is_empty() {
        String::new()
    } else if selected_is_dir {
        selected.to_string()
    } else {
        parent_path(selected)
    }
}

/// Indent a new inline row as a child of `parent`. Component count equals the
/// row depth because explorer paths are workspace-relative and normalized.
fn inline_parent_depth(parent: &str) -> usize {
    parent.split('/').filter(|part| !part.is_empty()).count()
}

fn collect_watch_event(result: notify::Result<notify::Event>, paths: &mut Vec<PathBuf>) {
    if let Ok(event) = result
        && !matches!(event.kind, notify::EventKind::Access(_))
    {
        paths.extend(event.paths);
    }
}

/// Directories whose watcher events never reach the UI or the open editors.
///
/// Checked by the watcher thread on `Path` components, before an ignored entry
/// pays for the lossy string conversion a build storm would repeat thousands
/// of times. A root-level `.git` still raises the GIT refresh flag there.
const WATCH_IGNORED_DIRS: &[&str] = &[
    ".git",
    ".hg",
    ".svn",
    "node_modules",
    "target",
    "dist",
    "build",
    ".next",
    ".venv",
    "venv",
    "__pycache__",
];

/// Replace `range` in the editor buffer with `text`.
///
/// `record_history` controls whether an undo snapshot is pushed. IME
/// composition updates pass `false`: Windows reports every intermediate
/// pinyin string through `replace_and_mark_text_in_range`, and the snapshot
/// taken when the composition started already restores the whole word. Making
/// each update a step of its own is what turned Ctrl+Z into "letters first,
/// then character by character".
fn replace_editor_text(
    file: &mut OpenFile,
    range: Range<usize>,
    text: &str,
    record_history: bool,
) -> Range<usize> {
    let start = editor_floor_char_boundary(&file.text, range.start);
    let end = editor_floor_char_boundary(&file.text, range.end).max(start);
    if record_history {
        push_undo(file);
    }
    file.text.replace_range(start..end, text);
    file.cursor = start + text.len();
    file.selection_anchor = None;
    file.error = None;
    file.touch();
    file.tab_preview = false;
    // A composition that commits nothing (cancelled candidate, empty result)
    // must not leave its start snapshot behind: Ctrl+Z would appear to do
    // nothing until the stale entry was consumed.
    if !record_history
        && file
            .undo
            .last()
            .is_some_and(|(snapshot, _)| snapshot == &file.text)
    {
        file.undo.pop();
    }
    start..file.cursor
}

fn push_undo(file: &mut OpenFile) {
    let snapshot = (file.text.clone(), file.cursor);
    if file.undo.last() != Some(&snapshot) {
        file.undo.push(snapshot);
        if file.undo.len() > 100 {
            file.undo.remove(0);
        }
    }
    file.redo.clear();
}

fn undo_edit(file: &mut OpenFile) {
    let Some((text, cursor)) = file.undo.pop() else {
        return;
    };
    file.redo.push((file.text.clone(), file.cursor));
    file.text = text;
    file.cursor = editor_floor_char_boundary(&file.text, cursor);
    file.selection_anchor = None;
    file.error = None;
    file.touch();
}

fn redo_edit(file: &mut OpenFile) {
    let Some((text, cursor)) = file.redo.pop() else {
        return;
    };
    file.undo.push((file.text.clone(), file.cursor));
    file.text = text;
    file.cursor = editor_floor_char_boundary(&file.text, cursor);
    file.selection_anchor = None;
    file.error = None;
    file.touch();
}

/// Convert a zero-based line and character column into a byte offset, clamping
/// both to what the buffer actually contains.
fn line_column_offset(text: &str, line: usize, column: usize) -> usize {
    let mut offset = 0;
    for (index, segment) in text.split('\n').enumerate() {
        if index == line {
            let within: usize = segment.chars().take(column).map(char::len_utf8).sum();
            return offset + within;
        }
        offset += segment.len() + 1;
    }
    text.len()
}

/// Zero-based line under `y` in editor-body coordinates (scroll offset already
/// applied). The virtual list's padding is above the first row, so it is
/// removed before dividing by the painted row height.
fn editor_line_at_y(y: f32, line_height: f32, padding: f32) -> usize {
    if line_height <= 0.0 {
        return 0;
    }
    ((y - padding).max(0.0) / line_height).floor() as usize
}

/// Cells one character occupies in the editor's cell grid. East Asian wide and
/// fullwidth characters take two cells (the code font advances them twice a
/// Latin glyph) and everything else one, so the caret lands where the glyphs
/// were actually painted. A literal tab is one cell: the editor does not
/// expand tabs, it shapes them as a single advance like any other character.
fn editor_char_cells(ch: char) -> usize {
    match ch as u32 {
        // East Asian Wide / Fullwidth, as a terminal cell grid counts them:
        // Hangul Jamo and syllables, CJK radicals, symbols and punctuation,
        // ideographs, Yi, fullwidth forms and the emoji planes.
        0x1100..=0x115F
        | 0x2E80..=0x303E
        | 0x3041..=0x33FF
        | 0x3400..=0x4DBF
        | 0x4E00..=0x9FFF
        | 0xA000..=0xA4CF
        | 0xA960..=0xA97F
        | 0xAC00..=0xD7A3
        | 0xF900..=0xFAFF
        | 0xFE10..=0xFE19
        | 0xFE30..=0xFE6F
        | 0xFF00..=0xFF60
        | 0xFFE0..=0xFFE6
        | 0x1F300..=0x1F64F
        | 0x1F900..=0x1F9FF
        | 0x20000..=0x2FFFD
        | 0x30000..=0x3FFFD => 2,
        _ => 1,
    }
}

/// Grid cells covered by `text`. The caret overlay is placed with this and the
/// click mapping counts the same cells, so the two cannot drift apart.
fn editor_cell_width(text: &str) -> usize {
    text.chars().map(editor_char_cells).sum()
}

/// Character column of the caret nearest to `text_x`, where `text_x` is the
/// horizontal offset inside the text area (padding and gutter already
/// removed). Each character owns the cells it paints and a click picks the
/// boundary nearer to it, so clicking either half of a glyph puts the caret on
/// that side. Past the end of the line the caret goes after the last character.
fn editor_column_at_x(line: &str, text_x: f32, char_width: f32) -> usize {
    if char_width <= 0.0 || text_x <= 0.0 {
        return 0;
    }
    let mut cell = 0.0_f32;
    for (column, ch) in line.chars().enumerate() {
        let width = editor_char_cells(ch) as f32 * char_width;
        if text_x < cell + width * 0.5 {
            return column;
        }
        cell += width;
    }
    line.chars().count()
}

/// The virtual list paints with its measured, pixel-snapped row height. The
/// editor's configured line height can differ by a small fraction of a pixel
/// at non-integral Windows scale factors; treating that difference as a row
/// height accumulates into several lines after scrolling. Recover the height
/// uniform_list actually used from its content extent.
fn measured_editor_line_height(
    configured: f32,
    content_height: f32,
    line_count: usize,
    padding: f32,
) -> f32 {
    if line_count == 0 {
        return configured;
    }
    let measured = (content_height - padding * 2.0) / line_count as f32;
    if measured.is_finite() && measured >= configured * 0.5 && measured <= configured * 2.0 {
        measured
    } else {
        configured
    }
}

fn move_cursor_line(file: &mut OpenFile, down: bool) {
    let (line, column) = file.cursor_line_column();
    let lines: Vec<&str> = file.text.split('\n').collect();
    let target = if down {
        line + 1
    } else {
        line.saturating_sub(1)
    };
    if target >= lines.len() {
        return;
    }
    let offset: usize = lines.iter().take(target).map(|line| line.len() + 1).sum();
    let column = column.min(lines[target].chars().count());
    let within: usize = lines[target].chars().take(column).map(char::len_utf8).sum();
    file.cursor = offset + within;
}

/// One source for a command's two labels. The palette paints the localized
/// label (through `tr_command`) and filters on both languages, so the lists
/// cannot drift apart.
fn palette_command_labels(command: PaletteCommand) -> (&'static str, &'static str) {
    match command {
        PaletteCommand::NewLocalWindow => ("New local window", "新建本地窗口"),
        PaletteCommand::NewWorkspace => ("New workspace", "新建工作区"),
        PaletteCommand::NewShell => ("New shell", "新建终端"),
        PaletteCommand::SplitRight => ("Split right", "向右分屏"),
        PaletteCommand::SplitDown => ("Split down", "向下分屏"),
        PaletteCommand::ToggleFiles => ("Toggle files", "显示/隐藏文件栏"),
        PaletteCommand::Git => ("Git", "Git 面板"),
        PaletteCommand::ConnectSsh => ("Connect SSH", "连接 SSH"),
        PaletteCommand::RefreshAgents => ("Refresh agents", "刷新 Agent"),
        PaletteCommand::ExplainAgent => ("Explain agent state", "解释 Agent 状态"),
        PaletteCommand::Settings => ("Settings", "设置"),
    }
}

fn palette_commands(query: &str) -> Vec<PaletteItem> {
    let query = query.to_ascii_lowercase();
    let commands = [
        (
            PaletteCommand::NewLocalWindow,
            "open a separate local window",
        ),
        (PaletteCommand::NewWorkspace, "open a folder as a workspace"),
        (PaletteCommand::NewShell, "open a local shell tab"),
        (PaletteCommand::SplitRight, "split the active pane"),
        (PaletteCommand::SplitDown, "split the active pane"),
        (PaletteCommand::ToggleFiles, "show or hide the right dock"),
        (PaletteCommand::Git, "open the git panel"),
        (PaletteCommand::ConnectSsh, "open the SSH form"),
        (PaletteCommand::RefreshAgents, "rescan PATH"),
        (
            PaletteCommand::ExplainAgent,
            "why the active pane has its status",
        ),
        (PaletteCommand::Settings, "language, agents, shortcuts"),
    ];
    commands
        .into_iter()
        .filter(|(command, detail)| {
            if query.is_empty() {
                return true;
            }
            // The row paints the localized label, so a query in either
            // language must find it; the detail is matched as painted.
            let (en, zh) = palette_command_labels(*command);
            en.to_ascii_lowercase().contains(&query)
                || zh.contains(&query)
                || detail.to_ascii_lowercase().contains(&query)
        })
        .map(|(command, detail)| {
            let (en, _) = palette_command_labels(command);
            PaletteItem::Command {
                command,
                label: en.to_string(),
                detail: detail.to_string(),
            }
        })
        .collect()
}

fn parse_hex_color(value: &str) -> Option<u32> {
    let hex = value.strip_prefix('#')?;
    // Byte slicing below is only safe for ASCII; a multi-byte colour value
    // used to panic the settings UI.
    if !hex.is_ascii() {
        return None;
    }
    let expanded = match hex.len() {
        3 => format!("{0}{0}{1}{1}{2}{2}", &hex[0..1], &hex[1..2], &hex[2..3]),
        6 | 8 => hex[..6].to_string(),
        _ => return None,
    };
    u32::from_str_radix(&expanded, 16).ok()
}

fn field_label_string(
    theme: &theme::ThemeSnapshot,
    text: impl Into<SharedString>,
) -> impl IntoElement {
    let text: SharedString = text.into();
    div().text_xs().text_color(rgba(theme.faint)).child(text)
}

fn seg_button(
    theme: &theme::ThemeSnapshot,
    label: impl Into<SharedString>,
    active: bool,
    on_click: impl Fn(&gpui::ClickEvent, &mut Window, &mut gpui::App) + 'static,
) -> impl IntoElement {
    let label: SharedString = label.into();
    kit::button(
        div()
            .id(label.clone())
            .text_color(rgba(if active { theme.accent } else { theme.muted })),
        theme,
        if active {
            kit::ButtonKind::Primary
        } else {
            kit::ButtonKind::Secondary
        },
        kit::ButtonSize::Compact,
    )
    // The segmented auth switch sits directly above the form's inputs, so it
    // takes the field radius rather than the compact button radius; otherwise
    // the switch reads as a different control class from the fields around it.
    .rounded(px(theme.metrics().radius_md))
    .on_click(on_click)
    .child(label)
}

fn stepper_button(
    theme: &theme::ThemeSnapshot,
    id: &'static str,
    label: &'static str,
    on_click: impl Fn(&gpui::ClickEvent, &mut Window, &mut gpui::App) + 'static,
) -> impl IntoElement {
    kit::icon_button(
        div()
            .id(id)
            .px_3()
            .py_1()
            .rounded(px(theme.metrics().radius_md))
            .text_sm()
            .text_color(rgba(theme.muted)),
        theme,
    )
    .on_click(on_click)
    .child(label)
}

/// Remote servers are entered as `root` unless the user picks a saved profile
/// or edits the field. The local Windows account name is almost never valid on
/// a Linux host and only causes failed connections.
fn default_user() -> String {
    "root".to_string()
}

fn default_key_path() -> PathBuf {
    dirs::home_dir()
        .unwrap_or_else(|| PathBuf::from("."))
        .join(".ssh")
        .join("id_ed25519")
}

fn expand_tilde(raw: &str) -> PathBuf {
    if let Some(rest) = raw.strip_prefix("~/").or_else(|| raw.strip_prefix("~\\")) {
        if let Some(home) = dirs::home_dir() {
            return home.join(rest);
        }
    }
    PathBuf::from(raw)
}

fn local_shell_kind() -> ShellKind {
    if cfg!(windows) {
        ShellKind::PowerShell
    } else {
        ShellKind::Posix
    }
}

fn shell_kind_for(ssh: bool) -> ShellKind {
    if ssh {
        ShellKind::Posix
    } else {
        local_shell_kind()
    }
}

/// Shell-ready text for paths dropped on a terminal: absolute, quoted, and
/// separated so the user can keep typing after the last one.
fn dropped_path_line(paths: &[String], root: &str, remote: bool, shell: ShellKind) -> String {
    let mut line = String::new();
    for path in paths {
        let absolute = if remote {
            if root.is_empty() {
                path.clone()
            } else {
                format!(
                    "{}/{}",
                    root.trim_end_matches('/'),
                    path.trim_start_matches('/')
                )
            }
        } else {
            Path::new(root).join(path).to_string_lossy().into_owned()
        };
        if !line.is_empty() {
            line.push(' ');
        }
        line.push_str(&cob_agent::quote_shell_token(&absolute, shell));
    }
    if !line.is_empty() {
        line.push(' ');
    }
    line
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Only scrim-backed dialogs may replace the shell with a placeholder.
    /// Menus and the inline rename float over live content and must keep it.
    #[test]
    fn only_scrim_backed_surfaces_cover_the_shell() {
        for owner in [
            KeyboardOwner::Layout,
            KeyboardOwner::ContextMenu,
            KeyboardOwner::SettingsDropdown,
            KeyboardOwner::BranchInput,
            KeyboardOwner::InlineFileEdit,
        ] {
            assert!(!owner.covers_window(), "{owner:?} floats over content");
        }
        for owner in [
            KeyboardOwner::Settings,
            KeyboardOwner::Palette,
            KeyboardOwner::SshForm,
            KeyboardOwner::WorkspaceInput,
            KeyboardOwner::AppCloseConfirm,
            KeyboardOwner::TerminalCloseConfirm,
        ] {
            assert!(
                owner.covers_window(),
                "{owner:?} paints a full-window scrim"
            );
        }
    }

    /// Recording a shortcut is a sub-state of the Settings dialog, not a
    /// modal of its own. A recorder left alive after the dialog closed used to
    /// keep `KeyboardOwner::ShortcutRecording`, which claims a full-window
    /// scrim and therefore hid the whole shell on a software renderer: the
    /// window painted empty and looked crashed. Guard both ends of the
    /// invariant — the owner is gated on the dialog, and closing the dialog
    /// drops the recorder.
    #[test]
    fn shortcut_recording_only_owns_the_keyboard_while_settings_is_open() {
        let panes = include_str!("app/panes.rs");
        assert!(
            panes.contains("shortcut_recording: self.show_settings"),
            "the recorder must not be a keyboard owner without its dialog"
        );
        let settings = include_str!("app/settings.rs");
        let close = settings
            .split_once("pub(super) fn close_settings")
            .expect("close_settings is present")
            .1
            .split_once("\n    }\n")
            .expect("close_settings has an end")
            .0;
        assert!(
            close.contains("self.recording_shortcut = None;"),
            "closing Settings must end shortcut recording"
        );
        // A covering dialog on a software renderer hides the focused pane, so
        // the dialog must own a focusable node itself or GPUI cannot build a
        // key path (Esc, the settings chord and shortcut recording all drop).
        assert!(
            settings.contains(".track_focus(&self.settings_focus)"),
            "the settings card must be the dialog's focus node"
        );
        let open = settings
            .split_once("pub(super) fn open_settings")
            .expect("open_settings is present")
            .1
            .split_once("\n    }\n")
            .expect("open_settings has an end")
            .0;
        assert!(
            open.contains("window.focus(&self.settings_focus"),
            "opening Settings must focus the card"
        );
        assert!(
            close.contains("self.focus_active(window, cx);"),
            "closing Settings must hand focus back to the shell"
        );
    }

    /// The root render composes the three column entities; it must not also
    /// walk the sidebar, tabs, panes or dock lists itself. Keeping this as a
    /// source-level guard catches a future edit that restores the monolithic
    /// render path without changing the view types.
    #[test]
    fn root_render_composes_column_entities_instead_of_panel_bodies() {
        let source = include_str!("app.rs");
        let render = source
            .split_once("impl Render for CobDeckApp")
            .expect("the root Render impl is present")
            .1
            .split_once("\nfn logical_window_size")
            .expect("the root Render impl has an end")
            .0;
        for direct in [
            ".render_files(",
            ".render_search(",
            ".render_git(",
            ".sidebar(",
            ".tab_bar(",
            ".render_dock(",
        ] {
            assert!(
                !render.contains(direct),
                "root render still builds a column body through {direct}"
            );
        }
        for entity in [
            "self.columns.workspace.clone()",
            "self.columns.terminal.clone()",
            "self.columns.dock.clone()",
        ] {
            assert!(
                render.contains(entity),
                "root render does not compose {entity}"
            );
        }
    }

    /// The palette row is painted with the localized label, so a Chinese query
    /// must find the commands just like an English one.
    #[test]
    fn new_workspace_command_is_searchable_in_both_languages() {
        let finds = |query: &str| {
            palette_commands(query).into_iter().any(|item| {
                matches!(
                    item,
                    PaletteItem::Command {
                        command: PaletteCommand::NewWorkspace,
                        ..
                    }
                )
            })
        };
        assert!(finds(""), "commands are listed before anything is typed");
        assert!(finds("workspace"), "the English label matches");
        assert!(finds("工作区"), "the Chinese label matches");
        assert!(finds("新建工作区"));
        assert!(!finds("ssh"), "an unrelated query filters it out");
    }

    /// Element ids must be unique per interactive element: two rows (or two
    /// actions of one row) that share an id share their hover and pressed
    /// state. The GIT row builds its ids from the section, so the staging and
    /// unstaging ids have to differ for the same path.
    #[test]
    fn git_row_ids_are_unique_per_section_and_action() {
        let path = "crates/cob-term-core/src/grid.rs";
        let changes = GitRowIds::new(ScmSectionKind::Changes, path);
        let staged = GitRowIds::new(ScmSectionKind::Staged, path);
        let merge = GitRowIds::new(ScmSectionKind::Merge, path);

        let mut ids = vec![
            changes.path.as_ref(),
            changes.row.as_ref(),
            changes.badge.as_ref(),
            changes.primary.as_ref(),
            changes.discard.as_ref(),
            staged.row.as_ref(),
            staged.badge.as_ref(),
            staged.primary.as_ref(),
            staged.discard.as_ref(),
            merge.row.as_ref(),
            merge.badge.as_ref(),
            merge.primary.as_ref(),
        ];
        ids.push(merge.ours.as_deref().expect("merge rows resolve conflicts"));
        ids.push(
            merge
                .theirs
                .as_deref()
                .expect("merge rows resolve conflicts"),
        );
        assert_eq!(
            changes.row.as_ref(),
            "git-workingTree-crates/cob-term-core/src/grid.rs"
        );
        assert_eq!(
            changes.primary.as_ref(),
            "git-stage-workingTree-crates/cob-term-core/src/grid.rs"
        );
        assert_eq!(
            staged.primary.as_ref(),
            "git-unstage-crates/cob-term-core/src/grid.rs"
        );
        assert_eq!(
            changes.badge.as_ref(),
            "git-status-workingTree-crates/cob-term-core/src/grid.rs"
        );
        assert!(changes.ours.is_none() && staged.ours.is_none());
        let mut seen = std::collections::HashSet::new();
        for id in ids {
            assert!(seen.insert(id), "{id} is used by two elements");
        }
    }

    /// The motion gate uses the nearest-rank P95, not the average: one slow
    /// frame in twenty must not decide, and the maximum must not either.
    #[test]
    fn the_frame_gate_uses_the_nearest_rank_p95() {
        let mut samples = VecDeque::new();
        for _ in 0..95 {
            samples.push_back(Duration::from_millis(2));
        }
        for _ in 0..5 {
            samples.push_back(Duration::from_millis(30));
        }
        assert_eq!(frame_p95(&samples), Duration::from_millis(2));

        // A twentieth of slow frames is exactly the boundary the gate should
        // see; fill the top 5% with the slow value.
        let mut boundary = VecDeque::new();
        for _ in 0..95 {
            boundary.push_back(Duration::from_millis(2));
        }
        for _ in 0..5 {
            boundary.push_back(Duration::from_millis(30));
        }
        boundary.pop_front();
        boundary.push_back(Duration::from_millis(30));
        assert!(frame_p95(&boundary) >= Duration::from_millis(30));
    }

    /// Interaction styling (hover, pointer cursor, selected backgrounds) must
    /// live in `ui/kit/` (and the pre-existing `ui/text_field.rs` /
    /// `ui/terminal*.rs`), never in a feature module. A feature that needs a
    /// new hover or selection look extends the kit instead of hand-rolling it,
    /// which is what keeps FILES/GIT/SEARCH/connections rows consistent.
    ///
    /// The needles are built at runtime so this scan does not flag its own
    /// source text.
    #[test]
    fn interaction_styling_lives_in_kit() {
        let needles = [
            format!(".{}(", "hover"),
            format!("cursor_{}", "pointer()"),
            format!("{}::selected", "theme"),
        ];

        fn collect(dir: &std::path::Path, out: &mut Vec<std::path::PathBuf>) {
            for entry in std::fs::read_dir(dir).expect("read app source directory") {
                let path = entry.expect("read directory entry").path();
                if path.is_dir() {
                    collect(&path, out);
                } else if path.extension().and_then(|ext| ext.to_str()) == Some("rs") {
                    out.push(path);
                }
            }
        }

        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
        let mut files = vec![root.join("app.rs")];
        collect(&root.join("app"), &mut files);

        let mut offenders = Vec::new();
        for path in &files {
            let source = std::fs::read_to_string(path).expect("read app source file");
            for (number, line) in source.lines().enumerate() {
                if needles.iter().any(|needle| line.contains(needle)) {
                    offenders.push(format!("{}:{}", path.display(), number + 1));
                }
            }
        }

        assert!(
            offenders.is_empty(),
            "interaction styling outside ui/kit: {offenders:?}"
        );
    }

    /// A workspace switch replaces the tree. Every freshly reset tree reports
    /// the same explorer revision, so the FILES row model can only tell two
    /// workspaces apart by the backend root: without it, switching back to an
    /// earlier workspace repainted that workspace's rows from the previous
    /// workspace's cache (FILES kept showing `scripts` until a manual refresh
    /// bumped the revision). The generation must also keep counting up, or a
    /// listing dispatched for the previous workspace passes its staleness
    /// check when it arrives.
    #[test]
    fn a_reset_tree_takes_the_new_root_and_never_reuses_a_generation() {
        let mut tree = TreeState {
            generation: 4,
            ..TreeState::default()
        };
        tree.explorer.set_nodes(vec![explorer_node(Entry {
            name: "scripts".to_string(),
            path: "scripts".to_string(),
            abs_path: PathBuf::from("C:/ws/scripts"),
            kind: EntryKind::Dir,
            size: None,
            mtime: None,
            has_children: true,
        })]);
        assert!(!tree.explorer.is_empty());

        tree.reset(Some("C:/ws".to_string()));
        assert!(
            tree.explorer.is_empty(),
            "the previous workspace's rows must not survive the switch"
        );
        assert_eq!(tree.root.as_deref(), Some("C:/ws"));
        assert!(
            tree.generation > 4,
            "a listing from the previous workspace must not match the new tree"
        );

        let mut other = TreeState::default();
        other.reset(Some("C:/ws/scripts".to_string()));
        assert_eq!(
            tree.explorer.revision(),
            other.explorer.revision(),
            "the explorer revision restarts with every workspace"
        );
        assert_ne!(tree.root, other.root, "only the root separates the trees");
    }

    /// The remote file backend is workspace-scoped. Only the accessor
    /// (`app/panes.rs`) and the installer (`app/remote.rs`) may touch a pane's
    /// `remote_fs`; a feature module that reads the field directly brings back
    /// the bug where a split whose shell was still connecting blanked
    /// FILES/SEARCH/GIT for the whole SSH handshake.
    #[test]
    fn pane_remote_fs_is_read_only_through_the_workspace_accessor() {
        // The needle is built at runtime so this scan does not flag its own
        // source text. `remote_fs_error` / `remote_fs_pending` are different
        // fields, so the field name must end at a non-identifier character.
        let needle = format!(".{}", "remote_fs");
        let reads_pane_field = |line: &str| {
            line.match_indices(&needle).any(|(index, _)| {
                let rest = &line[index + needle.len()..];
                !rest.starts_with(|c: char| c.is_alphanumeric() || c == '_')
            })
        };
        let allowed = ["app/panes.rs", "app/remote.rs"];

        fn collect(dir: &std::path::Path, out: &mut Vec<std::path::PathBuf>) {
            for entry in std::fs::read_dir(dir).expect("read app source directory") {
                let path = entry.expect("read directory entry").path();
                if path.is_dir() {
                    collect(&path, out);
                } else if path.extension().and_then(|ext| ext.to_str()) == Some("rs") {
                    out.push(path);
                }
            }
        }

        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
        let mut files = vec![root.join("app.rs")];
        collect(&root.join("app"), &mut files);

        let mut offenders = Vec::new();
        for path in &files {
            let relative = path
                .strip_prefix(&root)
                .unwrap_or(path)
                .to_string_lossy()
                .replace('\\', "/");
            if allowed.contains(&relative.as_str()) {
                continue;
            }
            let source = std::fs::read_to_string(path).expect("read app source file");
            for (number, line) in source.lines().enumerate() {
                if reads_pane_field(line) {
                    offenders.push(format!("{}:{}", path.display(), number + 1));
                }
            }
        }

        assert!(
            offenders.is_empty(),
            "a pane's remote_fs outside the workspace accessor: {offenders:?}"
        );
    }

    #[test]
    fn extended_length_paths_display_without_the_prefix() {
        assert_eq!(display_path(Path::new(r"\\?\C:\work\cob")), r"C:\work\cob");
        // A UNC share keeps its double backslash; dropping only `\\?\` would
        // turn it into a relative-looking `UNC\server\share`.
        assert_eq!(
            display_path(Path::new(r"\\?\UNC\server\share\file.txt")),
            r"\\server\share\file.txt"
        );
        assert_eq!(
            display_path(Path::new(r"\\server\share")),
            r"\\server\share"
        );
    }

    #[test]
    fn last_session_roundtrips_and_bad_files_fall_back_to_local() {
        let dir = std::env::temp_dir().join(format!("cobdeck-last-session-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let state_path = dir.join("state.json");

        assert_eq!(load_last_session(&state_path), None);
        save_last_session(&state_path, &LastSession::Local);
        assert_eq!(load_last_session(&state_path), Some(LastSession::Local));

        let remote = LastSession::Remote {
            user: "root".into(),
            host: "example.com".into(),
            port: 2222,
            hosts: vec![HostRef {
                user: "root".into(),
                host: "example.com".into(),
                port: 2222,
            }],
        };
        save_last_session(&state_path, &remote);
        assert_eq!(load_last_session(&state_path), Some(remote));

        // A v1 file has no `hosts` list; it still restores its single host.
        std::fs::write(
            state_path.with_file_name("last-session.json"),
            br#"{"kind":"remote","user":"root","host":"example.com","port":22}"#,
        )
        .unwrap();
        assert_eq!(
            load_last_session(&state_path),
            Some(LastSession::Remote {
                user: "root".into(),
                host: "example.com".into(),
                port: 22,
                hosts: Vec::new(),
            })
        );

        std::fs::write(state_path.with_file_name("last-session.json"), b"{not json").unwrap();
        assert_eq!(load_last_session(&state_path), None);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn layouts_and_open_editors_roundtrip_through_the_state_files() {
        let dir =
            std::env::temp_dir().join(format!("cobdeck-state-roundtrip-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let state_path = dir.join("state.json");

        let mut layout = Layout::new();
        let mut tab = TabLayout::new("t1", "shell", "p1");
        tab.root = Some(PaneNode::Split {
            split_id: "s1".to_string(),
            direction: SplitDirection::Row,
            ratio: 0.35,
            first: Box::new(PaneNode::leaf("p1")),
            second: Box::new(PaneNode::leaf("p2")),
        });
        tab.active_pane = Some("p2".to_string());
        layout.add_tab(tab);
        layout.add_tab(TabLayout::new("t2", "build", "p3"));
        layout.active_tab = Some("t2".to_string());

        let space = StoredSpace {
            layout: layout.clone(),
            panes: HashMap::from([
                (
                    "p1".to_string(),
                    StoredPane {
                        title: "shell".to_string(),
                        local: true,
                        cwd: Some(PathBuf::from("D:/work")),
                        program: None,
                        args: Vec::new(),
                        ssh: None,
                    },
                ),
                (
                    "p3".to_string(),
                    StoredPane {
                        title: "dev@host".to_string(),
                        local: false,
                        cwd: None,
                        program: Some("bash".to_string()),
                        args: vec!["-l".to_string()],
                        ssh: Some(StoredSsh {
                            host: "host".to_string(),
                            port: 2222,
                            user: "dev".to_string(),
                            key_path: PathBuf::from("C:/keys/id_ed25519"),
                            accept_unknown_host_key: true,
                        }),
                    },
                ),
            ]),
        };
        let store = LayoutStore {
            version: 0,
            spaces: HashMap::from([("ws".to_string(), space.clone())]),
        };
        save_layout_store(&state_path, &store).unwrap();

        let loaded = load_layout_store(&state_path);
        assert_eq!(loaded.spaces.len(), 1);
        assert_eq!(loaded.spaces["ws"], space);

        // A hand-edited or truncated file falls back to an empty store rather
        // than failing the launch.
        std::fs::write(storage::layouts(&state_path), b"{not json").unwrap();
        assert!(load_layout_store(&state_path).spaces.is_empty());

        // Open editors and their cursors survive the same round trip.
        let workspace_state = WorkspaceStateStore {
            version: 0,
            workspaces: HashMap::from([(
                "ws".to_string(),
                WorkspaceEditorState {
                    open: vec![
                        StoredEditor {
                            path: "src/main.rs".to_string(),
                            remote: false,
                            cursor: 12,
                        },
                        StoredEditor {
                            path: "/srv/app/README.md".to_string(),
                            remote: true,
                            cursor: 0,
                        },
                    ],
                    active: 1,
                },
            )]),
        };
        let workspace_state_path = storage::workspace_state(&state_path);
        save_workspace_states(&workspace_state_path, &workspace_state).unwrap();
        let loaded = load_workspace_states(&workspace_state_path);
        assert_eq!(loaded.workspaces["ws"], workspace_state.workspaces["ws"]);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn ssh_form_starts_with_the_root_user() {
        // Linux servers rarely have the local Windows account name; `root`
        // is the common case and can still be edited per connection.
        assert_eq!(default_user(), "root");
    }

    #[test]
    fn sidebar_shows_agents_but_hides_plain_terminals_by_default() {
        assert!(sidebar_session_visible(false, true));
        assert!(!sidebar_session_visible(false, false));
        assert!(sidebar_session_visible(true, false));
        assert!(sidebar_session_visible(true, true));
    }

    #[test]
    fn saved_session_order_comes_first_and_unknown_rows_keep_layout_order() {
        let session = |pane_id: &str| SidebarSession {
            workspace_id: "ws".into(),
            tab_id: format!("tab-{pane_id}"),
            pane_id: pane_id.into(),
            title: pane_id.into(),
            tab_index: 1,
            status: SessionStatus::Idle,
            finished_unread: false,
            active: false,
            agent_tag: None,
        };
        let mut sessions = vec![session("p4"), session("p2"), session("p1"), session("p3")];
        sort_sidebar_sessions(&mut sessions, &["p3".into(), "p1".into()]);
        assert_eq!(
            sessions
                .iter()
                .map(|session| session.pane_id.as_str())
                .collect::<Vec<_>>(),
            ["p3", "p1", "p4", "p2"]
        );
    }

    #[test]
    fn area_drop_uses_drag_direction_when_the_preview_has_not_landed() {
        assert!(drag_prefers_after(Some(0), Some(2)));
        assert!(!drag_prefers_after(Some(2), Some(0)));
        assert!(!drag_prefers_after(Some(1), Some(1)));
        assert!(!drag_prefers_after(None, Some(0)));
    }

    #[test]
    fn default_tab_titles_are_the_lowest_free_numbers() {
        assert_eq!(next_numbered_title(std::iter::empty::<&str>()), "1");
        assert_eq!(next_numbered_title(["1", "2"].into_iter()), "3");
        assert_eq!(next_numbered_title(["1", "3"].into_iter()), "2");
        assert_eq!(next_numbered_title(["build", "1"].into_iter()), "2");
    }

    #[test]
    fn sidebar_agent_label_prefers_the_session_topic() {
        assert_eq!(
            sidebar_agent_label(
                "Claude Code",
                Some("✳ Counting to 200"),
                "Windows PowerShell"
            ),
            "Counting to 200"
        );
        assert_eq!(
            sidebar_agent_label("Claude Code", Some("◐ Fix the build"), "Windows PowerShell"),
            "Fix the build"
        );
        assert_eq!(
            sidebar_agent_label("Claude Code", Some("⠋ Claude Code"), "Windows PowerShell"),
            "Claude Code"
        );
        assert_eq!(
            sidebar_agent_label(
                "Claude Code",
                Some("Windows PowerShell"),
                "Windows PowerShell"
            ),
            "Claude Code"
        );
        assert_eq!(
            sidebar_agent_label("Claude Code", None, "Windows PowerShell"),
            "Claude Code"
        );
        assert_eq!(
            sidebar_agent_label("Codex", Some("✳ Refactor auth"), "bash"),
            "Refactor auth"
        );
    }

    #[test]
    fn session_topics_lose_the_status_glyph() {
        assert_eq!(
            strip_session_status_glyph("✳ Counting to 200"),
            "Counting to 200"
        );
        assert_eq!(
            strip_session_status_glyph("  ⠋  Claude Code "),
            "Claude Code"
        );
        assert_eq!(strip_session_status_glyph("Plain topic"), "Plain topic");
        assert_eq!(strip_session_status_glyph(""), "");
    }

    #[test]
    fn dropped_remote_paths_are_absolute_and_quoted() {
        let paths = vec!["src/main.rs".to_string()];
        assert_eq!(
            dropped_path_line(&paths, "/home/u/proj/", true, ShellKind::Posix),
            "/home/u/proj/src/main.rs "
        );

        let paths = vec!["src/a b.rs".to_string(), "it's".to_string()];
        assert_eq!(
            dropped_path_line(&paths, "/home/u/proj", true, ShellKind::Posix),
            "'/home/u/proj/src/a b.rs' '/home/u/proj/it'\\''s' "
        );

        assert_eq!(
            dropped_path_line(&[], "/home/u/proj", true, ShellKind::Posix),
            ""
        );

        // A drag without a resolved root still inserts its relative paths.
        assert_eq!(
            dropped_path_line(&paths, "", true, ShellKind::Posix),
            "'src/a b.rs' 'it'\\''s' "
        );
    }

    #[test]
    fn dropped_local_paths_are_absolute_for_the_target_shell() {
        let expected = {
            let absolute = Path::new("root").join("a b.rs");
            format!("'{}' ", absolute.display())
        };
        assert_eq!(
            dropped_path_line(
                &["a b.rs".to_string()],
                "root",
                false,
                ShellKind::PowerShell
            ),
            expected
        );
    }

    #[test]
    fn ssh_panes_use_posix_quoting() {
        assert_eq!(shell_kind_for(true), ShellKind::Posix);
        assert_eq!(shell_kind_for(false), local_shell_kind());
    }

    #[test]
    fn line_column_offset_round_trips_multibyte_text() {
        let text = "alpha\n中文字\n\ntail";
        assert_eq!(line_column_offset(text, 0, 0), 0);
        assert_eq!(line_column_offset(text, 0, 3), 3);
        assert_eq!(line_column_offset(text, 1, 0), 6);
        assert_eq!(line_column_offset(text, 1, 2), 6 + "中文".len());
        assert_eq!(line_column_offset(text, 2, 0), 6 + "中文字".len() + 1);
        assert_eq!(line_column_offset(text, 3, 2), text.len() - 2);
        assert_eq!(line_column_offset(text, 99, 99), text.len());
    }

    /// The two halves of the editor hit test, in the order the view composes
    /// them: row from the vertical offset, column from the cells the painted
    /// line occupies.
    fn editor_hit(x: f32, y: f32, line: &str, line_height: f32) -> (usize, usize) {
        let text_x = (x - EDITOR_PADDING - EDITOR_GUTTER).max(0.0);
        (
            editor_line_at_y(y, line_height, EDITOR_PADDING),
            editor_column_at_x(line, text_x, EDITOR_CHAR_WIDTH),
        )
    }

    #[test]
    fn editor_point_maps_to_the_clicked_character() {
        // First character of the first line (padding + gutter).
        assert_eq!(
            editor_hit(
                EDITOR_PADDING + EDITOR_GUTTER,
                EDITOR_PADDING,
                "hello",
                EDITOR_LINE_HEIGHT,
            ),
            (0, 0)
        );
        // Third line, fourth column.
        assert_eq!(
            editor_hit(
                EDITOR_PADDING + EDITOR_GUTTER + EDITOR_CHAR_WIDTH * 3.0,
                EDITOR_PADDING + EDITOR_LINE_HEIGHT * 2.4,
                "hello",
                EDITOR_LINE_HEIGHT,
            ),
            (2, 3)
        );
        // Clicks in the gutter or above the text clamp to column zero.
        assert_eq!(editor_hit(2.0, 1.0, "hello", EDITOR_LINE_HEIGHT), (0, 0));
    }

    #[test]
    fn a_click_picks_the_nearer_edge_of_a_character() {
        let line = "abcd";
        // Left half of 'c' -> before it, right half -> after it.
        assert_eq!(
            editor_column_at_x(line, EDITOR_CHAR_WIDTH * 2.4, EDITOR_CHAR_WIDTH),
            2
        );
        assert_eq!(
            editor_column_at_x(line, EDITOR_CHAR_WIDTH * 2.6, EDITOR_CHAR_WIDTH),
            3
        );
        // Past the end of the line the caret follows the last character.
        assert_eq!(
            editor_column_at_x(line, EDITOR_CHAR_WIDTH * 40.0, EDITOR_CHAR_WIDTH),
            4
        );
    }

    #[test]
    fn wide_characters_take_two_cells_for_the_caret_and_the_click() {
        let line = "中文ab";
        assert_eq!(editor_cell_width(line), 6);
        assert_eq!(editor_char_cells('a'), 1);
        assert_eq!(editor_char_cells('中'), 2);
        // The second ideograph starts two cells in; a click inside either half
        // of it lands on one of its edges, never on 'a' behind it.
        assert_eq!(
            editor_column_at_x(line, EDITOR_CHAR_WIDTH * 2.4, EDITOR_CHAR_WIDTH),
            1
        );
        assert_eq!(
            editor_column_at_x(line, EDITOR_CHAR_WIDTH * 3.6, EDITOR_CHAR_WIDTH),
            2
        );
        // Every cell offset maps back to the column that paints the caret.
        for column in 0..=line.chars().count() {
            let prefix: String = line.chars().take(column).collect();
            let x = editor_cell_width(&prefix) as f32 * EDITOR_CHAR_WIDTH;
            assert_eq!(
                editor_column_at_x(line, x, EDITOR_CHAR_WIDTH),
                column,
                "column {column}"
            );
        }
    }

    #[test]
    fn click_in_last_visible_line_does_not_overflow() {
        let text = "one\ntwo\nthree";
        let (line, column) = editor_hit(
            EDITOR_PADDING + EDITOR_GUTTER + 500.0,
            EDITOR_PADDING + EDITOR_LINE_HEIGHT * 500.0,
            "three",
            EDITOR_LINE_HEIGHT,
        );
        assert_eq!(line_column_offset(text, line, column), text.len());
    }

    #[test]
    fn measured_row_height_keeps_deep_editor_clicks_on_the_painted_line() {
        // At 125% Windows scaling an 18px logical row can paint as 23 device
        // pixels, or 18.4 logical pixels. A click on line 350 must not use the
        // configured 18px height against the list's 18.4px scroll extent.
        let configured = 18.0;
        let painted = 18.4;
        let clicked_index = 349;
        let local_y = EDITOR_PADDING * 2.0 + clicked_index as f32 * painted;
        let reported_content_height = 386.0 * painted + EDITOR_PADDING * 2.0;
        let measured =
            measured_editor_line_height(configured, reported_content_height, 386, EDITOR_PADDING);
        let (line, _) = editor_hit(EDITOR_PADDING + EDITOR_GUTTER, local_y, "hello", measured);
        assert_eq!(line, clicked_index);
    }

    #[test]
    fn readline_control_keys_are_limited_to_letters_and_space() {
        for key in ["a", "e", "k", "u", "w", "p", "n", "b", "r", "space"] {
            assert!(is_readline_control_key(key), "{key}");
        }
        for key in ["enter", "tab", "escape", "up", "f1", ",", "1"] {
            assert!(!is_readline_control_key(key), "{key}");
        }
    }

    #[test]
    fn shells_prefer_workspace_then_pane_then_home() {
        let root = Some(PathBuf::from(r"D:\"));
        let stale = Some(PathBuf::from(r"D:\workspace\cobdeck"));
        let home = Some(PathBuf::from(r"C:\Users\20407"));
        assert_eq!(
            preferred_shell_cwd(root.clone(), stale.clone(), home.clone()),
            root
        );
        assert_eq!(
            preferred_shell_cwd(None, stale.clone(), home.clone()),
            stale
        );
        assert_eq!(preferred_shell_cwd(None, None, home.clone()), home);
        assert_eq!(preferred_shell_cwd(None, None, None), None);
    }

    fn tree_file(path: &str) -> GitFile {
        GitFile {
            path: path.to_string(),
            orig_path: None,
            index: 'M',
            worktree: ' ',
            staged: true,
            unstaged: false,
            kind: "modified".to_string(),
            label: "M".to_string(),
        }
    }

    fn tree_labels(rows: &[GitTreeRow<'_>]) -> Vec<String> {
        rows.iter()
            .map(|row| match row {
                GitTreeRow::Dir {
                    depth,
                    name,
                    count,
                    collapsed,
                    ..
                } => format!(
                    "{}dir {name} ({count}){}",
                    "  ".repeat(*depth),
                    if *collapsed { " [x]" } else { "" }
                ),
                GitTreeRow::File { depth, name, .. } => {
                    format!("{}file {name}", "  ".repeat(*depth))
                }
            })
            .collect()
    }

    #[test]
    fn git_tree_groups_paths_and_hides_collapsed_children() {
        let files = [
            tree_file("apps/desktop/src/ui/text_field.rs"),
            tree_file("apps/desktop/src/app.rs"),
            tree_file("Cargo.toml"),
        ];
        let refs: Vec<&GitFile> = files.iter().collect();
        let rows = git_tree_rows(&refs, "changed", &HashSet::new());
        let directory_prefixes: Vec<&str> = rows
            .iter()
            .filter_map(|row| match row {
                GitTreeRow::Dir { path_prefix, .. } => Some(path_prefix.as_str()),
                GitTreeRow::File { .. } => None,
            })
            .collect();
        assert_eq!(
            directory_prefixes,
            vec![
                "apps/",
                "apps/desktop/",
                "apps/desktop/src/",
                "apps/desktop/src/ui/",
            ]
        );
        assert_eq!(
            tree_labels(&rows),
            vec![
                "dir apps (2)",
                "  dir desktop (2)",
                "    dir src (2)",
                "      dir ui (1)",
                "        file text_field.rs",
                "      file app.rs",
                "file Cargo.toml",
            ]
        );

        let collapsed = HashSet::from(["changed:apps/desktop/src".to_string()]);
        let rows = git_tree_rows(&refs, "changed", &collapsed);
        assert_eq!(
            tree_labels(&rows),
            vec![
                "dir apps (2)",
                "  dir desktop (2)",
                "    dir src (2) [x]",
                "file Cargo.toml",
            ]
        );
    }

    #[test]
    fn git_directory_action_selects_only_descendants() {
        let paths = vec![
            "apps/desktop/src/app.rs".to_string(),
            "apps/desktop/src/ui/text_field.rs".to_string(),
            "apps/desktop/src2/not_a_child.rs".to_string(),
            "Cargo.toml".to_string(),
        ];

        assert_eq!(
            git_paths_under_directory(&paths, "apps/desktop/src/"),
            vec![
                "apps/desktop/src/app.rs".to_string(),
                "apps/desktop/src/ui/text_field.rs".to_string(),
            ]
        );
        assert_eq!(
            git_paths_under_directory(&paths, "apps/desktop/src/ui/"),
            vec!["apps/desktop/src/ui/text_field.rs".to_string()]
        );
    }

    #[test]
    fn selection_range_is_ordered_and_empty_until_the_caret_moves() {
        let mut file = test_file("abcdef");
        file.cursor = 5;
        file.selection_anchor = Some(2);
        assert_eq!(file.selection_range(), Some(2..5));

        file.cursor = 2;
        file.selection_anchor = Some(5);
        assert_eq!(file.selection_range(), Some(2..5));

        file.selection_anchor = Some(2);
        assert_eq!(file.selection_range(), None);

        file.selection_anchor = None;
        assert_eq!(file.selection_range(), None);
    }

    #[test]
    fn replacing_text_clears_the_selection() {
        let mut file = test_file("one two");
        file.cursor = 3;
        file.selection_anchor = Some(0);
        replace_editor_text(&mut file, 0..3, "ONE", true);
        assert_eq!(file.text, "ONE two");
        assert_eq!(file.cursor, 3);
        assert_eq!(file.selection_anchor, None);
    }

    #[test]
    fn hex_colours_never_slice_through_a_character() {
        assert_eq!(parse_hex_color("#abc"), Some(0x00aa_bbcc));
        assert_eq!(parse_hex_color("#112233"), Some(0x0011_2233));
        assert_eq!(parse_hex_color("#11223344"), Some(0x0011_2233));
        assert_eq!(parse_hex_color("#"), None);
        // Three bytes that are one CJK character: slicing `[0..1]` panicked.
        assert_eq!(parse_hex_color("#中"), None);
        assert_eq!(parse_hex_color("#中文"), None);
        assert_eq!(parse_hex_color("not-a-colour"), None);
    }

    fn test_file(text: &str) -> OpenFile {
        OpenFile {
            id: next_open_file_id(),
            path: "test.txt".to_string(),
            abs_path: PathBuf::from("test.txt"),
            eol: LineEnding::detect(text.as_bytes()),
            encoding: TextEncoding::Utf8,
            text: text.to_string(),
            original: text.to_string(),
            dirty: false,
            etag: String::new(),
            mtime: 0,
            size: text.len() as u64,
            language: "text".to_string(),
            binary: false,
            image: false,
            image_limit: None,
            truncated: false,
            read_only: false,
            cursor: text.len(),
            selection_anchor: None,
            error: None,
            conflict: None,
            remote: None,
            undo: Vec::new(),
            redo: Vec::new(),
            version: 0,
            preview: false,
            tab_preview: false,
            external_change: None,
            orphan: false,
            image_zoom: None,
            image_pan: Point::default(),
            diff: None,
            save_path: None,
            saving: false,
            close_after_save: false,
        }
    }

    /// Feed a composition the way Windows does: every keystroke replaces the
    /// marked range, then the result arrives as a plain replacement.
    fn compose(file: &mut OpenFile, steps: &[&str], result: &str) {
        let mut marked: Option<Range<usize>> = None;
        for step in steps {
            let record_history = marked.is_none();
            let range = marked.unwrap_or(file.cursor..file.cursor);
            let replaced = replace_editor_text(file, range, step, record_history);
            marked = Some(replaced);
        }
        replace_editor_text(file, marked.unwrap(), result, false);
    }

    #[test]
    fn ime_composition_undoes_as_one_step() {
        let mut file = test_file("abc");
        compose(&mut file, &["z", "zh", "zho", "zhong", "zhongwen"], "中文");
        assert_eq!(file.text, "abc中文");
        assert_eq!(file.undo.len(), 1, "one undo step per committed word");

        undo_edit(&mut file);
        assert_eq!(file.text, "abc", "Ctrl+Z drops the word, not the pinyin");
        undo_edit(&mut file);
        assert_eq!(file.text, "abc", "history is exhausted");
    }

    #[test]
    fn an_ime_mark_from_another_buffer_state_is_ignored() {
        let mut file = test_file("abc");
        let mark = EditorImeMark::new(&file, 1..3);
        assert_eq!(mark.range_in(&file), Some(1..3));

        // An edit between composition updates moves the version, so the range
        // no longer describes the text at those offsets.
        file.touch();
        assert_eq!(mark.range_in(&file), None);

        // A tab switch is a different `OpenFile`; a mark must never leak into
        // it even when the version numbers happen to match.
        let other = test_file("xyz");
        let mark = EditorImeMark::new(&file, 0..1);
        assert_eq!(mark.range_in(&other), None);
        assert_eq!(mark.range_in(&file), Some(0..1));
    }

    #[test]
    fn cancelled_composition_leaves_no_undo_step() {
        let mut file = test_file("abc");
        let cursor = file.cursor;
        let marked = replace_editor_text(&mut file, cursor..cursor, "zhong", true);
        assert_eq!(file.undo.len(), 1);
        // Escape cancels the composition: the marked text is replaced by "".
        replace_editor_text(&mut file, marked, "", false);
        assert_eq!(file.text, "abc");
        assert!(file.undo.is_empty(), "stale snapshot would break Ctrl+Z");

        compose(&mut file, &["hao"], "好");
        undo_edit(&mut file);
        assert_eq!(file.text, "abc");
    }

    fn nav_at(path: &str, line: usize, column: usize) -> NavPosition {
        NavPosition {
            path: path.to_string(),
            line,
            column,
        }
    }

    #[test]
    fn tab_indicator_ranks_attention_over_finished_over_working() {
        use crate::ui::motion::StatusMotion;
        use shell::tab_indicator;

        let steady = StatusMotion::Steady;
        let working = StatusMotion::WORKING;
        assert_eq!(
            tab_indicator(false, false, false, false, 1, 0),
            (theme::Tone::Muted, steady),
            "a quiet, agentless tab uses the muted marker"
        );
        assert_eq!(
            tab_indicator(false, true, true, false, 1, 0),
            (theme::Tone::Warn, working),
            "work is the one blinking state"
        );
        assert_eq!(
            tab_indicator(false, true, false, false, 1, 0),
            (theme::Tone::Warn, steady),
            "thinking is yellow but steady, like the session row"
        );
        assert_eq!(
            tab_indicator(true, true, true, false, 2, 0),
            (theme::Tone::Danger, steady),
            "attention outranks work and must stay steady"
        );
        assert_eq!(
            tab_indicator(false, false, false, true, 1, 0),
            (theme::Tone::Success, steady),
            "a finished unread result is green and steady"
        );
        assert_eq!(
            tab_indicator(false, true, true, true, 2, 0),
            (theme::Tone::Success, steady),
            "a finished result outranks a working sibling and must stay steady"
        );
        assert_eq!(
            tab_indicator(false, false, false, false, 1, 1),
            (theme::Tone::Danger, steady),
            "a tab whose panes all exited is red"
        );
        assert_eq!(
            tab_indicator(false, false, false, false, 0, 0),
            (theme::Tone::Muted, steady),
            "a tab with no panes uses the muted marker"
        );
        assert!(
            status_blinks(SessionStatus::Working) && !status_blinks(SessionStatus::Thinking),
            "only Work blinks; Thinking is a steady yellow"
        );
    }

    #[test]
    fn the_workspace_dot_colour_is_opaque() {
        // `Tone` is 0xRRGGBB. The workspace/session indicators resolve it with
        // `rgba` here (which is `rgb`); using gpui's `rgba` would read blue as
        // alpha and turn every dot translucent teal.
        let hex = crate::theme::snapshot().tone(theme::Tone::Success);
        let colour = rgba(hex);
        assert_eq!(colour.a, 1.0);
        assert_eq!((colour.r * 255.0).round() as u32, (hex >> 16) & 0xff);
        assert_eq!((colour.g * 255.0).round() as u32, (hex >> 8) & 0xff);
        assert_eq!((colour.b * 255.0).round() as u32, hex & 0xff);
    }

    #[test]
    fn workspace_status_aggregation_prefers_the_worst_status() {
        let mut tally = StatusTally::default();
        tally.add(SessionStatus::Working);
        tally.add(SessionStatus::Thinking);
        assert_eq!(tally.working, 2);
        assert_eq!(tally.tone(), theme::Tone::Warn);
        assert_eq!(tally.attention(), 0);

        tally.add(SessionStatus::Waiting);
        assert_eq!(tally.tone(), theme::Tone::Danger);
        assert_eq!(tally.attention(), 1);

        // A blocked agent outranks waiting, and error outranks both.
        tally.add(SessionStatus::Blocked);
        assert_eq!(tally.tone(), theme::Tone::Danger);
        assert_eq!(tally.attention(), 2);
        tally.add(SessionStatus::Error);
        assert_eq!(tally.tone(), theme::Tone::Danger);
        assert_eq!(tally.attention(), 3);
        assert_eq!(tally.total, 5);

        // Starting, idle and exited are counted but never raise a bucket.
        let mut quiet = StatusTally::default();
        quiet.add(SessionStatus::Starting);
        quiet.add(SessionStatus::Idle);
        quiet.add(SessionStatus::Exited);
        assert_eq!(quiet.total, 3);
        assert_eq!(quiet.attention(), 0);
        assert_eq!(quiet.working, 0);
        assert_eq!(quiet.finished, 0);
        assert_eq!(quiet.tone(), theme::Tone::Muted);

        let mut thinking = StatusTally::default();
        thinking.add(SessionStatus::Thinking);
        assert_eq!(thinking.tone(), theme::Tone::Warn);

        // A finished, unread agent is green and outranks a working sibling:
        // the result is waiting to be read, while working needs nothing from
        // the user yet. Red attention still wins.
        let mut finished = StatusTally::default();
        finished.add(SessionStatus::Idle);
        finished.add_finished();
        assert_eq!(finished.finished, 1);
        assert_eq!(finished.tone(), theme::Tone::Success);
        finished.add(SessionStatus::Working);
        assert_eq!(finished.tone(), theme::Tone::Success);
        assert_eq!(finished.working, 1);
        finished.add(SessionStatus::Blocked);
        assert_eq!(finished.tone(), theme::Tone::Danger);
    }

    #[test]
    fn session_status_colours_follow_herdr_semantics() {
        assert_eq!(
            session_status_tone(SessionStatus::Working, false),
            theme::Tone::Warn
        );
        assert_eq!(
            session_status_tone(SessionStatus::Thinking, false),
            theme::Tone::Warn
        );
        assert_eq!(
            session_status_tone(SessionStatus::Waiting, false),
            theme::Tone::Danger
        );
        assert_eq!(
            session_status_tone(SessionStatus::Blocked, false),
            theme::Tone::Danger
        );
        assert_eq!(
            session_status_tone(SessionStatus::Error, false),
            theme::Tone::Danger
        );
        assert_eq!(
            session_status_tone(SessionStatus::Idle, false),
            theme::Tone::Muted
        );
        assert_eq!(
            session_status_tone(SessionStatus::Idle, true),
            theme::Tone::Success
        );
        assert_eq!(
            session_status_tone(SessionStatus::Starting, false),
            theme::Tone::Muted
        );
        assert_eq!(
            session_status_tone(SessionStatus::Exited, false),
            theme::Tone::Muted
        );
    }

    #[test]
    fn only_the_working_indicator_blinks() {
        assert!(status_blinks(SessionStatus::Working));
        for status in [
            SessionStatus::Starting,
            SessionStatus::Unknown,
            SessionStatus::Thinking,
            SessionStatus::Waiting,
            SessionStatus::Blocked,
            SessionStatus::Idle,
            SessionStatus::Exited,
            SessionStatus::Error,
        ] {
            assert!(!status_blinks(status), "{status:?} must stay static");
        }
    }

    #[test]
    fn red_attention_suppresses_a_mixed_tab_blink() {
        assert!(!tab_indicator_blinks(true, true));
        assert!(!tab_indicator_blinks(true, false));
        assert!(tab_indicator_blinks(false, true));
        assert!(!tab_indicator_blinks(false, false));
    }

    #[test]
    fn navigation_shortcut_matches_alt_arrows() {
        let alt = gpui::Modifiers {
            alt: true,
            ..Default::default()
        };
        let keystroke = |modifiers: gpui::Modifiers, key: &str| gpui::Keystroke {
            modifiers,
            key: key.to_string(),
            key_char: None,
        };
        assert!(chord_matches("Alt+Left", &keystroke(alt, "left")));
        assert!(chord_matches("Alt+Right", &keystroke(alt, "right")));
        // Plain arrows stay with the editor; Ctrl+Alt+Left is not the chord.
        assert!(!chord_matches(
            "Alt+Left",
            &keystroke(Default::default(), "left")
        ));
        assert!(!chord_matches(
            "Alt+Left",
            &keystroke(
                gpui::Modifiers {
                    control: true,
                    ..alt
                },
                "left"
            )
        ));
    }

    #[test]
    fn navigation_history_walks_back_and_forward_across_files() {
        let mut history = NavigationHistory::default();
        let a = nav_at("a.rs", 0, 0);
        let b = nav_at("b.rs", 3, 5);
        let c = nav_at("c.rs", 7, 1);

        history.note(Some(a.clone()), &b);
        history.note(Some(b.clone()), &c);

        assert_eq!(history.go_back(Some(c.clone())), Some(b.clone()));
        assert_eq!(history.go_back(Some(b.clone())), Some(a.clone()));
        assert_eq!(history.go_back(Some(a.clone())), None);

        assert_eq!(history.go_forward(Some(a.clone())), Some(b.clone()));
        assert_eq!(history.go_forward(Some(b.clone())), Some(c.clone()));
        assert_eq!(history.go_forward(Some(c)), None);
    }

    #[test]
    fn navigation_history_skips_no_op_jumps_and_stale_notes() {
        let mut history = NavigationHistory::default();
        let a = nav_at("a.rs", 2, 4);
        let b = nav_at("b.rs", 0, 0);

        // Jumping to where the caret already is is not a step.
        history.note(Some(a.clone()), &a);
        assert!(history.back.is_empty());

        // The palette records the jump and open_path records it again.
        history.note(Some(a.clone()), &b);
        history.note(Some(a.clone()), &b);
        assert_eq!(history.back.len(), 1);

        // A new jump after going back drops the forward branch.
        assert_eq!(history.go_back(Some(b.clone())), Some(a.clone()));
        assert_eq!(history.forward.len(), 1);
        let c = nav_at("c.rs", 9, 0);
        history.note(Some(a.clone()), &c);
        assert!(history.forward.is_empty());
        assert_eq!(history.back.len(), 1);
    }

    #[test]
    fn navigation_history_is_bounded() {
        let mut history = NavigationHistory::default();
        for line in 0..(NAV_HISTORY_LIMIT + 20) {
            let from = nav_at("long.rs", line, 0);
            history.note(Some(from), &nav_at("long.rs", line + 1, 0));
        }
        assert_eq!(history.back.len(), NAV_HISTORY_LIMIT);
        // The oldest entries were dropped, the newest jump is still there.
        assert_eq!(
            history.back.last(),
            Some(&nav_at("long.rs", NAV_HISTORY_LIMIT + 19, 0))
        );
    }

    #[test]
    fn image_fit_uses_the_tighter_axis_and_never_crops() {
        // A landscape photo in a portrait-ish viewer is limited by width.
        assert_eq!(image_fit_scale((800.0, 1000.0), (4000.0, 1000.0)), 0.2);
        // A portrait image is limited by height.
        assert_eq!(image_fit_scale((1000.0, 600.0), (1000.0, 3000.0)), 0.2);
        // Both axes reach the border at the same time for a matching ratio.
        assert_eq!(image_fit_scale((800.0, 600.0), (1600.0, 1200.0)), 0.5);
        // Small images keep their native size instead of being upscaled.
        assert_eq!(image_fit_scale((800.0, 600.0), (320.0, 240.0)), 1.0);
        // Degenerate sizes are harmless.
        assert_eq!(image_fit_scale((0.0, 600.0), (320.0, 240.0)), 1.0);
        assert_eq!(image_fit_scale((800.0, 600.0), (0.0, 0.0)), 1.0);
    }

    #[test]
    fn image_pan_cannot_expose_empty_space() {
        // Content smaller than the viewer is always centred.
        assert_eq!(
            image_clamp_pan((50.0, -50.0), (400.0, 300.0), (800.0, 600.0)),
            (0.0, 0.0)
        );
        // Content larger than the viewer can only move until its edge meets
        // the viewer edge.
        assert_eq!(
            image_clamp_pan((1000.0, -1000.0), (1600.0, 1200.0), (800.0, 600.0)),
            (400.0, -300.0)
        );
        // A single overflowing axis clamps independently of the other.
        assert_eq!(
            image_clamp_pan((1000.0, 1000.0), (1600.0, 300.0), (800.0, 600.0)),
            (400.0, 0.0)
        );
    }

    #[test]
    fn changed_character_ranges_isolate_the_edit() {
        // A blank line that gained a space: only that space is highlighted.
        let (old, new) = changed_char_ranges("", " ");
        assert_eq!(old, 0..0);
        assert_eq!(&" "[new], " ");
        // Two spaces become three: only the extra space is highlighted.
        let (old, new) = changed_char_ranges("a b", "a  b");
        assert_eq!(old, 2..2);
        assert_eq!(&"a  b"[new], " ");
        // A normal word replacement.
        let (old, new) = changed_char_ranges("abc", "abd");
        assert_eq!(&"abc"[old], "c");
        assert_eq!(&"abd"[new], "d");
        // A pure insertion keeps the old range empty.
        let (old, new) = changed_char_ranges("ab", "xab");
        assert!(old.is_empty());
        assert_eq!(&"xab"[new], "x");
        // Multibyte text must use byte offsets.
        let (old, new) = changed_char_ranges("中文", "中X文");
        assert!(old.is_empty());
        assert_eq!(&"中X文"[new], "X");
        let (old, new) = changed_char_ranges("same", "same");
        assert!(old.is_empty() && new.is_empty());
    }

    #[test]
    fn stale_git_views_detect_committed_sides() {
        let git_file = |path: &str, index: char, worktree: char| GitFile {
            path: path.to_string(),
            orig_path: None,
            index,
            worktree,
            staged: index != '.' && index != '?',
            unstaged: worktree != '.' && (worktree != '?' || index == '?'),
            kind: "modified".to_string(),
            label: "M".to_string(),
        };
        let status = GitStatus {
            is_repo: true,
            root: PathBuf::from("repo"),
            branch: "main".to_string(),
            upstream: Some("origin/main".to_string()),
            ahead: 0,
            behind: 0,
            operation: GitOperation::None,
            files: vec![
                git_file("both.txt", 'M', 'M'),
                git_file("staged-only.txt", 'M', '.'),
                git_file("worktree-only.txt", '.', 'M'),
                git_file("new.txt", '?', '?'),
            ],
            ignored: Vec::new(),
            error: None,
        };

        assert!(!git_side_is_stale(&status, "both.txt", true));
        assert!(!git_side_is_stale(&status, "both.txt", false));
        assert!(!git_side_is_stale(&status, "staged-only.txt", true));
        assert!(git_side_is_stale(&status, "staged-only.txt", false));
        assert!(git_side_is_stale(&status, "worktree-only.txt", true));
        assert!(!git_side_is_stale(&status, "worktree-only.txt", false));
        assert!(!git_side_is_stale(&status, "new.txt", false));
        // A file that disappeared from status after a commit has no side left.
        assert!(git_side_is_stale(&status, "committed.txt", true));
        assert!(git_side_is_stale(&status, "committed.txt", false));
    }

    #[test]
    fn image_zoom_keeps_the_point_under_the_cursor() {
        // At scale 1 the point 100px right of centre sits at image x=100.
        // Doubling the scale must keep it there, so the centre moves left.
        assert_eq!(
            image_anchor_zoom((100.0, 0.0), (0.0, 0.0), 1.0, 2.0),
            (-100.0, 0.0)
        );
        // Zooming around the centre leaves the pan untouched.
        assert_eq!(
            image_anchor_zoom((0.0, 0.0), (40.0, -20.0), 2.0, 1.0),
            (20.0, -10.0)
        );
        // An existing pan is preserved under the anchor point.
        assert_eq!(
            image_anchor_zoom((100.0, 100.0), (100.0, 100.0), 2.0, 4.0),
            (100.0, 100.0)
        );
    }

    #[test]
    fn renames_move_open_editors_below_the_renamed_directory() {
        assert_eq!(
            renamed_path("src/main.rs", "src", "lib").as_deref(),
            Some("lib/main.rs")
        );
        assert_eq!(
            renamed_path("src/main.rs", "src/main.rs", "src/app.rs").as_deref(),
            Some("src/app.rs")
        );
        assert_eq!(renamed_path("src-old/main.rs", "src", "lib"), None);
        assert!(path_is_under("src/main.rs", "src"));
        assert!(path_is_under("src", "src"));
        assert!(!path_is_under("src-old/main.rs", "src"));
    }

    #[test]
    fn a_renamed_diff_tab_rebuilds_its_label_from_the_file_path() {
        // `OpenFile::path` is only the tab label for diff tabs; rename must
        // update the real path and regenerate the label instead of treating
        // "diff: src/main.rs" as a path component.
        assert_eq!(diff_tab_label("src/main.rs", false), "diff: src/main.rs");
        assert_eq!(
            diff_tab_label("src/main.rs", true),
            "diff (staged): src/main.rs"
        );
    }

    #[test]
    fn line_endings_follow_the_document() {
        assert_eq!(LineEnding::detect(b""), LineEnding::Lf);
        assert_eq!(LineEnding::detect(b"a\nb\n"), LineEnding::Lf);
        assert_eq!(LineEnding::detect(b"a\r\nb\r\n"), LineEnding::Crlf);
        assert_eq!(LineEnding::detect(b"a\r\nb\r\nc\n"), LineEnding::Crlf);
    }

    #[test]
    fn inline_new_entries_use_the_selected_folder_or_file_parent() {
        assert_eq!(inline_new_parent("", false), "");
        assert_eq!(inline_new_parent("src", true), "src");
        assert_eq!(inline_new_parent("src/main.rs", false), "src");
        assert_eq!(inline_new_parent("a/b/c.txt", false), "a/b");
    }

    #[test]
    fn inline_parent_depth_counts_path_components() {
        assert_eq!(inline_parent_depth(""), 0);
        assert_eq!(inline_parent_depth("src"), 1);
        assert_eq!(inline_parent_depth("a/b"), 2);
        assert_eq!(inline_parent_depth("/a/b/"), 2);
    }

    #[test]
    fn parent_path_stops_at_the_last_separator() {
        assert_eq!(parent_path("a/b/c"), "a/b");
        assert_eq!(parent_path("a"), "");
    }

    #[test]
    fn delete_targets_drop_descendants_of_selected_folders() {
        let paths = [
            "src/a.rs".to_string(),
            "docs/x.md".to_string(),
            "src".to_string(),
        ];
        assert_eq!(
            top_level_delete_targets(&paths),
            vec!["docs/x.md".to_string(), "src".to_string()]
        );
        // A shared string prefix is not containment.
        let siblings = ["src".to_string(), "src2/a".to_string()];
        assert_eq!(
            top_level_delete_targets(&siblings),
            vec!["src".to_string(), "src2/a".to_string()]
        );
        assert!(top_level_delete_targets(&[]).is_empty());
    }

    #[test]
    fn directory_git_badge_aggregates_only_real_descendants() {
        let git = |path: &str, label: &str| GitFile {
            path: path.to_string(),
            orig_path: None,
            index: 'M',
            worktree: 'M',
            staged: false,
            unstaged: true,
            kind: "modified".to_string(),
            label: label.to_string(),
        };
        let files = vec![
            git("src/a.rs", "M"),
            git("src/conflict.rs", "!"),
            git("src/deep/b.rs", "D"),
            git("src/type.rs", "T"),
            git("src2/other.rs", "U"),
            git("src/new.rs", "A"),
        ];
        assert_eq!(
            git_directory_badge(&files, "src").map(|file| file.label.as_str()),
            Some("!")
        );
        assert!(git_directory_badge(&files, "src/deep").is_some());
        assert!(git_directory_badge(&files, "missing").is_none());
        assert!(git_directory_badge(&files, "src2").is_some());
    }

    #[test]
    fn git_tree_rows_names_hidden_files_and_trailing_slash_paths() {
        let hidden = GitFile {
            path: "node_modules/.hunk".to_string(),
            orig_path: None,
            index: '?',
            worktree: '?',
            staged: false,
            unstaged: true,
            kind: "untracked".to_string(),
            label: "U".to_string(),
        };
        let rows = git_tree_rows(&[&hidden], "changed", &HashSet::new());
        assert!(
            rows.iter()
                .any(|row| matches!(row, GitTreeRow::File { name, .. } if name == ".hunk"))
        );

        let directory = GitFile {
            path: "node_modules/".to_string(),
            orig_path: None,
            index: '?',
            worktree: '?',
            staged: false,
            unstaged: true,
            kind: "untracked".to_string(),
            label: "U".to_string(),
        };
        let rows = git_tree_rows(&[&directory], "changed", &HashSet::new());
        assert!(
            rows.iter()
                .any(|row| matches!(row, GitTreeRow::File { name, .. } if name == "node_modules"))
        );
    }
}
