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
    SessionStatus, ShellKind, discover_local, resolve_registry, searchable_bins, tokenize_args,
    validate_definition,
};
use cob_config::{
    AppSettings, AutoSaveMode, ExplorerSortOrder, Language, PostCommitCommand, ShellPrompt,
    SmartCommitChanges, Theme, UntrackedChanges,
};
use cob_connections::SavedSession;
use cob_explorer::{
    BadgeRule, ExplorerEntry, ExplorerKind, ExplorerNode, ExplorerState, FileUndo, NestingConfig,
    SortOrder, UndoStack,
};
use cob_fs::{
    DeleteOutcome, Entry, EntryKind, FileContent, FsError, LineEnding, LocalFs, TextEncoding,
    fuzzy_file_score,
};
use cob_git::{
    CommitOptions, ConflictSide, DiffRow, DiffRowKind, FileDiff, GitBranch, GitCommit, GitDiff,
    GitFile, GitHunk, GitOperation, GitRepo, GitStash, GitStatus, parse_branches, parse_hunks,
    parse_log, parse_status,
};
use cob_layout::{Layout, PaneNode, SplitDirection, TabLayout};
use cob_remote::{RemoteDirEntry, RemoteEntry, RemoteFile, RemoteFs, RemoteFsError, RemoteKind};
use cob_scm::{
    ScmOptions, ScmSectionKind, ScmSnapshot, ScmViewState, SmartCommitPlan, UntrackedMode,
    ValidationSeverity, validate_commit_message,
};
use cob_search::SearchOptions;
use cob_session::{SessionConfig, SessionHandle, SessionKind, spawn_local};
use cob_ssh::{SshAuth, SshConfig, SshControl, SshSession};
use cob_workspace::WorkspaceSet;
use gpui::prelude::*;
use gpui::{
    AnyElement, Bounds, ClickEvent, ClipboardItem, Context, Corners, CursorStyle,
    ElementInputHandler, Entity, EntityInputHandler, ExternalPaths, HighlightStyle, Hsla,
    ImgResourceLoader, KeyDownEvent, ListHorizontalSizingBehavior, MouseButton, MouseClickEvent,
    MouseDownEvent, NavigationDirection, PathPromptOptions, Pixels, Point, Render, Resource, Rgba,
    ScrollDelta, ScrollHandle, ScrollStrategy, SharedString, Size, StyledText, UTF16Selection,
    UniformListScrollHandle, Window, WindowControlArea, canvas, deferred, div, img, px, relative,
    rgb, uniform_list,
};
use notify::{RecommendedWatcher, RecursiveMode, Watcher};

mod connections;
mod context_menu;
mod dock;
mod editor;
mod files;
mod image_info;
mod keys;
mod modals;
mod palette;
mod panes;
mod remote;
mod scm;
mod search;
mod settings;
mod shell;
mod ssh;
mod workspaces;

use self::connections::Connections;
use self::editor::EditorLineIndex;
use self::remote::remote_state_path;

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
/// Visible width of every splitter (sidebar, editor, dock). The drag handle is
/// a wider transparent overlay so a 1px line stays easy to grab.
const SPLITTER_WIDTH: f32 = 1.0;
/// Transparent hit area of a sidebar/editor/dock splitter. It extends toward
/// the panel being resized, which is painted before the handle.
const SPLITTER_GRAB_WIDTH: f32 = 9.0;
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
    #[serde(default)]
    preview: bool,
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

/// Open side-by-side diff tab state. Shared behind an `Rc<RefCell<_>>` so the
/// row callbacks can reopen it and a rebuilt view replaces it wholesale.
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
    /// Bumped whenever `diff` or `expanded_gaps` changes. The flattened row
    /// list is cached against it, because walking every hunk on every frame
    /// was O(diff rows) per repaint.
    rows_revision: u64,
    current_hunk: Option<usize>,
    error: Option<String>,
    busy: bool,
    /// Working-tree text the current rows were computed from. Edits update the
    /// rows only after the autosave debounce.
    working_text: String,
}

/// Flattened rows of the diff being painted, keyed by the view and its
/// `rows_revision`.
///
/// The view itself is kept so a freshly allocated `Rc` can never be mistaken
/// for the cached one; closing the diff tab drops the whole entry.
type DiffRowsCache = RefCell<Option<(Rc<RefCell<DiffView>>, u64, Rc<Vec<editor::DiffListRow>>)>>;

/// The last hunk revert in a diff tab, kept so it can be undone. A revert
/// reloads the diff and replaces its `DiffView`, so this record cannot live
/// inside the view; it is matched by path and side instead.
struct DiffRevertUndo {
    path: String,
    staged: bool,
    /// Forward patch for the reverted hunk: applying it restores the change.
    patch: String,
    /// Remote repository when the revert ran over SSH.
    remote: Option<RemoteGit>,
}

impl DiffRevertUndo {
    fn matches(&self, path: &str, staged: bool) -> bool {
        self.path == path && self.staged == staged
    }
}

/// Editable working-tree side of an unstaged diff.
struct DiffWorkingFile {
    text: String,
    save_path: String,
    abs_path: PathBuf,
    etag: String,
    mtime: u64,
    size: u64,
    /// The file's real encoding and line ending. A diff tab saves back into
    /// the working tree, so it must not rewrite the whole file as UTF-8/LF.
    encoding: TextEncoding,
    eol: LineEnding,
    remote: Option<RemoteFs>,
}

struct HunkView {
    path: String,
    staged: bool,
    hunks: Vec<GitHunk>,
    /// Split, classified previews for the hunks modal. The dialog paints every
    /// frame while it is open; splitting and copying every body line each time
    /// was pure waste, so the preview is built once with the view.
    previews: Vec<HunkPreview>,
    remote: Option<RemoteGit>,
    repo_root: PathBuf,
}

impl HunkView {
    fn new(
        path: String,
        staged: bool,
        hunks: Vec<GitHunk>,
        repo_root: PathBuf,
        remote: Option<RemoteGit>,
    ) -> Self {
        let previews = hunks.iter().map(HunkPreview::new).collect();
        Self {
            path,
            staged,
            hunks,
            previews,
            remote,
            repo_root,
        }
    }
}

/// Body lines of one hunk as the hunks modal shows them.
struct HunkPreview {
    /// Shared strings so a repaint does not copy the body text again.
    lines: Vec<(HunkPreviewKind, SharedString)>,
    /// Body lines the preview leaves out.
    hidden: usize,
}

/// Body lines shown per hunk before the modal collapses the rest.
const HUNK_PREVIEW_LINES: usize = 12;

#[derive(Clone, Copy, PartialEq, Eq)]
enum HunkPreviewKind {
    Added,
    Removed,
    Context,
}

impl HunkPreview {
    fn new(hunk: &GitHunk) -> Self {
        let mut lines = Vec::new();
        let mut hidden = 0;
        for (index, line) in hunk.body.lines().enumerate() {
            if index >= HUNK_PREVIEW_LINES {
                hidden += 1;
                continue;
            }
            let kind = if line.starts_with('+') {
                HunkPreviewKind::Added
            } else if line.starts_with('-') {
                HunkPreviewKind::Removed
            } else {
                HunkPreviewKind::Context
            };
            lines.push((kind, line.to_string().into()));
        }
        Self { lines, hidden }
    }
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
    groups: Rc<Vec<(String, Vec<usize>)>>,
    rows: Rc<Vec<search::SearchListRow>>,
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
    /// Why the pattern could not be compiled, shown in place of a match count.
    error: Option<String>,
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
    General,
    Agents,
    Shortcuts,
    About,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SettingsToggle {
    ConfirmDelete,
    AutoReveal,
    PreviewTabs,
    UseGitignore,
}

/// Restore-default actions that ask for confirmation first.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SettingsReset {
    EditorScm,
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

#[derive(Clone, PartialEq, serde::Serialize, serde::Deserialize)]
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

#[derive(Clone, PartialEq, serde::Serialize, serde::Deserialize)]
struct StoredSsh {
    host: String,
    port: u16,
    user: String,
    key_path: PathBuf,
    accept_unknown_host_key: bool,
}

#[derive(Clone, Default, PartialEq, serde::Serialize, serde::Deserialize)]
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
    /// Stable identity for this tab. A remote save completes after the tab may
    /// have been closed or the same path reopened, so results are matched by
    /// id instead of by path.
    id: u64,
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
    /// Why the image viewer must not decode this tab (`image_info`). `None`
    /// means previews are allowed.
    image_limit: Option<image_info::ImageLimit>,
    truncated: bool,
    read_only: bool,
    cursor: usize,
    /// Byte offset where the current selection started. `None` means only a
    /// caret is active; the selection is `min(anchor, cursor)..max(anchor, cursor)`.
    selection_anchor: Option<usize>,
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
    /// A remote save is in flight; the new bytes are not on the server yet.
    saving: bool,
    /// The user asked to close the tab while `saving`; the tab closes once the
    /// write lands, and stays open (with the buffer intact) if it fails.
    close_after_save: bool,
}

/// Identity source for new editor tabs.
static NEXT_OPEN_FILE_ID: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);

fn next_open_file_id() -> u64 {
    NEXT_OPEN_FILE_ID.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
}

/// Display label for an editor tab. Diff tabs carry a generated path prefix,
/// so only the file name and a diff marker are shown.
fn editor_tab_label(file: &OpenFile) -> String {
    if let Some(rest) = file.path.strip_prefix("diff (staged): ") {
        format!(
            "{} · staged diff",
            rest.rsplit(['/', '\\']).next().unwrap_or(rest)
        )
    } else if let Some(rest) = file.path.strip_prefix("diff: ") {
        format!("{} · diff", rest.rsplit(['/', '\\']).next().unwrap_or(rest))
    } else {
        file.path
            .rsplit(['/', '\\'])
            .next()
            .unwrap_or(&file.path)
            .to_string()
    }
}

impl OpenFile {
    /// Ordered selection range, or `None` when only a caret is active.
    fn selection_range(&self) -> Option<Range<usize>> {
        let anchor = self.selection_anchor?;
        let start = anchor.min(self.cursor);
        let end = anchor.max(self.cursor);
        (start < end).then_some(start..end)
    }

    fn from_content(content: FileContent) -> Self {
        let image_limit = if content.image {
            image_info::limit_for_path(&content.abs_path)
        } else {
            None
        };
        Self {
            id: next_open_file_id(),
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
            image_limit,
            truncated: content.truncated,
            read_only: false,
            cursor: 0,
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
            let cache = crate::image_cache::dir();
            let _ = std::fs::create_dir_all(&cache);
            let cached = cache.join(format!("{}.{extension}", hasher.finish()));
            if std::fs::write(&cached, &content.bytes).is_ok() {
                abs_path = cached;
            } else {
                image = false;
            }
        }
        let image_limit = if image {
            image_info::limit_for_bytes(&content.bytes)
        } else {
            None
        };
        Self {
            id: next_open_file_id(),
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
            image_limit,
            truncated: content.truncated,
            read_only: false,
            cursor: 0,
            selection_anchor: None,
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
            saving: false,
            close_after_save: false,
        }
    }

    fn from_diff(path: &str, diff: cob_git::GitDiff) -> Self {
        Self {
            id: next_open_file_id(),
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
            image_limit: None,
            truncated: diff.truncated,
            read_only: true,
            cursor: 0,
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
        let (
            text,
            original,
            remote_fs,
            save_path,
            abs_path,
            etag,
            mtime,
            size,
            working_text,
            encoding,
            eol,
        ) = match working {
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
                    working.encoding,
                    working.eol,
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
                TextEncoding::Utf8,
                LineEnding::Lf,
            ),
        };
        Self {
            id: next_open_file_id(),
            path,
            abs_path,
            original,
            text,
            eol,
            encoding,
            etag,
            mtime,
            size,
            language: "diff".to_string(),
            binary: !editable && diff.binary,
            image: false,
            image_limit: None,
            truncated: diff.truncated,
            read_only: !editable,
            cursor: 0,
            selection_anchor: None,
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
                rows_revision: 0,
                current_hunk,
                error: None,
                busy: false,
                working_text,
            }))),
            save_path,
            saving: false,
            close_after_save: false,
        }
    }

    fn dirty(&self) -> bool {
        self.text != self.original
    }

    fn cursor_line_column(&self) -> (usize, usize) {
        let clamped = editor_floor_char_boundary(&self.text, self.cursor);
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
    NewLocalWindow,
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
    },
}

/// A remote window that is being restored at startup. While this is present
/// the window shows a full-screen "restoring" overlay instead of local tabs.
#[derive(Clone)]
struct StartupRemote {
    user: String,
    host: String,
    port: u16,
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
    /// Right click on a workspace header in the sidebar.
    Workspace(String),
    /// Right click on an editor tab. The path identifies the tab because its
    /// index shifts when other tabs close.
    EditorTab(String),
    /// The open-editors list at the right end of the editor tab row.
    EditorTabList,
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
    active: bool,
    /// Agent name and color, shown as a badge when `title` is the session
    /// topic rather than the agent name itself.
    agent_tag: Option<(String, u32)>,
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

/// Which editor tabs a close action removes, relative to the tab it was
/// invoked from.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum EditorCloseScope {
    This,
    Others,
    Right,
    Left,
    /// Every tab without unsaved changes.
    Saved,
    All,
}

#[derive(Clone)]
enum FileListRow {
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
        /// Prebuilt in `build_file_rows`: the whole selection shares one
        /// payload instead of every selected row collecting it again.
        drag: Rc<FileDrag>,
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
        /// The file itself, so painting a row never rescans the whole status
        /// list (that was O(rows × files) every frame).
        file: Rc<GitFile>,
        /// Every path of the row's section, shared with all its rows; only
        /// shift-click range selection needs it.
        ordered: Rc<Vec<String>>,
        /// Drag payload, built with the row model so a selection of N paths
        /// is collected once per section instead of once per painted row.
        drag: Rc<FileDrag>,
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
    workspace_id: &str,
    layout: &Layout,
    panes: Option<&HashMap<String, PaneRuntime>>,
    stored: Option<&StoredSpace>,
    active_workspace: bool,
    show_terminals: bool,
    cx: &Context<CobDeckApp>,
) -> Vec<SidebarSession> {
    let mut sessions = Vec::new();
    for tab in &layout.tabs {
        for pane_id in tab.leaves() {
            let (title, status, has_agent, agent_tag) =
                if let Some(pane) = panes.and_then(|panes| panes.get(pane_id)) {
                    let view = pane.view.read(cx);
                    let meta = &view.meta;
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
                                parse_hex_color(&agent.color).unwrap_or(theme::muted()),
                            )
                        })
                    });
                    (title, meta.status, agent.is_some(), agent_tag)
                } else if let Some(pane) = stored.and_then(|space| space.panes.get(pane_id)) {
                    (pane.title.clone(), SessionStatus::Idle, false, None)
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
                status,
                active: active_workspace
                    && layout.active_tab.as_deref() == Some(tab.id.as_str())
                    && tab.active_pane.as_deref() == Some(pane_id),
                agent_tag,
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
    /// VS Code-style remote quick pick: saved hosts plus "Connect to Host…".
    show_ssh_picker: bool,
    /// A saved SSH profile waiting for the delete confirmation dialog.
    pending_ssh_delete: Option<SavedSession>,
    /// Id of the saved profile being edited in the SSH form. A successful
    /// connection updates that profile in place (and moves it if the host,
    /// user or port changed) instead of creating a duplicate.
    editing_saved_ssh: Option<String>,
    /// `Some` when this window is bound to one SSH host. All panes in the
    /// window are remote and the workspace roots are POSIX paths.
    remote: Option<RemoteWindow>,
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
    /// Pane whose `RemoteFs` is being resolved, so repeated frames do not
    /// open the same SFTP channel twice.
    remote_fs_pending: Option<String>,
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
    /// Workspace list as this window last loaded or wrote it. `persist_state`
    /// diffs against it so a second window's changes are not overwritten.
    workspaces_baseline: WorkspaceSet,
    /// Recent workspaces and saved SSH sessions.
    connections: Connections,
    /// Workspaces whose session list is folded in the sidebar. Absent means
    /// expanded, so a fresh launch keeps every workspace's sessions visible.
    collapsed_workspaces: HashSet<String>,
    spaces: HashMap<String, SpaceRuntime>,
    state_path: PathBuf,
    /// App-owned known_hosts used when `~/.ssh/known_hosts` is not writable
    /// (antivirus, a managed profile, a locked file). Keeping it beside the
    /// other state files means trust survives even though the standard file
    /// cannot be appended to.
    known_hosts_fallback: PathBuf,
    workspace_input: Option<Entity<TextField>>,
    workspace_error: Option<String>,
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
    file_clipboard: Option<FileClipboard>,
    file_undo: UndoStack,
    file_search: FileSearchState,
    file_dialog: Option<FileDialog>,
    inline_file_edit: Option<InlineFileEdit>,
    inline_file_generation: u64,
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
    /// Horizontal scroll of the editor tab strip. Tabs past the right edge are
    /// hidden until the wheel or the overflow list brings them into view.
    editor_tabs_scroll: ScrollHandle,
    /// Scroll state of the context menu panel, for long menus such as the
    /// open-editors list.
    context_menu_scroll: ScrollHandle,
    /// Scroll state of the virtualized side-by-side diff row list.
    diff_scroll: UniformListScrollHandle,
    /// The last hunk revert, so a diff tab can undo it. `load_diff` replaces
    /// the whole `DiffView`, so this record lives on the app instead.
    diff_revert_undo: Option<DiffRevertUndo>,
    /// Scroll state of the virtualized plain-text editor line list.
    editor_lines_scroll: UniformListScrollHandle,
    /// Scroll state of the virtualized SEARCH result list.
    search_scroll: UniformListScrollHandle,
    preview_scroll: ScrollHandle,
    /// Parsed Markdown of the previewed tab; re-parsed only when the buffer
    /// changes, not on every painted frame.
    markdown_cache: markdown::PreviewCache,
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
    /// Cached grouped SEARCH rows, keyed by `FileSearchState::view_revision`.
    search_rows_cache: RefCell<SearchRowsCache>,
    /// Flattened rows of the diff being painted; see [`DiffRowsCache`].
    diff_rows_cache: DiffRowsCache,
    quick_diff_marks: HashMap<String, Vec<QuickDiffMark>>,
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
    /// Editor state as this window last flushed, for delta writes.
    workspace_states_saved: WorkspaceStateStore,
    workspace_state_path: PathBuf,
    settings: AppSettings,
    settings_path: PathBuf,
    starship: Option<starship::Tools>,
    show_settings: bool,
    settings_tab: SettingsTab,
    /// A restore-defaults click waiting for confirmation.
    pending_settings_reset: Option<SettingsReset>,
    theme_menu_open: bool,
    prompt_menu_open: bool,
    new_tab_input: Option<Entity<TextField>>,
    recording_shortcut: Option<String>,
    last_window_size: Option<(f32, f32)>,
    last_window_save: Instant,
    /// Last observed activation state, for `on_window_change` auto save.
    last_window_active: bool,
    /// Rolling window of root-render construction times (debug builds, or a
    /// release build with `COBDECK_FRAME_BUDGET=1`).
    frame_budget: FrameBudget,
    /// Cached line index for the active plain-text file, keyed by path and
    /// buffer version, so resizing the window does not re-scan the buffer.
    editor_lines_cache: RefCell<Option<(String, u64, Rc<EditorLineIndex>)>>,
}

/// Rolling window of root-render construction times. Layout and paint happen
/// inside GPUI after `Render::render` returns and are not visible here.
#[derive(Default)]
struct FrameBudget {
    frames: u32,
    total: Duration,
    max: Duration,
}

impl CobDeckApp {
    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        Self::build(window, cx, None, None, None)
    }

    /// Startup root view: the window is local until the saved SSH host is
    /// reconnected, then it is replaced by the remote window.
    pub(crate) fn new_restoring_remote(
        window: &mut Window,
        cx: &mut Context<Self>,
        user: String,
        host: String,
        port: u16,
    ) -> Self {
        Self::build(
            window,
            cx,
            None,
            None,
            Some(StartupRemote { user, host, port }),
        )
    }

    /// Root view of a remote window. The connection is already authenticated;
    /// `install_pending_remote_session` puts its shell into the first tab of
    /// the host's last workspace, or into `~` when the host has none yet.
    pub(super) fn new_remote(
        window: &mut Window,
        cx: &mut Context<Self>,
        remote: RemoteWindow,
        session: SshSession,
    ) -> Self {
        Self::build(window, cx, Some(remote), Some(session), None)
    }

    fn build(
        window: &mut Window,
        cx: &mut Context<Self>,
        remote: Option<RemoteWindow>,
        session: Option<SshSession>,
        startup_remote: Option<StartupRemote>,
    ) -> Self {
        // Settings, recents and saved sessions stay global. Only workspace and
        // layout state is scoped to the remote connection.
        let global_state_path = app_state_path();
        let state_path = match &remote {
            Some(remote) => remote_state_path(&global_state_path, &remote.config),
            None => global_state_path.clone(),
        };
        let fallback_root = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
        let workspaces = match &remote {
            // A remote window starts with no open folder: the folder picker
            // fills it, seeded by the last workspace for this host or `pwd`.
            Some(_) => WorkspaceSet::load(&state_path).unwrap_or_default(),
            None => WorkspaceSet::load_or_default(&state_path, fallback_root),
        };
        let connections = Connections::load(&global_state_path);
        let stored_layouts = load_layout_store(&state_path);
        let workspace_state_path = state_path.with_file_name("workspace-state.json");
        let workspace_states = load_workspace_states(&workspace_state_path);
        let settings_path = cob_config::settings_path(&global_state_path);
        let known_hosts_fallback = global_state_path.with_file_name("known_hosts");
        let settings = AppSettings::load_or_default(&settings_path);
        theme::set_theme(settings.theme);
        // Starship is injected into local PTYs only.
        let starship = if remote.is_none() {
            starship::install(&state_path)
        } else {
            None
        };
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
            generation: 0,
        };
        let files_focus = cx.focus_handle();
        let editor_focus = cx.focus_handle();
        let diff_scroll = UniformListScrollHandle::new();
        let editor_lines_scroll = UniformListScrollHandle::new();
        let search_scroll = UniformListScrollHandle::new();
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
        let mut app = Self {
            layout: Layout::new(),
            panes: HashMap::new(),
            next_id: 0,
            ssh,
            show_ssh: false,
            show_ssh_picker: false,
            pending_ssh_delete: None,
            editing_saved_ssh: None,
            remote,
            startup_remote,
            startup_generation: 0,
            startup_started: false,
            pending_remote_session: session,
            remote_picker: RemotePickerState::default(),
            remote_home_generation: 0,
            remote_fs_pending: None,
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
            workspaces_baseline: workspaces.clone(),
            workspaces,
            connections,
            collapsed_workspaces: HashSet::new(),
            spaces: HashMap::new(),
            state_path,
            known_hosts_fallback,
            workspace_input: None,
            workspace_error: None,
            pending_workspace_close: None,
            pending_discard: None,
            pending_move_conflict: None,
            fs: None,
            files_watcher: None,
            files_focus,
            file_tree_scroll: UniformListScrollHandle::new(),
            remote_tree_scroll: UniformListScrollHandle::new(),
            file_tree: FileTreeState::default(),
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
            inline_file_edit: None,
            inline_file_generation: 0,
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
            editor_tabs_scroll: ScrollHandle::new(),
            context_menu_scroll: ScrollHandle::new(),
            diff_scroll,
            diff_revert_undo: None,
            editor_lines_scroll,
            search_scroll,
            preview_scroll,
            markdown_cache: markdown::PreviewCache::default(),
            editor_lines_cache: RefCell::new(None),
            frame_budget: FrameBudget::default(),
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
                error: None,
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
            search_rows_cache: RefCell::new(SearchRowsCache::default()),
            diff_rows_cache: RefCell::new(None),
            quick_diff_marks: HashMap::new(),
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
            workspace_states_saved: workspace_states.clone(),
            workspace_states,
            workspace_state_path,
            settings,
            settings_path,
            starship,
            show_settings: false,
            settings_tab: SettingsTab::General,
            pending_settings_reset: None,
            theme_menu_open: false,
            prompt_menu_open: false,
            new_tab_input: None,
            recording_shortcut: None,
            last_window_size: None,
            last_window_save: Instant::now() - Duration::from_secs(1),
            last_window_active: true,
        };
        if app.is_remote() {
            // A host key that could not be persisted is reported even while
            // the folder picker is open; the session itself is usable.
            app.error = app
                .pending_remote_session
                .as_ref()
                .and_then(|session| session.warning.clone());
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
        app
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
            PaletteCommand::NewLocalWindow => ("New local window", "新建本地窗口"),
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

    /// Record how long building the root element tree took. GPUI runs layout
    /// and paint after `Render::render` returns, so this only covers element
    /// construction; enable `RUST_LOG=debug` to see the rolling summary. The
    /// counters also work in release builds behind `COBDECK_FRAME_BUDGET=1`,
    /// where a manual 60fps baseline can be measured.
    fn record_frame_time(&mut self, elapsed: Duration) {
        static ENABLED: LazyLock<bool> = LazyLock::new(|| {
            cfg!(debug_assertions) || std::env::var_os("COBDECK_FRAME_BUDGET").is_some()
        });
        if !*ENABLED {
            return;
        }
        self.frame_budget.frames += 1;
        self.frame_budget.total += elapsed;
        self.frame_budget.max = self.frame_budget.max.max(elapsed);
        if self.frame_budget.frames >= 300 {
            log::debug!(
                "frame budget: render avg {:.2} ms, max {:.2} ms over {} frames",
                self.frame_budget.total.as_secs_f64() * 1000.0 / self.frame_budget.frames as f64,
                self.frame_budget.max.as_secs_f64() * 1000.0,
                self.frame_budget.frames,
            );
            self.frame_budget.frames = 0;
            self.frame_budget.total = Duration::ZERO;
            self.frame_budget.max = Duration::ZERO;
        }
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
        // Hot exit: keep dirty buffers in `backups/` for the next launch.
        if self.settings.editor.hot_exit {
            self.write_hot_exit_backups();
        }
        // Delta write: another local window may have flushed its own
        // workspaces to the shared file in the meantime.
        self.capture_active_editor_state();
        self.flush_workspace_states();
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
            .or_else(|| self.active_file().and_then(|file| file.selection_range()))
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
            .or_else(|| self.active_file().and_then(|file| file.selection_range()))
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
        let frame_started = Instant::now();
        self.remember_window_size(window);
        self.handle_window_autosave(window, cx);
        if self.startup_remote.is_some() && !self.startup_started {
            self.startup_started = true;
            self.start_remote_restore(window, cx);
        }
        self.sync_palette(cx);
        self.sync_file_search(cx);
        self.sync_find(cx);
        self.sync_remote_workspace_picker(cx);
        self.sync_inline_file_edit(window, cx);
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
        } else if self.is_remote() {
            let no_workspace = self.workspaces.active().is_none();
            div()
                .size_full()
                .flex()
                .flex_col()
                .items_center()
                .justify_center()
                .gap_3()
                .text_color(rgba(theme::muted()))
                .child(if no_workspace {
                    self.tr("No remote folder is open.", "还没有打开远程目录。")
                } else {
                    self.tr("Opening the remote workspace…", "正在打开远程工作区…")
                })
                .when(no_workspace, |this| {
                    this.child(
                        div()
                            .id("open-remote-folder")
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
                                this.open_workspace_modal(window, cx);
                            }))
                            .child(self.tr("Open Remote Folder…", "打开远程目录…")),
                    )
                })
                .into_any_element()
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

        // Only build the sidebar's session list when it is on screen: it walks
        // every workspace, tab and pane and allocates per session.
        let sidebar = self
            .sidebar_open
            .then(|| self.sidebar(window, cx).into_any_element());
        let sidebar_gutter = self.sidebar_gutter(cx);
        let tab_bar = self.tab_bar(window, cx).into_any_element();
        let status = self.status_bar(cx).into_any_element();
        let editor_panel = (!self.editors.is_empty() && !self.editor_fullscreen)
            .then(|| self.render_editor_panel(window, cx).into_any_element());
        let editor_overlay = (self.editor_fullscreen && !self.editors.is_empty())
            .then(|| self.render_editor_fullscreen(root_width, window, cx));
        let dock = self.render_dock(window, cx);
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

        let root = div()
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
                    .when_some(sidebar, |this, sidebar| {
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
            .children(ssh_picker_modal)
            .children(ssh_delete_modal)
            .children(rename_modal)
            .children(workspace_modal)
            .children(new_tab_modal)
            .children(close_workspace_modal)
            .children(discard_modal)
            .children(move_conflict_modal)
            .children(file_dialog_modal)
            .children(hunk_modal)
            .children(settings_modal)
            .children(reset_settings_modal)
            .children(explain_modal)
            .children(custom_agent_modal)
            .children(palette_modal)
            .children(context_menu)
            .children(startup_overlay);
        self.record_frame_time(frame_started.elapsed());
        root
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

/// Write through the shared atomic helper: a per-write temp name (two windows
/// must not collide) and a rename straight over the target (a crash must not
/// leave the store missing). See `cob-persist`.
fn write_atomic(path: &Path, text: &str) -> Result<(), String> {
    cob_persist::write_atomic(path, text.as_bytes()).map_err(|error| error.to_string())
}

fn save_layout_store(path: &Path, store: &LayoutStore) -> Result<(), String> {
    let mut store = store.clone();
    store.version = 1;
    let text = serde_json::to_string_pretty(&store).map_err(|error| error.to_string())?;
    write_atomic(path, &text)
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
    let path = state_path.with_file_name("last-session.json");
    let text = std::fs::read_to_string(path).ok()?;
    serde_json::from_str(&text).ok()
}

fn save_last_session(state_path: &Path, session: &LastSession) {
    let path = state_path.with_file_name("last-session.json");
    let Ok(text) = serde_json::to_string_pretty(session) else {
        return;
    };
    if let Err(error) = write_atomic(&path, &text) {
        log::warn!("could not save the last session: {error}");
    }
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

/// Quote one argument for a remote POSIX shell. Kept as a short local name;
/// the rule itself lives in `cob-session` so the shell integration scripts and
/// every `git -C`/grep command built here cannot drift apart.
fn shq(value: &str) -> String {
    cob_session::posix_quote(value)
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
        encoding: content.encoding,
        eol: content.eol,
        remote: None,
    })
}

/// What the diff loader learned about the remote file while reading it, so a
/// save can use the same encoding, line ending and precondition the editor
/// would.
struct RemoteWorkingMeta {
    encoding: TextEncoding,
    eol: LineEnding,
    etag: String,
    mtime: u64,
    size: u64,
}

fn remote_diff_working(
    diff: &FileDiff,
    fs: &RemoteFs,
    meta: RemoteWorkingMeta,
) -> Option<DiffWorkingFile> {
    if diff.staged || !diff.new_exists || diff.binary || diff.truncated {
        return None;
    }
    let text = diff_working_text(diff);
    let size = meta.size.max(text.len() as u64);
    Some(DiffWorkingFile {
        text,
        save_path: diff.path.clone(),
        abs_path: PathBuf::new(),
        etag: meta.etag,
        mtime: meta.mtime,
        size,
        encoding: meta.encoding,
        eol: meta.eol,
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
/// Path an editor tab writes to. A diff tab's `path` is a display label
/// ("diff: …"); the real file lives in `save_path`.
fn editor_file_path(editor: &OpenFile) -> &str {
    editor.save_path.as_deref().unwrap_or(&editor.path)
}

/// Rebuild a diff tab's display label after its file path changed.
fn diff_tab_label(path: &str, staged: bool) -> String {
    if staged {
        format!("diff (staged): {path}")
    } else {
        format!("diff: {path}")
    }
}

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

/// A free name under `root`/`dir`, or `None` when even 1000 numbered copies
/// exist. Returning a colliding name used to overwrite that file silently.
fn unique_local_destination(root: &Path, dir: &str, name: &str) -> Option<String> {
    let candidate = if dir.is_empty() {
        name.to_string()
    } else {
        format!("{dir}/{name}")
    };
    if !root.join(&candidate).exists() {
        return Some(candidate);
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
            return Some(path);
        }
    }
    None
}

fn unique_remote_destination(name: &str, existing: &HashSet<String>) -> Option<String> {
    if !existing.contains(name) {
        return Some(name.to_string());
    }
    let (stem, extension) = split_name_extension(name);
    for index in 1..1000 {
        let next = copy_name(&stem, &extension, index);
        if !existing.contains(&next) {
            return Some(next);
        }
    }
    None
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
    file.selection_anchor = None;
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
    file.cursor = editor_floor_char_boundary(&file.text, cursor);
    file.selection_anchor = None;
    file.error = None;
    file.version = file.version.wrapping_add(1);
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
            PaletteCommand::NewLocalWindow,
            "New local window",
            "open a separate local window",
        ),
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
        };
        save_last_session(&state_path, &remote);
        assert_eq!(load_last_session(&state_path), Some(remote));

        std::fs::write(state_path.with_file_name("last-session.json"), b"{not json").unwrap();
        assert_eq!(load_last_session(&state_path), None);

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
            Some("a copy 2.txt".to_string())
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
}
