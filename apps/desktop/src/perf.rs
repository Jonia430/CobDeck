//! Per-frame diagnostics that GPUI's render callback cannot measure itself.
//!
//! The application can time element construction and its own terminal paint,
//! but layout, paint and the swap-chain present happen inside GPUI. Sampling
//! the UI thread's CPU clock at the start of every `Render::render` separates
//! the two explanations for a slow frame: a CPU-bound redraw (software
//! rasterization, shaping) versus waiting (preemption, vsync, the compositor).

use std::time::Duration;

/// CPU time (user + kernel) consumed by the current thread so far.
///
/// Sampling this at the start of a frame and subtracting the previous sample
/// gives the CPU cost of the previous frame's whole UI-thread pass.
#[cfg(windows)]
pub(crate) fn thread_cpu_time() -> Option<Duration> {
    use windows_sys::Win32::Foundation::FILETIME;
    use windows_sys::Win32::System::Threading::{GetCurrentThread, GetThreadTimes};

    let mut creation = FILETIME::default();
    let mut exit = FILETIME::default();
    let mut kernel = FILETIME::default();
    let mut user = FILETIME::default();
    let ok = unsafe {
        GetThreadTimes(
            GetCurrentThread(),
            &mut creation,
            &mut exit,
            &mut kernel,
            &mut user,
        )
    };
    if ok == 0 {
        return None;
    }
    let ticks = |time: FILETIME| ((time.dwHighDateTime as u64) << 32) | time.dwLowDateTime as u64;
    // FILETIME counts 100 ns intervals.
    Some(Duration::from_nanos(
        ticks(kernel)
            .saturating_add(ticks(user))
            .saturating_mul(100),
    ))
}

/// No portable CPU clock; the metric simply stays off.
#[cfg(not(windows))]
pub(crate) fn thread_cpu_time() -> Option<Duration> {
    None
}
