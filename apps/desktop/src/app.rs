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

use cob_connections::RecentEntry;
use cob_fs::{Cancellation, DeleteOutcome, FsError};
use cob_layout::{Layout, PaneNode, SplitDirection, TabLayout};
use cob_server_client::Client;
#[cfg(test)]
use cob_workspace::WorkspaceSet;
use cob_workspace::Workspace;
use gpui_kit::assets::IconName;
use gpui_kit::component::{
    ActiveTheme as _, Disableable as _, Icon, Selectable as _, Sizable as _, StyledExt as _,
    WindowExt as _, animation::EffectTransition, animation::ease_in_out_cubic, button::Button,
    button::ButtonVariants as _, dialog::DialogFooter, empty::Empty, empty::EmptyContent,
    empty::EmptyHeader, empty::EmptyTitle, h_flex, input::Input, input::InputEvent,
    input::InputState, kbd::Kbd, label::Label, menu::DropdownMenu as _, menu::PopupMenuItem,
    notification::Notification, resizable::HandleEdge, resizable::resize_handle,
    scroll::ScrollableElement as _, tab::Tab, tab::TabBar, tooltip::Tooltip, v_flex,
};
use gpui_kit::prelude::*;
use gpui_kit::*;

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
use self::workspace::{Space};
#[cfg(test)]
use self::workspace::{WorkspaceAction, workspace_action, reusable_preview_tab_id, insertion_after_last};
use self::session::{PendingRemotePane, RemoteBackendError, should_defer_remote_terminal, deferred_remote_title, remote_pane_context_from, pending_remote_terminals, master_record_restore};
#[cfg(test)]
use self::session::{take_deferred_remote_terminal};
use self::search::{SearchState, SearchTrigger, subscribe_search_input, new_search_input};
#[cfg(test)]
use self::search::{SearchOutcome};
pub(crate) use self::search::name_search_options;
use self::git::{GitInfo};
use self::files::{FileTree, file_paste_dir, file_location_directory, normalized_file_paths};
pub(crate) use self::files::FileTreeRow;
pub use self::shortcuts::bind_keys;
use crate::backend::Backend;
use crate::chat_pane::{ChatPane, ChatPaneEvent};
use crate::diff_pane::{DiffPane, DiffPaneEvent};
use crate::editor::{EditorEvent, EditorPane, SaveOutcome};
use crate::file_ops::{
    FileClipboard, FileDrag, FileUndo, FileUndoKind, base_name, copy_name, dropped_path_line,
    is_within, join_rel, parent_of, shell_kind_for,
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
#[cfg(test)]
use crate::search_model::SearchMode;
use crate::search_model::SearchLocation;
use crate::server_backend::ServerFs;
use crate::server_session::ServerSessionKey;
use crate::terminal_pane::TerminalPane;
use crate::tool_panel::ToolPanel;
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
/// Refresh the session actor's 2s drag-hold timeout well before it expires.
const PTY_DRAG_HOLD_REFRESH: Duration = Duration::from_millis(500);
static LAYOUT_ID_COUNTER: AtomicU64 = AtomicU64::new(1);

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
mod workspace;
mod session;
mod workspace_events;
mod search;
mod git;
mod files;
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
    server_events: workspace_events::SubscriptionState,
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

            server_events: workspace_events::SubscriptionState::default(),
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

    fn current_server_backend(&self) -> Option<ServerFs> {
        self.current_space()
            .and_then(Space::backend)
            .cloned()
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

#[cfg(test)]
mod deferred_restore_tests;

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
        let git = self.git_tool_data(space);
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
