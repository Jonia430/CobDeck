//! Tabs and recursive split-pane layout.
//!
//! This crate is deliberately UI-free: it is the single source of truth for
//! which panes exist, how they are nested, and how much space each side gets.
//! The GPUI layer renders it; sessions live in a separate pane runtime map.

use std::collections::HashSet;

use serde::{Deserialize, Deserializer, Serialize};

pub const MIN_RATIO: f32 = 0.12;
pub const MAX_RATIO: f32 = 0.88;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SplitDirection {
    /// Side by side (vertical divider, horizontal split).
    Row,
    /// Stacked (horizontal divider, vertical split).
    Column,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum PaneNode {
    Leaf {
        pane_id: String,
    },
    Split {
        split_id: String,
        direction: SplitDirection,
        ratio: f32,
        first: Box<PaneNode>,
        second: Box<PaneNode>,
    },
}

impl PaneNode {
    pub fn leaf(pane_id: impl Into<String>) -> Self {
        Self::Leaf {
            pane_id: pane_id.into(),
        }
    }

    pub fn is_leaf(&self) -> bool {
        matches!(self, Self::Leaf { .. })
    }

    pub fn leaves(&self) -> Vec<&str> {
        let mut out = Vec::new();
        self.collect_leaves(&mut out);
        out
    }

    fn collect_leaves<'a>(&'a self, out: &mut Vec<&'a str>) {
        match self {
            Self::Leaf { pane_id } => out.push(pane_id),
            Self::Split { first, second, .. } => {
                first.collect_leaves(out);
                second.collect_leaves(out);
            }
        }
    }

    pub fn contains(&self, pane_id: &str) -> bool {
        match self {
            Self::Leaf { pane_id: id } => id == pane_id,
            Self::Split { first, second, .. } => {
                first.contains(pane_id) || second.contains(pane_id)
            }
        }
    }

    pub fn split_ids(&self) -> Vec<&str> {
        let mut out = Vec::new();
        self.collect_splits(&mut out);
        out
    }

    fn collect_splits<'a>(&'a self, out: &mut Vec<&'a str>) {
        if let Self::Split {
            split_id,
            first,
            second,
            ..
        } = self
        {
            out.push(split_id);
            first.collect_splits(out);
            second.collect_splits(out);
        }
    }

    fn replace_leaf(&mut self, pane_id: &str, replacement: PaneNode) -> Option<()> {
        match self {
            Self::Leaf { pane_id: id } if id == pane_id => {
                *self = replacement;
                Some(())
            }
            Self::Leaf { .. } => None,
            Self::Split { first, second, .. } => first
                .replace_leaf(pane_id, replacement.clone())
                .or_else(|| second.replace_leaf(pane_id, replacement)),
        }
    }

    /// Remove a leaf from this subtree. The caller must ensure the node is a
    /// split and contains the pane. A split left with a single child is
    /// collapsed into that child.
    fn remove_leaf(&mut self, pane_id: &str) -> bool {
        let Self::Split { first, second, .. } = self else {
            return false;
        };
        if first.contains(pane_id) {
            if matches!(**first, Self::Leaf { .. }) {
                let replacement = (**second).clone();
                *self = replacement;
            } else {
                first.remove_leaf(pane_id);
            }
            true
        } else if second.contains(pane_id) {
            if matches!(**second, Self::Leaf { .. }) {
                let replacement = (**first).clone();
                *self = replacement;
            } else {
                second.remove_leaf(pane_id);
            }
            true
        } else {
            false
        }
    }

    fn find_split(&self, split_id: &str) -> Option<&f32> {
        match self {
            Self::Leaf { .. } => None,
            Self::Split {
                split_id: id,
                ratio,
                first,
                second,
                ..
            } => {
                if id == split_id {
                    return Some(ratio);
                }
                first
                    .find_split(split_id)
                    .or_else(|| second.find_split(split_id))
            }
        }
    }

    fn find_split_mut(&mut self, split_id: &str) -> Option<&mut f32> {
        match self {
            Self::Leaf { .. } => None,
            Self::Split {
                split_id: id,
                ratio,
                first,
                second,
                ..
            } => {
                if id == split_id {
                    return Some(ratio);
                }
                first
                    .find_split_mut(split_id)
                    .or_else(|| second.find_split_mut(split_id))
            }
        }
    }

    fn swap(&mut self, a: &str, b: &str) -> bool {
        let Some(a_pos) = self.find_leaf_position(a) else {
            return false;
        };
        let Some(b_pos) = self.find_leaf_position(b) else {
            return false;
        };
        self.swap_positions(&a_pos, &b_pos);
        true
    }

    fn find_leaf_position(&self, pane_id: &str) -> Option<Vec<bool>> {
        fn walk(node: &PaneNode, target: &str, path: &mut Vec<bool>) -> bool {
            match node {
                PaneNode::Leaf { pane_id } => pane_id == target,
                PaneNode::Split { first, second, .. } => {
                    path.push(false);
                    if walk(first, target, path) {
                        return true;
                    }
                    path.pop();
                    path.push(true);
                    if walk(second, target, path) {
                        return true;
                    }
                    path.pop();
                    false
                }
            }
        }
        let mut path = Vec::new();
        walk(self, pane_id, &mut path).then_some(path)
    }

    fn swap_positions(&mut self, a: &[bool], b: &[bool]) {
        let a_id = self.leaf_at(a).map(ToOwned::to_owned);
        let b_id = self.leaf_at(b).map(ToOwned::to_owned);
        let (Some(a_id), Some(b_id)) = (a_id, b_id) else {
            return;
        };
        self.set_leaf_at(a, &b_id);
        self.set_leaf_at(b, &a_id);
    }

    fn leaf_at(&self, path: &[bool]) -> Option<&str> {
        let mut node = self;
        for go_right in path {
            match node {
                PaneNode::Split { first, second, .. } => {
                    node = if *go_right { second } else { first };
                }
                PaneNode::Leaf { .. } => return None,
            }
        }
        match node {
            PaneNode::Leaf { pane_id } => Some(pane_id),
            PaneNode::Split { .. } => None,
        }
    }

    fn set_leaf_at(&mut self, path: &[bool], pane_id: &str) {
        let mut node = self;
        for (index, go_right) in path.iter().enumerate() {
            match node {
                PaneNode::Split { first, second, .. } => {
                    node = if *go_right { second } else { first };
                }
                PaneNode::Leaf { .. } => return,
            }
            let _ = index;
        }
        if let PaneNode::Leaf { pane_id: id } = node {
            *id = pane_id.to_string();
        }
    }

    pub fn normalize(&mut self) {
        self.normalize_with_ids(&mut HashSet::new());
    }

    /// Clamp ratios and make every split id unique and non-empty. `used` is
    /// shared across a whole [`Layout`] so two tabs cannot address the same
    /// split id.
    fn normalize_with_ids(&mut self, used: &mut HashSet<String>) {
        match self {
            Self::Leaf { .. } => {}
            Self::Split {
                split_id,
                ratio,
                first,
                second,
                ..
            } => {
                *ratio = ratio.clamp(MIN_RATIO, MAX_RATIO);
                if split_id.is_empty() || !used.insert(split_id.clone()) {
                    *split_id = next_generated_id('s', used);
                }
                first.normalize_with_ids(used);
                second.normalize_with_ids(used);
            }
        }
    }
}

/// Generate the next free id of one kind (`t1`, `s2`, `p3`, …). Used only to
/// repair persisted layouts that contain empty or duplicate ids.
fn next_generated_id(prefix: char, used: &mut HashSet<String>) -> String {
    let mut next = used
        .iter()
        .filter_map(|id| id.strip_prefix(prefix)?.parse::<u64>().ok())
        .max()
        .unwrap_or(0)
        + 1;
    loop {
        let candidate = format!("{prefix}{next}");
        if used.insert(candidate.clone()) {
            return candidate;
        }
        next += 1;
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct TabLayout {
    pub id: String,
    pub title: String,
    pub root: Option<PaneNode>,
    #[serde(default)]
    pub active_pane: Option<String>,
    /// The pane that temporarily fills the whole pane area ("zoom"). The split
    /// tree is untouched, so clearing this restores the previous arrangement.
    #[serde(default)]
    pub zoomed_pane: Option<String>,
}

impl TabLayout {
    pub fn new(
        id: impl Into<String>,
        title: impl Into<String>,
        pane_id: impl Into<String>,
    ) -> Self {
        let pane_id = pane_id.into();
        Self {
            id: id.into(),
            title: title.into(),
            root: Some(PaneNode::leaf(pane_id.clone())),
            active_pane: Some(pane_id),
            zoomed_pane: None,
        }
    }

    pub fn leaves(&self) -> Vec<&str> {
        self.root.as_ref().map(PaneNode::leaves).unwrap_or_default()
    }

    pub fn is_empty(&self) -> bool {
        self.root.is_none()
    }

    pub fn contains(&self, pane_id: &str) -> bool {
        self.root
            .as_ref()
            .is_some_and(|root| root.contains(pane_id))
    }

    pub fn split_ids(&self) -> Vec<&str> {
        self.root
            .as_ref()
            .map(PaneNode::split_ids)
            .unwrap_or_default()
    }

    /// The pane currently filling the tab's whole pane area, if any. A zoom
    /// that no longer names a leaf of this tab is ignored, so a stale saved
    /// value can never blank the pane area.
    pub fn zoomed_pane(&self) -> Option<&str> {
        self.zoomed_pane
            .as_deref()
            .filter(|pane_id| self.contains(pane_id))
    }

    pub fn is_zoomed(&self) -> bool {
        self.zoomed_pane().is_some()
    }

    /// Zoom only changes anything when the tab has more than one pane; a
    /// single pane already fills the whole pane area.
    pub fn can_zoom(&self) -> bool {
        self.leaves().len() > 1
    }

    /// Toggle zoom for one pane. Zooming focuses that pane. Returns whether the
    /// pane is zoomed afterwards (false also means "not a pane of this tab" or
    /// "the tab has only one pane").
    pub fn toggle_zoom(&mut self, pane_id: &str) -> bool {
        if !self.contains(pane_id) || !self.can_zoom() {
            return false;
        }
        if self.zoomed_pane.as_deref() == Some(pane_id) {
            self.zoomed_pane = None;
            false
        } else {
            self.zoomed_pane = Some(pane_id.to_string());
            self.active_pane = Some(pane_id.to_string());
            true
        }
    }

    pub fn clear_zoom(&mut self) {
        self.zoomed_pane = None;
    }

    pub fn ensure_active_pane(&mut self) {
        let leaves: Vec<String> = self.leaves().into_iter().map(str::to_string).collect();
        // A zoom needs a valid target and at least one hidden pane to reveal on
        // unzoom; closing down to a single pane drops the leftover state.
        if leaves.len() < 2
            || self
                .zoomed_pane
                .as_deref()
                .is_some_and(|zoomed| !leaves.iter().any(|leaf| leaf == zoomed))
        {
            self.zoomed_pane = None;
        }
        if leaves.is_empty() {
            self.active_pane = None;
            return;
        }
        // A restored zoom defines what is on screen, so focus follows it.
        if let Some(zoomed) = self.zoomed_pane.clone() {
            self.active_pane = Some(zoomed);
            return;
        }
        if self
            .active_pane
            .as_ref()
            .is_none_or(|active| !leaves.contains(active))
        {
            self.active_pane = Some(leaves[0].clone());
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Serialize)]
pub struct Layout {
    pub tabs: Vec<TabLayout>,
    #[serde(default)]
    pub active_tab: Option<String>,
}

/// Deserialization always runs [`Layout::normalize`]. Persisted layouts can be
/// edited by hand, truncated or produced by an older build; without this every
/// load path would have to remember the call, and one forgotten call leaves an
/// active tab/pane that no longer exists.
impl<'de> Deserialize<'de> for Layout {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        #[derive(Deserialize)]
        struct Raw {
            #[serde(default)]
            tabs: Vec<TabLayout>,
            #[serde(default)]
            active_tab: Option<String>,
        }

        let raw = Raw::deserialize(deserializer)?;
        let mut layout = Self {
            tabs: raw.tabs,
            active_tab: raw.active_tab,
        };
        layout.normalize();
        Ok(layout)
    }
}

impl Layout {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn tab(&self, tab_id: &str) -> Option<&TabLayout> {
        self.tabs.iter().find(|tab| tab.id == tab_id)
    }

    pub fn tab_mut(&mut self, tab_id: &str) -> Option<&mut TabLayout> {
        self.tabs.iter_mut().find(|tab| tab.id == tab_id)
    }

    pub fn active(&self) -> Option<&TabLayout> {
        self.active_tab
            .as_deref()
            .and_then(|id| self.tab(id))
            .or_else(|| self.tabs.first())
    }

    pub fn active_mut(&mut self) -> Option<&mut TabLayout> {
        let id = self
            .active_tab
            .clone()
            .or_else(|| self.tabs.first().map(|tab| tab.id.clone()))?;
        self.tab_mut(&id)
    }

    pub fn add_tab(&mut self, tab: TabLayout) -> bool {
        let insertion_index = self.tabs.len();
        self.insert_tab(tab, insertion_index)
    }

    /// Insert a tab at `insertion_index`, or at the end when the index is
    /// beyond the current strip. The new tab becomes active just like
    /// [`Self::add_tab`].
    pub fn insert_tab(&mut self, tab: TabLayout, insertion_index: usize) -> bool {
        let leaves = tab.leaves();
        let mut unique_leaves = HashSet::new();
        let split_ids = tab.split_ids();
        let mut unique_splits = HashSet::new();
        if tab.id.is_empty()
            || tab.root.is_none()
            || leaves
                .iter()
                .any(|pane_id| pane_id.is_empty() || !unique_leaves.insert(*pane_id))
            || split_ids
                .iter()
                .any(|split_id| split_id.is_empty() || !unique_splits.insert(*split_id))
            || self.tabs.iter().any(|existing| {
                existing.id == tab.id
                    || leaves.iter().any(|pane_id| existing.contains(pane_id))
                    || existing
                        .split_ids()
                        .into_iter()
                        .any(|split_id| unique_splits.contains(split_id))
            })
        {
            return false;
        }
        self.active_tab = Some(tab.id.clone());
        self.tabs.insert(insertion_index.min(self.tabs.len()), tab);
        true
    }

    pub fn remove_tab(&mut self, tab_id: &str) -> Option<TabLayout> {
        let index = self.tabs.iter().position(|tab| tab.id == tab_id)?;
        let removed = self.tabs.remove(index);
        if self.active_tab.as_deref() == Some(tab_id) {
            self.active_tab = self
                .tabs
                .get(index.saturating_sub(1))
                .or_else(|| self.tabs.first())
                .map(|tab| tab.id.clone());
        }
        Some(removed)
    }

    pub fn activate_tab(&mut self, tab_id: &str) -> bool {
        if self.tabs.iter().any(|tab| tab.id == tab_id) {
            self.active_tab = Some(tab_id.to_string());
            true
        } else {
            false
        }
    }

    /// Move a tab immediately before or after another tab.
    ///
    /// The active tab is stored by id, so reordering never changes which
    /// session is selected. Returns `false` for unknown tabs, a self-drop, or
    /// a drop that would leave the order unchanged.
    pub fn move_tab(&mut self, tab_id: &str, target_tab_id: &str, after_target: bool) -> bool {
        let Some(source_index) = self.tabs.iter().position(|tab| tab.id == tab_id) else {
            return false;
        };
        let Some(target_index) = self.tabs.iter().position(|tab| tab.id == target_tab_id) else {
            return false;
        };
        if source_index == target_index {
            return false;
        }

        let mut insertion_index = target_index + usize::from(after_target);
        if source_index < insertion_index {
            insertion_index -= 1;
        }
        let unchanged = insertion_index == source_index;
        let tab = self.tabs.remove(source_index);
        self.tabs.insert(insertion_index.min(self.tabs.len()), tab);
        !unchanged
    }

    pub fn rename_tab(&mut self, tab_id: &str, title: impl Into<String>) -> bool {
        let title = title.into();
        let title = title.trim();
        if title.is_empty() {
            return false;
        }
        if let Some(tab) = self.tab_mut(tab_id) {
            tab.title = title.to_string();
            true
        } else {
            false
        }
    }

    pub fn split_pane(
        &mut self,
        tab_id: &str,
        pane_id: &str,
        direction: SplitDirection,
        split_id: impl Into<String>,
        new_pane_id: impl Into<String>,
        ratio: f32,
    ) -> bool {
        let split_id = split_id.into();
        let new_pane_id = new_pane_id.into();
        if split_id.is_empty()
            || new_pane_id.is_empty()
            || self.tabs.iter().any(|tab| {
                tab.contains(&new_pane_id)
                    || tab
                        .split_ids()
                        .into_iter()
                        .any(|existing| existing == split_id.as_str())
            })
        {
            return false;
        }
        let Some(tab) = self.tab_mut(tab_id) else {
            return false;
        };
        let Some(root) = tab.root.as_mut() else {
            return false;
        };
        let new_leaf = PaneNode::leaf(new_pane_id);
        let replacement = PaneNode::Split {
            split_id,
            direction,
            ratio: ratio.clamp(MIN_RATIO, MAX_RATIO),
            first: Box::new(PaneNode::leaf(pane_id)),
            second: Box::new(new_leaf),
        };
        if root.replace_leaf(pane_id, replacement).is_none() {
            return false;
        }
        // Splitting is an explicit request to see two panes; a zoom that kept
        // covering the new half would hide what was just created.
        tab.clear_zoom();
        tab.ensure_active_pane();
        true
    }

    /// Move every pane of `source_tab_id` into `target_tab_id` as a new split
    /// next to `target_pane_id`. The source tab keeps its internal layout tree
    /// and is removed; the target tab becomes active.
    ///
    /// `source_first` places the source subtree on the left/top side of the
    /// split instead of the right/bottom side. Returns `false` without changing
    /// the layout when either tab is missing, both ids name the same tab,
    /// `target_pane_id` is not in the target tab, the split id is already in
    /// use, or the panes would not stay globally unique.
    pub fn merge_tab_into(
        &mut self,
        source_tab_id: &str,
        target_tab_id: &str,
        target_pane_id: &str,
        direction: SplitDirection,
        source_first: bool,
        split_id: impl Into<String>,
        ratio: f32,
    ) -> bool {
        let split_id = split_id.into();
        if source_tab_id == target_tab_id || split_id.is_empty() {
            return false;
        }
        let Some(source_index) = self.tabs.iter().position(|tab| tab.id == source_tab_id) else {
            return false;
        };
        let Some(target_index) = self.tabs.iter().position(|tab| tab.id == target_tab_id) else {
            return false;
        };
        if self.tabs.iter().any(|tab| {
            tab.split_ids()
                .into_iter()
                .any(|id| id == split_id.as_str())
        }) {
            return false;
        }
        let Some(source_root) = self.tabs[source_index].root.clone() else {
            return false;
        };
        let source_active = self.tabs[source_index].active_pane.clone();
        if !self.tabs[target_index].contains(target_pane_id) {
            return false;
        }
        {
            let target_leaves: HashSet<&str> =
                self.tabs[target_index].leaves().into_iter().collect();
            if source_root
                .leaves()
                .into_iter()
                .any(|pane_id| target_leaves.contains(pane_id))
            {
                return false;
            }
        }
        if self.remove_tab(source_tab_id).is_none() {
            return false;
        }
        let Some(target) = self.tab_mut(target_tab_id) else {
            // `target_tab_id` was validated above and is distinct from the
            // removed source tab, so this cannot happen.
            return false;
        };
        let Some(root) = target.root.as_mut() else {
            return false;
        };
        let target_leaf = PaneNode::leaf(target_pane_id);
        let (first, second) = if source_first {
            (source_root, target_leaf)
        } else {
            (target_leaf, source_root)
        };
        let replacement = PaneNode::Split {
            split_id,
            direction,
            ratio: ratio.clamp(MIN_RATIO, MAX_RATIO),
            first: Box::new(first),
            second: Box::new(second),
        };
        if root.replace_leaf(target_pane_id, replacement).is_none() {
            return false;
        }
        target.clear_zoom();
        target.active_pane = source_active
            .filter(|pane_id| target.contains(pane_id))
            .or_else(|| Some(target_pane_id.to_string()));
        target.ensure_active_pane();
        self.active_tab = Some(target_tab_id.to_string());
        true
    }

    /// Move one pane into a new tab inserted at `insertion_index` (counted
    /// against the tab strip before the move; clamped to the strip). The
    /// source tab keeps its remaining panes and collapses the split; a tab
    /// left empty is removed. The new tab becomes active.
    ///
    /// Returns `false` without changing the layout when the source tab or
    /// pane is missing, the pane id is empty, or the new tab id is empty or
    /// already in use.
    pub fn move_pane_to_new_tab(
        &mut self,
        source_tab_id: &str,
        pane_id: &str,
        new_tab_id: impl Into<String>,
        title: impl Into<String>,
        insertion_index: usize,
    ) -> bool {
        let new_tab_id = new_tab_id.into();
        if new_tab_id.is_empty() || pane_id.is_empty() {
            return false;
        }
        if self.tabs.iter().any(|tab| {
            tab.id == new_tab_id
                || tab.contains(&new_tab_id)
                || tab
                    .split_ids()
                    .into_iter()
                    .any(|split_id| split_id == new_tab_id)
        }) {
            return false;
        }
        let Some(source_index) = self.tabs.iter().position(|tab| tab.id == source_tab_id) else {
            return false;
        };
        if !self.tabs[source_index].contains(pane_id) {
            return false;
        }
        let source_becomes_empty = self.tabs[source_index].leaves().len() == 1;
        let mut insertion_index = insertion_index.min(self.tabs.len());
        if !self.remove_pane(source_tab_id, pane_id) {
            return false;
        }
        if source_becomes_empty {
            self.remove_tab(source_tab_id);
            if source_index < insertion_index {
                insertion_index -= 1;
            }
        }
        let insertion_index = insertion_index.min(self.tabs.len());
        let tab = TabLayout::new(new_tab_id, title, pane_id);
        self.active_tab = Some(tab.id.clone());
        self.tabs.insert(insertion_index, tab);
        true
    }

    pub fn remove_pane(&mut self, tab_id: &str, pane_id: &str) -> bool {
        let Some(tab) = self.tab_mut(tab_id) else {
            return false;
        };
        let Some(root) = tab.root.as_mut() else {
            return false;
        };
        if root.contains(pane_id) {
            if matches!(root, PaneNode::Leaf { .. }) {
                tab.root = None;
            } else {
                root.remove_leaf(pane_id);
            }
            tab.ensure_active_pane();
            return true;
        }
        false
    }

    pub fn swap_panes(&mut self, tab_id: &str, a: &str, b: &str) -> bool {
        if a == b {
            return false;
        }
        let Some(tab) = self.tab_mut(tab_id) else {
            return false;
        };
        let Some(root) = tab.root.as_mut() else {
            return false;
        };
        if root.swap(a, b) {
            tab.ensure_active_pane();
            true
        } else {
            false
        }
    }

    /// The split's current ratio, or `None` when the tab or the split is gone.
    ///
    /// A splitter drag repaints on every pointer move; reading the ratio first
    /// lets the caller skip the repaint once the clamp stops the divider from
    /// moving (see `docs/PERF-NO-GPU-2026-11-12.md` §5).
    pub fn split_ratio(&self, tab_id: &str, split_id: &str) -> Option<f32> {
        let tab = self.tab(tab_id)?;
        let root = tab.root.as_ref()?;
        root.find_split(split_id).copied()
    }

    pub fn set_ratio(&mut self, tab_id: &str, split_id: &str, ratio: f32) -> bool {
        let Some(tab) = self.tab_mut(tab_id) else {
            return false;
        };
        let Some(root) = tab.root.as_mut() else {
            return false;
        };
        if let Some(value) = root.find_split_mut(split_id) {
            *value = ratio.clamp(MIN_RATIO, MAX_RATIO);
            true
        } else {
            false
        }
    }

    pub fn set_active_pane(&mut self, tab_id: &str, pane_id: &str) -> bool {
        let Some(tab) = self.tab_mut(tab_id) else {
            return false;
        };
        if !tab.contains(pane_id) {
            return false;
        }
        // Moving focus off the zoomed pane restores the split layout: keyboard
        // pane cycling must not leave the newly focused pane invisible.
        if tab
            .zoomed_pane
            .as_deref()
            .is_some_and(|zoomed| zoomed != pane_id)
        {
            tab.zoomed_pane = None;
        }
        tab.active_pane = Some(pane_id.to_string());
        true
    }

    /// Toggle zoom for a pane of `tab_id`. Returns whether it is zoomed now.
    pub fn toggle_zoom(&mut self, tab_id: &str, pane_id: &str) -> bool {
        self.tab_mut(tab_id)
            .is_some_and(|tab| tab.toggle_zoom(pane_id))
    }

    pub fn pane_tab(&self, pane_id: &str) -> Option<&TabLayout> {
        self.tabs.iter().find(|tab| tab.contains(pane_id))
    }

    pub fn normalize(&mut self) {
        let mut used_tabs = HashSet::new();
        let mut used_panes = HashSet::new();
        let mut used_splits = HashSet::new();
        for tab in &mut self.tabs {
            if tab.id.is_empty() || !used_tabs.insert(tab.id.clone()) {
                tab.id = next_generated_id('t', &mut used_tabs);
            }
            // Two leaves with one pane id would resolve to the same
            // `PaneRuntime`, so closing one would blank the other. Keep the
            // first occurrence (its saved pane config still matches) and drop
            // the aliases; an empty id cannot be spawned at all.
            let leaves: Vec<String> = tab.leaves().into_iter().map(str::to_string).collect();
            for leaf in leaves {
                if !leaf.is_empty() && used_panes.insert(leaf.clone()) {
                    continue;
                }
                if matches!(&tab.root, Some(PaneNode::Leaf { pane_id }) if pane_id == &leaf) {
                    tab.root = None;
                } else if let Some(root) = tab.root.as_mut() {
                    root.remove_leaf(&leaf);
                }
            }
            if let Some(root) = tab.root.as_mut() {
                root.normalize_with_ids(&mut used_splits);
            }
            tab.ensure_active_pane();
        }
        // A pane alias removed above can leave its tab with no root. Such a
        // tab cannot own a session and must not survive the repair.
        self.tabs.retain(|tab| !tab.is_empty());
        if self
            .active_tab
            .as_deref()
            .is_none_or(|id| self.tab(id).is_none())
        {
            self.active_tab = self.tabs.first().map(|tab| tab.id.clone());
        }
    }
}

/// Remove a leaf and collapse any split that is left with one child.
/// (Kept as a private recursive helper on `PaneNode` above.)
#[cfg(test)]
mod tests {
    use super::*;

    fn layout_with_tab() -> Layout {
        let mut layout = Layout::new();
        layout.add_tab(TabLayout::new("t1", "main", "p1"));
        layout
    }

    #[test]
    fn split_and_remove_collapses() {
        let mut layout = layout_with_tab();
        assert!(layout.split_pane("t1", "p1", SplitDirection::Row, "s1", "p2", 0.5));
        let tab = layout.tab("t1").unwrap();
        assert_eq!(tab.leaves(), vec!["p1", "p2"]);
        assert_eq!(tab.active_pane.as_deref(), Some("p1"));

        assert!(layout.remove_pane("t1", "p2"));
        let tab = layout.tab("t1").unwrap();
        assert_eq!(tab.leaves(), vec!["p1"]);
        assert!(matches!(tab.root, Some(PaneNode::Leaf { .. })));

        assert!(layout.remove_pane("t1", "p1"));
        assert!(layout.tab("t1").unwrap().is_empty());
        assert_eq!(layout.tab("t1").unwrap().active_pane, None);
    }

    #[test]
    fn nested_split_remove_keeps_other_branch() {
        let mut layout = layout_with_tab();
        assert!(layout.split_pane("t1", "p1", SplitDirection::Row, "s1", "p2", 0.5));
        assert!(layout.split_pane("t1", "p2", SplitDirection::Column, "s2", "p3", 0.5));
        assert_eq!(layout.tab("t1").unwrap().leaves(), vec!["p1", "p2", "p3"]);
        assert!(layout.remove_pane("t1", "p2"));
        assert_eq!(layout.tab("t1").unwrap().leaves(), vec!["p1", "p3"]);
        assert!(layout.remove_pane("t1", "p3"));
        assert_eq!(layout.tab("t1").unwrap().leaves(), vec!["p1"]);
    }

    /// The splitter drag reads the ratio before writing it, so the getter has
    /// to report the clamped value the setter stored, and `None` for anything
    /// that is not there.
    #[test]
    fn split_ratio_reads_back_the_clamped_value() {
        let mut layout = layout_with_tab();
        assert_eq!(layout.split_ratio("t1", "s1"), None);
        assert!(layout.split_pane("t1", "p1", SplitDirection::Row, "s1", "p2", 0.5));
        assert_eq!(layout.split_ratio("t1", "s1"), Some(0.5));
        assert!(layout.set_ratio("t1", "s1", 0.99));
        assert_eq!(layout.split_ratio("t1", "s1"), Some(MAX_RATIO));
        assert_eq!(layout.split_ratio("nope", "s1"), None);
        assert_eq!(layout.split_ratio("t1", "nope"), None);
    }

    #[test]
    fn swap_and_ratio() {
        let mut layout = layout_with_tab();
        assert!(layout.split_pane("t1", "p1", SplitDirection::Row, "s1", "p2", 0.5));
        assert!(layout.set_ratio("t1", "s1", 0.9));
        let tab = layout.tab("t1").unwrap();
        match tab.root.as_ref().unwrap() {
            PaneNode::Split { ratio, .. } => assert!((*ratio - MAX_RATIO).abs() < f32::EPSILON),
            _ => panic!("expected split"),
        }
        assert!(layout.swap_panes("t1", "p1", "p2"));
        assert_eq!(layout.tab("t1").unwrap().leaves(), vec!["p2", "p1"]);
    }

    #[test]
    fn zoom_toggles_and_restores_the_split_layout() {
        let mut layout = layout_with_tab();
        assert!(!layout.tab("t1").unwrap().can_zoom());
        // A single pane already fills the area, so it cannot zoom.
        assert!(!layout.toggle_zoom("t1", "p1"));
        assert!(!layout.tab("t1").unwrap().is_zoomed());

        assert!(layout.split_pane("t1", "p1", SplitDirection::Row, "s1", "p2", 0.5));
        assert!(!layout.tab("t1").unwrap().is_zoomed());

        // Zooming the first pane focuses it and keeps the split tree intact.
        assert!(layout.toggle_zoom("t1", "p1"));
        let tab = layout.tab("t1").unwrap();
        assert_eq!(tab.zoomed_pane(), Some("p1"));
        assert!(tab.is_zoomed());
        assert_eq!(tab.active_pane.as_deref(), Some("p1"));
        assert_eq!(tab.leaves(), vec!["p1", "p2"]);

        // The same pane toggles back to the normal layout.
        assert!(!layout.toggle_zoom("t1", "p1"));
        assert!(!layout.tab("t1").unwrap().is_zoomed());

        // Zooming the second pane and switching focus away clears it.
        assert!(layout.toggle_zoom("t1", "p2"));
        assert!(layout.set_active_pane("t1", "p1"));
        assert!(!layout.tab("t1").unwrap().is_zoomed());
        assert_eq!(layout.tab("t1").unwrap().active_pane.as_deref(), Some("p1"));
    }

    #[test]
    fn zoom_is_cleared_when_its_pane_goes_away_or_a_split_is_added() {
        let mut layout = layout_with_tab();
        assert!(layout.split_pane("t1", "p1", SplitDirection::Column, "s1", "p2", 0.5));
        assert!(layout.toggle_zoom("t1", "p2"));
        assert!(layout.split_pane("t1", "p2", SplitDirection::Row, "s2", "p3", 0.5));
        assert!(!layout.tab("t1").unwrap().is_zoomed());

        assert!(layout.toggle_zoom("t1", "p2"));
        assert!(layout.remove_pane("t1", "p2"));
        let tab = layout.tab("t1").unwrap();
        assert_eq!(tab.zoomed_pane, None);
        assert_eq!(tab.leaves(), vec!["p1", "p3"]);

        // Zoom on a pane that is not part of the tab is refused.
        assert!(!layout.toggle_zoom("t1", "gone"));
        assert!(!layout.tab("t1").unwrap().is_zoomed());
    }

    #[test]
    fn closing_down_to_one_pane_drops_the_zoom_state() {
        let mut layout = layout_with_tab();
        assert!(layout.split_pane("t1", "p1", SplitDirection::Row, "s1", "p2", 0.5));
        assert!(layout.toggle_zoom("t1", "p2"));

        assert!(layout.remove_pane("t1", "p1"));
        let tab = layout.tab("t1").unwrap();
        assert_eq!(tab.leaves(), vec!["p2"]);
        assert!(!tab.can_zoom());
        assert_eq!(tab.zoomed_pane, None);
        assert!(!tab.is_zoomed());
    }

    #[test]
    fn zoom_survives_serde_and_stale_values_are_dropped() {
        let mut layout = layout_with_tab();
        assert!(layout.split_pane("t1", "p1", SplitDirection::Row, "s1", "p2", 0.5));
        assert!(layout.toggle_zoom("t1", "p2"));
        let json = serde_json::to_string(&layout).unwrap();
        let restored: Layout = serde_json::from_str(&json).unwrap();
        assert_eq!(restored.tab("t1").unwrap().zoomed_pane(), Some("p2"));
        assert_eq!(restored, layout);

        // A saved zoom that names a removed pane is ignored, not fatal.
        let json = r#"{
            "tabs": [{
                "id": "t1",
                "title": "1",
                "root": {"type": "leaf", "pane_id": "p1"},
                "active_pane": "p1",
                "zoomed_pane": "gone"
            }],
            "active_tab": "t1"
        }"#;
        let layout: Layout = serde_json::from_str(json).unwrap();
        assert_eq!(layout.tab("t1").unwrap().zoomed_pane, None);
        assert!(!layout.tab("t1").unwrap().is_zoomed());

        // A single-pane tab cannot be zoomed even when the file says so.
        let json = r#"{
            "tabs": [{
                "id": "t1",
                "title": "1",
                "root": {"type": "leaf", "pane_id": "p1"},
                "active_pane": "p1",
                "zoomed_pane": "p1"
            }],
            "active_tab": "t1"
        }"#;
        let layout: Layout = serde_json::from_str(json).unwrap();
        assert_eq!(layout.tab("t1").unwrap().zoomed_pane, None);
    }

    #[test]
    fn tab_management() {
        let mut layout = layout_with_tab();
        layout.add_tab(TabLayout::new("t2", "build", "p3"));
        assert_eq!(layout.active_tab.as_deref(), Some("t2"));
        assert!(layout.rename_tab("t2", "build 2"));
        assert_eq!(layout.tab("t2").unwrap().title, "build 2");
        let removed = layout.remove_tab("t2").unwrap();
        assert_eq!(removed.id, "t2");
        assert_eq!(layout.active_tab.as_deref(), Some("t1"));
    }

    #[test]
    fn tabs_can_be_inserted_at_a_preferred_position() {
        let mut layout = layout_with_tab();
        layout.add_tab(TabLayout::new("t2", "file", "p2"));

        assert!(layout.insert_tab(TabLayout::new("t3", "shell 2", "p3"), 1));
        assert_eq!(
            layout
                .tabs
                .iter()
                .map(|tab| tab.id.as_str())
                .collect::<Vec<_>>(),
            ["t1", "t3", "t2"]
        );
        assert_eq!(layout.active_tab.as_deref(), Some("t3"));

        assert!(layout.insert_tab(TabLayout::new("t4", "file 2", "p4"), usize::MAX));
        assert_eq!(
            layout
                .tabs
                .iter()
                .map(|tab| tab.id.as_str())
                .collect::<Vec<_>>(),
            ["t1", "t3", "t2", "t4"]
        );
        assert_eq!(layout.active_tab.as_deref(), Some("t4"));
    }

    #[test]
    fn tabs_move_before_or_after_the_drop_target() {
        let mut layout = layout_with_tab();
        layout.add_tab(TabLayout::new("t2", "build", "p3"));
        layout.add_tab(TabLayout::new("t3", "test", "p4"));
        layout.add_tab(TabLayout::new("t4", "deploy", "p5"));
        layout.activate_tab("t3");

        assert!(layout.move_tab("t1", "t3", false));
        assert_eq!(
            layout
                .tabs
                .iter()
                .map(|tab| tab.id.as_str())
                .collect::<Vec<_>>(),
            ["t2", "t1", "t3", "t4"]
        );
        assert_eq!(layout.active_tab.as_deref(), Some("t3"));

        assert!(layout.move_tab("t3", "t4", true));
        assert_eq!(
            layout
                .tabs
                .iter()
                .map(|tab| tab.id.as_str())
                .collect::<Vec<_>>(),
            ["t2", "t1", "t4", "t3"]
        );
        assert!(!layout.move_tab("t4", "t3", false));
        assert!(!layout.move_tab("missing", "t2", false));
        assert_eq!(layout.active_tab.as_deref(), Some("t3"));
    }

    #[test]
    fn serde_roundtrip() {
        let mut layout = layout_with_tab();
        layout.split_pane("t1", "p1", SplitDirection::Column, "s1", "p2", 0.4);
        let json = serde_json::to_string(&layout).unwrap();
        let restored: Layout = serde_json::from_str(&json).unwrap();
        assert_eq!(restored, layout);
    }

    #[test]
    fn deserialization_normalizes_stale_tabs_and_panes() {
        // A hand-edited or old file: the active tab does not exist, the tab's
        // active pane is missing, and the split ratio is out of range.
        let json = r#"{
            "tabs": [{
                "id": "t1",
                "title": "1",
                "root": {
                    "type": "split",
                    "split_id": "s1",
                    "direction": "row",
                    "ratio": 12.0,
                    "first": {"type": "leaf", "pane_id": "p1"},
                    "second": {"type": "leaf", "pane_id": "p2"}
                },
                "active_pane": "gone"
            }],
            "active_tab": "gone"
        }"#;
        let layout: Layout = serde_json::from_str(json).unwrap();
        assert_eq!(layout.active_tab.as_deref(), Some("t1"));
        let tab = layout.tab("t1").unwrap();
        assert_eq!(tab.active_pane.as_deref(), Some("p1"));
        let Some(PaneNode::Split { ratio, .. }) = tab.root.as_ref() else {
            panic!("expected a split");
        };
        assert!(*ratio <= MAX_RATIO);
        assert!(*ratio >= MIN_RATIO);
    }

    #[test]
    fn duplicate_pane_ids_are_dropped_and_empty_alias_tabs_are_removed() {
        let mut layout = Layout::new();
        layout.tabs.push(TabLayout {
            id: "t1".into(),
            title: "1".into(),
            root: Some(PaneNode::Split {
                split_id: "s1".into(),
                direction: SplitDirection::Row,
                ratio: 0.5,
                first: Box::new(PaneNode::leaf("p1")),
                second: Box::new(PaneNode::leaf("p1")),
            }),
            active_pane: Some("p1".into()),
            zoomed_pane: None,
        });
        layout.tabs.push(TabLayout::new("t2", "2", "p1"));
        layout.normalize();

        let mut seen = HashSet::new();
        for tab in &layout.tabs {
            for leaf in tab.leaves() {
                assert!(seen.insert(leaf.to_string()), "duplicate leaf {leaf}");
            }
        }
        // The first occurrence keeps the id (and its saved pane config).
        assert_eq!(layout.tab("t1").unwrap().leaves(), vec!["p1"]);
        assert!(layout.tab("t2").is_none());
    }

    #[test]
    fn adding_a_tab_cannot_alias_a_pane_or_split_from_another_tab() {
        let mut layout = Layout::new();
        let mut first = TabLayout::new("t1", "1", "p1");
        first.root = Some(PaneNode::Split {
            split_id: "s1".into(),
            direction: SplitDirection::Row,
            ratio: 0.5,
            first: Box::new(PaneNode::leaf("p1")),
            second: Box::new(PaneNode::leaf("p2")),
        });
        assert!(layout.add_tab(first));

        assert!(!layout.add_tab(TabLayout::new("t2", "2", "p1")));
        let mut duplicate_split = TabLayout::new("t2", "2", "p3");
        duplicate_split.root = Some(PaneNode::Split {
            split_id: "s1".into(),
            direction: SplitDirection::Row,
            ratio: 0.5,
            first: Box::new(PaneNode::leaf("p3")),
            second: Box::new(PaneNode::leaf("p4")),
        });
        assert!(!layout.add_tab(duplicate_split));
    }

    #[test]
    fn splitting_rejects_an_existing_pane_or_split_id() {
        let mut layout = layout_with_tab();
        assert!(!layout.split_pane("t1", "p1", SplitDirection::Row, "s1", "p1", 0.5));
        assert!(layout.split_pane("t1", "p1", SplitDirection::Row, "s1", "p2", 0.5));
        assert!(!layout.split_pane("t1", "p1", SplitDirection::Column, "s1", "p3", 0.5));
        assert!(!layout.split_pane("t1", "p1", SplitDirection::Column, "s2", "p2", 0.5));
    }

    #[test]
    fn duplicate_and_empty_tab_ids_get_fresh_ids() {
        let mut layout = Layout::new();
        layout.tabs.push(TabLayout::new("t1", "1", "p1"));
        layout.tabs.push(TabLayout::new("t1", "2", "p2"));
        layout.tabs.push(TabLayout::new("", "3", "p3"));
        layout.normalize();

        let ids: HashSet<&str> = layout.tabs.iter().map(|tab| tab.id.as_str()).collect();
        assert_eq!(ids.len(), 3);
        assert!(ids.iter().all(|id| !id.is_empty()));
        assert_eq!(layout.tabs[0].id, "t1");
    }

    #[test]
    fn duplicate_and_empty_split_ids_get_fresh_ids() {
        let mut layout = Layout::new();
        layout.tabs.push(TabLayout {
            id: "t1".into(),
            title: "1".into(),
            root: Some(PaneNode::Split {
                split_id: String::new(),
                direction: SplitDirection::Row,
                ratio: 0.5,
                first: Box::new(PaneNode::leaf("p1")),
                second: Box::new(PaneNode::Split {
                    split_id: "s1".into(),
                    direction: SplitDirection::Column,
                    ratio: 0.5,
                    first: Box::new(PaneNode::leaf("p2")),
                    second: Box::new(PaneNode::leaf("p3")),
                }),
            }),
            active_pane: Some("p1".into()),
            zoomed_pane: None,
        });
        layout.normalize();

        let tab = layout.tab("t1").unwrap();
        let ids: HashSet<&str> = tab.split_ids().into_iter().collect();
        assert_eq!(ids.len(), 2);
        assert!(ids.iter().all(|id| !id.is_empty()));
        assert_eq!(tab.leaves().len(), 3);
    }

    #[test]
    fn merging_a_tab_keeps_the_source_subtree_and_removes_the_source_tab() {
        let mut layout = Layout::new();
        layout.add_tab(TabLayout::new("t1", "1", "p1"));
        layout.add_tab(TabLayout::new("t2", "2", "p2"));
        assert!(layout.split_pane("t2", "p2", SplitDirection::Column, "s-old", "p3", 0.5));
        assert!(layout.set_active_pane("t2", "p3"));
        assert!(layout.activate_tab("t1"));

        assert!(layout.merge_tab_into("t2", "t1", "p1", SplitDirection::Row, true, "s-merge", 0.5));

        assert!(layout.tab("t2").is_none());
        assert_eq!(layout.active_tab.as_deref(), Some("t1"));
        let target = layout.tab("t1").unwrap();
        assert_eq!(target.active_pane.as_deref(), Some("p3"));
        let Some(PaneNode::Split {
            split_id,
            direction,
            first,
            second,
            ..
        }) = target.root.as_ref()
        else {
            panic!("expected a split root");
        };
        assert_eq!(split_id, "s-merge");
        assert_eq!(*direction, SplitDirection::Row);
        assert_eq!(first.leaves(), vec!["p2", "p3"]);
        assert_eq!(second.leaves(), vec!["p1"]);
    }

    #[test]
    fn moving_a_pane_to_a_new_tab_collapses_the_source_tree() {
        let mut layout = Layout::new();
        layout.add_tab(TabLayout::new("t1", "main", "p1"));
        assert!(layout.split_pane("t1", "p1", SplitDirection::Row, "s1", "p2", 0.5));
        assert!(layout.split_pane("t1", "p2", SplitDirection::Column, "s2", "p3", 0.5));
        layout.add_tab(TabLayout::new("t2", "other", "p4"));
        assert!(layout.activate_tab("t1"));

        assert!(layout.move_pane_to_new_tab("t1", "p2", "t3", "pane 2", 1));

        assert_eq!(
            layout
                .tabs
                .iter()
                .map(|tab| tab.id.as_str())
                .collect::<Vec<_>>(),
            ["t1", "t3", "t2"]
        );
        assert_eq!(layout.active_tab.as_deref(), Some("t3"));
        let moved = layout.tab("t3").unwrap();
        assert_eq!(moved.title, "pane 2");
        assert_eq!(moved.leaves(), vec!["p2"]);
        assert_eq!(moved.active_pane.as_deref(), Some("p2"));
        let source = layout.tab("t1").unwrap();
        assert_eq!(source.leaves(), vec!["p1", "p3"]);
        assert_eq!(source.active_pane.as_deref(), Some("p1"));
    }

    #[test]
    fn moving_the_only_pane_out_removes_the_source_tab_slot() {
        let mut layout = Layout::new();
        layout.add_tab(TabLayout::new("t1", "1", "p1"));
        layout.add_tab(TabLayout::new("t2", "2", "p2"));
        layout.add_tab(TabLayout::new("t3", "3", "p3"));
        assert!(layout.activate_tab("t2"));

        // Dropping after t2 keeps the new tab where t2 was.
        assert!(layout.move_pane_to_new_tab("t2", "p2", "t4", "moved", 2));
        assert_eq!(
            layout
                .tabs
                .iter()
                .map(|tab| tab.id.as_str())
                .collect::<Vec<_>>(),
            ["t1", "t4", "t3"]
        );
        assert_eq!(layout.active_tab.as_deref(), Some("t4"));
        assert!(layout.tab("t2").is_none());
        assert_eq!(layout.tab("t4").unwrap().leaves(), vec!["p2"]);
    }

    #[test]
    fn moving_a_pane_to_a_new_tab_rejects_invalid_requests() {
        let mut layout = Layout::new();
        layout.add_tab(TabLayout::new("t1", "1", "p1"));
        layout.add_tab(TabLayout::new("t2", "2", "p2"));
        let before = layout.clone();

        assert!(!layout.move_pane_to_new_tab("t1", "p2", "t3", "x", 0));
        assert!(!layout.move_pane_to_new_tab("missing", "p1", "t3", "x", 0));
        assert!(!layout.move_pane_to_new_tab("t1", "p1", "t2", "x", 0));
        assert!(!layout.move_pane_to_new_tab("t1", "", "t3", "x", 0));
        assert!(!layout.move_pane_to_new_tab("t1", "p1", "", "x", 0));
        assert_eq!(layout, before);
    }

    #[test]
    fn merging_rejects_invalid_targets_without_changing_the_layout() {
        let mut layout = Layout::new();
        layout.add_tab(TabLayout::new("t1", "1", "p1"));
        layout.add_tab(TabLayout::new("t2", "2", "p2"));
        let before = layout.clone();

        assert!(!layout.merge_tab_into("t1", "t1", "p1", SplitDirection::Row, false, "s1", 0.5));
        assert!(!layout.merge_tab_into(
            "t2",
            "t1",
            "missing",
            SplitDirection::Row,
            false,
            "s1",
            0.5
        ));
        assert!(!layout.merge_tab_into(
            "missing",
            "t1",
            "p1",
            SplitDirection::Row,
            false,
            "s1",
            0.5
        ));
        assert!(!layout.merge_tab_into("t2", "t1", "p1", SplitDirection::Row, false, "", 0.5));
        assert_eq!(layout, before);

        assert!(layout.split_pane("t1", "p1", SplitDirection::Row, "s1", "p3", 0.5));
        assert!(!layout.merge_tab_into("t2", "t1", "p1", SplitDirection::Row, false, "s1", 0.5));
        assert!(layout.tab("t2").is_some());
        assert_eq!(layout.tab("t1").unwrap().leaves(), vec!["p1", "p3"]);
    }
}
