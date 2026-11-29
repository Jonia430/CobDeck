//! Theme-driven motion: enter transitions for small floating surfaces.
//!
//! Motion is display data (a [`MotionSpec`] on the theme) plus gates that the
//! theme does not control: the operating system's reduced-motion setting, a
//! software rasterizer (every animated frame is a full-window CPU repaint) and
//! the frame-budget degradation in `CobDeckApp`. They can only turn motion
//! *off*; none changes what an element looks like once it is settled, so
//! disabling motion never changes function or readability.
//!
//! The software-renderer gate applies to the enter transitions only. A status
//! mark's pulse is the one signal that an agent is busy, so a machine without
//! a GPU (a Windows VM on WARP) still blinks it — with a slower sample cadence,
//! because each step there really is a full-window CPU repaint. The
//! reduced-motion setting and the measured frame budget still stop it (see
//! [`status_motion_allowed`]).
//!
//! Only floating, short-lived surfaces use the enter transitions: the command
//! palette and a dropdown menu fade (and rise a few pixels) when they mount.
//! Terminals, editors, lists and dialogs deliberately have none — the terminal
//! is a correctness surface and the lists are virtualised.
//!
//! The one non-floating exception is the status indicators' [`StatusMotion`].
//! Its presentation lives in `ui/status_mark.rs`, which renders each mark from
//! its own entity so a pulse repaints the mark, not the list or tab around it.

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

/// Whether a status mark may pulse. Unlike an enter transition, the pulse is
/// the only signal that an agent is busy, and it exists solely while an agent
/// works, so a software rasterizer does not switch it off: a Windows VM on
/// WARP keeps the working dot blinking. The cost is bounded by sampling the
/// pulse more slowly there ([`StatusMotion::working`]) and by the remaining
/// gates, which the caller passes in: reduced motion and the measured
/// frame-budget degradation.
pub fn status_motion_allowed(reduced_motion: bool, degraded: bool) -> bool {
    !(reduced_motion || degraded)
}

/// Whether the theme asks for motion at all: disabled, or a zero duration,
/// means none. This is the rule [`animation`] applies, shared so the status
/// pulse follows the same theme switch.
pub fn motion_enabled(spec: MotionSpec) -> bool {
    spec.enabled && spec.duration_ms > 0
}

/// Build the theme's animation, or `None` when motion is off.
pub fn animation(spec: MotionSpec) -> Option<Animation> {
    if !motion_enabled(spec) {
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

/// How a status mark moves, independent of how it is drawn. A form (a dot
/// today, anything a `StatusForm` draws later) lives in `ui/status_mark.rs`;
/// adding a motion here does not touch the rows that use it.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum StatusMotion {
    /// A settled mark: no timer, full opacity.
    Steady,
    /// Oscillating opacity, sampled in fixed steps rather than every frame.
    Pulse {
        period_ms: u64,
        low: f32,
        high: f32,
        step_ms: u64,
    },
}

impl StatusMotion {
    /// A working agent's pulse, at ELYTerminal's 80 ms status-mark cadence.
    pub(crate) const WORKING: Self = Self::Pulse {
        period_ms: 900,
        low: 0.28,
        high: 1.0,
        step_ms: 80,
    };

    /// The same pulse on a software rasterizer. Every step there is a
    /// full-window CPU repaint (about 23 ms on a measured Hyper-V VM), so it
    /// samples every 150 ms — still six samples per 900 ms period, so the
    /// blink reads the same, at less than half the repaint cost.
    pub(crate) const WORKING_SOFTWARE: Self = Self::Pulse {
        period_ms: 900,
        low: 0.28,
        high: 1.0,
        step_ms: 150,
    };

    /// The working pulse at this renderer's cadence.
    pub(crate) fn working(software: bool) -> Self {
        if software {
            Self::WORKING_SOFTWARE
        } else {
            Self::WORKING
        }
    }

    /// How long between samples; `None` when the motion never changes.
    pub(crate) fn step(self) -> Option<Duration> {
        match self {
            Self::Steady => None,
            Self::Pulse { step_ms, .. } => Some(Duration::from_millis(step_ms.max(1))),
        }
    }

    /// The phase at `step` samples from the start of the motion.
    pub(crate) fn sample(self, step: u64) -> StatusPhase {
        match self {
            Self::Steady => StatusPhase::SETTLED,
            Self::Pulse {
                period_ms,
                low,
                high,
                step_ms,
            } => {
                let period = period_ms.max(1);
                let elapsed = step.saturating_mul(step_ms.max(1)) % period;
                let progress = elapsed as f32 / period as f32;
                let eased = gpui::ease_in_out(progress);
                StatusPhase {
                    opacity: low + (high - low) * eased,
                    progress: eased,
                }
            }
        }
    }
}

/// One sample of a [`StatusMotion`], handed to a status form at paint time.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct StatusPhase {
    pub opacity: f32,
    /// Normalized, eased progress through the motion's period.
    pub progress: f32,
}

impl StatusPhase {
    pub(crate) const SETTLED: Self = Self {
        opacity: 1.0,
        progress: 1.0,
    };
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::{
        StatusMotion, StatusPhase, animation, motion_enabled, reduced_motion,
        status_motion_allowed, transitions_allowed,
    };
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

    /// The status pulse is not gated by the software renderer — a Windows VM
    /// must still blink a working agent — but reduced motion and the measured
    /// frame budget keep their veto.
    #[test]
    fn the_status_pulse_only_follows_reduced_motion_and_the_budget() {
        assert!(status_motion_allowed(false, false));
        assert!(!status_motion_allowed(true, false));
        assert!(!status_motion_allowed(false, true));
        assert!(!status_motion_allowed(true, true));
    }

    /// The theme switch and the zero-duration rule read the same way for the
    /// pulse as for an enter transition.
    #[test]
    fn the_theme_switch_applies_to_both_kinds_of_motion() {
        assert!(motion_enabled(MotionSpec::default()));
        assert!(!motion_enabled(MotionSpec {
            enabled: false,
            ..MotionSpec::default()
        }));
        assert!(!motion_enabled(MotionSpec {
            duration_ms: 0,
            ..MotionSpec::default()
        }));
    }

    /// The software cadence keeps the period, the bounds and the blink; only
    /// the sample step changes, so the dot still lights up fully.
    #[test]
    fn the_software_pulse_keeps_the_blink_and_slows_the_samples() {
        assert_eq!(
            StatusMotion::WORKING_SOFTWARE.step(),
            Some(Duration::from_millis(150))
        );
        assert_eq!(StatusMotion::working(false), StatusMotion::WORKING);
        assert_eq!(StatusMotion::working(true), StatusMotion::WORKING_SOFTWARE);

        let mut low = f32::MAX;
        let mut high = f32::MIN;
        for step in 0..6 {
            let phase = StatusMotion::WORKING_SOFTWARE.sample(step);
            assert!((0.28..=1.0).contains(&phase.opacity), "{phase:?}");
            low = low.min(phase.opacity);
            high = high.max(phase.opacity);
        }
        assert!((low - 0.28).abs() < 0.001, "the pulse still dims: {low}");
        assert!(high > 0.94, "the pulse still lights the dot: {high}");
    }

    #[test]
    fn the_working_pulse_steps_between_its_bounds() {
        let motion = StatusMotion::WORKING;
        assert_eq!(motion.step(), Some(Duration::from_millis(80)));
        assert_eq!(StatusMotion::Steady.step(), None);
        assert_eq!(StatusMotion::Steady.sample(7), StatusPhase::SETTLED);

        let start = motion.sample(0);
        assert!((start.opacity - 0.28).abs() < 0.001, "{start:?}");
        let mut peak = 0.0_f32;
        for step in 0..200 {
            let phase = motion.sample(step);
            assert!((0.28..=1.0).contains(&phase.opacity), "{phase:?}");
            peak = peak.max(phase.opacity);
        }
        assert!(peak > 0.999, "the pulse reaches full opacity: {peak}");
    }
}
