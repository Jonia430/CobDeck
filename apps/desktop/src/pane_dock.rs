//! Experimental Dock-backed pane area.
//!
//! The existing cob-layout tree remains the structural source and the
//! top-level tab bar still selects a tree. Inside the active tree, this view
//! projects panes into a gpui-kit `DockArea` so panel drag, split,
//! drop-indicator and zoom behavior come from the component library. Native
//! Dock edits are projected back into `cob-layout` so later commands split the
//! pane at its live position rather than in the pre-drag tree.

use std::{
    cell::{Cell, RefCell},
    collections::HashMap,
    rc::Rc,
    time::Duration,
};

use cob_layout::{PaneNode, SplitDirection};
use gpui_kit::assets::IconName;
use gpui_kit::base::{ElementExt as _, Placement};
use gpui_kit::component::animation::{EffectTransition, cubic_bezier};
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::dock::{
    AnyDrag, BasePanel, DockArea, DockAreaRenderer, DockEvent, DockLayout, DockPlacement,
    DropIndicator, DropPlaceholderBounds, InsertTarget, NodeId, PaneRef, Panel, PanelControl,
    PanelEvent, PanelHandle, PanelId, TabGroupContext, TabGroupRenderer, TitleStyle, panel_handle,
};
use gpui_kit::component::menu::{ContextMenuExt as _, DropdownMenu as _, PopupMenu, PopupMenuItem};
use gpui_kit::component::{
    ActiveTheme as _, Selectable as _, Sizable as _, h_flex,
    label::Label,
    tab::{Tab, TabBar},
    tooltip::Tooltip,
    v_flex,
};
use gpui_kit::prelude::*;
use gpui_kit::{
    AnyElement, AnyView, App, Bounds, Context, Div, DragMoveEvent, Empty, Entity, EventEmitter,
    FocusHandle, Focusable, IntoElement, KeyDownEvent, MouseButton, MouseDownEvent, Pixels, Point,
    SharedString, Stateful, Subscription, WeakEntity, Window, div, px,
};

use crate::app::DeckApp;
use crate::diff_pane::DiffPane;
use crate::editor::EditorPane;
use crate::file_ops::FileDrag;
use crate::i18n::tr;
use crate::prefs::{Prefs, TerminalTitleButton};
use crate::terminal_pane::TerminalPane;
use crate::ui::chrome::title_button_tooltip;

#[derive(Clone)]
pub(crate) enum PaneDockContent {
    Terminal(Entity<TerminalPane>),
    Chat(Entity<crate::chat_pane::ChatPane>),
    Editor(Entity<EditorPane>),
    Diff(Entity<DiffPane>),
    DeferredTerminal {
        title: SharedString,
        remote_available: bool,
    },
    Missing(SharedString),
}

impl PaneDockContent {
    fn same_entity(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::Terminal(left), Self::Terminal(right)) => left == right,
            (Self::Chat(left), Self::Chat(right)) => left == right,
            (Self::Editor(left), Self::Editor(right)) => left == right,
            (Self::Diff(left), Self::Diff(right)) => left == right,
            (
                Self::DeferredTerminal {
                    title: left_title,
                    remote_available: left_available,
                },
                Self::DeferredTerminal {
                    title: right_title,
                    remote_available: right_available,
                },
            ) => left_title == right_title && left_available == right_available,
            (Self::Missing(left), Self::Missing(right)) => left == right,
            _ => false,
        }
    }

    #[cfg(test)]
    fn deferred_title(&self) -> Option<SharedString> {
        match self {
            Self::DeferredTerminal { title, .. } => Some(title.clone()),
            _ => None,
        }
    }

    fn title(&self, _fallback: &SharedString, cx: &App) -> SharedString {
        match self {
            Self::Terminal(pane) => pane.read(cx).title(),
            Self::Chat(pane) => pane.read(cx).title(),
            Self::Editor(pane) => pane.read(cx).title(),
            Self::Diff(pane) => pane.read(cx).title(),
            Self::DeferredTerminal { title, .. } => title.clone(),
            Self::Missing(title) => title.clone(),
        }
    }

    fn dirty(&self, cx: &App) -> bool {
        match self {
            Self::Editor(pane) => pane.read(cx).is_dirty(),
            Self::Diff(pane) => pane
                .read(cx)
                .editor()
                .is_some_and(|editor| editor.read(cx).is_dirty()),
            _ => false,
        }
    }

    fn terminal(&self) -> Option<&Entity<TerminalPane>> {
        match self {
            Self::Terminal(pane) => Some(pane),
            _ => None,
        }
    }

    /// Deferred terminals are remote shells that have not been restored yet;
    /// they still belong to the terminal pane chrome so the user can close
    /// them without first opening a connection.
    fn has_title_bar(&self) -> bool {
        matches!(self, Self::Terminal(_) | Self::DeferredTerminal { .. })
    }

    fn is_deferred_terminal(&self) -> bool {
        matches!(self, Self::DeferredTerminal { .. })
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
    /// The layout-owned zoom target. The Dock mirrors this state; it never
    /// keeps an independent zoom that keyboard shortcuts cannot see.
    pub zoomed: Option<String>,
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
    zoomed: bool,
    _observed: Option<Subscription>,
}

pub(crate) struct PaneDockDragGhost {
    title: SharedString,
    cursor_offset: Point<Pixels>,
}

#[derive(Clone)]
struct PaneDockDrag {
    panel: PanelId,
    pane_id: String,
    preferred_placement: Rc<Cell<Option<Placement>>>,
}

/// The CobDeck pane id carried by an active Dock drag, or `None` when another
/// kind of host drag is in flight.
pub(crate) fn dragged_pane_id(drag: &AnyDrag) -> Option<&str> {
    drag.value()
        .downcast_ref::<PaneDockDrag>()
        .map(|drag| drag.pane_id.as_str())
}

/// Header controls supplied by the hosting Dock panel so editor, diff and chat
/// headers offer the same maximized/close actions as terminal title bars.
#[derive(Clone)]
pub(crate) struct PaneHeaderControls {
    owner: WeakEntity<DeckApp>,
    tab_id: String,
    pane_id: String,
}

impl PaneHeaderControls {
    fn new(owner: WeakEntity<DeckApp>, tab_id: &str, pane_id: &str) -> Self {
        Self {
            owner,
            tab_id: tab_id.to_string(),
            pane_id: pane_id.to_string(),
        }
    }

    /// Build the shared title-bar zoom button for this pane.
    pub(crate) fn zoom_button(&self, id_prefix: &str, zoomed: bool, cx: &App) -> Button {
        let shortcut = cx
            .global::<Prefs>()
            .shortcuts
            .get("toggle_pane_zoom")
            .cloned();
        let owner = self.owner.clone();
        let tab_id = self.tab_id.clone();
        let pane_id = self.pane_id.clone();
        Button::new(SharedString::from(format!("{id_prefix}-{}", self.pane_id)))
            .icon(if zoomed {
                IconName::Minimize2
            } else {
                IconName::Maximize2
            })
            .tooltip(title_button_tooltip(
                if zoomed {
                    tr("还原窗格")
                } else {
                    tr("最大化窗格")
                },
                shortcut.as_deref(),
            ))
            .ghost()
            .xsmall()
            .tab_stop(false)
            .on_click(move |_, _, cx| {
                cx.stop_propagation();
                let _ = owner.update(cx, |app, cx| {
                    app.dock_pane_toggle_zoom(&tab_id, &pane_id, cx);
                });
            })
    }

    /// Build the shared top-right close button for this pane.
    pub(crate) fn close_button(&self, id_prefix: &str, cx: &App) -> Button {
        let shortcut = cx.global::<Prefs>().shortcuts.get("close_pane").cloned();
        let owner = self.owner.clone();
        let pane_id = self.pane_id.clone();
        Button::new(SharedString::from(format!("{id_prefix}-{}", self.pane_id)))
            .icon(IconName::Close)
            .tooltip(title_button_tooltip(tr("关闭窗格"), shortcut.as_deref()))
            .ghost()
            .xsmall()
            .tab_stop(false)
            .on_click(move |_, window, cx| {
                cx.stop_propagation();
                let _ = owner.update(cx, |app, cx| {
                    app.dock_pane_close(&pane_id, window, cx);
                });
            })
    }
}

/// Drag source for panes that draw their own header instead of using the
/// Dock's title bar (editor and diff panes).
#[derive(Clone)]
pub(crate) struct PaneDragSource {
    panel: PanelId,
    pane_id: String,
}

impl PaneDragSource {
    fn for_panel(panel: PanelId, pane_id: String) -> Self {
        Self { panel, pane_id }
    }

    fn drag_payload(&self) -> AnyDrag {
        AnyDrag::new(PaneDockDrag {
            panel: self.panel,
            pane_id: self.pane_id.clone(),
            preferred_placement: Rc::new(Cell::new(None)),
        })
    }

    pub(crate) fn ghost(
        &self,
        title: SharedString,
        cursor_offset: Point<Pixels>,
        cx: &mut App,
    ) -> Entity<PaneDockDragGhost> {
        cx.new(|_| PaneDockDragGhost {
            title,
            cursor_offset,
        })
    }
}

/// Attach the shared pane drag to a pane's own header area when the pane is
/// hosted by the Dock.
pub(crate) fn attach_pane_drag(
    element: Stateful<Div>,
    source: Option<PaneDragSource>,
    title: SharedString,
) -> Stateful<Div> {
    match source {
        Some(source) => {
            let ghost = source.clone();
            element.on_drag(source.drag_payload(), move |_, cursor_offset, _, cx| {
                cx.stop_propagation();
                ghost.ghost(title.clone(), cursor_offset, cx)
            })
        }
        None => element,
    }
}

#[derive(Clone)]
struct PaneMenuActions {
    owner: WeakEntity<DeckApp>,
    tab_id: String,
    pane_id: String,
    title: SharedString,
    show_line_timestamps: bool,
    deferred: bool,
}

impl PaneMenuActions {
    fn new(panel: &DockPanePanel, cx: &App) -> Self {
        Self {
            owner: panel.owner.clone(),
            tab_id: panel.tab_id.clone(),
            pane_id: panel.pane_id.clone(),
            title: panel.display_title(cx),
            show_line_timestamps: panel
                .content
                .terminal()
                .is_some_and(|terminal| terminal.read(cx).line_timestamps()),
            deferred: panel.content.is_deferred_terminal(),
        }
    }

    fn populate(
        &self,
        menu: PopupMenu,
        include_zoom: bool,
        _window: &mut Window,
        _: &mut App,
    ) -> PopupMenu {
        let mut menu = menu.item(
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
        );
        if !self.deferred {
            menu = menu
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
        }

        let menu = if include_zoom {
            menu.item(
                PopupMenuItem::new(tr("切换窗格缩放"))
                    .icon(IconName::Maximize2)
                    .on_click({
                        let owner = self.owner.clone();
                        let tab_id = self.tab_id.clone();
                        let pane_id = self.pane_id.clone();
                        move |_, _, cx| {
                            let _ = owner.update(cx, |app, cx| {
                                app.dock_pane_toggle_zoom(&tab_id, &pane_id, cx);
                            });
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
        // GPUI anchors drag previews at `mouse - cursor_offset`. Cancel that
        // offset here so the ghost tracks the pointer instead of the title
        // bar's left edge.
        div()
            .pl(self.cursor_offset.x)
            .pt(self.cursor_offset.y)
            .child(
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
                    .text_color(cx.theme().foreground)
                    .child(self.title.clone()),
            )
    }
}

struct CobDeckDockRenderer {
    shared: PaneGroupShared,
}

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
            shared: self.shared.clone(),
        })
    }
}

/// Duration of the pane maximize/restore geometry transition, close to the
/// tool dock's collapse timing.
const PANE_ZOOM_TRANSITION_DURATION: Duration = Duration::from_millis(220);

/// State shared between a [`PaneDockLab`] and the group renderers it creates.
///
/// The zoom overlay draws the maximized pane itself, so the in-place group has
/// to know it is presented elsewhere and leave the panel view to the overlay.
#[derive(Clone, Default)]
struct PaneGroupShared {
    presented: Rc<RefCell<Option<String>>>,
    pane_bounds: Rc<RefCell<HashMap<String, Bounds<Pixels>>>>,
    contexts: Rc<RefCell<HashMap<String, TabGroupContext>>>,
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct ZoomRect {
    left: f32,
    top: f32,
    width: f32,
    height: f32,
}

#[derive(Clone)]
struct PaneZoomOverlay {
    pane_id: String,
    /// Animation id component; every enter/exit gets a new one so the
    /// transition restarts from its own `from` rect.
    seq: u64,
    from: ZoomRect,
    to: ZoomRect,
    exiting: bool,
}

struct CobDeckTabGroupRenderer {
    preferred_placement: Rc<Cell<Option<Placement>>>,
    shared: PaneGroupShared,
}

fn group_active_pane_id(group: &TabGroupContext, cx: &App) -> Option<String> {
    let panel = group.active_panel()?;
    let handle = PanelHandle::of(panel)?;
    let panel = handle.panel();
    let entity = panel.as_any().downcast_ref::<Entity<DockPanePanel>>()?;
    Some(entity.read(cx).pane_id.clone())
}

fn pane_group_is_overlaid(shared: &PaneGroupShared, group: &TabGroupContext, cx: &App) -> bool {
    group_active_pane_id(group, cx)
        .is_some_and(|pane_id| shared.presented.borrow().as_deref() == Some(pane_id.as_str()))
}

impl TabGroupRenderer for CobDeckTabGroupRenderer {
    fn frame(&self, group: &TabGroupContext, _: &mut Window, cx: &mut App) -> Stateful<Div> {
        let base = div()
            .id("cobdeck-pane-group")
            .flex()
            .flex_col()
            .size_full()
            .min_h_0()
            .overflow_hidden();
        let Some(pane_id) = group_active_pane_id(group, cx) else {
            return base;
        };
        self.shared
            .contexts
            .borrow_mut()
            .insert(pane_id.clone(), group.clone());
        let shared = self.shared.clone();
        base.on_prepaint(move |bounds, _, _| {
            shared
                .pane_bounds
                .borrow_mut()
                .insert(pane_id.clone(), bounds);
        })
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
        if pane_group_is_overlaid(&self.shared, group, cx) {
            return Empty.into_any_element();
        }
        pane_group_title_bar(group, window, cx)
    }

    fn render_active_panel(
        &self,
        panel: AnyView,
        group: &TabGroupContext,
        _: &mut Window,
        cx: &mut App,
    ) -> AnyElement {
        if pane_group_is_overlaid(&self.shared, group, cx) {
            return Empty.into_any_element();
        }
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
        Some(crate::ui::drop_highlight::drop_highlight(
            bounds.origin().x.as_f32(),
            bounds.origin().y.as_f32(),
            bounds.size().width.as_f32(),
            bounds.size().height.as_f32(),
            cx,
        ))
    }
}

/// The shell's title bar for one Dock group. Shared by the in-place group and
/// the zoom overlay, which draws the same chrome around the maximized pane.
fn pane_group_title_bar(group: &TabGroupContext, window: &mut Window, cx: &mut App) -> AnyElement {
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
    // A TabBar scrolls even a single tab. Use its actual viewport after
    // the optional toolbar buttons, so a title can ellipsize in a split.
    let scroll =
        window.use_keyed_state(("pane-title-scroll", group.node().as_u64()), cx, |_, _| {
            gpui_kit::ScrollHandle::new()
        });
    let scroll = scroll.read(cx).clone();
    let available = scroll.bounds().size.width;
    let tabs = visible
        .into_iter()
        .filter_map(|index| {
            let panel = &group.panels()[index];
            let handle = PanelHandle::of(panel)?;
            let title = handle.title(window, cx);
            let tab = Tab::new()
                .selected(index == active_index)
                .when(single_visible, |tab| tab.flex_1().min_w_0().max_w_full())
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
        .h(px(32.0))
        .flex_shrink_0()
        .items_center()
        .bg(cx.theme().background)
        .border_b_1()
        .border_color(cx.theme().border.opacity(0.65))
        .child(
            TabBar::new(SharedString::from(format!(
                "cobdeck-pane-tabs-{}",
                group.node().as_u64()
            )))
            .underline()
            .track_scroll(&scroll)
            .when(single_visible && available > px(0.0), |bar| {
                bar.max_width(available)
            })
            .h_full()
            .flex_1()
            .min_w_0()
            .selected_index(active_visible_index)
            .children(tabs)
            .last_empty_space(blank_space)
            .suffix(
                h_flex()
                    .flex_shrink_0()
                    .gap(px(3.0))
                    .pr(px(4.0))
                    .children(buttons.into_iter().map(|button| {
                        button
                            .ghost()
                            .xsmall()
                            .tab_stop(false)
                            .text_color(cx.theme().muted_foreground)
                    }))
                    .child(menu_button),
            ),
        )
        .into_any_element()
}

impl DockPanePanel {
    fn new(
        owner: WeakEntity<DeckApp>,
        tab_id: String,
        seed: PaneDockSeed,
        cx: &mut Context<Self>,
    ) -> Self {
        let deferred = matches!(seed.content, PaneDockContent::DeferredTerminal { .. });
        let focus_handle = cx.focus_handle().tab_stop(deferred);
        let observed = match &seed.content {
            PaneDockContent::Terminal(pane) => Some(cx.observe(pane, |_, _, cx| cx.notify())),
            PaneDockContent::Chat(pane) => Some(cx.observe(pane, |_, _, cx| cx.notify())),
            PaneDockContent::Editor(pane) => Some(cx.observe(pane, |_, _, cx| cx.notify())),
            PaneDockContent::Diff(pane) => Some(cx.observe(pane, |_, _, cx| cx.notify())),
            PaneDockContent::DeferredTerminal { .. } | PaneDockContent::Missing(_) => None,
        };
        let panel = Self {
            owner,
            tab_id,
            pane_id: seed.pane_id,
            fallback_title: seed.fallback_title,
            content: seed.content,
            focus_handle,
            source: None,
            zoomed: false,
            _observed: observed,
        };
        panel.attach_pane_drag(cx);
        panel
    }

    fn update_seed(&mut self, seed: PaneDockSeed, cx: &mut Context<Self>) {
        if self.content.same_entity(&seed.content) {
            return;
        }
        self.fallback_title = seed.fallback_title;
        let deferred = matches!(seed.content, PaneDockContent::DeferredTerminal { .. });
        self.content = seed.content;
        self.focus_handle = self.focus_handle.clone().tab_stop(deferred);
        self._observed = self.content.observe(cx);
        self.attach_pane_drag(cx);
        cx.notify();
    }

    fn attach_pane_drag(&self, cx: &mut Context<Self>) {
        let source =
            PaneDragSource::for_panel(PanelId::from(cx.entity().entity_id()), self.pane_id.clone());
        let controls = PaneHeaderControls::new(self.owner.clone(), &self.tab_id, &self.pane_id);
        match &self.content {
            PaneDockContent::Chat(pane) => {
                pane.update(cx, |pane, cx| {
                    pane.drag = Some(source);
                    pane.controls = Some(controls);
                    cx.notify();
                });
            }
            PaneDockContent::Editor(pane) => {
                pane.update(cx, |pane, cx| {
                    pane.set_pane_drag(Some(source), cx);
                    pane.set_pane_controls(Some(controls), cx);
                });
            }
            PaneDockContent::Diff(pane) => {
                pane.update(cx, |pane, cx| {
                    pane.set_pane_drag(Some(source), cx);
                    pane.set_pane_controls(Some(controls), cx);
                });
            }
            PaneDockContent::Terminal(_)
            | PaneDockContent::DeferredTerminal { .. }
            | PaneDockContent::Missing(_) => {}
        }
    }

    fn display_title(&self, cx: &App) -> SharedString {
        self.content.title(&self.fallback_title, cx)
    }

    /// Mirror the shell-owned zoom presentation to this panel. Unlike the
    /// Dock's own zoom, the shell drives it directly so the overlay transition
    /// stays the single source of truth.
    fn set_zoomed_state(&mut self, zoomed: bool, cx: &mut Context<Self>) {
        self.zoomed = zoomed;
        match &self.content {
            PaneDockContent::Chat(pane) => {
                pane.update(cx, |pane,cx| {pane.zoomed=zoomed;cx.notify();});
            }
            PaneDockContent::Editor(pane) => {
                pane.update(cx, |pane, cx| pane.set_pane_zoomed(zoomed, cx));
            }
            PaneDockContent::Diff(pane) => {
                pane.update(cx, |pane, cx| pane.set_pane_zoomed(zoomed, cx));
            }
            _ => {}
        }
        cx.notify();
    }
}

fn is_deferred_activation_key(key: &str) -> bool {
    matches!(key, "enter" | "space")
}

fn deferred_action_text(remote_available: bool) -> SharedString {
    if remote_available {
        tr("点击连接").into()
    } else {
        tr("连接已断开，点击重连").into()
    }
}

/// Title-bar actions that make sense for the pane's current content. Deferred
/// terminals have no live shell yet, so only zoom and close apply; the user
/// must still be able to close a placeholder without connecting first.
fn title_button_supported(button: TerminalTitleButton, is_terminal: bool, deferred: bool) -> bool {
    match button {
        TerminalTitleButton::Zoom | TerminalTitleButton::Close => true,
        TerminalTitleButton::LineTimestamps | TerminalTitleButton::OpenWorkspace => is_terminal,
        TerminalTitleButton::SplitRight | TerminalTitleButton::SplitDown => !deferred,
    }
}

impl PaneDockContent {
    fn observe(&self, cx: &mut Context<DockPanePanel>) -> Option<Subscription> {
        match self {
            Self::Terminal(pane) => Some(cx.observe(pane, |_, _, cx| cx.notify())),
            Self::Chat(pane) => Some(cx.observe(pane, |_, _, cx| cx.notify())),
            Self::Editor(pane) => Some(cx.observe(pane, |_, _, cx| cx.notify())),
            Self::Diff(pane) => Some(cx.observe(pane, |_, _, cx| cx.notify())),
            Self::DeferredTerminal { .. } | Self::Missing(_) => None,
        }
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

    fn set_active(&mut self, active: bool, _window: &mut Window, cx: &mut Context<Self>) {
        // Every CobDeck pane owns a single-panel Dock group, so this edge
        // reports that the group became visible, not that the user focused
        // the pane. Layout owns the active pane; panel clicks and terminal
        // activation call `dock_pane_activate` or `activate_pane` themselves.
        if let Some(terminal) = self.content.terminal().cloned() {
            terminal.update(cx, |terminal, cx| terminal.set_visible(active, cx));
        }
    }

    fn set_zoomed(&mut self, zoomed: bool, _: &mut Window, cx: &mut Context<Self>) {
        self.set_zoomed_state(zoomed, cx);
    }
}

impl Panel for DockPanePanel {
    fn tab_name(&self, cx: &App) -> Option<SharedString> {
        Some(self.display_title(cx))
    }

    fn title(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let title = self.display_title(cx);
        let full_title = title.clone();
        // A dock group can be selected in every split at once. Only the
        // terminal receiving keystrokes gets the coloured marker.
        let focused = self
            .content
            .terminal()
            .is_some_and(|pane| pane.read(cx).focus_handle(cx).is_focused(window));
        let menu_actions = PaneMenuActions::new(self, cx);
        let click_actions = menu_actions.clone();
        let drag_title = title.clone();
        let drag = self.source.map(|_| {
            AnyDrag::new(PaneDockDrag {
                panel: PanelId::from(cx.entity().entity_id()),
                pane_id: self.pane_id.clone(),
                preferred_placement: Rc::new(Cell::new(None)),
            })
        });
        h_flex()
            .w_full()
            .min_w_0()
            .overflow_hidden()
            .pl_2()
            .gap_2()
            .id(SharedString::from(format!(
                "dock-pane-title-{}",
                self.pane_id
            )))
            .tooltip(move |window, cx| Tooltip::new(full_title.clone()).build(window, cx))
            .child(
                div()
                    .flex_shrink_0()
                    .w(px(3.0))
                    .h(px(14.0))
                    .rounded(cx.theme().radius)
                    .bg(if focused {
                        cx.theme().primary
                    } else {
                        cx.theme().border
                    }),
            )
            .child(
                Label::new(title)
                    .min_w_0()
                    .truncate()
                    .text_xs()
                    .text_color(if focused {
                        cx.theme().foreground
                    } else {
                        cx.theme().muted_foreground
                    }),
            )
            .when_some(drag, move |this, drag| {
                this.on_drag(drag, move |_, cursor_offset, _, cx| {
                    cx.stop_propagation();
                    cx.new(|_| PaneDockDragGhost {
                        title: drag_title.clone(),
                        cursor_offset,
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
            background: cx.theme().background,
            foreground: cx.theme().foreground,
        })
    }

    fn title_bar(&self, _: &App) -> bool {
        self.content.has_title_bar()
    }

    fn title_suffix(&mut self, _: &mut Window, cx: &mut Context<Self>) -> Option<impl IntoElement> {
        self.content
            .dirty(cx)
            .then(|| Label::new("●").text_xs().text_color(cx.theme().warning))
    }

    fn toolbar_buttons(&mut self, _: &mut Window, cx: &mut Context<Self>) -> Option<Vec<Button>> {
        let configured = cx.global::<Prefs>().terminal_title_buttons.clone();
        let shortcuts = cx.global::<Prefs>().shortcuts.clone();
        let owner = self.owner.clone();
        let tab_id = self.tab_id.clone();
        let pane_id = self.pane_id.clone();
        let is_terminal = self.content.terminal().is_some();
        let deferred = self.content.is_deferred_terminal();
        let mut buttons = Vec::new();

        for button in configured {
            if !title_button_supported(button, is_terminal, deferred) {
                continue;
            }
            match button {
                TerminalTitleButton::Zoom => {
                    let control = PaneHeaderControls::new(owner.clone(), &tab_id, &pane_id);
                    buttons.push(control.zoom_button("terminal-title-zoom", self.zoomed, cx));
                }
                TerminalTitleButton::LineTimestamps if is_terminal => {
                    let owner = owner.clone();
                    let pane_id = pane_id.clone();
                    buttons.push(
                        Button::new(SharedString::from(format!(
                            "terminal-title-timestamps-{pane_id}"
                        )))
                        .icon(IconName::Clock)
                        .tooltip(title_button_tooltip(
                            tr("切换行时间"),
                            shortcuts.get("toggle_line_timestamps").map(String::as_str),
                        ))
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
                        .tooltip(title_button_tooltip(
                            tr("向右分屏"),
                            shortcuts.get("split_right").map(String::as_str),
                        ))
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
                        .tooltip(title_button_tooltip(
                            tr("向下分屏"),
                            shortcuts.get("split_down").map(String::as_str),
                        ))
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
                        .tooltip(title_button_tooltip(
                            tr("打开工作区"),
                            shortcuts.get("open_pane_workspace").map(String::as_str),
                        ))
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
                    let control = PaneHeaderControls::new(owner.clone(), &tab_id, &pane_id);
                    buttons.push(control.close_button("terminal-title-close", cx));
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
            PaneDockContent::Editor(_) | PaneDockContent::Diff(_) | PaneDockContent::Chat(_) => {
                let content=match &self.content {
                    PaneDockContent::Editor(pane)=>pane.clone().into_any_element(),
                    PaneDockContent::Diff(pane)=>pane.clone().into_any_element(),
                    PaneDockContent::Chat(pane)=>pane.clone().into_any_element(),
                    _=>unreachable!(),
                };
                let owner = self.owner.clone();
                let tab_id = self.tab_id.clone();
                let pane_id = self.pane_id.clone();
                div()
                    .id(("dock-pane-activate", cx.entity().entity_id()))
                    .size_full()
                    .capture_any_mouse_down(move |_, window, cx| {
                        let _ = owner.update(cx, |app, cx| {
                            app.dock_pane_activate(&tab_id, &pane_id, window, cx);
                        });
                    })
                    .child(content)
                    .into_any_element()
            }
            PaneDockContent::DeferredTerminal {
                title,
                remote_available,
            } => {
                let owner = self.owner.clone();
                let tab_id = self.tab_id.clone();
                let pane_id = self.pane_id.clone();
                let focus_handle = self.focus_handle.clone();
                let mouse_focus_handle = focus_handle.clone();
                let key_owner = owner.clone();
                let key_tab_id = tab_id.clone();
                let key_pane_id = pane_id.clone();
                let title = title.clone();
                let remote_available = *remote_available;
                let menu_actions = PaneMenuActions::new(self, cx);
                v_flex()
                    .id(SharedString::from(format!(
                        "dock-pane-restore-{}",
                        self.pane_id
                    )))
                    .size_full()
                    .items_center()
                    .justify_center()
                    .cursor_pointer()
                    .track_focus(&self.focus_handle)
                    .on_key_down(move |event: &KeyDownEvent, window, cx| {
                        if !is_deferred_activation_key(event.keystroke.key.as_str()) {
                            return;
                        }
                        cx.stop_propagation();
                        focus_handle.focus(window, cx);
                        let _ = key_owner.update(cx, |app, cx| {
                            app.dock_pane_activate(&key_tab_id, &key_pane_id, window, cx);
                        });
                    })
                    .on_mouse_down(MouseButton::Left, move |_, window, cx| {
                        cx.stop_propagation();
                        mouse_focus_handle.focus(window, cx);
                        let _ = owner.update(cx, |app, cx| {
                            app.dock_pane_activate(&tab_id, &pane_id, window, cx);
                        });
                    })
                    .context_menu(move |menu, window, cx| {
                        menu_actions.populate(menu, true, window, cx)
                    })
                    .child(Label::new(title).text_sm())
                    .child(
                        Label::new(deferred_action_text(remote_available))
                            .text_xs()
                            .text_color(cx.theme().muted_foreground),
                    )
                    .into_any_element()
            }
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
    group_shared: PaneGroupShared,
    /// Bounds of the whole pane area, in window coordinates, recorded by the
    /// root element's prepaint. Zoom rectangles are local to this box.
    container_bounds: Rc<RefCell<Option<Bounds<Pixels>>>>,
    /// Layout-owned zoom target mirrored from the snapshot.
    zoom_target: Option<String>,
    /// Geometry transition currently drawing the zoomed pane over the Dock.
    zoom_overlay: Option<PaneZoomOverlay>,
    zoom_seq: u64,
    zoom_retry_scheduled: bool,
    source_root: Option<PaneNode>,
    source_active: Option<String>,
    signatures: HashMap<String, (SharedString, bool)>,
    syncing_root: bool,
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
        let PaneDockSnapshot {
            root,
            active,
            zoomed,
            seeds,
        } = snapshot;
        let group_shared = PaneGroupShared::default();
        let area = cx.new(|cx| {
            DockArea::new(key, Some(1), window, cx).with_renderer(Rc::new(CobDeckDockRenderer {
                shared: group_shared.clone(),
            }))
        });
        let panels = seeds
            .into_iter()
            .map(|seed| {
                let pane_id = seed.pane_id.clone();
                let panel =
                    cx.new(|cx| DockPanePanel::new(owner.clone(), tab_id.clone(), seed, cx));
                (pane_id, panel)
            })
            .collect::<HashMap<_, _>>();
        let layout = build_layout(root.as_ref(), &panels, cx);
        area.update(cx, |area, cx| area.set_center(layout, window, cx));
        let signatures = panel_signatures(&panels, cx);
        let dock_sub =
            cx.subscribe_in(
                &area,
                window,
                |this, _, event: &DockEvent, window, cx| match event {
                    DockEvent::LayoutChanged => {
                        if !this.syncing_root {
                            this.refresh_dock_state(window, cx);
                        }
                    }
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
            group_shared,
            container_bounds: Rc::new(RefCell::new(None)),
            zoom_target: None,
            zoom_overlay: None,
            zoom_seq: 0,
            zoom_retry_scheduled: false,
            source_root: root,
            source_active: active,
            signatures,
            syncing_root: false,
            _dock_sub: dock_sub,
        };
        view.refresh_dock_state(window, cx);
        view.apply_zoom(zoomed.as_deref(), cx);
        view
    }

    fn full_local_rect(&self) -> Option<ZoomRect> {
        let bounds = (*self.container_bounds.borrow())?;
        Some(ZoomRect {
            left: 0.0,
            top: 0.0,
            width: bounds.size.width.as_f32(),
            height: bounds.size.height.as_f32(),
        })
    }

    fn slot_local_rect(&self, pane_id: &str) -> Option<ZoomRect> {
        let container = (*self.container_bounds.borrow())?;
        let slot = self
            .group_shared
            .pane_bounds
            .borrow()
            .get(pane_id)
            .copied()?;
        Some(ZoomRect {
            left: (slot.origin.x - container.origin.x).as_f32(),
            top: (slot.origin.y - container.origin.y).as_f32(),
            width: slot.size.width.as_f32(),
            height: slot.size.height.as_f32(),
        })
    }

    fn next_zoom_seq(&mut self) -> u64 {
        self.zoom_seq = self.zoom_seq.wrapping_add(1);
        self.zoom_seq
    }

    fn set_presented_pane(&mut self, pane_id: Option<&str>, cx: &mut Context<Self>) {
        let next = pane_id.map(str::to_string);
        let previous = self.group_shared.presented.replace(next.clone());
        if previous == next {
            return;
        }
        // Rebuilding the affected groups applies or lifts the suppression:
        // the overlay owns the panel view while it is presented.
        if let Some(panel) = previous.and_then(|id| self.panels.get(&id)).cloned() {
            panel.update(cx, |_, cx| cx.notify());
        }
        if let Some(panel) = pane_id.and_then(|id| self.panels.get(id)).cloned() {
            panel.update(cx, |_, cx| cx.notify());
        }
    }

    fn set_panel_zoom_indicator(&self, pane_id: &str, zoomed: bool, cx: &mut Context<Self>) {
        if let Some(panel) = self.panels.get(pane_id).cloned() {
            panel.update(cx, |panel, cx| panel.set_zoomed_state(zoomed, cx));
        }
    }

    fn pane_is_zoomed(&self, pane_id: &str, _cx: &App) -> bool {
        self.zoom_target.as_deref() == Some(pane_id)
    }

    /// Clear a zoom left on a cached tab/workspace Dock unless it already
    /// shows the pane the user asked for.
    pub(crate) fn clear_zoom_unless_pane(
        &mut self,
        pane_id: &str,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.pane_is_zoomed(pane_id, cx) {
            return;
        }
        if let Some(old) = self.zoom_target.take() {
            self.set_panel_zoom_indicator(&old, false, cx);
        }
        self.clear_zoom_overlay(cx);
    }

    #[cfg(test)]
    pub(crate) fn is_zoomed(&self, _cx: &App) -> bool {
        self.zoom_target.is_some()
    }

    fn begin_zoom_enter(&mut self, pane_id: &str, cx: &mut Context<Self>) {
        let Some(full) = self.full_local_rect() else {
            // The Dock has not painted its bounds yet; apply_zoom retries on
            // the next render.
            return;
        };
        let slot = self.slot_local_rect(pane_id).unwrap_or(full);
        if !self.panels.contains_key(pane_id) {
            return;
        }
        let seq = self.next_zoom_seq();
        self.zoom_overlay = Some(PaneZoomOverlay {
            pane_id: pane_id.to_string(),
            seq,
            from: slot,
            to: full,
            exiting: false,
        });
        self.set_presented_pane(Some(pane_id), cx);
        self.set_panel_zoom_indicator(pane_id, true, cx);
        cx.notify();
    }

    fn begin_zoom_exit(&mut self, pane_id: &str, cx: &mut Context<Self>) {
        let Some(full) = self.full_local_rect() else {
            self.clear_zoom_overlay(cx);
            return;
        };
        let slot = self.slot_local_rect(pane_id).unwrap_or(full);
        if cx.reduce_motion() || slot == full {
            self.clear_zoom_overlay(cx);
            return;
        }
        let seq = self.next_zoom_seq();
        self.zoom_overlay = Some(PaneZoomOverlay {
            pane_id: pane_id.to_string(),
            seq,
            from: full,
            to: slot,
            exiting: true,
        });
        self.set_presented_pane(Some(pane_id), cx);
        let weak = cx.entity().downgrade();
        cx.spawn(async move |_, cx| {
            cx.background_executor()
                .timer(PANE_ZOOM_TRANSITION_DURATION)
                .await;
            let _ = weak.update(cx, |lab, cx| {
                if lab
                    .zoom_overlay
                    .as_ref()
                    .is_some_and(|overlay| overlay.seq == seq && overlay.exiting)
                {
                    lab.clear_zoom_overlay(cx);
                }
            });
        })
        .detach();
        cx.notify();
    }

    fn clear_zoom_overlay(&mut self, cx: &mut Context<Self>) {
        let Some(overlay) = self.zoom_overlay.take() else {
            return;
        };
        self.set_panel_zoom_indicator(&overlay.pane_id, false, cx);
        self.set_presented_pane(None, cx);
        cx.notify();
    }

    /// Reconcile the layout-owned zoom target with the overlay presentation.
    /// A maximized pane is drawn by the overlay over the still-split Dock so
    /// its rectangle can animate from the pane's slot to the whole pane area
    /// (and back) without re-laying-out the terminal on every frame.
    fn apply_zoom(&mut self, zoomed: Option<&str>, cx: &mut Context<Self>) {
        let target = zoomed.map(str::to_string);
        if self.zoom_target != target {
            let previous = self.zoom_target.take();
            self.zoom_target = target.clone();
            match target.as_deref() {
                Some(pane_id) => {
                    if let Some(old) = previous {
                        self.set_panel_zoom_indicator(&old, false, cx);
                    }
                    // Drop any leftover exit/enter overlay before expanding
                    // the new target.
                    if let Some(overlay) = self.zoom_overlay.take() {
                        self.set_panel_zoom_indicator(&overlay.pane_id, false, cx);
                    }
                    self.set_presented_pane(None, cx);
                    self.begin_zoom_enter(pane_id, cx);
                }
                None => {
                    if let Some(pane_id) = self
                        .zoom_overlay
                        .as_ref()
                        .map(|overlay| overlay.pane_id.clone())
                        .or(previous)
                    {
                        self.begin_zoom_exit(&pane_id, cx);
                    } else {
                        self.clear_zoom_overlay(cx);
                    }
                }
            }
            return;
        }
        // Retry a pending entry once the Dock has recorded its bounds.
        if let Some(pane_id) = self.zoom_target.clone() {
            let needs_overlay = self
                .zoom_overlay
                .as_ref()
                .is_none_or(|overlay| overlay.exiting || overlay.pane_id != pane_id);
            if needs_overlay {
                self.begin_zoom_enter(&pane_id, cx);
            }
        }
    }

    pub(crate) fn sync(
        &mut self,
        snapshot: PaneDockSnapshot,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let PaneDockSnapshot {
            root,
            active,
            zoomed,
            seeds,
        } = snapshot;
        let zoomed = zoomed.as_deref();
        let live: std::collections::HashSet<&str> =
            seeds.iter().map(|seed| seed.pane_id.as_str()).collect();
        let removed_panels = self
            .panels
            .iter()
            .filter(|(pane_id, _)| !live.contains(pane_id.as_str()))
            .map(|(pane_id, panel)| (pane_id.clone(), panel.clone()))
            .collect::<HashMap<_, _>>();
        self.panels
            .retain(|pane_id, _| live.contains(pane_id.as_str()));
        for seed in seeds {
            if let Some(panel) = self.panels.get(&seed.pane_id).cloned() {
                panel.update(cx, |panel, cx| panel.update_seed(seed, cx));
                continue;
            }
            let pane_id = seed.pane_id.clone();
            let panel =
                cx.new(|cx| DockPanePanel::new(self.owner.clone(), self.tab_id.clone(), seed, cx));
            self.panels.insert(pane_id, panel);
        }

        if root != self.source_root {
            let applied_incrementally =
                self.apply_incremental_layout_change(root.as_ref(), &removed_panels, window, cx);
            if !applied_incrementally {
                let layout = build_layout(root.as_ref(), &self.panels, cx);
                self.syncing_root = true;
                self.area
                    .update(cx, |area, cx| area.set_center(layout, window, cx));
                self.syncing_root = false;
            }
            self.refresh_panel_sources(cx);
            self.source_root = root;
            self.source_active = active;
            self.signatures = panel_signatures(&self.panels, cx);
            self.apply_zoom(zoomed, cx);
            return;
        }

        if active != self.source_active
            && let Some(pane_id) = active.as_deref()
            && let Some(panel) = self.panels.get(pane_id)
        {
            let panel_id = gpui_kit::component::dock::PanelId::from(panel.entity_id());
            self.area.update(cx, |area, cx| {
                area.select_panel(panel_id, window, cx);
            });
            self.source_active = active;
        }

        let signatures = panel_signatures(&self.panels, cx);
        if signatures != self.signatures {
            self.signatures = signatures;
            self.area.update(cx, |_, cx| cx.notify());
        }
        self.apply_zoom(zoomed, cx);
    }

    fn apply_incremental_layout_change(
        &mut self,
        target: Option<&PaneNode>,
        removed_panels: &HashMap<String, Entity<DockPanePanel>>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let (Some(source), Some(target)) = (self.source_root.as_ref(), target) else {
            return false;
        };
        match pane_layout_delta(source, target) {
            PaneLayoutDelta::Split {
                existing_pane,
                added_pane,
                placement,
            } => {
                let Some(existing_panel) = self.panels.get(&existing_pane) else {
                    return false;
                };
                let Some(target_node) = existing_panel.read(cx).source else {
                    return false;
                };
                let Some(added_panel) = self.panels.get(&added_pane).cloned() else {
                    return false;
                };
                let added_id = PanelId::from(added_panel.entity_id());
                let added_handle = panel_handle(added_panel);
                self.syncing_root = true;
                self.area.update(cx, |area, cx| {
                    // There is no public API to register a detached panel.
                    // Add it to the first group, then immediately move it to
                    // the requested slot. Both edits settle before the next
                    // frame, and untouched groups keep their NodeIds and sizes.
                    area.add_panel_view(added_handle, DockPlacement::Center, None, window, cx);
                    area.move_panel(
                        added_id,
                        InsertTarget::Split {
                            node: target_node,
                            placement,
                            size: None,
                        },
                        window,
                        cx,
                    );
                });
                self.syncing_root = false;
                true
            }
            PaneLayoutDelta::Close { removed_pane } => {
                let Some(removed_panel) = removed_panels.get(&removed_pane).cloned() else {
                    return false;
                };
                self.syncing_root = true;
                self.area.update(cx, |area, cx| {
                    area.remove_panel(removed_panel, window, cx);
                });
                self.syncing_root = false;
                true
            }
            PaneLayoutDelta::Unsupported => false,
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
        self.apply_panel_sources(&sources, cx);
    }

    fn refresh_dock_state(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some((root, sources)) = ({
            let Some(tree) = self.area.read(cx).layout(DockPlacement::Center) else {
                return;
            };
            let pane_ids = self
                .panels
                .iter()
                .map(|(pane_id, panel)| (PanelId::from(panel.entity_id()), pane_id.to_owned()))
                .collect::<HashMap<_, _>>();
            let Some(root) = pane_tree_from_dock(tree.root(), &pane_ids) else {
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
            Some((root, sources))
        }) else {
            return;
        };
        self.apply_panel_sources(&sources, cx);
        if !same_pane_structure(self.source_root.as_ref(), Some(&root)) {
            self.source_root = Some(root.clone());
            let owner = self.owner.clone();
            let tab_id = self.tab_id.clone();
            window.defer(cx, move |_, cx| {
                let _ = owner.update(cx, |app, cx| {
                    app.dock_pane_layout_changed(&tab_id, root, cx);
                });
            });
        }
    }

    fn apply_panel_sources(&mut self, sources: &HashMap<PanelId, NodeId>, cx: &mut Context<Self>) {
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
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let container_bounds = self.container_bounds.clone();
        let full = self.full_local_rect();
        if let (Some(overlay), Some(full)) = (self.zoom_overlay.as_mut(), full)
            && !overlay.exiting
        {
            overlay.to = full;
        }
        let mut root = div()
            .id("cobdeck-pane-zoom-root")
            .relative()
            .size_full()
            .on_prepaint(move |bounds, _, _| {
                *container_bounds.borrow_mut() = Some(bounds);
            })
            .child(self.area.clone());

        if let (Some(overlay), Some(full)) = (self.zoom_overlay.clone(), full)
            && let Some(panel) = self.panels.get(&overlay.pane_id).cloned()
        {
            // The card clips a full-area view of the pane. Animate only the
            // clip rectangle, so panes (terminals above all) are not laid out
            // at every intermediate size during the transition.
            let title_bar = self
                .group_shared
                .contexts
                .borrow()
                .get(&overlay.pane_id)
                .cloned()
                .map(|group| pane_group_title_bar(&group, window, cx));
            let card = div()
                .absolute()
                .left_0()
                .top_0()
                .w(px(full.width))
                .h(px(full.height))
                .flex()
                .flex_col()
                .children(title_bar)
                .child(
                    div()
                        .relative()
                        .flex_1()
                        .min_h_0()
                        .min_w_0()
                        .overflow_hidden()
                        .child(panel),
                );
            let frame = div()
                .absolute()
                .overflow_hidden()
                .bg(cx.theme().background)
                .occlude()
                .child(card);
            let element = EffectTransition::new(PANE_ZOOM_TRANSITION_DURATION)
                .ease(cubic_bezier(0.22, 1.0, 0.36, 1.0))
                .slide_x(px(overlay.from.left), px(overlay.to.left))
                .slide_y(px(overlay.from.top), px(overlay.to.top))
                .width(px(overlay.from.width), px(overlay.to.width))
                .height(px(overlay.from.height), px(overlay.to.height))
                .apply(frame, ("cobdeck-pane-zoom-overlay", overlay.seq))
                .into_any_element();
            root = root.child(element);
        }

        let waiting_for_bounds = self.zoom_target.is_some() && self.zoom_overlay.is_none();
        if waiting_for_bounds && !self.zoom_retry_scheduled {
            // The pane area's bounds arrive in this frame's prepaint; retry
            // shortly so a restored zoom gets its overlay without a stale
            // first-frame rectangle.
            self.zoom_retry_scheduled = true;
            let weak = cx.entity().downgrade();
            cx.spawn(async move |_, cx| {
                cx.background_executor()
                    .timer(Duration::from_millis(16))
                    .await;
                let _ = weak.update(cx, |lab, cx| {
                    lab.zoom_retry_scheduled = false;
                    if let Some(target) = lab.zoom_target.clone() {
                        lab.apply_zoom(Some(target.as_str()), cx);
                    }
                });
            })
            .detach();
        }
        root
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

fn pane_tree_from_dock(
    node: &gpui_kit::component::dock::PaneNode,
    pane_ids: &HashMap<PanelId, String>,
) -> Option<PaneNode> {
    match node.kind() {
        PaneRef::Tabs { panels, .. } => {
            let [panel] = panels else {
                // Dock tabs merge panes and lose their separate split positions.
                // CobDeck rejects those drops, so a multi-panel group means the
                // runtime tree cannot be represented by cob-layout.
                return None;
            };
            Some(PaneNode::leaf(pane_ids.get(panel)?.clone()))
        }
        // A DockArea center always uses RootKind::Split, so a lone tab group is
        // wrapped in one extra single-child split. That wrapper is an internal
        // serialization detail, not a user-visible split.
        PaneRef::Split { children, .. } if children.len() == 1 => {
            pane_tree_from_dock(&children[0], pane_ids)
        }
        PaneRef::Split {
            axis,
            children,
            sizes,
        } => {
            let direction = match axis {
                gpui_kit::Axis::Horizontal => SplitDirection::Row,
                gpui_kit::Axis::Vertical => SplitDirection::Column,
            };
            dock_children_to_pane_node(node.id().as_u64(), direction, children, sizes, 0, pane_ids)
        }
    }
}

enum PaneLayoutDelta {
    Split {
        existing_pane: String,
        added_pane: String,
        placement: Placement,
    },
    Close {
        removed_pane: String,
    },
    Unsupported,
}

fn pane_layout_delta(source: &PaneNode, target: &PaneNode) -> PaneLayoutDelta {
    let source_panes = source
        .leaves()
        .into_iter()
        .collect::<std::collections::HashSet<_>>();
    let target_panes = target
        .leaves()
        .into_iter()
        .collect::<std::collections::HashSet<_>>();

    if target_panes.len() == source_panes.len() + 1 {
        let added = target_panes
            .difference(&source_panes)
            .copied()
            .collect::<Vec<_>>();
        let [added_pane] = added.as_slice() else {
            return PaneLayoutDelta::Unsupported;
        };
        let Some(collapsed) = collapse_leaf(target, added_pane) else {
            return PaneLayoutDelta::Unsupported;
        };
        if !same_pane_structure(Some(&collapsed.tree), Some(source)) {
            return PaneLayoutDelta::Unsupported;
        }
        let Some(existing_pane) = collapsed.sibling_pane else {
            return PaneLayoutDelta::Unsupported;
        };
        let placement = match (collapsed.parent_direction, collapsed.removed_first) {
            (SplitDirection::Row, true) => Placement::Left,
            (SplitDirection::Row, false) => Placement::Right,
            (SplitDirection::Column, true) => Placement::Top,
            (SplitDirection::Column, false) => Placement::Bottom,
        };
        return PaneLayoutDelta::Split {
            existing_pane,
            added_pane: (*added_pane).to_string(),
            placement,
        };
    }

    if source_panes.len() == target_panes.len() + 1 {
        let removed = source_panes
            .difference(&target_panes)
            .copied()
            .collect::<Vec<_>>();
        let [removed_pane] = removed.as_slice() else {
            return PaneLayoutDelta::Unsupported;
        };
        let Some(collapsed) = collapse_leaf(source, removed_pane) else {
            return PaneLayoutDelta::Unsupported;
        };
        if same_pane_structure(Some(&collapsed.tree), Some(target)) {
            return PaneLayoutDelta::Close {
                removed_pane: (*removed_pane).to_string(),
            };
        }
    }

    PaneLayoutDelta::Unsupported
}

struct CollapsedLeaf {
    tree: PaneNode,
    sibling_pane: Option<String>,
    parent_direction: SplitDirection,
    removed_first: bool,
}

fn collapse_leaf(node: &PaneNode, pane_id: &str) -> Option<CollapsedLeaf> {
    let PaneNode::Split {
        split_id,
        direction,
        ratio,
        first,
        second,
    } = node
    else {
        return None;
    };
    if matches!(first.as_ref(), PaneNode::Leaf { pane_id: id } if id == pane_id) {
        return Some(CollapsedLeaf {
            tree: second.as_ref().clone(),
            sibling_pane: leaf_pane_id(second),
            parent_direction: *direction,
            removed_first: true,
        });
    }
    if matches!(second.as_ref(), PaneNode::Leaf { pane_id: id } if id == pane_id) {
        return Some(CollapsedLeaf {
            tree: first.as_ref().clone(),
            sibling_pane: leaf_pane_id(first),
            parent_direction: *direction,
            removed_first: false,
        });
    }

    if first.contains(pane_id) {
        let collapsed = collapse_leaf(first, pane_id)?;
        return Some(CollapsedLeaf {
            tree: PaneNode::Split {
                split_id: split_id.clone(),
                direction: *direction,
                ratio: *ratio,
                first: Box::new(collapsed.tree),
                second: Box::new(second.as_ref().clone()),
            },
            sibling_pane: collapsed.sibling_pane,
            parent_direction: collapsed.parent_direction,
            removed_first: collapsed.removed_first,
        });
    } else if second.contains(pane_id) {
        let collapsed = collapse_leaf(second, pane_id)?;
        return Some(CollapsedLeaf {
            tree: PaneNode::Split {
                split_id: split_id.clone(),
                direction: *direction,
                ratio: *ratio,
                first: Box::new(first.as_ref().clone()),
                second: Box::new(collapsed.tree),
            },
            sibling_pane: collapsed.sibling_pane,
            parent_direction: collapsed.parent_direction,
            removed_first: collapsed.removed_first,
        });
    }
    None
}

fn leaf_pane_id(node: &PaneNode) -> Option<String> {
    let PaneNode::Leaf { pane_id } = node else {
        return None;
    };
    Some(pane_id.clone())
}

fn same_pane_structure(left: Option<&PaneNode>, right: Option<&PaneNode>) -> bool {
    match (left, right) {
        (None, None) => true,
        (Some(PaneNode::Leaf { pane_id: left }), Some(PaneNode::Leaf { pane_id: right })) => {
            left == right
        }
        (
            Some(PaneNode::Split {
                direction: left_direction,
                first: left_first,
                second: left_second,
                ..
            }),
            Some(PaneNode::Split {
                direction: right_direction,
                first: right_first,
                second: right_second,
                ..
            }),
        ) => {
            if left_direction != right_direction {
                return false;
            }
            let mut left_children = Vec::new();
            let mut right_children = Vec::new();
            collect_children_on_axis(Some(left_first), *left_direction, &mut left_children);
            collect_children_on_axis(Some(left_second), *left_direction, &mut left_children);
            collect_children_on_axis(Some(right_first), *right_direction, &mut right_children);
            collect_children_on_axis(Some(right_second), *right_direction, &mut right_children);
            left_children.len() == right_children.len()
                && left_children
                    .into_iter()
                    .zip(right_children)
                    .all(|(left, right)| same_pane_structure(Some(left), Some(right)))
        }
        _ => false,
    }
}

fn collect_children_on_axis<'a>(
    node: Option<&'a PaneNode>,
    direction: SplitDirection,
    children: &mut Vec<&'a PaneNode>,
) {
    match node {
        Some(PaneNode::Split {
            direction: child_direction,
            first,
            second,
            ..
        }) if *child_direction == direction => {
            collect_children_on_axis(Some(first), direction, children);
            collect_children_on_axis(Some(second), direction, children);
        }
        Some(node) => children.push(node),
        None => {}
    }
}

fn dock_children_to_pane_node(
    dock_node_id: u64,
    direction: SplitDirection,
    children: &[gpui_kit::component::dock::PaneNode],
    sizes: &[Option<gpui_kit::Pixels>],
    offset: usize,
    pane_ids: &HashMap<PanelId, String>,
) -> Option<PaneNode> {
    if children.len() < 2 {
        return None;
    }
    let first = pane_tree_from_dock(&children[0], pane_ids)?;
    let second = if children.len() == 2 {
        pane_tree_from_dock(&children[1], pane_ids)?
    } else {
        dock_children_to_pane_node(
            dock_node_id,
            direction,
            &children[1..],
            &sizes[1..],
            offset + 1,
            pane_ids,
        )?
    };
    let weight = |index: usize| {
        sizes
            .get(index)
            .copied()
            .flatten()
            .map(|size| size.as_f32())
            .filter(|size| *size > 0.0)
            .unwrap_or(1.0)
    };
    let total = (0..children.len()).map(weight).sum::<f32>();
    let ratio = (weight(0) / total).clamp(cob_layout::MIN_RATIO, cob_layout::MAX_RATIO);
    Some(PaneNode::Split {
        split_id: format!("dock-{dock_node_id}-{offset}"),
        direction,
        ratio,
        first: Box::new(first),
        second: Box::new(second),
    })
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
        PaneNode::Split { direction, .. } => {
            // `cob-layout` keeps splits binary, so repeated splits in one
            // direction form a deep chain. gpui-base normalizes same-axis
            // splits before painting, but projecting the chain as one n-ary
            // Dock split here keeps DockLayout/PaneTree construction depth
            // and the projected shape tied to direction changes rather than
            // pane count, while preserving each child's share of the 1_000 px
            // budget. Alternating-direction chains still grow linearly; the
            // larger Windows stack reserve covers those.
            let mut children = Vec::new();
            collect_layout_children(node, *direction, 1.0, &mut children);
            let total = 1_000.0;
            let mut layout = match direction {
                cob_layout::SplitDirection::Row => DockLayout::h_split(),
                cob_layout::SplitDirection::Column => DockLayout::v_split(),
            };
            for (child, weight) in children {
                let child = build_node_layout(child, panels, cx);
                layout = layout.child(child, Some(px(total * weight)));
            }
            layout
        }
    }
}

fn collect_layout_children<'a>(
    node: &'a PaneNode,
    direction: cob_layout::SplitDirection,
    weight: f32,
    children: &mut Vec<(&'a PaneNode, f32)>,
) {
    match node {
        PaneNode::Split {
            direction: child_direction,
            ratio,
            first,
            second,
            ..
        } if *child_direction == direction => {
            let ratio = ratio.clamp(cob_layout::MIN_RATIO, cob_layout::MAX_RATIO);
            collect_layout_children(first, direction, weight * ratio, children);
            collect_layout_children(second, direction, weight * (1.0 - ratio), children);
        }
        _ => children.push((node, weight)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui_kit::{Entity, TestAppContext, VisualTestContext};
    use std::{cell::RefCell, rc::Rc};

    fn leaf(pane_id: &str) -> PaneNode {
        PaneNode::leaf(pane_id)
    }

    fn snapshot(active: &str) -> PaneDockSnapshot {
        PaneDockSnapshot {
            root: Some(split(
                "s1",
                SplitDirection::Row,
                0.5,
                leaf("p1"),
                leaf("p2"),
            )),
            active: Some(active.to_string()),
            zoomed: None,
            seeds: vec![
                PaneDockSeed::new(
                    "p1".to_string(),
                    "Terminal 1".into(),
                    PaneDockContent::Missing("Terminal 1".into()),
                ),
                PaneDockSeed::new(
                    "p2".to_string(),
                    "Terminal 2".into(),
                    PaneDockContent::Missing("Terminal 2".into()),
                ),
            ],
        }
    }

    fn zoomed_snapshot(active: &str, zoomed: &str) -> PaneDockSnapshot {
        let mut snapshot = snapshot(active);
        snapshot.zoomed = Some(zoomed.to_string());
        snapshot
    }

    fn open_dock<'a>(
        cx: &'a mut TestAppContext,
        snapshot: PaneDockSnapshot,
    ) -> (Entity<PaneDockLab>, &'a mut VisualTestContext) {
        cx.update(|cx| gpui_kit::init(cx));
        let slot: Rc<RefCell<Option<Entity<PaneDockLab>>>> = Rc::new(RefCell::new(None));
        let slot_for_view = slot.clone();
        let (_, cx) = cx.add_window_view(move |window, cx| {
            let lab = cx.new(|cx| {
                PaneDockLab::new(
                    WeakEntity::new_invalid(),
                    "test-pane-dock".into(),
                    "t1".to_string(),
                    snapshot,
                    window,
                    cx,
                )
            });
            *slot_for_view.borrow_mut() = Some(lab.clone());
            gpui_kit::base::Root::new(lab, window, cx)
        });
        let lab = slot.borrow_mut().take().expect("pane dock");
        cx.run_until_parked();
        (lab, cx)
    }

    #[gpui_kit::test]
    fn activating_another_pane_clears_dock_zoom(cx: &mut TestAppContext) {
        let (lab, cx) = open_dock(cx, zoomed_snapshot("p1", "p1"));
        assert!(cx.read(|cx| lab.read(cx).is_zoomed(cx)));

        cx.update(|window, cx| {
            lab.update(cx, |lab, cx| lab.sync(snapshot("p2"), window, cx));
        });

        assert!(
            !cx.read(|cx| lab.read(cx).is_zoomed(cx)),
            "activating another pane must reveal the split instead of leaving the first pane zoomed"
        );
    }

    #[gpui_kit::test]
    fn activating_the_zoomed_pane_keeps_dock_zoom(cx: &mut TestAppContext) {
        let (lab, cx) = open_dock(cx, zoomed_snapshot("p1", "p2"));
        assert!(cx.read(|cx| lab.read(cx).is_zoomed(cx)));

        cx.update(|window, cx| {
            lab.update(cx, |lab, cx| {
                lab.sync(zoomed_snapshot("p2", "p2"), window, cx)
            });
        });

        assert!(
            cx.read(|cx| lab.read(cx).is_zoomed(cx)),
            "activating the pane that is already zoomed must keep the zoom"
        );
    }

    #[gpui_kit::test]
    fn reduce_motion_restores_without_a_zoom_transition(cx: &mut TestAppContext) {
        cx.update(|cx| cx.set_reduce_motion(true));
        let (lab, cx) = open_dock(cx, zoomed_snapshot("p1", "p1"));
        assert!(cx.read(|cx| lab.read(cx).is_zoomed(cx)));

        cx.update(|window, cx| {
            lab.update(cx, |lab, cx| lab.sync(snapshot("p1"), window, cx));
        });

        assert!(!cx.read(|cx| lab.read(cx).is_zoomed(cx)));
        assert!(
            cx.read(|cx| lab.read(cx).zoom_overlay.is_none()),
            "reduced motion must drop the overlay instead of animating it back"
        );
    }

    #[gpui_kit::test]
    fn layout_zoom_snapshot_reconciles_dock_zoom_in_both_directions(cx: &mut TestAppContext) {
        let (lab, cx) = open_dock(cx, snapshot("p1"));
        assert!(!cx.read(|cx| lab.read(cx).is_zoomed(cx)));

        cx.update(|window, cx| {
            lab.update(cx, |lab, cx| {
                lab.sync(zoomed_snapshot("p1", "p1"), window, cx)
            });
        });
        assert!(cx.read(|cx| lab.read(cx).is_zoomed(cx)));

        cx.update(|window, cx| {
            lab.update(cx, |lab, cx| {
                lab.sync(zoomed_snapshot("p2", "p2"), window, cx)
            });
        });
        assert!(cx.read(|cx| {
            lab.read(cx)
                .zoom_overlay
                .as_ref()
                .is_some_and(|overlay| overlay.pane_id == "p2" && !overlay.exiting)
        }));

        cx.update(|window, cx| {
            lab.update(cx, |lab, cx| lab.sync(snapshot("p2"), window, cx));
        });
        assert!(!cx.read(|cx| lab.read(cx).is_zoomed(cx)));
    }

    #[test]
    fn title_button_tooltip_appends_configured_shortcut() {
        let shortcut = "Ctrl+Shift+X".to_string();
        let with_shortcut = title_button_tooltip(tr("关闭窗格"), Some(shortcut.as_str()));
        assert!(with_shortcut.contains("Ctrl+Shift+X"));
        assert!(with_shortcut.starts_with(&tr("关闭窗格")));

        let empty = String::new();
        assert_eq!(
            title_button_tooltip(tr("切换行时间"), Some(empty.as_str())),
            tr("切换行时间")
        );
        assert_eq!(
            title_button_tooltip(tr("切换行时间"), None),
            tr("切换行时间")
        );
    }

    fn split(
        split_id: &str,
        direction: SplitDirection,
        ratio: f32,
        first: PaneNode,
        second: PaneNode,
    ) -> PaneNode {
        PaneNode::Split {
            split_id: split_id.to_string(),
            direction,
            ratio,
            first: Box::new(first),
            second: Box::new(second),
        }
    }

    #[test]
    fn dock_internal_ids_do_not_count_as_layout_changes() {
        let app_root = split("s1", SplitDirection::Row, 0.5, leaf("p1"), leaf("p2"));
        let dock_root = split(
            "dock-9-0",
            SplitDirection::Row,
            0.37,
            leaf("p1"),
            leaf("p2"),
        );
        assert!(same_pane_structure(Some(&app_root), Some(&dock_root)));
    }

    #[test]
    fn same_axis_nesting_is_structurally_equivalent() {
        let left_nested = split(
            "s1",
            SplitDirection::Row,
            0.5,
            split("s2", SplitDirection::Row, 0.5, leaf("p1"), leaf("p2")),
            leaf("p3"),
        );
        let right_nested = split(
            "dock-1-0",
            SplitDirection::Row,
            0.5,
            leaf("p1"),
            split("dock-1-1", SplitDirection::Row, 0.5, leaf("p2"), leaf("p3")),
        );
        assert!(same_pane_structure(Some(&left_nested), Some(&right_nested)));
    }

    #[test]
    fn same_axis_split_chains_flatten_into_one_dock_split() {
        let chain = split(
            "s1",
            SplitDirection::Row,
            0.5,
            split("s2", SplitDirection::Row, 0.4, leaf("p1"), leaf("p2")),
            split("s3", SplitDirection::Row, 0.5, leaf("p3"), leaf("p4")),
        );
        let mut children = Vec::new();
        collect_layout_children(&chain, SplitDirection::Row, 1.0, &mut children);
        let panes: Vec<_> = children
            .iter()
            .map(|(node, weight)| match node {
                PaneNode::Leaf { pane_id } => (pane_id.as_str(), *weight),
                _ => panic!("same-axis chain should flatten to leaves"),
            })
            .collect();
        assert_eq!(
            panes.iter().map(|(pane, _)| *pane).collect::<Vec<_>>(),
            ["p1", "p2", "p3", "p4"]
        );
        for ((pane, weight), expected) in panes.iter().zip([0.2f32, 0.3, 0.25, 0.25]) {
            assert!(
                (weight - expected).abs() < 0.001,
                "{pane}: {weight} != {expected}"
            );
        }

        let alternating = split(
            "s1",
            SplitDirection::Row,
            0.5,
            leaf("p1"),
            split("s2", SplitDirection::Column, 0.5, leaf("p2"), leaf("p3")),
        );
        let mut children = Vec::new();
        collect_layout_children(&alternating, SplitDirection::Row, 1.0, &mut children);
        assert_eq!(children.len(), 2);
        assert!(matches!(
            children[1].0,
            PaneNode::Split {
                direction: SplitDirection::Column,
                ..
            }
        ));
    }

    #[gpui_kit::test]
    fn a_long_same_axis_split_chain_renders_as_a_flat_dock(cx: &mut TestAppContext) {
        const PANES: usize = 128;
        let mut root = leaf("p0");
        let mut seeds = vec![PaneDockSeed::new(
            "p0".to_string(),
            "0".into(),
            PaneDockContent::Missing("0".into()),
        )];
        for index in 1..PANES {
            let pane_id = format!("p{index}");
            root = split(
                &format!("s{index}"),
                SplitDirection::Row,
                0.5,
                root,
                leaf(&pane_id),
            );
            seeds.push(PaneDockSeed::new(
                pane_id.clone(),
                index.to_string().into(),
                PaneDockContent::Missing(index.to_string().into()),
            ));
        }
        // Pin the projection itself: the old binary projection returned a
        // nested DockLayout here even though gpui-base normalize would later
        // flatten it before painting.
        let mut children = Vec::new();
        collect_layout_children(&root, SplitDirection::Row, 1.0, &mut children);
        assert_eq!(children.len(), PANES);
        assert!(
            children
                .iter()
                .all(|(child, _)| matches!(child, PaneNode::Leaf { .. }))
        );
        let snapshot = PaneDockSnapshot {
            root: Some(root),
            active: Some(format!("p{}", PANES - 1)),
            zoomed: None,
            seeds,
        };
        let (lab, cx) = open_dock(cx, snapshot);
        cx.run_until_parked();
        cx.read(|cx| {
            let lab = lab.read(cx);
            assert_eq!(lab.panels.len(), PANES);
            let tree = lab
                .area
                .read(cx)
                .layout(DockPlacement::Center)
                .expect("dock layout");
            fn depth(node: &gpui_kit::component::dock::PaneNode) -> usize {
                match node.kind() {
                    PaneRef::Split { children, .. } => {
                        1 + children.iter().map(depth).max().unwrap_or(0)
                    }
                    PaneRef::Tabs { .. } => 1,
                }
            }
            assert!(
                depth(tree.root()) <= 3,
                "128 same-axis splits must render as one flat split, depth {}",
                depth(tree.root())
            );
        });
    }

    #[test]
    fn direction_order_and_pane_changes_are_structural() {
        let row = split("s1", SplitDirection::Row, 0.5, leaf("p1"), leaf("p2"));
        let column = split("s1", SplitDirection::Column, 0.5, leaf("p1"), leaf("p2"));
        let reordered = split("s1", SplitDirection::Row, 0.5, leaf("p2"), leaf("p1"));
        assert!(!same_pane_structure(Some(&row), Some(&column)));
        assert!(!same_pane_structure(Some(&row), Some(&reordered)));
    }

    #[test]
    fn a_single_new_leaf_is_an_incremental_split() {
        let source = split("s1", SplitDirection::Row, 0.5, leaf("p1"), leaf("p2"));
        let target = split(
            "s1",
            SplitDirection::Row,
            0.5,
            leaf("p1"),
            split("s2", SplitDirection::Column, 0.5, leaf("p2"), leaf("p3")),
        );
        let PaneLayoutDelta::Split {
            existing_pane,
            added_pane,
            placement,
        } = pane_layout_delta(&source, &target)
        else {
            panic!("expected an incremental split");
        };
        assert_eq!(existing_pane, "p2");
        assert_eq!(added_pane, "p3");
        assert_eq!(placement, Placement::Bottom);
    }

    #[test]
    fn removing_one_leaf_is_an_incremental_close() {
        let source = split("s1", SplitDirection::Column, 0.5, leaf("p1"), leaf("p2"));
        let PaneLayoutDelta::Close { removed_pane } = pane_layout_delta(&source, &leaf("p2"))
        else {
            panic!("expected an incremental close");
        };
        assert_eq!(removed_pane, "p1");
    }

    #[test]
    fn deferred_placeholder_repaints_when_its_title_or_connection_state_changes() {
        let online = PaneDockContent::DeferredTerminal {
            title: "Pane 1".into(),
            remote_available: true,
        };
        let same = PaneDockContent::DeferredTerminal {
            title: "Pane 1".into(),
            remote_available: true,
        };
        let offline = PaneDockContent::DeferredTerminal {
            title: "Pane 1".into(),
            remote_available: false,
        };
        let renamed = PaneDockContent::DeferredTerminal {
            title: "Build shell".into(),
            remote_available: true,
        };

        assert!(online.same_entity(&same));
        assert!(!online.same_entity(&offline));
        assert!(!online.same_entity(&renamed));
    }

    #[test]
    fn deferred_placeholder_activates_on_enter_and_space_only() {
        assert!(is_deferred_activation_key("enter"));
        assert!(is_deferred_activation_key("space"));
        assert!(!is_deferred_activation_key("escape"));
        assert!(!is_deferred_activation_key("a"));
    }

    #[test]
    fn deferred_placeholder_keeps_terminal_pane_chrome() {
        let deferred = PaneDockContent::DeferredTerminal {
            title: "Build shell".into(),
            remote_available: true,
        };
        assert!(deferred.has_title_bar());
        assert!(deferred.is_deferred_terminal());
    }

    #[test]
    fn deferred_placeholder_title_buttons_keep_close_without_connecting() {
        assert!(title_button_supported(
            TerminalTitleButton::Close,
            false,
            true
        ));
        assert!(title_button_supported(
            TerminalTitleButton::Zoom,
            false,
            true
        ));
        assert!(!title_button_supported(
            TerminalTitleButton::SplitRight,
            false,
            true
        ));
        assert!(!title_button_supported(
            TerminalTitleButton::SplitDown,
            false,
            true
        ));
        assert!(!title_button_supported(
            TerminalTitleButton::LineTimestamps,
            false,
            true
        ));
        assert!(!title_button_supported(
            TerminalTitleButton::OpenWorkspace,
            false,
            true
        ));
        // Live terminals keep every configured action.
        assert!(title_button_supported(
            TerminalTitleButton::SplitRight,
            true,
            false
        ));
        assert!(title_button_supported(
            TerminalTitleButton::LineTimestamps,
            true,
            false
        ));
    }

    #[test]
    fn deferred_placeholder_title_and_labels_follow_saved_state() {
        let saved = PaneDockContent::DeferredTerminal {
            title: "Build shell".into(),
            remote_available: true,
        };
        assert_eq!(
            saved.deferred_title(),
            Some(SharedString::from("Build shell"))
        );
        assert_ne!(
            saved.deferred_title(),
            Some(SharedString::from("Terminal 1"))
        );
        assert_eq!(deferred_action_text(true), tr("点击连接"));
        assert_eq!(deferred_action_text(false), tr("连接已断开，点击重连"));
    }
}
