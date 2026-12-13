//! One terminal pane as a single surface: a title bar above the pane content.
//!
//! The shell owns the layout tree (`cob-layout`) and builds the right-hand
//! action buttons, so this component never reaches into `DeckApp`. Keeping the
//! chrome and the body in one element is what makes the pane read as an
//! integral unit instead of a header drawn beside a terminal.

use gpui_kit::component::{
    ActiveTheme as _, Selectable as _, h_flex,
    label::Label,
    menu::{ContextMenuExt as _, PopupMenu},
    skeleton::Skeleton,
    tab::Tab,
    v_flex,
};
use gpui_kit::prelude::*;
use gpui_kit::{
    AnyElement, App, Context, IntoElement, MouseButton, MouseDownEvent, Render, SharedString,
    ViewElement, Window, div, px, relative,
};

use crate::file_ops::FileDrag;
use crate::i18n::tr;

/// Payload dragged from a pane title to swap panes inside one tab.
#[derive(Clone)]
pub(crate) struct PaneDrag {
    pub tab_id: String,
    pub pane_id: String,
    pub label: SharedString,
}

/// The preview shown while a pane title is dragged.
pub(crate) struct PaneDragGhost {
    pub label: SharedString,
}

impl Render for PaneDragGhost {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let muted = cx.theme().muted_foreground;
        v_flex()
            .id("v1-pane-drag-ghost")
            .w(px(260.0))
            .h(px(150.0))
            .overflow_hidden()
            .rounded(cx.theme().radius_lg)
            .border_1()
            .border_color(cx.theme().primary)
            .bg(cx.theme().popover)
            .opacity(0.82)
            .child(
                Tab::new()
                    .selected(true)
                    .label(self.label.clone())
                    .w_full()
                    .h(px(30.0)),
            )
            .child(
                v_flex()
                    .flex_1()
                    .p_3()
                    .gap_2()
                    .child(
                        div().flex_1().flex().items_center().justify_center().child(
                            Label::new(tr("拖到另一个窗格上"))
                                .text_xs()
                                .text_color(muted),
                        ),
                    )
                    .child(
                        v_flex()
                            .gap_1()
                            .child(Skeleton::new().secondary().w(relative(0.82)).h(px(6.0)))
                            .child(Skeleton::new().secondary().w(relative(0.62)).h(px(6.0)))
                            .child(Skeleton::new().secondary().w(relative(0.74)).h(px(6.0))),
                    ),
            )
    }
}

/// A pane's chrome: one title bar above one content element.
///
/// The shell passes the title, the active flag, the drag payload and the
/// pre-built action buttons; activation and drop stay shell callbacks. This
/// keeps the visual unit together without moving layout knowledge into the
/// terminal element.
type ActivateHandler = Box<dyn Fn(&MouseDownEvent, &mut Window, &mut App) + 'static>;
type DropHandler = Box<dyn Fn(&PaneDrag, &mut Window, &mut App) + 'static>;
type FileDropHandler = Box<dyn Fn(&FileDrag, &mut Window, &mut App) + 'static>;
type TitleContextMenuHandler =
    Box<dyn Fn(PopupMenu, &mut Window, &mut Context<PopupMenu>) -> PopupMenu + 'static>;

pub(crate) struct PaneFrame {
    pane_id: SharedString,
    title: SharedString,
    active: bool,
    drag: Option<PaneDrag>,
    on_activate: Option<ActivateHandler>,
    on_drop: Option<DropHandler>,
    on_file_drop: Option<FileDropHandler>,
    on_title_context_menu: Option<TitleContextMenuHandler>,
    actions: Option<AnyElement>,
    content: AnyElement,
}

impl PaneFrame {
    pub(crate) fn new(pane_id: impl Into<SharedString>, content: impl IntoElement) -> Self {
        Self {
            pane_id: pane_id.into(),
            title: SharedString::default(),
            active: false,
            drag: None,
            on_activate: None,
            on_drop: None,
            on_file_drop: None,
            on_title_context_menu: None,
            actions: None,
            content: content.into_any_element(),
        }
    }

    pub(crate) fn title(mut self, title: impl Into<SharedString>) -> Self {
        self.title = title.into();
        self
    }

    pub(crate) fn active(mut self, active: bool) -> Self {
        self.active = active;
        self
    }

    pub(crate) fn draggable(mut self, drag: PaneDrag) -> Self {
        self.drag = Some(drag);
        self
    }

    pub(crate) fn on_activate(
        mut self,
        listener: impl Fn(&MouseDownEvent, &mut Window, &mut App) + 'static,
    ) -> Self {
        self.on_activate = Some(Box::new(listener));
        self
    }

    pub(crate) fn on_drop(
        mut self,
        listener: impl Fn(&PaneDrag, &mut Window, &mut App) + 'static,
    ) -> Self {
        self.on_drop = Some(Box::new(listener));
        self
    }

    /// A FILES row dropped on the pane hands its path to the shell. The whole
    /// pane (title bar included) is the target: the title bar is part of the
    /// same surface for the user.
    pub(crate) fn on_file_drop(
        mut self,
        listener: impl Fn(&FileDrag, &mut Window, &mut App) + 'static,
    ) -> Self {
        self.on_file_drop = Some(Box::new(listener));
        self
    }

    pub(crate) fn on_title_context_menu(
        mut self,
        listener: impl Fn(PopupMenu, &mut Window, &mut Context<PopupMenu>) -> PopupMenu + 'static,
    ) -> Self {
        self.on_title_context_menu = Some(Box::new(listener));
        self
    }

    pub(crate) fn actions(mut self, actions: impl IntoElement) -> Self {
        self.actions = Some(actions.into_any_element());
        self
    }
}

impl RenderOnce for PaneFrame {
    fn render(self, _window: &mut Window, cx: &mut App) -> impl IntoElement {
        let header_border = if self.active {
            cx.theme().primary
        } else {
            cx.theme().border
        };
        let pane_id = self.pane_id;

        let mut title = div()
            .id(SharedString::from(format!("v1-pane-drag-{pane_id}")))
            .max_w(relative(0.5))
            .truncate()
            .text_xs()
            .child(self.title);
        let mut filler = div()
            .id(SharedString::from(format!("v1-pane-drag-area-{pane_id}")))
            .flex_1()
            .h_full();

        if let Some(drag) = self.drag {
            title = title.on_drag(drag.clone(), |drag, _, _, cx| {
                cx.new(|_| PaneDragGhost {
                    label: drag.label.clone(),
                })
            });
            filler = filler.on_drag(drag, |drag, _, _, cx| {
                cx.new(|_| PaneDragGhost {
                    label: drag.label.clone(),
                })
            });
        }

        let mut header = h_flex()
            .id(SharedString::from(format!("v1-pane-header-{pane_id}")))
            .h(px(27.0))
            .flex_shrink_0()
            .px_2()
            .gap_1()
            .items_center()
            .bg(cx.theme().tab_bar)
            .border_b_1()
            .border_color(header_border)
            .child(title)
            .child(filler);
        if let Some(actions) = self.actions {
            header = header.child(actions);
        }
        if let Some(on_activate) = self.on_activate {
            header = header.on_mouse_down(MouseButton::Left, on_activate);
        }
        let header = if let Some(on_title_context_menu) = self.on_title_context_menu {
            header
                .context_menu(on_title_context_menu)
                .into_any_element()
        } else {
            header.into_any_element()
        };

        let mut root = div()
            .id(SharedString::from(format!("v1-pane-{pane_id}")))
            .flex()
            .flex_col()
            .size_full()
            .min_w_0()
            .min_h_0()
            .overflow_hidden()
            .child(header)
            .child(
                div()
                    .flex_1()
                    .min_h_0()
                    .min_w_0()
                    .overflow_hidden()
                    .child(self.content),
            );
        if let Some(on_drop) = self.on_drop {
            root = root.on_drop::<PaneDrag>(on_drop);
        }
        if let Some(on_file_drop) = self.on_file_drop {
            root = root.on_drop::<FileDrag>(on_file_drop);
        }
        root
    }
}

impl IntoElement for PaneFrame {
    type Element = ViewElement<Self>;

    fn into_element(self) -> Self::Element {
        ViewElement::new(self)
    }
}
