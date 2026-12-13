//! An entity-backed visibility toggle for masked inputs.
//!
//! gpui-kit's built-in mask toggle draws the *action* (an open eye while the
//! text is hidden, a slashed eye while it is visible), which reads backwards
//! when the icon is taken as the current state. This toggle draws the **state**
//! instead: a slashed eye while the text is hidden, an open eye while it is
//! visible. It is an entity so the input state's notification repaints only the
//! button, and it is created in update contexts, never from a render.

use gpui_kit::assets::IconName;
use gpui_kit::component::{
    Sizable as _,
    button::{Button, ButtonVariants as _},
    input::InputState,
};
use gpui_kit::{Context, Entity, IntoElement, Render, SharedString, Subscription, Window};

use crate::i18n::tr;

pub struct PasswordToggle {
    id: SharedString,
    input: Entity<InputState>,
    _observed: Subscription,
}

impl PasswordToggle {
    pub fn new(
        id: impl Into<SharedString>,
        input: Entity<InputState>,
        cx: &mut Context<Self>,
    ) -> Self {
        let observed = cx.observe(&input, |_, _, cx| cx.notify());
        Self {
            id: id.into(),
            input,
            _observed: observed,
        }
    }
}

impl Render for PasswordToggle {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let masked = self.input.read(cx).presentation().is_masked();
        let label = if masked {
            tr("显示密码")
        } else {
            tr("隐藏密码")
        };
        let input = self.input.clone();
        Button::new(self.id.clone())
            .xsmall()
            .text()
            .icon(if masked {
                IconName::EyeOff
            } else {
                IconName::Eye
            })
            .accessibility_label(label)
            .on_click(cx.listener(move |_, _, window, cx| {
                input.update(cx, |state, cx| state.toggle_masked(window, cx));
            }))
    }
}
