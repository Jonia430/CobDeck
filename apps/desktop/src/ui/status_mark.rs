//! A status mark: an entity-backed indicator whose motion and presentation are
//! separate.
//!
//! The sidebar and tab bar used to build a blinking dot inline, so every pulse
//! invalidated the owning column. Each mark is now a long-lived
//! [`StatusMarkView`]: the row renders the entity directly, so GPUI refreshes
//! only that child view and the row around it stays cached.
//!
//! Two axes are deliberately independent:
//! - [`StatusMotion`] (in `ui/motion.rs`) says how the mark changes over time;
//! - [`StatusForm`] says what is drawn. The built-in `Dot` is today's
//!   indicator; `Custom` lets a new presentation render anything from the
//!   [`StatusPaint`] (tone, phase, theme).
//!
//! The entity must be created outside a `Render` call (a child created during
//! its parent's render makes GPUI rebuild the parent on every child notify).
//! `app/columns.rs` reconciles the per-row entities on app changes, and rows
//! only update their spec.

use std::rc::Rc;

use gpui::{
    AnyElement, AppContext, Context, Entity, IntoElement, Render, Styled, Task, Window, div, px,
};

use crate::theme::{self, ThemeSnapshot, Tone};
use crate::ui::motion::{StatusMotion, StatusPhase};

/// Test-only paint counter: proves a pulse repaints the mark itself.
#[cfg(test)]
pub(super) static MARK_RENDERS: std::sync::atomic::AtomicUsize =
    std::sync::atomic::AtomicUsize::new(0);

/// Everything a form may read when it paints one sample of a mark.
pub(crate) struct StatusPaint<'a> {
    pub tone: Tone,
    pub phase: StatusPhase,
    pub theme: &'a ThemeSnapshot,
}

/// What a mark draws at one phase. Implement this for a new presentation (an
/// orb, an icon, a label, a progress ring…); the mark's timing, entity
/// lifecycle and row API stay unchanged.
pub(crate) trait StatusFormRender: 'static {
    fn render(&self, paint: StatusPaint<'_>) -> AnyElement;
}

/// A built-in or caller-supplied presentation.
#[derive(Clone)]
pub(crate) enum StatusForm {
    /// A round dot: the current session and tab indicator.
    Dot { diameter: f32 },
    /// A presentation supplied by the caller. Reuse the same `Rc` across
    /// frames; equality is by pointer, so a fresh `Rc` re-renders the mark.
    /// This is the extension point for forms beyond the built-in dot; no
    /// in-tree row uses it yet.
    #[allow(dead_code)]
    Custom(Rc<dyn StatusFormRender>),
}

impl PartialEq for StatusForm {
    fn eq(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::Dot { diameter: left }, Self::Dot { diameter: right }) => left == right,
            (Self::Custom(left), Self::Custom(right)) => Rc::ptr_eq(left, right),
            _ => false,
        }
    }
}

impl StatusForm {
    fn render(&self, paint: StatusPaint<'_>) -> AnyElement {
        match self {
            Self::Dot { diameter } => div()
                .size(px(*diameter))
                .flex_shrink_0()
                .rounded_full()
                .bg(gpui::rgba(paint.theme.tone(paint.tone)))
                .opacity(paint.phase.opacity)
                .into_any_element(),
            Self::Custom(form) => form.render(paint),
        }
    }
}

/// Everything that decides what a mark looks like.
#[derive(Clone, PartialEq)]
pub(crate) struct StatusMarkSpec {
    pub tone: Tone,
    pub motion: StatusMotion,
    pub form: StatusForm,
    /// The theme snapshot the tone was chosen against. A theme change bumps
    /// the revision, so the mark re-renders even when the tone is unchanged.
    pub theme_revision: u64,
}

impl StatusMarkSpec {
    pub(crate) fn dot(
        tone: Tone,
        motion: StatusMotion,
        theme_revision: u64,
        diameter: f32,
    ) -> Self {
        Self {
            tone,
            motion,
            form: StatusForm::Dot { diameter },
            theme_revision,
        }
    }
}

/// A steady placeholder for a mark that has not been given a row yet.
pub(crate) fn placeholder(cx: &mut impl AppContext) -> Entity<StatusMarkView> {
    let spec = StatusMarkSpec::dot(Tone::Muted, StatusMotion::Steady, 0, 6.0);
    cx.new(|cx| StatusMarkView::new(spec, false, cx))
}

/// A mark's own view. It owns the step clock and, while the mark animates,
/// asks only itself to repaint at each step.
pub(crate) struct StatusMarkView {
    spec: StatusMarkSpec,
    animate: bool,
    step: u64,
    task: Option<Task<()>>,
}

impl StatusMarkView {
    pub(crate) fn new(spec: StatusMarkSpec, animate: bool, cx: &mut Context<Self>) -> Self {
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
    pub(crate) fn set(&mut self, spec: StatusMarkSpec, animate: bool, cx: &mut Context<Self>) {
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
        #[cfg(test)]
        MARK_RENDERS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let phase = if self.animate && self.spec.motion != StatusMotion::Steady {
            self.spec.motion.sample(self.step)
        } else {
            StatusPhase::SETTLED
        };
        let theme = theme::snapshot();
        self.spec.form.render(StatusPaint {
            tone: self.spec.tone,
            phase,
            theme: &theme,
        })
    }
}

#[cfg(test)]
mod tests {
    use std::{cell::Cell, rc::Rc, time::Duration};

    use gpui::{
        AppContext, Context, IntoElement, ParentElement, Render, Styled, TestAppContext, Window,
        div, px,
    };

    use super::{StatusForm, StatusMarkSpec, StatusMarkView};
    use crate::theme::Tone;
    use crate::ui::motion::StatusMotion;

    #[test]
    fn the_same_visible_spec_updates_nothing() {
        let spec = StatusMarkSpec::dot(Tone::Warn, StatusMotion::WORKING, 3, 6.0);
        assert!(spec == spec.clone());

        let moved_on = StatusMarkSpec::dot(Tone::Warn, StatusMotion::WORKING, 4, 6.0);
        assert!(spec != moved_on, "a theme change must repaint");
    }

    #[test]
    fn a_custom_form_compares_by_its_handle() {
        struct Empty;
        impl super::StatusFormRender for Empty {
            fn render(&self, _paint: super::StatusPaint<'_>) -> gpui::AnyElement {
                gpui::div().into_any_element()
            }
        }
        let form = Rc::new(Empty);
        assert!(StatusForm::Custom(form.clone()) == StatusForm::Custom(form.clone()));
        assert!(
            StatusForm::Custom(form.clone()) != StatusForm::Custom(Rc::new(Empty)),
            "a fresh handle is a different form"
        );
    }

    struct Model;

    impl Render for Model {
        fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
            div()
        }
    }

    struct ObservedChild {
        renders: Rc<Cell<usize>>,
    }

    impl Render for ObservedChild {
        fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
            self.renders.set(self.renders.get().saturating_add(1));
            div().size(px(6.0))
        }
    }

    struct ObservingParent {
        model: gpui::Entity<Model>,
        child: Rc<std::cell::RefCell<Option<gpui::Entity<ObservedChild>>>>,
        renders: Rc<Cell<usize>>,
        _observation: gpui::Subscription,
    }

    impl ObservingParent {
        fn new(
            model: gpui::Entity<Model>,
            renders: Rc<Cell<usize>>,
            child_renders: Rc<Cell<usize>>,
            cx: &mut Context<Self>,
        ) -> Self {
            let child: Rc<std::cell::RefCell<Option<gpui::Entity<ObservedChild>>>> =
                Rc::new(std::cell::RefCell::new(None));
            let observed_child = child.clone();
            let observed_renders = child_renders.clone();
            let observation = cx.observe(&model, move |_, _, cx| {
                if observed_child.borrow().is_none() {
                    let created = cx.new(|_| ObservedChild {
                        renders: observed_renders.clone(),
                    });
                    *observed_child.borrow_mut() = Some(created);
                }
                cx.notify();
            });
            Self {
                model,
                child,
                renders,
                _observation: observation,
            }
        }
    }

    impl Render for ObservingParent {
        fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
            self.renders.set(self.renders.get().saturating_add(1));
            let child = self.child.borrow().clone();
            div().w(px(40.0)).h(px(40.0)).children(child)
        }
    }

    /// `app/columns.rs` creates the mark entities from an observer, not from a
    /// row's `Render`. A child created there must still notify alone.
    #[gpui::test]
    fn a_child_created_by_an_observer_notifies_alone(cx: &mut TestAppContext) {
        let parent_renders = Rc::new(Cell::new(0));
        let child_renders = Rc::new(Cell::new(0));
        let window = cx.open_window(gpui::size(px(40.0), px(40.0)), {
            let parent_renders = parent_renders.clone();
            let child_renders = child_renders.clone();
            move |_, cx| {
                let model = cx.new(|_| Model);
                ObservingParent::new(model, parent_renders, child_renders, cx)
            }
        });
        window
            .update(cx, |_, window, cx| window.draw(cx).clear(cx))
            .unwrap();
        cx.run_until_parked();

        window
            .update(cx, |parent, _, cx| {
                parent.model.update(cx, |_, cx| cx.notify());
            })
            .unwrap();
        cx.run_until_parked();
        window
            .update(cx, |_, window, cx| window.draw(cx).clear(cx))
            .unwrap();
        cx.run_until_parked();

        let parent_before = parent_renders.get();
        let child_before = child_renders.get();
        assert!(child_before >= 1, "the observer created and drew the child");

        window
            .update(cx, |parent, _, cx| {
                let child = parent
                    .child
                    .borrow()
                    .clone()
                    .expect("the observer created the child");
                child.update(cx, |_, cx| cx.notify());
            })
            .unwrap();
        cx.run_until_parked();
        window
            .update(cx, |_, window, cx| window.draw(cx).clear(cx))
            .unwrap();
        cx.run_until_parked();

        assert!(child_renders.get() > child_before);
        assert_eq!(parent_renders.get(), parent_before);
    }

    struct Probe {
        mark: gpui::Entity<StatusMarkView>,
        renders: Rc<Cell<usize>>,
    }

    impl Render for Probe {
        fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
            self.renders.set(self.renders.get().saturating_add(1));
            div().w(px(40.0)).h(px(40.0)).child(self.mark.clone())
        }
    }

    /// The point of the entity boundary: stepping the pulse must repaint the
    /// mark, not rebuild the row (or the column) that contains it.
    #[gpui::test]
    fn a_pulse_repaints_only_the_mark(cx: &mut TestAppContext) {
        use std::sync::atomic::Ordering;

        let renders = Rc::new(Cell::new(0));
        let window = cx.open_window(gpui::size(px(40.0), px(40.0)), {
            let renders = renders.clone();
            move |_, cx| {
                // Created outside the parent's render: a child created during
                // its parent's render would rebuild the parent on every notify.
                let mark = cx.new(|cx| {
                    StatusMarkView::new(
                        StatusMarkSpec::dot(Tone::Warn, StatusMotion::WORKING, 0, 6.0),
                        true,
                        cx,
                    )
                });
                Probe { mark, renders }
            }
        });
        window
            .update(cx, |_, window, cx| window.draw(cx).clear(cx))
            .unwrap();
        cx.run_until_parked();
        let before = renders.get();
        let marks = super::MARK_RENDERS.load(Ordering::Relaxed);
        assert!(before >= 1, "the probe rendered its first frame");
        assert!(marks >= 1, "the mark rendered its first frame");

        cx.executor().advance_clock(Duration::from_millis(180));
        cx.run_until_parked();
        window
            .update(cx, |_, window, cx| window.draw(cx).clear(cx))
            .unwrap();
        cx.run_until_parked();

        assert!(
            super::MARK_RENDERS.load(Ordering::Relaxed) > marks,
            "the pulse must repaint the mark"
        );
        assert_eq!(
            renders.get(),
            before,
            "a pulse must not rebuild the row around the mark"
        );
    }
}
