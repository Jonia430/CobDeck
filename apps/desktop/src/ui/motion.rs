//! Status-dot motion and the two gates that may switch it off.
//!
//! The terminal, editor and lists have no ambient animation; the only moving
//! chrome is the status dot of an agent that is working. A pulsing dot is a
//! correctness signal (the turn is still running), so a software rasteriser
//! keeps it, at a slower sample cadence, while reduced motion and the user's
//! "status motion" setting stop it entirely.
//!
//! The cadence is sampled in fixed steps rather than every frame: a pulse must
//! not turn an idle window into a continuous repaint.

use std::time::Duration;

use gpui_kit::ease_in_out;

use crate::prefs::StatusMotionMode;

/// How a status dot moves. Independent of what it looks like.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum StatusMotion {
    /// A settled dot: no timer, full opacity.
    Steady,
    /// Oscillating opacity, sampled in fixed steps.
    Pulse {
        period_ms: u64,
        low: f32,
        high: f32,
        step_ms: u64,
    },
}

impl StatusMotion {
    /// A working agent's pulse: 80 ms samples over a 900 ms period, matching
    /// the 0.x status mark so both shells read the same.
    pub const WORKING: Self = Self::Pulse {
        period_ms: 900,
        low: 0.28,
        high: 1.0,
        step_ms: 80,
    };

    /// The same pulse on a software rasteriser, where every step is a
    /// full-window CPU repaint. Six samples per period still read as a blink.
    pub const WORKING_SOFTWARE: Self = Self::Pulse {
        period_ms: 900,
        low: 0.28,
        high: 1.0,
        step_ms: 150,
    };

    /// The working pulse at this renderer's cadence.
    pub fn working(software: bool) -> Self {
        if software {
            Self::WORKING_SOFTWARE
        } else {
            Self::WORKING
        }
    }

    /// How long between samples; `None` when the motion never changes.
    pub fn step(self) -> Option<Duration> {
        match self {
            Self::Steady => None,
            Self::Pulse { step_ms, .. } => Some(Duration::from_millis(step_ms.max(1))),
        }
    }

    /// The phase at `step` samples from the start of the motion.
    pub fn sample(self, step: u64) -> StatusPhase {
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
                let eased = ease_in_out(progress);
                StatusPhase {
                    opacity: low + (high - low) * eased,
                }
            }
        }
    }
}

/// One sample of a [`StatusMotion`].
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct StatusPhase {
    pub opacity: f32,
}

impl StatusPhase {
    pub const SETTLED: Self = Self { opacity: 1.0 };
}

/// Whether a working dot may pulse under the user's status-motion mode.
///
/// `COBDECK_REDUCE_MOTION` is an explicit switch and wins over every mode.
/// The Windows "show animations" setting gates only [`StatusMotionMode::System`]:
/// Windows Server ships with it off, and `Always` keeps the running-turn
/// signal there. The status dots are the only ambient motion, so there is no
/// theme animation spec to consult.
pub fn status_motion_allowed(mode: StatusMotionMode, env_reduced: bool, os_reduced: bool) -> bool {
    match mode {
        StatusMotionMode::Off => false,
        StatusMotionMode::Always => !env_reduced,
        StatusMotionMode::System => !env_reduced && !os_reduced,
    }
}

/// [`status_motion_allowed`] with this process's environment and OS switch.
/// Both are read once: the OS switch changes only through the System settings
/// page, and a restart is an acceptable way to pick it up.
pub fn status_motion_permitted(mode: StatusMotionMode) -> bool {
    static ENV_REDUCED: std::sync::LazyLock<bool> =
        std::sync::LazyLock::new(|| std::env::var_os(cob_brand::REDUCE_MOTION_ENV).is_some());
    static OS_REDUCED: std::sync::LazyLock<bool> =
        std::sync::LazyLock::new(|| !os_animations_enabled());
    status_motion_allowed(mode, *ENV_REDUCED, *OS_REDUCED)
}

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

/// Whether the developer forced the software-render policy. GPUI exposes the
/// selected renderer only through its platform layer; the 1.0 shell uses the
/// shared diagnostic switch so the slower status cadence can be exercised on
/// any machine.
pub fn software_renderer() -> bool {
    std::env::var_os(cob_brand::SOFTWARE_RENDER_ENV).is_some()
}

#[cfg(test)]
mod tests {
    use super::{StatusMotion, StatusMotionMode, StatusPhase, status_motion_allowed};

    #[test]
    fn always_ignores_the_os_switch_but_not_the_env_switch() {
        assert!(status_motion_allowed(StatusMotionMode::Always, false, true));
        assert!(!status_motion_allowed(
            StatusMotionMode::Always,
            true,
            false
        ));
    }

    #[test]
    fn system_follows_both_switches_and_off_never_pulses() {
        assert!(status_motion_allowed(
            StatusMotionMode::System,
            false,
            false
        ));
        assert!(!status_motion_allowed(
            StatusMotionMode::System,
            false,
            true
        ));
        assert!(!status_motion_allowed(
            StatusMotionMode::System,
            true,
            false
        ));
        assert!(!status_motion_allowed(StatusMotionMode::Off, false, false));
        assert!(!status_motion_allowed(StatusMotionMode::Off, false, true));
    }

    #[test]
    fn a_steady_motion_has_no_timer_and_settles() {
        assert!(StatusMotion::Steady.step().is_none());
        assert_eq!(StatusMotion::Steady.sample(7), StatusPhase::SETTLED);
    }

    #[test]
    fn a_pulse_samples_on_its_cadence_and_loops_each_period() {
        let motion = StatusMotion::WORKING;
        assert_eq!(motion.step().unwrap().as_millis(), 80);
        let first = motion.sample(0);
        assert_eq!(first.opacity, 0.28);
        // 900 ms / 80 ms = 11.25 steps; step 90 is 7.2 s, exactly eight
        // periods, so it starts the pulse over.
        assert_eq!(motion.sample(0), motion.sample(90));
        assert!(motion.sample(5).opacity > first.opacity);
    }

    #[test]
    fn the_software_pulse_is_slower_but_keeps_the_period() {
        assert_eq!(
            StatusMotion::WORKING_SOFTWARE.step().unwrap().as_millis(),
            150
        );
        assert_eq!(StatusMotion::working(true), StatusMotion::WORKING_SOFTWARE);
        assert_eq!(StatusMotion::working(false), StatusMotion::WORKING);
    }
}
