//! Pure file-explorer model.
//!
//! The UI owns one [`ExplorerState`] per workspace. It holds a lazy tree of
//! [`ExplorerNode`]s, the current multi-selection and the presentation settings
//! (sort, filter, hidden files). It performs no I/O: the desktop layer lists a
//! directory and hands the children back through [`ExplorerState::set_children`].

use std::collections::{BTreeSet, HashMap};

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
    pub expanded: bool,
    pub loaded: bool,
    pub selected: bool,
    pub has_error: bool,
    pub decoration: Option<Decoration>,
}

#[derive(Clone, Debug)]
pub struct ExplorerState {
    pub nodes: Vec<ExplorerNode>,
    pub selection: BTreeSet<String>,
    /// The path a shift-click range starts from.
    pub anchor: Option<String>,
    pub sort: SortOrder,
    pub filter: String,
    pub show_hidden: bool,
}

impl Default for ExplorerState {
    fn default() -> Self {
        Self {
            nodes: Vec::new(),
            selection: BTreeSet::new(),
            anchor: None,
            sort: SortOrder::Default,
            filter: String::new(),
            show_hidden: false,
        }
    }
}

impl ExplorerState {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn set_nodes(&mut self, mut nodes: Vec<ExplorerNode>) {
        sort_nodes(&mut nodes, self.sort);
        self.nodes = nodes;
        self.prune_selection();
    }

    pub fn set_sort(&mut self, sort: SortOrder) {
        self.sort = sort;
        sort_nodes(&mut self.nodes, sort);
    }

    pub fn find(&self, path: &str) -> Option<&ExplorerNode> {
        find_node(&self.nodes, path)
    }

    pub fn find_mut(&mut self, path: &str) -> Option<&mut ExplorerNode> {
        find_node_mut(&mut self.nodes, path)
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
                true
            }
        }
    }

    /// Remove a node (and its subtree) by path.
    pub fn remove(&mut self, path: &str) -> bool {
        if remove_node(&mut self.nodes, path) {
            self.prune_selection();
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
        Some(node.expanded)
    }

    pub fn set_expanded(&mut self, path: &str, expanded: bool) -> bool {
        let Some(node) = find_node_mut(&mut self.nodes, path) else {
            return false;
        };
        if !node.is_dir() {
            return false;
        }
        node.expanded = expanded;
        true
    }

    pub fn set_decoration(&mut self, path: &str, decoration: Option<Decoration>) -> bool {
        let Some(node) = find_node_mut(&mut self.nodes, path) else {
            return false;
        };
        node.decoration = decoration;
        true
    }

    pub fn apply_decorations(&mut self, decorations: &HashMap<String, Decoration>) {
        clear_decorations(&mut self.nodes);
        for (path, decoration) in decorations {
            if let Some(node) = find_node_mut(&mut self.nodes, path) {
                node.decoration = Some(decoration.clone());
            }
        }
    }

    pub fn clear_decorations(&mut self) {
        clear_decorations(&mut self.nodes);
    }

    // -- selection ---------------------------------------------------------

    pub fn select_only(&mut self, path: &str) {
        self.selection.clear();
        self.selection.insert(path.to_string());
        self.anchor = Some(path.to_string());
    }

    pub fn toggle_selection(&mut self, path: &str) {
        if !self.selection.remove(path) {
            self.selection.insert(path.to_string());
        }
        self.anchor = Some(path.to_string());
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
        self.anchor = Some(target.to_string());
    }

    pub fn clear_selection(&mut self) {
        self.selection.clear();
        self.anchor = None;
    }

    /// Expand every ancestor of `path`, select it and return whether it exists
    /// in the loaded tree. Used by `explorer.autoReveal` after opening a file.
    pub fn reveal(&mut self, path: &str) -> bool {
        if self.find(path).is_none() {
            return false;
        }
        let mut ancestor = String::new();
        for part in path.split('/') {
            if !ancestor.is_empty() {
                let _ = self.set_expanded(&ancestor, true);
            }
            if !ancestor.is_empty() {
                ancestor.push('/');
            }
            ancestor.push_str(part);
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
    }

    pub fn is_selected(&self, path: &str) -> bool {
        self.selection.contains(path)
    }

    pub fn selected_count(&self) -> usize {
        self.selection.len()
    }

    pub fn anchor_path(&self) -> Option<&str> {
        self.anchor.as_deref()
    }

    pub fn selected_paths(&self) -> Vec<String> {
        self.selection.iter().cloned().collect()
    }

    /// Select every row currently visible, matching Explorer's `Ctrl+A`.
    /// Collapsed descendants are not selected.
    pub fn select_all_visible(&mut self) {
        let rows = self.visible_rows();
        self.selection = rows.iter().map(|row| row.path.clone()).collect();
        self.anchor = rows.first().map(|row| row.path.clone());
    }

    // -- rendering ---------------------------------------------------------

    /// Flatten the visible tree in display order. When a filter is active,
    /// matching nodes and their ancestors are shown and ancestors are expanded
    /// so the match is visible.
    pub fn visible_rows(&self) -> Vec<VisibleRow> {
        let filter = self.filter.trim().to_lowercase();
        let mut rows = Vec::new();
        for node in &self.nodes {
            collect_rows(self, node, 0, &filter, &mut rows);
        }
        rows
    }

    fn prune_selection(&mut self) {
        let mut existing = BTreeSet::new();
        collect_paths(&self.nodes, &mut existing);
        self.selection.retain(|path| existing.contains(path));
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

    let self_matches = filter.is_empty()
        || node.entry.name.to_lowercase().contains(filter)
        || node.entry.path.to_lowercase().contains(filter);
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
        decoration: node.decoration.clone(),
    });

    if expanded {
        for child in &node.children {
            collect_rows(state, child, depth + 1, filter, rows);
        }
    }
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
        state.toggle_selection("a");
        assert!(!state.is_selected("a"));
        assert_eq!(state.selected_count(), 1);

        let ordered = vec![
            "a".to_string(),
            "b".to_string(),
            "c".to_string(),
            "d".to_string(),
        ];
        state.select_range(&ordered, "d", "b");
        assert_eq!(state.selected_paths(), vec!["b", "c", "d"]);
        assert_eq!(state.anchor_path(), Some("b"));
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
}
