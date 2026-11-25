//! Pure file-explorer model.
//!
//! The UI owns one [`ExplorerState`] per workspace. It holds a lazy tree of
//! [`ExplorerNode`]s, the current multi-selection and the presentation settings
//! (sort, filter, hidden files, file nesting, custom badges). It performs no
//! I/O: the desktop layer lists a directory and hands the children back through
//! [`ExplorerState::set_children`].

use std::collections::{BTreeSet, HashMap};

mod glob;
mod nesting;

pub use glob::{Glob, GlobMatch, parse_hex_color};
pub use nesting::{NestingConfig, NestingIndex};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ExplorerKind {
    File,
    Dir,
    Symlink,
    Other,
}

impl ExplorerKind {
    pub fn is_dir(self) -> bool {
        matches!(self, Self::Dir)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ExplorerEntry {
    /// Workspace-relative path, using `/` separators.
    pub path: String,
    pub name: String,
    pub kind: ExplorerKind,
    pub mtime: Option<u64>,
    pub has_children: bool,
    pub readonly: bool,
}

impl ExplorerEntry {
    pub fn new(path: impl Into<String>, name: impl Into<String>, kind: ExplorerKind) -> Self {
        let kind = kind;
        Self {
            path: path.into(),
            name: name.into(),
            kind,
            mtime: None,
            has_children: kind.is_dir(),
            readonly: false,
        }
    }

    pub fn file(path: impl Into<String>, name: impl Into<String>) -> Self {
        Self::new(path, name, ExplorerKind::File)
    }

    pub fn dir(path: impl Into<String>, name: impl Into<String>) -> Self {
        Self::new(path, name, ExplorerKind::Dir)
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum SortOrder {
    /// Folders first, then files, both by name.
    #[default]
    Default,
    /// Files and folders interleaved by name.
    Mixed,
    /// Files before folders, both by name.
    FilesFirst,
    /// Folders first, then files by extension, then name.
    Type,
    /// Folders first, then files by modification time (newest first).
    Modified,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Decoration {
    pub badge: Option<String>,
    pub color: Option<u32>,
    pub tooltip: Option<String>,
}

/// A user-configured badge (`explorer.badges`), for example `*.lock` → `L`.
///
/// Patterns without a `/` are matched against the file name; patterns with one
/// are matched against the workspace-relative path, so `**/test_*.py` works.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BadgeRule {
    pattern: Glob,
    pub label: String,
    pub color: Option<u32>,
}

impl BadgeRule {
    /// Build a rule from settings. Invalid globs, empty labels and unparsable
    /// colors are rejected (the color falls back to the theme accent).
    pub fn new(pattern: &str, label: &str, color: Option<&str>) -> Option<Self> {
        let pattern = Glob::new(pattern)?;
        let label = label.trim();
        if label.is_empty() {
            return None;
        }
        Some(Self {
            pattern,
            label: label.to_string(),
            color: color.and_then(parse_hex_color),
        })
    }

    fn matches(&self, path: &str, name: &str) -> bool {
        self.pattern.is_match(name) || self.pattern.is_match(path)
    }
}

#[derive(Clone, Debug)]
pub struct ExplorerNode {
    pub entry: ExplorerEntry,
    pub expanded: bool,
    /// Whether `children` reflects a completed listing.
    pub loaded: bool,
    pub children: Vec<ExplorerNode>,
    pub error: Option<String>,
    pub decoration: Option<Decoration>,
}

impl ExplorerNode {
    pub fn new(entry: ExplorerEntry) -> Self {
        Self {
            entry,
            expanded: false,
            loaded: false,
            children: Vec::new(),
            error: None,
            decoration: None,
        }
    }

    pub fn is_dir(&self) -> bool {
        self.entry.kind.is_dir()
    }
}

/// One row in the flattened tree. The view renders exactly these rows and does
/// not walk the tree itself.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct VisibleRow {
    pub path: String,
    pub name: String,
    pub depth: usize,
    pub kind: ExplorerKind,
    /// A directory is expanded, or a file's nested group is expanded.
    pub expanded: bool,
    pub loaded: bool,
    pub selected: bool,
    pub has_error: bool,
    /// A file that groups other files through the nesting rules.
    pub has_nested: bool,
    pub decoration: Option<Decoration>,
}

#[derive(Clone, Debug)]
pub struct ExplorerState {
    nodes: Vec<ExplorerNode>,
    selection: BTreeSet<String>,
    /// Selection order for actions that need user intent rather than path
    /// order. Compare Selected uses the first two entries as left and right.
    selection_order: Vec<String>,
    /// The path a shift-click range starts from.
    anchor: Option<String>,
    sort: SortOrder,
    filter: String,
    show_hidden: bool,
    /// `explorer.fileNesting.*`, compiled once when settings change.
    nesting: NestingConfig,
    /// Nested groups the user collapsed. Kept as an override so toggling
    /// `fileNesting.expand` re-opens the groups that were never touched.
    nested_collapsed: BTreeSet<String>,
    /// `explorer.badges`, compiled once when settings change.
    badges: Vec<BadgeRule>,
    /// Bumped by every mutation that changes the flattened rows. The desktop
    /// layer caches the flattened row model against this value; a mutation that
    /// forgets to bump leaves stale rows on screen.
    revision: u64,
    /// Bumped by selection changes. The row model resolves `selected` while
    /// painting, so selection must not invalidate it.
    selection_revision: u64,
}

impl Default for ExplorerState {
    fn default() -> Self {
        Self {
            nodes: Vec::new(),
            selection: BTreeSet::new(),
            selection_order: Vec::new(),
            anchor: None,
            sort: SortOrder::Default,
            filter: String::new(),
            show_hidden: false,
            nesting: NestingConfig::default(),
            nested_collapsed: BTreeSet::new(),
            badges: Vec::new(),
            revision: 0,
            selection_revision: 0,
        }
    }
}

impl ExplorerState {
    pub fn new() -> Self {
        Self::default()
    }

    /// Monotonic revision of the tree and presentation settings. Selection is
    /// deliberately excluded: the FILES row model resolves `selected` while
    /// painting, so a click or an arrow key must not rebuild it.
    pub fn revision(&self) -> u64 {
        self.revision
    }

    /// Monotonic revision of the selection only.
    pub fn selection_revision(&self) -> u64 {
        self.selection_revision
    }

    fn touch(&mut self) {
        self.revision = self.revision.wrapping_add(1);
    }

    /// Selection changes get their own counter: the row model ignores them.
    fn touch_selection(&mut self) {
        self.selection_revision = self.selection_revision.wrapping_add(1);
    }

    pub fn set_nodes(&mut self, mut nodes: Vec<ExplorerNode>) {
        sort_nodes(&mut nodes, self.sort);
        self.nodes = nodes;
        self.prune_selection();
        self.touch();
    }

    pub fn set_sort(&mut self, sort: SortOrder) {
        self.sort = sort;
        sort_nodes(&mut self.nodes, sort);
        self.touch();
    }

    /// Root nodes, already sorted. Read-only: every mutation goes through the
    /// methods below so sorting and selection pruning cannot be skipped.
    pub fn nodes(&self) -> &[ExplorerNode] {
        &self.nodes
    }

    pub fn is_empty(&self) -> bool {
        self.nodes.is_empty()
    }

    pub fn show_hidden(&self) -> bool {
        self.show_hidden
    }

    pub fn set_show_hidden(&mut self, show_hidden: bool) {
        self.show_hidden = show_hidden;
        self.touch();
    }

    pub fn set_filter(&mut self, filter: impl Into<String>) {
        self.filter = filter.into();
        self.touch();
    }

    pub fn set_nesting(&mut self, nesting: NestingConfig) {
        self.nesting = nesting;
        self.touch();
    }

    pub fn set_badges(&mut self, badges: Vec<BadgeRule>) {
        self.badges = badges;
        self.touch();
    }

    pub fn find(&self, path: &str) -> Option<&ExplorerNode> {
        find_node(&self.nodes, path)
    }

    /// Every directory whose children came from disk, including directories
    /// inside collapsed branches. A manual refresh re-reads these listings so
    /// a later expand cannot reveal children that were stale while hidden.
    pub fn loaded_directory_paths(&self) -> Vec<String> {
        fn collect(nodes: &[ExplorerNode], paths: &mut Vec<String>) {
            for node in nodes {
                if node.is_dir() && node.loaded {
                    paths.push(node.entry.path.clone());
                }
                collect(&node.children, paths);
            }
        }

        let mut paths = Vec::new();
        collect(&self.nodes, &mut paths);
        paths
    }

    /// Replace a directory's children after a successful listing. The directory
    /// is marked loaded and expanded.
    pub fn set_children(&mut self, path: &str, mut children: Vec<ExplorerNode>) -> bool {
        sort_nodes(&mut children, self.sort);
        let Some(node) = find_node_mut(&mut self.nodes, path) else {
            return false;
        };
        node.children = children;
        node.loaded = true;
        node.error = None;
        node.expanded = true;
        self.prune_selection();
        self.touch();
        true
    }

    /// Merge a fresh root listing, preserving expansion of roots that remain.
    pub fn merge_roots(&mut self, mut roots: Vec<ExplorerNode>) {
        sort_nodes(&mut roots, self.sort);
        let mut existing: HashMap<String, ExplorerNode> = self
            .nodes
            .drain(..)
            .map(|root| (root.entry.path.clone(), root))
            .collect();
        let mut merged = Vec::with_capacity(roots.len());
        for mut root in roots {
            if let Some(old) = existing.remove(&root.entry.path) {
                root.expanded = old.expanded;
                root.loaded = old.loaded;
                root.children = old.children;
                root.decoration = old.decoration;
                root.error = old.error;
            }
            merged.push(root);
        }
        self.nodes = merged;
        self.prune_selection();
        self.touch();
    }

    /// Merge a fresh directory listing into the existing children. Nodes that
    /// are still present keep their expansion, loaded children and decoration;
    /// this is what makes an external file event refresh the tree without
    /// collapsing everything the user opened.
    pub fn merge_children(&mut self, path: &str, mut children: Vec<ExplorerNode>) -> bool {
        sort_nodes(&mut children, self.sort);
        let Some(node) = find_node_mut(&mut self.nodes, path) else {
            return false;
        };

        let mut existing: HashMap<String, ExplorerNode> = node
            .children
            .drain(..)
            .map(|child| (child.entry.path.clone(), child))
            .collect();
        let mut merged = Vec::with_capacity(children.len());
        for mut child in children {
            if let Some(old) = existing.remove(&child.entry.path) {
                child.expanded = old.expanded;
                child.loaded = old.loaded;
                child.children = old.children;
                child.decoration = old.decoration;
                child.error = old.error;
            }
            merged.push(child);
        }
        sort_nodes(&mut merged, self.sort);
        node.children = merged;
        node.loaded = true;
        node.error = None;
        self.prune_selection();
        self.touch();
        true
    }

    /// Insert or replace a node under `parent_path`. `None` means a root.
    pub fn insert(&mut self, parent_path: Option<&str>, mut node: ExplorerNode) -> bool {
        match parent_path {
            None => {
                self.nodes.retain(|root| root.entry.path != node.entry.path);
                self.nodes.push(node);
                sort_nodes(&mut self.nodes, self.sort);
                self.prune_selection();
                self.touch();
                true
            }
            Some(parent_path) => {
                let sort = self.sort;
                let Some(parent) = find_node_mut(&mut self.nodes, parent_path) else {
                    return false;
                };
                let old = parent
                    .children
                    .iter()
                    .position(|child| child.entry.path == node.entry.path)
                    .map(|index| parent.children.remove(index));
                if let Some(old) = old {
                    node.expanded = old.expanded;
                    node.loaded = old.loaded;
                    node.children = old.children;
                    node.decoration = old.decoration;
                }
                parent.children.push(node);
                sort_nodes(&mut parent.children, sort);
                parent.loaded = true;
                self.prune_selection();
                self.touch();
                true
            }
        }
    }

    /// Remove a node (and its subtree) by path.
    pub fn remove(&mut self, path: &str) -> bool {
        if remove_node(&mut self.nodes, path) {
            self.prune_selection();
            self.touch();
            true
        } else {
            false
        }
    }

    pub fn set_error(&mut self, path: &str, error: impl Into<String>) -> bool {
        let Some(node) = find_node_mut(&mut self.nodes, path) else {
            return false;
        };
        node.error = Some(error.into());
        node.loaded = false;
        node.expanded = false;
        self.touch();
        true
    }

    /// Toggle a directory. Returns the new expanded state, or `None` if the
    /// path is missing or not a directory.
    pub fn toggle(&mut self, path: &str) -> Option<bool> {
        let node = find_node_mut(&mut self.nodes, path)?;
        if !node.is_dir() {
            return None;
        }
        node.expanded = !node.expanded;
        let expanded = node.expanded;
        self.touch();
        Some(expanded)
    }

    pub fn set_expanded(&mut self, path: &str, expanded: bool) -> bool {
        let Some(node) = find_node_mut(&mut self.nodes, path) else {
            return false;
        };
        if !node.is_dir() {
            return false;
        }
        node.expanded = expanded;
        self.touch();
        true
    }

    // -- file nesting ------------------------------------------------------

    /// Whether a nested group is currently open. Groups start open when
    /// `fileNesting.expand` is set, unless the user collapsed them.
    pub fn nesting_expanded(&self, path: &str) -> bool {
        self.nesting.expand != self.nested_collapsed.contains(path)
    }

    /// Whether `path` groups at least one sibling through the nesting rules.
    pub fn has_nested(&self, path: &str) -> bool {
        if !self.nesting.enabled || !self.nesting.has_rules() {
            return false;
        }
        let Some(siblings) = sibling_slice(&self.nodes, path) else {
            return false;
        };
        nesting::index(&self.nesting, siblings, self.show_hidden).has_children(path)
    }

    /// Toggle a file's nested group. Returns the new expanded state, or `None`
    /// when `path` has no nested children.
    pub fn toggle_nested(&mut self, path: &str) -> Option<bool> {
        if !self.has_nested(path) {
            return None;
        }
        if !self.nested_collapsed.remove(path) {
            self.nested_collapsed.insert(path.to_string());
        }
        let expanded = self.nesting_expanded(path);
        self.touch();
        Some(expanded)
    }

    /// The first custom badge rule matching a row, as `(label, color)`.
    pub fn badge(&self, path: &str, name: &str) -> Option<(&str, Option<u32>)> {
        self.badges
            .iter()
            .find(|rule| rule.matches(path, name))
            .map(|rule| (rule.label.as_str(), rule.color))
    }

    pub fn set_decoration(&mut self, path: &str, decoration: Option<Decoration>) -> bool {
        let Some(node) = find_node_mut(&mut self.nodes, path) else {
            return false;
        };
        node.decoration = decoration;
        self.touch();
        true
    }

    pub fn apply_decorations(&mut self, decorations: &HashMap<String, Decoration>) {
        clear_decorations(&mut self.nodes);
        for (path, decoration) in decorations {
            if let Some(node) = find_node_mut(&mut self.nodes, path) {
                node.decoration = Some(decoration.clone());
            }
        }
        self.touch();
    }

    pub fn clear_decorations(&mut self) {
        clear_decorations(&mut self.nodes);
        self.touch();
    }

    // -- selection ---------------------------------------------------------

    pub fn select_only(&mut self, path: &str) {
        self.selection.clear();
        self.selection.insert(path.to_string());
        self.selection_order.clear();
        self.selection_order.push(path.to_string());
        self.anchor = Some(path.to_string());
        self.touch_selection();
    }

    pub fn toggle_selection(&mut self, path: &str) {
        if !self.selection.remove(path) {
            self.selection.insert(path.to_string());
            self.selection_order.push(path.to_string());
        } else {
            self.selection_order.retain(|selected| selected != path);
        }
        self.anchor = Some(path.to_string());
        self.touch_selection();
    }

    /// Shift-click across the flattened visible rows.
    pub fn select_range(&mut self, ordered: &[String], anchor: &str, target: &str) {
        let start = ordered.iter().position(|path| path == anchor);
        let end = ordered.iter().position(|path| path == target);
        let (Some(start), Some(end)) = (start, end) else {
            self.select_only(target);
            return;
        };
        let (lo, hi) = if start <= end {
            (start, end)
        } else {
            (end, start)
        };
        self.selection.clear();
        self.selection.extend(ordered[lo..=hi].iter().cloned());
        self.selection_order.clear();
        let range = &ordered[lo..=hi];
        if range.len() == 2 {
            // A two-row Shift selection still has a meaningful first entry:
            // the row the user was on before Shift-clicking.
            self.selection_order.push(anchor.to_string());
            if let Some(other) = range.iter().find(|path| path.as_str() != anchor) {
                self.selection_order.push(other.clone());
            }
        } else {
            self.selection_order.extend(range.iter().cloned());
        }
        self.anchor = Some(target.to_string());
        self.touch_selection();
    }

    pub fn clear_selection(&mut self) {
        self.selection.clear();
        self.selection_order.clear();
        self.anchor = None;
        self.touch_selection();
    }

    /// Expand every ancestor of `path`, select it and return whether it exists
    /// in the loaded tree. Used by `explorer.autoReveal` after opening a file.
    /// Nested groups along the way are opened as well.
    pub fn reveal(&mut self, path: &str) -> bool {
        if self.find(path).is_none() {
            return false;
        }
        let mut ancestor = String::new();
        for part in path.split('/') {
            if !ancestor.is_empty() {
                let _ = self.set_expanded(&ancestor, true);
                self.nested_collapsed.remove(&ancestor);
            }
            if !ancestor.is_empty() {
                ancestor.push('/');
            }
            ancestor.push_str(part);
        }

        // A nested file may be hidden by a *sibling* file rather than by one of
        // its path ancestors, so walk the claim chain upwards.
        let mut target = path.to_string();
        for _ in 0..16 {
            let parent = {
                let Some(siblings) = sibling_slice(&self.nodes, &target) else {
                    break;
                };
                if !self.nesting.enabled {
                    break;
                }
                let index = nesting::index(&self.nesting, siblings, self.show_hidden);
                let mut found = None;
                for (parent, children) in &index.children {
                    if children.iter().any(|position| {
                        siblings
                            .get(*position)
                            .is_some_and(|node| node.entry.path == target)
                    }) {
                        found = Some((*parent).to_string());
                        break;
                    }
                }
                found
            };
            let Some(parent) = parent else {
                break;
            };
            self.nested_collapsed.remove(&parent);
            target = parent;
        }

        self.select_only(path);
        true
    }

    /// Expand or collapse every directory in the loaded tree.
    pub fn set_all_expanded(&mut self, expanded: bool) {
        fn walk(nodes: &mut [ExplorerNode], expanded: bool) {
            for node in nodes {
                if node.is_dir() && node.loaded {
                    node.expanded = expanded;
                }
                walk(&mut node.children, expanded);
            }
        }
        walk(&mut self.nodes, expanded);
        self.touch();
    }

    pub fn is_selected(&self, path: &str) -> bool {
        self.selection.contains(path)
    }

    pub fn selected_count(&self) -> usize {
        self.selection.len()
    }

    /// The selected path when exactly one row is selected. Rename/delete
    /// dialogs require a single target; multi-selection is handled elsewhere.
    pub fn single_selection(&self) -> Option<&str> {
        if self.selection.len() != 1 {
            return None;
        }
        self.selection.iter().next().map(String::as_str)
    }

    pub fn anchor_path(&self) -> Option<&str> {
        self.anchor.as_deref()
    }

    pub fn selected_paths(&self) -> Vec<String> {
        self.selection.iter().cloned().collect()
    }

    /// Selected paths in the order the user selected them. This is separate
    /// from [`Self::selected_paths`], whose stable path order is useful for
    /// copy and file operations but would make Compare Selected directional
    /// in an arbitrary lexicographic order.
    pub fn selected_paths_in_selection_order(&self) -> Vec<String> {
        self.selection_order.clone()
    }

    /// Select every row currently visible, matching Explorer's `Ctrl+A`.
    /// Collapsed descendants are not selected.
    pub fn select_all_visible(&mut self) {
        let rows = self.visible_rows();
        self.selection = rows.iter().map(|row| row.path.clone()).collect();
        self.selection_order = rows.iter().map(|row| row.path.clone()).collect();
        self.anchor = rows.first().map(|row| row.path.clone());
        self.touch_selection();
    }

    // -- rendering ---------------------------------------------------------

    /// Flatten the visible tree in display order. When a filter is active,
    /// matching nodes and their ancestors are shown and ancestors are expanded
    /// so the match is visible. Nested files are emitted under their parent
    /// instead of at their sorted position.
    pub fn visible_rows(&self) -> Vec<VisibleRow> {
        let filter = self.filter.trim().to_lowercase();
        let mut rows = Vec::new();
        let index = self
            .nesting
            .enabled
            .then(|| nesting::index(&self.nesting, &self.nodes, self.show_hidden));
        collect_level(
            self,
            &self.nodes,
            Level::All,
            0,
            &filter,
            &mut rows,
            index.as_ref(),
            true,
        );
        rows
    }

    fn prune_selection(&mut self) {
        let mut existing = BTreeSet::new();
        collect_paths(&self.nodes, &mut existing);
        let before = self.selection.len();
        self.selection.retain(|path| existing.contains(path));
        self.selection_order.retain(|path| existing.contains(path));
        if self.selection.len() != before {
            self.touch_selection();
        }
        if self
            .anchor
            .as_ref()
            .is_some_and(|anchor| !existing.contains(anchor))
        {
            self.anchor = None;
        }
    }
}

/// A file operation that can be offered as a single undo step. The desktop
/// layer decides whether the inverse can actually be applied (trash restore may
/// be unavailable on a remote filesystem).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FileUndo {
    Created {
        path: String,
    },
    Renamed {
        from: String,
        to: String,
    },
    Copied {
        path: String,
    },
    Moved {
        from: String,
        to: String,
    },
    Trashed {
        path: String,
    },
    /// One user action that touched several entries (paste, multi-drop). The
    /// desktop layer applies the inverses in reverse order.
    Batch {
        operations: Vec<FileUndo>,
    },
}

#[derive(Clone, Debug)]
pub struct UndoStack {
    entries: Vec<FileUndo>,
    limit: usize,
}

impl Default for UndoStack {
    fn default() -> Self {
        Self {
            entries: Vec::new(),
            limit: 50,
        }
    }
}

impl UndoStack {
    pub fn new(limit: usize) -> Self {
        Self {
            entries: Vec::new(),
            limit: limit.max(1),
        }
    }

    pub fn push(&mut self, entry: FileUndo) {
        if self.entries.len() >= self.limit {
            self.entries.remove(0);
        }
        self.entries.push(entry);
    }

    pub fn pop(&mut self) -> Option<FileUndo> {
        self.entries.pop()
    }

    pub fn clear(&mut self) {
        self.entries.clear();
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }
}

fn compare_nodes(a: &ExplorerNode, b: &ExplorerNode, sort: SortOrder) -> std::cmp::Ordering {
    use std::cmp::Ordering;

    let a_dir = a.is_dir();
    let b_dir = b.is_dir();
    match sort {
        SortOrder::Mixed => {}
        SortOrder::FilesFirst => {
            if a_dir != b_dir {
                return if a_dir {
                    Ordering::Greater
                } else {
                    Ordering::Less
                };
            }
        }
        _ => {
            if a_dir != b_dir {
                return if a_dir {
                    Ordering::Less
                } else {
                    Ordering::Greater
                };
            }
        }
    }

    match sort {
        SortOrder::Type => {
            let a_ext = extension(&a.entry.name);
            let b_ext = extension(&b.entry.name);
            a_ext
                .cmp(&b_ext)
                .then_with(|| compare_names(&a.entry.name, &b.entry.name))
        }
        SortOrder::Modified => b
            .entry
            .mtime
            .unwrap_or(0)
            .cmp(&a.entry.mtime.unwrap_or(0))
            .then_with(|| compare_names(&a.entry.name, &b.entry.name)),
        _ => compare_names(&a.entry.name, &b.entry.name),
    }
}

fn compare_names(a: &str, b: &str) -> std::cmp::Ordering {
    a.to_lowercase()
        .cmp(&b.to_lowercase())
        .then_with(|| a.cmp(b))
}

fn extension(name: &str) -> String {
    name.rsplit_once('.')
        .map(|(_, extension)| extension.to_lowercase())
        .unwrap_or_default()
}

fn sort_nodes(nodes: &mut [ExplorerNode], sort: SortOrder) {
    nodes.sort_by(|a, b| compare_nodes(a, b, sort));
    for node in nodes {
        sort_nodes(&mut node.children, sort);
    }
}

fn find_node<'a>(nodes: &'a [ExplorerNode], path: &str) -> Option<&'a ExplorerNode> {
    for node in nodes {
        if node.entry.path == path {
            return Some(node);
        }
        if path.starts_with(&node.entry.path)
            && let Some(found) = find_node(&node.children, path)
        {
            return Some(found);
        }
    }
    None
}

fn find_node_mut<'a>(nodes: &'a mut [ExplorerNode], path: &str) -> Option<&'a mut ExplorerNode> {
    for node in nodes {
        if node.entry.path == path {
            return Some(node);
        }
        if path.starts_with(&node.entry.path)
            && let Some(found) = find_node_mut(&mut node.children, path)
        {
            return Some(found);
        }
    }
    None
}

/// The sibling list that contains `path` (the root list for a root path).
fn sibling_slice<'a>(nodes: &'a [ExplorerNode], path: &str) -> Option<&'a [ExplorerNode]> {
    for node in nodes {
        if node.entry.path == path {
            return Some(nodes);
        }
        if path.starts_with(&node.entry.path)
            && let Some(found) = sibling_slice(&node.children, path)
        {
            return Some(found);
        }
    }
    None
}

fn remove_node(nodes: &mut Vec<ExplorerNode>, path: &str) -> bool {
    if let Some(index) = nodes.iter().position(|node| node.entry.path == path) {
        nodes.remove(index);
        return true;
    }
    for node in nodes {
        if path.starts_with(&node.entry.path) && remove_node(&mut node.children, path) {
            return true;
        }
    }
    false
}

fn collect_paths(nodes: &[ExplorerNode], paths: &mut BTreeSet<String>) {
    for node in nodes {
        paths.insert(node.entry.path.clone());
        collect_paths(&node.children, paths);
    }
}

fn clear_decorations(nodes: &mut [ExplorerNode]) {
    for node in nodes {
        node.decoration = None;
        clear_decorations(&mut node.children);
    }
}

/// Which siblings of one listing to emit: the whole listing, or the indices of
/// one nested group.
#[derive(Clone, Copy)]
enum Level<'a> {
    All,
    Indices(&'a [usize]),
}

fn collect_rows(
    state: &ExplorerState,
    node: &ExplorerNode,
    depth: usize,
    filter: &str,
    rows: &mut Vec<VisibleRow>,
) {
    if !state.show_hidden && node.entry.name.starts_with('.') {
        return;
    }

    let self_matches = matches_filter(node, filter);
    let child_matches = !filter.is_empty()
        && node
            .children
            .iter()
            .any(|child| subtree_matches(child, filter));
    if !filter.is_empty() && !self_matches && !child_matches {
        return;
    }

    // A filter must reveal the matching descendant even if the user had the
    // parent collapsed before typing.
    let expanded = node.expanded || (!filter.is_empty() && child_matches);
    rows.push(VisibleRow {
        path: node.entry.path.clone(),
        name: node.entry.name.clone(),
        depth,
        kind: node.entry.kind,
        expanded,
        loaded: node.loaded,
        selected: state.selection.contains(&node.entry.path),
        has_error: node.error.is_some(),
        has_nested: false,
        decoration: node.decoration.clone(),
    });

    if expanded {
        let index = state
            .nesting
            .enabled
            .then(|| nesting::index(&state.nesting, &node.children, state.show_hidden));
        collect_level(
            state,
            &node.children,
            Level::All,
            depth + 1,
            filter,
            rows,
            index.as_ref(),
            true,
        );
    }
}

#[allow(clippy::too_many_arguments)]
fn collect_level(
    state: &ExplorerState,
    siblings: &[ExplorerNode],
    level: Level<'_>,
    depth: usize,
    filter: &str,
    rows: &mut Vec<VisibleRow>,
    index: Option<&NestingIndex<'_>>,
    top_level: bool,
) {
    match level {
        Level::All => {
            for position in 0..siblings.len() {
                collect_sibling(
                    state, siblings, position, depth, filter, rows, index, top_level,
                );
            }
        }
        Level::Indices(indices) => {
            for &position in indices {
                collect_sibling(
                    state, siblings, position, depth, filter, rows, index, top_level,
                );
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn collect_sibling(
    state: &ExplorerState,
    siblings: &[ExplorerNode],
    position: usize,
    depth: usize,
    filter: &str,
    rows: &mut Vec<VisibleRow>,
    index: Option<&NestingIndex<'_>>,
    top_level: bool,
) {
    let Some(node) = siblings.get(position) else {
        return;
    };
    if top_level && index.is_some_and(|index| index.is_claimed(&node.entry.path)) {
        return;
    }
    if node.is_dir() {
        collect_rows(state, node, depth, filter, rows);
        return;
    }
    if !state.show_hidden && node.entry.name.starts_with('.') {
        return;
    }

    let nested = index.and_then(|index| index.children_of(&node.entry.path));
    let self_matches = matches_filter(node, filter);
    let nested_matches = nested.is_some_and(|nested| {
        let Some(index) = index else {
            return false;
        };
        nested.iter().any(|child| {
            siblings
                .get(*child)
                .is_some_and(|child| nested_subtree_matches(child, siblings, filter, index))
        })
    });
    if !filter.is_empty() && !self_matches && !nested_matches {
        return;
    }

    let expanded = nested.is_some()
        && (state.nesting_expanded(&node.entry.path) || (!filter.is_empty() && nested_matches));
    rows.push(VisibleRow {
        path: node.entry.path.clone(),
        name: node.entry.name.clone(),
        depth,
        kind: node.entry.kind,
        expanded,
        loaded: true,
        selected: state.selection.contains(&node.entry.path),
        has_error: node.error.is_some(),
        has_nested: nested.is_some(),
        decoration: node.decoration.clone(),
    });

    if expanded && let Some(nested) = nested {
        collect_level(
            state,
            siblings,
            Level::Indices(nested),
            depth + 1,
            filter,
            rows,
            index,
            false,
        );
    }
}

fn matches_filter(node: &ExplorerNode, filter: &str) -> bool {
    filter.is_empty()
        || node.entry.name.to_lowercase().contains(filter)
        || node.entry.path.to_lowercase().contains(filter)
}

fn nested_subtree_matches(
    node: &ExplorerNode,
    siblings: &[ExplorerNode],
    filter: &str,
    index: &NestingIndex<'_>,
) -> bool {
    if matches_filter(node, filter) {
        return true;
    }
    index.children_of(&node.entry.path).is_some_and(|children| {
        children.iter().any(|child| {
            siblings
                .get(*child)
                .is_some_and(|child| nested_subtree_matches(child, siblings, filter, index))
        })
    })
}

fn subtree_matches(node: &ExplorerNode, filter: &str) -> bool {
    if filter.is_empty() {
        return true;
    }
    if node.entry.name.to_lowercase().contains(filter)
        || node.entry.path.to_lowercase().contains(filter)
    {
        return true;
    }
    node.children
        .iter()
        .any(|child| subtree_matches(child, filter))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn file(path: &str) -> ExplorerNode {
        ExplorerNode::new(ExplorerEntry::file(path, path.rsplit('/').next().unwrap()))
    }

    fn dir(path: &str, children: Vec<ExplorerNode>) -> ExplorerNode {
        let name = path.rsplit('/').next().unwrap();
        let mut node = ExplorerNode::new(ExplorerEntry::dir(path, name));
        node.children = children;
        node.loaded = true;
        node.expanded = true;
        node
    }

    #[test]
    fn sorts_folders_first_and_files_by_name() {
        let mut state = ExplorerState::new();
        state.set_nodes(vec![
            file("zeta.txt"),
            dir("src", vec![]),
            file("Alpha.txt"),
            dir("docs", vec![]),
        ]);
        let names: Vec<_> = state
            .nodes
            .iter()
            .map(|node| node.entry.name.as_str())
            .collect();
        assert_eq!(names, vec!["docs", "src", "Alpha.txt", "zeta.txt"]);
    }

    #[test]
    fn every_sort_order_orders_siblings_and_nested_children() {
        fn names(nodes: &[ExplorerNode]) -> Vec<&str> {
            nodes.iter().map(|node| node.entry.name.as_str()).collect()
        }

        let mut state = ExplorerState::new();
        state.set_sort(SortOrder::Mixed);
        state.set_nodes(vec![
            file("zeta.txt"),
            dir("src", vec![file("src/b.rs"), file("src/a.rs")]),
            file("Alpha.txt"),
        ]);
        assert_eq!(names(&state.nodes), ["Alpha.txt", "src", "zeta.txt"]);
        // `sort_nodes` recurses, so a directory's children follow the same
        // order as the roots.
        assert_eq!(names(&state.nodes[1].children), ["a.rs", "b.rs"]);

        state.set_sort(SortOrder::FilesFirst);
        assert_eq!(names(&state.nodes), ["Alpha.txt", "zeta.txt", "src"]);

        // Type: directories first, then files by extension and name.
        state.set_nodes(vec![
            file("z.rs"),
            file("b.md"),
            file("a.rs"),
            dir("src", vec![]),
        ]);
        state.set_sort(SortOrder::Type);
        assert_eq!(names(&state.nodes), ["src", "b.md", "a.rs", "z.rs"]);

        // Modified: directories first, then the newest file; a file with no
        // recorded mtime sorts as the oldest instead of jumping to the top.
        let mut old = file("old.txt");
        old.entry.mtime = Some(100);
        let mut new = file("new.txt");
        new.entry.mtime = Some(300);
        let undated = file("undated.txt");
        state.set_nodes(vec![old, new, undated, dir("src", vec![])]);
        state.set_sort(SortOrder::Modified);
        assert_eq!(
            names(&state.nodes),
            ["src", "new.txt", "old.txt", "undated.txt"]
        );
    }

    #[test]
    fn merging_roots_keeps_state_of_surviving_workspaces() {
        let mut state = ExplorerState::new();
        state.set_nodes(vec![
            dir("alpha", vec![file("alpha/a.txt")]),
            dir("gone", vec![]),
        ]);
        state.set_expanded("alpha", false);
        state.set_decoration(
            "alpha",
            Some(Decoration {
                badge: Some("M".to_string()),
                color: Some(0xff0000),
                tooltip: Some("modified".to_string()),
            }),
        );
        state.select_only("alpha/a.txt");

        // A folder refresh returns fresh root nodes without children; the
        // merge must keep what the user opened and decorated, add the new
        // workspace and drop the one that is no longer open.
        state.merge_roots(vec![dir("alpha", vec![]), dir("beta", vec![])]);

        let alpha = state.find("alpha").unwrap();
        assert!(!alpha.expanded, "the collapsed folder stayed collapsed");
        assert!(alpha.loaded, "the loaded listing was dropped");
        assert_eq!(alpha.children.len(), 1);
        assert_eq!(
            alpha
                .decoration
                .as_ref()
                .and_then(|decoration| decoration.badge.as_deref()),
            Some("M")
        );
        assert!(state.find("gone").is_none());
        assert!(state.find("beta").is_some());
        assert!(state.is_selected("alpha/a.txt"));
        let roots: Vec<&str> = state
            .nodes
            .iter()
            .map(|node| node.entry.name.as_str())
            .collect();
        assert_eq!(roots, ["alpha", "beta"]);
    }

    #[test]
    fn loaded_directory_paths_include_collapsed_branches() {
        let mut state = ExplorerState::new();
        state.set_nodes(vec![dir(
            "target",
            vec![dir("target/dist", vec![file("target/dist/app.exe")])],
        )]);
        state.set_expanded("target", false);
        state.set_expanded("target/dist", false);

        assert_eq!(
            state.loaded_directory_paths(),
            ["target".to_string(), "target/dist".to_string()]
        );
    }

    #[test]
    fn every_model_mutation_bumps_the_revision() {
        fn assert_bump(state: &mut ExplorerState, before: &mut u64) {
            assert!(
                state.revision() > *before,
                "a tree mutation must bump the revision, otherwise the cached FILES rows go stale"
            );
            *before = state.revision();
        }
        /// Selection has its own counter; the row model no longer holds it.
        fn assert_selection_bump(state: &mut ExplorerState, before: &mut u64) {
            assert!(
                state.selection_revision() > *before,
                "a selection change must bump the selection revision"
            );
            *before = state.selection_revision();
        }

        let mut state = ExplorerState::new();
        let mut before = state.revision();
        let mut selection_before = state.selection_revision();
        state.set_nodes(vec![dir(
            "src",
            vec![file("src/main.rs"), file("src/lib.rs")],
        )]);
        assert_bump(&mut state, &mut before);
        state.set_children("src", vec![file("src/main.rs")]);
        assert_bump(&mut state, &mut before);
        state.set_sort(SortOrder::Mixed);
        assert_bump(&mut state, &mut before);
        state.set_show_hidden(true);
        assert_bump(&mut state, &mut before);
        state.set_filter("main");
        assert_bump(&mut state, &mut before);
        state.set_nesting(NestingConfig::default());
        assert_bump(&mut state, &mut before);
        state.set_badges(Vec::new());
        assert_bump(&mut state, &mut before);
        state.set_expanded("src", false);
        assert_bump(&mut state, &mut before);
        state.toggle("src");
        assert_bump(&mut state, &mut before);
        state.set_all_expanded(true);
        assert_bump(&mut state, &mut before);
        state.select_only("src");
        assert_selection_bump(&mut state, &mut selection_before);
        state.toggle_selection("src/main.rs");
        assert_selection_bump(&mut state, &mut selection_before);
        state.select_range(&["src".to_string()], "src", "src");
        assert_selection_bump(&mut state, &mut selection_before);
        state.clear_selection();
        assert_selection_bump(&mut state, &mut selection_before);
        state.select_all_visible();
        assert_selection_bump(&mut state, &mut selection_before);
        state.insert(None, dir("tools", vec![]));
        assert_bump(&mut state, &mut before);
        state.remove("tools");
        assert_bump(&mut state, &mut before);
        state.set_decoration("src", None);
        assert_bump(&mut state, &mut before);
        state.apply_decorations(&HashMap::new());
        assert_bump(&mut state, &mut before);
        state.clear_decorations();
        assert_bump(&mut state, &mut before);
    }

    #[test]
    fn visible_rows_respect_collapse() {
        let mut state = ExplorerState::new();
        state.set_nodes(vec![dir(
            "src",
            vec![file("src/main.rs"), file("src/lib.rs")],
        )]);
        assert_eq!(state.visible_rows().len(), 3);

        state.set_expanded("src", false);
        let rows = state.visible_rows();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].path, "src");
        assert!(!rows[0].expanded);
    }

    #[test]
    fn filter_reveals_matching_descendants_and_ancestors() {
        let mut state = ExplorerState::new();
        state.set_nodes(vec![dir(
            "src",
            vec![file("src/main.rs"), file("src/other.txt")],
        )]);
        state.set_expanded("src", false);
        state.filter = "main".to_string();

        let rows = state.visible_rows();
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0].path, "src");
        assert!(rows[0].expanded);
        assert_eq!(rows[1].path, "src/main.rs");
    }

    #[test]
    fn set_children_marks_loaded_and_expanded() {
        let mut state = ExplorerState::new();
        state.set_nodes(vec![ExplorerNode::new(ExplorerEntry::dir("src", "src"))]);
        assert!(state.set_children("src", vec![file("src/main.rs"), file("src/App.rs")]));

        let node = state.find("src").unwrap();
        assert!(node.loaded);
        assert!(node.expanded);
        let names: Vec<_> = node
            .children
            .iter()
            .map(|child| child.entry.name.as_str())
            .collect();
        assert_eq!(names, vec!["App.rs", "main.rs"]);
    }

    #[test]
    fn selection_modes_and_range() {
        let mut state = ExplorerState::new();
        state.select_only("a");
        assert!(state.is_selected("a"));
        state.toggle_selection("b");
        assert!(state.is_selected("b"));
        assert_eq!(state.selected_paths_in_selection_order(), vec!["a", "b"]);
        state.toggle_selection("a");
        assert!(!state.is_selected("a"));
        assert_eq!(state.selected_count(), 1);
        assert_eq!(state.single_selection(), Some("b"));
        assert_eq!(state.selected_paths_in_selection_order(), vec!["b"]);

        let ordered = vec![
            "a".to_string(),
            "b".to_string(),
            "c".to_string(),
            "d".to_string(),
        ];
        state.select_range(&ordered, "d", "b");
        assert_eq!(state.selected_paths(), vec!["b", "c", "d"]);
        assert_eq!(
            state.selected_paths_in_selection_order(),
            vec!["b", "c", "d"]
        );
        assert_eq!(state.anchor_path(), Some("b"));
        assert_eq!(state.single_selection(), None);
    }

    #[test]
    fn selection_order_is_independent_of_path_order() {
        let mut state = ExplorerState::new();
        state.select_only("z.txt");
        state.toggle_selection("a.txt");
        assert_eq!(state.selected_paths(), vec!["a.txt", "z.txt"]);
        assert_eq!(
            state.selected_paths_in_selection_order(),
            vec!["z.txt", "a.txt"]
        );

        let mut state = ExplorerState::new();
        let ordered = ["a.txt", "b.txt", "c.txt"]
            .iter()
            .map(|path| path.to_string())
            .collect::<Vec<_>>();
        state.select_only("c.txt");
        state.select_range(&ordered, "c.txt", "b.txt");
        assert_eq!(
            state.selected_paths_in_selection_order(),
            vec!["c.txt", "b.txt"]
        );
    }

    #[test]
    fn select_all_only_takes_visible_rows() {
        let mut state = ExplorerState::new();
        state.set_nodes(vec![dir("src", vec![file("src/main.rs")]), file("lib.rs")]);
        state.set_expanded("src", false);
        state.select_all_visible();
        assert_eq!(state.selected_paths(), vec!["lib.rs", "src"]);
        assert!(!state.is_selected("src/main.rs"));

        state.set_expanded("src", true);
        state.select_all_visible();
        assert!(state.is_selected("src/main.rs"));
    }

    #[test]
    fn selection_is_pruned_when_a_subtree_is_replaced() {
        let mut state = ExplorerState::new();
        state.set_nodes(vec![dir("src", vec![file("src/main.rs")])]);
        state.select_only("src/main.rs");
        state.set_children("src", vec![file("src/lib.rs")]);
        assert!(!state.is_selected("src/main.rs"));
        assert!(state.anchor.is_none());
    }

    #[test]
    fn decorations_are_applied_and_cleared() {
        let mut state = ExplorerState::new();
        state.set_nodes(vec![dir("src", vec![file("src/main.rs")])]);
        let mut decorations = HashMap::new();
        decorations.insert(
            "src/main.rs".to_string(),
            Decoration {
                badge: Some("M".to_string()),
                color: Some(0xff0000),
                tooltip: None,
            },
        );
        state.apply_decorations(&decorations);

        let row = state
            .visible_rows()
            .into_iter()
            .find(|row| row.path == "src/main.rs")
            .unwrap();
        assert_eq!(row.decoration.unwrap().badge.as_deref(), Some("M"));

        state.clear_decorations();
        let row = state
            .visible_rows()
            .into_iter()
            .find(|row| row.path == "src/main.rs")
            .unwrap();
        assert!(row.decoration.is_none());
    }

    #[test]
    fn merge_children_preserves_expansion_and_selection() {
        let mut state = ExplorerState::new();
        state.set_nodes(vec![dir(
            "src",
            vec![dir("src/a", vec![file("src/a/x.rs")]), file("src/main.rs")],
        )]);
        state.select_only("src/a/x.rs");

        state.merge_children(
            "src",
            vec![
                dir("src/a", vec![]),
                file("src/lib.rs"),
                file("src/main.rs"),
            ],
        );

        let a = state.find("src/a").unwrap();
        assert!(a.expanded);
        assert!(a.loaded);
        assert_eq!(a.children.len(), 1);
        assert!(state.find("src/lib.rs").is_some());
        assert!(state.is_selected("src/a/x.rs"));
    }

    #[test]
    fn insert_and_remove_nodes() {
        let mut state = ExplorerState::new();
        state.set_nodes(vec![dir("src", vec![file("src/main.rs")])]);
        assert!(state.insert(Some("src"), file("src/lib.rs")));
        assert!(state.find("src/lib.rs").is_some());

        assert!(state.remove("src/main.rs"));
        assert!(state.find("src/main.rs").is_none());
        assert!(!state.remove("src/missing.rs"));
    }

    #[test]
    fn reveal_expands_ancestors_and_selects() {
        let mut state = ExplorerState::new();
        let mut root = dir("src", vec![]);
        root.expanded = false;
        state.set_nodes(vec![root]);
        // Children are only reachable once the directory has been loaded; the
        // reveal path is exercised on a loaded tree.
        state.set_children("src", vec![dir("src/a", vec![file("src/a/x.rs")])]);
        state.set_expanded("src", false);
        state.set_expanded("src/a", false);

        assert!(state.reveal("src/a/x.rs"));
        assert!(state.is_selected("src/a/x.rs"));
        assert!(state.find("src").unwrap().expanded);
        assert!(state.find("src/a").unwrap().expanded);
        assert!(!state.reveal("src/missing.rs"));
    }

    #[test]
    fn undo_stack_is_bounded() {
        let mut stack = UndoStack::new(2);
        stack.push(FileUndo::Created {
            path: "a".to_string(),
        });
        stack.push(FileUndo::Created {
            path: "b".to_string(),
        });
        stack.push(FileUndo::Created {
            path: "c".to_string(),
        });
        assert_eq!(stack.len(), 2);
        assert!(matches!(
            stack.pop(),
            Some(FileUndo::Created { path }) if path == "c"
        ));
    }

    #[test]
    fn undo_stack_keeps_a_batch_as_one_step() {
        let mut stack = UndoStack::new(10);
        stack.push(FileUndo::Batch {
            operations: vec![
                FileUndo::Copied {
                    path: "a".to_string(),
                },
                FileUndo::Copied {
                    path: "b".to_string(),
                },
            ],
        });
        assert_eq!(stack.len(), 1);
        assert!(matches!(
            stack.pop(),
            Some(FileUndo::Batch { operations }) if operations.len() == 2
        ));
    }

    // -- file nesting ------------------------------------------------------

    fn nesting_state(patterns: &[(&str, &str)]) -> ExplorerState {
        let mut state = ExplorerState::new();
        state.nesting = NestingConfig::compile(true, true, patterns.iter().copied());
        state.set_nodes(vec![dir(
            "src",
            vec![
                file("src/index.js"),
                file("src/index.js.map"),
                file("src/index.ts"),
                file("src/readme.md"),
            ],
        )]);
        state
    }

    fn row_paths(state: &ExplorerState) -> Vec<(String, usize, bool)> {
        state
            .visible_rows()
            .into_iter()
            .map(|row| (row.path, row.depth, row.has_nested))
            .collect()
    }

    #[test]
    fn nesting_groups_files_under_their_parent() {
        let state = nesting_state(&[("*.ts", "${capture}.js"), ("*.js", "${capture}.js.map")]);
        let rows = row_paths(&state);
        assert_eq!(
            rows,
            vec![
                ("src".to_string(), 0, false),
                ("src/index.ts".to_string(), 1, true),
                ("src/index.js".to_string(), 2, true),
                ("src/index.js.map".to_string(), 3, false),
                ("src/readme.md".to_string(), 1, false),
            ]
        );

        // The nested files keep their real paths, so opening them still works.
        assert!(state.find("src/index.js.map").is_some());
    }

    #[test]
    fn collapsed_nested_group_hides_its_children() {
        let mut state = nesting_state(&[("*.ts", "${capture}.js")]);
        assert_eq!(state.toggle_nested("src/index.ts"), Some(false));
        let rows = row_paths(&state);
        assert!(!rows.iter().any(|(path, _, _)| path == "src/index.js"));

        assert_eq!(state.toggle_nested("src/index.ts"), Some(true));
        let rows = row_paths(&state);
        assert!(rows.iter().any(|(path, _, _)| path == "src/index.js"));
        assert_eq!(state.toggle_nested("src/readme.md"), None);
    }

    #[test]
    fn filter_reveals_nested_matches() {
        let mut state = nesting_state(&[("*.ts", "${capture}.js"), ("*.js", "${capture}.js.map")]);
        state.toggle_nested("src/index.ts");
        assert!(
            !state
                .visible_rows()
                .iter()
                .any(|row| row.path == "src/index.js")
        );

        state.filter = "map".to_string();
        let rows = row_paths(&state);
        let paths: Vec<&str> = rows.iter().map(|(path, _, _)| path.as_str()).collect();
        assert_eq!(
            paths,
            vec!["src", "src/index.ts", "src/index.js", "src/index.js.map"]
        );
    }

    #[test]
    fn reveal_opens_collapsed_nested_groups() {
        let mut state = nesting_state(&[("*.ts", "${capture}.js")]);
        state.toggle_nested("src/index.ts");
        assert!(
            !state
                .visible_rows()
                .iter()
                .any(|row| row.path == "src/index.js")
        );

        assert!(state.reveal("src/index.js"));
        assert!(state.is_selected("src/index.js"));
        assert!(
            state
                .visible_rows()
                .iter()
                .any(|row| row.path == "src/index.js")
        );
    }

    #[test]
    fn disabled_nesting_keeps_every_file_at_its_sorted_position() {
        let mut state = nesting_state(&[("*.ts", "${capture}.js")]);
        state.nesting.enabled = false;
        let rows = row_paths(&state);
        assert_eq!(rows.len(), 5);
        assert!(!rows.iter().any(|(_, _, has_nested)| *has_nested));
        assert_eq!(state.toggle_nested("src/index.ts"), None);
    }

    #[test]
    fn badge_rules_match_names_and_paths() {
        let mut state = ExplorerState::new();
        state.badges = vec![
            BadgeRule::new("*.lock", "L", Some("#ff8800")).unwrap(),
            BadgeRule::new("**/test_*.rs", "T", None).unwrap(),
        ];
        assert_eq!(
            state.badge("Cargo.lock", "Cargo.lock"),
            Some(("L", Some(0xff8800)))
        );
        assert_eq!(
            state.badge("src/test_glob.rs", "test_glob.rs"),
            Some(("T", None))
        );
        assert_eq!(state.badge("src/glob.rs", "glob.rs"), None);
        assert!(BadgeRule::new("", "x", None).is_none());
        assert!(BadgeRule::new("*.rs", " ", None).is_none());
    }
}
