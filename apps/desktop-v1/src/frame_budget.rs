//! Rolling frame-cost window and the motion-budget gate.
//!
//! The window measures how long building the root element tree takes. Layout
//! and paint happen inside GPUI after `Render::render` returns, so the wall gap
//! between consecutive renders (logged alongside) is the closest in-app view of
//! the whole frame; the construction P95 is what the gate uses, matching the
//! 0.x shell.
//!
//! Once per window the P95 is compared with [`FRAME_BUDGET_MS`]. Above it the
//! shell turns its only ambient motion off for the rest of the process
//! (sticky `motion_degraded`); see `DeckApp::record_frame_time`.

use std::collections::VecDeque;
use std::sync::LazyLock;
use std::time::{Duration, Instant};

use cob_brand::{FRAME_BUDGET_ENV, FRAME_TRACE_ENV};

/// Root-render P95 budget, in milliseconds.
pub const FRAME_BUDGET_MS: f64 = 8.0;

/// How many construction samples one summary covers.
pub const WINDOW: usize = 300;

/// A gap above this between renders is idle time, not a frame cost.
const MAX_ACTIVE_FRAME_GAP: Duration = Duration::from_secs(1);

#[derive(Default)]
pub struct FrameBudget {
    frames: u32,
    total: Duration,
    max: Duration,
    samples: VecDeque<Duration>,
    /// Start of the previous render, for the wall-gap log line.
    last_render: Option<Instant>,
    intervals: VecDeque<Duration>,
}

/// One completed window of samples.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct FrameSummary {
    pub frames: u32,
    pub average_ms: f64,
    pub p95_ms: f64,
    pub max_ms: f64,
    /// Average gap between active renders; zero when no interval was sampled.
    pub interval_average_ms: f64,
}

impl FrameBudget {
    /// Record one root-render construction time. Returns a summary every
    /// [`WINDOW`] frames and then starts a new window; the samples that feed
    /// the next P95 are kept as a ring.
    pub fn record(&mut self, started: Instant, elapsed: Duration) -> Option<FrameSummary> {
        self.frames += 1;
        self.total += elapsed;
        self.max = self.max.max(elapsed);
        if self.samples.len() == WINDOW {
            self.samples.pop_front();
        }
        self.samples.push_back(elapsed);

        if collects_stats()
            && let Some(previous) = self.last_render
        {
            let gap = started.saturating_duration_since(previous);
            if gap <= MAX_ACTIVE_FRAME_GAP {
                if self.intervals.len() == WINDOW {
                    self.intervals.pop_front();
                }
                self.intervals.push_back(gap);
            }
        }
        self.last_render = Some(started);

        if self.frames < WINDOW as u32 {
            return None;
        }
        let interval_average = if self.intervals.is_empty() {
            Duration::ZERO
        } else {
            self.intervals.iter().sum::<Duration>() / self.intervals.len() as u32
        };
        let summary = FrameSummary {
            frames: self.frames,
            average_ms: self.total.as_secs_f64() * 1000.0 / f64::from(self.frames),
            p95_ms: frame_p95(&self.samples).as_secs_f64() * 1000.0,
            max_ms: self.max.as_secs_f64() * 1000.0,
            interval_average_ms: interval_average.as_secs_f64() * 1000.0,
        };
        self.frames = 0;
        self.total = Duration::ZERO;
        self.max = Duration::ZERO;
        self.intervals.clear();
        Some(summary)
    }
}

/// Whether the measured window says the shell must degrade motion.
///
/// Only a window measured while motion is actually available can degrade it:
/// a user who turned the status dot off, an OS reduced-motion setting, or a
/// previous degradation has nothing left to remove.
pub fn should_degrade(p95_ms: f64, motion_available: bool, already_degraded: bool) -> bool {
    motion_available && !already_degraded && p95_ms > FRAME_BUDGET_MS
}

/// Nearest-rank P95 of a sample window.
pub fn frame_p95(samples: &VecDeque<Duration>) -> Duration {
    if samples.is_empty() {
        return Duration::ZERO;
    }
    let mut sorted: Vec<Duration> = samples.iter().copied().collect();
    sorted.sort_unstable();
    let rank = (sorted.len() * 95).div_ceil(100).saturating_sub(1);
    sorted[rank.min(sorted.len() - 1)]
}

/// Debug builds always collect frame statistics; a release build needs
/// `COBDECK_FRAME_BUDGET=1`. Only logging is gated — the motion-budget gate
/// always runs, because it protects the user on any build.
pub fn collects_stats() -> bool {
    static ENABLED: LazyLock<bool> =
        LazyLock::new(|| cfg!(debug_assertions) || std::env::var_os(FRAME_BUDGET_ENV).is_some());
    *ENABLED
}

/// One `frame trace:` debug line per frame when `COBDECK_FRAME_TRACE=1`.
pub fn traces_frames() -> bool {
    static ENABLED: LazyLock<bool> = LazyLock::new(|| std::env::var_os(FRAME_TRACE_ENV).is_some());
    *ENABLED
}

#[cfg(test)]
mod tests {
    use super::*;

    fn window(samples: &[u64]) -> VecDeque<Duration> {
        samples
            .iter()
            .map(|ms| Duration::from_millis(*ms))
            .collect()
    }

    #[test]
    fn p95_is_the_nearest_rank_sample() {
        // 20 samples: rank = ceil(20 * 95 / 100) - 1 = 18 -> the 19th value.
        let samples = window(&[
            1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16, 17, 18, 19, 20,
        ]);
        assert_eq!(frame_p95(&samples), Duration::from_millis(19));
        assert_eq!(frame_p95(&VecDeque::new()), Duration::ZERO);
        let one = window(&[7]);
        assert_eq!(frame_p95(&one), Duration::from_millis(7));
    }

    #[test]
    fn a_summary_arrives_once_per_window_and_counters_reset() {
        let mut budget = FrameBudget::default();
        let started = Instant::now();
        for _ in 0..WINDOW - 1 {
            assert!(budget.record(started, Duration::from_millis(2)).is_none());
        }
        let summary = budget
            .record(started, Duration::from_millis(2))
            .expect("the full window reports once");
        assert_eq!(summary.frames, WINDOW as u32);
        assert_eq!(summary.average_ms, 2.0);
        assert_eq!(summary.p95_ms, 2.0);
        // The next window needs a fresh WINDOW samples.
        assert!(budget.record(started, Duration::from_millis(2)).is_none());
    }

    #[test]
    fn the_gate_only_degrades_available_motion_once() {
        assert!(should_degrade(9.0, true, false));
        assert!(!should_degrade(8.0, true, false));
        assert!(!should_degrade(8.01, true, true));
        // Nothing to remove when the user or the OS already turned it off.
        assert!(!should_degrade(9.0, false, false));
    }
}
