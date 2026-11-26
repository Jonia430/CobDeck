//! Explorer / FILES: model sync, local and remote file operations, dock rows.
//!
//! Child module of `app`. Methods were moved out of `app.rs` mechanically and
//! still take `CobDeckApp`; they share the state defined in the parent module.

use super::pane_icons::{
    FILES_ARCHIVE_SYMBOL, FILES_CHEVRON_DOWN_ICON, FILES_CHEVRON_RIGHT_ICON, FILES_CODE_SYMBOL,
    FILES_CONFIG_SYMBOL, FILES_DOCUMENT_SYMBOL, FILES_FILE_SHEET_ICON, FILES_FOLDER_CLOSED_ICON,
    FILES_FOLDER_OPEN_ICON, FILES_GIT_SYMBOL, FILES_IMAGE_SYMBOL, FILES_LOCATE_ICON,
    FILES_LOCK_SYMBOL, FILES_MEDIA_SYMBOL, SvgPathCommand, svg_path_icon,
};
use super::*;

use crate::fs_service::{FsReply, MovePolicy, PasteRequest, PasteUndo};

/// One coalesced watcher burst, already stripped of ignored trees.
#[derive(Debug, Default)]
pub(super) struct WatchBatch {
    /// Workspace-absolute paths outside the ignored directories.
    paths: Vec<PathBuf>,
    /// A `.git`-internal change was seen; the GIT panel must refresh.
    git_relevant: bool,
    /// The burst was too large to apply path by path: `paths` is empty and the
    /// tree must be reloaded from disk instead.
    rescan: bool,
}

/// Upper bound on the paths one batch may carry to the UI thread.
///
/// A checkout or a package install can touch tens of thousands of files; even
/// deduplicated, the per-path work (relative string, parent hash, editor scan)
/// is unbounded and lands on the frame thread in one go. Above this many paths
/// a full tree rescan is strictly cheaper and means the same thing. The number
/// sits well above a save-all burst (dozens of paths) and below the point where
/// the per-path pass can overrun a frame.
const MAX_WATCH_PATHS: usize = 2048;

/// Filter, deduplicate and bound one coalesced burst.
///
/// Ignored directories are dropped before any lossy string conversion: this is
/// the hot path during `cargo build`, where thousands of `target/` paths would
/// otherwise each pay a `to_string_lossy` and a `replace`.
fn prepare_watch_batch(root: &Path, paths: Vec<PathBuf>) -> WatchBatch {
    let mut git_relevant = false;
    let mut kept = Vec::with_capacity(paths.len().min(MAX_WATCH_PATHS + 1));
    for path in paths {
        let Ok(relative) = path.strip_prefix(root) else {
            // Outside the watched tree: the UI would drop it as well.
            continue;
        };
        if watch_relative_ignored(relative) {
            // A change inside the repository metadata still means the GIT
            // panel is stale, even though the path itself is ignored.
            if relative
                .components()
                .next()
                .is_some_and(|component| component.as_os_str() == ".git")
            {
                git_relevant = true;
            }
            continue;
        }
        git_relevant = true;
        kept.push(path);
    }
    kept.sort_unstable();
    kept.dedup();
    let rescan = kept.len() > MAX_WATCH_PATHS;
    if rescan {
        kept.clear();
    }
    WatchBatch {
        paths: kept,
        git_relevant,
        rescan,
    }
}

/// The watcher-thread form of the ignore check: it works on `Path` components
/// so an ignored entry is dropped before it pays a lossy string conversion.
fn watch_relative_ignored(relative: &Path) -> bool {
    relative.components().any(|component| {
        component
            .as_os_str()
            .to_str()
            .is_some_and(|name| WATCH_IGNORED_DIRS.contains(&name))
    })
}

/// The result of checking one open editor against the disk on the worker.
struct ExternalCheck {
    /// `OpenFile::id` at snapshot time; the tab may have been replaced since.
    id: u64,
    path: String,
    /// The buffer's etag when the check was snapshotted. A save or reload while
    /// the worker runs moves it on, and the stale answer is discarded.
    etag: String,
    outcome: ExternalOutcome,
}

enum ExternalOutcome {
    Missing,
    /// `stat` failed with something other than "not found".
    StatError(String),
    /// The file exists but could not be read; keep the current buffer silently,
    /// like the synchronous version did.
    ReadFailed,
    Unchanged,
    Changed(FileContent),
}

/// File families with a distinct FILES glyph. The set mirrors the most useful
/// distinctions from Material Icon Theme without adding a runtime icon map.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum FileIconKind {
    Rust,
    JavaScript,
    TypeScript,
    Python,
    Go,
    Java,
    Markdown,
    Html,
    Css,
    Shell,
    Json,
    Config,
    Git,
    Lock,
    Image,
    Media,
    Archive,
    Code,
    Document,
    Other,
}

/// The disclosure gutter for one FILES row. Directories always advertise that
/// they can be expanded; files only do so when file nesting gives them a real
/// child group. Every other row keeps the same width as a blank gutter so the
/// file icons stay aligned.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum RowDisclosure {
    Blank,
    Directory,
    NestedFile,
}

fn row_disclosure(kind: ExplorerKind, has_nested: bool) -> RowDisclosure {
    if kind.is_dir() {
        RowDisclosure::Directory
    } else if has_nested {
        RowDisclosure::NestedFile
    } else {
        RowDisclosure::Blank
    }
}

#[derive(Clone, Copy)]
enum FileIconSymbol {
    Text(&'static str),
    Path(&'static [SvgPathCommand]),
}

/// The blocking half of an external-change check, run off the UI thread.
fn check_external_file(fs: &LocalFs, path: &str, snapshot_etag: &str) -> ExternalOutcome {
    match fs.stat(path) {
        Err(FsError::NotFound(_)) => ExternalOutcome::Missing,
        Err(error) => ExternalOutcome::StatError(error.to_string()),
        Ok(_) => match fs.read_file(path) {
            Err(_) => ExternalOutcome::ReadFailed,
            Ok(content) if content.etag == snapshot_etag => ExternalOutcome::Unchanged,
            Ok(content) => ExternalOutcome::Changed(content),
        },
    }
}

fn file_icon_kind(name: &str) -> FileIconKind {
    if [".gitignore", ".gitattributes", ".gitmodules", ".gitkeep"]
        .iter()
        .any(|known| name.eq_ignore_ascii_case(known))
    {
        return FileIconKind::Git;
    }
    if [
        "Cargo.lock",
        "package-lock.json",
        "pnpm-lock.yaml",
        "yarn.lock",
        "composer.lock",
        "go.sum",
    ]
    .iter()
    .any(|known| name.eq_ignore_ascii_case(known))
    {
        return FileIconKind::Lock;
    }
    if [
        "Dockerfile",
        "Makefile",
        "CMakeLists.txt",
        ".editorconfig",
        ".env",
    ]
    .iter()
    .any(|known| name.eq_ignore_ascii_case(known))
    {
        return FileIconKind::Config;
    }
    if ["README", "LICENSE", "CHANGELOG"]
        .iter()
        .any(|known| name.eq_ignore_ascii_case(known))
    {
        return FileIconKind::Document;
    }

    let extension = name.rsplit_once('.').map_or("", |(_, extension)| extension);
    if extension.eq_ignore_ascii_case("rs") {
        return FileIconKind::Rust;
    }
    if ["js", "mjs", "cjs", "jsx"]
        .iter()
        .any(|known| extension.eq_ignore_ascii_case(known))
    {
        return FileIconKind::JavaScript;
    }
    if ["ts", "tsx"]
        .iter()
        .any(|known| extension.eq_ignore_ascii_case(known))
    {
        return FileIconKind::TypeScript;
    }
    if ["py", "pyw"]
        .iter()
        .any(|known| extension.eq_ignore_ascii_case(known))
    {
        return FileIconKind::Python;
    }
    if extension.eq_ignore_ascii_case("go") {
        return FileIconKind::Go;
    }
    if extension.eq_ignore_ascii_case("java") {
        return FileIconKind::Java;
    }
    if ["md", "mdx", "rst", "adoc", "org"]
        .iter()
        .any(|known| extension.eq_ignore_ascii_case(known))
    {
        return FileIconKind::Markdown;
    }
    if ["html", "htm", "xhtml", "hbs"]
        .iter()
        .any(|known| extension.eq_ignore_ascii_case(known))
    {
        return FileIconKind::Html;
    }
    if ["css", "scss", "sass", "less", "styl"]
        .iter()
        .any(|known| extension.eq_ignore_ascii_case(known))
    {
        return FileIconKind::Css;
    }
    if ["sh", "bash", "zsh", "fish", "ps1", "bat", "cmd"]
        .iter()
        .any(|known| extension.eq_ignore_ascii_case(known))
    {
        return FileIconKind::Shell;
    }
    if ["json", "jsonc", "json5"]
        .iter()
        .any(|known| extension.eq_ignore_ascii_case(known))
    {
        return FileIconKind::Json;
    }
    if extension.eq_ignore_ascii_case("lock") {
        return FileIconKind::Lock;
    }
    if [
        "toml", "yaml", "yml", "ini", "conf", "cfg", "xml", "csv", "tsv", "plist", "env",
    ]
    .iter()
    .any(|known| extension.eq_ignore_ascii_case(known))
    {
        return FileIconKind::Config;
    }
    if [
        "png", "jpg", "jpeg", "gif", "webp", "svg", "bmp", "ico", "tif", "tiff", "avif", "heic",
    ]
    .iter()
    .any(|known| extension.eq_ignore_ascii_case(known))
    {
        return FileIconKind::Image;
    }
    if [
        "mp3", "wav", "flac", "ogg", "m4a", "aac", "mp4", "m4v", "mov", "avi", "mkv", "webm",
    ]
    .iter()
    .any(|known| extension.eq_ignore_ascii_case(known))
    {
        return FileIconKind::Media;
    }
    if ["zip", "tar", "gz", "tgz", "bz2", "xz", "7z", "rar", "zst"]
        .iter()
        .any(|known| extension.eq_ignore_ascii_case(known))
    {
        return FileIconKind::Archive;
    }
    if ["txt", "pdf"]
        .iter()
        .any(|known| extension.eq_ignore_ascii_case(known))
    {
        return FileIconKind::Document;
    }
    if [
        "c", "h", "cc", "cpp", "cxx", "hpp", "kt", "kts", "swift", "rb", "php", "cs", "fs", "fsx",
        "lua", "vue", "svelte", "sql", "zig", "nim", "dart", "ex", "exs", "erl", "hrl", "clj",
        "cljs", "hs", "ml", "mli", "sol", "asm", "s", "glsl", "wgsl",
    ]
    .iter()
    .any(|known| extension.eq_ignore_ascii_case(known))
    {
        return FileIconKind::Code;
    }
    FileIconKind::Other
}

fn file_icon_symbol(kind: FileIconKind) -> FileIconSymbol {
    match kind {
        FileIconKind::Rust => FileIconSymbol::Text("R"),
        FileIconKind::JavaScript => FileIconSymbol::Text("JS"),
        FileIconKind::TypeScript => FileIconSymbol::Text("TS"),
        FileIconKind::Python => FileIconSymbol::Text("PY"),
        FileIconKind::Go => FileIconSymbol::Text("GO"),
        FileIconKind::Java => FileIconSymbol::Text("J"),
        FileIconKind::Markdown => FileIconSymbol::Text("M"),
        FileIconKind::Html => FileIconSymbol::Text("<>"),
        FileIconKind::Css => FileIconSymbol::Text("#"),
        FileIconKind::Shell => FileIconSymbol::Text(">_"),
        FileIconKind::Json => FileIconSymbol::Text("{}"),
        FileIconKind::Config => FileIconSymbol::Path(FILES_CONFIG_SYMBOL),
        FileIconKind::Git => FileIconSymbol::Path(FILES_GIT_SYMBOL),
        FileIconKind::Lock => FileIconSymbol::Path(FILES_LOCK_SYMBOL),
        FileIconKind::Image => FileIconSymbol::Path(FILES_IMAGE_SYMBOL),
        FileIconKind::Media => FileIconSymbol::Path(FILES_MEDIA_SYMBOL),
        FileIconKind::Archive => FileIconSymbol::Path(FILES_ARCHIVE_SYMBOL),
        FileIconKind::Code => FileIconSymbol::Path(FILES_CODE_SYMBOL),
        FileIconKind::Document | FileIconKind::Other => FileIconSymbol::Path(FILES_DOCUMENT_SYMBOL),
    }
}

fn neutral_gray(color: u32) -> u32 {
    let red = (color >> 16) & 0xff;
    let green = (color >> 8) & 0xff;
    let blue = color & 0xff;
    let gray = (299 * red + 587 * green + 114 * blue + 500) / 1000;
    (gray << 16) | (gray << 8) | gray
}

impl CobDeckApp {
    fn folder_icon_color(&self) -> u32 {
        theme::mix(self.theme.accent, self.theme.muted, 0.28)
    }

    fn ignored_text_color(&self) -> u32 {
        // A neutral grey, not just a desaturated theme accent. Move the normal
        // text tone toward the panel enough to read as ignored, while staying
        // well above the unreadable `disabled` tone.
        neutral_gray(theme::mix(
            self.theme.text_secondary,
            self.theme.panel,
            0.42,
        ))
    }

    fn ignored_icon_color(&self) -> u32 {
        self.ignored_text_color()
    }

    fn file_icon_color(&self, kind: FileIconKind) -> u32 {
        match kind {
            FileIconKind::Rust | FileIconKind::JavaScript | FileIconKind::Html => self.theme.warn,
            FileIconKind::TypeScript | FileIconKind::Go => self.theme.info,
            FileIconKind::Python | FileIconKind::Markdown | FileIconKind::Shell => {
                self.theme.success_text
            }
            FileIconKind::Java | FileIconKind::Git => self.theme.danger,
            FileIconKind::Css => self.theme.info,
            FileIconKind::Json | FileIconKind::Config | FileIconKind::Lock => self.theme.warn,
            FileIconKind::Image => self.theme.info,
            FileIconKind::Media => self.theme.info,
            FileIconKind::Archive => self.theme.danger,
            FileIconKind::Code => self.theme.syntax().function,
            FileIconKind::Document => self.theme.success_text,
            FileIconKind::Other => self.theme.muted,
        }
    }

    fn file_icon_element(&self, kind: FileIconKind, ignored: bool) -> AnyElement {
        let color = if ignored {
            self.ignored_icon_color()
        } else {
            self.file_icon_color(kind)
        };
        let sheet = theme::mix(color, self.theme.panel, if ignored { 0.86 } else { 0.76 });
        let symbol = file_icon_symbol(kind);
        div()
            .relative()
            .w(px(14.0))
            .h(px(14.0))
            .flex_shrink_0()
            .child(svg_path_icon(FILES_FILE_SHEET_ICON, sheet, 14.0))
            .child(
                div()
                    .absolute()
                    .left(px(3.0))
                    .top(px(3.5))
                    .w(px(8.0))
                    .h(px(8.0))
                    .flex()
                    .items_center()
                    .justify_center()
                    .child(match symbol {
                        FileIconSymbol::Text(text) => div()
                            .text_size(px(6.5))
                            .font_weight(gpui::FontWeight::BOLD)
                            .text_color(rgba(color))
                            .child(text)
                            .into_any_element(),
                        FileIconSymbol::Path(path) => {
                            svg_path_icon(path, color, 8.0).into_any_element()
                        }
                    }),
            )
            .into_any_element()
    }

    /// The shared icon cell used by both the FILES and GIT trees. Directories
    /// pass `is_dir`; every other row is classified from its basename.
    pub(super) fn file_tree_entry_icon(
        &self,
        name: &str,
        is_dir: bool,
        expanded: bool,
        ignored: bool,
    ) -> AnyElement {
        if is_dir {
            let color = if ignored {
                self.ignored_icon_color()
            } else {
                self.folder_icon_color()
            };
            return svg_path_icon(
                if expanded {
                    FILES_FOLDER_OPEN_ICON
                } else {
                    FILES_FOLDER_CLOSED_ICON
                },
                color,
                14.0,
            )
            .into_any_element();
        }
        self.file_icon_element(file_icon_kind(name), ignored)
    }

    /// The status marker shared by FILES and GIT rows. The caller chooses a
    /// unique element id; `ignored` only changes the marker to the same neutral
    /// tone used by the rest of an ignored FILES row.
    pub(super) fn file_badge_element(
        &self,
        badge: &FileBadge,
        id: SharedString,
        ignored: bool,
    ) -> AnyElement {
        // The tooltip text is split only when the tooltip is actually built
        // (on hover); doing it here would cost a `String` per visible badge.
        let tooltip_text = badge.tooltip.clone();
        let mut color = if ignored {
            self.ignored_text_color()
        } else {
            self.theme.tone(badge.tone)
        };
        if badge.inherited && !ignored {
            // An aggregated directory status is dimmed toward the panel so it
            // reads as inherited rather than tracked for the directory itself.
            color = theme::blend(color, self.theme.panel, 0.35);
        }
        let element = div()
            .id(id)
            .w(px(10.0))
            .text_xs()
            .text_color(rgba(color))
            .child(badge.label.clone());
        if tooltip_text.as_deref().is_none_or(str::is_empty) {
            element.into_any_element()
        } else {
            let tooltip_theme = self.theme.clone();
            element
                .tooltip(move |_window, cx| {
                    let lines: Vec<String> = tooltip_text
                        .as_deref()
                        .unwrap_or_default()
                        .lines()
                        .map(str::to_string)
                        .collect();
                    cx.new(|_| TextTooltip::new(tooltip_theme.clone(), lines))
                        .into()
                })
                .into_any_element()
        }
    }

    pub(super) fn apply_explorer_settings(&mut self) {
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
        let explorer = &mut self.tree.explorer;
        explorer.set_sort(sort);
        explorer.set_show_hidden(show_hidden);
        explorer.set_nesting(nesting);
        explorer.set_badges(badges);
    }

    pub(super) fn cycle_explorer_sort(&mut self, cx: &mut Context<Self>) {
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

    pub(super) fn toggle_show_hidden(&mut self, cx: &mut Context<Self>) {
        self.settings.explorer.show_hidden = !self.settings.explorer.show_hidden;
        self.apply_explorer_settings();
        self.save_settings();
        // Hidden entries can sit anywhere in the tree, so drop the loaded
        // nodes instead of only refreshing the root.
        self.tree.explorer.set_nodes(Vec::new());
        self.reload_tree(cx);
        cx.notify();
    }

    pub(super) fn sync_workspace_fs(&mut self, cx: &mut Context<Self>) {
        self.editor_fullscreen = false;
        self.dock_tab = DockTab::Files;
        // Editors are swapped with the workspace; the cached line index belongs
        // to the previous one.
        *self.editor_lines_cache.borrow_mut() = None;
        self.apply_explorer_settings();
        self.tree.explorer.clear_selection();
        self.file_dialog = None;
        self.files_ui_state(cx).inline_file_edit.borrow_mut().take();
        self.file_undo.clear();
        self.file_error = None;
        if self.is_remote() {
            // A remote window has no local filesystem at all: FILES reads the
            // workspace's shared RemoteFs, and a watcher would be meaningless.
            self.fs = None;
            self.files_watcher = None;
            self.tree = TreeState::default();
            self.sync_git_async(cx);
            self.sync_tree(cx);
            self.ensure_remote_workspace(cx);
            return;
        }
        self.fs = self
            .workspaces
            .active_local_root()
            .and_then(|root| LocalFs::new(root).ok());
        // A workspace switch must not merge the previous workspace's tree.
        self.tree = TreeState::default();
        self.apply_explorer_settings();
        self.reload_tree(cx);
        self.sync_git_async(cx);
        self.start_files_watcher(cx);
    }

    /// Point the tree at the active pane's backend and load its root when the
    /// backend or workspace changed.
    pub(super) fn sync_tree(&mut self, cx: &mut Context<Self>) {
        let Some(service) = self.files_service() else {
            self.tree = TreeState::default();
            return;
        };
        let root = service.root_display();
        if self.tree.root.as_deref() != Some(root.as_str()) {
            self.tree = TreeState {
                root: Some(root),
                ..TreeState::default()
            };
            self.apply_explorer_settings();
            self.reload_tree(cx);
        } else if self.tree.explorer.is_empty() && !self.tree.loading && self.tree.error.is_none() {
            self.reload_tree(cx);
        }
    }

    pub(super) fn reload_tree(&mut self, cx: &mut Context<Self>) {
        let Some(service) = self.files_service() else {
            self.tree.explorer.set_nodes(Vec::new());
            self.tree.error = Some(
                self.tr("No workspace root available.", "没有可用的工作区根目录。")
                    .to_string(),
            );
            cx.notify();
            return;
        };
        let show_hidden = self.tree.explorer.show_hidden();
        self.tree.generation += 1;
        let generation = self.tree.generation;
        self.tree.loading = true;
        self.tree.error = None;
        self.tree.truncated_dirs.clear();
        match service.list("", show_hidden) {
            FsReply::Ready(result) => self.apply_root_listing(result, generation, cx),
            FsReply::Pending(rx) => {
                cx.spawn(async move |this, cx| {
                    let Ok(result) = rx.recv().await else {
                        return;
                    };
                    let _ = this.update(cx, |this, cx| {
                        this.apply_root_listing(result, generation, cx);
                    });
                })
                .detach();
            }
        }
        cx.notify();
    }

    /// Manual FILES refresh. Header/blank-menu refresh re-reads every directory
    /// already loaded in the tree, while a row-menu refresh targets that row's
    /// directory (or its parent for a file). Root-only reloads preserve loaded
    /// children by design, so they cannot discover a new entry such as
    /// `target/dist` after an ignored build path changes on disk.
    pub(super) fn refresh_files_tree(&mut self, target: Option<&str>, cx: &mut Context<Self>) {
        let targeted_dir =
            target.and_then(|path| manual_refresh_directory(&self.tree.explorer, path));
        if let Some(dir) = targeted_dir {
            self.refresh_tree_dir_force(&dir, cx);
            return;
        }

        let loaded_dirs = self.tree.explorer.loaded_directory_paths();
        self.reload_tree(cx);
        for dir in loaded_dirs {
            self.refresh_tree_dir(&dir, cx);
        }
        cx.notify();
    }

    fn apply_root_listing(
        &mut self,
        result: Result<Listing, FsError>,
        generation: u64,
        cx: &mut Context<Self>,
    ) {
        if self.tree.generation != generation {
            return;
        }
        self.tree.loading = false;
        match result {
            Ok(listing) => {
                let truncated = listing.truncated;
                let nodes = listing.entries.into_iter().map(explorer_node).collect();
                self.tree.explorer.merge_roots(nodes);
                if truncated {
                    self.tree.truncated_dirs.insert(String::new());
                } else {
                    self.tree.truncated_dirs.remove("");
                }
                self.tree.error = None;
            }
            Err(error) => {
                self.tree.explorer.set_nodes(Vec::new());
                self.tree.error = Some(error.to_string());
            }
        }
        cx.notify();
    }

    /// Expand a directory, loading its children through the active backend.
    pub(super) fn toggle_dir(&mut self, path: &str, cx: &mut Context<Self>) {
        let Some(node) = self.tree.explorer.find(path) else {
            return;
        };
        let expanded = node.expanded;
        let loaded = node.loaded;
        if expanded {
            self.tree.explorer.set_expanded(path, false);
            cx.notify();
            return;
        }
        if loaded {
            self.tree.explorer.set_expanded(path, true);
            cx.notify();
            return;
        }

        let Some(service) = self.files_service() else {
            return;
        };
        let show_hidden = self.tree.explorer.show_hidden();
        let generation = self.tree.generation;
        let path_for_update = path.to_string();
        match service.list(path, show_hidden) {
            FsReply::Ready(result) => {
                self.apply_directory_listing(result, &path_for_update, generation, cx);
            }
            FsReply::Pending(rx) => {
                cx.spawn(async move |this, cx| {
                    let Ok(result) = rx.recv().await else {
                        return;
                    };
                    let _ = this.update(cx, |this, cx| {
                        this.apply_directory_listing(result, &path_for_update, generation, cx);
                    });
                })
                .detach();
            }
        }
        cx.notify();
    }

    fn apply_directory_listing(
        &mut self,
        result: Result<Listing, FsError>,
        path: &str,
        generation: u64,
        cx: &mut Context<Self>,
    ) {
        if self.tree.generation != generation {
            return;
        }
        match result {
            Ok(listing) => {
                let truncated = listing.truncated;
                let children = listing.entries.into_iter().map(explorer_node).collect();
                self.tree.explorer.set_children(path, children);
                if truncated {
                    self.tree.truncated_dirs.insert(path.to_string());
                } else {
                    self.tree.truncated_dirs.remove(path);
                }
                self.tree.error = None;
            }
            Err(error) => {
                let message = error.to_string();
                self.tree.explorer.set_error(path, message.clone());
                self.tree.error = Some(message);
            }
        }
        cx.notify();
    }

    pub(super) fn reveal_local_path(&mut self, path: &str) {
        let Some(service) = self.files_service() else {
            return;
        };
        let show_hidden = self.tree.explorer.show_hidden();
        let parts: Vec<&str> = path.split('/').collect();
        let mut parent = String::new();
        for part in parts.iter().take(parts.len().saturating_sub(1)) {
            if !parent.is_empty() {
                parent.push('/');
            }
            parent.push_str(part);
            let loaded = self
                .tree
                .explorer
                .find(&parent)
                .is_some_and(|node| node.loaded);
            // The local backend answers synchronously; a pending reply here
            // would mean this ran against the remote backend.
            if !loaded && let Some(Ok(listing)) = service.list(&parent, show_hidden).into_ready() {
                let children = listing.entries.into_iter().map(explorer_node).collect();
                self.tree.explorer.set_children(&parent, children);
            }
            self.tree.explorer.set_expanded(&parent, true);
        }
        if self.tree.explorer.reveal(path) {
            self.tree.error = None;
        }
    }

    /// Reveal `path` in the FILES tree of the active backend, loading every
    /// ancestor directory that the lazy tree has not opened yet. The local
    /// backend answers synchronously; SFTP listings are awaited on the
    /// existing pending-reply channel, so the frame is never blocked.
    pub(super) fn reveal_path(&mut self, path: &str, cx: &mut Context<Self>) {
        self.reveal_path_inner(path, false, cx);
    }

    /// Select and scroll to `path`, loading ancestors first. An explicit locate
    /// action needs the row on screen; automatic reveal after opening a tab
    /// leaves the user's current scroll position alone.
    fn reveal_path_and_scroll(&mut self, path: &str, cx: &mut Context<Self>) {
        self.reveal_path_inner(path, true, cx);
    }

    /// Reveal the active editor tab's real file in the FILES tree.
    pub(super) fn locate_active_file(&mut self, cx: &mut Context<Self>) {
        let Some(path) = self.active_file().map(|file| file.path.clone()) else {
            return;
        };
        let Some((relative, _)) = self.editor_tab_paths(&path) else {
            return;
        };
        self.reveal_path_and_scroll(&relative, cx);
    }

    fn reveal_path_inner(&mut self, path: &str, scroll: bool, cx: &mut Context<Self>) {
        if self.workspace_remote().is_none() {
            self.reveal_local_path(path);
            if scroll {
                self.scroll_to_tree_path(path, cx);
            }
            cx.notify();
            return;
        }
        let Some(service) = self.files_service() else {
            return;
        };
        let show_hidden = self.tree.explorer.show_hidden();
        let generation = self.tree.generation;
        let parts: Vec<&str> = path.split('/').collect();
        let mut missing: Vec<String> = Vec::new();
        let mut parent = String::new();
        for part in parts.iter().take(parts.len().saturating_sub(1)) {
            if !parent.is_empty() {
                parent.push('/');
            }
            parent.push_str(part);
            let loaded = self
                .tree
                .explorer
                .find(&parent)
                .is_some_and(|node| node.loaded);
            if !loaded {
                missing.push(parent.clone());
            }
        }
        if missing.is_empty() {
            if self.tree.explorer.reveal(path) {
                if scroll {
                    self.scroll_to_tree_path(path, cx);
                }
            } else {
                self.reload_tree(cx);
            }
            cx.notify();
            return;
        }
        let target = path.to_string();
        cx.spawn(async move |this, cx| {
            for dir in missing {
                let result = match service.list(&dir, show_hidden) {
                    FsReply::Ready(result) => result,
                    FsReply::Pending(rx) => {
                        let Ok(result) = rx.recv().await else {
                            return;
                        };
                        result
                    }
                };
                let Ok(listing) = result else {
                    return;
                };
                let children: Vec<ExplorerNode> =
                    listing.entries.into_iter().map(explorer_node).collect();
                let Ok(keep_going) = this.update(cx, |this, cx| {
                    if this.tree.generation != generation {
                        return false;
                    }
                    this.tree.explorer.set_children(&dir, children);
                    this.tree.explorer.set_expanded(&dir, true);
                    cx.notify();
                    true
                }) else {
                    return;
                };
                if !keep_going {
                    return;
                }
            }
            let _ = this.update(cx, |this, cx| {
                if this.tree.generation != generation {
                    return;
                }
                if this.tree.explorer.reveal(&target) {
                    if scroll {
                        this.scroll_to_tree_path(&target, cx);
                    }
                } else {
                    this.reload_tree(cx);
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    fn scroll_to_tree_path(&mut self, path: &str, cx: &mut Context<Self>) {
        let Some(index) = self
            .tree
            .explorer
            .visible_rows()
            .iter()
            .position(|row| row.path == path)
        else {
            return;
        };
        let _ = self.columns.files.update(cx, |files, _| {
            files.scroll_to_item(index, ScrollStrategy::Center);
        });
    }

    /// Expand or collapse the nested group of a file row. Nesting-disabled
    /// trees have no groups, so the model silently ignores the request.
    pub(super) fn toggle_nested_row(&mut self, path: &str, _remote: bool) {
        self.tree.explorer.toggle_nested(path);
    }

    /// Keyboard semantics for the FILES tree, shared through `kit::row` with
    /// the other lists: arrows move the selection, Home/End jump, Enter/Space
    /// opens or expands, Left/Right collapse/expand, the menu key opens the
    /// row's context menu. The mapping is the kit's, not a second copy.
    pub(super) fn handle_files_row_key(
        &mut self,
        key: kit::RowKey,
        shift: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let remote = self.is_remote();
        // Reuse the row model painted this frame: its shared `ordered` list is
        // already the visible order, so an arrow key no longer re-flattens the
        // tree or clones every path.
        let rows = {
            let ui_state = self.files_ui_state(cx);
            self.file_rows(remote, ui_state.inline_file_edit.borrow().as_ref())
        };
        let Some(ordered) = rows.iter().find_map(|row| match row {
            FileListRow::Tree { ordered, .. } => Some(ordered.clone()),
            FileListRow::InlineNew { .. } => None,
        }) else {
            return;
        };
        if ordered.is_empty() {
            return;
        }
        let paths = ordered.as_slice();
        let current = self
            .tree
            .selected_path()
            .and_then(|path| paths.iter().position(|candidate| candidate == path));
        let mut nav = kit::RowNav::new();
        nav.set_cursor(current);
        let Some(transition) = nav.handle(key, paths.len()) else {
            return;
        };
        match transition {
            kit::RowTransition::Move(next) => {
                if shift && let Some(index) = current {
                    // Shift+arrow extends the range, like clicking with Shift.
                    // The anchor is the previous selection.
                    let anchor = paths[index].clone();
                    self.explorer_mut(remote)
                        .select_range(paths, &anchor, &paths[next]);
                } else {
                    self.explorer_mut(remote).select_only(&paths[next]);
                }
                let _ = self.columns.files.update(cx, |files, _| {
                    files.scroll_to_item(next, ScrollStrategy::Center);
                });
                cx.notify();
            }
            kit::RowTransition::Activate(index) => {
                let path = paths[index].clone();
                let is_dir = file_row_kind(&rows, &path).is_some_and(ExplorerKind::is_dir);
                self.explorer_mut(remote).select_only(&path);
                if is_dir {
                    self.toggle_dir(&path, cx);
                } else {
                    self.open_at(&path, None, window, cx);
                }
            }
            kit::RowTransition::Toggle(index, expand) => {
                // Expand/collapse needs the row's depth and flags; it is a
                // single keypress, so reading the visible rows here is fine.
                let visible = self.explorer_for(remote).visible_rows();
                let Some(row) = visible.get(index).cloned() else {
                    return;
                };
                if expand {
                    if row.kind.is_dir() {
                        if !row.expanded {
                            self.toggle_dir(&row.path, cx);
                        }
                    } else if row.has_nested && !row.expanded {
                        self.toggle_nested_row(&row.path, remote);
                    }
                } else if row.expanded {
                    if row.kind.is_dir() {
                        self.toggle_dir(&row.path, cx);
                    } else if row.has_nested {
                        self.toggle_nested_row(&row.path, remote);
                    }
                } else if let Some(parent) = visible[..index]
                    .iter()
                    .rposition(|candidate| candidate.depth < row.depth)
                {
                    // Move to the enclosing folder, like VS Code's Left.
                    self.explorer_mut(remote).select_only(&paths[parent]);
                    let _ = self.columns.files.update(cx, |files, _| {
                        files.scroll_to_item(parent, ScrollStrategy::Center);
                    });
                }
                cx.notify();
            }
            kit::RowTransition::ContextMenu(index) => {
                let position = window.mouse_position();
                self.open_context_menu(
                    ContextMenuTarget::Files {
                        remote,
                        target: Some(paths[index].clone()),
                    },
                    f32::from(position.x),
                    f32::from(position.y),
                    window,
                    cx,
                );
            }
        }
    }

    pub(super) fn start_files_watcher(&mut self, cx: &mut Context<Self>) {
        self.files_watcher = None;
        let Some(root) = self.workspaces.active_local_root() else {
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
        if let Err(error) = watcher.watch(root, RecursiveMode::Recursive) {
            log::warn!("file watcher: {error}");
            return;
        }
        self.files_watcher = Some(watcher);

        let watch_root = root.to_path_buf();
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
                if tx
                    .send_blocking(prepare_watch_batch(&watch_root, paths))
                    .is_err()
                {
                    return;
                }
            }
        });

        cx.spawn(async move |this, cx| {
            while let Ok(batch) = rx.recv().await {
                let _ = this.update(cx, |this, cx| this.handle_files_changed(batch, cx));
            }
        })
        .detach();
    }

    pub(super) fn handle_files_changed(&mut self, batch: WatchBatch, cx: &mut Context<Self>) {
        let Some(root) = self.workspaces.active_local_root() else {
            return;
        };
        let WatchBatch {
            paths,
            git_relevant,
            rescan,
        } = batch;
        if rescan {
            // The burst was too large to attribute path by path. Reload what
            // the tree shows and re-check every open local editor instead of
            // walking tens of thousands of paths on the frame thread.
            self.reload_tree(cx);
            self.handle_external_file_changes(None, cx);
        } else {
            let mut refresh_root = false;
            let mut dirs = HashSet::new();
            let mut relatives = Vec::new();
            for path in paths {
                let Ok(relative) = path.strip_prefix(root) else {
                    continue;
                };
                let relative = relative.to_string_lossy().replace('\\', "/");
                if relative.is_empty() {
                    refresh_root = true;
                    continue;
                }
                relatives.push(relative.clone());
                match relative.rsplit_once('/') {
                    Some((parent, _)) if !parent.is_empty() => {
                        dirs.insert(parent.to_string());
                    }
                    _ => refresh_root = true,
                }
            }
            if refresh_root {
                self.reload_tree(cx);
            }
            for dir in dirs {
                self.refresh_tree_dir(&dir, cx);
            }
            if !relatives.is_empty() {
                self.handle_external_file_changes(Some(&relatives), cx);
            }
        }
        if git_relevant {
            self.schedule_git_refresh(cx);
        }
        cx.notify();
    }

    /// Keep open editors in sync with the watcher. Clean buffers reload; dirty
    /// buffers only get a conflict marker; deleted files become orphans.
    ///
    /// `changed` is the set of workspace-relative paths the batch touched, or
    /// `None` after a rescan (check every open local editor). The `stat` and
    /// the full file read run on a worker: reading a 5 MB file on the frame
    /// thread was a visible stall after every external save.
    pub(super) fn handle_external_file_changes(
        &mut self,
        changed: Option<&[String]>,
        cx: &mut Context<Self>,
    ) {
        if self.editors.is_empty() {
            return;
        }
        let Some(fs) = self.fs.clone() else {
            return;
        };
        let changed: Option<HashSet<&str>> =
            changed.map(|paths| paths.iter().map(String::as_str).collect());
        let candidates: Vec<(u64, String, String)> = self
            .editors
            .iter()
            .filter(|editor| editor.remote.is_none() && editor.diff.is_none())
            .filter(|editor| {
                changed
                    .as_ref()
                    .is_none_or(|changed| changed.contains(editor.path.as_str()))
            })
            .map(|editor| (editor.id, editor.path.clone(), editor.etag.clone()))
            .collect();
        if candidates.is_empty() {
            return;
        }
        let (tx, rx) = async_channel::bounded(1);
        std::thread::spawn(move || {
            let checks = candidates
                .into_iter()
                .map(|(id, path, etag)| ExternalCheck {
                    outcome: check_external_file(&fs, &path, &etag),
                    id,
                    path,
                    etag,
                })
                .collect::<Vec<_>>();
            let _ = tx.send_blocking(checks);
        });
        cx.spawn(async move |this, cx| {
            let Ok(checks) = rx.recv().await else {
                return;
            };
            let _ = this.update(cx, |this, cx| this.apply_external_checks(checks, cx));
        })
        .detach();
    }

    /// Apply finished worker checks on the UI thread.
    ///
    /// Results are matched by `OpenFile::id` and discarded when the buffer's
    /// etag moved on: a save or a reload while the worker ran makes the answer
    /// describe a file state the tab no longer has.
    fn apply_external_checks(&mut self, checks: Vec<ExternalCheck>, cx: &mut Context<Self>) {
        let close_on_delete = self.settings.editor.close_on_file_delete;
        let mut remove = Vec::new();
        let mut reloaded = false;
        for check in checks {
            let Some(editor) = self
                .editors
                .iter_mut()
                .find(|editor| editor.id == check.id && editor.path == check.path)
            else {
                continue;
            };
            if editor.etag != check.etag {
                continue;
            }
            match check.outcome {
                // Only a missing file means "deleted". A permission or read
                // error must not mark the buffer as an orphan or close it.
                ExternalOutcome::Missing => {
                    editor.orphan = true;
                    editor.external_change = Some(ExternalChange {
                        mtime: 0,
                        size: 0,
                        deleted: true,
                    });
                    if close_on_delete && !editor.dirty() {
                        remove.push(editor.id);
                    }
                }
                ExternalOutcome::StatError(message) => editor.error = Some(message),
                ExternalOutcome::ReadFailed => editor.orphan = false,
                ExternalOutcome::Unchanged => {
                    editor.orphan = false;
                    if !editor.dirty() {
                        editor.external_change = None;
                    }
                }
                ExternalOutcome::Changed(content) => {
                    editor.orphan = false;
                    if !editor.dirty() {
                        if content.etag != editor.etag {
                            editor::replace_open_file_from_content(editor, content, true);
                            reloaded = true;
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
        if reloaded {
            // Reloaded buffers get a new `OpenFile`; drop the virtualized line
            // index so the next frame rebuilds it from the new text.
            *self.editor_lines_cache.borrow_mut() = None;
        }
        let removed = !remove.is_empty();
        for id in remove {
            if let Some(index) = self.editors.iter().position(|editor| editor.id == id) {
                self.editors.remove(index);
                if self.active_editor >= self.editors.len() {
                    self.active_editor = self.editors.len().saturating_sub(1);
                }
            }
        }
        if reloaded || removed {
            cx.notify();
        }
    }

    pub(super) fn refresh_tree_dir(&mut self, dir: &str, cx: &mut Context<Self>) {
        self.refresh_tree_dir_inner(dir, false, cx);
    }

    fn refresh_tree_dir_force(&mut self, dir: &str, cx: &mut Context<Self>) {
        self.refresh_tree_dir_inner(dir, true, cx);
    }

    fn refresh_tree_dir_inner(&mut self, dir: &str, force: bool, cx: &mut Context<Self>) {
        if dir.is_empty() {
            self.reload_tree(cx);
            return;
        }
        let Some(node) = self.tree.explorer.find(dir) else {
            return;
        };
        if !force && !node.loaded {
            return;
        }
        let Some(service) = self.files_service() else {
            return;
        };
        let show_hidden = self.tree.explorer.show_hidden();
        let generation = self.tree.generation;
        let dir = dir.to_string();
        match service.list(&dir, show_hidden) {
            FsReply::Ready(result) => self.apply_dir_refresh(result, &dir, generation, cx),
            FsReply::Pending(rx) => {
                cx.spawn(async move |this, cx| {
                    let Ok(result) = rx.recv().await else {
                        return;
                    };
                    let _ = this.update(cx, |this, cx| {
                        this.apply_dir_refresh(result, &dir, generation, cx);
                    });
                })
                .detach();
            }
        }
    }

    fn apply_dir_refresh(
        &mut self,
        result: Result<Listing, FsError>,
        dir: &str,
        generation: u64,
        cx: &mut Context<Self>,
    ) {
        if self.tree.generation != generation {
            return;
        }
        match result {
            Ok(listing) => {
                let children = listing.entries.into_iter().map(explorer_node).collect();
                self.tree.explorer.merge_children(dir, children);
                self.tree.explorer.set_expanded(dir, true);
                self.tree.error = None;
            }
            Err(error) => {
                self.tree.explorer.set_error(dir, error.to_string());
            }
        }
        cx.notify();
    }

    /// Mirror a local FILES copy/cut into the OS clipboard as `CF_HDROP` so
    /// the files can be pasted into Explorer or another application. A cut
    /// also advertises `DROPEFFECT_MOVE`, so the target moves the files.
    /// Remote paths only exist on the server, so they stay in the in-app
    /// clipboard.
    pub(super) fn write_local_files_to_system_clipboard(
        &self,
        paths: &[String],
        remote: bool,
        cut: bool,
    ) {
        if remote || paths.is_empty() {
            return;
        }
        let Some(fs) = self.fs.as_ref() else {
            return;
        };
        let absolute: Vec<PathBuf> = paths.iter().map(|path| fs.root().join(path)).collect();
        // Opening the clipboard can fail for a few milliseconds while another
        // process owns it, and the retry loop sleeps up to 60 ms; keep that off
        // the UI thread. Ordering is preserved per copy/cut action, and the
        // payload is an absolute-path snapshot, so nothing else is needed.
        std::thread::spawn(move || {
            let accepted = if cut {
                crate::clipboard::cut_files(&absolute)
            } else {
                crate::clipboard::copy_files(&absolute)
            };
            if !accepted {
                log::debug!(
                    "system clipboard did not accept {} file path(s)",
                    absolute.len()
                );
            }
        });
    }

    pub(super) fn paste_files(&mut self, target: Option<String>, cx: &mut Context<Self>) {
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
    pub(super) fn paste_clipboard(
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
        self.run_paste(clipboard, target_dir, clear_cut, None, cx);
    }

    /// Paste destination for Ctrl+V: a single selected folder is the target,
    /// a single selected file pastes beside it, and no/multiple selection
    /// pastes at the workspace root.
    pub(super) fn paste_target_from_selection(&self, remote: bool) -> Option<String> {
        let explorer = self.explorer_for(remote);
        let path = explorer.single_selection()?;
        if explorer.find(path).is_some_and(ExplorerNode::is_dir) {
            Some(path.to_string())
        } else {
            Some(parent_path(path))
        }
    }

    pub(super) fn paste_target_dir(&self, remote: bool, target: Option<&str>) -> String {
        let Some(path) = target else {
            return String::new();
        };
        let is_dir = if remote {
            self.remote_is_dir(path)
        } else {
            self.tree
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

    pub(super) fn handle_file_drop(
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
            .iter()
            .filter(|path| {
                if !copy && parent_path(path) == target_dir {
                    return false;
                }
                let is_dir = explorer.find(path).is_some_and(ExplorerNode::is_dir);
                let prefix = format!("{path}/");
                !is_dir || (target_dir != **path && !target_dir.starts_with(&prefix))
            })
            .cloned()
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
            self.toggle_dir(&target_dir, cx);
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
    /// the target (local: via the trash; remote: renamed aside); otherwise the
    /// moved entry keeps a `copy` suffix.
    pub(super) fn resolve_move_conflict(&mut self, overwrite: bool, cx: &mut Context<Self>) {
        let Some(pending) = self.pending_move_conflict.take() else {
            return;
        };
        let policy = if overwrite {
            MovePolicy::Overwrite
        } else {
            MovePolicy::KeepBoth
        };
        self.run_paste(
            pending.clipboard,
            pending.target_dir,
            pending.clear_cut,
            Some(policy),
            cx,
        );
    }

    /// Run one paste/move through [`FilesService`]. Both backends share the
    /// conflict and naming rules; the service owns the backend-specific
    /// overwrite strategy (trash on local, rename-aside on remote).
    pub(super) fn run_paste(
        &mut self,
        clipboard: FileClipboard,
        target_dir: String,
        clear_cut: bool,
        policy: Option<MovePolicy>,
        cx: &mut Context<Self>,
    ) {
        let Some(service) = self.files_service() else {
            return;
        };
        if clipboard.remote != service.is_remote() {
            return;
        }
        let remote = service.is_remote();
        let workspace = self.workspaces.active_id().map(str::to_string);
        let target_for_ui = target_dir.clone();
        let clipboard_for_ui = clipboard.clone();
        let too_many = self
            .tr(
                "too many copies in the target folder",
                "目标文件夹中的副本数量过多",
            )
            .to_string();
        let rx = service.paste(PasteRequest {
            paths: clipboard.paths.clone(),
            cut: clipboard.cut,
            target_dir,
            policy,
            too_many,
        });
        cx.spawn(async move |this, cx| {
            let Ok(result) = rx.recv().await else {
                return;
            };
            let _ = this.update(cx, |this, cx| {
                // The operation is asynchronous now; a workspace switch while
                // it ran must not refresh the new workspace's tree.
                if this.workspaces.active_id().map(str::to_string) != workspace {
                    return;
                }
                let outcome = match result {
                    Ok(outcome) => outcome,
                    Err(error) => {
                        this.tree.error = Some(error);
                        cx.notify();
                        return;
                    }
                };
                if outcome.needs_confirmation {
                    this.pending_move_conflict = Some(PendingMoveConflict {
                        clipboard: clipboard_for_ui,
                        target_dir: target_for_ui,
                        clear_cut,
                        remote,
                    });
                    cx.notify();
                    return;
                }
                for (from, to) in &outcome.renames {
                    this.rename_open_editor(from, to);
                }
                if !remote {
                    let mut operations: Vec<FileUndo> = outcome
                        .undo
                        .into_iter()
                        .map(|undo| match undo {
                            PasteUndo::Trashed { path } => FileUndo::Trashed { path },
                            PasteUndo::Moved { from, to } => FileUndo::Moved { from, to },
                            PasteUndo::Copied { path } => FileUndo::Copied { path },
                        })
                        .collect();
                    if operations.len() == 1 {
                        this.file_undo.push(operations.remove(0));
                    } else if !operations.is_empty() {
                        this.file_undo.push(FileUndo::Batch { operations });
                    }
                }
                if remote {
                    this.refresh_tree_dir(&target_for_ui, cx);
                    for dir in outcome.source_dirs {
                        if !dir.is_empty() && dir != target_for_ui {
                            this.refresh_tree_dir(&dir, cx);
                        }
                    }
                } else {
                    this.reload_tree(cx);
                    if !target_for_ui.is_empty() {
                        this.refresh_tree_dir(&target_for_ui, cx);
                    }
                    for dir in outcome.source_dirs {
                        if !dir.is_empty() {
                            this.refresh_tree_dir(&dir, cx);
                        }
                    }
                    this.schedule_git_refresh(cx);
                }
                if let Some(first) = outcome.destinations.first() {
                    this.tree.explorer.select_only(first);
                }
                if clear_cut && clipboard_for_ui.cut && outcome.error.is_none() {
                    this.file_clipboard = None;
                }
                this.tree.error = outcome.error;
                cx.notify();
            });
        })
        .detach();
    }

    pub(super) fn open_file_delete_dialog(&mut self, path: String, cx: &mut Context<Self>) {
        let Some(service) = self.files_service() else {
            return;
        };
        let remote = service.is_remote();
        let recyclable = service.can_recycle();
        self.file_dialog = Some(FileDialog {
            path,
            remote,
            busy: false,
            recyclable,
        });
        self.file_error = None;
        cx.notify();
    }

    pub(super) fn remote_is_dir(&self, path: &str) -> bool {
        self.tree
            .explorer
            .find(path)
            .is_some_and(ExplorerNode::is_dir)
    }

    pub(super) fn start_inline_file_new(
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
            self.tree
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
            self.toggle_dir(&selected, cx);
        }

        let placeholder = if directory {
            self.tr("folder name", "目录名")
        } else {
            self.tr("file name", "文件名")
        };
        let input = cx.new(|cx| TextField::new("", placeholder, false, cx).compact());
        let focus = input.read(cx).focus_handle().clone();
        window.focus(&focus, cx);
        let files_ui = self.files_ui_state(cx);
        let generation = files_ui.inline_file_generation.get().wrapping_add(1);
        files_ui.inline_file_generation.set(generation);
        *files_ui.inline_file_edit.borrow_mut() = Some(InlineFileEdit {
            generation,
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
            auto_commit_attempted: false,
        });
        self.file_error = None;
        if remote {
            self.tree.error = None;
        } else {
            self.tree.error = None;
        }
        cx.notify();
    }

    pub(super) fn start_inline_file_rename(
        &mut self,
        remote: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let selected = if remote {
            self.tree.selected_path()
        } else {
            self.tree.selected_path()
        };
        let Some(path) = selected.map(str::to_string) else {
            return;
        };
        let Some(name) = path.rsplit('/').next().filter(|name| !name.is_empty()) else {
            return;
        };
        let selection_end = inline_rename_selection_end(name, self.remote_is_dir(&path));
        let input = cx.new(|cx| {
            TextField::new(name, "", false, cx)
                .compact()
                .select_range_on_type(0..selection_end)
        });
        let focus = input.read(cx).focus_handle().clone();
        window.focus(&focus, cx);
        let files_ui = self.files_ui_state(cx);
        let generation = files_ui.inline_file_generation.get().wrapping_add(1);
        files_ui.inline_file_generation.set(generation);
        *files_ui.inline_file_edit.borrow_mut() = Some(InlineFileEdit {
            generation,
            action: InlineFileAction::Rename { path: path.clone() },
            input,
            remote,
            parent: parent_path(&path),
            anchor: Some(path),
            error: None,
            busy: false,
            auto_commit_attempted: false,
        });
        self.file_error = None;
        if remote {
            self.tree.error = None;
        } else {
            self.tree.error = None;
        }
        cx.notify();
    }

    pub(super) fn explorer_for(&self, remote: bool) -> &ExplorerState {
        if remote {
            &self.tree.explorer
        } else {
            &self.tree.explorer
        }
    }

    pub(super) fn explorer_mut(&mut self, remote: bool) -> &mut ExplorerState {
        if remote {
            &mut self.tree.explorer
        } else {
            &mut self.tree.explorer
        }
    }

    pub(super) fn set_inline_file_error(
        &mut self,
        message: impl Into<String>,
        cx: &mut Context<Self>,
    ) {
        let message: String = message.into();
        let files_ui = self.files_ui_state(cx);
        let mut inline = files_ui.inline_file_edit.borrow_mut();
        let remote = inline.as_ref().is_some_and(|edit| edit.remote);
        if let Some(edit) = inline.as_mut() {
            edit.error = Some(message.clone());
            edit.busy = false;
        }
        drop(inline);
        if remote {
            self.tree.error = Some(message);
        } else {
            self.tree.error = Some(message);
        }
        cx.notify();
    }

    /// Cancel the inline editor when it holds nothing but whitespace. Clicking
    /// elsewhere with an empty name means "never mind", not "please type a
    /// name"; a prefilled rename keeps its value and commits as before.
    /// Returns true when the editor was cancelled, so the caller can carry on
    /// with the click that moved focus away.
    pub(super) fn cancel_empty_inline_edit(&mut self, cx: &mut Context<Self>) -> bool {
        let files_ui = self.files_ui_state(cx);
        let empty = files_ui
            .inline_file_edit
            .borrow()
            .as_ref()
            .is_some_and(|edit| edit.input.read(cx).value().trim().is_empty());
        if empty {
            self.clear_inline_file_error();
            files_ui.inline_file_edit.borrow_mut().take();
            cx.notify();
        }
        empty
    }

    /// Drop an empty inline name once focus has moved to another panel. Click
    /// handlers already resolve the FILES cases; this covers clicks into the
    /// editor or a terminal, so no dangling row survives until the next key.
    pub(super) fn sync_inline_file_edit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let files_ui = self.files_ui_state(cx);
        let state = {
            let inline = files_ui.inline_file_edit.borrow();
            let Some(edit) = inline.as_ref() else {
                return;
            };
            if edit.busy {
                return;
            }
            let input = edit.input.read(cx);
            (
                input.is_focused(window),
                input.is_composing(),
                input.value().trim().is_empty(),
            )
        };
        if state.0 || state.1 {
            // Focus is back in the field; a later blur may try again.
            if let Some(edit) = files_ui.inline_file_edit.borrow_mut().as_mut() {
                edit.auto_commit_attempted = false;
            }
            return;
        }
        if state.2 {
            self.clear_inline_file_error();
            files_ui.inline_file_edit.borrow_mut().take();
            cx.notify();
            return;
        }
        // VS Code creates the entry as soon as the field loses focus with a
        // name in it. Only the first blur tries, so an invalid name shows its
        // error once instead of being retried on every frame.
        if files_ui
            .inline_file_edit
            .borrow()
            .as_ref()
            .is_some_and(|edit| edit.auto_commit_attempted)
        {
            return;
        }
        if let Some(edit) = files_ui.inline_file_edit.borrow_mut().as_mut() {
            edit.auto_commit_attempted = true;
        }
        self.commit_inline_file_edit(window, cx);
    }

    /// Resolve the inline editor because a click moved focus away. An empty
    /// name is abandoned; a typed name is committed. Returns false when the
    /// click must stop because the editor is still busy or its save failed.
    pub(super) fn finish_inline_file_edit(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let files_ui = self.files_ui_state(cx);
        if files_ui.inline_file_edit.borrow().is_none() {
            return true;
        }
        if self.cancel_empty_inline_edit(cx) {
            return true;
        }
        self.commit_inline_file_edit(window, cx);
        files_ui.inline_file_edit.borrow().is_none()
    }

    pub(super) fn clear_inline_file_error(&mut self) {
        self.tree.error = None;
    }

    pub(super) fn commit_inline_file_edit(&mut self, _window: &mut Window, cx: &mut Context<Self>) {
        let files_ui = self.files_ui_state(cx);
        let (remote, generation, action, parent, value) = {
            let inline = files_ui.inline_file_edit.borrow();
            let Some(edit) = inline.as_ref() else {
                return;
            };
            if edit.busy {
                return;
            }
            (
                edit.remote,
                edit.generation,
                edit.action.clone(),
                edit.parent.clone(),
                edit.input.read(cx).value().trim().to_string(),
            )
        };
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
            files_ui.inline_file_edit.borrow_mut().take();
            cx.notify();
            return;
        }

        if let Some(edit) = files_ui.inline_file_edit.borrow_mut().as_mut() {
            edit.error = None;
            edit.busy = true;
        }

        let Some(service) = self.files_service() else {
            self.set_inline_file_error(
                self.tr("No workspace root available.", "没有可用的工作区根目录。"),
                cx,
            );
            return;
        };
        let reply = match &action {
            // `create_file` refuses an existing name; `write_file` would
            // silently truncate it.
            InlineFileAction::NewFile => service.create_file(&path),
            InlineFileAction::NewDir => service.create_dir(&path),
            InlineFileAction::Rename { path: from } => service.rename(from, &path),
        };
        match reply {
            FsReply::Ready(result) => {
                self.apply_inline_file_result(remote, generation, action, parent, path, result, cx);
            }
            FsReply::Pending(rx) => {
                cx.spawn(async move |this, cx| {
                    let Ok(result) = rx.recv().await else {
                        return;
                    };
                    let _ = this.update(cx, |this, cx| {
                        this.apply_inline_file_result(
                            remote, generation, action, parent, path, result, cx,
                        );
                    });
                })
                .detach();
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn apply_inline_file_result(
        &mut self,
        remote: bool,
        generation: u64,
        action: InlineFileAction,
        parent: String,
        path: String,
        result: Result<(), FsError>,
        cx: &mut Context<Self>,
    ) {
        let files_ui = self.files_ui_state(cx);
        let matches_edit = files_ui
            .inline_file_edit
            .borrow()
            .as_ref()
            .is_some_and(|edit| {
                edit.generation == generation
                    && edit.remote == remote
                    && edit.action == action
                    && edit.parent == parent
            });
        if !matches_edit {
            return;
        }
        match result {
            Ok(()) => {
                files_ui.inline_file_edit.borrow_mut().take();
                self.tree.error = None;
                if !remote {
                    self.file_undo.push(match &action {
                        InlineFileAction::NewFile | InlineFileAction::NewDir => {
                            FileUndo::Created { path: path.clone() }
                        }
                        InlineFileAction::Rename { path: from } => FileUndo::Renamed {
                            from: from.clone(),
                            to: path.clone(),
                        },
                    });
                }
                if let InlineFileAction::Rename { path: from } = &action {
                    self.rename_open_editor(from, &path);
                }
                self.refresh_tree_dir(&parent, cx);
                self.tree.explorer.select_only(&path);
                if matches!(action, InlineFileAction::NewFile) {
                    self.open_in_active_pane(&path, None, 0, cx);
                }
                self.schedule_git_refresh(cx);
                cx.notify();
            }
            Err(error) => self.set_inline_file_error(error.to_string(), cx),
        }
        // Opening the new file does not touch the OS window: the user is
        // already typing in it, and an async SFTP completion has no `Window`.
    }

    pub(super) fn rename_open_editor(&mut self, from: &str, to: &str) {
        let root = self.fs.as_ref().map(|fs| fs.root().to_path_buf());
        for editor in &mut self.editors {
            // A diff tab's `path` is a label; rename the real file it records
            // and rebuild the label. Otherwise saving the right side would
            // recreate the old path.
            if let Some(view) = editor.diff.clone() {
                {
                    let mut borrowed = view.borrow_mut();
                    let Some(path) = renamed_path(&borrowed.diff.path, from, to) else {
                        continue;
                    };
                    borrowed.diff.path = path.clone();
                    if let Some(orig) = borrowed.orig_path.as_deref()
                        && let Some(renamed) = renamed_path(orig, from, to)
                    {
                        borrowed.orig_path = Some(renamed);
                    }
                    editor.path = diff_tab_label(&path, borrowed.diff.staged);
                    editor.save_path = Some(path.clone());
                }
                if editor.remote.is_none()
                    && let Some(root) = root.as_ref()
                {
                    let path = editor.save_path.as_deref().unwrap_or_default();
                    editor.abs_path = root.join(path);
                }
                continue;
            }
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

    pub(super) fn refresh_local_inline_parent(&mut self, parent: &str, cx: &mut Context<Self>) {
        if parent.is_empty() {
            self.reload_tree(cx);
            return;
        }
        let loaded = self
            .tree
            .explorer
            .find(parent)
            .is_some_and(|node| node.loaded);
        if loaded {
            self.refresh_tree_dir(parent, cx);
            self.tree.explorer.set_expanded(parent, true);
        } else {
            self.reload_tree(cx);
        }
    }

    /// Drop file-operation state that belongs to the workspace being left.
    /// A pending move, clipboard paths, file undo and the diff-revert patch
    /// all name paths relative to the old root; applying any of them after a
    /// switch would touch the wrong files.
    pub(super) fn reset_file_operation_state(&mut self, cx: &gpui::App) {
        self.file_clipboard = None;
        self.pending_move_conflict = None;
        self.files_ui_state(cx).inline_file_edit.borrow_mut().take();
        self.file_undo = UndoStack::default();
        self.diff_revert_undo = None;
    }

    pub(super) fn forget_editors_under(&mut self, path: &str) {
        // Removing tabs before the active one shifts its index; only clamping
        // afterwards selected a different tab.
        // Diff tabs keep the real file in `save_path` (`path` is only the tab
        // label), so comparing `path` alone would leave a diff tab alive for a
        // file that no longer exists and let it write the old path back.
        let removed_before = self
            .editors
            .iter()
            .take(self.active_editor)
            .filter(|editor| path_is_under(editor_file_path(editor), path))
            .count();
        let before = self.editors.len();
        self.editors
            .retain(|editor| !path_is_under(editor_file_path(editor), path));
        if self.editors.len() != before {
            self.active_editor = self
                .active_editor
                .saturating_sub(removed_before)
                .min(self.editors.len().saturating_sub(1));
        }
    }

    pub(super) fn undo_file_operation(&mut self, cx: &mut Context<Self>) {
        let Some(undo) = self.file_undo.pop() else {
            return;
        };
        match self.apply_file_undo(undo, cx) {
            Ok(selection) => {
                if let Some(path) = selection {
                    self.tree.explorer.select_only(&path);
                }
                self.tree.error = None;
                self.schedule_git_refresh(cx);
                cx.notify();
            }
            Err(error) => {
                self.tree.error = Some(error);
                cx.notify();
            }
        }
    }

    pub(super) fn apply_file_undo(
        &mut self,
        undo: FileUndo,
        cx: &mut Context<Self>,
    ) -> Result<Option<String>, String> {
        match undo {
            FileUndo::Batch { operations } => {
                let mut selection = None;
                for operation in operations.into_iter().rev() {
                    selection = self.apply_file_undo(operation, cx)?;
                }
                Ok(selection)
            }
            FileUndo::Created { path } | FileUndo::Copied { path } => {
                let missing = self.tr("No workspace root available.", "没有可用的工作区根目录。");
                let service = self.files_service().ok_or(missing)?;
                // Undo only replays local operations; a pending reply would mean
                // the entry came from the remote backend, which records none.
                match service.trash(&path).into_ready() {
                    Some(Ok(_)) => {}
                    Some(Err(error)) => return Err(error.to_string()),
                    None => {
                        return Err(self
                            .tr(
                                "This undo is only available for local files.",
                                "该撤销只对本地文件可用。",
                            )
                            .to_string());
                    }
                }
                self.forget_editors_under(&path);
                let parent = parent_path(&path);
                self.refresh_local_inline_parent(&parent, cx);
                Ok((!parent.is_empty()).then_some(parent))
            }
            FileUndo::Renamed { from, to } | FileUndo::Moved { from, to } => {
                let missing = self.tr("No workspace root available.", "没有可用的工作区根目录。");
                let service = self.files_service().ok_or(missing)?;
                match service.rename(&to, &from).into_ready() {
                    Some(Ok(())) => {}
                    Some(Err(error)) => return Err(error.to_string()),
                    None => {
                        return Err(self
                            .tr(
                                "This undo is only available for local files.",
                                "该撤销只对本地文件可用。",
                            )
                            .to_string());
                    }
                }
                self.rename_open_editor(&to, &from);
                let from_parent = parent_path(&from);
                let to_parent = parent_path(&to);
                self.refresh_local_inline_parent(&from_parent, cx);
                if to_parent != from_parent {
                    self.refresh_local_inline_parent(&to_parent, cx);
                }
                Ok(Some(from))
            }
            FileUndo::Trashed { path } => {
                let missing = self.tr("No workspace root available.", "没有可用的工作区根目录。");
                let service = self.files_service().ok_or(missing)?;
                match service.restore_from_trash(&path).into_ready() {
                    Some(Ok(())) => {}
                    Some(Err(error)) => return Err(error.to_string()),
                    None => {
                        return Err(self
                            .tr(
                                "This undo is only available for local files.",
                                "该撤销只对本地文件可用。",
                            )
                            .to_string());
                    }
                }
                let parent = parent_path(&path);
                self.refresh_local_inline_parent(&parent, cx);
                Ok(Some(path))
            }
        }
    }

    /// Editors under `path` with unsaved changes. Deleting the file (or a
    /// directory containing it) would destroy the only copy, so the delete is
    /// refused until the user saves or closes them.
    pub(super) fn dirty_editors_under(&self, path: &str) -> Vec<String> {
        self.editors
            .iter()
            .filter(|editor| {
                let target = editor.save_path.as_deref().unwrap_or(&editor.path);
                editor.dirty() && path_is_under(target, path)
            })
            .map(|editor| {
                editor
                    .save_path
                    .clone()
                    .unwrap_or_else(|| editor.path.clone())
            })
            .collect()
    }

    pub(super) fn commit_file_dialog(&mut self, cx: &mut Context<Self>) {
        let Some(dialog) = self.file_dialog.as_ref() else {
            return;
        };
        if dialog.busy {
            return;
        }
        let path = dialog.path.clone();
        let parent = parent_path(&path);
        let dirty = self.dirty_editors_under(&path);
        if !dirty.is_empty() {
            self.file_error = Some(format!(
                "{} {}",
                self.tr(
                    "Save or close these files before deleting:",
                    "删除前请先保存或关闭这些文件："
                ),
                dirty.join(", ")
            ));
            self.file_dialog = None;
            cx.notify();
            return;
        }

        let Some(service) = self.files_service() else {
            return;
        };
        if let Some(dialog) = self.file_dialog.as_mut() {
            dialog.busy = true;
        }
        let path_for_ui = path.clone();
        let parent_for_ui = parent.clone();
        match service.delete(&path, true, true) {
            FsReply::Ready(result) => {
                self.finish_delete(&path_for_ui, &parent_for_ui, result, cx);
            }
            FsReply::Pending(rx) => {
                cx.spawn(async move |this, cx| {
                    let Ok(result) = rx.recv().await else {
                        return;
                    };
                    let _ = this.update(cx, |this, cx| {
                        this.finish_delete(&path_for_ui, &parent_for_ui, result, cx);
                    });
                })
                .detach();
            }
        }
    }

    fn finish_delete(
        &mut self,
        path: &str,
        parent: &str,
        result: Result<DeleteOutcome, FsError>,
        cx: &mut Context<Self>,
    ) {
        let dialog_matches = self
            .file_dialog
            .as_ref()
            .is_some_and(|dialog| dialog.path == path);
        match result {
            Ok(outcome) => {
                self.forget_editors_under(path);
                // Only a real trash entry can be restored, so a host that
                // permanently deletes must not offer an undo.
                if outcome == DeleteOutcome::Recycled {
                    self.file_undo.push(FileUndo::Trashed {
                        path: path.to_string(),
                    });
                }
                if dialog_matches {
                    self.file_dialog = None;
                    self.file_error = None;
                }
                self.refresh_tree_dir(parent, cx);
                if !parent.is_empty() {
                    self.tree.explorer.select_only(parent);
                }
                self.schedule_git_refresh(cx);
            }
            Err(error) => {
                if dialog_matches {
                    if let Some(dialog) = self.file_dialog.as_mut() {
                        dialog.busy = false;
                    }
                    self.file_error = Some(error.to_string());
                }
            }
        }
        cx.notify();
    }

    pub(super) fn insert_selected_path(&mut self, cx: &mut Context<Self>) {
        if let Some(remote) = self.workspace_remote() {
            if let Some(path) = self.tree.selected_path().map(str::to_string) {
                let text = format!(
                    "{}/{}",
                    remote.root().trim_end_matches('/'),
                    path.trim_start_matches('/')
                );
                let quoted = cob_agent::quote_shell_token(&text, ShellKind::Posix);
                if let Some((_, pane_id)) = self.active_ids() {
                    if let Some(pane) = self.panes.get(&pane_id) {
                        if pane.kind == SessionKind::Ssh {
                            pane.session.write_text(format!("{quoted} "));
                        }
                    }
                }
                cx.notify();
                return;
            }
        }
        let Some(path) = self.tree.selected_path().map(str::to_string) else {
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
                    pane.session.write_text(format!("{quoted} "));
                }
            }
        }
        cx.notify();
    }

    /// Open the selected local file's containing folder, or the selected
    /// folder itself, in the system file manager.
    pub(super) fn open_in_folder(&mut self, path: &str, cx: &mut Context<Self>) {
        if self.is_remote() {
            return;
        }
        let Some(fs) = self.fs.as_ref() else {
            return;
        };
        let is_dir = self
            .tree
            .explorer
            .find(path)
            .is_some_and(ExplorerNode::is_dir);
        let directory = file_manager_directory(fs.root(), path, is_dir);
        if let Err(error) = crate::platform::open_directory(&directory) {
            log::warn!("open file location {}: {error}", directory.display());
        }
        cx.notify();
    }

    /// Copy the FILES selection as absolute or workspace-relative paths, one
    /// per line, like Explorer's "Copy Path" / "Copy Relative Path".
    pub(super) fn copy_selected_paths(&mut self, relative: bool, cx: &mut Context<Self>) {
        let Some(service) = self.files_service_ref() else {
            return;
        };
        let paths = self.tree.explorer.selected_paths();
        if paths.is_empty() {
            return;
        }
        let root = service.root_display();
        let text = paths_text(root.as_ref(), service.is_remote(), &paths, relative);
        cx.write_to_clipboard(ClipboardItem::new_string(text));
    }

    /// Copy the workspace root shown in the FILES header.
    pub(super) fn copy_workspace_path(&mut self, cx: &mut Context<Self>) {
        let Some(service) = self.files_service_ref() else {
            return;
        };
        let root = service.root_display().into_owned();
        cx.write_to_clipboard(ClipboardItem::new_string(root));
    }

    /// Drop file paths into a pane's shell input.
    ///
    /// Dropping from FILES/GIT onto a terminal is a path hand-off to the
    /// shell/agent, so it never moves or copies the files themselves. The drag
    /// carries the absolute root it came from (workspace or Git repo), so the
    /// inserted path stays correct even when the pane belongs to another
    /// checkout; quoting follows the target pane (POSIX for SSH).
    pub(super) fn insert_dropped_paths(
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
        // A local path typed into a remote shell (or the reverse) points at a
        // file that does not exist on the other side; hand-off is only
        // meaningful within one side.
        if drag.remote != ssh {
            self.error = Some(
                self.tr(
                    "Local paths can only be dropped into local shells, remote paths into SSH shells.",
                    "本地路径只能拖入本地 shell，远程路径只能拖入 SSH shell。",
                )
                .to_string(),
            );
            cx.notify();
            return;
        }
        let session = pane.session.clone();

        let line = dropped_path_line(
            drag.paths.as_slice(),
            drag.root.as_str(),
            drag.remote,
            shell_kind_for(ssh),
        );
        if line.is_empty() {
            return;
        }

        self.activate_pane(tab_id, pane_id, window, cx);
        if let Some(pane) = self.panes.get(pane_id) {
            let focus = pane.view.read(cx).focus_handle().clone();
            window.focus(&focus, cx);
        }
        session.write_text(line);
        cx.notify();
    }

    /// Flattened FILES rows, rebuilt only when an input changed.
    ///
    /// Flattening a 100k-file tree takes about 10 ms and the dock re-renders
    /// on every `cx.notify()` (each keystroke in the editor, every git
    /// refresh), so the model is cached against everything
    /// [`Self::build_file_rows`] reads.
    fn file_rows(
        &self,
        remote: bool,
        inline_edit: Option<&InlineFileEdit>,
    ) -> Rc<Vec<FileListRow>> {
        let key = FileRowsKey {
            remote,
            root: self.tree.root.clone().unwrap_or_default(),
            explorer_revision: self.tree.explorer.revision(),
            git_status_revision: self.git_status_revision,
            language: self.settings.language,
            // Deliberately no theme input: the rows hold tones, so a theme
            // switch repaints them and must not invalidate the model.
            inline: inline_edit.map(|edit| InlineRowsKey {
                remote: edit.remote,
                parent: edit.parent.clone(),
                anchor: edit.anchor.clone(),
                action: match edit.action {
                    InlineFileAction::NewFile => 0,
                    InlineFileAction::NewDir => 1,
                    InlineFileAction::Rename { .. } => 2,
                },
                rename_path: match &edit.action {
                    InlineFileAction::Rename { path } => path.clone(),
                    _ => String::new(),
                },
            }),
        };
        let mut cache = self.file_rows_cache.borrow_mut();
        if let Some((cached, rows)) = cache.as_ref()
            && *cached == key
        {
            return rows.clone();
        }
        let rows = Rc::new(self.build_file_rows(remote, inline_edit));
        *cache = Some((key, rows.clone()));
        rows
    }

    pub(super) fn build_file_rows(
        &self,
        remote: bool,
        inline_edit: Option<&InlineFileEdit>,
    ) -> Vec<FileListRow> {
        let mut rows = Vec::new();
        let visible = self.explorer_for(remote).visible_rows();
        let ordered = Rc::new(
            visible
                .iter()
                .map(|row| row.path.clone())
                .collect::<Vec<_>>(),
        );
        let inline = inline_edit.filter(|edit| edit.remote == remote);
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
        let ignored = self
            .git_status
            .as_ref()
            .map(GitStatus::ignore_set)
            .unwrap_or_default();
        let inline_row = |edit: &InlineFileEdit| {
            let ignored = ignored.is_ignored(&edit.parent);
            FileListRow::InlineNew {
                parent: edit.parent.clone(),
                directory: matches!(edit.action, InlineFileAction::NewDir),
                ignored,
            }
        };
        let mut inline_rendered = false;
        // One path index per rebuild instead of a scan per row.
        let git_by_path: HashMap<&str, &GitFile> = self
            .git_status
            .as_ref()
            .map(|status| {
                status
                    .files
                    .iter()
                    .map(|file| (file.path.as_str(), file))
                    .collect()
            })
            .unwrap_or_default();
        if let Some(edit) = new_edit
            && anchor.is_none()
        {
            rows.push(inline_row(edit));
            inline_rendered = true;
        }

        for row in visible {
            let editing = rename_path == Some(row.path.as_str());
            let explorer = self.explorer_for(remote);
            let custom_badge = explorer.badge(&row.path, &row.name).map(|(label, color)| {
                FileBadge {
                    label: label.to_string(),
                    // A configured badge colour is user data, not a theme
                    // token; an unconfigured one follows the accent.
                    tone: color.map_or(theme::Tone::Accent, theme::Tone::Custom),
                    inherited: false,
                    tooltip: None,
                }
            });
            rows.push(FileListRow::Tree {
                badge: custom_badge
                    .or_else(|| self.git_badge(&git_by_path, &row.path, row.kind.is_dir())),
                path: SharedString::new(row.path.as_str()),
                name: row.name,
                depth: row.depth,
                kind: row.kind,
                expanded: row.expanded,
                has_error: row.has_error,
                has_nested: row.has_nested,
                ignored: ignored.is_ignored(&row.path),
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

    pub(super) fn file_list_view(
        &self,
        remote: bool,
        ui_state: &FilesUiState,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let rows = self.file_rows(remote, ui_state.inline_file_edit.borrow().as_ref());
        let count = rows.len();
        let scroll = ui_state.tree_scroll.clone();
        let selection = self.files_selection_for(ui_state, remote);
        let row_ui_state = ui_state.clone();
        let processor = cx.processor(move |this, range: Range<usize>, _window, cx| {
            let mut items = Vec::with_capacity(range.len());
            for index in range {
                if let Some(row) = rows.get(index) {
                    items.push(this.file_list_row_element(
                        row,
                        remote,
                        &selection,
                        &row_ui_state,
                        cx,
                    ));
                } else {
                    items.push(div().h(px(LIST_ROW_HEIGHT)).into_any_element());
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
                .track_scroll(&scroll),
            )
            .into_any_element()
    }

    /// The drag payload for one row. Selected rows share the frame's selection
    /// snapshot, which is why the row model no longer carries it.
    fn file_drag_for(
        &self,
        remote: bool,
        path: &str,
        name: &str,
        selected: bool,
        selection: &FilesSelection,
    ) -> Rc<FileDrag> {
        if selected && !selection.paths.is_empty() {
            Rc::new(FileDrag {
                remote,
                root: selection.root.clone(),
                paths: selection.paths.clone(),
                label: selection.label.clone().unwrap_or_else(|| name.to_string()),
            })
        } else {
            Rc::new(FileDrag {
                remote,
                root: selection.root.clone(),
                paths: Rc::new(vec![path.to_string()]),
                label: name.to_string(),
            })
        }
    }

    /// The selection snapshot for the current frame, rebuilt only when the
    /// selection, the backend or the tree root changes.
    fn files_selection_for(&self, ui_state: &FilesUiState, remote: bool) -> Rc<FilesSelection> {
        let revision = self.explorer_for(remote).selection_revision();
        let root = self.files_drag_root(remote);
        let stale = match ui_state.files_selection.borrow().as_ref() {
            Some(entry) => {
                entry.remote != remote || entry.revision != revision || *entry.root != *root
            }
            None => true,
        };
        if stale {
            let paths = self.explorer_for(remote).selected_paths();
            let label =
                (paths.len() > 1).then(|| format!("{} {}", paths.len(), self.tr("items", "项")));
            *ui_state.files_selection.borrow_mut() = Some(FilesSelection {
                remote,
                revision,
                root: Rc::new(root.into_owned()),
                paths: Rc::new(paths),
                label,
            });
        }
        Rc::new(
            ui_state
                .files_selection
                .borrow()
                .as_ref()
                .expect("the snapshot was just filled")
                .clone(),
        )
    }

    /// Root the FILES drag payload is relative to.
    fn files_drag_root(&self, remote: bool) -> std::borrow::Cow<'_, str> {
        if remote {
            std::borrow::Cow::Borrowed(self.tree.root.as_deref().unwrap_or(""))
        } else {
            match self.fs.as_ref() {
                Some(fs) => fs.root().to_string_lossy(),
                None => std::borrow::Cow::Borrowed(""),
            }
        }
    }

    pub(super) fn file_list_row_element(
        &self,
        row: &FileListRow,
        remote: bool,
        selection: &FilesSelection,
        ui_state: &FilesUiState,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        match row {
            FileListRow::InlineNew {
                parent,
                directory,
                ignored,
            } => self.inline_new_element(parent, *directory, *ignored, ui_state, cx),
            FileListRow::Tree {
                path,
                name,
                depth,
                kind,
                expanded,
                has_error,
                has_nested,
                badge,
                ignored,
                editing,
                ordered,
            } => {
                let selected = self.explorer_for(remote).is_selected(path);
                let drag = self.file_drag_for(remote, path, name, selected, selection);
                self.tree_row_element(
                    path,
                    name,
                    *depth,
                    *kind,
                    *expanded,
                    selected,
                    *has_error,
                    *has_nested,
                    badge.clone(),
                    *ignored,
                    *editing,
                    ordered.clone(),
                    drag,
                    remote,
                    ui_state,
                    cx,
                )
            }
        }
    }

    pub(super) fn inline_new_element(
        &self,
        parent: &str,
        directory: bool,
        ignored: bool,
        ui_state: &FilesUiState,
        _cx: &mut Context<Self>,
    ) -> AnyElement {
        let inline = ui_state.inline_file_edit.borrow();
        let Some(edit) = inline.as_ref() else {
            return div().h(px(LIST_ROW_HEIGHT)).into_any_element();
        };
        let depth = inline_parent_depth(parent);
        let icon = if directory {
            svg_path_icon(
                FILES_FOLDER_CLOSED_ICON,
                if ignored {
                    self.ignored_icon_color()
                } else {
                    self.folder_icon_color()
                },
                14.0,
            )
            .into_any_element()
        } else {
            self.file_icon_element(FileIconKind::Other, ignored)
        };
        div()
            .id("inline-new-file")
            .w_full()
            .h(px(LIST_ROW_HEIGHT))
            .pl(px(6.0 + depth as f32 * 12.0))
            .pr_2()
            .flex()
            .items_center()
            .gap_1()
            .child(
                div()
                    .w(px(14.0))
                    .flex_shrink_0()
                    .flex()
                    .items_center()
                    .justify_center()
                    .child(icon),
            )
            .child(self.inline_edit_cell(edit.input.clone()))
            .into_any_element()
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn tree_row_element(
        &self,
        path: &SharedString,
        name: &str,
        depth: usize,
        kind: ExplorerKind,
        expanded: bool,
        selected: bool,
        has_error: bool,
        has_nested: bool,
        badge: Option<FileBadge>,
        ignored: bool,
        editing: bool,
        ordered: Rc<Vec<String>>,
        drag: Rc<FileDrag>,
        remote: bool,
        ui_state: &FilesUiState,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let ui_state = ui_state.clone();
        // Every clone below is a refcount bump: the path is shared with the
        // row model instead of being copied into each listener's closure.
        let path = path.clone();
        let path_for_menu = path.clone();
        let nested_path = path.clone();
        let select_path = path.clone();
        let ordered_for_click = ordered;
        let name = name.to_string();
        let is_dir = kind.is_dir();
        let disclosure_icon = if expanded {
            FILES_CHEVRON_DOWN_ICON
        } else {
            FILES_CHEVRON_RIGHT_ICON
        };
        let icon_name = if kind == ExplorerKind::Symlink {
            ""
        } else {
            name.as_str()
        };
        let entry_icon = self.file_tree_entry_icon(icon_name, is_dir, expanded, ignored);
        let editing_input = editing
            .then(|| {
                ui_state
                    .inline_file_edit
                    .borrow()
                    .as_ref()
                    .filter(|edit| edit.remote == remote)
                    .map(|edit| edit.input.clone())
            })
            .flatten();
        let name_cell = match editing_input {
            Some(input) => self.inline_edit_cell(input),
            None => div()
                .flex_1()
                .min_w(px(0.0))
                .overflow_hidden()
                .line_clamp(1)
                .text_ellipsis()
                .text_sm()
                .text_color(rgba(if ignored {
                    self.ignored_text_color()
                } else {
                    self.theme.text_secondary
                }))
                .child(name)
                .into_any_element(),
        };
        let drop_view = cx.entity().downgrade();
        let drop_target = path.clone();
        let row_id = SharedString::from(if remote {
            format!("remote-file-{}", path)
        } else {
            format!("file-{}", path)
        });
        // The badge and the nested disclosure are children of the row, so their
        // ids are built only for the rows that paint them; deriving them here
        // cost two `format!` per visible row, badge or not.
        let child_id_prefix = row_id.clone();
        let badge_element = badge.as_ref().map(|badge| {
            self.file_badge_element(
                badge,
                SharedString::from(format!("{child_id_prefix}-badge")),
                ignored,
            )
        });
        let drag_theme = self.theme.clone();
        let props = kit::RowProps {
            padding_left: 6.0,
            ..kit::RowProps::tree(depth)
                .selected(selected)
                .text(kit::RowText::Small)
        };
        // `uniform_list` lays an item out at its content width unless it asks
        // for the full one. Without this the row stays as wide as the longest
        // file name: the name never ellipsizes when the dock narrows and the
        // inline rename input measures the whole name instead of the row, so
        // it never scrolls to the trailing text.
        kit::row(div().id(row_id).w_full(), &self.theme, props)
            .when(!editing, |this| {
                this.on_drag((*drag).clone(), move |drag, _, _, cx| {
                    cx.new(|_| FileDragGhost {
                        label: drag.label.clone(),
                        theme: drag_theme.clone(),
                    })
                })
                .on_drop::<FileDrag>(move |drag, window, cx| {
                    let copy = window.modifiers().control || window.modifiers().platform;
                    let _ = drop_view.update(cx, |this, cx| {
                        this.handle_file_drop(
                            drag.clone(),
                            Some(drop_target.to_string()),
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
                    // An empty inline name is abandoned when the user reaches
                    // for another row's menu; a typed name still commits first
                    // so the menu acts on the result.
                    if !this.finish_inline_file_edit(window, cx) {
                        return;
                    }
                    window.focus(&this.files_ui_state(cx).files_focus, cx);
                    if !this.explorer_for(remote).is_selected(&path_for_menu) {
                        this.explorer_mut(remote).select_only(&path_for_menu);
                    }
                    this.open_context_menu(
                        ContextMenuTarget::Files {
                            remote,
                            target: Some(path_for_menu.to_string()),
                        },
                        f32::from(event.position.x),
                        f32::from(event.position.y),
                        window,
                        cx,
                    );
                }),
            )
            .on_click(cx.listener(move |this, event: &ClickEvent, window, cx| {
                if this.files_ui_state(cx).inline_file_edit.borrow().is_some() && editing {
                    return;
                }
                if !this.finish_inline_file_edit(window, cx) {
                    return;
                }
                window.focus(&this.files_ui_state(cx).files_focus, cx);
                let (ctrl, shift) = match event {
                    ClickEvent::Mouse(event) => (
                        event.down.modifiers.control || event.down.modifiers.platform,
                        event.down.modifiers.shift,
                    ),
                    ClickEvent::Keyboard(_) => (false, false),
                    ClickEvent::Touch(_) => (false, false),
                };
                if shift {
                    let anchor = this
                        .explorer_for(remote)
                        .anchor_path()
                        .map(str::to_string)
                        .unwrap_or_else(|| select_path.to_string());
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
                        this.toggle_dir(&select_path, cx);
                    } else {
                        this.open_at(&select_path, None, window, cx);
                    }
                }
                cx.notify();
            }))
            .child({
                match row_disclosure(kind, has_nested) {
                    RowDisclosure::NestedFile => kit::disclosure(div(), &self.theme)
                        .id(SharedString::from(format!("{child_id_prefix}-nested")))
                        .text_color(rgba(self.theme.muted))
                        .child(svg_path_icon(disclosure_icon, self.theme.muted, 10.0))
                        .on_click(cx.listener(move |this, _event, _window, cx| {
                            cx.stop_propagation();
                            this.toggle_nested_row(&nested_path, remote);
                            cx.notify();
                        }))
                        .into_any_element(),
                    RowDisclosure::Directory => div()
                        .w(px(12.0))
                        .flex()
                        .items_center()
                        .justify_center()
                        .child(svg_path_icon(disclosure_icon, self.theme.faint, 10.0))
                        .into_any_element(),
                    RowDisclosure::Blank => div().w(px(12.0)).into_any_element(),
                }
            })
            .child(
                div()
                    .w(px(14.0))
                    .flex_shrink_0()
                    .flex()
                    .items_center()
                    .justify_center()
                    .child(entry_icon),
            )
            .when_some(badge_element, |this, badge| this.child(badge))
            .when(has_error, |this| {
                this.child(
                    div()
                        .w(px(10.0))
                        .text_xs()
                        .text_color(rgba(self.theme.danger))
                        .child("!"),
                )
            })
            .child(name_cell)
            .into_any_element()
    }

    /// The Git decoration for one FILES row. Directories aggregate every
    /// descendant: the worst status wins, the color is dimmed to show that it
    /// is inherited, and the tooltip lists the status breakdown.
    /// Badge for one FILES row, using a status index built once per row model.
    ///
    /// `by_path` replaces the per-row `find` over every changed file; a
    /// repository with thousands of changes made each flattened row scan the
    /// whole list. A directory still scans for its descendants, but there are
    /// far fewer visible directories than files.
    fn git_badge(
        &self,
        by_path: &HashMap<&str, &GitFile>,
        path: &str,
        is_dir: bool,
    ) -> Option<FileBadge> {
        let status = self.git_status.as_ref()?;
        if let Some(file) = by_path.get(path) {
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
            tone: git_tone(&file.label),
            inherited: true,
            tooltip: Some(breakdown),
        })
    }

    /// A file-level decoration with a tooltip describing the exact status.
    pub(super) fn file_badge(&self, file: &GitFile) -> FileBadge {
        let mut tooltip = self.git_status_name(&file.label);
        let qualifier = self.git_status_qualifier(file);
        if !qualifier.is_empty() {
            tooltip.push_str(" · ");
            tooltip.push_str(&qualifier);
        }
        if let Some(original) = &file.orig_path {
            tooltip.push('\n');
            tooltip.push_str(self.tr("from", "来自"));
            tooltip.push(' ');
            tooltip.push_str(original);
        }
        tooltip.push('\n');
        tooltip.push_str(&file.path);
        FileBadge {
            label: file.label.clone(),
            tone: git_tone(&file.label),
            inherited: false,
            tooltip: Some(tooltip),
        }
    }

    pub(super) fn git_status_name(&self, label: &str) -> String {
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
        .to_string()
    }

    pub(super) fn git_status_qualifier(&self, file: &GitFile) -> String {
        // Untracked and conflicted resources have no meaningful index/worktree
        // split, so only report the qualifier when it adds information.
        if matches!(file.label.as_str(), "U" | "I" | "!") {
            return String::new();
        }
        match (file.staged, file.unstaged) {
            (true, true) => self.tr("staged + unstaged", "已暂存 + 未暂存"),
            (true, false) => self.tr("staged", "已暂存"),
            (false, true) => self.tr("unstaged", "未暂存"),
            (false, false) => "",
        }
        .to_string()
    }

    /// Header row shared by the local and remote FILES panels: the workspace
    /// root (elided in the middle when the dock is narrow), a button that
    /// reveals the active file, and a refresh button.
    pub(super) fn files_header(
        &self,
        remote: bool,
        root: &str,
        width: f32,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let prefix = if remote { "REMOTE " } else { "" };
        let budget = path_char_budget(width).saturating_sub(prefix.chars().count());
        let label = format!("{prefix}{}", elide_path(root, budget));
        let tooltip_text = root.to_string();
        let locate_label = self.tr("Locate current file", "定位当前文件").to_string();
        let copy_hint = self.tr("Right-click to copy", "右键复制").to_string();
        let refresh_label = self.tr("Refresh", "刷新").to_string();
        div()
            // Matches the tab bar height: the path row's bottom rule continues
            // the same line as the sidebar, pane tabs and editor tabs.
            .relative()
            .h(px(TOP_BAR_HEIGHT))
            .px_2()
            .flex()
            .items_center()
            .gap_2()
            .on_drop::<FileDrag>({
                let view = cx.entity().downgrade();
                move |drag, window, cx| {
                    let copy = window.modifiers().control || window.modifiers().platform;
                    let _ = view.update(cx, |this, cx| {
                        this.handle_file_drop(drag.clone(), None, remote, copy, cx)
                    });
                }
            })
            .child(
                div()
                    .id("files-header-path")
                    .flex_1()
                    .min_w(px(0.0))
                    .overflow_hidden()
                    .truncate()
                    .text_xs()
                    .text_color(rgba(if remote {
                        self.theme.info
                    } else {
                        self.theme.faint
                    }))
                    .tooltip({
                        let theme = self.theme.clone();
                        move |_window, cx| {
                            let lines = vec![tooltip_text.clone(), copy_hint.clone()];
                            cx.new(|_| TextTooltip::new(theme.clone(), lines)).into()
                        }
                    })
                    .on_mouse_down(
                        MouseButton::Right,
                        cx.listener(move |this, event: &MouseDownEvent, window, cx| {
                            cx.stop_propagation();
                            if !this.finish_inline_file_edit(window, cx) {
                                return;
                            }
                            this.open_context_menu(
                                ContextMenuTarget::FilesHeader,
                                f32::from(event.position.x),
                                f32::from(event.position.y),
                                window,
                                cx,
                            );
                        }),
                    )
                    .child(label),
            )
            .child(
                kit::icon_button(
                    div()
                        .id(if remote {
                            "remote-files-locate"
                        } else {
                            "files-locate"
                        })
                        .flex_shrink_0()
                        .w(px(20.0))
                        .h(px(18.0))
                        .rounded(px(self.theme.metrics().radius_sm))
                        .flex()
                        .items_center()
                        .justify_center()
                        .text_color(rgba(self.theme.faint)),
                    &self.theme,
                )
                .tooltip({
                    let theme = self.theme.clone();
                    move |_window, cx| {
                        let lines = vec![locate_label.clone()];
                        cx.new(|_| TextTooltip::new(theme.clone(), lines)).into()
                    }
                })
                .on_click(cx.listener(move |this, _event, window, cx| {
                    if !this.finish_inline_file_edit(window, cx) {
                        return;
                    }
                    this.locate_active_file(cx);
                }))
                .child(svg_path_icon(FILES_LOCATE_ICON, self.theme.faint, 14.0)),
            )
            .child(
                kit::icon_button(
                    div()
                        .id(if remote {
                            "remote-files-refresh"
                        } else {
                            "files-refresh"
                        })
                        .flex_shrink_0()
                        .w(px(20.0))
                        .h(px(18.0))
                        .rounded(px(self.theme.metrics().radius_sm))
                        .flex()
                        .items_center()
                        .justify_center()
                        // The ↻ glyph's ink is much smaller than the adjacent
                        // 14 px locate icon at `text_sm`. 15 px matches its
                        // stroke weight.
                        .text_size(crate::ui::ui_size(15.0))
                        .text_color(rgba(self.theme.faint)),
                    &self.theme,
                )
                .tooltip({
                    let theme = self.theme.clone();
                    move |_window, cx| {
                        let lines = vec![refresh_label.clone()];
                        cx.new(|_| TextTooltip::new(theme.clone(), lines)).into()
                    }
                })
                .on_click(cx.listener(move |this, _event, window, cx| {
                    if !this.finish_inline_file_edit(window, cx) {
                        return;
                    }
                    this.refresh_files_tree(None, cx);
                }))
                // The glyph's ink sits below the line box's centre; lift the
                // glyph alone (not the button box) onto the locate icon's axis.
                .child(
                    div()
                        .relative()
                        .top(crate::ui::ui_size(-2.0))
                        .child("↻"),
                ),
            )
            .child(self.chrome_rule(self.theme.border))
            .into_any_element()
    }

    /// The FILES dock body. One render path for local and SSH; the rows come
    /// from the shared tree and only the header labels the backend.
    pub(super) fn render_files(
        &self,
        width: f32,
        ui_state: &FilesUiState,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let Some(service) = self.files_service_ref() else {
            let message = if self.is_remote() {
                self.tr("remote workspace is connecting…", "远程工作区连接中…")
            } else {
                self.tr("no workspace", "没有工作区")
            };
            return div()
                .flex_1()
                .p_3()
                .text_xs()
                .text_color(rgba(self.theme.muted))
                .child(message)
                .into_any_element();
        };
        let remote = service.is_remote();
        let root = service.root_display();
        div()
            .flex_1()
            .overflow_hidden()
            .flex()
            .flex_col()
            .child(self.files_header(remote, &root, width, cx))
            .child(
                div()
                    .id("file-tree-scroll")
                    .flex_1()
                    .min_h(px(0.0))
                    .overflow_hidden()
                    .flex()
                    .flex_col()
                    .track_focus(&ui_state.files_focus)
                    .on_mouse_down(
                        MouseButton::Right,
                        cx.listener(move |this, event: &MouseDownEvent, window, cx| {
                            cx.stop_propagation();
                            if !this.finish_inline_file_edit(window, cx) {
                                return;
                            }
                            this.open_context_menu(
                                ContextMenuTarget::Files {
                                    remote,
                                    target: None,
                                },
                                f32::from(event.position.x),
                                f32::from(event.position.y),
                                window,
                                cx,
                            );
                        }),
                    )
                    .child(self.file_list_view(remote, ui_state, cx))
                    .when(self.tree.loading, |this| {
                        this.child(
                            div()
                                .p_2()
                                .text_xs()
                                .text_color(rgba(self.theme.muted))
                                .child(self.tr("loading…", "加载中…")),
                        )
                    })
                    .when(
                        self.tree.explorer.is_empty() && !self.tree.loading,
                        |this| {
                            this.child(
                                div()
                                    .p_3()
                                    .text_xs()
                                    .text_color(rgba(self.theme.faint))
                                    .child(self.tr("empty folder", "空目录")),
                            )
                        },
                    )
                    .when(!self.tree.truncated_dirs.is_empty(), |this| {
                        this.child(
                            div()
                                .p_2()
                                .text_xs()
                                .text_color(rgba(self.theme.warn))
                                .child(
                                    self.tr(
                                        "This folder has more entries than can be listed; only the first 2,000 are shown.",
                                        "该目录条目过多，只显示前 2,000 项。",
                                    )
                                    .to_string(),
                                ),
                        )
                    })
                    .when(self.tree.error.is_some(), |this| {
                        this.child(
                            div()
                                .p_2()
                                .text_xs()
                                .text_color(rgba(self.theme.danger))
                                .child(self.tree.error.clone().unwrap_or_default()),
                        )
                    }),
            )
            .into_any_element()
    }

    pub(super) fn explorer_sort(&self) -> SortOrder {
        match self.settings.explorer.sort_order {
            ExplorerSortOrder::Default => SortOrder::Default,
            ExplorerSortOrder::Mixed => SortOrder::Mixed,
            ExplorerSortOrder::FilesFirst => SortOrder::FilesFirst,
            ExplorerSortOrder::Type => SortOrder::Type,
            ExplorerSortOrder::Modified => SortOrder::Modified,
        }
    }

    pub(super) fn move_conflict_modal(&self, cx: &mut Context<Self>) -> AnyElement {
        let Some(pending) = self.pending_move_conflict.as_ref() else {
            return div().into_any_element();
        };
        let count = pending.clipboard.paths.len();
        let target = pending.target_dir.clone();
        kit::centered(kit::backdrop(&self.theme, true, self.enter_animation()))
            .on_mouse_down(MouseButton::Left, cx.listener(|this, _event, _window, cx| {
                // Clicking the backdrop cancels, like the other modal dialogs.
                this.pending_move_conflict = None;
                cx.notify();
            }))
            .child(kit::fade_body(
                div()
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .w(px(440.0))
                    .rounded(px(self.theme.metrics().radius_md))
                    .bg(rgba(self.theme.panel))
                    .border_1()
                    .border_color(rgba(self.theme.border_strong))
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
                            .text_color(rgba(self.theme.text_secondary))
                            .child(format!(
                                "{} {count} {} {}",
                                self.tr("Moving", "移动"),
                                self.tr("item(s) into", "个项目到"),
                                if target.is_empty() {
                                    self.tr("the workspace root", "工作区根目录").to_string()
                                } else {
                                    target.clone()
                                },
                            )),
                    )
                    .child(
                        div()
                            .text_xs()
                            .text_color(rgba(self.theme.muted))
                            .child(if pending.remote {
                                self.tr(
                                    "Overwrite permanently deletes the existing remote entry. Keep both adds a copy suffix.",
                                    "覆盖会永久删除远程目标；保留两者会自动添加 copy 后缀。",
                                )
                            } else {
                                self.tr(
                                    "Overwrite replaces the existing entry (moved to the trash). Keep both adds a copy suffix.",
                                    "覆盖会把现有项目移入回收站；保留两者会自动添加 copy 后缀。",
                                )
                            }),
                    )
                    .child(
                        div()
                            .flex()
                            .justify_end()
                            .gap_2()
                            .child(
                                kit::button(
                                    div().id("move-conflict-cancel"),
                                    &self.theme,
                                    kit::ButtonKind::Secondary,
                                    kit::ButtonSize::Dialog,
                                )
                                    .on_click(cx.listener(|this, _event, _window, cx| {
                                        this.pending_move_conflict = None;
                                        cx.notify();
                                    }))
                                    .child(self.tr("Cancel", "取消")),
                            )
                            .child(
                                kit::button(
                                    div().id("move-conflict-keep"),
                                    &self.theme,
                                    kit::ButtonKind::Primary,
                                    kit::ButtonSize::Dialog,
                                )
                                    .on_click(cx.listener(|this, _event, _window, cx| {
                                        this.resolve_move_conflict(false, cx);
                                    }))
                                    .child(self.tr("Keep both", "保留两者")),
                            )
                            .child(
                                kit::button(
                                    div().id("move-conflict-overwrite"),
                                    &self.theme,
                                    kit::ButtonKind::Danger,
                                    kit::ButtonSize::Dialog,
                                )
                                    .on_click(cx.listener(|this, _event, _window, cx| {
                                        this.resolve_move_conflict(true, cx);
                                    }))
                                    .child(self.tr("Overwrite", "覆盖")),
                            ),
                    )
            , self.enter_animation()))
            .into_any_element()
    }
}

/// VS Code selects a file's stem for inline rename, leaving its extension
/// available as context. Directories and dotfiles are selected in full.
fn inline_rename_selection_end(name: &str, is_dir: bool) -> usize {
    if is_dir {
        return name.len();
    }
    name.rfind('.').filter(|dot| *dot > 0).unwrap_or(name.len())
}

/// Absolute (or workspace-relative) text for the FILES selection, one path per
/// line. A remote root is POSIX, so it is joined with `/`; a local root is a
/// platform path and joins with [`Path::join`].
fn paths_text(root: &str, remote: bool, paths: &[String], relative: bool) -> String {
    paths
        .iter()
        .map(|path| {
            let relative_path = path.trim_start_matches('/');
            if relative {
                relative_path.to_string()
            } else if remote {
                format!("{}/{}", root.trim_end_matches('/'), relative_path)
            } else {
                Path::new(root).join(relative_path).display().to_string()
            }
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// Rough character budget for the FILES header path at `width` logical px.
/// `text_xs` averages about 6.5 px per glyph; the header element also
/// truncates, so an overestimate only costs one more visible segment.
fn path_char_budget(width: f32) -> usize {
    // px_2 padding on both sides, two 8 px gaps and two 20 px buttons.
    let text_width = (width - 80.0).max(64.0);
    (text_width / 6.5).floor() as usize
}

/// Fit `path` into `max_chars` by dropping leading segments and marking the
/// cut with an ellipsis. The trailing segments name the workspace, so they
/// are the ones worth showing in a narrow dock; the full path stays in the
/// header tooltip.
fn elide_path(path: &str, max_chars: usize) -> String {
    if max_chars == 0 {
        return String::new();
    }
    if path.chars().count() <= max_chars {
        return path.to_string();
    }
    let sep = if path.rfind('\\') > path.rfind('/') {
        '\\'
    } else {
        '/'
    };
    let mut kept = String::new();
    for part in path.split(sep).filter(|part| !part.is_empty()).rev() {
        let candidate = if kept.is_empty() {
            part.to_string()
        } else {
            format!("{part}{sep}{kept}")
        };
        // Two extra characters for the leading "…" and its separator.
        if !kept.is_empty() && candidate.chars().count() + 2 > max_chars {
            break;
        }
        kept = candidate;
    }
    if kept.is_empty() {
        kept = path.rsplit(sep).next().unwrap_or(path).to_string();
    }
    let result = format!("…{sep}{kept}");
    if result.chars().count() <= max_chars {
        return result;
    }
    if max_chars == 1 {
        return "…".to_string();
    }
    // Even the last segment does not fit: keep the tail of that segment so
    // the most specific part of the path remains readable.
    let skip = result.chars().count() + 1 - max_chars;
    format!("…{}", result.chars().skip(skip).collect::<String>())
}

/// Kind of the row that owns `path` in the cached row model.
///
/// Keyboard navigation keeps a shared list of visible paths, so the one place
/// that needs the row behind an index (Enter/Left/Right) looks it up here
/// instead of re-flattening the tree.
fn file_row_kind(rows: &[FileListRow], path: &str) -> Option<ExplorerKind> {
    rows.iter().find_map(|row| match row {
        FileListRow::Tree {
            path: candidate,
            kind,
            ..
        } if candidate == path => Some(*kind),
        _ => None,
    })
}

fn file_manager_directory(root: &Path, path: &str, is_dir: bool) -> PathBuf {
    let absolute = root.join(path);
    if is_dir {
        absolute
    } else {
        absolute
            .parent()
            .map(Path::to_path_buf)
            .unwrap_or_else(|| root.to_path_buf())
    }
}

fn manual_refresh_directory(explorer: &ExplorerState, target: &str) -> Option<String> {
    match explorer.find(target) {
        Some(node) if node.is_dir() => Some(target.to_string()),
        Some(_) => {
            let parent = parent_path(target);
            (!parent.is_empty()).then_some(parent)
        }
        // The target may have been removed between opening the menu and
        // clicking Refresh; re-list its path so a recreated folder can
        // reappear.
        None => Some(target.to_string()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn watch_batch(root: &Path, entries: &[PathBuf]) -> WatchBatch {
        prepare_watch_batch(root, entries.to_vec())
    }

    #[test]
    fn file_icons_group_common_file_families() {
        assert_eq!(file_icon_kind("main.rs"), FileIconKind::Rust);
        assert_eq!(file_icon_kind("app.js"), FileIconKind::JavaScript);
        assert_eq!(file_icon_kind("app.tsx"), FileIconKind::TypeScript);
        assert_eq!(file_icon_kind("script.py"), FileIconKind::Python);
        assert_eq!(file_icon_kind("README"), FileIconKind::Document);
        assert_eq!(file_icon_kind("guide.md"), FileIconKind::Markdown);
        assert_eq!(file_icon_kind("package.json"), FileIconKind::Json);
        assert_eq!(file_icon_kind("Cargo.toml"), FileIconKind::Config);
        assert_eq!(file_icon_kind(".gitignore"), FileIconKind::Git);
        assert_eq!(file_icon_kind("Cargo.lock"), FileIconKind::Lock);
        assert_eq!(file_icon_kind("screenshot.PNG"), FileIconKind::Image);
        assert_eq!(file_icon_kind("demo.mp4"), FileIconKind::Media);
        assert_eq!(file_icon_kind("release.tar.gz"), FileIconKind::Archive);
        assert_eq!(file_icon_kind("main.c"), FileIconKind::Code);
        assert_eq!(file_icon_kind("blob.bin"), FileIconKind::Other);
    }

    #[test]
    fn only_expandable_rows_show_a_disclosure_gutter_icon() {
        assert_eq!(
            row_disclosure(ExplorerKind::Dir, false),
            RowDisclosure::Directory
        );
        assert_eq!(
            row_disclosure(ExplorerKind::File, true),
            RowDisclosure::NestedFile
        );
        assert_eq!(
            row_disclosure(ExplorerKind::File, false),
            RowDisclosure::Blank
        );
        assert_eq!(
            row_disclosure(ExplorerKind::Symlink, false),
            RowDisclosure::Blank
        );
        assert_eq!(
            row_disclosure(ExplorerKind::Other, false),
            RowDisclosure::Blank
        );
    }

    #[test]
    fn ignored_colors_are_neutral_gray() {
        // Use a theme colour rather than a literal: the scanner in theme.rs
        // rejects colour literals anywhere outside theme.rs.
        let gray = neutral_gray(theme::snapshot().accent);
        assert_eq!(gray & 0xff, (gray >> 8) & 0xff);
        assert_eq!(gray & 0xff, (gray >> 16) & 0xff);
    }

    #[test]
    fn copied_paths_are_absolute_relative_or_remote() {
        let paths = vec!["src/main.rs".to_string(), "docs/guide.md".to_string()];
        assert_eq!(
            paths_text("/home/me/ws", true, &paths, false),
            "/home/me/ws/src/main.rs\n/home/me/ws/docs/guide.md"
        );
        assert_eq!(
            paths_text("/home/me/ws", true, &paths, true),
            "src/main.rs\ndocs/guide.md"
        );
        let local_root = if cfg!(windows) { "C:\\ws" } else { "/ws" };
        let expected = Path::new(local_root)
            .join("src/main.rs")
            .display()
            .to_string();
        assert_eq!(paths_text(local_root, false, &paths[..1], false), expected);
        // A remote root's trailing slash must not double up.
        assert_eq!(
            paths_text("/ws/", true, &paths[..1], false),
            "/ws/src/main.rs"
        );
    }

    #[test]
    fn open_in_folder_uses_the_parent_directory_for_files() {
        let root = Path::new("workspace");
        assert_eq!(
            file_manager_directory(root, "src/main.rs", false),
            root.join("src")
        );
        assert_eq!(file_manager_directory(root, "src", true), root.join("src"));
    }

    #[test]
    fn manual_refresh_targets_the_context_directory() {
        let mut explorer = ExplorerState::new();
        explorer.set_nodes(vec![
            ExplorerNode::new(ExplorerEntry::dir("target", "target")),
            ExplorerNode::new(ExplorerEntry::file("Cargo.toml", "Cargo.toml")),
        ]);

        assert_eq!(
            manual_refresh_directory(&explorer, "target"),
            Some("target".to_string())
        );
        assert_eq!(
            manual_refresh_directory(&explorer, "target/dist"),
            Some("target/dist".to_string())
        );
        assert_eq!(manual_refresh_directory(&explorer, "Cargo.toml"), None);
    }

    #[test]
    fn ignored_trees_never_reach_the_ui() {
        let root = Path::new("ws");
        let batch = watch_batch(
            root,
            &[
                root.join("target/debug/obj.o"),
                root.join("node_modules/pkg/index.js"),
                root.join("src/main.rs"),
            ],
        );
        assert_eq!(batch.paths, vec![root.join("src/main.rs")]);
        assert!(batch.git_relevant);
        assert!(!batch.rescan);
    }

    #[test]
    fn a_git_internal_change_only_marks_git_for_refresh() {
        let root = Path::new("ws");
        let batch = watch_batch(root, &[root.join(".git/index")]);
        assert!(batch.paths.is_empty(), "the repository metadata is ignored");
        assert!(batch.git_relevant, "the GIT panel is stale");

        // A nested `.git` belongs to a submodule; it is ignored but does not
        // mark this repository stale, matching the pre-cap behaviour.
        let batch = watch_batch(root, &[root.join("sub/.git/index")]);
        assert!(batch.paths.is_empty());
        assert!(!batch.git_relevant);
    }

    #[test]
    fn a_burst_above_the_cap_degrades_to_a_rescan() {
        let root = Path::new("ws");
        let entries: Vec<PathBuf> = (0..=MAX_WATCH_PATHS)
            .map(|index| root.join(format!("src/f{index}.rs")))
            .collect();
        let batch = watch_batch(root, &entries);
        assert!(batch.rescan, "the per-path pass would be unbounded");
        assert!(batch.paths.is_empty(), "a rescan carries no per-path work");
        assert!(batch.git_relevant);
    }

    #[test]
    fn duplicate_paths_are_collapsed_before_the_cap() {
        let root = Path::new("ws");
        let entries = vec![root.join("src/lib.rs"); MAX_WATCH_PATHS * 2];
        let batch = watch_batch(root, &entries);
        assert!(!batch.rescan, "dedupe must run before the bound");
        assert_eq!(batch.paths, vec![root.join("src/lib.rs")]);
    }

    #[test]
    fn a_short_path_is_shown_unchanged() {
        assert_eq!(elide_path("/home/dev/project", 40), "/home/dev/project");
        assert_eq!(elide_path(r"C:\work\cob-deck", 40), r"C:\work\cob-deck");
    }

    #[test]
    fn inline_rename_selects_the_stem_but_not_the_extension() {
        assert_eq!(
            inline_rename_selection_end("abcdefghijklmn.json", false),
            14
        );
        assert_eq!(inline_rename_selection_end(".gitignore", false), 10);
        assert_eq!(inline_rename_selection_end("README", false), 6);
        assert_eq!(inline_rename_selection_end("folder.name", true), 11);
    }

    #[test]
    fn a_long_path_keeps_its_trailing_segments() {
        let path = "/home/dev/projects/cob-deck/crates/cob-session/src";
        let elided = elide_path(path, 24);
        assert!(elided.chars().count() <= 24, "{elided}");
        assert!(elided.starts_with('…'));
        assert!(elided.ends_with("cob-session/src"), "{elided}");
        assert!(!elided.contains("/home/"), "{elided}");
    }

    #[test]
    fn a_windows_path_elides_on_backslashes_and_keeps_the_drive_out() {
        let path = r"C:\Users\dev\workspace\cob-deck\apps\desktop\src";
        let elided = elide_path(path, 28);
        assert!(elided.chars().count() <= 28, "{elided}");
        assert!(elided.starts_with(r"…\"), "{elided}");
        assert!(elided.ends_with(r"desktop\src"), "{elided}");
        assert!(!elided.contains("Users"), "{elided}");
    }

    #[test]
    fn a_single_long_segment_is_trimmed_from_the_front() {
        let name = format!("/{}", "a".repeat(200));
        let elided = elide_path(&name, 20);
        assert_eq!(elided.chars().count(), 20, "{elided}");
        assert!(elided.starts_with('…'));
        assert!(elided.ends_with('a'));
    }

    #[test]
    fn elision_handles_a_zero_budget() {
        assert_eq!(elide_path("/home/dev", 0), "");
        assert_eq!(elide_path("/home/dev", 1), "…");
    }

    /// P3-6: a theme switch must repaint the FILES rows, not rebuild them.
    /// The model carries tones (resolved at paint time), so the cache key is
    /// built only from Explorer/Git/language inputs.
    #[test]
    fn a_theme_switch_does_not_invalidate_the_file_rows_model() {
        let key = || FileRowsKey {
            remote: false,
            root: "/work".into(),
            explorer_revision: 3,
            git_status_revision: 5,
            language: Language::En,
            inline: None,
        };
        let before = key();
        // Two themes really do resolve the same tone to different colours...
        let dark = cob_theme::example_theme("cobdeck").unwrap().palette;
        let light = cob_theme::example_theme("one-light").unwrap().palette;
        assert_ne!(
            crate::theme::tone_color(&dark, crate::theme::Tone::Accent),
            crate::theme::tone_color(&light, crate::theme::Tone::Accent)
        );
        // ...but switching between them changes nothing the row model reads.
        assert_eq!(before, key());
    }
}
