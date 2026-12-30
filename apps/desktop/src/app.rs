//! The CobDeck 1.0 shell: workspaces, tabs, terminal panes, the FILES /
//! SEARCH / GIT dock, settings and the command palette.
//!
//! All chrome is gpui-kit (`Sidebar`, `TabBar`, `Tree`, `Input`, `Settings`,
//! `Button`); all data is real and comes from the `cob-*` crates.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, LazyLock};
use std::time::{Duration, Instant};

use crate::server_events::WatchBatch;
use cob_connections::RecentEntry;
use cob_fs::{Cancellation, DeleteOutcome, Entry, EntryKind, FindHit, FsError};
use cob_git::{CommitOptions, GitCommit, GitStatus};
use cob_layout::{Layout, PaneNode, SplitDirection, TabLayout};
use cob_search::SearchOptions;
use cob_server_client::Client;
use cob_server_protocol::{GitLogResult, GitStatusResult};
use cob_ssh::{SshConfig, SshControl};
use cob_workspace::{Workspace, WorkspaceSet};
use gpui_kit::assets::IconName;
use gpui_kit::component::{
    ActiveTheme as _, Disableable as _, Icon, Selectable as _, Sizable as _, StyledExt as _,
    TitleBar, WindowExt as _, animation::EffectTransition, animation::ease_in_out_cubic,
    button::Button, button::ButtonVariants as _, dialog::DialogFooter, empty::Empty,
    empty::EmptyContent, empty::EmptyHeader, empty::EmptyTitle, h_flex, input::Input,
    input::InputEvent, input::InputState, kbd::Kbd, label::Label, menu::DropdownMenu as _,
    menu::PopupMenuItem, notification::Notification, resizable::HandleEdge,
    resizable::resize_handle, scroll::ScrollableElement as _, tab::Tab, tab::TabBar,
    tooltip::Tooltip, v_flex,
};
use gpui_kit::prelude::*;
use gpui_kit::*;
use gpui_kit::{Bounds, WindowBounds, WindowOptions, size};

pub(crate) use self::commands::{
    CopySelectedFile, CutSelectedFile, DeleteSelectedFile, PasteSelectedFile, RefreshGit,
};
use self::commands::{
    Cmd, command_icon, command_text, command_tooltip, palette_shortcut_keystroke,
};
use self::sidebar::{SessionSortMode, SidebarDrag, SidebarDropTarget};
#[cfg(test)]
use self::tabs::{TabDrag, TabLayoutDropPreview, relative_tab_index, tab_drop_after_target};
use self::overlays::Overlay;
use self::prompt::{NewTabKind, PromptKind, PromptState};
use self::host::{HostState, HostSlot, PendingDeferredActivation, StartupRemote, HostAction, HostConnection};
use self::ssh_form::{SshForm};
#[cfg(test)]
use self::ssh_form::{SshAuthChoice};
pub use self::shortcuts::bind_keys;
use crate::backend::{Backend, FsReply};
use crate::chat_pane::{ChatPane, ChatPaneEvent};
use crate::diff_pane::{DiffPane, DiffPaneEvent};
use crate::editor::{EditorEvent, EditorPane, SaveOutcome};
use crate::file_ops::{
    FileClipboard, FileDrag, FileUndo, FileUndoKind, base_name, clipboard_path, copy_name,
    dropped_path_line, is_within, join_rel, parent_of, shell_kind_for,
};
use crate::frame_budget::{FrameBudget, collects_stats, should_degrade, traces_frames};
use crate::i18n::{tr, tr_args};
use crate::last_session::{HostIdentity, HostRef, LastSession};
use crate::layout_store::{
    LayoutStore, MAX_SIDEBAR_WIDTH, MIN_SIDEBAR_WIDTH, PaneKind as PersistedPaneKind, PaneRecord,
    WorkspaceLayout,
};
use crate::palette::terminal_palette;
use crate::pane_dock::{PaneDockContent, PaneDockLab, PaneDockSeed, PaneDockSnapshot};
use crate::prefs::{self, Prefs};
use crate::remote::{RemoteWindow, expand_remote_tilde};
use crate::search_model::{
    ContentFileRow, SearchLocation, SearchMode, SearchQueryOptions, SearchToggle, hit_count,
};
use crate::server_backend::ServerFs;
use crate::server_events::{
    BackfillDecision, EventDecision, ServerEventAction, ServerEventCursor, ServerEventGuard,
    guard_is_current, subscription_topics,
};
use crate::server_git::{commits_from_protocol, status_from_protocol};
use crate::server_session::{ServerSessionKey, ServerSessionRegistry, ServerSessionScope};
use crate::terminal_pane::{PaneEvent, TerminalPane};
use crate::tool_panel::{
    FilesGitData, FilesGitFile, FilesToolData, GitToolCommit, GitToolData, GitToolFile,
    SearchToolData, ToolPanel,
};
use crate::ui::chrome::{self, title_button_tooltip};
use crate::ui::motion::{StatusMotion, software_renderer, status_motion_permitted};
use crate::ui::status::{self, Flags, Indicator, StatusTone};
use crate::ui::status_mark::{StatusMarkSpec, StatusMarkView};

/// The product mark keeps its embedded colors; GPUI's monochrome SVG path
/// would turn its opaque background into a solid text-colored block.
static APP_LOGO: LazyLock<Arc<Image>> = LazyLock::new(|| {
    Arc::new(Image::from_bytes(
        ImageFormat::Png,
        include_bytes!("../assets/icon-titlebar.png").to_vec(),
    ))
});

// ---------------------------------------------------------------------------
// Model
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ToolKind {
    Files,
    Search,
    Git,
}

impl ToolKind {
    pub(crate) fn title(self) -> &'static str {
        match self {
            Self::Files => "FILES",
            Self::Search => "SEARCH",
            Self::Git => "GIT",
        }
    }

    pub(crate) fn icon(self) -> IconName {
        match self {
            Self::Files => IconName::Folder,
            Self::Search => IconName::Search,
            Self::Git => IconName::GitBranch,
        }
    }

    pub(crate) fn panel_name(self) -> &'static str {
        match self {
            Self::Files => "cobdeck-files",
            Self::Search => "cobdeck-search",
            Self::Git => "cobdeck-git",
        }
    }

    pub(crate) fn index(self) -> usize {
        match self {
            Self::Files => 0,
            Self::Search => 1,
            Self::Git => 2,
        }
    }
}

enum PaneKind {
    Terminal(Entity<TerminalPane>),
    Chat(Entity<ChatPane>),
    Editor(Entity<EditorPane>),
    Diff(Entity<DiffPane>),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PaneKindTag {
    Terminal,
    Chat,
    Editor,
    Diff,
}

/// Preview slots are tracked per kind so switching among files does not
/// replace an open diff preview and vice versa.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PreviewKind {
    File,
    Diff,
}

impl PreviewKind {
    fn for_tag(tag: PaneKindTag) -> Option<Self> {
        match tag {
            PaneKindTag::Editor => Some(Self::File),
            PaneKindTag::Diff => Some(Self::Diff),
            PaneKindTag::Terminal | PaneKindTag::Chat => None,
        }
    }

    fn pane_tag(self) -> PaneKindTag {
        match self {
            Self::File => PaneKindTag::Editor,
            Self::Diff => PaneKindTag::Diff,
        }
    }
}

struct PaneItem {
    kind: PaneKind,
    _sub: Option<Subscription>,
}

impl PaneItem {
    fn title(&self, cx: &App) -> SharedString {
        match &self.kind {
            PaneKind::Terminal(pane) => pane.read(cx).title(),
            PaneKind::Chat(chat) => chat.read(cx).title(),
            PaneKind::Editor(editor) => editor.read(cx).title(),
            PaneKind::Diff(diff) => diff.read(cx).title(),
        }
    }

    fn icon(&self) -> IconName {
        match self.kind {
            PaneKind::Terminal(_) => IconName::SquareTerminal,
            PaneKind::Chat(_) => IconName::Bot,
            PaneKind::Editor(_) => IconName::FileText,
            PaneKind::Diff(_) => IconName::GitBranch,
        }
    }

    fn kind_tag(&self) -> PaneKindTag {
        match self.kind {
            PaneKind::Terminal(_) => PaneKindTag::Terminal,
            PaneKind::Chat(_) => PaneKindTag::Chat,
            PaneKind::Editor(_) => PaneKindTag::Editor,
            PaneKind::Diff(_) => PaneKindTag::Diff,
        }
    }

    fn terminal(&self) -> Option<&Entity<TerminalPane>> {
        match &self.kind {
            PaneKind::Terminal(pane) => Some(pane),
            _ => None,
        }
    }

    fn chat(&self) -> Option<&Entity<ChatPane>> {
        match &self.kind {
            PaneKind::Chat(chat) => Some(chat),
            _ => None,
        }
    }

    fn is_session(&self) -> bool {
        matches!(self.kind, PaneKind::Terminal(_) | PaneKind::Chat(_))
    }

    fn session_status(&self, cx:&App) -> Option<crate::terminal_pane::PaneStatus> {
        match &self.kind {
            PaneKind::Terminal(pane) => Some(pane.read(cx).status()),
            PaneKind::Chat(chat) => Some(chat.read(cx).status()),
            _ => None,
        }
    }

    fn editor<'a>(&'a self, cx: &'a App) -> Option<&'a Entity<EditorPane>> {
        match &self.kind {
            PaneKind::Editor(editor) => Some(editor),
            PaneKind::Diff(diff) => diff.read(cx).editor(),
            _ => None,
        }
    }

    fn diff(&self) -> Option<&Entity<DiffPane>> {
        match &self.kind {
            PaneKind::Diff(diff) => Some(diff),
            _ => None,
        }
    }

    fn is_file(&self) -> bool {
        matches!(self.kind, PaneKind::Editor(_) | PaneKind::Diff(_))
    }

    fn is_dirty(&self, cx: &App) -> bool {
        self.editor(cx)
            .is_some_and(|editor| editor.read(cx).is_dirty())
    }
}

fn unix_now_secs() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|duration| duration.as_secs())
        .unwrap_or(0)
}

/// What the terminal header's quick-open-workspace button does.
#[derive(Clone, Debug, PartialEq, Eq)]
enum WorkspaceAction {
    /// The folder is already the active workspace.
    Noop,
    /// An existing workspace has this root.
    Switch(String),
    /// No workspace has this root yet.
    Create,
}

/// Keep quick-open idempotent: never duplicate a workspace and do not churn
/// the active workspace when the pane is already sitting at its root.
fn workspace_action(existing: Option<String>, active_id: Option<&str>) -> WorkspaceAction {
    match existing {
        Some(id) if Some(id.as_str()) == active_id => WorkspaceAction::Noop,
        Some(id) => WorkspaceAction::Switch(id),
        None => WorkspaceAction::Create,
    }
}

/// Layout written to disk excludes runtime preview tabs. Only pinned tabs and
/// regular terminal tabs are restored on the next launch; an unpinned preview
/// tab is ephemeral and must not come back as a regular tab.
fn persisted_layout_without_preview_tabs(
    layout: &Layout,
    is_preview: impl Fn(&str) -> bool,
) -> Layout {
    let tabs: Vec<TabLayout> = layout
        .tabs
        .iter()
        .filter(|tab| !is_preview(&tab.id))
        .cloned()
        .collect();
    if tabs.is_empty() {
        return Layout::new();
    }
    let active_tab = layout
        .active_tab
        .as_deref()
        .filter(|id| tabs.iter().any(|tab| tab.id == *id))
        .map(str::to_string)
        .or_else(|| {
            let active_index = layout
                .active_tab
                .as_deref()
                .and_then(|id| layout.tabs.iter().position(|tab| tab.id == id))
                .unwrap_or(0);
            layout.tabs[..active_index]
                .iter()
                .rev()
                .chain(layout.tabs[active_index..].iter())
                .find(|tab| !is_preview(&tab.id))
                .map(|tab| tab.id.clone())
        });
    Layout { tabs, active_tab }
}

/// Default tab titles are the lowest free positive number ("1", "2", ...),
/// matching the 0.x app. User-renamed titles occupy their name.
fn next_numbered_title<'a>(titles: impl Iterator<Item = &'a str>) -> String {
    let used: HashSet<&str> = titles.collect();
    let mut number = 1usize;
    loop {
        let candidate = number.to_string();
        if !used.contains(candidate.as_str()) {
            return candidate;
        }
        number += 1;
    }
}

fn pane_dock_key(host_id: &str, workspace_id: &str, tab_id: &str) -> String {
    format!("{host_id}:{workspace_id}:{tab_id}")
}

/// Dragging the right dock's leading edge. Width comes from the row bounds,
/// like every other splitter in the shell.
#[derive(Clone)]
struct DockDrag;

struct ResizeDragGhost;

impl Render for ResizeDragGhost {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div().w(px(0.0)).h(px(0.0))
    }
}

const MIN_TOOL_WIDTH: f32 = 220.0;
const TOOL_DOCK_TRANSITION_DURATION: Duration = Duration::from_millis(200);
#[derive(Clone, Copy, Debug, PartialEq)]
struct ToolDockAnimationState {
    from_width: f32,
    target_width: f32,
    render_child: bool,
    hide_scheduled: bool,
    hide_request: u64,
    last_visible: bool,
}

impl ToolDockAnimationState {
    fn new(target_width: f32, visible: bool) -> Self {
        Self {
            from_width: target_width,
            target_width,
            render_child: visible,
            hide_scheduled: false,
            hide_request: 0,
            last_visible: visible,
        }
    }

    fn needs_update(&self, target_width: f32, visible: bool) -> bool {
        if self.last_visible != visible {
            return true;
        }
        let child_state_changed = if visible {
            !self.render_child || self.hide_scheduled
        } else {
            self.render_child && !self.hide_scheduled
        };
        self.target_width != target_width || child_state_changed
    }

    fn update_target(&mut self, target_width: f32, visible: bool) -> Option<u64> {
        if self.last_visible != visible {
            self.from_width = self.target_width;
            self.target_width = target_width;
            self.last_visible = visible;
        } else {
            // A resize while open is a direct width change, not a dock
            // open/close transition.
            self.from_width = target_width;
            self.target_width = target_width;
        }

        if visible {
            self.render_child = true;
            if self.hide_scheduled {
                self.hide_request = self.hide_request.wrapping_add(1);
            }
            self.hide_scheduled = false;
            None
        } else if self.render_child && !self.hide_scheduled {
            self.hide_scheduled = true;
            self.hide_request = self.hide_request.wrapping_add(1);
            Some(self.hide_request)
        } else {
            None
        }
    }

    fn finish_hide(&mut self, request: u64) -> bool {
        if self.render_child
            && self.hide_scheduled
            && self.hide_request == request
            && self.target_width == 0.0
        {
            self.render_child = false;
            self.hide_scheduled = false;
            true
        } else {
            false
        }
    }
}

#[cfg(test)]
mod tool_dock_animation_tests {
    use super::{
        Layout, PaneKindTag, PreviewKind, SplitDirection, TabLayout, ToolDockAnimationState,
        WorkspaceAction, insertion_after_last, next_numbered_title,
        persisted_layout_without_preview_tabs, reusable_preview_tab_id, tab_drop_after_target,
        workspace_action,
    };

    #[test]
    fn closing_keeps_the_dock_mounted_until_the_transition_finishes() {
        let mut state = ToolDockAnimationState::new(320.0, true);
        let hide_request = state.update_target(0.0, false).unwrap();

        assert!(state.render_child);
        assert!(state.finish_hide(hide_request));
        assert!(!state.render_child);
    }

    #[test]
    fn reopening_cancels_a_pending_hide() {
        let mut state = ToolDockAnimationState::new(320.0, true);
        let hide_request = state.update_target(0.0, false).unwrap();
        state.update_target(320.0, true);

        assert!(state.render_child);
        assert!(!state.finish_hide(hide_request));
    }

    #[test]
    fn resizing_an_open_dock_does_not_start_an_open_close_transition() {
        let mut state = ToolDockAnimationState::new(320.0, true);
        state.update_target(420.0, true);

        assert_eq!(state.from_width, 420.0);
        assert_eq!(state.target_width, 420.0);
    }

    #[test]
    fn tab_drag_drop_moves_in_the_drag_direction() {
        assert!(tab_drop_after_target(0, 2));
        assert!(!tab_drop_after_target(2, 0));
        assert!(!tab_drop_after_target(1, 1));

        let mut layout = Layout::new();
        layout.add_tab(TabLayout::new("t1", "one", "p1"));
        layout.add_tab(TabLayout::new("t2", "two", "p2"));
        layout.add_tab(TabLayout::new("t3", "three", "p3"));

        assert!(layout.move_tab("t1", "t3", tab_drop_after_target(0, 2)));
        assert_eq!(
            layout
                .tabs
                .iter()
                .map(|tab| tab.id.as_str())
                .collect::<Vec<_>>(),
            ["t2", "t3", "t1"]
        );

        assert!(layout.move_tab("t3", "t2", tab_drop_after_target(1, 0)));
        assert_eq!(
            layout
                .tabs
                .iter()
                .map(|tab| tab.id.as_str())
                .collect::<Vec<_>>(),
            ["t3", "t2", "t1"]
        );
    }

    #[test]
    fn default_tab_titles_are_the_lowest_free_numbers() {
        assert_eq!(next_numbered_title(std::iter::empty::<&str>()), "1");
        assert_eq!(next_numbered_title(["1", "2"].into_iter()), "3");
        assert_eq!(next_numbered_title(["1", "3"].into_iter()), "2");
        assert_eq!(next_numbered_title(["build", "1"].into_iter()), "2");
    }

    #[test]
    fn a_new_tab_lands_after_the_last_tab_of_its_kind() {
        assert_eq!(
            insertion_after_last(std::iter::empty(), &PaneKindTag::Terminal),
            None
        );
        assert_eq!(
            insertion_after_last(
                [Some(PaneKindTag::Terminal), Some(PaneKindTag::Editor)],
                &Some(PaneKindTag::Terminal),
            ),
            Some(1)
        );
        assert_eq!(
            insertion_after_last(
                [
                    Some(PaneKindTag::Editor),
                    Some(PaneKindTag::Terminal),
                    Some(PaneKindTag::Editor),
                ],
                &Some(PaneKindTag::Terminal),
            ),
            Some(2)
        );
        assert_eq!(
            insertion_after_last(
                [Some(PaneKindTag::Terminal), Some(PaneKindTag::Editor)],
                &Some(PaneKindTag::Diff),
            ),
            None
        );
    }

    #[test]
    fn preview_kinds_map_to_matching_pane_tags() {
        assert_eq!(PreviewKind::for_tag(PaneKindTag::Terminal), None);
        assert_eq!(
            PreviewKind::for_tag(PaneKindTag::Editor),
            Some(PreviewKind::File)
        );
        assert_eq!(
            PreviewKind::for_tag(PaneKindTag::Diff),
            Some(PreviewKind::Diff)
        );
        assert_eq!(PreviewKind::File.pane_tag(), PaneKindTag::Editor);
        assert_eq!(PreviewKind::Diff.pane_tag(), PaneKindTag::Diff);
    }

    #[test]
    fn preview_tab_reuse_requires_a_live_single_reusable_pane() {
        let mut layout = Layout::new();
        layout.add_tab(TabLayout::new("terminal", "1", "p1"));
        layout.add_tab(TabLayout::new("file", "main.rs", "p2"));

        assert_eq!(
            reusable_preview_tab_id(Some("file"), &layout, |pane| pane == "p2"),
            Some("file")
        );
        assert_eq!(
            reusable_preview_tab_id(Some("file"), &layout, |_| false),
            None
        );
        assert_eq!(
            reusable_preview_tab_id(Some("missing"), &layout, |_| true),
            None
        );
        assert_eq!(
            reusable_preview_tab_id(Some("terminal"), &layout, |_| false),
            None
        );
        assert!(layout.split_pane("file", "p2", SplitDirection::Row, "split", "p3", 0.5));
        assert_eq!(
            reusable_preview_tab_id(Some("file"), &layout, |_| true),
            None
        );
    }

    #[test]
    fn persisted_layout_drops_unpinned_preview_tabs() {
        let mut layout = Layout::new();
        layout.add_tab(TabLayout::new("t1", "1", "p1"));
        layout.add_tab(TabLayout::new("f1", "main.rs", "p2"));
        layout.add_tab(TabLayout::new("f2", "lib.rs", "p3"));
        layout.add_tab(TabLayout::new("d1", "diff", "p4"));
        layout.activate_tab("f2");

        let saved = persisted_layout_without_preview_tabs(&layout, |id| id == "f1" || id == "d1");
        let ids: Vec<&str> = saved.tabs.iter().map(|tab| tab.id.as_str()).collect();
        assert_eq!(ids, vec!["t1", "f2"]);
        assert_eq!(saved.active_tab.as_deref(), Some("f2"));

        layout.activate_tab("f1");
        let saved = persisted_layout_without_preview_tabs(&layout, |id| id == "f1" || id == "d1");
        assert_eq!(saved.active_tab.as_deref(), Some("t1"));

        let preview_only = Layout {
            tabs: vec![TabLayout::new("f1", "main.rs", "p2")],
            active_tab: Some("f1".to_string()),
        };
        let saved = persisted_layout_without_preview_tabs(&preview_only, |_| true);
        assert!(saved.tabs.is_empty());
        assert_eq!(saved.active_tab, None);
    }

    #[test]
    fn pane_quick_open_switches_or_creates_without_duplicates() {
        assert_eq!(workspace_action(None, Some("w1")), WorkspaceAction::Create);
        assert_eq!(
            workspace_action(Some("w1".into()), Some("w1")),
            WorkspaceAction::Noop
        );
        assert_eq!(
            workspace_action(Some("w2".into()), Some("w1")),
            WorkspaceAction::Switch("w2".into())
        );
    }
}

const TITLEBAR_HEIGHT: f32 = 42.0;
const TAB_STRIP_HEIGHT: f32 = 36.0;

/// The kit's medium folder tab is 2rem with a 0.25rem top inset. Keep
/// the workspace and tool headers on its baseline at every interface size.
fn tab_strip_height(cx: &App) -> f32 {
    (cx.theme().font_size.as_f32() * 2.25).max(TAB_STRIP_HEIGHT)
}
/// A hovered folder tab paints 28px inside the strip, not the tab's full 32px:
/// the bar's 4px top padding above it and the tab's own 4px bottom padding below
/// it stay empty. The workspace header's hover fill uses the same box, so the
/// two controls highlight the same way.
const TAB_HOVER_HEIGHT: f32 = 28.0;
const TAB_STRIP_INSET: f32 = (TAB_STRIP_HEIGHT - TAB_HOVER_HEIGHT) / 2.0;
const GIT_LOG_LIMIT: usize = 50;
/// Refresh the session actor's 2s drag-hold timeout well before it expires.
const PTY_DRAG_HOLD_REFRESH: Duration = Duration::from_millis(500);
/// Quiet time after a workspace switch before its Git status is reloaded.
const WORKSPACE_GIT_REFRESH_DELAY: Duration = Duration::from_millis(150);
/// Quiet time after a workspace switch before `workspaces.json` is written.
const WORKSPACE_SAVE_DELAY: Duration = Duration::from_millis(400);
/// Return the loaded directories whose visible children can have changed.
/// This is an average O(1) lookup into the tree's current directory index. A
/// file inside a collapsed directory does not invalidate its loaded ancestor:
/// the ancestor's row is unchanged, and expanding it later reads fresh disk
/// contents.
fn loaded_dirs_for_watch(
    loaded_dirs: &HashMap<String, Vec<Entry>>,
    known_dirs: &HashSet<String>,
    paths: &[String],
) -> Vec<String> {
    fn vcs_metadata(path: &str) -> bool {
        path.split('/')
            .any(|component| matches!(component, ".git" | ".hg" | ".svn" | ".jj"))
    }

    fn direct_child<'a>(ancestor: &str, path: &'a str) -> &'a str {
        let rest = if ancestor.is_empty() {
            path
        } else {
            path.strip_prefix(ancestor)
                .and_then(|rest| rest.strip_prefix('/'))
                .unwrap_or(path)
        };
        rest.split('/').next().unwrap_or(rest)
    }

    let mut affected = HashSet::new();
    for path in paths {
        if path.is_empty() || vcs_metadata(path) {
            continue;
        }
        if loaded_dirs.contains_key(path) {
            affected.insert(path.to_string());
            let parent = parent_of(path);
            if loaded_dirs.contains_key(parent) {
                affected.insert(parent.to_string());
            }
            continue;
        }
        let mut ancestor = path.as_str();
        while !loaded_dirs.contains_key(ancestor) {
            if ancestor.is_empty() {
                break;
            }
            ancestor = parent_of(ancestor);
        }
        if !loaded_dirs.contains_key(ancestor) {
            continue;
        }
        // A direct child changes the visible row even when directory mtimes are
        // too coarse to change. A deep path under an already-known collapsed
        // child changes no visible row until that child is expanded.
        let child = direct_child(ancestor, path);
        let child_path = if ancestor.is_empty() {
            child.to_string()
        } else {
            format!("{ancestor}/{child}")
        };
        if parent_of(path) == ancestor || !known_dirs.contains(&child_path) {
            affected.insert(ancestor.to_string());
        }
    }
    let mut affected: Vec<_> = affected.into_iter().collect();
    affected.sort();
    affected
}

#[cfg(test)]
mod watch_tests {
    use super::loaded_dirs_for_watch;
    use std::collections::{HashMap, HashSet};
    #[test]
    fn only_loaded_directories_are_invalidated() {
        let loaded = HashMap::from([
            (String::new(), Vec::new()),
            ("tmp".to_string(), Vec::new()),
            ("target".to_string(), Vec::new()),
        ]);
        let known = HashSet::from([
            "tmp".to_string(),
            "target".to_string(),
            "target/deep".to_string(),
        ]);
        assert_eq!(
            loaded_dirs_for_watch(&loaded, &known, &["tmp/new.txt".to_string()]),
            vec!["tmp".to_string()]
        );
        assert_eq!(
            loaded_dirs_for_watch(&loaded, &known, &["target".to_string()]),
            vec!["".to_string(), "target".to_string()]
        );
        assert!(
            loaded_dirs_for_watch(&loaded, &known, &["target/deep/a.o".to_string()]).is_empty(),
            "an event inside a collapsed directory does not change a visible row"
        );
        assert!(
            loaded_dirs_for_watch(&loaded, &known, &[".git/index".to_string()]).is_empty(),
            "Git metadata is handled by the Git refresh, not the visible tree"
        );
        assert!(
            loaded_dirs_for_watch(&loaded, &known, &["vendor/.git/index".to_string()]).is_empty(),
            "nested VCS metadata is hidden at every level"
        );
    }

    #[test]
    fn a_deep_new_directory_invalidates_its_loaded_ancestor() {
        let loaded = HashMap::from([(String::new(), Vec::new()), ("src".to_string(), Vec::new())]);
        let known = HashSet::from(["src".to_string()]);

        assert_eq!(
            loaded_dirs_for_watch(&loaded, &known, &["src/new/deep/file.rs".to_string()]),
            vec!["src".to_string()]
        );
    }

}

static LAYOUT_ID_COUNTER: AtomicU64 = AtomicU64::new(1);

struct GitFileRow {
    path: String,
    code: char,
    /// The compact FILES marker (`M`, `A`, `U`, ...), matching 0.1.
    label: char,
    orig_path: Option<String>,
    /// The row belongs to the staged section (`git diff --cached`) rather than
    /// the working-tree section.
    staged: bool,
}

struct GitInfo {
    repo: bool,
    branch: SharedString,
    /// Count paths before a partially staged file expands into two rows.
    changed_files: usize,
    upstream: Option<String>,
    operation: String,
    ahead: u32,
    behind: u32,
    commits: Vec<GitCommit>,
    more_history: bool,
    loading_history: bool,
    files: Vec<GitFileRow>,
    /// Paths Git reports as ignored. Directories keep Git's trailing slash.
    ignored: Vec<String>,
    error: Option<SharedString>,
}

impl Default for GitInfo {
    fn default() -> Self {
        Self {
            repo: false,
            branch: "—".into(),
            changed_files: 0,
            upstream: None,
            operation: String::new(),
            ahead: 0,
            behind: 0,
            commits: Vec::new(),
            more_history: false,
            loading_history: false,
            files: Vec::new(),
            ignored: Vec::new(),
            error: None,
        }
    }
}

impl GitInfo {
    /// One mapping for the local and remote status results, so the
    /// GIT panel is identical on both backends.
    fn from_status(status: GitStatus, commits: Vec<GitCommit>) -> Self {
        Self {
            repo: true,
            changed_files: status.files.len(),
            upstream: status.upstream.clone(),
            operation: status.operation.label().into(),
            branch: if status.branch.is_empty() {
                "HEAD".into()
            } else {
                status.branch.clone().into()
            },
            ahead: status.ahead,
            behind: status.behind,
            more_history: commits.len() > GIT_LOG_LIMIT,
            loading_history: false,
            commits: commits.into_iter().take(GIT_LOG_LIMIT).collect(),
            files: status
                .files
                .iter()
                .flat_map(|file| {
                    let conflict = file.kind == "conflict";
                    // A file with changes on both sides appears in both
                    // sections, exactly as the staged and working-tree diffs
                    // are two separate views of it.
                    let staged = file.staged.then(|| GitFileRow {
                        path: file.path.clone(),
                        code: if conflict { '!' } else { file.index },
                        label: file.label.chars().next().unwrap_or('M'),
                        orig_path: file.orig_path.clone(),
                        staged: true,
                    });
                    let unstaged = file.unstaged.then(|| GitFileRow {
                        path: file.path.clone(),
                        code: if conflict { '!' } else { file.worktree },
                        label: file.label.chars().next().unwrap_or('M'),
                        orig_path: file.orig_path.clone(),
                        staged: false,
                    });
                    staged.into_iter().chain(unstaged)
                })
                .collect(),
            ignored: status.ignored,
            error: None,
        }
    }
}

/// Build the GIT panel model from the two `cobdeck-server` queries.
///
/// A non-repository workspace clears the panel like the remote "not a git
/// repository" path, while a protocol failure keeps the panel visible and
/// surfaces the error message. The status conversion itself lives in
/// `server_git` so server and local panels share one model.
fn server_git_info(
    status: Result<GitStatusResult, FsError>,
    log: Result<GitLogResult, FsError>,
) -> GitInfo {
    let status = match status {
        Ok(status) => status,
        Err(error) => {
            let message = error.to_string();
            if message
                .to_ascii_lowercase()
                .contains("not a git repository")
            {
                return GitInfo::default();
            }
            log::warn!("1.0 server git: status failed: {message}");
            return GitInfo {
                repo: true,
                error: Some(message.into()),
                ..GitInfo::default()
            };
        }
    };
    if !status.is_repo {
        return GitInfo::default();
    }
    let status_error = status.error.clone();
    let commits = match log {
        Ok(log) => commits_from_protocol(log),
        Err(error) => {
            log::warn!("1.0 server git: log failed: {error}");
            Vec::new()
        }
    };
    let mut git = GitInfo::from_status(status_from_protocol(status), commits);
    if let Some(error) = status_error {
        git.error = Some(error.into());
    }
    git
}

/// Expand one section's requested paths with their rename source, so staging,
/// unstaging and discarding a renamed file act on both sides of the entry.
fn expand_git_section_paths(files: &[GitFileRow], paths: &[String], staged: bool) -> Vec<String> {
    let mut expanded = Vec::new();
    let mut seen = HashSet::new();
    for path in paths {
        if !seen.insert(path.clone()) {
            continue;
        }
        expanded.push(path.clone());
        if let Some(file) = files
            .iter()
            .find(|file| file.staged == staged && &file.path == path)
            && let Some(orig) = &file.orig_path
            && orig != path
            && seen.insert(orig.clone())
        {
            expanded.push(orig.clone());
        }
    }
    expanded
}

/// Paths for the local and server discard backends: every target plus its
/// rename source, deduplicated across the selection.
fn git_discard_paths(targets: &[(String, Option<String>, char)]) -> Vec<String> {
    let mut paths = Vec::new();
    let mut seen = HashSet::new();
    for (path, orig, code) in targets {
        if seen.insert(path.clone()) {
            paths.push(path.clone());
        }
        if *code == 'R'
            && let Some(orig) = orig.as_ref().filter(|orig| *orig != path)
            && seen.insert(orig.clone())
        {
            paths.push(orig.clone());
        }
    }
    paths
}

#[cfg(test)]
mod delete_dialog_tests {
    use super::DeleteDialogMode;

    #[test]
    fn delete_dialog_mode_matrix_covers_local_and_remote_capabilities() {
        // Local backend with a usable system trash.
        assert_eq!(
            DeleteDialogMode::from_capabilities(false, true),
            DeleteDialogMode::Trash
        );
        // Local backend without a usable system trash.
        assert_eq!(
            DeleteDialogMode::from_capabilities(false, false),
            DeleteDialogMode::LocalPermanent
        );
        // Remote workspace without trash support: remote and no trash capability.
        assert_eq!(
            DeleteDialogMode::from_capabilities(true, false),
            DeleteDialogMode::RemotePermanent
        );
        // Server backend: remote flag is true, but the host offers trash.
        assert_eq!(
            DeleteDialogMode::from_capabilities(true, true),
            DeleteDialogMode::Trash
        );
    }

    #[test]
    fn only_trash_mode_offers_the_recycle_action() {
        assert!(DeleteDialogMode::Trash.offers_trash());
        assert!(!DeleteDialogMode::RemotePermanent.offers_trash());
        assert!(!DeleteDialogMode::LocalPermanent.offers_trash());
    }
}

#[cfg(test)]
mod git_discard_tests {
    use super::{GitFileRow, expand_git_section_paths};

    fn row(path: &str, staged: bool) -> GitFileRow {
        GitFileRow {
            path: path.to_string(),
            code: 'M',
            label: 'M',
            orig_path: None,
            staged,
        }
    }

    #[test]
    fn expand_git_section_paths_adds_a_rename_source_only_in_its_section() {
        let mut renamed = row("src/new.rs", false);
        renamed.orig_path = Some("src/old.rs".to_string());
        let files = vec![renamed, row("src/main.rs", true)];
        assert_eq!(
            expand_git_section_paths(&files, &["src/new.rs".to_string()], false),
            vec!["src/new.rs".to_string(), "src/old.rs".to_string()]
        );
        // The same path requested in the staged section has no rename source.
        assert_eq!(
            expand_git_section_paths(&files, &["src/new.rs".to_string()], true),
            vec!["src/new.rs".to_string()]
        );
    }
}

#[cfg(test)]
mod server_git_tests {
    use super::{git_discard_paths, server_git_info};
    use cob_fs::FsError;
    use cob_server_protocol::{GitCommitEntry, GitFileEntry, GitLogResult, GitStatusResult};

    fn status_result(is_repo: bool) -> GitStatusResult {
        if !is_repo {
            return GitStatusResult {
                workspace_id: "ws-1".to_string(),
                generation: 5,
                is_repo: false,
                root: "/srv/repo".to_string(),
                branch: String::new(),
                upstream: None,
                ahead: 0,
                behind: 0,
                operation: String::new(),
                files: Vec::new(),
                ignored: Vec::new(),
                error: None,
            };
        }
        GitStatusResult {
            workspace_id: "ws-1".to_string(),
            generation: 5,
            is_repo: true,
            root: "/srv/repo".to_string(),
            branch: "main".to_string(),
            upstream: Some("origin/main".to_string()),
            ahead: 3,
            behind: 2,
            operation: "merge".to_string(),
            files: vec![
                GitFileEntry {
                    path: "src/staged.rs".to_string(),
                    orig_path: None,
                    index: 'M',
                    worktree: ' ',
                    staged: true,
                    unstaged: false,
                    kind: "modified".to_string(),
                    label: "M".to_string(),
                },
                GitFileEntry {
                    path: "src/new.rs".to_string(),
                    orig_path: Some("src/old.rs".to_string()),
                    index: ' ',
                    worktree: 'R',
                    staged: false,
                    unstaged: true,
                    kind: "renamed".to_string(),
                    label: "R".to_string(),
                },
                GitFileEntry {
                    path: "conflict.rs".to_string(),
                    orig_path: None,
                    index: 'U',
                    worktree: 'U',
                    staged: true,
                    unstaged: true,
                    kind: "conflict".to_string(),
                    label: "U".to_string(),
                },
            ],
            ignored: vec!["target/".to_string()],
            error: None,
        }
    }

    fn log_result() -> GitLogResult {
        GitLogResult {
            workspace_id: "ws-1".to_string(),
            generation: 5,
            commits: vec![
                GitCommitEntry {
                    hash: "bbb".to_string(),
                    author: "Ada".to_string(),
                    date: "2026-12-19T10:00:00+08:00".to_string(),
                    subject: "second".to_string(),
                },
                GitCommitEntry {
                    hash: "aaa".to_string(),
                    author: "Grace".to_string(),
                    date: "2026-12-18T09:00:00+08:00".to_string(),
                    subject: "first".to_string(),
                },
            ],
        }
    }

    #[test]
    fn server_git_info_maps_status_and_log_through_server_git() {
        let info = server_git_info(Ok(status_result(true)), Ok(log_result()));
        assert!(info.repo);
        assert_eq!(info.branch.to_string(), "main");
        assert_eq!(info.ahead, 3);
        assert_eq!(info.behind, 2);
        assert_eq!(info.ignored, vec!["target/".to_string()]);
        assert_eq!(info.commits.len(), 2);
        assert_eq!(info.commits[0].hash, "bbb");
        assert_eq!(info.commits[0].subject, "second");
        assert_eq!(info.commits[1].hash, "aaa");
        assert_eq!(info.changed_files, 3);
        assert_eq!(info.files.len(), 4);
        assert_eq!(info.files[0].path, "src/staged.rs");
        assert_eq!(info.files[0].staged, true);
        assert_eq!(info.files[0].code, 'M');
        assert_eq!(info.files[1].path, "src/new.rs");
        assert_eq!(info.files[1].orig_path.as_deref(), Some("src/old.rs"));
        assert_eq!(info.files[1].staged, false);
        assert_eq!(info.files[1].code, 'R');
        assert_eq!(info.files[2].code, '!');
        assert_eq!(info.files[2].staged, true);
        assert_eq!(info.files[2].label, 'U');
        assert_eq!(info.files[3].code, '!');
        assert_eq!(info.files[3].staged, false);
        assert!(info.error.is_none());
    }

    #[test]
    fn server_git_info_non_repository_clears_the_panel() {
        let info = server_git_info(
            Ok(status_result(false)),
            Err(FsError::Io(
                "workspace is not a git repository: /srv/repo".to_string(),
            )),
        );
        assert!(!info.repo);
        assert_eq!(info.branch.to_string(), "—");
        assert!(info.files.is_empty());
        assert!(info.commits.is_empty());
        assert!(info.error.is_none());
    }

    #[test]
    fn server_git_info_protocol_error_keeps_panel_and_shows_message() {
        let info = server_git_info(
            Err(FsError::Io("server connection closed".to_string())),
            Ok(log_result()),
        );
        assert!(info.repo);
        assert_eq!(info.branch.to_string(), "—");
        assert!(info.files.is_empty());
        assert!(info.commits.is_empty());
        assert_eq!(
            info.error.map(|error| error.to_string()),
            Some("server connection closed".to_string())
        );
    }

    #[test]
    fn server_git_info_not_a_repository_error_clears_the_panel() {
        let error = "workspace is not a git repository: /srv/repo".to_string();
        let info = server_git_info(Err(FsError::Io(error.clone())), Err(FsError::Io(error)));
        assert!(!info.repo);
        assert!(info.error.is_none());
    }

    #[test]
    fn server_git_info_log_error_keeps_status_without_commits() {
        let info = server_git_info(
            Ok(status_result(true)),
            Err(FsError::Io("server request timed out".to_string())),
        );
        assert!(info.repo);
        assert_eq!(info.branch.to_string(), "main");
        assert_eq!(info.files.len(), 4);
        assert!(info.commits.is_empty());
        assert!(info.error.is_none());
    }

    #[test]
    fn server_git_info_preserves_status_warning() {
        let mut status = status_result(true);
        status.error = Some("warning text".to_string());
        let info = server_git_info(Ok(status), Ok(log_result()));
        assert!(info.repo);
        assert_eq!(
            info.error.map(|error| error.to_string()),
            Some("warning text".to_string())
        );
    }

    #[test]
    fn server_git_discard_paths_include_rename_source_once() {
        let targets = vec![
            (
                "src/new.rs".to_string(),
                Some("src/old.rs".to_string()),
                'R',
            ),
            (
                "src/new.rs".to_string(),
                Some("src/old.rs".to_string()),
                'R',
            ),
            (
                "src/same.rs".to_string(),
                Some("src/same.rs".to_string()),
                'M',
            ),
            ("new.rs".to_string(), None, '?'),
        ];
        assert_eq!(
            git_discard_paths(&targets),
            vec![
                "src/new.rs".to_string(),
                "src/old.rs".to_string(),
                "src/same.rs".to_string(),
                "new.rs".to_string(),
            ]
        );
    }
}

/// Destination for pasting next to the current FILES selection. Directories
/// receive the paste inside themselves; a selected file's parent receives it.
fn file_paste_dir(path: &str, is_dir: bool) -> String {
    if path.is_empty() || is_dir {
        path.to_string()
    } else {
        parent_of(path).to_string()
    }
}

/// Collapse a selection before a batch file operation: drop the workspace
/// root and duplicate entries, and skip descendants of selected directories
/// because deleting or moving the parent already moves them.
fn normalized_file_paths(paths: impl IntoIterator<Item = String>) -> Vec<String> {
    let mut paths: Vec<String> = paths.into_iter().filter(|path| !path.is_empty()).collect();
    paths.sort_by(|a, b| {
        a.matches('/')
            .count()
            .cmp(&b.matches('/').count())
            .then_with(|| a.cmp(b))
    });
    let mut result: Vec<String> = Vec::new();
    for path in paths {
        if !result.iter().any(|ancestor| is_within(&path, ancestor)) {
            result.push(path);
        }
    }
    result
}

fn file_location_directory(root: &Path, path: &str, is_dir: bool) -> PathBuf {
    root.join(file_paste_dir(path, is_dir))
}

/// Directories whose listings are needed to reveal a newly created file,
/// ordered parent before child. The starting directory is always included
/// because creating the file invalidated its cached listing.
fn dirs_to_reveal_file(start_dir: &str, file_path: &str) -> Vec<String> {
    let mut directories = vec![start_dir.to_string()];
    let parent = parent_of(file_path);
    let remainder = if start_dir.is_empty() {
        parent
    } else {
        let Some(rest) = parent.strip_prefix(start_dir) else {
            return directories;
        };
        rest.strip_prefix('/').unwrap_or("")
    };
    let mut current = start_dir.to_string();
    for component in remainder
        .split('/')
        .filter(|component| !component.is_empty())
    {
        if !current.is_empty() {
            current.push('/');
        }
        current.push_str(component);
        directories.push(current.clone());
    }
    directories
}

#[cfg(test)]
mod file_shortcut_tests {
    use std::path::{Path, PathBuf};
    use std::sync::Arc;

    use cob_fs::{Entry, EntryKind};
    use gpui_kit::TestAppContext;

    use super::{
        FileRowActivation, FileSelection, FileTree, FileTreeRow, dirs_to_reveal_file,
        file_location_directory, file_paste_dir, normalized_file_paths,
    };

    fn row(path: &str, is_dir: bool) -> FileTreeRow {
        let actual_path = if path.is_empty() {
            "/workspace".to_string()
        } else {
            format!("/workspace/{path}")
        };
        FileTreeRow {
            path: actual_path,
            relative_path: path.to_string(),
            label: path.rsplit('/').next().unwrap_or("root").into(),
            depth: path.matches('/').count(),
            is_dir,
            expanded: is_dir,
        }
    }

    fn dir_entry(path: &str) -> Entry {
        Entry {
            name: path.to_string(),
            path: path.to_string(),
            abs_path: PathBuf::from(path),
            kind: EntryKind::Dir,
            size: None,
            mtime: None,
            has_children: true,
        }
    }

    fn file_entry(path: &str) -> Entry {
        Entry {
            name: path.rsplit('/').next().unwrap_or(path).to_string(),
            path: path.to_string(),
            abs_path: PathBuf::from(path),
            kind: EntryKind::File,
            size: Some(0),
            mtime: None,
            has_children: false,
        }
    }

    #[gpui_kit::test]
    fn tree_starts_with_root_children_and_only_folders_collapse(cx: &mut TestAppContext) {
        let mut tree = cx.update(|cx| {
            gpui_kit::init(cx);
            FileTree::new(cx, "root".into(), "/workspace", false)
        });
        tree.insert_children("", vec![dir_entry("src")]);
        tree.rebuild_rows();

        assert_eq!(tree.rows.len(), 1);
        assert_eq!(tree.rows[0].relative_path, "src");
        assert_eq!(tree.rows[0].depth, 0);
        assert_eq!(tree.toggle_directory(""), None);
        tree.insert_children("src", vec![file_entry("src/main.rs")]);
        assert_eq!(tree.toggle_directory("src"), Some(true));
        assert_eq!(tree.rows[1].relative_path, "src/main.rs");
        assert_eq!(tree.rows[1].depth, 1);
        assert_eq!(tree.toggle_directory("src"), Some(false));
        assert_eq!(tree.rows.len(), 1);
    }

    #[test]
    fn paste_uses_a_directory_or_the_parent_of_a_file() {
        assert_eq!(file_paste_dir("", true), "");
        assert_eq!(file_paste_dir("src", true), "src");
        assert_eq!(file_paste_dir("src/main.rs", false), "src");
        assert_eq!(file_paste_dir("README.md", false), "");
    }

    #[test]
    fn file_location_uses_the_workspace_root() {
        let root = Path::new("workspace");
        assert_eq!(
            file_location_directory(root, "src/main.rs", false),
            root.join("src")
        );
        assert_eq!(file_location_directory(root, "src", true), root.join("src"));
    }

    #[test]
    fn reveal_directories_follow_the_created_file_path() {
        assert_eq!(dirs_to_reveal_file("", "notes.txt"), vec![String::new()]);
        assert_eq!(
            dirs_to_reveal_file("src", "src/main.rs"),
            vec!["src".to_string()]
        );
        assert_eq!(
            dirs_to_reveal_file("src", "src/components/button.rs"),
            vec!["src".to_string(), "src/components".to_string()]
        );
        assert_eq!(
            dirs_to_reveal_file("", "a/b/c.txt"),
            vec![String::new(), "a".to_string(), "a/b".to_string()]
        );
    }

    #[gpui_kit::test]
    fn revealing_a_created_file_expands_ancestors_and_selects_it(cx: &mut TestAppContext) {
        let mut tree = cx.update(|cx| {
            gpui_kit::init(cx);
            FileTree::new(cx, "root".into(), "/workspace", false)
        });
        tree.insert_children("", vec![dir_entry("src")]);
        tree.insert_children("src", vec![dir_entry("src/nested")]);
        tree.insert_children("src/nested", vec![file_entry("src/nested/new.txt")]);
        tree.expanded.clear();
        tree.rebuild_rows();

        assert!(tree.reveal_file("src/nested/new.txt"));
        assert!(tree.expanded.contains(""));
        assert!(tree.expanded.contains("src"));
        assert!(tree.expanded.contains("src/nested"));
        assert_eq!(
            tree.selected_paths(),
            vec!["src/nested/new.txt".to_string()]
        );
        assert_eq!(tree.active_path(), Some("src/nested/new.txt"));
    }

    #[test]
    fn batch_paths_drop_duplicates_and_descendants_of_selected_directories() {
        let paths = normalized_file_paths(vec![
            "src/a.rs".to_string(),
            "src".to_string(),
            "src/deep".to_string(),
            String::new(),
            "README.md".to_string(),
            "src/a.rs".to_string(),
            "src2".to_string(),
        ]);
        assert_eq!(
            paths,
            vec![
                "README.md".to_string(),
                "src".to_string(),
                "src2".to_string()
            ]
        );
    }

    #[gpui_kit::test]
    fn file_clicks_select_toggle_ranges_and_only_double_click_opens(cx: &mut TestAppContext) {
        let mut tree = cx.update(|cx| {
            gpui_kit::init(cx);
            FileTree::new(cx, "root".into(), "/workspace", false)
        });
        tree.rows = Arc::new(vec![
            row("", true),
            row("a.txt", false),
            row("b.txt", false),
            row("dir", true),
            row("dir/c.txt", false),
        ]);

        assert_eq!(
            tree.apply_click("a.txt", false, false, false, 1),
            FileRowActivation::SelectOnly
        );
        assert_eq!(tree.selected_paths(), vec!["a.txt".to_string()]);

        tree.apply_click("b.txt", false, true, false, 1);
        assert_eq!(
            tree.selected_paths(),
            vec!["a.txt".to_string(), "b.txt".to_string()]
        );

        tree.apply_click("a.txt", false, true, false, 1);
        assert_eq!(tree.selected_paths(), vec!["b.txt".to_string()]);

        tree.apply_click("dir/c.txt", false, false, true, 1);
        assert_eq!(
            tree.selected_paths(),
            vec![
                "a.txt".to_string(),
                "b.txt".to_string(),
                "dir".to_string(),
                "dir/c.txt".to_string()
            ]
        );

        assert_eq!(
            tree.apply_click("dir", true, false, false, 1),
            FileRowActivation::ToggleDirectory
        );
        assert_eq!(tree.selected_paths(), vec!["dir".to_string()]);

        assert_eq!(
            tree.apply_click("b.txt", false, false, false, 2),
            FileRowActivation::OpenFile
        );
        assert_eq!(tree.selected_paths(), vec!["b.txt".to_string()]);

        assert_eq!(
            tree.apply_click("dir", true, false, false, 2),
            FileRowActivation::SelectOnly
        );
    }

    #[gpui_kit::test]
    fn comparison_paths_keep_selection_order_and_require_two_files(cx: &mut TestAppContext) {
        let mut tree = cx.update(|cx| {
            gpui_kit::init(cx);
            FileTree::new(cx, "root".into(), "/workspace", false)
        });
        tree.rows = Arc::new(vec![
            row("", true),
            row("a.txt", false),
            row("b.txt", false),
            row("dir", true),
            row("c.txt", false),
        ]);

        assert_eq!(tree.comparison_paths(), None);

        tree.apply_click("b.txt", false, false, false, 1);
        tree.apply_click("a.txt", false, true, false, 1);
        assert_eq!(
            tree.comparison_paths(),
            Some(("b.txt".to_string(), "a.txt".to_string()))
        );

        tree.apply_click("b.txt", false, false, false, 1);
        tree.apply_click("a.txt", false, false, true, 1);
        assert_eq!(
            tree.comparison_paths(),
            Some(("b.txt".to_string(), "a.txt".to_string()))
        );

        tree.apply_click("dir", true, true, false, 1);
        assert_eq!(tree.comparison_paths(), None);

        tree.apply_click("c.txt", false, false, false, 1);
        tree.apply_click("a.txt", false, true, false, 1);
        tree.apply_click("b.txt", false, true, false, 1);
        assert_eq!(tree.comparison_paths(), None);
    }

    #[test]
    fn file_selection_follows_renames_and_forgets_deleted_subtrees() {
        let mut selection = FileSelection::default();
        selection.paths.insert("src".to_string());
        selection.paths.insert("src/a.rs".to_string());
        selection.anchor = Some("src".to_string());
        selection.active = Some("src/a.rs".to_string());

        selection.remap("src", "lib");
        assert!(selection.paths.contains("lib"));
        assert!(selection.paths.contains("lib/a.rs"));
        assert_eq!(selection.anchor.as_deref(), Some("lib"));
        assert_eq!(selection.active.as_deref(), Some("lib/a.rs"));

        selection.retain_visible(&[row("", true), row("lib", true)]);
        assert_eq!(selection.paths.len(), 1);
        assert!(selection.paths.contains("lib"));
        assert_eq!(selection.anchor.as_deref(), Some("lib"));
        assert!(selection.active.is_none());

        selection.forget_subtree("lib");
        assert!(selection.paths.is_empty());
        assert!(selection.anchor.is_none());
    }
}

/// One visible row in the FILES tree. The shell owns selection and expansion
/// state so clicks can distinguish selection from activation and support
/// Ctrl/Shift multi-selection.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct FileTreeRow {
    /// The path shown to the user and copied from the context menu.
    pub path: String,
    /// Backend-relative path. The workspace root is the empty relative path.
    pub relative_path: String,
    pub label: SharedString,
    pub depth: usize,
    pub is_dir: bool,
    pub expanded: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum FileRowActivation {
    SelectOnly,
    ToggleDirectory,
    OpenFile,
}

#[derive(Default)]
struct FileSelection {
    paths: HashSet<String>,
    /// Selection order for actions whose left/right sides should follow the
    /// user's intent instead of tree order.
    order: Vec<String>,
    anchor: Option<String>,
    active: Option<String>,
}

impl FileSelection {
    fn clear(&mut self) {
        self.paths.clear();
        self.order.clear();
        self.anchor = None;
        self.active = None;
    }

    fn select_only(&mut self, path: &str) {
        self.paths.clear();
        self.order.clear();
        if !path.is_empty() {
            self.paths.insert(path.to_string());
            self.order.push(path.to_string());
        }
        self.anchor = (!path.is_empty()).then(|| path.to_string());
        self.active = self.anchor.clone();
    }

    fn toggle(&mut self, path: &str) {
        if path.is_empty() {
            return;
        }
        if !self.paths.remove(path) {
            self.paths.insert(path.to_string());
            self.order.push(path.to_string());
        } else {
            self.order.retain(|selected| selected != path);
        }
        self.anchor = Some(path.to_string());
        self.active = Some(path.to_string());
    }

    fn select_range(&mut self, rows: &[FileTreeRow], anchor: &str, target: &str, extend: bool) {
        let Some(anchor_ix) = rows.iter().position(|row| row.relative_path == anchor) else {
            return;
        };
        let Some(target_ix) = rows.iter().position(|row| row.relative_path == target) else {
            return;
        };
        let (start, end) = if anchor_ix <= target_ix {
            (anchor_ix, target_ix)
        } else {
            (target_ix, anchor_ix)
        };
        if !extend {
            self.paths.clear();
            self.order.clear();
        }
        for row in &rows[start..=end] {
            if !row.relative_path.is_empty() {
                if self.paths.insert(row.relative_path.clone()) {
                    self.order.push(row.relative_path.clone());
                }
            }
        }
        if !extend && self.order.len() == 2 {
            // A two-row Shift selection still has a meaningful first entry:
            // the row the user was on before Shift-clicking.
            if let Some(ix) = self.order.iter().position(|path| path == anchor) {
                let anchor = self.order.remove(ix);
                self.order.insert(0, anchor);
            }
        }
        self.active = Some(target.to_string());
    }

    fn select_all(&mut self, rows: &[FileTreeRow]) {
        self.clear();
        for row in rows {
            if !row.relative_path.is_empty() && self.paths.insert(row.relative_path.clone()) {
                self.order.push(row.relative_path.clone());
            }
        }
        self.anchor = self.order.first().cloned();
        self.active = self.order.last().cloned();
    }

    fn retain_visible(&mut self, rows: &[FileTreeRow]) {
        let visible: HashSet<&str> = rows
            .iter()
            .filter(|row| !row.relative_path.is_empty())
            .map(|row| row.relative_path.as_str())
            .collect();
        self.paths.retain(|path| visible.contains(path.as_str()));
        self.order
            .retain(|path| self.paths.contains(path) && visible.contains(path.as_str()));
        if self
            .anchor
            .as_deref()
            .is_some_and(|anchor| !visible.contains(anchor))
        {
            self.anchor = None;
        }
        if self
            .active
            .as_deref()
            .is_some_and(|active| !visible.contains(active))
        {
            self.active = None;
        }
    }

    fn remap(&mut self, from: &str, to: &str) {
        fn remap_path(path: &str, from: &str, to: &str) -> String {
            if path == from {
                return to.to_string();
            }
            match path
                .strip_prefix(from)
                .and_then(|rest| rest.strip_prefix('/'))
            {
                Some(rest) => format!("{to}/{rest}"),
                None => path.to_string(),
            }
        }
        let paths = std::mem::take(&mut self.paths);
        self.paths = paths
            .into_iter()
            .map(|path| remap_path(&path, from, to))
            .collect();
        let mut seen = HashSet::new();
        self.order = self
            .order
            .drain(..)
            .map(|path| remap_path(&path, from, to))
            .filter(|path| seen.insert(path.clone()))
            .collect();
        self.anchor = self.anchor.take().map(|path| remap_path(&path, from, to));
        self.active = self.active.take().map(|path| remap_path(&path, from, to));
    }

    fn forget_subtree(&mut self, path: &str) {
        self.paths.retain(|selected| !is_within(selected, path));
        self.order.retain(|selected| !is_within(selected, path));
        if self
            .anchor
            .as_deref()
            .is_some_and(|anchor| is_within(anchor, path))
        {
            self.anchor = None;
        }
        if self
            .active
            .as_deref()
            .is_some_and(|active| is_within(active, path))
        {
            self.active = None;
        }
    }
}

struct FileTree {
    children: HashMap<String, Vec<Entry>>,
    dirs: HashSet<String>,
    expanded: HashSet<String>,
    root_label: SharedString,
    workspace_root: String,
    remote: bool,
    rows: Arc<Vec<FileTreeRow>>,
    selection: FileSelection,
    scroll_handle: UniformListScrollHandle,
    focus_handle: FocusHandle,
}

impl FileTree {
    fn new(
        cx: &mut App,
        root_label: SharedString,
        workspace_root: impl Into<String>,
        remote: bool,
    ) -> Self {
        let mut tree = Self {
            children: HashMap::new(),
            dirs: HashSet::new(),
            expanded: HashSet::from([String::new()]),
            root_label,
            workspace_root: workspace_root.into(),
            remote,
            rows: Arc::new(Vec::new()),
            selection: FileSelection::default(),
            scroll_handle: UniformListScrollHandle::new(),
            focus_handle: cx.focus_handle(),
        };
        tree.rebuild_rows();
        tree
    }

    fn push_rows(&self, dir: &str, depth: usize, rows: &mut Vec<FileTreeRow>) {
        let Some(entries) = self.children.get(dir) else {
            return;
        };
        for entry in entries {
            let is_dir = entry.kind == EntryKind::Dir;
            let expanded = is_dir && self.expanded.contains(&entry.path);
            rows.push(FileTreeRow {
                path: clipboard_path(&self.workspace_root, self.remote, &entry.path, false),
                relative_path: entry.path.clone(),
                label: entry.name.clone().into(),
                depth,
                is_dir,
                expanded,
            });
            if expanded {
                self.push_rows(&entry.path, depth + 1, rows);
            }
        }
    }

    fn rebuild_rows(&mut self) {
        let mut rows = Vec::new();
        self.push_rows("", 0, &mut rows);
        self.selection.retain_visible(&rows);
        self.rows = Arc::new(rows);
    }

    fn rebuild(&mut self, _cx: &mut App) {
        self.rebuild_rows();
    }

    fn expand_ancestors(&mut self, file_path: &str) {
        self.expanded.insert(String::new());
        let mut directory = String::new();
        for component in parent_of(file_path)
            .split('/')
            .filter(|component| !component.is_empty())
        {
            if !directory.is_empty() {
                directory.push('/');
            }
            directory.push_str(component);
            self.expanded.insert(directory.clone());
        }
    }

    /// Expand every ancestor, select the file once it is visible, and scroll
    /// it into view. Returns false when the row is unavailable, such as for a
    /// hidden file while dotfiles are disabled.
    fn reveal_file(&mut self, file_path: &str) -> bool {
        self.expand_ancestors(file_path);
        self.rebuild_rows();
        let Some(index) = self.row_index(file_path) else {
            return false;
        };
        self.selection.select_only(file_path);
        self.scroll_handle
            .scroll_to_item(index, gpui_kit::ScrollStrategy::Nearest);
        true
    }

    fn toggle_directory(&mut self, path: &str) -> Option<bool> {
        if path.is_empty() || !self.dirs.contains(path) {
            return None;
        }
        let expanded = if self.expanded.remove(path) {
            false
        } else {
            self.expanded.insert(path.to_string());
            true
        };
        self.rebuild_rows();
        Some(expanded)
    }

    fn row_index(&self, path: &str) -> Option<usize> {
        self.rows.iter().position(|row| row.relative_path == path)
    }

    fn selected_paths(&self) -> Vec<String> {
        self.rows
            .iter()
            .filter(|row| {
                !row.relative_path.is_empty() && self.selection.paths.contains(&row.relative_path)
            })
            .map(|row| row.relative_path.clone())
            .collect()
    }

    fn selected_paths_in_selection_order(&self) -> Vec<String> {
        self.selection
            .order
            .iter()
            .filter(|path| !path.is_empty() && self.selection.paths.contains(*path))
            .cloned()
            .collect()
    }

    /// The selected left/right files for Compare Selected. Only exactly two
    /// selected file rows qualify; directories and larger selections disable
    /// the action.
    fn comparison_paths(&self) -> Option<(String, String)> {
        let selected = self.selected_paths_in_selection_order();
        let [left, right] = selected.as_slice() else {
            return None;
        };
        let both_files = [left, right]
            .into_iter()
            .all(|path| self.row_index(path).is_some_and(|ix| !self.rows[ix].is_dir));
        both_files.then(|| (left.clone(), right.clone()))
    }

    fn active_path(&self) -> Option<&str> {
        self.selection
            .active
            .as_deref()
            .filter(|path| self.selection.paths.contains(*path))
            .or_else(|| {
                self.rows
                    .iter()
                    .find(|row| {
                        !row.relative_path.is_empty()
                            && self.selection.paths.contains(&row.relative_path)
                    })
                    .map(|row| row.relative_path.as_str())
            })
    }

    /// Apply a click to the selection. Plain clicks select one row, Ctrl/Cmd
    /// toggles it, and Shift selects the visible range from the anchor.
    /// Double-clicking a file activates it; a single click never steals focus
    /// from the tree.
    fn apply_click(
        &mut self,
        path: &str,
        is_dir: bool,
        control: bool,
        shift: bool,
        click_count: usize,
    ) -> FileRowActivation {
        if path.is_empty() {
            if control || shift || click_count >= 2 {
                self.selection.clear();
                return FileRowActivation::SelectOnly;
            }
            return FileRowActivation::ToggleDirectory;
        }
        if self.row_index(path).is_none() {
            return FileRowActivation::SelectOnly;
        }
        if click_count >= 2 && (control || shift) {
            return FileRowActivation::SelectOnly;
        }
        if shift {
            if self
                .selection
                .anchor
                .as_deref()
                .and_then(|anchor| self.row_index(anchor))
                .is_none()
            {
                self.selection.anchor = Some(path.to_string());
            }
            let anchor = self
                .selection
                .anchor
                .clone()
                .unwrap_or_else(|| path.to_string());
            self.selection
                .select_range(&self.rows, &anchor, path, control);
        } else if control {
            self.selection.toggle(path);
        } else {
            self.selection.select_only(path);
        }

        if control || shift {
            return FileRowActivation::SelectOnly;
        }
        if click_count >= 2 {
            return if is_dir {
                FileRowActivation::SelectOnly
            } else {
                FileRowActivation::OpenFile
            };
        }
        if is_dir {
            FileRowActivation::ToggleDirectory
        } else {
            FileRowActivation::SelectOnly
        }
    }

    fn insert_children(&mut self, path: &str, entries: Vec<Entry>) {
        let old_dirs: Vec<String> = self
            .children
            .get(path)
            .into_iter()
            .flatten()
            .filter(|entry| entry.kind == EntryKind::Dir)
            .map(|entry| entry.path.clone())
            .collect();
        for entry in &entries {
            if entry.kind == EntryKind::Dir {
                self.dirs.insert(entry.path.clone());
            }
        }
        for old in old_dirs {
            if !entries
                .iter()
                .any(|entry| entry.kind == EntryKind::Dir && entry.path == old)
            {
                self.dirs.remove(&old);
                self.expanded.remove(&old);
                self.clear_children(&old);
            }
        }
        self.children.insert(path.to_string(), entries);
    }

    /// Drop the cache for one directory and everything below it, so the next
    /// listing rebuilds it.
    fn clear_children(&mut self, dir: &str) {
        if dir.is_empty() {
            self.children.clear();
            return;
        }
        let prefix = format!("{dir}/");
        self.children
            .retain(|path, _| path != dir && !path.starts_with(&prefix));
    }

    /// Follow a directory rename: cached listings, directory markers and
    /// expansion state move with the entry instead of pointing at a path that
    /// no longer exists.
    fn rename_prefix(&mut self, from: &str, to: &str) {
        fn remap(path: &str, from: &str, to: &str) -> String {
            if path == from {
                return to.to_string();
            }
            match path
                .strip_prefix(from)
                .and_then(|rest| rest.strip_prefix('/'))
            {
                Some(rest) => format!("{to}/{rest}"),
                None => path.to_string(),
            }
        }
        let children = std::mem::take(&mut self.children);
        self.children = children
            .into_iter()
            .map(|(path, mut entries)| {
                for entry in &mut entries {
                    entry.path = remap(&entry.path, from, to);
                }
                (remap(&path, from, to), entries)
            })
            .collect();
        let dirs = std::mem::take(&mut self.dirs);
        self.dirs = dirs
            .into_iter()
            .map(|path| remap(&path, from, to))
            .collect();
        let expanded = std::mem::take(&mut self.expanded);
        self.expanded = expanded
            .into_iter()
            .map(|path| remap(&path, from, to))
            .collect();
        self.selection.remap(from, to);
    }

    fn forget_subtree(&mut self, path: &str) {
        if path.is_empty() {
            self.children.clear();
            self.dirs.clear();
            self.expanded.clear();
            return;
        }
        self.children.retain(|key, _| !is_within(key, path));
        let prefix = format!("{path}/");
        self.dirs
            .retain(|dir| dir != path && !dir.starts_with(&prefix));
        self.expanded
            .retain(|dir| dir != path && !dir.starts_with(&prefix));
        self.selection.forget_subtree(path);
    }
}

/// The last SEARCH result for one workspace. Grouping happens when a result
/// lands, so the panel never regroups hits while painting.
#[derive(Clone, Default)]
struct SearchState {
    /// The mode the stored result belongs to; `None` before the first run.
    mode: Option<SearchMode>,
    /// The query the stored result (or pending edit) belongs to.
    query: String,
    names: Arc<Vec<FindHit>>,
    content: Arc<Vec<ContentFileRow>>,
    elapsed: Option<Duration>,
    truncated: bool,
    timed_out: bool,
    error: Option<SharedString>,
    searching: bool,
    /// Coalesce further watch events while a search is in flight.
    refresh_pending: bool,
    /// Whether the stored result answered the current query.
    searched: bool,
    cancelled: bool,
}

impl SearchState {
    fn begin(&mut self, mode: SearchMode, query: String) {
        *self = Self {
            mode: Some(mode),
            query,
            searching: true,
            ..Self::default()
        };
    }

    /// The user stopped a running search.
    fn cancel(&mut self) {
        self.searching = false;
        self.searched = false;
        self.cancelled = true;
    }

    fn finish_names(&mut self, hits: Vec<FindHit>, truncated: bool, timed_out: bool) {
        self.names = Arc::new(hits);
        self.content = Arc::default();
        self.truncated = truncated;
        self.timed_out = timed_out;
    }

    fn clear(&mut self) {
        *self = Self::default();
    }

    fn status(&self, mode: SearchMode) -> SharedString {
        if self.query.is_empty() {
            return tr("输入查询开始搜索").into();
        }
        if self.searching {
            return tr("搜索中…").into();
        }
        if self.cancelled {
            return tr("已取消").into();
        }
        if self.mode != Some(mode) {
            return tr("切换模式后重新搜索").into();
        }
        if !self.searched {
            return tr("按 Enter 搜索").into();
        }
        if self.names.is_empty() && self.content.is_empty() && !self.timed_out && !self.truncated {
            return tr("没有找到匹配项").into();
        }
        match mode {
            SearchMode::Names => {
                let mut text =
                    tr_args("{count} 个文件", &[("count", self.names.len().to_string())]);
                if self.truncated {
                    text.push_str(&tr("（已截断）"));
                }
                if self.timed_out {
                    text.push_str(&tr("（超时）"));
                }
                text.into()
            }
            SearchMode::Content => {
                let mut text = tr_args(
                    "{files} 个文件 · {matches} 个匹配",
                    &[
                        ("files", self.content.len().to_string()),
                        ("matches", hit_count(&self.content).to_string()),
                    ],
                );
                if self.truncated {
                    text.push_str(&tr("（已截断）"));
                }
                if self.timed_out {
                    text.push_str(&tr("（超时）"));
                }
                text.into()
            }
        }
    }
}

/// What one search run produced before it is applied to a workspace.
enum SearchOutcome {
    /// File-name hits, truncated, timed out.
    Names(Vec<FindHit>, bool, bool),
    /// Grouped rows, truncated, timed out.
    Content(Vec<ContentFileRow>, bool, bool),
    Failed(String),
}

/// Cap the response size independently of the workspace traversal budget.
const CONTENT_SEARCH_LIMIT: usize = 500;
const NAME_SEARCH_LIMIT: usize = 200;
const SEARCH_MAX_FILES: usize = 250_000;
const REMOTE_NAME_SEARCH_TIMEOUT: Duration = Duration::from_secs(15);
const REMOTE_CONTENT_SEARCH_TIMEOUT: Duration = Duration::from_secs(30);

#[derive(Clone, Copy, PartialEq, Eq)]
enum SearchTrigger {
    Typing,
    Immediate,
    Refresh,
    FileChange,
}

fn content_search_options(toggles: SearchQueryOptions) -> SearchOptions {
    SearchOptions {
        case_sensitive: toggles.case_sensitive,
        whole_word: toggles.whole_word,
        regex: toggles.regex,
        limit: CONTENT_SEARCH_LIMIT,
        max_files: SEARCH_MAX_FILES,
        timeout_ms: 15_000,
        // VS Code search respects `.gitignore`/`.ignore` and hidden entries by
        // default; VCS metadata and built-in dependency directories still skip.
        use_gitignore: true,
        hidden: true,
        ..SearchOptions::default()
    }
}

pub(crate) fn name_search_options(toggles: SearchQueryOptions) -> SearchOptions {
    SearchOptions {
        case_sensitive: toggles.case_sensitive,
        whole_word: toggles.whole_word,
        regex: toggles.regex,
        fuzzy: toggles.fuzzy_enabled(),
        limit: NAME_SEARCH_LIMIT,
        max_files: SEARCH_MAX_FILES,
        timeout_ms: 8000,
        use_gitignore: true,
        hidden: true,
        ..SearchOptions::default()
    }
}

#[cfg(test)]
mod search_options_tests {
    use super::{SearchState, content_search_options, name_search_options};
    use crate::search_model::{SearchMode, SearchQueryOptions};

    #[test]
    fn content_search_reads_gitignore_by_default() {
        assert!(content_search_options(SearchQueryOptions::default()).use_gitignore);
        assert!(name_search_options(SearchQueryOptions::default()).use_gitignore);
    }

    #[test]
    fn search_includes_hidden_entries_like_vscode() {
        assert!(content_search_options(SearchQueryOptions::default()).hidden);
        assert!(name_search_options(SearchQueryOptions::default()).hidden);
    }

    #[test]
    fn search_box_toggles_reach_both_search_modes() {
        let toggles = SearchQueryOptions {
            fuzzy: true,
            case_sensitive: true,
            whole_word: true,
            regex: true,
        };
        for options in [
            content_search_options(toggles),
            name_search_options(toggles),
        ] {
            assert!(options.case_sensitive);
            assert!(options.whole_word);
            assert!(options.regex);
        }
    }

    #[test]
    fn beginning_a_search_drops_the_previous_result_set() {
        let mut state = SearchState::default();
        state.mode = Some(SearchMode::Names);
        state.query = "old".into();
        std::sync::Arc::make_mut(&mut state.names).push(cob_fs::FindHit {
            path: "old.txt".into(),
            name: "old.txt".into(),
            kind: cob_fs::EntryKind::File,
            score: 0,
        });
        state.error = Some("old error".into());

        state.begin(SearchMode::Content, "pvuser".into());

        assert_eq!(state.mode, Some(SearchMode::Content));
        assert_eq!(state.query, "pvuser");
        assert!(state.names.is_empty());
        assert!(state.content.is_empty());
        assert!(state.error.is_none());
        assert!(state.searching);
        assert!(!state.searched);
    }

    #[test]
    fn name_result_flags_reach_the_visible_status() {
        let mut state = SearchState::default();
        state.mode = Some(SearchMode::Names);
        state.query = "needle".into();
        state.searched = true;
        state.finish_names(
            vec![cob_fs::FindHit {
                path: "src/needle.rs".into(),
                name: "needle.rs".into(),
                kind: cob_fs::EntryKind::File,
                score: 0,
            }],
            true,
            true,
        );

        let status = state.status(SearchMode::Names).to_string();
        assert!(status.contains('1'));
        assert!(status.contains(&crate::i18n::tr("（已截断）")));
        assert!(status.contains(&crate::i18n::tr("（超时）")));
    }
}

/// One context-menu row. The action runs on the next effect cycle through
/// `window.defer`, so a menu click never drops an entity that is mid-update.
fn menu_action<F>(label: impl Into<SharedString>, enabled: bool, action: F) -> PopupMenuItem
where
    F: Fn(&mut Window, &mut App) + Clone + 'static,
{
    PopupMenuItem::new(label)
        .disabled(!enabled)
        .on_click(move |_, window, cx| action(window, cx))
}

fn search_status(space: &Space, mode: SearchMode) -> SharedString {
    space.search.status(mode)
}

/// First free destination for a copy of `source` into `dir`: the original
/// name when it is free, otherwise `name copy`, `name copy 2`, … A cut never
/// uses this; it must fail instead of replacing a different file.
async fn unique_copy_destination(
    backend: &Backend,
    dir: &str,
    source: &str,
) -> Result<String, FsError> {
    let name = base_name(source);
    for attempt in 0..50 {
        let candidate = if attempt == 0 {
            join_rel(dir, name)
        } else {
            join_rel(dir, &copy_name(name, attempt - 1))
        };
        match backend.exists(&candidate).resolve().await {
            Ok(false) => return Ok(candidate),
            Ok(true) => continue,
            Err(error) => return Err(error),
        }
    }
    Err(FsError::Exists(join_rel(dir, name)))
}

/// A restored remote editor or diff waiting for the workspace's Server backend
/// (and, for editors, its asynchronous file read). The full [`PaneRecord`] is
/// kept so a layout write while the pane is still pending cannot drop its kind
/// or path and turn the tab into a terminal on the next restore.
enum PendingRemotePane {
    Chat(PaneRecord),
    Editor(PaneRecord),
    Diff(PaneRecord),
    Comparison(PaneRecord),
}

impl PendingRemotePane {
    fn record(&self) -> &PaneRecord {
        match self {
            Self::Chat(record) | Self::Editor(record) | Self::Diff(record) | Self::Comparison(record) => record,
        }
    }

    fn icon(&self) -> IconName {
        match self {
            Self::Chat(_) => IconName::Bot,
            Self::Editor(_) => IconName::FileText,
            Self::Diff(_) | Self::Comparison(_) => IconName::GitBranch,
        }
    }
}

/// A workspace keeps its own query even when its panel is not mounted.
fn subscribe_search_input(
    input: &Entity<InputState>,
    window: &mut Window,
    cx: &mut Context<DeckApp>,
) -> Subscription {
    cx.subscribe_in(
        input,
        window,
        |this, input, event: &InputEvent, window, cx| {
            if !this.tool_visible
                || this.tool_tab != ToolKind::Search
                || !this
                    .current_space()
                    .is_some_and(|space| &space.search_input == input)
                || input.read(cx).is_composing()
            {
                return;
            }
            match event {
                InputEvent::Change => this.start_search(SearchTrigger::Typing, cx),
                InputEvent::PressEnter { .. } => this.confirm_search(window, cx),
                _ => {}
            }
        },
    )
}

fn new_search_input(
    window: &mut Window,
    cx: &mut Context<DeckApp>,
) -> (Entity<InputState>, Subscription) {
    let input = cx.new(|cx| InputState::new(window, cx).placeholder(tr("搜索文件名…")));
    let sub = subscribe_search_input(&input, window, cx);
    (input, sub)
}

#[derive(Clone)]
enum RemotePaneBackend {
    /// Backend resolution is still in flight; the pane waits on its
    /// connecting placeholder until the workspace backend is known.
    Pending,
    /// Server authority: create/attach projected sessions on this shared
    /// handshaken client.
    Server(Arc<Client>),
}

enum RemoteConnection {
    Deployed(Arc<Client>),
    Opened(ServerFs),
}

#[derive(Clone)]
enum RemoteBackendError {
    Deployment(SharedString),
    Workspace(SharedString),
}

impl RemoteBackendError {
    fn show(&self, pane: &mut TerminalPane, cx: &mut Context<TerminalPane>) {
        match self {
            Self::Deployment(error) => pane.deployment_failed(error, cx),
            Self::Workspace(error) => pane.workspace_failed(error.clone(), cx),
        }
    }
}

/// Everything a remote terminal needs to choose and drive its transport.
#[derive(Clone)]
struct RemotePaneContext {
    config: SshConfig,
    control: SshControl,
    home: String,
    backend: RemotePaneBackend,
    workspace_id: String,
    registry: ServerSessionRegistry,
}

impl RemotePaneContext {
    fn scope(&self, pane_id: &str) -> ServerSessionScope {
        ServerSessionScope {
            registry: self.registry.clone(),
            key: ServerSessionKey {
                workspace_id: self.workspace_id.clone(),
                pane_id: pane_id.to_string(),
            },
        }
    }
}

struct Space {
    /// Workspace root. A remote root is kept as a string in
    /// [`Self::remote_root`]; this path is then display-only and must never be
    /// handed to a local filesystem or Git call.
    root: PathBuf,
    remote_root: Option<String>,
    workspace_id: String,
    registry: ServerSessionRegistry,
    /// None until workspace.open returns on the active server connection.
    backend: Option<Backend>,
    /// A Server connect is in flight; a second activation must not open one.
    backend_connecting: bool,
    /// Last failure of a server-selected backend plan, shown on pending panes.
    remote_backend_error: Option<RemoteBackendError>,
    layout: Layout,
    panes: HashMap<String, PaneItem>,
    /// The single, replaceable file preview tab for this workspace.
    /// Runtime-only: unpinned preview tabs are not written to `layouts.json`.
    preview_file_tab_id: Option<String>,
    /// The single, replaceable diff/comparison preview tab for this workspace.
    /// Runtime-only: unpinned preview tabs are not written to `layouts.json`.
    preview_diff_tab_id: Option<String>,
    /// Invalidates an earlier async file read when the user opens another file
    /// before it finishes.
    preview_open_generation: u64,
    /// Editor and diff panes waiting for the workspace's Server backend before
    /// their remote content can be read.
    pending_remote_panes: HashMap<String, PendingRemotePane>,
    /// Restored remote terminal records stay dormant until the user activates
    /// that pane. This avoids opening every saved shell after a reconnect.
    deferred_remote_terminals: HashMap<String, PaneRecord>,
    files: FileTree,
    git: GitInfo,
    search: SearchState,
    /// Per-workspace SEARCH query box so switching workspaces keeps each
    /// workspace's own query, mode, toggles and result set.
    search_input: Entity<InputState>,
    _search_sub: Subscription,
    search_mode: SearchMode,
    search_options: SearchQueryOptions,
    /// Inverse of the file mutations made in this workspace, newest last.
    undo: Vec<FileUndo>,
    /// A commit is in flight; the GIT panel disables its buttons.
    git_committing: bool,
    git_operation: Option<SharedString>,
    /// The last commit failure, kept until the next successful commit.
    git_message_error: Option<SharedString>,
}

impl Space {
    fn new(
        window: &mut Window,
        cx: &mut Context<DeckApp>,
        workspace_id: String,
        registry: ServerSessionRegistry,
        root: String,
        remote: bool,
    ) -> Self {
        let label = if remote {
            root.trim_end_matches('/').rsplit('/').next()
        } else {
            Path::new(&root).file_name().and_then(|name| name.to_str())
        };
        let root_label = label
            .filter(|name| !name.is_empty())
            .unwrap_or("workspace")
            .to_owned();
        let files = FileTree::new(cx, root_label.into(), root.clone(), remote);
        let (search_input, search_sub) = new_search_input(window, cx);
        Self {
            root: PathBuf::from(&root),
            remote_root: remote.then_some(root),
            workspace_id,
            registry,
            backend: None,
            backend_connecting: false,
            remote_backend_error: None,
            layout: Layout::new(),
            panes: HashMap::new(),
            preview_file_tab_id: None,
            preview_diff_tab_id: None,
            preview_open_generation: 0,
            pending_remote_panes: HashMap::new(),
            deferred_remote_terminals: HashMap::new(),
            files,
            git: GitInfo::default(),
            search: SearchState::default(),
            search_input,
            _search_sub: search_sub,
            search_mode: SearchMode::default(),
            search_options: SearchQueryOptions::default(),
            undo: Vec::new(),
            git_committing: false,
            git_operation: None,
            git_message_error: None,
        }
    }

    fn scope(&self, pane_id: &str) -> ServerSessionScope {
        ServerSessionScope {
            registry: self.registry.clone(),
            key: ServerSessionKey {
                workspace_id: self.workspace_id.clone(),
                pane_id: pane_id.to_string(),
            },
        }
    }

    fn is_remote(&self) -> bool {
        self.remote_root.is_some()
    }

    fn root_display(&self) -> String {
        self.remote_root
            .clone()
            .unwrap_or_else(|| self.root.display().to_string())
    }

    fn backend(&self) -> Option<&Backend> {
        self.backend.as_ref()
    }

    fn active_tab(&self) -> Option<&TabLayout> {
        self.layout.active()
    }

    fn active_pane_id(&self) -> Option<&str> {
        self.active_tab()?.active_pane.as_deref()
    }

    fn active_pane(&self) -> Option<&PaneItem> {
        self.active_pane_id().and_then(|id| self.panes.get(id))
    }

    fn pane_in_tab(&self, tab: &TabLayout) -> Option<&PaneItem> {
        tab.active_pane.as_deref().and_then(|id| self.panes.get(id))
    }

    fn preview_tab_id(&self, kind: PreviewKind) -> Option<&str> {
        match kind {
            PreviewKind::File => self.preview_file_tab_id.as_deref(),
            PreviewKind::Diff => self.preview_diff_tab_id.as_deref(),
        }
    }

    fn set_preview_tab_id(&mut self, kind: PreviewKind, tab_id: Option<String>) {
        match kind {
            PreviewKind::File => self.preview_file_tab_id = tab_id,
            PreviewKind::Diff => self.preview_diff_tab_id = tab_id,
        }
    }

    fn clear_preview_tab(&mut self, tab_id: &str) {
        if self.preview_file_tab_id.as_deref() == Some(tab_id) {
            self.preview_file_tab_id = None;
        }
        if self.preview_diff_tab_id.as_deref() == Some(tab_id) {
            self.preview_diff_tab_id = None;
        }
    }

    fn is_preview_tab(&self, tab_id: &str) -> bool {
        self.preview_file_tab_id.as_deref() == Some(tab_id)
            || self.preview_diff_tab_id.as_deref() == Some(tab_id)
    }

    fn reusable_preview_tab_id(&self, kind: PreviewKind, cx: &App) -> Option<String> {
        let expected = kind.pane_tag();
        reusable_preview_tab_id(self.preview_tab_id(kind), &self.layout, |pane_id| {
            self.panes
                .get(pane_id)
                .is_some_and(|pane| pane.kind_tag() == expected && !pane.is_dirty(cx))
        })
        .map(str::to_string)
    }

    /// Keep the preview tab in place, but replace its one pane.
    fn replace_preview_file_pane(&mut self, tab_id: &str, pane_id: &str, title: &str) -> bool {
        let old_pane_id = {
            let Some(tab) = self.layout.tab(tab_id) else {
                return false;
            };
            let leaves = tab.leaves();
            if leaves.len() != 1 {
                return false;
            }
            leaves[0].to_string()
        };
        if old_pane_id == pane_id || !self.panes.contains_key(&old_pane_id) {
            return false;
        }
        self.panes.remove(&old_pane_id);
        let Some(tab) = self.layout.tab_mut(tab_id) else {
            return false;
        };
        tab.title = title.to_string();
        tab.root = Some(PaneNode::leaf(pane_id.to_string()));
        tab.active_pane = Some(pane_id.to_string());
        tab.zoomed_pane = None;
        self.layout.activate_tab(tab_id)
    }

    /// New tabs join their own kind before later groups. For example,
    /// `[terminal, editor]` plus another terminal becomes
    /// `[terminal, terminal, editor]`.
    fn insert_tab_after_same_kind(&mut self, tab: TabLayout, kind: PaneKindTag) -> bool {
        let insertion_index = insertion_after_last(
            self.layout
                .tabs
                .iter()
                .map(|tab| self.pane_in_tab(tab).map(PaneItem::kind_tag)),
            &Some(kind),
        )
        .unwrap_or(self.layout.tabs.len());
        self.layout.insert_tab(tab, insertion_index)
    }
}

fn reusable_preview_tab_id<'a>(
    preview_tab_id: Option<&'a str>,
    layout: &'a Layout,
    is_reusable_pane: impl FnOnce(&str) -> bool,
) -> Option<&'a str> {
    let tab_id = preview_tab_id?;
    let tab = layout.tab(tab_id)?;
    let leaves = tab.leaves();
    (leaves.len() == 1 && is_reusable_pane(leaves[0])).then_some(tab_id)
}

fn insertion_after_last<T: PartialEq>(
    items: impl IntoIterator<Item = T>,
    target: &T,
) -> Option<usize> {
    items
        .into_iter()
        .enumerate()
        .fold(None, |last, (index, item)| {
            if item == *target {
                Some(index + 1)
            } else {
                last
            }
        })
}

impl DeckApp {
    /// Snapshot every live terminal pane's latest server resume state into
    /// the runtime registry before spaces are rebuilt or dropped.
    fn capture_server_session_states(&mut self, cx: &mut Context<Self>) {
        let terminals: Vec<Entity<TerminalPane>> = self.host
            .spaces
            .values()
            .chain(
                self.hosts
                    .values()
                    .flat_map(|slot| slot.state.spaces.values()),
            )
            .flat_map(|space| space.panes.values())
            .filter_map(PaneItem::terminal)
            .cloned()
            .collect();
        for terminal in terminals {
            terminal.update(cx, |pane, _| pane.capture_server_session_state());
        }
    }

    /// Stop every local and remote pane owned by this window.
    ///
    /// Closing a native window must not depend on GPUI releasing the root view
    /// and all child entities before Rust destructors can send the PTY kill.
    /// The process can otherwise remain alive without a window and keep every
    /// Codex/OpenConsole tree running.
    fn finish_local_writes(&mut self) -> impl std::future::Future<Output = ()> + use<> {
        let barrier = self.host
            .tree
            .as_mut()
            .and_then(session_tree::Tree::finish_local)
            .or_else(|| {
                self.hosts
                    .get_mut("local")?
                    .state
                    .tree
                    .as_mut()?
                    .finish_local()
            });
        async move {
            if let Some(ack) = barrier
                && ack.recv().await.is_err()
            {
                log::warn!("local connection closed during layout save");
            }
        }
    }

    fn kill_all_sessions(&mut self, cx: &mut Context<Self>) {
        // The active workspace was in use until the window closed, so its idle
        // retention clock starts now; closed/background workspaces keep theirs.
        let active_ws = self.host.active_ws.clone();
        if !active_ws.is_empty() && self.host.workspaces.touch_opened(&active_ws, unix_now_secs()) {
            self.save_workspaces();
        }
        // Every close and quit path passes here; a debounced workspace switch
        // must still reach `workspaces.json`.
        if self.workspace_save_pending {
            self.save_workspaces();
        }
        // Persist server session identities before handles drop and sessions
        // detach, so a normal window close stays re-attachable after restart.
        self.persist_layouts(cx);
        self.cancel_search();
        self.stop_server_events();
        let terminals: Vec<Entity<TerminalPane>> = self.host
            .spaces
            .values()
            .chain(
                self.hosts
                    .values()
                    .flat_map(|slot| slot.state.spaces.values()),
            )
            .flat_map(|space| space.panes.values())
            .filter_map(PaneItem::terminal)
            .cloned()
            .collect();
        for terminal in terminals {
            terminal.update(cx, |terminal, cx| terminal.kill(cx));
        }

        self.host.spaces.clear();
        self.host.remote = None;
        for slot in self.hosts.values_mut() {
            slot.state.kill_sessions();
        }
        // Every space is gone; drop every cached Dock so their panels cannot
        // pin killed terminal/editor entities while the window tears down.
        self.pane_docks.clear();
    }
}

/// How the delete confirmation presents the operation for a workspace.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum DeleteDialogMode {
    /// The backend can move entries to its system trash.
    Trash,
    /// Remote workspace without trash support: no trash, permanent delete only.
    RemotePermanent,
    /// Local workspace without a usable system trash.
    LocalPermanent,
}

impl DeleteDialogMode {
    /// Choose by capability, not just by whether the workspace is remote: a
    /// `Server` backend is remote but offers the host's trash.
    fn from_capabilities(remote: bool, can_recycle: bool) -> Self {
        if can_recycle {
            Self::Trash
        } else if remote {
            Self::RemotePermanent
        } else {
            Self::LocalPermanent
        }
    }

    fn offers_trash(self) -> bool {
        matches!(self, Self::Trash)
    }
}

pub(crate) mod collaboration;
mod chat;
mod review;
pub(crate) mod repository;
mod control;
mod settings;
mod shortcuts;
mod commands;
mod sidebar;
mod tabs;
mod command_palette;
mod overlays;
mod prompt;
mod close_guard;
mod host;
mod ssh_form;
mod recent;
mod palette_path;
mod session_tree;
mod server_actions;
mod theme_picker;
mod workspace_picker;
#[cfg(test)]
mod ssh_acceptance;

pub struct DeckApp {
    collaboration: collaboration::Collaboration,
    /// The active host. Other hosts retain the same state in their slots.
    host: HostState,
    local_host: Option<crate::local_server::LocalHost>,
    local_client: Option<Arc<Client>>,
    local_connecting: bool,
    /// Where this window records its mode for the next launch. Empty disables
    /// the write.
    last_session_path: PathBuf,
    /// Keeps a test window's temporary state directory alive exactly as long
    /// as the window.
    #[cfg(test)]
    test_state_dir: Option<tempfile::TempDir>,
    /// Present even for an offline host. Only empty during removal or handover.
    active_host: Option<HostIdentity>,
    /// Every host that is not the active one, keyed by `HostIdentity::id`.
    hosts: HashMap<String, HostSlot>,
    /// Saved-credential reconnects currently opening. This keeps a rapid
    /// second click from starting another handshake for the same host.
    host_reconnecting: HashSet<String>,
    /// Paint order of all hosts, the active one included.
    host_order: Vec<String>,
    /// Hosts whose workspace rows are folded away in the multi-host sidebar.
    /// Runtime-only: connecting or reconnecting a host expands it again.
    collapsed_hosts: HashSet<String>,
    /// Last connection failure of the active host, for the host row's tooltip.
    active_host_error: Option<String>,
    /// Bumped on every host switch. An async result that would mutate the
    /// flat per-host state compares it and drops itself.
    #[cfg(test)]
    transport_fixture_home: Option<String>,
    host_generation: u64,
    root_focus: FocusHandle,
    tool_panels: Vec<Entity<ToolPanel>>,
    /// Experimental Dock-backed pane areas, keyed by host/workspace/tab.
    pane_docks: HashMap<String, Entity<PaneDockLab>>,
    /// Layout drags keep every terminal's PTY at its previous settled size.
    pty_resize_hold: bool,
    /// Last time the actor's drag-hold timeout was refreshed.
    pty_resize_hold_refreshed: Instant,
    /// The right panel's visible tab. Runtime-only; the panel always opens on
    /// FILES.
    tool_tab: ToolKind,
    tool_width: f32,
    tool_visible: bool,
    /// Stop signal for the active server workspace event task; present only
    /// while the right dock is visible and the active backend is `Server`.
    server_events_stop: Option<async_channel::Sender<()>>,
    /// Invalidates queued server event results after hiding or switching.
    server_events_generation: u64,
    /// Invalidates an older root/expanded-directory reload.
    files_generation: u64,
    /// One status-dot entity per workspace row and per tab, created outside
    /// `Render` so a pulse repaints only the dot.
    workspace_marks: HashMap<String, Entity<StatusMarkView>>,
    tab_marks: HashMap<String, Entity<StatusMarkView>>,
    session_marks: HashMap<String, Entity<StatusMarkView>>,
    /// Runtime-only scope for the session section: active workspace or every
    /// live workspace on this host. 0.1 also resets this to current-only on
    /// launch.
    sessions_show_all: bool,
    /// Current session-section ordering. Default keeps a stable, manually
    /// adjustable order; Priority sorts by indicator precedence.
    session_sort_mode: SessionSortMode,
    sidebar_collapsed: bool,
    sidebar_drop_target: Option<SidebarDropTarget>,
    tabs: tabs::State,
    sidebar_width: f32,
    search_generation: u64,
    /// Cooperative cancellation for the running local walk.
    search_cancel: Option<Cancellation>,
    /// An open name/path prompt.
    prompt: Option<PromptState>,
    _prompt_sub: Option<Subscription>,
    /// The GIT panel's commit-message input; Enter commits.
    commit_message: Entity<InputState>,
    palette: command_palette::State,
    settings: settings::State,
    _shortcut_interceptor: Subscription,
    /// The shell overlay currently shown. Dialogs use gpui-kit's dialog layer;
    /// the command palette is rendered inline so its native `Command` keeps
    /// ownership of the surface instead of being wrapped in another frame.
    shell_overlay: Option<Overlay>,
    workspace_picker: Option<workspace_picker::WorkspacePicker>,
    ssh_form: Option<SshForm>,
    /// Ignore a login result after the form is cancelled.
    ssh_generation: u64,
    /// The SSH account this launch is restoring; `None` after it succeeds,
    /// fails or is cancelled.
    startup_remote: Option<StartupRemote>,
    /// Guards a late automatic-reconnect result after the user cancelled.
    startup_generation: u64,
    /// The reconnect is started from the first paint, once the entity exists.
    startup_started: bool,
    git_generation: u64,
    /// Debounces the Git refresh a workspace switch schedules, so clicking
    /// through workspaces does not queue one `git status` per click.
    workspace_git_ticket: u64,
    /// Debounces the `workspaces.json` write a workspace switch schedules.
    workspace_save_ticket: u64,
    /// A debounced workspace save has not been written yet.
    workspace_save_pending: bool,
    close_guard: close_guard::State,
    /// A deferred pane the user activated while the host was down. It is
    /// activated as soon as the host reconnect succeeds.
    pending_deferred_activation: Option<PendingDeferredActivation>,
    _commit_sub: Subscription,
    _prefs_sub: Subscription,
    _activation_sub: Subscription,
    _app_quit_sub: Subscription,
    /// When the window size was last sampled; the platform is read at a
    /// readable rate instead of once per frame.
    last_window_size_check: Instant,
    /// The windowed size last seen, so an unchanged window writes nothing.
    last_window_size: Option<(f32, f32)>,
    last_window_save: Instant,
    /// Rolling root-render construction cost; its P95 drives the motion gate.
    frame_budget: FrameBudget,
    /// Motion was turned off because the measured P95 missed the budget.
    /// Sticky for the process: a threshold missed once is not re-tested every
    /// window.
    motion_degraded: bool,
}

impl DeckApp {
    pub fn new(window: &mut Window, cx: &mut Context<Self>, session: Option<LastSession>) -> Self {
        let (active, mut hosts) = session.unwrap_or(LastSession::Local).into_hosts();
        let mut app = Self::new_local_shell(window, cx, active == HostIdentity::Local);
        let keep_local = hosts.contains(&HostIdentity::Local);
        hosts.push(active.clone());
        // The local shell is also the fallback if a saved SSH login fails.
        hosts.push(HostIdentity::Local);
        app.host_order.clear();
        for identity in hosts {
            let id = identity.id();
            if app.host_order.contains(&id) {
                continue;
            }
            app.host_order.push(id.clone());
            if let Some(account) = identity.ssh() {
                let state = HostState::load_ssh(account);
                app.hosts.insert(
                    id,
                    HostSlot {
                        identity,
                        connection: HostConnection::Disconnected,
                        error: None,
                        ever_connected: !state.workspaces.is_empty(),
                        state,
                    },
                );
            }
        }
        if let HostIdentity::Ssh(account) = active {
            app.startup_remote = Some(StartupRemote {
                account,
                keep_local,
            });
        }
        app.record_last_session();
        app
    }

    /// A window that adopts one live workspace from another window ("move to
    /// new window"). The shells, editors and backend move with the `Space`;
    /// only their subscriptions are re-created in this window's context.
    #[allow(clippy::too_many_arguments)]
    fn new_handover(
        window: &mut Window,
        cx: &mut Context<Self>,
        workspaces: WorkspaceSet,
        layouts: LayoutStore,
        workspaces_path: PathBuf,
        layouts_path: PathBuf,
        remote: Option<RemoteWindow>,
        hidden: HashSet<String>,
        space: Space,
        space_id: String,
        server_sessions: ServerSessionRegistry,
    ) -> Self {
        let mut host = HostState::from_disk(workspaces, layouts, workspaces_path, layouts_path);
        host.remote = remote;
        let mut app = Self::assemble(window, cx, host);
        app.host.server_sessions = server_sessions;
        // This window lists only the workspace it received; the rest of the
        // shared registry is hidden from its sidebar but stays in its set so
        // the merge never deletes them.
        app.host.hidden_workspaces = hidden;
        app.host.active_ws = space_id.clone();
        app.host.spaces.insert(space_id.clone(), space);
        if !app.is_remote() {
            app.local_host = Some(crate::local_server::LocalHost::for_app(cx));
            app.connect_local_server(&space_id, window, cx);
        }
        if let Some(space) = app.host.spaces.get_mut(&space_id) {
            // An in-flight workspace.open callback belongs to the old window.
            space.backend_connecting = false;
            Self::resubscribe_space(space, &space_id, window, cx);
        }
        // A workspace that was never opened has no tabs; do not hand over an
        // empty window.
        if app
            .current_space()
            .is_none_or(|space| space.layout.tabs.is_empty())
        {
            app.create_terminal_tab(None, window, cx);
        }
        app.reconcile_marks(cx);
        // The moved panes carry their old window's visibility; the new window
        // must recompute it or a hidden pane's session stays frame-paused and
        // the inherited active tab paints blank.
        app.sync_pane_visibility(cx);
        app.init_tool_dock(window, cx);
        app.refresh_tool_panels(cx);
        if app.tool_visible {
            app.restart_file_updates(window, cx);
            app.reload_files(window, cx);
            app.refresh_git(cx);
        }
        app.focus_active_tab(window, cx);
        app.record_last_session();
        app
    }

    fn assemble(window: &mut Window, cx: &mut Context<Self>, host: HostState) -> Self {
        let commit_message =
            cx.new(|cx| InputState::new(window, cx).placeholder(tr("提交信息（Enter 提交）")));
        let commit_sub = cx.subscribe_in(
            &commit_message,
            window,
            |this, _input, event: &InputEvent, window, cx| {
                if matches!(event, InputEvent::PressEnter { .. }) {
                    this.commit_git(false, window, cx);
                }
            },
        );
        let settings = settings::State::new(window, cx);
        let prefs_sub = cx.observe_global::<Prefs>(|this, cx| this.apply_prefs(cx));
        // External edits are noticed when the user returns to the window, not
        // by a watcher; stat is cheap and only the active workspace is read.
        let activation_sub = cx.observe_window_activation(window, |this, window, cx| {
            if window.is_window_active() {
                // Focus is the authoritative "last active window" signal; a
                // restoring window writes nothing until it resolves.
                if this.touch_active_workspace() {
                    this.schedule_workspace_save(cx);
                }
                this.record_last_session();
                this.check_open_editors(window, cx);
            } else if matches!(
                cx.global::<Prefs>().auto_save,
                prefs::AutoSaveMode::OnWindowChange
            ) {
                this.autosave_all_editors(window, cx);
            }
        });
        let app_quit_sub = cx.on_app_quit(|this, cx| {
            this.kill_all_sessions(cx);
            this.finish_local_writes()
        });
        let active_host = Some(
            host.remote
                .as_ref()
                .map(HostIdentity::from_remote)
                .unwrap_or(HostIdentity::Local),
        );
        let host_order: Vec<String> = active_host
            .as_ref()
            .map(|host| vec![host.id()])
            .unwrap_or_default();

        crate::control::register(window.window_handle(), cx);
        let mut app = Self {
            last_session_path: prefs::last_session_path(),
            #[cfg(test)]
            test_state_dir: None,
            active_host,
            hosts: HashMap::new(),
            host_reconnecting: HashSet::new(),
            host_order,
            collapsed_hosts: HashSet::new(),
            active_host_error: None,
            #[cfg(test)]
            transport_fixture_home: None,
            local_host: None,
            local_client: None,
            local_connecting: false,
            host_generation: 0,
            root_focus: cx.focus_handle(),
            collaboration: Default::default(),
            tool_panels: Vec::new(),
            pane_docks: HashMap::new(),
            pty_resize_hold: false,
            pty_resize_hold_refreshed: Instant::now(),
            tool_tab: ToolKind::Files,
            tool_width: host.layouts.tool.width,
            tool_visible: host.layouts.tool.visible,

            server_events_stop: None,
            server_events_generation: 0,
            files_generation: 0,
            workspace_marks: HashMap::new(),
            tab_marks: HashMap::new(),
            session_marks: HashMap::new(),
            sessions_show_all: false,
            session_sort_mode: SessionSortMode::Default,
            sidebar_collapsed: false,
            sidebar_drop_target: None,
            tabs: tabs::State::new(),
            sidebar_width: host.layouts.sidebar.width,
            host,
            search_generation: 0,
            search_cancel: None,
            prompt: None,
            _prompt_sub: None,
            commit_message,
            palette: command_palette::State::default(),
            settings,
            _shortcut_interceptor: shortcuts::subscribe(window, cx),
            shell_overlay: None,
            workspace_picker: None,
            ssh_form: None,
            ssh_generation: 0,
            startup_remote: None,
            startup_generation: 0,
            startup_started: false,
            git_generation: 0,
            workspace_git_ticket: 0,
            workspace_save_ticket: 0,
            workspace_save_pending: false,
            close_guard: close_guard::State::default(),
            pending_deferred_activation: None,
            _commit_sub: commit_sub,
            _prefs_sub: prefs_sub,
            _activation_sub: activation_sub,
            _app_quit_sub: app_quit_sub,
            last_window_size_check: Instant::now(),
            last_window_size: None,
            last_window_save: Instant::now(),
            frame_budget: FrameBudget::default(),
            motion_degraded: false,
        };
        app.install_close_guard(window, cx);
        app.check_for_updates_on_startup(window, cx);
        app
    }

    /// Write this window's workspace changes over a fresh read of the file.
    ///
    /// A second window (including one opened by "move to new window") keeps
    /// its own workspaces and groups because only the difference from
    /// `workspaces_baseline` is applied.
    fn save_workspaces(&mut self) {
        self.workspace_save_pending = false;
        if self.host.workspaces_path.as_os_str().is_empty() {
            return;
        }
        match self.host
            .workspaces
            .save_merging(&self.host.workspaces_path, &self.host.workspaces_baseline)
        {
            Ok(()) => self.host.workspaces_baseline = self.host.workspaces.clone(),
            Err(error) => log::warn!("1.0 workspaces: save failed: {error}"),
        }
    }

    /// Toggle plain terminal sessions in one workspace's sidebar section.
    /// Agent sessions remain visible; the choice is persisted in
    /// `workspaces.json`.
    fn toggle_workspace_terminals(&mut self, id: &str, cx: &mut Context<Self>) {
        let Some(show) = self.host
            .workspaces
            .get(id)
            .map(|workspace| workspace.show_terminals)
        else {
            return;
        };
        if !self.host.workspaces.set_show_terminals(id, !show) {
            return;
        }
        self.save_workspaces();
        cx.notify();
    }

    fn activate_workspace(&mut self, id: &str, window: &mut Window, cx: &mut Context<Self>) {
        // Offline row clicks route through open_workspace_on_host for authentication.
        if id.is_empty() || (self.is_remote() && !self.remote_connected()) {
            return;
        }
        if self.await_tree(id, window, cx) {
            return;
        }
        if !self.host.workspaces.activate(id) {
            return;
        }
        let previous_ws = self.host.active_ws.clone();
        let now = unix_now_secs();
        // The workspace that was active until now was in use, so switching away
        // must not make it look idle since its original opening.
        if !previous_ws.is_empty() && previous_ws != id {
            self.host.workspaces.touch_opened(&previous_ws, now);
        }
        self.host.workspaces.mark_opened(id, now);
        if previous_ws != id
            && let Some(workspace) = self.host.workspaces.get(id).cloned()
        {
            self.remember_recent_workspace(&workspace);
        }
        self.stop_file_updates();
        self.host.active_ws = id.to_string();
        if previous_ws != self.host.active_ws {
            self.cancel_search();
        }
        // Clicking through workspaces must not fsync `workspaces.json` per
        // click; only the workspace the user settles on is written.
        self.schedule_workspace_save(cx);
        self.ensure_space(id, window, cx);
        if self.host.tree.is_some() {
            for pane_id in self.visible_pane_ids() {
                self.restore_deferred_remote_terminal(&pane_id, window, cx);
            }
        }
        let files_unloaded = self
            .current_space()
            .is_some_and(|space| !space.files.children.contains_key(""));
        // A disconnected remote host has no space and must not open a tab; its
        // saved layout is replayed after the reconnect.
        let needs_tab = self
            .current_space()
            .is_none_or(|space| space.layout.tabs.is_empty());
        if needs_tab && (!self.is_remote() || self.remote_connected()) {
            self.create_terminal_tab(None, window, cx);
        }
        // A previous Server handshake may have failed or been dropped while the
        // workspace was in the background; opening it retries the backend.
        if let Some(root) = self
            .current_space()
            .filter(|space| {
                space
                    .backend
                    .as_ref()
                    .is_none_or(|backend| backend.client().is_closed())
            })
            .map(Space::root_display)
        {
            let ws_id = self.host.active_ws.clone();
            self.connect_server_backend(ws_id, root, window, cx);
        }
        // The dock owns all file-system loading. Start listening before the
        // first listing so a write between the snapshot and the watcher
        // registration is still observed.
        if self.tool_visible {
            self.restart_file_updates(window, cx);
        }
        // The watcher only reports changes from this point on, so a tree that
        // was loaded before this workspace went to the background can be stale
        // from the time it was inactive. Re-list the root and loaded expansions
        // after registering the watcher so changes during the switch are still
        // observed.
        if self.tool_visible && (files_unloaded || previous_ws != self.host.active_ws) {
            self.reload_files(window, cx);
        }
        // Visiting a workspace acknowledges every finished turn in it, the way
        // 0.x treats a workspace visit; the visible pane is acknowledged again
        // by the visibility sync below.
        let terminals = self.terminals_in_active_workspace(cx);
        for terminal in terminals {
            terminal.read(cx).mark_seen();
        }
        if self.tool_visible {
            self.schedule_workspace_git_refresh(cx);
        }
        self.reconcile_marks(cx);
        self.sync_pane_visibility(cx);
        self.focus_active_tab(window, cx);
        // Each workspace keeps its own SEARCH box, mode, toggles and rows.
        self.refresh_tool_panels(cx);
        if previous_ws != self.host.active_ws {
            self.start_search(SearchTrigger::Immediate, cx);
        }
        cx.notify();
    }

    /// Explicitly close server sessions that have no live pane handle (for
    /// example a reclaimed persisted session or a removed deferred pane).
    fn close_server_sessions_by_id(&self, ids: Vec<String>) {
        if let Some(client) = self.server_client() {
            Self::close_client_sessions(Some(client), ids);
        } else {
            self.close_server_sessions_on(self.host.remote.as_ref(), ids);
        }
    }

    fn close_client_sessions(client: Option<Arc<Client>>, ids: Vec<String>) {
        if !ids.is_empty()
            && let Some(client) = client
        {
            crate::runtime::runtime().spawn(async move {
                for session_id in ids {
                    if let Err(error) = client.session_close(&session_id).await {
                        log::warn!("closing session {session_id}: {error}");
                    }
                }
            });
        }
    }

    fn close_server_sessions_on(&self, remote: Option<&RemoteWindow>, ids: Vec<String>) {
        if ids.is_empty() {
            return;
        }
        let Some(remote) = remote.cloned() else {
            log::warn!(
                "1.0 remote: no connected host to close {} reclaimed session(s)",
                ids.len()
            );
            return;
        };
        crate::runtime::runtime().spawn(async move {
            match crate::remote_server::connect_server_client(&remote.control, &remote.home).await {
                Ok(client) => {
                    for session_id in ids {
                        match client.session_close(&session_id).await {
                            Ok(_) => {
                                log::info!("1.0 remote: closed reclaimed session {session_id}")
                            }
                            Err(error) => log::warn!(
                                "1.0 remote: closing reclaimed session {session_id} failed: {error}"
                            ),
                        }
                    }
                }
                Err(error) => log::warn!(
                    "1.0 remote: cannot close reclaimed sessions after reconnect: {error:#}"
                ),
            }
        });
    }

    /// Refresh the active workspace's idle-retention timestamp.
    fn touch_active_workspace(&mut self) -> bool {
        if self.host.active_ws.is_empty() {
            return false;
        }
        self.host.workspaces
            .touch_opened(&self.host.active_ws, unix_now_secs())
    }

    /// Persist the active workspace once switching has settled. Any other
    /// save in between already wrote the same state, so a late one is a
    /// harmless rewrite.
    fn schedule_workspace_save(&mut self, cx: &mut Context<Self>) {
        self.workspace_save_ticket = self.workspace_save_ticket.wrapping_add(1);
        self.workspace_save_pending = true;
        let ticket = self.workspace_save_ticket;
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(WORKSPACE_SAVE_DELAY).await;
            let _ = this.update(cx, |this, _cx| {
                if this.workspace_save_ticket == ticket && this.workspace_save_pending {
                    this.save_workspaces();
                }
            });
        })
        .detach();
    }

    /// Refresh Git for the workspace just opened once the user has stopped
    /// switching. The cached status stays visible meanwhile.
    fn schedule_workspace_git_refresh(&mut self, cx: &mut Context<Self>) {
        self.workspace_git_ticket = self.workspace_git_ticket.wrapping_add(1);
        let ticket = self.workspace_git_ticket;
        cx.spawn(async move |this, cx| {
            cx.background_executor()
                .timer(WORKSPACE_GIT_REFRESH_DELAY)
                .await;
            let _ = this.update(cx, |this, cx| {
                if this.workspace_git_ticket == ticket && this.tool_visible {
                    this.refresh_git(cx);
                }
            });
        })
        .detach();
    }

    /// Every terminal pane in the active workspace, across all its tabs.
    fn terminals_in_active_workspace(&self, _cx: &App) -> Vec<Entity<TerminalPane>> {
        self.current_space()
            .map(|space| {
                space
                    .panes
                    .values()
                    .filter_map(PaneItem::terminal)
                    .cloned()
                    .collect()
            })
            .unwrap_or_default()
    }

    fn ensure_space(&mut self, id: &str, window: &mut Window, cx: &mut Context<Self>) {
        if self.host.spaces.contains_key(id) {
            return;
        }
        if self.is_remote() && !self.remote_connected() {
            return;
        }
        let Some(workspace) = self.host.workspaces.get(id) else {
            return;
        };
        if workspace.is_remote() != self.is_remote() {
            return;
        }
        let root = workspace.root_display();
        let mut space = Space::new(
            window,
            cx,
            id.to_owned(),
            self.host.server_sessions.clone(),
            root.clone(),
            self.is_remote(),
        );
        if let Some(stored) = self.host.layouts.workspaces.get(id).cloned() {
            self.restore_space_layout(&mut space, id, stored, window, cx);
        }
        self.host.spaces.insert(id.to_string(), space);
        self.connect_server_backend(id.to_string(), root, window, cx);
    }

    fn remote_backend_failed(
        &mut self,
        id: &str,
        failure: RemoteBackendError,
        cx: &mut Context<Self>,
    ) {
        if let Some(space) = self.host.spaces.get_mut(id) {
            space.backend_connecting = false;
            for pane in pending_remote_terminals(space) {
                pane.update(cx, |pane, cx| failure.show(pane, cx));
            }
            space.remote_backend_error = Some(failure);
            cx.notify();
        }
    }

    /// Resolve the workspace's Server backend and load the FILES root.
    fn connect_server_backend(
        &mut self,
        ws_id: String,
        root: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let remote = self.host.remote.clone();
        if self.is_remote() && !self.remote_connected() {
            return;
        }
        let client = self.server_client();
        if client.is_none() && remote.is_none() {
            self.connect_local_server(&ws_id, window, cx);
            return;
        }
        if client.is_some() && self.host.tree.as_ref().is_some_and(|tree| tree.awaiting(&ws_id)) {
            return;
        }
        let Some(space) = self.host.spaces.get_mut(&ws_id) else {
            return;
        };
        if space.backend_connecting {
            return;
        }
        if let Some(backend) = &space.backend {
            if !backend.client().is_closed() {
                return;
            }
            space.backend = None;
        }
        space.backend_connecting = true;
        space.remote_backend_error = None;
        let bootstrap = client.is_none();
        let host_generation = self.host_generation;
        // Run the RPC on Tokio and share the authenticated host connection.
        let connect_root = root.clone();
        let (tx, rx) = async_channel::bounded(1);
        crate::runtime::runtime().spawn(async move {
            let connected = match client {
                // Read the tree before workspace.open can revive a detached
                // entry from the desktop cache.
                None => remote
                    .expect("SSH bootstrap")
                    .deploy_server()
                    .await
                    .map(RemoteConnection::Deployed)
                    .map_err(|error| format!("{error:#}")),
                Some(client) => ServerFs::open(client, &connect_root)
                    .await
                    .map(RemoteConnection::Opened)
                    .map_err(|error| error.to_string()),
            };
            let _ = tx.send(connected).await;
        });
        cx.spawn_in(window, async move |this, cx| {
            let Ok(connected) = rx.recv().await else {
                return;
            };
            let connected = match connected {
                Ok(result) => result,
                Err(error) => {
                    log::warn!("workspace {root}: Server backend unavailable: {error}");
                    let _ = this.update_in(cx, |this, window, cx| {
                        if this.host_generation != host_generation || !this.host.spaces.contains_key(&ws_id) {
                            return;
                        }
                        let pane_error: SharedString =
                            tr_args("连接失败：{error}", &[("error", error.clone())]).into();
                        let (failure, message) = if bootstrap {
                            (RemoteBackendError::Deployment(pane_error), tr_args(
                                "远程工作区 {root} 的文件服务暂不可用，SSH 终端仍可使用：{error}",
                                &[("root", root), ("error", error)],
                            ))
                        } else {
                            (RemoteBackendError::Workspace(pane_error), tr_args(
                                "无法打开工作区 {root}：{error}",
                                &[("root", root), ("error", error)],
                            ))
                        };
                        this.remote_backend_failed(&ws_id, failure, cx);
                        window.push_notification(Notification::warning(message), cx);
                    });
                    return;
                }
            };
            let _ = this.update_in(cx, |this, window, cx| {
                if this.host_generation != host_generation {
                    return;
                }
                let Some(space) = this.host.spaces.get_mut(&ws_id) else {
                    return;
                };
                space.backend_connecting = false;
                let backend = match connected {
                    RemoteConnection::Opened(fs) => fs,
                    RemoteConnection::Deployed(client) => {
                        if let Some(remote) = this.host.remote.as_mut() {
                            remote.client = Some(client);
                        }
                        let active = this.host.active_ws.clone();
                        if active.is_empty() || !this.await_tree(&active, window, cx) {
                            this.connect_server_backend(ws_id, root, window, cx);
                        }
                        return;
                    }
                };
                let client = backend.client();
                // Dirty editors can outlive either transport. Rebinding keeps
                // the saved etag and undo stack; live backends ignore the call.
                if client.is_local() || space.panes.values().any(|item| item.is_dirty(cx)) {
                    for item in space.panes.values() {
                        if let Some(editor) = item.editor(cx).cloned() {
                            editor.update(cx, |editor, cx| editor.reconnect_backend(backend.clone(), cx));
                        }
                        if let Some(diff) = item.diff() {
                            diff.update(cx, |diff, _| diff.reconnect_backend(backend.clone()));
                        }
                        if let Some(chat) = item.chat() {
                            chat.update(cx, |chat, cx| chat.reconnect_backend(backend.clone(), cx));
                        }
                    }
                }
                space.backend = Some(backend);
                if !this.host.tree.as_ref().is_some_and(|tree| tree.deferred(&ws_id)) {
                    for pane in pending_remote_terminals(space) {
                        pane.update(cx, |pane, cx| pane.attach_server_backend(client.clone(), cx));
                    }
                }
                this.restore_pending_remote_panes(&ws_id, window, cx);
                if this.host.active_ws != ws_id {
                    cx.notify();
                    return;
                }
                if this.settings.open && this.host.active_ws == ws_id {
                    this.refresh_connection_status(cx);
                }
                this.restart_file_updates(window, cx);
                if this.tool_visible {
                    this.reload_files(window, cx);
                    this.refresh_git(cx);
                    this.start_search(SearchTrigger::Immediate, cx);
                } else {
                    this.refresh_tool_panels(cx);
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn restore_pending_remote_panes(
        &mut self,
        ws_id: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let host_generation = self.host_generation;
        let Some(space) = self.host.spaces.get_mut(ws_id) else {
            return;
        };
        let Some(backend) = space.backend.clone() else {
            return;
        };
        let pending = std::mem::take(&mut space.pending_remote_panes);
        let mut persist_now = true;
        for (pane_id, pending) in pending {
            if space.layout.pane_tab(&pane_id).is_none() {
                continue;
            }
            match pending {
                PendingRemotePane::Chat(record) => {
                    Self::install_chat(space, ws_id, pane_id, backend.clone(), record.chat, window, cx);
                }
                PendingRemotePane::Diff(record) => {
                    let diff = if let Some(revision) = record.commit.clone() {
                        cx.new(|cx| DiffPane::new_commit(backend.clone(), revision, window, cx))
                    } else {
                        let path = record.path.clone().unwrap_or_default();
                        let orig_path = record.orig_path.clone();
                        let staged = record.staged.unwrap_or(false);
                        cx.new(|cx| {
                            DiffPane::new(backend.clone(), path, orig_path, staged, window, cx)
                        })
                    };
                    let title = diff.read(cx).title();
                    if let Some(tab_id) = space.layout.pane_tab(&pane_id).map(|tab| tab.id.clone())
                    {
                        space.layout.rename_tab(&tab_id, title.as_ref());
                    }
                    Self::install_diff(space, pane_id, diff, window, cx);
                }
                PendingRemotePane::Comparison(record) => {
                    let left_path = record.orig_path.clone().unwrap_or_default();
                    let right_path = record.path.clone().unwrap_or_default();
                    let diff = cx.new(|cx| {
                        DiffPane::new_comparison(backend.clone(), left_path, right_path, window, cx)
                    });
                    let title = diff.read(cx).title();
                    if let Some(tab_id) = space.layout.pane_tab(&pane_id).map(|tab| tab.id.clone())
                    {
                        space.layout.rename_tab(&tab_id, title.as_ref());
                    }
                    Self::install_diff(space, pane_id, diff, window, cx);
                }
                PendingRemotePane::Editor(record) => {
                    persist_now = false;
                    let path = record.path.clone().unwrap_or_default();
                    let external = record.external;
                    // Keep the record pending until the read settles: another
                    // layout write while the Server read is in flight must still
                    // describe this tab as a file, not a terminal.
                    space
                        .pending_remote_panes
                        .insert(pane_id.clone(), PendingRemotePane::Editor(record));
                    let ws_id = ws_id.to_string();
                    let pane_id_for_task = pane_id.clone();
                    let backend = backend.clone();
                    let path_for_task = path.clone();
                    let (tx, rx) = async_channel::bounded(1);
                    crate::runtime::runtime().spawn(async move {
                        let result = if external {
                            Backend::external_file(backend.client(), &path).await
                        } else {
                            backend
                                .read_file(&path)
                                .resolve()
                                .await
                                .map(|content| (backend, path, content))
                        };
                        let _ = tx.send(result).await;
                    });
                    cx.spawn_in(window, async move |this, cx| {
                        let Ok(mut result) = rx.recv().await else {
                            return;
                        };
                        if let Ok((fs, name, content)) = &mut result {
                            cache_remote_image(fs, name, content).await;
                        }
                        let _ = this.update_in(cx, |this, window, cx| {
                            if this.host_generation != host_generation {
                                return;
                            }
                            let remote = this.host.remote.clone();
                            let registry = this.host.server_sessions.clone();
                            let Some(space) = this.host.spaces.get_mut(&ws_id) else {
                                return;
                            };
                            if space.layout.pane_tab(&pane_id_for_task).is_none() {
                                return;
                            }
                            match result {
                                Ok((fs, name, content)) => {
                                    space.pending_remote_panes.remove(&pane_id_for_task);
                                    let editor = cx.new(|cx| {
                                        if external {
                                            EditorPane::new_external(window, cx, &content, fs, name)
                                        } else {
                                            EditorPane::new(window, cx, &content, fs)
                                        }
                                    });
                                    editor.update(cx, |editor, cx| {
                                        editor.prefetch_remote_markdown_images(cx);
                                    });
                                    let title = editor.read(cx).title();
                                    let pane_id_for_install = pane_id_for_task.clone();
                                    Self::install_editor(
                                        space,
                                        pane_id_for_install,
                                        editor,
                                        window,
                                        cx,
                                    );
                                    if let Some(tab_id) = space
                                        .layout
                                        .tabs
                                        .iter()
                                        .find(|tab| tab.contains(&pane_id_for_task))
                                        .map(|tab| tab.id.clone())
                                    {
                                        space.layout.rename_tab(&tab_id, title.as_ref());
                                    }
                                }
                                Err(error) => {
                                    window.push_notification(
                                        Notification::error(tr_args(
                                            "无法恢复文件 {path}：{error}",
                                            &[
                                                ("path", path_for_task.to_string()),
                                                ("error", error.to_string()),
                                            ],
                                        )),
                                        cx,
                                    );
                                    if let Some(remote) = remote {
                                        let context = remote_pane_context_from(
                                            space, &remote, &registry, &ws_id,
                                        );
                                        space.pending_remote_panes.remove(&pane_id_for_task);
                                        let start = space.remote_root.clone();
                                        Self::install_remote_terminal(
                                            space,
                                            pane_id_for_task,
                                            context,
                                            start,
                                            window,
                                            cx,
                                        );
                                    } else if space
                                        .backend
                                        .as_ref()
                                        .is_some_and(|b| !b.client().is_closed())
                                    {
                                        space.pending_remote_panes.remove(&pane_id_for_task);
                                        Self::install_local_terminal(
                                            space,
                                            pane_id_for_task,
                                            space.root.clone(),
                                            window,
                                            cx,
                                        );
                                    }
                                }
                            }
                            this.sync_pane_visibility(cx);
                            this.persist_layouts(cx);
                            cx.notify();
                        });
                    })
                    .detach();
                }
            }
        }
        self.sync_pane_visibility(cx);
        if persist_now {
            self.persist_layouts(cx);
        }
        cx.notify();
    }

    fn current_space(&self) -> Option<&Space> {
        self.host.spaces.get(&self.host.active_ws)
    }

    fn current_space_mut(&mut self) -> Option<&mut Space> {
        self.host.spaces.get_mut(&self.host.active_ws)
    }

    // -- workspace management --------------------------------------------

    fn begin_rename_pane(
        &mut self,
        pane_id: &str,
        title: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.open_prompt(
            PromptKind::RenamePane {
                pane_id: pane_id.to_string(),
            },
            tr("重命名终端"),
            tr("终端名称"),
            title.to_string(),
            window,
            cx,
        );
        if let Some(prompt) = &self.prompt {
            prompt
                .input
                .update(cx, |state, cx| state.select_all(window, cx));
        }
    }

    fn begin_rename_workspace(&mut self, id: &str, window: &mut Window, cx: &mut Context<Self>) {
        let Some(name) = self.host
            .workspaces
            .get(id)
            .map(|workspace| workspace.name.clone())
        else {
            return;
        };
        self.open_prompt(
            PromptKind::RenameWorkspace { id: id.to_string() },
            tr("重命名工作区"),
            tr("工作区名称"),
            name,
            window,
            cx,
        );
    }

    fn begin_new_group(
        &mut self,
        member: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.open_prompt(
            PromptKind::NewGroup { member },
            tr("新建分组"),
            tr("分组名称"),
            String::new(),
            window,
            cx,
        );
    }

    fn begin_rename_group(&mut self, id: &str, window: &mut Window, cx: &mut Context<Self>) {
        let Some(name) = self.host.workspaces.group(id).map(|group| group.name.clone()) else {
            return;
        };
        self.open_prompt(
            PromptKind::RenameGroup { id: id.to_string() },
            tr("重命名分组"),
            tr("分组名称"),
            name,
            window,
            cx,
        );
    }

    fn dissolve_group(&mut self, id: &str, cx: &mut Context<Self>) {
        if !self.host.workspaces.dissolve_group(id) {
            return;
        }
        self.save_workspaces();
        self.refresh_tool_panels(cx);
        cx.notify();
    }

    fn move_workspace_to_group(&mut self, id: &str, group_id: &str, cx: &mut Context<Self>) {
        if !self.host.workspaces.move_workspace_into_group(id, group_id) {
            return;
        }
        self.save_workspaces();
        self.refresh_tool_panels(cx);
        cx.notify();
    }

    fn move_workspace_out_of_group(&mut self, id: &str, cx: &mut Context<Self>) {
        if !self.host.workspaces.move_workspace_to_top_level(id) {
            return;
        }
        self.save_workspaces();
        self.refresh_tool_panels(cx);
        cx.notify();
    }

    fn open_add_workspace_in_group(
        &mut self,
        group_id: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.open_add_workspace(window, cx);
        if let Some(host) = self.active_host_id()
            && let Some(picker) = &mut self.workspace_picker
        {
            picker.group = Some((host, group_id.to_string()));
        }
    }

    fn request_remove_workspace(&mut self, id: &str, window: &mut Window, cx: &mut Context<Self>) {
        let Some(name) = self.host
            .workspaces
            .get(id)
            .map(|workspace| workspace.name.clone())
        else {
            return;
        };
        // A background workspace keeps its live buffers in `spaces`, so the
        // guard covers every open editor, not only the visible tab.
        if self.host
            .spaces
            .get(id)
            .is_some_and(|space| space.panes.values().any(|pane| pane.is_dirty(cx)))
        {
            window.push_notification(
                Notification::error(tr("工作区还有未保存的更改，请先保存或关闭")),
                cx,
            );
            return;
        }
        if window.has_active_dialog(cx) {
            return;
        }
        let this = cx.entity().downgrade();
        let id_owned = id.to_string();
        window.open_dialog(cx, move |dialog, _window, _cx| {
            let weak = this.clone();
            let id = id_owned.clone();
            dialog
                .title(tr("删除工作区"))
                .w(px(460.0))
                .child(
                    Label::new(tr_args(
                        "删除「{name}」？将终止该工作区的全部会话并删除布局，保留磁盘文件。",
                        &[("name", name.clone())],
                    ))
                    .text_sm(),
                )
                .footer(
                    DialogFooter::new()
                        .child(
                            Button::new("v1-ws-delete-cancel")
                                .label(tr("取消"))
                                .on_click(move |_, window, cx| {
                                    window.close_dialog(cx);
                                }),
                        )
                        .child(
                            Button::new("v1-ws-delete-confirm")
                                .danger()
                                .label(tr("删除"))
                                .on_click(move |_, window, cx| {
                                    window.close_dialog(cx);
                                    let weak = weak.clone();
                                    let id = id.clone();
                                    window.defer(cx, move |window, cx| {
                                        let _ = weak.update(cx, |this, cx| {
                                            this.remove_workspace_now(&id, window, cx);
                                        });
                                    });
                                }),
                        ),
                )
        });
    }

    /// Detach the workspace while preserving its server layout and sessions.
    fn close_workspace(&mut self, id: &str, window: &mut Window, cx: &mut Context<Self>) {
        if self.host.workspaces.get(id).is_none() {
            return;
        }
        if self.host
            .spaces
            .get(id)
            .is_some_and(|space| space.panes.values().any(|pane| pane.is_dirty(cx)))
        {
            window.push_notification(
                Notification::error(tr("工作区还有未保存的更改，请先保存或关闭")),
                cx,
            );
            return;
        }
        let now = unix_now_secs();
        let was_active = self.host.active_ws == id;
        if was_active {
            // The workspace was in use until the moment it was closed.
            self.host.workspaces.mark_opened(id, now);
        }
        self.persist_layouts(cx);
        if let Some(space) = self.host.spaces.remove(id) {
            let terminals: Vec<Entity<TerminalPane>> = space
                .panes
                .values()
                .filter_map(PaneItem::terminal)
                .cloned()
                .collect();
            for terminal in terminals {
                terminal.update(cx, |pane, cx| pane.kill(cx));
            }
        }
        if let Some(tree) = self.host.tree.as_mut() {
            tree.detach(id);
        }
        if let Some(host) = self.active_host_id() {
            self.drop_workspace_pane_docks(&host, id);
        }
        if was_active {
            self.cancel_search();
            self.stop_file_updates();
            self.host.active_ws.clear();
        }
        self.host.workspaces.set_closed(id, true);
        self.save_workspaces();
        if was_active {
            let next = self.host
                .workspaces
                .workspaces()
                .iter()
                .find(|workspace| {
                    workspace.id != id
                        && !workspace.is_closed()
                        && !self.host.hidden_workspaces.contains(&workspace.id)
                })
                .map(|workspace| workspace.id.clone());
            if let Some(next) = next {
                self.activate_workspace(&next, window, cx);
            }
        }
        self.persist_layouts(cx);
        self.refresh_tool_panels(cx);
        self.reconcile_marks(cx);
        self.sync_pane_visibility(cx);
        cx.notify();
    }

    fn remove_workspace_now(&mut self, id: &str, window: &mut Window, cx: &mut Context<Self>) {
        let host_id = self.active_host_id().unwrap_or_else(|| "local".to_string());
        let was_active = self.host.active_ws == id;
        if self.host.workspaces.remove(id).is_none() {
            return;
        }
        if was_active {
            self.cancel_search();
            self.stop_file_updates();
            self.host.active_ws.clear();
        }
        let mut deferred_ids = Vec::new();
        if let Some(space) = self.host.spaces.remove(id) {
            for record in space.deferred_remote_terminals.values() {
                if let Some(identity) = record.server_session.as_ref() {
                    deferred_ids.push(identity.session_id.clone());
                }
            }
            for pending in space.pending_remote_panes.values() {
                if let Some(identity) = pending.record().server_session.as_ref() {
                    deferred_ids.push(identity.session_id.clone());
                }
            }
            let terminals: Vec<Entity<TerminalPane>> = space
                .panes
                .values()
                .filter_map(PaneItem::terminal)
                .cloned()
                .collect();
            for terminal in terminals {
                terminal.update(cx, |pane, cx| {
                    if pane.is_server_session() {
                        pane.close_server_session(cx);
                    }
                    pane.kill(cx);
                });
            }
        }
        self.host.server_sessions.remove_workspace(id);
        if let Some(tree) = self.host.tree.as_mut() {
            tree.delete(id);
        }
        self.close_server_sessions_by_id(deferred_ids);
        self.drop_workspace_pane_docks(&host_id, id);
        self.host.layouts.workspaces.remove(id);
        self.host.removed_layouts.push(id.to_string());
        self.save_workspaces();
        if was_active {
            let next = self.host
                .workspaces
                .workspaces()
                .iter()
                .find(|workspace| {
                    !workspace.is_closed() && !self.host.hidden_workspaces.contains(&workspace.id)
                })
                .map(|workspace| workspace.id.clone());
            if let Some(next) = next {
                self.activate_workspace(&next, window, cx);
            }
        }
        self.persist_layouts(cx);
        self.refresh_tool_panels(cx);
        cx.notify();
    }

    /// Remove a workspace for transfer to another window, stopping any search
    /// that belonged to it before its state leaves this app context.
    fn detach_space_for_handover(&mut self, id: &str) -> Option<Space> {
        let host_id = self.active_host_id().unwrap_or_else(|| "local".to_string());
        if self.host.active_ws == id {
            self.cancel_search();
        }
        let space = self.host.spaces.remove(id)?;
        // The destination window builds its own Dock panels. Keeping this
        // window's cached Dock would pin the transferred pane entities.
        self.drop_workspace_pane_docks(&host_id, id);
        Some(space)
    }

    /// Hand one workspace to a new window without restarting its shells: the
    /// live `Space` entities (and its dirty buffers) move to the new window,
    /// which adopts it as the active workspace.
    fn pop_out_workspace(&mut self, id: &str, window: &mut Window, cx: &mut Context<Self>) {
        if self.is_remote() && !self.remote_connected() {
            return;
        }
        let visible = self.host
            .workspaces
            .workspaces()
            .iter()
            .filter(|workspace| !workspace.is_closed() && !self.host.hidden_workspaces.contains(&workspace.id))
            .count();
        if visible <= 1 {
            window.push_notification(Notification::error(tr("至少保留一个工作区")), cx);
            return;
        }
        self.ensure_space(id, window, cx);
        // Queue the current split and hand the live view to the new window.
        self.persist_layouts(cx);
        let Some(space) = self.detach_space_for_handover(id) else {
            return;
        };
        let mut handed = self.host.workspaces.clone();
        if !handed.activate(id) {
            self.host.spaces.insert(id.to_string(), space);
            return;
        }
        // One shared workspace file: the old window only hides the row and
        // leaves the entry in place, so the new window's first write cannot
        // race with a removal here. The moved window shows just this row.
        let hidden_in_new: HashSet<String> = handed
            .workspaces()
            .iter()
            .filter(|workspace| workspace.id != id)
            .map(|workspace| workspace.id.clone())
            .collect();
        let layouts = self.host.layouts.clone();
        let remote = self.host.remote.clone();
        let workspaces_path = self.host.workspaces_path.clone();
        let layouts_path = self.host.layouts_path.clone();
        let space_id = id.to_string();
        let registry = self.host.server_sessions.clone();
        let options = WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(Bounds::centered(
                None,
                size(
                    px(prefs::DEFAULT_WINDOW_SIZE.0),
                    px(prefs::DEFAULT_WINDOW_SIZE.1),
                ),
                cx,
            ))),
            window_min_size: Some(size(
                px(prefs::MIN_WINDOW_SIZE.0),
                px(prefs::MIN_WINDOW_SIZE.1),
            )),
            ..TitleBar::window_options()
        };
        // Keep the space recoverable if the platform refuses the new window.
        let slot = std::rc::Rc::new(std::cell::RefCell::new(Some(space)));
        let slot_for_window = slot.clone();
        let handle = gpui_kit::open_window(options, cx, move |window, cx| {
            let space = slot_for_window
                .borrow_mut()
                .take()
                .expect("the handover space is moved once");
            cx.new(|cx| {
                DeckApp::new_handover(
                    window,
                    cx,
                    handed,
                    layouts,
                    workspaces_path,
                    layouts_path,
                    remote,
                    hidden_in_new,
                    space,
                    space_id,
                    registry,
                )
            })
        });
        let workspace_id = id.to_string();
        cx.spawn_in(window, async move |this, cx| match handle.await {
            Ok((handle, _)) => {
                let _ = this.update_in(cx, |this, window, cx| {
                    let _ = handle.update(cx, |_, window, _| window.activate_window());
                    this.host.hidden_workspaces.insert(workspace_id.clone());
                    if this.host.active_ws == workspace_id {
                        let next = this.host
                            .workspaces
                            .workspaces()
                            .iter()
                            .find(|workspace| !this.host.hidden_workspaces.contains(&workspace.id))
                            .map(|workspace| workspace.id.clone());
                        if let Some(next) = next {
                            this.activate_workspace(&next, window, cx);
                        }
                    }
                    this.persist_layouts(cx);
                    this.refresh_tool_panels(cx);
                    cx.notify();
                });
            }
            Err(_error) => {
                let _ = this.update_in(cx, |this, window, cx| {
                    if let Some(space) = slot.borrow_mut().take() {
                        this.host.spaces.insert(workspace_id, space);
                    }
                    window.push_notification(
                        Notification::error(tr("无法打开新窗口，工作区保留在当前窗口")),
                        cx,
                    );
                });
            }
        })
        .detach();
    }

    /// Re-create the per-entity subscriptions a moved `Space` used to have in
    /// the old window's context. The entities themselves are untouched.
    fn resubscribe_space(
        space: &mut Space,
        _ws_id: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let search_input = space.search_input.clone();
        space._search_sub = subscribe_search_input(&search_input, window, cx);
        let terminals: Vec<(String, Entity<TerminalPane>)> = space
            .panes
            .iter()
            .filter_map(|(pane_id, pane)| {
                pane.terminal()
                    .map(|terminal| (pane_id.clone(), terminal.clone()))
            })
            .collect();
        for (pane_id, terminal) in terminals {
            Self::add_terminal_item(space, pane_id, terminal, window, cx);
        }
        for pane in space.panes.values_mut() {
            if let PaneKind::Chat(chat) = &pane.kind {
                pane._sub = Some(Self::chat_subscription(chat, window, cx));
            }
        }
        let editors: Vec<(String, Entity<EditorPane>)> = space
            .panes
            .iter()
            .filter(|(_, pane)| pane.diff().is_none())
            .filter_map(|(pane_id, pane)| {
                pane.editor(cx)
                    .map(|editor| (pane_id.clone(), editor.clone()))
            })
            .collect();
        for (pane_id, editor) in editors {
            Self::install_editor(space, pane_id, editor, window, cx);
        }
        let diffs: Vec<(String, Entity<DiffPane>)> = space
            .panes
            .iter()
            .filter_map(|(pane_id, pane)| pane.diff().map(|diff| (pane_id.clone(), diff.clone())))
            .collect();
        for (pane_id, diff) in diffs {
            Self::install_diff(space, pane_id, diff, window, cx);
        }
    }

    fn fresh_id(&self, prefix: char) -> String {
        let mut serial = LAYOUT_ID_COUNTER.fetch_add(1, Ordering::Relaxed);
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_millis();
        loop {
            let id = format!("{prefix}{now:x}_{serial:x}");
            let occupied = self.host.spaces.values().any(|space| {
                space.layout.tabs.iter().any(|tab| {
                    tab.id == id
                        || tab.contains(&id)
                        || tab.split_ids().into_iter().any(|split| split == id)
                })
            });
            if !occupied {
                return id;
            }
            serial = LAYOUT_ID_COUNTER.fetch_add(1, Ordering::Relaxed);
        }
    }

    fn install_local_terminal(
        space: &mut Space,
        pane_id: String,
        cwd: PathBuf,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Entity<TerminalPane> {
        let line_timestamps = cx.global::<Prefs>().default_terminal_line_timestamps;
        Self::install_local_terminal_with_line_timestamps(
            space,
            pane_id,
            cwd,
            line_timestamps,
            window,
            cx,
        )
    }

    fn install_local_terminal_with_line_timestamps(
        space: &mut Space,
        pane_id: String,
        cwd: PathBuf,
        line_timestamps: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Entity<TerminalPane> {
        let palette = terminal_palette(cx);
        let font_size = px(prefs::terminal_size(cx));
        let pane_for_terminal = pane_id.clone();
        let pane = cx.new(|cx| {
            TerminalPane::new_local(
                cx,
                space.scope(&pane_for_terminal),
                space
                    .backend
                    .as_ref()
                    .map(Backend::client)
                    .filter(|c| !c.is_closed()),
                pane_for_terminal,
                cwd,
                font_size,
                palette,
                line_timestamps,
            )
        });
        Self::add_terminal_item(space, pane_id, pane.clone(), window, cx);
        pane
    }

    /// Create a projected session once the workspace backend is ready.
    fn install_remote_terminal(
        space: &mut Space,
        pane_id: String,
        context: RemotePaneContext,
        start_dir: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Entity<TerminalPane> {
        let line_timestamps = cx.global::<Prefs>().default_terminal_line_timestamps;
        Self::install_remote_terminal_with_line_timestamps(
            space,
            pane_id,
            context,
            start_dir,
            line_timestamps,
            window,
            cx,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn install_remote_terminal_with_line_timestamps(
        space: &mut Space,
        pane_id: String,
        context: RemotePaneContext,
        start_dir: Option<String>,
        line_timestamps: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Entity<TerminalPane> {
        let palette = terminal_palette(cx);
        let font_size = px(prefs::terminal_size(cx));
        let scope = context.scope(&pane_id);
        let RemotePaneContext {
            config,
            control,
            home,
            backend,
            ..
        } = context;
        let is_pending = matches!(backend, RemotePaneBackend::Pending);
        let backend_error = space.remote_backend_error.clone();
        let pane_for_terminal = pane_id.clone();
        let pane = cx.new(|cx| match backend {
            RemotePaneBackend::Server(client) => TerminalPane::new_server(
                cx,
                pane_for_terminal,
                config,
                control,
                start_dir,
                home,
                client,
                Some(scope),
                font_size,
                palette,
                line_timestamps,
            ),
            RemotePaneBackend::Pending => TerminalPane::new_remote_pending(
                cx,
                pane_for_terminal,
                config,
                control,
                start_dir,
                home,
                Some(scope),
                font_size,
                palette,
                line_timestamps,
            ),
        });
        Self::add_terminal_item(space, pane_id, pane.clone(), window, cx);
        if is_pending && let Some(error) = backend_error {
            pane.update(cx, |pane, cx| error.show(pane, cx));
        }
        pane
    }

    fn is_current_terminal(&self, id: &str, pane: &Entity<TerminalPane>) -> bool {
        self.current_space()
            .and_then(|space| space.panes.get(id))
            .and_then(PaneItem::terminal)
            == Some(pane)
    }

    /// Pane ids repeat across hosts and workspaces. Check the actual emitter
    /// when GPUI runs the action, after any queued host or workspace change.
    fn defer_terminal_action(
        id: &str,
        pane: &Entity<TerminalPane>,
        window: &mut Window,
        cx: &mut Context<Self>,
        action: impl FnOnce(&mut Self, &str, &mut Window, &mut Context<Self>) + 'static,
    ) {
        let id = id.to_owned();
        let pane = pane.clone();
        cx.defer_in(window, move |this, window, cx| {
            if this.is_current_terminal(&id, &pane) {
                action(this, &id, window, cx);
            }
        });
    }

    fn add_terminal_item(
        space: &mut Space,
        pane_id: String,
        pane: Entity<TerminalPane>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let pane_for_activation = pane_id.clone();
        let sub = cx.subscribe_in(
            &pane,
            window,
            move |this, pane, event: &PaneEvent, window, cx| match event {
                PaneEvent::Changed => cx.notify(),
                PaneEvent::Zoom(step) => {
                    let step = *step as f32;
                    cx.defer_in(window, move |this, _window, cx| {
                        this.zoom_terminal(step, cx);
                    });
                }
                PaneEvent::Activated => Self::defer_terminal_action(
                    &pane_for_activation,
                    pane,
                    window,
                    cx,
                    |this, pane_id, window, cx| {
                        let tab_id = this
                            .current_space()
                            .and_then(|space| space.layout.pane_tab(pane_id))
                            .map(|tab| tab.id.clone());
                        if let Some(tab_id) = tab_id {
                            this.activate_pane(&tab_id, pane_id, window, cx);
                        }
                    },
                ),
                PaneEvent::Connected => Self::defer_terminal_action(
                    &pane_for_activation,
                    pane,
                    window,
                    cx,
                    Self::focus_connected_terminal,
                ),
                PaneEvent::ReconnectRequested => Self::defer_terminal_action(
                    &pane_for_activation,
                    pane,
                    window,
                    cx,
                    |this, pane_id, window, cx| {
                        let tab_id = this
                            .current_space()
                            .and_then(|space| space.layout.pane_tab(pane_id))
                            .map(|tab| tab.id.clone());
                        if let (Some(host_id), Some(tab_id)) = (this.active_host_id(), tab_id) {
                            this.request_deferred_activation(
                                host_id,
                                this.host.active_ws.clone(),
                                &tab_id,
                                pane_id,
                                window,
                                cx,
                            );
                        }
                    },
                ),
                PaneEvent::BackendRetryRequested => Self::defer_terminal_action(
                    &pane_for_activation,
                    pane,
                    window,
                    cx,
                    |this, pane_id, window, cx| {
                        let workspace_id = this.host.active_ws.clone();
                        let Some(root) = this
                            .current_space()
                            .filter(|space| space.layout.pane_tab(pane_id).is_some())
                            .map(Space::root_display)
                        else {
                            return;
                        };
                        if let Some(space) = this.host.spaces.get_mut(&workspace_id) {
                            space.backend_connecting = false;
                            space.remote_backend_error = None;
                        }
                        if !this.await_tree(&workspace_id, window, cx) {
                            this.connect_server_backend(workspace_id, root, window, cx);
                        }
                    },
                ),
                PaneEvent::ServerSessionChanged => {
                    cx.defer_in(window, |this, _window, cx| {
                        this.persist_layouts(cx);
                    });
                }
                // A turn finished somewhere the user is not looking. A
                // visible pane is acknowledged by the visibility sync and by
                // the pane itself, so it never notifies.
                PaneEvent::Finished { agent } => {
                    // Notify only when the result is not in front of the
                    // user: a background tab, a hidden workspace or an
                    // inactive window.
                    let looking = this.is_current_terminal(&pane_for_activation, pane)
                        && this.pane_is_visible(&pane_for_activation)
                        && window.is_window_active();
                    if !looking && cx.global::<Prefs>().agent_notifications {
                        window.push_notification(
                            Notification::info(tr_args(
                                "{agent} 已完成",
                                &[("agent", agent.to_string())],
                            )),
                            cx,
                        );
                    }
                    cx.notify();
                }
            },
        );
        space.panes.insert(
            pane_id,
            PaneItem {
                kind: PaneKind::Terminal(pane),
                _sub: Some(sub),
            },
        );
    }

    fn install_editor(
        space: &mut Space,
        pane_id: String,
        editor: Entity<EditorPane>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let sub = Self::editor_subscription(&editor, window, cx);
        space.panes.insert(
            pane_id,
            PaneItem {
                kind: PaneKind::Editor(editor),
                _sub: Some(sub),
            },
        );
    }

    fn editor_subscription(editor: &Entity<EditorPane>, window: &mut Window, cx: &mut Context<Self>) -> Subscription {
        cx.subscribe_in(
            editor,
            window,
            |this, editor, event: &EditorEvent, window, cx| {
                match event {
                    EditorEvent::Saved => {
                        this.refresh_git(cx);
                        // The close dialog asked for this save; the tab closes
                        // only now that the write actually landed.
                        if this.close_guard.finish_save(editor) {
                            if editor.read(cx).is_dirty() {
                                cx.notify();
                                return;
                            }
                            let editor = editor.clone();
                            cx.defer_in(window, move |this, window, cx| {
                                if !editor.read(cx).is_dirty() {
                                    this.close_editor_tab(&editor, window, cx);
                                }
                            });
                        }
                    }
                    EditorEvent::SaveFailed => {
                        this.close_guard.finish_save(editor);
                    }
                    EditorEvent::Changed | EditorEvent::Reloaded => {}
                }
                cx.notify();
            },
        )
    }

    fn install_diff(
        space: &mut Space,
        pane_id: String,
        diff: Entity<DiffPane>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(editor) = diff.read(cx).editor().cloned() {
            let sub = Self::editor_subscription(&editor, window, cx);
            diff.update(cx, |pane, _| pane.set_editor_subscription(sub));
        }
        let sub = cx.subscribe_in(&diff, window, Self::on_diff_event);
        space.panes.insert(
            pane_id,
            PaneItem {
                kind: PaneKind::Diff(diff),
                _sub: Some(sub),
            },
        );
    }

    fn restore_space_layout(
        &mut self,
        space: &mut Space,
        workspace_id: &str,
        stored: WorkspaceLayout,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        space.layout = stored.layout;
        let leaf_ids: Vec<String> = space
            .layout
            .tabs
            .iter()
            .flat_map(|tab| tab.leaves().into_iter().map(str::to_string))
            .collect();
        let remote = self.host.remote.as_ref().map(|remote| {
            remote_pane_context_from(space, remote, &self.host.server_sessions, workspace_id)
        });
        for pane_id in leaf_ids {
            let record = stored
                .panes
                .get(&pane_id)
                .cloned()
                .unwrap_or_else(|| PaneRecord::terminal(tr("终端"), space.root_display()));
            if let Some(context) = remote.as_ref()
                && record.kind == PersistedPaneKind::Terminal
                && let Some(identity) = record.server_session.as_ref()
            {
                context.scope(&pane_id).seed(identity);
            }
            if should_defer_remote_terminal(remote.is_some(), &record) {
                space.deferred_remote_terminals.insert(pane_id, record);
                continue;
            }
            master_record_restore(space, workspace_id, &pane_id, record, remote.clone(), window, cx);
        }
        // Older 1.0 builds stored the shell name as the tab title. Treat a
        // single terminal whose saved title still equals that shell name as
        // unrenamed and migrate it to the 0.x numeric default. User names and
        // file tabs are left untouched.
        let legacy_shell_tabs: Vec<String> = space
            .layout
            .tabs
            .iter()
            .filter_map(|tab| {
                let leaves = tab.leaves();
                let [pane_id] = leaves.as_slice() else {
                    return None;
                };
                let shell_title = space
                    .panes
                    .get(*pane_id)
                    .and_then(PaneItem::terminal)?
                    .read(cx)
                    .title();
                (tab.title == shell_title).then(|| tab.id.clone())
            })
            .collect();
        for tab_id in legacy_shell_tabs {
            let title = next_numbered_title(space.layout.tabs.iter().map(|tab| tab.title.as_str()));
            space.layout.rename_tab(&tab_id, title);
        }
        // The layout deserializer already normalized ids and active fields.
        // A missing editor file falls back to a terminal so the saved split
        // remains usable instead of becoming a hole.
        if space.layout.tabs.iter().all(|tab| {
            tab.leaves().iter().all(|pane_id| {
                !space.panes.contains_key(*pane_id)
                    && !space.pending_remote_panes.contains_key(*pane_id)
                    && !space.deferred_remote_terminals.contains_key(*pane_id)
            })
        }) {
            space.layout = Layout::new();
            let pane_id = self.fresh_id('p');
            if let Some(context) = remote {
                let start = space.remote_root.clone();
                Self::install_remote_terminal(space, pane_id.clone(), context, start, window, cx);
            } else {
                let cwd = space.root.clone();
                Self::install_local_terminal(space, pane_id.clone(), cwd, window, cx);
            }
            let title = next_numbered_title(space.layout.tabs.iter().map(|tab| tab.title.as_str()));
            space
                .layout
                .add_tab(TabLayout::new(self.fresh_id('t'), title, pane_id));
        }
    }

    fn persist_layouts(&mut self, cx: &App) {
        // A window that just handed its host to another window has no paths
        // until the next host is installed.
        if self.host.layouts_path.as_os_str().is_empty() {
            return;
        }
        let mut workspaces = std::collections::BTreeMap::new();
        for (id, space) in &self.host.spaces {
            let layout = persisted_layout_without_preview_tabs(&space.layout, |tab_id| {
                space.is_preview_tab(tab_id)
            });
            let mut panes = std::collections::BTreeMap::new();
            for tab in &layout.tabs {
                for pane_id in tab.leaves() {
                    let record = if let Some(pane) = space.panes.get(pane_id) {
                        match &pane.kind {
                            PaneKind::Chat(chat) => {
                                let chat=chat.read(cx);
                                PaneRecord::chat(chat.title().to_string(),chat.record())
                            }
                            PaneKind::Terminal(terminal) => {
                                let terminal = terminal.read(cx);
                                let mut record = PaneRecord::terminal(
                                    terminal.title().to_string(),
                                    terminal.cwd_display(),
                                )
                                .with_line_timestamps(terminal.line_timestamps());
                                if let Some((session_id, label)) =
                                    terminal.server_session_identity()
                                {
                                    record.set_server_session(session_id, label);
                                }
                                record
                            }
                            PaneKind::Editor(editor) => {
                                let editor = editor.read(cx);
                                if editor.is_external() {
                                    PaneRecord::external_editor(
                                        editor.title().to_string(),
                                        editor.path().to_string(),
                                    )
                                } else {
                                    PaneRecord::editor(
                                        editor.title().to_string(),
                                        editor.path().to_string(),
                                    )
                                }
                            }
                            PaneKind::Diff(diff) => {
                                let diff = diff.read(cx);
                                if let Some(revision) = diff.commit_hash() {
                                    PaneRecord::commit(diff.title().to_string(), revision)
                                } else if let Some((left, right)) = diff.comparison() {
                                    PaneRecord::comparison(diff.title().to_string(), left, right)
                                } else {
                                    PaneRecord::diff(
                                        diff.title().to_string(),
                                        diff.path(),
                                        diff.staged(),
                                        diff.orig_path().map(str::to_string),
                                    )
                                }
                            }
                        }
                    } else if let Some(pending) = space.pending_remote_panes.get(pane_id) {
                        pending.record().clone()
                    } else if let Some(record) = space.deferred_remote_terminals.get(pane_id) {
                        record.clone()
                    } else {
                        continue;
                    };
                    panes.insert(pane_id.to_string(), record);
                }
            }
            workspaces.insert(id.clone(), WorkspaceLayout { layout, panes });
        }
        if let Some(tree) = self.host.tree.as_mut() {
            for (id, layout) in &workspaces {
                tree.save(id, layout);
            }
        }
        self.host.layouts.update_open_workspaces(workspaces.clone());
        self.host.layouts.sidebar.width = self.sidebar_width;
        self.host.layouts.tool.width = self.tool_width;
        self.host.layouts.tool.visible = self.tool_visible;
        if !self.is_remote() {
            let ui = LayoutStore {
                sidebar: self.host.layouts.sidebar.clone(),
                tool: self.host.layouts.tool.clone(),
                ..Default::default()
            };
            if let Err(error) = ui.save(&self.host.layouts_path) {
                log::warn!("saving local dock preferences: {error}");
            }
            self.host.removed_layouts.clear();
            return;
        }
        match self.host
            .layouts
            .save_merged(&self.host.layouts_path, &workspaces, &self.host.removed_layouts)
        {
            Ok(()) => self.host.removed_layouts.clear(),
            Err(error) => log::warn!("1.0 layouts: save failed: {error}"),
        }
    }

    fn split_active(
        &mut self,
        direction: SplitDirection,
        new_first: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some((tab_id, pane_id)) = self.current_space().and_then(|space| {
            let tab = space.active_tab()?;
            Some((tab.id.clone(), tab.active_pane.clone()?))
        }) else {
            return;
        };
        self.split_pane(&tab_id, &pane_id, direction, new_first, window, cx);
    }

    fn split_pane(
        &mut self,
        tab_id: &str,
        pane_id: &str,
        direction: SplitDirection,
        new_first: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(cwd) = self
            .current_space()
            .and_then(|space| {
                let pane=space.panes.get(pane_id)?;
                pane.terminal().map(|terminal|terminal.read(cx).cwd_display())
                    .or_else(||pane.chat().map(|_|space.root_display()))
            })
        else {
            return;
        };
        let remote = self.host.remote.clone();
        let registry = self.host.server_sessions.clone();
        let workspace_id = self.host.active_ws.clone();
        let pane = self.fresh_id('p');
        let split = self.fresh_id('s');
        let Some(space) = self.current_space_mut() else {
            return;
        };
        if let Some(remote) = remote {
            let context = remote_pane_context_from(space, &remote, &registry, &workspace_id);
            let start = cwd
                .starts_with('/')
                .then_some(cwd)
                .or_else(|| space.remote_root.clone());
            Self::install_remote_terminal(space, pane.clone(), context, start, window, cx);
        } else {
            Self::install_local_terminal(space, pane.clone(), PathBuf::from(cwd), window, cx);
        }
        if !space
            .layout
            .split_pane(tab_id, pane_id, direction, split, pane.clone(), 0.5)
        {
            if let Some(PaneItem {
                kind: PaneKind::Terminal(terminal),
                ..
            }) = space.panes.remove(&pane)
            {
                terminal.update(cx, |terminal, cx| {
                    if terminal.is_server_session() {
                        terminal.close_server_session(cx);
                    }
                    terminal.kill(cx);
                });
            }
            registry.remove(&ServerSessionKey {
                workspace_id,
                pane_id: pane,
            });
            return;
        }
        if new_first {
            space.layout.swap_panes(tab_id, pane_id, &pane);
        }
        space.layout.set_active_pane(tab_id, &pane);
        self.focus_active_tab(window, cx);
        self.reconcile_marks(cx);
        self.sync_pane_visibility(cx);
        self.persist_layouts(cx);
        cx.notify();
    }

    fn drop_pane_dock(&mut self, host_id: &str, workspace_id: &str, tab_id: &str) {
        self.pane_docks
            .remove(&pane_dock_key(host_id, workspace_id, tab_id));
    }

    fn drop_workspace_pane_docks(&mut self, host_id: &str, workspace_id: &str) {
        let prefix = format!("{host_id}:{workspace_id}:");
        self.pane_docks.retain(|key, _| !key.starts_with(&prefix));
    }

    fn drop_host_pane_docks(&mut self, host_id: &str) {
        let prefix = format!("{host_id}:");
        self.pane_docks.retain(|key, _| !key.starts_with(&prefix));
    }

    /// A cached tab/workspace Dock can still be zoomed while it is not the
    /// active tab being painted. Clear that state before activating a different
    /// session pane; clicking the zoomed pane itself keeps the zoom.
    fn clear_pane_dock_zoom(
        &mut self,
        workspace_id: &str,
        tab_id: &str,
        pane_id: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let host_id = self.active_host_id().unwrap_or_else(|| "local".to_string());
        let key = pane_dock_key(&host_id, workspace_id, tab_id);
        if let Some(area) = self.pane_docks.get(&key).cloned() {
            area.update(cx, |area, cx| {
                area.clear_zoom_unless_pane(pane_id, window, cx);
            });
        }
    }

    fn activate_session_pane(
        &mut self,
        workspace_id: &str,
        tab_id: &str,
        pane_id: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.clear_pane_dock_zoom(workspace_id, tab_id, pane_id, window, cx);
        if self.host.active_ws != workspace_id {
            self.activate_workspace(workspace_id, window, cx);
        }
        self.activate_pane(tab_id, pane_id, window, cx);
    }

    fn activate_pane(
        &mut self,
        tab_id: &str,
        pane_id: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let host_id = self.active_host_id();
        let workspace_id = self.host.active_ws.clone();
        self.restore_deferred_remote_terminal(pane_id, window, cx);
        let still_deferred = self.host
            .spaces
            .get(&workspace_id)
            .is_some_and(|space| space.deferred_remote_terminals.contains_key(pane_id));
        let Some(space) = self.current_space_mut() else {
            return;
        };
        if !space.layout.activate_tab(tab_id) || !space.layout.set_active_pane(tab_id, pane_id) {
            return;
        }
        if let Some(editor) = space.panes.get(pane_id).and_then(|pane| pane.editor(cx)).cloned() {
            editor.update(cx, |pane, cx| pane.check_external(window, cx));
        }
        self.focus_active_tab(window, cx);
        self.sync_pane_visibility(cx);
        self.persist_layouts(cx);
        cx.notify();
        if still_deferred
            && !self.remote_connected()
            && let Some(host_id) = host_id
        {
            self.request_deferred_activation(host_id, workspace_id, tab_id, pane_id, window, cx);
        }
    }

    fn restore_deferred_remote_terminal(
        &mut self,
        pane_id: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(remote) = self.host
            .remote
            .as_ref()
            .filter(|remote| remote.control.is_connected_now())
            .cloned()
        else {
            // Keep the deferred record while the host is down so a later
            // reconnect can still activate it; never bind it to a dead pool.
            return false;
        };
        let registry = self.host.server_sessions.clone();
        let workspace_id = self.host.active_ws.clone();
        let Some(space) = self.host.spaces.get_mut(&workspace_id) else {
            return false;
        };
        if space.panes.contains_key(pane_id) {
            return false;
        }
        let Some(record) = take_deferred_remote_terminal(
            &mut space.deferred_remote_terminals,
            &space.layout,
            pane_id,
        ) else {
            return false;
        };
        let context = remote_pane_context_from(space, &remote, &registry, &workspace_id);
        master_record_restore(space, &workspace_id, pane_id, record, Some(context), window, cx);
        self.reconcile_marks(cx);
        self.persist_layouts(cx);
        cx.notify();
        true
    }

    /// Drop a FILES row on a terminal: hand the row's absolute path to that
    /// shell. The file itself is never moved or copied; quoting follows the
    /// target pane, so an SSH pane gets POSIX quoting.
    fn insert_dropped_paths(
        &mut self,
        tab_id: &str,
        pane_id: &str,
        drag: &FileDrag,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if drag.paths.is_empty() || drag.paths.iter().all(|path| path.is_empty()) {
            return;
        }
        let terminal = self
            .current_space()
            .and_then(|space| space.panes.get(pane_id))
            .and_then(|pane| pane.terminal().cloned());
        let Some(terminal) = terminal else {
            return;
        };
        let remote_pane = terminal.read(cx).is_remote();
        // A local path typed into a remote shell (or the reverse) points at a
        // file that does not exist on the other side.
        if drag.remote != remote_pane {
            window.push_notification(
                Notification::error(tr("本地路径只能拖入本地终端，远程路径只能拖入远程终端")),
                cx,
            );
            return;
        }
        let Some(root) = self.host
            .workspaces
            .get(&drag.ws)
            .map(|workspace| workspace.root_display())
        else {
            return;
        };
        let line = dropped_path_line(&drag.paths, &root, drag.remote, shell_kind_for(remote_pane));
        if line.is_empty() {
            return;
        }
        self.activate_pane(tab_id, pane_id, window, cx);
        terminal.update(cx, |pane, _| pane.write_text(&line));
    }

    fn focus_next_pane(&mut self, forward: bool, window: &mut Window, cx: &mut Context<Self>) {
        let Some(space) = self.current_space() else {
            return;
        };
        let Some(tab) = space.active_tab() else {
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

    /// A remote terminal finished connecting. Move keyboard focus into its
    /// view only if it is still the active pane and the user has not moved
    /// focus to another control since asking to connect.
    fn focus_connected_terminal(
        &mut self,
        pane_id: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.any_overlay_open() || window.has_active_dialog(cx) {
            return;
        }
        if self.current_space().and_then(Space::active_pane_id) != Some(pane_id) {
            return;
        }
        let Some(terminal) = self
            .current_space()
            .and_then(|space| space.panes.get(pane_id))
            .and_then(PaneItem::terminal)
            .cloned()
        else {
            return;
        };
        terminal.update(cx, |pane, cx| {
            if pane.take_connect_focus(window, cx) {
                pane.grab_focus(window, cx);
            }
        });
    }

    /// Give focus to the active control: the terminal, the editor, or the
    /// shell itself when no tab is open.
    fn focus_active_tab(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(pane) = self.current_space().and_then(Space::active_pane) else {
            self.root_focus.focus(window, cx);
            return;
        };
        match &pane.kind {
            PaneKind::Chat(chat) => chat.update(cx,|chat,cx|chat.focus(window,cx)),
            PaneKind::Terminal(terminal) => {
                terminal.update(cx, |pane, cx| pane.grab_focus(window, cx));
            }
            PaneKind::Editor(editor) => editor.update(cx, |pane, cx| pane.focus(window, cx)),
            // The kit viewer owns the keyboard: focus it so its native
            // scroll/selection/copy keys work. Without a viewer (loading or
            // error) the shell keeps the root focus.
            PaneKind::Diff(diff) => {
                if !diff.update(cx, |pane, cx| pane.focus(window, cx)) {
                    self.root_focus.focus(window, cx);
                }
            }
        }
    }

    /// Pin the active preview tab, then save it when it is an editor. Returns
    /// whether the file was written.
    fn save_active_editor(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let Some((tab_id, editor)) = self.current_space().and_then(|space| {
            let tab = space.active_tab()?;
            Some((tab.id.clone(), space.active_pane()?.editor(cx).cloned()))
        }) else {
            return false;
        };
        let was_preview = self
            .current_space()
            .is_some_and(|space| space.is_preview_tab(&tab_id));
        if let Some(space) = self.current_space_mut() {
            space.clear_preview_tab(&tab_id);
        }
        // Preview tabs are not written to layouts.json until pinned; persist
        // now so the newly pinned file or diff tab survives a restart.
        if was_preview {
            self.persist_layouts(cx);
        }
        let Some(editor) = editor else {
            return false;
        };
        editor.update(cx, |pane, cx| pane.save(window, cx, false)) == SaveOutcome::Saved
    }

    /// `stat` every editor tab in the active workspace after the window
    /// becomes active again.
    fn check_open_editors(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let editors: Vec<Entity<EditorPane>> = self
            .current_space()
            .map(|space| {
                space
                    .panes
                    .values()
                    .filter_map(|pane| pane.editor(cx))
                    .cloned()
                    .collect()
            })
            .unwrap_or_default();
        for editor in editors {
            editor.update(cx, |pane, cx| pane.check_external(window, cx));
        }
    }

    fn autosave_all_editors(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let editors: Vec<Entity<EditorPane>> = self.host
            .spaces
            .values()
            .flat_map(|space| space.panes.values())
            .filter_map(|pane| pane.editor(cx))
            .cloned()
            .collect();
        for editor in editors {
            editor.update(cx, |pane, cx| {
                pane.autosave_if_needed(window, cx);
            });
        }
    }

    // -- FILES -----------------------------------------------------------

    /// Invalidate UI work already queued by the previous subscription.
    fn stop_file_updates(&mut self) {
        self.files_generation = self.files_generation.wrapping_add(1);
        self.stop_server_events();
    }

    fn restart_file_updates(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.stop_file_updates();
        if self.tool_visible {
            self.start_server_events(window, cx);
        }
    }

    fn stop_server_events(&mut self) {
        if let Some(stop) = self.server_events_stop.take() {
            let _ = stop.try_send(());
        }
        self.server_events_generation = self.server_events_generation.wrapping_add(1);
    }

    fn clear_server_events_state(&mut self, guard: &ServerEventGuard) {
        if self.server_events_generation == guard.task_generation {
            self.server_events_stop = None;
            self.server_events_generation = self.server_events_generation.wrapping_add(1);
        }
    }

    fn server_events_are_current(&self, guard: &ServerEventGuard) -> bool {
        guard_is_current(
            self.tool_visible,
            self.host_generation,
            &self.host.active_ws,
            self.server_events_generation,
            guard,
        )
    }

    /// Subscribe the active server workspace to files, Git and lag events.
    /// The task reloads snapshots once the subscription is in place, so a
    /// change between the initial listing and `events.subscribe` cannot be
    /// missed.
    fn start_server_events(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(server) = self.current_server_backend() else {
            return;
        };
        self.server_events_generation = self.server_events_generation.wrapping_add(1);
        let guard = ServerEventGuard {
            workspace_id: self.host.active_ws.clone(),
            host_generation: self.host_generation,
            task_generation: self.server_events_generation,
        };
        let (stop_tx, stop_rx) = async_channel::bounded(1);
        self.server_events_stop = Some(stop_tx);
        let topics = subscription_topics();
        cx.spawn_in(window, async move |this, cx| {
            let mut subscription = match server.subscribe_events(topics.clone()).resolve().await {
                Ok(subscription) => subscription,
                Err(error) => {
                    log::warn!("1.0 server events: subscribe failed: {error}");
                    let guard = guard.clone();
                    let _ = this.update_in(cx, move |this, _window, _cx| {
                        this.clear_server_events_state(&guard);
                    });
                    return;
                }
            };
            // A stop requested while `events.subscribe` was in flight still
            // has to remove the server-side topic filter before exiting.
            if !matches!(stop_rx.try_recv(), Err(async_channel::TryRecvError::Empty)) {
                let _ = subscription.unsubscribe(Vec::new());
                return;
            }
            let mut cursor = ServerEventCursor::new(
                subscription.workspace_id().to_owned(),
                subscription.generation(),
                subscription.last_seq(),
            );
            let ready_guard = guard.clone();
            let ready = this
                .update_in(cx, move |this, window, cx| {
                    if !this.server_events_are_current(&ready_guard) {
                        return false;
                    }
                    if this.tool_visible {
                        this.reload_files(window, cx);
                        this.refresh_git_async(cx);
                    }
                    true
                })
                .unwrap_or(false);
            if !ready {
                let _ = subscription.unsubscribe(Vec::new());
                return;
            }
            loop {
                tokio::select! {
                    biased;
                    _ = stop_rx.recv() => {
                        let _ = subscription.unsubscribe(Vec::new());
                        return;
                    }
                    event = subscription.recv() => {
                        let Some(event) = event else {
                            // The connection or event channel closed. Leave
                            // state clean so a reconnected backend subscribes
                            // again instead of keeping a dead task.
                            let guard = guard.clone();
                            let _ = this.update_in(cx, move |this, _window, _cx| {
                                this.clear_server_events_state(&guard);
                            });
                            return;
                        };
                        match cursor.on_event(&event) {
                            EventDecision::Ignore => {}
                            EventDecision::Apply(action) => {
                                let guard = guard.clone();
                                let current = this
                                    .update_in(cx, move |this, window, cx| {
                                        if !this.server_events_are_current(&guard) {
                                            return false;
                                        }
                                        if this.tool_visible {
                                            this.apply_server_event_action(action, window, cx);
                                        }
                                        true
                                    })
                                    .unwrap_or(false);
                                if !current {
                                    let _ = subscription.unsubscribe(Vec::new());
                                    return;
                                }
                            }
                            EventDecision::Backfill { after_seq } => {
                                let result = tokio::select! {
                                    biased;
                                    _ = stop_rx.recv() => {
                                        let _ = subscription.unsubscribe(Vec::new());
                                        return;
                                    }
                                    result = subscription
                                        .events_since(after_seq, topics.clone())
                                        .resolve() => result,
                                };
                                match result {
                                    Ok(result) => match cursor.on_backfill(&result) {
                                        BackfillDecision::Ignore => {}
                                        BackfillDecision::Reset { .. } => {
                                            let guard = guard.clone();
                                            let current = this
                                                .update_in(cx, move |this, window, cx| {
                                                    if !this.server_events_are_current(&guard) {
                                                        return false;
                                                    }
                                                    if this.tool_visible {
                                                        this.apply_server_event_action(
                                                            ServerEventAction::ReloadAll,
                                                            window,
                                                            cx,
                                                        );
                                                    }
                                                    true
                                                })
                                                .unwrap_or(false);
                                            if !current {
                                                let _ = subscription.unsubscribe(Vec::new());
                                                return;
                                            }
                                        }
                                        BackfillDecision::Apply { actions, .. } => {
                                            if actions.is_empty() {
                                                continue;
                                            }
                                            let guard = guard.clone();
                                            let current = this
                                                .update_in(cx, move |this, window, cx| {
                                                    if !this.server_events_are_current(&guard) {
                                                        return false;
                                                    }
                                                    if this.tool_visible {
                                                        for action in actions {
                                                            this.apply_server_event_action(
                                                                action, window, cx,
                                                            );
                                                        }
                                                    }
                                                    true
                                                })
                                                .unwrap_or(false);
                                            if !current {
                                                let _ = subscription.unsubscribe(Vec::new());
                                                return;
                                            }
                                        }
                                    },
                                    Err(error) => {
                                        log::warn!(
                                            "1.0 server events: backfill failed: {error}"
                                        );
                                        cursor.on_backfill_error(event.seq);
                                        let guard = guard.clone();
                                        let current = this
                                            .update_in(cx, move |this, window, cx| {
                                                if !this.server_events_are_current(&guard) {
                                                    return false;
                                                }
                                                if this.tool_visible {
                                                    this.apply_server_event_action(
                                                        ServerEventAction::ReloadAll,
                                                        window,
                                                        cx,
                                                    );
                                                }
                                                true
                                            })
                                            .unwrap_or(false);
                                        if !current {
                                            let _ = subscription.unsubscribe(Vec::new());
                                            return;
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            }
        })
        .detach();
    }

    fn apply_server_event_action(
        &mut self,
        action: ServerEventAction,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match action {
            ServerEventAction::Files(batch) => self.handle_watch_batch(batch, window, cx),
            ServerEventAction::Git => self.refresh_git_async(cx),
            ServerEventAction::ReloadAll => {
                self.refresh_search_after_changes(
                    &WatchBatch {
                        overflow: true,
                        ..Default::default()
                    },
                    cx,
                );
                self.reload_files(window, cx);
                self.refresh_git_async(cx);
            }
        }
    }

    fn handle_watch_batch(
        &mut self,
        batch: WatchBatch,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.refresh_search_after_changes(&batch, cx);
        if batch.overflow || !batch.tree_paths.is_empty() {
            let affected = self
                .current_space()
                .map(|space| {
                    if batch.overflow {
                        let mut dirs: Vec<_> = space.files.children.keys().cloned().collect();
                        dirs.sort();
                        dirs
                    } else {
                        loaded_dirs_for_watch(
                            &space.files.children,
                            &space.files.dirs,
                            &batch.tree_paths,
                        )
                    }
                })
                .unwrap_or_default();
            self.reload_watched_dirs(affected, window, cx);
        }
        if batch.git_changed {
            self.refresh_git_async(cx);
        }
    }

    /// Re-list only loaded directories affected by a coalesced structural
    /// event batch. The event is the source of truth: a preserved or coarse
    /// directory mtime must not suppress a visible change.
    fn reload_watched_dirs(
        &mut self,
        dirs: Vec<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if dirs.is_empty() || !self.tool_visible {
            return;
        }
        let Some(space) = self.current_space() else {
            return;
        };
        let Some(backend) = space.backend.clone() else {
            return;
        };
        let changed = dirs;

        let ws_id = self.host.active_ws.clone();
        let host_generation = self.host_generation;
        self.files_generation = self.files_generation.wrapping_add(1);
        let files_generation = self.files_generation;
        let show_hidden_files = cx.global::<Prefs>().show_hidden_files;
        cx.spawn_in(window, async move |this, cx| {
            let mut loaded = Vec::new();
            let mut missing = Vec::new();
            for dir in changed {
                match backend.list(&dir, show_hidden_files).resolve().await {
                    Ok(listing) => loaded.push((dir, listing.entries)),
                    Err(FsError::NotFound(_)) => missing.push(dir),
                    Err(_) => {}
                }
            }
            let _ = this.update_in(cx, |this, _window, cx| {
                if this.host_generation != host_generation
                    || !this.tool_visible
                    || this.host.active_ws != ws_id
                    || this.files_generation != files_generation
                {
                    return;
                }
                let Some(space) = this.host.spaces.get_mut(&ws_id) else {
                    return;
                };
                if loaded.is_empty() && missing.is_empty() {
                    return;
                }
                for dir in missing {
                    space.files.forget_subtree(&dir);
                }
                for (dir, entries) in loaded {
                    space.files.insert_children(&dir, entries);
                }
                space.files.rebuild(cx);
                this.refresh_tool_panels(cx);
                cx.notify();
            });
        })
        .detach();
    }

    /// Toggle hidden entries for the FILES tree and refresh every loaded tree
    /// so the choice applies immediately. The preference is persisted.
    pub(crate) fn toggle_hidden_files(
        &mut self,
        ws_id: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.host.active_ws != ws_id {
            return;
        }
        prefs::update(cx, |prefs| {
            prefs.show_hidden_files = !prefs.show_hidden_files;
        });
        for space in self.host.spaces.values_mut() {
            space.files.children.clear();
            space.files.dirs.clear();
            space.files.rebuild(cx);
        }
        self.reload_files(window, cx);
        self.refresh_tool_panels(cx);
        cx.notify();
    }

    pub(crate) fn reload_files(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.tool_visible {
            return;
        }
        let mut expanded = self
            .current_space()
            .map(|space| {
                space
                    .files
                    .expanded
                    .iter()
                    .filter(|path| !path.is_empty())
                    .cloned()
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default();
        expanded.sort();
        let Some(backend) = self.current_space().and_then(Space::backend).cloned() else {
            // A failed Server handshake leaves the workspace without a backend;
            // Refresh retries it instead of leaving FILES empty forever.
            if let Some(root) = self.current_space().map(Space::root_display) {
                let ws_id = self.host.active_ws.clone();
                self.connect_server_backend(ws_id, root, window, cx);
            }
            return;
        };
        let ws_id = self.host.active_ws.clone();
        let host_generation = self.host_generation;
        self.files_generation = self.files_generation.wrapping_add(1);
        let files_generation = self.files_generation;
        let show_hidden_files = cx.global::<Prefs>().show_hidden_files;
        cx.spawn_in(window, async move |this, cx| {
            let root = backend.list("", show_hidden_files).resolve().await;
            let mut children = Vec::new();
            if root.is_ok() {
                for directory in expanded {
                    if let Ok(listing) = backend.list(&directory, show_hidden_files).resolve().await
                    {
                        children.push((directory, listing.entries));
                    }
                }
            }
            let _ = this.update_in(cx, |this, window, cx| {
                if this.host_generation != host_generation
                    || !this.tool_visible
                    || this.host.active_ws != ws_id
                    || this.files_generation != files_generation
                {
                    return;
                }
                let Some(space) = this.host.spaces.get_mut(&ws_id) else {
                    return;
                };
                match root {
                    Ok(listing) => {
                        space.files.children.clear();
                        space.files.dirs.clear();
                        space.files.insert_children("", listing.entries);
                        for (path, entries) in children {
                            space.files.insert_children(&path, entries);
                        }
                        space.files.rebuild(cx);
                    }
                    Err(error) => {
                        window.push_notification(
                            Notification::error(tr_args(
                                "无法刷新文件树：{error}",
                                &[("error", error.to_string())],
                            )),
                            cx,
                        );
                    }
                }
                this.refresh_tool_panels(cx);
                cx.notify();
            });
        })
        .detach();
    }

    /// List one directory into the FILES tree. Both backends resolve through
    /// `FsReply`; a remote listing lands on a later frame.
    fn load_children(
        &mut self,
        ws_id: String,
        path: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(backend) = self.host.spaces.get(&ws_id).and_then(Space::backend).cloned() else {
            return;
        };
        let host_generation = self.host_generation;
        let show_hidden_files = cx.global::<Prefs>().show_hidden_files;
        cx.spawn_in(window, async move |this, cx| {
            let result = backend.list(&path, show_hidden_files).resolve().await;
            let _ = this.update_in(cx, |this, window, cx| {
                if this.host_generation != host_generation {
                    return;
                }
                match result {
                    Ok(listing) => {
                        if let Some(space) = this.host.spaces.get_mut(&ws_id) {
                            space.files.insert_children(&path, listing.entries);
                            space.files.rebuild(cx);
                        }
                    }
                    Err(error) => {
                        window.push_notification(
                            Notification::error(tr_args(
                                "无法列出 {path}：{error}",
                                &[("path", path.to_string()), ("error", error.to_string())],
                            )),
                            cx,
                        );
                    }
                }
                this.refresh_tool_panels(cx);
                cx.notify();
            });
        })
        .detach();
    }

    fn load_dir(&mut self, ws_id: &str, path: &str, window: &mut Window, cx: &mut Context<Self>) {
        let loaded = self.host
            .spaces
            .get(ws_id)
            .is_some_and(|space| space.files.children.contains_key(path));
        if loaded {
            return;
        }
        self.load_children(ws_id.to_string(), path.to_string(), window, cx);
    }

    pub(crate) fn open_file(
        &mut self,
        ws_id: &str,
        path: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.open_file_at(ws_id, path, None, window, cx);
    }

    /// Search hits carry an exact selection. Ordinary opens preserve the cursor.
    pub(crate) fn open_file_at(
        &mut self,
        ws_id: &str,
        path: &str,
        location: Option<SearchLocation>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(space) = self.host.spaces.get_mut(ws_id) else {
            return;
        };
        space.preview_open_generation = space.preview_open_generation.wrapping_add(1);
        let preview_generation = space.preview_open_generation;
        let existing = self.host.spaces.get(ws_id).and_then(|space| {
            space.panes.iter().find_map(|(pane_id, pane)| {
                if pane.diff().is_some() && !pane.is_dirty(cx) {
                    return None;
                }
                pane.editor(cx)
                    .filter(|editor| editor.read(cx).path().as_ref() == path)
                    .map(|editor| (pane_id.clone(), editor.clone()))
            })
        });
        if let Some((pane_id, editor)) = existing {
            let tab_id = self.host
                .spaces
                .get(ws_id)
                .and_then(|space| space.layout.pane_tab(&pane_id))
                .map(|tab| tab.id.clone());
            if let Some(tab_id) = tab_id {
                if self.host.active_ws == ws_id {
                    self.activate_pane(&tab_id, &pane_id, window, cx);
                } else if let Some(space) = self.host.spaces.get_mut(ws_id) {
                    space.layout.activate_tab(&tab_id);
                    space.layout.set_active_pane(&tab_id, &pane_id);
                    self.persist_layouts(cx);
                }
            }
            editor.update(cx, |pane, cx| {
                pane.check_external(window, cx);
                if let Some(location) = &location {
                    pane.go_to_match(location, cx);
                    pane.focus(window, cx);
                }
            });
            return;
        }

        let Some(backend) = self.host.spaces.get(ws_id).and_then(Space::backend).cloned() else {
            window.push_notification(
                Notification::info(tr("工作区正在连接远程文件系统，请稍候…")),
                cx,
            );
            return;
        };
        let path = path.to_string();
        let ws_id = ws_id.to_string();
        let host_generation = self.host_generation;
        cx.spawn_in(window, async move |this, cx| {
            let mut result = backend.read_file(&path).resolve().await;
            if let Ok(content) = &mut result {
                cache_remote_image(&backend, &path, content).await;
            }
            let _ = this.update_in(cx, |this, window, cx| {
                if this.host_generation != host_generation {
                    return;
                }
                if this.host
                    .spaces
                    .get(&ws_id)
                    .is_none_or(|space| space.preview_open_generation != preview_generation)
                {
                    return;
                }
                match result {
                    Ok(content) => {
                        let editor = cx.new(|cx| {
                            let mut editor = EditorPane::new(window, cx, &content, backend);
                            if let Some(location) = &location {
                                editor.go_to_match(location, cx);
                            }
                            editor
                        });
                        editor.update(cx, |editor, cx| {
                            editor.prefetch_remote_markdown_images(cx);
                        });
                        let title = editor.read(cx).title().to_string();
                        let pane_id = this.fresh_id('p');
                        let Some(space) = this.host.spaces.get_mut(&ws_id) else {
                            return;
                        };
                        Self::install_editor(space, pane_id.clone(), editor, window, cx);
                        if !this.place_file_tab(
                            &ws_id,
                            title,
                            pane_id.clone(),
                            PaneKindTag::Editor,
                            cx,
                        ) {
                            if let Some(space) = this.host.spaces.get_mut(&ws_id) {
                                space.panes.remove(&pane_id);
                            }
                            return;
                        }
                        if this.host.active_ws == ws_id {
                            this.focus_active_tab(window, cx);
                        }
                        this.persist_layouts(cx);
                        cx.notify();
                    }
                    Err(error) => {
                        window.push_notification(
                            Notification::error(tr_args(
                                "无法打开 {path}：{error}",
                                &[("path", path.to_string()), ("error", error.to_string())],
                            )),
                            cx,
                        );
                    }
                }
            });
        })
        .detach();
    }

    /// Open an absolute file that is outside the active workspace by
    /// rooting a standalone Server backend at its parent directory.
    fn open_external_server_file(
        &mut self,
        ws_id: &str,
        absolute: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let path_label = absolute.to_string();
        let existing = self.host.spaces.get(ws_id).and_then(|space| {
            space.panes.iter().find_map(|(pane_id, pane)| {
                let editor = pane.editor(cx)?;
                let is_match = {
                    let editor = editor.read(cx);
                    editor.is_external() && editor.path().as_ref() == path_label
                };
                is_match.then(|| (pane_id.clone(), editor.clone()))
            })
        });
        if let Some((pane_id, editor)) = existing {
            if let Some(tab_id) = self.host
                .spaces
                .get(ws_id)
                .and_then(|space| space.layout.pane_tab(&pane_id))
                .map(|tab| tab.id.clone())
            {
                if self.host.active_ws == ws_id {
                    self.activate_pane(&tab_id, &pane_id, window, cx);
                } else if let Some(space) = self.host.spaces.get_mut(ws_id) {
                    space.layout.activate_tab(&tab_id);
                    space.layout.set_active_pane(&tab_id, &pane_id);
                    self.persist_layouts(cx);
                }
            }
            editor.update(cx, |editor, cx| editor.check_external(window, cx));
            return;
        }

        let backend = self.host.spaces.get(ws_id).and_then(Space::backend);
        let control = backend.map(ServerFs::client);
        let Some(control) = control else {
            window.push_notification(Notification::info(tr("请先连接工作区")), cx);
            return;
        };

        let path = absolute.to_string();
        let ws_id = ws_id.to_string();
        let host_generation = self.host_generation;
        cx.spawn_in(window, async move |this, cx| {
            let (tx, rx) = async_channel::bounded(1);
            let task_path = path.clone();
            crate::runtime::runtime().spawn(async move {
                let opened =
                    crate::backend::Backend::external_file(control, &task_path).await;
                let _ = tx.send(opened).await;
            });
            let opened = rx
                .recv()
                .await
                .unwrap_or_else(|_| Err(FsError::Io(tr("读取结束但没有结果").to_string())));
            let result = match opened {
                Ok((backend, backend_path, mut content)) => {
                    cache_remote_image(&backend, &backend_path, &mut content).await;
                    Ok((backend, backend_path, content))
                }
                Err(error) => Err(error),
            };
            let _ = this.update_in(cx, |this, window, cx| {
                if this.host_generation != host_generation {
                    return;
                }
                if !this.host.spaces.contains_key(&ws_id) {
                    return;
                }
                match result {
                    Ok((backend, backend_path, content)) => {
                        let editor = cx.new(|cx| {
                            EditorPane::new_external(window, cx, &content, backend, backend_path)
                        });
                        editor.update(cx, |editor, cx| {
                            editor.prefetch_remote_markdown_images(cx);
                        });
                        let title = editor.read(cx).title().to_string();
                        let pane_id = this.fresh_id('p');
                        let Some(space) = this.host.spaces.get_mut(&ws_id) else {
                            return;
                        };
                        Self::install_editor(space, pane_id.clone(), editor, window, cx);
                        if !this.place_file_tab(
                            &ws_id,
                            title,
                            pane_id.clone(),
                            PaneKindTag::Editor,
                            cx,
                        ) {
                            if let Some(space) = this.host.spaces.get_mut(&ws_id) {
                                space.panes.remove(&pane_id);
                            }
                            return;
                        }
                        if this.host.active_ws == ws_id {
                            this.focus_active_tab(window, cx);
                        }
                        this.persist_layouts(cx);
                        cx.notify();
                    }
                    Err(error) => {
                        window.push_notification(
                            Notification::error(tr_args(
                                "无法打开文件 {path}：{error}",
                                &[("path", path.to_string()), ("error", error.to_string())],
                            )),
                            cx,
                        );
                    }
                }
            });
        })
        .detach();
    }

    /// Apply a FILES row click. Single clicks only select; double-clicking a
    /// file (or pressing Enter) opens it. Directories toggle on a plain click
    /// while Ctrl/Cmd and Shift stay selection-only.
    pub(crate) fn click_file_row(
        &mut self,
        ws_id: &str,
        path: &str,
        is_dir: bool,
        control: bool,
        shift: bool,
        click_count: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let activation = {
            let Some(space) = self.host.spaces.get_mut(ws_id) else {
                return;
            };
            space
                .files
                .apply_click(path, is_dir, control, shift, click_count)
        };
        match activation {
            FileRowActivation::OpenFile => self.open_file(ws_id, path, window, cx),
            FileRowActivation::ToggleDirectory => {
                self.toggle_file_directory(ws_id, path, window, cx);
                self.focus_file_tree(ws_id, window, cx);
            }
            FileRowActivation::SelectOnly => {
                self.focus_file_tree(ws_id, window, cx);
                self.refresh_files_panel(cx);
                cx.notify();
            }
        }
    }

    /// Right-clicking a row outside the current selection selects that row
    /// first, matching the usual Explorer behavior.
    pub(crate) fn select_file_row_for_context(
        &mut self,
        ws_id: &str,
        path: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if path.is_empty() {
            return;
        }
        let changed = {
            let Some(space) = self.host.spaces.get_mut(ws_id) else {
                return;
            };
            if space.files.selection.paths.contains(path) {
                false
            } else {
                space.files.selection.select_only(path);
                true
            }
        };
        self.focus_file_tree(ws_id, window, cx);
        if changed {
            self.refresh_files_panel(cx);
            cx.notify();
        }
    }

    pub(crate) fn clear_file_selection(
        &mut self,
        ws_id: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let had_selection = {
            let Some(space) = self.host.spaces.get_mut(ws_id) else {
                return;
            };
            let had_selection = !space.files.selection.paths.is_empty();
            space.files.selection.clear();
            had_selection
        };
        self.focus_file_tree(ws_id, window, cx);
        if had_selection {
            self.refresh_files_panel(cx);
            cx.notify();
        }
    }

    fn focus_file_tree(&mut self, ws_id: &str, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(space) = self.host.spaces.get(ws_id) {
            space.files.focus_handle.focus(window, cx);
        }
    }

    fn toggle_file_directory(
        &mut self,
        ws_id: &str,
        path: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let expanded = {
            let Some(space) = self.host.spaces.get_mut(ws_id) else {
                return;
            };
            let Some(expanded) = space.files.toggle_directory(path) else {
                return;
            };
            expanded
        };
        if expanded {
            self.load_dir(ws_id, path, window, cx);
        }
        self.refresh_files_panel(cx);
        cx.notify();
    }

    /// Enter on the active FILES row: files open, directories toggle.
    fn activate_selected_file(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let ws_id = self.host.active_ws.clone();
        let Some((path, is_dir)) = self.current_space().and_then(|space| {
            let path = space.files.active_path()?.to_string();
            let is_dir = space.files.dirs.contains(path.as_str());
            Some((path, is_dir))
        }) else {
            return;
        };
        if is_dir {
            self.toggle_file_directory(&ws_id, &path, window, cx);
            self.focus_file_tree(&ws_id, window, cx);
        } else {
            self.open_file(&ws_id, &path, window, cx);
        }
    }

    fn move_file_selection(&mut self, forward: bool, window: &mut Window, cx: &mut Context<Self>) {
        let ws_id = self.host.active_ws.clone();
        let Some(space) = self.host.spaces.get_mut(&ws_id) else {
            return;
        };
        let len = space.files.rows.len();
        if len == 0 {
            return;
        }
        let current = space.files.active_path().and_then(|path| space.files.row_index(path));
        let next = match current {
            Some(ix) if forward => (ix + 1).min(len - 1),
            Some(ix) => ix.saturating_sub(1),
            None if forward => 0,
            None => len - 1,
        };
        let path = space.files.rows[next].relative_path.clone();
        space.files.selection.select_only(&path);
        space
            .files
            .scroll_handle
            .scroll_to_item(next, gpui_kit::ScrollStrategy::Nearest);
        space.files.focus_handle.focus(window, cx);
        self.refresh_files_panel(cx);
        cx.notify();
    }

    fn expand_file_selection(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let ws_id = self.host.active_ws.clone();
        let Some((path, expanded)) = self.current_space().and_then(|space| {
            let path = space.files.active_path()?.to_string();
            if !space.files.dirs.contains(path.as_str()) {
                return None;
            }
            let expanded = space.files.expanded.contains(path.as_str());
            Some((path, expanded))
        }) else {
            return;
        };
        if !expanded {
            self.toggle_file_directory(&ws_id, &path, window, cx);
        }
        self.focus_file_tree(&ws_id, window, cx);
    }

    fn collapse_file_selection(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let ws_id = self.host.active_ws.clone();
        let Some((path, is_dir, expanded)) = self.current_space().and_then(|space| {
            let path = space.files.active_path()?.to_string();
            let is_dir = space.files.dirs.contains(path.as_str());
            let expanded = space.files.expanded.contains(path.as_str());
            Some((path, is_dir, expanded))
        }) else {
            return;
        };
        if is_dir && expanded {
            self.toggle_file_directory(&ws_id, &path, window, cx);
            self.focus_file_tree(&ws_id, window, cx);
            return;
        }
        let parent = parent_of(&path).to_string();
        let Some(space) = self.host.spaces.get_mut(&ws_id) else {
            return;
        };
        if let Some(ix) = space.files.row_index(&parent) {
            space.files.selection.select_only(&parent);
            space.files.scroll_handle.scroll_to_item(ix, gpui_kit::ScrollStrategy::Nearest);
        }
        space.files.focus_handle.focus(window, cx);
        self.refresh_files_panel(cx);
        cx.notify();
    }

    fn select_all_files(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let ws_id = self.host.active_ws.clone();
        let Some(space) = self.host.spaces.get_mut(&ws_id) else {
            return;
        };
        let rows = space.files.rows.clone();
        space.files.selection.select_all(&rows);
        space.files.focus_handle.focus(window, cx);
        self.refresh_files_panel(cx);
        cx.notify();
    }

    /// Open (or focus) the diff tab for one side of a changed file. Reusing an
    /// existing tab keeps `Ctrl+Shift+R` from stacking refreshes of the same
    /// file, and matches how clicking a SCM row behaves in 0.x.
    pub(crate) fn open_diff(
        &mut self,
        ws_id: &str,
        path: &str,
        orig_path: Option<&str>,
        staged: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.host.spaces.contains_key(ws_id) {
            return;
        }
        let existing = self.host.spaces.get(ws_id).and_then(|space| {
            space.panes.iter().find_map(|(pane_id, pane)| {
                pane.diff()
                    .filter(|diff| {
                        let diff = diff.read(cx);
                        !diff.is_comparison()
                            && diff.path() == path
                            && diff.staged() == staged
                            && diff.orig_path() == orig_path
                    })
                    .map(|diff| (pane_id.clone(), diff.clone()))
            })
        });
        if let Some((pane_id, diff)) = existing {
            let tab_id = self.host
                .spaces
                .get(ws_id)
                .and_then(|space| space.layout.pane_tab(&pane_id))
                .map(|tab| tab.id.clone());
            if let Some(tab_id) = tab_id {
                if self.host.active_ws == ws_id {
                    self.activate_pane(&tab_id, &pane_id, window, cx);
                } else if let Some(space) = self.host.spaces.get_mut(ws_id) {
                    space.layout.activate_tab(&tab_id);
                    space.layout.set_active_pane(&tab_id, &pane_id);
                    self.persist_layouts(cx);
                }
            }
            diff.update(cx, |pane, cx| pane.load(cx));
            return;
        }

        let Some(space) = self.host.spaces.get(ws_id) else {
            return;
        };
        let Some(backend) = space.backend.clone() else {
            window.push_notification(
                Notification::info(tr("文件后端仍在连接，请稍后再打开 diff")),
                cx,
            );
            return;
        };
        let diff = cx.new(|cx| {
            DiffPane::new(
                backend,
                path.to_string(),
                orig_path.map(str::to_string),
                staged,
                window,
                cx,
            )
        });
        let title = diff.read(cx).title().to_string();
        let pane_id = self.fresh_id('p');
        let Some(space) = self.host.spaces.get_mut(ws_id) else {
            return;
        };
        Self::install_diff(space, pane_id.clone(), diff, window, cx);
        if !self.place_file_tab(&ws_id, title, pane_id.clone(), PaneKindTag::Diff, cx) {
            if let Some(space) = self.host.spaces.get_mut(ws_id) {
                space.panes.remove(&pane_id);
            }
            return;
        }
        if self.host.active_ws == ws_id {
            self.focus_active_tab(window, cx);
        }
        self.persist_layouts(cx);
        cx.notify();
    }

    /// Open (or focus) the read-only detail view for one commit from the GIT
    /// panel's commit graph.
    pub(crate) fn open_commit(
        &mut self,
        ws_id: &str,
        revision: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.host.spaces.contains_key(ws_id) {
            return;
        }
        let existing = self.host.spaces.get(ws_id).and_then(|space| {
            space.panes.iter().find_map(|(pane_id, pane)| {
                pane.diff()
                    .filter(|diff| diff.read(cx).commit_hash() == Some(revision))
                    .map(|diff| (pane_id.clone(), diff.clone()))
            })
        });
        if let Some((pane_id, diff)) = existing {
            let tab_id = self.host
                .spaces
                .get(ws_id)
                .and_then(|space| space.layout.pane_tab(&pane_id))
                .map(|tab| tab.id.clone());
            if let Some(tab_id) = tab_id {
                if self.host.active_ws == ws_id {
                    self.activate_pane(&tab_id, &pane_id, window, cx);
                } else if let Some(space) = self.host.spaces.get_mut(ws_id) {
                    space.layout.activate_tab(&tab_id);
                    space.layout.set_active_pane(&tab_id, &pane_id);
                    self.persist_layouts(cx);
                }
            }
            diff.update(cx, |pane, cx| pane.load(cx));
            return;
        }

        let Some(space) = self.host.spaces.get(ws_id) else {
            return;
        };
        let Some(backend) = space.backend.clone() else {
            window.push_notification(
                Notification::info(tr("文件后端仍在连接，请稍后再打开 diff")),
                cx,
            );
            return;
        };
        let diff = cx.new(|cx| DiffPane::new_commit(backend, revision.to_string(), window, cx));
        let title = diff.read(cx).title().to_string();
        let pane_id = self.fresh_id('p');
        let Some(space) = self.host.spaces.get_mut(ws_id) else {
            return;
        };
        Self::install_diff(space, pane_id.clone(), diff, window, cx);
        if !self.place_file_tab(&ws_id, title, pane_id.clone(), PaneKindTag::Diff, cx) {
            if let Some(space) = self.host.spaces.get_mut(ws_id) {
                space.panes.remove(&pane_id);
            }
            return;
        }
        if self.host.active_ws == ws_id {
            self.focus_active_tab(window, cx);
        }
        self.persist_layouts(cx);
        cx.notify();
    }

    /// Open (or focus) a two-file comparison in the same diff viewer used by
    /// Git changes. The first selected path is the left side and the second is
    /// the right side.
    pub(crate) fn open_file_comparison(
        &mut self,
        ws_id: &str,
        left_path: &str,
        right_path: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.host.spaces.contains_key(ws_id) {
            return;
        }
        let existing = self.host.spaces.get(ws_id).and_then(|space| {
            space.panes.iter().find_map(|(pane_id, pane)| {
                pane.diff()
                    .filter(|diff| diff.read(cx).comparison() == Some((left_path, right_path)))
                    .map(|diff| (pane_id.clone(), diff.clone()))
            })
        });
        if let Some((pane_id, diff)) = existing {
            let tab_id = self.host
                .spaces
                .get(ws_id)
                .and_then(|space| space.layout.pane_tab(&pane_id))
                .map(|tab| tab.id.clone());
            if let Some(tab_id) = tab_id {
                if self.host.active_ws == ws_id {
                    self.activate_pane(&tab_id, &pane_id, window, cx);
                } else if let Some(space) = self.host.spaces.get_mut(ws_id) {
                    space.layout.activate_tab(&tab_id);
                    space.layout.set_active_pane(&tab_id, &pane_id);
                    self.persist_layouts(cx);
                }
            }
            diff.update(cx, |pane, cx| pane.load(cx));
            return;
        }

        let Some(space) = self.host.spaces.get(ws_id) else {
            return;
        };
        let Some(backend) = space.backend.clone() else {
            window.push_notification(
                Notification::info(tr("文件后端仍在连接，请稍后再打开 diff")),
                cx,
            );
            return;
        };
        let diff = cx.new(|cx| {
            DiffPane::new_comparison(
                backend,
                left_path.to_string(),
                right_path.to_string(),
                window,
                cx,
            )
        });
        let title = diff.read(cx).title().to_string();
        let pane_id = self.fresh_id('p');
        let Some(space) = self.host.spaces.get_mut(ws_id) else {
            return;
        };
        Self::install_diff(space, pane_id.clone(), diff, window, cx);
        if !self.place_file_tab(&ws_id, title, pane_id.clone(), PaneKindTag::Diff, cx) {
            if let Some(space) = self.host.spaces.get_mut(ws_id) {
                space.panes.remove(&pane_id);
            }
            return;
        }
        if self.host.active_ws == ws_id {
            self.focus_active_tab(window, cx);
        }
        self.persist_layouts(cx);
        cx.notify();
    }

    // -- SEARCH ----------------------------------------------------------

    /// Stop the running search, if any, whenever its query is superseded or
    /// its workspace/host leaves this view. Bumping the generation also
    /// discards a remote result that has already been queued.
    fn cancel_search(&mut self) {
        if let Some(cancel) = self.search_cancel.take() {
            cancel.cancel();
        }
        self.search_generation = self.search_generation.wrapping_add(1);
        for space in self.host.spaces.values_mut() {
            space.search.searching = false;
        }
    }

    pub(crate) fn cancel_search_now(&mut self, cx: &mut Context<Self>) {
        self.cancel_search();
        if let Some(space) = self.host.spaces.get_mut(&self.host.active_ws) {
            space.search.cancel();
        }
        self.refresh_search_panel(cx);
    }

    fn confirm_search(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(space) = self.current_space() else {
            return;
        };
        if space.search.searched
            && space.search.query
                == space
                    .search_mode
                    .query(&space.search_input.read(cx).value())
            && let Some(panel) = self.tool_panels.get(ToolKind::Search.index())
            && let Some((path, location)) = panel.read(cx).selected_search_target()
        {
            self.open_file_at(&self.host.active_ws.clone(), &path, location, window, cx);
        } else if self.search_cancel.is_none() {
            // Enter during the debounce starts immediately. It never restarts
            // an already dispatched remote request.
            self.start_search(SearchTrigger::Immediate, cx);
        }
    }

    pub(crate) fn refresh_search(&mut self, cx: &mut Context<Self>) {
        self.start_search(SearchTrigger::Refresh, cx);
    }

    fn refresh_search_after_changes(&mut self, batch: &WatchBatch, cx: &mut Context<Self>) {
        if !self.tool_visible || self.tool_tab != ToolKind::Search {
            return;
        }
        let running = self.search_cancel.is_some();
        let Some(space) = self.current_space_mut() else {
            return;
        };
        let search = &mut space.search;
        if search.query.is_empty() || search.cancelled || search.error.is_some() {
            return;
        }
        let relevant = batch.overflow
            || batch
                .tree_paths
                .iter()
                .any(|p| cob_search::affects_search(p))
            || batch.paths.iter().any(|p| {
                cob_search::affects_search(p)
                    && (space.search_mode == SearchMode::Content || cob_search::is_ignore_rule(p))
            });
        if !relevant {
            return;
        }
        // Do not interrupt typing or repeatedly cancel slow SSH requests. The
        // watcher already batches changes, and the host invalidates on arrival.
        if running {
            search.refresh_pending = true;
        } else if search.searched {
            self.start_search(SearchTrigger::FileChange, cx);
        }
    }

    fn start_search(&mut self, trigger: SearchTrigger, cx: &mut Context<Self>) {
        if !self.tool_visible || self.tool_tab != ToolKind::Search {
            return;
        }
        let ws_id = self.host.active_ws.clone();
        let Some(space) = self.current_space() else {
            return;
        };
        let mode = space.search_mode;
        let query = mode.query(&space.search_input.read(cx).value()).to_owned();
        if trigger == SearchTrigger::Typing
            && space.search.mode == Some(mode)
            && space.search.query == query
            && (space.search.searching || space.search.searched)
        {
            return;
        }
        let backend = space.backend().cloned();
        let toggles = space.search_options;
        self.cancel_search();
        let generation = self.search_generation;
        let Some(space) = self.host.spaces.get_mut(&ws_id) else {
            return;
        };
        if query.is_empty() {
            space.search.clear();
            self.refresh_search_panel(cx);
            return;
        }
        if trigger == SearchTrigger::FileChange
            && space.search.query == query
            && space.search.mode == Some(mode)
        {
            // Keep the current list usable during a background refresh.
            space.search.searching = true;
            space.search.refresh_pending = false;
        } else {
            space.search.begin(mode, query.clone());
        }
        let Some(backend) = backend else {
            space.search.searching = false;
            space.search.error = Some(tr("工作区正在连接远程文件系统，请稍候…").into());
            self.refresh_search_panel(cx);
            return;
        };
        if trigger == SearchTrigger::Typing {
            self.refresh_search_panel(cx);
            let delay = match (backend.is_remote(), mode) {
                (true, _) => 180,
                (false, SearchMode::Content) => 130,
                (false, SearchMode::Names) => 75,
            };
            cx.spawn(async move |this, cx| {
                cx.background_executor()
                    .timer(Duration::from_millis(delay))
                    .await;
                let _ = this.update(cx, |this, cx| {
                    if this.search_generation == generation && this.host.active_ws == ws_id {
                        this.start_search(SearchTrigger::Immediate, cx);
                    }
                });
            })
            .detach();
            return;
        }

        let mut options = match mode {
            SearchMode::Names => name_search_options(toggles),
            SearchMode::Content => content_search_options(toggles),
        };
        options.refresh_index = trigger == SearchTrigger::Refresh;
        if let Err(error) = cob_search::validate_query(&query, &options) {
            space.search.searching = false;
            let message = match error {
                cob_search::SearchError::BadRegex(reason) => {
                    let cause = reason
                        .lines()
                        .last()
                        .unwrap_or(&reason)
                        .trim_start_matches("error: ");
                    tr_args("正则表达式无效 · {reason}", &[("reason", cause.to_owned())])
                }
                error => error.to_string(),
            };
            space.search.error = Some(message.into());
            self.refresh_search_panel(cx);
            return;
        }
        let timeout = if !backend.is_remote() {
            Duration::from_millis(options.timeout_ms)
        } else if mode == SearchMode::Names {
            REMOTE_NAME_SEARCH_TIMEOUT
        } else {
            REMOTE_CONTENT_SEARCH_TIMEOUT
        };
        let cancel = Cancellation::new();
        self.search_cancel = Some(cancel.clone());
        self.refresh_search_panel(cx);
        let started = Instant::now();
        cx.spawn(async move |this, cx| {
            if cancel.is_cancelled() {
                return;
            }
            let outcome = match mode {
                SearchMode::Names => backend
                    .find_names(&query, options, timeout, Some(cancel))
                    .resolve()
                    .await
                    .map(|r| SearchOutcome::Names(r.hits, r.truncated, r.timed_out)),
                SearchMode::Content => backend
                    .search_content(&query, options, timeout, Some(cancel))
                    .resolve()
                    .await
                    .map(|r| SearchOutcome::Content(r.files, r.truncated, r.timed_out)),
            }
            .unwrap_or_else(|error| SearchOutcome::Failed(error.to_string()));
            let _ = this.update(cx, |this, cx| {
                this.apply_search_result(&ws_id, generation, outcome, started.elapsed(), cx);
            });
        })
        .detach();
    }

    fn apply_search_result(
        &mut self,
        ws_id: &str,
        generation: u64,
        outcome: SearchOutcome,
        elapsed: Duration,
        cx: &mut Context<Self>,
    ) {
        if self.search_generation != generation || self.host.active_ws != ws_id {
            return;
        }
        self.search_cancel = None;
        let Some(space) = self.host.spaces.get_mut(ws_id) else {
            return;
        };
        space.search.searching = false;
        space.search.searched = true;
        space.search.elapsed = Some(elapsed);
        match outcome {
            SearchOutcome::Names(hits, truncated, timed_out) => {
                space.search.finish_names(hits, truncated, timed_out);
            }
            SearchOutcome::Content(files, truncated, timed_out) => {
                space.search.content = Arc::new(files);
                space.search.truncated = truncated;
                space.search.timed_out = timed_out;
            }
            SearchOutcome::Failed(error) => space.search.error = Some(error.into()),
        }
        if space.search.refresh_pending && space.search.error.is_none() {
            self.start_search(SearchTrigger::FileChange, cx);
        } else {
            self.refresh_search_panel(cx);
        }
    }

    pub(crate) fn set_search_mode(
        &mut self,
        mode: SearchMode,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let ws_id = self.host.active_ws.clone();
        let Some(space) = self.host.spaces.get_mut(&ws_id) else {
            return;
        };
        if space.search_mode == mode {
            return;
        }
        space.search_mode = mode;
        let input = space.search_input.clone();
        let placeholder = match mode {
            SearchMode::Names => tr("搜索文件名…"),
            SearchMode::Content => tr("搜索文件内容…"),
        };
        input.update(cx, |state, cx| {
            state.set_placeholder(placeholder, window, cx);
            state.focus(window, cx);
        });
        self.start_search(SearchTrigger::Immediate, cx);
        cx.notify();
    }

    pub(crate) fn toggle_search_option(
        &mut self,
        option: SearchToggle,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let ws_id = self.host.active_ws.clone();
        let Some(space) = self.host.spaces.get_mut(&ws_id) else {
            return;
        };
        space.search_options.toggle(option);
        space
            .search_input
            .update(cx, |input, cx| input.focus(window, cx));
        self.start_search(SearchTrigger::Immediate, cx);
        cx.notify();
    }

    // -- FILES operations ------------------------------------------------

    /// Re-list one directory after a mutation. Cached listings below it are
    /// dropped so a renamed or deleted entry cannot linger in the tree.
    pub(crate) fn reload_dir(
        &mut self,
        ws_id: &str,
        dir: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(space) = self.host.spaces.get_mut(ws_id) {
            space.files.clear_children(dir);
        }
        self.load_children(ws_id.to_string(), dir.to_string(), window, cx);
    }

    fn current_file_path(&self, cx: &App) -> Option<String> {
        let pane = self.current_space()?.active_pane()?;
        if let Some(diff) = pane.diff() {
            return Some(diff.read(cx).path().to_owned());
        }
        let editor = pane.editor(cx)?.read(cx);
        (!editor.is_external()).then(|| editor.path().to_string())
    }

    pub(crate) fn locate_current_file(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(path) = self.current_file_path(cx) else {
            window.push_notification(Notification::info(tr("当前没有可定位的工作区文件")), cx);
            return;
        };
        let ws = self.host.active_ws.clone();
        let Some(backend) = self.workspace_backend(&ws) else { return };
        let Some(space) = self.current_space() else { return };
        // Only fetch missing links in the path, especially on SSH.
        let dirs = dirs_to_reveal_file("", &path);
        let missing: Vec<_> = dirs.iter().zip(dirs.iter().skip(1).chain([&path]))
            .filter(|(dir, child)| !space.files.children.get(*dir)
                .is_some_and(|entries| entries.iter().any(|e| &e.path == *child)))
            .map(|(dir, _)| dir.clone()).collect();
        self.set_tool_tab(ToolKind::Files, cx);
        let generation = self.host_generation;
        let hidden = cx.global::<Prefs>().show_hidden_files;
        cx.spawn_in(window, async move |this, cx| {
            let mut loaded = Vec::new();
            let mut failure = None;
            for dir in missing {
                match backend.list(&dir, hidden).resolve().await {
                    Ok(listing) => loaded.push((dir, listing.entries)),
                    Err(error) => {
                        failure = Some((dir, error));
                        break;
                    }
                }
            }
            let _ = this.update_in(cx, |this, window, cx| {
                if this.host_generation != generation || this.host.active_ws != ws
                    || !this.tool_visible || this.tool_tab != ToolKind::Files
                    || this.current_file_path(cx).as_ref() != Some(&path)
                    || cx.global::<Prefs>().show_hidden_files != hidden
                {
                    return;
                }
                if let Some((dir, error)) = failure {
                    window.push_notification(Notification::error(tr_args(
                        "无法列出 {path}：{error}",
                        &[("path", dir), ("error", error.to_string())],
                    )), cx);
                    return;
                }
                let Some(space) = this.current_space_mut() else { return };
                for (dir, entries) in loaded {
                    space.files.insert_children(&dir, entries);
                }
                if space.files.reveal_file(&path) {
                    space.files.focus_handle.focus(window, cx);
                } else {
                    window.push_notification(Notification::info(tr("当前文件已隐藏或不在文件树中")), cx);
                }
                this.refresh_files_panel(cx);
                cx.notify();
            });
        }).detach();
    }

    /// Refresh the directory containing a newly created file, load any
    /// intermediate directories from a sub-path, then reveal and open it.
    fn reload_dir_and_reveal_file(
        &mut self,
        ws_id: &str,
        dir: &str,
        file_path: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(backend) = self.workspace_backend(ws_id) else {
            return;
        };
        if let Some(space) = self.host.spaces.get_mut(ws_id) {
            space.files.clear_children(dir);
            space.files.expand_ancestors(file_path);
        }
        let directories = dirs_to_reveal_file(dir, file_path);
        let host_generation = self.host_generation;
        let show_hidden_files = cx.global::<Prefs>().show_hidden_files;
        let ws_id = ws_id.to_string();
        let file_path = file_path.to_string();
        cx.spawn_in(window, async move |this, cx| {
            let mut listings = Vec::with_capacity(directories.len());
            let mut list_error = None;
            for directory in directories {
                match backend.list(&directory, show_hidden_files).resolve().await {
                    Ok(listing) => listings.push((directory, listing.entries)),
                    Err(error) if list_error.is_none() => {
                        list_error = Some((directory, error));
                    }
                    Err(_) => {}
                }
            }
            let _ = this.update_in(cx, |this, window, cx| {
                if this.host_generation != host_generation {
                    return;
                }
                if let Some(space) = this.host.spaces.get_mut(&ws_id) {
                    for (directory, entries) in listings {
                        space.files.insert_children(&directory, entries);
                    }
                    space.files.reveal_file(&file_path);
                }
                this.refresh_tool_panels(cx);
                if let Some((directory, error)) = list_error {
                    window.push_notification(
                        Notification::error(tr_args(
                            "无法列出 {path}：{error}",
                            &[("path", directory), ("error", error.to_string())],
                        )),
                        cx,
                    );
                }
                this.open_file(&ws_id, &file_path, window, cx);
                cx.notify();
            });
        })
        .detach();
    }

    fn workspace_backend(&self, ws_id: &str) -> Option<Backend> {
        self.host.spaces.get(ws_id).and_then(Space::backend).cloned()
    }

    fn workspace_is_remote(&self, ws_id: &str) -> bool {
        self.host.spaces.get(ws_id).is_some_and(Space::is_remote)
    }

    /// Dirty editor buffers at or below `path`; a delete/rename guard uses
    /// this so an edit is never dropped silently.
    fn dirty_paths_under(&self, ws_id: &str, path: &str, cx: &App) -> Vec<String> {
        self.host.spaces
            .get(ws_id)
            .map(|space| {
                space
                    .panes
                    .values()
                    .filter_map(|pane| pane.editor(cx))
                    .filter(|editor| {
                        let editor = editor.read(cx);
                        editor.is_dirty() && is_within(editor.path().as_ref(), path)
                    })
                    .map(|editor| editor.read(cx).path().to_string())
                    .collect()
            })
            .unwrap_or_default()
    }

    fn push_undo(&mut self, ws_id: &str, undo: FileUndo) {
        if let Some(space) = self.host.spaces.get_mut(ws_id) {
            space.undo.push(undo);
            if space.undo.len() > 20 {
                space.undo.remove(0);
            }
        }
    }

    fn selected_file_paths(&self) -> Vec<String> {
        self.current_space()
            .map(|space| space.files.selected_paths())
            .unwrap_or_default()
    }

    fn copy_selected_file(&mut self, cut: bool, cx: &mut Context<Self>) {
        let paths = self.selected_file_paths();
        if paths.is_empty() {
            return;
        }
        let ws_id = self.host.active_ws.clone();
        self.set_file_clipboard(&ws_id, paths, cut, cx);
    }

    fn paste_selected_file(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let ws_id = self.host.active_ws.clone();
        let dir = self
            .current_space()
            .map(|space| {
                let selected = space.files.selected_paths();
                if selected.len() == 1 {
                    let path = &selected[0];
                    file_paste_dir(path, space.files.dirs.contains(path.as_str()))
                } else {
                    String::new()
                }
            })
            .unwrap_or_default();
        self.paste_clipboard(&ws_id, &dir, window, cx);
    }

    fn delete_selected_file(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let paths = self.selected_file_paths();
        if paths.is_empty() {
            return;
        }
        let ws_id = self.host.active_ws.clone();
        self.request_delete_paths(&ws_id, paths, window, cx);
    }

    pub(crate) fn open_file_location(&mut self, ws_id: &str, path: &str, is_dir: bool) {
        let Some(space) = self.host.spaces.get(ws_id) else {
            return;
        };
        if space.is_remote() {
            return;
        }
        let directory = file_location_directory(&space.root, path, is_dir);
        if let Err(error) = crate::platform::open_directory(&directory) {
            log::warn!("open file location {}: {error}", directory.display());
        }
    }

    pub(crate) fn set_file_clipboard(
        &mut self,
        ws_id: &str,
        paths: Vec<String>,
        cut: bool,
        cx: &mut Context<Self>,
    ) {
        let paths = normalized_file_paths(paths);
        if paths.is_empty() {
            return;
        }
        let remote = self.workspace_is_remote(ws_id);
        self.host.file_clipboard = Some(FileClipboard {
            ws: ws_id.to_string(),
            paths,
            cut,
            remote,
        });
        self.refresh_files_panel(cx);
        cx.notify();
    }

    pub(crate) fn begin_new_path(
        &mut self,
        ws_id: &str,
        dir: &str,
        is_dir: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let kind = if is_dir {
            PromptKind::NewDir {
                ws: ws_id.to_string(),
                dir: dir.to_string(),
            }
        } else {
            PromptKind::NewFile {
                ws: ws_id.to_string(),
                dir: dir.to_string(),
            }
        };
        let (title, hint) = if is_dir {
            (tr("新建目录"), tr("目录名（可包含子路径）"))
        } else {
            (tr("新建文件"), tr("文件名（可包含子路径）"))
        };
        self.open_prompt(kind, title, hint, String::new(), window, cx);
    }

    pub(crate) fn begin_rename_path(
        &mut self,
        ws_id: &str,
        from: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.open_prompt(
            PromptKind::RenameFile {
                ws: ws_id.to_string(),
                from: from.to_string(),
            },
            tr("重命名"),
            tr("新的名称"),
            base_name(from).to_string(),
            window,
            cx,
        );
    }

    fn confirm_delete_dialog(
        &mut self,
        ws_id: &str,
        paths: Vec<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(backend) = self.workspace_backend(ws_id) else {
            window.push_notification(Notification::error(tr("工作区还没有文件后端")), cx);
            return;
        };
        if paths.is_empty() {
            return;
        }
        let remote = backend.is_remote();
        let can_recycle = backend.can_recycle();
        let mode = DeleteDialogMode::from_capabilities(remote, can_recycle);
        let this = cx.entity().downgrade();
        let ws_owned = ws_id.to_string();
        let count = paths.len();
        let message = if count == 1 {
            let name = base_name(&paths[0]).to_string();
            match mode {
                DeleteDialogMode::Trash => tr_args("将「{name}」移到回收站？", &[("name", name)]),
                DeleteDialogMode::RemotePermanent => tr_args(
                    "永久删除「{name}」？远程文件没有回收站，此操作不可撤销。",
                    &[("name", name)],
                ),
                DeleteDialogMode::LocalPermanent => tr_args(
                    "系统回收站不可用，将永久删除「{name}」。此操作不可撤销。",
                    &[("name", name)],
                ),
            }
        } else {
            match mode {
                DeleteDialogMode::Trash => tr_args(
                    "将选中的 {count} 项移到回收站？",
                    &[("count", count.to_string())],
                ),
                DeleteDialogMode::RemotePermanent => tr_args(
                    "永久删除选中的 {count} 项？远程文件没有回收站，此操作不可撤销。",
                    &[("count", count.to_string())],
                ),
                DeleteDialogMode::LocalPermanent => tr_args(
                    "系统回收站不可用，将永久删除选中的 {count} 项。此操作不可撤销。",
                    &[("count", count.to_string())],
                ),
            }
        };
        let destructive = tr("永久删除");
        let paths = Arc::new(paths);
        window.open_dialog(cx, move |dialog, _window, _cx| {
            let mut footer = DialogFooter::new().child(
                Button::new("v1-delete-cancel")
                    .label(tr("取消"))
                    .on_click(move |_, window, cx| {
                        window.close_dialog(cx);
                    }),
            );
            if mode.offers_trash() {
                let weak = this.clone();
                let ws = ws_owned.clone();
                let paths = paths.clone();
                footer = footer.child(
                    Button::new("v1-delete-trash")
                        .primary()
                        .label(tr("移到回收站"))
                        .on_click(move |_, window, cx| {
                            window.close_dialog(cx);
                            let weak = weak.clone();
                            let ws = ws.clone();
                            let paths = paths.clone();
                            window.defer(cx, move |window, cx| {
                                let _ = weak.update(cx, |this, cx| {
                                    this.delete_paths_now(&ws, &paths, true, window, cx);
                                });
                            });
                        }),
                );
            }
            let weak = this.clone();
            let ws = ws_owned.clone();
            let paths = paths.clone();
            footer = footer.child(
                Button::new("v1-delete-permanent")
                    .danger()
                    .label(destructive.clone())
                    .on_click(move |_, window, cx| {
                        window.close_dialog(cx);
                        let weak = weak.clone();
                        let ws = ws.clone();
                        let paths = paths.clone();
                        window.defer(cx, move |window, cx| {
                            let _ = weak.update(cx, |this, cx| {
                                this.delete_paths_now(&ws, &paths, false, window, cx);
                            });
                        });
                    }),
            );
            dialog
                .title(tr("删除"))
                .w(px(480.0))
                .child(Label::new(message.clone()).text_sm())
                .footer(footer)
        });
    }

    pub(crate) fn request_delete_paths(
        &mut self,
        ws_id: &str,
        paths: Vec<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let paths = normalized_file_paths(paths);
        if paths.is_empty() {
            return;
        }
        let mut dirty = Vec::new();
        for path in &paths {
            for file in self.dirty_paths_under(ws_id, path, cx) {
                if !dirty.contains(&file) {
                    dirty.push(file);
                }
            }
        }
        if !dirty.is_empty() {
            window.push_notification(
                Notification::error(tr_args(
                    "删除前请先保存或关闭：{files}",
                    &[("files", dirty.join(", "))],
                )),
                cx,
            );
            return;
        }
        if window.has_active_dialog(cx) {
            return;
        }
        self.confirm_delete_dialog(ws_id, paths, window, cx);
    }

    fn delete_paths_now(
        &mut self,
        ws_id: &str,
        paths: &[String],
        trash: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(backend) = self.workspace_backend(ws_id) else {
            return;
        };
        let ws = ws_id.to_string();
        let paths = paths.to_vec();
        let host_generation = self.host_generation;
        cx.spawn_in(window, async move |this, cx| {
            let mut deleted = Vec::new();
            let mut failures = Vec::new();
            for path in paths {
                match backend.delete(&path, true, trash).resolve().await {
                    Ok(outcome) => deleted.push((path, outcome)),
                    Err(error) => failures.push((path, error)),
                }
            }
            let _ = this.update_in(cx, |this, window, cx| {
                if this.host_generation != host_generation {
                    return;
                }
                let mut reloads = Vec::new();
                let mut permanently_deleted = Vec::new();
                for (path, outcome) in deleted {
                    if let Some(space) = this.host.spaces.get_mut(&ws) {
                        space.files.forget_subtree(&path);
                    }
                    if matches!(outcome, DeleteOutcome::Recycled) {
                        this.push_undo(
                            &ws,
                            FileUndo {
                                kind: FileUndoKind::Trashed { path: path.clone() },
                                label: tr_args(
                                    "删除 {label}",
                                    &[("label", base_name(&path).to_string())],
                                ),
                            },
                        );
                    } else {
                        permanently_deleted.push(base_name(&path).to_string());
                    }
                    reloads.push(parent_of(&path).to_string());
                }
                for (path, error) in failures {
                    window.push_notification(
                        Notification::error(tr_args(
                            "删除失败：{error}",
                            &[("error", format!("{}: {error}", base_name(&path)))],
                        )),
                        cx,
                    );
                }
                if permanently_deleted.len() == 1 {
                    window.push_notification(
                        Notification::info(tr_args(
                            "已永久删除 {label}",
                            &[("label", permanently_deleted[0].clone())],
                        )),
                        cx,
                    );
                } else if permanently_deleted.len() > 1 {
                    window.push_notification(
                        Notification::info(tr_args(
                            "已永久删除 {count} 项",
                            &[("count", permanently_deleted.len().to_string())],
                        )),
                        cx,
                    );
                }
                reloads.sort();
                reloads.dedup();
                for dir in reloads {
                    this.reload_dir(&ws, &dir, window, cx);
                }
                this.refresh_git(cx);
                cx.notify();
            });
        })
        .detach();
    }

    pub(crate) fn paste_clipboard(
        &mut self,
        ws_id: &str,
        dir: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(clipboard) = self.host.file_clipboard.clone() else {
            window.push_notification(Notification::info(tr("剪贴板是空的")), cx);
            return;
        };
        if clipboard.ws != ws_id {
            window.push_notification(
                Notification::error(tr("剪贴板来自另一个工作区，路径含义不同，不能粘贴")),
                cx,
            );
            return;
        }
        if clipboard.remote != self.workspace_is_remote(ws_id) {
            window.push_notification(
                Notification::error(tr("剪贴板属于另一个后端，不能跨本机与远程粘贴")),
                cx,
            );
            return;
        }
        if self.host.spaces.get(ws_id).is_some_and(|space| {
            clipboard.paths.iter().any(|source| {
                (source.is_empty() || space.files.dirs.contains(source)) && is_within(dir, source)
            })
        }) {
            window.push_notification(Notification::error(tr("不能把目录移动到自身内部")), cx);
            return;
        }
        self.spawn_transfer(ws_id, clipboard.paths, dir, clipboard.cut, window, cx);
    }

    pub(crate) fn drop_file(
        &mut self,
        ws_id: &str,
        drag: &FileDrag,
        target_dir: &str,
        copy: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if drag.ws != ws_id {
            window.push_notification(Notification::error(tr("拖动来自另一个工作区，已忽略")), cx);
            return;
        }
        if drag.remote != self.workspace_is_remote(ws_id) {
            window.push_notification(
                Notification::error(tr("不能在本机与远程工作区之间拖动文件")),
                cx,
            );
            return;
        }
        let moving_into_self = self.host.spaces.get(ws_id).is_some_and(|space| {
            drag.paths.iter().any(|source| {
                (source.is_empty() || space.files.dirs.contains(source))
                    && is_within(target_dir, source)
            })
        });
        if moving_into_self {
            window.push_notification(Notification::error(tr("不能把目录移动到自身内部")), cx);
            return;
        }
        self.spawn_transfer(ws_id, drag.paths.clone(), target_dir, !copy, window, cx);
    }

    /// Move or copy `sources` into `target_dir`; used by both Paste and a
    /// FILES drop. The destination of a copy is made unique, while a cut must
    /// not overwrite anything.
    fn spawn_transfer(
        &mut self,
        ws_id: &str,
        sources: Vec<String>,
        target_dir: &str,
        cut: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let sources = normalized_file_paths(sources);
        if sources.is_empty() {
            return;
        }
        let Some(backend) = self.workspace_backend(ws_id) else {
            window.push_notification(Notification::error(tr("工作区还没有文件后端")), cx);
            return;
        };
        let ws = ws_id.to_string();
        let target = target_dir.to_string();
        let host_generation = self.host_generation;
        cx.spawn_in(window, async move |this, cx| {
            let mut moves: Vec<(String, String)> = Vec::new();
            let mut copies: Vec<String> = Vec::new();
            let mut reloads: Vec<String> = Vec::new();
            let mut errors: Vec<String> = Vec::new();
            for source in sources {
                let dest = if cut {
                    join_rel(&target, base_name(&source))
                } else {
                    match unique_copy_destination(&backend, &target, &source).await {
                        Ok(dest) => dest,
                        Err(error) => {
                            errors.push(format!("{}：{error}", base_name(&source)));
                            continue;
                        }
                    }
                };
                if dest == source {
                    continue;
                }
                let source_parent = parent_of(&source).to_string();
                let result = if cut {
                    backend.rename(&source, &dest).resolve().await
                } else {
                    backend.copy(&source, &dest).resolve().await
                };
                match result {
                    Ok(()) => {
                        if cut {
                            moves.push((source, dest.clone()));
                        } else {
                            copies.push(dest.clone());
                        }
                        reloads.push(parent_of(&dest).to_string());
                        if source_parent != parent_of(&dest) {
                            reloads.push(source_parent);
                        }
                    }
                    Err(error) => errors.push(format!("{}：{error}", base_name(&source))),
                }
            }
            let _ = this.update_in(cx, |this, window, cx| {
                if this.host_generation != host_generation {
                    return;
                }
                if let Some(space) = this.host.spaces.get_mut(&ws) {
                    for (from, to) in &moves {
                        space.files.rename_prefix(from, to);
                    }
                }
                for (from, to) in &moves {
                    this.retarget_editors(&ws, from, to, cx);
                    this.push_undo(
                        &ws,
                        FileUndo {
                            kind: FileUndoKind::Rename {
                                from: from.clone(),
                                to: to.clone(),
                            },
                            label: tr_args("移动 {name}", &[("name", base_name(to).to_string())]),
                        },
                    );
                }
                for dest in &copies {
                    this.push_undo(
                        &ws,
                        FileUndo {
                            kind: FileUndoKind::Copied { to: dest.clone() },
                            label: tr_args("复制 {name}", &[("name", base_name(dest).to_string())]),
                        },
                    );
                }
                if cut {
                    this.host.file_clipboard = None;
                }
                reloads.sort();
                reloads.dedup();
                for dir in reloads {
                    this.reload_dir(&ws, &dir, window, cx);
                }
                this.refresh_git(cx);
                for error in errors {
                    window.push_notification(
                        Notification::error(tr_args(
                            "操作失败：{error}",
                            &[("error", error.to_string())],
                        )),
                        cx,
                    );
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// Point every editor whose path is inside `from` at `to` and update the
    /// tab titles that follow.
    fn retarget_editors(&mut self, ws_id: &str, from: &str, to: &str, cx: &mut Context<Self>) {
        let Some(space) = self.host.spaces.get_mut(ws_id) else {
            return;
        };
        let editors: Vec<(String, Entity<EditorPane>)> = space
            .panes
            .iter()
            .filter_map(|(pane_id, pane)| {
                pane.editor(cx)
                    .map(|editor| (pane_id.clone(), editor.clone()))
            })
            .collect();
        let mut renamed = Vec::new();
        for (pane_id, editor) in editors {
            if editor.update(cx, |pane, cx| pane.retarget(from, to, cx)) {
                let title = editor.read(cx).title().to_string();
                if let Some(tab) = space.layout.pane_tab(&pane_id) {
                    renamed.push((tab.id.clone(), title));
                }
            }
        }
        for (tab_id, title) in renamed {
            space.layout.rename_tab(&tab_id, title);
        }
    }

    pub(crate) fn undo_file_op(
        &mut self,
        ws_id: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(undo) = self.host
            .spaces
            .get_mut(ws_id)
            .and_then(|space| space.undo.pop())
        else {
            window.push_notification(Notification::info(tr("没有可撤销的文件操作")), cx);
            return;
        };
        // Undoing a delete or copy removes/restores the entry on disk, so a
        // dirty buffer there must not be discarded.
        let target = match &undo.kind {
            FileUndoKind::Copied { to } | FileUndoKind::Created { path: to } => Some(to.clone()),
            FileUndoKind::Trashed { path } => Some(path.clone()),
            FileUndoKind::Rename { .. } => None,
        };
        if let Some(target) = target {
            let dirty = self.dirty_paths_under(ws_id, &target, cx);
            if !dirty.is_empty() {
                if let Some(space) = self.host.spaces.get_mut(ws_id) {
                    space.undo.push(undo);
                }
                window.push_notification(
                    Notification::error(tr_args(
                        "撤销会影响未保存的文件：{files}",
                        &[("files", dirty.join(", "))],
                    )),
                    cx,
                );
                return;
            }
        }
        let Some(backend) = self.workspace_backend(ws_id) else {
            return;
        };
        let ws = ws_id.to_string();
        let kind = undo.kind.clone();
        let host_generation = self.host_generation;
        cx.spawn_in(window, async move |this, cx| {
            let result: Result<(), FsError> = match &kind {
                FileUndoKind::Rename { from, to } => backend.rename(to, from).resolve().await,
                FileUndoKind::Copied { to } | FileUndoKind::Created { path: to } => {
                    backend.delete(to, true, false).resolve().await.map(|_| ())
                }
                FileUndoKind::Trashed { path } => backend.restore_trash(path).resolve().await,
            };
            let _ = this.update_in(cx, |this, window, cx| {
                if this.host_generation != host_generation {
                    return;
                }
                match result {
                    Ok(()) => {
                        match &kind {
                            FileUndoKind::Rename { from, to } => {
                                if let Some(space) = this.host.spaces.get_mut(&ws) {
                                    space.files.rename_prefix(to, from);
                                }
                                this.retarget_editors(&ws, to, from, cx);
                                this.reload_dir(&ws, parent_of(to), window, cx);
                                if parent_of(to) != parent_of(from) {
                                    this.reload_dir(&ws, parent_of(from), window, cx);
                                }
                            }
                            FileUndoKind::Copied { to } | FileUndoKind::Created { path: to } => {
                                if let Some(space) = this.host.spaces.get_mut(&ws) {
                                    space.files.forget_subtree(to);
                                }
                                this.reload_dir(&ws, parent_of(to), window, cx);
                            }
                            FileUndoKind::Trashed { path } => {
                                if let Some(space) = this.host.spaces.get_mut(&ws) {
                                    space.files.forget_subtree(path);
                                }
                                this.reload_dir(&ws, parent_of(path), window, cx);
                            }
                        }
                        this.refresh_git(cx);
                        cx.notify();
                    }
                    Err(error) => window.push_notification(
                        Notification::error(tr_args(
                            "撤销失败：{error}",
                            &[("error", error.to_string())],
                        )),
                        cx,
                    ),
                }
            });
        })
        .detach();
    }

    // -- prompts ---------------------------------------------------------


    // -- GIT -------------------------------------------------------------

    /// Reload only the status the GIT panel shows. Diff panes that emitted a
    /// change already reloaded themselves.
    fn reload_git_info(&mut self, cx: &mut Context<Self>) {
        self.load_git_info(false, cx);
    }
    fn refresh_git_async(&mut self, cx: &mut Context<Self>) {
        if self.tool_visible {
            self.load_git_info(true, cx);
        }
    }

    fn current_server_backend(&self) -> Option<ServerFs> {
        self.current_space()
            .and_then(Space::backend)
            .cloned()
    }

    pub(crate) fn load_more_history(&mut self, cx: &mut Context<Self>) {
        let ws_id = self.host.active_ws.clone();
        let Some(space) = self.host.spaces.get_mut(&ws_id) else { return };
        let Some(backend) = space.backend().cloned() else { return };
        let git = &mut space.git;
        if !git.more_history || git.loading_history { return }
        let count = git.commits.len();
        // Repeat the boundary commit to detect a moving HEAD or an older server ignoring offset.
        let log = backend.git_log(GIT_LOG_LIMIT as u32 + 2, (count - 1) as u32);
        git.loading_history = true;
        self.refresh_tool_panels(cx);
        cx.spawn(async move |this, cx| {
            let result = log.resolve().await;
            let _ = this.update(cx, |this, cx| {
                let Some(space) = this.host.spaces.get_mut(&ws_id) else { return };
                let git = &mut space.git;
                if !git.loading_history || git.commits.len() != count { return }
                git.loading_history = false;
                match result {
                    Ok(log) => {
                        let page = commits_from_protocol(log);
                        if page.first().map(|c| &c.hash) == git.commits.last().map(|c| &c.hash) {
                            git.more_history = page.len() > GIT_LOG_LIMIT + 1;
                            git.commits.extend(page.into_iter().skip(1).take(GIT_LOG_LIMIT));
                        } else {
                            git.error = Some(tr("提交历史已变化或服务端不支持分页，请刷新或升级服务端").into());
                        }
                    }
                    Err(error) => git.error = Some(error.to_string().into()),
                }
                this.refresh_tool_panels(cx);
                cx.notify();
            });
        }).detach();
    }

    /// Both hosts deliver typed status and log results off the UI thread.
    fn load_git_info(&mut self, require_visible: bool, cx: &mut Context<Self>) {
        let Some(backend) = self.current_space().and_then(Space::backend).cloned() else {
            return;
        };
        let ws_id = self.host.active_ws.clone();
        let host_generation = self.host_generation;
        self.git_generation = self.git_generation.wrapping_add(1);
        let generation = self.git_generation;
        let status = backend.git_status();
        let log = backend.git_log(GIT_LOG_LIMIT as u32 + 1, 0);
        cx.spawn(async move |this, cx| {
            let status = status.resolve().await;
            let log = log.resolve().await;
            let _ = this.update(cx, |this, cx| {
                if (require_visible && !this.tool_visible)
                    || this.host_generation != host_generation
                    || this.host.active_ws != ws_id
                    || this.git_generation != generation
                {
                    return;
                }
                let Some(space) = this.host.spaces.get_mut(&ws_id) else {
                    return;
                };
                let mut git = server_git_info(status, log);
                if git.more_history && space.git.commits.len() > git.commits.len()
                    && git.commits.iter().zip(&space.git.commits).all(|(a, b)| a.hash == b.hash)
                {
                    git.commits = std::mem::take(&mut space.git.commits);
                    git.more_history = space.git.more_history;
                }
                space.git = git;
                Self::update_chat_git(space,cx);
                this.refresh_tool_panels(cx);
                cx.notify();
            });
        })
        .detach();
    }

    /// Reload the status and every open diff in the active workspace. Used
    /// when something outside a diff tab may have changed repository state.
    fn refresh_git(&mut self, cx: &mut Context<Self>) {
        self.reload_git_info(cx);
        self.reload_open_diffs(cx);
    }

    fn reload_open_diffs(&mut self, cx: &mut Context<Self>) {
        let diffs: Vec<Entity<DiffPane>> = self
            .current_space()
            .map(|space| {
                space
                    .panes
                    .values()
                    .filter_map(PaneItem::diff)
                    .cloned()
                    .collect()
            })
            .unwrap_or_default();
        for diff in diffs {
            diff.update(cx, |pane, cx| pane.load(cx));
        }
    }

    pub(crate) fn stage_all(&mut self, cx: &mut Context<Self>) {
        if let Some(backend) = self.current_space().and_then(Space::backend).cloned() {
            self.spawn_git_op(backend, None, cx, "1.0 git: stage all failed", |backend| {
                backend.git_stage(Vec::new(), true)
            });
        }
    }
    pub(crate) fn unstage_all(&mut self, cx: &mut Context<Self>) {
        if let Some(backend) = self.current_space().and_then(Space::backend).cloned() {
            self.spawn_git_op(
                backend,
                None,
                cx,
                "1.0 git: unstage all failed",
                |backend| backend.git_unstage(Vec::new(), true),
            );
        }
    }
    pub(crate) fn toggle_git_files(
        &mut self,
        ws: &str,
        paths: Vec<String>,
        staged: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.host.active_ws != ws {
            return;
        }
        let Some(space) = self.host.spaces.get(ws) else {
            return;
        };
        let paths = expand_git_section_paths(&space.git.files, &paths, staged);
        if paths.is_empty() {
            return;
        }
        if let Some(backend) = self.current_space().and_then(Space::backend).cloned() {
            self.spawn_git_op(
                backend,
                Some(window),
                cx,
                "1.0 git: file stage toggle failed",
                move |backend| {
                    if staged {
                        backend.git_unstage(paths, false)
                    } else {
                        backend.git_stage(paths, false)
                    }
                },
            );
        }
    }
    /// Ask before throwing away working-tree/staged changes. Confirming is
    /// required because a discard cannot be undone.
    pub(crate) fn request_discard_git(
        &mut self,
        ws: &str,
        paths: Vec<String>,
        staged: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.host.active_ws != ws || paths.is_empty() {
            return;
        }
        if window.has_active_dialog(cx) {
            return;
        }
        let count = paths.len();
        let message = if count == 1 {
            tr_args(
                "丢弃「{name}」的更改？此操作不可撤销。",
                &[("name", base_name(&paths[0]).to_string())],
            )
        } else {
            tr_args(
                "丢弃选中的 {count} 个文件的更改？此操作不可撤销。",
                &[("count", count.to_string())],
            )
        };
        let weak = cx.entity().downgrade();
        let ws = ws.to_string();
        let paths = Arc::new(paths);
        window.open_dialog(cx, move |dialog, _window, _cx| {
            let weak = weak.clone();
            let ws = ws.clone();
            let paths = paths.clone();
            dialog
                .title(tr("丢弃更改"))
                .w(px(480.0))
                .child(Label::new(message.clone()).text_sm())
                .footer(
                    DialogFooter::new()
                        .child(
                            Button::new("v1-git-discard-cancel")
                                .label(tr("取消"))
                                .on_click(|_, window, cx| {
                                    window.close_dialog(cx);
                                }),
                        )
                        .child(
                            Button::new("v1-git-discard-confirm")
                                .danger()
                                .label(tr("丢弃更改"))
                                .on_click(move |_, window, cx| {
                                    window.close_dialog(cx);
                                    let weak = weak.clone();
                                    let ws = ws.clone();
                                    let paths = paths.clone();
                                    window.defer(cx, move |window, cx| {
                                        let _ = weak.update(cx, |this, cx| {
                                            this.discard_git_now(&ws, &paths, staged, window, cx);
                                        });
                                    });
                                }),
                        ),
                )
        });
    }

    fn discard_git_now(
        &mut self,
        ws: &str,
        paths: &[String],
        staged: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.host.active_ws != ws {
            return;
        }
        let Some(space) = self.host.spaces.get(ws) else {
            return;
        };
        let requested: HashSet<&str> = paths.iter().map(String::as_str).collect();
        let mut targets = Vec::new();
        let mut seen = HashSet::new();
        for file in &space.git.files {
            if file.staged == staged
                && requested.contains(file.path.as_str())
                && seen.insert(file.path.clone())
            {
                targets.push((file.path.clone(), file.orig_path.clone(), file.code));
            }
        }
        if targets.is_empty() {
            return;
        }
        if let Some(backend) = self.current_space().and_then(Space::backend).cloned() {
            let op_paths = git_discard_paths(&targets);
            self.spawn_git_op(
                backend,
                Some(window),
                cx,
                "1.0 git: discard failed",
                move |backend| backend.git_discard(op_paths, staged),
            );
        }
    }
    /// Single-file actions report failures in the window. Bulk actions log them.
    fn spawn_git_op<F>(
        &mut self,
        backend: Backend,
        window: Option<&mut Window>,
        cx: &mut Context<Self>,
        log_failure: &'static str,
        op: F,
    ) where
        F: FnOnce(Backend) -> FsReply<()> + 'static,
    {
        let host_generation = self.host_generation;
        let reply = op(backend);
        if let Some(window) = window {
            cx.spawn_in(window, async move |this, cx| {
                let result = reply.resolve().await;
                let _ = this.update_in(cx, |this, window, cx| {
                    if let Err(error) = &result {
                        log::warn!("{log_failure}: {error}");
                        window.push_notification(
                            Notification::error(tr_args(
                                "操作失败：{error}",
                                &[("error", error.to_string())],
                            )),
                            cx,
                        );
                    }
                    if this.host_generation == host_generation {
                        this.refresh_git(cx);
                    }
                });
            })
            .detach();
        } else {
            cx.spawn(async move |this, cx| {
                let result = reply.resolve().await;
                let _ = this.update(cx, |this, cx| {
                    if let Err(error) = &result {
                        log::warn!("{log_failure}: {error}");
                    }
                    if this.host_generation == host_generation {
                        this.refresh_git(cx);
                    }
                });
            })
            .detach();
        }
    }

    /// Commit the staged index with the GIT panel's message. The message is
    /// cleared only after Git accepts the commit, so a failure keeps the
    /// user's text for a retry.
    pub(crate) fn commit_git(&mut self, push: bool, window: &mut Window, cx: &mut Context<Self>) {
        let message = self.commit_message.read(cx).value().trim().to_string();
        if message.is_empty() {
            if let Some(space) = self.host.spaces.get_mut(&self.host.active_ws) {
                space.git_message_error = Some(tr("提交信息为空").into());
            }
            self.refresh_tool_panels(cx);
            cx.notify();
            return;
        }
        let ws = self.host.active_ws.clone();
        if self.host
            .spaces
            .get(&ws)
            .is_some_and(|space| space.git_committing || space.git_operation.is_some())
        {
            return;
        }
        if let Some(space) = self.host.spaces.get_mut(&ws) {
            space.git_committing = true;
            space.git_message_error = None;
        }
        self.refresh_tool_panels(cx);
        cx.notify();
        if let Some(backend) = self.host.spaces.get(&ws).and_then(Space::backend).cloned() {
            self.commit_backend_git(backend, ws, message, push, window, cx);
        } else {
            let error = if self.is_remote() {
                tr("远程 Git 需要 server 后端")
            } else {
                tr("工作区不存在")
            };
            self.finish_commit(&ws, Err(error), push, window, cx);
        }
    }
    fn finish_commit(
        &mut self,
        ws: &str,
        result: Result<(), String>,
        push: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match result {
            Ok(()) => {
                self.commit_message
                    .update(cx, |state, cx| state.set_value("", window, cx));
                if let Some(space) = self.host.spaces.get_mut(ws) {
                    space.git_committing = false;
                    space.git_message_error = None;
                }
                window.push_notification(
                    Notification::info(if push {
                        tr("已提交并推送")
                    } else {
                        tr("已提交")
                    }),
                    cx,
                );
            }
            Err(error) => {
                if let Some(space) = self.host.spaces.get_mut(ws) {
                    space.git_committing = false;
                    space.git_message_error = Some(error.clone().into());
                }
                window.push_notification(Notification::error(error), cx);
            }
        }
        self.refresh_git(cx);
        self.refresh_tool_panels(cx);
        cx.notify();
    }

    fn commit_backend_git(
        &mut self,
        backend: Backend,
        ws: String,
        message: String,
        push: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let host_generation = self.host_generation;
        let commit = backend.git_commit(&message, CommitOptions::default());
        cx.spawn_in(window, async move |this, cx| {
            let result: Result<(), String> = match commit.resolve().await {
                Ok(_) => {
                    if push {
                        match backend.git_push().resolve().await {
                            Ok(()) => Ok(()),
                            Err(error) => Err(tr_args(
                                "提交已完成，推送失败：{error}",
                                &[("error", error.to_string())],
                            )),
                        }
                    } else {
                        Ok(())
                    }
                }
                Err(error) => Err(error.to_string()),
            };
            let _ = this.update_in(cx, |this, window, cx| {
                if this.host_generation != host_generation {
                    return;
                }
                this.finish_commit(&ws, result, push, window, cx);
            });
        })
        .detach();
    }

    // -- preferences -----------------------------------------------------

    fn zoom_terminal(&mut self, step: f32, cx: &mut Context<Self>) {
        prefs::zoom_terminal(cx, step);
        self.apply_prefs(cx);
    }

    fn reset_terminal_zoom(&mut self, cx: &mut Context<Self>) {
        prefs::reset_terminal_zoom(cx);
        self.apply_prefs(cx);
    }

    fn apply_prefs(&mut self, cx: &mut Context<Self>) {
        let retention = cx.global::<Prefs>().workspace_session_idle_days.max(1);
        if let Some(tree) = self.host.tree.as_mut() {
            tree.retention(retention);
        }
        let palette = terminal_palette(cx);
        let font_size = px(prefs::terminal_size(cx));
        let preview_tabs = cx.global::<Prefs>().preview_tabs;
        let diff_mode = cx.global::<Prefs>().diff_mode;
        let mut unpinned_preview = false;
        for space in self.host.spaces.values_mut() {
            if !preview_tabs {
                unpinned_preview |= space.preview_file_tab_id.take().is_some();
                unpinned_preview |= space.preview_diff_tab_id.take().is_some();
            }
            for pane in space.panes.values().filter_map(PaneItem::terminal) {
                pane.update(cx, |pane, cx| {
                    pane.set_style(font_size, palette, cx);
                });
            }
            for pane in space.panes.values().filter_map(PaneItem::diff) {
                pane.update(cx, |pane, cx| {
                    pane.sync_preference_mode(diff_mode, cx);
                });
            }
        }
        for slot in self.hosts.values_mut() {
            if let Some(tree) = &mut slot.state.tree {
                tree.retention(retention);
            }
            for space in slot.state.spaces.values_mut() {
                if !preview_tabs {
                    space.preview_file_tab_id = None;
                    space.preview_diff_tab_id = None;
                }
                for pane in space.panes.values().filter_map(PaneItem::diff) {
                    pane.update(cx, |pane, cx| {
                        pane.sync_preference_mode(diff_mode, cx);
                    });
                }
            }
        }
        if unpinned_preview {
            self.persist_layouts(cx);
        }
        cx.notify();
    }

    fn finish_add_workspace(
        &mut self,
        workspace: cob_workspace::Workspace,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let id = workspace.id.clone();
        if self.host.active_ws == id {
            self.remember_recent_workspace(&workspace);
        }
        // A workspace created from a group's row joins it only on its original host.
        self.host.hidden_workspaces.remove(&id);
        if let Some((host, group)) = self.workspace_picker.as_mut().and_then(|p| p.group.take())
            && self.active_host_id().as_deref() == Some(&host)
        {
            self.host.workspaces.move_workspace_into_group(&id, &group);
        }
        self.save_workspaces();
        self.close_overlays(window, cx);
        self.activate_workspace(&id, window, cx);
        self.request_tree_workspace(&id);
    }

    fn workspace_add_failed(&mut self, error: String, window: &mut Window, cx: &mut Context<Self>) {
        window.push_notification(
            Notification::error(tr_args("无法添加工作区：{error}", &[("error", error)])),
            cx,
        );
    }

    /// Open the workspace rooted at this terminal's live directory, or switch
    /// to it when it is already open. This is the same action as the 0.1 pane
    /// header button: a folder that is already active is a no-op.
    fn open_workspace_at_pane(
        &mut self,
        pane_id: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let cwd = self
            .current_space()
            .and_then(|space| space.panes.get(pane_id))
            .and_then(PaneItem::terminal)
            .and_then(|terminal| terminal.read(cx).working_dir());
        let Some(cwd) = cwd else {
            if self.is_remote() {
                window.push_notification(
                    Notification::error(tr(
                        "无法读取该 SSH 窗格的当前目录。请确认远程 shell 仍在运行后重试。",
                    )),
                    cx,
                );
            }
            return;
        };

        let remote_root = self
            .is_remote()
            .then(|| cwd.to_str().filter(|root| root.starts_with('/')))
            .flatten()
            .map(str::to_string);
        if self.is_remote() && remote_root.is_none() {
            window.push_notification(
                Notification::error(tr("该 SSH shell 没有报告绝对路径。")),
                cx,
            );
            return;
        }

        let existing = match remote_root.as_deref() {
            Some(root) => self.host
                .workspaces
                .find_remote(root)
                .map(|workspace| workspace.id.clone()),
            None => self.host
                .workspaces
                .find_projected_local(&cwd)
                .map(|workspace| workspace.id.clone()),
        };
        match workspace_action(existing.clone(), self.host.workspaces.active_id()) {
            WorkspaceAction::Noop => {
                if let Some(workspace) = existing
                    .as_deref()
                    .and_then(|id| self.host.workspaces.get(id))
                    .cloned()
                {
                    self.remember_recent_workspace(&workspace);
                }
            }
            WorkspaceAction::Switch(id) => {
                self.activate_workspace(&id, window, cx);
            }
            WorkspaceAction::Create => {
                self.open_workspace_path(cwd.display().to_string(), window, cx);
            }
        }
    }

    /// Create or drop the status-dot entities for the current workspace and
    /// tab sets. Runs from update contexts only, never from `Render`.
    fn reconcile_marks(&mut self, cx: &mut Context<Self>) {
        let spec = StatusMarkSpec {
            color: indicator_color(cx, StatusTone::Muted),
            outline: cx.theme().background,
            motion: StatusMotion::Steady,
            diameter: STATUS_MARK_DIAMETER,
        };
        let workspace_ids: HashSet<String> = self.host
            .workspaces
            .workspaces()
            .iter()
            .map(|workspace| workspace.id.clone())
            .collect();
        self.workspace_marks
            .retain(|id, _| workspace_ids.contains(id));
        for id in workspace_ids {
            self.workspace_marks
                .entry(id)
                .or_insert_with(|| cx.new(|cx| StatusMarkView::new(spec, false, cx)));
        }

        let tab_ids: HashSet<String> = self.host
            .spaces
            .values()
            .flat_map(|space| {
                space
                    .layout
                    .tabs
                    .iter()
                    .filter(|tab| {
                        tab.leaves().into_iter().any(|pane_id| {
                            space
                                .panes
                                .get(pane_id)
                                .is_some_and(PaneItem::is_session)
                        })
                    })
                    .map(|tab| tab.id.clone())
            })
            .collect();
        self.tab_marks.retain(|id, _| tab_ids.contains(id));
        for id in tab_ids {
            self.tab_marks
                .entry(id)
                .or_insert_with(|| cx.new(|cx| StatusMarkView::new(spec, false, cx)));
        }

        let session_ids: HashSet<String> = self.host
            .spaces
            .values()
            .flat_map(|space| {
                space
                    .panes
                    .iter()
                    .filter(|(_, pane)| pane.is_session())
                    .map(|(id, _)| id.clone())
            })
            .collect();
        self.session_marks.retain(|id, _| session_ids.contains(id));
        for id in session_ids {
            self.session_marks
                .entry(id)
                .or_insert_with(|| cx.new(|cx| StatusMarkView::new(spec, false, cx)));
        }
    }

    /// The panes painted right now: the active tab's leaves, or only the
    /// zoomed pane when one fills the tab.
    fn visible_pane_ids(&self) -> HashSet<String> {
        let Some(tab) = self.current_space().and_then(Space::active_tab) else {
            return HashSet::new();
        };
        if let Some(zoomed) = tab.zoomed_pane() {
            return std::iter::once(zoomed.to_string()).collect();
        }
        tab.leaves().into_iter().map(str::to_string).collect()
    }

    fn pane_is_visible(&self, pane_id: &str) -> bool {
        self.visible_pane_ids().contains(pane_id)
    }

    /// Tell every session what is on screen. A hidden pane stops building
    /// frames; a visible one acknowledges its finished turn. Called whenever
    /// the active workspace, tab, zoom or pane set changes.
    fn sync_pane_visibility(&mut self, cx: &mut Context<Self>) {
        let active = self.host.active_ws.clone();
        let visible = self.visible_pane_ids();
        for (ws_id, space) in &self.host.spaces {
            for (pane_id, pane) in &space.panes {
                let shown = ws_id == &active && visible.contains(pane_id);
                if let Some(chat)=pane.chat(){
                    chat.update(cx, |chat, cx| chat.set_visible(shown, cx));
                }
                let Some(terminal) = pane.terminal() else {
                    continue;
                };
                terminal.update(cx, |pane, cx| pane.set_visible(shown, cx));
                if shown {
                    terminal.read(cx).mark_seen();
                }
            }
        }
    }

    /// Hold PTY resizes for the duration of a layout drag.
    ///
    /// gpui-kit's `DockArea` owns its splitter drag lifecycle, so CobDeck
    /// reconciles the hold from GPUI's active-drag state at the top of every
    /// render, before terminal children can enqueue their new bounds. Holding
    /// during non-resizing drags is harmless: release flushes the unchanged
    /// size. Refreshes keep the actor's bounded hold timeout from expiring
    /// while a slow drag is still in progress.
    fn sync_pty_resize_hold(&mut self, held: bool, cx: &App) {
        if held {
            let refresh = !self.pty_resize_hold
                || self.pty_resize_hold_refreshed.elapsed() >= PTY_DRAG_HOLD_REFRESH;
            if !refresh {
                return;
            }
            self.pty_resize_hold = true;
            self.pty_resize_hold_refreshed = Instant::now();
        } else {
            if !self.pty_resize_hold {
                return;
            }
            self.pty_resize_hold = false;
        }

        for space in self.host.spaces.values() {
            for pane in space.panes.values().filter_map(PaneItem::terminal) {
                pane.read(cx).hold_pty(held);
            }
        }
    }

    fn status_motion_enabled(&self, cx: &App) -> bool {
        status_motion_permitted(cx.global::<Prefs>().status_motion) && !self.motion_degraded
    }

    fn indicator_for<'a>(&self, panes: impl Iterator<Item = &'a PaneItem>, cx: &App) -> Flags {
        let mut flags = Flags::default();
        for pane in panes {
            let Some(status) = pane.session_status(cx) else {
                continue;
            };
            let has_agent = status.agent.is_some();
            flags.add(
                has_agent,
                status.status,
                status.finished_unread && !status.visible,
            );
        }
        flags
    }

    fn space_indicator(&self, space: &Space, cx: &App) -> Option<Indicator> {
        status::workspace_indicator(self.indicator_for(space.panes.values(), cx))
    }

    /// The indicator of one workspace on a background host. Its live panes
    /// live in the host's slot rather than the flat active-host `spaces`.
    fn background_workspace_indicator(
        &self,
        host_id: &str,
        workspace_id: &str,
        cx: &App,
    ) -> Option<Indicator> {
        let space = self.hosts.get(host_id)?.state.spaces.get(workspace_id)?;
        self.space_indicator(space, cx)
    }

    fn tab_indicator_for(&self, space: &Space, tab: &TabLayout, cx: &App) -> Option<Indicator> {
        status::tab_indicator(
            self.indicator_for(
                tab.leaves()
                    .into_iter()
                    .filter_map(|pane_id| space.panes.get(pane_id)),
                cx,
            ),
        )
    }

    /// Update a mark's spec and render the entity. An unchanged spec costs no
    /// repaint; a pulse then repaints only the dot.
    /// The mark entity plus the spec this frame paints. `set` is applied here
    /// so a suffix closure — which must be an `Fn` and cannot move a captured
    /// element out — can rebuild its element on every call.
    fn mark_parts(
        &self,
        marks: &HashMap<String, Entity<StatusMarkView>>,
        key: &str,
        indicator: Indicator,
        cx: &mut Context<Self>,
    ) -> Option<(Entity<StatusMarkView>, StatusMarkSpec, bool)> {
        let mark = marks.get(key)?.clone();
        let animate = self.status_motion_enabled(cx);
        let motion = if !animate {
            StatusMotion::Steady
        } else if indicator.motion == StatusMotion::WORKING {
            StatusMotion::working(software_renderer())
        } else {
            indicator.motion
        };
        let spec = StatusMarkSpec {
            color: indicator_color(cx, indicator.tone),
            outline: cx.theme().background,
            motion,
            diameter: STATUS_MARK_DIAMETER,
        };
        mark.update(cx, |view, cx| view.set(spec, animate, cx));
        Some((mark, spec, animate))
    }

    fn mark_element(
        &self,
        marks: &HashMap<String, Entity<StatusMarkView>>,
        key: &str,
        indicator: Indicator,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let (mark, _, _) = self.mark_parts(marks, key, indicator, cx)?;
        Some(div().flex_shrink_0().child(mark).into_any_element())
    }

    fn toggle_tool_dock(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let was_visible = self.tool_visible;
        self.tool_visible = !self.tool_visible;
        if !self.tool_visible {
            self.cancel_search();
            self.stop_file_updates();
        } else if !was_visible {
            self.restart_file_updates(window, cx);
            self.reload_files(window, cx);
            self.refresh_git_async(cx);
            self.start_search(SearchTrigger::Immediate, cx);
        }
        self.persist_layouts(cx);
        cx.notify();
    }

    fn open_search(&mut self, mode: SearchMode, window: &mut Window, cx: &mut Context<Self>) {
        self.set_tool_tab(ToolKind::Search, cx);
        if self
            .current_space()
            .is_some_and(|space| space.search_mode != mode)
        {
            self.set_search_mode(mode, window, cx);
        } else if self.tool_visible {
            self.start_search(SearchTrigger::Immediate, cx);
        }
        // Opening a hidden dock dispatches the search once its watcher is ready.
        if !self.tool_visible {
            self.toggle_tool_dock(window, cx);
        }
        if let Some(space) = self.current_space() {
            space.search_input.update(cx, |input, cx| {
                input.focus(window, cx);
                input.select_all(window, cx);
            });
        }
    }

    pub(crate) fn toggle_files_search(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.tool_tab == ToolKind::Search {
            self.set_tool_tab(ToolKind::Files, cx);
            if let Some(space) = self.current_space() {
                space.files.focus_handle.focus(window, cx);
            }
        } else if let Some(space) = self.current_space() {
            self.open_search(space.search_mode, window, cx);
        }
    }

    pub(crate) fn collapse_files(&mut self, cx: &mut Context<Self>) {
        if let Some(space) = self.host.spaces.get_mut(&self.host.active_ws) {
            space.files.expanded.retain(String::is_empty);
            space.files.rebuild_rows();
            self.refresh_files_panel(cx);
        }
    }

    fn set_tool_tab(&mut self, kind: ToolKind, cx: &mut Context<Self>) {
        if self.tool_tab == kind {
            return;
        }
        if self.tool_tab == ToolKind::Search {
            self.cancel_search();
        }
        self.tool_tab = kind;
        self.refresh_tool_panels(cx);
        cx.notify();
    }
}

/// Point a remote image's `abs_path` at a content-addressed local temp file so
/// `img()` can load it. A failed read or cache write leaves the binary hint
/// rather than a blank preview. Used by both a fresh open and tab restore: the
/// cache file can be pruned between runs, so restore must re-create it.
async fn cache_remote_image(backend: &Backend, path: &str, content: &mut cob_fs::FileContent) {
    if !content.image {
        return;
    }
    match backend.read_bytes(path).resolve().await {
        Ok(image) => {
            match crate::image_cache::write_remote(&content.path, &image.etag, &image.bytes) {
                Ok(cached) => content.abs_path = cached,
                Err(error) => {
                    log::warn!("1.0 remote image {} cache failed: {error}", content.path);
                    content.image = false;
                    content.binary = true;
                }
            }
        }
        Err(error) => {
            log::warn!("1.0 remote image {} read failed: {error}", content.path);
            content.image = false;
            content.binary = true;
        }
    }
}

const STATUS_MARK_DIAMETER: f32 = 8.0;
/// Match 0.1's semantic status colours: the active theme supplies yellow for
/// work, red for attention, green for finished-unread, and grey for quiet.
fn indicator_color(cx: &App, tone: StatusTone) -> Hsla {
    let theme = cx.theme();
    match tone {
        StatusTone::Muted => theme.muted_foreground,
        StatusTone::Success => theme.success,
        StatusTone::Warning => theme.warning,
        StatusTone::Danger => theme.danger,
    }
}

fn should_defer_remote_terminal(remote_connected: bool, record: &PaneRecord) -> bool {
    remote_connected && record.kind == PersistedPaneKind::Terminal
}

/// The placeholder title prefers the saved `PaneRecord::title`; only an empty
/// saved title falls back to the caller's label.
fn deferred_remote_title(
    record: &PaneRecord,
    fallback: impl FnOnce() -> SharedString,
) -> SharedString {
    if record.title.is_empty() {
        fallback()
    } else {
        SharedString::from(record.title.clone())
    }
}

fn take_deferred_remote_terminal(
    deferred: &mut HashMap<String, PaneRecord>,
    layout: &Layout,
    pane_id: &str,
) -> Option<PaneRecord> {
    if !layout
        .tabs
        .iter()
        .any(|tab| tab.leaves().contains(&pane_id))
    {
        deferred.remove(pane_id);
        return None;
    }
    deferred.remove(pane_id)
}

#[cfg(test)]
mod deferred_restore_tests;

fn remote_pane_context_from(
    space: &Space,
    remote: &RemoteWindow,
    registry: &ServerSessionRegistry,
    workspace_id: &str,
) -> RemotePaneContext {
    let backend = match &space.backend {
        Some(fs) if !fs.client().is_closed() => {
            RemotePaneBackend::Server(fs.client())
        }
        _ => RemotePaneBackend::Pending,
    };
    RemotePaneContext {
        config: remote.config.clone(),
        control: remote.control.clone(),
        home: remote.home.clone(),
        backend,
        workspace_id: workspace_id.to_string(),
        registry: registry.clone(),
    }
}

fn pending_remote_terminals(space: &Space) -> Vec<Entity<TerminalPane>> {
    space
        .panes
        .values()
        .filter_map(PaneItem::terminal)
        .cloned()
        .collect()
}

fn master_record_restore(
    space: &mut Space,
    workspace_id: &str,
    pane_id: &str,
    record: PaneRecord,
    remote: Option<RemotePaneContext>,
    window: &mut Window,
    cx: &mut Context<DeckApp>,
) {
    let show_line_timestamps = record.show_line_timestamps;
    if record.kind == PersistedPaneKind::Chat {
        if let Some(backend)=space.backend.clone() {
            DeckApp::install_chat(space,workspace_id,pane_id.to_owned(),backend,record.chat,window,cx);
        } else {
            space.pending_remote_panes.insert(pane_id.to_owned(),PendingRemotePane::Chat(record));
        }
        return;
    }
    match record.kind {
            PersistedPaneKind::Editor if record.path.is_some() => {
                space
                    .pending_remote_panes
                    .insert(pane_id.to_string(), PendingRemotePane::Editor(record));
                return;
            }
            PersistedPaneKind::Diff
                if record.comparison && record.path.is_some() && record.orig_path.is_some() =>
            {
                space
                    .pending_remote_panes
                    .insert(pane_id.to_string(), PendingRemotePane::Comparison(record));
                return;
            }
            PersistedPaneKind::Diff if record.commit.is_some() => {
                space
                    .pending_remote_panes
                    .insert(pane_id.to_string(), PendingRemotePane::Diff(record));
                return;
            }
            PersistedPaneKind::Diff if record.path.is_some() => {
                space
                    .pending_remote_panes
                    .insert(pane_id.to_string(), PendingRemotePane::Diff(record));
                return;
            }
            _ => {}
        }
    if let Some(context) = remote {
        if let Some(identity) = record.server_session.as_ref() {
            context.scope(pane_id).seed(identity);
        }
        let start = record
            .cwd
            .clone()
            .filter(|cwd| cwd.starts_with('/'))
            .or_else(|| space.remote_root.clone());
        let title = record.title.clone();
        let pane = DeckApp::install_remote_terminal_with_line_timestamps(
            space,
            pane_id.to_string(),
            context,
            start,
            show_line_timestamps,
            window,
            cx,
        );
        if !title.is_empty() {
            pane.update(cx, |pane, cx| pane.rename(title, cx));
        }
        return;
    }

    if let Some(identity) = record.server_session.as_ref() {
        space.scope(pane_id).seed(identity);
    }
    let cwd = record
        .cwd
        .as_deref()
        .map(PathBuf::from)
        .filter(|path| path.is_absolute())
        .unwrap_or_else(|| space.root.clone());
    let title = record.title;
    let pane = DeckApp::install_local_terminal_with_line_timestamps(
        space,
        pane_id.to_string(),
        cwd,
        show_line_timestamps,
        window,
        cx,
    );
    if !title.is_empty() {
        pane.update(cx, |pane, cx| pane.rename(title, cx));
    }
}

impl DeckApp {
    /// Remember the windowed size so the next launch reopens at it, the way
    /// the 0.x shell does. A maximized window records nothing: the user's
    /// *windowed* size is what should come back, not the screen size.
    /// Record how long building the root element tree took and run the
    /// motion-budget gate once per sample window. Returns `true` when motion
    /// was degraded, so the caller repaints once without the pulse.
    ///
    /// Construction is only part of a frame: layout, paint and the present
    /// happen inside GPUI after `render` returns. The wall gap between
    /// consecutive renders (logged with `COBDECK_FRAME_BUDGET=1` or a debug
    /// build under `RUST_LOG=debug`) is the closest in-app view of the whole
    /// frame; the construction P95 is the gate, matching the 0.x shell.
    fn record_frame_time(&mut self, started: Instant, cx: &App) -> bool {
        let elapsed = started.elapsed();
        if traces_frames() {
            log::debug!("frame trace: build {elapsed:?}");
        }
        let Some(summary) = self.frame_budget.record(started, elapsed) else {
            return false;
        };
        if collects_stats() {
            log::debug!(
                "frame budget: render avg {:.2} ms, P95 {:.2} ms, max {:.2} ms over {} frames; frame interval avg {:.2} ms",
                summary.average_ms,
                summary.p95_ms,
                summary.max_ms,
                summary.frames,
                summary.interval_average_ms,
            );
        }
        if !should_degrade(
            summary.p95_ms,
            self.status_motion_enabled(cx),
            self.motion_degraded,
        ) {
            return false;
        }
        self.motion_degraded = true;
        log::warn!(
            "frame budget: render P95 {:.2} ms exceeds {:.0} ms, motion disabled",
            summary.p95_ms,
            crate::frame_budget::FRAME_BUDGET_MS,
        );
        true
    }

    fn remember_window_size(&mut self, window: &Window, cx: &mut Context<Self>) {
        // Sample at a readable rate instead of once per rendered frame; a
        // resize drag still persists within ~700 ms of settling.
        if self.last_window_size_check.elapsed() < Duration::from_millis(700) {
            return;
        }
        self.last_window_size_check = Instant::now();
        if window.is_maximized() {
            return;
        }
        let bounds = window.bounds();
        let width = f32::from(bounds.size.width);
        let height = f32::from(bounds.size.height);
        if width < 700.0 || height < 400.0 {
            return;
        }
        let changed = self.last_window_size.is_none_or(|(old_width, old_height)| {
            (old_width - width).abs() > 2.0 || (old_height - height).abs() > 2.0
        });
        if !changed || self.last_window_save.elapsed() < Duration::from_millis(700) {
            return;
        }
        self.last_window_size = Some((width, height));
        self.last_window_save = Instant::now();
        prefs::save_window_size(cx, width, height);
    }
}

impl DeckApp {
    /// Allow cancelling a slow SSH restore without losing the host list.
    fn restoring_overlay(&self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let Some(startup) = &self.startup_remote else {
            return div().into_any_element();
        };
        let target = if startup.account.port == 22 {
            format!("{}@{}", startup.account.user, startup.account.host)
        } else {
            format!(
                "{}@{}:{}",
                startup.account.user, startup.account.host, startup.account.port
            )
        };
        v_flex()
            .size_full()
            .bg(cx.theme().background)
            .text_color(cx.theme().foreground)
            .child(self.title_bar(window, cx))
            .child(
                v_flex()
                    .flex_1()
                    .items_center()
                    .justify_center()
                    .gap_4()
                    .child(
                        Label::new(tr_args(
                            "正在恢复 SSH 工作区：{target}",
                            &[("target", target.clone())],
                        ))
                        .text_lg(),
                    )
                    .child(
                        Label::new(tr("正在使用已保存的凭据重新连接…"))
                            .text_sm()
                            .text_color(cx.theme().muted_foreground),
                    )
                    .children((self.host_order.len() > 1).then(|| {
                        Label::new(tr_args(
                            "该窗口保存了 {count} 台主机",
                            &[("count", self.host_order.len().to_string())],
                        ))
                        .text_xs()
                        .text_color(cx.theme().muted_foreground)
                    }))
                    .child(
                        Button::new("v1-cancel-restore")
                            .label(tr("取消并使用本地工作区"))
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.cancel_remote_restore(window, cx);
                            })),
                    ),
            )
            .into_any_element()
    }
}

impl Render for DeckApp {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let frame_started = Instant::now();
        if self.startup_remote.is_some() {
            if !self.startup_started {
                self.startup_started = true;
                // Start after the frame: a missing profile falls back to the
                // local shell synchronously, and creating its entities while
                // this window renders would re-enter the parent.
                cx.defer_in(window, |this, window, cx| {
                    this.start_remote_restore(window, cx);
                });
            }
            let overlay = self.restoring_overlay(window, cx);
            let _ = self.record_frame_time(frame_started, cx);
            return overlay;
        }
        self.sync_pty_resize_hold(cx.has_active_drag(), cx);
        if !cx.has_active_drag() {
            self.tabs.pane_drop = None;
        }
        let bg = cx.theme().background;
        let fg = cx.theme().foreground;
        self.remember_window_size(window, cx);
        let sidebar_entity = cx.entity();
        let dock_entity = cx.entity();
        let palette_overlay = self
            .palette.command
            .as_ref()
            .map(|_| self.palette_inline_overlay(window, cx));

        let root = v_flex()
            .relative()
            .size_full()
            .bg(bg)
            .text_color(fg)
            .track_focus(&self.root_focus)
            .on_key_down(cx.listener(Self::on_root_key_down));
        let root = commands::register_actions(root, cx)
            .child(self.title_bar(window, cx))
            .child(
                h_flex()
                    .flex_1()
                    .min_h_0()
                    .on_drag_move::<SidebarDrag>(move |event, _window, cx| {
                        let width = f32::from(event.event.position.x - event.bounds.origin.x);
                        let max = (f32::from(event.bounds.size.width) * 0.4)
                            .clamp(MIN_SIDEBAR_WIDTH, MAX_SIDEBAR_WIDTH);
                        let next = width.clamp(MIN_SIDEBAR_WIDTH, max);
                        sidebar_entity.update(cx, |this, cx| {
                            if !this.sidebar_collapsed && (this.sidebar_width - next).abs() > 0.5 {
                                this.sidebar_width = next;
                                cx.notify();
                            }
                        });
                    })
                    .on_drag_move::<DockDrag>(move |event, _window, cx| {
                        let width = f32::from(
                            event.bounds.origin.x + event.bounds.size.width
                                - event.event.position.x,
                        );
                        let max = (f32::from(event.bounds.size.width) * 0.6).max(MIN_TOOL_WIDTH);
                        let next = width.clamp(MIN_TOOL_WIDTH, max);
                        dock_entity.update(cx, |this, cx| {
                            if (this.tool_width - next).abs() > 0.5 {
                                this.tool_width = next;
                                if this.tool_tab == ToolKind::Search {
                                    this.refresh_search_panel(cx);
                                }
                                cx.notify();
                            }
                        });
                    })
                    .child(self.sidebar(window, cx))
                    .child(
                        v_flex()
                            .flex_1()
                            .min_w_0()
                            .h_full()
                            .child(self.tab_bar(window, cx))
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .min_h_0()
                                    .overflow_hidden()
                                    .child(self.main_area(window, cx)),
                            ),
                    )
                    .child(self.tool_dock(window, cx)),
            )
            .children(palette_overlay);

        if self.record_frame_time(frame_started, cx) {
            // Motion was degraded; repaint once so the frame without the pulse
            // is what the user sees next.
            cx.notify();
        }
        root.into_any_element()
    }
}

// ---------------------------------------------------------------------------
// Chrome
// ---------------------------------------------------------------------------

#[cfg(test)]
mod session_pane_zoom_tests;

impl DeckApp {
    fn title_bar(&self, window: &Window, cx: &Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let muted = theme.muted_foreground;
        let prefs = cx.global::<Prefs>();
        let width = window.viewport_size().width.as_f32();
        let compact = width < 1120.0 || prefs.ui_font_size > 17.0;
        let current = self.host
            .workspaces
            .get(&self.host.active_ws)
            .map(|workspace| workspace.root_display())
            .unwrap_or_default();
        let palette_key = prefs.shortcuts.get("palette").map(String::as_str);
        let palette = Button::new("v1-palette")
            .ghost()
            .xsmall()
            .icon(IconName::Command)
            .accessibility_label(tr("命令面板"))
            .tooltip(title_button_tooltip(tr("命令面板"), palette_key))
            .on_click(cx.listener(|this, _, window, cx| {
                this.open_palette(window, cx);
            }));
        let branch = self.current_space().and_then(|space| {
            let git = &space.git;
            (git.repo && !matches!(git.branch.trim(), "" | "—") && !compact).then(|| {
                Button::new("v1-branch")
                    .ghost()
                    .small()
                    .max_w(px(174.0))
                    .icon(Icon::new(IconName::GitBranch).text_color(theme.primary))
                    .label(git.branch.clone())
                    .tooltip(git.branch.clone())
                    .on_click(cx.listener(|this, _, window, cx| {
                        this.set_tool_tab(ToolKind::Git, cx);
                        if !this.tool_visible {
                            this.toggle_tool_dock(window, cx);
                        }
                    }))
            })
        });
        let sidebar_toggle = Button::new("v1-sidebar-toggle")
            .ghost()
            .small()
            .icon(if self.sidebar_collapsed {
                IconName::PanelLeftOpen
            } else {
                IconName::PanelLeftClose
            })
            .tooltip(command_tooltip(Cmd::ToggleSidebar, cx))
            .on_click(cx.listener(|this, _, _window, cx| {
                this.sidebar_collapsed = !this.sidebar_collapsed;
                cx.notify();
            }));

        // The window buttons are plain control areas: on Windows the OS
        // answers HTCLOSE / HTMINBUTTON / HTMAXBUTTON, which preserves snap
        // layouts and the close-request hook. Other platforms get a click.
        let hover_fg = theme.foreground;
        let hover_bg = theme.secondary;
        let danger = theme.danger;
        let danger_fg = theme.danger_foreground;
        let minimize = div()
            .id("v1-window-minimize")
            .flex()
            .items_center()
            .justify_center()
            .w(px(46.0))
            .h_full()
            .window_control_area(gpui_kit::WindowControlArea::Min)
            .text_color(muted)
            .hover(move |s| s.bg(hover_bg).text_color(hover_fg))
            .when(!cfg!(target_os = "windows"), |this| {
                this.on_click(|_, window, _| window.minimize_window())
            })
            .child(Icon::new(IconName::WindowMinimize).small());
        let maximize = div()
            .id("v1-window-maximize")
            .flex()
            .items_center()
            .justify_center()
            .w(px(46.0))
            .h_full()
            .window_control_area(gpui_kit::WindowControlArea::Max)
            .text_color(muted)
            .hover(move |s| s.bg(hover_bg).text_color(hover_fg))
            .when(!cfg!(target_os = "windows"), |this| {
                this.on_click(|_, window, _| window.zoom_window())
            })
            .child(
                Icon::new(if window.is_maximized() {
                    IconName::WindowRestore
                } else {
                    IconName::WindowMaximize
                })
                .small(),
            );
        let close = div()
            .id("v1-window-close")
            .flex()
            .items_center()
            .justify_center()
            .w(px(46.0))
            .h_full()
            .window_control_area(gpui_kit::WindowControlArea::Close)
            .text_color(muted)
            .hover(move |s| s.bg(danger).text_color(danger_fg))
            .when(!cfg!(target_os = "windows"), |this| {
                this.on_click(|_, window, _| window.remove_window())
            })
            .child(Icon::new(IconName::WindowClose).small());

        // Keep the launcher and the branch out of the native caption hitbox.
        div()
            .id("v1-title-bar")
            .relative()
            .flex()
            .items_center()
            .h(px(TITLEBAR_HEIGHT))
            .w_full()
            .flex_shrink_0()
            .bg(theme.title_bar)
            .border_b_1()
            .border_color(theme.title_bar_border)
            .child(
                h_flex()
                    .relative()
                    .h_full()
                    .w_full()
                    .items_center()
                    .gap_2()
                    .pl_3()
                    // macOS draws its traffic lights at the leading edge.
                    .when(cfg!(target_os = "macos"), |this| this.pl(px(80.0)))
                    // The brand, path and empty middle are the only caption
                    // area. Windows answers HTCAPTION for this hitbox alone,
                    // so the window drags here while the button groups stay
                    // clickable client area. (`Window::start_window_move` is a
                    // no-op on Windows, and a Drag area over the whole bar
                    // would swallow the buttons' presses.)
                    .child(
                        div()
                            .id("v1-title-drag")
                            .flex()
                            .flex_1()
                            .min_w_0()
                            .overflow_hidden()
                            .h_full()
                            .items_center()
                            .gap_2()
                            .window_control_area(gpui_kit::WindowControlArea::Drag)
                            .child(img(APP_LOGO.clone()).flex_shrink_0().size(px(20.0)))
                            .child(
                                Label::new(cob_brand::NAME)
                                    .flex_shrink_0()
                                    .text_sm()
                                    .font_semibold(),
                            )
                            .child(chrome::divider(cx).mx_1())
                            .child(chrome::location(
                                &current,
                                self.active_host
                                    .as_ref()
                                    .filter(|_| self.host_order.len() > 1 || self.is_remote())
                                    .map(HostIdentity::label),
                                compact,
                                cx,
                            )),
                    )
                    .child(
                        h_flex()
                            .occlude()
                            .flex_shrink_0()
                            .h_full()
                            .gap_0p5()
                            .items_center()
                            .children(branch)
                            .child(palette)
                            .child(
                                Button::new("v1-quick-commands")
                                    .ghost()
                                    .small()
                                    .icon(IconName::SquareTerminal)
                                    .tooltip(command_tooltip(Cmd::QuickCommands, cx))
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.run_command(Cmd::QuickCommands, window, cx);
                                    })),
                            )
                            .child(chrome::divider(cx).mx_1())
                            .child(sidebar_toggle)
                            .child(
                                Button::new("v1-dock-toggle")
                                    .ghost()
                                    .small()
                                    .icon(if self.tool_visible {
                                        IconName::PanelRightClose
                                    } else {
                                        IconName::PanelRightOpen
                                    })
                                    .tooltip(command_tooltip(Cmd::ToggleDock, cx))
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.toggle_tool_dock(window, cx);
                                    })),
                            )
                            .child(
                                Button::new("v1-settings")
                                    .ghost()
                                    .small()
                                    .icon(IconName::Settings)
                                    .tooltip(command_tooltip(Cmd::Settings, cx))
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.open_settings(window, cx);
                                    })),
                            ),
                    )
                    // macOS draws its own traffic lights; the other platforms
                    // get the three window buttons here.
                    .when(!cfg!(target_os = "macos"), |this| {
                        this.child(chrome::divider(cx)).child(
                            h_flex()
                                .occlude()
                                .h_full()
                                .items_center()
                                .child(minimize)
                                .child(maximize)
                                .child(close),
                        )
                    }),
            )
    }

    fn main_area(&mut self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let Some(space) = self.current_space() else {
            return div().flex_1().into_any_element();
        };
        if space.layout.active().is_none() {
            let prefs = cx.global::<Prefs>();
            let available = window.viewport_size().width.as_f32()
                - if self.sidebar_collapsed {
                    0.0
                } else {
                    self.sidebar_width
                }
                - if self.tool_visible {
                    self.tool_width
                } else {
                    0.0
                };
            let show_keys = available >= prefs.ui_font_size * 26.0;
            let actions = [
                ("v1-empty-new-tab", Cmd::NewTab, tr("新建标签页")),
                ("v1-empty-new-chat", Cmd::NewChat, tr("新建 Agent 对话")),
                ("v1-empty-find", Cmd::FindFiles, tr("快速打开文件")),
                (
                    "v1-empty-new-workspace",
                    Cmd::AddWorkspace,
                    tr("新建工作区…"),
                ),
            ];
            return Empty::new()
                .size_full()
                .header(
                    EmptyHeader::new()
                        .media(chrome::empty_icon(
                            IconName::PanelsTopLeft,
                            cx.theme().primary,
                            cx,
                        ))
                        .title(EmptyTitle::new().child(tr("暂无标签页"))),
                )
                .content(EmptyContent::new().max_w(rems(20.0)).gap_1().children(
                    actions.into_iter().map(|(id, cmd, label)| {
                        let (_, shortcut) = command_text(cmd, prefs);
                        Button::new(id)
                            .ghost()
                            .w_full()
                            .accessibility_label(label.clone())
                            .when(!show_keys, |button| {
                                button.tooltip(title_button_tooltip(label.clone(), Some(&shortcut)))
                            })
                            .child(
                                h_flex()
                                    .w_full()
                                    .gap_2()
                                    .child(
                                        Icon::new(command_icon(cmd))
                                            .small()
                                            .text_color(cx.theme().primary),
                                    )
                                    .child(
                                        div()
                                            .flex_1()
                                            .min_w_0()
                                            .truncate()
                                            .text_left()
                                            .child(label),
                                    )
                                    .when(show_keys, |row| {
                                        row.children(
                                            palette_shortcut_keystroke(&shortcut).map(Kbd::new),
                                        )
                                    }),
                            )
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.run_command(cmd, window, cx);
                            }))
                    }),
                ))
                .into_any_element();
        }
        self.pane_dock_area(window, cx)
    }

    fn pane_dock_area(&mut self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let host_id = self.active_host_id().unwrap_or_else(|| "local".to_string());
        let active_ws = self.host.active_ws.clone();
        let Some(space) = self.current_space() else {
            return div().flex_1().into_any_element();
        };
        let Some(tab) = space.layout.active() else {
            return div().flex_1().into_any_element();
        };
        let tab_id = tab.id.clone();
        let root = tab.root.clone();
        let active = tab.active_pane.clone();
        let zoomed = tab.zoomed_pane().map(str::to_string);
        let seeds = tab
            .leaves()
            .into_iter()
            .map(|pane_id| {
                let fallback_title = space
                    .panes
                    .get(pane_id)
                    .map(|pane| pane.title(cx))
                    .or_else(|| {
                        space.deferred_remote_terminals.get(pane_id).map(|record| {
                            deferred_remote_title(record, || tr("正在恢复远程文件…").into())
                        })
                    })
                    .unwrap_or_else(|| tr("正在恢复远程文件…").into());
                let content = match space.panes.get(pane_id).map(|pane| &pane.kind) {
                    Some(PaneKind::Terminal(pane)) => PaneDockContent::Terminal(pane.clone()),
                    Some(PaneKind::Chat(chat)) => PaneDockContent::Chat(chat.clone()),
                    Some(PaneKind::Editor(pane)) => PaneDockContent::Editor(pane.clone()),
                    Some(PaneKind::Diff(pane)) => PaneDockContent::Diff(pane.clone()),
                    None if space.deferred_remote_terminals.contains_key(pane_id) => {
                        PaneDockContent::DeferredTerminal {
                            title: fallback_title.clone(),
                            remote_available: self.remote_connected(),
                        }
                    }
                    None => PaneDockContent::Missing(fallback_title.clone()),
                };
                PaneDockSeed::new(pane_id.to_string(), fallback_title, content)
            })
            .collect::<Vec<_>>();
        let snapshot = PaneDockSnapshot {
            root,
            active,
            zoomed,
            seeds,
        };
        let key = pane_dock_key(&host_id, &active_ws, &tab_id);
        let owner = cx.entity().downgrade();
        let area = if let Some(area) = self.pane_docks.get(&key).cloned() {
            area
        } else {
            let created = cx.new(|cx| {
                PaneDockLab::new(
                    owner,
                    SharedString::from(format!("cobdeck-pane-dock-{key}")),
                    tab_id.clone(),
                    snapshot.clone(),
                    window,
                    cx,
                )
            });
            self.pane_docks.insert(key, created.clone());
            created
        };
        area.update(cx, |area, cx| {
            area.sync(snapshot, window, cx);
        });
        self.tab_drop_area(area, cx)
    }

    pub(crate) fn dock_pane_activate(
        &mut self,
        tab_id: &str,
        pane_id: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.activate_pane(tab_id, pane_id, window, cx);
    }

    pub(crate) fn dock_pane_split(
        &mut self,
        tab_id: &str,
        pane_id: &str,
        direction: SplitDirection,
        new_first: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.split_pane(tab_id, pane_id, direction, new_first, window, cx);
    }

    pub(crate) fn dock_pane_toggle_zoom(
        &mut self,
        tab_id: &str,
        pane_id: &str,
        cx: &mut Context<Self>,
    ) {
        self.toggle_pane_zoom(tab_id, pane_id, cx);
    }

    pub(crate) fn dock_pane_layout_changed(
        &mut self,
        tab_id: &str,
        root: PaneNode,
        cx: &mut Context<Self>,
    ) {
        let Some(space) = self.current_space_mut() else {
            return;
        };
        let Some(tab) = space.layout.tab_mut(tab_id) else {
            return;
        };
        if tab.root.as_ref() == Some(&root) {
            return;
        }
        tab.root = Some(root);
        tab.ensure_active_pane();
        tab.clear_zoom();
        self.sync_pane_visibility(cx);
        self.persist_layouts(cx);
        cx.notify();
    }

    pub(crate) fn dock_pane_toggle_timestamps(&mut self, pane_id: &str, cx: &mut Context<Self>) {
        self.toggle_terminal_line_timestamps(pane_id, cx);
    }

    pub(crate) fn dock_pane_rename(
        &mut self,
        tab_id: &str,
        pane_id: &str,
        title: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // Renaming a deferred placeholder must not activate it, because
        // activation restores the remote terminal and starts a connection.
        let deferred = self
            .current_space()
            .is_some_and(|space| space.deferred_remote_terminals.contains_key(pane_id));
        if !deferred {
            self.activate_pane(tab_id, pane_id, window, cx);
        }
        self.begin_rename_pane(pane_id, title, window, cx);
    }

    pub(crate) fn dock_pane_close(
        &mut self,
        pane_id: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.close_pane(pane_id, window, cx);
    }

    pub(crate) fn dock_pane_open_workspace(
        &mut self,
        pane_id: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.open_workspace_at_pane(pane_id, window, cx);
    }

    pub(crate) fn dock_pane_insert_dropped_path(
        &mut self,
        tab_id: &str,
        pane_id: &str,
        drag: &FileDrag,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.insert_dropped_paths(tab_id, pane_id, drag, window, cx);
    }

    fn toggle_terminal_line_timestamps(&mut self, pane_id: &str, cx: &mut Context<Self>) {
        let terminal = self
            .current_space()
            .and_then(|space| space.panes.get(pane_id))
            .and_then(PaneItem::terminal)
            .cloned();
        let Some(terminal) = terminal else {
            return;
        };
        let show = terminal.read(cx).line_timestamps();
        if terminal.update(cx, |terminal, cx| terminal.set_line_timestamps(!show, cx)) {
            self.persist_layouts(cx);
            cx.notify();
        }
    }

    fn toggle_pane_zoom(&mut self, tab_id: &str, pane_id: &str, cx: &mut Context<Self>) {
        let Some(space) = self.current_space_mut() else {
            return;
        };
        if space.layout.toggle_zoom(tab_id, pane_id) || space.layout.tab(tab_id).is_some() {
            self.sync_pane_visibility(cx);
            self.persist_layouts(cx);
            cx.notify();
        }
    }

    fn tools(&self, cx: &mut Context<Self>) -> AnyElement {
        let Some(panel) = self.tool_panels.get(self.tool_tab.index()).cloned() else {
            return div().into_any_element();
        };
        let border = cx.theme().border;
        let bg = cx.theme().tab_bar;
        let handle = resize_handle("v1-dock-resize", Axis::Horizontal)
            .inside(HandleEdge::Leading)
            .on_drag(DockDrag, move |_drag, _, _, cx| cx.new(|_| ResizeDragGhost))
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(|this, _, _, cx| {
                    this.persist_layouts(cx);
                    cx.notify();
                }),
            )
            .on_mouse_up_out(
                MouseButton::Left,
                cx.listener(|this, _, _, cx| {
                    this.persist_layouts(cx);
                    cx.notify();
                }),
            );
        let changes = self
            .current_space()
            .map_or(0, |space| space.git.changed_files);
        let show_icons = self.tool_width >= cx.global::<Prefs>().ui_font_size * 15.0 + 32.0;
        let tool_tabs = [
            (ToolKind::Files, tr("文件")),
            (ToolKind::Git, "Git".to_string()),
        ]
        .into_iter()
        .map(|(kind, title)| {
            let active = (kind == ToolKind::Git) == (self.tool_tab == ToolKind::Git);
            let tint = if active {
                cx.theme().primary
            } else {
                cx.theme().muted_foreground
            };
            Tab::new()
                .flex_1()
                .aria_label(title.clone())
                .child(
                    h_flex()
                        .min_w_0()
                        .gap_1p5()
                        .when(show_icons, |row| {
                            row.child(Icon::new(kind.icon()).small().text_color(tint))
                        })
                        .child(div().min_w_0().truncate().child(title.clone()))
                        .when(kind == ToolKind::Git && changes > 0, |row| {
                            row.child(chrome::count(changes, cx))
                        }),
                )
                .tooltip(move |window, cx| Tooltip::new(title.clone()).build(window, cx))
        });

        v_flex()
            .relative()
            .w(px(self.tool_width))
            .h_full()
            .min_w_0()
            .flex_shrink_0()
            .bg(bg)
            .child(
                div()
                    .w_full()
                    // The adjacent tab strip's border sits outside its height.
                    .h(px(tab_strip_height(cx) + 1.0))
                    .flex_shrink_0()
                    .flex()
                    .items_center()
                    .px_2()
                    .border_b_1()
                    .border_color(border)
                    .child(
                        TabBar::new("v1-tool-tabs")
                            .segmented()
                            .small()
                            .w_full()
                            .selected_index(usize::from(self.tool_tab == ToolKind::Git))
                            .on_click(cx.listener(|this, index: &usize, _window, cx| {
                                this.set_tool_tab(if *index == 0 { ToolKind::Files } else { ToolKind::Git }, cx);
                            }))
                            .children(tool_tabs),
                    ),
            )
            .child(
                div()
                    .flex_1()
                    .min_h_0()
                    .min_w_0()
                    .overflow_hidden()
                    .child(panel),
            )
            .child(handle)
            .into_any_element()
    }

    /// The right dock is a shell-owned panel rather than a gpui-kit `Sidebar`,
    /// so it needs its own width transition. Keep the content mounted while
    /// closing, then release it after the animation.
    fn tool_dock(&self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let target_width = if self.tool_visible {
            self.tool_width
        } else {
            0.0
        };
        let animation_state = window.use_keyed_state("v1-tool-dock-animation", cx, |_, _| {
            ToolDockAnimationState::new(target_width, self.tool_visible)
        });

        let hide_request = if animation_state
            .read(cx)
            .needs_update(target_width, self.tool_visible)
        {
            animation_state.update(cx, |state, _| {
                state.update_target(target_width, self.tool_visible)
            })
        } else {
            None
        };
        if let Some(hide_request) = hide_request {
            let hide_state = animation_state.clone();
            cx.spawn(async move |_this, cx| {
                cx.background_executor()
                    .timer(TOOL_DOCK_TRANSITION_DURATION)
                    .await;
                hide_state.update(cx, |state, cx| {
                    if state.finish_hide(hide_request) {
                        cx.notify();
                    }
                });
            })
            .detach();
        }

        let animation_state = *animation_state.read(cx);
        let wrapper = div()
            .id("v1-tool-dock-transition")
            .flex()
            .h_full()
            .flex_shrink_0()
            .overflow_hidden()
            .when(animation_state.render_child, |this| {
                this.child(self.tools(cx))
            });

        EffectTransition::new(TOOL_DOCK_TRANSITION_DURATION)
            .ease(ease_in_out_cubic)
            .width(
                px(animation_state.from_width),
                px(animation_state.target_width),
            )
            .apply(
                wrapper,
                (
                    "v1-tool-dock-animation",
                    (animation_state.from_width.to_bits() as u64) << 32
                        | animation_state.target_width.to_bits() as u64,
                ),
            )
            .into_any_element()
    }

    fn files_tool_data(&self, space: &Space, cx: &mut Context<Self>) -> FilesToolData {
        FilesToolData {
            ws_id: self.host.active_ws.clone(),
            root: space.root_display(),
            root_label: space.files.root_label.clone(),
            rows: space.files.rows.clone(),
            selected_paths: Arc::new(space.files.selected_paths()),
            comparison_paths: space.files.comparison_paths(),
            scroll_handle: space.files.scroll_handle.clone(),
            focus_handle: space.files.focus_handle.clone(),
            clipboard: self.host.file_clipboard.clone(),
            remote: space.is_remote(),
            git: FilesGitData {
                repository: space.git.repo,
                files: space
                    .git
                    .files
                    .iter()
                    .map(|file| FilesGitFile {
                        path: file.path.clone(),
                        label: file.label,
                    })
                    .collect(),
                ignored: space.git.ignored.clone(),
            },
            show_hidden: cx.global::<Prefs>().show_hidden_files,
        }
    }

    // Both file views can display the tree when the search query is empty.
    fn refresh_files_panel(&mut self, cx: &mut Context<Self>) {
        let files = self.current_space().map(|space| self.files_tool_data(space, cx));
        for kind in [ToolKind::Files, ToolKind::Search] {
            if let Some(panel) = self.tool_panels.get(kind.index()) {
                panel.update(cx, |panel, cx| match &files {
                    Some(data) => panel.set_files(data.clone(), cx),
                    None => panel.clear(cx),
                });
            }
        }
    }

    fn search_tool_data(&self, space: &Space) -> SearchToolData {
        SearchToolData {
            ws_id: self.host.active_ws.clone(),
            input: space.search_input.clone(),
            width: self.tool_width,
            query: space.search.query.clone(),
            mode: space.search_mode,
            options: space.search_options,
            status: search_status(space, space.search_mode),
            searching: space.search.searching,
            elapsed: space.search.elapsed,
            error: space.search.error.clone(),
            hits: space.search.names.clone(),
            files: space.search.content.clone(),
        }
    }

    /// Typing should not rebuild the Git history or copy file-tree snapshots.
    fn refresh_search_panel(&self, cx: &mut Context<Self>) {
        if let Some(space) = self.current_space()
            && let Some(panel) = self.tool_panels.get(ToolKind::Search.index())
        {
            let data = self.search_tool_data(space);
            panel.update(cx, |panel, cx| panel.set_search(data, cx));
        }
    }

    fn refresh_tool_panels(&mut self, cx: &mut Context<Self>) {
        let Some(space) = self.current_space() else {
            // A disconnected host has no live workspace; an old host's rows
            // must not stay clickable with this host's state behind them.
            for panel in &self.tool_panels {
                panel.update(cx, |panel, cx| panel.clear(cx));
            }
            return;
        };
        let files = self.files_tool_data(space, cx);
        let search = self.search_tool_data(space);
        let git = GitToolData {
            more_history: space.git.more_history,
            loading_history: space.git.loading_history,
            operation: space.git.operation.clone(),
            running: space.git_operation.clone(),
            upstream: space.git.upstream.clone(),
            ws_id: self.host.active_ws.clone(),
            repo: space.git.repo,
            branch: space.git.branch.clone(),
            ahead: space.git.ahead,
            behind: space.git.behind,
            commits: space
                .git
                .commits
                .iter()
                .map(|commit| GitToolCommit {
                    hash: commit.hash.clone(),
                    date: commit.date.clone(),
                    subject: commit.subject.clone(),
                })
                .collect(),
            files: space
                .git
                .files
                .iter()
                .map(|file| GitToolFile {
                    path: file.path.clone(),
                    code: file.code,
                    orig_path: file.orig_path.clone(),
                    staged: file.staged,
                })
                .collect(),
            error: space.git.error.clone(),
            message: self.commit_message.clone(),
            committing: space.git_committing,
            message_error: space.git_message_error.clone(),
        };
        for (panel, kind) in
            self.tool_panels
                .iter()
                .zip([ToolKind::Files, ToolKind::Search, ToolKind::Git])
        {
            panel.update(cx, |panel, cx| match kind {
                ToolKind::Files => panel.set_files(files.clone(), cx),
                ToolKind::Search => {
                    panel.set_files(files.clone(), cx);
                    panel.set_search(search.clone(), cx);
                }
                ToolKind::Git => panel.set_git(git.clone(), cx),
            });
        }
    }

    /// Create the three right-dock panels once. The dock is the shell's own
    /// tab strip and splitter: gpui-kit's `DockArea` always draws an ellipsis
    /// menu whose only actions here (zoom, close) are either broken or
    /// unwanted.
    fn init_tool_dock(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.tool_panels.is_empty() {
            return;
        }
        let owner = cx.weak_entity();
        for kind in [ToolKind::Files, ToolKind::Search, ToolKind::Git] {
            let panel = cx.new(|cx| ToolPanel::new(owner.clone(), kind, window, cx));
            self.tool_panels.push(panel);
        }
    }

}

/// The workspace opened when no saved state exists: the user's home directory
/// on every platform.
///
/// Launching the app from another directory (a shell in `System32`, an IDE, a
/// shortcut with a different start-in) must not silently make that directory
/// the workspace. `~` is the one path that is always meaningful.
fn default_local_root() -> PathBuf {
    dirs::home_dir()
        .filter(|dir| dir.is_dir())
        .or_else(|| std::env::current_dir().ok().filter(|dir| dir.is_dir()))
        .unwrap_or_else(|| PathBuf::from("."))
}
