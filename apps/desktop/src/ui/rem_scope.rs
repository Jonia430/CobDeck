//! Render a subtree at a fixed rem size.
//!
//! The window's rem base scales the interface font (`settings.ui_font_size`).
//! Dialogs and popups must not grow with it: their cards have fixed pixel
//! widths and row heights, so scaled text would crowd and clip, and the
//! Settings dialog would reflow while the user is adjusting the very setting.
//!
//! GPUI resolves rem-based styles (`.text_sm()`, `ui::ui_size`, `rems(..)`)
//! during request-layout, prepaint and paint, reading `Window::rem_size()`.
//! [`RemScope`] pins that value for its whole subtree in all three passes, so
//! wrapped dialogs always render at [`cob_config::UI_REM_BASE`] while the
//! shell behind them follows the setting.
//!
//! `deferred` children are prepainted in a later pass, after the scope's own
//! call has returned; wrap the deferred *content* (not the `deferred` itself)
//! so the scope still owns that pass.

use std::panic::Location;

use gpui::{
    App, Bounds, Element, ElementId, GlobalElementId, InspectorElementId, IntoElement, LayoutId,
    Pixels, Window, px,
};

pub struct RemScope<E> {
    rem: Pixels,
    child: E,
}

/// Pin a dialog or popup subtree to the reference interface size.
pub fn dialog<E: IntoElement>(child: E) -> RemScope<E::Element> {
    RemScope {
        rem: px(cob_config::UI_REM_BASE),
        child: child.into_element(),
    }
}

impl<E: Element> IntoElement for RemScope<E> {
    type Element = Self;

    fn into_element(self) -> Self::Element {
        self
    }
}

impl<E: Element> Element for RemScope<E> {
    type RequestLayoutState = E::RequestLayoutState;
    type PrepaintState = E::PrepaintState;

    /// The wrapper stays invisible to element-id paths: forwarding the
    /// child's id here would push it twice and shift every stateful child's
    /// global id.
    fn id(&self) -> Option<ElementId> {
        None
    }

    fn source_location(&self) -> Option<&'static Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        id: Option<&GlobalElementId>,
        inspector_id: Option<&InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, Self::RequestLayoutState) {
        let rem = self.rem;
        window.with_rem_size(Some(rem), |window| {
            self.child.request_layout(id, inspector_id, window, cx)
        })
    }

    fn prepaint(
        &mut self,
        id: Option<&GlobalElementId>,
        inspector_id: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        request_layout: &mut Self::RequestLayoutState,
        window: &mut Window,
        cx: &mut App,
    ) -> Self::PrepaintState {
        let rem = self.rem;
        window.with_rem_size(Some(rem), |window| {
            self.child
                .prepaint(id, inspector_id, bounds, request_layout, window, cx)
        })
    }

    fn paint(
        &mut self,
        id: Option<&GlobalElementId>,
        inspector_id: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        request_layout: &mut Self::RequestLayoutState,
        prepaint: &mut Self::PrepaintState,
        window: &mut Window,
        cx: &mut App,
    ) {
        let rem = self.rem;
        window.with_rem_size(Some(rem), |window| {
            self.child.paint(
                id,
                inspector_id,
                bounds,
                request_layout,
                prepaint,
                window,
                cx,
            )
        });
    }
}
