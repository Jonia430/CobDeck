//! Tab strip, focus, preview tabs and drag placement in the pane dock.
use cob_layout::{PaneNode, SplitDirection, TabLayout};
use gpui_kit::assets::IconName;
use gpui_kit::base::Placement;
use gpui_kit::component::dock::AnyDrag;
use gpui_kit::component::{
    ActiveTheme as _, Icon, Selectable as _, Sizable as _,
    button::{Button, ButtonVariants as _},
    h_flex,
    label::Label,
    menu::{ContextMenuExt as _, PopupMenuItem},
    tab::{Tab, TabBar},
};
use gpui_kit::prelude::*;
use gpui_kit::*;

use super::{
    Cmd, DeckApp, NewTabKind, PaneItem, PaneKindTag, PendingRemotePane, PreviewKind, PromptKind,
    command_tooltip, next_numbered_title, pane_dock_key, remote_pane_context_from,
    tab_strip_height,
};
use crate::i18n::tr;
use crate::pane_dock::PaneDockLab;
use crate::prefs::Prefs;
use crate::ui::chrome;

pub(super) struct State {
    /// Live drop target while a top-level tab is dragged over the pane area.
    pub(super) layout_drop: Option<TabLayoutDropPreview>,
    /// Live drop target while a pane is dragged over the top-level tab strip.
    pub(super) pane_drop: Option<PaneTabDropPreview>,
    pub(super) scroll: gpui_kit::ScrollHandle,
    last_view: Option<TabStripView>,
}

impl State {
    pub(super) fn new() -> Self {
        Self {
            layout_drop: None,
            pane_drop: None,
            scroll: gpui_kit::ScrollHandle::new(),
            last_view: None,
        }
    }
}

#[derive(Clone)]
pub(super) struct TabDrag {
    pub(super) tab_id: String,
    pub(super) source_index: usize,
    pub(super) title: SharedString,
}

/// A preview can change files without changing its tab id. Other tabs can
/// change focused panes without needing to scroll the strip.
#[derive(PartialEq)]
struct TabStripView {
    dock_key: String,
    preview_pane: Option<String>,
    index: usize,
    width: gpui_kit::Pixels,
}

/// Where a dragged top-level tab would land inside the visible pane area.
#[derive(Clone, Debug, PartialEq)]
pub(super) struct TabLayoutDropPreview {
    pub(super) source_tab_id: String,
    pub(super) target_tab_id: String,
    pub(super) target_pane_id: String,
    pub(super) placement: Placement,
    /// Highlight rectangle relative to the pane-area wrapper.
    pub(super) left: f32,
    pub(super) top: f32,
    pub(super) width: f32,
    pub(super) height: f32,
}

/// Where a dragged pane would land in the top-level tab strip, and which pane
/// is being dragged. A drop creates a new tab for that pane at this slot.
#[derive(Clone, Debug, PartialEq)]
pub(super) struct PaneTabDropPreview {
    pane_id: String,
    /// Insertion index counted against the tab strip before the source tab
    /// loses the pane.
    insertion_index: usize,
    /// The pointer is in the left half of the strip, so the hint sits on the
    /// opposite side and stays clear of the drag preview that follows the
    /// pointer to the right.
    pointer_on_left: bool,
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct PaneSlotRect {
    left: f32,
    top: f32,
    width: f32,
    height: f32,
}

impl PaneSlotRect {
    fn contains(&self, x: f32, y: f32) -> bool {
        x >= self.left
            && x <= self.left + self.width
            && y >= self.top
            && y <= self.top + self.height
    }

    fn center_distance(&self, x: f32, y: f32) -> f32 {
        let dx = x - (self.left + self.width * 0.5);
        let dy = y - (self.top + self.height * 0.5);
        dx * dx + dy * dy
    }

    fn highlight(self, placement: Placement) -> Self {
        let half_width = self.width * 0.5;
        let half_height = self.height * 0.5;
        match placement {
            Placement::Left => Self {
                width: half_width,
                ..self
            },
            Placement::Right => Self {
                left: self.left + half_width,
                width: half_width,
                ..self
            },
            Placement::Top => Self {
                height: half_height,
                ..self
            },
            Placement::Bottom => Self {
                top: self.top + half_height,
                height: half_height,
                ..self
            },
        }
    }
}

/// Split the visible pane rectangle using the same ratios as the layout tree.
fn collect_pane_slots(node: &PaneNode, rect: PaneSlotRect, out: &mut Vec<(String, PaneSlotRect)>) {
    match node {
        PaneNode::Leaf { pane_id } => out.push((pane_id.clone(), rect)),
        PaneNode::Split {
            direction,
            ratio,
            first,
            second,
            ..
        } => {
            let ratio = ratio.clamp(0.0, 1.0);
            match direction {
                SplitDirection::Row => {
                    let first_width = rect.width * ratio;
                    collect_pane_slots(
                        first,
                        PaneSlotRect {
                            width: first_width,
                            ..rect
                        },
                        out,
                    );
                    collect_pane_slots(
                        second,
                        PaneSlotRect {
                            left: rect.left + first_width,
                            width: rect.width - first_width,
                            ..rect
                        },
                        out,
                    );
                }
                SplitDirection::Column => {
                    let first_height = rect.height * ratio;
                    collect_pane_slots(
                        first,
                        PaneSlotRect {
                            height: first_height,
                            ..rect
                        },
                        out,
                    );
                    collect_pane_slots(
                        second,
                        PaneSlotRect {
                            top: rect.top + first_height,
                            height: rect.height - first_height,
                            ..rect
                        },
                        out,
                    );
                }
            }
        }
    }
}

fn tab_drop_placement(rect: PaneSlotRect, x: f32, y: f32) -> Placement {
    let center_x = rect.left + rect.width * 0.5;
    let center_y = rect.top + rect.height * 0.5;
    let dx = (x - center_x).abs();
    let dy = (y - center_y).abs();
    if dx >= dy {
        if x < center_x {
            Placement::Left
        } else {
            Placement::Right
        }
    } else if y < center_y {
        Placement::Top
    } else {
        Placement::Bottom
    }
}

#[cfg(test)]
mod tab_layout_drop_tests {
    use super::{PaneNode, PaneSlotRect, SplitDirection, collect_pane_slots, tab_drop_placement};
    use gpui_kit::base::Placement;

    fn rect(left: f32, top: f32, width: f32, height: f32) -> PaneSlotRect {
        PaneSlotRect {
            left,
            top,
            width,
            height,
        }
    }

    #[test]
    fn slots_follow_the_split_tree_ratios() {
        let root = PaneNode::Split {
            split_id: "s1".into(),
            direction: SplitDirection::Row,
            ratio: 0.25,
            first: Box::new(PaneNode::leaf("p1")),
            second: Box::new(PaneNode::Split {
                split_id: "s2".into(),
                direction: SplitDirection::Column,
                ratio: 0.5,
                first: Box::new(PaneNode::leaf("p2")),
                second: Box::new(PaneNode::leaf("p3")),
            }),
        };
        let mut slots = Vec::new();
        collect_pane_slots(&root, rect(0.0, 0.0, 800.0, 400.0), &mut slots);

        assert_eq!(
            slots,
            vec![
                ("p1".into(), rect(0.0, 0.0, 200.0, 400.0)),
                ("p2".into(), rect(200.0, 0.0, 600.0, 200.0)),
                ("p3".into(), rect(200.0, 200.0, 600.0, 200.0)),
            ]
        );
    }

    #[test]
    fn placement_picks_the_nearest_pane_edge() {
        let slot = rect(100.0, 50.0, 400.0, 300.0);
        assert_eq!(tab_drop_placement(slot, 110.0, 180.0), Placement::Left);
        assert_eq!(tab_drop_placement(slot, 490.0, 180.0), Placement::Right);
        assert_eq!(tab_drop_placement(slot, 300.0, 55.0), Placement::Top);
        assert_eq!(tab_drop_placement(slot, 300.0, 340.0), Placement::Bottom);
    }

    #[test]
    fn highlight_covers_the_drop_side() {
        let slot = rect(100.0, 50.0, 400.0, 300.0);
        assert_eq!(
            slot.highlight(Placement::Left),
            rect(100.0, 50.0, 200.0, 300.0)
        );
        assert_eq!(
            slot.highlight(Placement::Right),
            rect(300.0, 50.0, 200.0, 300.0)
        );
        assert_eq!(
            slot.highlight(Placement::Top),
            rect(100.0, 50.0, 400.0, 150.0)
        );
        assert_eq!(
            slot.highlight(Placement::Bottom),
            rect(100.0, 200.0, 400.0, 150.0)
        );
    }
}

/// A tab is a compact title chip while a pane is a whole terminal surface.
/// Keep their drag previews separate so the preview communicates what is moving.
struct TabDragGhost {
    title: SharedString,
}

impl Render for TabDragGhost {
    fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .id("v1-tab-drag-ghost")
            .max_w(px(240.0))
            .truncate()
            .opacity(0.82)
            .child(
                Tab::new()
                    .selected(true)
                    .label(self.title.clone())
                    .h(px(30.0)),
            )
    }
}

/// Dragging rightwards lands after the target; dragging leftwards lands before
/// it. This makes moving either direction to the adjacent tab possible.
pub(super) fn tab_drop_after_target(source_index: usize, target_index: usize) -> bool {
    source_index < target_index
}

pub(super) fn relative_tab_index(current: usize, len: usize, forward: bool) -> usize {
    if forward {
        (current + 1) % len
    } else {
        (current + len - 1) % len
    }
}

impl DeckApp {
    fn begin_rename_tab(
        &mut self,
        tab_id: &str,
        title: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.open_prompt(
            PromptKind::RenameTab {
                tab_id: tab_id.to_string(),
            },
            tr("重命名标签"),
            tr("标签名称"),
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

    /// Ask for a tab name and kind before creating it. The lowest free number
    /// is preselected and the terminal kind is the default, so Enter keeps the
    /// familiar new-terminal behavior.
    pub(super) fn new_tab(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let default_title = self
            .current_space()
            .map(|space| {
                next_numbered_title(space.layout.tabs.iter().map(|tab| tab.title.as_str()))
            })
            .unwrap_or_else(|| "1".to_string());
        self.open_prompt(
            PromptKind::NewTab {
                kind: NewTabKind::Terminal,
            },
            tr("新建标签页"),
            tr("标签名称"),
            default_title,
            window,
            cx,
        );
        if let Some(prompt) = &self.prompt {
            prompt
                .input
                .update(cx, |state, cx| state.select_all(window, cx));
        }
    }

    /// Create the terminal pane and tab. User-initiated creation supplies a
    /// name; automatic workspace recovery passes `None` for a numbered title.
    pub(super) fn create_terminal_tab(
        &mut self,
        title: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let pane_id = self.fresh_id('p');
        let tab_id = self.fresh_id('t');
        let remote = self.host.remote.clone();
        let registry = self.host.server_sessions.clone();
        let workspace_id = self.host.active_ws.clone();
        let Some(space) = self.current_space_mut() else {
            return;
        };
        if let Some(remote) = remote {
            let context = remote_pane_context_from(space, &remote, &registry, &workspace_id);
            let start = space
                .remote_root
                .clone()
                .filter(|root| root != &remote.home);
            Self::install_remote_terminal(space, pane_id.clone(), context, start, window, cx);
        } else {
            let cwd = space.root.clone();
            Self::install_local_terminal(space, pane_id.clone(), cwd, window, cx);
        }
        let title = title
            .map(|title| title.trim().to_string())
            .filter(|title| !title.is_empty())
            .unwrap_or_else(|| {
                next_numbered_title(space.layout.tabs.iter().map(|tab| tab.title.as_str()))
            });
        let tab = TabLayout::new(tab_id, title, pane_id);
        space.insert_tab_after_same_kind(tab, PaneKindTag::Terminal);
        self.focus_active_tab(window, cx);
        self.reconcile_marks(cx);
        self.sync_pane_visibility(cx);
        self.persist_layouts(cx);
        cx.notify();
    }

    /// Put a newly installed file pane in the workspace's preview tab for its
    /// kind, or in a new pin-able tab when preview tabs are disabled or
    /// unavailable.
    pub(super) fn place_file_tab(
        &mut self,
        ws_id: &str,
        title: String,
        pane_id: String,
        kind: PaneKindTag,
        cx: &App,
    ) -> bool {
        let preview_kind = PreviewKind::for_tag(kind);
        let preview_enabled = cx.global::<Prefs>().preview_tabs && preview_kind.is_some();
        let preview_tab_id = self.host.spaces.get(ws_id).and_then(|space| {
            preview_kind
                .filter(|_| preview_enabled)
                .and_then(|preview_kind| space.reusable_preview_tab_id(preview_kind, cx))
        });
        if let Some(tab_id) = preview_tab_id {
            let replaced = self.host
                .spaces
                .get_mut(ws_id)
                .is_some_and(|space| space.replace_preview_file_pane(&tab_id, &pane_id, &title));
            if replaced {
                // The preview tab keeps its id while its pane is replaced;
                // drop the cached Dock that still references the old pane.
                let host_id = self.active_host_id().unwrap_or_else(|| "local".to_string());
                self.drop_pane_dock(&host_id, ws_id, &tab_id);
                return true;
            }
        }

        let tab_id = self.fresh_id('t');
        let Some(space) = self.host.spaces.get_mut(ws_id) else {
            return false;
        };
        if let Some(preview_kind) = preview_kind {
            space.set_preview_tab_id(preview_kind, None);
        }
        if !space.insert_tab_after_same_kind(TabLayout::new(tab_id.clone(), title, pane_id), kind) {
            return false;
        }
        if preview_enabled && let Some(preview_kind) = preview_kind {
            space.set_preview_tab_id(preview_kind, Some(tab_id));
        }
        true
    }

    fn clear_tab_layout_drop(&mut self, cx: &mut Context<Self>) {
        if self.tabs.layout_drop.take().is_some() {
            cx.notify();
        }
    }

    fn compute_tab_layout_drop(
        &self,
        drag: &TabDrag,
        bounds: Bounds<Pixels>,
        position: gpui_kit::Point<Pixels>,
    ) -> Option<TabLayoutDropPreview> {
        let space = self.current_space()?;
        let target_tab = space.layout.active()?;
        if drag.tab_id == target_tab.id || space.layout.tab(&drag.tab_id).is_none() {
            return None;
        }
        let root = target_tab.root.as_ref()?;
        let width = bounds.size.width.as_f32();
        let height = bounds.size.height.as_f32();
        if width <= 0.0 || height <= 0.0 {
            return None;
        }
        let x = position.x.as_f32() - bounds.origin.x.as_f32();
        let y = position.y.as_f32() - bounds.origin.y.as_f32();
        let mut slots = Vec::new();
        if let Some(zoomed) = target_tab.zoomed_pane() {
            slots.push((
                zoomed.to_string(),
                PaneSlotRect {
                    left: 0.0,
                    top: 0.0,
                    width,
                    height,
                },
            ));
        } else {
            collect_pane_slots(
                root,
                PaneSlotRect {
                    left: 0.0,
                    top: 0.0,
                    width,
                    height,
                },
                &mut slots,
            );
        }
        let (target_pane_id, rect) = slots
            .iter()
            .find(|(_, rect)| rect.contains(x, y))
            .or_else(|| {
                slots.iter().min_by(|(_, left), (_, right)| {
                    left.center_distance(x, y)
                        .total_cmp(&right.center_distance(x, y))
                })
            })?
            .clone();
        let placement = tab_drop_placement(rect, x, y);
        let highlight = rect.highlight(placement);
        Some(TabLayoutDropPreview {
            source_tab_id: drag.tab_id.clone(),
            target_tab_id: target_tab.id.clone(),
            target_pane_id,
            placement,
            left: highlight.left,
            top: highlight.top,
            width: highlight.width,
            height: highlight.height,
        })
    }

    fn update_tab_layout_drop(
        &mut self,
        drag: &TabDrag,
        bounds: Bounds<Pixels>,
        position: gpui_kit::Point<Pixels>,
        cx: &mut Context<Self>,
    ) {
        let next = if bounds.contains(&position) {
            self.compute_tab_layout_drop(drag, bounds, position)
        } else {
            None
        };
        if self.tabs.layout_drop != next {
            self.tabs.layout_drop = next;
            cx.notify();
        }
    }

    /// Merge the dragged top-level tab into the active tab as a split at the
    /// previewed pane edge. Sessions in both tabs keep running; only the
    /// layout tree changes.
    pub(super) fn drop_tab_into_pane(
        &mut self,
        drag: &TabDrag,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(preview) = self.tabs.layout_drop.take() else {
            self.clear_tab_layout_drop(cx);
            return;
        };
        if preview.source_tab_id != drag.tab_id {
            self.clear_tab_layout_drop(cx);
            return;
        }
        let (direction, source_first) = match preview.placement {
            Placement::Left => (SplitDirection::Row, true),
            Placement::Right => (SplitDirection::Row, false),
            Placement::Top => (SplitDirection::Column, true),
            Placement::Bottom => (SplitDirection::Column, false),
        };
        let split_id = self.fresh_id('s');
        let host_id = self.active_host_id().unwrap_or_else(|| "local".to_string());
        let workspace_id = self.host.active_ws.clone();
        let merged = {
            let Some(space) = self.current_space_mut() else {
                return;
            };
            let merged = space.layout.merge_tab_into(
                &drag.tab_id,
                &preview.target_tab_id,
                &preview.target_pane_id,
                direction,
                source_first,
                split_id,
                0.5,
            );
            if merged {
                // A merged tab is no longer a replaceable single-pane preview.
                space.clear_preview_tab(&drag.tab_id);
                space.clear_preview_tab(&preview.target_tab_id);
            }
            merged
        };
        if !merged {
            cx.notify();
            return;
        }
        self.pane_docks
            .remove(&pane_dock_key(&host_id, &workspace_id, &drag.tab_id));
        self.focus_active_tab(window, cx);
        self.reconcile_marks(cx);
        self.sync_pane_visibility(cx);
        self.persist_layouts(cx);
        cx.notify();
    }

    fn set_pane_tab_drop(&mut self, next: Option<PaneTabDropPreview>, cx: &mut Context<Self>) {
        if self.tabs.pane_drop != next {
            self.tabs.pane_drop = next;
            cx.notify();
        }
    }

    fn update_pane_tab_drop(
        &mut self,
        pane_id: &str,
        insertion_index: Option<usize>,
        pointer_on_left: Option<bool>,
        cx: &mut Context<Self>,
    ) {
        let next = insertion_index.and_then(|insertion_index| {
            let space = self.current_space()?;
            space.layout.pane_tab(pane_id)?;
            let pointer_on_left = pointer_on_left
                .or_else(|| {
                    self.tabs
                        .pane_drop
                        .as_ref()
                        .filter(|preview| preview.pane_id == pane_id)
                        .map(|preview| preview.pointer_on_left)
                })
                .unwrap_or(false);
            Some(PaneTabDropPreview {
                pane_id: pane_id.to_string(),
                insertion_index: insertion_index.min(space.layout.tabs.len()),
                pointer_on_left,
            })
        });
        self.set_pane_tab_drop(next, cx);
    }

    fn clear_pane_tab_drop(&mut self, cx: &mut Context<Self>) {
        self.set_pane_tab_drop(None, cx);
    }

    fn drop_pane_into_new_tab(
        &mut self,
        drag: &AnyDrag,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let preview = self.tabs.pane_drop.take();
        let Some(pane_id) = crate::pane_dock::dragged_pane_id(drag).map(str::to_string) else {
            cx.notify();
            return;
        };
        let insertion_index = preview
            .filter(|preview| preview.pane_id == pane_id)
            .map(|preview| preview.insertion_index);
        self.detach_pane_into_new_tab(&pane_id, insertion_index, window, cx);
    }

    /// Move one pane out of its tab into a new tab. The new tab takes the
    /// pane's title when the source tab keeps other panes, or preserves the
    /// source tab's title when the pane was alone.
    pub(super) fn detach_pane_into_new_tab(
        &mut self,
        pane_id: &str,
        insertion_index: Option<usize>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let host_id = self.active_host_id().unwrap_or_else(|| "local".to_string());
        let workspace_id = self.host.active_ws.clone();
        let new_tab_id = self.fresh_id('t');
        let Some(space) = self.current_space_mut() else {
            cx.notify();
            return;
        };
        let Some(source_tab_id) = space.layout.pane_tab(pane_id).map(|tab| tab.id.clone()) else {
            cx.notify();
            return;
        };
        let source_tab_title = space
            .layout
            .tab(&source_tab_id)
            .map(|tab| tab.title.clone())
            .unwrap_or_default();
        let single_pane_source = space
            .layout
            .tab(&source_tab_id)
            .is_some_and(|tab| tab.leaves().len() <= 1);
        let title = if single_pane_source {
            source_tab_title.clone()
        } else {
            space
                .panes
                .get(pane_id)
                .map(|pane| pane.title(cx).to_string())
                .or_else(|| {
                    space
                        .pending_remote_panes
                        .get(pane_id)
                        .map(|pending| pending.record().title.clone())
                })
                .or_else(|| {
                    space
                        .deferred_remote_terminals
                        .get(pane_id)
                        .map(|record| record.title.clone())
                })
                .map(|title| title.trim().to_string())
                .filter(|title| !title.is_empty())
                .unwrap_or_else(|| source_tab_title.clone())
        };
        let title = if title.trim().is_empty() {
            next_numbered_title(space.layout.tabs.iter().map(|tab| tab.title.as_str()))
        } else {
            title
        };
        let index = insertion_index.unwrap_or(space.layout.tabs.len());
        if !space
            .layout
            .move_pane_to_new_tab(&source_tab_id, pane_id, new_tab_id, title, index)
        {
            cx.notify();
            return;
        }
        space.clear_preview_tab(&source_tab_id);
        // Drop the source tab's cached Dock even when the tab survives: its
        // panels hold a strong reference to the pane that just moved into the
        // new tab, which would otherwise pin the pane after it is closed.
        self.drop_pane_dock(&host_id, &workspace_id, &source_tab_id);
        self.focus_active_tab(window, cx);
        self.reconcile_marks(cx);
        self.sync_pane_visibility(cx);
        self.persist_layouts(cx);
        cx.notify();
    }

    fn reorder_tab_on_drop(
        &mut self,
        source_tab_id: &str,
        target_tab_id: &str,
        cx: &mut Context<Self>,
    ) {
        let Some(space) = self.current_space_mut() else {
            return;
        };
        let Some(source_index) = space
            .layout
            .tabs
            .iter()
            .position(|tab| tab.id == source_tab_id)
        else {
            return;
        };
        let Some(target_index) = space
            .layout
            .tabs
            .iter()
            .position(|tab| tab.id == target_tab_id)
        else {
            return;
        };
        if !space.layout.move_tab(
            source_tab_id,
            target_tab_id,
            tab_drop_after_target(source_index, target_index),
        ) {
            return;
        }
        self.persist_layouts(cx);
        cx.notify();
    }

    fn move_tab_to_end(&mut self, tab_id: &str, cx: &mut Context<Self>) {
        let Some(space) = self.current_space_mut() else {
            return;
        };
        let Some(last_tab_id) = space.layout.tabs.last().map(|tab| tab.id.clone()) else {
            return;
        };
        if last_tab_id == tab_id || !space.layout.move_tab(tab_id, &last_tab_id, true) {
            return;
        }
        self.persist_layouts(cx);
        cx.notify();
    }

    fn select_tab(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        let target = self
            .current_space()
            .and_then(|space| space.layout.tabs.get(index))
            .and_then(|tab| {
                tab.active_pane
                    .clone()
                    .map(|pane_id| (tab.id.clone(), pane_id))
            });
        if let Some((tab_id, pane_id)) = target {
            let host_id = self.active_host_id();
            self.restore_deferred_remote_terminal(&pane_id, window, cx);
            let workspace_id = self.host.active_ws.clone();
            let still_deferred = self.host
                .spaces
                .get(&workspace_id)
                .is_some_and(|space| space.deferred_remote_terminals.contains_key(&pane_id));
            if still_deferred
                && !self.remote_connected()
                && let Some(host_id) = host_id
            {
                self.request_deferred_activation(
                    host_id,
                    workspace_id,
                    &tab_id,
                    &pane_id,
                    window,
                    cx,
                );
            }
        }
        let Some(space) = self.current_space_mut() else {
            return;
        };
        let Some(tab) = space.layout.tabs.get(index).cloned() else {
            return;
        };
        if space.layout.activate_tab(&tab.id) {
            if let Some(editor) = space
                .pane_in_tab(&tab)
                .and_then(|pane| pane.editor(cx))
                .cloned()
            {
                editor.update(cx, |pane, cx| pane.check_external(window, cx));
            }
            self.focus_active_tab(window, cx);
            self.sync_pane_visibility(cx);
            self.persist_layouts(cx);
            cx.notify();
        }
    }

    pub(super) fn select_relative_tab(
        &mut self,
        forward: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some((current, len)) = self.current_space().map(|space| {
            let current = space
                .layout
                .active_tab
                .as_deref()
                .and_then(|active| space.layout.tabs.iter().position(|tab| tab.id == active))
                .unwrap_or(0);
            (current, space.layout.tabs.len())
        }) else {
            return;
        };
        if len == 0 {
            return;
        }
        self.select_tab(relative_tab_index(current, len, forward), window, cx);
    }

    pub(super) fn tab_bar(
        &mut self,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let drag_clear_owner = cx.entity().downgrade();
        let pane_drop_tab_owner = cx.entity().downgrade();
        let bg = cx.theme().tab_bar;
        let border = cx.theme().border;
        let muted = cx.theme().muted_foreground;
        let active_index = self
            .current_space()
            .and_then(|space| {
                let active = space.layout.active_tab.as_deref()?;
                space.layout.tabs.iter().position(|tab| tab.id == active)
            })
            .unwrap_or(0);
        let tab_count = self
            .current_space()
            .map_or(0, |space| space.layout.tabs.len());
        // TabBar reveals mouse clicks itself. Also reveal a file opened from
        // the tree or keyboard without fighting a manual scroll between changes.
        let view = self.current_space().and_then(|space| {
            let tab = space.layout.tabs.get(active_index)?;
            Some(TabStripView {
                dock_key: pane_dock_key(
                    self.active_host_id().as_deref().unwrap_or("local"),
                    &space.workspace_id,
                    &tab.id,
                ),
                preview_pane: if space.is_preview_tab(&tab.id) {
                    tab.active_pane.clone()
                } else {
                    None
                },
                index: active_index,
                width: self.tabs.scroll.bounds().size.width,
            })
        });
        if view.is_some() && self.tabs.last_view != view {
            self.tabs.scroll.scroll_to_item(active_index);
        }
        self.tabs.last_view = view;
        let pane_tab_drop = self.tabs.pane_drop.clone().filter(|_| cx.has_active_drag());

        let tabs: Vec<Tab> = self
            .current_space()
            .map(|space| {
                space
                    .layout
                    .tabs
                    .iter()
                    .enumerate()
                    .map(|(index, tab)| {
                        let dirty = tab.leaves().into_iter().any(|pane_id| {
                            space
                                .panes
                                .get(pane_id)
                                .is_some_and(|pane| pane.is_dirty(cx))
                        });
                        let preview = space.is_preview_tab(&tab.id);
                        let zoom_badge = tab.zoomed_pane().is_some().then(|| {
                            div()
                                .flex_none()
                                .flex()
                                .items_center()
                                .justify_center()
                                .size(px(18.0))
                                .rounded(cx.theme().radius)
                                .bg(cx.theme().primary)
                                .text_color(cx.theme().primary_foreground)
                                .text_size(px(12.0))
                                .font_weight(gpui_kit::FontWeight::BOLD)
                                .child("Z")
                        });
                        let title = if dirty {
                            SharedString::from(format!("{} ●", tab.title))
                        } else {
                            SharedString::from(tab.title.clone())
                        };
                        let icon = space
                            .pane_in_tab(tab)
                            .map(PaneItem::icon)
                            .or_else(|| {
                                tab.active_pane
                                    .as_deref()
                                    .and_then(|pane_id| space.pending_remote_panes.get(pane_id))
                                    .map(PendingRemotePane::icon)
                            })
                            .unwrap_or(IconName::SquareTerminal);
                        // Only tabs with an Agent get one dot: attention >
                        // finished > working > quiet, the same precedence as
                        // 0.x.
                        let dot = self
                            .tab_indicator_for(space, tab, cx)
                            .and_then(|indicator| {
                                self.mark_element(&self.tab_marks, &tab.id, indicator, cx)
                            });
                        let drag = TabDrag {
                            tab_id: tab.id.clone(),
                            source_index: index,
                            title: title.clone(),
                        };
                        let drop_target = tab.id.clone();
                        let drag_clear = drag_clear_owner.clone();
                        let pane_drop_tab = pane_drop_tab_owner.clone();
                        let insert_before = pane_tab_drop
                            .as_ref()
                            .is_some_and(|drop| drop.insertion_index == index);
                        let insert_after = pane_tab_drop.as_ref().is_some_and(|drop| {
                            drop.insertion_index == index + 1 && index + 1 < tab_count
                        });
                        let glyph = if icon == IconName::FileText {
                            chrome::file_icon(&tab.title, cx)
                        } else {
                            Icon::new(icon)
                                .small()
                                .text_color(if index == active_index {
                                    cx.theme().primary
                                } else {
                                    muted
                                })
                        };
                        let mut tab_element = Tab::new()
                            .label(tab.title.clone())
                            .prefix(h_flex().gap_1().items_center().children(dot).child(glyph))
                            .on_drag(drag, move |drag, _, _, cx| {
                                let _ = drag_clear.update(cx, |this, cx| {
                                    this.clear_tab_layout_drop(cx);
                                    this.clear_pane_tab_drop(cx);
                                });
                                cx.new(|_| TabDragGhost {
                                    title: drag.title.clone(),
                                })
                            })
                            .drag_over::<TabDrag>(move |this, drag, _, cx| {
                                if drag.source_index == index {
                                    this
                                } else if tab_drop_after_target(drag.source_index, index) {
                                    this.border_r_2().border_color(cx.theme().primary)
                                } else {
                                    this.border_l_2().border_color(cx.theme().primary)
                                }
                            })
                            .on_drag_move::<AnyDrag>(move |event, _window, cx| {
                                let position = event.event.position;
                                if !event.bounds.contains(&position) {
                                    return;
                                }
                                let Some(pane_id) =
                                    crate::pane_dock::dragged_pane_id(event.drag(cx))
                                else {
                                    return;
                                };
                                let insertion_index = if position.x
                                    < event.bounds.origin.x + event.bounds.size.width * 0.5
                                {
                                    index
                                } else {
                                    index + 1
                                };
                                let pane_id = pane_id.to_string();
                                let owner = pane_drop_tab.clone();
                                let _ = owner.update(cx, |this, cx| {
                                    this.update_pane_tab_drop(
                                        &pane_id,
                                        Some(insertion_index),
                                        None,
                                        cx,
                                    );
                                });
                            })
                            .on_drop(cx.listener(move |this, drag: &TabDrag, _window, cx| {
                                this.reorder_tab_on_drop(&drag.tab_id, &drop_target, cx);
                            }))
                            .on_mouse_down(
                                MouseButton::Right,
                                cx.listener(move |this, _event, window, cx| {
                                    this.select_tab(index, window, cx);
                                }),
                            )
                            .suffix(
                                h_flex()
                                    .gap_1()
                                    .items_center()
                                    .children(zoom_badge)
                                    .when(dirty, |this| {
                                        this.child(
                                            div()
                                                .size(px(6.0))
                                                .rounded_full()
                                                .bg(cx.theme().warning),
                                        )
                                    })
                                    .child(
                                        Button::new(("v1-close-tab", index))
                                            .ghost()
                                            .xsmall()
                                            .icon(IconName::Close)
                                            .text_color(muted)
                                            .on_click(cx.listener(move |this, _, window, cx| {
                                                this.close_tab(index, window, cx);
                                            })),
                                    ),
                            );
                        if preview {
                            tab_element = tab_element.italic();
                        }
                        if insert_before {
                            tab_element = tab_element.border_l_2().border_color(cx.theme().primary);
                        } else if insert_after {
                            tab_element = tab_element.border_r_2().border_color(cx.theme().primary);
                        }
                        tab_element
                    })
                    .collect()
            })
            .unwrap_or_default();

        // A right-clicked tab selects itself before this strip menu opens;
        // right-clicking blank strip space falls back to the active tab. The
        // menu is built from the shell's own actions so it cannot drift from
        // the palette and shortcuts.
        let menu_new = cx.entity().downgrade();
        let menu_rename = menu_new.clone();
        let menu_close = menu_new.clone();
        let menu_close_left = menu_new.clone();
        let menu_close_right = menu_new.clone();
        let menu_close_all = menu_new.clone();
        let menu_close_files = menu_new.clone();
        let has_open_files = self.current_space().is_some_and(|space| {
            space.layout.tabs.iter().any(|tab| {
                tab.leaves().into_iter().any(|pane_id| {
                    space.panes.get(pane_id).is_some_and(PaneItem::is_file)
                        || space.pending_remote_panes.contains_key(pane_id)
                })
            })
        });

        let pane_drop_area_owner = cx.entity().downgrade();
        let pane_drop_at_end = pane_tab_drop
            .as_ref()
            .is_some_and(|drop| drop.insertion_index >= tab_count);
        let pane_drop_pointer_on_left = pane_tab_drop
            .as_ref()
            .is_some_and(|drop| drop.pointer_on_left);
        let pane_tab_hint = pane_tab_drop.as_ref().map(|_| {
            let foreground = cx.theme().primary_foreground;
            let primary = cx.theme().primary;
            div()
                .debug_selector(|| "v1-pane-tab-drop-hint".into())
                .absolute()
                .top_0()
                .bottom_0()
                .when(pane_drop_pointer_on_left, |this| this.right(px(48.0)))
                .when(!pane_drop_pointer_on_left, |this| this.left(px(12.0)))
                .flex()
                .items_center()
                .child(
                    h_flex()
                        .gap_1()
                        .items_center()
                        .h(px(24.0))
                        .px_2()
                        .rounded_full()
                        .border_1()
                        .border_color(primary)
                        .bg(primary)
                        .child(Icon::new(IconName::Plus).xsmall().text_color(foreground))
                        .child(
                            Label::new(tr("松开以新建标签页"))
                                .text_xs()
                                .text_color(foreground),
                        ),
                )
                .into_any_element()
        });
        div()
            .id("v1-tab-bar-area")
            .relative()
            .flex_shrink_0()
            .bg(bg)
            .border_b_1()
            .border_color(border)
            .when(pane_tab_drop.is_some(), |this| {
                this.bg(cx.theme().tokens.drop_target)
                    .border_color(cx.theme().primary)
            })
            .on_drag_move::<AnyDrag>(move |event, _window, cx| {
                let position = event.event.position;
                if !event.bounds.contains(&position) {
                    let owner = pane_drop_area_owner.clone();
                    let _ = owner.update(cx, |this, cx| this.clear_pane_tab_drop(cx));
                    return;
                }
                let pane_id = crate::pane_dock::dragged_pane_id(event.drag(cx)).map(str::to_string);
                let pointer_on_left =
                    position.x < event.bounds.origin.x + event.bounds.size.width * 0.5;
                let owner = pane_drop_area_owner.clone();
                let _ = owner.update(cx, |this, cx| match pane_id {
                    Some(pane_id) => {
                        let tab_count = this
                            .current_space()
                            .map_or(0, |space| space.layout.tabs.len());
                        this.update_pane_tab_drop(
                            &pane_id,
                            Some(tab_count),
                            Some(pointer_on_left),
                            cx,
                        );
                    }
                    None => this.clear_pane_tab_drop(cx),
                });
            })
            .on_drop(cx.listener(|this, drag: &AnyDrag, window, cx| {
                this.drop_pane_into_new_tab(drag, window, cx);
            }))
            .context_menu(move |menu, _window, cx| {
                let new_tab = menu_new.clone();
                let rename_tab = menu_rename.clone();
                let close_tab = menu_close.clone();
                let close_left = menu_close_left.clone();
                let close_right = menu_close_right.clone();
                let close_all = menu_close_all.clone();
                let close_files = menu_close_files.clone();
                // The tab under the pointer selects itself before this menu
                // opens, so resolve the target after the right-click update.
                let active_target = rename_tab
                    .update(cx, |this, _| {
                        let space = this.current_space()?;
                        let tab = space.layout.active()?;
                        let position = space
                            .layout
                            .tabs
                            .iter()
                            .position(|candidate| candidate.id == tab.id)?;
                        Some((tab.id.clone(), tab.title.clone(), position))
                    })
                    .ok()
                    .flatten();
                let has_left = active_target
                    .as_ref()
                    .is_some_and(|(_, _, index)| *index > 0);
                let has_right = active_target
                    .as_ref()
                    .is_some_and(|(_, _, index)| *index + 1 < tab_count);
                let close_target = active_target.as_ref().map(|(id, _, _)| id.clone());
                let rename_target = active_target.map(|(tab_id, title, _)| (tab_id, title));
                menu.item(
                    PopupMenuItem::new(tr("新建标签页"))
                        .icon(IconName::Plus)
                        .on_click(move |_, window, cx| {
                            let _ = new_tab.update(cx, |this, cx| this.new_tab(window, cx));
                        }),
                )
                .item(
                    PopupMenuItem::new(tr("重命名"))
                        .icon(IconName::Pencil)
                        .disabled(rename_target.is_none())
                        .on_click(move |_, window, cx| {
                            let Some((tab_id, title)) = rename_target.clone() else {
                                return;
                            };
                            let _ = rename_tab.update(cx, |this, cx| {
                                this.begin_rename_tab(&tab_id, &title, window, cx);
                            });
                        }),
                )
                .item(PopupMenuItem::separator())
                .item(
                    PopupMenuItem::new(tr("关闭标签"))
                        .icon(IconName::Close)
                        .disabled(close_target.is_none())
                        .on_click(move |_, window, cx| {
                            let _ = close_tab.update(cx, |this, cx| {
                                if let Some(index) = this.current_space().and_then(|space| {
                                    let target = close_target.as_deref()?;
                                    space.layout.tabs.iter().position(|tab| tab.id == target)
                                }) {
                                    this.close_tab(index, window, cx);
                                }
                            });
                        }),
                )
                .item(
                    PopupMenuItem::new(tr("关闭左侧"))
                        .icon(IconName::ChevronLeft)
                        .disabled(!has_left)
                        .on_click(move |_, window, cx| {
                            let _ = close_left.update(cx, |this, cx| {
                                this.close_tabs_left(window, cx);
                            });
                        }),
                )
                .item(
                    PopupMenuItem::new(tr("关闭右侧"))
                        .icon(IconName::ChevronRight)
                        .disabled(!has_right)
                        .on_click(move |_, window, cx| {
                            let _ = close_right.update(cx, |this, cx| {
                                this.close_tabs_right(window, cx);
                            });
                        }),
                )
                .item(
                    PopupMenuItem::new(tr("全部关闭"))
                        .icon(IconName::Close)
                        .disabled(tab_count == 0)
                        .on_click(move |_, window, cx| {
                            let _ = close_all.update(cx, |this, cx| {
                                this.close_all_tabs(window, cx);
                            });
                        }),
                )
                .item(PopupMenuItem::separator())
                .item(
                    PopupMenuItem::new(tr("关闭所有文件"))
                        .icon(IconName::FileText)
                        .disabled(!has_open_files)
                        .on_click(move |_, window, cx| {
                            let _ = close_files.update(cx, |this, cx| {
                                this.close_all_files(window, cx);
                            });
                        }),
                )
            })
            .child(
                TabBar::new("v1-main-tabs")
                    .folder()
                    .track_scroll(&self.tabs.scroll)
                    .max_width(px(248.0))
                    // Keep the strip height when the workspace has no tabs.
                    .min_h(px(tab_strip_height(cx)))
                    .selected_index(active_index)
                    .on_click(cx.listener(|this, index: &usize, window, cx| {
                        this.select_tab(*index, window, cx);
                    }))
                    .children(tabs)
                    .last_empty_space(
                        div()
                            .id("v1-main-tabs-empty-space")
                            .h_full()
                            .flex_grow_1()
                            .min_w_16()
                            .when(pane_drop_at_end, |this| {
                                this.bg(cx.theme().tokens.drop_target)
                                    .border_l_2()
                                    .border_color(cx.theme().primary)
                            })
                            .drag_over::<TabDrag>(move |this, drag, _, cx| {
                                let after_last = tab_count > 0 && drag.source_index + 1 < tab_count;
                                let this = this.bg(cx.theme().tokens.drop_target);
                                if after_last {
                                    this.border_l_2().border_color(cx.theme().primary)
                                } else {
                                    this
                                }
                            })
                            .on_drop(cx.listener(|this, drag: &TabDrag, _window, cx| {
                                this.move_tab_to_end(&drag.tab_id, cx);
                            })),
                    )
                    .suffix(
                        h_flex().px_2().gap_1().child(
                            Button::new("v1-new-tab")
                                .ghost()
                                .small()
                                .icon(IconName::Plus)
                                .tooltip(command_tooltip(Cmd::NewTab, cx))
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.new_tab(window, cx);
                                })),
                        ),
                    ),
            )
            .children(pane_tab_hint)
    }

    pub(super) fn tab_drop_area(
        &self,
        area: Entity<PaneDockLab>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let drag_owner = cx.entity().downgrade();
        let drop_preview = self
            .tabs
            .layout_drop
            .clone()
            .filter(|_| cx.has_active_drag());
        let mut wrapper = div()
            .id("v1-pane-layout-drop-area")
            .relative()
            .size_full()
            .on_drag_move::<TabDrag>(move |event, _window, cx| {
                let bounds = event.bounds;
                let position = event.event.position;
                let drag = event.drag(cx).clone();
                let _ = drag_owner.update(cx, |app, cx| {
                    app.update_tab_layout_drop(&drag, bounds, position, cx);
                });
            })
            .on_drop(cx.listener(|this, drag: &TabDrag, window, cx| {
                this.drop_tab_into_pane(drag, window, cx);
            }))
            .child(area);
        if let Some(preview) = drop_preview {
            wrapper = wrapper.child(crate::ui::drop_highlight::drop_highlight(
                preview.left,
                preview.top,
                preview.width,
                preview.height,
                cx,
            ));
        }
        wrapper.into_any_element()
    }
}
