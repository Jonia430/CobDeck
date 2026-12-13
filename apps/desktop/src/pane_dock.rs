//! Experimental Dock-backed pane area.
//!
//! The existing cob-layout tree remains the structural source and the
//! top-level tab bar still selects a tree. Inside the active tree, this view
//! projects panes into a gpui-kit `DockArea` so panel drag, split,
//! drop-indicator and zoom behavior come from the component library.

use std::collections::HashMap;

use cob_layout::{PaneNode, SplitDirection};
use gpui_kit::assets::IconName;
use gpui_kit::component::button::Button;
use gpui_kit::component::dock::{
    BasePanel, DockArea, DockEvent, DockLayout, DockPlacement, DockSkin, DragPanel, NodeId,
    PaneRef, Panel, PanelControl, PanelEvent, PanelId, PanelStyle, TitleStyle, panel_handle,
};
use gpui_kit::component::menu::{ContextMenuExt as _, PopupMenuItem};
use gpui_kit::component::{ActiveTheme as _, label::Label, v_flex};
use gpui_kit::prelude::*;
use gpui_kit::{
    App, Context, Entity, EventEmitter, FocusHandle, Focusable, IntoElement, SharedString,
    Subscription, WeakEntity, Window, div, px, size,
};

use crate::app::DeckApp;
use crate::diff_pane::DiffPane;
use crate::editor::EditorPane;
use crate::file_ops::FileDrag;
use crate::i18n::tr;
use crate::terminal_pane::TerminalPane;

#[derive(Clone)]
pub(crate) enum PaneDockContent {
    Terminal(Entity<TerminalPane>),
    Editor(Entity<EditorPane>),
    Diff(Entity<DiffPane>),
    Missing(SharedString),
}

impl PaneDockContent {
    fn title(&self, _fallback: &SharedString, cx: &App) -> SharedString {
        match self {
            Self::Terminal(pane) => pane.read(cx).title(),
            Self::Editor(pane) => pane.read(cx).title(),
            Self::Diff(pane) => pane.read(cx).title(),
            Self::Missing(title) => title.clone(),
        }
    }

    fn dirty(&self, cx: &App) -> bool {
        match self {
            Self::Editor(pane) => pane.read(cx).is_dirty(),
            _ => false,
        }
    }

    fn terminal(&self) -> Option<&Entity<TerminalPane>> {
        match self {
            Self::Terminal(pane) => Some(pane),
            _ => None,
        }
    }
}

#[derive(Clone)]
pub(crate) struct PaneDockSeed {
    pub pane_id: String,
    pub fallback_title: SharedString,
    pub content: PaneDockContent,
}

impl PaneDockSeed {
    pub fn new(pane_id: String, fallback_title: SharedString, content: PaneDockContent) -> Self {
        Self {
            pane_id,
            fallback_title,
            content,
        }
    }
}

#[derive(Clone)]
pub(crate) struct PaneDockSnapshot {
    pub root: Option<PaneNode>,
    pub active: Option<String>,
    pub seeds: Vec<PaneDockSeed>,
}

struct DockPanePanel {
    owner: WeakEntity<DeckApp>,
    tab_id: String,
    pane_id: String,
    fallback_title: SharedString,
    content: PaneDockContent,
    focus_handle: FocusHandle,
    source: Option<NodeId>,
    _observed: Option<Subscription>,
}

struct PaneDockDragGhost {
    title: SharedString,
}

impl Render for PaneDockDragGhost {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .id("pane-dock-drag-ghost")
            .w(px(220.0))
            .h(px(30.0))
            .px_2()
            .flex()
            .items_center()
            .overflow_hidden()
            .rounded(cx.theme().radius_lg)
            .border_1()
            .border_color(cx.theme().primary)
            .bg(cx.theme().tab_bar)
            .text_xs()
            .child(self.title.clone())
    }
}

impl DockPanePanel {
    fn new(
        owner: WeakEntity<DeckApp>,
        tab_id: String,
        seed: PaneDockSeed,
        cx: &mut Context<Self>,
    ) -> Self {
        let focus_handle = cx.focus_handle();
        let observed = match &seed.content {
            PaneDockContent::Terminal(pane) => Some(cx.observe(pane, |_, _, cx| cx.notify())),
            PaneDockContent::Editor(pane) => Some(cx.observe(pane, |_, _, cx| cx.notify())),
            PaneDockContent::Diff(pane) => Some(cx.observe(pane, |_, _, cx| cx.notify())),
            PaneDockContent::Missing(_) => None,
        };
        Self {
            owner,
            tab_id,
            pane_id: seed.pane_id,
            fallback_title: seed.fallback_title,
            content: seed.content,
            focus_handle,
            source: None,
            _observed: observed,
        }
    }

    fn display_title(&self, cx: &App) -> SharedString {
        self.content.title(&self.fallback_title, cx)
    }
}

impl EventEmitter<PanelEvent> for DockPanePanel {}

impl BasePanel for DockPanePanel {
    fn panel_name(&self) -> &'static str {
        "CobDeckPane"
    }

    fn visible(&self, _: &App) -> bool {
        true
    }

    // Closing goes through the shell so dirty buffers and live processes keep
    // their confirmation flow. The Dock's close action removes first and
    // notifies the panel afterwards, which cannot veto a close.
    fn closable(&self, _: &App) -> bool {
        false
    }

    fn set_active(&mut self, active: bool, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(terminal) = self.content.terminal().cloned() {
            terminal.update(cx, |terminal, cx| terminal.set_visible(active, cx));
        }
        if !active {
            return;
        }

        let owner = self.owner.clone();
        let tab_id = self.tab_id.clone();
        let pane_id = self.pane_id.clone();
        cx.defer_in(window, move |_, window, cx| {
            let _ = owner.update(cx, |app, cx| {
                app.dock_pane_activated(&tab_id, &pane_id, window, cx);
            });
        });
    }
}

impl Panel for DockPanePanel {
    fn tab_name(&self, cx: &App) -> Option<SharedString> {
        Some(self.display_title(cx))
    }

    fn title(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let title = self.display_title(cx);
        let owner = self.owner.clone();
        let rename_owner = owner.clone();
        let split_owner = owner.clone();
        let zoom_owner = owner.clone();
        let timestamps_owner = owner.clone();
        let close_owner = owner;
        let tab_id = self.tab_id.clone();
        let rename_tab = tab_id.clone();
        let split_tab = tab_id.clone();
        let zoom_tab = tab_id.clone();
        let pane_id = self.pane_id.clone();
        let timestamps_pane = pane_id.clone();
        let rename_pane = pane_id.clone();
        let split_pane = pane_id.clone();
        let zoom_pane = pane_id.clone();
        let close_pane = pane_id;
        let rename_title = title.clone();
        let drag_title = title.clone();
        let drag = self
            .source
            .map(|source| DragPanel::new(PanelId::from(cx.entity().entity_id()), source));
        let show_line_timestamps = self
            .content
            .terminal()
            .is_some_and(|terminal| terminal.read(cx).line_timestamps());
        div()
            .w_full()
            .id(SharedString::from(format!(
                "dock-pane-title-{}",
                self.pane_id
            )))
            .child(Label::new(title).text_xs())
            .when_some(drag, move |this, drag| {
                this.on_drag(drag, move |drag, offset, _, cx| {
                    cx.stop_propagation();
                    drag.set_drag_offset(offset);
                    drag.set_preview_size(size(px(220.0), px(30.0)));
                    cx.new(|_| PaneDockDragGhost {
                        title: drag_title.clone(),
                    })
                })
            })
            .context_menu(move |menu, _window, _cx| {
                menu.item(
                    PopupMenuItem::new(tr("重命名"))
                        .icon(IconName::Pencil)
                        .on_click({
                            let owner = rename_owner.clone();
                            let tab_id = rename_tab.clone();
                            let pane_id = rename_pane.clone();
                            let title = rename_title.clone();
                            move |_, window, cx| {
                                let _ = owner.update(cx, |app, cx| {
                                    app.dock_pane_rename(&tab_id, &pane_id, &title, window, cx);
                                });
                            }
                        }),
                )
                .item(
                    PopupMenuItem::new(tr("显示行时间"))
                        .icon(IconName::Clock)
                        .checked(show_line_timestamps)
                        .on_click({
                            let owner = timestamps_owner.clone();
                            let pane_id = timestamps_pane.clone();
                            move |_, _, cx| {
                                let _ = owner.update(cx, |app, cx| {
                                    app.dock_pane_toggle_timestamps(&pane_id, cx);
                                });
                            }
                        }),
                )
                .item(PopupMenuItem::separator())
                .item(
                    PopupMenuItem::new(tr("向右分屏"))
                        .icon(IconName::Columns2)
                        .on_click({
                            let owner = split_owner.clone();
                            let tab_id = split_tab.clone();
                            let pane_id = split_pane.clone();
                            move |_, window, cx| {
                                let _ = owner.update(cx, |app, cx| {
                                    app.dock_pane_split(
                                        &tab_id,
                                        &pane_id,
                                        SplitDirection::Row,
                                        false,
                                        window,
                                        cx,
                                    );
                                });
                            }
                        }),
                )
                .item(
                    PopupMenuItem::new(tr("向下分屏"))
                        .icon(IconName::Rows2)
                        .on_click({
                            let owner = split_owner.clone();
                            let tab_id = split_tab.clone();
                            let pane_id = split_pane.clone();
                            move |_, window, cx| {
                                let _ = owner.update(cx, |app, cx| {
                                    app.dock_pane_split(
                                        &tab_id,
                                        &pane_id,
                                        SplitDirection::Column,
                                        false,
                                        window,
                                        cx,
                                    );
                                });
                            }
                        }),
                )
                .item(
                    PopupMenuItem::new(tr("切换窗格缩放"))
                        .icon(IconName::Maximize2)
                        .on_click({
                            let owner = zoom_owner.clone();
                            let tab_id = zoom_tab.clone();
                            let pane_id = zoom_pane.clone();
                            move |_, _, cx| {
                                let _ = owner.update(cx, |app, cx| {
                                    app.dock_pane_toggle_zoom(&tab_id, &pane_id, cx);
                                });
                            }
                        }),
                )
                .item(PopupMenuItem::separator())
                .item(
                    PopupMenuItem::new(tr("关闭窗格"))
                        .icon(IconName::Close)
                        .on_click({
                            let owner = close_owner.clone();
                            let pane_id = close_pane.clone();
                            move |_, window, cx| {
                                let _ = owner.update(cx, |app, cx| {
                                    app.dock_pane_close(&pane_id, window, cx);
                                });
                            }
                        }),
                )
            })
    }

    fn title_style(&self, cx: &App) -> Option<TitleStyle> {
        Some(TitleStyle {
            background: cx.theme().tab_bar,
            foreground: cx.theme().foreground,
        })
    }

    fn title_suffix(&mut self, _: &mut Window, cx: &mut Context<Self>) -> Option<impl IntoElement> {
        self.content
            .dirty(cx)
            .then(|| Label::new("●").text_xs().text_color(cx.theme().warning))
    }

    fn toolbar_buttons(&mut self, _: &mut Window, _cx: &mut Context<Self>) -> Option<Vec<Button>> {
        let owner = self.owner.clone();
        let tab_id = self.tab_id.clone();
        let pane_id = self.pane_id.clone();
        let mut buttons = Vec::new();

        let owner_right = owner.clone();
        let tab_right = tab_id.clone();
        let pane_right = pane_id.clone();
        buttons.push(
            Button::new(SharedString::from(format!(
                "dock-pane-split-right-{pane_id}"
            )))
            .icon(IconName::Columns2)
            .tooltip(tr("向右分屏"))
            .on_click(move |_, window, cx| {
                cx.stop_propagation();
                let _ = owner_right.update(cx, |app, cx| {
                    app.dock_pane_split(
                        &tab_right,
                        &pane_right,
                        SplitDirection::Row,
                        false,
                        window,
                        cx,
                    );
                });
            }),
        );

        let owner_down = owner.clone();
        let tab_down = tab_id.clone();
        let pane_down = pane_id.clone();
        buttons.push(
            Button::new(SharedString::from(format!(
                "dock-pane-split-down-{pane_id}"
            )))
            .icon(IconName::Rows2)
            .tooltip(tr("向下分屏"))
            .on_click(move |_, window, cx| {
                cx.stop_propagation();
                let _ = owner_down.update(cx, |app, cx| {
                    app.dock_pane_split(
                        &tab_down,
                        &pane_down,
                        SplitDirection::Column,
                        false,
                        window,
                        cx,
                    );
                });
            }),
        );

        if self.content.terminal().is_some() {
            let owner_workspace = owner.clone();
            let pane_workspace = pane_id.clone();
            buttons.push(
                Button::new(SharedString::from(format!(
                    "dock-pane-open-workspace-{pane_id}"
                )))
                .icon(IconName::FolderOpen)
                .tooltip(tr("打开或切换到该目录的工作区"))
                .on_click(move |_, window, cx| {
                    cx.stop_propagation();
                    let _ = owner_workspace.update(cx, |app, cx| {
                        app.dock_pane_open_workspace(&pane_workspace, window, cx);
                    });
                }),
            );
        }

        let owner_close = owner;
        let pane_close = pane_id;
        buttons.push(
            Button::new(SharedString::from(format!("dock-pane-close-{pane_close}")))
                .icon(IconName::Close)
                .tooltip(tr("关闭窗格"))
                .on_click(move |_, window, cx| {
                    cx.stop_propagation();
                    let _ = owner_close.update(cx, |app, cx| {
                        app.dock_pane_close(&pane_close, window, cx);
                    });
                }),
        );

        Some(buttons)
    }

    fn zoom_control(&self, _: &App) -> Option<PanelControl> {
        Some(PanelControl::Toolbar)
    }

    fn inner_padding(&self, _: &App) -> bool {
        false
    }
}

impl Focusable for DockPanePanel {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl Render for DockPanePanel {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        match &self.content {
            PaneDockContent::Terminal(pane) => {
                let owner = self.owner.clone();
                let tab_id = self.tab_id.clone();
                let pane_id = self.pane_id.clone();
                div()
                    .size_full()
                    .on_drop(move |drag: &FileDrag, window, cx| {
                        let _ = owner.update(cx, |app, cx| {
                            app.dock_pane_insert_dropped_path(&tab_id, &pane_id, drag, window, cx);
                        });
                    })
                    .child(pane.clone())
                    .into_any_element()
            }
            PaneDockContent::Editor(pane) => {
                div().size_full().child(pane.clone()).into_any_element()
            }
            PaneDockContent::Diff(pane) => div().size_full().child(pane.clone()).into_any_element(),
            PaneDockContent::Missing(title) => v_flex()
                .size_full()
                .items_center()
                .justify_center()
                .child(
                    Label::new(title.clone())
                        .text_sm()
                        .text_color(cx.theme().muted_foreground),
                )
                .into_any_element(),
        }
    }
}

pub(crate) struct PaneDockLab {
    owner: WeakEntity<DeckApp>,
    tab_id: String,
    area: Entity<DockArea>,
    panels: HashMap<String, Entity<DockPanePanel>>,
    source_root: Option<PaneNode>,
    source_active: Option<String>,
    signatures: HashMap<String, (SharedString, bool)>,
    _dock_sub: Subscription,
}

impl PaneDockLab {
    pub(crate) fn new(
        owner: WeakEntity<DeckApp>,
        key: SharedString,
        tab_id: String,
        snapshot: PaneDockSnapshot,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let (area, skin) = DockSkin::dock_area(key, Some(1), window, cx);
        skin.set_panel_style(PanelStyle::Auto, cx);
        skin.set_toggle_button_visible(false, cx);
        let panels = snapshot
            .seeds
            .into_iter()
            .map(|seed| {
                let pane_id = seed.pane_id.clone();
                let panel =
                    cx.new(|cx| DockPanePanel::new(owner.clone(), tab_id.clone(), seed, cx));
                (pane_id, panel)
            })
            .collect::<HashMap<_, _>>();
        let layout = build_layout(snapshot.root.as_ref(), &panels, cx);
        area.update(cx, |area, cx| area.set_center(layout, window, cx));
        let signatures = panel_signatures(&panels, cx);
        let dock_sub = cx.subscribe_in(&area, window, |this, _, event: &DockEvent, _, cx| {
            if matches!(event, DockEvent::LayoutChanged) {
                this.refresh_panel_sources(cx);
            }
        });
        let mut view = Self {
            owner,
            tab_id,
            area,
            panels,
            source_root: snapshot.root,
            source_active: snapshot.active,
            signatures,
            _dock_sub: dock_sub,
        };
        view.refresh_panel_sources(cx);
        view
    }

    pub(crate) fn sync(
        &mut self,
        snapshot: PaneDockSnapshot,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let live: std::collections::HashSet<&str> = snapshot
            .seeds
            .iter()
            .map(|seed| seed.pane_id.as_str())
            .collect();
        self.panels
            .retain(|pane_id, _| live.contains(pane_id.as_str()));
        for seed in snapshot.seeds {
            if self.panels.contains_key(&seed.pane_id) {
                continue;
            }
            let pane_id = seed.pane_id.clone();
            let panel =
                cx.new(|cx| DockPanePanel::new(self.owner.clone(), self.tab_id.clone(), seed, cx));
            self.panels.insert(pane_id, panel);
        }

        if snapshot.root != self.source_root {
            let layout = build_layout(snapshot.root.as_ref(), &self.panels, cx);
            self.area
                .update(cx, |area, cx| area.set_center(layout, window, cx));
            self.refresh_panel_sources(cx);
            self.source_root = snapshot.root;
            self.source_active = snapshot.active;
            self.signatures = panel_signatures(&self.panels, cx);
            return;
        }

        if snapshot.active != self.source_active
            && let Some(panel) = snapshot
                .active
                .as_ref()
                .and_then(|pane_id| self.panels.get(pane_id))
        {
            let panel_id = gpui_kit::component::dock::PanelId::from(panel.entity_id());
            self.area.update(cx, |area, cx| {
                area.select_panel(panel_id, window, cx);
            });
            self.source_active = snapshot.active;
        }

        let signatures = panel_signatures(&self.panels, cx);
        if signatures != self.signatures {
            self.signatures = signatures;
            self.area.update(cx, |_, cx| cx.notify());
        }
    }

    fn refresh_panel_sources(&mut self, cx: &mut Context<Self>) {
        let sources = {
            let Some(tree) = self.area.read(cx).layout(DockPlacement::Center) else {
                return;
            };
            let mut sources = HashMap::new();
            tree.root().walk(&mut |node| {
                let PaneRef::Tabs { panels, .. } = node.kind() else {
                    return;
                };
                for panel in panels {
                    sources.insert(*panel, node.id());
                }
            });
            sources
        };
        for panel in self.panels.values() {
            let Some(source) = sources.get(&PanelId::from(panel.entity_id())) else {
                continue;
            };
            panel.update(cx, |panel, cx| {
                if panel.source != Some(*source) {
                    panel.source = Some(*source);
                    cx.notify();
                }
            });
        }
    }
}

impl Render for PaneDockLab {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div().size_full().child(self.area.clone())
    }
}

fn panel_signatures(
    panels: &HashMap<String, Entity<DockPanePanel>>,
    cx: &App,
) -> HashMap<String, (SharedString, bool)> {
    panels
        .iter()
        .map(|(pane_id, panel)| {
            let panel = panel.read(cx);
            (
                pane_id.clone(),
                (panel.display_title(cx), panel.content.dirty(cx)),
            )
        })
        .collect()
}

fn build_layout(
    root: Option<&PaneNode>,
    panels: &HashMap<String, Entity<DockPanePanel>>,
    cx: &App,
) -> DockLayout {
    let Some(root) = root else {
        return DockLayout::tabs();
    };
    build_node_layout(root, panels, cx)
}

fn build_node_layout(
    node: &PaneNode,
    panels: &HashMap<String, Entity<DockPanePanel>>,
    cx: &App,
) -> DockLayout {
    match node {
        PaneNode::Leaf { pane_id } => {
            let Some(panel) = panels.get(pane_id) else {
                return DockLayout::tabs();
            };
            DockLayout::tabs().panel_view(panel_handle(panel.clone()), cx)
        }
        PaneNode::Split {
            direction,
            ratio,
            first,
            second,
            ..
        } => {
            let first = build_node_layout(first, panels, cx);
            let second = build_node_layout(second, panels, cx);
            let total = 1_000.0;
            let first_size = px(total * ratio);
            let second_size = px(total * (1.0 - ratio));
            match direction {
                cob_layout::SplitDirection::Row => DockLayout::h_split()
                    .child(first, Some(first_size))
                    .child(second, Some(second_size)),
                cob_layout::SplitDirection::Column => DockLayout::v_split()
                    .child(first, Some(first_size))
                    .child(second, Some(second_size)),
            }
        }
    }
}
