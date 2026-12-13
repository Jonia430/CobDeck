//! Experimental Dock-backed pane area.
//!
//! The existing cob-layout tree remains the structural source and the
//! top-level tab bar still selects a tree. Inside the active tree, this view
//! projects panes into a gpui-kit `DockArea` so panel drag, split,
//! drop-indicator and zoom behavior come from the component library.

use std::{cell::Cell, collections::HashMap, rc::Rc};

use cob_layout::{PaneNode, SplitDirection};
use gpui_kit::assets::IconName;
use gpui_kit::base::Placement;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::dock::{
    AnyDrag, BasePanel, DockArea, DockAreaRenderer, DockEvent, DockLayout, DockPlacement,
    DropIndicator, DropPlaceholderBounds, InsertTarget, NodeId, PaneRef, Panel, PanelControl,
    PanelEvent, PanelHandle, PanelId, TabGroup, TabGroupContext, TabGroupRenderer, TitleStyle,
    panel_handle,
};
use gpui_kit::component::menu::{ContextMenuExt as _, DropdownMenu as _, PopupMenu, PopupMenuItem};
use gpui_kit::component::{
    ActiveTheme as _, Selectable as _, Sizable as _, h_flex,
    label::Label,
    tab::{Tab, TabBar},
    v_flex,
};
use gpui_kit::prelude::*;
use gpui_kit::{
    AnyElement, AnyView, App, Context, Div, DragMoveEvent, Empty, Entity, EventEmitter,
    FocusHandle, Focusable, IntoElement, MouseButton, MouseDownEvent, SharedString, Stateful,
    Subscription, WeakEntity, Window, div, px,
};

use crate::app::DeckApp;
use crate::diff_pane::DiffPane;
use crate::editor::EditorPane;
use crate::file_ops::FileDrag;
use crate::i18n::tr;
use crate::prefs::{Prefs, TerminalTitleButton};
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
    group: Option<WeakEntity<TabGroup>>,
    zoomed: bool,
    _observed: Option<Subscription>,
}

struct PaneDockDragGhost {
    title: SharedString,
}

#[derive(Clone)]
struct PaneDockDrag {
    panel: PanelId,
    preferred_placement: Rc<Cell<Option<Placement>>>,
}

#[derive(Clone)]
struct PaneMenuActions {
    owner: WeakEntity<DeckApp>,
    group: Option<WeakEntity<TabGroup>>,
    tab_id: String,
    pane_id: String,
    title: SharedString,
    show_line_timestamps: bool,
}

impl PaneMenuActions {
    fn new(panel: &DockPanePanel, cx: &App) -> Self {
        Self {
            owner: panel.owner.clone(),
            group: panel.group.clone(),
            tab_id: panel.tab_id.clone(),
            pane_id: panel.pane_id.clone(),
            title: panel.display_title(cx),
            show_line_timestamps: panel
                .content
                .terminal()
                .is_some_and(|terminal| terminal.read(cx).line_timestamps()),
        }
    }

    fn populate(
        &self,
        menu: PopupMenu,
        include_zoom: bool,
        _window: &mut Window,
        _: &mut App,
    ) -> PopupMenu {
        let menu = menu
            .item(
                PopupMenuItem::new(tr("重命名"))
                    .icon(IconName::Pencil)
                    .on_click({
                        let owner = self.owner.clone();
                        let tab_id = self.tab_id.clone();
                        let pane_id = self.pane_id.clone();
                        let title = self.title.clone();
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
                    .checked(self.show_line_timestamps)
                    .on_click({
                        let owner = self.owner.clone();
                        let pane_id = self.pane_id.clone();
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
                        let owner = self.owner.clone();
                        let tab_id = self.tab_id.clone();
                        let pane_id = self.pane_id.clone();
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
                        let owner = self.owner.clone();
                        let tab_id = self.tab_id.clone();
                        let pane_id = self.pane_id.clone();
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
                PopupMenuItem::new(tr("打开工作区"))
                    .icon(IconName::FolderOpen)
                    .on_click({
                        let owner = self.owner.clone();
                        let pane_id = self.pane_id.clone();
                        move |_, window, cx| {
                            let _ = owner.update(cx, |app, cx| {
                                app.dock_pane_open_workspace(&pane_id, window, cx);
                            });
                        }
                    }),
            );

        let menu = if include_zoom {
            menu.item(
                PopupMenuItem::new(tr("切换窗格缩放"))
                    .icon(IconName::Maximize2)
                    .on_click({
                        let group = self.group.clone();
                        move |_, window, cx| {
                            if let Some(group) = group.as_ref() {
                                let _ = group.update(cx, |group, cx| {
                                    group.toggle_zoom(window, cx);
                                });
                            }
                        }
                    }),
            )
        } else {
            menu
        };

        menu.item(PopupMenuItem::separator()).item(
            PopupMenuItem::new(tr("关闭窗格"))
                .icon(IconName::Close)
                .on_click({
                    let owner = self.owner.clone();
                    let pane_id = self.pane_id.clone();
                    move |_, window, cx| {
                        let _ = owner.update(cx, |app, cx| {
                            app.dock_pane_close(&pane_id, window, cx);
                        });
                    }
                }),
        )
    }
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

struct CobDeckDockRenderer;

impl DockAreaRenderer for CobDeckDockRenderer {
    fn frame(&self, _: &mut Window, _: &mut App) -> Stateful<Div> {
        div()
            .id("cobdeck-pane-dock")
            .flex()
            .flex_col()
            .size_full()
            .overflow_hidden()
    }

    fn tab_group_renderer(&self) -> Rc<dyn TabGroupRenderer> {
        Rc::new(CobDeckTabGroupRenderer {
            preferred_placement: Rc::new(Cell::new(None)),
        })
    }
}

struct CobDeckTabGroupRenderer {
    preferred_placement: Rc<Cell<Option<Placement>>>,
}

impl TabGroupRenderer for CobDeckTabGroupRenderer {
    fn frame(&self, _: &TabGroupContext, _: &mut Window, _: &mut App) -> Stateful<Div> {
        div()
            .id("cobdeck-pane-group")
            .flex()
            .flex_col()
            .size_full()
            .min_h_0()
            .overflow_hidden()
    }

    fn content_frame(&self, _: &TabGroupContext, _: &mut Window, _: &mut App) -> Stateful<Div> {
        let preferred_placement = self.preferred_placement.clone();
        div()
            .id("cobdeck-pane-group-content")
            .relative()
            .flex_1()
            .min_h_0()
            .min_w_0()
            .overflow_hidden()
            .on_drag_move(move |event: &DragMoveEvent<AnyDrag>, _, cx| {
                if !event.bounds.contains(&event.event.position) {
                    preferred_placement.set(None);
                    return;
                }
                let Some(drag) = event.drag(cx).value().downcast_ref::<PaneDockDrag>() else {
                    return;
                };
                let placement = preferred_split_placement(event.bounds, event.event.position);
                drag.preferred_placement.set(Some(placement));
                preferred_placement.set(Some(placement));
            })
    }

    fn render_tab_bar(
        &self,
        group: &TabGroupContext,
        window: &mut Window,
        cx: &mut App,
    ) -> AnyElement {
        let visible = group
            .panels()
            .iter()
            .enumerate()
            .filter(|(_, panel)| panel.visible(cx))
            .map(|(index, _)| index)
            .collect::<Vec<_>>();
        let Some(active_index) = visible
            .iter()
            .copied()
            .find(|index| *index == group.active_ix())
            .or_else(|| visible.first().copied())
        else {
            return Empty.into_any_element();
        };
        if visible.len() == 1
            && PanelHandle::of(&group.panels()[active_index])
                .is_some_and(|handle| !handle.title_bar(cx))
        {
            return Empty.into_any_element();
        }
        let active_handle = PanelHandle::of(&group.panels()[active_index]).cloned();
        let active_entity = active_handle.as_ref().and_then(|handle| {
            handle
                .panel()
                .as_any()
                .downcast_ref::<Entity<DockPanePanel>>()
                .cloned()
        });
        let buttons = active_handle
            .as_ref()
            .and_then(|handle| handle.toolbar_buttons(window, cx))
            .unwrap_or_default();
        let menu_handle = active_handle.clone();
        let menu_button = Button::new("cobdeck-pane-menu")
            .icon(IconName::Ellipsis)
            .tooltip(tr("更多"))
            .ghost()
            .xsmall()
            .tab_stop(false)
            .dropdown_menu(move |menu, window, cx| {
                if let Some(handle) = menu_handle.as_ref() {
                    handle.dropdown_menu(menu, window, cx)
                } else {
                    menu
                }
            });

        let active_visible_index = visible
            .iter()
            .position(|index| *index == active_index)
            .unwrap_or(0);
        let single_visible = visible.len() == 1;
        let tabs = visible
            .into_iter()
            .filter_map(|index| {
                let panel = &group.panels()[index];
                let handle = PanelHandle::of(panel)?;
                let title = handle.title(window, cx);
                let tab = Tab::new()
                    .selected(index == active_index)
                    .when(single_visible, |tab| tab.flex_1())
                    .child(title)
                    .on_click({
                        let group = group.clone();
                        move |_, window, cx| {
                            group.select_tab(index, window, cx);
                        }
                    });
                Some(tab)
            })
            .collect::<Vec<_>>();
        let blank_menu = active_handle.clone();
        let blank_rename = active_entity;
        let blank_space = div()
            .flex_1()
            .on_mouse_down(
                MouseButton::Left,
                move |event: &MouseDownEvent, window, cx| {
                    if event.click_count < 2 {
                        return;
                    }
                    let Some(panel) = blank_rename.as_ref() else {
                        return;
                    };
                    panel.update(cx, |panel, cx| {
                        let owner = panel.owner.clone();
                        let tab_id = panel.tab_id.clone();
                        let pane_id = panel.pane_id.clone();
                        let title = panel.display_title(cx);
                        let _ = owner.update(cx, |app, cx| {
                            app.dock_pane_rename(&tab_id, &pane_id, &title, window, cx);
                        });
                    });
                },
            )
            .context_menu(move |menu, window, cx| {
                if let Some(handle) = blank_menu.as_ref() {
                    handle.dropdown_menu(menu, window, cx)
                } else {
                    menu
                }
            });

        h_flex()
            .id("cobdeck-pane-title-bar")
            .h(px(27.0))
            .flex_shrink_0()
            .items_center()
            .bg(cx.theme().tab_bar)
            .border_b_1()
            .border_color(cx.theme().border)
            .child(
                TabBar::new(SharedString::from(format!(
                    "cobdeck-pane-tabs-{}",
                    group.node().as_u64()
                )))
                .underline()
                .h_full()
                .flex_1()
                .min_w_0()
                .selected_index(active_visible_index)
                .children(tabs)
                .last_empty_space(blank_space)
                .suffix(
                    h_flex()
                        .flex_shrink_0()
                        .gap_1()
                        .children(
                            buttons
                                .into_iter()
                                .map(|button| button.ghost().xsmall().tab_stop(false)),
                        )
                        .child(menu_button),
                ),
            )
            .into_any_element()
    }

    fn render_active_panel(
        &self,
        panel: AnyView,
        _: &TabGroupContext,
        _: &mut Window,
        _: &mut App,
    ) -> AnyElement {
        div().size_full().child(panel).into_any_element()
    }

    fn render_drop_indicator(
        &self,
        indicator: DropIndicator,
        _: &mut Window,
        cx: &mut App,
    ) -> Option<AnyElement> {
        let bounds = match indicator.placement() {
            Some(_) => indicator.to(),
            None => DropPlaceholderBounds::for_placement(
                indicator.bounds(),
                Some(self.preferred_placement.get().unwrap_or(Placement::Right)),
            ),
        };
        Some(
            div()
                .absolute()
                .left(bounds.origin().x)
                .top(bounds.origin().y)
                .w(bounds.size().width)
                .h(bounds.size().height)
                .rounded(cx.theme().radius_lg)
                .border_1()
                .border_color(cx.theme().primary)
                .bg(cx.theme().primary.opacity(0.16))
                .into_any_element(),
        )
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
            group: None,
            zoomed: false,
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

    fn set_zoomed(&mut self, zoomed: bool, _: &mut Window, cx: &mut Context<Self>) {
        self.zoomed = zoomed;
        cx.notify();
    }

    fn on_added_to(&mut self, group: WeakEntity<TabGroup>, _: &mut Window, _: &mut Context<Self>) {
        self.group = Some(group);
    }
}

impl Panel for DockPanePanel {
    fn tab_name(&self, cx: &App) -> Option<SharedString> {
        Some(self.display_title(cx))
    }

    fn title(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let title = self.display_title(cx);
        let menu_actions = PaneMenuActions::new(self, cx);
        let click_actions = menu_actions.clone();
        let drag_title = title.clone();
        let drag = self.source.map(|_| {
            AnyDrag::new(PaneDockDrag {
                panel: PanelId::from(cx.entity().entity_id()),
                preferred_placement: Rc::new(Cell::new(None)),
            })
        });
        div()
            .w_full()
            .pl(px(5.0))
            .id(SharedString::from(format!(
                "dock-pane-title-{}",
                self.pane_id
            )))
            .child(Label::new(title).text_xs())
            .when_some(drag, move |this, drag| {
                this.on_drag(drag, move |_, _, _, cx| {
                    cx.stop_propagation();
                    cx.new(|_| PaneDockDragGhost {
                        title: drag_title.clone(),
                    })
                })
            })
            .on_mouse_down(
                MouseButton::Left,
                move |event: &MouseDownEvent, window, cx| {
                    if event.click_count < 2 {
                        return;
                    }
                    cx.stop_propagation();
                    let owner = click_actions.owner.clone();
                    let tab_id = click_actions.tab_id.clone();
                    let pane_id = click_actions.pane_id.clone();
                    let title = click_actions.title.clone();
                    let _ = owner.update(cx, |app, cx| {
                        app.dock_pane_rename(&tab_id, &pane_id, &title, window, cx);
                    });
                },
            )
            .context_menu(move |menu, window, cx| menu_actions.populate(menu, true, window, cx))
    }
    fn title_style(&self, cx: &App) -> Option<TitleStyle> {
        Some(TitleStyle {
            background: cx.theme().tab_bar,
            foreground: cx.theme().foreground,
        })
    }

    fn title_bar(&self, _: &App) -> bool {
        self.content.terminal().is_some()
    }

    fn title_suffix(&mut self, _: &mut Window, cx: &mut Context<Self>) -> Option<impl IntoElement> {
        self.content
            .dirty(cx)
            .then(|| Label::new("●").text_xs().text_color(cx.theme().warning))
    }

    fn toolbar_buttons(&mut self, _: &mut Window, cx: &mut Context<Self>) -> Option<Vec<Button>> {
        let configured = cx.global::<Prefs>().terminal_title_buttons.clone();
        let owner = self.owner.clone();
        let tab_id = self.tab_id.clone();
        let pane_id = self.pane_id.clone();
        let is_terminal = self.content.terminal().is_some();
        let mut buttons = Vec::new();

        for button in configured {
            match button {
                TerminalTitleButton::Zoom => {
                    let group = self.group.clone();
                    buttons.push(
                        Button::new(SharedString::from(format!(
                            "terminal-title-zoom-{}",
                            self.pane_id
                        )))
                        .icon(if self.zoomed {
                            IconName::Minimize2
                        } else {
                            IconName::Maximize2
                        })
                        .tooltip(if self.zoomed {
                            tr("还原窗格")
                        } else {
                            tr("最大化窗格")
                        })
                        .ghost()
                        .xsmall()
                        .tab_stop(false)
                        .on_click(move |_, window, cx| {
                            cx.stop_propagation();
                            if let Some(group) = group.as_ref() {
                                let _ = group.update(cx, |group, cx| {
                                    group.toggle_zoom(window, cx);
                                });
                            }
                        }),
                    );
                }
                TerminalTitleButton::LineTimestamps if is_terminal => {
                    let owner = owner.clone();
                    let pane_id = pane_id.clone();
                    buttons.push(
                        Button::new(SharedString::from(format!(
                            "terminal-title-timestamps-{pane_id}"
                        )))
                        .icon(IconName::Clock)
                        .tooltip(tr("切换行时间"))
                        .ghost()
                        .xsmall()
                        .tab_stop(false)
                        .on_click(move |_, _, cx| {
                            cx.stop_propagation();
                            let _ = owner.update(cx, |app, cx| {
                                app.dock_pane_toggle_timestamps(&pane_id, cx);
                            });
                        }),
                    );
                }
                TerminalTitleButton::SplitRight => {
                    let owner = owner.clone();
                    let tab_id = tab_id.clone();
                    let pane_id = pane_id.clone();
                    buttons.push(
                        Button::new(SharedString::from(format!(
                            "terminal-title-split-right-{pane_id}"
                        )))
                        .icon(IconName::Columns2)
                        .tooltip(tr("向右分屏"))
                        .ghost()
                        .xsmall()
                        .tab_stop(false)
                        .on_click(move |_, window, cx| {
                            cx.stop_propagation();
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
                        }),
                    );
                }
                TerminalTitleButton::SplitDown => {
                    let owner = owner.clone();
                    let tab_id = tab_id.clone();
                    let pane_id = pane_id.clone();
                    buttons.push(
                        Button::new(SharedString::from(format!(
                            "terminal-title-split-down-{pane_id}"
                        )))
                        .icon(IconName::Rows2)
                        .tooltip(tr("向下分屏"))
                        .ghost()
                        .xsmall()
                        .tab_stop(false)
                        .on_click(move |_, window, cx| {
                            cx.stop_propagation();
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
                        }),
                    );
                }
                TerminalTitleButton::OpenWorkspace if is_terminal => {
                    let owner = owner.clone();
                    let pane_id = pane_id.clone();
                    buttons.push(
                        Button::new(SharedString::from(format!(
                            "terminal-title-workspace-{pane_id}"
                        )))
                        .icon(IconName::FolderOpen)
                        .tooltip(tr("打开工作区"))
                        .ghost()
                        .xsmall()
                        .tab_stop(false)
                        .on_click(move |_, window, cx| {
                            cx.stop_propagation();
                            let _ = owner.update(cx, |app, cx| {
                                app.dock_pane_open_workspace(&pane_id, window, cx);
                            });
                        }),
                    );
                }
                TerminalTitleButton::Close => {
                    let owner = owner.clone();
                    let pane_id = pane_id.clone();
                    buttons.push(
                        Button::new(SharedString::from(format!(
                            "terminal-title-close-{pane_id}"
                        )))
                        .icon(IconName::Close)
                        .tooltip(tr("关闭窗格"))
                        .ghost()
                        .xsmall()
                        .tab_stop(false)
                        .on_click(move |_, window, cx| {
                            cx.stop_propagation();
                            let _ = owner.update(cx, |app, cx| {
                                app.dock_pane_close(&pane_id, window, cx);
                            });
                        }),
                    );
                }
                TerminalTitleButton::LineTimestamps | TerminalTitleButton::OpenWorkspace => {}
            }
        }

        Some(buttons)
    }

    fn dropdown_menu(
        &mut self,
        menu: PopupMenu,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> PopupMenu {
        PaneMenuActions::new(self, cx).populate(menu, true, window, cx)
    }

    fn zoom_control(&self, _: &App) -> Option<PanelControl> {
        None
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
        let area = cx.new(|cx| {
            DockArea::new(key, Some(1), window, cx).with_renderer(Rc::new(CobDeckDockRenderer))
        });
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
        let dock_sub =
            cx.subscribe_in(
                &area,
                window,
                |this, _, event: &DockEvent, window, cx| match event {
                    DockEvent::LayoutChanged => this.refresh_panel_sources(cx),
                    DockEvent::DragDrop { item, target } => {
                        let Some(drag) = item.value().downcast_ref::<PaneDockDrag>() else {
                            return;
                        };
                        let Some(placement) = target
                            .placement()
                            .or_else(|| drag.preferred_placement.get())
                        else {
                            return;
                        };
                        let panel = drag.panel;
                        let target_node = target.node();
                        let area = this.area.clone();
                        window.defer(cx, move |window, cx| {
                            area.update(cx, |area, cx| {
                                area.move_panel(
                                    panel,
                                    InsertTarget::Split {
                                        node: target_node,
                                        placement,
                                        size: None,
                                    },
                                    window,
                                    cx,
                                );
                            });
                        });
                    }
                },
            );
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

fn preferred_split_placement(
    bounds: gpui_kit::Bounds<gpui_kit::Pixels>,
    position: gpui_kit::Point<gpui_kit::Pixels>,
) -> Placement {
    let half_width = bounds.size.width * 0.5;
    let half_height = bounds.size.height * 0.5;
    let dx = (position.x - (bounds.left() + half_width)).abs();
    let dy = (position.y - (bounds.top() + half_height)).abs();

    if dx >= dy {
        if position.x < bounds.left() + half_width {
            Placement::Left
        } else {
            Placement::Right
        }
    } else if position.y < bounds.top() + half_height {
        Placement::Top
    } else {
        Placement::Bottom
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
