//! Theme-driven motion: enter transitions for small floating surfaces.
//!
//! Motion is display data (a [`MotionSpec`] on the theme) plus three gates
//! that the theme does not control: the operating system's reduced-motion
//! setting, a software rasterizer (every animated frame is a full-window CPU
//! repaint) and the frame-budget degradation in `CobDeckApp`. All of them can
//! only turn transitions *off*; none changes what an element looks like once
//! it is settled, so disabling motion never changes function or readability.
//!
//! Only floating, short-lived surfaces use this: the command palette and a
//! dropdown menu fade (and rise a few pixels) when they mount. Terminals,
//! editors, lists and dialogs deliberately have no motion — the terminal is a
//! correctness surface and the lists are virtualised.

use std::rc::Rc;
use std::time::Duration;

use gpui::{Animation, AnimationExt, AnyElement, ElementId, IntoElement, Styled, px};

use crate::theme::{MotionEasing, MotionSpec};

/// P95 element-construction budget, in milliseconds. Above this the app
/// degrades motion automatically (see `CobDeckApp::record_frame_time`).
pub const FRAME_BUDGET_MS: f64 = 8.0;

/// `true` when transitions must not run: forced by `COBDECK_REDUCE_MOTION`, or
/// because the operating system asks applications to reduce animation.
///
/// Read once per process: the Windows setting only changes through the System
/// settings page, and a restart is an acceptable way to pick it up.
pub fn reduced_motion() -> bool {
    static REDUCED: std::sync::LazyLock<bool> = std::sync::LazyLock::new(|| {
        std::env::var_os(cob_brand::REDUCE_MOTION_ENV).is_some() || !os_animations_enabled()
    });
    *REDUCED
}

/// The OS "show animations in Windows" switch (`SPI_GETCLIENTAREAANIMATION`).
/// Other platforms have no equivalent wired yet, so motion stays available.
#[cfg(target_os = "windows")]
fn os_animations_enabled() -> bool {
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        SPI_GETCLIENTAREAANIMATION, SystemParametersInfoW,
    };

    let mut enabled: i32 = 1;
    let ok = unsafe {
        SystemParametersInfoW(
            SPI_GETCLIENTAREAANIMATION,
            0,
            std::ptr::addr_of_mut!(enabled).cast(),
            0,
        )
    };
    ok != 0 && enabled != 0
}

#[cfg(not(target_os = "windows"))]
fn os_animations_enabled() -> bool {
    true
}

/// The three gates combined: transitions may run only when the user or the
/// operating system has not asked for reduced motion, the renderer is not a
/// software rasterizer and the frame-budget gate has not degraded motion.
///
/// [`animation`] only sees the theme's spec, so every caller that turns a
/// `MotionSpec` into an animation must pass the gates through this predicate
/// first (`CobDeckApp::enter_animation` is the only such caller).
pub fn transitions_allowed(reduced_motion: bool, software_renderer: bool, degraded: bool) -> bool {
    !(reduced_motion || software_renderer || degraded)
}

/// Build the theme's animation, or `None` when motion is off.
pub fn animation(spec: MotionSpec) -> Option<Animation> {
    if !spec.enabled || spec.duration_ms == 0 {
        return None;
    }
    let duration = Duration::from_millis(u64::from(spec.duration_ms));
    let easing: Rc<dyn Fn(f32) -> f32> = match spec.easing {
        MotionEasing::Linear => Rc::new(gpui::linear),
        MotionEasing::EaseIn => Rc::new(gpui::quadratic),
        MotionEasing::EaseOut => Rc::new(gpui::ease_out_quint()),
        MotionEasing::EaseInOut => Rc::new(gpui::ease_in_out),
        // GPUI asserts the easing output stays in 0..=1, so a real spring
        // overshoot is not expressible. A quintic settle is the closest safe
        // curve: fast, then decelerating into place.
        MotionEasing::Spring => Rc::new(gpui::ease_out_quint()),
    };
    Some(Animation::new(duration).with_easing(move |delta| easing(delta)))
}

/// Fade an element in over the theme's motion spec. With no animation (theme,
/// OS or budget gate turned motion off) the element is returned unchanged.
pub fn fade_in<E>(el: E, id: impl Into<ElementId>, animation: Option<Animation>) -> AnyElement
where
    E: Styled + IntoElement + 'static,
{
    match animation {
        Some(animation) => el
            .with_animation(id, animation, |el, delta| el.opacity(delta))
            .into_any_element(),
        None => el.into_any_element(),
    }
}

/// Fade an element out over the theme's motion spec.
pub fn fade_out<E>(el: E, id: impl Into<ElementId>, animation: Option<Animation>) -> AnyElement
where
    E: Styled + IntoElement + 'static,
{
    match animation {
        Some(animation) => el
            .with_animation(id, animation, |el, delta| el.opacity(1.0 - delta))
            .into_any_element(),
        None => el.into_any_element(),
    }
}

/// Slide a right-side drawer in from beyond its right edge. The caller clips
/// the moving container so the off-screen portion is never painted elsewhere.
pub fn slide_in_right<E>(
    el: E,
    id: impl Into<ElementId>,
    animation: Option<Animation>,
    distance: f32,
) -> AnyElement
where
    E: Styled + IntoElement + 'static,
{
    match animation {
        Some(animation) => el
            .with_animation(id, animation, move |el, delta| {
                el.relative()
                    .left(px(distance * (1.0 - delta)))
                    .opacity(delta)
            })
            .into_any_element(),
        None => el.into_any_element(),
    }
}

/// Reverse [`slide_in_right`] while the caller keeps the element mounted.
pub fn slide_out_right<E>(
    el: E,
    id: impl Into<ElementId>,
    animation: Option<Animation>,
    distance: f32,
) -> AnyElement
where
    E: Styled + IntoElement + 'static,
{
    match animation {
        Some(animation) => el
            .with_animation(id, animation, move |el, delta| {
                el.relative()
                    .left(px(distance * delta))
                    .opacity(1.0 - delta)
            })
            .into_any_element(),
        None => el.into_any_element(),
    }
}

/// Fade in and lift 6 px into place. Used by the command palette and dropdown
/// menus; the offset is visual only (`position: relative`), so no sibling
/// moves.
pub fn rise_in<E>(el: E, id: impl Into<ElementId>, animation: Option<Animation>) -> AnyElement
where
    E: Styled + IntoElement + 'static,
{
    match animation {
        Some(animation) => el
            .with_animation(id, animation, |el, delta| {
                el.relative().top(px((1.0 - delta) * 6.0)).opacity(delta)
            })
            .into_any_element(),
        None => el.into_any_element(),
    }
}

#[cfg(test)]
mod tests {
    use super::{animation, reduced_motion, transitions_allowed};
    use crate::theme::{MotionEasing, MotionSpec};

    #[test]
    fn a_disabled_or_instant_spec_produces_no_animation() {
        assert!(animation(MotionSpec::default()).is_some());
        assert!(
            animation(MotionSpec {
                enabled: false,
                ..MotionSpec::default()
            })
            .is_none()
        );
        assert!(
            animation(MotionSpec {
                duration_ms: 0,
                ..MotionSpec::default()
            })
            .is_none()
        );
    }

    #[test]
    fn every_easing_key_is_accepted() {
        for easing in [
            MotionEasing::Linear,
            MotionEasing::EaseIn,
            MotionEasing::EaseOut,
            MotionEasing::EaseInOut,
            MotionEasing::Spring,
        ] {
            let spec = MotionSpec {
                easing,
                ..MotionSpec::default()
            };
            assert_eq!(MotionEasing::from_key(easing.key()), Some(easing));
            assert!(animation(spec).is_some(), "{easing:?}");
        }
    }

    /// The gate is a plain read; this asserts it does not panic and stays
    /// stable within one process.
    #[test]
    fn the_reduced_motion_gate_is_stable() {
        assert_eq!(reduced_motion(), reduced_motion());
    }

    /// Any single gate is enough to switch transitions off; only the all-clear
    /// combination lets them run.
    #[test]
    fn any_gate_alone_switches_transitions_off() {
        assert!(transitions_allowed(false, false, false));
        assert!(!transitions_allowed(true, false, false));
        assert!(!transitions_allowed(false, true, false));
        assert!(!transitions_allowed(false, false, true));
        assert!(!transitions_allowed(true, true, true));
    }
}
