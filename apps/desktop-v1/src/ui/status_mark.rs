//! An entity-backed status dot.
//!
//! A pulsing dot must not repaint the sidebar or the tab bar around it. Each
//! mark is a long-lived child entity: the row renders it directly, so a step
//! of the pulse notifies only the mark. The entity is created in update
//! contexts (`DeckApp::reconcile_marks`), never from a `Render` call, because a
//! child created while its parent renders makes GPUI rebuild the parent on
//! every child notification.
//!
//! The row passes a resolved colour on every frame; an unchanged spec costs no
//! repaint.

use gpui_kit::prelude::*;
use gpui_kit::{Context, Hsla, IntoElement, Render, Task, Window, div, px};

use super::motion::{StatusMotion, StatusPhase};

/// Everything that decides what a mark draws.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct StatusMarkSpec {
    /// Resolved against the gpui-kit theme by the row.
    pub color: Hsla,
    /// Separates the signal colour from active-row and sidebar backgrounds.
    pub outline: Hsla,
    pub motion: StatusMotion,
    pub diameter: f32,
}

/// A mark's own view. It owns the step clock and, while it animates, asks only
/// itself to repaint at each step.
pub struct StatusMarkView {
    spec: StatusMarkSpec,
    animate: bool,
    step: u64,
    task: Option<Task<()>>,
}

impl StatusMarkView {
    pub fn new(spec: StatusMarkSpec, animate: bool, cx: &mut Context<Self>) -> Self {
        let mut view = Self {
            spec,
            animate,
            step: 0,
            task: None,
        };
        view.restart(cx);
        view
    }

    /// Adopt what the row asked for. An unchanged spec is free; a timing
    /// change restarts the clock, and any visible change repaints the mark.
    pub fn set(&mut self, spec: StatusMarkSpec, animate: bool, cx: &mut Context<Self>) {
        if self.spec == spec && self.animate == animate {
            return;
        }
        let timing = self.spec.motion != spec.motion || self.animate != animate;
        self.spec = spec;
        self.animate = animate;
        if timing {
            self.step = 0;
            self.restart(cx);
        }
        cx.notify();
    }

    fn motion(&self) -> StatusMotion {
        if self.animate {
            self.spec.motion
        } else {
            StatusMotion::Steady
        }
    }

    fn restart(&mut self, cx: &mut Context<Self>) {
        self.task = None;
        let Some(interval) = self.motion().step() else {
            return;
        };
        self.task = Some(cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(interval).await;
                let updated = this.update(cx, |view, cx| {
                    view.step = view.step.wrapping_add(1);
                    cx.notify();
                });
                if updated.is_err() {
                    break;
                }
            }
        }));
    }
}

impl Render for StatusMarkView {
    fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        let phase = if self.animate && self.spec.motion != StatusMotion::Steady {
            self.spec.motion.sample(self.step)
        } else {
            StatusPhase::SETTLED
        };
        let signal_diameter = (self.spec.diameter - 2.0).max(1.0);
        div()
            .size(px(self.spec.diameter))
            .flex_shrink_0()
            .flex()
            .items_center()
            .justify_center()
            .rounded_full()
            .bg(self.spec.outline)
            .child(
                div()
                    .size(px(signal_diameter))
                    .rounded_full()
                    .bg(self.spec.color)
                    .opacity(phase.opacity),
            )
    }
}
