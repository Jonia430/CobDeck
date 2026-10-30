//! The application shell: workspaces sidebar, tabs, recursive split panes and
//! the SSH connection form.

use std::cell::{Cell, RefCell};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::{Arc, LazyLock};
use std::time::{Duration, Instant};

use cob_agent::{
    AgentDefinition, AgentHealth, AgentView, DiscoveryOptions, ProcessProbe, RegistryAgent,
    SessionStatus, ShellKind, discover_local, resolve_registry, tokenize_args, validate_definition,
};
use cob_config::{
    AppSettings, AutoSaveMode, ExplorerSortOrder, Language, PostCommitCommand, ShellPrompt,
    SmartCommitChanges, Theme, UntrackedChanges,
};
use cob_explorer::{
    BadgeRule, ExplorerEntry, ExplorerKind, ExplorerNode, ExplorerState, FileUndo, NestingConfig,
    SortOrder, UndoStack,
};
use cob_fs::{
    Entry, EntryKind, FileContent, FsError, LineEnding, LocalFs, TextEncoding, fuzzy_file_score,
};
use cob_git::{
    CommitOptions, ConflictSide, DiffHunk, DiffRow, DiffRowKind, FileDiff, GitBranch, GitCommit,
    GitDiff, GitFile, GitHunk, GitOperation, GitRepo, GitStash, GitStatus, GitWorktree,
    parse_branches, parse_hunks, parse_log, parse_status,
};
use cob_layout::{Layout, PaneNode, SplitDirection, TabLayout};
use cob_remote::{RemoteEntry, RemoteFile, RemoteFs, RemoteFsError, RemoteKind};
use cob_scm::{
    ScmAction, ScmOptions, ScmSectionKind, ScmSnapshot, ScmViewState, SmartCommitPlan,
    UntrackedMode, ValidationSeverity, validate_commit_message,
};
use cob_search::SearchOptions;
use cob_session::{SessionConfig, SessionHandle, SessionKind, spawn_local};
use cob_ssh::{SshAuth, SshConfig, SshControl, SshSession};
use cob_workspace::WorkspaceSet;
use gpui::prelude::*;
use gpui::{
    AnyElement, Bounds, ClickEvent, Context, Corners, CursorStyle, ElementInputHandler, Entity,
    EntityInputHandler, ExternalPaths, HighlightStyle, ImgResourceLoader, KeyDownEvent,
    MouseButton, MouseClickEvent, MouseDownEvent, NavigationDirection, PathPromptOptions, Pixels,
    Point, Render, Resource, Rgba, ScrollDelta, ScrollHandle, SharedString, Size, StyledText,
    UTF16Selection, UniformListScrollHandle, Window, WindowControlArea, canvas, deferred, div, img,
    px, relative, rgb, uniform_list,
};
use notify::{RecommendedWatcher, RecursiveMode, Watcher};

mod connections;

use self::connections::Connections;

use crate::find;
use crate::fonts::TERMINAL_FONT_FAMILY;
use crate::markdown;
use crate::runtime;
use crate::starship;
use crate::theme;
use crate::ui::terminal_view::TerminalView;
use crate::ui::text_field::TextField;

const TITLEBAR_HEIGHT: f32 = 30.0;
const TITLEBAR_NAV_BUTTON: f32 = 30.0;
const TITLEBAR_NAV_GAP: f32 = 4.0;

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
const SPLITTER_WIDTH: f32 = 6.0;
const MIN_TERMINAL_WIDTH: f32 = 240.0;
// Painted geometry of the plain-text editor. The editor layout is intentionally
// simple (one fixed-height row per line), so these constants are also what maps
// a mouse position back to a line/column.
const EDITOR_LINE_HEIGHT: f32 = 18.0;
const EDITOR_PADDING: f32 = 8.0;
const EDITOR_GUTTER: f32 = 44.0;
const EDITOR_CHAR_WIDTH: f32 = 7.2;

struct PaneRuntime {
    session: Arc<SessionHandle>,
    view: Entity<TerminalView>,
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
}

struct SpaceRuntime {
    layout: Layout,
    panes: HashMap<String, PaneRuntime>,
    /// Open editor tabs are per workspace. They are kept in memory while the
    /// user switches between spaces and mirrored to `workspace-state.json`.
    editors: Vec<OpenFile>,
    active_editor: usize,
}

#[derive(Clone, Debug, Default, serde::Serialize, serde::Deserialize)]
struct WorkspaceEditorState {
    #[serde(default)]
    open: Vec<StoredEditor>,
    #[serde(default)]
    active: usize,
    #[serde(default)]
    search_history: Vec<String>,
}

#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
struct StoredEditor {
    path: String,
    #[serde(default)]
    remote: bool,
    #[serde(default)]
    cursor: usize,
    #[serde(default)]
    preview: bool,
}

#[derive(Clone, Debug, Default, serde::Serialize, serde::Deserialize)]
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

/// Open side-by-side diff tab state. Shared behind an `Rc<RefCell<_>>` so the
/// editor's per-frame `OpenFile::clone` stays cheap even for large files.
struct DiffView {
    diff: FileDiff,
    /// Original path for renames, used when reloading after a revert.
    orig_path: Option<String>,
    remote: Option<RemoteGit>,
    /// Repository root this diff belongs to, so a status refresh for another
    /// workspace cannot close an unrelated tab.
    repo_root: PathBuf,
    /// Gap indices (the unchanged region after hunk N) that the user expanded.
    expanded_gaps: HashSet<usize>,
    current_hunk: Option<usize>,
    error: Option<String>,
    busy: bool,
    /// Working-tree text the current rows were computed from. Edits update the
    /// rows only after the autosave debounce.
    working_text: String,
}

/// Editable working-tree side of an unstaged diff.
struct DiffWorkingFile {
    text: String,
    save_path: String,
    abs_path: PathBuf,
    etag: String,
    mtime: u64,
    size: u64,
    remote: Option<RemoteFs>,
}

struct HunkView {
    path: String,
    staged: bool,
    hunks: Vec<GitHunk>,
    remote: Option<RemoteGit>,
    repo_root: PathBuf,
}

#[derive(Default)]
struct FileTreeState {
    explorer: ExplorerState,
    error: Option<String>,
}

impl FileTreeState {
    /// The single selected path; multi-selection is handled by the explorer
    /// model, but rename/delete dialogs still require exactly one target.
    fn selected_path(&self) -> Option<&str> {
        if self.explorer.selection.len() == 1 {
            self.explorer.selection.iter().next().map(String::as_str)
        } else {
            None
        }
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
    /// Query plus option toggles, used to avoid restarting unchanged searches.
    signature: String,
    /// Root/transport the current results belong to, so switching workspace or
    /// SSH pane cannot show stale hits from another tree.
    context: String,
    results: Vec<FileSearchHit>,
    index: usize,
    busy: bool,
    error: Option<String>,
    notice: Option<String>,
    truncated: bool,
    timed_out: bool,
    generation: u64,
    /// Files whose match list is folded in the grouped SEARCH view.
    collapsed_files: HashSet<String>,
    /// Recent queries, newest first.
    history: Vec<String>,
    history_open: bool,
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
    path: String,
    /// `true` when the file came from the staged list: unstage it as well.
    staged: bool,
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
    /// Which match is highlighted and targeted by replace.
    index: Option<usize>,
    /// What `matches` was computed for; a mismatch means it must be rescanned.
    signature: Option<FindSignature>,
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

#[derive(Default)]
struct RemoteTreeState {
    explorer: ExplorerState,
    error: Option<String>,
    loading: bool,
    generation: u64,
    root: Option<String>,
}

impl RemoteTreeState {
    fn selected_path(&self) -> Option<&str> {
        if self.explorer.selection.len() == 1 {
            self.explorer.selection.iter().next().map(String::as_str)
        } else {
            None
        }
    }
}

fn remote_explorer_node(entry: RemoteEntry) -> ExplorerNode {
    let kind = match entry.kind {
        RemoteKind::File => ExplorerKind::File,
        RemoteKind::Dir => ExplorerKind::Dir,
        RemoteKind::Symlink => ExplorerKind::Symlink,
        RemoteKind::Other => ExplorerKind::Other,
    };
    let mut item = ExplorerEntry::new(entry.path, entry.name, kind);
    item.mtime = entry.mtime;
    item.has_children = entry.has_children;
    ExplorerNode::new(item)
}

#[derive(Clone, Debug)]
struct FileClipboard {
    paths: Vec<String>,
    cut: bool,
    remote: bool,
}

struct FileDialog {
    path: String,
    remote: bool,
    busy: bool,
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
    General,
    Agents,
    Shortcuts,
    About,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SettingsToggle {
    ConfirmDelete,
    AutoReveal,
    FileNesting,
    FileNestingExpand,
    PreviewTabs,
    DetectEncoding,
    HotExit,
    RestoreEditors,
    AlwaysShowStaged,
    OpenDiffOnClick,
    SmartCommit,
    InputValidation,
    AlwaysSignOff,
    DiscardTrash,
    ShowActionButton,
    UseGitignore,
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

/// An on-disk change that arrived while the buffer was dirty. The user decides
/// whether to reload, keep the buffer, or compare.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum QuickDiffKind {
    Added,
    Modified,
    Deleted,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct QuickDiffMark {
    line: usize,
    kind: QuickDiffKind,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct ExternalChange {
    mtime: u64,
    size: u64,
    deleted: bool,
}

#[derive(Clone, serde::Serialize, serde::Deserialize)]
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

#[derive(Clone, serde::Serialize, serde::Deserialize)]
struct StoredSsh {
    host: String,
    port: u16,
    user: String,
    key_path: PathBuf,
    accept_unknown_host_key: bool,
}

#[derive(Clone, Default, serde::Serialize, serde::Deserialize)]
struct StoredSpace {
    layout: Layout,
    panes: HashMap<String, StoredPane>,
}

#[derive(Clone, Default, serde::Serialize, serde::Deserialize)]
struct LayoutStore {
    #[serde(default)]
    version: u32,
    #[serde(default)]
    spaces: HashMap<String, StoredSpace>,
}

#[derive(Clone)]
struct OpenFile {
    path: String,
    abs_path: PathBuf,
    text: String,
    original: String,
    /// Dominant line ending of the file. The in-memory buffer always uses
    /// `\n`; this is applied when saving.
    eol: LineEnding,
    encoding: TextEncoding,
    etag: String,
    mtime: u64,
    size: u64,
    language: String,
    binary: bool,
    image: bool,
    truncated: bool,
    read_only: bool,
    cursor: usize,
    error: Option<String>,
    conflict: Option<ConflictState>,
    remote: Option<RemoteFs>,
    undo: Vec<(String, usize)>,
    redo: Vec<(String, usize)>,
    /// Bumped on every buffer mutation so the find bar knows its cached matches
    /// are stale.
    version: u64,
    /// Markdown tabs can be shown as rendered prose instead of plain text.
    preview: bool,
    /// A preview tab is replaced by the next single-click open and pinned on
    /// double-click or when it becomes dirty.
    tab_preview: bool,
    /// A clean file changed outside the editor. `None` means no conflict.
    external_change: Option<ExternalChange>,
    /// The file no longer exists on disk.
    orphan: bool,
    /// Image files only. `None` means "fit the image to the viewer", `Some`
    /// keeps an absolute scale (1.0 = one image pixel per logical pixel) while
    /// the window is resized. Kept per tab so switching files does not reset
    /// an inspection zoom.
    image_zoom: Option<f32>,
    /// Pan offset of the image centre from the viewer centre, in logical px.
    image_pan: Point<Pixels>,
    /// Side-by-side Git diff. Present only for changed-file tabs, never for
    /// regular files or the read-only unified commit view.
    diff: Option<Rc<RefCell<DiffView>>>,
    /// Workspace-relative path used when saving a diff tab's editable right
    /// side. `OpenFile::path` is a diff label, not a filesystem path.
    save_path: Option<String>,
}

impl OpenFile {
    fn from_content(content: FileContent) -> Self {
        Self {
            path: content.path,
            abs_path: content.abs_path,
            original: content.text.clone(),
            text: content.text,
            eol: content.eol,
            encoding: content.encoding,
            etag: content.etag,
            mtime: content.mtime,
            size: content.size,
            language: content.language,
            binary: content.binary,
            image: content.image,
            truncated: content.truncated,
            read_only: false,
            cursor: 0,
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
        }
    }

    fn from_remote(content: RemoteFile, fs: RemoteFs) -> Self {
        let language = cob_fs::language_for(
            std::path::Path::new(&content.path)
                .extension()
                .and_then(|extension| extension.to_str())
                .unwrap_or(""),
        )
        .to_string();
        let mut abs_path = PathBuf::from(&content.abs_path);
        let mut image = content.image;
        if image && !content.bytes.is_empty() {
            use std::hash::{Hash, Hasher};
            let mut hasher = std::collections::hash_map::DefaultHasher::new();
            content.path.hash(&mut hasher);
            content.size.hash(&mut hasher);
            let extension = std::path::Path::new(&content.path)
                .extension()
                .and_then(|extension| extension.to_str())
                .filter(|extension| extension.chars().all(|ch| ch.is_ascii_alphanumeric()))
                .unwrap_or("img");
            let cache = std::env::temp_dir().join(format!("{}-remote", cob_brand::SLUG));
            let _ = std::fs::create_dir_all(&cache);
            let cached = cache.join(format!("{}.{extension}", hasher.finish()));
            if std::fs::write(&cached, &content.bytes).is_ok() {
                abs_path = cached;
            } else {
                image = false;
            }
        }
        Self {
            path: content.path,
            abs_path,
            original: content.text.clone(),
            text: content.text,
            eol: content.eol,
            encoding: content.encoding,
            etag: content.etag.clone(),
            mtime: content.mtime,
            size: content.size,
            language,
            binary: content.binary,
            image,
            truncated: content.truncated,
            read_only: false,
            cursor: 0,
            error: None,
            conflict: None,
            remote: Some(fs),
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
        }
    }

    fn from_diff(path: &str, diff: cob_git::GitDiff) -> Self {
        Self {
            path: if diff.staged {
                format!("diff (staged): {path}")
            } else {
                format!("diff: {path}")
            },
            abs_path: PathBuf::new(),
            original: diff.text.clone(),
            text: diff.text,
            eol: LineEnding::Lf,
            encoding: TextEncoding::Utf8,
            etag: String::new(),
            mtime: 0,
            size: 0,
            language: "diff".to_string(),
            binary: false,
            image: false,
            truncated: diff.truncated,
            read_only: true,
            cursor: 0,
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
        }
    }

    fn from_file_diff(
        diff: FileDiff,
        orig_path: Option<String>,
        remote: Option<RemoteGit>,
        repo_root: PathBuf,
        working: Option<DiffWorkingFile>,
    ) -> Self {
        let path = if diff.staged {
            format!("diff (staged): {}", diff.path)
        } else {
            format!("diff: {}", diff.path)
        };
        let editable = working.is_some();
        let current_hunk = (!diff.hunks.is_empty()).then_some(0);
        let (text, original, remote_fs, save_path, abs_path, etag, mtime, size, working_text) =
            match working {
                Some(working) => {
                    let size = working.size.max(working.text.len() as u64);
                    let working_text = working.text.clone();
                    let original = working.text.clone();
                    (
                        working.text,
                        original,
                        working.remote,
                        Some(working.save_path),
                        working.abs_path,
                        working.etag,
                        working.mtime,
                        size,
                        working_text,
                    )
                }
                None => (
                    String::new(),
                    String::new(),
                    None,
                    None,
                    PathBuf::new(),
                    String::new(),
                    0,
                    0,
                    String::new(),
                ),
            };
        Self {
            path,
            abs_path,
            original,
            text,
            eol: LineEnding::Lf,
            encoding: TextEncoding::Utf8,
            etag,
            mtime,
            size,
            language: "diff".to_string(),
            binary: !editable && diff.binary,
            image: false,
            truncated: diff.truncated,
            read_only: !editable,
            cursor: 0,
            error: None,
            conflict: None,
            remote: remote_fs,
            undo: Vec::new(),
            redo: Vec::new(),
            version: 0,
            preview: false,
            tab_preview: false,
            external_change: None,
            orphan: false,
            image_zoom: None,
            image_pan: Point::default(),
            diff: Some(Rc::new(RefCell::new(DiffView {
                diff,
                orig_path,
                remote,
                repo_root,
                expanded_gaps: HashSet::new(),
                current_hunk,
                error: None,
                busy: false,
                working_text,
            }))),
            save_path,
        }
    }

    fn dirty(&self) -> bool {
        self.text != self.original
    }

    fn cursor_line_column(&self) -> (usize, usize) {
        let clamped = self.cursor.min(self.text.len());
        let before = &self.text[..clamped];
        let line = before.matches('\n').count();
        let column = before
            .rsplit('\n')
            .next()
            .map(str::chars)
            .map(Iterator::count)
            .unwrap_or(0);
        (line, column)
    }
}

// Image viewer geometry. GPUI lays an `img()` element out at the bitmap's own
// size and `max_w_full`/`max_h_full` clamp each axis independently, which both
// crops large bitmaps and distorts their aspect ratio. The viewer therefore
// paints the bitmap itself into a rectangle computed from the space it
// actually got: `contain` at rest, then scaled around the pointer by Ctrl+wheel.

/// Smallest and largest absolute image scale the viewer allows. 1.0 is one
/// image pixel per logical pixel.
const IMAGE_MIN_SCALE: f32 = 0.01;
const IMAGE_MAX_SCALE: f32 = 32.0;
/// One Ctrl+wheel button step.
const IMAGE_ZOOM_STEP: f32 = 1.2;
/// Buttons are coarser than the wheel so a click is clearly visible.
const IMAGE_ZOOM_BUTTON_STEP: f32 = 1.25;
/// gpui rasterises SVGs into an image whose pixels are this many times the
/// SVG's logical size (`SMOOTH_SVG_SCALE_FACTOR` in gpui).
const IMAGE_SVG_SUPERSAMPLE: f32 = 2.0;

/// Where the viewer painted last frame. Wheel and drag handlers run outside
/// layout, so they take the bounds of the previous frame instead of measuring
/// again. Only `Copy` numbers are stored so the whole value can live in a
/// `Cell` shared between the render and its event listeners.
#[derive(Clone, Copy)]
struct ImageViewerMetrics {
    /// Viewer bounds in window coordinates.
    left: f32,
    top: f32,
    width: f32,
    height: f32,
    /// Logical size of the decoded bitmap.
    natural_width: f32,
    natural_height: f32,
    /// Effective absolute scale used for the painted frame.
    scale: f32,
    /// Effective pan used for the painted frame.
    pan_x: f32,
    pan_y: f32,
    loaded: bool,
}

impl Default for ImageViewerMetrics {
    fn default() -> Self {
        Self {
            left: 0.0,
            top: 0.0,
            width: 0.0,
            height: 0.0,
            natural_width: 0.0,
            natural_height: 0.0,
            scale: 1.0,
            pan_x: 0.0,
            pan_y: 0.0,
            loaded: false,
        }
    }
}

/// Scale that fits the whole image into `viewport` without cropping it. The
/// tighter of the two axes wins; small images keep their native size instead of
/// being blown up until they turn blurry.
fn image_fit_scale(viewport: (f32, f32), natural: (f32, f32)) -> f32 {
    if natural.0 <= 0.0 || natural.1 <= 0.0 || viewport.0 <= 0.0 || viewport.1 <= 0.0 {
        return 1.0;
    }
    (viewport.0 / natural.0)
        .min(viewport.1 / natural.1)
        .min(1.0)
}

/// Keep the image centre close enough to the viewer centre that no empty gap
/// opens up next to an edge that is already inside the viewport. `pan` is the
/// image centre offset from the viewer centre, all in logical pixels.
fn image_clamp_pan(pan: (f32, f32), content: (f32, f32), viewport: (f32, f32)) -> (f32, f32) {
    let max_x = ((content.0 - viewport.0) * 0.5).max(0.0);
    let max_y = ((content.1 - viewport.1) * 0.5).max(0.0);
    (pan.0.clamp(-max_x, max_x), pan.1.clamp(-max_y, max_y))
}

/// Pan that keeps the image point under `cursor` pinned while the scale changes
/// from `from_scale` to `to_scale`. `cursor` and `pan` are relative to the
/// viewer centre.
fn image_anchor_zoom(
    cursor: (f32, f32),
    pan: (f32, f32),
    from_scale: f32,
    to_scale: f32,
) -> (f32, f32) {
    if from_scale <= 0.0 || to_scale <= 0.0 || (from_scale - to_scale).abs() < f32::EPSILON {
        return pan;
    }
    let image_x = (cursor.0 - pan.0) / from_scale;
    let image_y = (cursor.1 - pan.1) / from_scale;
    (cursor.0 - image_x * to_scale, cursor.1 - image_y * to_scale)
}

/// Playback position of an animated image. `gpui::img` advances frames from
/// element state; a canvas has no element state, so the app owns the clock.
#[derive(Default)]
struct ImageAnimation {
    path: String,
    frame: usize,
    last_frame: Option<Instant>,
}

/// Advance the frame of an animated image (and schedule the next repaint).
/// Static images simply return frame 0.
fn image_frame_index(
    animation: &Rc<RefCell<ImageAnimation>>,
    path: &str,
    data: &gpui::RenderImage,
    window: &mut Window,
) -> usize {
    let frame_count = data.frame_count();
    if frame_count <= 1 {
        return 0;
    }
    let mut animation = animation.borrow_mut();
    if animation.path != path {
        animation.path = path.to_string();
        animation.frame = 0;
        animation.last_frame = None;
    }
    let now = Instant::now();
    if let Some(last_frame) = animation.last_frame {
        let delay = Duration::from(data.delay(animation.frame.min(frame_count - 1)));
        if now.duration_since(last_frame) >= delay {
            animation.frame = (animation.frame + 1) % frame_count;
            animation.last_frame = Some(now);
        }
    } else {
        animation.last_frame = Some(now);
    }
    let frame = animation.frame.min(frame_count - 1);
    drop(animation);
    window.request_animation_frame();
    frame
}

#[derive(Clone, Debug)]
struct ImagePanDrag;

/// Dragging an image should pan it, not show a ghost of the file.
struct ImagePanGhost;

impl Render for ImagePanGhost {
    fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        div()
    }
}

const NAV_HISTORY_LIMIT: usize = 100;

/// A caret position the editor can jump back to. Line and column are stored
/// rather than a byte offset because the file can be reloaded from disk before
/// the jump happens.
#[derive(Clone, Debug, PartialEq)]
struct NavPosition {
    path: String,
    line: usize,
    column: usize,
}

/// Alt+Left / Alt+Right history. It lives on the app, not on a single
/// `OpenFile`, because retracing jumps across files is the point.
#[derive(Default)]
struct NavigationHistory {
    back: Vec<NavPosition>,
    forward: Vec<NavPosition>,
}

impl NavigationHistory {
    /// Remember `position` before a deliberate jump to `target`. Jumping to
    /// where the caret already is does not create a step, and repeating the
    /// note for one jump (palette selection -> `open_path`) stays a single
    /// entry.
    fn note(&mut self, position: Option<NavPosition>, target: &NavPosition) {
        let Some(position) = position else {
            return;
        };
        if &position == target || self.back.last() == Some(&position) {
            return;
        }
        push_bounded(&mut self.back, position);
        self.forward.clear();
    }

    fn go_back(&mut self, current: Option<NavPosition>) -> Option<NavPosition> {
        let target = self.back.pop()?;
        if let Some(current) = current {
            if current != target {
                push_bounded(&mut self.forward, current);
            }
        }
        Some(target)
    }

    fn go_forward(&mut self, current: Option<NavPosition>) -> Option<NavPosition> {
        let target = self.forward.pop()?;
        if let Some(current) = current {
            if current != target {
                push_bounded(&mut self.back, current);
            }
        }
        Some(target)
    }
}

fn push_bounded(stack: &mut Vec<NavPosition>, position: NavPosition) {
    stack.push(position);
    if stack.len() > NAV_HISTORY_LIMIT {
        stack.remove(0);
    }
}

/// Fold or unfold one workspace's sessions. Other workspaces keep their own
/// state, so the sidebar behaves like a tree instead of a single accordion.
/// Returns whether the workspace is expanded after the toggle.
fn toggle_workspace_fold(collapsed: &mut HashSet<String>, id: &str) -> bool {
    if collapsed.remove(id) {
        true
    } else {
        collapsed.insert(id.to_string());
        false
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PaletteCommand {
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
    use_key: bool,
    trust_new: bool,
    error: Option<String>,
    busy: bool,
}

#[derive(Clone, Debug)]
enum RenameTarget {
    Tab(String),
    Pane(String),
}

struct RenameState {
    target: RenameTarget,
    input: Entity<TextField>,
}

#[derive(Clone, Debug)]
enum ContextMenuTarget {
    Tab(String),
    Pane {
        tab_id: String,
        pane_id: String,
    },
    Files {
        remote: bool,
        /// The row that was right-clicked, if any. Used as the paste target.
        target: Option<String>,
    },
    GitCommit,
    GitResource {
        section: ScmSectionKind,
        path: String,
    },
}

struct ContextMenuState {
    x: f32,
    y: f32,
    target: ContextMenuTarget,
}

/// A move that would overwrite existing entries. Copy conflicts auto-rename;
/// moves ask first, matching VS Code's drag-and-drop behavior.
#[derive(Clone, Debug)]
struct PendingMoveConflict {
    clipboard: FileClipboard,
    target_dir: String,
    clear_cut: bool,
}

struct SidebarSession {
    workspace_id: String,
    tab_id: String,
    pane_id: String,
    title: String,
    status: SessionStatus,
    kind: String,
    active: bool,
}

/// A decoration painted before the file name: a one-letter badge with its
/// color and an optional hover tooltip (full Git status, path, rename source).
#[derive(Clone)]
struct FileBadge {
    label: String,
    color: u32,
    tooltip: Option<String>,
}

/// Minimal multi-line text tooltip for decorations.
struct TextTooltip {
    lines: Vec<String>,
}

impl Render for TextTooltip {
    fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .flex()
            .flex_col()
            .gap_1()
            .px_2()
            .py_1()
            .max_w(px(420.0))
            .bg(rgba(theme::panel_alt()))
            .border_1()
            .border_color(rgba(theme::border_strong()))
            .text_xs()
            .text_color(rgba(theme::text_secondary()))
            .children(self.lines.iter().cloned().map(|line| div().child(line)))
    }
}

#[derive(Clone)]
enum FileListRow {
    OpenEditorsHeader,
    OpenEditor {
        index: usize,
    },
    InlineNew {
        parent: String,
        directory: bool,
    },
    Tree {
        path: String,
        name: String,
        depth: usize,
        kind: ExplorerKind,
        expanded: bool,
        selected: bool,
        has_error: bool,
        has_nested: bool,
        badge: Option<FileBadge>,
        editing: bool,
        ordered: Rc<Vec<String>>,
    },
}

enum GitTreeRow<'a> {
    Dir {
        depth: usize,
        name: String,
        key: String,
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
        depth: usize,
        name: String,
        key: String,
        count: usize,
        collapsed: bool,
    },
    File {
        section: ScmSectionKind,
        depth: usize,
        name: String,
        path: String,
    },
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

#[derive(Clone, Debug)]
struct SplitDrag {
    tab_id: String,
    split_id: String,
}

#[derive(Clone, Debug)]
struct SidebarResizeDrag;

#[derive(Clone, Debug)]
struct EditorResizeDrag;

#[derive(Clone, Debug)]
struct DockResizeDrag;

struct DragGhost;

#[derive(Clone, Debug)]
struct FileDrag {
    remote: bool,
    /// Absolute root the paths are relative to (workspace root or Git repo
    /// root), so a drop can build a path even outside the pane's workspace.
    root: String,
    paths: Vec<String>,
    label: String,
}

struct FileDragGhost {
    label: String,
}

impl Render for FileDragGhost {
    fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .px_2()
            .py_1()
            .rounded_md()
            .bg(rgba(theme::panel()))
            .border_1()
            .border_color(rgba(theme::accent_border()))
            .text_xs()
            .text_color(rgba(theme::text()))
            .child(self.label.clone())
    }
}

impl Render for DragGhost {
    fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        div().w(px(2.0)).h(px(28.0)).bg(rgba(theme::accent()))
    }
}

fn collect_sidebar_sessions(
    workspace_id: &str,
    layout: &Layout,
    panes: Option<&HashMap<String, PaneRuntime>>,
    stored: Option<&StoredSpace>,
    active_workspace: bool,
    cx: &Context<CobDeckApp>,
) -> Vec<SidebarSession> {
    let mut sessions = Vec::new();
    for tab in &layout.tabs {
        for pane_id in tab.leaves() {
            let (title, status, kind) =
                if let Some(pane) = panes.and_then(|panes| panes.get(pane_id)) {
                    (
                        pane.title.clone(),
                        pane.view.read(cx).meta.status,
                        match pane.kind {
                            SessionKind::Local => "local",
                            SessionKind::Ssh => "ssh",
                        },
                    )
                } else if let Some(pane) = stored.and_then(|space| space.panes.get(pane_id)) {
                    (
                        pane.title.clone(),
                        SessionStatus::Idle,
                        if pane.local { "local" } else { "ssh" },
                    )
                } else {
                    continue;
                };
            sessions.push(SidebarSession {
                workspace_id: workspace_id.to_string(),
                tab_id: tab.id.clone(),
                pane_id: pane_id.to_string(),
                title,
                status,
                kind: kind.to_string(),
                active: active_workspace
                    && layout.active_tab.as_deref() == Some(tab.id.as_str())
                    && tab.active_pane.as_deref() == Some(pane_id),
            });
        }
    }
    sessions
}

pub struct CobDeckApp {
    layout: Layout,
    panes: HashMap<String, PaneRuntime>,
    next_id: u64,
    ssh: SshForm,
    show_ssh: bool,
    rename: Option<RenameState>,
    context_menu: Option<ContextMenuState>,
    focus_pending: Option<String>,
    error: Option<String>,
    prefix_active: bool,
    prefix_since: Instant,
    sidebar_open: bool,
    agents: Vec<AgentView>,
    agents_scanning: bool,
    remote_agents: Vec<AgentView>,
    remote_agents_scanning: bool,
    remote_agents_root: Option<String>,
    workspaces: WorkspaceSet,
    /// Recent workspaces and saved SSH sessions.
    connections: Connections,
    /// Workspaces whose session list is folded in the sidebar. Absent means
    /// expanded, so a fresh launch keeps every workspace's sessions visible.
    collapsed_workspaces: HashSet<String>,
    spaces: HashMap<String, SpaceRuntime>,
    state_path: PathBuf,
    workspace_input: Option<Entity<TextField>>,
    workspace_error: Option<String>,
    exclude_input: Entity<TextField>,
    pending_workspace_close: Option<String>,
    /// A discard click waiting for confirmation in the modal.
    pending_discard: Option<PendingDiscard>,
    pending_move_conflict: Option<PendingMoveConflict>,
    fs: Option<LocalFs>,
    files_watcher: Option<RecommendedWatcher>,
    files_focus: gpui::FocusHandle,
    file_tree_scroll: UniformListScrollHandle,
    remote_tree_scroll: UniformListScrollHandle,
    file_tree: FileTreeState,
    tree_filter: Entity<TextField>,
    file_clipboard: Option<FileClipboard>,
    file_undo: UndoStack,
    file_search: FileSearchState,
    file_dialog: Option<FileDialog>,
    inline_file_edit: Option<InlineFileEdit>,
    inline_file_generation: u64,
    open_editors_collapsed: bool,
    custom_agent_form: Option<CustomAgentForm>,
    file_error: Option<String>,
    remote_tree: RemoteTreeState,
    focus_editor_pending: bool,
    show_dock: bool,
    dock_tab: DockTab,
    editors: Vec<OpenFile>,
    active_editor: usize,
    nav: NavigationHistory,
    editor_focus: gpui::FocusHandle,
    editor_scroll: ScrollHandle,
    preview_scroll: ScrollHandle,
    /// Scroll position of the hunk staging dialog's list.
    hunk_scroll: ScrollHandle,
    find: FindState,
    editor_ime_marked: Option<Range<usize>>,
    editor_fullscreen: bool,
    /// Mouse position and image pan when the current image pan drag started.
    image_drag_origin: Option<(Point<Pixels>, Point<Pixels>)>,
    image_animation: Rc<RefCell<ImageAnimation>>,
    autosave_generation: u64,
    git: Option<GitRepo>,
    git_status: Option<GitStatus>,
    /// Virtualized SCM list scroll position.
    git_scroll: UniformListScrollHandle,
    /// Cached flattened SCM rows. Dragging the editor splitter re-renders the
    /// dock every frame; rebuilding a tree for thousands of paths on each
    /// frame is what made resizing feel sluggish.
    git_rows_revision: u64,
    git_rows_cache: RefCell<(u64, Rc<Vec<GitPanelRow>>)>,
    quick_diff_marks: HashMap<String, Vec<QuickDiffMark>>,
    git_error: Option<String>,
    git_message: Entity<TextField>,
    git_branches: Vec<String>,
    git_branch_details: Vec<GitBranch>,
    git_log: Vec<GitCommit>,
    git_stashes: Vec<GitStash>,
    git_stashes_open: bool,
    git_worktrees: Vec<GitWorktree>,
    git_worktrees_open: bool,
    worktree_branch_input: Option<Entity<TextField>>,
    worktree_path_input: Option<Entity<TextField>>,
    worktree_create_branch: bool,
    worktree_error: Option<String>,
    /// Commits that touched the active editor file (`git log --follow`).
    git_timeline: Vec<GitCommit>,
    git_timeline_path: Option<String>,
    git_timeline_open: bool,
    git_timeline_generation: u64,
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
    hunks: Option<HunkView>,
    palette_open: bool,
    palette_input: Entity<TextField>,
    palette_query: String,
    palette_results: Vec<PaletteItem>,
    palette_index: usize,
    palette_error: Option<String>,
    palette_generation: u64,
    palette_busy: bool,
    /// Read-only "Explain agent state" overlay for the active pane.
    agent_explain_open: bool,
    stored_layouts: LayoutStore,
    workspace_states: WorkspaceStateStore,
    workspace_state_path: PathBuf,
    settings: AppSettings,
    settings_path: PathBuf,
    starship: Option<starship::Tools>,
    show_settings: bool,
    settings_tab: SettingsTab,
    theme_menu_open: bool,
    prompt_menu_open: bool,
    new_tab_input: Option<Entity<TextField>>,
    recording_shortcut: Option<String>,
    last_window_size: Option<(f32, f32)>,
    last_window_save: Instant,
    /// Last observed activation state, for `on_window_change` auto save.
    last_window_active: bool,
}

impl CobDeckApp {
    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let state_path = app_state_path();
        let fallback_root = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
        let workspaces = WorkspaceSet::load_or_default(&state_path, fallback_root);
        let connections = Connections::load(&state_path);
        let stored_layouts = load_layout_store(&state_path);
        let workspace_state_path = state_path.with_file_name("workspace-state.json");
        let workspace_states = load_workspace_states(&workspace_state_path);
        let settings_path = cob_config::settings_path(&state_path);
        let settings = AppSettings::load_or_default(&settings_path);
        theme::set_theme(settings.theme);
        let starship = starship::install(&state_path);
        if let Some(tools) = &starship {
            tools.set_theme(settings.shell_prompt);
        }

        let ssh = SshForm {
            host: cx.new(|cx| TextField::new("", "hostname or IP", false, cx)),
            port: cx.new(|cx| TextField::new("22", "22", false, cx)),
            user: cx.new(|cx| TextField::new(default_user(), "user", false, cx)),
            password: cx.new(|cx| TextField::new("", "password or key passphrase", true, cx)),
            key_path: cx.new(|cx| TextField::new("", "~/.ssh/id_ed25519", false, cx)),
            use_key: false,
            trust_new: false,
            error: None,
            busy: false,
        };
        let files_focus = cx.focus_handle();
        let editor_focus = cx.focus_handle();
        let editor_scroll = ScrollHandle::new();
        let preview_scroll = ScrollHandle::new();
        let hunk_scroll = ScrollHandle::new();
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
        let tree_filter = cx.new(|cx| TextField::new("", "filter files", false, cx).compact());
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
        let find_query = cx.new(|cx| TextField::new("", "find", false, cx));
        let find_replacement = cx.new(|cx| TextField::new("", "replace with", false, cx));
        let exclude_input =
            cx.new(|cx| TextField::new(settings.exclude.join(", "), "*.log, dist/", false, cx));
        let mut app = Self {
            layout: Layout::new(),
            panes: HashMap::new(),
            next_id: 0,
            ssh,
            show_ssh: false,
            rename: None,
            context_menu: None,
            focus_pending: None,
            error: None,
            prefix_active: false,
            prefix_since: Instant::now(),
            sidebar_open: true,
            agents: Vec::new(),
            agents_scanning: false,
            remote_agents: Vec::new(),
            remote_agents_scanning: false,
            remote_agents_root: None,
            workspaces,
            connections,
            collapsed_workspaces: HashSet::new(),
            spaces: HashMap::new(),
            state_path,
            workspace_input: None,
            workspace_error: None,
            exclude_input,
            pending_workspace_close: None,
            pending_discard: None,
            pending_move_conflict: None,
            fs: None,
            files_watcher: None,
            files_focus,
            file_tree_scroll: UniformListScrollHandle::new(),
            remote_tree_scroll: UniformListScrollHandle::new(),
            file_tree: FileTreeState::default(),
            tree_filter,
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
                signature: String::new(),
                context: String::new(),
                results: Vec::new(),
                index: 0,
                busy: false,
                error: None,
                notice: None,
                truncated: false,
                timed_out: false,
                generation: 0,
                collapsed_files: HashSet::new(),
                history: Vec::new(),
                history_open: false,
                replace_undo: None,
            },
            file_dialog: None,
            inline_file_edit: None,
            inline_file_generation: 0,
            open_editors_collapsed: false,
            custom_agent_form: None,
            file_error: None,
            remote_tree: RemoteTreeState::default(),
            focus_editor_pending: false,
            show_dock: true,
            dock_tab: DockTab::Files,
            editors: Vec::new(),
            active_editor: 0,
            nav: NavigationHistory::default(),
            editor_focus,
            editor_scroll,
            preview_scroll,
            hunk_scroll,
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
                index: None,
                signature: None,
            },
            editor_ime_marked: None,
            editor_fullscreen: false,
            image_drag_origin: None,
            image_animation: Rc::new(RefCell::new(ImageAnimation::default())),
            autosave_generation: 0,
            git: None,
            git_status: None,
            git_scroll: UniformListScrollHandle::new(),
            git_rows_revision: 1,
            git_rows_cache: RefCell::new((0, Rc::new(Vec::new()))),
            quick_diff_marks: HashMap::new(),
            git_error: None,
            git_message,
            git_branches: Vec::new(),
            git_branch_details: Vec::new(),
            git_log: Vec::new(),
            git_stashes: Vec::new(),
            git_stashes_open: false,
            git_worktrees: Vec::new(),
            git_worktrees_open: false,
            worktree_branch_input: None,
            worktree_path_input: None,
            worktree_create_branch: true,
            worktree_error: None,
            git_timeline: Vec::new(),
            git_timeline_path: None,
            git_timeline_open: true,
            git_timeline_generation: 0,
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
            hunks: None,
            palette_open: false,
            palette_input,
            palette_query: String::new(),
            palette_results: Vec::new(),
            palette_index: 0,
            palette_error: None,
            palette_generation: 0,
            palette_busy: false,
            agent_explain_open: false,
            stored_layouts,
            workspace_states,
            workspace_state_path,
            settings,
            settings_path,
            starship,
            show_settings: false,
            settings_tab: SettingsTab::General,
            theme_menu_open: false,
            prompt_menu_open: false,
            new_tab_input: None,
            recording_shortcut: None,
            last_window_size: None,
            last_window_save: Instant::now() - Duration::from_secs(1),
            last_window_active: true,
        };
        if !app.restore_active_layout(window, cx) {
            app.spawn_local_tab(window, cx);
        }
        app.apply_font_size(cx);
        app.sync_workspace_fs(cx);
        if let Some(id) = app.workspaces.active_id().map(str::to_string) {
            app.restore_workspace_editors(&id);
        }
        app.seed_connections();
        app.persist_state();
        app.persist_layouts();
        app.scan_agents(cx);
        app
    }

    fn next_id(&mut self, prefix: &str) -> String {
        self.next_id += 1;
        format!("{prefix}{}", self.next_id)
    }

    fn active_file(&self) -> Option<&OpenFile> {
        self.editors.get(self.active_editor)
    }

    fn active_file_mut(&mut self) -> Option<&mut OpenFile> {
        self.editors.get_mut(self.active_editor)
    }

    fn set_active_file(&mut self, mut file: OpenFile, preview: bool, cx: &mut Context<Self>) {
        if matches!(self.settings.editor.auto_save, AutoSaveMode::OnFocusChange) {
            let previous = self.active_editor;
            if self
                .editors
                .get(previous)
                .is_some_and(|existing| existing.dirty())
            {
                let _ = self.save_file_at(previous, false, cx);
            }
        }
        file.tab_preview = preview;
        if let Some(index) = self
            .editors
            .iter()
            .position(|existing| existing.path == file.path)
        {
            self.editors[index] = file;
            self.active_editor = index;
        } else if preview
            && let Some(index) = self
                .editors
                .iter()
                .position(|existing| existing.tab_preview && !existing.dirty())
        {
            // A preview tab is a single reusable slot, like VS Code's.
            self.editors[index] = file;
            self.active_editor = index;
        } else {
            self.editors.push(file);
            self.active_editor = self.editors.len() - 1;
        }
        self.focus_editor_pending = true;
        self.editor_scroll.scroll_to_item(0);
        self.refresh_quick_diff();
        self.sync_git_timeline(cx, false);
    }

    fn close_editor_at(&mut self, index: usize, cx: &mut Context<Self>) {
        if index >= self.editors.len() {
            return;
        }
        if self.editors[index].dirty() && !self.save_file_at(index, false, cx) {
            self.active_editor = index;
            cx.notify();
            return;
        }
        self.editors.remove(index);
        self.active_editor = self.active_editor.min(self.editors.len().saturating_sub(1));
        if self.editors.is_empty() {
            self.editor_fullscreen = false;
            // Closing the last file returns the keyboard to the terminal, the
            // way a normal IDE does, instead of leaving focus on a dead handle.
            self.focus_pending = self.layout.active().and_then(|tab| tab.active_pane.clone());
        } else {
            self.focus_editor_pending = true;
        }
        cx.notify();
    }

    fn unique_title(&self, base: &str) -> String {
        let exists = |title: &str| {
            self.panes.values().any(|pane| pane.title == title)
                || self.layout.tabs.iter().any(|tab| tab.title == title)
        };
        if !exists(base) {
            return base.to_string();
        }
        let mut index = 2;
        loop {
            let candidate = format!("{base} #{index}");
            if !exists(&candidate) {
                return candidate;
            }
            index += 1;
        }
    }

    fn active_pane(&self) -> Option<&PaneRuntime> {
        let tab = self.layout.active()?;
        tab.active_pane
            .as_deref()
            .and_then(|pane_id| self.panes.get(pane_id))
    }

    /// Whether keyboard focus currently sits in a terminal pane. A pane can be
    /// focused without being the layout's active pane (for example after
    /// clicking its text area), so inspect the focus handles directly.
    fn terminal_has_focus(&self, window: &Window, cx: &gpui::App) -> bool {
        self.panes
            .values()
            .any(|pane| pane.view.read(cx).focus_handle.is_focused(window))
    }

    /// Whether a dialog or the command palette is capturing keys, in which
    /// case editor navigation shortcuts should leave the keys alone.
    fn modal_is_open(&self) -> bool {
        self.palette_open
            || self.agent_explain_open
            || self.show_settings
            || self.show_ssh
            || self.rename.is_some()
            || self.workspace_input.is_some()
            || self.file_dialog.is_some()
            || self.inline_file_edit.is_some()
            || self.new_tab_input.is_some()
            || self.custom_agent_form.is_some()
            || self.hunks.is_some()
            || self.pending_workspace_close.is_some()
            || self.pending_discard.is_some()
    }

    fn active_ids(&self) -> Option<(String, String)> {
        let tab = self.layout.active()?;
        let pane = tab.active_pane.clone()?;
        Some((tab.id.clone(), pane))
    }

    fn active_remote(&self) -> Option<RemoteFs> {
        let (_, pane_id) = self.active_ids()?;
        self.panes.get(&pane_id)?.remote_fs.clone()
    }

    fn active_remote_git(&self) -> Option<RemoteGit> {
        let (_, pane_id) = self.active_ids()?;
        let pane = self.panes.get(&pane_id)?;
        Some(RemoteGit {
            control: pane.ssh_control.clone()?,
            root: pane.remote_root.clone()?,
        })
    }

    /// Directory a new local shell should start in.
    ///
    /// Every tab belongs to the active workspace, so the workspace root wins
    /// even when the pane a split starts from was launched elsewhere. Saved
    /// layouts used to keep whatever directory the app happened to run in, so
    /// preferring the pane's own directory would keep resurrecting that stale
    /// path. The pane directory and the process directory only matter for
    /// layouts restored without a workspace.
    fn shell_cwd(&self, pane_cwd: Option<PathBuf>) -> Option<PathBuf> {
        preferred_shell_cwd(
            self.workspaces.active_root(),
            pane_cwd,
            std::env::current_dir().ok(),
        )
    }

    /// Tell a local shell where the app's writable state lives. PSReadLine
    /// keeps its history under `%APPDATA%`, which sandboxed or policy-restricted
    /// launches cannot write, and then prints a history error after every
    /// command; the shell moves history here when its default path is denied.
    fn shell_env(&self) -> Vec<(String, String)> {
        self.state_path
            .parent()
            .map(|dir| {
                vec![(
                    cob_brand::STATE_DIR_ENV.to_string(),
                    dir.to_string_lossy().into_owned(),
                )]
            })
            .unwrap_or_default()
    }

    fn spawn_local_tab(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        self.spawn_local_tab_named(None, window, cx)
    }

    fn spawn_local_tab_named(
        &mut self,
        name: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let cwd = self.shell_cwd(self.active_pane().and_then(|pane| pane.cwd.clone()));
        match self.spawn_local_pane(window, cx, cwd) {
            Ok(pane_id) => {
                let title = name
                    .filter(|name| !name.trim().is_empty())
                    .or_else(|| self.panes.get(&pane_id).map(|pane| pane.title.clone()))
                    .unwrap_or_else(|| "shell".to_string());
                let tab_id = self.next_id("t");
                self.layout
                    .add_tab(TabLayout::new(tab_id, title, pane_id.clone()));
                self.focus_pending = Some(pane_id);
                self.error = None;
                self.persist_layouts();
                cx.notify();
                true
            }
            Err(error) => {
                self.error = Some(error);
                cx.notify();
                false
            }
        }
    }

    fn next_tab_name(&self) -> String {
        let used: std::collections::HashSet<&str> = self
            .layout
            .tabs
            .iter()
            .map(|tab| tab.title.as_str())
            .collect();
        let mut number = 1usize;
        loop {
            let candidate = number.to_string();
            if !used.contains(candidate.as_str()) {
                return candidate;
            }
            number += 1;
        }
    }

    fn open_new_tab_dialog(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let default_name = self.next_tab_name();
        let input =
            cx.new(|cx| TextField::new(default_name, "tab name", false, cx).select_all_on_type());
        input.read(cx).focus(window);
        self.new_tab_input = Some(input);
        cx.notify();
    }

    fn commit_new_tab(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(input) = self.new_tab_input.clone() else {
            return;
        };
        let typed = input.read(cx).value().trim().to_string();
        let name = if typed.is_empty() {
            self.next_tab_name()
        } else {
            typed
        };
        if self.spawn_local_tab_named(Some(name), window, cx) {
            self.new_tab_input = None;
        }
        cx.notify();
    }

    fn spawn_local_pane(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
        cwd: Option<PathBuf>,
    ) -> Result<String, String> {
        let cwd = cwd.or_else(|| self.shell_cwd(None));
        let config = SessionConfig {
            cwd,
            env: self.shell_env(),
            cols: 100,
            rows: 28,
            label: String::new(),
            starship: self.starship_launch(),
            ..SessionConfig::default()
        };
        self.spawn_pane_config(window, cx, config)
    }

    fn spawn_pane_config(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
        config: SessionConfig,
    ) -> Result<String, String> {
        let program = config.program.clone();
        let args = config.args.clone();
        let cwd = config.cwd.clone();
        let handle = Arc::new(spawn_local(config).map_err(|error| format!("{error:#}"))?);
        let title = self.unique_title(&handle.label);
        let kind = handle.kind;
        let view = cx.new(|cx| TerminalView::new(handle.clone(), cx));
        let font_size = self.settings.font_size;
        view.update(cx, |view, cx| {
            view.font_size = font_size;
            cx.notify();
        });
        view.read(cx).focus(window);
        let pane_id = self.next_id("p");
        self.panes.insert(
            pane_id.clone(),
            PaneRuntime {
                session: handle,
                view,
                title,
                kind,
                cwd,
                program,
                args,
                ssh_control: None,
                ssh_ip: None,
                remote_fs: None,
                remote_root: None,
            },
        );
        Ok(pane_id)
    }

    fn split_pane(
        &mut self,
        tab_id: String,
        pane_id: String,
        direction: SplitDirection,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(pane) = self.panes.get(&pane_id) else {
            return;
        };
        if pane.kind != SessionKind::Local {
            self.error =
                Some("SSH split needs a saved connection profile (next milestone).".into());
            cx.notify();
            return;
        }
        let cwd = self.shell_cwd(pane.cwd.clone());
        match self.spawn_local_pane(window, cx, cwd) {
            Ok(new_pane_id) => {
                let split_id = self.next_id("s");
                if self.layout.split_pane(
                    &tab_id,
                    &pane_id,
                    direction,
                    split_id,
                    new_pane_id.clone(),
                    0.5,
                ) {
                    self.layout.set_active_pane(&tab_id, &new_pane_id);
                    self.focus_pending = Some(new_pane_id);
                } else {
                    self.close_pane(&new_pane_id, cx);
                }
                self.error = None;
            }
            Err(error) => self.error = Some(error),
        }
        self.persist_layouts();
        cx.notify();
    }

    fn close_pane(&mut self, pane_id: &str, cx: &mut Context<Self>) {
        let Some(tab) = self.layout.pane_tab(pane_id).cloned() else {
            return;
        };
        if let Some(pane) = self.panes.remove(pane_id) {
            pane.session.kill();
        }
        self.layout.remove_pane(&tab.id, pane_id);
        if self.layout.tab(&tab.id).is_some_and(|tab| tab.is_empty()) {
            self.layout.remove_tab(&tab.id);
        }
        self.focus_pending = self.layout.active().and_then(|tab| tab.active_pane.clone());
        self.persist_layouts();
        cx.notify();
    }

    fn close_tab(&mut self, tab_id: &str, cx: &mut Context<Self>) {
        let leaves: Vec<String> = self
            .layout
            .tab(tab_id)
            .map(|tab| tab.leaves().into_iter().map(str::to_string).collect())
            .unwrap_or_default();
        for pane_id in leaves {
            if let Some(pane) = self.panes.remove(&pane_id) {
                pane.session.kill();
            }
        }
        self.layout.remove_tab(tab_id);
        self.focus_pending = self.layout.active().and_then(|tab| tab.active_pane.clone());
        self.persist_layouts();
        cx.notify();
    }

    fn activate_tab(&mut self, tab_id: &str, window: &mut Window, cx: &mut Context<Self>) {
        if self.layout.activate_tab(tab_id) {
            if let Some(pane_id) = self
                .layout
                .tab(tab_id)
                .and_then(|tab| tab.active_pane.clone())
            {
                self.focus_pending = Some(pane_id);
            }
            self.focus_active(window, cx);
            self.sync_git();
            self.sync_remote_tree(cx);
            if self.active_remote_git().is_some() {
                self.scan_remote_agents(cx);
            }
            if self.dock_tab == DockTab::Git {
                self.refresh_git(cx);
            }
            self.persist_layouts();
            cx.notify();
        }
    }

    fn activate_pane(
        &mut self,
        tab_id: &str,
        pane_id: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.layout.set_active_pane(tab_id, pane_id) {
            if let Some(pane) = self.panes.get(pane_id) {
                pane.view.read(cx).focus(window);
            }
            self.sync_git();
            self.sync_remote_tree(cx);
            if self.active_remote_git().is_some() {
                self.scan_remote_agents(cx);
            }
            if self.dock_tab == DockTab::Git {
                self.refresh_git(cx);
            }
            self.persist_layouts();
            cx.notify();
        }
    }

    fn focus_active(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some((_, pane_id)) = self.active_ids() {
            if let Some(pane) = self.panes.get(&pane_id) {
                pane.view.read(cx).focus(window);
            }
            self.focus_pending = None;
        }
    }

    fn split_active(
        &mut self,
        direction: SplitDirection,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some((tab_id, pane_id)) = self.active_ids() {
            self.split_pane(tab_id, pane_id, direction, window, cx);
        }
    }

    fn next_tab(&mut self, forward: bool, window: &mut Window, cx: &mut Context<Self>) {
        if self.layout.tabs.is_empty() {
            return;
        }
        let current = self
            .layout
            .tabs
            .iter()
            .position(|tab| Some(tab.id.as_str()) == self.layout.active_tab.as_deref())
            .unwrap_or(0);
        let len = self.layout.tabs.len();
        let next = if forward {
            (current + 1) % len
        } else {
            (current + len - 1) % len
        };
        let tab_id = self.layout.tabs[next].id.clone();
        self.activate_tab(&tab_id, window, cx);
    }

    fn focus_next_pane(&mut self, forward: bool, window: &mut Window, cx: &mut Context<Self>) {
        let Some(tab) = self.layout.active() else {
            return;
        };
        let leaves: Vec<String> = tab.leaves().into_iter().map(str::to_string).collect();
        if leaves.is_empty() {
            return;
        }
        let current = tab
            .active_pane
            .as_ref()
            .and_then(|active| leaves.iter().position(|pane| pane == active))
            .unwrap_or(0);
        let next = if forward {
            (current + 1) % leaves.len()
        } else {
            (current + leaves.len() - 1) % leaves.len()
        };
        let tab_id = tab.id.clone();
        let pane_id = leaves[next].clone();
        self.activate_pane(&tab_id, &pane_id, window, cx);
    }

    fn capture_key(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        if event.is_held {
            return;
        }
        let keystroke = &event.keystroke;
        let ctrl = keystroke.modifiers.control || keystroke.modifiers.platform;
        let shift = keystroke.modifiers.shift;
        let key = keystroke.key.to_ascii_lowercase();
        let typed = keystroke
            .key_char
            .as_deref()
            .and_then(|text| text.chars().next())
            .or_else(|| keystroke.key.chars().next());

        if let Some(action) = self.recording_shortcut.clone() {
            if key == "escape" {
                self.recording_shortcut = None;
            } else if ctrl || keystroke.modifiers.alt || keystroke.modifiers.platform {
                let chord = format_shortcut(keystroke);
                self.settings.shortcuts.insert(action, chord);
                self.recording_shortcut = None;
                self.save_settings();
            }
            cx.stop_propagation();
            cx.notify();
            return;
        }

        // The worktree form owns Enter/Escape while it is open; typing still
        // reaches the focused field.
        if self.worktree_branch_input.is_some() {
            if key == "escape" {
                self.cancel_new_worktree(cx);
                cx.stop_propagation();
                return;
            }
            if key == "enter" {
                self.commit_new_worktree(cx);
                cx.stop_propagation();
                return;
            }
        }

        if self.agent_explain_open {
            if key == "escape" {
                self.agent_explain_open = false;
                cx.notify();
            }
            cx.stop_propagation();
            return;
        }

        if self.pending_discard.is_some() {
            if key == "escape" {
                self.pending_discard = None;
                cx.stop_propagation();
                cx.notify();
            }
            return;
        }

        if self.pending_move_conflict.is_some() {
            if key == "escape" {
                self.pending_move_conflict = None;
                cx.stop_propagation();
                cx.notify();
            }
            return;
        }

        if self.pending_workspace_close.is_some() {
            if key == "escape" {
                self.pending_workspace_close = None;
                cx.stop_propagation();
                cx.notify();
            }
            return;
        }

        if self.new_tab_input.is_some() {
            if key == "escape" {
                self.new_tab_input = None;
                cx.stop_propagation();
                cx.notify();
            } else if key == "enter" {
                self.commit_new_tab(window, cx);
                cx.stop_propagation();
            }
            return;
        }

        if self.show_ssh {
            if key == "escape" {
                self.close_ssh(cx);
                cx.stop_propagation();
                cx.notify();
            } else if key == "enter" && !self.ssh.busy {
                self.connect_ssh(cx);
                cx.stop_propagation();
            }
            return;
        }

        if self.workspace_input.is_some() {
            if key == "escape" {
                self.workspace_input = None;
                self.workspace_error = None;
                cx.stop_propagation();
                cx.notify();
            } else if key == "enter" {
                self.commit_workspace(window, cx);
                cx.stop_propagation();
            }
            return;
        }

        // The inline FILES editor owns Enter/Escape; every other key still
        // reaches its text field. Returning here also keeps global shortcuts
        // (F2, Delete, Ctrl+W, ...) from firing while a name is being typed.
        let inline_state = self.inline_file_edit.as_ref().map(|edit| {
            let input = edit.input.read(cx);
            (input.is_focused(window), input.is_composing())
        });
        if let Some((focused, composing)) = inline_state {
            if focused {
                // Enter/Escape belong to the IME while a composition is active.
                if composing {
                    return;
                }
                if key == "escape" {
                    self.clear_inline_file_error();
                    self.inline_file_edit = None;
                    window.focus(&self.files_focus);
                    cx.stop_propagation();
                    cx.notify();
                } else if key == "enter" {
                    self.commit_inline_file_edit(window, cx);
                    if self.inline_file_edit.is_none() {
                        window.focus(&self.files_focus);
                    }
                    cx.stop_propagation();
                }
                return;
            }
            // Focus moved elsewhere (editor, terminal, tab). Drop the stale
            // editor instead of swallowing the next shortcut; Escape still
            // cancels explicitly.
            self.clear_inline_file_error();
            self.inline_file_edit = None;
            cx.notify();
            if key == "escape" {
                cx.stop_propagation();
                return;
            }
        }

        if self.file_dialog.is_some() {
            if key == "escape" {
                self.file_dialog = None;
                self.file_error = None;
                cx.stop_propagation();
                cx.notify();
            } else if key == "enter" {
                self.commit_file_dialog(cx);
                cx.stop_propagation();
            }
            return;
        }

        // Ctrl+Enter commits from the SCM input, matching VS Code.
        if ctrl && key == "enter" && self.git_message.read(cx).is_focused(window) {
            self.git_commit(cx);
            cx.stop_propagation();
            cx.notify();
            return;
        }

        // F2/Delete follow VS Code only while the FILES tree itself has focus,
        // so a focused terminal still receives those keys.
        if self.show_dock
            && self.dock_tab == DockTab::Files
            && self.files_focus.is_focused(window)
            && !self.modal_is_open()
        {
            let remote = self.active_remote().is_some();
            if ctrl && !shift && key == "a" {
                if remote {
                    self.remote_tree.explorer.select_all_visible();
                } else {
                    self.file_tree.explorer.select_all_visible();
                }
                cx.stop_propagation();
                cx.notify();
                return;
            }
            if ctrl && !shift && (key == "c" || key == "x") {
                let paths = if remote {
                    self.remote_tree.explorer.selected_paths()
                } else {
                    self.file_tree.explorer.selected_paths()
                };
                if !paths.is_empty() {
                    // Ctrl+X stays in-app: a CF_HDROP cut needs the private
                    // preferred-drop-effect format to move instead of copy.
                    if !remote && key == "c" {
                        self.copy_local_files_to_system_clipboard(&paths, remote);
                    }
                    self.file_clipboard = Some(FileClipboard {
                        paths,
                        cut: key == "x",
                        remote,
                    });
                }
                cx.stop_propagation();
                cx.notify();
                return;
            }
            if ctrl && !shift && key == "v" {
                let can_paste = self.file_clipboard.as_ref().is_some_and(|clipboard| {
                    clipboard.remote == remote && !clipboard.paths.is_empty()
                });
                if can_paste {
                    let target = self.paste_target_from_selection(remote);
                    self.paste_files(target, cx);
                }
                cx.stop_propagation();
                cx.notify();
                return;
            }
            if !remote && ctrl && !shift && key == "z" {
                self.undo_file_operation(cx);
                cx.stop_propagation();
                return;
            }
            match key.as_str() {
                "f2" => {
                    self.start_inline_file_rename(remote, window, cx);
                    cx.stop_propagation();
                    return;
                }
                "delete" => {
                    let selected = if remote {
                        self.remote_tree.selected_path().map(str::to_string)
                    } else {
                        self.file_tree.selected_path().map(str::to_string)
                    };
                    if let Some(path) = selected {
                        self.open_file_delete_dialog(path, cx);
                    }
                    cx.stop_propagation();
                    return;
                }
                _ => {}
            }
        }

        // A focused terminal owns bare Ctrl+letter chords: readline-style
        // shells bind them to editing commands (Ctrl+A/E/K/U/W, history
        // navigation, ...). App shortcuts keep working with Shift or Alt, and
        // Ctrl+Shift+P still opens the palette.
        let terminal_focused = self.terminal_has_focus(window, cx);
        if terminal_focused
            && keystroke.modifiers.control
            && keystroke.modifiers.alt
            && !shift
            && !keystroke.modifiers.platform
            && key == "b"
        {
            // Ctrl+B belongs to the shell (backward-char), so the pane prefix
            // moves to Ctrl+Alt+B while a terminal has focus.
            self.prefix_active = true;
            self.prefix_since = Instant::now();
            cx.stop_propagation();
            cx.notify();
            return;
        }
        if terminal_focused
            && keystroke.modifiers.control
            && !shift
            && !keystroke.modifiers.alt
            && !keystroke.modifiers.platform
            && is_readline_control_key(&key)
        {
            return;
        }

        if !self.prefix_active {
            if let Some(action) = self.single_shortcut_action(keystroke) {
                // A focused terminal owns Alt+Arrow (word-wise movement in a
                // shell), Ctrl+Shift+V (paste) and Ctrl+F/H (its own search and
                // backspace), and dialogs own every key they can see.
                let editor_only = matches!(
                    action.as_str(),
                    "go_back" | "go_forward" | "markdown_preview" | "find" | "replace"
                );
                if !(editor_only && (terminal_focused || self.modal_is_open())) {
                    self.execute_shortcut(&action, window, cx);
                    cx.stop_propagation();
                    return;
                }
            }
        }

        // While the find bar is open it owns Escape (close it instead of
        // closing the file) and Enter / F3 (next and previous match).
        if self.find.open && !self.modal_is_open() {
            let find_focused = self.find.query.read(cx).is_focused(window)
                || self.find.replacement.read(cx).is_focused(window);
            match key.as_str() {
                "escape" => {
                    self.close_find(window, cx);
                    cx.stop_propagation();
                    return;
                }
                "enter" if find_focused => {
                    self.find_step(!shift, cx);
                    cx.stop_propagation();
                    return;
                }
                "f3" => {
                    self.find_step(!shift, cx);
                    cx.stop_propagation();
                    return;
                }
                _ => {}
            }
        }

        // F4 walks the SEARCH result list even after the editor took focus,
        // which is how VS Code's search navigation behaves.
        if key == "f4" && !self.modal_is_open() && !self.file_search.results.is_empty() {
            self.search_next_hit(!shift, window, cx);
            cx.stop_propagation();
            return;
        }

        if self.context_menu.is_some() && key == "escape" {
            self.context_menu = None;
            cx.stop_propagation();
            cx.notify();
            return;
        }

        if self.custom_agent_form.is_some() && key == "escape" {
            self.custom_agent_form = None;
            cx.stop_propagation();
            cx.notify();
            return;
        }

        if self.hunks.is_some() && key == "escape" {
            self.hunks = None;
            cx.stop_propagation();
            cx.notify();
            return;
        }

        if self.editor_fullscreen
            && key == "escape"
            && !self.palette_open
            && !self.show_settings
            && !self.show_ssh
            && self.rename.is_none()
            && self.workspace_input.is_none()
            && self.file_dialog.is_none()
        {
            self.editor_fullscreen = false;
            self.focus_editor_pending = true;
            cx.stop_propagation();
            cx.notify();
            return;
        }

        if self.palette_open {
            let handled = match key.as_str() {
                "escape" => {
                    self.close_palette(window, cx);
                    true
                }
                "up" => {
                    if self.palette_index > 0 {
                        self.palette_index -= 1;
                    }
                    true
                }
                "down" => {
                    if self.palette_index + 1 < self.palette_results.len() {
                        self.palette_index += 1;
                    }
                    true
                }
                "enter" => {
                    self.palette_execute(self.palette_index, window, cx);
                    true
                }
                "k" | "p" if ctrl => {
                    self.close_palette(window, cx);
                    true
                }
                _ => false,
            };
            if handled {
                cx.stop_propagation();
            }
            return;
        }

        if self.file_search.input.read(cx).is_focused(window) {
            let handled = match key.as_str() {
                "escape" => {
                    self.clear_file_search(cx);
                    self.focus_active(window, cx);
                    true
                }
                "enter" => {
                    self.open_file_search_hit(self.file_search.index, window, cx);
                    true
                }
                "up" => {
                    if self.file_search.index > 0 {
                        self.file_search.index -= 1;
                    }
                    true
                }
                "down" => {
                    if self.file_search.index + 1 < self.file_search.results.len() {
                        self.file_search.index += 1;
                    }
                    true
                }
                _ => false,
            };
            if handled {
                cx.stop_propagation();
                cx.notify();
                return;
            }
        }

        if self.file_search.replace.read(cx).is_focused(window) {
            let handled = match key.as_str() {
                "escape" => {
                    self.file_search.replace_open = false;
                    self.file_search
                        .replace
                        .update(cx, |input, cx| input.clear(cx));
                    self.file_search.input.read(cx).focus(window);
                    true
                }
                "enter" => {
                    self.replace_all_file_search(cx);
                    true
                }
                _ => false,
            };
            if handled {
                cx.stop_propagation();
                cx.notify();
                return;
            }
        }

        if ctrl && (key == "k" || key == "p") {
            self.open_palette(window, cx);
            cx.stop_propagation();
            return;
        }
        if ctrl && key == "," {
            if self.show_settings {
                self.close_settings(cx);
            } else {
                self.open_settings(cx);
            }
            cx.stop_propagation();
            cx.notify();
            return;
        }
        if self.show_settings {
            if key == "escape" {
                if self.theme_menu_open {
                    self.theme_menu_open = false;
                } else if self.prompt_menu_open {
                    self.prompt_menu_open = false;
                } else if self.custom_agent_form.is_some() {
                    self.custom_agent_form = None;
                } else {
                    self.close_settings(cx);
                }
                cx.stop_propagation();
                cx.notify();
            }
            return;
        }

        if self.show_ssh
            || self.rename.is_some()
            || self.workspace_input.is_some()
            || self.file_dialog.is_some()
        {
            return;
        }

        if self.prefix_active {
            if self.prefix_since.elapsed() > Duration::from_millis(1800) {
                self.prefix_active = false;
                cx.notify();
                return;
            }
            let handled = if keystroke.key == "down" {
                self.focus_next_pane(true, window, cx);
                true
            } else if keystroke.key == "up" {
                self.focus_next_pane(false, window, cx);
                true
            } else {
                match typed {
                    Some('%') => {
                        self.split_active(SplitDirection::Row, window, cx);
                        true
                    }
                    Some('"') => {
                        self.split_active(SplitDirection::Column, window, cx);
                        true
                    }
                    Some('x') => {
                        if let Some((_, pane_id)) = self.active_ids() {
                            self.close_pane(&pane_id, cx);
                        }
                        true
                    }
                    Some('c') => {
                        self.spawn_local_tab(window, cx);
                        true
                    }
                    Some('n') => {
                        self.next_tab(true, window, cx);
                        true
                    }
                    Some('p') => {
                        self.next_tab(false, window, cx);
                        true
                    }
                    _ => false,
                }
            };
            self.prefix_active = false;
            if handled {
                cx.stop_propagation();
            }
            cx.notify();
            return;
        }

        if ctrl && !shift && key == "b" {
            self.prefix_active = true;
            self.prefix_since = Instant::now();
            cx.stop_propagation();
            cx.notify();
            return;
        }
        if ctrl && shift && key == "b" {
            self.sidebar_open = !self.sidebar_open;
            cx.stop_propagation();
            cx.notify();
            return;
        }
        if ctrl && shift && key == "e" {
            self.show_dock = !self.show_dock;
            cx.stop_propagation();
            cx.notify();
        }
    }

    fn single_shortcut_action(&self, keystroke: &gpui::Keystroke) -> Option<String> {
        for (action, chord) in &self.settings.shortcuts {
            if chord.contains(' ') {
                continue;
            }
            if chord_matches(chord, keystroke) {
                return Some(action.clone());
            }
        }
        None
    }

    fn execute_shortcut(&mut self, action: &str, window: &mut Window, cx: &mut Context<Self>) {
        if matches!(action, "find" | "replace")
            && self.active_file().is_some_and(|file| file.diff.is_some())
        {
            return;
        }
        match action {
            "new_tab" => {
                self.spawn_local_tab(window, cx);
            }
            "split_right" => self.split_active(SplitDirection::Row, window, cx),
            "split_down" => self.split_active(SplitDirection::Column, window, cx),
            "close_pane" => {
                if let Some((_, pane_id)) = self.active_ids() {
                    self.close_pane(&pane_id, cx);
                }
            }
            "next_tab" => self.next_tab(true, window, cx),
            "prev_tab" => self.next_tab(false, window, cx),
            "toggle_sidebar" => self.sidebar_open = !self.sidebar_open,
            "toggle_dock" => self.show_dock = !self.show_dock,
            "palette" | "quick_open" => self.open_palette(window, cx),
            "save" => self.save_open_file(false, cx),
            "focus_pane" => self.focus_next_pane(true, window, cx),
            "go_back" => self.navigate_back(cx),
            "go_forward" => self.navigate_forward(cx),
            "markdown_preview" => self.toggle_markdown_preview(cx),
            "find" => self.open_find(false, window, cx),
            "replace" => self.open_find(true, window, cx),
            _ => {}
        }
        cx.notify();
    }

    fn begin_rename(
        &mut self,
        target: RenameTarget,
        current: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let input = cx.new(|cx| TextField::new(current, "name", false, cx));
        input.read(cx).focus(window);
        self.rename = Some(RenameState { target, input });
        cx.notify();
    }

    fn open_context_menu(
        &mut self,
        target: ContextMenuTarget,
        x: f32,
        y: f32,
        window: &Window,
        cx: &mut Context<Self>,
    ) {
        let (viewport_width, viewport_height) = logical_window_size(window);
        let (menu_width, menu_height) = match &target {
            ContextMenuTarget::Files { remote, .. } => (210.0, if *remote { 424.0 } else { 360.0 }),
            _ => (198.0, 154.0),
        };
        let max_x = (viewport_width - menu_width).max(8.0);
        let max_y = (viewport_height - menu_height).max(8.0);
        // The commit split button sits on the right edge of the dock. Anchor its
        // dropdown under the arrow (right-aligned) instead of letting the clamp
        // shove it far to the left.
        let x = if matches!(&target, ContextMenuTarget::GitCommit) {
            (x - menu_width).max(8.0)
        } else {
            x
        };
        self.context_menu = Some(ContextMenuState {
            x: x.clamp(8.0, max_x),
            y: y.clamp(8.0, max_y),
            target,
        });
        cx.notify();
    }

    fn context_item(
        &self,
        id: &'static str,
        label: String,
        danger: bool,
        action: impl Fn(&mut Self, &mut Window, &mut Context<Self>) + 'static,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        self.context_item_enabled(id, label, danger, true, action, cx)
    }

    fn context_item_enabled(
        &self,
        id: &'static str,
        label: String,
        danger: bool,
        enabled: bool,
        action: impl Fn(&mut Self, &mut Window, &mut Context<Self>) + 'static,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let color = if !enabled {
            theme::disabled()
        } else if danger {
            theme::danger()
        } else {
            theme::text()
        };
        div()
            .id(id)
            .px_3()
            .h(px(28.0))
            .flex()
            .items_center()
            .text_xs()
            .text_color(rgba(color))
            .when(enabled, |this| {
                this.cursor_pointer()
                    .hover(|style| style.bg(rgba(theme::selected())))
            })
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, _event, window, cx| {
                    cx.stop_propagation();
                    if !enabled {
                        return;
                    }
                    this.context_menu = None;
                    action(this, window, cx);
                    cx.notify();
                }),
            )
            .child(label)
            .into_any_element()
    }

    fn render_context_menu(&self, _window: &Window, cx: &mut Context<Self>) -> AnyElement {
        let Some(menu) = self.context_menu.as_ref() else {
            return div().into_any_element();
        };
        let mut items = Vec::new();
        match &menu.target {
            ContextMenuTarget::Tab(tab_id) => {
                let tab_id_for_rename = tab_id.clone();
                let tab_id_for_close = tab_id.clone();
                let title = self
                    .layout
                    .tab(tab_id)
                    .map(|tab| tab.title.clone())
                    .unwrap_or_default();
                items.push(self.context_item(
                    "ctx-rename-tab",
                    self.tr("Rename tab", "重命名标签"),
                    false,
                    move |this, window, cx| {
                        this.begin_rename(
                            RenameTarget::Tab(tab_id_for_rename.clone()),
                            &title,
                            window,
                            cx,
                        );
                    },
                    cx,
                ));
                items.push(self.context_item(
                    "ctx-close-tab",
                    self.tr("Close tab", "关闭标签"),
                    true,
                    move |this, _window, cx| {
                        this.close_tab(&tab_id_for_close, cx);
                    },
                    cx,
                ));
            }
            ContextMenuTarget::Pane { tab_id, pane_id } => {
                let tab_id_for_split = tab_id.clone();
                let pane_for_split = pane_id.clone();
                let pane_for_close = pane_id.clone();
                let pane_for_rename = pane_id.clone();
                let title = self
                    .panes
                    .get(pane_id)
                    .map(|pane| pane.title.clone())
                    .unwrap_or_default();
                items.push(self.context_item(
                    "ctx-rename-pane",
                    self.tr("Rename pane", "重命名窗格"),
                    false,
                    move |this, window, cx| {
                        this.begin_rename(
                            RenameTarget::Pane(pane_for_rename.clone()),
                            &title,
                            window,
                            cx,
                        );
                    },
                    cx,
                ));
                items.push(self.context_item(
                    "ctx-split-right",
                    self.tr("Split right", "向右分屏"),
                    false,
                    move |this, window, cx| {
                        this.split_pane(
                            tab_id_for_split.clone(),
                            pane_for_split.clone(),
                            SplitDirection::Row,
                            window,
                            cx,
                        );
                    },
                    cx,
                ));
                let tab_id_for_down = tab_id.clone();
                let pane_for_down = pane_id.clone();
                items.push(self.context_item(
                    "ctx-split-down",
                    self.tr("Split down", "向下分屏"),
                    false,
                    move |this, window, cx| {
                        this.split_pane(
                            tab_id_for_down.clone(),
                            pane_for_down.clone(),
                            SplitDirection::Column,
                            window,
                            cx,
                        );
                    },
                    cx,
                ));
                items.push(self.context_item(
                    "ctx-close-pane",
                    self.tr("Close pane", "关闭窗格"),
                    true,
                    move |this, _window, cx| {
                        this.close_pane(&pane_for_close, cx);
                    },
                    cx,
                ));
            }
            ContextMenuTarget::Files { remote, target } => {
                let remote = *remote;
                let paste_target = target.clone();
                let new_file_target = target.clone();
                let new_dir_target = target.clone();
                let has_selection = if remote {
                    self.remote_tree.selected_path().is_some()
                } else {
                    self.file_tree.selected_path().is_some()
                };
                let separator = || {
                    div()
                        .mx_2()
                        .my_1()
                        .h(px(1.0))
                        .bg(rgba(theme::separator()))
                        .into_any_element()
                };
                items.push(self.context_item(
                    "ctx-files-new-file",
                    self.tr("New file", "新建文件"),
                    false,
                    move |this, window, cx| {
                        this.start_inline_file_new(
                            remote,
                            false,
                            new_file_target.clone(),
                            window,
                            cx,
                        );
                    },
                    cx,
                ));
                items.push(self.context_item(
                    "ctx-files-new-dir",
                    self.tr("New folder", "新建目录"),
                    false,
                    move |this, window, cx| {
                        this.start_inline_file_new(
                            remote,
                            true,
                            new_dir_target.clone(),
                            window,
                            cx,
                        );
                    },
                    cx,
                ));
                let selected_paths = if remote {
                    self.remote_tree.explorer.selected_paths()
                } else {
                    self.file_tree.explorer.selected_paths()
                };
                let can_copy = !selected_paths.is_empty();
                let can_paste = self
                    .file_clipboard
                    .as_ref()
                    .is_some_and(|clipboard| clipboard.remote == remote);

                items.push(separator());
                let copy_paths = selected_paths.clone();
                items.push(self.context_item_enabled(
                    "ctx-files-copy",
                    self.tr("Copy", "复制"),
                    false,
                    can_copy,
                    move |this, _window, cx| {
                        this.copy_local_files_to_system_clipboard(&copy_paths, remote);
                        this.file_clipboard = Some(FileClipboard {
                            paths: copy_paths.clone(),
                            cut: false,
                            remote,
                        });
                        cx.notify();
                    },
                    cx,
                ));
                let cut_paths = selected_paths.clone();
                items.push(self.context_item_enabled(
                    "ctx-files-cut",
                    self.tr("Cut", "剪切"),
                    false,
                    can_copy,
                    move |this, _window, cx| {
                        this.file_clipboard = Some(FileClipboard {
                            paths: cut_paths.clone(),
                            cut: true,
                            remote,
                        });
                        cx.notify();
                    },
                    cx,
                ));
                let paste_destination = paste_target.clone();
                items.push(self.context_item_enabled(
                    "ctx-files-paste",
                    self.tr("Paste", "粘贴"),
                    false,
                    can_paste,
                    move |this, _window, cx| {
                        this.paste_files(paste_destination.clone(), cx);
                    },
                    cx,
                ));
                items.push(separator());
                items.push(self.context_item_enabled(
                    "ctx-files-rename",
                    self.tr("Rename", "重命名"),
                    false,
                    has_selection,
                    move |this, window, cx| {
                        this.start_inline_file_rename(remote, window, cx);
                    },
                    cx,
                ));
                items.push(self.context_item_enabled(
                    "ctx-files-delete",
                    self.tr("Delete", "删除"),
                    true,
                    has_selection,
                    move |this, _window, cx| {
                        let selected = if remote {
                            this.remote_tree.selected_path().map(str::to_string)
                        } else {
                            this.file_tree.selected_path().map(str::to_string)
                        };
                        if let Some(path) = selected {
                            this.open_file_delete_dialog(path, cx);
                        }
                    },
                    cx,
                ));
                items.push(separator());
                items.push(self.context_item_enabled(
                    "ctx-files-insert-path",
                    self.tr("Insert path in terminal", "插入路径到终端"),
                    false,
                    has_selection,
                    move |this, _window, cx| {
                        this.insert_selected_path(cx);
                    },
                    cx,
                ));
                if remote {
                    items.push(self.context_item(
                        "ctx-files-upload",
                        self.tr("Upload file…", "上传文件…"),
                        false,
                        move |this, _window, cx| {
                            this.upload_remote_file(cx);
                        },
                        cx,
                    ));
                    let can_download = self
                        .remote_tree
                        .selected_path()
                        .is_some_and(|path| !self.remote_is_dir(path));
                    items.push(self.context_item_enabled(
                        "ctx-files-download",
                        self.tr("Download file…", "下载文件…"),
                        false,
                        can_download,
                        move |this, _window, cx| {
                            this.download_remote_file(cx);
                        },
                        cx,
                    ));
                }
                items.push(separator());
                items.push(self.context_item(
                    "ctx-files-refresh",
                    self.tr("Refresh", "刷新"),
                    false,
                    move |this, _window, cx| {
                        if remote {
                            this.remote_tree.explorer.set_nodes(Vec::new());
                            this.reload_remote_tree(cx);
                        } else {
                            this.reload_tree();
                            cx.notify();
                        }
                    },
                    cx,
                ));
                let show_hidden = if remote {
                    self.remote_tree.explorer.show_hidden
                } else {
                    self.file_tree.explorer.show_hidden
                };
                items.push(self.context_item(
                    "ctx-files-hidden",
                    format!(
                        "{}{}",
                        if show_hidden { "✓ " } else { "   " },
                        self.tr("Show hidden files", "显示隐藏文件")
                    ),
                    false,
                    move |this, _window, cx| {
                        if remote {
                            this.remote_tree.explorer.show_hidden =
                                !this.remote_tree.explorer.show_hidden;
                            this.remote_tree.explorer.set_nodes(Vec::new());
                            this.reload_remote_tree(cx);
                        } else {
                            this.file_tree.explorer.show_hidden =
                                !this.file_tree.explorer.show_hidden;
                            this.reload_tree();
                            cx.notify();
                        }
                    },
                    cx,
                ));
            }
            ContextMenuTarget::GitCommit => {
                items.push(self.context_item(
                    "ctx-git-commit",
                    self.tr("Commit", "提交"),
                    false,
                    |this, _window, cx| this.git_commit(cx),
                    cx,
                ));
                items.push(self.context_item(
                    "ctx-git-commit-push",
                    self.tr("Commit & Push", "提交并推送"),
                    false,
                    |this, _window, cx| this.git_commit_and_push(cx),
                    cx,
                ));
            }
            ContextMenuTarget::GitResource { section, path } => {
                let kind = *section;
                let target_path = path.clone();
                let file = self.git_status.as_ref().and_then(|status| {
                    status
                        .files
                        .iter()
                        .find(|file| file.path.as_str() == path.as_str())
                });
                let orig = file.and_then(|file| file.orig_path.clone());
                let selected = self.scm.paths_in(kind);
                let paths = if selected.iter().any(|selected| selected == path) {
                    selected
                } else {
                    vec![target_path.clone()]
                };
                let count = paths.len();

                let open_change_path = target_path.clone();
                items.push(self.context_item(
                    "ctx-git-open-change",
                    self.tr("Open changes", "打开更改"),
                    false,
                    move |this, _window, cx| {
                        this.open_diff(
                            &open_change_path,
                            orig.as_deref(),
                            kind == ScmSectionKind::Staged,
                            cx,
                        );
                    },
                    cx,
                ));
                let open_file_path = target_path.clone();
                items.push(self.context_item(
                    "ctx-git-open-file",
                    self.tr("Open file", "打开文件"),
                    false,
                    move |this, window, cx| {
                        this.open_git_file(&open_file_path, window, cx);
                    },
                    cx,
                ));
                if kind == ScmSectionKind::Staged {
                    let paths = paths.clone();
                    items.push(self.context_item(
                        "ctx-git-unstage-selected",
                        format!("{} ({})", self.tr("Unstage", "取消暂存"), count),
                        false,
                        move |this, _window, cx| this.git_unstage_many(paths.clone(), cx),
                        cx,
                    ));
                } else {
                    let paths = paths.clone();
                    let label = if kind == ScmSectionKind::Merge {
                        self.tr("Resolve", "标记为已解决")
                    } else {
                        self.tr("Stage", "暂存")
                    };
                    items.push(self.context_item(
                        "ctx-git-stage-selected",
                        format!("{} ({})", label, count),
                        false,
                        move |this, _window, cx| this.git_stage_many(paths.clone(), cx),
                        cx,
                    ));
                }
                if kind != ScmSectionKind::Merge {
                    let path = target_path.clone();
                    items.push(self.context_item_enabled(
                        "ctx-git-discard-selected",
                        if kind == ScmSectionKind::Staged {
                            self.tr("Discard staged changes", "丢弃暂存更改")
                        } else {
                            self.tr("Discard changes", "丢弃更改")
                        },
                        true,
                        count == 1,
                        move |this, _window, cx| {
                            this.pending_discard = Some(PendingDiscard {
                                path: path.clone(),
                                staged: kind == ScmSectionKind::Staged,
                            });
                            cx.notify();
                        },
                        cx,
                    ));
                }
                items.push(self.context_item(
                    "ctx-git-refresh-resource",
                    self.tr("Refresh", "刷新"),
                    false,
                    |this, _window, cx| this.refresh_git(cx),
                    cx,
                ));
            }
        }

        let panel = div()
            .absolute()
            .left(px(menu.x))
            .top(px(menu.y))
            .w(px(190.0))
            .py_1()
            .rounded_md()
            .bg(rgba(theme::panel_alt()))
            .border_1()
            .border_color(rgba(theme::border_strong()))
            .flex()
            .flex_col()
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .children(items);

        div()
            .absolute()
            .occlude()
            .top_0()
            .left_0()
            .size_full()
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _event, _window, cx| {
                    this.context_menu = None;
                    cx.notify();
                }),
            )
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(|this, _event, _window, cx| {
                    this.context_menu = None;
                    cx.notify();
                }),
            )
            .child(panel)
            .into_any_element()
    }

    fn commit_rename(&mut self, cx: &mut Context<Self>) {
        let Some(state) = self.rename.take() else {
            return;
        };
        let value = state.input.read(cx).value().trim().to_string();
        if value.is_empty() {
            return;
        }
        match &state.target {
            RenameTarget::Tab(tab_id) => {
                self.layout.rename_tab(tab_id, value);
            }
            RenameTarget::Pane(pane_id) => {
                if let Some(pane) = self.panes.get_mut(pane_id) {
                    pane.title = value;
                }
            }
        }
        self.persist_layouts();
        cx.notify();
    }

    fn open_ssh(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.show_ssh = true;
        self.ssh.error = None;
        self.ssh.password.update(cx, |field, cx| field.clear(cx));
        let host = self.ssh.host.clone();
        host.read(cx).focus(window);
        cx.notify();
    }

    fn connect_ssh(&mut self, cx: &mut Context<Self>) {
        if self.ssh.busy {
            return;
        }
        let host = self.ssh.host.read(cx).value().trim().to_string();
        let user = self.ssh.user.read(cx).value().trim().to_string();
        let port = self
            .ssh
            .port
            .read(cx)
            .value()
            .trim()
            .parse::<u16>()
            .unwrap_or(22);
        if host.is_empty() || user.is_empty() {
            self.ssh.error = Some("Host and user are required.".to_string());
            cx.notify();
            return;
        }

        let typed_secret = self.ssh.password.read(cx).value().to_string();
        let saved_secret = if typed_secret.is_empty() {
            match self.saved_secret_for_form(&host, port, &user, self.ssh.use_key) {
                Ok(secret) => secret,
                Err(error) => {
                    self.ssh.error = Some(format!("{error}. Enter the password again."));
                    cx.notify();
                    return;
                }
            }
        } else {
            None
        };
        let secret = if typed_secret.is_empty() {
            saved_secret.unwrap_or_default()
        } else {
            typed_secret
        };

        let auth = if self.ssh.use_key {
            let raw = self.ssh.key_path.read(cx).value().trim().to_string();
            let path = if raw.is_empty() {
                default_key_path()
            } else {
                expand_tilde(&raw)
            };
            SshAuth::Key {
                path,
                passphrase: (!secret.is_empty()).then_some(secret),
            }
        } else {
            SshAuth::Password(secret)
        };

        let config = SshConfig {
            host,
            port,
            user,
            auth,
            cols: 110,
            rows: 32,
            scrollback: 10_000,
            accept_unknown_host_key: self.ssh.trust_new,
            known_hosts_path: None,
        };
        let config_for_save = config.clone();
        self.ssh.busy = true;
        self.ssh.error = None;
        cx.notify();

        let (tx, rx) = async_channel::bounded(1);
        runtime::runtime().spawn(async move {
            let result = cob_ssh::connect_session(config)
                .await
                .map_err(|error| format!("{error:#}"));
            let _ = tx.send(result).await;
        });

        cx.spawn(async move |this, cx| {
            let Ok(result) = rx.recv().await else {
                return;
            };
            let _ = this.update(cx, |this, cx| {
                this.ssh.busy = false;
                match result {
                    Ok(session) => {
                        let ip = session.remote_ip.clone();
                        this.add_ssh_tab(session, cx);
                        this.remember_connected_ssh(&config_for_save, ip.as_deref());
                        this.close_ssh(cx);
                    }
                    Err(error) => {
                        this.ssh.error = Some(error);
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn add_ssh_tab(&mut self, session: SshSession, cx: &mut Context<Self>) {
        let SshSession {
            terminal,
            control,
            remote_ip,
            warning,
        } = session;
        let handle = Arc::new(terminal);
        let title = self.unique_title(&handle.label);
        let kind = handle.kind;
        let view = cx.new(|cx| TerminalView::new(handle.clone(), cx));
        let pane_id = self.next_id("p");
        let remote_control = control.clone();
        let registry = resolve_registry(&self.settings.agents, &self.settings.disabled_agents);
        Self::spawn_remote_agent_watch(handle.clone(), remote_control.clone(), registry);
        self.panes.insert(
            pane_id.clone(),
            PaneRuntime {
                session: handle,
                view,
                title: title.clone(),
                kind,
                cwd: None,
                program: None,
                args: Vec::new(),
                ssh_control: Some(control),
                ssh_ip: remote_ip,
                remote_fs: None,
                remote_root: None,
            },
        );
        let tab_id = self.next_id("t");
        self.layout
            .add_tab(TabLayout::new(tab_id, title, pane_id.clone()));
        self.focus_pending = Some(pane_id.clone());
        // A trusted host key that could not be persisted is reported here but
        // does not stop the session.
        self.error = warning;
        self.start_remote_workspace(pane_id, remote_control, cx);
    }

    /// Probe the remote process tree so an agent started through a wrapper, a
    /// restored layout or a renamed binary still gets attributed. Windows
    /// ConPTY and SSH share the same matching rules; only the enumeration
    /// differs (`ps` here, Toolhelp/`/proc` locally).
    ///
    /// The task holds a weak session so closing the pane stops the probe as
    /// soon as the runtime handle is released.
    fn spawn_remote_agent_watch(
        session: Arc<SessionHandle>,
        control: SshControl,
        registry: Vec<RegistryAgent>,
    ) {
        let weak = Arc::downgrade(&session);
        drop(session);
        runtime::runtime().spawn(async move {
            // Only clear a badge this probe published; a typed command or the
            // screen manifest may own the current agent.
            let mut announced: Option<String> = None;
            loop {
                // Check ownership before probing: an `Unavailable` result does
                // not upgrade the weak handle, and without this check the task
                // (and its SSH connection clone) would outlive the pane.
                if weak.strong_count() == 0 {
                    break;
                }
                if !control.is_connected().await {
                    break;
                }
                match control
                    .probe_agent(&registry, Duration::from_secs(4), 512 * 1024)
                    .await
                {
                    ProcessProbe::Snapshot(Some(found)) => {
                        let Some(handle) = weak.upgrade() else {
                            break;
                        };
                        if announced.as_deref() != Some(found.agent.id.as_str()) {
                            log::debug!(
                                "ssh pane: agent {} attributed from remote process {} (pid {})",
                                found.agent.id,
                                found.name,
                                found.pid
                            );
                        }
                        // Re-assert every probe; the actor ignores a same-id
                        // update, and this corrects a line editor that saw an
                        // agent name typed into the running agent's prompt.
                        announced = Some(found.agent.id.clone());
                        handle.set_agent_from_process(Some(found.agent));
                    }
                    ProcessProbe::Snapshot(None) => {
                        if announced.take().is_some() {
                            let Some(handle) = weak.upgrade() else {
                                break;
                            };
                            handle.set_agent_from_process(None);
                        }
                    }
                    // A failed or truncated probe says nothing about the agent.
                    ProcessProbe::Unavailable => {}
                }
                tokio::time::sleep(Duration::from_secs(2)).await;
            }
        });
    }

    fn start_remote_workspace(
        &mut self,
        pane_id: String,
        control: SshControl,
        cx: &mut Context<Self>,
    ) {
        let (tx, rx) = async_channel::bounded(1);
        runtime::runtime().spawn(async move {
            let pwd = control
                .exec("pwd", Duration::from_secs(6), 4096)
                .await
                .map(|output| output.stdout_text().trim().to_string())
                .unwrap_or_default();
            if pwd.is_empty() || !pwd.starts_with('/') {
                let _ = tx
                    .send((
                        pwd,
                        Err("remote pwd did not return an absolute path".to_string()),
                    ))
                    .await;
                return;
            }
            let fs = RemoteFs::connect(control, pwd.clone())
                .await
                .map_err(|error| format!("{error:#}"));
            let _ = tx.send((pwd, fs)).await;
        });
        cx.spawn(async move |this, cx| {
            let Ok((root, fs)) = rx.recv().await else {
                return;
            };
            let _ = this.update(cx, |this, cx| {
                let excludes = this.settings.exclude.clone();
                if let Some(pane) = this.panes.get_mut(&pane_id) {
                    pane.remote_root = Some(root.clone());
                    pane.remote_fs = fs.ok();
                    if let Some(fs) = pane.remote_fs.as_mut() {
                        fs.set_excludes(excludes);
                    }
                }
                this.record_connected_ssh(&pane_id, &root);
                this.sync_git();
                this.sync_remote_tree(cx);
                this.scan_remote_agents(cx);
                if this.dock_tab == DockTab::Git {
                    this.refresh_git(cx);
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn scan_agents(&mut self, cx: &mut Context<Self>) {
        if self.active_remote_git().is_some() {
            self.scan_remote_agents(cx);
            return;
        }
        if self.agents_scanning {
            return;
        }
        self.agents_scanning = true;
        let registry = resolve_registry(&self.settings.agents, &self.settings.disabled_agents);
        let root = self
            .workspaces
            .active_root()
            .or_else(|| self.active_pane().and_then(|pane| pane.cwd.clone()))
            .or_else(|| std::env::current_dir().ok());
        let (tx, rx) = async_channel::bounded(1);
        std::thread::spawn(move || {
            let views = discover_local(
                &registry,
                DiscoveryOptions {
                    project_root: root.as_deref(),
                    extra_path: None,
                },
            );
            let _ = tx.send_blocking(views);
        });
        cx.spawn(async move |this, cx| {
            let Ok(views) = rx.recv().await else {
                return;
            };
            let _ = this.update(cx, |this, cx| {
                this.agents = views;
                this.agents_scanning = false;
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    fn scan_remote_agents(&mut self, cx: &mut Context<Self>) {
        let Some(remote) = self.active_remote_git() else {
            return;
        };
        if self.remote_agents_scanning {
            return;
        }
        if self.remote_agents_root.as_deref() == Some(remote.root.as_str())
            && !self.remote_agents.is_empty()
        {
            return;
        }
        self.remote_agents_scanning = true;
        self.remote_agents_root = Some(remote.root.clone());
        let registry = resolve_registry(&self.settings.agents, &self.settings.disabled_agents);
        let bins = registry
            .iter()
            .map(|agent| shq(&agent.definition.bin))
            .collect::<Vec<_>>()
            .join(" ");
        let script = format!(
            "for b in {bins}; do p=$(command -v \"$b\" 2>/dev/null) || p=\"\"; printf '%s\\t%s\\n' \"$b\" \"$p\"; done"
        );
        let (tx, rx) = async_channel::bounded(1);
        runtime::runtime().spawn(async move {
            let result = remote
                .control
                .exec(&script, Duration::from_secs(8), 512 * 1024)
                .await;
            let _ = tx.send(result).await;
        });
        cx.spawn(async move |this, cx| {
            let Ok(result) = rx.recv().await else {
                return;
            };
            let _ = this.update(cx, |this, cx| {
                this.remote_agents_scanning = false;
                let paths: HashMap<String, String> = result
                    .ok()
                    .map(|output| {
                        output
                            .stdout_text()
                            .lines()
                            .filter_map(|line| line.split_once('\t'))
                            .filter_map(|(bin, path)| {
                                let path = path.trim();
                                (!path.is_empty()).then(|| (bin.to_string(), path.to_string()))
                            })
                            .collect()
                    })
                    .unwrap_or_default();
                this.remote_agents = registry
                    .iter()
                    .map(|agent| {
                        let path = paths.get(&agent.definition.bin).cloned();
                        let installed = path.is_some();
                        AgentView {
                            agent: agent.clone(),
                            installed,
                            path: path.map(PathBuf::from),
                            version: None,
                            health: if installed {
                                AgentHealth::Ok
                            } else {
                                AgentHealth::Missing
                            },
                        }
                    })
                    .collect();
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    fn apply_font_size(&mut self, cx: &mut Context<Self>) {
        let size = self.settings.font_size;
        for pane in self.panes.values() {
            pane.view.update(cx, |view, cx| {
                view.font_size = size;
                cx.notify();
            });
        }
        for space in self.spaces.values() {
            for pane in space.panes.values() {
                pane.view.update(cx, |view, cx| {
                    view.font_size = size;
                    cx.notify();
                });
            }
        }
    }

    /// `editor.autoSave = onWindowChange`: save dirty buffers when the window
    /// loses activation.
    fn handle_window_autosave(&mut self, window: &Window, cx: &mut Context<Self>) {
        let active = window.is_window_active();
        if self.last_window_active
            && !active
            && matches!(self.settings.editor.auto_save, AutoSaveMode::OnWindowChange)
        {
            self.autosave_dirty_files(cx);
        }
        // Returning to the window is the fallback refresh for sources without
        // a watcher (SFTP) and for dropped local notifications.
        if !self.last_window_active && active {
            self.reload_tree();
            if self.active_remote().is_some() {
                self.reload_remote_tree(cx);
                self.refresh_remote_git(cx);
            } else if self.settings.scm.auto_refresh {
                self.refresh_git_async(cx);
            }
        }
        self.last_window_active = active;
    }

    fn remember_window_size(&mut self, window: &Window) {
        if window.is_maximized() {
            return;
        }
        let bounds = window.bounds();
        let width = f32::from(bounds.size.width);
        let height = f32::from(bounds.size.height);
        if width < 700.0 || height < 400.0 {
            return;
        }
        let changed = self
            .last_window_size
            .map(|(old_width, old_height)| {
                (old_width - width).abs() > 2.0 || (old_height - height).abs() > 2.0
            })
            .unwrap_or(true);
        if !changed || self.last_window_save.elapsed() < Duration::from_millis(700) {
            return;
        }
        self.last_window_size = Some((width, height));
        self.last_window_save = Instant::now();
        self.settings.window_width = Some(width);
        self.settings.window_height = Some(height);
        self.save_settings();
    }

    fn open_custom_agent(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let id = cx.new(|cx| TextField::new("", "id (lowercase)", false, cx));
        let name = cx.new(|cx| TextField::new("", "display name", false, cx));
        let bin = cx.new(|cx| TextField::new("", "executable on PATH", false, cx));
        let args = cx.new(|cx| TextField::new("", "extra args (optional)", false, cx));
        name.read(cx).focus(window);
        self.custom_agent_form = Some(CustomAgentForm {
            id,
            name,
            bin,
            args,
            error: None,
        });
        cx.notify();
    }

    fn save_custom_agent(&mut self, cx: &mut Context<Self>) {
        let Some(form) = self.custom_agent_form.as_ref() else {
            return;
        };
        let id = form.id.read(cx).value().trim().to_string();
        let name = form.name.read(cx).value().trim().to_string();
        let bin = form.bin.read(cx).value().trim().to_string();
        let args = tokenize_args(form.args.read(cx).value());
        let mut definition = AgentDefinition::new(id, name, bin);
        definition.args = args;
        match validate_definition(definition) {
            Ok(definition) => {
                if let Some(existing) = self
                    .settings
                    .agents
                    .iter_mut()
                    .find(|existing| existing.id == definition.id)
                {
                    *existing = definition;
                } else {
                    self.settings.agents.push(definition);
                }
                self.settings.agents =
                    cob_agent::normalize_list(std::mem::take(&mut self.settings.agents));
                self.save_settings();
                self.custom_agent_form = None;
                self.scan_agents(cx);
            }
            Err(field) => {
                if let Some(form) = self.custom_agent_form.as_mut() {
                    form.error = Some(format!("Invalid {} value.", field.as_str()));
                }
            }
        }
        cx.notify();
    }

    fn save_settings(&mut self) {
        if let Err(error) = self.settings.save(&self.settings_path) {
            self.error = Some(format!("cannot save settings: {error}"));
        }
    }

    fn apply_excludes(&mut self, cx: &mut Context<Self>) {
        self.settings.exclude = self
            .exclude_input
            .read(cx)
            .value()
            .split(',')
            .map(str::trim)
            .filter(|pattern| !pattern.is_empty())
            .map(str::to_string)
            .collect();
        if let Some(fs) = self.fs.as_mut() {
            fs.set_excludes(self.settings.exclude.clone());
        }
        for pane in self.panes.values_mut() {
            if let Some(fs) = pane.remote_fs.as_mut() {
                fs.set_excludes(self.settings.exclude.clone());
            }
        }
        self.save_settings();
        self.file_tree.explorer.set_nodes(Vec::new());
        self.reload_tree();
        if self.active_remote().is_some() {
            self.reload_remote_tree(cx);
        }
        self.file_search.results.clear();
        self.file_search.index = 0;
        self.file_search.error = None;
        cx.notify();
    }

    fn editor_width_max(&self, viewport_width: f32) -> f32 {
        let sidebar = if self.sidebar_open {
            self.settings.sidebar_width
        } else {
            0.0
        };
        let dock = DOCK_RAIL_WIDTH
            + if self.show_dock {
                self.settings.dock_width + SPLITTER_WIDTH
            } else {
                0.0
            };
        (viewport_width - sidebar - SPLITTER_WIDTH - dock - SPLITTER_WIDTH - MIN_TERMINAL_WIDTH)
            .clamp(320.0, 1200.0)
    }

    fn editor_panel_width(&self, viewport_width: f32) -> f32 {
        self.settings
            .editor_width
            .clamp(320.0, self.editor_width_max(viewport_width))
    }

    fn dock_width_max(&self, viewport_width: f32) -> f32 {
        let sidebar = if self.sidebar_open {
            self.settings.sidebar_width
        } else {
            0.0
        };
        let editor = if self.editors.is_empty() {
            0.0
        } else {
            self.settings.editor_width.clamp(320.0, 1200.0)
        };
        (viewport_width
            - sidebar
            - SPLITTER_WIDTH
            - editor
            - SPLITTER_WIDTH
            - DOCK_RAIL_WIDTH
            - SPLITTER_WIDTH
            - MIN_TERMINAL_WIDTH)
            .clamp(240.0, 560.0)
    }

    fn dock_panel_width(&self, viewport_width: f32) -> f32 {
        self.settings
            .dock_width
            .clamp(240.0, self.dock_width_max(viewport_width))
    }

    fn settings_toggle_row(
        &self,
        id: &'static str,
        label: String,
        active: bool,
        option: SettingsToggle,
        cx: &Context<Self>,
    ) -> AnyElement {
        div()
            .id(id)
            .py_0p5()
            .flex()
            .items_center()
            .gap_2()
            .cursor_pointer()
            .hover(|style| style.bg(rgba(theme::hover())))
            .on_click(cx.listener(move |this, _event, _window, cx| {
                this.toggle_settings_option(option, cx);
            }))
            .child(
                div()
                    .w(px(24.0))
                    .text_xs()
                    .text_color(rgba(if active {
                        theme::accent()
                    } else {
                        theme::muted()
                    }))
                    .child(if active { "[x]" } else { "[ ]" }),
            )
            .child(
                div()
                    .text_xs()
                    .text_color(rgba(theme::text_secondary()))
                    .child(label),
            )
            .into_any_element()
    }

    fn toggle_settings_option(&mut self, option: SettingsToggle, cx: &mut Context<Self>) {
        match option {
            SettingsToggle::ConfirmDelete => {
                self.settings.explorer.confirm_delete = !self.settings.explorer.confirm_delete;
            }
            SettingsToggle::AutoReveal => {
                self.settings.explorer.auto_reveal = !self.settings.explorer.auto_reveal;
            }
            SettingsToggle::FileNesting => {
                self.settings.explorer.file_nesting = !self.settings.explorer.file_nesting;
                self.apply_explorer_settings();
            }
            SettingsToggle::FileNestingExpand => {
                self.settings.explorer.file_nesting_expand =
                    !self.settings.explorer.file_nesting_expand;
                self.apply_explorer_settings();
            }
            SettingsToggle::PreviewTabs => {
                self.settings.editor.preview_tabs = !self.settings.editor.preview_tabs;
            }
            SettingsToggle::DetectEncoding => {
                self.settings.editor.detect_encoding = !self.settings.editor.detect_encoding;
            }
            SettingsToggle::HotExit => {
                self.settings.editor.hot_exit = !self.settings.editor.hot_exit;
            }
            SettingsToggle::RestoreEditors => {
                self.settings.editor.restore_open_editors =
                    !self.settings.editor.restore_open_editors;
            }
            SettingsToggle::AlwaysShowStaged => {
                self.settings.scm.always_show_staged = !self.settings.scm.always_show_staged;
                self.sync_scm_snapshot();
            }
            SettingsToggle::OpenDiffOnClick => {
                self.settings.scm.open_diff_on_click = !self.settings.scm.open_diff_on_click;
                self.sync_scm_snapshot();
            }
            SettingsToggle::SmartCommit => {
                self.settings.scm.enable_smart_commit = !self.settings.scm.enable_smart_commit;
            }
            SettingsToggle::InputValidation => {
                self.settings.scm.input_validation = !self.settings.scm.input_validation;
            }
            SettingsToggle::AlwaysSignOff => {
                self.settings.scm.always_sign_off = !self.settings.scm.always_sign_off;
            }
            SettingsToggle::DiscardTrash => {
                self.settings.scm.discard_untracked_to_trash =
                    !self.settings.scm.discard_untracked_to_trash;
            }
            SettingsToggle::ShowActionButton => {
                self.settings.scm.show_action_button = !self.settings.scm.show_action_button;
            }
            SettingsToggle::UseGitignore => {
                self.settings.search.use_gitignore = !self.settings.search.use_gitignore;
                self.rerun_file_search(cx);
            }
        }
        self.save_settings();
        cx.notify();
    }

    fn cycle_auto_save(&mut self, cx: &mut Context<Self>) {
        self.settings.editor.auto_save = match self.settings.editor.auto_save {
            AutoSaveMode::AfterDelay => AutoSaveMode::Off,
            AutoSaveMode::Off => AutoSaveMode::OnFocusChange,
            AutoSaveMode::OnFocusChange => AutoSaveMode::OnWindowChange,
            AutoSaveMode::OnWindowChange => AutoSaveMode::AfterDelay,
        };
        self.save_settings();
        cx.notify();
    }

    fn cycle_untracked_changes(&mut self, cx: &mut Context<Self>) {
        self.settings.scm.untracked_changes = match self.settings.scm.untracked_changes {
            UntrackedChanges::Mixed => UntrackedChanges::Separate,
            UntrackedChanges::Separate => UntrackedChanges::Hidden,
            UntrackedChanges::Hidden => UntrackedChanges::Mixed,
        };
        self.save_settings();
        self.sync_scm_snapshot();
        cx.notify();
    }

    fn open_settings(&mut self, cx: &mut Context<Self>) {
        self.show_settings = true;
        self.settings_tab = SettingsTab::General;
        self.theme_menu_open = false;
        self.prompt_menu_open = false;
        theme::set_theme(self.settings.theme);
        cx.notify();
    }

    fn close_settings(&mut self, cx: &mut Context<Self>) {
        self.show_settings = false;
        self.theme_menu_open = false;
        self.prompt_menu_open = false;
        cx.notify();
    }

    fn select_theme(&mut self, value: Theme, cx: &mut Context<Self>) {
        self.settings.theme = value;
        self.theme_menu_open = false;
        theme::set_theme(value);
        self.save_settings();
        self.repaint_theme(cx);
    }

    fn select_shell_prompt(&mut self, value: ShellPrompt, cx: &mut Context<Self>) {
        self.settings.shell_prompt = value;
        self.prompt_menu_open = false;
        if let Some(tools) = &self.starship {
            tools.set_theme(value);
        }
        // This also applies to `System`: the running prompt function checks the
        // disable marker and delegates to the original prompt on this redraw.
        self.refresh_shell_prompt(cx);
        self.save_settings();
        cx.notify();
    }

    /// A shell prompt is redrawn only when the shell prints its next prompt.
    /// Sending one empty line is the safe way to make the change visible in
    /// the active local terminal without restarting it.
    fn refresh_shell_prompt(&mut self, cx: &mut Context<Self>) {
        let Some((_, pane_id)) = self.active_ids() else {
            return;
        };
        let Some(pane) = self.panes.get(&pane_id) else {
            return;
        };
        if pane.kind != SessionKind::Local {
            return;
        }
        pane.session.write(b"\r");
        pane.view.update(cx, |_, cx| cx.notify());
    }

    fn starship_launch(&self) -> Option<cob_session::StarshipLaunch> {
        // Keep the integration attached even in System mode: the marker file
        // makes the running prompt delegate to the original prompt, and lets a
        // System shell switch back to Starship later without being restarted.
        self.starship.as_ref().map(|tools| tools.launch())
    }

    fn prompt_label(&self, value: ShellPrompt) -> String {
        if value == ShellPrompt::System {
            return self.tr("System default", "系统默认");
        }
        starship::preset(value)
            .map(|preset| self.tr(preset.label_en, preset.label_zh))
            .unwrap_or_else(|| self.tr("Starship", "Starship"))
    }

    fn repaint_theme(&mut self, cx: &mut Context<Self>) {
        for pane in self.panes.values() {
            pane.view.update(cx, |_, cx| cx.notify());
        }
        for space in self.spaces.values() {
            for pane in space.panes.values() {
                pane.view.update(cx, |_, cx| cx.notify());
            }
        }
        cx.notify();
    }
    fn tr(&self, en: &'static str, zh: &'static str) -> String {
        match self.settings.language {
            Language::En => en.to_string(),
            Language::Zh => zh.to_string(),
        }
    }

    fn tr_status(&self, status: SessionStatus) -> String {
        let (en, zh) = match status {
            SessionStatus::Starting => ("starting", "启动中"),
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

    fn tr_command(&self, command: PaletteCommand) -> String {
        let (en, zh) = match command {
            PaletteCommand::NewShell => ("New shell", "新建终端"),
            PaletteCommand::SplitRight => ("Split right", "向右分屏"),
            PaletteCommand::SplitDown => ("Split down", "向下分屏"),
            PaletteCommand::ToggleFiles => ("Toggle files", "显示/隐藏文件栏"),
            PaletteCommand::Git => ("Git", "Git 面板"),
            PaletteCommand::ConnectSsh => ("Connect SSH", "连接 SSH"),
            PaletteCommand::RefreshAgents => ("Refresh agents", "刷新 Agent"),
            PaletteCommand::ExplainAgent => ("Explain agent state", "解释 Agent 状态"),
            PaletteCommand::Settings => ("Settings", "设置"),
        };
        self.tr(en, zh)
    }

    fn persist_state(&mut self) {
        if let Err(error) = self.workspaces.save(&self.state_path) {
            self.error = Some(format!(
                "cannot save workspace state at {}: {error}",
                self.state_path.display()
            ));
        }
    }

    fn layouts_path(&self) -> PathBuf {
        self.state_path.with_file_name("layouts.json")
    }

    fn persist_layouts(&mut self) {
        let active_id = self.workspaces.active_id().map(str::to_string);
        if let Some(id) = active_id.as_deref() {
            if self.layout.tabs.is_empty() {
                self.stored_layouts.spaces.remove(id);
            } else {
                self.stored_layouts
                    .spaces
                    .insert(id.to_string(), snapshot_space(&self.layout, &self.panes));
            }
        }
        let hidden: Vec<(String, StoredSpace)> = self
            .spaces
            .iter()
            .filter(|(_, space)| !space.layout.tabs.is_empty())
            .map(|(id, space)| (id.clone(), snapshot_space(&space.layout, &space.panes)))
            .collect();
        for (id, space) in hidden {
            self.stored_layouts.spaces.insert(id, space);
        }
        if let Err(error) = save_layout_store(&self.layouts_path(), &self.stored_layouts) {
            self.error = Some(format!("cannot save layout: {error}"));
        }
    }

    fn persist_workspace_state(&mut self) {
        if let Some(id) = self.workspaces.active_id().map(str::to_string) {
            let state = WorkspaceEditorState {
                open: self
                    .editors
                    .iter()
                    .map(|file| StoredEditor {
                        path: file.path.clone(),
                        remote: file.remote.is_some(),
                        cursor: file.cursor,
                        preview: file.tab_preview,
                    })
                    .collect(),
                active: self.active_editor,
                search_history: self.file_search.history.clone(),
            };
            self.workspace_states.workspaces.insert(id, state);
        }
        if let Err(error) =
            save_workspace_states(&self.workspace_state_path, &self.workspace_states)
        {
            self.error = Some(format!("cannot save workspace state: {error}"));
        }
    }

    /// Reopen the editors recorded for `id` when a workspace has no in-memory
    /// runtime (first launch, or a workspace that was closed). Remote tabs are
    /// skipped because their connection is established by the pane; they come
    /// back through the in-memory `SpaceRuntime` path instead.
    fn restore_workspace_editors(&mut self, id: &str) {
        if !self.settings.editor.restore_open_editors || !self.editors.is_empty() {
            return;
        }
        let Some(state) = self.workspace_states.workspaces.get(id).cloned() else {
            return;
        };
        if !state.search_history.is_empty() {
            self.file_search.history = state.search_history.clone();
        }
        let Some(fs) = self.fs.as_ref() else {
            return;
        };
        for entry in state.open.iter().take(24) {
            if entry.remote {
                continue;
            }
            let Ok(content) = fs.read_file(&entry.path) else {
                continue;
            };
            let mut file = OpenFile::from_content(content);
            file.cursor = entry.cursor.min(file.text.len());
            file.tab_preview = entry.preview && self.settings.editor.preview_tabs;
            self.editors.push(file);
        }
        if !self.editors.is_empty() {
            self.active_editor = self
                .active_editor
                .min(state.active)
                .min(self.editors.len() - 1);
        }
        self.load_hot_exit_backups(id);
    }

    fn hot_exit_dir(&self) -> PathBuf {
        self.state_path.with_file_name("backups")
    }

    fn hot_exit_path(&self, workspace: &str) -> PathBuf {
        let safe: String = workspace
            .chars()
            .map(|ch| {
                if ch.is_ascii_alphanumeric() || ch == '-' || ch == '_' {
                    ch
                } else {
                    '_'
                }
            })
            .collect();
        self.hot_exit_dir().join(format!("{safe}.json"))
    }

    /// Restore dirty buffers saved by `Drop`. A buffer whose file was deleted
    /// becomes orphaned; a changed file keeps the backup as a dirty buffer so
    /// the user can decide.
    fn load_hot_exit_backups(&mut self, id: &str) {
        if !self.settings.editor.hot_exit {
            return;
        }
        let path = self.hot_exit_path(id);
        let Ok(text) = std::fs::read_to_string(&path) else {
            return;
        };
        let Ok(backup) = serde_json::from_str::<BackupFile>(&text) else {
            return;
        };
        let root = self.fs.as_ref().map(|fs| fs.root().to_path_buf());
        for entry in backup.entries {
            if entry.text == entry.original {
                continue;
            }
            let mut file = if let Some(index) = self
                .editors
                .iter()
                .position(|file| file.path == entry.path && file.remote.is_none())
            {
                self.editors.remove(index)
            } else {
                let Ok(content) = self
                    .fs
                    .as_ref()
                    .ok_or(())
                    .and_then(|fs| fs.read_file(&entry.path).map_err(|_| ()))
                else {
                    // The file is gone: keep the dirty text as an orphan.
                    let mut orphan = OpenFile {
                        path: entry.path.clone(),
                        abs_path: root
                            .as_ref()
                            .map(|root| root.join(&entry.path))
                            .unwrap_or_default(),
                        text: entry.text.clone(),
                        original: entry.original.clone(),
                        eol: entry.eol,
                        encoding: entry.encoding,
                        etag: entry.etag.clone(),
                        mtime: entry.mtime,
                        size: entry.size,
                        language: cob_fs::language_for(
                            Path::new(&entry.path)
                                .extension()
                                .and_then(|ext| ext.to_str())
                                .unwrap_or(""),
                        )
                        .to_string(),
                        binary: false,
                        image: false,
                        truncated: false,
                        read_only: false,
                        cursor: entry.cursor.min(entry.text.len()),
                        error: None,
                        conflict: None,
                        remote: None,
                        undo: Vec::new(),
                        redo: Vec::new(),
                        version: 0,
                        preview: false,
                        tab_preview: false,
                        external_change: None,
                        orphan: true,
                        image_zoom: None,
                        image_pan: Point::default(),
                        diff: None,
                        save_path: None,
                    };
                    orphan.tab_preview = false;
                    self.editors.push(orphan);
                    continue;
                };
                OpenFile::from_content(content)
            };
            file.text = entry.text;
            file.original = entry.original;
            file.cursor = entry.cursor.min(file.text.len());
            file.etag = entry.etag;
            file.mtime = entry.mtime;
            file.size = entry.size;
            file.encoding = entry.encoding;
            file.eol = entry.eol;
            file.orphan = !self
                .fs
                .as_ref()
                .is_some_and(|fs| fs.stat(&file.path).is_ok());
            file.tab_preview = false;
            self.editors.push(file);
        }
        if !self.editors.is_empty() {
            self.active_editor = self.active_editor.min(self.editors.len() - 1);
        }
    }

    fn write_hot_exit_backups(&self) {
        let Some(id) = self.workspaces.active_id() else {
            return;
        };
        let path = self.hot_exit_path(id);
        let entries: Vec<BackupEntry> = self
            .editors
            .iter()
            .filter(|file| file.dirty() && !file.binary && !file.read_only && file.remote.is_none())
            .map(|file| BackupEntry {
                path: file.path.clone(),
                text: file.text.clone(),
                original: file.original.clone(),
                etag: file.etag.clone(),
                mtime: file.mtime,
                size: file.size,
                cursor: file.cursor,
                encoding: file.encoding,
                eol: file.eol,
            })
            .collect();
        if entries.is_empty() {
            let _ = std::fs::remove_file(path);
            return;
        }
        let backup = BackupFile { entries };
        let Ok(text) = serde_json::to_string_pretty(&backup) else {
            return;
        };
        if let Some(parent) = path.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        let _ = std::fs::write(path, text);
    }

    fn restore_active_layout(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let Some(id) = self.workspaces.active_id().map(str::to_string) else {
            return false;
        };
        let Some(stored) = self.stored_layouts.spaces.get(&id).cloned() else {
            return false;
        };
        self.restore_stored_layout(stored, window, cx)
    }

    fn restore_stored_layout(
        &mut self,
        stored: StoredSpace,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if stored.layout.tabs.is_empty() {
            return false;
        }
        let mut leaf_ids = Vec::new();
        for tab in &stored.layout.tabs {
            for pane_id in tab.leaves() {
                if !leaf_ids.iter().any(|id| id == pane_id) {
                    leaf_ids.push(pane_id.to_string());
                }
            }
        }
        if leaf_ids.is_empty() {
            return false;
        }
        for pane_id in &leaf_ids {
            match stored.panes.get(pane_id) {
                Some(pane) if pane.local || pane.ssh.is_some() => {}
                _ => return false,
            }
        }

        let mut panes: HashMap<String, PaneRuntime> = HashMap::new();
        let mut restored_ssh = Vec::new();
        let mut max_id = 0u64;
        for pane_id in &leaf_ids {
            let Some(pane) = stored.panes.get(pane_id) else {
                continue;
            };
            if let Some(ssh) = &pane.ssh {
                let config = SshConfig {
                    host: ssh.host.clone(),
                    port: ssh.port,
                    user: ssh.user.clone(),
                    auth: SshAuth::Key {
                        path: ssh.key_path.clone(),
                        passphrase: None,
                    },
                    cols: 100,
                    rows: 28,
                    scrollback: 10_000,
                    accept_unknown_host_key: ssh.accept_unknown_host_key,
                    known_hosts_path: None,
                };
                let result = runtime::runtime().block_on(tokio::time::timeout(
                    Duration::from_secs(15),
                    cob_ssh::connect_session(config),
                ));
                let session = match result {
                    Ok(Ok(session)) => session,
                    _ => {
                        for pane in panes.values() {
                            pane.session.kill();
                        }
                        return false;
                    }
                };
                let remote_ip = session.remote_ip.clone();
                let handle = Arc::new(session.terminal);
                let control = session.control;
                let view = cx.new(|cx| TerminalView::new(handle.clone(), cx));
                panes.insert(
                    pane_id.clone(),
                    PaneRuntime {
                        session: handle,
                        view,
                        title: pane.title.clone(),
                        kind: SessionKind::Ssh,
                        cwd: None,
                        program: None,
                        args: Vec::new(),
                        ssh_control: Some(control.clone()),
                        ssh_ip: remote_ip,
                        remote_fs: None,
                        remote_root: None,
                    },
                );
                restored_ssh.push((pane_id.clone(), control));
                if let Some(digits) = pane_id.strip_prefix('p') {
                    max_id = max_id.max(digits.parse::<u64>().unwrap_or(0));
                }
                continue;
            }
            let cwd = self.shell_cwd(pane.cwd.clone());
            let config = SessionConfig {
                program: pane.program.clone(),
                args: pane.args.clone(),
                cwd: cwd.clone(),
                env: self.shell_env(),
                cols: 100,
                rows: 28,
                label: pane.title.clone(),
                starship: self.starship_launch(),
                ..SessionConfig::default()
            };
            match spawn_local(config) {
                Ok(handle) => {
                    let handle = Arc::new(handle);
                    let view = cx.new(|cx| TerminalView::new(handle.clone(), cx));
                    panes.insert(
                        pane_id.clone(),
                        PaneRuntime {
                            session: handle,
                            view,
                            title: pane.title.clone(),
                            kind: SessionKind::Local,
                            cwd,
                            program: pane.program.clone(),
                            args: pane.args.clone(),
                            ssh_control: None,
                            ssh_ip: None,
                            remote_fs: None,
                            remote_root: None,
                        },
                    );
                }
                Err(_) => {
                    for pane in panes.values() {
                        pane.session.kill();
                    }
                    return false;
                }
            }
            if let Some(digits) = pane_id.strip_prefix('p') {
                max_id = max_id.max(digits.parse::<u64>().unwrap_or(0));
            }
        }
        for tab in &stored.layout.tabs {
            if let Some(digits) = tab.id.strip_prefix('t') {
                max_id = max_id.max(digits.parse::<u64>().unwrap_or(0));
            }
            for split in tab.split_ids() {
                if let Some(digits) = split.strip_prefix('s') {
                    max_id = max_id.max(digits.parse::<u64>().unwrap_or(0));
                }
            }
        }
        self.next_id = max_id;
        self.layout = stored.layout;
        self.panes = panes;
        self.focus_pending = self.layout.active().and_then(|tab| tab.active_pane.clone());
        for (pane_id, control) in restored_ssh {
            self.start_remote_workspace(pane_id, control, cx);
        }
        if let Some(pane_id) = self.focus_pending.clone() {
            if let Some(pane) = self.panes.get(&pane_id) {
                pane.view.read(cx).focus(window);
            }
        }
        true
    }

    fn load_workspace_runtime(
        &mut self,
        id: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if let Some(space) = self.spaces.remove(id) {
            self.layout = space.layout;
            self.panes = space.panes;
            self.editors = space.editors;
            self.active_editor = space
                .active_editor
                .min(self.editors.len().saturating_sub(1));
            return true;
        }
        if let Some(stored) = self.stored_layouts.spaces.get(id).cloned() {
            return self.restore_stored_layout(stored, window, cx);
        }
        false
    }

    fn switch_workspace(&mut self, id: &str, window: &mut Window, cx: &mut Context<Self>) {
        let id = id.to_string();
        // Selecting a workspace always reveals its sessions; the chevron is
        // the one place that folds them back up.
        self.collapsed_workspaces.remove(&id);
        if self.workspaces.active_id() == Some(id.as_str()) {
            if self.layout.tabs.is_empty() && !self.load_workspace_runtime(&id, window, cx) {
                self.spawn_local_tab(window, cx);
            }
            if self.fs.is_none() {
                self.sync_workspace_fs(cx);
            }
            return;
        }
        let Some(current) = self.workspaces.active_id().map(str::to_string) else {
            if self.workspaces.activate(&id) {
                self.layout = Layout::new();
                self.panes = HashMap::new();
                if !self.load_workspace_runtime(&id, window, cx) {
                    self.spawn_local_tab(window, cx);
                }
                self.sync_workspace_fs(cx);
                self.record_local_workspace();
                self.persist_state();
                self.persist_layouts();
                cx.notify();
            }
            return;
        };

        self.persist_layouts();
        self.persist_workspace_state();
        let layout = std::mem::take(&mut self.layout);
        let panes = std::mem::take(&mut self.panes);
        let editors = std::mem::take(&mut self.editors);
        let active_editor = std::mem::take(&mut self.active_editor);
        self.spaces.insert(
            current.clone(),
            SpaceRuntime {
                layout,
                panes,
                editors,
                active_editor,
            },
        );
        if !self.workspaces.activate(&id) {
            if let Some(space) = self.spaces.remove(&current) {
                self.layout = space.layout;
                self.panes = space.panes;
                self.editors = space.editors;
                self.active_editor = space.active_editor;
            }
            self.workspaces.activate(&current);
            return;
        }

        self.editors.clear();
        self.active_editor = 0;
        if !self.load_workspace_runtime(&id, window, cx) {
            self.layout = Layout::new();
            self.panes = HashMap::new();
        }
        if self.layout.tabs.is_empty() {
            self.spawn_local_tab(window, cx);
        } else {
            self.focus_pending = self.layout.active().and_then(|tab| tab.active_pane.clone());
            self.focus_active(window, cx);
        }
        self.error = None;
        self.sync_workspace_fs(cx);
        self.restore_workspace_editors(&id);
        self.record_local_workspace();
        self.apply_font_size(cx);
        self.persist_state();
        self.persist_layouts();
        self.scan_agents(cx);
        cx.notify();
    }

    fn load_space(&mut self, id: &str, window: &mut Window, cx: &mut Context<Self>) {
        self.editors.clear();
        self.active_editor = 0;
        if !self.load_workspace_runtime(id, window, cx) {
            self.layout = Layout::new();
            self.panes.clear();
        }
        if self.layout.tabs.is_empty() {
            self.spawn_local_tab(window, cx);
        } else {
            self.focus_pending = self.layout.active().and_then(|tab| tab.active_pane.clone());
            self.focus_active(window, cx);
        }
        self.apply_font_size(cx);
        self.sync_workspace_fs(cx);
        self.restore_workspace_editors(id);
    }

    fn request_remove_workspace(&mut self, id: &str, cx: &mut Context<Self>) {
        self.pending_workspace_close = Some(id.to_string());
        cx.notify();
    }

    fn confirm_remove_workspace(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(id) = self.pending_workspace_close.take() else {
            return;
        };
        self.remove_workspace(&id, window, cx);
    }

    fn remove_workspace(&mut self, id: &str, window: &mut Window, cx: &mut Context<Self>) {
        let was_active = self.workspaces.active_id() == Some(id);
        self.collapsed_workspaces.remove(id);
        self.stored_layouts.spaces.remove(id);
        self.workspace_states.workspaces.remove(id);
        if was_active {
            for pane in self.panes.values() {
                pane.session.kill();
            }
            self.panes.clear();
            self.layout = Layout::new();
        } else if let Some(space) = self.spaces.remove(id) {
            for pane in space.panes.values() {
                pane.session.kill();
            }
        }
        if self.workspaces.remove(id).is_none() {
            return;
        }
        if was_active {
            if let Some(next) = self.workspaces.active_id().map(str::to_string) {
                self.workspaces.activate(&next);
                self.load_space(&next, window, cx);
            } else {
                self.layout = Layout::new();
                self.panes.clear();
                self.editors.clear();
                self.active_editor = 0;
            }
        }
        self.sync_workspace_fs(cx);
        self.record_local_workspace();
        self.persist_state();
        self.persist_layouts();
        self.scan_agents(cx);
        cx.notify();
    }

    fn open_workspace_modal(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let input = cx.new(|cx| TextField::new("", "D:\\src or ~/src", false, cx));
        input.read(cx).focus(window);
        self.workspace_input = Some(input);
        self.workspace_error = None;
        cx.notify();
    }

    fn commit_workspace(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(input) = self.workspace_input.clone() else {
            return;
        };
        let raw = input.read(cx).value().trim().to_string();
        if raw.is_empty() {
            self.workspace_error = Some("Enter a folder path.".to_string());
            cx.notify();
            return;
        }
        let path = expand_tilde(&raw);
        let previous = self.workspaces.active_id().map(str::to_string);
        match self.workspaces.add_local(path) {
            Ok(workspace) => {
                if let Some(previous) = previous {
                    self.workspaces.activate(&previous);
                }
                self.workspace_input = None;
                self.workspace_error = None;
                self.switch_workspace(&workspace.id, window, cx);
            }
            Err(error) => {
                self.workspace_error = Some(error.to_string());
                cx.notify();
            }
        }
    }

    fn explorer_sort(&self) -> SortOrder {
        match self.settings.explorer.sort_order {
            ExplorerSortOrder::Default => SortOrder::Default,
            ExplorerSortOrder::Mixed => SortOrder::Mixed,
            ExplorerSortOrder::FilesFirst => SortOrder::FilesFirst,
            ExplorerSortOrder::Type => SortOrder::Type,
            ExplorerSortOrder::Modified => SortOrder::Modified,
        }
    }

    fn apply_explorer_settings(&mut self) {
        let sort = self.explorer_sort();
        let show_hidden = self.settings.explorer.show_hidden;
        let nesting = NestingConfig::compile(
            self.settings.explorer.file_nesting,
            self.settings.explorer.file_nesting_expand,
            self.settings
                .explorer
                .file_nesting_patterns
                .iter()
                .map(|pattern| (pattern.parent.as_str(), pattern.children.as_str())),
        );
        let badges: Vec<BadgeRule> = self
            .settings
            .explorer
            .badges
            .iter()
            .filter_map(|rule| BadgeRule::new(&rule.pattern, &rule.label, rule.color.as_deref()))
            .collect();
        for explorer in [&mut self.file_tree.explorer, &mut self.remote_tree.explorer] {
            explorer.set_sort(sort);
            explorer.show_hidden = show_hidden;
            explorer.nesting = nesting.clone();
            explorer.badges = badges.clone();
        }
    }

    /// Mirror the FILES filter input into both trees. Rendering only reads the
    /// value, so this never schedules a second frame.
    fn sync_tree_filter(&mut self, cx: &Context<Self>) {
        let value = self.tree_filter.read(cx).value().trim().to_string();
        if self.file_tree.explorer.filter != value {
            self.file_tree.explorer.filter = value.clone();
        }
        if self.remote_tree.explorer.filter != value {
            self.remote_tree.explorer.filter = value;
        }
    }

    fn cycle_explorer_sort(&mut self, cx: &mut Context<Self>) {
        let all = ExplorerSortOrder::ALL;
        let index = all
            .iter()
            .position(|order| *order == self.settings.explorer.sort_order)
            .unwrap_or(0);
        self.settings.explorer.sort_order = all[(index + 1) % all.len()];
        self.apply_explorer_settings();
        self.save_settings();
        cx.notify();
    }

    fn toggle_show_hidden(&mut self, cx: &mut Context<Self>) {
        self.settings.explorer.show_hidden = !self.settings.explorer.show_hidden;
        self.apply_explorer_settings();
        self.save_settings();
        self.reload_tree();
        if self.active_remote().is_some() {
            self.reload_remote_tree(cx);
        }
        cx.notify();
    }

    fn sync_workspace_fs(&mut self, cx: &mut Context<Self>) {
        self.editor_fullscreen = false;
        self.dock_tab = DockTab::Files;
        self.apply_explorer_settings();
        self.file_tree.explorer.clear_selection();
        self.file_dialog = None;
        self.inline_file_edit = None;
        self.file_undo.clear();
        self.file_error = None;
        self.fs = self
            .workspaces
            .active_root()
            .and_then(|root| LocalFs::new(root).ok());
        if let Some(fs) = self.fs.as_mut() {
            fs.set_excludes(self.settings.exclude.clone());
        }
        // A workspace switch must not merge the previous workspace's tree.
        self.file_tree.explorer.set_nodes(Vec::new());
        self.file_tree_scroll
            .scroll_to_item(0, gpui::ScrollStrategy::Top);
        self.remote_tree_scroll
            .scroll_to_item(0, gpui::ScrollStrategy::Top);
        self.reload_tree();
        self.sync_git();
        self.start_files_watcher(cx);
    }

    fn sync_git(&mut self) {
        // A workspace/pane switch invalidates any in-flight save refresh.
        self.git_async_generation = self.git_async_generation.wrapping_add(1);
        self.git_timeline_generation = self.git_timeline_generation.wrapping_add(1);
        self.git_timeline_path = None;
        self.git_timeline.clear();
        if let Some(remote) = self.active_remote_git() {
            self.remote_git = Some(remote);
            self.git = None;
            self.git_status = None;
            self.git_worktrees.clear();
            self.git_error = None;
            self.sync_scm_snapshot();
            return;
        }
        self.remote_git = None;
        let Some(root) = self.workspaces.active_root() else {
            self.git = None;
            self.git_status = None;
            self.git_error = Some("no workspace".to_string());
            self.sync_scm_snapshot();
            return;
        };
        match GitRepo::new(root) {
            Ok(repo) => {
                self.git_status = repo.status().ok();
                self.git_branches = repo.branches().unwrap_or_default();
                self.git_branch_details = repo.branches_detailed().unwrap_or_default();
                self.git_log = repo.log(15).unwrap_or_default();
                self.git_stashes = repo.stash_list().unwrap_or_default();
                self.git_worktrees = repo.worktrees().unwrap_or_default();
                self.git_error = match self.git_status {
                    Some(_) => None,
                    None => Some("could not read git status".to_string()),
                };
                self.git = Some(repo);
                self.sync_scm_snapshot();
            }
            Err(error) => {
                self.git = None;
                self.git_status = None;
                self.git_error = Some(error.to_string());
                self.sync_scm_snapshot();
            }
        }
    }

    /// Settings that affect SCM grouping. Kept in one place so the UI and the
    /// snapshot always agree.
    fn scm_options(&self) -> ScmOptions {
        let untracked = match self.settings.scm.untracked_changes {
            UntrackedChanges::Mixed => UntrackedMode::Mixed,
            UntrackedChanges::Separate => UntrackedMode::Separate,
            UntrackedChanges::Hidden => UntrackedMode::Hidden,
        };
        ScmOptions {
            untracked,
            open_diff_on_click: self.settings.scm.open_diff_on_click,
            always_show_staged: self.settings.scm.always_show_staged,
        }
    }

    /// Rebuild the SCM view model from the last Git status. Called after every
    /// status refresh so the panel never renders a stale grouping.
    fn sync_scm_snapshot(&mut self) {
        let options = self.scm_options();
        match self.git_status.as_ref() {
            Some(status) => {
                let snapshot = ScmSnapshot::from_status(status, &options);
                self.scm.set_snapshot(snapshot);
            }
            None => self.scm = ScmViewState::default(),
        }
        self.git_rows_revision = self.git_rows_revision.wrapping_add(1);
    }

    /// Debounced refresh after an editor save. Several files can be saved in
    /// one autosave pass; only the last refresh should run.
    fn schedule_git_refresh(&mut self, cx: &mut Context<Self>) {
        self.git_refresh_generation = self.git_refresh_generation.wrapping_add(1);
        let generation = self.git_refresh_generation;
        cx.spawn(async move |this, cx| {
            cx.background_executor()
                .timer(Duration::from_millis(250))
                .await;
            let _ = this.update(cx, |this, cx| {
                if this.git_refresh_generation == generation {
                    this.refresh_git_async(cx);
                }
            });
        })
        .detach();
    }

    /// Save-triggered refresh. Git status is a blocking subprocess, so it runs
    /// on a worker thread; a generation counter discards stale results.
    fn refresh_git_async(&mut self, cx: &mut Context<Self>) {
        if self.remote_git.is_some() {
            self.refresh_remote_git(cx);
            return;
        }
        let Some(repo) = self.git.clone() else {
            return;
        };
        self.git_async_generation = self.git_async_generation.wrapping_add(1);
        let generation = self.git_async_generation;
        let (tx, rx) = async_channel::bounded(1);
        std::thread::spawn(move || {
            let _ = tx.send_blocking(repo.status());
        });
        cx.spawn(async move |this, cx| {
            let Ok(result) = rx.recv().await else {
                return;
            };
            let _ = this.update(cx, |this, cx| {
                if this.git_async_generation != generation {
                    return;
                }
                match result {
                    Ok(status) => {
                        this.git_status = Some(status);
                        this.sync_scm_snapshot();
                        this.git_error = None;
                        this.close_stale_git_views(cx);
                        this.refresh_quick_diff();
                    }
                    Err(error) => this.git_error = Some(error.to_string()),
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn refresh_git(&mut self, cx: &mut Context<Self>) {
        // A synchronous refresh supersedes any save-triggered worker result.
        self.git_async_generation = self.git_async_generation.wrapping_add(1);
        if self.remote_git.is_some() {
            self.refresh_remote_git(cx);
            return;
        }
        if let Some(repo) = self.git.as_ref() {
            match repo.status() {
                Ok(status) => {
                    self.git_status = Some(status);
                    self.git_branches = repo.branches().unwrap_or_default();
                    self.git_branch_details = repo.branches_detailed().unwrap_or_default();
                    self.git_log = repo.log(15).unwrap_or_default();
                    self.git_stashes = repo.stash_list().unwrap_or_default();
                    self.git_worktrees = repo.worktrees().unwrap_or_default();
                    self.git_error = None;
                    self.sync_scm_snapshot();
                    self.close_stale_git_views(cx);
                    self.refresh_quick_diff();
                }
                Err(error) => self.git_error = Some(error.to_string()),
            }
        }
        self.sync_git_timeline(cx, true);
        cx.notify();
    }

    fn refresh_remote_git(&mut self, cx: &mut Context<Self>) {
        let Some(remote) = self.remote_git.clone() else {
            return;
        };
        self.remote_git_generation += 1;
        let generation = self.remote_git_generation;
        let root = remote.root.clone();
        let root_for_task = root.clone();
        let root_for_update = root.clone();
        let (tx, rx) = async_channel::bounded(1);
        runtime::runtime().spawn(async move {
            let status_command = format!(
                "git -C {} status --porcelain=v2 --branch --untracked-files=all",
                shq(&root_for_task)
            );
            let branch_command = format!(
                "git -C {} branch --format=%(refname:short)",
                shq(&root_for_task)
            );
            let log_command = format!(
                "git -C {} log -n 15 --format=%h%x09%an%x09%ad%x09%s --date=short",
                shq(&root_for_task)
            );
            let status = remote
                .control
                .exec(&status_command, Duration::from_secs(8), 2 * 1024 * 1024)
                .await;
            let branches = remote
                .control
                .exec(&branch_command, Duration::from_secs(8), 512 * 1024)
                .await;
            let log = remote
                .control
                .exec(&log_command, Duration::from_secs(8), 1024 * 1024)
                .await;
            let _ = tx.send((status, branches, log)).await;
        });
        cx.spawn(async move |this, cx| {
            let Ok((status, branches, log)) = rx.recv().await else {
                return;
            };
            let _ = this.update(cx, |this, cx| {
                if this.remote_git_generation != generation {
                    return;
                }
                let mut status_refreshed = false;
                match status {
                    Ok(output) if !output.rejected && !output.timed_out => {
                        this.git_status = Some(parse_status(
                            &output.stdout_text(),
                            PathBuf::from(&root_for_update),
                        ));
                        this.sync_scm_snapshot();
                        status_refreshed = true;
                        if output.stderr.is_empty() {
                            this.git_error = None;
                        } else {
                            this.git_error = Some(output.stderr_text());
                        }
                    }
                    Ok(output) => {
                        let error = output.stderr_text();
                        this.git_error = Some(if error.is_empty() {
                            "remote git command failed".to_string()
                        } else {
                            error
                        });
                    }
                    Err(error) => this.git_error = Some(format!("{error:#}")),
                }
                if let Ok(output) = branches {
                    if !output.rejected && !output.timed_out {
                        this.git_branches = parse_branches(&output.stdout_text());
                    }
                }
                if let Ok(output) = log {
                    if !output.rejected && !output.timed_out {
                        this.git_log = parse_log(&output.stdout_text());
                    }
                }
                if status_refreshed {
                    this.close_stale_git_views(cx);
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    /// Recompute gutter marks for the active editor from `git diff`. Quick Diff
    /// is local-only; remote panes fall back to the diff tab.
    fn refresh_quick_diff(&mut self) {
        let Some(file) = self.active_file() else {
            return;
        };
        if file.remote.is_some() || file.diff.is_some() || file.binary {
            return;
        }
        let path = file.path.clone();
        let Some(repo) = self.git.as_ref() else {
            self.quick_diff_marks.remove(&path);
            return;
        };
        let Ok(hunks) = repo.diff_hunks(&path, false) else {
            self.quick_diff_marks.remove(&path);
            return;
        };
        let mut marks = Vec::new();
        for hunk in hunks {
            let Some((old_start, old_count, new_start, new_count)) =
                parse_hunk_header(&hunk.header)
            else {
                continue;
            };
            if new_count == 0 {
                marks.push(QuickDiffMark {
                    line: new_start.max(1),
                    kind: QuickDiffKind::Deleted,
                });
                continue;
            }
            for line in new_start..new_start + new_count {
                marks.push(QuickDiffMark {
                    line,
                    kind: if old_count == 0 {
                        QuickDiffKind::Added
                    } else {
                        QuickDiffKind::Modified
                    },
                });
            }
            let _ = old_start;
        }
        marks.sort_by_key(|mark| mark.line);
        marks.dedup_by_key(|mark| mark.line);
        self.quick_diff_marks.insert(path, marks);
    }

    /// Close Git views whose changes no longer exist, for example after the
    /// user committed and pushed a file that was open in a diff tab. Leaving
    /// the stale tab around invites reverting content that is already in the
    /// branch.
    fn close_stale_git_views(&mut self, cx: &mut Context<Self>) {
        let Some(status) = self.git_status.clone() else {
            return;
        };
        let root = status.root.clone();
        let active_remote = self.remote_git.is_some();

        if let Some(hunks) = self.hunks.as_ref() {
            if hunks.repo_root == root
                && hunks.remote.is_some() == active_remote
                && git_side_is_stale(&status, &hunks.path, hunks.staged)
            {
                self.hunks = None;
            }
        }

        let mut stale = Vec::new();
        for (index, file) in self.editors.iter().enumerate() {
            let Some(view) = file.diff.as_ref() else {
                continue;
            };
            let view = view.borrow();
            if view.repo_root != root || view.remote.is_some() != active_remote {
                continue;
            }
            if git_side_is_stale(&status, &view.diff.path, view.diff.staged) {
                stale.push(index);
            }
        }
        if stale.is_empty() {
            return;
        }

        let active_removed = stale.contains(&self.active_editor);
        let removed_before = stale
            .iter()
            .filter(|&&index| index < self.active_editor)
            .count();
        for &index in stale.iter().rev() {
            self.editors.remove(index);
        }
        if self.editors.is_empty() {
            self.active_editor = 0;
            self.editor_fullscreen = false;
            self.focus_pending = self.layout.active().and_then(|tab| tab.active_pane.clone());
        } else {
            self.active_editor = self
                .active_editor
                .saturating_sub(removed_before)
                .min(self.editors.len() - 1);
            if active_removed {
                self.focus_editor_pending = true;
            }
        }
        cx.notify();
    }

    /// Remove an open side-by-side diff tab for `path`/`staged`. Used when a
    /// reload finds that the change being reviewed is gone.
    fn remove_diff_tab(&mut self, path: &str, staged: bool, cx: &mut Context<Self>) -> bool {
        let Some(index) = self.editors.iter().position(|file| {
            file.diff.as_ref().is_some_and(|view| {
                let view = view.borrow();
                view.diff.path == path && view.diff.staged == staged
            })
        }) else {
            return false;
        };
        let was_active = index == self.active_editor;
        self.editors.remove(index);
        if was_active {
            if self.editors.is_empty() {
                self.active_editor = 0;
                self.editor_fullscreen = false;
                self.focus_pending = self.layout.active().and_then(|tab| tab.active_pane.clone());
            } else {
                self.active_editor = self.active_editor.min(self.editors.len() - 1);
                self.focus_editor_pending = true;
            }
        } else if index < self.active_editor {
            self.active_editor -= 1;
        }
        cx.notify();
        true
    }

    fn open_hunks(&mut self, path: String, staged: bool, cx: &mut Context<Self>) {
        if let Some(remote) = self.remote_git.clone() {
            let remote_for_view = remote.clone();
            let command = format!(
                "git -C {} diff --no-color --no-ext-diff --unified=3{} -- {}",
                shq(&remote.root),
                if staged { " --cached" } else { "" },
                shq(&path)
            );
            let path_for_update = path.clone();
            let (tx, rx) = async_channel::bounded(1);
            runtime::runtime().spawn(async move {
                let result = remote
                    .control
                    .exec(&command, Duration::from_secs(10), 2 * 1024 * 1024)
                    .await;
                let _ = tx.send(result).await;
            });
            cx.spawn(async move |this, cx| {
                let Ok(result) = rx.recv().await else {
                    return;
                };
                let _ = this.update(cx, |this, cx| {
                    match result {
                        Ok(output) => {
                            this.hunks = Some(HunkView {
                                path: path_for_update,
                                staged,
                                hunks: parse_hunks(&output.stdout_text()),
                                repo_root: PathBuf::from(&remote_for_view.root),
                                remote: Some(remote_for_view),
                            });
                            this.hunk_scroll.scroll_to_item(0);
                            this.git_error = None;
                        }
                        Err(error) => this.git_error = Some(format!("{error:#}")),
                    }
                    cx.notify();
                });
            })
            .detach();
            return;
        }
        let Some(repo) = self.git.as_ref() else {
            return;
        };
        let repo_root = repo.root().to_path_buf();
        match repo.diff_hunks(&path, staged) {
            Ok(hunks) => {
                self.hunks = Some(HunkView {
                    path,
                    staged,
                    hunks,
                    repo_root,
                    remote: None,
                });
                self.hunk_scroll.scroll_to_item(0);
                self.git_error = None;
            }
            Err(error) => self.git_error = Some(error.to_string()),
        }
        cx.notify();
    }

    fn apply_hunk(&mut self, index: usize, cx: &mut Context<Self>) {
        let Some(view) = self.hunks.as_ref() else {
            return;
        };
        let Some(hunk) = view.hunks.get(index).cloned() else {
            return;
        };
        let path = view.path.clone();
        let staged = view.staged;
        let remote = view.remote.clone();
        if let Some(remote) = remote {
            let patch = hunk_patch(&path, &hunk);
            let command = format!(
                "git -C {} apply --cached --whitespace=nowarn{} -",
                shq(&remote.root),
                if staged { " --reverse" } else { "" }
            );
            let generation = self.remote_git_generation;
            let (tx, rx) = async_channel::bounded(1);
            runtime::runtime().spawn(async move {
                let result = remote
                    .control
                    .exec_with_stdin(
                        &command,
                        patch.as_bytes(),
                        Duration::from_secs(15),
                        1024 * 1024,
                    )
                    .await;
                let _ = tx.send(result).await;
            });
            cx.spawn(async move |this, cx| {
                let Ok(result) = rx.recv().await else {
                    return;
                };
                let _ = this.update(cx, |this, cx| {
                    if this.remote_git_generation != generation {
                        return;
                    }
                    match result {
                        Ok(output) if output.exit_status == Some(0) && !output.rejected => {
                            this.hunks = None;
                            this.git_error = None;
                            this.refresh_remote_git(cx);
                        }
                        Ok(output) => {
                            let error = output.stderr_text();
                            this.git_error = Some(if error.is_empty() {
                                "remote git apply failed".to_string()
                            } else {
                                error
                            });
                        }
                        Err(error) => this.git_error = Some(format!("{error:#}")),
                    }
                    cx.notify();
                });
            })
            .detach();
            return;
        }
        let Some(repo) = self.git.as_ref() else {
            return;
        };
        match repo.stage_hunk(&path, &hunk, staged) {
            Ok(()) => {
                self.hunks = None;
                self.git_error = None;
                self.refresh_git(cx);
            }
            Err(error) => self.git_error = Some(error.to_string()),
        }
        cx.notify();
    }

    fn git_stage(&mut self, path: String, cx: &mut Context<Self>) {
        self.git_stage_many(vec![path], cx);
    }

    fn git_stage_many(&mut self, paths: Vec<String>, cx: &mut Context<Self>) {
        if paths.is_empty() {
            return;
        }
        if let Some(remote) = self.remote_git.clone() {
            let list = paths
                .iter()
                .map(|path| shq(path))
                .collect::<Vec<_>>()
                .join(" ");
            let command = format!("git -C {} add -- {}", shq(&remote.root), list);
            self.remote_git_run(command, cx);
            return;
        }
        let error = if let Some(repo) = self.git.as_ref() {
            repo.stage(&paths).err().map(|error| error.to_string())
        } else {
            None
        };
        self.refresh_git(cx);
        if let Some(error) = error {
            // A successful status refresh clears `git_error`; re-apply the
            // staging failure so the panel does not silently look unchanged.
            self.git_error = Some(error);
            cx.notify();
        }
        for path in &paths {
            self.reload_open_diff(path, cx);
        }
    }

    fn git_unstage(&mut self, path: String, cx: &mut Context<Self>) {
        self.git_unstage_many(vec![path], cx);
    }

    fn git_unstage_many(&mut self, paths: Vec<String>, cx: &mut Context<Self>) {
        if paths.is_empty() {
            return;
        }
        if let Some(remote) = self.remote_git.clone() {
            let list = paths
                .iter()
                .map(|path| shq(path))
                .collect::<Vec<_>>()
                .join(" ");
            let command = format!("git -C {} reset -- {}", shq(&remote.root), list);
            self.remote_git_run(command, cx);
            return;
        }
        if let Some(repo) = self.git.as_ref() {
            if let Err(error) = repo.unstage(&paths) {
                self.git_error = Some(error.to_string());
            }
        }
        self.refresh_git(cx);
        for path in &paths {
            self.reload_open_diff(path, cx);
        }
    }

    fn git_section_paths(&self, kind: ScmSectionKind) -> Vec<String> {
        self.scm
            .snapshot
            .as_ref()
            .and_then(|snapshot| snapshot.section(kind))
            .map(|section| {
                section
                    .resources
                    .iter()
                    .map(|resource| resource.path.clone())
                    .collect()
            })
            .unwrap_or_default()
    }

    fn git_stage_section(&mut self, kind: ScmSectionKind, cx: &mut Context<Self>) {
        let paths = self.git_section_paths(kind);
        self.git_stage_many(paths, cx);
    }

    fn git_unstage_section(&mut self, kind: ScmSectionKind, cx: &mut Context<Self>) {
        let paths = self.git_section_paths(kind);
        self.git_unstage_many(paths, cx);
    }

    fn git_discard(&mut self, path: String, cx: &mut Context<Self>) {
        let untracked = self
            .git_status
            .as_ref()
            .and_then(|status| status.files.iter().find(|file| file.path == path))
            .is_some_and(|file| file.index == '?' || file.kind == "untracked");
        if let Some(remote) = self.remote_git.clone() {
            let command = if untracked {
                format!("git -C {} clean -f -- {}", shq(&remote.root), shq(&path))
            } else {
                format!(
                    "git -C {} restore --worktree -- {}",
                    shq(&remote.root),
                    shq(&path)
                )
            };
            self.remote_git_run(command, cx);
            return;
        }
        if untracked && self.settings.scm.discard_untracked_to_trash {
            if let Some(fs) = self.fs.as_ref() {
                match fs.delete_to_trash(&path) {
                    Ok(()) => self
                        .file_undo
                        .push(FileUndo::Trashed { path: path.clone() }),
                    Err(error) => {
                        self.git_error = Some(error.to_string());
                        cx.notify();
                        return;
                    }
                }
            }
            self.reload_tree();
            self.refresh_local_inline_parent(&parent_path(&path));
            self.refresh_git(cx);
            cx.notify();
            return;
        }
        if let Some(repo) = self.git.as_ref() {
            if let Err(error) = repo.discard(&[path.clone()]) {
                self.git_error = Some(error.to_string());
            }
        }
        self.refresh_git(cx);
        self.reload_open_diff(&path, cx);
    }

    /// Discard a staged entry completely: unstage it and throw away the
    /// working-tree content as well, so the file returns to HEAD.
    fn git_discard_staged(&mut self, path: String, cx: &mut Context<Self>) {
        if let Some(remote) = self.remote_git.clone() {
            let directory = shq(&remote.root);
            let file = shq(&path);
            let command = format!(
                "git -C {directory} reset -- {file} && git -C {directory} restore --worktree -- {file} || git -C {directory} clean -f -- {file}"
            );
            self.remote_git_run(command, cx);
            return;
        }
        if let Some(repo) = self.git.as_ref() {
            if let Err(error) = repo.discard_staged(&[path.clone()]) {
                self.git_error = Some(error.to_string());
            }
        }
        self.refresh_git(cx);
        self.reload_open_diff(&path, cx);
    }

    /// Run the discard that the confirmation dialog is asking about.
    fn confirm_discard(&mut self, cx: &mut Context<Self>) {
        let Some(pending) = self.pending_discard.take() else {
            return;
        };
        if pending.staged {
            self.git_discard_staged(pending.path, cx);
        } else {
            self.git_discard(pending.path, cx);
        }
        cx.notify();
    }

    /// Confirmation for the ↺ buttons: discarding throws work away, so it should
    /// never happen on a single stray click.
    fn discard_modal(&self, cx: &mut Context<Self>) -> AnyElement {
        let Some(pending) = self.pending_discard.as_ref() else {
            return div().into_any_element();
        };
        let path = pending.path.clone();
        let staged = pending.staged;
        div()
            .absolute()
            .occlude()
            .top_0()
            .left_0()
            .size_full()
            .flex()
            .items_center()
            .justify_center()
            .bg(theme::overlay())
            .child(
                div()
                    .w(px(420.0))
                    .rounded_lg()
                    .bg(rgba(theme::panel()))
                    .border_1()
                    .border_color(rgba(theme::border_strong()))
                    .p_5()
                    .flex()
                    .flex_col()
                    .gap_3()
                    .child(
                        div()
                            .text_lg()
                            .font_weight(gpui::FontWeight::BOLD)
                            .child(self.tr("Discard changes?", "丢弃修改？")),
                    )
                    .child(
                        div()
                            .text_sm()
                            .text_color(rgba(theme::danger()))
                            .child(path),
                    )
                    .child(
                        div()
                            .text_xs()
                            .text_color(rgba(theme::muted()))
                            .child(if staged {
                                self.tr(
                                    "The file is unstaged and restored to HEAD. These changes cannot be recovered.",
                                    "会取消暂存并把文件恢复到 HEAD，这些改动无法恢复。",
                                )
                            } else {
                                self.tr(
                                    "The file is restored to HEAD. These changes cannot be recovered.",
                                    "会把文件恢复到 HEAD，这些改动无法恢复。",
                                )
                            }),
                    )
                    .child(
                        div()
                            .flex()
                            .justify_end()
                            .gap_2()
                            .child(
                                div()
                                    .id("discard-cancel")
                                    .px_3()
                                    .py_2()
                                    .rounded_md()
                                    .bg(rgba(theme::input_bg()))
                                    .border_1()
                                    .border_color(rgba(theme::border_soft()))
                                    .text_sm()
                                    .cursor_pointer()
                                    .hover(|style| style.bg(rgba(theme::hover_strong())))
                                    .on_click(cx.listener(|this, _event, _window, cx| {
                                        this.pending_discard = None;
                                        cx.notify();
                                    }))
                                    .child(self.tr("Cancel", "取消")),
                            )
                            .child(
                                div()
                                    .id("discard-confirm")
                                    .px_3()
                                    .py_2()
                                    .rounded_md()
                                    .bg(rgba(theme::danger_bg()))
                                    .border_1()
                                    .border_color(rgba(theme::danger_border()))
                                    .text_sm()
                                    .text_color(rgba(theme::danger_text()))
                                    .cursor_pointer()
                                    .hover(|style| {
                                        style
                                            .bg(rgba(theme::danger()))
                                            .text_color(rgba(theme::bg()))
                                    })
                                    .on_click(cx.listener(|this, _event, _window, cx| {
                                        this.confirm_discard(cx);
                                    }))
                                    .child(self.tr("Discard", "丢弃")),
                            ),
                    ),
            )
            .into_any_element()
    }

    fn move_conflict_modal(&self, cx: &mut Context<Self>) -> AnyElement {
        let Some(pending) = self.pending_move_conflict.as_ref() else {
            return div().into_any_element();
        };
        let count = pending.clipboard.paths.len();
        let target = pending.target_dir.clone();
        div()
            .absolute()
            .occlude()
            .top_0()
            .left_0()
            .size_full()
            .flex()
            .items_center()
            .justify_center()
            .bg(theme::overlay())
            .child(
                div()
                    .w(px(440.0))
                    .rounded_lg()
                    .bg(rgba(theme::panel()))
                    .border_1()
                    .border_color(rgba(theme::border_strong()))
                    .p_5()
                    .flex()
                    .flex_col()
                    .gap_3()
                    .child(
                        div()
                            .text_lg()
                            .font_weight(gpui::FontWeight::BOLD)
                            .child(self.tr("Name already exists", "名称已存在")),
                    )
                    .child(
                        div()
                            .text_sm()
                            .text_color(rgba(theme::text_secondary()))
                            .child(format!(
                                "{} {count} {} {}",
                                self.tr("Moving", "移动"),
                                self.tr("item(s) into", "个项目到"),
                                if target.is_empty() {
                                    self.tr("the workspace root", "工作区根目录")
                                } else {
                                    target.clone()
                                },
                            )),
                    )
                    .child(
                        div()
                            .text_xs()
                            .text_color(rgba(theme::muted()))
                            .child(self.tr(
                                "Overwrite replaces the existing entry (moved to the trash). Keep both adds a copy suffix.",
                                "覆盖会把现有项目移入回收站；保留两者会自动添加 copy 后缀。",
                            )),
                    )
                    .child(
                        div()
                            .flex()
                            .justify_end()
                            .gap_2()
                            .child(
                                div()
                                    .id("move-conflict-cancel")
                                    .px_3()
                                    .py_2()
                                    .rounded_md()
                                    .bg(rgba(theme::input_bg()))
                                    .border_1()
                                    .border_color(rgba(theme::border_soft()))
                                    .text_sm()
                                    .cursor_pointer()
                                    .on_click(cx.listener(|this, _event, _window, cx| {
                                        this.pending_move_conflict = None;
                                        cx.notify();
                                    }))
                                    .child(self.tr("Cancel", "取消")),
                            )
                            .child(
                                div()
                                    .id("move-conflict-keep")
                                    .px_3()
                                    .py_2()
                                    .rounded_md()
                                    .bg(rgba(theme::accent_bg()))
                                    .border_1()
                                    .border_color(rgba(theme::accent_border()))
                                    .text_sm()
                                    .text_color(rgba(theme::accent()))
                                    .cursor_pointer()
                                    .on_click(cx.listener(|this, _event, _window, cx| {
                                        this.resolve_move_conflict(false, cx);
                                    }))
                                    .child(self.tr("Keep both", "保留两者")),
                            )
                            .child(
                                div()
                                    .id("move-conflict-overwrite")
                                    .px_3()
                                    .py_2()
                                    .rounded_md()
                                    .bg(rgba(theme::danger_bg()))
                                    .border_1()
                                    .border_color(rgba(theme::danger_border()))
                                    .text_sm()
                                    .text_color(rgba(theme::danger_text()))
                                    .cursor_pointer()
                                    .on_click(cx.listener(|this, _event, _window, cx| {
                                        this.resolve_move_conflict(true, cx);
                                    }))
                                    .child(self.tr("Overwrite", "覆盖")),
                            ),
                    ),
            )
            .into_any_element()
    }

    /// Refresh an already-open side-by-side tab for `path` after a Git action
    /// changes its underlying content.
    fn reload_open_diff(&mut self, path: &str, cx: &mut Context<Self>) {
        // Only refresh the tab that is actually on screen: replacing an
        // inactive tab through `set_active_file` would steal the user's focus.
        let found = self.active_file().and_then(|file| {
            file.diff.as_ref().and_then(|view| {
                let borrowed = view.borrow();
                if borrowed.diff.path == path {
                    Some((borrowed.diff.staged, borrowed.orig_path.clone()))
                } else {
                    None
                }
            })
        });
        if let Some((staged, orig)) = found {
            self.load_diff(path, orig.as_deref(), staged, None, cx);
        }
    }

    fn commit_options(&self) -> CommitOptions {
        CommitOptions {
            amend: self.git_amend,
            sign_off: self.settings.scm.always_sign_off,
            all: false,
            no_verify: false,
            allow_empty: false,
        }
    }

    /// Validate the input before committing. Empty messages are errors; length
    /// hints are warnings shown under the input but do not block the commit.
    fn commit_message_for_commit(&mut self, cx: &Context<Self>) -> Option<String> {
        let message = self.git_message.read(cx).value().trim().to_string();
        if self.settings.scm.input_validation
            && let Some(validation) = validate_commit_message(
                &message,
                self.settings.scm.input_validation_length,
                self.settings.scm.input_validation_subject_length,
            )
            && validation.severity == ValidationSeverity::Error
        {
            self.git_error = Some(validation.message);
            return None;
        }
        if message.is_empty() && !self.git_amend {
            self.git_error = Some("commit message is empty".to_string());
            return None;
        }
        Some(message)
    }

    /// Apply smart commit and return the paths that must be staged, if any.
    fn smart_commit_decision(&self) -> (SmartCommitPlan, Vec<String>) {
        let Some(snapshot) = self.scm.snapshot.as_ref() else {
            return (SmartCommitPlan::Nothing, Vec::new());
        };
        let staged = snapshot
            .section(ScmSectionKind::Staged)
            .map(|section| section.count())
            .unwrap_or(0);
        let changes = snapshot
            .section(ScmSectionKind::Changes)
            .map(|section| section.count())
            .unwrap_or(0);
        let untracked = snapshot
            .section(ScmSectionKind::Untracked)
            .map(|section| section.count())
            .unwrap_or(0);
        // `mixed` puts untracked files in Changes, so derive them separately.
        let untracked_only = self
            .git_status
            .as_ref()
            .map(|status| {
                status
                    .files
                    .iter()
                    .filter(|file| file.index == '?' || file.kind == "untracked")
                    .count()
            })
            .unwrap_or(untracked);
        let changes_tracked = changes.saturating_sub(untracked_only);
        let plan = cob_scm::smart_commit_plan(
            staged,
            changes_tracked,
            untracked_only,
            self.settings.scm.enable_smart_commit,
            matches!(
                self.settings.scm.smart_commit_changes,
                SmartCommitChanges::Tracked
            ),
        );
        let paths = match plan {
            SmartCommitPlan::StageTracked => snapshot
                .section(ScmSectionKind::Changes)
                .map(|section| {
                    section
                        .resources
                        .iter()
                        .filter(|resource| resource.code != 'U')
                        .map(|resource| resource.path.clone())
                        .collect()
                })
                .unwrap_or_default(),
            _ => Vec::new(),
        };
        (plan, paths)
    }

    fn git_commit(&mut self, cx: &mut Context<Self>) {
        let Some(message) = self.commit_message_for_commit(cx) else {
            cx.notify();
            return;
        };
        let options = self.commit_options();
        if let Some(remote) = self.remote_git.clone() {
            let stage = match self.smart_commit_decision().0 {
                SmartCommitPlan::StageAll => "git add -A && ",
                SmartCommitPlan::StageTracked => "git add -u && ",
                SmartCommitPlan::NoStagedChanges => {
                    self.git_error = Some(
                        "no staged changes; enable smart commit or stage files first".to_string(),
                    );
                    cx.notify();
                    return;
                }
                SmartCommitPlan::Nothing => {
                    self.git_error = Some("there are no changes to commit".to_string());
                    cx.notify();
                    return;
                }
                _ => "",
            };
            let mut flags = String::new();
            if options.amend {
                flags.push_str(" --amend");
            }
            if options.sign_off {
                flags.push_str(" --signoff");
            }
            if message.is_empty() {
                flags.push_str(" --no-edit");
            }
            let command = if message.is_empty() {
                format!("{stage}git -C {} commit{flags}", shq(&remote.root))
            } else {
                format!(
                    "{stage}git -C {} commit{flags} -m {}",
                    shq(&remote.root),
                    shq(&message)
                )
            };
            self.git_message.update(cx, |field, cx| field.clear(cx));
            self.git_amend = false;
            self.remote_git_run(command, cx);
            return;
        }
        let (plan, paths) = self.smart_commit_decision();
        match plan {
            SmartCommitPlan::NoStagedChanges => {
                self.git_error =
                    Some("no staged changes; enable smart commit or stage files first".to_string());
                cx.notify();
                return;
            }
            SmartCommitPlan::Nothing => {
                self.git_error = Some("there are no changes to commit".to_string());
                cx.notify();
                return;
            }
            SmartCommitPlan::StageAll => {
                if let Some(repo) = self.git.as_ref()
                    && let Err(error) = repo.stage_all()
                {
                    self.git_error = Some(error.to_string());
                    cx.notify();
                    return;
                }
            }
            SmartCommitPlan::StageTracked => {
                if !paths.is_empty()
                    && let Some(repo) = self.git.as_ref()
                    && let Err(error) = repo.stage(&paths)
                {
                    self.git_error = Some(error.to_string());
                    cx.notify();
                    return;
                }
            }
            SmartCommitPlan::CommitIndex => {}
        }
        let result = self
            .git
            .as_ref()
            .ok_or_else(|| "not a git repository".to_string())
            .and_then(|repo| {
                repo.commit_with(&message, options)
                    .map_err(|error| error.to_string())
            });
        match result {
            Ok(_) => {
                self.git_message.update(cx, |field, cx| field.clear(cx));
                self.git_error = None;
                self.git_amend = false;
                match self.settings.scm.post_commit_command {
                    PostCommitCommand::Push | PostCommitCommand::Sync => {
                        self.git_remote(GitRemote::Push, cx);
                    }
                    PostCommitCommand::None => {}
                }
            }
            Err(error) => self.git_error = Some(error),
        }
        self.refresh_git(cx);
    }

    fn git_commit_and_push(&mut self, cx: &mut Context<Self>) {
        let previous = self.settings.scm.post_commit_command;
        self.settings.scm.post_commit_command = PostCommitCommand::Push;
        self.git_commit(cx);
        // The post-commit setting is a preference, not a one-shot; keep it.
        self.settings.scm.post_commit_command = previous;
    }

    fn switch_git_branch(&mut self, branch: String, cx: &mut Context<Self>) {
        if let Some(remote) = self.remote_git.clone() {
            let command = format!("git -C {} switch -- {}", shq(&remote.root), shq(&branch));
            self.show_branches = false;
            self.remote_git_run(command, cx);
            return;
        }
        if let Some(repo) = self.git.as_ref() {
            match repo.switch_branch(&branch) {
                Ok(()) => {
                    self.git_error = None;
                    self.show_branches = false;
                }
                Err(error) => self.git_error = Some(error.to_string()),
            }
        }
        self.refresh_git(cx);
    }

    /// Run the SCM Action Button: Commit, Publish, Sync or Continue.
    fn git_action_button(&mut self, cx: &mut Context<Self>) {
        let Some(snapshot) = self.scm.snapshot.clone() else {
            return;
        };
        if !snapshot.action_button.enabled {
            return;
        }
        match snapshot.action_button.action {
            ScmAction::Commit => self.git_commit(cx),
            ScmAction::Publish => {
                let branch = snapshot.branch.clone();
                if let Some(remote) = self.remote_git.clone() {
                    let command = format!(
                        "git -C {} push -u origin {}",
                        shq(&remote.root),
                        shq(&branch)
                    );
                    self.remote_git_run(command, cx);
                } else if let Some(repo) = self.git.as_ref() {
                    match repo.publish_branch(&branch) {
                        Ok(output) => {
                            let first = output.lines().next().unwrap_or("").trim();
                            self.git_error = (!first.is_empty()).then(|| first.to_string());
                        }
                        Err(error) => self.git_error = Some(error.to_string()),
                    }
                    self.refresh_git(cx);
                }
            }
            ScmAction::Sync => self.git_sync(cx),
            ScmAction::Continue => self.git_continue(cx),
            ScmAction::None => {}
        }
    }

    fn git_sync(&mut self, cx: &mut Context<Self>) {
        if let Some(remote) = self.remote_git.clone() {
            let command = format!(
                "git -C {} pull --ff-only --no-rebase --no-edit && git -C {} push",
                shq(&remote.root),
                shq(&remote.root)
            );
            self.remote_git_run(command, cx);
            return;
        }
        let Some(repo) = self.git.as_ref() else {
            return;
        };
        let result = repo.pull().and_then(|_| repo.push());
        match result {
            Ok(output) => {
                let first = output.lines().next().unwrap_or("").trim();
                self.git_error = (!first.is_empty()).then(|| first.to_string());
            }
            Err(error) => self.git_error = Some(error.to_string()),
        }
        self.refresh_git(cx);
    }

    fn git_continue(&mut self, cx: &mut Context<Self>) {
        if self.remote_git.is_some() {
            let operation = self
                .git_status
                .as_ref()
                .map(|status| status.operation)
                .unwrap_or(GitOperation::None);
            let verb = match operation {
                GitOperation::Merge | GitOperation::None => "commit --no-edit",
                GitOperation::Rebase => "rebase --continue",
                GitOperation::CherryPick => "cherry-pick --continue",
            };
            if let Some(remote) = self.remote_git.clone() {
                let command = format!("git -C {} {verb}", shq(&remote.root));
                self.remote_git_run(command, cx);
            }
            return;
        }
        let Some(repo) = self.git.as_ref() else {
            return;
        };
        let result = match repo.operation() {
            GitOperation::Merge => repo.merge_continue(),
            GitOperation::Rebase => repo.rebase_continue(),
            GitOperation::CherryPick => repo.cherry_pick_continue(),
            GitOperation::None => repo.merge_continue(),
        };
        match result {
            Ok(_) => self.git_error = None,
            Err(error) => self.git_error = Some(error.to_string()),
        }
        self.refresh_git(cx);
    }

    fn resolve_git_conflict(
        &mut self,
        path: String,
        side: Option<ConflictSide>,
        cx: &mut Context<Self>,
    ) {
        if let Some(remote) = self.remote_git.clone() {
            let flag = match side {
                Some(ConflictSide::Ours) => "checkout --ours -- ",
                Some(ConflictSide::Theirs) => "checkout --theirs -- ",
                None => "",
            };
            let command = if flag.is_empty() {
                format!("git -C {} add -- {}", shq(&remote.root), shq(&path))
            } else {
                format!(
                    "git -C {} {flag}{} && git -C {} add -- {}",
                    shq(&remote.root),
                    shq(&path),
                    shq(&remote.root),
                    shq(&path)
                )
            };
            self.remote_git_run(command, cx);
            return;
        }
        if let Some(repo) = self.git.as_ref() {
            let result = match side {
                Some(side) => repo.resolve_conflict(&path, side),
                None => repo.mark_resolved(&path),
            };
            if let Err(error) = result {
                self.git_error = Some(error.to_string());
            }
        }
        self.reload_open_diff(&path, cx);
        self.refresh_git(cx);
    }

    fn start_new_branch(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let input = cx.new(|cx| TextField::new("", "new branch name", false, cx));
        input.read(cx).focus(window);
        self.branch_input = Some(input);
        self.branch_error = None;
        cx.notify();
    }

    fn commit_new_branch(&mut self, cx: &mut Context<Self>) {
        let Some(input) = self.branch_input.clone() else {
            return;
        };
        let name = input.read(cx).value().trim().to_string();
        if name.is_empty() {
            self.branch_error = Some(self.tr("Enter a branch name.", "请输入分支名。"));
            cx.notify();
            return;
        }
        if let Some(remote) = self.remote_git.clone() {
            let command = format!("git -C {} switch -c {}", shq(&remote.root), shq(&name));
            self.branch_input = None;
            self.remote_git_run(command, cx);
            return;
        }
        if let Some(repo) = self.git.as_ref() {
            match repo.create_branch(&name) {
                Ok(()) => {
                    self.branch_input = None;
                    self.branch_error = None;
                    self.git_error = None;
                }
                Err(error) => self.branch_error = Some(error.to_string()),
            }
        }
        self.refresh_git(cx);
        cx.notify();
    }

    fn delete_git_branch(&mut self, name: String, cx: &mut Context<Self>) {
        if let Some(remote) = self.remote_git.clone() {
            let command = format!("git -C {} branch -d -- {}", shq(&remote.root), shq(&name));
            self.remote_git_run(command, cx);
            return;
        }
        if let Some(repo) = self.git.as_ref() {
            match repo.delete_branch(&name, false) {
                Ok(()) => self.git_error = None,
                Err(error) => self.git_error = Some(error.to_string()),
            }
        }
        self.refresh_git(cx);
    }

    // -- worktrees ---------------------------------------------------------

    fn start_new_worktree(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.git.is_none() {
            self.git_error =
                Some(self.tr("Worktrees need a local repository.", "工作树需要本地仓库。"));
            cx.notify();
            return;
        }
        let branch = cx.new(|cx| TextField::new("", "new branch name", false, cx));
        let path = cx
            .new(|cx| TextField::new("", "worktree folder (blank = next to the repo)", false, cx));
        branch.read(cx).focus(window);
        self.git_worktrees_open = true;
        self.worktree_branch_input = Some(branch);
        self.worktree_path_input = Some(path);
        self.worktree_create_branch = true;
        self.worktree_error = None;
        cx.notify();
    }

    fn cancel_new_worktree(&mut self, cx: &mut Context<Self>) {
        self.worktree_branch_input = None;
        self.worktree_path_input = None;
        self.worktree_error = None;
        cx.notify();
    }

    fn commit_new_worktree(&mut self, cx: &mut Context<Self>) {
        let (Some(branch_input), Some(path_input)) = (
            self.worktree_branch_input.clone(),
            self.worktree_path_input.clone(),
        ) else {
            return;
        };
        let branch = branch_input.read(cx).value().trim().to_string();
        let raw_path = path_input.read(cx).value().trim().to_string();
        if branch.is_empty() {
            self.worktree_error = Some(self.tr("Enter a branch name.", "请输入分支名。"));
            cx.notify();
            return;
        }
        let Some(repo) = self.git.as_ref() else {
            return;
        };
        let path = if raw_path.is_empty() {
            default_worktree_path(repo.root(), &branch)
        } else {
            expand_tilde(&raw_path)
        };
        match repo.add_worktree(&path, &branch, self.worktree_create_branch) {
            Ok(_) => {
                self.worktree_branch_input = None;
                self.worktree_path_input = None;
                self.worktree_error = None;
                self.git_worktrees_open = true;
            }
            Err(error) => self.worktree_error = Some(error.to_string()),
        }
        self.refresh_git(cx);
    }

    fn open_git_worktree(&mut self, path: PathBuf, window: &mut Window, cx: &mut Context<Self>) {
        match self.workspaces.add_local(path) {
            Ok(workspace) => self.switch_workspace(&workspace.id, window, cx),
            Err(error) => {
                self.git_error = Some(error.to_string());
                cx.notify();
            }
        }
    }

    fn remove_git_worktree(&mut self, path: PathBuf, cx: &mut Context<Self>) {
        if let Some(repo) = self.git.as_ref() {
            match repo.remove_worktree(&path) {
                Ok(()) => self.git_error = None,
                Err(error) => self.git_error = Some(error.to_string()),
            }
        }
        self.refresh_git(cx);
    }

    /// Refresh the TIMELINE list for the active editor file. `force` re-reads
    /// history even when the path did not change (after a commit or save).
    fn sync_git_timeline(&mut self, cx: &mut Context<Self>, force: bool) {
        let Some((raw_path, remote_file)) = self
            .active_file()
            .map(|file| (file.path.clone(), file.remote.is_some()))
        else {
            self.git_timeline.clear();
            self.git_timeline_path = None;
            return;
        };
        // Diff tabs carry a synthetic label; history belongs to the file.
        let path = timeline_source_path(&raw_path).to_string();
        if !force && self.git_timeline_path.as_deref() == Some(path.as_str()) {
            return;
        }
        self.git_timeline_path = Some(path.clone());
        self.git_timeline_generation = self.git_timeline_generation.wrapping_add(1);
        let generation = self.git_timeline_generation;
        if !remote_file {
            if let Some(repo) = self.git.as_ref() {
                self.git_timeline = repo.file_log(&path, 15).unwrap_or_default();
            } else {
                self.git_timeline.clear();
            }
            return;
        }
        self.git_timeline.clear();
        let Some(remote) = self.remote_git.clone() else {
            return;
        };
        let command = format!(
            "git -C {} log -n 15 --follow --format=%h%x09%an%x09%ad%x09%s --date=short -- {}",
            shq(&remote.root),
            shq(&path)
        );
        let (tx, rx) = async_channel::bounded(1);
        runtime::runtime().spawn(async move {
            let result = remote
                .control
                .exec(&command, Duration::from_secs(15), 256 * 1024)
                .await;
            let _ = tx.send(result).await;
        });
        cx.spawn(async move |this, cx| {
            let Ok(result) = rx.recv().await else {
                return;
            };
            let _ = this.update(cx, |this, cx| {
                if this.git_timeline_generation != generation {
                    return;
                }
                if let Ok(output) = result
                    && !output.rejected
                    && !output.timed_out
                    && output.exit_status.is_none_or(|status| status == 0)
                {
                    this.git_timeline = parse_log(&output.stdout_text());
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn stash_changes(&mut self, cx: &mut Context<Self>) {
        if let Some(repo) = self.git.as_ref() {
            match repo.stash("CobDeck stash", true) {
                Ok(_) => self.git_error = None,
                Err(error) => self.git_error = Some(error.to_string()),
            }
        }
        self.git_stashes_open = true;
        self.refresh_git(cx);
    }

    fn apply_stash(&mut self, index: usize, pop: bool, cx: &mut Context<Self>) {
        if let Some(repo) = self.git.as_ref() {
            match repo.stash_apply(index, pop) {
                Ok(_) => self.git_error = None,
                Err(error) => self.git_error = Some(error.to_string()),
            }
        }
        self.refresh_git(cx);
    }

    fn drop_stash(&mut self, index: usize, cx: &mut Context<Self>) {
        if let Some(repo) = self.git.as_ref() {
            match repo.stash_drop(index) {
                Ok(()) => self.git_error = None,
                Err(error) => self.git_error = Some(error.to_string()),
            }
        }
        self.refresh_git(cx);
    }

    fn git_remote(&mut self, action: GitRemote, cx: &mut Context<Self>) {
        if let Some(remote) = self.remote_git.clone() {
            let verb = match action {
                GitRemote::Fetch => "fetch --prune --no-recurse-submodules",
                GitRemote::Pull => "pull --ff-only --no-rebase --no-edit",
                GitRemote::Push => "push",
            };
            let command = format!("git -C {} {verb}", shq(&remote.root));
            self.remote_git_run(command, cx);
            return;
        }
        let Some(repo) = self.git.as_ref() else {
            return;
        };
        let result = match action {
            GitRemote::Fetch => repo.fetch(),
            GitRemote::Pull => repo.pull(),
            GitRemote::Push => repo.push(),
        };
        match result {
            Ok(output) => {
                let first = output.lines().next().unwrap_or("").trim();
                self.git_error = (!first.is_empty()).then(|| first.to_string());
            }
            Err(error) => self.git_error = Some(error.to_string()),
        }
        self.refresh_git(cx);
    }

    fn remote_git_run(&mut self, command: String, cx: &mut Context<Self>) {
        let Some(remote) = self.remote_git.clone() else {
            return;
        };
        let generation = self.remote_git_generation;
        let (tx, rx) = async_channel::bounded(1);
        runtime::runtime().spawn(async move {
            let result = remote
                .control
                .exec(&command, Duration::from_secs(20), 1024 * 1024)
                .await;
            let _ = tx.send(result).await;
        });
        cx.spawn(async move |this, cx| {
            let Ok(result) = rx.recv().await else {
                return;
            };
            let _ = this.update(cx, |this, cx| {
                if this.remote_git_generation != generation {
                    return;
                }
                match result {
                    Ok(output) => {
                        let failed = output.rejected
                            || output.timed_out
                            || output.exit_status.is_some_and(|status| status != 0);
                        if failed {
                            let error = output.stderr_text();
                            this.git_error = Some(if error.is_empty() {
                                "remote git command failed".to_string()
                            } else {
                                error
                            });
                        } else {
                            this.git_error = None;
                        }
                    }
                    Err(error) => this.git_error = Some(format!("{error:#}")),
                }
                this.refresh_remote_git(cx);
            });
        })
        .detach();
    }

    fn sync_remote_tree(&mut self, cx: &mut Context<Self>) {
        let Some(fs) = self.active_remote() else {
            self.remote_tree = RemoteTreeState::default();
            return;
        };
        let root = fs.root().to_string();
        if self.remote_tree.root.as_deref() != Some(root.as_str()) {
            self.remote_tree = RemoteTreeState {
                root: Some(root),
                ..RemoteTreeState::default()
            };
            self.apply_explorer_settings();
            self.reload_remote_tree(cx);
        } else if self.remote_tree.explorer.nodes.is_empty()
            && !self.remote_tree.loading
            && self.remote_tree.error.is_none()
        {
            self.reload_remote_tree(cx);
        }
    }

    fn reload_remote_tree(&mut self, cx: &mut Context<Self>) {
        let Some(fs) = self.active_remote() else {
            return;
        };
        let show_hidden = self.remote_tree.explorer.show_hidden;
        self.remote_tree.generation += 1;
        let generation = self.remote_tree.generation;
        self.remote_tree.loading = true;
        self.remote_tree.error = None;
        let (tx, rx) = async_channel::bounded(1);
        runtime::runtime().spawn(async move {
            let result = fs.list("", show_hidden).await;
            let _ = tx.send(result).await;
        });
        cx.spawn(async move |this, cx| {
            let Ok(result) = rx.recv().await else {
                return;
            };
            let _ = this.update(cx, |this, cx| {
                if this.remote_tree.generation != generation {
                    return;
                }
                this.remote_tree.loading = false;
                match result {
                    Ok(listing) => {
                        let nodes = listing
                            .entries
                            .into_iter()
                            .map(remote_explorer_node)
                            .collect();
                        this.remote_tree.explorer.merge_roots(nodes);
                        this.remote_tree.error = None;
                    }
                    Err(error) => {
                        this.remote_tree.explorer.set_nodes(Vec::new());
                        this.remote_tree.error = Some(error.to_string());
                    }
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    fn toggle_remote_dir(&mut self, path: &str, cx: &mut Context<Self>) {
        let Some(node) = self.remote_tree.explorer.find(path) else {
            return;
        };
        let expanded = node.expanded;
        let loaded = node.loaded;
        if expanded {
            self.remote_tree.explorer.set_expanded(path, false);
            cx.notify();
            return;
        }
        if loaded {
            self.remote_tree.explorer.set_expanded(path, true);
            cx.notify();
            return;
        }

        let Some(fs) = self.active_remote() else {
            return;
        };
        let show_hidden = self.remote_tree.explorer.show_hidden;
        let generation = self.remote_tree.generation;
        let path_owned = path.to_string();
        let path_for_update = path.to_string();
        let (tx, rx) = async_channel::bounded(1);
        runtime::runtime().spawn(async move {
            let result = fs.list(&path_owned, show_hidden).await;
            let _ = tx.send(result).await;
        });
        cx.spawn(async move |this, cx| {
            let Ok(result) = rx.recv().await else {
                return;
            };
            let _ = this.update(cx, |this, cx| {
                if this.remote_tree.generation != generation {
                    return;
                }
                match result {
                    Ok(listing) => {
                        let children = listing
                            .entries
                            .into_iter()
                            .map(remote_explorer_node)
                            .collect();
                        this.remote_tree
                            .explorer
                            .set_children(&path_for_update, children);
                        this.remote_tree.error = None;
                    }
                    Err(error) => {
                        let message = error.to_string();
                        this.remote_tree
                            .explorer
                            .set_error(&path_for_update, message.clone());
                        this.remote_tree.error = Some(message);
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn upload_remote_file(&mut self, cx: &mut Context<Self>) {
        let Some(fs) = self.active_remote() else {
            return;
        };
        let selected = self
            .remote_tree
            .selected_path()
            .map(str::to_string)
            .unwrap_or_default();
        let directory = if !selected.is_empty() && self.remote_is_dir(&selected) {
            selected
        } else {
            selected
                .rsplit_once('/')
                .map(|(parent, _)| parent.to_string())
                .unwrap_or_default()
        };
        let receiver = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: Some("Upload file".into()),
        });
        cx.spawn(async move |this, cx| {
            let Ok(result) = receiver.await else {
                return;
            };
            let Some(paths) = result.ok().flatten() else {
                return;
            };
            let Some(source) = paths.into_iter().next() else {
                return;
            };
            let Some(name) = source.file_name().and_then(|name| name.to_str()) else {
                return;
            };
            let target = if directory.is_empty() {
                name.to_string()
            } else {
                format!("{directory}/{name}")
            };
            let target_for_task = target.clone();
            let (tx, rx) = async_channel::bounded(1);
            runtime::runtime().spawn(async move {
                let result = match std::fs::read(&source) {
                    Ok(bytes) => fs
                        .write_file(&target_for_task, &bytes)
                        .await
                        .map_err(|error| error.to_string()),
                    Err(error) => Err(error.to_string()),
                };
                let _ = tx.send(result).await;
            });
            let Ok(result) = rx.recv().await else {
                return;
            };
            let _ = this.update(cx, |this, cx| {
                match result {
                    Ok(()) => {
                        this.refresh_remote_dir(&directory, cx);
                        this.remote_tree.explorer.select_only(&target);
                    }
                    Err(error) => this.remote_tree.error = Some(error),
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn handle_dropped_files(&mut self, paths: Vec<PathBuf>, cx: &mut Context<Self>) {
        if paths.is_empty() {
            return;
        }
        if let Some(fs) = self.active_remote() {
            let selected = self
                .remote_tree
                .selected_path()
                .map(str::to_string)
                .unwrap_or_default();
            let directory = if !selected.is_empty() && self.remote_is_dir(&selected) {
                selected
            } else {
                selected
                    .rsplit_once('/')
                    .map(|(parent, _)| parent.to_string())
                    .unwrap_or_default()
            };
            let directory_for_ui = directory.clone();
            let (tx, rx) = async_channel::bounded(1);
            runtime::runtime().spawn(async move {
                for source in paths {
                    let Some(name) = source.file_name().and_then(|name| name.to_str()) else {
                        continue;
                    };
                    let target = if directory.is_empty() {
                        name.to_string()
                    } else {
                        format!("{directory}/{name}")
                    };
                    let Ok(bytes) = std::fs::read(&source) else {
                        continue;
                    };
                    if fs.write_file(&target, &bytes).await.is_err() {
                        let _ = tx.send(Err(target)).await;
                        return;
                    }
                }
                let _ = tx.send(Ok(())).await;
            });
            cx.spawn(async move |this, cx| {
                let Ok(result) = rx.recv().await else {
                    return;
                };
                let _ = this.update(cx, |this, cx| {
                    match result {
                        Ok(()) => this.refresh_remote_dir(&directory_for_ui, cx),
                        Err(path) => {
                            this.remote_tree.error = Some(format!("upload failed: {path}"))
                        }
                    }
                    cx.notify();
                });
            })
            .detach();
            return;
        }
        let Some(fs) = self.fs.as_ref() else {
            return;
        };
        let root = fs.root().to_path_buf();
        let mut copied = 0;
        let mut undo_operations = Vec::new();
        let mut error = None;
        for source in paths {
            let Some(name) = source.file_name() else {
                continue;
            };
            let target = root.join(name);
            if target.exists() {
                error = Some(format!("already exists: {}", target.display()));
                continue;
            }
            let relative = target
                .strip_prefix(&root)
                .ok()
                .and_then(|path| path.to_str())
                .map(|path| path.replace('\\', "/"));
            match std::fs::copy(&source, &target) {
                Ok(_) => {
                    copied += 1;
                    if let Some(path) = relative {
                        undo_operations.push(FileUndo::Copied { path });
                    }
                }
                Err(error_value) => error = Some(error_value.to_string()),
            }
        }
        if copied > 0 {
            if undo_operations.len() == 1 {
                self.file_undo.push(undo_operations.remove(0));
            } else if !undo_operations.is_empty() {
                self.file_undo.push(FileUndo::Batch {
                    operations: undo_operations,
                });
            }
            self.reload_tree();
        }
        if let Some(error) = error {
            self.file_tree.error = Some(error);
        }
        cx.notify();
    }

    fn download_remote_file(&mut self, cx: &mut Context<Self>) {
        let Some(fs) = self.active_remote() else {
            return;
        };
        let Some(path) = self.remote_tree.selected_path().map(str::to_string) else {
            return;
        };
        if self.remote_is_dir(&path) {
            return;
        }
        let Some(root) = self.workspaces.active_root() else {
            return;
        };
        let name = path.rsplit('/').next().unwrap_or("download").to_string();
        let target = root.join(&name);
        if target.exists() {
            self.remote_tree.error =
                Some(format!("local target already exists: {}", target.display()));
            return;
        }
        let path_for_task = path.clone();
        let (tx, rx) = async_channel::bounded(1);
        runtime::runtime().spawn(async move {
            let result = fs
                .read_file(&path_for_task)
                .await
                .map_err(|error| error.to_string());
            let _ = tx.send(result).await;
        });
        cx.spawn(async move |this, cx| {
            let Ok(result) = rx.recv().await else {
                return;
            };
            let _ = this.update(cx, |this, cx| {
                match result {
                    Ok(file) => match std::fs::write(&target, &file.bytes) {
                        Ok(()) => {
                            this.remote_tree.explorer.select_only(&path);
                            this.remote_tree.error = None;
                        }
                        Err(error) => this.remote_tree.error = Some(error.to_string()),
                    },
                    Err(error) => this.remote_tree.error = Some(error),
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn open_remote_path(&mut self, path: &str, _window: &mut Window, cx: &mut Context<Self>) {
        // Re-clicking the file that is already active is not a jump.
        if self.active_file().map(|file| file.path.as_str()) != Some(path) {
            self.remember_position(&NavPosition {
                path: path.to_string(),
                line: 0,
                column: 0,
            });
        }
        self.open_remote_at(path, None, 0, cx);
    }

    fn open_remote_at(
        &mut self,
        path: &str,
        line: Option<usize>,
        column: usize,
        cx: &mut Context<Self>,
    ) {
        if let Some(index) = self.editors.iter().position(|file| file.path == path) {
            self.active_editor = index;
            self.focus_editor_pending = true;
            if let Some(file) = self.active_file_mut() {
                if let Some(line) = line {
                    file.cursor = line_column_offset(&file.text, line.saturating_sub(1), column);
                    self.reveal_editor_cursor();
                }
            }
            cx.notify();
            return;
        }
        let Some(fs) = self.active_remote() else {
            return;
        };
        let fs_for_open = fs.clone();
        let path_owned = path.to_string();
        let (tx, rx) = async_channel::bounded(1);
        runtime::runtime().spawn(async move {
            let result = fs.read_file(&path_owned).await;
            let _ = tx.send(result).await;
        });
        cx.spawn(async move |this, cx| {
            let Ok(result) = rx.recv().await else {
                return;
            };
            let _ = this.update(cx, |this, cx| {
                match result {
                    Ok(content) => {
                        let mut file = OpenFile::from_remote(content, fs_for_open);
                        if let Some(line) = line {
                            file.cursor =
                                line_column_offset(&file.text, line.saturating_sub(1), column);
                        }
                        let reveal = this.settings.explorer.auto_reveal;
                        let preview = this.settings.editor.preview_tabs;
                        let path = file.path.clone();
                        this.set_active_file(file, preview, cx);
                        if reveal {
                            this.remote_tree.explorer.reveal(&path);
                        }
                        this.reveal_editor_cursor();
                        this.focus_editor_pending = true;
                    }
                    Err(error) => this.remote_tree.error = Some(error.to_string()),
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// Build query options from the SEARCH panel. Search-specific includes and
    /// excludes are separate from the Explorer's `exclude`; the Explorer one is
    /// still applied because VS Code inherits `files.exclude` into search.
    fn search_options(&self, cx: &Context<Self>) -> SearchOptions {
        let split = |value: String| -> Vec<String> {
            value
                .split(',')
                .map(str::trim)
                .filter(|part| !part.is_empty())
                .map(str::to_string)
                .collect()
        };
        let mut exclude = self.settings.search.exclude.clone();
        exclude.extend(split(self.file_search.exclude.read(cx).value().to_string()));
        exclude.extend(self.settings.exclude.clone());
        let mut include = self.settings.search.include.clone();
        include.extend(split(self.file_search.include.read(cx).value().to_string()));
        SearchOptions {
            hidden: self.file_tree.explorer.show_hidden,
            limit: self.file_search.max_results,
            timeout_ms: 4000,
            max_files: 20_000,
            exclude,
            include,
            case_sensitive: self.file_search.case_sensitive,
            regex: self.file_search.regex,
            whole_word: self.file_search.whole_word,
            smart_case: self.file_search.smart_case,
            preserve_case: self.file_search.preserve_case,
            context_lines: self.file_search.context_lines,
            multiline: self.file_search.multiline,
            use_gitignore: self.settings.search.use_gitignore,
            ..SearchOptions::default()
        }
    }

    fn adjust_search_context(&mut self, delta: i32, cx: &mut Context<Self>) {
        self.file_search.context_lines =
            (self.file_search.context_lines as i32 + delta).clamp(0, 20) as usize;
        self.settings.search.context_lines = self.file_search.context_lines;
        self.save_settings();
        self.rerun_file_search(cx);
    }

    fn cycle_search_max(&mut self, cx: &mut Context<Self>) {
        self.file_search.max_results = match self.file_search.max_results {
            500 => 2_000,
            2_000 => 10_000,
            10_000 => 0,
            _ => 500,
        };
        self.settings.search.max_results = self.file_search.max_results;
        self.save_settings();
        self.rerun_file_search(cx);
    }

    fn file_search_context(&self) -> String {
        if let Some(remote) = self.active_remote() {
            format!("remote:{}", remote.root())
        } else if let Some(fs) = self.fs.as_ref() {
            format!("local:{}", fs.root().display())
        } else {
            "none".to_string()
        }
    }

    fn clear_file_search(&mut self, cx: &mut Context<Self>) {
        self.file_search.generation += 1;
        self.file_search.query.clear();
        self.file_search.signature.clear();
        self.file_search.results.clear();
        self.file_search.index = 0;
        self.file_search.busy = false;
        self.file_search.error = None;
        self.file_search.notice = None;
        self.file_search.truncated = false;
        self.file_search.timed_out = false;
        self.file_search
            .input
            .update(cx, |input, cx| input.clear(cx));
    }

    fn sync_file_search(&mut self, cx: &mut Context<Self>) {
        let context = self.file_search_context();
        if context != self.file_search.context {
            self.file_search.context = context;
            self.clear_file_search(cx);
            return;
        }
        let query = self.file_search.input.read(cx).value().trim().to_string();
        let include = self.file_search.include.read(cx).value().trim().to_string();
        let exclude = self.file_search.exclude.read(cx).value().trim().to_string();
        let signature = format!(
            "{query}\u{0}{}\u{0}{}\u{0}{}\u{0}{}\u{0}{}\u{0}{}\u{0}{}\u{0}{}\u{0}{include}\u{0}{exclude}",
            self.file_search.case_sensitive,
            self.file_search.whole_word,
            self.file_search.regex,
            self.file_search.preserve_case,
            self.file_search.smart_case,
            self.file_search.multiline,
            self.file_search.context_lines,
            self.file_search.max_results,
        );
        if signature == self.file_search.signature {
            return;
        }
        self.file_search.signature = signature;
        self.file_search.query = query.clone();
        self.file_search.index = 0;
        self.file_search.results.clear();
        self.file_search.error = None;
        self.file_search.notice = None;
        self.file_search.truncated = false;
        self.file_search.timed_out = false;
        self.file_search.generation += 1;
        if query.is_empty() {
            self.file_search.busy = false;
            return;
        }
        if self.active_remote().is_some() {
            self.start_remote_file_search(&query, cx);
        } else {
            self.start_local_file_search(&query, cx);
        }
    }

    fn rerun_file_search(&mut self, cx: &mut Context<Self>) {
        self.file_search.signature.clear();
        self.sync_file_search(cx);
        cx.notify();
    }

    fn start_local_file_search(&mut self, query: &str, cx: &mut Context<Self>) {
        let Some(fs) = self.fs.as_ref() else {
            self.file_search.error = Some("no workspace".to_string());
            self.file_search.busy = false;
            return;
        };
        let root = fs.root().to_path_buf();
        let query = query.to_string();
        let generation = self.file_search.generation;
        let excludes = self.settings.exclude.clone();
        self.file_search.busy = true;
        let mut options = self.search_options(cx);
        if !(self.show_dock && self.dock_tab == DockTab::Search) {
            // The FILES quick search renders a flat list; keep it bounded.
            options.limit = options.limit.min(100);
        }
        let (tx, rx) = async_channel::bounded(1);
        std::thread::spawn(move || {
            // Names are cheap compared with reading file bodies; give them a
            // shorter budget even inside a drive-sized workspace.
            let names = LocalFs::new(&root)
                .ok()
                .map(|mut fs| {
                    fs.set_excludes(excludes);
                    fs.find_with_timeout(&query, 40, Duration::from_millis(700))
                        .unwrap_or_default()
                })
                .unwrap_or_default();
            let contents = cob_search::search(&root, &query, &options);
            let _ = tx.send_blocking((names, contents));
        });
        cx.spawn(async move |this, cx| {
            let Ok((names, contents)) = rx.recv().await else {
                return;
            };
            let _ = this.update(cx, |this, cx| {
                if this.file_search.generation != generation {
                    return;
                }
                let names_truncated = names.len() >= 40;
                let mut hits: Vec<FileSearchHit> = names
                    .into_iter()
                    .map(|hit| FileSearchHit::File {
                        path: hit.path,
                        name: hit.name,
                    })
                    .collect();
                let (truncated, timed_out, error) = match contents {
                    Ok(response) => {
                        hits.extend(response.hits.into_iter().map(|hit| FileSearchHit::Content {
                            path: hit.path,
                            line: hit.line,
                            preview: hit.preview,
                            start: hit.start,
                            end: hit.end,
                            context_before: hit.context_before,
                            context_after: hit.context_after,
                        }));
                        (
                            names_truncated || response.truncated,
                            response.timed_out,
                            None,
                        )
                    }
                    Err(error) => (names_truncated, false, Some(error.to_string())),
                };
                hits.truncate(100);
                this.apply_file_search_results(generation, hits, truncated, timed_out, error, cx);
            });
        })
        .detach();
    }

    fn start_remote_file_search(&mut self, query: &str, cx: &mut Context<Self>) {
        let Some(remote) = self.active_remote_git() else {
            self.file_search.busy = false;
            self.file_search.error = Some("remote workspace is not ready".to_string());
            return;
        };
        let generation = self.file_search.generation;
        self.file_search.busy = true;
        let query = query.to_string();
        let case_flag = if self.file_search.case_sensitive {
            ""
        } else {
            " -i"
        };
        let word_flag = if self.file_search.whole_word {
            " -w"
        } else {
            ""
        };
        let mode = if self.file_search.regex { "-E" } else { "-F" };
        // Context lines are not requested from remote grep: its `-C` output
        // mixes context and match lines with the same separator, which the
        // parser would report as matches. Local search keeps them.
        let options = self.search_options(cx);
        // grep's --include/--exclude match basenames; strip the leading `**/`
        // that the local glob expansion adds.
        let glob_flags = |patterns: &[String], flag: &str| -> String {
            patterns
                .iter()
                .map(|pattern| pattern.trim_start_matches("**/"))
                .filter(|pattern| !pattern.is_empty() && !pattern.contains('/'))
                .map(|pattern| format!("{flag}={}", shq(pattern)))
                .collect::<Vec<_>>()
                .join(" ")
        };
        let include_flags = glob_flags(&options.include, "--include");
        let exclude_flags = glob_flags(&options.exclude, "--exclude");
        let command = format!(
            "cd {} || exit 1; find . -type f 2>/dev/null | grep -vE {} | head -1500; printf '\\n__COBDECK_FILE_SEARCH__\\n'; grep -RIn{}{}{} {include_flags} {exclude_flags} --exclude-dir=.git --exclude-dir=node_modules --exclude-dir=target --exclude-dir=dist --exclude-dir=build --exclude-dir=.next --exclude-dir=.venv --exclude-dir=venv --exclude-dir=__pycache__ --binary-files=without-match -e {} . 2>/dev/null | head -{}",
            shq(&remote.root),
            shq(
                "(^|/)(\\.git|node_modules|target|dist|build|\\.next|\\.venv|venv|__pycache__)(/|$)"
            ),
            case_flag,
            word_flag,
            mode,
            shq(&query),
            {
                let configured = if self.file_search.max_results == 0 {
                    20_000
                } else {
                    self.file_search.max_results.min(20_000)
                };
                if self.show_dock && self.dock_tab == DockTab::Search {
                    configured
                } else {
                    configured.min(80)
                }
            },
        );
        let (tx, rx) = async_channel::bounded(1);
        runtime::runtime().spawn(async move {
            let result = remote
                .control
                .exec(&command, Duration::from_secs(6), 1024 * 1024)
                .await;
            let _ = tx.send(result).await;
        });
        cx.spawn(async move |this, cx| {
            let Ok(output) = rx.recv().await else {
                return;
            };
            let _ = this.update(cx, |this, cx| {
                if this.file_search.generation != generation {
                    return;
                }
                let output = match output {
                    Ok(output) => output,
                    Err(error) => {
                        this.apply_file_search_results(
                            generation,
                            Vec::new(),
                            false,
                            false,
                            Some(error.to_string()),
                            cx,
                        );
                        return;
                    }
                };
                let stdout = output.stdout_text();
                match parse_remote_file_search(&query, &stdout) {
                    Some((hits, truncated)) => this.apply_file_search_results(
                        generation,
                        hits,
                        truncated,
                        output.timed_out,
                        None,
                        cx,
                    ),
                    None => {
                        let error = output.stderr_text();
                        let error = if error.trim().is_empty() {
                            "remote search failed".to_string()
                        } else {
                            error.trim().to_string()
                        };
                        this.apply_file_search_results(
                            generation,
                            Vec::new(),
                            false,
                            output.timed_out,
                            Some(error),
                            cx,
                        );
                    }
                }
            });
        })
        .detach();
    }

    fn apply_file_search_results(
        &mut self,
        generation: u64,
        results: Vec<FileSearchHit>,
        truncated: bool,
        timed_out: bool,
        error: Option<String>,
        cx: &mut Context<Self>,
    ) {
        if generation != self.file_search.generation {
            return;
        }
        self.file_search.results = results;
        self.file_search.index = 0;
        self.file_search.busy = false;
        self.file_search.truncated = truncated;
        self.file_search.timed_out = timed_out;
        self.file_search.error = error;
        self.file_search.collapsed_files.clear();
        let query = self.file_search.query.clone();
        if !query.is_empty() {
            self.file_search.history.retain(|entry| entry != &query);
            self.file_search.history.insert(0, query);
            let limit = self.settings.search.history_limit;
            self.file_search.history.truncate(limit);
        }
        cx.notify();
    }

    fn replace_selected_file_search_hit(&mut self, cx: &mut Context<Self>) {
        let Some(FileSearchHit::Content {
            path,
            line,
            start,
            end,
            ..
        }) = self
            .file_search
            .results
            .get(self.file_search.index)
            .cloned()
        else {
            self.file_search.notice = Some(self.tr(
                "Select a content result to replace.",
                "请选择一条内容搜索结果。",
            ));
            cx.notify();
            return;
        };
        let query = self.file_search.input.read(cx).value().trim().to_string();
        if query.is_empty() {
            self.file_search.error = Some(self.tr("Enter a query first.", "请先输入搜索内容。"));
            cx.notify();
            return;
        }
        let replacement = self.file_search.replace.read(cx).value().to_string();
        let options = self.search_options(cx);
        if let Some(remote) = self.active_remote() {
            let generation = self.file_search.generation;
            let path_for_task = path.clone();
            let (tx, rx) = async_channel::bounded(1);
            runtime::runtime().spawn(async move {
                let result = async {
                    let content = remote.read_file(&path_for_task).await?;
                    // grep reports a line, not a byte offset. Locate the first
                    // match on that line and replace that occurrence.
                    let line_index = line.saturating_sub(1);
                    let line_start = content
                        .text
                        .split_inclusive('\n')
                        .take(line_index)
                        .map(str::len)
                        .sum::<usize>();
                    let line_end = content.text[line_start..]
                        .find('\n')
                        .map(|offset| line_start + offset)
                        .unwrap_or(content.text.len());
                    let line_text = &content.text[line_start..line_end];
                    let (local_start, local_end) =
                        cob_search::find_first_match(line_text, &query, &options)
                            .map_err(|error| RemoteFsError::Sftp(error.to_string()))?
                            .ok_or_else(|| {
                                RemoteFsError::Sftp(
                                    "the match moved; run the search again".to_string(),
                                )
                            })?;
                    let updated = cob_search::replace_at(
                        &content.text,
                        line_start + local_start,
                        line_start + local_end,
                        &query,
                        &replacement,
                        &options,
                    )
                    .map_err(|error| RemoteFsError::Sftp(error.to_string()))?;
                    remote
                        .write_file_encoded(
                            &path_for_task,
                            &updated,
                            content.encoding,
                            content.eol,
                            Some(content.etag.as_str()),
                        )
                        .await?;
                    Ok::<(), RemoteFsError>(())
                }
                .await;
                let _ = tx.send(result.map_err(|error| error.to_string())).await;
            });
            cx.spawn(async move |this, cx| {
                let Ok(result) = rx.recv().await else {
                    return;
                };
                let _ = this.update(cx, |this, cx| {
                    if this.file_search.generation != generation {
                        return;
                    }
                    match result {
                        Ok(()) => {
                            this.file_search.error = None;
                            this.file_search.notice = Some(format!(
                                "1 {} · 1 {}",
                                this.tr("replacement", "处替换"),
                                this.tr("file", "个文件")
                            ));
                            this.rerun_file_search(cx);
                            this.refresh_remote_git(cx);
                        }
                        Err(error) => this.file_search.error = Some(error),
                    }
                    cx.notify();
                });
            })
            .detach();
            return;
        }
        let Some(fs) = self.fs.as_ref() else {
            return;
        };
        let content = match fs.read_file(&path) {
            Ok(content) => content,
            Err(error) => {
                self.file_search.error = Some(error.to_string());
                return;
            }
        };
        let updated =
            match cob_search::replace_at(&content.text, start, end, &query, &replacement, &options)
            {
                Ok(updated) => updated,
                Err(error) => {
                    self.file_search.error = Some(error.to_string());
                    cx.notify();
                    return;
                }
            };
        if let Err(error) = fs.write_file_encoded(
            &path,
            &updated,
            content.encoding,
            content.eol,
            Some(content.etag.as_str()),
            false,
        ) {
            self.file_search.error = Some(error.to_string());
            cx.notify();
            return;
        }
        self.file_search.error = None;
        self.reload_open_files(&[path.clone()]);
        self.refresh_local_inline_parent(&parent_path(&path));
        self.schedule_git_refresh(cx);
        self.rerun_file_search(cx);
        self.file_search.notice = Some(format!(
            "1 {} · 1 {}",
            self.tr("replacement", "处替换"),
            self.tr("file", "个文件")
        ));
        cx.notify();
    }

    fn replace_all_file_search(&mut self, cx: &mut Context<Self>) {
        let query = self.file_search.input.read(cx).value().trim().to_string();
        if query.is_empty() {
            self.file_search.error = Some(self.tr("Enter a query first.", "请先输入搜索内容。"));
            cx.notify();
            return;
        }
        let replacement = self.file_search.replace.read(cx).value().to_string();
        if let Some(remote) = self.active_remote() {
            // Remote replace is SFTP read-modify-write per file. The result
            // set limits the scope, and each write keeps the etag check.
            let mut paths = Vec::new();
            for hit in &self.file_search.results {
                if matches!(hit, FileSearchHit::Content { .. })
                    && !paths.contains(&hit.path().to_string())
                {
                    paths.push(hit.path().to_string());
                }
            }
            if paths.is_empty() {
                self.file_search.notice = Some(self.tr("no content results", "没有内容结果"));
                cx.notify();
                return;
            }
            let options = self.search_options(cx);
            let generation = self.file_search.generation;
            self.file_search.notice = Some(self.tr("replacing…", "替换中…"));
            let (tx, rx) = async_channel::bounded(1);
            runtime::runtime().spawn(async move {
                let mut previous = Vec::new();
                let mut replacements = 0usize;
                let mut errors = Vec::new();
                for path in &paths {
                    let content = match remote.read_file(path).await {
                        Ok(content) => content,
                        Err(error) => {
                            errors.push(format!("{path}: {error}"));
                            continue;
                        }
                    };
                    let (updated, count) = match cob_search::replace_all_in_text(
                        &content.text,
                        &query,
                        &replacement,
                        &options,
                    ) {
                        Ok(result) => result,
                        Err(error) => {
                            errors.push(format!("{path}: {error}"));
                            continue;
                        }
                    };
                    if count == 0 {
                        continue;
                    }
                    match remote
                        .write_file_encoded(
                            path,
                            &updated,
                            content.encoding,
                            content.eol,
                            Some(content.etag.as_str()),
                        )
                        .await
                    {
                        Ok(_) => {
                            replacements += count;
                            previous.push(ReplaceUndoEntry {
                                path: path.clone(),
                                text: content.text,
                                encoding: content.encoding,
                                eol: content.eol,
                            });
                        }
                        Err(error) => errors.push(format!("{path}: {error}")),
                    }
                }
                let _ = tx.send((previous, replacements, errors)).await;
            });
            cx.spawn(async move |this, cx| {
                let Ok((previous, replacements, errors)) = rx.recv().await else {
                    return;
                };
                let _ = this.update(cx, |this, cx| {
                    if this.file_search.generation != generation {
                        return;
                    }
                    let files = previous.len();
                    this.file_search.replace_undo =
                        (!previous.is_empty()).then_some(ReplaceUndoBatch {
                            remote: true,
                            entries: previous,
                        });
                    this.file_search.notice = Some(format!(
                        "{} {} · {} {}",
                        replacements,
                        this.tr("replacements", "处替换"),
                        files,
                        this.tr("files", "个文件")
                    ));
                    if !errors.is_empty() {
                        this.file_search.error = Some(errors.join("\n"));
                    }
                    this.rerun_file_search(cx);
                    this.refresh_remote_git(cx);
                    cx.notify();
                });
            })
            .detach();
            return;
        }
        let Some(fs) = self.fs.as_ref() else {
            return;
        };
        let root = fs.root().to_path_buf();
        let mut options = self.search_options(cx);
        options.timeout_ms = 30_000;
        options.max_files = 20_000;
        let generation = self.file_search.generation;
        self.file_search.notice = Some(self.tr("replacing…", "替换中…"));
        let (tx, rx) = async_channel::bounded(1);
        std::thread::spawn(move || {
            let result = cob_search::replace_all(&root, &query, &replacement, &options);
            let _ = tx.send_blocking(result);
        });
        cx.spawn(async move |this, cx| {
            let Ok(result) = rx.recv().await else {
                return;
            };
            let _ = this.update(cx, |this, cx| {
                if generation != this.file_search.generation {
                    return;
                }
                match result {
                    Ok(outcome) => {
                        let mut parents = HashSet::new();
                        for path in &outcome.changed_paths {
                            parents.insert(parent_path(path));
                        }
                        this.reload_open_files(&outcome.changed_paths);
                        for parent in parents {
                            this.refresh_local_inline_parent(&parent);
                        }
                        this.file_search.replace_undo =
                            (!outcome.previous.is_empty()).then_some(ReplaceUndoBatch {
                                remote: false,
                                entries: outcome
                                    .previous
                                    .iter()
                                    .map(|entry| ReplaceUndoEntry {
                                        path: entry.path.clone(),
                                        text: entry.text.clone(),
                                        encoding: entry.encoding,
                                        eol: entry.eol,
                                    })
                                    .collect(),
                            });
                        this.schedule_git_refresh(cx);
                        this.rerun_file_search(cx);
                        let mut notice = format!(
                            "{} {} · {} {}",
                            outcome.replacements,
                            this.tr("replacements", "处替换"),
                            outcome.changed_paths.len(),
                            this.tr("files", "个文件")
                        );
                        if !outcome.errors.is_empty() {
                            notice.push_str(&format!(
                                " · {} {}",
                                outcome.errors.len(),
                                this.tr("errors", "个错误")
                            ));
                        }
                        this.file_search.notice = Some(notice);
                        cx.notify();
                    }
                    Err(error) => {
                        this.file_search.error = Some(error.to_string());
                        this.file_search.notice = None;
                        cx.notify();
                    }
                }
            });
        })
        .detach();
    }

    /// Restore the files touched by the last Replace All. This is a plain
    /// file-operation undo, separate from the editor's text undo stack.
    fn undo_search_replace(&mut self, cx: &mut Context<Self>) {
        let Some(batch) = self.file_search.replace_undo.take() else {
            return;
        };
        if batch.remote {
            let Some(remote) = self.active_remote() else {
                return;
            };
            let generation = self.file_search.generation;
            let (tx, rx) = async_channel::bounded(1);
            runtime::runtime().spawn(async move {
                let mut errors = Vec::new();
                for entry in &batch.entries {
                    if let Err(error) = remote
                        .write_file_encoded(
                            &entry.path,
                            &entry.text,
                            entry.encoding,
                            entry.eol,
                            None,
                        )
                        .await
                    {
                        errors.push(format!("{}: {error}", entry.path));
                    }
                }
                let _ = tx.send(errors).await;
            });
            cx.spawn(async move |this, cx| {
                let Ok(errors) = rx.recv().await else {
                    return;
                };
                let _ = this.update(cx, |this, cx| {
                    if this.file_search.generation != generation {
                        return;
                    }
                    this.file_search.error = (!errors.is_empty()).then(|| errors.join("\n"));
                    this.file_search.notice = Some(this.tr("replacements undone", "已撤销替换"));
                    this.rerun_file_search(cx);
                    this.refresh_remote_git(cx);
                    cx.notify();
                });
            })
            .detach();
            return;
        }
        let Some(fs) = self.fs.as_ref() else {
            return;
        };
        let mut errors = Vec::new();
        for entry in &batch.entries {
            if let Err(error) = fs.write_file_encoded(
                &entry.path,
                &entry.text,
                entry.encoding,
                entry.eol,
                None,
                true,
            ) {
                errors.push(format!("{}: {error}", entry.path));
            }
        }
        self.file_search.error = (!errors.is_empty()).then(|| errors.join("\n"));
        self.file_search.notice = Some(self.tr("replacements undone", "已撤销替换"));
        self.reload_open_files(
            &batch
                .entries
                .iter()
                .map(|entry| entry.path.clone())
                .collect::<Vec<_>>(),
        );
        self.schedule_git_refresh(cx);
        self.rerun_file_search(cx);
        cx.notify();
    }

    fn reload_open_files(&mut self, paths: &[String]) {
        let Some(fs) = self.fs.as_ref() else {
            return;
        };
        for editor in &mut self.editors {
            if editor.dirty() || !paths.iter().any(|path| path == &editor.path) {
                continue;
            }
            if let Ok(content) = fs.read_file(&editor.path) {
                *editor = OpenFile::from_content(content);
            }
        }
    }

    /// F4 / Shift+F4: jump to the next or previous content hit and open it.
    fn search_next_hit(&mut self, forward: bool, window: &mut Window, cx: &mut Context<Self>) {
        let content_indices: Vec<usize> = self
            .file_search
            .results
            .iter()
            .enumerate()
            .filter(|(_, hit)| matches!(hit, FileSearchHit::Content { .. }))
            .map(|(index, _)| index)
            .collect();
        if content_indices.is_empty() {
            return;
        }
        let current_position = content_indices
            .iter()
            .position(|index| *index == self.file_search.index);
        let next_position = match (current_position, forward) {
            (Some(position), true) => (position + 1) % content_indices.len(),
            (Some(position), false) => {
                (position + content_indices.len() - 1) % content_indices.len()
            }
            (None, true) => 0,
            (None, false) => content_indices.len() - 1,
        };
        let index = content_indices[next_position];
        self.file_search.index = index;
        self.open_file_search_hit(index, window, cx);
    }

    fn open_file_search_hit(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(hit) = self.file_search.results.get(index).cloned() else {
            return;
        };
        let path = hit.path().to_string();
        let line = hit.line();
        if let Some(line) = line {
            self.open_at(&path, Some(line), window, cx);
        } else {
            self.open_path(&path, window, cx);
        }
        cx.notify();
    }

    fn reload_tree(&mut self) {
        let Some(fs) = self.fs.as_ref() else {
            self.file_tree.explorer.set_nodes(Vec::new());
            self.file_tree.error = Some("No workspace root available.".to_string());
            return;
        };
        let show_hidden = self.file_tree.explorer.show_hidden;
        match fs.list("", show_hidden) {
            Ok(listing) => {
                let nodes = listing.entries.into_iter().map(explorer_node).collect();
                self.file_tree.explorer.merge_roots(nodes);
                self.file_tree.error = None;
            }
            Err(error) => {
                self.file_tree.explorer.set_nodes(Vec::new());
                self.file_tree.error = Some(error.to_string());
            }
        }
    }

    /// Load and expand every ancestor of `path`, then select it. Missing
    /// directories are loaded on demand so "Reveal in Explorer" works for a
    /// file opened from search or the editor.
    fn reveal_local_path(&mut self, path: &str) {
        let Some(fs) = self.fs.as_ref() else {
            return;
        };
        let show_hidden = self.file_tree.explorer.show_hidden;
        let parts: Vec<&str> = path.split('/').collect();
        let mut parent = String::new();
        for part in parts.iter().take(parts.len().saturating_sub(1)) {
            if !parent.is_empty() {
                parent.push('/');
            }
            parent.push_str(part);
            let loaded = self
                .file_tree
                .explorer
                .find(&parent)
                .is_some_and(|node| node.loaded);
            if !loaded && let Ok(listing) = fs.list(&parent, show_hidden) {
                let children = listing.entries.into_iter().map(explorer_node).collect();
                self.file_tree.explorer.set_children(&parent, children);
            }
            self.file_tree.explorer.set_expanded(&parent, true);
        }
        if self.file_tree.explorer.reveal(path) {
            self.file_tree.error = None;
        }
    }

    fn toggle_dir(&mut self, path: &str) {
        let Some(fs) = self.fs.as_ref() else {
            return;
        };
        let show_hidden = self.file_tree.explorer.show_hidden;
        let Some(node) = self.file_tree.explorer.find(path) else {
            return;
        };
        let expanded = node.expanded;
        let loaded = node.loaded;
        if expanded {
            self.file_tree.explorer.set_expanded(path, false);
            return;
        }

        if !loaded {
            match fs.list(path, show_hidden) {
                Ok(listing) => {
                    let children = listing.entries.into_iter().map(explorer_node).collect();
                    self.file_tree.explorer.set_children(path, children);
                    self.file_tree.error = None;
                }
                Err(error) => {
                    let message = error.to_string();
                    self.file_tree.explorer.set_error(path, message.clone());
                    self.file_tree.error = Some(message);
                }
            }
        } else {
            self.file_tree.explorer.set_expanded(path, true);
        }
    }

    /// Expand or collapse the nested group of a file row. Nesting-disabled
    /// trees have no groups, so the model silently ignores the request.
    fn toggle_nested_row(&mut self, path: &str, remote: bool) {
        if remote {
            self.remote_tree.explorer.toggle_nested(path);
        } else {
            self.file_tree.explorer.toggle_nested(path);
        }
    }

    fn start_files_watcher(&mut self, cx: &mut Context<Self>) {
        self.files_watcher = None;
        let Some(root) = self.workspaces.active_root() else {
            return;
        };

        let (tx, rx) = async_channel::bounded(1);
        let (event_tx, event_rx) = std::sync::mpsc::channel();
        let watcher = notify::recommended_watcher(move |result| {
            let _ = event_tx.send(result);
        });
        let mut watcher = match watcher {
            Ok(watcher) => watcher,
            Err(error) => {
                log::warn!("file watcher: {error}");
                return;
            }
        };
        if let Err(error) = watcher.watch(&root, RecursiveMode::Recursive) {
            log::warn!("file watcher: {error}");
            return;
        }
        self.files_watcher = Some(watcher);

        std::thread::spawn(move || {
            while let Ok(first) = event_rx.recv() {
                let mut paths = Vec::new();
                collect_watch_event(first, &mut paths);

                // Coalesce a burst (save-all, branch checkout, npm install).
                let deadline = Instant::now() + Duration::from_millis(200);
                loop {
                    let remaining = deadline.saturating_duration_since(Instant::now());
                    if remaining.is_zero() {
                        break;
                    }
                    match event_rx.recv_timeout(remaining) {
                        Ok(event) => collect_watch_event(event, &mut paths),
                        Err(std::sync::mpsc::RecvTimeoutError::Timeout) => break,
                        Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => return,
                    }
                }
                if paths.is_empty() {
                    continue;
                }
                if tx.send_blocking(paths).is_err() {
                    return;
                }
            }
        });

        cx.spawn(async move |this, cx| {
            while let Ok(paths) = rx.recv().await {
                let _ = this.update(cx, |this, cx| this.handle_files_changed(paths, cx));
            }
        })
        .detach();
    }

    fn handle_files_changed(&mut self, paths: Vec<PathBuf>, cx: &mut Context<Self>) {
        let Some(root) = self.workspaces.active_root() else {
            return;
        };
        let mut refresh_root = false;
        let mut dirs = HashSet::new();
        let mut git_relevant = false;
        let mut relatives = Vec::new();

        for path in paths {
            let Ok(relative) = path.strip_prefix(&root) else {
                continue;
            };
            let relative = relative.to_string_lossy().replace('\\', "/");
            if relative.is_empty() {
                refresh_root = true;
                git_relevant = true;
                continue;
            }
            relatives.push(relative.clone());
            if watch_path_ignored(&relative) {
                if relative == ".git" || relative.starts_with(".git/") {
                    git_relevant = true;
                }
                continue;
            }
            git_relevant = true;
            match relative.rsplit_once('/') {
                Some((parent, _)) if !parent.is_empty() => {
                    dirs.insert(parent.to_string());
                }
                _ => refresh_root = true,
            }
        }

        if refresh_root {
            self.reload_tree();
        }
        for dir in dirs {
            self.refresh_tree_dir(&dir);
        }
        self.handle_external_file_changes(&relatives, cx);
        if git_relevant {
            self.schedule_git_refresh(cx);
        }
        cx.notify();
    }

    /// Keep open editors in sync with the watcher. Clean buffers reload; dirty
    /// buffers only get a conflict marker; deleted files become orphans.
    fn handle_external_file_changes(&mut self, paths: &[String], cx: &mut Context<Self>) {
        if paths.is_empty() || self.editors.is_empty() {
            return;
        }
        let close_on_delete = self.settings.editor.close_on_file_delete;
        let mut remove = Vec::new();
        {
            let Some(fs) = self.fs.as_ref() else {
                return;
            };
            for (index, editor) in self.editors.iter_mut().enumerate() {
                if editor.remote.is_some()
                    || editor.diff.is_some()
                    || !paths.iter().any(|path| path == &editor.path)
                {
                    continue;
                }
                match fs.stat(&editor.path) {
                    Err(_) => {
                        editor.orphan = true;
                        editor.external_change = Some(ExternalChange {
                            mtime: 0,
                            size: 0,
                            deleted: true,
                        });
                        if close_on_delete && !editor.dirty() {
                            remove.push(index);
                        }
                    }
                    Ok(_) => {
                        editor.orphan = false;
                        let Ok(content) = fs.read_file(&editor.path) else {
                            continue;
                        };
                        if !editor.dirty() {
                            if content.etag != editor.etag {
                                let cursor = editor.cursor;
                                let preview = editor.tab_preview;
                                *editor = OpenFile::from_content(content);
                                editor.cursor = cursor.min(editor.text.len());
                                editor.tab_preview = preview;
                            }
                            editor.external_change = None;
                        } else if content.etag != editor.etag {
                            editor.external_change = Some(ExternalChange {
                                mtime: content.mtime,
                                size: content.size,
                                deleted: false,
                            });
                        }
                    }
                }
            }
        }
        if remove.is_empty() {
            return;
        }
        for index in remove.into_iter().rev() {
            self.editors.remove(index);
            if self.active_editor >= self.editors.len() {
                self.active_editor = self.editors.len().saturating_sub(1);
            }
        }
        cx.notify();
    }

    fn refresh_tree_dir(&mut self, dir: &str) {
        let Some(fs) = self.fs.as_ref() else {
            return;
        };
        let show_hidden = self.file_tree.explorer.show_hidden;
        let loaded = self
            .file_tree
            .explorer
            .find(dir)
            .is_some_and(|node| node.loaded);
        if !loaded {
            return;
        }

        match fs.list(dir, show_hidden) {
            Ok(listing) => {
                let children = listing.entries.into_iter().map(explorer_node).collect();
                self.file_tree.explorer.merge_children(dir, children);
                self.file_tree.error = None;
            }
            Err(error) => {
                self.file_tree.explorer.set_error(dir, error.to_string());
            }
        }
    }

    /// Mirror a local FILES copy into the OS clipboard as `CF_HDROP` so the
    /// files can be pasted into Explorer or another application. Remote paths
    /// only exist on the server, so they stay in the in-app clipboard.
    fn copy_local_files_to_system_clipboard(&self, paths: &[String], remote: bool) {
        if remote || paths.is_empty() {
            return;
        }
        let Some(fs) = self.fs.as_ref() else {
            return;
        };
        let absolute: Vec<PathBuf> = paths.iter().map(|path| fs.root().join(path)).collect();
        if !crate::clipboard::copy_files(&absolute) {
            log::debug!(
                "system clipboard did not accept {} file path(s)",
                absolute.len()
            );
        }
    }

    fn paste_files(&mut self, target: Option<String>, cx: &mut Context<Self>) {
        let Some(clipboard) = self.file_clipboard.clone() else {
            return;
        };
        if clipboard.paths.is_empty() {
            return;
        }
        self.paste_clipboard(clipboard, target, true, cx);
    }

    /// Paste an explicit set of paths. `clear_cut` is false for a drag, which
    /// must not consume the user's file clipboard.
    fn paste_clipboard(
        &mut self,
        clipboard: FileClipboard,
        target: Option<String>,
        clear_cut: bool,
        cx: &mut Context<Self>,
    ) {
        if clipboard.paths.is_empty() {
            return;
        }
        let target_dir = self.paste_target_dir(clipboard.remote, target.as_deref());
        if clipboard.remote {
            self.paste_remote_files(clipboard, target_dir, clear_cut, cx);
        } else {
            self.paste_local_files(clipboard, target_dir, clear_cut, cx);
        }
    }

    /// Paste destination for Ctrl+V: a single selected folder is the target,
    /// a single selected file pastes beside it, and no/multiple selection
    /// pastes at the workspace root.
    fn paste_target_from_selection(&self, remote: bool) -> Option<String> {
        let explorer = self.explorer_for(remote);
        if explorer.selection.len() != 1 {
            return None;
        }
        let path = explorer.selection.iter().next()?;
        if explorer.find(path).is_some_and(ExplorerNode::is_dir) {
            Some(path.clone())
        } else {
            Some(parent_path(path))
        }
    }

    fn paste_target_dir(&self, remote: bool, target: Option<&str>) -> String {
        let Some(path) = target else {
            return String::new();
        };
        let is_dir = if remote {
            self.remote_is_dir(path)
        } else {
            self.file_tree
                .explorer
                .find(path)
                .is_some_and(ExplorerNode::is_dir)
        };
        if is_dir {
            path.to_string()
        } else {
            parent_path(path)
        }
    }

    fn handle_file_drop(
        &mut self,
        drag: FileDrag,
        target: Option<String>,
        remote: bool,
        copy: bool,
        cx: &mut Context<Self>,
    ) {
        if drag.remote != remote || drag.paths.is_empty() {
            return;
        }
        let target_dir = self.paste_target_dir(remote, target.as_deref());
        let explorer = self.explorer_for(remote);
        let paths: Vec<String> = drag
            .paths
            .into_iter()
            .filter(|path| {
                if !copy && parent_path(path) == target_dir {
                    return false;
                }
                let is_dir = explorer.find(path).is_some_and(ExplorerNode::is_dir);
                let prefix = format!("{path}/");
                !is_dir || (target_dir != *path && !target_dir.starts_with(&prefix))
            })
            .collect();
        if paths.is_empty() {
            return;
        }

        if !target_dir.is_empty()
            && !self
                .explorer_for(remote)
                .find(&target_dir)
                .is_some_and(|node| node.expanded)
        {
            if remote {
                self.toggle_remote_dir(&target_dir, cx);
            } else {
                self.toggle_dir(&target_dir);
            }
        }

        let target = (!target_dir.is_empty()).then_some(target_dir);
        self.paste_clipboard(
            FileClipboard {
                paths,
                cut: !copy,
                remote,
            },
            target,
            false,
            cx,
        );
    }

    /// Resolve a move that collided with an existing name. `overwrite` replaces
    /// the target (via the trash); otherwise the moved entry keeps a `copy`
    /// suffix.
    fn resolve_move_conflict(&mut self, overwrite: bool, cx: &mut Context<Self>) {
        let Some(pending) = self.pending_move_conflict.take() else {
            return;
        };
        let (destinations, error, source_dirs, mut undo_operations) = {
            let Some(fs) = self.fs.as_ref() else {
                return;
            };
            let root = fs.root().to_path_buf();
            let mut destinations = Vec::new();
            let mut source_dirs = HashSet::new();
            let mut undo_operations = Vec::new();
            let mut error = None;
            for source in &pending.clipboard.paths {
                if source.is_empty() {
                    continue;
                }
                let source_dir = parent_path(source);
                source_dirs.insert(source_dir.clone());
                if source_dir == pending.target_dir {
                    destinations.push(source.clone());
                    continue;
                }
                let name = source.rsplit('/').next().unwrap_or(source);
                let destination = if overwrite {
                    cob_fs::join_rel(&pending.target_dir, name)
                } else {
                    unique_local_destination(&root, &pending.target_dir, name)
                };
                if overwrite && fs.stat(&destination).is_ok() {
                    if let Err(error_value) = fs.delete_to_trash(&destination) {
                        error = Some(error_value.to_string());
                        break;
                    }
                }
                match fs.rename(source, &destination) {
                    Ok(()) => {
                        undo_operations.push(FileUndo::Moved {
                            from: source.clone(),
                            to: destination.clone(),
                        });
                        destinations.push(destination);
                    }
                    Err(error_value) => {
                        error = Some(error_value.to_string());
                        break;
                    }
                }
            }
            (destinations, error, source_dirs, undo_operations)
        };
        if undo_operations.len() == 1 {
            self.file_undo.push(undo_operations.remove(0));
        } else if !undo_operations.is_empty() {
            self.file_undo.push(FileUndo::Batch {
                operations: undo_operations,
            });
        }
        self.reload_tree();
        if !pending.target_dir.is_empty() {
            self.refresh_tree_dir(&pending.target_dir);
        }
        for dir in source_dirs {
            if !dir.is_empty() {
                self.refresh_tree_dir(&dir);
            }
        }
        if let Some(first) = destinations.first() {
            self.file_tree.explorer.select_only(first);
        }
        if pending.clear_cut && pending.clipboard.cut && error.is_none() {
            self.file_clipboard = None;
        }
        self.file_tree.error = error;
        self.schedule_git_refresh(cx);
        cx.notify();
    }

    fn paste_local_files(
        &mut self,
        clipboard: FileClipboard,
        target_dir: String,
        clear_cut: bool,
        cx: &mut Context<Self>,
    ) {
        // A move that would overwrite an existing name asks first; copies keep
        // the incremental `copy` naming instead.
        if clipboard.cut {
            let mut conflict = false;
            if let Some(fs) = self.fs.as_ref() {
                for source in &clipboard.paths {
                    if source.is_empty() || parent_path(source) == target_dir {
                        continue;
                    }
                    let name = source.rsplit('/').next().unwrap_or(source);
                    let destination = cob_fs::join_rel(&target_dir, name);
                    if fs.stat(&destination).is_ok() {
                        conflict = true;
                        break;
                    }
                }
            }
            if conflict {
                self.pending_move_conflict = Some(PendingMoveConflict {
                    clipboard,
                    target_dir,
                    clear_cut,
                });
                cx.notify();
                return;
            }
        }
        let (destinations, error, source_dirs, mut undo_operations) = {
            let Some(fs) = self.fs.as_ref() else {
                return;
            };
            let root = fs.root().to_path_buf();
            let mut destinations = Vec::new();
            let mut source_dirs = HashSet::new();
            let mut undo_operations = Vec::new();
            let mut error = None;

            for source in &clipboard.paths {
                if source.is_empty() {
                    continue;
                }
                let source_dir = parent_path(source);
                source_dirs.insert(source_dir.clone());
                if clipboard.cut && source_dir == target_dir {
                    destinations.push(source.clone());
                    continue;
                }

                let name = source.rsplit('/').next().unwrap_or(source);
                let destination = unique_local_destination(&root, &target_dir, name);
                let result = if clipboard.cut {
                    fs.rename(source, &destination)
                } else {
                    fs.copy(source, &destination)
                };
                match result {
                    Ok(()) => {
                        if clipboard.cut {
                            undo_operations.push(FileUndo::Moved {
                                from: source.clone(),
                                to: destination.clone(),
                            });
                        } else {
                            undo_operations.push(FileUndo::Copied {
                                path: destination.clone(),
                            });
                        }
                        destinations.push(destination);
                    }
                    Err(error_value) => {
                        error = Some(error_value.to_string());
                        break;
                    }
                }
            }
            (destinations, error, source_dirs, undo_operations)
        };

        if undo_operations.len() == 1 {
            self.file_undo.push(undo_operations.remove(0));
        } else if !undo_operations.is_empty() {
            self.file_undo.push(FileUndo::Batch {
                operations: undo_operations,
            });
        }
        self.reload_tree();
        if !target_dir.is_empty() {
            self.refresh_tree_dir(&target_dir);
        }
        for dir in source_dirs {
            if !dir.is_empty() {
                self.refresh_tree_dir(&dir);
            }
        }
        if let Some(first) = destinations.first() {
            self.file_tree.explorer.select_only(first);
        }
        if clear_cut && clipboard.cut && error.is_none() {
            self.file_clipboard = None;
        }
        self.file_tree.error = error;
        cx.notify();
    }

    fn paste_remote_files(
        &mut self,
        clipboard: FileClipboard,
        target_dir: String,
        clear_cut: bool,
        cx: &mut Context<Self>,
    ) {
        let Some(fs) = self.active_remote() else {
            return;
        };
        let clipboard_for_ui = clipboard.clone();
        let target_for_ui = target_dir.clone();
        let (tx, rx) = async_channel::bounded(1);
        runtime::runtime().spawn(async move {
            let mut destinations = Vec::new();
            let mut source_dirs = HashSet::new();
            let mut error = None;
            let mut existing: HashSet<String> = match fs.list(&target_dir, true).await {
                Ok(listing) => listing
                    .entries
                    .into_iter()
                    .map(|entry| entry.name)
                    .collect(),
                Err(error_value) => {
                    let _ = tx
                        .send((Vec::new(), Some(error_value.to_string()), HashSet::new()))
                        .await;
                    return;
                }
            };

            for source in &clipboard.paths {
                if source.is_empty() {
                    continue;
                }
                let source_dir = parent_path(source);
                source_dirs.insert(source_dir.clone());
                if clipboard.cut && source_dir == target_dir {
                    destinations.push(source.clone());
                    continue;
                }

                let name = source.rsplit('/').next().unwrap_or(source);
                let destination_name = unique_remote_destination(name, &existing);
                existing.insert(destination_name.clone());
                let destination = if target_dir.is_empty() {
                    destination_name
                } else {
                    format!("{target_dir}/{destination_name}")
                };

                let result = if clipboard.cut {
                    fs.rename(source, &destination).await
                } else {
                    // Copies of directories recurse on the remote side.
                    fs.copy(source, &destination).await
                };
                match result {
                    Ok(()) => destinations.push(destination),
                    Err(error_value) => {
                        error = Some(error_value.to_string());
                        break;
                    }
                }
            }
            let _ = tx.send((destinations, error, source_dirs)).await;
        });

        cx.spawn(async move |this, cx| {
            let Ok((destinations, error, source_dirs)) = rx.recv().await else {
                return;
            };
            let _ = this.update(cx, |this, cx| {
                this.refresh_remote_dir(&target_for_ui, cx);
                for dir in source_dirs {
                    if !dir.is_empty() && dir != target_for_ui {
                        this.refresh_remote_dir(&dir, cx);
                    }
                }
                this.remote_tree.error = error.clone();
                if clear_cut && clipboard_for_ui.cut && error.is_none() {
                    this.file_clipboard = None;
                }
                if let Some(first) = destinations.first() {
                    this.remote_tree.explorer.select_only(first);
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn open_path(&mut self, path: &str, window: &mut Window, cx: &mut Context<Self>) {
        let target = NavPosition {
            path: path.to_string(),
            line: 0,
            column: 0,
        };
        // Clicking a file that is already open should focus its tab, not
        // reload it from disk and throw away edits that have not been saved.
        if let Some(index) = self.editors.iter().position(|file| file.path == path) {
            // Re-clicking the file that is already active is not a jump.
            if index != self.active_editor {
                self.remember_position(&target);
            }
            self.active_editor = index;
            self.focus_editor_pending = true;
            if self.settings.explorer.auto_reveal {
                self.reveal_local_path(path);
            }
            window.activate_window();
            cx.notify();
            return;
        }
        let Some(fs) = self.fs.as_ref() else {
            return;
        };
        let content = match fs.read_file(path) {
            Ok(content) => content,
            Err(error) => {
                self.file_tree.error = Some(error.to_string());
                cx.notify();
                return;
            }
        };
        self.remember_position(&target);
        let preview = self.settings.editor.preview_tabs;
        self.set_active_file(OpenFile::from_content(content), preview, cx);
        if self.settings.explorer.auto_reveal {
            self.reveal_local_path(path);
        }
        window.activate_window();
        self.focus_editor_pending = true;
        cx.notify();
    }

    fn open_file_delete_dialog(&mut self, path: String, cx: &mut Context<Self>) {
        let remote = self.active_remote().is_some();
        self.file_dialog = Some(FileDialog {
            path,
            remote,
            busy: false,
        });
        self.file_error = None;
        if !self.settings.explorer.confirm_delete {
            // `explorer.confirmDelete = false`: delete without a modal.
            self.commit_file_dialog(cx);
            return;
        }
        cx.notify();
    }

    fn remote_is_dir(&self, path: &str) -> bool {
        self.remote_tree
            .explorer
            .find(path)
            .is_some_and(ExplorerNode::is_dir)
    }

    fn start_inline_file_new(
        &mut self,
        remote: bool,
        directory: bool,
        target: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // The context menu passes the row it was opened on. A menu opened on
        // empty space passes None and creates at the workspace root, even when
        // some unrelated row is still selected.
        let selected = target.unwrap_or_default();
        let selected_is_dir = if selected.is_empty() {
            false
        } else if remote {
            self.remote_is_dir(&selected)
        } else {
            self.file_tree
                .explorer
                .find(&selected)
                .is_some_and(ExplorerNode::is_dir)
        };
        let parent = inline_new_parent(&selected, selected_is_dir);
        let anchor = (!selected.is_empty()).then_some(selected.clone());

        // VS Code expands the selected folder and creates inside it. Only open
        // a collapsed folder: toggling an already expanded one would close it.
        if selected_is_dir
            && !self
                .explorer_for(remote)
                .find(&selected)
                .is_some_and(|node| node.expanded)
        {
            if remote {
                self.toggle_remote_dir(&selected, cx);
            } else {
                self.toggle_dir(&selected);
            }
        }

        let placeholder = if directory {
            self.tr("folder name", "目录名")
        } else {
            self.tr("file name", "文件名")
        };
        let input = cx.new(|cx| TextField::new("", placeholder, false, cx).compact());
        input.read(cx).focus(window);
        self.inline_file_generation = self.inline_file_generation.wrapping_add(1);
        self.inline_file_edit = Some(InlineFileEdit {
            generation: self.inline_file_generation,
            action: if directory {
                InlineFileAction::NewDir
            } else {
                InlineFileAction::NewFile
            },
            input,
            remote,
            parent,
            anchor,
            error: None,
            busy: false,
        });
        self.file_error = None;
        if remote {
            self.remote_tree.error = None;
        } else {
            self.file_tree.error = None;
        }
        cx.notify();
    }

    fn start_inline_file_rename(
        &mut self,
        remote: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let selected = if remote {
            self.remote_tree.selected_path()
        } else {
            self.file_tree.selected_path()
        };
        let Some(path) = selected.map(str::to_string) else {
            return;
        };
        let Some(name) = path.rsplit('/').next().filter(|name| !name.is_empty()) else {
            return;
        };
        let input = cx.new(|cx| {
            TextField::new(name, "", false, cx)
                .compact()
                .select_all_on_type()
        });
        input.read(cx).focus(window);
        self.inline_file_generation = self.inline_file_generation.wrapping_add(1);
        self.inline_file_edit = Some(InlineFileEdit {
            generation: self.inline_file_generation,
            action: InlineFileAction::Rename { path: path.clone() },
            input,
            remote,
            parent: parent_path(&path),
            anchor: Some(path),
            error: None,
            busy: false,
        });
        self.file_error = None;
        if remote {
            self.remote_tree.error = None;
        } else {
            self.file_tree.error = None;
        }
        cx.notify();
    }

    fn explorer_for(&self, remote: bool) -> &ExplorerState {
        if remote {
            &self.remote_tree.explorer
        } else {
            &self.file_tree.explorer
        }
    }

    fn explorer_mut(&mut self, remote: bool) -> &mut ExplorerState {
        if remote {
            &mut self.remote_tree.explorer
        } else {
            &mut self.file_tree.explorer
        }
    }

    fn set_inline_file_error(&mut self, message: String, cx: &mut Context<Self>) {
        let remote = self
            .inline_file_edit
            .as_ref()
            .is_some_and(|edit| edit.remote);
        if let Some(edit) = self.inline_file_edit.as_mut() {
            edit.error = Some(message.clone());
            edit.busy = false;
        }
        if remote {
            self.remote_tree.error = Some(message);
        } else {
            self.file_tree.error = Some(message);
        }
        cx.notify();
    }

    fn clear_inline_file_error(&mut self) {
        if self
            .inline_file_edit
            .as_ref()
            .is_some_and(|edit| edit.remote)
        {
            self.remote_tree.error = None;
        } else {
            self.file_tree.error = None;
        }
    }

    fn commit_inline_file_edit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(edit) = self.inline_file_edit.as_ref() else {
            return;
        };
        if edit.busy {
            return;
        }
        let remote = edit.remote;
        let generation = edit.generation;
        let action = edit.action.clone();
        let parent = edit.parent.clone();
        let value = edit.input.read(cx).value().trim().to_string();
        if value.is_empty() {
            self.set_inline_file_error(self.tr("Enter a name.", "请输入名称。"), cx);
            return;
        }
        if cob_fs::validate_name(&value).is_err() {
            self.set_inline_file_error(
                self.tr(
                    "The name contains an invalid character.",
                    "名称包含无效字符。",
                ),
                cx,
            );
            return;
        }
        let path = cob_fs::join_rel(&parent, &value);
        if matches!(&action, InlineFileAction::Rename { path: from } if *from == path) {
            self.clear_inline_file_error();
            self.inline_file_edit = None;
            cx.notify();
            return;
        }

        if let Some(edit) = self.inline_file_edit.as_mut() {
            edit.error = None;
            edit.busy = true;
        }

        if remote {
            let Some(fs) = self.active_remote() else {
                self.set_inline_file_error(
                    self.tr("Remote workspace is not connected.", "远程工作区未连接。"),
                    cx,
                );
                return;
            };
            let action_for_task = action.clone();
            let path_for_task = path.clone();
            let (tx, rx) = async_channel::bounded(1);
            runtime::runtime().spawn(async move {
                let result = match action_for_task {
                    InlineFileAction::NewFile => fs
                        .write_file(&path_for_task, b"")
                        .await
                        .map_err(|error| error.to_string()),
                    InlineFileAction::NewDir => fs
                        .create_dir(&path_for_task)
                        .await
                        .map_err(|error| error.to_string()),
                    InlineFileAction::Rename { path: from } => fs
                        .rename(&from, &path_for_task)
                        .await
                        .map_err(|error| error.to_string()),
                };
                let _ = tx.send(result).await;
            });
            cx.spawn(async move |this, cx| {
                let Ok(result) = rx.recv().await else {
                    return;
                };
                let _ = this.update(cx, |this, cx| {
                    let matches_edit = this.inline_file_edit.as_ref().is_some_and(|edit| {
                        edit.generation == generation
                            && edit.remote
                            && edit.action == action
                            && edit.parent == parent
                    });
                    if !matches_edit {
                        return;
                    }
                    match result {
                        Ok(()) => {
                            this.inline_file_edit = None;
                            this.remote_tree.error = None;
                            if let InlineFileAction::Rename { path: from } = &action {
                                this.rename_open_editor(from, &path);
                            }
                            this.refresh_remote_dir(&parent, cx);
                            this.remote_tree.explorer.select_only(&path);
                            if matches!(action, InlineFileAction::NewFile) {
                                this.open_remote_at(&path, None, 0, cx);
                            }
                            cx.notify();
                        }
                        Err(error) => this.set_inline_file_error(error, cx),
                    }
                });
            })
            .detach();
            return;
        }

        let result = {
            let Some(fs) = self.fs.as_ref() else {
                self.set_inline_file_error(
                    self.tr("No workspace root available.", "没有可用的工作区根目录。"),
                    cx,
                );
                return;
            };
            match &action {
                InlineFileAction::NewFile => fs.create_file(&path).map(|_| ()),
                InlineFileAction::NewDir => fs.create_dir(&path).map(|_| ()),
                InlineFileAction::Rename { path: from } => fs.rename(from, &path),
            }
            .map_err(|error| error.to_string())
        };

        match result {
            Ok(()) => {
                self.inline_file_edit = None;
                self.file_tree.error = None;
                self.file_undo.push(match &action {
                    InlineFileAction::NewFile | InlineFileAction::NewDir => {
                        FileUndo::Created { path: path.clone() }
                    }
                    InlineFileAction::Rename { path: from } => FileUndo::Renamed {
                        from: from.clone(),
                        to: path.clone(),
                    },
                });
                if let InlineFileAction::Rename { path: from } = &action {
                    self.rename_open_editor(from, &path);
                }
                self.refresh_local_inline_parent(&parent);
                self.file_tree.explorer.select_only(&path);
                if matches!(action, InlineFileAction::NewFile) {
                    self.open_path(&path, window, cx);
                }
                self.schedule_git_refresh(cx);
                cx.notify();
            }
            Err(error) => self.set_inline_file_error(error, cx),
        }
    }

    fn rename_open_editor(&mut self, from: &str, to: &str) {
        let root = self.fs.as_ref().map(|fs| fs.root().to_path_buf());
        for editor in &mut self.editors {
            let Some(path) = renamed_path(&editor.path, from, to) else {
                continue;
            };
            editor.path = path;
            if editor.remote.is_none()
                && let Some(root) = root.as_ref()
            {
                editor.abs_path = root.join(&editor.path);
            }
            editor.language = cob_fs::language_for(
                std::path::Path::new(&editor.path)
                    .extension()
                    .and_then(|ext| ext.to_str())
                    .unwrap_or(""),
            )
            .to_string();
        }
    }

    fn refresh_local_inline_parent(&mut self, parent: &str) {
        if parent.is_empty() {
            self.reload_tree();
            return;
        }
        let loaded = self
            .file_tree
            .explorer
            .find(parent)
            .is_some_and(|node| node.loaded);
        if loaded {
            self.refresh_tree_dir(parent);
            self.file_tree.explorer.set_expanded(parent, true);
        } else {
            self.reload_tree();
        }
    }

    fn refresh_remote_dir(&mut self, dir: &str, cx: &mut Context<Self>) {
        let Some(fs) = self.active_remote() else {
            return;
        };
        let show_hidden = self.remote_tree.explorer.show_hidden;
        let generation = self.remote_tree.generation;
        let dir = dir.to_string();
        let dir_for_task = dir.clone();
        let (tx, rx) = async_channel::bounded(1);
        runtime::runtime().spawn(async move {
            let result = fs.list(&dir_for_task, show_hidden).await;
            let _ = tx.send(result).await;
        });
        cx.spawn(async move |this, cx| {
            let Ok(result) = rx.recv().await else {
                return;
            };
            let _ = this.update(cx, |this, cx| {
                if this.remote_tree.generation != generation {
                    return;
                }
                match result {
                    Ok(listing) => {
                        let children = listing
                            .entries
                            .into_iter()
                            .map(remote_explorer_node)
                            .collect();
                        if dir.is_empty() {
                            this.remote_tree.explorer.merge_roots(children);
                        } else {
                            this.remote_tree.explorer.merge_children(&dir, children);
                            this.remote_tree.explorer.set_expanded(&dir, true);
                        }
                        this.remote_tree.error = None;
                    }
                    Err(error) => {
                        let message = error.to_string();
                        if dir.is_empty() {
                            this.remote_tree.error = Some(message);
                        } else {
                            this.remote_tree.explorer.set_error(&dir, message.clone());
                            this.remote_tree.error = Some(message);
                        }
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn forget_editors_under(&mut self, path: &str) {
        self.editors
            .retain(|editor| !path_is_under(&editor.path, path));
        self.active_editor = self.active_editor.min(self.editors.len().saturating_sub(1));
    }

    fn undo_file_operation(&mut self, cx: &mut Context<Self>) {
        let Some(undo) = self.file_undo.pop() else {
            return;
        };
        match self.apply_file_undo(undo) {
            Ok(selection) => {
                if let Some(path) = selection {
                    self.file_tree.explorer.select_only(&path);
                }
                self.file_tree.error = None;
                self.schedule_git_refresh(cx);
                cx.notify();
            }
            Err(error) => {
                self.file_tree.error = Some(error);
                cx.notify();
            }
        }
    }

    fn apply_file_undo(&mut self, undo: FileUndo) -> Result<Option<String>, String> {
        match undo {
            FileUndo::Batch { operations } => {
                let mut selection = None;
                for operation in operations.into_iter().rev() {
                    selection = self.apply_file_undo(operation)?;
                }
                Ok(selection)
            }
            FileUndo::Created { path } | FileUndo::Copied { path } => {
                let missing = self.tr("No workspace root available.", "没有可用的工作区根目录。");
                let fs = self.fs.as_ref().ok_or(missing)?;
                fs.delete_to_trash(&path)
                    .map_err(|error| error.to_string())?;
                self.forget_editors_under(&path);
                let parent = parent_path(&path);
                self.refresh_local_inline_parent(&parent);
                Ok((!parent.is_empty()).then_some(parent))
            }
            FileUndo::Renamed { from, to } | FileUndo::Moved { from, to } => {
                let missing = self.tr("No workspace root available.", "没有可用的工作区根目录。");
                let fs = self.fs.as_ref().ok_or(missing)?;
                fs.rename(&to, &from).map_err(|error| error.to_string())?;
                self.rename_open_editor(&to, &from);
                let from_parent = parent_path(&from);
                let to_parent = parent_path(&to);
                self.refresh_local_inline_parent(&from_parent);
                if to_parent != from_parent {
                    self.refresh_local_inline_parent(&to_parent);
                }
                Ok(Some(from))
            }
            FileUndo::Trashed { path } => {
                let missing = self.tr("No workspace root available.", "没有可用的工作区根目录。");
                let fs = self.fs.as_ref().ok_or(missing)?;
                fs.restore_from_trash(&path)
                    .map_err(|error| error.to_string())?;
                let parent = parent_path(&path);
                self.refresh_local_inline_parent(&parent);
                Ok(Some(path))
            }
        }
    }

    fn commit_file_dialog(&mut self, cx: &mut Context<Self>) {
        let Some(dialog) = self.file_dialog.as_ref() else {
            return;
        };
        if dialog.busy {
            return;
        }
        let path = dialog.path.clone();
        let remote = dialog.remote;
        let parent = parent_path(&path);

        if remote {
            let Some(fs) = self.active_remote() else {
                return;
            };
            if let Some(dialog) = self.file_dialog.as_mut() {
                dialog.busy = true;
            }
            let path_for_task = path.clone();
            let path_for_ui = path.clone();
            let parent_for_ui = parent.clone();
            let (tx, rx) = async_channel::bounded(1);
            runtime::runtime().spawn(async move {
                let result = match fs.delete_file(&path_for_task).await {
                    Ok(()) => Ok(()),
                    Err(_) => fs
                        .delete_dir(&path_for_task)
                        .await
                        .map_err(|error| error.to_string()),
                };
                let _ = tx.send(result).await;
            });
            cx.spawn(async move |this, cx| {
                let Ok(result) = rx.recv().await else {
                    return;
                };
                let _ = this.update(cx, |this, cx| {
                    let dialog_matches = this
                        .file_dialog
                        .as_ref()
                        .is_some_and(|dialog| dialog.path == path_for_ui);
                    match result {
                        Ok(()) => {
                            this.editors
                                .retain(|editor| !path_is_under(&editor.path, &path_for_ui));
                            this.active_editor =
                                this.active_editor.min(this.editors.len().saturating_sub(1));
                            if dialog_matches {
                                this.file_dialog = None;
                                this.file_error = None;
                            }
                            this.refresh_remote_dir(&parent_for_ui, cx);
                            if !parent_for_ui.is_empty() {
                                this.remote_tree.explorer.select_only(&parent_for_ui);
                            }
                            cx.notify();
                        }
                        Err(error) => {
                            if dialog_matches {
                                if let Some(dialog) = this.file_dialog.as_mut() {
                                    dialog.busy = false;
                                }
                                this.file_error = Some(error);
                            }
                            cx.notify();
                        }
                    }
                });
            })
            .detach();
            return;
        }

        let Some(fs) = self.fs.as_ref() else {
            return;
        };
        match fs.delete_to_trash(&path) {
            Ok(()) => {
                self.forget_editors_under(&path);
                self.file_undo
                    .push(FileUndo::Trashed { path: path.clone() });
                self.file_dialog = None;
                self.file_error = None;
                self.refresh_local_inline_parent(&parent);
                if !parent.is_empty() {
                    self.file_tree.explorer.select_only(&parent);
                }
                self.schedule_git_refresh(cx);
                cx.notify();
            }
            Err(error) => {
                self.file_error = Some(error.to_string());
                cx.notify();
            }
        }
    }

    fn insert_selected_path(&mut self, cx: &mut Context<Self>) {
        if let Some(remote) = self.active_remote() {
            if let Some(path) = self.remote_tree.selected_path().map(str::to_string) {
                let text = format!(
                    "{}/{}",
                    remote.root().trim_end_matches('/'),
                    path.trim_start_matches('/')
                );
                let quoted = cob_agent::quote_shell_token(&text, ShellKind::Posix);
                if let Some((_, pane_id)) = self.active_ids() {
                    if let Some(pane) = self.panes.get(&pane_id) {
                        if pane.kind == SessionKind::Ssh {
                            pane.session.write(format!("{quoted} "));
                        }
                    }
                }
                cx.notify();
                return;
            }
        }
        let Some(path) = self.file_tree.selected_path().map(str::to_string) else {
            return;
        };
        let Some(fs) = self.fs.as_ref() else {
            return;
        };
        let abs = fs.root().join(path);
        let Some(text) = abs.to_str() else {
            return;
        };
        let shell = local_shell_kind();
        let quoted = cob_agent::quote_shell_token(text, shell);
        if let Some((_, pane_id)) = self.active_ids() {
            if let Some(pane) = self.panes.get(&pane_id) {
                if pane.kind == SessionKind::Local {
                    pane.session.write(format!("{quoted} "));
                }
            }
        }
        cx.notify();
    }

    /// Drop file paths into a pane's shell input.
    ///
    /// Dropping from FILES/GIT onto a terminal is a path hand-off to the
    /// shell/agent, so it never moves or copies the files themselves. The drag
    /// carries the absolute root it came from (workspace or Git repo), so the
    /// inserted path stays correct even when the pane belongs to another
    /// checkout; quoting follows the target pane (POSIX for SSH).
    fn insert_dropped_paths(
        &mut self,
        tab_id: &str,
        pane_id: &str,
        drag: FileDrag,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if drag.paths.is_empty() {
            return;
        }
        let Some(pane) = self.panes.get(pane_id) else {
            return;
        };
        if drag.root.is_empty() {
            return;
        }
        let ssh = pane.kind == SessionKind::Ssh;
        let session = pane.session.clone();

        let line = dropped_path_line(&drag.paths, &drag.root, drag.remote, shell_kind_for(ssh));
        if line.is_empty() {
            return;
        }

        self.activate_pane(tab_id, pane_id, window, cx);
        if let Some(pane) = self.panes.get(pane_id) {
            pane.view.read(cx).focus(window);
        }
        session.write(line);
        cx.notify();
    }

    fn open_git_file(&mut self, path: &str, window: &mut Window, cx: &mut Context<Self>) {
        if self.remote_git.is_some() {
            self.open_remote_at(path, None, 0, cx);
        } else {
            self.open_path(path, window, cx);
        }
    }

    fn open_diff(
        &mut self,
        path: &str,
        orig_path: Option<&str>,
        staged: bool,
        cx: &mut Context<Self>,
    ) {
        // Keep the file we are leaving in the back history; the diff view
        // itself is generated, so it never becomes a history entry.
        self.remember_position(&NavPosition {
            path: format!("diff: {path}"),
            line: 0,
            column: 0,
        });
        self.load_diff(path, orig_path, staged, None, cx);
    }

    /// Rebuild a side-by-side diff tab. Used both for opening it from the Git
    /// panel and for refreshing it in place after a hunk revert.
    fn load_diff(
        &mut self,
        path: &str,
        orig_path: Option<&str>,
        staged: bool,
        focus_hunk: Option<usize>,
        cx: &mut Context<Self>,
    ) {
        if let Some(remote) = self.remote_git.clone() {
            let remote_fs = self.active_remote();
            let remote_fs_for_update = remote_fs.clone();
            let path = path.to_string();
            let orig = orig_path.map(str::to_string);
            let (tx, rx) = async_channel::bounded(1);
            let orig_for_task = orig.clone();
            let remote_for_task = remote.clone();
            runtime::runtime().spawn(async move {
                let orig = orig_for_task;
                let remote = remote_for_task;
                let old_path = orig.clone().unwrap_or_else(|| path.clone());
                let old_spec = if staged {
                    format!("HEAD:{old_path}")
                } else {
                    format!(":{old_path}")
                };
                let old_command = format!("git -C {} show {}", shq(&remote.root), shq(&old_spec));
                let old = match remote
                    .control
                    .exec(&old_command, Duration::from_secs(15), 2 * 1024 * 1024)
                    .await
                {
                    Ok(output) => {
                        let mut truncated = output.truncated;
                        if output.timed_out || output.rejected {
                            let _ = tx.send(Err("remote git show failed".to_string())).await;
                            return;
                        }
                        let stderr = output.stderr_text();
                        let bytes = if stderr.is_empty() {
                            Some(output.stdout)
                        } else if remote_show_missing(&stderr) {
                            None
                        } else {
                            let _ = tx.send(Err(stderr)).await;
                            return;
                        };
                        if bytes
                            .as_ref()
                            .is_some_and(|bytes| bytes.len() > 2 * 1024 * 1024)
                        {
                            truncated = true;
                        }
                        (bytes, truncated)
                    }
                    Err(error) => {
                        let _ = tx.send(Err(format!("{error:#}"))).await;
                        return;
                    }
                };
                let new = if staged {
                    let new_spec = format!(":{path}");
                    let new_command =
                        format!("git -C {} show {}", shq(&remote.root), shq(&new_spec));
                    match remote
                        .control
                        .exec(&new_command, Duration::from_secs(15), 2 * 1024 * 1024)
                        .await
                    {
                        Ok(output) => {
                            if output.timed_out || output.rejected {
                                let _ = tx.send(Err("remote git show failed".to_string())).await;
                                return;
                            }
                            let stderr = output.stderr_text();
                            if stderr.is_empty() {
                                (Some(output.stdout), output.truncated)
                            } else if remote_show_missing(&stderr) {
                                (None, output.truncated)
                            } else {
                                let _ = tx.send(Err(stderr)).await;
                                return;
                            }
                        }
                        Err(error) => {
                            let _ = tx.send(Err(format!("{error:#}"))).await;
                            return;
                        }
                    }
                } else {
                    let fs = match remote_fs {
                        Some(fs) => Some(fs),
                        None => RemoteFs::connect(remote.control.clone(), remote.root.clone())
                            .await
                            .ok(),
                    };
                    match fs {
                        Some(fs) => match fs.read_file(&path).await {
                            Ok(file) => {
                                let truncated = file.bytes.len() > 2 * 1024 * 1024;
                                (Some(file.bytes), truncated)
                            }
                            Err(RemoteFsError::NotFound(_)) => (None, false),
                            Err(RemoteFsError::TooLarge(_)) => (None, true),
                            Err(error) => {
                                let _ = tx.send(Err(error.to_string())).await;
                                return;
                            }
                        },
                        None => (None, false),
                    }
                };
                let truncated = old.1 || new.1;
                let diff = FileDiff::build(
                    &path,
                    &orig.clone().unwrap_or_else(|| path.clone()),
                    staged,
                    old.0.as_deref(),
                    new.0.as_deref(),
                    truncated,
                );
                let _ = tx.send(Ok(diff)).await;
            });
            cx.spawn(async move |this, cx| {
                let Ok(result) = rx.recv().await else {
                    return;
                };
                let _ = this.update(cx, |this, cx| {
                    match result {
                        Ok(diff) => {
                            if diff.hunks.is_empty() && focus_hunk.is_some() {
                                let path = diff.path.clone();
                                this.remove_diff_tab(&path, staged, cx);
                                return;
                            }
                            let repo_root = PathBuf::from(&remote.root);
                            let working = remote_fs_for_update
                                .as_ref()
                                .and_then(|fs| remote_diff_working(&diff, fs));
                            this.set_active_file(
                                OpenFile::from_file_diff(
                                    diff,
                                    orig,
                                    Some(remote),
                                    repo_root,
                                    working,
                                ),
                                false,
                                cx,
                            );
                            this.focus_editor_pending = true;
                            if let Some(index) = focus_hunk {
                                this.diff_focus_hunk(index, cx);
                            }
                        }
                        Err(error) => this.git_error = Some(error),
                    }
                    cx.notify();
                });
            })
            .detach();
            cx.notify();
            return;
        }
        let Some(repo) = self.git.as_ref() else {
            self.git_error = Some("not a git repository".to_string());
            cx.notify();
            return;
        };
        let repo_root = repo.root().to_path_buf();
        match repo.file_diff(path, orig_path, staged) {
            Ok(diff) => {
                if diff.hunks.is_empty() && focus_hunk.is_some() {
                    self.remove_diff_tab(path, staged, cx);
                    return;
                }
                let working = self
                    .fs
                    .as_ref()
                    .and_then(|fs| local_diff_working(&diff, fs));
                self.set_active_file(
                    OpenFile::from_file_diff(
                        diff,
                        orig_path.map(str::to_string),
                        None,
                        repo_root,
                        working,
                    ),
                    false,
                    cx,
                );
                self.focus_editor_pending = true;
                if let Some(index) = focus_hunk {
                    self.diff_focus_hunk(index, cx);
                }
            }
            Err(error) => self.git_error = Some(error.to_string()),
        }
        cx.notify();
    }

    fn diff_focus_hunk(&mut self, index: usize, cx: &mut Context<Self>) {
        let Some(view) = self.active_file().and_then(|file| file.diff.clone()) else {
            return;
        };
        let mut borrowed = view.borrow_mut();
        if borrowed.diff.hunks.is_empty() {
            borrowed.current_hunk = None;
            drop(borrowed);
            cx.notify();
            return;
        }
        let index = index.min(borrowed.diff.hunks.len() - 1);
        borrowed.current_hunk = Some(index);
        let child = diff_hunk_child_index(&borrowed.diff, index);
        drop(borrowed);
        self.editor_scroll.scroll_to_top_of_item(child);
        cx.notify();
    }

    /// Move to the next/previous changed block in the active side-by-side
    /// diff, wrapping at the ends the way VS Code's diff review does.
    fn diff_nav(&mut self, delta: isize, cx: &mut Context<Self>) {
        let Some(view) = self.active_file().and_then(|file| file.diff.clone()) else {
            return;
        };
        let next = {
            let borrowed = view.borrow();
            let total = borrowed.diff.hunks.len();
            if total == 0 {
                return;
            }
            match borrowed.current_hunk {
                Some(current) if delta < 0 => {
                    if current == 0 {
                        total - 1
                    } else {
                        current - 1
                    }
                }
                Some(current) => (current + 1) % total,
                None => {
                    if delta < 0 {
                        total - 1
                    } else {
                        0
                    }
                }
            }
        };
        self.diff_focus_hunk(next, cx);
    }

    /// Revert exactly one changed block, either in the working tree or in the
    /// index for a staged diff.
    fn diff_revert_hunk(&mut self, tab_index: usize, hunk_index: usize, cx: &mut Context<Self>) {
        let Some(view) = self
            .editors
            .get(tab_index)
            .and_then(|file| file.diff.clone())
        else {
            return;
        };
        let (hunk, path, orig_path, staged, remote) = {
            let borrowed = view.borrow();
            if borrowed.busy {
                return;
            }
            let Some(hunk) = borrowed.diff.hunks.get(hunk_index).cloned() else {
                return;
            };
            (
                hunk,
                borrowed.diff.path.clone(),
                borrowed.orig_path.clone(),
                borrowed.diff.staged,
                borrowed.remote.clone(),
            )
        };
        {
            let mut borrowed = view.borrow_mut();
            borrowed.busy = true;
            borrowed.error = None;
        }
        cx.notify();

        let Some(remote) = remote else {
            let result = {
                let borrowed = view.borrow();
                match self.git.as_ref() {
                    Some(repo) => if staged {
                        repo.revert_index_hunk(&borrowed.diff, &hunk)
                    } else {
                        repo.revert_worktree_hunk(&borrowed.diff, &hunk)
                    }
                    .map_err(|error| error.to_string()),
                    None => Err("not a git repository".to_string()),
                }
            };
            match result {
                Ok(()) => {
                    self.refresh_git(cx);
                    self.load_diff(&path, orig_path.as_deref(), staged, Some(hunk_index), cx);
                }
                Err(error) => {
                    let mut borrowed = view.borrow_mut();
                    borrowed.busy = false;
                    borrowed.error = Some(error);
                    cx.notify();
                }
            }
            return;
        };

        if staged {
            let patch = match view.borrow().diff.patch_for_hunk(&hunk) {
                Ok(patch) => patch,
                Err(error) => {
                    let mut borrowed = view.borrow_mut();
                    borrowed.busy = false;
                    borrowed.error = Some(error.to_string());
                    cx.notify();
                    return;
                }
            };
            let (tx, rx) = async_channel::bounded(1);
            runtime::runtime().spawn(async move {
                let command = format!(
                    "git -C {} apply --cached --reverse --whitespace=nowarn -",
                    shq(&remote.root)
                );
                let result = remote
                    .control
                    .exec_with_stdin(
                        &command,
                        patch.as_bytes(),
                        Duration::from_secs(20),
                        64 * 1024,
                    )
                    .await;
                let _ = tx.send(result).await;
            });
            cx.spawn(async move |this, cx| {
                let Ok(result) = rx.recv().await else {
                    return;
                };
                let outcome = match result {
                    Ok(output)
                        if !output.timed_out
                            && output.stderr.is_empty()
                            && output.exit_status.unwrap_or(0) == 0 =>
                    {
                        Ok(())
                    }
                    Ok(output) => Err(if output.stderr.is_empty() {
                        "remote git apply failed".to_string()
                    } else {
                        output.stderr_text()
                    }),
                    Err(error) => Err(format!("{error:#}")),
                };
                let _ = this.update(cx, |this, cx| match outcome {
                    Ok(()) => {
                        this.refresh_git(cx);
                        this.load_diff(&path, orig_path.as_deref(), staged, Some(hunk_index), cx);
                    }
                    Err(error) => {
                        let mut borrowed = view.borrow_mut();
                        borrowed.busy = false;
                        borrowed.error = Some(error);
                        cx.notify();
                    }
                });
            })
            .detach();
            return;
        }

        let (bytes, delete) = match view.borrow().diff.reverted_worktree_bytes(&hunk) {
            Ok(result) => result,
            Err(error) => {
                let mut borrowed = view.borrow_mut();
                borrowed.busy = false;
                borrowed.error = Some(error.to_string());
                cx.notify();
                return;
            }
        };
        let Some(fs) = self.active_remote() else {
            let mut borrowed = view.borrow_mut();
            borrowed.busy = false;
            borrowed.error = Some("remote workspace is no longer connected".to_string());
            cx.notify();
            return;
        };
        let expected = view.borrow().diff.clone();
        let path_for_task = path.clone();
        let (tx, rx) = async_channel::bounded(1);
        runtime::runtime().spawn(async move {
            let result = async {
                if expected.new_exists {
                    let current = fs
                        .read_file(&path_for_task)
                        .await
                        .map_err(|error| error.to_string())?;
                    if !expected.worktree_matches(&current.bytes) {
                        return Err(
                            "file changed on disk since the diff was loaded; reopen it".to_string()
                        );
                    }
                } else {
                    match fs.read_file(&path_for_task).await {
                        Ok(_) => {
                            return Err(
                                "file changed on disk since the diff was loaded; reopen it"
                                    .to_string(),
                            );
                        }
                        Err(RemoteFsError::NotFound(_)) => {}
                        Err(error) => return Err(error.to_string()),
                    }
                }
                if delete {
                    fs.delete_file(&path_for_task)
                        .await
                        .map_err(|error| error.to_string())
                } else {
                    fs.write_file(&path_for_task, &bytes)
                        .await
                        .map_err(|error| error.to_string())
                }
            }
            .await;
            let _ = tx.send(result).await;
        });
        cx.spawn(async move |this, cx| {
            let Ok(result) = rx.recv().await else {
                return;
            };
            let _ = this.update(cx, |this, cx| match result {
                Ok(()) => {
                    this.refresh_git(cx);
                    this.load_diff(&path, orig_path.as_deref(), staged, Some(hunk_index), cx);
                }
                Err(error) => {
                    let mut borrowed = view.borrow_mut();
                    borrowed.busy = false;
                    borrowed.error = Some(error);
                    cx.notify();
                }
            });
        })
        .detach();
    }

    fn open_commit(&mut self, hash: String, _window: &mut Window, cx: &mut Context<Self>) {
        let valid = hash == "HEAD"
            || (hash.len() >= 4
                && hash.len() <= 40
                && hash.chars().all(|ch| ch.is_ascii_hexdigit()));
        if !valid {
            self.git_error = Some("invalid commit id".to_string());
            cx.notify();
            return;
        }
        self.remember_position(&NavPosition {
            path: format!("commit: {hash}"),
            line: 0,
            column: 0,
        });
        if let Some(remote) = self.remote_git.clone() {
            let command = format!(
                "git -C {} show --no-color --no-ext-diff --format=fuller --stat --patch {}",
                shq(&remote.root),
                shq(&hash)
            );
            let label = format!("commit {hash}");
            let (tx, rx) = async_channel::bounded(1);
            runtime::runtime().spawn(async move {
                let result = remote
                    .control
                    .exec(&command, Duration::from_secs(15), 2 * 1024 * 1024)
                    .await;
                let _ = tx.send(result).await;
            });
            cx.spawn(async move |this, cx| {
                let Ok(result) = rx.recv().await else {
                    return;
                };
                let _ = this.update(cx, |this, cx| {
                    match result {
                        Ok(output) => {
                            let binary = output.stdout.iter().any(|byte| *byte == 0);
                            let text = output.stdout_text();
                            this.set_active_file(
                                OpenFile::from_diff(
                                    &label,
                                    GitDiff {
                                        path: label.clone(),
                                        staged: false,
                                        text,
                                        binary,
                                        truncated: output.truncated,
                                    },
                                ),
                                false,
                                cx,
                            );
                            this.focus_editor_pending = true;
                        }
                        Err(error) => this.git_error = Some(format!("{error:#}")),
                    }
                    cx.notify();
                });
            })
            .detach();
            return;
        }
        let Some(repo) = self.git.as_ref() else {
            return;
        };
        match repo.show(&hash) {
            Ok(text) => {
                let label = format!("commit {hash}");
                self.set_active_file(
                    OpenFile::from_diff(
                        &label,
                        GitDiff {
                            path: label.clone(),
                            staged: false,
                            text,
                            binary: false,
                            truncated: false,
                        },
                    ),
                    false,
                    cx,
                );
                self.focus_editor_pending = true;
            }
            Err(error) => self.git_error = Some(error.to_string()),
        }
        cx.notify();
    }

    fn open_palette(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.palette_open = true;
        self.palette_query.clear();
        self.palette_results = palette_commands("");
        self.palette_index = 0;
        self.palette_error = None;
        self.palette_busy = false;
        self.palette_generation += 1;
        self.palette_input.update(cx, |field, cx| field.clear(cx));
        let input = self.palette_input.clone();
        input.read(cx).focus(window);
        cx.notify();
    }

    fn close_palette(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.palette_open = false;
        self.palette_busy = false;
        self.palette_generation += 1;
        self.focus_active(window, cx);
        cx.notify();
    }

    fn sync_palette(&mut self, cx: &mut Context<Self>) {
        if !self.palette_open {
            return;
        }
        let query = self.palette_input.read(cx).value().trim().to_string();
        if query == self.palette_query {
            return;
        }
        self.palette_query = query.clone();
        self.palette_index = 0;
        self.palette_error = None;
        let commands = palette_commands(&query);
        if let Some(term) = query.strip_prefix('?') {
            let term = term.trim().to_string();
            self.palette_results = commands;
            self.palette_busy = false;
            if term.chars().count() < 2 {
                return;
            }
            if let Some(remote) = self.active_remote_git() {
                self.palette_generation += 1;
                let generation = self.palette_generation;
                self.palette_busy = true;
                let command = format!(
                    "cd {} && grep -RInF --exclude-dir=.git --exclude-dir=node_modules --exclude-dir=target --exclude-dir=dist --binary-files=without-match -e {} . | head -100",
                    shq(&remote.root),
                    shq(&term)
                );
                let (tx, rx) = async_channel::bounded(1);
                runtime::runtime().spawn(async move {
                    let result = remote
                        .control
                        .exec(&command, Duration::from_secs(8), 1024 * 1024)
                        .await;
                    let _ = tx.send(result).await;
                });
                cx.spawn(async move |this, cx| {
                    let Ok(result) = rx.recv().await else {
                        return;
                    };
                    let _ = this.update(cx, |this, cx| {
                        if this.palette_generation != generation {
                            return;
                        }
                        this.palette_busy = false;
                        match result {
                            Ok(output) if !output.timed_out => {
                                let mut hits = Vec::new();
                                for line in output.stdout_text().lines().take(100) {
                                    let mut parts = line.splitn(3, ':');
                                    let Some(path) = parts.next() else {
                                        continue;
                                    };
                                    let Some(line_number) = parts.next() else {
                                        continue;
                                    };
                                    let preview = parts.next().unwrap_or("").trim();
                                    let path = path.strip_prefix("./").unwrap_or(path);
                                    if path.is_empty() {
                                        continue;
                                    }
                                    hits.push(PaletteItem::Content {
                                        path: path.to_string(),
                                        line: line_number.parse().unwrap_or(1),
                                        column: 1,
                                        preview: preview.chars().take(160).collect(),
                                    });
                                }
                                this.palette_results.extend(hits);
                            }
                            Ok(_) => {
                                this.palette_error = Some("remote search timed out".to_string())
                            }
                            Err(error) => this.palette_error = Some(format!("{error:#}")),
                        }
                        cx.notify();
                    });
                })
                .detach();
                cx.notify();
                return;
            }
            let Some(root) = self.workspaces.active_root() else {
                self.palette_error = Some("no workspace".to_string());
                return;
            };
            self.palette_generation += 1;
            let generation = self.palette_generation;
            self.palette_busy = true;
            let options = SearchOptions {
                hidden: self.file_tree.explorer.show_hidden,
                exclude: self.settings.exclude.clone(),
                ..SearchOptions::default()
            };
            let (tx, rx) = async_channel::bounded(1);
            std::thread::spawn(move || {
                let result = cob_search::search(root, &term, &options);
                let _ = tx.send_blocking(result);
            });
            cx.spawn(async move |this, cx| {
                let Ok(result) = rx.recv().await else {
                    return;
                };
                let _ = this.update(cx, |this, cx| {
                    if this.palette_generation != generation {
                        return;
                    }
                    this.palette_busy = false;
                    match result {
                        Ok(response) => {
                            this.palette_results
                                .extend(response.hits.into_iter().map(|hit| {
                                    PaletteItem::Content {
                                        path: hit.path,
                                        line: hit.line,
                                        column: hit.column,
                                        preview: hit.preview,
                                    }
                                }));
                            if response.timed_out {
                                this.palette_error =
                                    Some("search timed out; refine the query".to_string());
                            }
                        }
                        Err(error) => this.palette_error = Some(error.to_string()),
                    }
                    cx.notify();
                });
            })
            .detach();
            cx.notify();
            return;
        }

        let mut items = commands;
        if !query.is_empty() {
            if let Some(fs) = self.fs.as_ref() {
                match fs.find(&query, 30) {
                    Ok(hits) => {
                        items.extend(hits.into_iter().map(|hit| PaletteItem::File {
                            path: hit.path,
                            line: None,
                        }));
                    }
                    Err(error) => self.palette_error = Some(error.to_string()),
                }
            }
        }
        self.palette_results = items;
        self.palette_busy = false;
        cx.notify();
    }

    fn palette_execute(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(item) = self.palette_results.get(index).cloned() else {
            return;
        };
        self.close_palette(window, cx);
        match item {
            PaletteItem::Command { command, .. } => match command {
                PaletteCommand::NewShell => {
                    self.spawn_local_tab(window, cx);
                }
                PaletteCommand::SplitRight => {
                    self.split_active(SplitDirection::Row, window, cx);
                }
                PaletteCommand::SplitDown => {
                    self.split_active(SplitDirection::Column, window, cx);
                }
                PaletteCommand::ToggleFiles => {
                    self.show_dock = !self.show_dock;
                }
                PaletteCommand::Git => {
                    self.show_dock = true;
                    self.dock_tab = DockTab::Git;
                    self.refresh_git(cx);
                }
                PaletteCommand::ConnectSsh => {
                    self.open_ssh(window, cx);
                }
                PaletteCommand::RefreshAgents => {
                    self.scan_agents(cx);
                }
                PaletteCommand::ExplainAgent => {
                    self.agent_explain_open = true;
                }
                PaletteCommand::Settings => {
                    self.open_settings(cx);
                }
            },
            PaletteItem::File { path, line } => {
                self.open_at(&path, line, window, cx);
            }
            PaletteItem::Content { path, line, .. } => {
                self.open_at(&path, Some(line), window, cx);
            }
        }
        cx.notify();
    }

    fn open_at(
        &mut self,
        path: &str,
        line: Option<usize>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.remember_position(&NavPosition {
            path: path.to_string(),
            line: line.unwrap_or(1).saturating_sub(1),
            column: 0,
        });
        if self.active_remote().is_some() {
            self.open_remote_at(path, line, 0, cx);
            return;
        }
        self.open_path(path, window, cx);
        if let (Some(line), Some(file)) = (line, self.active_file_mut()) {
            file.cursor = line_offset(&file.text, line);
        }
        self.reveal_editor_cursor();
        cx.notify();
    }

    /// Where the caret is right now, if Alt+Left could come back to it. Diff
    /// and commit views are rendered on demand, so they are not positions the
    /// history can restore.
    fn nav_position(&self) -> Option<NavPosition> {
        self.position_of(self.active_editor)
    }

    fn position_of(&self, index: usize) -> Option<NavPosition> {
        let file = self.editors.get(index)?;
        if file.read_only {
            return None;
        }
        let (line, column) = file.cursor_line_column();
        Some(NavPosition {
            path: file.path.clone(),
            line,
            column,
        })
    }

    /// Remember the caret before a deliberate jump (opening a file, a click,
    /// a palette result) so Alt+Left can retrace it.
    fn remember_position(&mut self, target: &NavPosition) {
        let current = self.nav_position();
        self.nav.note(current, target);
    }

    fn navigate_back(&mut self, cx: &mut Context<Self>) {
        let current = self.nav_position();
        if let Some(target) = self.nav.go_back(current) {
            self.navigate_to(&target, cx);
        }
    }

    fn navigate_forward(&mut self, cx: &mut Context<Self>) {
        let current = self.nav_position();
        if let Some(target) = self.nav.go_forward(current) {
            self.navigate_to(&target, cx);
        }
    }

    fn navigate_to(&mut self, target: &NavPosition, cx: &mut Context<Self>) {
        if let Some(index) = self
            .editors
            .iter()
            .position(|file| file.path == target.path)
        {
            self.active_editor = index;
            if let Some(file) = self.active_file_mut() {
                file.cursor = line_column_offset(&file.text, target.line, target.column);
            }
            self.focus_editor_pending = true;
            self.reveal_editor_cursor();
            cx.notify();
            return;
        }
        if self.active_remote().is_some() {
            self.open_remote_at(&target.path, Some(target.line + 1), target.column, cx);
            return;
        }
        let Some(fs) = self.fs.as_ref() else {
            return;
        };
        match fs.read_file(&target.path) {
            Ok(content) => {
                let mut file = OpenFile::from_content(content);
                file.cursor = line_column_offset(&file.text, target.line, target.column);
                self.set_active_file(file, false, cx);
                self.focus_editor_pending = true;
                self.reveal_editor_cursor();
            }
            Err(error) => self.file_tree.error = Some(error.to_string()),
        }
        cx.notify();
    }

    fn save_open_file(&mut self, force: bool, cx: &mut Context<Self>) {
        let Some(active_path) = self
            .editors
            .get(self.active_editor)
            .map(|file| file.path.clone())
        else {
            return;
        };
        let Some(index) = self
            .editors
            .iter()
            .position(|file| file.path == active_path)
        else {
            return;
        };
        let _ = self.save_file_at(index, force, cx);
        self.refresh_diff_models(cx);
    }

    fn save_file_at(&mut self, index: usize, force: bool, cx: &mut Context<Self>) -> bool {
        let Some(file) = self.editors.get(index) else {
            return false;
        };
        if file.binary || file.read_only {
            return true;
        }
        let (key, path, text, etag, remote, encoding, eol) = (
            file.path.clone(),
            file.save_path.clone().unwrap_or_else(|| file.path.clone()),
            file.text.clone(),
            file.etag.clone(),
            file.remote.clone(),
            file.encoding,
            file.eol,
        );
        if let Some(remote) = remote {
            let saved_text = text.clone();
            let path_for_update = key;
            let (tx, rx) = async_channel::bounded(1);
            runtime::runtime().spawn(async move {
                let expected = (!etag.is_empty()).then_some(etag.as_str());
                let result = remote
                    .write_file_encoded(&path, &text, encoding, eol, expected)
                    .await
                    .map_err(|error| error.to_string());
                let _ = tx.send(result).await;
            });
            cx.spawn(async move |this, cx| {
                let Ok(result) = rx.recv().await else {
                    return;
                };
                let _ = this.update(cx, |this, cx| {
                    let saved = if let Some(file) = this
                        .editors
                        .iter_mut()
                        .find(|file| file.path == path_for_update)
                    {
                        match result {
                            Ok(etag) => {
                                file.original = saved_text.clone();
                                file.size = saved_text.len() as u64;
                                file.etag = etag;
                                file.error = None;
                                file.conflict = None;
                                file.external_change = None;
                                true
                            }
                            Err(error) => {
                                file.error = Some(error);
                                false
                            }
                        }
                    } else {
                        false
                    };
                    if saved {
                        this.schedule_git_refresh(cx);
                    }
                    cx.notify();
                });
            })
            .detach();
            return true;
        }
        let result = match self.fs.as_ref() {
            Some(fs) => fs.write_file_encoded(
                &path,
                &text,
                encoding,
                eol,
                (!etag.is_empty()).then_some(etag.as_str()),
                force,
            ),
            None => return false,
        };
        let Some(file) = self.editors.iter_mut().find(|file| file.path == key) else {
            return false;
        };
        let saved = match result {
            Ok(written) => {
                file.etag = written.etag;
                file.mtime = written.mtime;
                file.size = written.size;
                file.original = file.text.clone();
                file.error = None;
                file.conflict = None;
                file.external_change = None;
                true
            }
            Err(FsError::Conflict {
                current_etag,
                mtime,
                size,
            }) => {
                file.conflict = Some(ConflictState {
                    current_etag,
                    mtime,
                    size,
                });
                false
            }
            Err(error) => {
                file.error = Some(error.to_string());
                false
            }
        };
        if saved {
            self.schedule_git_refresh(cx);
            self.refresh_quick_diff();
        }
        cx.notify();
        saved
    }

    fn autosave_dirty_files(&mut self, cx: &mut Context<Self>) {
        let dirty: Vec<String> = self
            .editors
            .iter()
            .filter(|file| {
                file.dirty() && !file.binary && !file.read_only && file.conflict.is_none()
            })
            .map(|file| file.path.clone())
            .collect();
        for path in dirty {
            if let Some(index) = self.editors.iter().position(|file| file.path == path) {
                let _ = self.save_file_at(index, false, cx);
            }
        }
        self.refresh_diff_models(cx);
    }

    /// Recompute side-by-side rows after the editable right side changed. The
    /// text is already visible; this only updates hunk alignment and colours.
    fn refresh_diff_models(&mut self, cx: &mut Context<Self>) {
        for file in &mut self.editors {
            let Some(view) = file.diff.as_ref() else {
                continue;
            };
            if file.read_only {
                continue;
            }
            let text = file.text.clone();
            let mut borrowed = view.borrow_mut();
            if borrowed.working_text == text {
                continue;
            }
            borrowed.working_text = text.clone();
            borrowed.diff.update_working_text(&text);
            borrowed.expanded_gaps.clear();
            borrowed.current_hunk = if borrowed.diff.hunks.is_empty() {
                None
            } else {
                Some(
                    borrowed
                        .current_hunk
                        .unwrap_or(0)
                        .min(borrowed.diff.hunks.len() - 1),
                )
            };
        }
        cx.notify();
    }

    fn schedule_autosave(&mut self, cx: &mut Context<Self>) {
        // Off and focus-change modes do not run a timer. Focus-change saves are
        // performed when the active editor or workspace changes; window-change
        // saves are performed from `render` when activation drops.
        if !matches!(self.settings.editor.auto_save, AutoSaveMode::AfterDelay) {
            return;
        }
        let delay = self.settings.editor.auto_save_delay_ms.max(50);
        self.autosave_generation = self.autosave_generation.wrapping_add(1);
        let generation = self.autosave_generation;
        cx.spawn(async move |this, cx| {
            cx.background_executor()
                .timer(Duration::from_millis(delay))
                .await;
            let _ = this.update(cx, |this, cx| {
                if this.autosave_generation == generation {
                    this.autosave_dirty_files(cx);
                }
            });
        })
        .detach();
    }

    /// Reload the active editor from disk after an external change. Keeps the
    /// cursor and the preview flag but discards the buffer's edits.
    fn reload_active_from_disk(&mut self, cx: &mut Context<Self>) {
        let Some(file) = self.active_file() else {
            return;
        };
        let path = file.path.clone();
        let cursor = file.cursor;
        let preview = file.tab_preview;
        if let Some(remote) = file.remote.clone() {
            let remote_for_task = remote.clone();
            let (tx, rx) = async_channel::bounded(1);
            runtime::runtime().spawn(async move {
                let result = remote_for_task.read_file(&path).await;
                let _ = tx.send(result).await;
            });
            cx.spawn(async move |this, cx| {
                let Ok(result) = rx.recv().await else {
                    return;
                };
                let _ = this.update(cx, |this, cx| {
                    match result {
                        Ok(content) => {
                            let mut file = OpenFile::from_remote(content, remote);
                            file.cursor = cursor.min(file.text.len());
                            file.tab_preview = preview;
                            this.set_active_file(file, preview, cx);
                        }
                        Err(error) => this.file_tree.error = Some(error.to_string()),
                    }
                    cx.notify();
                });
            })
            .detach();
            return;
        }
        let Some(fs) = self.fs.as_ref() else {
            return;
        };
        if let Ok(content) = fs.read_file(&path) {
            let mut file = OpenFile::from_content(content);
            file.cursor = cursor.min(file.text.len());
            file.tab_preview = preview;
            self.set_active_file(file, preview, cx);
            cx.notify();
        }
    }

    fn close_open_file(&mut self, cx: &mut Context<Self>) {
        let index = self.active_editor;
        self.close_editor_at(index, cx);
    }

    /// Show the rendered Markdown view instead of the source, or go back to
    /// editing. Only Markdown tabs have a preview.
    fn toggle_markdown_preview(&mut self, cx: &mut Context<Self>) {
        let Some(file) = self.active_file_mut() else {
            return;
        };
        if file.binary || file.language != "markdown" {
            return;
        }
        file.preview = !file.preview;
        let previewing = file.preview;
        if previewing {
            self.preview_scroll.scroll_to_item(0);
        } else {
            self.focus_editor_pending = true;
        }
        cx.notify();
    }

    fn render_markdown_preview(&self, file: &OpenFile, width: f32) -> AnyElement {
        div()
            .id("markdown-preview")
            .flex_1()
            .min_h(px(0.0))
            .overflow_scroll()
            .track_scroll(&self.preview_scroll)
            .child(markdown::render(&file.text, width))
            .into_any_element()
    }

    /// Open the find bar (and optionally its replace row) and focus the query.
    fn open_find(&mut self, replace: bool, window: &mut Window, cx: &mut Context<Self>) {
        if replace {
            self.find.replace_open = true;
        }
        if !self.find.open {
            self.find.open = true;
            self.find.signature = None;
        }
        // The editor's focus is restored from a pending flag on the next frame;
        // without clearing it the query input would lose focus immediately.
        self.focus_editor_pending = false;
        self.sync_find(cx);
        let input = self.find.query.clone();
        input.read(cx).focus(window);
        cx.notify();
    }

    fn close_find(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.find.open = false;
        self.find.matches.clear();
        self.find.index = None;
        self.find.signature = None;
        window.focus(&self.editor_focus);
        self.focus_editor_pending = false;
        cx.notify();
    }

    /// Rescan the buffer when the query, the options or the text changed.
    /// Called from `render`, so it must stay cheap when nothing changed.
    fn sync_find(&mut self, cx: &mut Context<Self>) {
        if !self.find.open {
            return;
        }
        let query = self.find.query.read(cx).value().to_string();
        let case_sensitive = self.find.case_sensitive;
        let whole_word = self.find.whole_word;
        let regex = self.find.regex;
        let preserve_case = self.find.preserve_case;
        let Some(file) = self.active_file() else {
            self.find.matches.clear();
            self.find.index = None;
            self.find.signature = None;
            return;
        };
        let signature = FindSignature {
            path: file.path.clone(),
            version: file.version,
            len: file.text.len(),
            query: query.clone(),
            case_sensitive,
            whole_word,
            regex,
            preserve_case,
        };
        if self.find.signature.as_ref() == Some(&signature) {
            return;
        }
        let options_changed = self.find.signature.as_ref().map_or(true, |previous| {
            previous.query != signature.query
                || previous.case_sensitive != case_sensitive
                || previous.whole_word != whole_word
                || previous.regex != regex
                || previous.preserve_case != preserve_case
                || previous.path != signature.path
        });
        let text = file.text.clone();
        let cursor = file.cursor;
        let matches = find::find_matches(&text, &query, case_sensitive, whole_word, regex);
        self.find.index = if matches.is_empty() {
            None
        } else if options_changed {
            // Start from the caret the way other editors do: the first match at
            // or after it, wrapping to the last one before it.
            matches
                .iter()
                .position(|range| range.start >= cursor)
                .or(Some(matches.len() - 1))
        } else {
            self.find
                .index
                .filter(|index| *index < matches.len())
                .or(Some(0))
        };
        self.find.matches = matches;
        self.find.signature = Some(signature);
        if options_changed {
            self.reveal_find_match();
        }
        cx.notify();
    }

    /// Drop the cached matches and rescan immediately (query edit, toggles).
    fn refresh_find(&mut self, cx: &mut Context<Self>) {
        self.find.signature = None;
        self.sync_find(cx);
        cx.notify();
    }

    fn reveal_find_match(&mut self) {
        let Some(range) = self
            .find
            .index
            .and_then(|index| self.find.matches.get(index).cloned())
        else {
            return;
        };
        if let Some(file) = self.active_file_mut() {
            file.cursor = range.start;
        }
        self.reveal_editor_cursor();
    }

    fn find_step(&mut self, forward: bool, cx: &mut Context<Self>) {
        self.sync_find(cx);
        let total = self.find.matches.len();
        if total == 0 {
            return;
        }
        let next = match (self.find.index, forward) {
            (Some(index), true) => (index + 1) % total,
            (Some(index), false) => (index + total - 1) % total,
            (None, true) => 0,
            (None, false) => total - 1,
        };
        self.find.index = Some(next);
        self.reveal_find_match();
        cx.notify();
    }

    fn replace_current(&mut self, cx: &mut Context<Self>) {
        self.sync_find(cx);
        let replacement = self.find.replacement.read(cx).value().to_string();
        let query = self.find.query.read(cx).value().to_string();
        let Some(range) = self
            .find
            .index
            .and_then(|index| self.find.matches.get(index).cloned())
        else {
            return;
        };
        let options = SearchOptions {
            case_sensitive: self.find.case_sensitive,
            regex: self.find.regex,
            whole_word: self.find.whole_word,
            preserve_case: self.find.preserve_case,
            ..SearchOptions::default()
        };
        let Some(file) = self.active_file_mut() else {
            return;
        };
        if file.read_only {
            return;
        }
        let updated = match cob_search::replace_at(
            &file.text,
            range.start,
            range.end,
            &query,
            &replacement,
            &options,
        ) {
            Ok(updated) => updated,
            Err(error) => {
                file.error = Some(error.to_string());
                return;
            }
        };
        push_undo(file);
        let replacement_len = updated.len() - (file.text.len() - range.len());
        file.text = updated;
        file.cursor = range.start + replacement_len;
        file.version = file.version.wrapping_add(1);
        file.tab_preview = false;
        self.refresh_find(cx);
        self.reveal_find_match();
        self.schedule_autosave(cx);
        cx.notify();
    }

    fn replace_all(&mut self, cx: &mut Context<Self>) {
        self.sync_find(cx);
        if self.find.matches.is_empty() {
            return;
        }
        let replacement = self.find.replacement.read(cx).value().to_string();
        let query = self.find.query.read(cx).value().to_string();
        let options = SearchOptions {
            case_sensitive: self.find.case_sensitive,
            regex: self.find.regex,
            whole_word: self.find.whole_word,
            preserve_case: self.find.preserve_case,
            ..SearchOptions::default()
        };
        let Some(file) = self.active_file_mut() else {
            return;
        };
        if file.read_only {
            return;
        }
        let (text, count) =
            match cob_search::replace_all_in_text(&file.text, &query, &replacement, &options) {
                Ok(result) => result,
                Err(error) => {
                    file.error = Some(error.to_string());
                    return;
                }
            };
        if count == 0 {
            return;
        }
        push_undo(file);
        file.cursor = file.cursor.min(text.len());
        file.text = text;
        file.version = file.version.wrapping_add(1);
        file.tab_preview = false;
        self.refresh_find(cx);
        self.find.index = None;
        self.schedule_autosave(cx);
        cx.notify();
    }

    /// A small square toggle (case / whole word) in the find bar.
    fn find_option_button(
        &self,
        id: &'static str,
        label: &'static str,
        active: bool,
        option: FindOption,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        div()
            .id(id)
            .px_1()
            .py_1()
            .rounded_sm()
            .flex_shrink_0()
            .text_xs()
            .text_color(rgba(if active {
                theme::accent()
            } else {
                theme::muted()
            }))
            .when(active, |this| this.bg(rgba(theme::accent_bg_dim())))
            .cursor_pointer()
            .hover(|style| style.bg(rgba(theme::hover_strong())))
            .on_click(cx.listener(move |this, _event, _window, cx| {
                match option {
                    FindOption::Case => this.find.case_sensitive = !this.find.case_sensitive,
                    FindOption::Word => this.find.whole_word = !this.find.whole_word,
                    FindOption::Regex => this.find.regex = !this.find.regex,
                    FindOption::PreserveCase => this.find.preserve_case = !this.find.preserve_case,
                }
                this.refresh_find(cx);
            }))
            .child(label)
            .into_any_element()
    }

    fn find_nav_button(
        &self,
        id: &'static str,
        glyph: &'static str,
        forward: bool,
        enabled: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        div()
            .id(id)
            .px_1()
            .py_1()
            .rounded_sm()
            .flex_shrink_0()
            .text_xs()
            .text_color(rgba(if enabled {
                theme::text_secondary()
            } else {
                theme::disabled()
            }))
            .when(enabled, |this| {
                this.cursor_pointer()
                    .hover(|style| style.bg(rgba(theme::hover_strong())))
                    .on_click(cx.listener(move |this, _event, _window, cx| {
                        this.find_step(forward, cx);
                    }))
            })
            .child(glyph)
            .into_any_element()
    }

    fn render_find_bar(&self, cx: &mut Context<Self>) -> AnyElement {
        let total = self.find.matches.len();
        let current = self.find.index.map(|index| index + 1).unwrap_or(0);
        let query = self.find.query.read(cx).value().to_string();
        let count = if query.is_empty() {
            String::new()
        } else if total == 0 {
            self.tr("No results", "无结果").to_string()
        } else {
            format!("{current}/{total}")
        };
        let can_replace = total > 0;
        let replace_label = self.tr("Replace", "替换");
        let replace_all_label = self.tr("Replace All", "全部替换");

        let mut bar = div()
            .id("find-bar")
            .absolute()
            .top_2()
            .right_2()
            .w(px(360.0))
            .p_2()
            .rounded_md()
            .bg(rgba(theme::panel_alt()))
            .border_1()
            .border_color(rgba(theme::border_strong()))
            .flex()
            .flex_col()
            .gap_1()
            // The bar sits above the editor pane, which focuses the editor on
            // any click; keep clicks inside it here.
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|_this, _event, _window, cx| {
                    cx.stop_propagation();
                }),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_1()
                    .child(
                        div()
                            .id("find-expand")
                            .w(px(18.0))
                            .flex_shrink_0()
                            .text_xs()
                            .text_color(rgba(theme::muted()))
                            .cursor_pointer()
                            .hover(|style| style.text_color(rgba(theme::text())))
                            .on_click(cx.listener(|this, _event, _window, cx| {
                                this.find.replace_open = !this.find.replace_open;
                                cx.notify();
                            }))
                            .child(if self.find.replace_open { "▾" } else { "▸" }),
                    )
                    .child(div().flex_1().min_w(px(0.0)).child(self.find.query.clone()))
                    .child(self.find_option_button(
                        "find-case",
                        "Aa",
                        self.find.case_sensitive,
                        FindOption::Case,
                        cx,
                    ))
                    .child(self.find_option_button(
                        "find-word",
                        "ab",
                        self.find.whole_word,
                        FindOption::Word,
                        cx,
                    ))
                    .child(self.find_option_button(
                        "find-regex",
                        ".*",
                        self.find.regex,
                        FindOption::Regex,
                        cx,
                    ))
                    .child(self.find_option_button(
                        "find-preserve",
                        "AB",
                        self.find.preserve_case,
                        FindOption::PreserveCase,
                        cx,
                    ))
                    .child(
                        div()
                            .flex_shrink_0()
                            .text_xs()
                            .text_color(rgba(theme::muted()))
                            .child(count),
                    )
                    .child(self.find_nav_button("find-prev", "↑", false, total > 0, cx))
                    .child(self.find_nav_button("find-next", "↓", true, total > 0, cx))
                    .child(
                        div()
                            .id("find-close")
                            .px_1()
                            .flex_shrink_0()
                            .text_xs()
                            .text_color(rgba(theme::muted()))
                            .cursor_pointer()
                            .hover(|style| style.text_color(rgba(theme::text())))
                            .on_click(cx.listener(|this, _event, window, cx| {
                                this.close_find(window, cx);
                            }))
                            .child("×"),
                    ),
            );
        if self.find.replace_open {
            bar = bar.child(
                div()
                    .flex()
                    .items_center()
                    .gap_1()
                    .child(div().w(px(18.0)).flex_shrink_0())
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(0.0))
                            .child(self.find.replacement.clone()),
                    )
                    .child(self.find_text_button(
                        "find-replace-one",
                        replace_label,
                        can_replace,
                        false,
                        cx,
                    ))
                    .child(self.find_text_button(
                        "find-replace-all",
                        replace_all_label,
                        can_replace,
                        true,
                        cx,
                    )),
            );
        }
        bar.into_any_element()
    }

    fn find_text_button(
        &self,
        id: &'static str,
        label: String,
        enabled: bool,
        all: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        div()
            .id(id)
            .px_2()
            .py_1()
            .rounded_sm()
            .flex_shrink_0()
            .text_xs()
            .text_color(rgba(if enabled {
                theme::text_secondary()
            } else {
                theme::disabled()
            }))
            .when(enabled, |this| {
                this.cursor_pointer()
                    .hover(|style| style.bg(rgba(theme::hover_strong())))
                    .on_click(cx.listener(move |this, _event, _window, cx| {
                        if all {
                            this.replace_all(cx);
                        } else {
                            this.replace_current(cx);
                        }
                    }))
            })
            .child(label)
            .into_any_element()
    }

    /// Focus the text area and move the caret to the character under the
    /// pointer. Without this, typing after clicking a line would silently edit
    /// the previous caret position, which is usually somewhere off screen.
    fn editor_mouse_down(
        &mut self,
        event: &MouseDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        window.focus(&self.editor_focus);
        self.focus_editor_pending = false;
        let bounds = self.editor_scroll.bounds();
        let offset = self.editor_scroll.offset();
        let local_x = f32::from(event.position.x - bounds.origin.x) - f32::from(offset.x);
        let local_y = f32::from(event.position.y - bounds.origin.y) - f32::from(offset.y);
        let (line, column) = editor_line_column(local_x, local_y);
        let Some(file) = self.active_file() else {
            return;
        };
        if file.binary || file.read_only {
            return;
        }
        // Clicking a Quick Diff marker in the gutter opens the file's diff.
        let path = file.path.clone();
        let in_gutter = local_x < EDITOR_PADDING + EDITOR_GUTTER;
        let marked = self
            .quick_diff_marks
            .get(&path)
            .is_some_and(|marks| marks.iter().any(|mark| mark.line == line + 1));
        if in_gutter && marked && file.diff.is_none() {
            self.open_diff(&path, None, false, cx);
            return;
        }
        let target = NavPosition { path, line, column };
        self.remember_position(&target);
        if let Some(file) = self.active_file_mut() {
            file.cursor = line_column_offset(&file.text, line, column);
        }
        cx.notify();
    }

    /// Scroll the smallest amount that keeps the caret line visible.
    fn reveal_editor_cursor(&self) {
        if let Some(file) = self.active_file() {
            // Diff rows are hunk-aligned, not one child per file line, so the
            // normal line-index scroll would jump to an unrelated row.
            if file.diff.is_some() {
                return;
            }
            let (line, _) = file.cursor_line_column();
            self.editor_scroll.scroll_to_item(line);
        }
    }

    fn editor_key(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        // Key repeat arrives as consecutive key-down events marked `is_held`.
        // Dropping them would make holding Backspace/arrows a no-op; printable
        // repeats still fall through to WM_CHAR, so they are not doubled.
        if self.editor_ime_marked.is_some() {
            return;
        }
        let keystroke = &event.keystroke;
        let ctrl = keystroke.modifiers.control || keystroke.modifiers.platform;
        if ctrl && !event.is_held && keystroke.key.eq_ignore_ascii_case("s") {
            self.save_open_file(false, cx);
            cx.stop_propagation();
            return;
        }
        if self.active_file().is_some_and(|file| file.diff.is_some()) {
            let key = keystroke.key.to_ascii_lowercase();
            if key == "f7" {
                self.diff_nav(if keystroke.modifiers.shift { -1 } else { 1 }, cx);
                cx.stop_propagation();
                return;
            }
            if keystroke.modifiers.alt && (key == "down" || key == "up") {
                self.diff_nav(if key == "down" { 1 } else { -1 }, cx);
                cx.stop_propagation();
                return;
            }
        }
        if keystroke.key == "escape" {
            if self.editor_fullscreen {
                self.editor_fullscreen = false;
                self.focus_editor_pending = true;
                cx.notify();
            } else {
                self.close_open_file(cx);
            }
            cx.stop_propagation();
            return;
        }
        if ctrl && keystroke.key.eq_ignore_ascii_case("z") {
            if let Some(file) = self.active_file_mut() {
                if keystroke.modifiers.shift {
                    redo_edit(file);
                } else {
                    undo_edit(file);
                }
            }
            self.reveal_editor_cursor();
            cx.notify();
            self.schedule_autosave(cx);
            cx.stop_propagation();
            return;
        }
        if ctrl && keystroke.key.eq_ignore_ascii_case("y") {
            if let Some(file) = self.active_file_mut() {
                redo_edit(file);
            }
            self.reveal_editor_cursor();
            cx.notify();
            self.schedule_autosave(cx);
            cx.stop_propagation();
            return;
        }
        if ctrl {
            cx.stop_propagation();
            return;
        }
        let Some(file) = self.active_file_mut() else {
            return;
        };
        if file.binary || file.read_only {
            return;
        }
        match keystroke.key.as_str() {
            "left" => {
                if let Some((index, _)) = file.text[..file.cursor].char_indices().next_back() {
                    file.cursor = index;
                }
            }
            "right" => {
                if let Some(ch) = file.text[file.cursor..].chars().next() {
                    file.cursor += ch.len_utf8();
                }
            }
            "up" | "down" => {
                move_cursor_line(file, keystroke.key == "down");
            }
            "home" => {
                file.cursor = file.text[..file.cursor]
                    .rfind('\n')
                    .map(|index| index + 1)
                    .unwrap_or(0);
            }
            "end" => {
                file.cursor = file.text[file.cursor..]
                    .find('\n')
                    .map(|offset| file.cursor + offset)
                    .unwrap_or(file.text.len());
            }
            "backspace" => {
                if let Some((index, _)) = file.text[..file.cursor].char_indices().next_back() {
                    push_undo(file);
                    file.text.remove(index);
                    file.cursor = index;
                    file.version = file.version.wrapping_add(1);
                    file.tab_preview = false;
                }
            }
            "enter" => {
                push_undo(file);
                // The buffer is always LF; `write_file_encoded` restores the
                // file's CRLF/CR when saving.
                file.text.insert(file.cursor, '\n');
                file.cursor += 1;
                file.version = file.version.wrapping_add(1);
                file.tab_preview = false;
            }
            "tab" => {
                push_undo(file);
                file.text.insert_str(file.cursor, "  ");
                file.cursor += 2;
                file.version = file.version.wrapping_add(1);
                file.tab_preview = false;
            }
            _ => {
                // Don't consume printable keys: the platform translates them
                // into WM_CHAR, which reaches the input handler (and IME).
                return;
            }
        }
        file.error = None;
        cx.notify();
        self.reveal_editor_cursor();
        self.schedule_autosave(cx);
        let _ = window;
        cx.stop_propagation();
    }

    fn editor_replace_ime_range(
        &mut self,
        range: Range<usize>,
        text: &str,
        record_history: bool,
    ) -> Option<Range<usize>> {
        let file = self.active_file_mut()?;
        if file.binary || file.read_only {
            return None;
        }
        Some(replace_editor_text(file, range, text, record_history))
    }

    fn inline_edit_cell(&self, input: Entity<TextField>) -> AnyElement {
        div()
            .flex_1()
            .min_w(px(0.0))
            .child(input)
            .into_any_element()
    }

    fn build_file_rows(&self, remote: bool) -> Vec<FileListRow> {
        let mut rows = Vec::new();
        if !self.editors.is_empty() {
            rows.push(FileListRow::OpenEditorsHeader);
            if !self.open_editors_collapsed {
                for index in 0..self.editors.len() {
                    rows.push(FileListRow::OpenEditor { index });
                }
            }
        }

        let visible = self.explorer_for(remote).visible_rows();
        let ordered = Rc::new(
            visible
                .iter()
                .map(|row| row.path.clone())
                .collect::<Vec<_>>(),
        );
        let inline = self
            .inline_file_edit
            .as_ref()
            .filter(|edit| edit.remote == remote);
        let rename_path = inline.and_then(|edit| match &edit.action {
            InlineFileAction::Rename { path } => Some(path.as_str()),
            _ => None,
        });
        let new_edit = inline.filter(|edit| {
            matches!(
                edit.action,
                InlineFileAction::NewFile | InlineFileAction::NewDir
            )
        });
        let anchor = new_edit.and_then(|edit| edit.anchor.as_deref());
        let inline_row = |edit: &InlineFileEdit| FileListRow::InlineNew {
            parent: edit.parent.clone(),
            directory: matches!(edit.action, InlineFileAction::NewDir),
        };
        let mut inline_rendered = false;
        if let Some(edit) = new_edit
            && anchor.is_none()
        {
            rows.push(inline_row(edit));
            inline_rendered = true;
        }

        for row in visible {
            let editing = rename_path == Some(row.path.as_str());
            let explorer = self.explorer_for(remote);
            let custom_badge =
                explorer
                    .badge(&row.path, &row.name)
                    .map(|(label, color)| FileBadge {
                        label: label.to_string(),
                        color: color.unwrap_or(theme::accent()),
                        tooltip: None,
                    });
            rows.push(FileListRow::Tree {
                badge: custom_badge.or_else(|| self.git_badge(&row.path, row.kind.is_dir())),
                path: row.path.clone(),
                name: row.name,
                depth: row.depth,
                kind: row.kind,
                expanded: row.expanded,
                selected: row.selected,
                has_error: row.has_error,
                has_nested: row.has_nested,
                editing,
                ordered: ordered.clone(),
            });
            if let Some(edit) = new_edit
                && anchor == Some(row.path.as_str())
            {
                rows.push(inline_row(edit));
                inline_rendered = true;
            }
        }
        if let Some(edit) = new_edit
            && !inline_rendered
        {
            rows.push(inline_row(edit));
        }
        rows
    }

    fn file_list_view(&self, remote: bool, cx: &mut Context<Self>) -> AnyElement {
        let rows = Rc::new(self.build_file_rows(remote));
        let count = rows.len();
        let scroll = if remote {
            self.remote_tree_scroll.clone()
        } else {
            self.file_tree_scroll.clone()
        };
        let processor = cx.processor(move |this, range: Range<usize>, _window, cx| {
            let mut items = Vec::with_capacity(range.len());
            for index in range {
                if let Some(row) = rows.get(index) {
                    items.push(this.file_list_row_element(row, remote, cx));
                } else {
                    items.push(div().h(px(24.0)).into_any_element());
                }
            }
            items
        });
        div()
            .id(if remote {
                "remote-file-list-wrap"
            } else {
                "file-list-wrap"
            })
            .relative()
            .flex_1()
            .min_h(px(0.0))
            .child(
                uniform_list(
                    if remote {
                        "remote-file-list"
                    } else {
                        "file-list"
                    },
                    count,
                    processor,
                )
                .size_full()
                .track_scroll(scroll),
            )
            .into_any_element()
    }

    fn file_list_row_element(
        &self,
        row: &FileListRow,
        remote: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        match row {
            FileListRow::OpenEditorsHeader => self.open_editors_header_element(cx),
            FileListRow::OpenEditor { index } => self.open_editor_element(*index, cx),
            FileListRow::InlineNew { parent, directory } => {
                self.inline_new_element(parent, *directory, cx)
            }
            FileListRow::Tree {
                path,
                name,
                depth,
                kind,
                expanded,
                selected,
                has_error,
                has_nested,
                badge,
                editing,
                ordered,
            } => self.tree_row_element(
                path,
                name,
                *depth,
                *kind,
                *expanded,
                *selected,
                *has_error,
                *has_nested,
                badge.clone(),
                *editing,
                ordered.clone(),
                remote,
                cx,
            ),
        }
    }

    fn open_editors_header_element(&self, cx: &mut Context<Self>) -> AnyElement {
        let collapsed = self.open_editors_collapsed;
        div()
            .id("open-editors-header")
            .h(px(24.0))
            .px_2()
            .flex()
            .items_center()
            .gap_1()
            .cursor_pointer()
            .hover(|style| style.bg(rgba(theme::hover())))
            .on_click(cx.listener(|this, _event, _window, cx| {
                this.open_editors_collapsed = !this.open_editors_collapsed;
                cx.notify();
            }))
            .child(
                div()
                    .w(px(10.0))
                    .text_xs()
                    .text_color(rgba(theme::muted()))
                    .child(if collapsed { "▸" } else { "▾" }),
            )
            .child(
                div()
                    .flex_1()
                    .text_xs()
                    .text_color(rgba(theme::muted()))
                    .child(format!(
                        "{} ({})",
                        self.tr("OPEN EDITORS", "已打开"),
                        self.editors.len()
                    )),
            )
            .child(
                div()
                    .id("open-editors-save-all")
                    .px_1()
                    .text_xs()
                    .text_color(rgba(theme::muted()))
                    .cursor_pointer()
                    .hover(|style| style.text_color(rgba(theme::text())))
                    .on_click(cx.listener(|this, _event, _window, cx| {
                        cx.stop_propagation();
                        this.save_all_open_files(cx);
                    }))
                    .child(self.tr("save all", "全部保存")),
            )
            .child(
                div()
                    .id("open-editors-close-all")
                    .px_1()
                    .text_xs()
                    .text_color(rgba(theme::muted()))
                    .cursor_pointer()
                    .hover(|style| style.text_color(rgba(theme::text())))
                    .on_click(cx.listener(|this, _event, _window, cx| {
                        cx.stop_propagation();
                        this.close_all_open_files(cx);
                    }))
                    .child(self.tr("close all", "全部关闭")),
            )
            .into_any_element()
    }

    fn save_all_open_files(&mut self, cx: &mut Context<Self>) {
        for index in 0..self.editors.len() {
            let _ = self.save_file_at(index, false, cx);
        }
        self.refresh_diff_models(cx);
    }

    fn close_all_open_files(&mut self, cx: &mut Context<Self>) {
        while !self.editors.is_empty() {
            self.close_editor_at(self.editors.len() - 1, cx);
            // A failed save keeps the dirty tab; stop rather than looping.
            if !self.editors.is_empty() && self.editors[self.editors.len() - 1].dirty() {
                break;
            }
        }
        cx.notify();
    }

    fn open_editor_element(&self, index: usize, cx: &mut Context<Self>) -> AnyElement {
        let Some(editor) = self.editors.get(index) else {
            return div().h(px(24.0)).into_any_element();
        };
        let active = index == self.active_editor;
        let dirty = editor.dirty();
        let has_error = editor.error.is_some();
        let name = editor
            .path
            .rsplit('/')
            .next()
            .unwrap_or(editor.path.as_str())
            .to_string();
        let directory = parent_path(&editor.path);
        let index_for_click = index;
        let index_for_close = index;
        div()
            .id(SharedString::from(format!("open-editor-{index}")))
            .h(px(24.0))
            .px_2()
            .flex()
            .items_center()
            .gap_1()
            .cursor_pointer()
            .when(active, |this| this.bg(rgba(theme::selected())))
            .hover(|style| style.bg(rgba(theme::hover())))
            .on_click(cx.listener(move |this, _event, window, cx| {
                this.active_editor = index_for_click.min(this.editors.len().saturating_sub(1));
                this.focus_editor_pending = true;
                this.sync_git_timeline(cx, false);
                window.activate_window();
                cx.notify();
            }))
            .child(
                div()
                    .w(px(10.0))
                    .text_xs()
                    .text_color(rgba(if active {
                        theme::accent()
                    } else {
                        theme::dim()
                    }))
                    .child(if dirty { "●" } else { "·" }),
            )
            .when(has_error, |this| {
                this.child(
                    div()
                        .w(px(10.0))
                        .text_xs()
                        .text_color(rgba(theme::danger()))
                        .child("!"),
                )
            })
            .child(
                div()
                    .flex_1()
                    .min_w(px(0.0))
                    .truncate()
                    .text_sm()
                    .text_color(rgba(if active {
                        theme::text()
                    } else {
                        theme::text_secondary()
                    }))
                    .child(name),
            )
            .when(!directory.is_empty(), |this| {
                this.child(
                    div()
                        .max_w(px(80.0))
                        .flex_shrink_0()
                        .truncate()
                        .text_xs()
                        .text_color(rgba(theme::dim()))
                        .child(directory),
                )
            })
            .child(
                div()
                    .id(SharedString::from(format!("open-editor-close-{index}")))
                    .px_1()
                    .text_xs()
                    .text_color(rgba(theme::dim()))
                    .cursor_pointer()
                    .hover(|style| style.text_color(rgba(theme::danger())))
                    .on_click(cx.listener(move |this, _event, _window, cx| {
                        cx.stop_propagation();
                        this.close_editor_at(index_for_close, cx);
                    }))
                    .child("×"),
            )
            .into_any_element()
    }

    fn inline_new_element(
        &self,
        parent: &str,
        directory: bool,
        _cx: &mut Context<Self>,
    ) -> AnyElement {
        let Some(edit) = self.inline_file_edit.as_ref() else {
            return div().h(px(24.0)).into_any_element();
        };
        let depth = inline_parent_depth(parent);
        let icon = if directory { "▸" } else { "·" };
        div()
            .id("inline-new-file")
            .h(px(24.0))
            .pl(px(6.0 + depth as f32 * 12.0))
            .pr_2()
            .flex()
            .items_center()
            .gap_1()
            .child(
                div()
                    .w(px(12.0))
                    .text_xs()
                    .text_color(rgba(theme::muted()))
                    .child(icon),
            )
            .child(self.inline_edit_cell(edit.input.clone()))
            .into_any_element()
    }

    #[allow(clippy::too_many_arguments)]
    fn tree_row_element(
        &self,
        path: &str,
        name: &str,
        depth: usize,
        kind: ExplorerKind,
        expanded: bool,
        selected: bool,
        has_error: bool,
        has_nested: bool,
        badge: Option<FileBadge>,
        editing: bool,
        ordered: Rc<Vec<String>>,
        remote: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let path = path.to_string();
        let path_for_menu = path.clone();
        let nested_path = path.clone();
        let select_path = path.clone();
        let ordered_for_click = ordered;
        let name = name.to_string();
        let is_dir = kind.is_dir();
        let icon = if is_dir || has_nested {
            if expanded { "▾" } else { "▸" }
        } else {
            "·"
        };
        let editing_input = editing
            .then(|| {
                self.inline_file_edit
                    .as_ref()
                    .filter(|edit| edit.remote == remote)
                    .map(|edit| edit.input.clone())
            })
            .flatten();
        let name_cell = match editing_input {
            Some(input) => self.inline_edit_cell(input),
            None => div()
                .flex_1()
                .overflow_hidden()
                .text_sm()
                .text_color(rgba(theme::text_secondary()))
                .child(name)
                .into_any_element(),
        };
        let drag_paths = if selected {
            self.explorer_for(remote).selected_paths()
        } else {
            vec![path.clone()]
        };
        let drag_label = if drag_paths.len() == 1 {
            path.rsplit('/').next().unwrap_or(&path).to_string()
        } else {
            format!("{} {}", drag_paths.len(), self.tr("items", "项"))
        };
        let drag_root = if remote {
            self.remote_tree.root.clone().unwrap_or_default()
        } else {
            self.fs
                .as_ref()
                .map(|fs| fs.root().to_string_lossy().into_owned())
                .unwrap_or_default()
        };
        let file_drag = FileDrag {
            remote,
            root: drag_root,
            paths: drag_paths,
            label: drag_label,
        };
        let drop_view = cx.entity().downgrade();
        let drop_target = path.clone();
        let row_id = if remote {
            format!("remote-file-{}", path)
        } else {
            format!("file-{}", path)
        };
        let nested_row_id = format!("{row_id}-nested");
        let badge_id = format!("{row_id}-badge");
        let badge_element: Option<AnyElement> = badge.as_ref().map(|badge| {
            let lines: Vec<String> = badge
                .tooltip
                .as_ref()
                .map(|text| text.lines().map(str::to_string).collect())
                .unwrap_or_default();
            let element = div()
                .id(SharedString::from(badge_id))
                .w(px(10.0))
                .text_xs()
                .text_color(rgba(badge.color))
                .child(badge.label.clone());
            if lines.is_empty() {
                element.into_any_element()
            } else {
                element
                    .tooltip(move |_window, cx| {
                        let lines = lines.clone();
                        cx.new(|_| TextTooltip { lines }).into()
                    })
                    .into_any_element()
            }
        });
        div()
            .id(SharedString::from(row_id))
            .h(px(24.0))
            .pl(px(6.0 + depth as f32 * 12.0))
            .pr_2()
            .flex()
            .items_center()
            .gap_1()
            .cursor_pointer()
            .when(selected, |this| this.bg(rgba(theme::selected())))
            .hover(|style| style.bg(rgba(theme::hover())))
            .when(!editing, |this| {
                this.on_drag(file_drag, |drag, _, _, cx| {
                    cx.new(|_| FileDragGhost {
                        label: drag.label.clone(),
                    })
                })
                .on_drop::<FileDrag>(move |drag, window, cx| {
                    let copy = window.modifiers().control || window.modifiers().platform;
                    let _ = drop_view.update(cx, |this, cx| {
                        this.handle_file_drop(
                            drag.clone(),
                            Some(drop_target.clone()),
                            remote,
                            copy,
                            cx,
                        )
                    });
                })
            })
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(move |this, event: &MouseDownEvent, window, cx| {
                    cx.stop_propagation();
                    if this.inline_file_edit.is_some() {
                        return;
                    }
                    window.focus(&this.files_focus);
                    if !this.explorer_for(remote).is_selected(&path_for_menu) {
                        this.explorer_mut(remote).select_only(&path_for_menu);
                    }
                    this.open_context_menu(
                        ContextMenuTarget::Files {
                            remote,
                            target: Some(path_for_menu.clone()),
                        },
                        f32::from(event.position.x),
                        f32::from(event.position.y),
                        window,
                        cx,
                    );
                }),
            )
            .on_click(cx.listener(move |this, event: &ClickEvent, window, cx| {
                if this.inline_file_edit.is_some() {
                    if editing {
                        return;
                    }
                    this.commit_inline_file_edit(window, cx);
                    if this.inline_file_edit.is_some() {
                        return;
                    }
                }
                window.focus(&this.files_focus);
                let (ctrl, shift) = match event {
                    ClickEvent::Mouse(event) => (
                        event.down.modifiers.control || event.down.modifiers.platform,
                        event.down.modifiers.shift,
                    ),
                    ClickEvent::Keyboard(_) => (false, false),
                };
                if shift {
                    let anchor = this
                        .explorer_for(remote)
                        .anchor_path()
                        .map(str::to_string)
                        .unwrap_or_else(|| select_path.clone());
                    this.explorer_mut(remote).select_range(
                        ordered_for_click.as_slice(),
                        &anchor,
                        &select_path,
                    );
                } else if ctrl {
                    this.explorer_mut(remote).toggle_selection(&select_path);
                } else {
                    this.explorer_mut(remote).select_only(&select_path);
                    if is_dir {
                        if remote {
                            this.toggle_remote_dir(&select_path, cx);
                        } else {
                            this.toggle_dir(&select_path);
                        }
                    } else if remote {
                        this.open_remote_path(&select_path, window, cx);
                    } else {
                        this.open_path(&select_path, window, cx);
                    }
                }
                cx.notify();
            }))
            .child({
                let icon_element = div()
                    .w(px(12.0))
                    .text_xs()
                    .text_color(rgba(if is_dir || has_nested {
                        theme::muted()
                    } else {
                        theme::dim()
                    }))
                    .child(icon);
                if has_nested && !is_dir {
                    icon_element
                        .id(SharedString::from(nested_row_id))
                        .cursor_pointer()
                        .on_click(cx.listener(move |this, _event, _window, cx| {
                            cx.stop_propagation();
                            this.toggle_nested_row(&nested_path, remote);
                            cx.notify();
                        }))
                        .into_any_element()
                } else {
                    icon_element.into_any_element()
                }
            })
            .when_some(badge_element, |this, badge| this.child(badge))
            .when(has_error, |this| {
                this.child(
                    div()
                        .w(px(10.0))
                        .text_xs()
                        .text_color(rgba(theme::danger()))
                        .child("!"),
                )
            })
            .child(name_cell)
            .into_any_element()
    }

    /// The Git decoration for one FILES row. Directories aggregate every
    /// descendant: the worst status wins, the color is dimmed to show that it
    /// is inherited, and the tooltip lists the status breakdown.
    fn git_badge(&self, path: &str, is_dir: bool) -> Option<FileBadge> {
        let status = self.git_status.as_ref()?;
        if let Some(file) = status.files.iter().find(|file| file.path == path) {
            return Some(self.file_badge(file));
        }
        if !is_dir {
            return None;
        }
        let file = git_directory_badge(&status.files, path)?;
        let prefix = format!("{path}/");
        let mut counts: Vec<(&str, usize)> = Vec::new();
        for entry in status
            .files
            .iter()
            .filter(|entry| entry.path.starts_with(&prefix))
        {
            match counts.iter_mut().find(|(label, _)| *label == entry.label) {
                Some((_, count)) => *count += 1,
                None => counts.push((entry.label.as_str(), 1)),
            }
        }
        counts.sort_by_key(|(label, _)| git_label_rank(label));
        let breakdown = counts
            .iter()
            .map(|(label, count)| format!("{count} {}", self.git_status_name(label).to_lowercase()))
            .collect::<Vec<_>>()
            .join(" · ");
        Some(FileBadge {
            label: file.label.clone(),
            // Dimmed toward the panel so an aggregated directory status reads as
            // inherited rather than tracked for the directory itself.
            color: theme::blend(git_label_color(&file.label), theme::panel(), 0.35),
            tooltip: Some(breakdown),
        })
    }

    /// A file-level decoration with a tooltip describing the exact status.
    fn file_badge(&self, file: &GitFile) -> FileBadge {
        let mut tooltip = self.git_status_name(&file.label);
        let qualifier = self.git_status_qualifier(file);
        if !qualifier.is_empty() {
            tooltip.push_str(" · ");
            tooltip.push_str(&qualifier);
        }
        if let Some(original) = &file.orig_path {
            tooltip.push('\n');
            tooltip.push_str(&self.tr("from", "来自"));
            tooltip.push(' ');
            tooltip.push_str(original);
        }
        tooltip.push('\n');
        tooltip.push_str(&file.path);
        FileBadge {
            label: file.label.clone(),
            color: git_label_color(&file.label),
            tooltip: Some(tooltip),
        }
    }

    fn git_status_name(&self, label: &str) -> String {
        match label {
            "!" => self.tr("Conflict", "冲突"),
            "D" => self.tr("Deleted", "已删除"),
            "M" => self.tr("Modified", "已修改"),
            "T" => self.tr("Type changed", "类型变更"),
            "R" => self.tr("Renamed", "已重命名"),
            "C" => self.tr("Copied", "已复制"),
            "A" => self.tr("Added", "已添加"),
            "U" => self.tr("Untracked", "未跟踪"),
            "I" => self.tr("Ignored", "已忽略"),
            _ => self.tr("Changed", "已更改"),
        }
    }

    fn git_status_qualifier(&self, file: &GitFile) -> String {
        // Untracked and conflicted resources have no meaningful index/worktree
        // split, so only report the qualifier when it adds information.
        if matches!(file.label.as_str(), "U" | "I" | "!") {
            return String::new();
        }
        match (file.staged, file.unstaged) {
            (true, true) => self.tr("staged + unstaged", "已暂存 + 未暂存"),
            (true, false) => self.tr("staged", "已暂存"),
            (false, true) => self.tr("unstaged", "未暂存"),
            (false, false) => String::new(),
        }
    }

    fn render_remote_files(&self, cx: &mut Context<Self>) -> AnyElement {
        let Some(fs) = self.active_remote() else {
            return div()
                .flex_1()
                .p_3()
                .text_xs()
                .text_color(rgba(theme::muted()))
                .child(self.tr("remote workspace is connecting…", "远程工作区连接中…"))
                .into_any_element();
        };
        let root = fs.root().to_string();
        div()
            .flex_1()
            .overflow_hidden()
            .flex()
            .flex_col()
            .child(
                div()
                    .px_2()
                    .py_1()
                    .flex()
                    .items_center()
                    .gap_2()
                    .border_b_1()
                    .border_color(rgba(theme::border()))
                    .on_mouse_down(
                        MouseButton::Right,
                        cx.listener(|this, event: &MouseDownEvent, window, cx| {
                            cx.stop_propagation();
                            this.open_context_menu(
                                ContextMenuTarget::Files {
                                    remote: true,
                                    target: None,
                                },
                                f32::from(event.position.x),
                                f32::from(event.position.y),
                                window,
                                cx,
                            );
                        }),
                    )
                    .on_drop::<FileDrag>({
                        let view = cx.entity().downgrade();
                        move |drag, window, cx| {
                            let copy = window.modifiers().control || window.modifiers().platform;
                            let _ = view.update(cx, |this, cx| {
                                this.handle_file_drop(drag.clone(), None, true, copy, cx)
                            });
                        }
                    })
                    .child(
                        div()
                            .flex_1()
                            .overflow_hidden()
                            .text_xs()
                            .text_color(rgba(theme::info()))
                            .child(format!("REMOTE {root}")),
                    ),
            )
            .child(
                div()
                    .flex_1()
                    .overflow_hidden()
                    .flex()
                    .flex_col()
                    .track_focus(&self.files_focus)
                    .on_mouse_down(
                        MouseButton::Right,
                        cx.listener(|this, event: &MouseDownEvent, window, cx| {
                            cx.stop_propagation();
                            this.open_context_menu(
                                ContextMenuTarget::Files {
                                    remote: true,
                                    target: None,
                                },
                                f32::from(event.position.x),
                                f32::from(event.position.y),
                                window,
                                cx,
                            );
                        }),
                    )
                    .child(self.tree_filter_bar(cx))
                    .child(self.file_list_view(true, cx))
                    .when(self.remote_tree.loading, |this| {
                        this.child(
                            div()
                                .p_2()
                                .text_xs()
                                .text_color(rgba(theme::muted()))
                                .child(self.tr("loading…", "加载中…")),
                        )
                    })
                    .when(self.remote_tree.error.is_some(), |this| {
                        this.child(
                            div()
                                .p_2()
                                .text_xs()
                                .text_color(rgba(theme::danger()))
                                .child(self.remote_tree.error.clone().unwrap_or_default()),
                        )
                    }),
            )
            .into_any_element()
    }

    fn tree_filter_bar(&self, cx: &mut Context<Self>) -> AnyElement {
        let sort_label = match self.settings.explorer.sort_order {
            ExplorerSortOrder::Default => "A-Z",
            ExplorerSortOrder::Mixed => "Mix",
            ExplorerSortOrder::FilesFirst => "File",
            ExplorerSortOrder::Type => "Ext",
            ExplorerSortOrder::Modified => "Time",
        };
        div()
            .px_2()
            .pb_1()
            .flex()
            .items_center()
            .gap_1()
            .child(
                div()
                    .flex_1()
                    .min_w(px(0.0))
                    .child(self.tree_filter.clone()),
            )
            .child(
                div()
                    .id("tree-sort")
                    .px_1()
                    .rounded_sm()
                    .text_xs()
                    .text_color(rgba(theme::muted()))
                    .cursor_pointer()
                    .hover(|style| style.text_color(rgba(theme::text())))
                    .on_click(cx.listener(|this, _event, _window, cx| {
                        this.cycle_explorer_sort(cx);
                    }))
                    .child(sort_label),
            )
            .child(
                div()
                    .id("tree-hidden")
                    .px_1()
                    .rounded_sm()
                    .text_xs()
                    .text_color(rgba(if self.settings.explorer.show_hidden {
                        theme::accent()
                    } else {
                        theme::muted()
                    }))
                    .cursor_pointer()
                    .hover(|style| style.text_color(rgba(theme::text())))
                    .on_click(cx.listener(|this, _event, _window, cx| {
                        this.toggle_show_hidden(cx);
                    }))
                    .child(".·"),
            )
            .into_any_element()
    }

    fn file_search_control(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let toggle = |id: &'static str,
                      label: &'static str,
                      active: bool,
                      action: fn(&mut Self, &mut Window, &mut Context<Self>)| {
            div()
                .id(id)
                .w(px(22.0))
                .h(px(22.0))
                .rounded_sm()
                .flex()
                .items_center()
                .justify_center()
                .text_xs()
                .cursor_pointer()
                .when(active, |this| {
                    this.bg(rgba(theme::accent_bg()))
                        .text_color(rgba(theme::accent()))
                        .border_1()
                        .border_color(rgba(theme::accent_border()))
                })
                .when(!active, |this| {
                    this.text_color(rgba(theme::muted()))
                        .hover(|style| style.bg(rgba(theme::hover())))
                })
                .on_click(cx.listener(move |this, _event, window, cx| action(this, window, cx)))
                .child(label)
        };
        div()
            .flex_1()
            .min_w(px(0.0))
            .flex()
            .items_center()
            .gap_1()
            .child(
                div()
                    .flex_1()
                    .min_w(px(0.0))
                    .child(self.file_search.input.clone()),
            )
            .child(toggle(
                "search-case",
                "Aa",
                self.file_search.case_sensitive,
                |this, _window, cx| {
                    this.file_search.case_sensitive = !this.file_search.case_sensitive;
                    this.rerun_file_search(cx);
                },
            ))
            .child(toggle(
                "search-word",
                "W",
                self.file_search.whole_word,
                |this, _window, cx| {
                    this.file_search.whole_word = !this.file_search.whole_word;
                    this.rerun_file_search(cx);
                },
            ))
            .child(toggle(
                "search-regex",
                ".*",
                self.file_search.regex,
                |this, _window, cx| {
                    this.file_search.regex = !this.file_search.regex;
                    this.rerun_file_search(cx);
                },
            ))
            .child(toggle(
                "search-replace",
                "⇄",
                self.file_search.replace_open,
                |this, window, cx| {
                    this.file_search.replace_open = !this.file_search.replace_open;
                    if this.file_search.replace_open {
                        this.file_search.replace.read(cx).focus(window);
                    }
                    cx.notify();
                },
            ))
    }

    fn render_file_search(&self, cx: &mut Context<Self>) -> AnyElement {
        let mut rows = Vec::new();
        for (index, hit) in self.file_search.results.iter().enumerate() {
            let selected = index == self.file_search.index;
            let (primary, secondary) = match hit {
                FileSearchHit::File { path, name } => {
                    let parent = path
                        .rsplit_once('/')
                        .map(|(parent, _)| parent)
                        .unwrap_or("");
                    (name.clone(), parent.to_string())
                }
                FileSearchHit::Content {
                    path,
                    line,
                    preview,
                    ..
                } => (format!("{path}:{line}"), preview.clone()),
            };
            rows.push(
                div()
                    .id(SharedString::from(format!("file-search-result-{index}")))
                    .px_2()
                    .py_1()
                    .rounded_md()
                    .flex()
                    .flex_col()
                    .gap_0p5()
                    .cursor_pointer()
                    .when(selected, |this| this.bg(rgba(theme::selected())))
                    .hover(|style| style.bg(rgba(theme::hover())))
                    .on_click(cx.listener(move |this, _event, window, cx| {
                        this.open_file_search_hit(index, window, cx);
                    }))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_1()
                            .child(
                                div()
                                    .w(px(10.0))
                                    .flex_shrink_0()
                                    .text_xs()
                                    .text_color(rgba(theme::dim()))
                                    .child("·"),
                            )
                            .child(
                                div()
                                    .flex_1()
                                    .min_w(px(0.0))
                                    .truncate()
                                    .text_sm()
                                    .text_color(rgba(if selected {
                                        theme::text()
                                    } else {
                                        theme::text_secondary()
                                    }))
                                    .child(primary),
                            ),
                    )
                    .child(
                        div()
                            .pl(px(14.0))
                            .truncate()
                            .text_xs()
                            .text_color(rgba(theme::dim()))
                            .child(secondary),
                    )
                    .into_any_element(),
            );
        }

        let mut summary = if self.file_search.busy {
            self.tr("searching…", "搜索中…")
        } else {
            format!(
                "{} {}",
                self.file_search.results.len(),
                self.tr("results", "个结果")
            )
        };
        if self.file_search.timed_out {
            summary.push_str(" · ");
            summary.push_str(&self.tr("timed out", "已超时"));
        }
        if self.file_search.truncated {
            summary.push_str(" · ");
            summary.push_str(&self.tr("partial results", "结果已截断"));
        }

        div()
            .flex_1()
            .overflow_hidden()
            .flex()
            .flex_col()
            .child(
                div()
                    .px_2()
                    .py_1()
                    .text_xs()
                    .text_color(rgba(theme::dim()))
                    .child(summary),
            )
            .when(self.file_search.replace_open, |this| {
                this.child(
                    div()
                        .px_2()
                        .pb_1()
                        .flex()
                        .items_center()
                        .gap_1()
                        .child(
                            div()
                                .flex_1()
                                .min_w(px(0.0))
                                .child(self.file_search.replace.clone()),
                        )
                        .child(
                            div()
                                .id("search-replace-one")
                                .px_2()
                                .py_2()
                                .rounded_md()
                                .bg(rgba(theme::input_bg()))
                                .border_1()
                                .border_color(rgba(theme::border_strong()))
                                .text_xs()
                                .text_color(rgba(theme::text_secondary()))
                                .cursor_pointer()
                                .on_click(cx.listener(|this, _event, _window, cx| {
                                    this.replace_selected_file_search_hit(cx);
                                }))
                                .child(self.tr("Replace", "替换")),
                        )
                        .child(
                            div()
                                .id("search-replace-all")
                                .px_2()
                                .py_2()
                                .rounded_md()
                                .bg(rgba(theme::accent_bg()))
                                .border_1()
                                .border_color(rgba(theme::accent_border()))
                                .text_xs()
                                .text_color(rgba(theme::accent()))
                                .cursor_pointer()
                                .on_click(cx.listener(|this, _event, _window, cx| {
                                    this.replace_all_file_search(cx);
                                }))
                                .child(self.tr("Replace All", "全部替换")),
                        ),
                )
            })
            .when_some(self.file_search.notice.clone(), |this, notice| {
                this.child(
                    div()
                        .px_2()
                        .pb_1()
                        .text_xs()
                        .text_color(rgba(theme::info()))
                        .child(notice),
                )
            })
            .when(self.file_search.error.is_some(), |this| {
                this.child(
                    div()
                        .mx_2()
                        .mb_1()
                        .text_xs()
                        .text_color(rgba(theme::danger()))
                        .child(self.file_search.error.clone().unwrap_or_default()),
                )
            })
            .child(
                div()
                    .id("file-search-scroll")
                    .flex_1()
                    .min_h(px(0.0))
                    .overflow_y_scroll()
                    .flex()
                    .flex_col()
                    .children(rows)
                    .when(
                        !self.file_search.busy
                            && self.file_search.results.is_empty()
                            && self.file_search.error.is_none(),
                        |this| {
                            this.child(
                                div()
                                    .p_3()
                                    .text_xs()
                                    .text_color(rgba(theme::faint()))
                                    .child(self.tr(
                                        "no matching files or content",
                                        "没有匹配的文件或内容",
                                    )),
                            )
                        },
                    ),
            )
            .into_any_element()
    }

    /// The dedicated SEARCH view: options, include/exclude, grouped results
    /// and Replace with a one-step undo.
    fn render_search(&self, cx: &mut Context<Self>) -> AnyElement {
        let toggle = |id: &'static str,
                      label: &'static str,
                      active: bool,
                      action: fn(&mut Self, &mut Window, &mut Context<Self>)| {
            div()
                .id(id)
                .w(px(22.0))
                .h(px(22.0))
                .rounded_sm()
                .flex()
                .items_center()
                .justify_center()
                .text_xs()
                .flex_shrink_0()
                .cursor_pointer()
                .when(active, |this| {
                    this.bg(rgba(theme::accent_bg()))
                        .text_color(rgba(theme::accent()))
                        .border_1()
                        .border_color(rgba(theme::accent_border()))
                })
                .when(!active, |this| {
                    this.text_color(rgba(theme::muted()))
                        .hover(|style| style.bg(rgba(theme::hover())))
                })
                .on_click(cx.listener(move |this, _event, window, cx| action(this, window, cx)))
                .child(label)
        };

        let mut groups: Vec<(String, Vec<usize>)> = Vec::new();
        let mut content_hits = 0usize;
        for (index, hit) in self.file_search.results.iter().enumerate() {
            if matches!(hit, FileSearchHit::Content { .. }) {
                content_hits += 1;
            }
            let path = hit.path().to_string();
            match groups.iter_mut().find(|(group, _)| *group == path) {
                Some((_, indices)) => indices.push(index),
                None => groups.push((path, vec![index])),
            }
        }

        let mut rows: Vec<AnyElement> = Vec::new();
        for (path, indices) in &groups {
            let collapsed = self.file_search.collapsed_files.contains(path);
            let path_for_click = path.clone();
            rows.push(
                div()
                    .id(SharedString::from(format!("search-group-{path}")))
                    .px_2()
                    .py_1()
                    .flex()
                    .items_center()
                    .gap_1()
                    .cursor_pointer()
                    .hover(|style| style.bg(rgba(theme::hover())))
                    .on_click(cx.listener(move |this, _event, _window, cx| {
                        if !this.file_search.collapsed_files.remove(&path_for_click) {
                            this.file_search
                                .collapsed_files
                                .insert(path_for_click.clone());
                        }
                        cx.notify();
                    }))
                    .child(
                        div()
                            .w(px(12.0))
                            .text_xs()
                            .text_color(rgba(theme::muted()))
                            .child(if collapsed { "▸" } else { "▾" }),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(0.0))
                            .truncate()
                            .text_xs()
                            .text_color(rgba(theme::text()))
                            .child(path.clone()),
                    )
                    .child(
                        div()
                            .text_xs()
                            .text_color(rgba(theme::faint()))
                            .child(indices.len().to_string()),
                    )
                    .into_any_element(),
            );
            if collapsed {
                continue;
            }
            for &index in indices {
                let Some(hit) = self.file_search.results.get(index) else {
                    continue;
                };
                let selected = index == self.file_search.index;
                let row = match hit {
                    FileSearchHit::File { name, .. } => div()
                        .id(SharedString::from(format!("search-hit-{index}")))
                        .pl(px(24.0))
                        .pr_2()
                        .py_1()
                        .flex()
                        .items_center()
                        .gap_1()
                        .cursor_pointer()
                        .when(selected, |this| this.bg(rgba(theme::selected())))
                        .hover(|style| style.bg(rgba(theme::hover())))
                        .on_click(cx.listener(move |this, _event, window, cx| {
                            this.file_search.index = index;
                            this.open_file_search_hit(index, window, cx);
                        }))
                        .child(
                            div()
                                .flex_1()
                                .truncate()
                                .text_xs()
                                .text_color(rgba(theme::text_secondary()))
                                .child(format!("▤ {name}")),
                        )
                        .into_any_element(),
                    FileSearchHit::Content {
                        line,
                        preview,
                        context_before,
                        context_after,
                        ..
                    } => {
                        let mut block = div()
                            .id(SharedString::from(format!("search-hit-{index}")))
                            .pl(px(24.0))
                            .pr_2()
                            .py_0p5()
                            .flex()
                            .flex_col()
                            .cursor_pointer()
                            .when(selected, |this| this.bg(rgba(theme::selected())))
                            .hover(|style| style.bg(rgba(theme::hover())))
                            .on_click(cx.listener(move |this, _event, window, cx| {
                                this.file_search.index = index;
                                this.open_file_search_hit(index, window, cx);
                            }));
                        for context in context_before {
                            block = block.child(
                                div()
                                    .truncate()
                                    .text_xs()
                                    .text_color(rgba(theme::faint()))
                                    .child(context.clone()),
                            );
                        }
                        block = block.child(
                            div()
                                .flex()
                                .items_center()
                                .gap_1()
                                .child(
                                    div()
                                        .w(px(36.0))
                                        .flex_shrink_0()
                                        .text_right()
                                        .text_xs()
                                        .text_color(rgba(theme::faint()))
                                        .child(line.to_string()),
                                )
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w(px(0.0))
                                        .truncate()
                                        .text_xs()
                                        .text_color(rgba(if selected {
                                            theme::text()
                                        } else {
                                            theme::text_secondary()
                                        }))
                                        .child(preview.clone()),
                                ),
                        );
                        for context in context_after {
                            block = block.child(
                                div()
                                    .truncate()
                                    .text_xs()
                                    .text_color(rgba(theme::faint()))
                                    .child(context.clone()),
                            );
                        }
                        block.into_any_element()
                    }
                };
                rows.push(row);
            }
        }

        let mut summary = if self.file_search.busy {
            self.tr("searching…", "搜索中…")
        } else {
            format!(
                "{} {} · {} {}",
                content_hits,
                self.tr("results", "个结果"),
                groups.len(),
                self.tr("files", "个文件")
            )
        };
        if self.file_search.timed_out {
            summary.push_str(" · ");
            summary.push_str(&self.tr("timed out", "已超时"));
        }
        if self.file_search.truncated {
            summary.push_str(" · ");
            summary.push_str(&self.tr("partial results", "结果已截断"));
        }

        let mut history_rows = Vec::new();
        for query in &self.file_search.history {
            let value = query.clone();
            history_rows.push(
                div()
                    .id(SharedString::from(format!("search-history-{query}")))
                    .px_2()
                    .py_1()
                    .text_xs()
                    .text_color(rgba(theme::text_secondary()))
                    .cursor_pointer()
                    .hover(|style| style.bg(rgba(theme::hover())))
                    .on_click(cx.listener(move |this, _event, _window, cx| {
                        this.file_search
                            .input
                            .update(cx, |input, cx| input.set_value(value.clone(), cx));
                        this.file_search.history_open = false;
                        this.rerun_file_search(cx);
                    }))
                    .child(query.clone())
                    .into_any_element(),
            );
        }

        div()
            .flex_1()
            .overflow_hidden()
            .flex()
            .flex_col()
            .child(
                div()
                    .px_2()
                    .pt_1()
                    .flex()
                    .items_center()
                    .gap_1()
                    .child(
                        div()
                            .id("search-history-toggle")
                            .w(px(16.0))
                            .flex_shrink_0()
                            .text_xs()
                            .text_color(rgba(theme::muted()))
                            .cursor_pointer()
                            .on_click(cx.listener(|this, _event, _window, cx| {
                                this.file_search.history_open = !this.file_search.history_open;
                                cx.notify();
                            }))
                            .child(if self.file_search.history_open {
                                "▾"
                            } else {
                                "▸"
                            }),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(0.0))
                            .child(self.file_search.input.clone()),
                    )
                    .child(toggle(
                        "search-view-case",
                        "Aa",
                        self.file_search.case_sensitive,
                        |this, _window, cx| {
                            this.file_search.case_sensitive = !this.file_search.case_sensitive;
                            this.rerun_file_search(cx);
                        },
                    ))
                    .child(toggle(
                        "search-view-word",
                        "ab",
                        self.file_search.whole_word,
                        |this, _window, cx| {
                            this.file_search.whole_word = !this.file_search.whole_word;
                            this.rerun_file_search(cx);
                        },
                    ))
                    .child(toggle(
                        "search-view-regex",
                        ".*",
                        self.file_search.regex,
                        |this, _window, cx| {
                            this.file_search.regex = !this.file_search.regex;
                            this.rerun_file_search(cx);
                        },
                    ))
                    .child(toggle(
                        "search-view-preserve",
                        "AB",
                        self.file_search.preserve_case,
                        |this, _window, cx| {
                            this.file_search.preserve_case = !this.file_search.preserve_case;
                            cx.notify();
                        },
                    ))
                    .child(toggle(
                        "search-view-replace",
                        "⇄",
                        self.file_search.replace_open,
                        |this, window, cx| {
                            this.file_search.replace_open = !this.file_search.replace_open;
                            if this.file_search.replace_open {
                                this.file_search.replace.read(cx).focus(window);
                            }
                            cx.notify();
                        },
                    ))
                    .child(toggle(
                        "search-view-options",
                        "⋯",
                        self.file_search.options_open,
                        |this, _window, cx| {
                            this.file_search.options_open = !this.file_search.options_open;
                            cx.notify();
                        },
                    )),
            )
            .when(self.file_search.history_open, |this| {
                this.child(
                    div()
                        .id("search-history")
                        .mx_2()
                        .max_h(px(160.0))
                        .overflow_y_scroll()
                        .rounded_sm()
                        .border_1()
                        .border_color(rgba(theme::border()))
                        .bg(rgba(theme::panel_alt()))
                        .children(history_rows),
                )
            })
            .when(self.file_search.options_open, |this| {
                this.child(
                    div()
                        .px_2()
                        .pt_1()
                        .flex()
                        .flex_col()
                        .gap_1()
                        .child(self.file_search.include.clone())
                        .child(self.file_search.exclude.clone())
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap_2()
                                .child(
                                    div()
                                        .id("search-multiline")
                                        .text_xs()
                                        .text_color(rgba(if self.file_search.multiline {
                                            theme::accent()
                                        } else {
                                            theme::muted()
                                        }))
                                        .cursor_pointer()
                                        .on_click(cx.listener(|this, _event, _window, cx| {
                                            this.file_search.multiline =
                                                !this.file_search.multiline;
                                            this.rerun_file_search(cx);
                                        }))
                                        .child(self.tr("multiline", "多行")),
                                )
                                .child(
                                    div()
                                        .id("search-context-less")
                                        .px_1()
                                        .text_xs()
                                        .text_color(rgba(theme::muted()))
                                        .cursor_pointer()
                                        .on_click(cx.listener(|this, _event, _window, cx| {
                                            this.adjust_search_context(-1, cx);
                                        }))
                                        .child("−"),
                                )
                                .child(div().text_xs().text_color(rgba(theme::faint())).child(
                                    format!(
                                        "{} {}",
                                        self.tr("context", "上下文"),
                                        self.file_search.context_lines
                                    ),
                                ))
                                .child(
                                    div()
                                        .id("search-context-more")
                                        .px_1()
                                        .text_xs()
                                        .text_color(rgba(theme::muted()))
                                        .cursor_pointer()
                                        .on_click(cx.listener(|this, _event, _window, cx| {
                                            this.adjust_search_context(1, cx);
                                        }))
                                        .child("+"),
                                )
                                .child(
                                    div()
                                        .id("search-max")
                                        .px_1()
                                        .text_xs()
                                        .text_color(rgba(theme::muted()))
                                        .cursor_pointer()
                                        .on_click(cx.listener(|this, _event, _window, cx| {
                                            this.cycle_search_max(cx);
                                        }))
                                        .child(if self.file_search.max_results == 0 {
                                            "max ∞".to_string()
                                        } else {
                                            format!("max {}", self.file_search.max_results)
                                        }),
                                ),
                        ),
                )
            })
            .when(self.file_search.replace_open, |this| {
                this.child(
                    div()
                        .px_2()
                        .pt_1()
                        .flex()
                        .items_center()
                        .gap_1()
                        .child(
                            div()
                                .flex_1()
                                .min_w(px(0.0))
                                .child(self.file_search.replace.clone()),
                        )
                        .child(
                            div()
                                .id("search-view-replace-one")
                                .px_2()
                                .py_1()
                                .rounded_md()
                                .bg(rgba(theme::input_bg()))
                                .border_1()
                                .border_color(rgba(theme::border_strong()))
                                .text_xs()
                                .text_color(rgba(theme::text_secondary()))
                                .cursor_pointer()
                                .on_click(cx.listener(|this, _event, _window, cx| {
                                    this.replace_selected_file_search_hit(cx);
                                }))
                                .child(self.tr("Replace", "替换")),
                        )
                        .child(
                            div()
                                .id("search-view-replace-all")
                                .px_2()
                                .py_1()
                                .rounded_md()
                                .bg(rgba(theme::accent_bg()))
                                .border_1()
                                .border_color(rgba(theme::accent_border()))
                                .text_xs()
                                .text_color(rgba(theme::accent()))
                                .cursor_pointer()
                                .on_click(cx.listener(|this, _event, _window, cx| {
                                    this.replace_all_file_search(cx);
                                }))
                                .child(self.tr("All", "全部")),
                        ),
                )
            })
            .child(
                div()
                    .px_2()
                    .py_1()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(
                        div()
                            .flex_1()
                            .text_xs()
                            .text_color(rgba(theme::dim()))
                            .child(summary),
                    )
                    .when(self.file_search.replace_undo.is_some(), |this| {
                        this.child(
                            div()
                                .id("search-undo-replace")
                                .text_xs()
                                .text_color(rgba(theme::accent()))
                                .cursor_pointer()
                                .on_click(cx.listener(|this, _event, _window, cx| {
                                    this.undo_search_replace(cx);
                                }))
                                .child(self.tr("Undo", "撤销")),
                        )
                    }),
            )
            .when_some(self.file_search.error.clone(), |this, error| {
                this.child(
                    div()
                        .px_2()
                        .pb_1()
                        .text_xs()
                        .text_color(rgba(theme::danger()))
                        .child(error),
                )
            })
            .when_some(self.file_search.notice.clone(), |this, notice| {
                this.child(
                    div()
                        .px_2()
                        .pb_1()
                        .text_xs()
                        .text_color(rgba(theme::info()))
                        .child(notice),
                )
            })
            .child(
                div()
                    .id("search-results-scroll")
                    .flex_1()
                    .min_h(px(0.0))
                    .overflow_y_scroll()
                    .flex()
                    .flex_col()
                    .children(rows)
                    .when(
                        !self.file_search.busy
                            && self.file_search.results.is_empty()
                            && self.file_search.error.is_none(),
                        |this| {
                            this.child(
                                div()
                                    .p_3()
                                    .text_xs()
                                    .text_color(rgba(theme::faint()))
                                    .child(self.tr(
                                        "no results · F4 jumps between matches",
                                        "没有结果 · F4 在命中之间跳转",
                                    )),
                            )
                        },
                    ),
            )
            .into_any_element()
    }

    fn render_dock(&self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let git_tab_active = self.show_dock && self.dock_tab == DockTab::Git;
        let search_tab_active = self.show_dock && self.dock_tab == DockTab::Search;
        let viewport_width = logical_window_size(window).0;
        let width = self.dock_panel_width(viewport_width);
        let searching = !self.file_search.query.is_empty();

        let body = if git_tab_active {
            self.render_git(cx)
        } else if search_tab_active {
            self.render_search(cx)
        } else if searching {
            self.render_file_search(cx)
        } else if self.active_remote().is_some() {
            self.render_remote_files(cx)
        } else {
            let root = self
                .workspaces
                .active_root()
                .map(|root| display_path(&root))
                .unwrap_or_else(|| "no workspace".to_string());
            div()
                .flex_1()
                .overflow_hidden()
                .flex()
                .flex_col()
                .child(
                    div()
                        .px_2()
                        .py_1()
                        .flex()
                        .items_center()
                        .gap_2()
                        .border_b_1()
                        .border_color(rgba(theme::border()))
                        .on_mouse_down(
                            MouseButton::Right,
                            cx.listener(|this, event: &MouseDownEvent, window, cx| {
                                cx.stop_propagation();
                                this.open_context_menu(
                                    ContextMenuTarget::Files {
                                        remote: false,
                                        target: None,
                                    },
                                    f32::from(event.position.x),
                                    f32::from(event.position.y),
                                    window,
                                    cx,
                                );
                            }),
                        )
                        .on_drop::<FileDrag>({
                            let view = cx.entity().downgrade();
                            move |drag, window, cx| {
                                let copy =
                                    window.modifiers().control || window.modifiers().platform;
                                let _ = view.update(cx, |this, cx| {
                                    this.handle_file_drop(drag.clone(), None, false, copy, cx)
                                });
                            }
                        })
                        .child(
                            div()
                                .flex_1()
                                .overflow_hidden()
                                .text_xs()
                                .text_color(rgba(theme::faint()))
                                .child(root),
                        ),
                )
                .child(self.tree_filter_bar(cx))
                .child(
                    div()
                        .id("file-tree-scroll")
                        .flex_1()
                        .min_h(px(0.0))
                        .flex()
                        .flex_col()
                        .track_focus(&self.files_focus)
                        .on_mouse_down(
                            MouseButton::Right,
                            cx.listener(|this, event: &MouseDownEvent, window, cx| {
                                cx.stop_propagation();
                                this.open_context_menu(
                                    ContextMenuTarget::Files {
                                        remote: false,
                                        target: None,
                                    },
                                    f32::from(event.position.x),
                                    f32::from(event.position.y),
                                    window,
                                    cx,
                                );
                            }),
                        )
                        .child(self.file_list_view(false, cx))
                        .when(self.file_tree.explorer.nodes.is_empty(), |this| {
                            this.child(
                                div()
                                    .p_3()
                                    .text_xs()
                                    .text_color(rgba(theme::faint()))
                                    .child(self.tr("empty folder", "空目录")),
                            )
                        })
                        .when(self.file_tree.error.is_some(), |this| {
                            this.child(
                                div()
                                    .p_2()
                                    .text_xs()
                                    .text_color(rgba(theme::danger()))
                                    .child(self.file_tree.error.clone().unwrap_or_default()),
                            )
                        }),
                )
                .into_any_element()
        };

        let files_active = self.show_dock && self.dock_tab == DockTab::Files;
        let git_active = self.show_dock && self.dock_tab == DockTab::Git;
        let panel = self.show_dock.then(|| {
            div()
                .id("dock-panel")
                .relative()
                .w(px(width))
                .h_full()
                .flex()
                .flex_col()
                .bg(rgba(theme::panel()))
                .on_drag_move::<DockResizeDrag>(cx.listener(
                    |this, event: &gpui::DragMoveEvent<DockResizeDrag>, window, cx| {
                        let width = f32::from(event.bounds.right() - event.event.position.x);
                        let max = this.dock_width_max(logical_window_size(window).0);
                        this.settings.dock_width = width.clamp(240.0, max);
                        let message_width = (this.settings.dock_width - 16.0).max(120.0);
                        this.git_message
                            .update(cx, |field, cx| field.set_wrap_width(message_width, cx));
                        cx.notify();
                    },
                ))
                .child(
                    div()
                        .h(px(38.0))
                        .px_2()
                        .flex()
                        .items_center()
                        .gap_2()
                        .border_b_1()
                        .border_color(rgba(theme::border()))
                        .child(
                            div()
                                .flex_shrink_0()
                                .text_xs()
                                .text_color(rgba(theme::text()))
                                .child(if git_active {
                                    self.tr("GIT", "GIT")
                                } else if self.dock_tab == DockTab::Search {
                                    self.tr("SEARCH", "搜索")
                                } else {
                                    self.tr("FILES", "文件")
                                }),
                        )
                        .when(!git_active && self.dock_tab != DockTab::Search, |this| {
                            this.child(self.file_search_control(cx))
                        })
                        .when(git_active || self.dock_tab == DockTab::Search, |this| {
                            this.child(div().flex_1())
                        })
                        .child(
                            div()
                                .id("dock-close")
                                .flex_shrink_0()
                                .px_1()
                                .text_xs()
                                .text_color(rgba(theme::muted()))
                                .cursor_pointer()
                                .hover(|style| style.text_color(rgba(theme::text())))
                                .on_click(cx.listener(|this, _event, _window, cx| {
                                    this.show_dock = false;
                                    cx.notify();
                                }))
                                .child("×"),
                        ),
                )
                .child(body)
        });

        let resizer = self.show_dock.then(|| {
            div()
                .id("dock-resizer")
                .w(px(6.0))
                .h_full()
                .flex_shrink_0()
                .bg(rgba(theme::selected()))
                .cursor(CursorStyle::ResizeLeftRight)
                .hover(|style| style.bg(rgba(theme::accent_border())))
                .on_drag(DockResizeDrag, |_, _, _, cx| cx.new(|_| DragGhost))
                .on_mouse_up(
                    MouseButton::Left,
                    cx.listener(|this, _event, _window, cx| {
                        this.save_settings();
                        cx.notify();
                    }),
                )
                .on_mouse_up_out(
                    MouseButton::Left,
                    cx.listener(|this, _event, _window, cx| {
                        this.save_settings();
                        cx.notify();
                    }),
                )
        });

        let rail_button = |id: &'static str,
                           glyph: &'static str,
                           label: String,
                           active: bool,
                           tab: DockTab,
                           cx: &mut Context<Self>| {
            div()
                .id(id)
                .w(px(38.0))
                .h(px(42.0))
                .rounded_md()
                .flex()
                .flex_col()
                .items_center()
                .justify_center()
                .gap_0p5()
                .cursor_pointer()
                .when(active, |this| this.bg(rgba(theme::selected())))
                .hover(|style| style.bg(rgba(theme::hover())))
                .on_click(cx.listener(move |this, _event, _window, cx| {
                    if this.show_dock && this.dock_tab == tab {
                        this.show_dock = false;
                    } else {
                        this.show_dock = true;
                        this.dock_tab = tab;
                        if tab == DockTab::Git {
                            this.refresh_git(cx);
                        }
                    }
                    if tab == DockTab::Git || !this.show_dock {
                        this.inline_file_edit = None;
                    }
                    cx.notify();
                }))
                .child(
                    div()
                        .text_sm()
                        .text_color(rgba(if active {
                            theme::accent()
                        } else {
                            theme::muted()
                        }))
                        .child(glyph),
                )
                .child(
                    div()
                        .text_xs()
                        .text_color(rgba(if active {
                            theme::text()
                        } else {
                            theme::muted()
                        }))
                        .child(label),
                )
        };

        let files_button = rail_button(
            "rail-files",
            "▤",
            self.tr("Files", "文件"),
            files_active,
            DockTab::Files,
            cx,
        );
        let search_button = rail_button(
            "rail-search",
            "⌕",
            self.tr("Search", "搜索"),
            search_tab_active,
            DockTab::Search,
            cx,
        );
        let git_button = rail_button(
            "rail-git",
            "⑂",
            "Git".to_string(),
            git_active,
            DockTab::Git,
            cx,
        );

        div()
            .relative()
            .h_full()
            .w(px(
                DOCK_RAIL_WIDTH + if self.show_dock { width + 6.0 } else { 0.0 }
            ))
            .flex()
            .flex_row()
            .flex_shrink_0()
            .children(resizer)
            .children(panel)
            .child(
                div()
                    .id("dock-rail")
                    .w(px(DOCK_RAIL_WIDTH))
                    .h_full()
                    .flex()
                    .flex_col()
                    .items_center()
                    .gap_1()
                    .py_2()
                    .bg(rgba(theme::panel()))
                    .border_l_1()
                    .border_color(rgba(theme::border()))
                    .child(files_button)
                    .child(search_button)
                    .child(git_button)
                    .child(div().flex_1()),
            )
            .into_any_element()
    }

    /// Render one row of the virtualized SCM list. Only the visible slice is
    /// built each frame, which keeps dragging/resizing smooth even when the
    /// repository has thousands of changed paths.
    /// Render one row of the virtualized SCM list. Only the visible slice is
    /// built each frame, which keeps dragging/resizing smooth even when the
    /// repository has thousands of changed paths.
    fn render_git_panel_row(&self, row: &GitPanelRow, cx: &mut Context<Self>) -> AnyElement {
        match row {
            GitPanelRow::Section {
                kind,
                count,
                empty,
                open,
            } => self.git_section_header(*kind, *count, *empty, *open, cx),
            GitPanelRow::Empty => div()
                .h(px(24.0))
                .px_3()
                .flex()
                .items_center()
                .text_xs()
                .text_color(rgba(theme::faint()))
                .child(self.tr("No changes", "没有更改"))
                .into_any_element(),
            GitPanelRow::Folder {
                depth,
                name,
                key,
                count,
                collapsed,
            } => self.git_folder_row(*depth, name, key, *count, *collapsed, cx),
            GitPanelRow::File {
                section,
                depth,
                name,
                path,
            } => {
                let file = self
                    .git_status
                    .as_ref()
                    .and_then(|status| status.files.iter().find(|file| &file.path == path))
                    .cloned();
                let Some(file) = file else {
                    return div().h(px(24.0)).into_any_element();
                };
                let ordered: Vec<String> = self
                    .scm
                    .snapshot
                    .as_ref()
                    .and_then(|snapshot| snapshot.section(*section))
                    .map(|section| {
                        section
                            .resources
                            .iter()
                            .map(|resource| resource.path.clone())
                            .collect()
                    })
                    .unwrap_or_default();
                self.git_file_row(&file, *section, *depth, name, &ordered, cx)
            }
        }
    }

    fn git_section_header(
        &self,
        kind: ScmSectionKind,
        count: usize,
        empty: bool,
        open: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let (label_en, label_zh) = match kind {
            ScmSectionKind::Merge => ("MERGE CHANGES", "合并更改"),
            ScmSectionKind::Staged => ("STAGED CHANGES", "已暂存的更改"),
            ScmSectionKind::Changes => ("CHANGES", "更改"),
            ScmSectionKind::Untracked => ("UNTRACKED CHANGES", "未跟踪的更改"),
        };
        let (action_en, action_zh) = if kind == ScmSectionKind::Staged {
            ("unstage all", "全部取消暂存")
        } else {
            ("stage all", "全部暂存")
        };
        let id = kind.id();
        div()
            .id(SharedString::from(format!("git-section-{id}")))
            .h(px(24.0))
            .px_2()
            .flex()
            .items_center()
            .gap_1()
            .text_xs()
            .text_color(rgba(theme::muted()))
            .cursor_pointer()
            .hover(|style| style.bg(rgba(theme::hover())))
            .on_click(cx.listener(move |this, _event, _window, cx| {
                this.scm.toggle_section(kind);
                this.git_rows_revision = this.git_rows_revision.wrapping_add(1);
                cx.notify();
            }))
            .child(div().w(px(12.0)).child(if open { "▾" } else { "▸" }))
            .child(
                div()
                    .flex_1()
                    .child(format!("{} · {}", self.tr(label_en, label_zh), count)),
            )
            .when(!empty, |this| {
                this.child(
                    div()
                        .id(SharedString::from(format!("git-section-action-{id}")))
                        .px_1()
                        .cursor_pointer()
                        .hover(|style| style.text_color(rgba(theme::text())))
                        .on_click(cx.listener(move |this, _event, _window, cx| {
                            cx.stop_propagation();
                            match kind {
                                ScmSectionKind::Staged => this.git_unstage_section(kind, cx),
                                _ => this.git_stage_section(kind, cx),
                            }
                        }))
                        .child(self.tr(action_en, action_zh)),
                )
            })
            .into_any_element()
    }

    fn git_file_row(
        &self,
        file: &GitFile,
        kind: ScmSectionKind,
        depth: usize,
        name: &str,
        ordered: &[String],
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let path = file.path.clone();
        let open_path = file.path.clone();
        let open_orig = file.orig_path.clone();
        let select_path = file.path.clone();
        let context_path = file.path.clone();
        let hunk_path = file.path.clone();
        let discard_path = file.path.clone();
        let ordered_for_click = ordered.to_vec();
        let label = file.label.clone();
        let display = name.to_string();
        let staged = kind == ScmSectionKind::Staged;
        let section = kind.id();
        let drag_paths = if self.scm.is_selected(kind, &file.path) {
            self.scm.paths_in(kind)
        } else {
            vec![file.path.clone()]
        };
        let drag_root = if let Some(remote) = self.remote_git.as_ref() {
            remote.root.clone()
        } else {
            self.git
                .as_ref()
                .map(|repo| repo.root().to_string_lossy().into_owned())
                .unwrap_or_default()
        };
        let drag_label = if drag_paths.len() == 1 {
            display.clone()
        } else {
            format!("{} {}", drag_paths.len(), self.tr("items", "项"))
        };
        let file_drag = FileDrag {
            remote: self.remote_git.is_some(),
            root: drag_root,
            paths: drag_paths,
            label: drag_label,
        };
        let mut row = div()
            .id(SharedString::from(format!("git-{section}-{}", file.path)))
            .pl(px(8.0 + depth as f32 * 14.0))
            .pr_2()
            .h(px(24.0))
            .flex()
            .items_center()
            .gap_1()
            .cursor_pointer()
            .on_drag(file_drag, |drag, _, _, cx| {
                cx.new(|_| FileDragGhost {
                    label: drag.label.clone(),
                })
            })
            .when(self.scm.is_selected(kind, &file.path), |this| {
                this.bg(rgba(theme::selected()))
            })
            .hover(|style| style.bg(rgba(theme::hover())))
            .on_click(cx.listener(move |this, event: &ClickEvent, _window, cx| {
                let (ctrl, shift) = match event {
                    ClickEvent::Mouse(event) => (
                        event.down.modifiers.control || event.down.modifiers.platform,
                        event.down.modifiers.shift,
                    ),
                    ClickEvent::Keyboard(_) => (false, false),
                };
                if shift {
                    let anchor = this
                        .scm
                        .anchor_path(kind)
                        .unwrap_or_else(|| select_path.clone());
                    this.scm
                        .select_range(kind, &ordered_for_click, &anchor, &select_path);
                } else if ctrl {
                    this.scm.toggle_selection(kind, &select_path);
                } else {
                    this.scm.select_only(kind, &select_path);
                    this.open_diff(&open_path, open_orig.as_deref(), staged, cx);
                }
                cx.notify();
            }))
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(move |this, event: &MouseDownEvent, window, cx| {
                    if !this.scm.is_selected(kind, &context_path) {
                        this.scm.select_only(kind, &context_path);
                    }
                    this.open_context_menu(
                        ContextMenuTarget::GitResource {
                            section: kind,
                            path: context_path.clone(),
                        },
                        f32::from(event.position.x),
                        f32::from(event.position.y),
                        window,
                        cx,
                    );
                }),
            )
            .child(
                div()
                    .w(px(12.0))
                    .text_xs()
                    .text_color(rgba(git_label_color(&label)))
                    .child(label),
            )
            .child(
                div()
                    .flex_1()
                    .overflow_hidden()
                    .text_xs()
                    .text_color(rgba(theme::text()))
                    .child(display),
            );
        if staged {
            row = row
                .child(
                    div()
                        .id(SharedString::from(format!("git-unstage-{}", file.path)))
                        .px_1()
                        .text_xs()
                        .text_color(rgba(theme::muted()))
                        .cursor_pointer()
                        .hover(|style| style.text_color(rgba(theme::text())))
                        .on_click(cx.listener(move |this, _event, _window, cx| {
                            cx.stop_propagation();
                            this.git_unstage(path.clone(), cx);
                        }))
                        .child("−"),
                )
                .child(
                    div()
                        .id(SharedString::from(format!("git-hunks-{}", file.path)))
                        .px_1()
                        .text_xs()
                        .text_color(rgba(theme::muted()))
                        .cursor_pointer()
                        .hover(|style| style.text_color(rgba(theme::text())))
                        .on_click(cx.listener(move |this, _event, _window, cx| {
                            cx.stop_propagation();
                            this.open_hunks(hunk_path.clone(), true, cx);
                        }))
                        .child("▤"),
                )
                .child(
                    div()
                        .id(SharedString::from(format!(
                            "git-discard-staged-{}",
                            file.path
                        )))
                        .px_1()
                        .text_xs()
                        .text_color(rgba(theme::muted()))
                        .cursor_pointer()
                        .hover(|style| style.text_color(rgba(theme::danger())))
                        .on_click(cx.listener(move |this, _event, _window, cx| {
                            cx.stop_propagation();
                            this.pending_discard = Some(PendingDiscard {
                                path: discard_path.clone(),
                                staged: true,
                            });
                            cx.notify();
                        }))
                        .child("↺"),
                );
        } else {
            let resolving = kind == ScmSectionKind::Merge;
            if resolving {
                let ours_path = file.path.clone();
                let theirs_path = file.path.clone();
                row = row
                    .child(
                        div()
                            .id(SharedString::from(format!("git-ours-{}", file.path)))
                            .px_1()
                            .text_xs()
                            .text_color(rgba(theme::accent()))
                            .cursor_pointer()
                            .on_click(cx.listener(move |this, _event, _window, cx| {
                                cx.stop_propagation();
                                this.resolve_git_conflict(
                                    ours_path.clone(),
                                    Some(ConflictSide::Ours),
                                    cx,
                                );
                            }))
                            .child("O"),
                    )
                    .child(
                        div()
                            .id(SharedString::from(format!("git-theirs-{}", file.path)))
                            .px_1()
                            .text_xs()
                            .text_color(rgba(theme::info()))
                            .cursor_pointer()
                            .on_click(cx.listener(move |this, _event, _window, cx| {
                                cx.stop_propagation();
                                this.resolve_git_conflict(
                                    theirs_path.clone(),
                                    Some(ConflictSide::Theirs),
                                    cx,
                                );
                            }))
                            .child("T"),
                    );
            }
            row = row.child(
                div()
                    .id(SharedString::from(format!(
                        "git-stage-{section}-{}",
                        file.path
                    )))
                    .px_1()
                    .text_xs()
                    .text_color(rgba(theme::accent()))
                    .cursor_pointer()
                    .on_click(cx.listener(move |this, _event, _window, cx| {
                        cx.stop_propagation();
                        this.git_stage(path.clone(), cx);
                    }))
                    .child(if resolving { "✓" } else { "+" }),
            );
            // Conflicts have no meaningful hunk preview and must not be
            // discarded from this row; staging the file is the resolve action.
            if !resolving {
                row = row
                    .child(
                        div()
                            .id(SharedString::from(format!(
                                "git-hunks-{section}-{}",
                                file.path
                            )))
                            .px_1()
                            .text_xs()
                            .text_color(rgba(theme::muted()))
                            .cursor_pointer()
                            .hover(|style| style.text_color(rgba(theme::text())))
                            .on_click(cx.listener(move |this, _event, _window, cx| {
                                cx.stop_propagation();
                                this.open_hunks(hunk_path.clone(), false, cx);
                            }))
                            .child("▤"),
                    )
                    .child(
                        div()
                            .id(SharedString::from(format!(
                                "git-discard-{section}-{}",
                                file.path
                            )))
                            .px_1()
                            .text_xs()
                            .text_color(rgba(theme::muted()))
                            .cursor_pointer()
                            .hover(|style| style.text_color(rgba(theme::danger())))
                            .on_click(cx.listener(move |this, _event, _window, cx| {
                                cx.stop_propagation();
                                this.pending_discard = Some(PendingDiscard {
                                    path: discard_path.clone(),
                                    staged: false,
                                });
                                cx.notify();
                            }))
                            .child("↺"),
                    );
            }
        }
        row.into_any_element()
    }

    fn git_folder_row(
        &self,
        depth: usize,
        name: &str,
        key: &str,
        count: usize,
        collapsed: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let key_for_click = key.to_string();
        let display = name.to_string();
        div()
            .id(SharedString::from(format!("git-tree-{key}")))
            .pl(px(6.0 + depth as f32 * 14.0))
            .pr_2()
            .h(px(24.0))
            .flex()
            .items_center()
            .gap_1()
            .cursor_pointer()
            .hover(|style| style.bg(rgba(theme::hover())))
            .on_click(cx.listener(move |this, _event, _window, cx| {
                if !this.git_tree_collapsed.remove(&key_for_click) {
                    this.git_tree_collapsed.insert(key_for_click.clone());
                }
                this.git_rows_revision = this.git_rows_revision.wrapping_add(1);
                cx.notify();
            }))
            .child(
                div()
                    .w(px(12.0))
                    .text_xs()
                    .text_color(rgba(theme::muted()))
                    .child(if collapsed { "▸" } else { "▾" }),
            )
            .child(
                div()
                    .flex_1()
                    .overflow_hidden()
                    .text_xs()
                    .text_color(rgba(theme::text_secondary()))
                    .child(display),
            )
            .child(
                div()
                    .text_xs()
                    .text_color(rgba(theme::faint()))
                    .child(count.to_string()),
            )
            .into_any_element()
    }

    fn render_git(&self, cx: &mut Context<Self>) -> AnyElement {
        let Some(status) = self.git_status.as_ref() else {
            return div()
                .flex_1()
                .flex()
                .flex_col()
                .gap_2()
                .p_3()
                .child(
                    div()
                        .text_sm()
                        .text_color(rgba(theme::text()))
                        .child(self.tr("Git unavailable", "Git 不可用")),
                )
                .child(
                    div().text_xs().text_color(rgba(theme::muted())).child(
                        self.git_error
                            .clone()
                            .unwrap_or_else(|| "not a git repository".to_string()),
                    ),
                )
                .into_any_element();
        };

        let branch = status.branch.clone();
        let ahead = status.ahead;
        let behind = status.behind;
        let options = self.scm_options();
        // Borrow the cached snapshot; only build a fallback when the panel is
        // rendered before the first refresh has populated it.
        let fallback;
        let snapshot = match self.scm.snapshot.as_ref() {
            Some(snapshot) => snapshot,
            None => {
                fallback = ScmSnapshot::from_status(status, &options);
                &fallback
            }
        };
        let sections = snapshot.visible_sections(&options);
        let file_by_path: HashMap<&str, &GitFile> = status
            .files
            .iter()
            .map(|file| (file.path.as_str(), file))
            .collect();
        let tree_view = self.git_tree_view;
        let graph_open = self.git_graph_open;

        let top = div()
            .px_2()
            .py_1()
            .flex()
            .items_center()
            .gap_2()
            .border_b_1()
            .border_color(rgba(theme::border()))
            .child(
                div()
                    .id("git-branch")
                    .flex_1()
                    .text_sm()
                    .text_color(rgba(theme::text()))
                    .cursor_pointer()
                    .on_click(cx.listener(|this, _event, _window, cx| {
                        this.show_branches = !this.show_branches;
                        cx.notify();
                    }))
                    .child(format!("⑂ {branch}")),
            )
            .when(ahead > 0, |this| {
                this.child(
                    div()
                        .text_xs()
                        .text_color(rgba(theme::accent()))
                        .child(format!("↑{ahead}")),
                )
            })
            .when(behind > 0, |this| {
                this.child(
                    div()
                        .text_xs()
                        .text_color(rgba(theme::danger()))
                        .child(format!("↓{behind}")),
                )
            })
            .when(self.settings.scm.show_action_button, |this| {
                let action = snapshot.action_button;
                let (glyph, label_en, label_zh) = match action.action {
                    ScmAction::Commit => ("✓", "Commit", "提交"),
                    ScmAction::Publish => ("↑", "Publish", "发布"),
                    ScmAction::Sync => ("↻", "Sync", "同步"),
                    ScmAction::Continue => ("✓", "Continue", "继续"),
                    ScmAction::None => ("", "", ""),
                };
                this.child(
                    div()
                        .id("git-action-button")
                        .px_2()
                        .py_0p5()
                        .rounded_sm()
                        .text_xs()
                        .cursor_pointer()
                        .when(action.enabled, |this| {
                            this.bg(rgba(theme::accent_bg()))
                                .text_color(rgba(theme::accent()))
                                .hover(|style| style.bg(rgba(theme::accent_hover())))
                                .on_click(cx.listener(|this, _event, _window, cx| {
                                    this.git_action_button(cx);
                                }))
                        })
                        .when(!action.enabled, |this| {
                            this.text_color(rgba(theme::disabled()))
                        })
                        .child(format!("{glyph} {}", self.tr(label_en, label_zh))),
                )
            })
            .child(
                div()
                    .id("git-view-toggle")
                    .px_1()
                    .text_xs()
                    .text_color(rgba(if tree_view {
                        theme::accent()
                    } else {
                        theme::muted()
                    }))
                    .cursor_pointer()
                    .hover(|style| style.text_color(rgba(theme::text())))
                    .on_click(cx.listener(|this, _event, _window, cx| {
                        this.git_tree_view = !this.git_tree_view;
                        this.git_rows_revision = this.git_rows_revision.wrapping_add(1);
                        cx.notify();
                    }))
                    .child(if tree_view {
                        format!("⊞ {}", self.tr("tree", "树形"))
                    } else {
                        format!("☰ {}", self.tr("list", "列表"))
                    }),
            )
            .child(
                div()
                    .id("git-fetch")
                    .px_1()
                    .text_xs()
                    .text_color(rgba(theme::muted()))
                    .cursor_pointer()
                    .hover(|style| style.text_color(rgba(theme::text())))
                    .on_click(cx.listener(|this, _event, _window, cx| {
                        this.git_remote(GitRemote::Fetch, cx);
                    }))
                    .child("F"),
            )
            .child(
                div()
                    .id("git-pull")
                    .px_1()
                    .text_xs()
                    .text_color(rgba(theme::muted()))
                    .cursor_pointer()
                    .hover(|style| style.text_color(rgba(theme::text())))
                    .on_click(cx.listener(|this, _event, _window, cx| {
                        this.git_remote(GitRemote::Pull, cx);
                    }))
                    .child("P"),
            )
            .child(
                div()
                    .id("git-push")
                    .px_1()
                    .text_xs()
                    .text_color(rgba(theme::muted()))
                    .cursor_pointer()
                    .hover(|style| style.text_color(rgba(theme::text())))
                    .on_click(cx.listener(|this, _event, _window, cx| {
                        this.git_remote(GitRemote::Push, cx);
                    }))
                    .child("↑"),
            )
            .child(
                div()
                    .id("git-stash")
                    .px_1()
                    .text_xs()
                    .text_color(rgba(theme::muted()))
                    .cursor_pointer()
                    .on_click(cx.listener(|this, _event, _window, cx| {
                        this.stash_changes(cx);
                    }))
                    .child("St"),
            )
            .child(
                div()
                    .id("git-refresh")
                    .px_1()
                    .text_xs()
                    .text_color(rgba(theme::muted()))
                    .cursor_pointer()
                    .on_click(cx.listener(|this, _event, _window, cx| {
                        this.refresh_git(cx);
                    }))
                    .child("↻"),
            );

        let mut branches: Vec<AnyElement> = Vec::new();
        if self.show_branches {
            let details: Vec<GitBranch> = if self.git_branch_details.is_empty() {
                self.git_branches
                    .iter()
                    .map(|name| GitBranch {
                        name: name.clone(),
                        current: name == &branch,
                        upstream: None,
                        ahead: 0,
                        behind: 0,
                    })
                    .collect()
            } else {
                self.git_branch_details.clone()
            };
            for candidate in &details {
                let is_current = candidate.current || candidate.name == branch;
                let candidate_name = candidate.name.clone();
                let delete_name = candidate.name.clone();
                let upstream = candidate.upstream.clone();
                let ahead = candidate.ahead;
                let behind = candidate.behind;
                branches.push(
                    div()
                        .id(SharedString::from(format!("git-branch-{}", candidate.name)))
                        .px_3()
                        .py_1()
                        .flex()
                        .items_center()
                        .gap_2()
                        .text_xs()
                        .cursor_pointer()
                        .when(is_current, |this| this.bg(rgba(theme::selected())))
                        .hover(|style| style.bg(rgba(theme::hover())))
                        .on_click(cx.listener(move |this, _event, _window, cx| {
                            this.switch_git_branch(candidate_name.clone(), cx);
                        }))
                        .child(
                            div()
                                .text_color(rgba(if is_current {
                                    theme::accent()
                                } else {
                                    theme::muted()
                                }))
                                .child(if is_current { "●" } else { "○" }),
                        )
                        .child(
                            div()
                                .flex_1()
                                .text_color(rgba(theme::text()))
                                .child(candidate.name.clone()),
                        )
                        .when_some(upstream, |this, upstream| {
                            this.child(
                                div()
                                    .text_color(rgba(theme::faint()))
                                    .child(format!("→ {upstream}")),
                            )
                        })
                        .when(ahead > 0, |this| {
                            this.child(
                                div()
                                    .text_color(rgba(theme::accent()))
                                    .child(format!("↑{ahead}")),
                            )
                        })
                        .when(behind > 0, |this| {
                            this.child(
                                div()
                                    .text_color(rgba(theme::danger()))
                                    .child(format!("↓{behind}")),
                            )
                        })
                        .when(!is_current, |this| {
                            this.child(
                                div()
                                    .id(SharedString::from(format!(
                                        "git-branch-delete-{}",
                                        candidate.name
                                    )))
                                    .px_1()
                                    .text_color(rgba(theme::muted()))
                                    .hover(|style| style.text_color(rgba(theme::danger())))
                                    .on_click(cx.listener(
                                        move |this, event: &ClickEvent, _window, cx| {
                                            cx.stop_propagation();
                                            let _ = event;
                                            this.delete_git_branch(delete_name.clone(), cx);
                                        },
                                    ))
                                    .child("×"),
                            )
                        })
                        .into_any_element(),
                );
            }
            branches.push(
                div()
                    .id("git-new-branch")
                    .px_3()
                    .py_1()
                    .flex()
                    .items_center()
                    .gap_2()
                    .text_xs()
                    .text_color(rgba(theme::accent()))
                    .cursor_pointer()
                    .hover(|style| style.bg(rgba(theme::hover())))
                    .on_click(cx.listener(|this, _event, window, cx| {
                        this.start_new_branch(window, cx);
                    }))
                    .child("+")
                    .child(self.tr("New branch", "新建分支"))
                    .into_any_element(),
            );
            if let Some(input) = self.branch_input.clone() {
                branches.push(
                    div()
                        .px_3()
                        .py_1()
                        .flex()
                        .flex_col()
                        .gap_1()
                        .child(input)
                        .child(
                            div()
                                .flex()
                                .gap_1()
                                .child(
                                    div()
                                        .id("git-branch-create")
                                        .px_2()
                                        .py_0p5()
                                        .rounded_sm()
                                        .bg(rgba(theme::accent_bg()))
                                        .text_color(rgba(theme::accent()))
                                        .cursor_pointer()
                                        .on_click(cx.listener(|this, _event, _window, cx| {
                                            this.commit_new_branch(cx);
                                        }))
                                        .child(self.tr("Create", "创建")),
                                )
                                .child(
                                    div()
                                        .id("git-branch-cancel")
                                        .px_2()
                                        .py_0p5()
                                        .text_color(rgba(theme::muted()))
                                        .cursor_pointer()
                                        .on_click(cx.listener(|this, _event, _window, cx| {
                                            this.branch_input = None;
                                            this.branch_error = None;
                                            cx.notify();
                                        }))
                                        .child(self.tr("Cancel", "取消")),
                                ),
                        )
                        .when_some(self.branch_error.clone(), |this, error| {
                            this.child(div().text_color(rgba(theme::danger())).child(error))
                        })
                        .into_any_element(),
                );
            }
        }

        // Flatten the sections into owned rows. `uniform_list` below only
        // renders the visible slice, and the flattened model is cached until
        // the status/tree/collapse state changes, so resizing the editor does
        // not rebuild a tree for thousands of paths on every frame.
        let revision = self.git_rows_revision;
        let cached = {
            let cache = self.git_rows_cache.borrow();
            (cache.0 == revision).then(|| cache.1.clone())
        };
        let rows = match cached {
            Some(rows) => rows,
            None => {
                let mut rows: Vec<GitPanelRow> = Vec::new();
                for section in &sections {
                    let kind = section.kind;
                    let open = !self.scm.is_collapsed(kind);
                    let files: Vec<&GitFile> = section
                        .resources
                        .iter()
                        .filter_map(|resource| file_by_path.get(resource.path.as_str()).copied())
                        .collect();
                    rows.push(GitPanelRow::Section {
                        kind,
                        count: section.count(),
                        empty: files.is_empty(),
                        open,
                    });
                    if !open {
                        continue;
                    }
                    if files.is_empty() {
                        rows.push(GitPanelRow::Empty);
                        continue;
                    }
                    if tree_view {
                        for row in git_tree_rows(&files, kind.id(), &self.git_tree_collapsed) {
                            match row {
                                GitTreeRow::Dir {
                                    depth,
                                    name,
                                    key,
                                    count,
                                    collapsed,
                                } => rows.push(GitPanelRow::Folder {
                                    depth,
                                    name,
                                    key,
                                    count,
                                    collapsed,
                                }),
                                GitTreeRow::File { depth, name, file } => {
                                    rows.push(GitPanelRow::File {
                                        section: kind,
                                        depth,
                                        name,
                                        path: file.path.clone(),
                                    })
                                }
                            }
                        }
                    } else {
                        for file in files {
                            rows.push(GitPanelRow::File {
                                section: kind,
                                depth: 0,
                                name: file.path.clone(),
                                path: file.path.clone(),
                            });
                        }
                    }
                }
                let rows = Rc::new(rows);
                *self.git_rows_cache.borrow_mut() = (revision, rows.clone());
                rows
            }
        };
        let row_count = rows.len();
        let processor = cx.processor(move |this, range: Range<usize>, _window, cx| {
            let mut items = Vec::with_capacity(range.len());
            for index in range {
                if let Some(row) = rows.get(index) {
                    items.push(this.render_git_panel_row(row, cx));
                } else {
                    items.push(div().h(px(24.0)).into_any_element());
                }
            }
            items
        });

        let mut graph_rows: Vec<AnyElement> = Vec::new();
        if self.git_log.is_empty() {
            graph_rows.push(
                div()
                    .px_3()
                    .py_2()
                    .text_xs()
                    .text_color(rgba(theme::faint()))
                    .child(self.tr("No commits", "没有提交"))
                    .into_any_element(),
            );
        } else {
            for commit in &self.git_log {
                let hash = commit.hash.clone();
                let hash_for_click = hash.clone();
                let subject = commit.subject.clone();
                let date = commit.date.clone();
                graph_rows.push(
                    div()
                        .id(SharedString::from(format!("git-commit-{hash}")))
                        .px_3()
                        .py_1()
                        .flex()
                        .items_center()
                        .gap_2()
                        .cursor_pointer()
                        .hover(|style| style.bg(rgba(theme::hover())))
                        .on_click(cx.listener(move |this, _event, window, cx| {
                            this.open_commit(hash_for_click.clone(), window, cx);
                        }))
                        .child(
                            div()
                                .w(px(8.0))
                                .text_xs()
                                .text_color(rgba(theme::accent()))
                                .child("●"),
                        )
                        .child(
                            div()
                                .w(px(54.0))
                                .text_xs()
                                .text_color(rgba(theme::accent()))
                                .child(hash),
                        )
                        .child(
                            div()
                                .flex_1()
                                .overflow_hidden()
                                .text_xs()
                                .text_color(rgba(theme::text()))
                                .child(subject),
                        )
                        .child(div().text_xs().text_color(rgba(theme::muted())).child(date))
                        .into_any_element(),
                );
            }
        }

        let graph_header = div()
            .id("git-graph-header")
            .px_2()
            .py_1()
            .border_t_1()
            .border_color(rgba(theme::border()))
            .flex()
            .items_center()
            .gap_1()
            .text_xs()
            .text_color(rgba(theme::muted()))
            .cursor_pointer()
            .hover(|style| style.bg(rgba(theme::hover())))
            .on_click(cx.listener(|this, _event, _window, cx| {
                this.git_graph_open = !this.git_graph_open;
                cx.notify();
            }))
            .child(div().w(px(12.0)).child(if graph_open { "▾" } else { "▸" }))
            .child(div().flex_1().child(format!(
                "{} · {}",
                self.tr("GRAPH", "提交图"),
                self.git_log.len()
            )))
            .child(
                div()
                    .text_xs()
                    .text_color(rgba(theme::faint()))
                    .child(if graph_open {
                        self.tr("collapse", "收起")
                    } else {
                        self.tr("expand", "展开")
                    }),
            );

        let mut stash_rows: Vec<AnyElement> = Vec::new();
        for stash in &self.git_stashes {
            let index = stash.index;
            let name = stash.name.clone();
            let date = stash.date.clone();
            stash_rows.push(
                div()
                    .id(SharedString::from(format!("git-stash-{index}")))
                    .px_3()
                    .py_1()
                    .flex()
                    .items_center()
                    .gap_2()
                    .text_xs()
                    .hover(|style| style.bg(rgba(theme::hover())))
                    .child(
                        div()
                            .flex_1()
                            .truncate()
                            .text_color(rgba(theme::text()))
                            .child(name),
                    )
                    .child(div().text_color(rgba(theme::faint())).child(date))
                    .child(
                        div()
                            .id(SharedString::from(format!("git-stash-apply-{index}")))
                            .px_1()
                            .text_color(rgba(theme::accent()))
                            .cursor_pointer()
                            .on_click(cx.listener(move |this, _event, _window, cx| {
                                this.apply_stash(index, false, cx);
                            }))
                            .child("apply"),
                    )
                    .child(
                        div()
                            .id(SharedString::from(format!("git-stash-pop-{index}")))
                            .px_1()
                            .text_color(rgba(theme::accent()))
                            .cursor_pointer()
                            .on_click(cx.listener(move |this, _event, _window, cx| {
                                this.apply_stash(index, true, cx);
                            }))
                            .child("pop"),
                    )
                    .child(
                        div()
                            .id(SharedString::from(format!("git-stash-drop-{index}")))
                            .px_1()
                            .text_color(rgba(theme::danger()))
                            .cursor_pointer()
                            .on_click(cx.listener(move |this, _event, _window, cx| {
                                this.drop_stash(index, cx);
                            }))
                            .child("drop"),
                    )
                    .into_any_element(),
            );
        }
        let stash_count = self.git_stashes.len();
        let stashes_open = self.git_stashes_open;

        let worktrees_open = self.git_worktrees_open;
        let mut worktree_rows: Vec<AnyElement> = Vec::new();
        if self.git_worktrees.is_empty() {
            worktree_rows.push(
                div()
                    .px_3()
                    .py_1()
                    .text_xs()
                    .text_color(rgba(theme::faint()))
                    .child(self.tr("No additional worktrees", "没有额外工作树"))
                    .into_any_element(),
            );
        } else {
            for worktree in &self.git_worktrees {
                let path = worktree.path.clone();
                let path_text = worktree.path.to_string_lossy().to_string();
                let label = worktree
                    .branch
                    .clone()
                    .or_else(|| {
                        worktree
                            .head
                            .clone()
                            .map(|head| format!("detached @ {head}"))
                    })
                    .unwrap_or_else(|| self.tr("detached", "游离"));
                let current = worktree.current;
                let open_path = path.clone();
                let remove_path = path.clone();
                worktree_rows.push(
                    div()
                        .id(SharedString::from(format!("git-worktree-{path_text}")))
                        .px_3()
                        .py_1()
                        .flex()
                        .items_center()
                        .gap_2()
                        .text_xs()
                        .when(current, |this| this.bg(rgba(theme::selected())))
                        .hover(|style| style.bg(rgba(theme::hover())))
                        .child(
                            div()
                                .text_color(rgba(if current {
                                    theme::accent()
                                } else {
                                    theme::muted()
                                }))
                                .child(if current { "●" } else { "○" }),
                        )
                        .child(
                            div()
                                .flex_1()
                                .truncate()
                                .text_color(rgba(theme::text()))
                                .child(label),
                        )
                        .child(
                            div()
                                .max_w(px(170.0))
                                .truncate()
                                .text_color(rgba(theme::faint()))
                                .child(path_text),
                        )
                        .when(!current, |this| {
                            this.child(
                                div()
                                    .id(SharedString::from(format!(
                                        "git-worktree-open-{open_path:?}"
                                    )))
                                    .px_1()
                                    .text_color(rgba(theme::accent()))
                                    .cursor_pointer()
                                    .on_click(cx.listener(move |this, _event, window, cx| {
                                        this.open_git_worktree(open_path.clone(), window, cx);
                                    }))
                                    .child(self.tr("open", "打开")),
                            )
                        })
                        .when(!current, |this| {
                            this.child(
                                div()
                                    .id(SharedString::from(format!(
                                        "git-worktree-remove-{remove_path:?}"
                                    )))
                                    .px_1()
                                    .text_color(rgba(theme::danger()))
                                    .cursor_pointer()
                                    .on_click(cx.listener(move |this, _event, _window, cx| {
                                        this.remove_git_worktree(remove_path.clone(), cx);
                                    }))
                                    .child("×"),
                            )
                        })
                        .into_any_element(),
                );
            }
        }
        if let (Some(branch_input), Some(path_input)) = (
            self.worktree_branch_input.clone(),
            self.worktree_path_input.clone(),
        ) {
            let create_branch = self.worktree_create_branch;
            worktree_rows.push(
                div()
                    .px_3()
                    .py_1()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .child(
                        div()
                            .text_xs()
                            .text_color(rgba(theme::muted()))
                            .child(self.tr("branch", "分支")),
                    )
                    .child(branch_input)
                    .child(
                        div()
                            .text_xs()
                            .text_color(rgba(theme::muted()))
                            .child(self.tr("folder (optional)", "目录（可选）")),
                    )
                    .child(path_input)
                    .child(
                        div()
                            .id("git-worktree-new-branch")
                            .flex()
                            .items_center()
                            .gap_1()
                            .text_xs()
                            .cursor_pointer()
                            .text_color(rgba(if create_branch {
                                theme::accent()
                            } else {
                                theme::muted()
                            }))
                            .on_click(cx.listener(|this, _event, _window, cx| {
                                this.worktree_create_branch = !this.worktree_create_branch;
                                cx.notify();
                            }))
                            .child(if create_branch { "[x]" } else { "[ ]" })
                            .child(self.tr("create a new branch", "新建分支")),
                    )
                    .child(
                        div()
                            .flex()
                            .gap_1()
                            .child(
                                div()
                                    .id("git-worktree-create")
                                    .px_2()
                                    .py_0p5()
                                    .rounded_sm()
                                    .bg(rgba(theme::accent_bg()))
                                    .text_color(rgba(theme::accent()))
                                    .cursor_pointer()
                                    .on_click(cx.listener(|this, _event, _window, cx| {
                                        this.commit_new_worktree(cx);
                                    }))
                                    .child(self.tr("Create", "创建")),
                            )
                            .child(
                                div()
                                    .id("git-worktree-cancel")
                                    .px_2()
                                    .py_0p5()
                                    .text_color(rgba(theme::muted()))
                                    .cursor_pointer()
                                    .on_click(cx.listener(|this, _event, _window, cx| {
                                        this.cancel_new_worktree(cx);
                                    }))
                                    .child(self.tr("Cancel", "取消")),
                            ),
                    )
                    .when_some(self.worktree_error.clone(), |this, error| {
                        this.child(
                            div()
                                .text_xs()
                                .text_color(rgba(theme::danger()))
                                .child(error),
                        )
                    })
                    .into_any_element(),
            );
        }
        let worktree_count = self.git_worktrees.len();
        let worktree_header = div()
            .id("git-worktree-header")
            .px_2()
            .py_1()
            .border_t_1()
            .border_color(rgba(theme::border()))
            .flex()
            .items_center()
            .gap_1()
            .text_xs()
            .text_color(rgba(theme::muted()))
            .cursor_pointer()
            .hover(|style| style.bg(rgba(theme::hover())))
            .on_click(cx.listener(|this, _event, _window, cx| {
                this.git_worktrees_open = !this.git_worktrees_open;
                cx.notify();
            }))
            .child(
                div()
                    .w(px(12.0))
                    .child(if worktrees_open { "▾" } else { "▸" }),
            )
            .child(div().flex_1().child(format!(
                "{} · {worktree_count}",
                self.tr("WORKTREES", "工作树")
            )))
            .child(
                div()
                    .id("git-worktree-add")
                    .px_1()
                    .text_color(rgba(theme::accent()))
                    .cursor_pointer()
                    .on_click(cx.listener(|this, _event, window, cx| {
                        cx.stop_propagation();
                        this.start_new_worktree(window, cx);
                    }))
                    .child("+"),
            );

        let timeline_open = self.git_timeline_open;
        let timeline_name = self
            .git_timeline_path
            .as_deref()
            .map(|path| path.rsplit('/').next().unwrap_or(path))
            .unwrap_or_default()
            .to_string();
        let mut timeline_rows: Vec<AnyElement> = Vec::new();
        if self.git_timeline.is_empty() {
            timeline_rows.push(
                div()
                    .px_3()
                    .py_1()
                    .text_xs()
                    .text_color(rgba(theme::faint()))
                    .child(self.tr("No commits for this file", "该文件没有提交历史"))
                    .into_any_element(),
            );
        } else {
            for commit in &self.git_timeline {
                let hash = commit.hash.clone();
                let hash_for_click = hash.clone();
                let subject = commit.subject.clone();
                let date = commit.date.clone();
                timeline_rows.push(
                    div()
                        .id(SharedString::from(format!("git-timeline-{hash}")))
                        .px_3()
                        .py_1()
                        .flex()
                        .items_center()
                        .gap_2()
                        .text_xs()
                        .cursor_pointer()
                        .hover(|style| style.bg(rgba(theme::hover())))
                        .on_click(cx.listener(move |this, _event, window, cx| {
                            this.open_commit(hash_for_click.clone(), window, cx);
                        }))
                        .child(
                            div()
                                .w(px(54.0))
                                .text_color(rgba(theme::accent()))
                                .child(hash),
                        )
                        .child(
                            div()
                                .flex_1()
                                .truncate()
                                .text_color(rgba(theme::text()))
                                .child(subject),
                        )
                        .child(div().text_color(rgba(theme::faint())).child(date))
                        .into_any_element(),
                );
            }
        }
        let timeline_header = div()
            .id("git-timeline-header")
            .px_2()
            .py_1()
            .border_t_1()
            .border_color(rgba(theme::border()))
            .flex()
            .items_center()
            .gap_1()
            .text_xs()
            .text_color(rgba(theme::muted()))
            .cursor_pointer()
            .hover(|style| style.bg(rgba(theme::hover())))
            .on_click(cx.listener(|this, _event, _window, cx| {
                this.git_timeline_open = !this.git_timeline_open;
                cx.notify();
            }))
            .child(
                div()
                    .w(px(12.0))
                    .child(if timeline_open { "▾" } else { "▸" }),
            )
            .child(div().flex_1().child(format!(
                "{} · {timeline_name}",
                self.tr("TIMELINE", "时间线")
            )));

        let error = self.git_error.clone();
        div()
            .flex_1()
            .flex()
            .flex_col()
            .overflow_hidden()
            .child(top)
            .child(
                div()
                    .p_2()
                    .border_b_1()
                    .border_color(rgba(theme::border()))
                    .flex()
                    .flex_col()
                    .gap_2()
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_2()
                            .child(
                                div()
                                    .flex_1()
                                    .text_xs()
                                    .text_color(rgba(theme::faint()))
                                    .child(format!(
                                        "{} ({})",
                                        self.tr(
                                            "Message · Ctrl+Enter to commit",
                                            "提交信息 · Ctrl+Enter 提交"
                                        ),
                                        branch
                                    )),
                            )
                            .child(
                                div()
                                    .id("git-amend")
                                    .px_1()
                                    .rounded_sm()
                                    .text_xs()
                                    .cursor_pointer()
                                    .text_color(rgba(if self.git_amend {
                                        theme::accent()
                                    } else {
                                        theme::muted()
                                    }))
                                    .when(self.git_amend, |this| this.bg(rgba(theme::accent_bg())))
                                    .on_click(cx.listener(|this, _event, _window, cx| {
                                        this.git_amend = !this.git_amend;
                                        cx.notify();
                                    }))
                                    .child("amend"),
                            )
                            .when(self.settings.scm.always_sign_off, |this| {
                                this.child(
                                    div()
                                        .text_xs()
                                        .text_color(rgba(theme::muted()))
                                        .child("sign-off"),
                                )
                            }),
                    )
                    .child(self.git_message.clone())
                    .when(self.settings.scm.input_validation, |this| {
                        let message = self.git_message.read(cx).value().trim().to_string();
                        this.when_some(
                            validate_commit_message(
                                &message,
                                self.settings.scm.input_validation_length,
                                self.settings.scm.input_validation_subject_length,
                            ),
                            |this, validation| {
                                this.child(
                                    div()
                                        .text_xs()
                                        .text_color(rgba(match validation.severity {
                                            ValidationSeverity::Error => theme::danger(),
                                            ValidationSeverity::Warning => theme::warn(),
                                            ValidationSeverity::Info => theme::muted(),
                                        }))
                                        .child(validation.message),
                                )
                            },
                        )
                    })
                    .child(
                        div()
                            .flex()
                            .h(px(30.0))
                            .w_full()
                            .overflow_hidden()
                            .rounded_sm()
                            .border_1()
                            .border_color(rgba(theme::accent_border_strong()))
                            .bg(rgba(theme::accent_bg()))
                            .child(
                                div()
                                    .id("git-commit")
                                    .flex_1()
                                    .h_full()
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .gap_1()
                                    .text_xs()
                                    .text_color(rgba(theme::accent()))
                                    .cursor_pointer()
                                    .hover(|style| style.bg(rgba(theme::accent_hover())))
                                    .on_click(cx.listener(|this, _event, _window, cx| {
                                        this.git_commit(cx);
                                    }))
                                    .child("✓")
                                    .child(self.tr("Commit", "提交")),
                            )
                            .child(
                                div()
                                    .w(px(1.0))
                                    .h_full()
                                    .bg(rgba(theme::accent_border_strong())),
                            )
                            .child(
                                div()
                                    .id("git-commit-menu")
                                    .w(px(30.0))
                                    .h_full()
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .text_xs()
                                    .text_color(rgba(theme::accent()))
                                    .cursor_pointer()
                                    .hover(|style| style.bg(rgba(theme::accent_hover())))
                                    .on_mouse_down(
                                        MouseButton::Left,
                                        cx.listener(|this, event: &MouseDownEvent, window, cx| {
                                            cx.stop_propagation();
                                            this.open_context_menu(
                                                ContextMenuTarget::GitCommit,
                                                f32::from(event.position.x),
                                                f32::from(event.position.y),
                                                window,
                                                cx,
                                            );
                                        }),
                                    )
                                    .child("▾"),
                            ),
                    ),
            )
            .when(self.show_branches && !branches.is_empty(), |this| {
                this.child(
                    div()
                        .id("git-branches")
                        .flex_shrink_0()
                        .max_h(px(220.0))
                        .overflow_y_scroll()
                        .flex()
                        .flex_col()
                        .children(branches),
                )
            })
            .child(
                div().id("git-scroll").flex_1().min_h(px(0.0)).child(
                    uniform_list("git-rows", row_count, processor)
                        .size_full()
                        .track_scroll(self.git_scroll.clone()),
                ),
            )
            .child(graph_header)
            .when(graph_open, |this| {
                this.child(
                    div()
                        .id("git-graph-scroll")
                        .flex_shrink_0()
                        .max_h(px(220.0))
                        .overflow_y_scroll()
                        .flex()
                        .flex_col()
                        .children(graph_rows),
                )
            })
            .when(stash_count > 0 || stashes_open, |this| {
                this.child(
                    div()
                        .id("git-stash-header")
                        .px_2()
                        .py_1()
                        .border_t_1()
                        .border_color(rgba(theme::border()))
                        .flex()
                        .items_center()
                        .gap_1()
                        .text_xs()
                        .text_color(rgba(theme::muted()))
                        .cursor_pointer()
                        .hover(|style| style.bg(rgba(theme::hover())))
                        .on_click(cx.listener(|this, _event, _window, cx| {
                            this.git_stashes_open = !this.git_stashes_open;
                            cx.notify();
                        }))
                        .child(
                            div()
                                .w(px(12.0))
                                .child(if stashes_open { "▾" } else { "▸" }),
                        )
                        .child(
                            div()
                                .flex_1()
                                .child(format!("{} · {stash_count}", self.tr("STASHES", "储藏"))),
                        ),
                )
                .when(stashes_open, |this| {
                    this.child(
                        div()
                            .id("git-stash-scroll")
                            .flex_shrink_0()
                            .max_h(px(160.0))
                            .overflow_y_scroll()
                            .flex()
                            .flex_col()
                            .children(stash_rows),
                    )
                })
            })
            .when(self.git.is_some(), |this| {
                this.child(worktree_header).when(worktrees_open, |this| {
                    this.child(
                        div()
                            .id("git-worktree-scroll")
                            .flex_shrink_0()
                            .max_h(px(180.0))
                            .overflow_y_scroll()
                            .flex()
                            .flex_col()
                            .children(worktree_rows),
                    )
                })
            })
            .when(self.git_timeline_path.is_some(), |this| {
                this.child(timeline_header).when(timeline_open, |this| {
                    this.child(
                        div()
                            .id("git-timeline-scroll")
                            .flex_shrink_0()
                            .max_h(px(160.0))
                            .overflow_y_scroll()
                            .flex()
                            .flex_col()
                            .children(timeline_rows),
                    )
                })
            })
            .when(error.is_some(), |this| {
                this.child(
                    div()
                        .px_2()
                        .py_1()
                        .text_xs()
                        .text_color(rgba(theme::danger()))
                        .child(error.clone().unwrap_or_default()),
                )
            })
            .into_any_element()
    }

    fn render_editor_fullscreen(
        &self,
        width: f32,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        div()
            .id("editor-fullscreen-panel")
            .absolute()
            .occlude()
            .top_0()
            .left_0()
            .size_full()
            .flex()
            .flex_col()
            .overflow_hidden()
            .bg(rgba(theme::bg()))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _event, window, _cx| {
                    window.focus(&this.editor_focus);
                    this.focus_editor_pending = false;
                }),
            )
            .child(self.render_editor(width, window, cx))
            .into_any_element()
    }

    fn render_editor_panel(&self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let viewport_width = logical_window_size(window).0;
        let width = self.editor_panel_width(viewport_width);

        div()
            .h_full()
            .flex()
            .flex_row()
            .flex_shrink_0()
            .child(
                div()
                    .id("editor-resizer")
                    .w(px(6.0))
                    .h_full()
                    .flex_shrink_0()
                    .bg(rgba(theme::selected()))
                    .cursor(CursorStyle::ResizeLeftRight)
                    .hover(|style| style.bg(rgba(theme::accent_border())))
                    .on_drag(EditorResizeDrag, |_, _, _, cx| cx.new(|_| DragGhost))
                    .on_mouse_up(
                        MouseButton::Left,
                        cx.listener(|this, _event, _window, cx| {
                            this.save_settings();
                            cx.notify();
                        }),
                    )
                    .on_mouse_up_out(
                        MouseButton::Left,
                        cx.listener(|this, _event, _window, cx| {
                            this.save_settings();
                            cx.notify();
                        }),
                    ),
            )
            .child(
                div()
                    .id("editor-panel")
                    .w(px(width))
                    .min_w(px(0.0))
                    .max_w(px(width))
                    .h_full()
                    .flex_shrink_0()
                    .flex()
                    .flex_col()
                    .overflow_hidden()
                    .bg(rgba(theme::editor_bg()))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|this, _event, window, _cx| {
                            window.focus(&this.editor_focus);
                            this.focus_editor_pending = false;
                        }),
                    )
                    .child(self.render_editor(width, window, cx)),
            )
            .into_any_element()
    }

    fn render_editor(&self, width: f32, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let Some(file) = self.active_file().cloned() else {
            return div()
                .flex_1()
                .flex()
                .items_center()
                .justify_center()
                .text_color(rgba(theme::muted()))
                .child(self.tr("No file open", "未打开文件"))
                .into_any_element();
        };
        let editor_focus = self.editor_focus.clone();
        let editor_entity = cx.entity();
        let image_metrics = Rc::new(Cell::new(ImageViewerMetrics::default()));
        let dirty = file.dirty();
        let mut editor_tabs = Vec::new();
        for (index, tab) in self.editors.iter().enumerate() {
            let active = index == self.active_editor;
            let label = if let Some(rest) = tab.path.strip_prefix("diff (staged): ") {
                format!(
                    "{} · staged diff",
                    rest.rsplit(['/', '\\']).next().unwrap_or(rest)
                )
            } else if let Some(rest) = tab.path.strip_prefix("diff: ") {
                format!("{} · diff", rest.rsplit(['/', '\\']).next().unwrap_or(rest))
            } else {
                tab.path
                    .rsplit(['/', '\\'])
                    .next()
                    .unwrap_or(&tab.path)
                    .to_string()
            };
            let modified = tab.dirty();
            let close_index = index;
            editor_tabs.push(
                div()
                    .id(SharedString::from(format!("editor-tab-{index}")))
                    .h_full()
                    .px_2()
                    .flex()
                    .items_center()
                    .gap_1()
                    .border_r_1()
                    .border_color(rgba(theme::border()))
                    .cursor_pointer()
                    .when(active, |this| this.bg(rgba(theme::selected())))
                    .hover(|style| style.bg(rgba(theme::hover())))
                    .on_click(cx.listener(move |this, event: &ClickEvent, _window, cx| {
                        if let Some(target) = this.position_of(index) {
                            this.remember_position(&target);
                        }
                        this.active_editor = index;
                        if let ClickEvent::Mouse(event) = event
                            && event.down.click_count >= 2
                            && let Some(file) = this.editors.get_mut(index)
                        {
                            file.tab_preview = false;
                        }
                        this.focus_editor_pending = true;
                        this.sync_git_timeline(cx, false);
                        cx.notify();
                    }))
                    .child(
                        div()
                            .text_xs()
                            .text_color(rgba(if active {
                                theme::text()
                            } else if tab.tab_preview {
                                theme::dim()
                            } else {
                                theme::muted()
                            }))
                            .child(label),
                    )
                    .when(modified, |this| {
                        this.child(div().text_xs().text_color(rgba(theme::accent())).child("●"))
                    })
                    .child(
                        div()
                            .id(SharedString::from(format!("editor-tab-close-{index}")))
                            .px_1()
                            .text_xs()
                            .text_color(rgba(theme::muted()))
                            .hover(|style| style.text_color(rgba(theme::text())))
                            .on_click(cx.listener(move |this, _event, _window, cx| {
                                cx.stop_propagation();
                                this.close_editor_at(close_index, cx);
                            }))
                            .child("×"),
                    )
                    .into_any_element(),
            );
        }
        let tabs = div()
            .h(px(26.0))
            .flex()
            .items_center()
            .overflow_hidden()
            .border_b_1()
            .border_color(rgba(theme::border()))
            .children(editor_tabs);

        // Side-by-side Git diffs get their own header and body. The working
        // tree side is editable; the header and the index side stay read-only.
        if let Some(view) = file.diff.clone() {
            let body = self.render_diff_body(&view, &file, window, cx);
            return div()
                .relative()
                .flex_1()
                .min_w(px(0.0))
                .min_h(px(0.0))
                .flex()
                .flex_col()
                .overflow_hidden()
                // Registered behind the rows so it owns text/IME input without
                // swallowing the mouse clicks that place the diff caret.
                .child(
                    canvas(
                        |_, _, _| (),
                        move |bounds, (), window, cx| {
                            window.handle_input(
                                &editor_focus,
                                ElementInputHandler::new(bounds, editor_entity.clone()),
                                cx,
                            );
                        },
                    )
                    .absolute()
                    .top_0()
                    .left_0()
                    .size_full(),
                )
                .child(tabs)
                .child(self.render_diff_header(&file, &view, cx))
                .child(body)
                .into_any_element();
        }

        let image_controls = if file.image {
            Some(self.image_zoom_controls(&image_metrics, cx))
        } else {
            None
        };
        let header = div()
            .px_2()
            .py_1()
            .flex()
            .items_center()
            .gap_2()
            .border_b_1()
            .border_color(rgba(theme::border()))
            .child(
                div()
                    .flex_1()
                    .overflow_hidden()
                    .text_sm()
                    .text_color(rgba(theme::text()))
                    .child(file.path.clone()),
            )
            .child(
                div()
                    .text_xs()
                    .text_color(rgba(theme::muted()))
                    .child(format!(
                        "{} · {} B · {}",
                        file.language,
                        file.size,
                        if file.read_only {
                            self.tr("read-only", "只读")
                        } else if file.conflict.is_some() {
                            self.tr("conflict", "有冲突")
                        } else if dirty {
                            self.tr("saving…", "保存中…")
                        } else {
                            self.tr("saved", "已保存")
                        }
                    )),
            )
            .children(image_controls)
            .when(file.language == "markdown" && !file.binary, |this| {
                this.child(
                    div()
                        .id("editor-preview-toggle")
                        .px_2()
                        .py_1()
                        .rounded_sm()
                        .text_xs()
                        .text_color(rgba(if file.preview {
                            theme::accent()
                        } else {
                            theme::muted()
                        }))
                        .cursor_pointer()
                        .hover(|style| style.bg(rgba(theme::accent_bg())))
                        .on_click(cx.listener(|this, _event, _window, cx| {
                            this.toggle_markdown_preview(cx);
                        }))
                        .child(if file.preview {
                            self.tr("Edit", "编辑")
                        } else {
                            self.tr("Preview", "预览")
                        }),
                )
            })
            .child(
                div()
                    .id("editor-fullscreen")
                    .px_2()
                    .py_1()
                    .rounded_sm()
                    .text_xs()
                    .text_color(rgba(theme::accent()))
                    .cursor_pointer()
                    .hover(|style| style.bg(rgba(theme::accent_bg())))
                    .on_click(cx.listener(|this, _event, _window, cx| {
                        this.editor_fullscreen = !this.editor_fullscreen;
                        this.focus_editor_pending = true;
                        cx.notify();
                    }))
                    .child(if self.editor_fullscreen {
                        self.tr("Restore", "还原")
                    } else {
                        self.tr("Fullscreen", "全屏")
                    }),
            )
            .child(
                div()
                    .id("close-file")
                    .px_1()
                    .text_xs()
                    .text_color(rgba(theme::muted()))
                    .cursor_pointer()
                    .hover(|style| style.text_color(rgba(theme::text())))
                    .on_click(cx.listener(|this, _event, _window, cx| {
                        this.close_open_file(cx);
                    }))
                    .child("×"),
            );

        let body = if file.binary {
            if file.image {
                self.render_image_viewer(&file, &image_metrics, cx)
            } else {
                div()
                    .flex_1()
                    .flex()
                    .items_center()
                    .justify_center()
                    .text_sm()
                    .text_color(rgba(theme::muted()))
                    .child(format!(
                        "binary file · {} B · {}",
                        file.size,
                        display_path(&file.abs_path)
                    ))
                    .into_any_element()
            }
        } else if file.preview {
            self.render_markdown_preview(&file, width)
        } else {
            let (cursor_line, cursor_col) = file.cursor_line_column();
            let mut lines = Vec::new();
            let current_match = self
                .find
                .index
                .and_then(|index| self.find.matches.get(index))
                .cloned();
            let mut line_start = 0usize;
            for (index, line) in file.text.split('\n').take(5000).enumerate() {
                let active = index == cursor_line;
                let line_no = (index + 1).to_string();
                let line_end = line_start + line.len();
                let mut highlights: Vec<(Range<usize>, HighlightStyle)> = Vec::new();
                if self.find.open {
                    for range in &self.find.matches {
                        if range.start >= line_start && range.end <= line_end {
                            highlights.push((
                                range.start - line_start..range.end - line_start,
                                find::highlight(Some(range) == current_match.as_ref()),
                            ));
                        }
                    }
                }
                let quick_diff = self
                    .quick_diff_marks
                    .get(&file.path)
                    .and_then(|marks| marks.iter().find(|mark| mark.line == index + 1))
                    .map(|mark| mark.kind);
                let gutter = div()
                    .w(px(44.0))
                    .flex_shrink_0()
                    .pr_2()
                    .text_right()
                    .text_xs()
                    .text_color(rgba(theme::dim()))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .justify_end()
                            .gap_1()
                            .child({
                                let mut marker = div().w(px(3.0)).h(px(14.0)).flex_shrink_0();
                                if let Some(kind) = quick_diff {
                                    marker = marker.bg(rgba(match kind {
                                        QuickDiffKind::Added => theme::info(),
                                        QuickDiffKind::Modified => theme::warn(),
                                        QuickDiffKind::Deleted => theme::danger(),
                                    }));
                                }
                                marker
                            })
                            .child(line_no),
                    );
                if active {
                    let cursor_byte = line
                        .char_indices()
                        .nth(cursor_col)
                        .map(|(offset, _)| offset)
                        .unwrap_or(line.len());
                    let before = line[..cursor_byte].to_string();
                    let after = line[cursor_byte..].to_string();
                    let before_highlights = find::clip(&highlights, 0, cursor_byte);
                    let after_highlights = find::clip(&highlights, cursor_byte, line.len());
                    lines.push(
                        div()
                            .flex()
                            .h(px(18.0))
                            .child(gutter)
                            .child(
                                div()
                                    .flex()
                                    .text_xs()
                                    .text_color(rgba(theme::text()))
                                    .whitespace_nowrap()
                                    .child(
                                        StyledText::new(before).with_highlights(before_highlights),
                                    )
                                    .child(div().w(px(2.0)).h(px(15.0)).bg(rgba(theme::accent())))
                                    .child(
                                        StyledText::new(after).with_highlights(after_highlights),
                                    ),
                            )
                            .into_any_element(),
                    );
                } else if highlights.is_empty() {
                    lines.push(
                        div()
                            .flex()
                            .h(px(18.0))
                            .child(gutter)
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(rgba(theme::text_secondary()))
                                    .whitespace_nowrap()
                                    .child(line.to_string()),
                            )
                            .into_any_element(),
                    );
                } else {
                    lines.push(
                        div()
                            .flex()
                            .h(px(18.0))
                            .child(gutter)
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(rgba(theme::text_secondary()))
                                    .whitespace_nowrap()
                                    .child(
                                        StyledText::new(line.to_string())
                                            .with_highlights(highlights),
                                    ),
                            )
                            .into_any_element(),
                    );
                }
                line_start = line_end + 1;
            }
            div()
                .id("editor-body")
                .flex_1()
                .min_h(px(0.0))
                .overflow_scroll()
                .track_scroll(&self.editor_scroll)
                .p_2()
                .flex()
                .flex_col()
                .font_family(TERMINAL_FONT_FAMILY)
                .cursor(CursorStyle::IBeam)
                .track_focus(&self.editor_focus)
                .on_mouse_down(MouseButton::Left, cx.listener(Self::editor_mouse_down))
                .on_key_down(cx.listener(Self::editor_key))
                .children(lines)
                .into_any_element()
        };

        div()
            .relative()
            .flex_1()
            .flex()
            .flex_col()
            .overflow_hidden()
            .when(file.truncated, |this| {
                this.child(
                    div()
                        .px_2()
                        .py_1()
                        .text_xs()
                        .text_color(rgba(theme::warn()))
                        .child(self.tr(
                            "file is larger than 5 MB; showing the first 5 MB",
                            "文件超过 5 MB，仅显示前 5 MB",
                        )),
                )
            })
            .child(tabs)
            .child(header)
            .child(
                div()
                    .relative()
                    .flex_1()
                    .min_h(px(0.0))
                    .flex()
                    .flex_col()
                    .child(body)
                    .when(self.find.open, |this| this.child(self.render_find_bar(cx))),
            )
            .when(file.error.is_some(), |this| {
                this.child(
                    div()
                        .p_2()
                        .bg(rgba(theme::danger_bg()))
                        .text_xs()
                        .text_color(rgba(theme::danger_text()))
                        .child(file.error.clone().unwrap_or_default()),
                )
            })
            .when(file.conflict.is_some(), |this| {
                let conflict = file.conflict.clone().unwrap_or(ConflictState {
                    current_etag: String::new(),
                    mtime: 0,
                    size: 0,
                });
                this.child(
                    div()
                        .p_2()
                        .border_t_1()
                        .border_color(rgba(theme::border()))
                        .flex()
                        .items_center()
                        .gap_2()
                        .bg(rgba(theme::warn_bg()))
                        .child(
                            div()
                                .flex_1()
                                .text_xs()
                                .text_color(rgba(theme::warn()))
                                .child(format!(
                                    "changed on disk ({} B, mtime {}, etag {})",
                                    conflict.size, conflict.mtime, conflict.current_etag
                                )),
                        )
                        .child(
                            div()
                                .id("conflict-reload")
                                .px_2()
                                .py_1()
                                .text_xs()
                                .cursor_pointer()
                                .on_click(cx.listener(|this, _event, _window, cx| {
                                    if let Some(path) =
                                        this.active_file().map(|file| file.path.clone())
                                    {
                                        if let Some(fs) = this.fs.as_ref() {
                                            if let Ok(content) = fs.read_file(&path) {
                                                this.set_active_file(
                                                    OpenFile::from_content(content),
                                                    false,
                                                    cx,
                                                );
                                            }
                                        }
                                    }
                                    cx.notify();
                                }))
                                .child(self.tr("Reload", "重新加载")),
                        )
                        .child(
                            div()
                                .id("conflict-force")
                                .px_2()
                                .py_1()
                                .text_xs()
                                .text_color(rgba(theme::danger()))
                                .cursor_pointer()
                                .on_click(cx.listener(|this, _event, _window, cx| {
                                    this.save_open_file(true, cx);
                                }))
                                .child(self.tr("Force", "强制")),
                        ),
                )
            })
            .when(file.external_change.is_some() || file.orphan, |this| {
                let deleted = file.orphan;
                let message = if deleted {
                    self.tr(
                        "This file was deleted on disk. The buffer is kept.",
                        "文件已在磁盘上删除，缓冲区仍保留。",
                    )
                } else {
                    self.tr(
                        "This file changed on disk. Reload or keep your edits.",
                        "文件已在磁盘上修改；可重新加载或保留当前编辑。",
                    )
                };
                this.child(
                    div()
                        .p_2()
                        .border_t_1()
                        .border_color(rgba(theme::border()))
                        .flex()
                        .items_center()
                        .gap_2()
                        .bg(rgba(theme::warn_bg()))
                        .child(
                            div()
                                .flex_1()
                                .text_xs()
                                .text_color(rgba(theme::warn()))
                                .child(message),
                        )
                        .when(!deleted, |this| {
                            this.child(
                                div()
                                    .id("external-reload")
                                    .px_2()
                                    .py_1()
                                    .text_xs()
                                    .cursor_pointer()
                                    .on_click(cx.listener(|this, _event, _window, cx| {
                                        this.reload_active_from_disk(cx);
                                    }))
                                    .child(self.tr("Reload", "重新加载")),
                            )
                        })
                        .child(
                            div()
                                .id("external-keep")
                                .px_2()
                                .py_1()
                                .text_xs()
                                .text_color(rgba(theme::accent()))
                                .cursor_pointer()
                                .on_click(cx.listener(|this, _event, _window, cx| {
                                    if let Some(file) = this.active_file_mut() {
                                        file.external_change = None;
                                    }
                                    cx.notify();
                                }))
                                .child(self.tr("Keep", "保留")),
                        )
                        .child(
                            div()
                                .id("external-save")
                                .px_2()
                                .py_1()
                                .text_xs()
                                .text_color(rgba(theme::danger()))
                                .cursor_pointer()
                                .on_click(cx.listener(|this, _event, _window, cx| {
                                    this.save_open_file(true, cx);
                                }))
                                .child(self.tr("Overwrite", "覆盖保存")),
                        ),
                )
            })
            .child(
                canvas(
                    |_, _, _| (),
                    move |bounds, (), window, cx| {
                        window.handle_input(
                            &editor_focus,
                            ElementInputHandler::new(bounds, editor_entity.clone()),
                            cx,
                        );
                    },
                )
                .absolute()
                .top_0()
                .left_0()
                .size_full(),
            )
            .into_any_element()
    }

    /// Header for the side-by-side diff tab: file identity, change navigation,
    /// per-file discard, fullscreen and close.
    fn render_diff_header(
        &self,
        file: &OpenFile,
        view: &Rc<RefCell<DiffView>>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let borrowed = view.borrow();
        let diff = &borrowed.diff;
        let total = diff.hunks.len();
        let current = borrowed.current_hunk.map(|index| index + 1).unwrap_or(0);
        let busy = borrowed.busy;
        let error = borrowed.error.clone();
        let staged = diff.staged;
        let old_label = if diff.old_exists {
            if staged {
                self.tr("HEAD", "HEAD")
            } else {
                self.tr("Index", "暂存区")
            }
        } else {
            self.tr("(empty)", "（空）")
        };
        let new_label = if diff.new_exists {
            if staged {
                self.tr("Index", "暂存区")
            } else {
                self.tr("Working tree", "工作区")
            }
        } else {
            self.tr("(deleted)", "（已删除）")
        };
        let stats = format!("+{} −{}", diff.additions, diff.deletions);
        let busy_label = busy.then(|| self.tr("applying…", "正在应用…"));

        div()
            .flex()
            .flex_col()
            .min_w(px(0.0))
            .overflow_hidden()
            .border_b_1()
            .border_color(rgba(theme::border()))
            .child(
                div()
                    .px_2()
                    .py_1()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(0.0))
                            .overflow_hidden()
                            .flex()
                            .flex_col()
                            .child(
                                div()
                                    .whitespace_nowrap()
                                    .text_sm()
                                    .text_color(rgba(theme::text()))
                                    .child(diff.path.clone()),
                            )
                            .child(
                                div()
                                    .whitespace_nowrap()
                                    .text_xs()
                                    .text_color(rgba(theme::muted()))
                                    .child(format!("{old_label} → {new_label} · {stats}")),
                            ),
                    )
                    .when(busy_label.is_some(), |this| {
                        this.child(
                            div()
                                .text_xs()
                                .text_color(rgba(theme::accent()))
                                .child(busy_label.clone().unwrap_or_default()),
                        )
                    })
                    .when(total > 0, |this| {
                        this.child(
                            div()
                                .flex()
                                .items_center()
                                .gap_1()
                                .child(
                                    div()
                                        .id("diff-prev")
                                        .px_1()
                                        .rounded_sm()
                                        .text_xs()
                                        .text_color(rgba(theme::muted()))
                                        .cursor_pointer()
                                        .hover(|style| {
                                            style
                                                .bg(rgba(theme::hover()))
                                                .text_color(rgba(theme::text()))
                                        })
                                        .on_click(cx.listener(|this, _event, _window, cx| {
                                            this.diff_nav(-1, cx);
                                        }))
                                        .child("↑"),
                                )
                                .child(
                                    div()
                                        .w(px(52.0))
                                        .text_center()
                                        .text_xs()
                                        .text_color(rgba(theme::text_secondary()))
                                        .child(format!("{current} / {total}")),
                                )
                                .child(
                                    div()
                                        .id("diff-next")
                                        .px_1()
                                        .rounded_sm()
                                        .text_xs()
                                        .text_color(rgba(theme::muted()))
                                        .cursor_pointer()
                                        .hover(|style| {
                                            style
                                                .bg(rgba(theme::hover()))
                                                .text_color(rgba(theme::text()))
                                        })
                                        .on_click(cx.listener(|this, _event, _window, cx| {
                                            this.diff_nav(1, cx);
                                        }))
                                        .child("↓"),
                                ),
                        )
                    })
                    .child(
                        div()
                            .id("diff-fullscreen")
                            .px_2()
                            .py_1()
                            .rounded_sm()
                            .text_xs()
                            .text_color(rgba(theme::accent()))
                            .cursor_pointer()
                            .hover(|style| style.bg(rgba(theme::accent_bg())))
                            .on_click(cx.listener(|this, _event, _window, cx| {
                                this.editor_fullscreen = !this.editor_fullscreen;
                                this.focus_editor_pending = true;
                                cx.notify();
                            }))
                            .child(if self.editor_fullscreen {
                                self.tr("Restore", "还原")
                            } else {
                                self.tr("Fullscreen", "全屏")
                            }),
                    )
                    .child(
                        div()
                            .id("diff-close")
                            .px_1()
                            .text_xs()
                            .text_color(rgba(theme::muted()))
                            .cursor_pointer()
                            .hover(|style| style.text_color(rgba(theme::text())))
                            .on_click(cx.listener(|this, _event, _window, cx| {
                                this.close_open_file(cx);
                            }))
                            .child("×"),
                    ),
            )
            .when(error.is_some(), |this| {
                this.child(
                    div()
                        .px_2()
                        .py_1()
                        .text_xs()
                        .text_color(rgba(theme::danger_text()))
                        .bg(rgba(theme::danger_bg()))
                        .child(error.clone().unwrap_or_default()),
                )
            })
            .when(file.error.is_some(), |this| {
                this.child(
                    div()
                        .px_2()
                        .py_1()
                        .text_xs()
                        .text_color(rgba(theme::danger_text()))
                        .bg(rgba(theme::danger_bg()))
                        .child(file.error.clone().unwrap_or_default()),
                )
            })
            .when(file.conflict.is_some(), |this| {
                this.child(
                    div()
                        .px_2()
                        .py_1()
                        .text_xs()
                        .text_color(rgba(theme::warn()))
                        .bg(rgba(theme::warn_bg()))
                        .child(self.tr(
                            "file changed on disk; saving is paused",
                            "文件已在磁盘上变化，保存已暂停",
                        )),
                )
            })
            .into_any_element()
    }

    /// Side-by-side body: a column header plus a scroll area whose direct
    /// children are diff rows and one collapsible child per unchanged gap.
    fn render_diff_body(
        &self,
        view: &Rc<RefCell<DiffView>>,
        file: &OpenFile,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let borrowed = view.borrow();
        let diff = &borrowed.diff;
        let tab_index = self.active_editor;
        let staged = diff.staged;
        let editable = !file.read_only && !file.binary && !file.truncated;
        let working_lines = working_lines(&file.text);
        // The diff caret is shown for the active tab even while the OS window
        // focus is on another pane; clicking a right-side row sets it.
        let cursor = if editable {
            let (line, column) = file.cursor_line_column();
            Some((line + 1, column))
        } else {
            None
        };
        let old_label = if diff.old_exists {
            if staged {
                self.tr("HEAD", "HEAD")
            } else {
                self.tr("Index", "暂存区")
            }
        } else {
            self.tr("(empty)", "（空）")
        };
        let new_label = if diff.new_exists {
            if staged {
                self.tr("Index", "暂存区")
            } else {
                self.tr("Working tree", "工作区")
            }
        } else {
            self.tr("(deleted)", "（已删除）")
        };

        if diff.binary {
            return div()
                .flex_1()
                .flex()
                .items_center()
                .justify_center()
                .text_sm()
                .text_color(rgba(theme::muted()))
                .child(self.tr(
                    "binary or non-UTF-8 file; no side-by-side diff",
                    "二进制或非 UTF-8 文件，无法并排对比",
                ))
                .into_any_element();
        }
        if diff.truncated {
            return div()
                .flex_1()
                .flex()
                .items_center()
                .justify_center()
                .text_sm()
                .text_color(rgba(theme::warn()))
                .child(self.tr(
                    "file is too large for a side-by-side diff",
                    "文件过大，无法并排对比",
                ))
                .into_any_element();
        }
        if diff.hunks.is_empty() {
            return div()
                .flex_1()
                .flex()
                .items_center()
                .justify_center()
                .text_sm()
                .text_color(rgba(theme::muted()))
                .child(self.tr("no textual changes", "没有文本更改"))
                .into_any_element();
        }

        let column_header = div()
            .flex()
            .h(px(22.0))
            .flex_shrink_0()
            .items_center()
            .border_b_1()
            .border_color(rgba(theme::border()))
            .bg(rgba(theme::panel_alt()))
            .child(
                div()
                    .flex_1()
                    .min_w(px(0.0))
                    .px_2()
                    .text_xs()
                    .text_color(rgba(theme::muted()))
                    .child(old_label),
            )
            .child(div().w(px(24.0)).flex_shrink_0())
            .child(
                div()
                    .flex_1()
                    .min_w(px(0.0))
                    .px_2()
                    .text_xs()
                    .text_color(rgba(theme::muted()))
                    .child(new_label),
            );

        let mut children: Vec<AnyElement> = Vec::new();
        for (hunk_index, hunk) in diff.hunks.iter().enumerate() {
            if hunk_index > 0 {
                let previous = &diff.hunks[hunk_index - 1];
                children.push(self.render_diff_gap(view, diff, hunk_index - 1, previous, hunk, cx));
            }
            for row_index in hunk.first_row..hunk.last_row {
                let row = &diff.rows[row_index];
                let show_revert = row_index == hunk.first_change_row;
                children.push(self.render_diff_row(
                    row,
                    tab_index,
                    show_revert.then_some(hunk_index),
                    &working_lines,
                    cursor,
                    editable,
                    cx,
                ));
            }
        }

        div()
            .flex_1()
            .min_w(px(0.0))
            .min_h(px(0.0))
            .flex()
            .flex_col()
            .overflow_hidden()
            .child(column_header)
            .child(
                div()
                    .id("diff-scroll")
                    .flex_1()
                    .min_w(px(0.0))
                    .min_h(px(0.0))
                    .overflow_y_scroll()
                    .track_scroll(&self.editor_scroll)
                    .track_focus(&self.editor_focus)
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|this, _event, window, _cx| {
                            window.focus(&this.editor_focus);
                            this.focus_editor_pending = false;
                        }),
                    )
                    .on_key_down(cx.listener(Self::editor_key))
                    .font_family(TERMINAL_FONT_FAMILY)
                    .flex()
                    .flex_col()
                    .children(children),
            )
            .into_any_element()
    }

    fn render_diff_row(
        &self,
        row: &DiffRow,
        tab_index: usize,
        revert_hunk: Option<usize>,
        working_lines: &[&str],
        cursor: Option<(usize, usize)>,
        editable: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let removed = matches!(row.kind, DiffRowKind::Removed | DiffRowKind::Modified);
        let added = matches!(row.kind, DiffRowKind::Added | DiffRowKind::Modified);
        let left_color = if removed {
            theme::danger_text()
        } else {
            theme::text_secondary()
        };
        let right_color = if added {
            theme::success_text()
        } else {
            theme::text_secondary()
        };
        let left_bg = removed.then(|| theme::diff_removed_bg());
        let right_bg = added.then(|| theme::diff_added_bg());
        let left_text = row.old_text.as_deref().unwrap_or("");
        // The right side is the live working-tree file, not a snapshot from the
        // last diff, so typing appears immediately.
        let right_text = row
            .new_line
            .and_then(|line| working_lines.get(line.saturating_sub(1)).copied())
            .unwrap_or_else(|| row.new_text.as_deref().unwrap_or(""));
        // VS Code-style inline diff: the line keeps its light added/removed
        // tint, and only the changed span (including a single space) gets the
        // stronger shade.
        let (left_highlight, right_highlight) = if row.kind == DiffRowKind::Modified {
            let (old_range, new_range) = changed_char_ranges(left_text, right_text);
            let left =
                (!old_range.is_empty()).then(|| (old_range, theme::diff_removed_highlight_bg()));
            let right =
                (!new_range.is_empty()).then(|| (new_range, theme::diff_added_highlight_bg()));
            (left, right)
        } else {
            (None, None)
        };
        let left_content = diff_span_text(left_text, left_highlight, left_color);
        let active_cursor = cursor.filter(|(line, _)| row.new_line == Some(*line));
        let right_content = if let Some((_, column)) = active_cursor {
            diff_cursor_text(right_text, column, right_color)
        } else {
            diff_span_text(right_text, right_highlight, right_color)
        };
        let click_line = row.new_line;

        let left = div()
            .flex()
            .flex_1()
            .min_w(px(0.0))
            .h_full()
            .overflow_hidden()
            .when_some(left_bg, |this, color| this.bg(rgba(color)))
            .child(diff_gutter(row.old_line, removed))
            .child(
                div()
                    .flex_1()
                    .min_w(px(0.0))
                    .overflow_hidden()
                    .whitespace_nowrap()
                    .text_xs()
                    .text_color(rgba(left_color))
                    .child(left_content),
            );
        let right = div()
            .flex()
            .flex_1()
            .min_w(px(0.0))
            .h_full()
            .overflow_hidden()
            .when_some(right_bg, |this, color| this.bg(rgba(color)))
            .child(diff_gutter(row.new_line, added))
            .child(
                div()
                    .flex_1()
                    .min_w(px(0.0))
                    .overflow_hidden()
                    .whitespace_nowrap()
                    .text_xs()
                    .text_color(rgba(right_color))
                    .child(right_content),
            )
            .when(editable, |this| {
                this.on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |this, event: &MouseDownEvent, window, cx| {
                        let Some(line) = click_line else {
                            return;
                        };
                        let bounds = this.editor_scroll.bounds();
                        let Some(file) = this.active_file_mut() else {
                            return;
                        };
                        let width = f32::from(bounds.size.width);
                        let text_left =
                            f32::from(bounds.origin.x) + (width - 24.0) * 0.5 + 24.0 + 38.0;
                        // Keep the caret inside the visible half even when the
                        // font's real advance is a little wider than our
                        // estimate; otherwise long lines park it past the clip.
                        let right_width = ((width - 24.0) * 0.5 - 38.0).max(EDITOR_CHAR_WIDTH);
                        let max_column =
                            ((right_width - 10.0).max(0.0) / EDITOR_CHAR_WIDTH).floor() as usize;
                        let column = (((f32::from(event.position.x) - text_left).max(0.0)
                            / EDITOR_CHAR_WIDTH)
                            .round() as usize)
                            .min(max_column);
                        let line_chars = file
                            .text
                            .split('\n')
                            .nth(line.saturating_sub(1))
                            .map(|text| text.chars().count())
                            .unwrap_or(0);
                        file.cursor =
                            line_column_offset(&file.text, line - 1, column.min(line_chars));
                        window.focus(&this.editor_focus);
                        this.focus_editor_pending = false;
                        cx.stop_propagation();
                        cx.notify();
                    }),
                )
            });

        let middle = match revert_hunk {
            Some(hunk_index) => div()
                .id(SharedString::from(format!(
                    "diff-revert-{tab_index}-{hunk_index}"
                )))
                .w(px(24.0))
                .h_full()
                .flex_shrink_0()
                .flex()
                .items_center()
                .justify_center()
                .text_sm()
                .text_color(rgba(theme::accent()))
                .cursor_pointer()
                .hover(|style| style.text_color(rgba(theme::danger())))
                .on_click(cx.listener(move |this, _event, _window, cx| {
                    cx.stop_propagation();
                    this.diff_revert_hunk(tab_index, hunk_index, cx);
                }))
                .child("→")
                .into_any_element(),
            None => div()
                .w(px(24.0))
                .h_full()
                .flex_shrink_0()
                .flex()
                .items_center()
                .justify_center()
                .child(div().w(px(1.0)).h_full().bg(rgba(theme::border_soft())))
                .into_any_element(),
        };

        div()
            .flex()
            .h(px(18.0))
            .flex_shrink_0()
            .w_full()
            .child(left)
            .child(middle)
            .child(right)
            .into_any_element()
    }

    /// A collapsed "N unchanged lines" bar, expandable into real context rows.
    fn render_diff_gap(
        &self,
        view: &Rc<RefCell<DiffView>>,
        diff: &FileDiff,
        gap_index: usize,
        previous: &DiffHunk,
        next: &DiffHunk,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let old_start = previous.old_start + previous.old_len;
        let new_start = previous.new_start + previous.new_len;
        let count = next.old_start.saturating_sub(old_start);
        if count == 0 {
            return div().into_any_element();
        }
        let expanded = view.borrow().expanded_gaps.contains(&gap_index);
        let gap_view = view.clone();
        let label = if expanded {
            format!("⌃ {} {}", count, self.tr("unchanged lines", "行未更改"))
        } else {
            format!("⋯ {} {}", count, self.tr("unchanged lines", "行未更改"))
        };
        let mut lines: Vec<AnyElement> = Vec::new();
        if expanded {
            for offset in 0..count {
                let old_line = old_start + offset;
                let new_line = new_start + offset;
                lines.push(diff_context_row(
                    old_line + 1,
                    new_line + 1,
                    diff.old_lines.get(old_line),
                    diff.new_lines.get(new_line),
                ));
            }
        }
        div()
            .id(SharedString::from(format!("diff-gap-{gap_index}")))
            .flex_shrink_0()
            .flex()
            .flex_col()
            .child(
                div()
                    .id(SharedString::from(format!("diff-gap-toggle-{gap_index}")))
                    .h(px(20.0))
                    .flex_shrink_0()
                    .flex()
                    .items_center()
                    .gap_2()
                    .px_2()
                    .bg(rgba(theme::panel_alt()))
                    .border_b_1()
                    .border_t_1()
                    .border_color(rgba(theme::border_soft()))
                    .text_xs()
                    .text_color(rgba(theme::muted()))
                    .cursor_pointer()
                    .hover(|style| style.bg(rgba(theme::hover())))
                    .on_click(cx.listener(move |_this, _event, _window, cx| {
                        let mut borrowed = gap_view.borrow_mut();
                        if !borrowed.expanded_gaps.remove(&gap_index) {
                            borrowed.expanded_gaps.insert(gap_index);
                        }
                        drop(borrowed);
                        cx.notify();
                    }))
                    .child(label),
            )
            .children(lines)
            .into_any_element()
    }

    /// Zoom controls shown in the editor header while an image is open.
    fn image_zoom_controls(
        &self,
        metrics: &Rc<Cell<ImageViewerMetrics>>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let label = match self.active_file().and_then(|file| file.image_zoom) {
            Some(zoom) => format!("{:.0}%", zoom * 100.0),
            None => self.tr("Fit", "适应"),
        };
        let metrics_out = metrics.clone();
        let metrics_in = metrics.clone();
        div()
            .flex()
            .flex_shrink_0()
            .items_center()
            .gap_1()
            .child(
                div()
                    .id("image-zoom-out")
                    .px_2()
                    .py_1()
                    .rounded_sm()
                    .text_xs()
                    .text_color(rgba(theme::muted()))
                    .cursor_pointer()
                    .hover(|style| style.bg(rgba(theme::hover())))
                    .on_click(cx.listener(move |this, _event, _window, cx| {
                        this.image_zoom_by(1.0 / IMAGE_ZOOM_BUTTON_STEP, &metrics_out, cx);
                    }))
                    .child("−"),
            )
            .child(
                div()
                    .w(px(42.0))
                    .text_center()
                    .text_xs()
                    .text_color(rgba(theme::text_secondary()))
                    .child(label),
            )
            .child(
                div()
                    .id("image-zoom-in")
                    .px_2()
                    .py_1()
                    .rounded_sm()
                    .text_xs()
                    .text_color(rgba(theme::muted()))
                    .cursor_pointer()
                    .hover(|style| style.bg(rgba(theme::hover())))
                    .on_click(cx.listener(move |this, _event, _window, cx| {
                        this.image_zoom_by(IMAGE_ZOOM_BUTTON_STEP, &metrics_in, cx);
                    }))
                    .child("+"),
            )
            .child(
                div()
                    .id("image-zoom-actual")
                    .px_2()
                    .py_1()
                    .rounded_sm()
                    .text_xs()
                    .text_color(rgba(theme::muted()))
                    .cursor_pointer()
                    .hover(|style| style.bg(rgba(theme::hover())))
                    .on_click(cx.listener(|this, _event, _window, cx| {
                        this.image_set_zoom(Some(1.0), cx);
                    }))
                    .child("1:1"),
            )
            .child(
                div()
                    .id("image-zoom-fit")
                    .px_2()
                    .py_1()
                    .rounded_sm()
                    .text_xs()
                    .text_color(rgba(theme::muted()))
                    .cursor_pointer()
                    .hover(|style| style.bg(rgba(theme::hover())))
                    .on_click(cx.listener(|this, _event, _window, cx| {
                        this.image_set_zoom(None, cx);
                    }))
                    .child(self.tr("Fit", "适应")),
            )
            .into_any_element()
    }

    /// The image body. A canvas is used instead of `gpui::img()` so the bitmap
    /// can be fitted to the available rectangle (and zoomed/panned) instead of
    /// being laid out at its native pixel size.
    fn render_image_viewer(
        &self,
        file: &OpenFile,
        metrics: &Rc<Cell<ImageViewerMetrics>>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let path = file.abs_path.clone();
        let source_path = file.path.clone();
        let is_svg = path
            .extension()
            .and_then(|extension| extension.to_str())
            .is_some_and(|extension| extension.eq_ignore_ascii_case("svg"));
        let zoom = file.image_zoom;
        let pan = (f32::from(file.image_pan.x), f32::from(file.image_pan.y));
        let metrics_prepaint = metrics.clone();
        let metrics_paint = metrics.clone();
        let metrics_wheel = metrics.clone();
        let metrics_drag = metrics.clone();
        let animation = self.image_animation.clone();

        let canvas = canvas(
            move |bounds, window, cx| {
                let resource = Resource::from(path.clone());
                let data = window.use_asset::<ImgResourceLoader>(&resource, cx);
                if let Some(Ok(data)) = &data {
                    let natural = {
                        let size = data.size(0);
                        let factor = if is_svg { IMAGE_SVG_SUPERSAMPLE } else { 1.0 };
                        (
                            i32::from(size.width) as f32 / factor,
                            i32::from(size.height) as f32 / factor,
                        )
                    };
                    let viewport = (f32::from(bounds.size.width), f32::from(bounds.size.height));
                    let scale = match zoom {
                        Some(zoom) => zoom.clamp(IMAGE_MIN_SCALE, IMAGE_MAX_SCALE),
                        None => image_fit_scale(viewport, natural),
                    };
                    let content = (natural.0 * scale, natural.1 * scale);
                    let (pan_x, pan_y) = image_clamp_pan(pan, content, viewport);
                    metrics_prepaint.set(ImageViewerMetrics {
                        left: f32::from(bounds.origin.x),
                        top: f32::from(bounds.origin.y),
                        width: viewport.0,
                        height: viewport.1,
                        natural_width: natural.0,
                        natural_height: natural.1,
                        scale,
                        pan_x,
                        pan_y,
                        loaded: true,
                    });
                }
                data
            },
            move |bounds, data, window, _cx| {
                let Some(Ok(data)) = data else {
                    return;
                };
                let frame_metrics = metrics_paint.get();
                if frame_metrics.natural_width <= 0.0 || frame_metrics.natural_height <= 0.0 {
                    return;
                }
                let width = frame_metrics.natural_width * frame_metrics.scale;
                let height = frame_metrics.natural_height * frame_metrics.scale;
                let x = f32::from(bounds.origin.x)
                    + (f32::from(bounds.size.width) - width) * 0.5
                    + frame_metrics.pan_x;
                let y = f32::from(bounds.origin.y)
                    + (f32::from(bounds.size.height) - height) * 0.5
                    + frame_metrics.pan_y;
                let frame = image_frame_index(&animation, &source_path, &data, window);
                let _ = window.paint_image(
                    Bounds::new(
                        Point { x: px(x), y: px(y) },
                        Size::new(px(width), px(height)),
                    ),
                    Corners::default(),
                    data,
                    frame,
                    false,
                );
            },
        )
        .absolute()
        .top_0()
        .left_0()
        .size_full();

        div()
            .id("image-viewer")
            .relative()
            .flex_1()
            .w_full()
            .min_h(px(0.0))
            .overflow_hidden()
            .cursor(if self.image_drag_origin.is_some() {
                CursorStyle::ClosedHand
            } else {
                CursorStyle::OpenHand
            })
            .on_scroll_wheel(cx.listener(move |this, event, _window, cx| {
                this.image_on_wheel(event, &metrics_wheel, cx);
            }))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, event: &MouseDownEvent, _window, cx| {
                    if event.click_count >= 2 {
                        // Double click is the usual "back to fit" gesture.
                        this.image_set_zoom(None, cx);
                        this.image_drag_origin = None;
                    } else {
                        this.image_drag_origin = this
                            .active_file()
                            .map(|file| (event.position, file.image_pan));
                    }
                }),
            )
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(|this, _event, _window, cx| {
                    if this.image_drag_origin.take().is_some() {
                        cx.notify();
                    }
                }),
            )
            .on_mouse_up_out(
                MouseButton::Left,
                cx.listener(|this, _event, _window, cx| {
                    if this.image_drag_origin.take().is_some() {
                        cx.notify();
                    }
                }),
            )
            .on_drag(ImagePanDrag, |_, _, _, cx| cx.new(|_| ImagePanGhost))
            .on_drag_move::<ImagePanDrag>(cx.listener(
                move |this, event: &gpui::DragMoveEvent<ImagePanDrag>, _window, cx| {
                    this.image_on_drag(event.event.position, &metrics_drag, cx);
                },
            ))
            .child(canvas)
            .into_any_element()
    }

    /// Ctrl+wheel zooms around the pointer; a plain wheel pans a zoomed image.
    fn image_on_wheel(
        &mut self,
        event: &gpui::ScrollWheelEvent,
        metrics: &Rc<Cell<ImageViewerMetrics>>,
        cx: &mut Context<Self>,
    ) {
        let metrics = metrics.get();
        if metrics.natural_width <= 0.0
            || metrics.natural_height <= 0.0
            || metrics.width <= 0.0
            || metrics.height <= 0.0
        {
            return;
        }
        let viewport = (metrics.width, metrics.height);
        // Several notches can arrive between two frames. The painted metrics
        // are one frame old, so take the live zoom/pan from the file and only
        // use the painted metrics for the bitmap size and the viewer bounds.
        let (current_scale, stored_pan) = match self.active_file() {
            Some(file) => (
                file.image_zoom.unwrap_or(metrics.scale),
                (f32::from(file.image_pan.x), f32::from(file.image_pan.y)),
            ),
            None => (metrics.scale, (metrics.pan_x, metrics.pan_y)),
        };
        let content = (
            metrics.natural_width * current_scale,
            metrics.natural_height * current_scale,
        );
        let base_pan = image_clamp_pan(stored_pan, content, viewport);
        let (delta_x, delta_y) = match event.delta {
            ScrollDelta::Lines(delta) => (f32::from(delta.x) * 20.0, f32::from(delta.y) * 20.0),
            ScrollDelta::Pixels(delta) => (f32::from(delta.x), f32::from(delta.y)),
        };
        if event.modifiers.control {
            if delta_y == 0.0 {
                return;
            }
            let notches = match event.delta {
                ScrollDelta::Lines(delta) => f32::from(delta.y) / 3.0,
                ScrollDelta::Pixels(delta) => f32::from(delta.y) / 100.0,
            };
            let target = (current_scale * IMAGE_ZOOM_STEP.powf(notches))
                .clamp(IMAGE_MIN_SCALE, IMAGE_MAX_SCALE);
            if (target - current_scale).abs() < 0.0001 {
                return;
            }
            let cursor = (
                f32::from(event.position.x) - (metrics.left + metrics.width * 0.5),
                f32::from(event.position.y) - (metrics.top + metrics.height * 0.5),
            );
            let new_content = (
                metrics.natural_width * target,
                metrics.natural_height * target,
            );
            let (pan_x, pan_y) = image_clamp_pan(
                image_anchor_zoom(cursor, base_pan, current_scale, target),
                new_content,
                viewport,
            );
            if let Some(file) = self.active_file_mut() {
                file.image_zoom = Some(target);
                file.image_pan = Point {
                    x: px(pan_x),
                    y: px(pan_y),
                };
            }
        } else {
            if delta_x == 0.0 && delta_y == 0.0 {
                return;
            }
            if content.0 <= viewport.0 && content.1 <= viewport.1 {
                return;
            }
            let (pan_x, pan_y) = image_clamp_pan(
                (base_pan.0 + delta_x, base_pan.1 + delta_y),
                content,
                viewport,
            );
            if let Some(file) = self.active_file_mut() {
                file.image_pan = Point {
                    x: px(pan_x),
                    y: px(pan_y),
                };
            }
        }
        cx.stop_propagation();
        cx.notify();
    }

    fn image_on_drag(
        &mut self,
        position: Point<Pixels>,
        metrics: &Rc<Cell<ImageViewerMetrics>>,
        cx: &mut Context<Self>,
    ) {
        let Some((origin, start_pan)) = self.image_drag_origin else {
            return;
        };
        let metrics = metrics.get();
        if metrics.natural_width <= 0.0
            || metrics.natural_height <= 0.0
            || metrics.width <= 0.0
            || metrics.height <= 0.0
        {
            return;
        }
        let dx = f32::from(position.x) - f32::from(origin.x);
        let dy = f32::from(position.y) - f32::from(origin.y);
        let content = (
            metrics.natural_width * metrics.scale,
            metrics.natural_height * metrics.scale,
        );
        let (pan_x, pan_y) = image_clamp_pan(
            (f32::from(start_pan.x) + dx, f32::from(start_pan.y) + dy),
            content,
            (metrics.width, metrics.height),
        );
        if let Some(file) = self.active_file_mut() {
            file.image_pan = Point {
                x: px(pan_x),
                y: px(pan_y),
            };
        }
        cx.notify();
    }

    /// Multiply the current absolute scale by `factor`, keeping the centre of
    /// the viewer fixed. Until the bitmap has been decoded there is no scale to
    /// multiply, so the click is ignored.
    fn image_zoom_by(
        &mut self,
        factor: f32,
        metrics: &Rc<Cell<ImageViewerMetrics>>,
        cx: &mut Context<Self>,
    ) {
        let metrics = metrics.get();
        if !metrics.loaded
            || metrics.scale <= 0.0
            || metrics.natural_width <= 0.0
            || metrics.width <= 0.0
            || metrics.height <= 0.0
        {
            return;
        }
        // Rapid clicks can land between frames; the file holds the newest
        // scale, the painted metrics only the last frame's.
        let (current, stored_pan) = match self.active_file() {
            Some(file) => (
                file.image_zoom.unwrap_or(metrics.scale),
                (f32::from(file.image_pan.x), f32::from(file.image_pan.y)),
            ),
            None => (metrics.scale, (metrics.pan_x, metrics.pan_y)),
        };
        let target = (current * factor).clamp(IMAGE_MIN_SCALE, IMAGE_MAX_SCALE);
        if (target - current).abs() < 0.0001 {
            return;
        }
        let viewport = (metrics.width, metrics.height);
        let visible_content = (
            metrics.natural_width * current,
            metrics.natural_height * current,
        );
        let base_pan = image_clamp_pan(stored_pan, visible_content, viewport);
        let content = (
            metrics.natural_width * target,
            metrics.natural_height * target,
        );
        let (pan_x, pan_y) = image_clamp_pan(
            image_anchor_zoom((0.0, 0.0), base_pan, current, target),
            content,
            viewport,
        );
        if let Some(file) = self.active_file_mut() {
            file.image_zoom = Some(target);
            file.image_pan = Point {
                x: px(pan_x),
                y: px(pan_y),
            };
        }
        cx.notify();
    }

    /// `None` returns to fit-to-window, `Some(scale)` pins an absolute scale.
    fn image_set_zoom(&mut self, zoom: Option<f32>, cx: &mut Context<Self>) {
        if let Some(file) = self.active_file_mut() {
            file.image_zoom = zoom.map(|zoom| zoom.clamp(IMAGE_MIN_SCALE, IMAGE_MAX_SCALE));
            file.image_pan = Point::default();
            cx.notify();
        }
    }

    fn sidebar(&self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let active_workspace_id = self.workspaces.active_id().map(str::to_string);
        let workspaces_empty = self.workspaces.workspaces().is_empty();
        let mut workspace_groups = Vec::new();
        for workspace in self.workspaces.workspaces() {
            let is_active = active_workspace_id.as_deref() == Some(workspace.id.as_str());
            let sessions = if is_active {
                collect_sidebar_sessions(
                    &workspace.id,
                    &self.layout,
                    Some(&self.panes),
                    None,
                    true,
                    cx,
                )
            } else if let Some(space) = self.spaces.get(&workspace.id) {
                collect_sidebar_sessions(
                    &workspace.id,
                    &space.layout,
                    Some(&space.panes),
                    None,
                    false,
                    cx,
                )
            } else if let Some(stored) = self.stored_layouts.spaces.get(&workspace.id) {
                collect_sidebar_sessions(
                    &workspace.id,
                    &stored.layout,
                    None,
                    Some(stored),
                    false,
                    cx,
                )
            } else {
                Vec::new()
            };
            let session_count = sessions.len();
            let expanded = !self.collapsed_workspaces.contains(&workspace.id);
            let workspace_id = workspace.id.clone();
            let toggle_id = workspace.id.clone();
            let remove_id = workspace.id.clone();
            let workspace_name = workspace.name.clone();
            let root = display_path(&workspace.root);
            let root = if root.chars().count() > 30 {
                format!(
                    "…{}",
                    root.chars()
                        .rev()
                        .take(29)
                        .collect::<String>()
                        .chars()
                        .rev()
                        .collect::<String>()
                )
            } else {
                root
            };

            let header = div()
                .id(SharedString::from(format!("workspace-{}", workspace.id)))
                .mx_2()
                .px_1()
                .py_1()
                .rounded_md()
                .flex()
                .items_center()
                .gap_1()
                .cursor_pointer()
                .when(is_active, |this| this.bg(rgba(theme::selected())))
                .hover(|style| style.bg(rgba(theme::hover())))
                .on_click(cx.listener(move |this, _event, window, cx| {
                    this.switch_workspace(&workspace_id, window, cx);
                }))
                .child(
                    div()
                        .id(SharedString::from(format!(
                            "toggle-workspace-{}",
                            toggle_id
                        )))
                        .w(px(16.0))
                        .py_1()
                        .rounded_sm()
                        .flex()
                        .items_center()
                        .justify_center()
                        .text_xs()
                        .text_color(rgba(theme::muted()))
                        .cursor_pointer()
                        .hover(|style| style.text_color(rgba(theme::text())))
                        .on_click(cx.listener(move |this, _event, _window, cx| {
                            cx.stop_propagation();
                            toggle_workspace_fold(&mut this.collapsed_workspaces, &toggle_id);
                            cx.notify();
                        }))
                        .child(if expanded { "▾" } else { "▸" }),
                )
                .child(div().size(px(5.0)).rounded_full().bg(if is_active {
                    rgba(theme::accent())
                } else {
                    rgba(theme::disabled())
                }))
                .child(
                    div()
                        .flex_1()
                        .min_w(px(0.0))
                        .overflow_hidden()
                        .flex()
                        .flex_col()
                        .child(
                            div()
                                .truncate()
                                .text_sm()
                                .text_color(if is_active {
                                    rgba(theme::text())
                                } else {
                                    rgba(theme::text_secondary())
                                })
                                .child(workspace_name),
                        )
                        .child(
                            div()
                                .truncate()
                                .text_xs()
                                .text_color(rgba(theme::dim()))
                                .child(root),
                        ),
                )
                .child(
                    div()
                        .px_1()
                        .rounded_sm()
                        .text_xs()
                        .text_color(rgba(theme::dim()))
                        .child(session_count.to_string()),
                )
                .child(
                    div()
                        .id(SharedString::from(format!("remove-workspace-{remove_id}")))
                        .px_1()
                        .rounded_sm()
                        .text_xs()
                        .text_color(rgba(theme::muted()))
                        .cursor_pointer()
                        .hover(|style| {
                            style
                                .bg(rgba(theme::danger_bg()))
                                .text_color(rgba(theme::danger()))
                        })
                        .on_click(cx.listener(move |this, _event, _window, cx| {
                            cx.stop_propagation();
                            this.request_remove_workspace(&remove_id, cx);
                        }))
                        .child("×"),
                );

            let mut group = div()
                .id(SharedString::from(format!(
                    "workspace-group-{}",
                    workspace.id
                )))
                .flex()
                .flex_col()
                .child(header);

            if expanded {
                let mut session_column = div()
                    .ml(px(18.0))
                    .mr_2()
                    .pl(px(4.0))
                    .border_l_1()
                    .border_color(rgba(theme::border()))
                    .flex()
                    .flex_col();

                if sessions.is_empty() {
                    session_column = session_column.child(
                        div()
                            .px_2()
                            .py_1()
                            .text_xs()
                            .text_color(rgba(theme::dim()))
                            .child(self.tr("no sessions", "没有会话")),
                    );
                } else {
                    for session in sessions {
                        let session_id = format!("{}:{}", session.workspace_id, session.pane_id);
                        let workspace_id = session.workspace_id.clone();
                        let tab_id = session.tab_id.clone();
                        let pane_id = session.pane_id.clone();
                        let active = session.active;
                        let status = session.status;
                        let status_label = self.tr_status(status);
                        let show_status = status != SessionStatus::Idle;
                        let kind = session.kind;
                        session_column = session_column.child(
                            div()
                                .id(SharedString::from(format!("session-{session_id}")))
                                .mx_1()
                                .px_2()
                                .py_1()
                                .rounded_md()
                                .flex()
                                .items_center()
                                .gap_2()
                                .cursor_pointer()
                                .when(active, |this| this.bg(rgba(theme::selected())))
                                .hover(|style| style.bg(rgba(theme::hover())))
                                .on_click(cx.listener(move |this, _event, window, cx| {
                                    if this.workspaces.active_id() != Some(workspace_id.as_str()) {
                                        this.switch_workspace(&workspace_id, window, cx);
                                    }
                                    if this.layout.activate_tab(&tab_id) {
                                        this.activate_pane(&tab_id, &pane_id, window, cx);
                                    }
                                }))
                                .child(
                                    div()
                                        .size(px(6.0))
                                        .rounded_full()
                                        .bg(rgba(status_color(status))),
                                )
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w(px(0.0))
                                        .truncate()
                                        .text_sm()
                                        .text_color(if active {
                                            rgba(theme::text())
                                        } else {
                                            rgba(theme::text_secondary())
                                        })
                                        .child(session.title),
                                )
                                .when(show_status, |this| {
                                    this.child(
                                        div()
                                            .flex_shrink_0()
                                            .whitespace_nowrap()
                                            .text_xs()
                                            .text_color(rgba(status_color(status)))
                                            .child(status_label),
                                    )
                                })
                                .when(kind == "ssh", |this| {
                                    this.child(
                                        div()
                                            .flex_shrink_0()
                                            .px_1()
                                            .rounded_sm()
                                            .text_xs()
                                            .text_color(rgba(theme::muted()))
                                            .child(kind),
                                    )
                                }),
                        );
                    }
                }

                group = group.child(session_column);
            }

            workspace_groups.push(group.into_any_element());
        }

        div()
            .id("sidebar")
            .w(px(self.settings.sidebar_width))
            .h_full()
            .flex_shrink_0()
            .flex()
            .flex_col()
            .bg(rgba(theme::panel()))
            .on_drag_move::<SidebarResizeDrag>(cx.listener(
                |this, event: &gpui::DragMoveEvent<SidebarResizeDrag>, _window, cx| {
                    let width = f32::from(event.event.position.x - event.bounds.origin.x);
                    this.settings.sidebar_width = width.clamp(200.0, 360.0);
                    cx.notify();
                },
            ))
            .child(
                div()
                    .px_5()
                    .pt_4()
                    .pb_1()
                    .flex()
                    .items_center()
                    .child(
                        div()
                            .flex_1()
                            .text_xs()
                            .text_color(rgba(theme::faint()))
                            .child(self.tr("WORKSPACE", "工作区")),
                    )
                    .child(
                        div()
                            .id("add-workspace")
                            .px_1()
                            .rounded_sm()
                            .text_xs()
                            .text_color(rgba(theme::muted()))
                            .cursor_pointer()
                            .hover(|style| {
                                style
                                    .bg(rgba(theme::hover()))
                                    .text_color(rgba(theme::text()))
                            })
                            .on_click(cx.listener(|this, _event, window, cx| {
                                this.open_workspace_modal(window, cx);
                            }))
                            .child("+"),
                    ),
            )
            .child(
                div()
                    .id("workspace-scroll")
                    .flex_1()
                    .min_h(px(0.0))
                    .overflow_y_scroll()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .children(workspace_groups)
                    .when(workspaces_empty, |this| {
                        this.child(
                            div()
                                .px_5()
                                .py_1()
                                .text_xs()
                                .text_color(rgba(theme::dim()))
                                .child(self.tr("no workspace", "没有工作区")),
                        )
                    }),
            )
            .when(self.error.is_some(), |this| {
                this.child(
                    div()
                        .mx_3()
                        .mb_2()
                        .p_2()
                        .rounded_md()
                        .bg(rgba(theme::danger_bg()))
                        .text_xs()
                        .text_color(rgba(theme::danger_text()))
                        .child(self.error.clone().unwrap_or_default()),
                )
            })
            .child(
                div()
                    .px_4()
                    .py_3()
                    .border_t_1()
                    .border_color(rgba(theme::border()))
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(
                        div()
                            .id("open-settings")
                            .text_xs()
                            .text_color(rgba(theme::muted()))
                            .cursor_pointer()
                            .hover(|style| style.text_color(rgba(theme::text())))
                            .on_click(cx.listener(|this, _event, _window, cx| {
                                this.open_settings(cx);
                            }))
                            .child("⚙ Settings"),
                    )
                    .child(
                        div()
                            .flex_1()
                            .text_xs()
                            .text_color(rgba(theme::dim()))
                            .child("v0.1 · gpui"),
                    ),
            )
    }

    fn sidebar_gutter(&self, cx: &mut Context<Self>) -> AnyElement {
        div()
            .id("sidebar-resizer")
            .w(px(SPLITTER_WIDTH))
            .h_full()
            .flex_shrink_0()
            .bg(rgba(theme::selected()))
            .cursor(CursorStyle::ResizeLeftRight)
            .hover(|style| style.bg(rgba(theme::accent_border())))
            .on_drag(SidebarResizeDrag, |_, _, _, cx| cx.new(|_| DragGhost))
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(|this, _event, _window, cx| {
                    this.save_settings();
                    cx.notify();
                }),
            )
            .on_mouse_up_out(
                MouseButton::Left,
                cx.listener(|this, _event, _window, cx| {
                    this.save_settings();
                    cx.notify();
                }),
            )
            .into_any_element()
    }

    fn tab_bar(&self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let mut tabs = Vec::new();
        let active = self.layout.active_tab.clone();
        for tab in &self.layout.tabs {
            let is_active = active.as_deref() == Some(tab.id.as_str());
            let title = tab.title.clone();
            let title_for_label = title.clone();
            let title_for_rename = title.clone();
            let tab_id = tab.id.clone();
            let tab_id_for_close = tab.id.clone();
            let tab_id_for_rename = tab.id.clone();
            let tab_id_for_menu = tab.id.clone();
            let exited = !tab.leaves().is_empty()
                && tab
                    .leaves()
                    .iter()
                    .filter_map(|pane_id| self.panes.get(*pane_id))
                    .all(|pane| pane.view.read(cx).exit.is_some());
            tabs.push(
                div()
                    .id(SharedString::from(format!("tab-{tab_id}")))
                    .h_full()
                    .px_3()
                    .flex()
                    .items_center()
                    .gap_2()
                    .border_r_1()
                    .border_color(rgba(theme::border()))
                    .cursor_pointer()
                    .when(is_active, |this| this.bg(rgba(theme::panel_alt())))
                    .hover(|style| style.bg(rgba(theme::hover())))
                    .on_mouse_down(
                        MouseButton::Right,
                        cx.listener(move |this, event: &gpui::MouseDownEvent, window, cx| {
                            cx.stop_propagation();
                            this.open_context_menu(
                                ContextMenuTarget::Tab(tab_id_for_menu.clone()),
                                f32::from(event.position.x),
                                f32::from(event.position.y),
                                window,
                                cx,
                            );
                        }),
                    )
                    .on_click(cx.listener(move |this, event, window, cx| {
                        let is_double = matches!(
                            event,
                            ClickEvent::Mouse(MouseClickEvent { down, .. })
                                if down.click_count >= 2
                        );
                        if is_double {
                            this.begin_rename(
                                RenameTarget::Tab(tab_id_for_rename.clone()),
                                &title_for_rename,
                                window,
                                cx,
                            );
                        } else {
                            this.activate_tab(&tab_id, window, cx);
                        }
                    }))
                    .child(div().size(px(6.0)).rounded_full().bg(if exited {
                        rgba(theme::danger())
                    } else {
                        rgba(theme::accent())
                    }))
                    .child(
                        div()
                            .text_sm()
                            .text_color(if is_active {
                                rgba(theme::text())
                            } else {
                                rgba(theme::muted())
                            })
                            .child(title_for_label),
                    )
                    .child(
                        div()
                            .id(SharedString::from(format!("close-tab-{tab_id_for_close}")))
                            .px_1()
                            .rounded_sm()
                            .text_xs()
                            .text_color(rgba(theme::muted()))
                            .hover(|style| {
                                style
                                    .text_color(rgba(theme::text()))
                                    .bg(rgba(theme::hover_strong()))
                            })
                            .cursor_pointer()
                            .on_click(cx.listener(move |this, _event, _window, cx| {
                                this.close_tab(&tab_id_for_close, cx);
                            }))
                            .child("×"),
                    ),
            );
        }

        div()
            .h(px(38.0))
            .flex()
            .items_center()
            .bg(rgba(theme::panel()))
            .border_b_1()
            .border_color(rgba(theme::border()))
            .children(tabs)
            .child(
                div()
                    .id("new-tab")
                    .px_3()
                    .h_full()
                    .flex()
                    .items_center()
                    .text_color(rgba(theme::muted()))
                    .cursor_pointer()
                    .hover(|style| {
                        style
                            .bg(rgba(theme::hover()))
                            .text_color(rgba(theme::text()))
                    })
                    .on_click(cx.listener(|this, _event, window, cx| {
                        this.open_new_tab_dialog(window, cx);
                    }))
                    .child("+"),
            )
            .child(div().flex_1())
            .child(
                div()
                    .px_3()
                    .text_xs()
                    .text_color(rgba(theme::dim()))
                    .child(self.tr("native · gpu", "原生 · GPU")),
            )
    }

    fn render_node(
        &self,
        tab_id: &str,
        node: &PaneNode,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        match node {
            PaneNode::Leaf { pane_id } => self.render_pane(tab_id, pane_id, window, cx),
            PaneNode::Split {
                split_id,
                direction,
                ratio,
                first,
                second,
            } => {
                let first_el = self.render_node(tab_id, first, window, cx);
                let second_el = self.render_node(tab_id, second, window, cx);
                let entity = cx.entity();
                let drag = SplitDrag {
                    tab_id: tab_id.to_string(),
                    split_id: split_id.clone(),
                };
                let reset_entity = entity.clone();
                let reset_tab = tab_id.to_string();
                let reset_split = split_id.clone();
                let divider = div()
                    .id(SharedString::from(format!("split-{split_id}")))
                    .cursor(match direction {
                        SplitDirection::Row => CursorStyle::ResizeLeftRight,
                        SplitDirection::Column => CursorStyle::ResizeUpDown,
                    })
                    .bg(rgba(theme::selected()))
                    .hover(|style| style.bg(rgba(theme::accent_border())))
                    .on_click(move |event, _window, cx| {
                        let is_double = matches!(
                            event,
                            ClickEvent::Mouse(MouseClickEvent { down, .. })
                                if down.click_count >= 2
                        );
                        if is_double {
                            let _ = reset_entity.update(cx, |this, cx| {
                                this.layout.set_ratio(&reset_tab, &reset_split, 0.5);
                                this.persist_layouts();
                                cx.notify();
                            });
                        }
                    })
                    .on_mouse_up(
                        MouseButton::Left,
                        cx.listener(|this, _event, _window, cx| {
                            this.persist_layouts();
                            cx.notify();
                        }),
                    )
                    .on_mouse_up_out(
                        MouseButton::Left,
                        cx.listener(|this, _event, _window, cx| {
                            this.persist_layouts();
                            cx.notify();
                        }),
                    )
                    .on_drag(drag, |_, _, _, cx| cx.new(|_| DragGhost));
                let container = match direction {
                    SplitDirection::Row => div()
                        .flex()
                        .flex_row()
                        .size_full()
                        .child(
                            div()
                                .w(relative(*ratio))
                                .h_full()
                                .overflow_hidden()
                                .child(first_el),
                        )
                        .child(divider.w(px(6.0)).h_full())
                        .child(div().flex_1().h_full().overflow_hidden().child(second_el)),
                    SplitDirection::Column => div()
                        .flex()
                        .flex_col()
                        .size_full()
                        .child(
                            div()
                                .h(relative(*ratio))
                                .w_full()
                                .overflow_hidden()
                                .child(first_el),
                        )
                        .child(divider.w_full().h(px(6.0)))
                        .child(div().flex_1().w_full().overflow_hidden().child(second_el)),
                };
                let split_direction = *direction;
                let listen_split_id = split_id.clone();
                container
                    .on_drag_move::<SplitDrag>(move |event, _window, cx| {
                        let drag = event.drag(cx).clone();
                        if drag.split_id != listen_split_id {
                            return;
                        }
                        let ratio = match split_direction {
                            SplitDirection::Row => {
                                (event.event.position.x - event.bounds.origin.x)
                                    / event.bounds.size.width
                            }
                            SplitDirection::Column => {
                                (event.event.position.y - event.bounds.origin.y)
                                    / event.bounds.size.height
                            }
                        };
                        let _ = entity.update(cx, |this, cx| {
                            this.layout.set_ratio(&drag.tab_id, &drag.split_id, ratio);
                            cx.notify();
                        });
                    })
                    .into_any_element()
            }
        }
    }

    fn render_pane(
        &self,
        tab_id: &str,
        pane_id: &str,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let Some(pane) = self.panes.get(pane_id) else {
            return div()
                .size_full()
                .flex()
                .items_center()
                .justify_center()
                .text_color(rgba(theme::muted()))
                .child(self.tr("pane unavailable", "窗格不可用"))
                .into_any_element();
        };
        let active = self
            .layout
            .tab(tab_id)
            .and_then(|tab| tab.active_pane.as_deref())
            == Some(pane_id);
        let title = pane.title.clone();
        let title_for_label = title.clone();
        let title_for_rename = title.clone();
        let kind = pane.kind;
        let ssh_label = pane
            .ssh_control
            .as_ref()
            .map(|control| control.config().label());
        let meta = pane.view.read(cx).meta.clone();
        let status = meta.status;
        let child_task = meta.task.clone().unwrap_or_default();
        let agent_tag = meta.agent.as_ref().and_then(|agent| {
            (agent.name != title).then(|| {
                (
                    agent.name.clone(),
                    parse_hex_color(&agent.color).unwrap_or(theme::muted()),
                )
            })
        });
        let view = pane.view.clone();
        let tab_id_owned = tab_id.to_string();
        let pane_id_owned = pane_id.to_string();
        let pane_id_close = pane_id.to_string();
        let pane_id_rename = pane_id.to_string();
        let pane_id_for_menu = pane_id.to_string();
        let tab_id_for_menu = tab_id.to_string();

        let header = div()
            .id(SharedString::from(format!("pane-header-{pane_id}")))
            .h(px(27.0))
            .px_2()
            .flex()
            .items_center()
            .gap_2()
            .bg(rgba(if active {
                theme::tab_active_bg()
            } else {
                theme::tab_inactive_bg()
            }))
            .border_b_1()
            .border_color(rgba(theme::border()))
            .cursor_pointer()
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, _event, window, cx| {
                    this.layout.set_active_pane(&tab_id_owned, &pane_id_owned);
                    this.activate_pane(&tab_id_owned, &pane_id_owned, window, cx);
                }),
            )
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(move |this, event: &gpui::MouseDownEvent, window, cx| {
                    cx.stop_propagation();
                    this.open_context_menu(
                        ContextMenuTarget::Pane {
                            tab_id: tab_id_for_menu.clone(),
                            pane_id: pane_id_for_menu.clone(),
                        },
                        f32::from(event.position.x),
                        f32::from(event.position.y),
                        window,
                        cx,
                    );
                }),
            )
            .on_click(cx.listener(move |this, event, window, cx| {
                let is_double = matches!(
                    event,
                    ClickEvent::Mouse(MouseClickEvent { down, .. })
                        if down.click_count >= 2
                );
                if is_double {
                    this.begin_rename(
                        RenameTarget::Pane(pane_id_rename.clone()),
                        &title_for_rename,
                        window,
                        cx,
                    );
                }
            }))
            .child(
                div()
                    .size(px(6.0))
                    .rounded_full()
                    .bg(rgba(status_color(status))),
            )
            .child(
                div()
                    .text_xs()
                    .text_color(rgba(if active {
                        theme::text()
                    } else {
                        theme::muted()
                    }))
                    .child(title_for_label),
            )
            .child(
                div()
                    .px_1()
                    .rounded_sm()
                    .text_xs()
                    .text_color(rgba(status_color(status)))
                    .child(self.tr_status(status)),
            )
            .when(!child_task.is_empty(), |this| {
                this.child(
                    div()
                        .max_w(px(180.0))
                        .overflow_hidden()
                        .text_xs()
                        .text_color(rgba(theme::faint()))
                        .child(child_task),
                )
            })
            .when(agent_tag.is_some(), |this| {
                let (name, color) = agent_tag.clone().unwrap_or_default();
                this.child(
                    div()
                        .px_1()
                        .rounded_sm()
                        .bg(rgba(theme::accent_bg_dim()))
                        .text_xs()
                        .text_color(rgba(color))
                        .child(name),
                )
            })
            .child(
                div()
                    .px_1()
                    .rounded_sm()
                    .text_xs()
                    .text_color(rgba(theme::faint()))
                    .child(match kind {
                        SessionKind::Local => "local",
                        SessionKind::Ssh => "ssh",
                    }),
            )
            .when(ssh_label.is_some(), |this| {
                this.child(
                    div()
                        .max_w(px(160.0))
                        .overflow_hidden()
                        .text_xs()
                        .text_color(rgba(theme::info()))
                        .child(ssh_label.clone().unwrap_or_default()),
                )
            })
            .child(div().flex_1())
            .child(
                div()
                    .id(SharedString::from(format!("split-row-{pane_id}")))
                    .px_1()
                    .rounded_sm()
                    .text_xs()
                    .text_color(rgba(theme::muted()))
                    .hover(|style| {
                        style
                            .bg(rgba(theme::hover_strong()))
                            .text_color(rgba(theme::text()))
                    })
                    .cursor_pointer()
                    .on_click(cx.listener({
                        let tab_id = tab_id.to_string();
                        let pane_id = pane_id.to_string();
                        move |this, _event, window, cx| {
                            this.split_pane(
                                tab_id.clone(),
                                pane_id.clone(),
                                SplitDirection::Row,
                                window,
                                cx,
                            );
                        }
                    }))
                    .child("◫"),
            )
            .child(
                div()
                    .id(SharedString::from(format!("split-col-{pane_id}")))
                    .px_1()
                    .rounded_sm()
                    .text_xs()
                    .text_color(rgba(theme::muted()))
                    .hover(|style| {
                        style
                            .bg(rgba(theme::hover_strong()))
                            .text_color(rgba(theme::text()))
                    })
                    .cursor_pointer()
                    .on_click(cx.listener({
                        let tab_id = tab_id.to_string();
                        let pane_id = pane_id.to_string();
                        move |this, _event, window, cx| {
                            this.split_pane(
                                tab_id.clone(),
                                pane_id.clone(),
                                SplitDirection::Column,
                                window,
                                cx,
                            );
                        }
                    }))
                    .child("⬓"),
            )
            .child(
                div()
                    .id(SharedString::from(format!("close-pane-{pane_id}")))
                    .px_1()
                    .rounded_sm()
                    .text_xs()
                    .text_color(rgba(theme::muted()))
                    .hover(|style| {
                        style
                            .bg(rgba(theme::hover_strong()))
                            .text_color(rgba(theme::text()))
                    })
                    .cursor_pointer()
                    .on_click(cx.listener(move |this, _event, _window, cx| {
                        this.close_pane(&pane_id_close, cx);
                    }))
                    .child("×"),
            );

        // Dropping a file from FILES/GIT hands its path to this shell/agent.
        let drop_view = cx.entity().downgrade();
        let drop_tab_id = tab_id.to_string();
        let drop_pane_id = pane_id.to_string();

        div()
            .size_full()
            .flex()
            .flex_col()
            .overflow_hidden()
            .on_drop::<FileDrag>(move |drag, window, cx| {
                let _ = drop_view.update(cx, |this, cx| {
                    this.insert_dropped_paths(&drop_tab_id, &drop_pane_id, drag.clone(), window, cx)
                });
            })
            .when(active, |this| {
                this.border_1()
                    .border_color(rgba(theme::accent_border_strong()))
            })
            .child(header)
            .child(
                div()
                    .flex_grow()
                    .flex_shrink()
                    .flex_basis(px(0.0))
                    .overflow_hidden()
                    .child(view),
            )
            .into_any_element()
    }

    fn status_bar(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let active = self.layout.active();
        let (size, title, kind, status) = if let Some(tab) = active {
            if let Some(pane_id) = tab.active_pane.as_deref() {
                if let Some(pane) = self.panes.get(pane_id) {
                    let view = pane.view.read(cx);
                    let frame = view.frame.as_ref();
                    let size = frame
                        .map(|frame| format!("{}×{}", frame.cols, frame.rows))
                        .unwrap_or_else(|| "—".to_string());
                    let title = view
                        .meta
                        .title
                        .clone()
                        .filter(|title| !looks_like_shell_title(title))
                        .unwrap_or_else(|| pane.title.clone());
                    let kind = match pane.kind {
                        SessionKind::Local => "local",
                        SessionKind::Ssh => "ssh",
                    };
                    (size, title, kind, view.meta.status)
                } else {
                    (
                        "—".to_string(),
                        tab.title.clone(),
                        "local",
                        SessionStatus::Idle,
                    )
                }
            } else {
                (
                    "—".to_string(),
                    tab.title.clone(),
                    "local",
                    SessionStatus::Idle,
                )
            }
        } else {
            (
                "—".to_string(),
                "no session".to_string(),
                "local",
                SessionStatus::Idle,
            )
        };
        let ssh_label = self
            .layout
            .active()
            .and_then(|tab| tab.active_pane.as_deref())
            .and_then(|pane_id| self.panes.get(pane_id))
            .and_then(|pane| pane.ssh_control.as_ref())
            .map(|control| control.config().label());
        let encoding_label = self
            .active_file()
            .filter(|file| !file.binary && file.diff.is_none())
            .map(|file| {
                format!(
                    "{} · {}",
                    file.encoding.label(),
                    match file.eol {
                        LineEnding::Lf => "LF",
                        LineEnding::Crlf => "CRLF",
                        LineEnding::Cr => "CR",
                    }
                )
            });

        div()
            .h(px(26.0))
            .flex_shrink_0()
            .relative()
            .px_3()
            .flex()
            .items_center()
            .gap_3()
            .bg(rgba(theme::panel()))
            .border_t_1()
            .border_color(rgba(theme::border()))
            .text_xs()
            .text_color(rgba(theme::muted()))
            .child(
                div()
                    .id("status-ssh")
                    .px_2()
                    .py_1()
                    .rounded_sm()
                    .flex()
                    .items_center()
                    .gap_1()
                    .cursor_pointer()
                    .hover(|style| style.bg(rgba(theme::hover())))
                    .on_click(cx.listener(|this, _event, window, cx| {
                        this.open_ssh(window, cx);
                    }))
                    .child(
                        div()
                            .text_color(rgba(if ssh_label.is_some() {
                                theme::accent()
                            } else {
                                theme::muted()
                            }))
                            .child("⇄"),
                    )
                    .child(
                        div()
                            .max_w(px(190.0))
                            .overflow_hidden()
                            .text_color(rgba(if ssh_label.is_some() {
                                theme::text()
                            } else {
                                theme::muted()
                            }))
                            .child(ssh_label.unwrap_or_else(|| "SSH".to_string())),
                    ),
            )
            .child(div().text_color(rgba(status_color(status))).child("●"))
            .child(div().child(size))
            .child(div().child(self.tr_status(status)))
            .child(div().flex_1().overflow_hidden().child(title))
            .child(div().child(kind))
            .when_some(encoding_label, |this, label| this.child(div().child(label)))
            .when(self.prefix_active, |this| {
                this.child(
                    div()
                        .text_color(rgba(theme::accent()))
                        .child("PREFIX  % split · \" split down · x close · c tab"),
                )
            })
    }

    fn settings_modal(&self, cx: &mut Context<Self>) -> AnyElement {
        let active = self.settings_tab;
        let tab = |label: String, value: SettingsTab| {
            div()
                .id(SharedString::from(format!("settings-tab-{label}")))
                .px_2()
                .py_1()
                .rounded_sm()
                .text_xs()
                .text_color(rgba(if active == value {
                    theme::text()
                } else {
                    theme::muted()
                }))
                .when(active == value, |this| this.bg(rgba(theme::selected())))
                .cursor_pointer()
                .hover(|style| style.text_color(rgba(theme::text())))
                .on_click(cx.listener(move |this, _event, _window, cx| {
                    this.settings_tab = value;
                    this.theme_menu_open = false;
                    this.prompt_menu_open = false;
                    cx.notify();
                }))
                .child(label)
        };

        let body = match self.settings_tab {
            SettingsTab::General => {
                let language = self.settings.language;
                let font_size = self.settings.font_size;
                let shell_prompt = self.settings.shell_prompt;
                let prompt_open = self.prompt_menu_open;
                let starship_ready = self.starship.is_some();
                let current = theme::spec(self.settings.theme);
                let menu_open = self.theme_menu_open;

                let mut prompt_options = Vec::new();
                for value in ShellPrompt::ALL {
                    let selected = value == shell_prompt;
                    prompt_options.push(
                        div()
                            .id(SharedString::from(format!("prompt-option-{}", value.key())))
                            .px_2()
                            .py_0p5()
                            .rounded_sm()
                            .flex()
                            .items_center()
                            .gap_2()
                            .when(selected, |this| this.bg(rgba(theme::accent_bg())))
                            .hover(|style| style.bg(rgba(theme::hover())))
                            .cursor_pointer()
                            .on_click(cx.listener(move |this, _event, _window, cx| {
                                cx.stop_propagation();
                                this.select_shell_prompt(value, cx);
                            }))
                            .child(
                                div()
                                    .flex_1()
                                    .text_sm()
                                    .text_color(rgba(if selected {
                                        theme::accent()
                                    } else {
                                        theme::text()
                                    }))
                                    .child(self.prompt_label(value)),
                            )
                            .when(selected, |this| {
                                this.child(
                                    div().text_xs().text_color(rgba(theme::accent())).child("✓"),
                                )
                            })
                            .into_any_element(),
                    );
                }

                let mut options = Vec::new();
                for spec in &theme::CATALOG {
                    let value = spec.theme;
                    let selected = value == self.settings.theme;
                    let scheme = match spec.scheme {
                        theme::Scheme::Dark => self.tr("Dark", "深色"),
                        theme::Scheme::Light => self.tr("Light", "浅色"),
                    };
                    options.push(
                        div()
                            .id(SharedString::from(format!("theme-option-{}", value.key())))
                            .px_2()
                            .py_1()
                            .rounded_sm()
                            .flex()
                            .items_center()
                            .gap_2()
                            .when(selected, |this| this.bg(rgba(theme::accent_bg())))
                            .hover(|style| style.bg(rgba(theme::hover())))
                            .cursor_pointer()
                            .on_click(cx.listener(move |this, _event, _window, cx| {
                                cx.stop_propagation();
                                this.select_theme(value, cx);
                            }))
                            .child(div().size(px(8.0)).rounded_full().bg(rgba(spec.accent)))
                            .child(
                                div()
                                    .flex_1()
                                    .text_sm()
                                    .text_color(rgba(if selected {
                                        theme::accent()
                                    } else {
                                        theme::text()
                                    }))
                                    .child(spec.name),
                            )
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(rgba(theme::faint()))
                                    .child(scheme),
                            )
                            .when(selected, |this| {
                                this.child(
                                    div().text_xs().text_color(rgba(theme::accent())).child("✓"),
                                )
                            })
                            .into_any_element(),
                    );
                }

                div()
                    .flex()
                    .flex_col()
                    .gap_4()
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap_1()
                            .child(field_label_string(self.tr("LANGUAGE", "语言")))
                            .child(
                                div()
                                    .flex()
                                    .gap_2()
                                    .child(seg_button(
                                        "English".to_string(),
                                        language == Language::En,
                                        cx.listener(|this, _event, _window, cx| {
                                            this.settings.language = Language::En;
                                            this.theme_menu_open = false;
                                            this.save_settings();
                                            cx.notify();
                                        }),
                                    ))
                                    .child(seg_button(
                                        "中文".to_string(),
                                        language == Language::Zh,
                                        cx.listener(|this, _event, _window, cx| {
                                            this.settings.language = Language::Zh;
                                            this.theme_menu_open = false;
                                            this.save_settings();
                                            cx.notify();
                                        }),
                                    )),
                            ),
                    )
                    .child(
                        div()
                            .w(px(320.0))
                            .flex()
                            .flex_col()
                            .gap_1()
                            .child(field_label_string(self.tr("THEME", "主题")))
                            .child(
                                div()
                                    .relative()
                                    .w_full()
                                    .child(
                                        div()
                                            .id("theme-select")
                                            .w_full()
                                            .h(px(32.0))
                                            .px_3()
                                            .flex()
                                            .items_center()
                                            .gap_2()
                                            .rounded_md()
                                            .bg(rgba(theme::input_bg()))
                                            .border_1()
                                            .border_color(rgba(if menu_open {
                                                theme::accent_border()
                                            } else {
                                                theme::border_strong()
                                            }))
                                            .cursor_pointer()
                                            .hover(|style| style.bg(rgba(theme::hover())))
                                            .on_click(cx.listener(
                                                |this, _event, _window, cx| {
                                                    this.theme_menu_open =
                                                        !this.theme_menu_open;
                                                    this.prompt_menu_open = false;
                                                    cx.notify();
                                                },
                                            ))
                                            .child(
                                                div()
                                                    .size(px(8.0))
                                                    .rounded_full()
                                                    .bg(rgba(current.accent)),
                                            )
                                            .child(
                                                div()
                                                    .flex_1()
                                                    .text_sm()
                                                    .text_color(rgba(theme::text()))
                                                    .child(current.name),
                                            )
                                            .child(
                                                div()
                                                    .text_xs()
                                                    .text_color(rgba(theme::muted()))
                                                    .child(if menu_open { "▴" } else { "▾" }),
                                            ),
                                    )
                                    .when(menu_open, |this| {
                                        this.child(deferred(
                                            div()
                                                .id("theme-menu")
                                                .occlude()
                                                .absolute()
                                                .top(px(36.0))
                                                .left_0()
                                                .w_full()
                                                .max_h(px(240.0))
                                                .overflow_y_scroll()
                                                .rounded_md()
                                                .border_1()
                                                .border_color(rgba(theme::border_strong()))
                                                .bg(rgba(theme::panel()))
                                                .p_1()
                                                .flex()
                                                .flex_col()
                                                .gap_1()
                                                .children(options),
                                        ))
                                    }),
                            )
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(rgba(theme::faint()))
                                    .child(format!(
                                        "{} · {}",
                                        self.tr("applied immediately", "选择后立即生效"),
                                        self.tr("also recolors the terminal", "同时重设终端配色")
                                    )),
                            ),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap_1()
                            .child(field_label_string(self.tr("TERMINAL FONT SIZE", "终端字号")))
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap_3()
                                    .child(
                                        div()
                                            .flex()
                                            .items_center()
                                            .rounded_md()
                                            .border_1()
                                            .border_color(rgba(theme::border_strong()))
                                            .bg(rgba(theme::input_bg()))
                                            .child(stepper_button(
                                                "font-smaller",
                                                "−",
                                                cx.listener(|this, _event, _window, cx| {
                                                    this.settings.font_size =
                                                        (this.settings.font_size - 1.0).max(10.0);
                                                    this.apply_font_size(cx);
                                                    this.save_settings();
                                                    cx.notify();
                                                }),
                                            ))
                                            .child(
                                                div()
                                                    .w(px(58.0))
                                                    .text_center()
                                                    .text_sm()
                                                    .text_color(rgba(theme::text()))
                                                    .child(format!("{font_size:.0} px")),
                                            )
                                            .child(stepper_button(
                                                "font-larger",
                                                "+",
                                                cx.listener(|this, _event, _window, cx| {
                                                    this.settings.font_size =
                                                        (this.settings.font_size + 1.0).min(22.0);
                                                    this.apply_font_size(cx);
                                                    this.save_settings();
                                                    cx.notify();
                                                }),
                                            )),
                                    )
                                    .child(
                                        div()
                                            .font_family(TERMINAL_FONT_FAMILY)
                                            .text_size(px(font_size))
                                            .text_color(rgba(theme::text_secondary()))
                                            .child(format!("Aa {}", cob_brand::NAME)),
                                    ),
                            ),
                    )
                    .child(
                        div()
                            .w(px(320.0))
                            .flex()
                            .flex_col()
                            .gap_1()
                            .child(field_label_string(self.tr(
                                "FILES EXCLUDE",
                                "文件排除",
                            )))
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap_2()
                                    .child(div().flex_1().child(self.exclude_input.clone()))
                                    .child(
                                        div()
                                            .id("apply-excludes")
                                            .px_3()
                                            .py_2()
                                            .rounded_md()
                                            .bg(rgba(theme::accent_bg()))
                                            .border_1()
                                            .border_color(rgba(theme::accent_border()))
                                            .text_sm()
                                            .text_color(rgba(theme::accent()))
                                            .cursor_pointer()
                                            .on_click(cx.listener(
                                                |this, _event, _window, cx| {
                                                    this.apply_excludes(cx);
                                                },
                                            ))
                                            .child(self.tr("Apply", "应用")),
                                    ),
                            )
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(rgba(theme::faint()))
                                    .child(self.tr(
                                        "Comma-separated gitignore patterns; hides matches from FILES and filename search.",
                                        "逗号分隔的 gitignore 模式；FILES 与文件名搜索会隐藏匹配项。",
                                    )),
                            ),
                    )
                    .child(
                        div()
                            .w(px(320.0))
                            .flex()
                            .flex_col()
                            .gap_1()
                            .child(field_label_string(self.tr(
                                "EDITOR & SOURCE CONTROL",
                                "编辑器与源代码管理",
                            )))
                            .child(
                                div()
                                    .id("setting-auto-save")
                                    .py_0p5()
                                    .flex()
                                    .items_center()
                                    .gap_2()
                                    .cursor_pointer()
                                    .hover(|style| style.bg(rgba(theme::hover())))
                                    .on_click(cx.listener(|this, _event, _window, cx| {
                                        this.cycle_auto_save(cx);
                                    }))
                                    .child(
                                        div()
                                            .w(px(24.0))
                                            .text_xs()
                                            .text_color(rgba(theme::accent()))
                                            .child("↻"),
                                    )
                                    .child(
                                        div()
                                            .text_xs()
                                            .text_color(rgba(theme::text_secondary()))
                                            .child(format!(
                                                "{}: {}",
                                                self.tr("auto save", "自动保存"),
                                                match self.settings.editor.auto_save {
                                                    AutoSaveMode::Off => self.tr("off", "关闭"),
                                                    AutoSaveMode::AfterDelay =>
                                                        self.tr("after delay", "延迟后"),
                                                    AutoSaveMode::OnFocusChange =>
                                                        self.tr("on focus change", "焦点变化时"),
                                                    AutoSaveMode::OnWindowChange =>
                                                        self.tr("on window change", "窗口失焦时"),
                                                }
                                            )),
                                    ),
                            )
                            .child(self.settings_toggle_row(
                                "setting-confirm-delete",
                                self.tr("confirm before delete", "删除前确认"),
                                self.settings.explorer.confirm_delete,
                                SettingsToggle::ConfirmDelete,
                                cx,
                            ))
                            .child(self.settings_toggle_row(
                                "setting-auto-reveal",
                                self.tr("auto reveal the active file", "自动定位当前文件"),
                                self.settings.explorer.auto_reveal,
                                SettingsToggle::AutoReveal,
                                cx,
                            ))
                            .child(self.settings_toggle_row(
                                "setting-file-nesting",
                                self.tr("group related files (file nesting)", "文件嵌套分组"),
                                self.settings.explorer.file_nesting,
                                SettingsToggle::FileNesting,
                                cx,
                            ))
                            .child(self.settings_toggle_row(
                                "setting-file-nesting-expand",
                                self.tr("expand nested files", "展开嵌套文件"),
                                self.settings.explorer.file_nesting_expand,
                                SettingsToggle::FileNestingExpand,
                                cx,
                            ))
                            .child(self.settings_toggle_row(
                                "setting-preview-tabs",
                                self.tr("preview tabs on single click", "单击打开预览标签"),
                                self.settings.editor.preview_tabs,
                                SettingsToggle::PreviewTabs,
                                cx,
                            ))
                            .child(self.settings_toggle_row(
                                "setting-detect-encoding",
                                self.tr("detect BOM / UTF-16 on open", "打开时检测 BOM / UTF-16"),
                                self.settings.editor.detect_encoding,
                                SettingsToggle::DetectEncoding,
                                cx,
                            ))
                            .child(self.settings_toggle_row(
                                "setting-hot-exit",
                                self.tr("hot exit (restore dirty buffers)", "热退出（恢复未保存内容）"),
                                self.settings.editor.hot_exit,
                                SettingsToggle::HotExit,
                                cx,
                            ))
                            .child(self.settings_toggle_row(
                                "setting-restore-editors",
                                self.tr("restore open editors per workspace", "按工作区恢复打开的文件"),
                                self.settings.editor.restore_open_editors,
                                SettingsToggle::RestoreEditors,
                                cx,
                            ))
                            .child(self.settings_toggle_row(
                                "setting-open-diff",
                                self.tr("open diff on resource click", "单击资源打开差异"),
                                self.settings.scm.open_diff_on_click,
                                SettingsToggle::OpenDiffOnClick,
                                cx,
                            ))
                            .child(self.settings_toggle_row(
                                "setting-always-staged",
                                self.tr("always show staged changes", "始终显示已暂存的更改"),
                                self.settings.scm.always_show_staged,
                                SettingsToggle::AlwaysShowStaged,
                                cx,
                            ))
                            .child(self.settings_toggle_row(
                                "setting-smart-commit",
                                self.tr("smart commit", "智能提交"),
                                self.settings.scm.enable_smart_commit,
                                SettingsToggle::SmartCommit,
                                cx,
                            ))
                            .child(self.settings_toggle_row(
                                "setting-input-validation",
                                self.tr("commit message hints", "提交信息提示"),
                                self.settings.scm.input_validation,
                                SettingsToggle::InputValidation,
                                cx,
                            ))
                            .child(self.settings_toggle_row(
                                "setting-sign-off",
                                self.tr("always sign off", "始终添加 sign-off"),
                                self.settings.scm.always_sign_off,
                                SettingsToggle::AlwaysSignOff,
                                cx,
                            ))
                            .child(self.settings_toggle_row(
                                "setting-discard-trash",
                                self.tr("discard untracked to trash", "未跟踪文件丢弃到回收站"),
                                self.settings.scm.discard_untracked_to_trash,
                                SettingsToggle::DiscardTrash,
                                cx,
                            ))
                            .child(self.settings_toggle_row(
                                "setting-action-button",
                                self.tr("show action button", "显示操作按钮"),
                                self.settings.scm.show_action_button,
                                SettingsToggle::ShowActionButton,
                                cx,
                            ))
                            .child(self.settings_toggle_row(
                                "setting-use-gitignore",
                                self.tr("search uses .gitignore", "搜索使用 .gitignore"),
                                self.settings.search.use_gitignore,
                                SettingsToggle::UseGitignore,
                                cx,
                            ))
                            .child(
                                div()
                                    .id("setting-untracked")
                                    .py_0p5()
                                    .flex()
                                    .items_center()
                                    .gap_2()
                                    .cursor_pointer()
                                    .hover(|style| style.bg(rgba(theme::hover())))
                                    .on_click(cx.listener(|this, _event, _window, cx| {
                                        this.cycle_untracked_changes(cx);
                                    }))
                                    .child(
                                        div()
                                            .w(px(24.0))
                                            .text_xs()
                                            .text_color(rgba(theme::accent()))
                                            .child("↻"),
                                    )
                                    .child(
                                        div()
                                            .text_xs()
                                            .text_color(rgba(theme::text_secondary()))
                                            .child(format!(
                                                "{}: {}",
                                                self.tr("untracked files", "未跟踪文件"),
                                                match self.settings.scm.untracked_changes {
                                                    UntrackedChanges::Mixed => "mixed",
                                                    UntrackedChanges::Separate => "separate",
                                                    UntrackedChanges::Hidden => "hidden",
                                                }
                                            )),
                                    ),
                            ),
                    )
                    .child(
                        div()
                            .w(px(320.0))
                            .flex()
                            .flex_col()
                            .gap_1()
                            .child(field_label_string(self.tr("SHELL THEME", "Shell 主题")))
                            .child(
                                div()
                                    .relative()
                                    .w_full()
                                    .child(
                                        div()
                                            .id("prompt-select")
                                            .w_full()
                                            .h(px(32.0))
                                            .px_3()
                                            .flex()
                                            .items_center()
                                            .gap_2()
                                            .rounded_md()
                                            .bg(rgba(theme::input_bg()))
                                            .border_1()
                                            .border_color(rgba(if prompt_open {
                                                theme::accent_border()
                                            } else {
                                                theme::border_strong()
                                            }))
                                            .cursor_pointer()
                                            .hover(|style| style.bg(rgba(theme::hover())))
                                            .on_click(cx.listener(
                                                |this, _event, _window, cx| {
                                                    this.prompt_menu_open =
                                                        !this.prompt_menu_open;
                                                    this.theme_menu_open = false;
                                                    cx.notify();
                                                },
                                            ))
                                            .child(
                                                div()
                                                    .flex_1()
                                                    .text_sm()
                                                    .text_color(rgba(theme::text()))
                                                    .child(self.prompt_label(shell_prompt)),
                                            )
                                            .child(
                                                div()
                                                    .text_xs()
                                                    .text_color(rgba(theme::muted()))
                                                    .child(if prompt_open { "▴" } else { "▾" }),
                                            ),
                                    )
                                    .when(prompt_open, |this| {
                                        this.child(deferred(
                                            div()
                                                .id("prompt-menu")
                                                .occlude()
                                                .absolute()
                                                .bottom(px(36.0))
                                                .left_0()
                                                .w_full()
                                                .max_h(px(300.0))
                                                .overflow_y_scroll()
                                                .rounded_md()
                                                .border_1()
                                                .border_color(rgba(theme::border_strong()))
                                                .bg(rgba(theme::panel()))
                                                .p_1()
                                                .flex()
                                                .flex_col()
                                                .gap_0p5()
                                                .children(prompt_options),
                                        ))
                                    }),
                            )
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(rgba(if starship_ready {
                                        theme::faint()
                                    } else {
                                        theme::danger()
                                    }))
                                    .child(if starship_ready {
                                        self.tr(
                                            "Starship 1.27.0 · official presets · bundled Nerd Font · refreshes the current local terminal",
                                            "Starship 1.27.0 · 官方预设 · 内置 Nerd Font · 切换后立即刷新当前本地终端",
                                        )
                                    } else {
                                        self.tr(
                                            "Starship is unavailable; using the system prompt.",
                                            "Starship 组件不可用，当前回退系统提示符。",
                                        )
                                    }),
                            ),
                    )
                    .child(
                        div().text_xs().text_color(rgba(theme::faint())).child(
                            self.tr(
                                "UI language covers the main window, Settings, dialogs, files, editor, Git and SSH controls.",
                                "界面语言覆盖主窗口、设置、对话框、文件树、编辑器、Git 与 SSH 控件。",
                            ),
                        ),
                    )
                    .into_any_element()
            }
            SettingsTab::Agents => {
                let mut rows = Vec::new();
                for view in &self.agents {
                    let definition = &view.agent.definition;
                    let id = definition.id.clone();
                    let disabled = self.settings.disabled(&id);
                    let installed = view.installed;
                    let enabled = installed && !disabled;
                    rows.push(
                        div()
                            .id(SharedString::from(format!("setting-agent-{id}")))
                            .px_2()
                            .py_2()
                            .rounded_md()
                            .flex()
                            .items_center()
                            .gap_2()
                            .cursor_pointer()
                            .hover(|style| style.bg(rgba(theme::hover())))
                            .on_click(cx.listener(move |this, _event, _window, cx| {
                                let next = !this.settings.disabled(&id);
                                this.settings.set_disabled(&id, next);
                                this.save_settings();
                                this.scan_agents(cx);
                                cx.notify();
                            }))
                            .child(
                                div()
                                    .text_sm()
                                    .text_color(rgba(if enabled {
                                        theme::accent()
                                    } else {
                                        theme::muted()
                                    }))
                                    .child(if enabled { "[x]" } else { "[ ]" }),
                            )
                            .child(
                                div()
                                    .flex_1()
                                    .text_sm()
                                    .text_color(rgba(if installed {
                                        theme::text()
                                    } else {
                                        theme::dim()
                                    }))
                                    .child(definition.name.clone()),
                            )
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(rgba(if installed {
                                        theme::muted()
                                    } else {
                                        theme::danger()
                                    }))
                                    .child(if installed {
                                        view.version
                                            .clone()
                                            .unwrap_or_else(|| "installed".to_string())
                                    } else {
                                        "not installed".to_string()
                                    }),
                            )
                            .into_any_element(),
                    );
                }
                div()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .children(rows)
                    .child(
                        div()
                            .id("add-custom-agent")
                            .pt_2()
                            .text_xs()
                            .text_color(rgba(theme::accent()))
                            .cursor_pointer()
                            .hover(|style| style.text_color(rgba(theme::text())))
                            .on_click(cx.listener(|this, _event, window, cx| {
                                this.theme_menu_open = false;
                                this.open_custom_agent(window, cx);
                            }))
                            .child(self.tr("+ Register custom agent", "+ 注册自定义 Agent")),
                    )
                    .when(self.agents.is_empty(), |this| {
                        this.child(
                            div()
                                .text_xs()
                                .text_color(rgba(theme::muted()))
                                .child(self.tr("No agents discovered yet.", "还没有发现 Agent。")),
                        )
                    })
                    .into_any_element()
            }
            SettingsTab::Shortcuts => {
                let mut rows = Vec::new();
                for (key, value) in &self.settings.shortcuts {
                    let action = key.clone();
                    let recording = self.recording_shortcut.as_deref() == Some(key.as_str());
                    rows.push(
                        div()
                            .id(SharedString::from(format!("shortcut-{key}")))
                            .flex()
                            .items_center()
                            .py_1()
                            .px_1()
                            .rounded_sm()
                            .cursor_pointer()
                            .hover(|style| style.bg(rgba(theme::hover())))
                            .on_click(cx.listener(move |this, _event, _window, cx| {
                                this.recording_shortcut = Some(action.clone());
                                cx.notify();
                            }))
                            .border_b_1()
                            .border_color(rgba(theme::border()))
                            .child(
                                div()
                                    .flex_1()
                                    .text_xs()
                                    .text_color(rgba(theme::muted()))
                                    .child(key.clone()),
                            )
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(rgba(if recording {
                                        theme::warn()
                                    } else {
                                        theme::accent()
                                    }))
                                    .child(if recording {
                                        self.tr("press keys…", "按下快捷键…")
                                    } else {
                                        value.clone()
                                    }),
                            )
                            .into_any_element(),
                    );
                }
                div()
                    .flex()
                    .flex_col()
                    .children(rows)
                    .child(
                        div()
                            .pt_2()
                            .text_xs()
                            .text_color(rgba(theme::faint()))
                            .child(self.tr(
                            "Click a shortcut, then press the new key combination. Esc cancels.",
                            "点击一个快捷键，然后按下新的组合键；Esc 取消。",
                        )),
                    )
                    .into_any_element()
            }
            SettingsTab::About => div()
                .flex()
                .flex_col()
                .gap_2()
                .text_sm()
                .child(div().child(format!("{} {}", cob_brand::NAME, cob_brand::VERSION)))
                .child(
                    div()
                        .text_xs()
                        .text_color(rgba(theme::muted()))
                        .child("Rust 2024 · GPUI · alacritty_terminal · russh"),
                )
                .child(
                    div()
                        .text_xs()
                        .text_color(rgba(theme::muted()))
                        .child(format!(
                            "theme: {}\nstate: {}\nsettings: {}",
                            theme::name(self.settings.theme),
                            self.state_path.display(),
                            self.settings_path.display()
                        )),
                )
                .into_any_element(),
        };

        div()
            .absolute()
            .occlude()
            .top_0()
            .left_0()
            .size_full()
            .flex()
            .items_center()
            .justify_center()
            .bg(theme::overlay())
            .child(
                div()
                    .w(px(640.0))
                    .max_h(px(600.0))
                    .rounded_lg()
                    .bg(rgba(theme::panel()))
                    .border_1()
                    .border_color(rgba(theme::border_strong()))
                    .p_4()
                    .flex()
                    .flex_col()
                    .gap_3()
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_2()
                            .child(
                                div()
                                    .flex_1()
                                    .text_lg()
                                    .font_weight(gpui::FontWeight::BOLD)
                                    .child(self.tr("Settings", "设置")),
                            )
                            .child(
                                div()
                                    .id("settings-close")
                                    .px_1()
                                    .text_xs()
                                    .text_color(rgba(theme::muted()))
                                    .cursor_pointer()
                                    .hover(|style| style.text_color(rgba(theme::text())))
                                    .on_click(cx.listener(|this, _event, _window, cx| {
                                        this.close_settings(cx);
                                    }))
                                    .child("×"),
                            ),
                    )
                    .child(
                        div()
                            .flex()
                            .gap_1()
                            .child(tab(self.tr("General", "通用"), SettingsTab::General))
                            .child(tab(self.tr("Agents", "Agent"), SettingsTab::Agents))
                            .child(tab(self.tr("Shortcuts", "快捷键"), SettingsTab::Shortcuts))
                            .child(tab(self.tr("About", "关于"), SettingsTab::About)),
                    )
                    .child(
                        div()
                            .id("settings-body")
                            .flex_1()
                            .min_h(px(0.0))
                            .overflow_y_scroll()
                            .pt_2()
                            .child(body),
                    ),
            )
            .into_any_element()
    }

    fn file_dialog_modal(&self, cx: &mut Context<Self>) -> AnyElement {
        let Some(dialog) = self.file_dialog.as_ref() else {
            return div().into_any_element();
        };
        let path = dialog.path.clone();
        let error = self.file_error.clone();
        let panel = div()
            .w(px(500.0))
            .rounded_lg()
            .bg(rgba(theme::panel()))
            .border_1()
            .border_color(rgba(theme::border_strong()))
            .p_4()
            .flex()
            .flex_col()
            .gap_3()
            .child(
                div()
                    .text_lg()
                    .font_weight(gpui::FontWeight::BOLD)
                    .child(self.tr("Delete", "删除")),
            )
            .child(
                div()
                    .text_sm()
                    .text_color(rgba(theme::text()))
                    .child(path.clone()),
            )
            .child(
                div()
                    .text_xs()
                    .text_color(rgba(if dialog.remote {
                        theme::danger()
                    } else {
                        theme::muted()
                    }))
                    .child(if dialog.remote {
                        self.tr("This cannot be undone.", "此操作不可撤销。")
                    } else {
                        self.tr(
                            "It will be moved to the system trash.",
                            "文件会移动到系统回收站。",
                        )
                    }),
            )
            .when(error.is_some(), |this| {
                this.child(
                    div()
                        .p_2()
                        .rounded_md()
                        .bg(rgba(theme::danger_bg()))
                        .text_xs()
                        .text_color(rgba(theme::danger_text()))
                        .child(error.clone().unwrap_or_default()),
                )
            })
            .child(
                div()
                    .flex()
                    .justify_end()
                    .gap_2()
                    .child(
                        div()
                            .id("file-dialog-cancel")
                            .px_3()
                            .py_2()
                            .rounded_md()
                            .bg(rgba(theme::input_bg()))
                            .border_1()
                            .border_color(rgba(theme::border_soft()))
                            .text_sm()
                            .cursor_pointer()
                            .on_click(cx.listener(|this, _event, _window, cx| {
                                this.file_dialog = None;
                                this.file_error = None;
                                cx.notify();
                            }))
                            .child(self.tr("Cancel", "取消")),
                    )
                    .child(
                        div()
                            .id("file-dialog-confirm")
                            .px_3()
                            .py_2()
                            .rounded_md()
                            .bg(rgba(theme::danger_bg()))
                            .border_1()
                            .border_color(rgba(theme::danger_border()))
                            .text_sm()
                            .text_color(rgba(theme::danger()))
                            .cursor_pointer()
                            .on_click(cx.listener(|this, _event, _window, cx| {
                                this.commit_file_dialog(cx);
                            }))
                            .child(self.tr("Delete", "删除")),
                    ),
            );
        div()
            .absolute()
            .occlude()
            .top_0()
            .left_0()
            .size_full()
            .flex()
            .items_center()
            .justify_center()
            .bg(theme::overlay())
            .child(panel)
            .into_any_element()
    }

    fn hunk_modal(&self, cx: &mut Context<Self>) -> AnyElement {
        let Some(view) = self.hunks.as_ref() else {
            return div().into_any_element();
        };
        let mut rows = Vec::new();
        for (index, hunk) in view.hunks.iter().enumerate() {
            let lines: Vec<&str> = hunk.body.lines().collect();
            let mut body = lines
                .iter()
                .take(12)
                .map(|line| {
                    let color = if line.starts_with('+') {
                        theme::accent()
                    } else if line.starts_with('-') {
                        theme::danger()
                    } else {
                        theme::muted()
                    };
                    div()
                        .text_xs()
                        .text_color(rgba(color))
                        .child(line.to_string())
                })
                .collect::<Vec<_>>();
            if lines.len() > 12 {
                let more = lines.len() - 12;
                body.push(div().text_xs().text_color(rgba(theme::muted())).child(
                    match self.settings.language {
                        Language::En => format!("… {more} more lines (open the diff for the rest)"),
                        Language::Zh => format!("…还有 {more} 行（完整内容在 diff 里看）"),
                    },
                ));
            }
            let action = if view.staged {
                self.tr("Unstage hunk", "取消暂存此 hunk")
            } else {
                self.tr("Stage hunk", "暂存此 hunk")
            };
            rows.push(
                div()
                    .rounded_md()
                    .border_1()
                    .border_color(rgba(theme::border()))
                    .p_2()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_2()
                            .child(
                                div()
                                    .flex_1()
                                    .text_xs()
                                    .text_color(rgba(theme::text()))
                                    .child(hunk.header.clone()),
                            )
                            .child(
                                div()
                                    .id(SharedString::from(format!("apply-hunk-{index}")))
                                    .px_2()
                                    .py_1()
                                    .rounded_sm()
                                    .bg(rgba(theme::accent_bg()))
                                    .text_xs()
                                    .text_color(rgba(theme::accent()))
                                    .cursor_pointer()
                                    .on_click(cx.listener(move |this, _event, _window, cx| {
                                        this.apply_hunk(index, cx);
                                    }))
                                    .child(action),
                            ),
                    )
                    .child(div().flex().flex_col().children(body))
                    .into_any_element(),
            );
        }
        div()
            .absolute()
            .occlude()
            .top_0()
            .left_0()
            .size_full()
            .flex()
            .items_center()
            .justify_center()
            .bg(theme::overlay())
            .child(
                div()
                    .w(px(760.0))
                    .max_h(px(720.0))
                    .overflow_hidden()
                    .rounded_lg()
                    .bg(rgba(theme::panel()))
                    .border_1()
                    .border_color(rgba(theme::border_strong()))
                    .p_4()
                    .flex()
                    .flex_col()
                    .gap_3()
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_2()
                            .child(
                                div()
                                    .flex_1()
                                    .text_lg()
                                    .font_weight(gpui::FontWeight::BOLD)
                                    .child(format!("{} · {}", view.path, self.tr("hunks", "hunk"))),
                            )
                            .child(
                                div()
                                    .id("close-hunks")
                                    .px_2()
                                    .text_sm()
                                    .text_color(rgba(theme::muted()))
                                    .cursor_pointer()
                                    .on_click(cx.listener(|this, _event, _window, cx| {
                                        this.hunks = None;
                                        cx.notify();
                                    }))
                                    .child("×"),
                            ),
                    )
                    .child(
                        div()
                            .id("hunks-scroll")
                            // A bounded, scrollable list: with many hunks the
                            // dialog used to clip its own content.
                            .max_h(px(520.0))
                            .flex()
                            .flex_col()
                            .gap_2()
                            .overflow_y_scroll()
                            .track_scroll(&self.hunk_scroll)
                            .children(rows),
                    )
                    .when_some(self.git_error.clone(), |this, error| {
                        this.child(
                            div()
                                .text_xs()
                                .text_color(rgba(theme::danger()))
                                .child(error),
                        )
                    })
                    .child(
                        div()
                            .text_xs()
                            .text_color(rgba(theme::muted()))
                            .child(self.tr(
                                "Stage only some of the file's changes: each block below can be staged or unstaged on its own. Esc closes this.",
                                "这里把文件的改动拆成一块块，可以只暂存/取消暂存其中某一块（部分暂存）。按 Esc 关闭。",
                            )),
                    ),
            )
            .into_any_element()
    }

    fn custom_agent_modal(&self, cx: &mut Context<Self>) -> AnyElement {
        let Some(form) = self.custom_agent_form.as_ref() else {
            return div().into_any_element();
        };
        let field = |label: &'static str, input: Entity<TextField>| {
            div()
                .flex()
                .flex_col()
                .gap_1()
                .child(
                    div()
                        .text_xs()
                        .text_color(rgba(theme::muted()))
                        .child(label),
                )
                .child(input)
        };
        div()
            .absolute()
            .occlude()
            .top_0()
            .left_0()
            .size_full()
            .flex()
            .items_center()
            .justify_center()
            .bg(theme::overlay())
            .child(
                div()
                    .w(px(460.0))
                    .rounded_lg()
                    .bg(rgba(theme::panel()))
                    .border_1()
                    .border_color(rgba(theme::border_strong()))
                    .p_4()
                    .flex()
                    .flex_col()
                    .gap_3()
                    .child(
                        div()
                            .text_lg()
                            .font_weight(gpui::FontWeight::BOLD)
                            .child("Register custom agent"),
                    )
                    .child(div().text_xs().text_color(rgba(theme::muted())).child(
                        "It is appended to your settings and discovered on the current PATH.",
                    ))
                    .child(field("ID", form.id.clone()))
                    .child(field("NAME", form.name.clone()))
                    .child(field("BIN", form.bin.clone()))
                    .child(field("ARGS", form.args.clone()))
                    .when(form.error.is_some(), |this| {
                        this.child(
                            div()
                                .text_xs()
                                .text_color(rgba(theme::danger()))
                                .child(form.error.clone().unwrap_or_default()),
                        )
                    })
                    .child(
                        div()
                            .flex()
                            .justify_end()
                            .gap_2()
                            .child(
                                div()
                                    .id("cancel-custom-agent")
                                    .px_3()
                                    .py_1()
                                    .rounded_sm()
                                    .border_1()
                                    .border_color(rgba(theme::border_strong()))
                                    .text_sm()
                                    .text_color(rgba(theme::muted()))
                                    .cursor_pointer()
                                    .on_click(cx.listener(|this, _event, _window, cx| {
                                        this.custom_agent_form = None;
                                        cx.notify();
                                    }))
                                    .child(self.tr("Cancel", "取消")),
                            )
                            .child(
                                div()
                                    .id("save-custom-agent")
                                    .px_3()
                                    .py_1()
                                    .rounded_sm()
                                    .bg(rgba(theme::accent_bg()))
                                    .text_sm()
                                    .text_color(rgba(theme::accent()))
                                    .cursor_pointer()
                                    .on_click(cx.listener(|this, _event, _window, cx| {
                                        this.save_custom_agent(cx);
                                    }))
                                    .child("Register"),
                            ),
                    ),
            )
            .into_any_element()
    }

    /// Read-only evidence for the active pane's status, mirroring Herdr's
    /// `agent explain`. Kept in a modal so no terminal or editor state changes.
    fn explain_agent_modal(&self, cx: &mut Context<Self>) -> AnyElement {
        let meta = self
            .active_ids()
            .and_then(|(_, pane)| self.panes.get(&pane))
            .map(|pane| pane.view.read(cx).meta.clone());

        let mut rows: Vec<(String, String)> = Vec::new();
        if let Some(meta) = &meta {
            let agent = meta
                .agent
                .as_ref()
                .map(|agent| agent.name.clone())
                .unwrap_or_else(|| self.tr("none", "无"));
            let source = meta
                .agent_source
                .map(cob_agent::source_label)
                .unwrap_or("—");
            rows.push((self.tr("Agent", "Agent"), format!("{agent} · {source}")));
            rows.push((self.tr("Status", "状态"), self.tr_status(meta.status)));
            rows.push((
                self.tr("Decided by", "判定来源"),
                meta.diagnostics.reason.label().to_string(),
            ));
            rows.push((
                self.tr("Screen manifest", "屏幕清单"),
                if meta.diagnostics.has_manifest {
                    self.tr("yes", "是")
                } else {
                    self.tr("no", "否")
                },
            ));
            rows.push((
                self.tr("Matched rule", "命中规则"),
                meta.diagnostics.screen_rule.unwrap_or("—").to_string(),
            ));
            let mut visible = Vec::new();
            if meta.diagnostics.visible_idle {
                visible.push("idle");
            }
            if meta.diagnostics.visible_blocker {
                visible.push("blocked");
            }
            if meta.diagnostics.visible_working {
                visible.push("working");
            }
            rows.push((
                self.tr("Visible evidence", "可见证据"),
                if visible.is_empty() {
                    "—".to_string()
                } else {
                    visible.join(", ")
                },
            ));
            rows.push((
                self.tr("Integration", "集成上报"),
                meta.diagnostics
                    .integration
                    .map(|state| state.label().to_string())
                    .unwrap_or_else(|| "—".to_string()),
            ));
        } else {
            rows.push((
                self.tr("Session", "会话"),
                self.tr("no active pane", "没有活动窗格"),
            ));
        }

        let title = self.tr("Agent state", "Agent 状态");
        let hint = self.tr(
            "Evidence only; nothing here is persisted.",
            "仅用于诊断，不会持久化。",
        );
        let close = self.tr("Close", "关闭");

        div()
            .absolute()
            .occlude()
            .top_0()
            .left_0()
            .size_full()
            .flex()
            .items_center()
            .justify_center()
            .bg(theme::overlay())
            .child(
                div()
                    .w(px(480.0))
                    .rounded_lg()
                    .bg(rgba(theme::panel()))
                    .border_1()
                    .border_color(rgba(theme::border_strong()))
                    .p_4()
                    .flex()
                    .flex_col()
                    .gap_3()
                    .child(
                        div()
                            .text_lg()
                            .font_weight(gpui::FontWeight::BOLD)
                            .child(title),
                    )
                    .child(div().text_xs().text_color(rgba(theme::muted())).child(hint))
                    .children(rows.into_iter().map(|(label, value)| {
                        div()
                            .flex()
                            .gap_3()
                            .text_sm()
                            .child(
                                div()
                                    .w(px(150.0))
                                    .flex_shrink_0()
                                    .text_color(rgba(theme::muted()))
                                    .child(label),
                            )
                            .child(div().flex_1().child(value))
                    }))
                    .child(
                        div().flex().justify_end().child(
                            div()
                                .id("close-explain-agent")
                                .px_3()
                                .py_1()
                                .rounded_sm()
                                .border_1()
                                .border_color(rgba(theme::border_strong()))
                                .text_sm()
                                .text_color(rgba(theme::muted()))
                                .cursor_pointer()
                                .on_click(cx.listener(|this, _event, _window, cx| {
                                    this.agent_explain_open = false;
                                    cx.notify();
                                }))
                                .child(close),
                        ),
                    ),
            )
            .into_any_element()
    }

    fn palette_modal(&self, cx: &mut Context<Self>) -> AnyElement {
        let mut rows = Vec::new();
        for (index, item) in self.palette_results.iter().take(12).enumerate() {
            let active = index == self.palette_index;
            let label = match item {
                PaletteItem::Command { command, .. } => self.tr_command(*command),
                _ => item.label().to_string(),
            };
            let detail = item.detail().to_string();
            let icon = match item {
                PaletteItem::Command { .. } => "›",
                PaletteItem::File { .. } => "·",
                PaletteItem::Content { .. } => "↦",
            };
            rows.push(
                div()
                    .id(SharedString::from(format!("palette-{index}")))
                    .px_3()
                    .py_2()
                    .flex()
                    .items_center()
                    .gap_2()
                    .cursor_pointer()
                    .when(active, |this| this.bg(rgba(theme::selected())))
                    .hover(|style| style.bg(rgba(theme::hover())))
                    .on_click(cx.listener(move |this, _event, window, cx| {
                        this.palette_execute(index, window, cx);
                    }))
                    .child(
                        div()
                            .w(px(14.0))
                            .text_xs()
                            .text_color(rgba(if active {
                                theme::accent()
                            } else {
                                theme::muted()
                            }))
                            .child(icon),
                    )
                    .child(
                        div()
                            .max_w(px(280.0))
                            .overflow_hidden()
                            .text_sm()
                            .text_color(rgba(theme::text()))
                            .child(label),
                    )
                    .child(
                        div()
                            .flex_1()
                            .overflow_hidden()
                            .text_xs()
                            .text_color(rgba(theme::faint()))
                            .child(detail),
                    )
                    .into_any_element(),
            );
        }
        if rows.is_empty() {
            rows.push(
                div()
                    .p_3()
                    .text_xs()
                    .text_color(rgba(theme::muted()))
                    .child(if self.palette_busy {
                        "searching…"
                    } else {
                        "no results"
                    })
                    .into_any_element(),
            );
        }

        let mut panel = div()
            .w(px(680.0))
            .max_h(px(520.0))
            .mt(px(80.0))
            .rounded_lg()
            .bg(rgba(theme::panel()))
            .border_1()
            .border_color(rgba(theme::border_strong()))
            .flex()
            .flex_col()
            .overflow_hidden()
            .child(div().p_3().child(self.palette_input.clone()))
            .child(
                div()
                    .flex_1()
                    .overflow_hidden()
                    .flex()
                    .flex_col()
                    .children(rows),
            );
        if let Some(error) = &self.palette_error {
            panel = panel.child(
                div()
                    .px_3()
                    .py_1()
                    .text_xs()
                    .text_color(rgba(theme::danger()))
                    .child(error.clone()),
            );
        }
        panel = panel.child(
            div()
                .px_3()
                .py_2()
                .border_t_1()
                .border_color(rgba(theme::border()))
                .text_xs()
                .text_color(rgba(theme::dim()))
                .child(self.tr(
                    "↑↓ select · Enter open · Esc close · ? content search",
                    "↑↓ 选择 · Enter 打开 · Esc 关闭 · ? 搜索内容",
                )),
        );

        div()
            .absolute()
            .occlude()
            .top_0()
            .left_0()
            .size_full()
            .flex()
            .items_start()
            .justify_center()
            .bg(theme::overlay())
            .child(panel)
            .into_any_element()
    }

    fn ssh_modal(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let host = self.ssh.host.clone();
        let port = self.ssh.port.clone();
        let user = self.ssh.user.clone();
        let password = self.ssh.password.clone();
        let key_path = self.ssh.key_path.clone();
        let use_key = self.ssh.use_key;
        let trust_new = self.ssh.trust_new;
        let busy = self.ssh.busy;
        let error = self.ssh.error.clone();
        let saved_section = self.ssh_saved_section(cx);
        let password_hint = self.ssh_password_hint(cx);

        let auth_field = if use_key {
            div()
                .flex()
                .flex_col()
                .gap_1()
                .child(field_label_string(self.tr("PRIVATE KEY", "私钥")))
                .child(key_path)
                .child(
                    div()
                        .text_xs()
                        .text_color(rgba(theme::faint()))
                        .child(self.tr(
                            "Leave blank for ~/.ssh/id_ed25519",
                            "留空使用 ~/.ssh/id_ed25519",
                        )),
                )
                .into_any_element()
        } else {
            div()
                .flex()
                .flex_col()
                .gap_1()
                .child(field_label_string(self.tr("PASSWORD", "密码 / 口令")))
                .child(password)
                .into_any_element()
        };

        let panel = div()
            .w(px(520.0))
            .rounded_lg()
            .bg(rgba(theme::panel()))
            .border_1()
            .border_color(rgba(theme::border_strong()))
            .p_5()
            .flex()
            .flex_col()
            .gap_3()
            .child(
                div()
                    .text_lg()
                    .font_weight(gpui::FontWeight::BOLD)
                    .text_color(rgba(theme::text()))
                    .child(self.tr("Connect to SSH", "连接 SSH")),
            )
            .child(
                div()
                    .text_xs()
                    .text_color(rgba(theme::muted()))
                    .child(self.tr(
                        "The remote shell runs on the same terminal core as local sessions.",
                        "远程 shell 与本地会话使用同一套终端内核。",
                    )),
            )
            .child(saved_section)
            .child(
                div()
                    .flex()
                    .gap_2()
                    .child(
                        div()
                            .flex_1()
                            .flex()
                            .flex_col()
                            .gap_1()
                            .child(field_label_string(self.tr("HOST", "主机")))
                            .child(host),
                    )
                    .child(
                        div()
                            .w(px(86.0))
                            .flex()
                            .flex_col()
                            .gap_1()
                            .child(field_label_string(self.tr("PORT", "端口")))
                            .child(port),
                    ),
            )
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .child(field_label_string(self.tr("USER", "用户")))
                    .child(user),
            )
            .child(
                div()
                    .flex()
                    .gap_1()
                    .child(seg_button(
                        self.tr("Password", "密码"),
                        !use_key,
                        cx.listener(|this, _event, _window, cx| {
                            this.ssh.use_key = false;
                            cx.notify();
                        }),
                    ))
                    .child(seg_button(
                        self.tr("Private key", "私钥"),
                        use_key,
                        cx.listener(|this, _event, _window, cx| {
                            this.ssh.use_key = true;
                            cx.notify();
                        }),
                    )),
            )
            .child(auth_field)
            .child(password_hint)
            .child(
                div()
                    .id("trust-new-host")
                    .flex()
                    .items_center()
                    .gap_2()
                    .cursor_pointer()
                    .on_click(cx.listener(|this, _event, _window, cx| {
                        this.ssh.trust_new = !this.ssh.trust_new;
                        cx.notify();
                    }))
                    .child(
                        div()
                            .text_sm()
                            .text_color(rgba(if trust_new {
                                theme::accent()
                            } else {
                                theme::muted()
                            }))
                            .child(if trust_new { "[x]" } else { "[ ]" }),
                    )
                    .child(
                        div()
                            .text_xs()
                            .text_color(rgba(theme::muted()))
                            .child(self.tr(
                                "Trust a new host key (appended to ~/.ssh/known_hosts)",
                                "信任新主机密钥（追加到 ~/.ssh/known_hosts）",
                            )),
                    ),
            )
            .when(error.is_some(), |this| {
                this.child(
                    div()
                        .p_2()
                        .rounded_md()
                        .bg(rgba(theme::danger_bg()))
                        .text_xs()
                        .text_color(rgba(theme::danger_text()))
                        .child(error.clone().unwrap_or_default()),
                )
            })
            .child(
                div()
                    .flex()
                    .justify_end()
                    .gap_2()
                    .pt_1()
                    .child(
                        div()
                            .id("ssh-cancel")
                            .px_3()
                            .py_2()
                            .rounded_md()
                            .bg(rgba(theme::input_bg()))
                            .border_1()
                            .border_color(rgba(theme::border_soft()))
                            .text_sm()
                            .cursor_pointer()
                            .hover(|style| style.bg(rgba(theme::hover_strong())))
                            .on_click(cx.listener(|this, _event, _window, cx| {
                                this.close_ssh(cx);
                                cx.notify();
                            }))
                            .child(self.tr("Cancel", "取消")),
                    )
                    .child(
                        div()
                            .id("ssh-connect")
                            .px_3()
                            .py_2()
                            .rounded_md()
                            .bg(rgba(theme::accent_bg()))
                            .border_1()
                            .border_color(rgba(theme::accent_border()))
                            .text_sm()
                            .text_color(rgba(theme::accent()))
                            .cursor_pointer()
                            .hover(|style| style.bg(rgba(theme::accent_hover())))
                            .on_click(cx.listener(|this, _event, _window, cx| {
                                this.connect_ssh(cx);
                            }))
                            .child(if busy {
                                self.tr("Connecting…", "连接中…")
                            } else {
                                self.tr("Connect", "连接")
                            }),
                    ),
            );

        div()
            .absolute()
            .occlude()
            .top_0()
            .left_0()
            .size_full()
            .flex()
            .items_center()
            .justify_center()
            .bg(theme::overlay())
            .child(panel)
    }

    fn rename_modal(&self, cx: &mut Context<Self>) -> AnyElement {
        let Some(state) = self.rename.as_ref() else {
            return div().into_any_element();
        };
        let input = state.input.clone();
        div()
            .absolute()
            .occlude()
            .top_0()
            .left_0()
            .size_full()
            .flex()
            .items_center()
            .justify_center()
            .bg(theme::overlay())
            .child(
                div()
                    .w(px(360.0))
                    .rounded_lg()
                    .bg(rgba(theme::panel()))
                    .border_1()
                    .border_color(rgba(theme::border_strong()))
                    .p_4()
                    .flex()
                    .flex_col()
                    .gap_3()
                    .child(
                        div()
                            .text_lg()
                            .font_weight(gpui::FontWeight::BOLD)
                            .child(self.tr("Rename", "重命名")),
                    )
                    .child(field_label_string(self.tr("NAME", "名称")))
                    .child(input)
                    .child(
                        div()
                            .flex()
                            .justify_end()
                            .gap_2()
                            .child(
                                div()
                                    .id("rename-cancel")
                                    .px_3()
                                    .py_2()
                                    .rounded_md()
                                    .bg(rgba(theme::input_bg()))
                                    .border_1()
                                    .border_color(rgba(theme::border_soft()))
                                    .text_sm()
                                    .cursor_pointer()
                                    .on_click(cx.listener(|this, _event, _window, cx| {
                                        this.rename = None;
                                        cx.notify();
                                    }))
                                    .child(self.tr("Cancel", "取消")),
                            )
                            .child(
                                div()
                                    .id("rename-save")
                                    .px_3()
                                    .py_2()
                                    .rounded_md()
                                    .bg(rgba(theme::accent_bg()))
                                    .border_1()
                                    .border_color(rgba(theme::accent_border()))
                                    .text_sm()
                                    .text_color(rgba(theme::accent()))
                                    .cursor_pointer()
                                    .on_click(cx.listener(|this, _event, _window, cx| {
                                        this.commit_rename(cx);
                                    }))
                                    .child(self.tr("Save", "保存")),
                            ),
                    ),
            )
            .into_any_element()
    }

    fn new_tab_modal(&self, cx: &mut Context<Self>) -> AnyElement {
        let Some(input) = self.new_tab_input.clone() else {
            return div().into_any_element();
        };
        div()
            .absolute()
            .occlude()
            .top_0()
            .left_0()
            .size_full()
            .flex()
            .items_center()
            .justify_center()
            .bg(theme::overlay())
            .child(
                div()
                    .w(px(440.0))
                    .rounded_lg()
                    .bg(rgba(theme::panel()))
                    .border_1()
                    .border_color(rgba(theme::border_strong()))
                    .p_5()
                    .flex()
                    .flex_col()
                    .gap_3()
                    .child(
                        div()
                            .text_lg()
                            .font_weight(gpui::FontWeight::BOLD)
                            .child(self.tr("New tab", "新建标签")),
                    )
                    .child(
                        div()
                            .text_xs()
                            .text_color(rgba(theme::muted()))
                            .child(self.tr(
                                "Name this tab. Press Enter to create it.",
                                "给标签起个名字，按 Enter 创建。",
                            )),
                    )
                    .child(field_label_string(self.tr("TAB NAME", "标签名称")))
                    .child(input)
                    .child(
                        div()
                            .flex()
                            .justify_end()
                            .gap_2()
                            .child(
                                div()
                                    .id("new-tab-cancel")
                                    .px_3()
                                    .py_2()
                                    .rounded_md()
                                    .bg(rgba(theme::input_bg()))
                                    .border_1()
                                    .border_color(rgba(theme::border_soft()))
                                    .text_sm()
                                    .cursor_pointer()
                                    .hover(|style| style.bg(rgba(theme::hover_strong())))
                                    .on_click(cx.listener(|this, _event, _window, cx| {
                                        this.new_tab_input = None;
                                        cx.notify();
                                    }))
                                    .child(self.tr("Cancel", "取消")),
                            )
                            .child(
                                div()
                                    .id("new-tab-create")
                                    .px_3()
                                    .py_2()
                                    .rounded_md()
                                    .bg(rgba(theme::accent_bg()))
                                    .border_1()
                                    .border_color(rgba(theme::accent_border()))
                                    .text_sm()
                                    .text_color(rgba(theme::accent()))
                                    .cursor_pointer()
                                    .hover(|style| style.bg(rgba(theme::accent_hover())))
                                    .on_click(cx.listener(|this, _event, window, cx| {
                                        this.commit_new_tab(window, cx);
                                    }))
                                    .child(self.tr("Create", "创建")),
                            ),
                    ),
            )
            .into_any_element()
    }

    fn workspace_modal(&self, cx: &mut Context<Self>) -> AnyElement {
        let Some(input) = self.workspace_input.clone() else {
            return div().into_any_element();
        };
        let error = self.workspace_error.clone();
        let recent_section = self.workspace_recent_section(cx);
        div()
            .absolute()
            .occlude()
            .top_0()
            .left_0()
            .size_full()
            .flex()
            .items_center()
            .justify_center()
            .bg(theme::overlay())
            .child(
                div()
                    .w(px(560.0))
                    .rounded_lg()
                    .bg(rgba(theme::panel()))
                    .border_1()
                    .border_color(rgba(theme::border_strong()))
                    .p_5()
                    .flex()
                    .flex_col()
                    .gap_3()
                    .child(
                        div()
                            .text_lg()
                            .font_weight(gpui::FontWeight::BOLD)
                            .child(self.tr("Add workspace", "添加工作区")),
                    )
                    .child(div().text_xs().text_color(rgba(theme::muted())).child(self.tr(
                        "A workspace is a local folder. Recent local folders and SSH sessions are listed below.",
                        "工作区是本地目录。下面可以快速选择最近打开的本机目录或 SSH 会话。",
                    )))
                    .child(field_label_string(self.tr("FOLDER", "目录")))
                    .child(input)
                    .child(recent_section)
                    .when(error.is_some(), |this| {
                        this.child(
                            div()
                                .p_2()
                                .rounded_md()
                                .bg(rgba(theme::danger_bg()))
                                .text_xs()
                                .text_color(rgba(theme::danger_text()))
                                .child(error.clone().unwrap_or_default()),
                        )
                    })
                    .child(
                        div()
                            .flex()
                            .justify_end()
                            .gap_2()
                            .child(
                                div()
                                    .id("workspace-cancel")
                                    .px_3()
                                    .py_2()
                                    .rounded_md()
                                    .bg(rgba(theme::input_bg()))
                                    .border_1()
                                    .border_color(rgba(theme::border_soft()))
                                    .text_sm()
                                    .cursor_pointer()
                                    .hover(|style| style.bg(rgba(theme::hover_strong())))
                                    .on_click(cx.listener(|this, _event, _window, cx| {
                                        this.workspace_input = None;
                                        this.workspace_error = None;
                                        cx.notify();
                                    }))
                                    .child(self.tr("Cancel", "取消")),
                            )
                            .child(
                                div()
                                    .id("workspace-add")
                                    .px_3()
                                    .py_2()
                                    .rounded_md()
                                    .bg(rgba(theme::accent_bg()))
                                    .border_1()
                                    .border_color(rgba(theme::accent_border()))
                                    .text_sm()
                                    .text_color(rgba(theme::accent()))
                                    .cursor_pointer()
                                    .hover(|style| style.bg(rgba(theme::accent_hover())))
                                    .on_click(cx.listener(|this, _event, window, cx| {
                                        this.commit_workspace(window, cx);
                                    }))
                                    .child(self.tr("Add", "添加")),
                            ),
                    ),
            )
            .into_any_element()
    }

    fn close_workspace_modal(&self, cx: &mut Context<Self>) -> AnyElement {
        let Some(id) = self.pending_workspace_close.clone() else {
            return div().into_any_element();
        };
        let name = self
            .workspaces
            .get(&id)
            .map(|workspace| workspace.name.clone())
            .unwrap_or_else(|| self.tr("this workspace", "此工作区").to_string());
        div()
            .absolute()
            .occlude()
            .top_0()
            .left_0()
            .size_full()
            .flex()
            .items_center()
            .justify_center()
            .bg(theme::overlay())
            .child(
                div()
                    .w(px(460.0))
                    .rounded_lg()
                    .bg(rgba(theme::panel()))
                    .border_1()
                    .border_color(rgba(theme::border_strong()))
                    .p_5()
                    .flex()
                    .flex_col()
                    .gap_3()
                    .child(
                        div()
                            .text_lg()
                            .font_weight(gpui::FontWeight::BOLD)
                            .child(self.tr("Close workspace", "关闭工作区")),
                    )
                    .child(
                        div()
                            .text_sm()
                            .text_color(rgba(theme::text_secondary()))
                            .child(match self.settings.language {
                                Language::En => format!("Close \"{name}\"?"),
                                Language::Zh => format!("要关闭“{name}”吗？"),
                            }),
                    )
                    .child(
                        div()
                            .text_xs()
                            .text_color(rgba(theme::muted()))
                            .child(self.tr(
                                "Its tabs and terminal sessions will end. The folder itself is not deleted.",
                                "该工作区里的标签页和终端会话会结束，文件夹本身不会被删除。",
                            )),
                    )
                    .child(
                        div()
                            .flex()
                            .justify_end()
                            .gap_2()
                            .child(
                                div()
                                    .id("close-workspace-cancel")
                                    .px_3()
                                    .py_2()
                                    .rounded_md()
                                    .bg(rgba(theme::input_bg()))
                                    .border_1()
                                    .border_color(rgba(theme::border_soft()))
                                    .text_sm()
                                    .cursor_pointer()
                                    .hover(|style| style.bg(rgba(theme::hover_strong())))
                                    .on_click(cx.listener(|this, _event, _window, cx| {
                                        this.pending_workspace_close = None;
                                        cx.notify();
                                    }))
                                    .child(self.tr("Cancel", "取消")),
                            )
                            .child(
                                div()
                                    .id("close-workspace-confirm")
                                    .px_3()
                                    .py_2()
                                    .rounded_md()
                                    .bg(rgba(theme::danger_bg()))
                                    .border_1()
                                    .border_color(rgba(theme::danger_border()))
                                    .text_sm()
                                    .text_color(rgba(theme::danger_text()))
                                    .cursor_pointer()
                                    .hover(|style| {
                                        style
                                            .bg(rgba(theme::danger()))
                                            .text_color(rgba(theme::bg()))
                                    })
                                    .on_click(cx.listener(|this, _event, window, cx| {
                                        this.confirm_remove_workspace(window, cx);
                                    }))
                                    .child(self.tr("Close", "关闭")),
                            ),
                    ),
            )
            .into_any_element()
    }

    /// Back / forward buttons that float in the middle of the title bar. The
    /// mouse equivalent of Alt+Left / Alt+Right: greyed out and inert until the
    /// jump history has somewhere to go.
    fn titlebar_nav_button(
        &self,
        id: &'static str,
        glyph: &'static str,
        enabled: bool,
        forward: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        div()
            .id(id)
            .w(px(TITLEBAR_NAV_BUTTON))
            .h(px(22.0))
            .flex()
            .items_center()
            .justify_center()
            .rounded_md()
            .text_sm()
            .text_color(rgba(if enabled {
                theme::text_secondary()
            } else {
                theme::disabled()
            }))
            .when(enabled, |this| {
                this.cursor_pointer()
                    .hover(|style| {
                        style
                            .bg(rgba(theme::hover_strong()))
                            .text_color(rgba(theme::text()))
                    })
                    .on_click(cx.listener(move |this, _event, _window, cx| {
                        if forward {
                            this.navigate_forward(cx);
                        } else {
                            this.navigate_back(cx);
                        }
                    }))
            })
            .child(glyph)
            .into_any_element()
    }

    fn titlebar(&self, window: &Window, cx: &mut Context<Self>) -> AnyElement {
        let maximized = window.is_maximized();
        let button = |id: &'static str,
                      glyph: &'static str,
                      area: WindowControlArea,
                      danger: bool|
         -> AnyElement {
            div()
                .id(id)
                .w(px(44.0))
                .h_full()
                .flex()
                .items_center()
                .justify_center()
                .text_sm()
                .text_color(rgba(if danger {
                    theme::muted()
                } else {
                    theme::text_secondary()
                }))
                .cursor_pointer()
                .hover(move |style| {
                    if danger {
                        style
                            .bg(rgba(theme::danger_bg()))
                            .text_color(rgba(theme::danger()))
                    } else {
                        style.bg(rgba(theme::hover_strong()))
                    }
                })
                .window_control_area(area)
                .child(glyph)
                .into_any_element()
        };
        let can_back = !self.nav.back.is_empty();
        let can_forward = !self.nav.forward.is_empty();
        // The jump buttons sit at the exact centre of the window. The title bar
        // is split into two drag regions around them instead of one full-width
        // region: Windows treats a "drag" hitbox as the caption, which would
        // swallow the button clicks and turn a double click into maximise. The
        // left region is as wide as the centre plus the right region so the
        // buttons land on the window's vertical centre line.
        let (window_width, _) = logical_window_size(window);
        let nav_width = TITLEBAR_NAV_BUTTON * 2.0 + TITLEBAR_NAV_GAP;
        let left_width = ((window_width - nav_width) / 2.0).max(0.0);

        div()
            .h(px(TITLEBAR_HEIGHT))
            .w_full()
            .flex_shrink_0()
            .flex()
            .items_center()
            .bg(rgba(theme::panel()))
            .border_b_1()
            .border_color(rgba(theme::border()))
            .child(
                div()
                    .id("titlebar-drag")
                    .w(px(left_width))
                    .flex_shrink_0()
                    .h_full()
                    .pl_4()
                    .flex()
                    .items_center()
                    .gap_2()
                    .window_control_area(WindowControlArea::Drag)
                    .child(img(TITLEBAR_LOGO.clone()).flex_shrink_0().size(px(16.0)))
                    .child(
                        div()
                            .text_sm()
                            .font_weight(gpui::FontWeight::SEMIBOLD)
                            .text_color(rgba(theme::text()))
                            .child(cob_brand::NAME),
                    ),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(TITLEBAR_NAV_GAP))
                    .flex_shrink_0()
                    .child(self.titlebar_nav_button("titlebar-back", "←", can_back, false, cx))
                    .child(self.titlebar_nav_button(
                        "titlebar-forward",
                        "→",
                        can_forward,
                        true,
                        cx,
                    )),
            )
            .child(
                div()
                    .id("titlebar-drag-right")
                    .flex_1()
                    .h_full()
                    .window_control_area(WindowControlArea::Drag),
            )
            .child(button("titlebar-min", "—", WindowControlArea::Min, false))
            .child(button(
                "titlebar-max",
                if maximized { "❐" } else { "□" },
                WindowControlArea::Max,
                false,
            ))
            .child(button(
                "titlebar-close",
                "×",
                WindowControlArea::Close,
                true,
            ))
            .into_any_element()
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
        // Hot exit: keep dirty buffers in `backups/` for the next launch.
        if self.settings.editor.hot_exit {
            self.write_hot_exit_backups();
        }
        if let Some(id) = self.workspaces.active_id().map(str::to_string) {
            self.workspace_states.workspaces.insert(
                id,
                WorkspaceEditorState {
                    open: self
                        .editors
                        .iter()
                        .map(|file| StoredEditor {
                            path: file.path.clone(),
                            remote: file.remote.is_some(),
                            cursor: file.cursor,
                            preview: file.tab_preview,
                        })
                        .collect(),
                    active: self.active_editor,
                    search_history: self.file_search.history.clone(),
                },
            );
            let _ = save_workspace_states(&self.workspace_state_path, &self.workspace_states);
        }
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
        let cursor = editor_byte_to_utf16(&file.text, file.cursor);
        Some(UTF16Selection {
            range: cursor..cursor,
            reversed: false,
        })
    }

    fn marked_text_range(
        &self,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<Range<usize>> {
        let file = self.active_file()?;
        self.editor_ime_marked.clone().map(|range| {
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
        let marked = self.editor_ime_marked.take();
        let range = range_utf16
            .and_then(|range| {
                self.active_file().map(|file| {
                    editor_utf16_to_byte(&file.text, range.start)
                        ..editor_utf16_to_byte(&file.text, range.end)
                })
            })
            .or(marked.clone())
            .or_else(|| self.active_file().map(|file| file.cursor..file.cursor))
            .unwrap_or(0..0);
        if self
            .editor_replace_ime_range(range, text, marked.is_none())
            .is_some()
        {
            self.reveal_editor_cursor();
            self.schedule_autosave(cx);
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
        let marked = self.editor_ime_marked.take();
        let range = range_utf16
            .and_then(|range| {
                self.active_file().map(|file| {
                    editor_utf16_to_byte(&file.text, range.start)
                        ..editor_utf16_to_byte(&file.text, range.end)
                })
            })
            .or(marked.clone())
            .or_else(|| self.active_file().map(|file| file.cursor..file.cursor))
            .unwrap_or(0..0);
        // Only the first update of a composition records history; the rest are
        // intermediate spellings of the same input.
        let record_history = marked.is_none();
        if let Some(replaced) = self.editor_replace_ime_range(range, new_text, record_history) {
            self.editor_ime_marked = Some(replaced);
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
        self.remember_window_size(window);
        self.handle_window_autosave(window, cx);
        self.sync_tree_filter(cx);
        self.sync_palette(cx);
        self.sync_file_search(cx);
        self.sync_find(cx);
        let (root_width, root_height) = logical_window_size(window);
        if let Some(pane_id) = self.focus_pending.take() {
            if let Some(pane) = self.panes.get(&pane_id) {
                pane.view.read(cx).focus(window);
            }
        }
        if self.focus_editor_pending {
            if self.editor_focus.is_focused(window) {
                self.focus_editor_pending = false;
            } else {
                let focus = self.editor_focus.clone();
                window.on_next_frame(move |window, _cx| window.focus(&focus));
            }
        }

        let active_root = self
            .layout
            .active()
            .and_then(|tab| tab.root.clone().map(|root| (tab.id.clone(), root)));
        let content = if let Some((tab_id, root)) = active_root {
            self.render_node(&tab_id, &root, window, cx)
        } else {
            div()
                .size_full()
                .flex()
                .items_center()
                .justify_center()
                .text_color(rgba(theme::muted()))
                .child(self.tr(
                    "No session. Press + in the tab bar.",
                    "没有会话。点击标签栏的 + 新建。",
                ))
                .into_any_element()
        };

        let sidebar = self.sidebar(window, cx).into_any_element();
        let sidebar_gutter = self.sidebar_gutter(cx);
        let tab_bar = self.tab_bar(window, cx).into_any_element();
        let status = self.status_bar(cx).into_any_element();
        let editor_panel = (!self.editors.is_empty() && !self.editor_fullscreen)
            .then(|| self.render_editor_panel(window, cx).into_any_element());
        let editor_overlay = (self.editor_fullscreen && !self.editors.is_empty())
            .then(|| self.render_editor_fullscreen(root_width, window, cx));
        let dock = self.render_dock(window, cx);
        let ssh_modal = self.show_ssh.then(|| self.ssh_modal(cx).into_any_element());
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
        let hunk_modal = self.hunks.is_some().then(|| self.hunk_modal(cx));
        let settings_modal = self.show_settings.then(|| self.settings_modal(cx));
        let explain_modal = self
            .agent_explain_open
            .then(|| self.explain_agent_modal(cx));
        let context_menu = self
            .context_menu
            .as_ref()
            .map(|_| self.render_context_menu(window, cx));

        div()
            .id("cobdeck-root")
            .relative()
            .flex()
            .flex_col()
            .w(px(root_width))
            .h(px(root_height))
            .bg(rgba(theme::bg()))
            .text_color(rgba(theme::text()))
            .font_family("Segoe UI")
            .capture_key_down(cx.listener(Self::capture_key))
            // The editor resizer drag is tracked on the root: the pointer can
            // move past the 6 px splitter (in either direction), so a handler
            // on the editor panel alone stops receiving events mid-drag. This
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
                    this.settings.editor_width = width;
                    cx.notify();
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
            .on_drop::<ExternalPaths>({
                let view = cx.entity().downgrade();
                move |paths, _window, cx| {
                    let paths = paths.paths().to_vec();
                    let _ = view.update(cx, |this, cx| {
                        this.handle_dropped_files(paths, cx);
                    });
                }
            })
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
                    .when(self.sidebar_open, |this| {
                        this.child(sidebar).child(sidebar_gutter)
                    })
                    .child(
                        div()
                            .relative()
                            .flex_grow()
                            .flex_shrink()
                            .flex_basis(px(0.0))
                            .min_w(px(0.0))
                            .min_h(px(0.0))
                            .flex()
                            .flex_col()
                            .overflow_hidden()
                            .child(tab_bar)
                            .child(
                                div()
                                    .flex_grow()
                                    .flex_shrink()
                                    .flex_basis(px(0.0))
                                    .min_h(px(0.0))
                                    .overflow_hidden()
                                    .p_2()
                                    .child(content),
                            ),
                    )
                    .children(editor_panel)
                    .child(dock),
            )
            .child(status)
            .children(editor_overlay)
            .children(ssh_modal)
            .children(rename_modal)
            .children(workspace_modal)
            .children(new_tab_modal)
            .children(close_workspace_modal)
            .children(discard_modal)
            .children(move_conflict_modal)
            .children(file_dialog_modal)
            .children(hunk_modal)
            .children(settings_modal)
            .children(explain_modal)
            .children(custom_agent_modal)
            .children(palette_modal)
            .children(context_menu)
    }
}

fn logical_window_size(window: &Window) -> (f32, f32) {
    let size = window.viewport_size();
    (f32::from(size.width), f32::from(size.height))
}

/// Child index of a hunk's first row in the diff scroll container. Every gap
/// between hunks is a single child, no matter how many context lines it shows,
/// and every hunk row is a direct child.
/// Parse `@@ -old_start,old_count +new_start,new_count @@`.
fn parse_hunk_header(header: &str) -> Option<(usize, usize, usize, usize)> {
    let rest = header.strip_prefix("@@ -")?;
    let rest = rest.split(" @@").next()?;
    let (old, new) = rest.split_once(" +")?;
    let parse = |value: &str| -> Option<(usize, usize)> {
        let (start, count) = value.split_once(',').unwrap_or((value, "1"));
        Some((start.parse().ok()?, count.parse().ok()?))
    };
    let (old_start, old_count) = parse(old)?;
    let (new_start, new_count) = parse(new)?;
    Some((old_start, old_count, new_start, new_count))
}

fn diff_hunk_child_index(diff: &FileDiff, hunk: usize) -> usize {
    let mut index = 0usize;
    for (position, entry) in diff.hunks.iter().enumerate() {
        if position > 0 {
            index += 1;
        }
        if position == hunk {
            return index;
        }
        index += entry.last_row - entry.first_row;
    }
    index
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

/// Render a line split around its changed span, with the real characters
/// intact. A whitespace-only span gets a minimum width so an added or removed
/// space is still a visible block of stronger colour.
fn diff_span_text(
    text: &str,
    highlight: Option<(Range<usize>, u32)>,
    text_color: u32,
) -> AnyElement {
    let Some((range, color)) = highlight else {
        return text.to_string().into_any_element();
    };
    let start = range.start.min(text.len());
    let end = range.end.min(text.len()).max(start);
    if start >= end {
        return text.to_string().into_any_element();
    }
    let before = &text[..start];
    let changed = &text[start..end];
    let after = &text[end..];
    let whitespace = changed.chars().all(char::is_whitespace);
    div()
        .flex()
        .items_center()
        .whitespace_nowrap()
        .text_color(rgba(text_color))
        .when(!before.is_empty(), |this| this.child(before.to_string()))
        .child(
            div()
                .flex_shrink_0()
                .h(px(16.0))
                .flex()
                .items_center()
                .bg(rgba(color))
                .when(whitespace, |this| this.min_w(px(8.0)))
                .child(changed.to_string()),
        )
        .when(!after.is_empty(), |this| this.child(after.to_string()))
        .into_any_element()
}

fn working_lines(text: &str) -> Vec<&str> {
    if text.is_empty() {
        Vec::new()
    } else {
        text.strip_suffix('\n')
            .unwrap_or(text)
            .split('\n')
            .collect()
    }
}

fn diff_cursor_text(text: &str, column: usize, color: u32) -> AnyElement {
    let caret = text
        .char_indices()
        .nth(column)
        .map(|(offset, _)| offset)
        .unwrap_or(text.len());
    div()
        .flex()
        .items_center()
        .whitespace_nowrap()
        .text_color(rgba(color))
        .child(text[..caret].to_string())
        .child(
            div()
                .w(px(2.0))
                .h(px(15.0))
                .flex_shrink_0()
                .bg(rgba(theme::accent())),
        )
        .child(text[caret..].to_string())
        .into_any_element()
}

fn diff_gutter(line: Option<usize>, changed: bool) -> AnyElement {
    div()
        .w(px(38.0))
        .flex_shrink_0()
        .pr_1()
        .text_right()
        .text_xs()
        .text_color(rgba(if changed {
            theme::text_secondary()
        } else {
            theme::dim()
        }))
        .child(line.map(|line| line.to_string()).unwrap_or_default())
        .into_any_element()
}

fn diff_cell_text(text: Option<&String>, color: u32) -> AnyElement {
    div()
        .flex_1()
        .min_w(px(0.0))
        .overflow_hidden()
        .whitespace_nowrap()
        .text_xs()
        .text_color(rgba(color))
        .child(text.cloned().unwrap_or_default())
        .into_any_element()
}

fn diff_context_row(
    old_line: usize,
    new_line: usize,
    old_text: Option<&String>,
    new_text: Option<&String>,
) -> AnyElement {
    div()
        .flex()
        .h(px(18.0))
        .flex_shrink_0()
        .w_full()
        .child(
            div()
                .flex()
                .flex_1()
                .min_w(px(0.0))
                .h_full()
                .overflow_hidden()
                .child(diff_gutter(Some(old_line), false))
                .child(diff_cell_text(old_text, theme::text_secondary())),
        )
        .child(
            div()
                .w(px(24.0))
                .h_full()
                .flex_shrink_0()
                .flex()
                .items_center()
                .justify_center()
                .child(div().w(px(1.0)).h_full().bg(rgba(theme::border_soft()))),
        )
        .child(
            div()
                .flex()
                .flex_1()
                .min_w(px(0.0))
                .h_full()
                .overflow_hidden()
                .child(diff_gutter(Some(new_line), false))
                .child(diff_cell_text(new_text, theme::text_secondary())),
        )
        .into_any_element()
}

fn rgba(hex: u32) -> Rgba {
    rgb(hex)
}

fn status_color(status: SessionStatus) -> u32 {
    match status {
        SessionStatus::Starting => theme::muted(),
        SessionStatus::Working => theme::accent(),
        SessionStatus::Thinking => theme::info(),
        SessionStatus::Waiting => theme::warn(),
        SessionStatus::Blocked => theme::danger(),
        SessionStatus::Idle => theme::muted(),
        SessionStatus::Exited => theme::faint(),
        SessionStatus::Error => theme::danger(),
    }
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

fn git_label_color(label: &str) -> u32 {
    match label {
        "!" | "D" => theme::danger(),
        "M" | "T" => theme::warn(),
        "R" | "C" => theme::info(),
        "A" => theme::accent(),
        "U" => theme::success_text(),
        _ => theme::muted(),
    }
}

fn looks_like_shell_title(title: &str) -> bool {
    let lower = title.to_ascii_lowercase();
    ["powershell", "pwsh", "cmd.exe", "bash", "zsh"]
        .iter()
        .any(|shell| lower.contains(shell))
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
                    cwd: pane.cwd.clone(),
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
    let path = state_path.with_file_name("layouts.json");
    let Ok(text) = std::fs::read_to_string(path) else {
        return LayoutStore::default();
    };
    serde_json::from_str(&text).unwrap_or_default()
}

fn save_layout_store(path: &Path, store: &LayoutStore) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|error| error.to_string())?;
    }
    let mut store = store.clone();
    store.version = 1;
    let text = serde_json::to_string_pretty(&store).map_err(|error| error.to_string())?;
    let temp = path.with_extension("json.tmp");
    std::fs::write(&temp, text).map_err(|error| error.to_string())?;
    if path.exists() {
        let _ = std::fs::remove_file(path);
    }
    std::fs::rename(&temp, path).map_err(|error| error.to_string())
}

fn load_workspace_states(path: &Path) -> WorkspaceStateStore {
    let Ok(text) = std::fs::read_to_string(path) else {
        return WorkspaceStateStore::default();
    };
    serde_json::from_str(&text).unwrap_or_default()
}

fn save_workspace_states(path: &Path, store: &WorkspaceStateStore) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|error| error.to_string())?;
    }
    let mut store = store.clone();
    store.version = 1;
    let text = serde_json::to_string_pretty(&store).map_err(|error| error.to_string())?;
    let temp = path.with_extension("json.tmp");
    std::fs::write(&temp, text).map_err(|error| error.to_string())?;
    if path.exists() {
        let _ = std::fs::remove_file(path);
    }
    std::fs::rename(&temp, path).map_err(|error| error.to_string())
}

pub(crate) fn default_state_path() -> PathBuf {
    app_state_path()
}

/// Resolve `state.json`, preferring the per-user config directory and falling
/// back to a portable directory beside the executable or in the cwd.
///
/// Every candidate first gets the pre-rename directory copied into it, so an
/// upgrade keeps workspaces, saved sessions and settings instead of silently
/// starting from scratch.
fn app_state_path() -> PathBuf {
    if let Some(config) = dirs::config_dir() {
        if let Some(path) = state_path_under(&config, cob_brand::SLUG, cob_brand::LEGACY_SLUG) {
            return path;
        }
    }
    if let Some(exe_dir) = std::env::current_exe()
        .ok()
        .and_then(|exe| exe.parent().map(PathBuf::from))
    {
        let current = format!(".{}", cob_brand::SLUG);
        let legacy = format!(".{}", cob_brand::LEGACY_SLUG);
        if let Some(path) = state_path_under(&exe_dir, &current, &legacy) {
            return path;
        }
    }
    let cwd = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
    let current = format!(".{}", cob_brand::SLUG);
    let legacy = format!(".{}", cob_brand::LEGACY_SLUG);
    state_path_under(&cwd, &current, &legacy)
        .unwrap_or_else(|| cwd.join(current).join("state.json"))
}

/// Pick `<base>/<name>/state.json` when that directory is writable, migrating
/// data from `<base>/<legacy>` first.
fn state_path_under(base: &Path, name: &str, legacy: &str) -> Option<PathBuf> {
    let dir = base.join(name);
    if !writable_dir(&dir) {
        return None;
    }
    migrate_legacy_state(&base.join(legacy), &dir);
    Some(dir.join("state.json"))
}

/// Copy a pre-rename state directory once. Existing files in the new
/// directory always win, so a partially migrated or newer install is kept.
fn migrate_legacy_state(legacy: &Path, current: &Path) {
    if current.join("state.json").exists() || !legacy.is_dir() {
        return;
    }
    match copy_missing(legacy, current) {
        Ok(0) => {}
        Ok(copied) => log::info!(
            "{}: migrated {copied} file(s) from {}",
            cob_brand::NAME,
            legacy.display()
        ),
        Err(error) => log::warn!(
            "{}: could not migrate state from {}: {error}",
            cob_brand::NAME,
            legacy.display()
        ),
    }
}

/// Recursively copy files that do not exist yet, returning how many were
/// written. Directories are created as needed.
fn copy_missing(source: &Path, target: &Path) -> std::io::Result<usize> {
    std::fs::create_dir_all(target)?;
    let mut copied = 0;
    for entry in std::fs::read_dir(source)? {
        let entry = entry?;
        let from = entry.path();
        let to = target.join(entry.file_name());
        let file_type = entry.file_type()?;
        if file_type.is_dir() {
            copied += copy_missing(&from, &to)?;
        } else if file_type.is_file() && !to.exists() {
            std::fs::copy(&from, &to)?;
            copied += 1;
        }
    }
    Ok(copied)
}

/// Some sandboxed/portable launches cannot write to AppData even though the
/// directory can be created. Probe with a real file before choosing the path.
fn writable_dir(dir: &Path) -> bool {
    if std::fs::create_dir_all(dir).is_err() {
        return false;
    }
    let probe = dir.join(".write-probe");
    match std::fs::write(&probe, b"probe") {
        Ok(()) => {
            let _ = std::fs::remove_file(probe);
            true
        }
        Err(_) => false,
    }
}

fn display_path(path: &Path) -> String {
    let text = path.display().to_string();
    if let Some(rest) = text.strip_prefix(r"\\?\") {
        rest.to_string()
    } else {
        text
    }
}

fn shq(value: &str) -> String {
    format!("'{}'", value.replace('\'', "'\\''"))
}

/// Reconstruct the working-tree text represented by a diff. The editor works
/// on LF text just like the normal file editor does.
fn diff_working_text(diff: &FileDiff) -> String {
    let mut text = diff.new_lines.join("\n");
    if diff.new_ends_with_newline {
        text.push('\n');
    }
    text
}

fn local_diff_working(diff: &FileDiff, fs: &LocalFs) -> Option<DiffWorkingFile> {
    if diff.staged || !diff.new_exists || diff.binary || diff.truncated {
        return None;
    }
    let text = diff_working_text(diff);
    let content = fs.read_file(&diff.path).ok()?;
    let size = content.size.max(text.len() as u64);
    Some(DiffWorkingFile {
        text,
        save_path: diff.path.clone(),
        abs_path: fs.root().join(&diff.path),
        etag: content.etag,
        mtime: content.mtime,
        size,
        remote: None,
    })
}

fn remote_diff_working(diff: &FileDiff, fs: &RemoteFs) -> Option<DiffWorkingFile> {
    if diff.staged || !diff.new_exists || diff.binary || diff.truncated {
        return None;
    }
    let text = diff_working_text(diff);
    let size = text.len() as u64;
    Some(DiffWorkingFile {
        text,
        save_path: diff.path.clone(),
        abs_path: PathBuf::new(),
        etag: String::new(),
        mtime: 0,
        size,
        remote: Some(fs.clone()),
    })
}

/// Whether `git show <rev>:<path>` failed only because the path does not exist
/// on that side of the diff (a newly added or deleted file).
fn remote_show_missing(stderr: &str) -> bool {
    stderr.contains("does not exist")
        || stderr.contains("exists on disk, but not in")
        || stderr.contains("unknown revision")
        || stderr.contains("not in the working tree")
}

/// Parse the combined `find`/`grep` output from a remote search. Returns
/// `None` when the command never reached the marker, which means the remote
/// shell failed before running the searches.
fn parse_remote_file_search(query: &str, output: &str) -> Option<(Vec<FileSearchHit>, bool)> {
    let (names_text, content_text) = output.split_once("__COBDECK_FILE_SEARCH__")?;
    let name_lines: Vec<&str> = names_text
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .collect();
    let content_lines: Vec<&str> = content_text
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .collect();

    let mut files = Vec::new();
    for line in name_lines.iter().take(1500) {
        let Some(path) = line.strip_prefix("./") else {
            continue;
        };
        if path_is_hidden(path) {
            continue;
        }
        let name = path.rsplit('/').next().unwrap_or(path);
        if let Some(score) = fuzzy_file_score(query, name, path) {
            files.push((score, path.to_string(), name.to_string()));
        }
    }
    files.sort_by_key(|(score, _, _)| *score);

    let mut hits: Vec<FileSearchHit> = files
        .into_iter()
        .take(40)
        .map(|(_, path, name)| FileSearchHit::File { path, name })
        .collect();
    for line in content_lines.iter().take(60) {
        let mut parts = line.splitn(3, ':');
        let Some(path) = parts.next() else {
            continue;
        };
        let Some(line_number) = parts.next() else {
            continue;
        };
        let path = path.trim_start_matches("./");
        let Ok(line_number) = line_number.parse::<usize>() else {
            continue;
        };
        if path.is_empty() || path_is_hidden(path) {
            continue;
        }
        hits.push(FileSearchHit::Content {
            path: path.to_string(),
            line: line_number,
            preview: parts.next().unwrap_or("").trim_end().to_string(),
            start: 0,
            end: 0,
            // Remote grep does not return context; the option is applied to
            // the command but hits keep an empty context block.
            context_before: Vec::new(),
            context_after: Vec::new(),
        });
    }
    Some((hits, name_lines.len() >= 1500 || content_lines.len() >= 60))
}

fn path_is_hidden(path: &str) -> bool {
    path.split('/').any(|part| part.starts_with('.'))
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
    let key = keystroke
        .key_char
        .as_deref()
        .filter(|text| text.chars().count() == 1)
        .unwrap_or(keystroke.key.as_str());
    parts.push(key.to_uppercase());
    parts.join("+")
}

/// Chords a readline-style shell interprets as line editing. Ctrl+Space sets
/// the mark; Ctrl+A..Z cover beginning/end of line, kill/yank and history.
fn is_readline_control_key(key: &str) -> bool {
    key == "space" || (key.len() == 1 && key.as_bytes()[0].is_ascii_alphabetic())
}

/// Where a fresh local shell starts: the active workspace, then the directory
/// the pane was created with, then the process directory. Kept separate from
/// [`CobDeckApp::shell_cwd`] so the precedence can be tested without a window.
fn preferred_shell_cwd(
    workspace_root: Option<PathBuf>,
    pane_cwd: Option<PathBuf>,
    process_cwd: Option<PathBuf>,
) -> Option<PathBuf> {
    workspace_root.or(pane_cwd).or(process_cwd)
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

fn hunk_patch(path: &str, hunk: &GitHunk) -> String {
    format!(
        "diff --git a/{path} b/{path}\n--- a/{path}\n+++ b/{path}\n{}\n{}",
        hunk.header, hunk.body
    )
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

fn split_name_extension(name: &str) -> (String, String) {
    match name.rsplit_once('.') {
        Some((stem, extension)) if !stem.is_empty() => (stem.to_string(), extension.to_string()),
        _ => (name.to_string(), String::new()),
    }
}

fn copy_name(stem: &str, extension: &str, index: usize) -> String {
    let suffix = if index == 1 {
        " copy".to_string()
    } else {
        format!(" copy {index}")
    };
    if extension.is_empty() {
        format!("{stem}{suffix}")
    } else {
        format!("{stem}{suffix}.{extension}")
    }
}

fn unique_local_destination(root: &Path, dir: &str, name: &str) -> String {
    let candidate = if dir.is_empty() {
        name.to_string()
    } else {
        format!("{dir}/{name}")
    };
    if !root.join(&candidate).exists() {
        return candidate;
    }

    let (stem, extension) = split_name_extension(name);
    for index in 1..1000 {
        let next = copy_name(&stem, &extension, index);
        let path = if dir.is_empty() {
            next
        } else {
            format!("{dir}/{next}")
        };
        if !root.join(&path).exists() {
            return path;
        }
    }
    let fallback = copy_name(&stem, &extension, 1000);
    if dir.is_empty() {
        fallback
    } else {
        format!("{dir}/{fallback}")
    }
}

fn unique_remote_destination(name: &str, existing: &HashSet<String>) -> String {
    if !existing.contains(name) {
        return name.to_string();
    }
    let (stem, extension) = split_name_extension(name);
    for index in 1..1000 {
        let next = copy_name(&stem, &extension, index);
        if !existing.contains(&next) {
            return next;
        }
    }
    copy_name(&stem, &extension, 1000)
}

fn collect_watch_event(result: notify::Result<notify::Event>, paths: &mut Vec<PathBuf>) {
    if let Ok(event) = result
        && !matches!(event.kind, notify::EventKind::Access(_))
    {
        paths.extend(event.paths);
    }
}

fn watch_path_ignored(relative: &str) -> bool {
    relative.split('/').any(|part| {
        matches!(
            part,
            ".git"
                | ".hg"
                | ".svn"
                | "node_modules"
                | "target"
                | "dist"
                | "build"
                | ".next"
                | ".venv"
                | "venv"
                | "__pycache__"
        )
    })
}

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
    file.error = None;
    file.version = file.version.wrapping_add(1);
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
    file.cursor = cursor.min(file.text.len());
    file.error = None;
    file.version = file.version.wrapping_add(1);
}

fn redo_edit(file: &mut OpenFile) {
    let Some((text, cursor)) = file.redo.pop() else {
        return;
    };
    file.undo.push((file.text.clone(), file.cursor));
    file.text = text;
    file.cursor = cursor.min(file.text.len());
    file.error = None;
    file.version = file.version.wrapping_add(1);
}

fn line_offset(text: &str, line: usize) -> usize {
    text.split('\n')
        .take(line.saturating_sub(1))
        .map(|segment| segment.len() + 1)
        .sum::<usize>()
        .min(text.len())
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

/// Map a point in editor-body coordinates (scroll offset already applied) to a
/// zero-based line and character column.
fn editor_line_column(x: f32, y: f32) -> (usize, usize) {
    let line = ((y - EDITOR_PADDING).max(0.0) / EDITOR_LINE_HEIGHT).floor() as usize;
    let text_x = (x - EDITOR_PADDING - EDITOR_GUTTER).max(0.0);
    let column = (text_x / EDITOR_CHAR_WIDTH).round() as usize;
    (line, column)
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

fn palette_commands(query: &str) -> Vec<PaletteItem> {
    let query = query.to_ascii_lowercase();
    let commands = [
        (
            PaletteCommand::NewShell,
            "New shell",
            "open a local shell tab",
        ),
        (
            PaletteCommand::SplitRight,
            "Split right",
            "split the active pane",
        ),
        (
            PaletteCommand::SplitDown,
            "Split down",
            "split the active pane",
        ),
        (
            PaletteCommand::ToggleFiles,
            "Toggle files",
            "show or hide the right dock",
        ),
        (PaletteCommand::Git, "Git", "open the git panel"),
        (
            PaletteCommand::ConnectSsh,
            "Connect SSH",
            "open the SSH form",
        ),
        (
            PaletteCommand::RefreshAgents,
            "Refresh agents",
            "rescan PATH",
        ),
        (
            PaletteCommand::ExplainAgent,
            "Explain agent state",
            "why the active pane has its status",
        ),
        (
            PaletteCommand::Settings,
            "Settings",
            "language, agents, shortcuts",
        ),
    ];
    commands
        .into_iter()
        .filter(|(_, label, detail)| {
            query.is_empty()
                || label.to_ascii_lowercase().contains(&query)
                || detail.to_ascii_lowercase().contains(&query)
        })
        .map(|(command, label, detail)| PaletteItem::Command {
            command,
            label: label.to_string(),
            detail: detail.to_string(),
        })
        .collect()
}

fn parse_hex_color(value: &str) -> Option<u32> {
    let hex = value.strip_prefix('#')?;
    let expanded = match hex.len() {
        3 => format!("{0}{0}{1}{1}{2}{2}", &hex[0..1], &hex[1..2], &hex[2..3]),
        6 | 8 => hex[..6].to_string(),
        _ => return None,
    };
    u32::from_str_radix(&expanded, 16).ok()
}

fn field_label_string(text: String) -> impl IntoElement {
    div().text_xs().text_color(rgba(theme::faint())).child(text)
}

fn seg_button(
    label: String,
    active: bool,
    on_click: impl Fn(&gpui::ClickEvent, &mut Window, &mut gpui::App) + 'static,
) -> impl IntoElement {
    div()
        .id(SharedString::from(label.clone()))
        .px_3()
        .py_1()
        .rounded_md()
        .bg(rgba(if active {
            theme::accent_bg()
        } else {
            theme::input_bg()
        }))
        .border_1()
        .border_color(rgba(if active {
            theme::accent_border()
        } else {
            theme::border_soft()
        }))
        .text_xs()
        .text_color(rgba(if active {
            theme::accent()
        } else {
            theme::muted()
        }))
        .cursor_pointer()
        .hover(|style| style.text_color(rgba(theme::text())))
        .on_click(on_click)
        .child(label)
}

fn stepper_button(
    id: &'static str,
    label: &'static str,
    on_click: impl Fn(&gpui::ClickEvent, &mut Window, &mut gpui::App) + 'static,
) -> impl IntoElement {
    div()
        .id(id)
        .px_3()
        .py_1()
        .text_sm()
        .text_color(rgba(theme::muted()))
        .cursor_pointer()
        .hover(|style| {
            style
                .bg(rgba(theme::hover()))
                .text_color(rgba(theme::text()))
        })
        .on_click(on_click)
        .child(label)
}

fn default_user() -> String {
    std::env::var("USERNAME")
        .or_else(|_| std::env::var("USER"))
        .unwrap_or_default()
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

/// Where a new worktree goes when the user leaves the path field empty:
/// `<repo-name>-<branch>` next to the repository, with path separators in the
/// branch flattened so `feature/x` creates a sibling folder.
fn default_worktree_path(root: &Path, branch: &str) -> PathBuf {
    let parent = root.parent().unwrap_or(root);
    let name = root
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("repo");
    let branch = branch.replace(['/', '\\'], "-");
    parent.join(format!("{name}-{branch}"))
}

/// The file a timeline belongs to. Diff tabs are labeled
/// `diff: <path>` / `diff (staged): <path>`, but the history is the file's.
fn timeline_source_path(path: &str) -> &str {
    path.strip_prefix("diff (staged): ")
        .or_else(|| path.strip_prefix("diff: "))
        .unwrap_or(path)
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

    #[test]
    fn editor_point_maps_to_the_clicked_character() {
        // First character of the first line (padding + gutter).
        assert_eq!(
            editor_line_column(EDITOR_PADDING + EDITOR_GUTTER, EDITOR_PADDING),
            (0, 0)
        );
        // Third line, fourth column.
        assert_eq!(
            editor_line_column(
                EDITOR_PADDING + EDITOR_GUTTER + EDITOR_CHAR_WIDTH * 3.0,
                EDITOR_PADDING + EDITOR_LINE_HEIGHT * 2.4,
            ),
            (2, 3)
        );
        // Clicks in the gutter or above the text clamp to column zero.
        assert_eq!(editor_line_column(2.0, 1.0), (0, 0));
    }

    #[test]
    fn click_in_last_visible_line_does_not_overflow() {
        let text = "one\ntwo\nthree";
        let (line, column) = editor_line_column(
            EDITOR_PADDING + EDITOR_GUTTER + 500.0,
            EDITOR_PADDING + EDITOR_LINE_HEIGHT * 500.0,
        );
        assert_eq!(line_column_offset(text, line, column), text.len());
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
    fn shells_prefer_the_workspace_root_over_a_stale_pane_directory() {
        let root = Some(PathBuf::from(r"D:\"));
        let stale = Some(PathBuf::from(r"D:\workspace\cobdeck"));
        let process = Some(PathBuf::from(r"C:\Users"));
        assert_eq!(
            preferred_shell_cwd(root.clone(), stale.clone(), process.clone()),
            root
        );
        assert_eq!(
            preferred_shell_cwd(None, stale.clone(), process.clone()),
            stale
        );
        assert_eq!(preferred_shell_cwd(None, None, process.clone()), process);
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

    fn test_file(text: &str) -> OpenFile {
        OpenFile {
            path: "test.txt".to_string(),
            abs_path: PathBuf::from("test.txt"),
            eol: LineEnding::detect(text.as_bytes()),
            encoding: TextEncoding::Utf8,
            text: text.to_string(),
            original: text.to_string(),
            etag: String::new(),
            mtime: 0,
            size: text.len() as u64,
            language: "text".to_string(),
            binary: false,
            image: false,
            truncated: false,
            read_only: false,
            cursor: text.len(),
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
    fn workspace_folds_are_independent_and_start_expanded() {
        let mut collapsed = HashSet::new();
        // Fold "one"; "two" stays expanded.
        assert!(!toggle_workspace_fold(&mut collapsed, "one"));
        assert!(collapsed.contains("one"));
        assert!(!collapsed.contains("two"));

        // Folding another workspace does not change the first.
        assert!(!toggle_workspace_fold(&mut collapsed, "two"));
        assert!(collapsed.contains("one"));
        assert!(collapsed.contains("two"));

        // Unfolding returns to the expanded state.
        assert!(toggle_workspace_fold(&mut collapsed, "one"));
        assert!(!collapsed.contains("one"));
        assert!(collapsed.contains("two"));
    }

    #[test]
    fn remote_file_search_splits_names_from_content() {
        let output =
            "./src/main.rs\n./README.md\n__COBDECK_FILE_SEARCH__\n./src/main.rs:3:fn main() {}\n";
        let (hits, truncated) = parse_remote_file_search("main", output).unwrap();
        assert!(!truncated);
        assert_eq!(hits.len(), 2);
        match &hits[0] {
            FileSearchHit::File { path, name } => {
                assert_eq!(path, "src/main.rs");
                assert_eq!(name, "main.rs");
            }
            other => panic!("expected a file hit, got {other:?}"),
        }
        match &hits[1] {
            FileSearchHit::Content {
                path,
                line,
                preview,
                ..
            } => {
                assert_eq!(path, "src/main.rs");
                assert_eq!(*line, 3);
                assert_eq!(preview, "fn main() {}");
            }
            other => panic!("expected a content hit, got {other:?}"),
        }

        assert!(parse_remote_file_search("main", "find: not found").is_none());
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
    fn legacy_state_directory_is_copied_once() {
        let root = std::env::temp_dir().join(format!("cobdeck-migrate-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let legacy = root.join(cob_brand::LEGACY_SLUG);
        let current = root.join(cob_brand::SLUG);
        std::fs::create_dir_all(legacy.join("nested")).unwrap();
        std::fs::write(legacy.join("state.json"), b"old-state").unwrap();
        std::fs::write(legacy.join("settings.json"), b"old-settings").unwrap();
        std::fs::write(legacy.join("nested").join("extra"), b"extra").unwrap();

        migrate_legacy_state(&legacy, &current);

        assert_eq!(
            std::fs::read(current.join("state.json")).unwrap(),
            b"old-state"
        );
        assert_eq!(
            std::fs::read(current.join("settings.json")).unwrap(),
            b"old-settings"
        );
        assert_eq!(
            std::fs::read(current.join("nested").join("extra")).unwrap(),
            b"extra"
        );

        // A state file that already exists in the new location is never
        // replaced by the legacy copy.
        std::fs::write(current.join("state.json"), b"new-state").unwrap();
        std::fs::write(legacy.join("state.json"), b"stale-state").unwrap();
        migrate_legacy_state(&legacy, &current);
        assert_eq!(
            std::fs::read(current.join("state.json")).unwrap(),
            b"new-state"
        );

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn state_path_uses_the_product_slug_and_migrates() {
        let root = std::env::temp_dir().join(format!("cobdeck-state-path-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let legacy = root.join(cob_brand::LEGACY_SLUG);
        std::fs::create_dir_all(&legacy).unwrap();
        std::fs::write(legacy.join("state.json"), b"state").unwrap();

        let path = state_path_under(&root, cob_brand::SLUG, cob_brand::LEGACY_SLUG).unwrap();

        assert_eq!(path, root.join(cob_brand::SLUG).join("state.json"));
        assert_eq!(std::fs::read(&path).unwrap(), b"state");
        let _ = std::fs::remove_dir_all(&root);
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
    fn hunk_headers_parse_for_quick_diff() {
        assert_eq!(
            parse_hunk_header("@@ -1,3 +1,5 @@ fn main()"),
            Some((1, 3, 1, 5))
        );
        assert_eq!(parse_hunk_header("@@ -12 +14,2 @@"), Some((12, 1, 14, 2)));
        assert_eq!(parse_hunk_header("not a hunk"), None);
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
    fn copy_names_are_incremental_and_portable() {
        assert_eq!(copy_name("main", "rs", 1), "main copy.rs");
        assert_eq!(copy_name("main", "rs", 2), "main copy 2.rs");
        assert_eq!(copy_name("src", "", 1), "src copy");
        assert_eq!(
            split_name_extension(".env"),
            (".env".to_string(), String::new())
        );
        assert_eq!(parent_path("a/b/c"), "a/b");
        assert_eq!(parent_path("a"), "");

        let mut existing = HashSet::new();
        existing.insert("a.txt".to_string());
        existing.insert("a copy.txt".to_string());
        assert_eq!(
            unique_remote_destination("a.txt", &existing),
            "a copy 2.txt"
        );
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

    #[test]
    fn timeline_paths_strip_diff_labels() {
        assert_eq!(timeline_source_path("src/main.rs"), "src/main.rs");
        assert_eq!(timeline_source_path("diff: src/main.rs"), "src/main.rs");
        assert_eq!(
            timeline_source_path("diff (staged): src/main.rs"),
            "src/main.rs"
        );
    }

    #[test]
    fn default_worktree_path_is_a_sibling_folder() {
        let root = Path::new("D:/work/cob-deck");
        assert_eq!(
            default_worktree_path(root, "feature"),
            PathBuf::from("D:/work/cob-deck-feature")
        );
        assert_eq!(
            default_worktree_path(root, "feature/x"),
            PathBuf::from("D:/work/cob-deck-feature-x")
        );
    }
}
