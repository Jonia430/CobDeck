//! Geometry and animation state for the image viewer.
//!
//! The image itself is painted by GPUI's low-level canvas API so the bitmap can
//! be fitted, zoomed around the pointer and panned. All surrounding chrome is
//! rendered by the editor with gpui-kit theme tokens.

use std::rc::Rc;
use std::time::{Duration, Instant};

use gpui_kit::prelude::*;
use gpui_kit::{Render, div};

/// Smallest and largest absolute image scale the viewer allows. `1.0` is one
/// image pixel per logical pixel.
pub(crate) const IMAGE_MIN_SCALE: f32 = 0.01;
pub(crate) const IMAGE_MAX_SCALE: f32 = 32.0;
/// One Ctrl+wheel step.
pub(crate) const IMAGE_ZOOM_STEP: f32 = 1.2;
/// Buttons are coarser than the wheel so a click is clearly visible.
pub(crate) const IMAGE_ZOOM_BUTTON_STEP: f32 = 1.25;
/// GPUI rasterises SVGs at twice their logical size.
pub(crate) const IMAGE_SVG_SUPERSAMPLE: f32 = 2.0;

/// Where the viewer painted last frame. Event handlers run outside layout, so
/// they use the previous frame's bounds rather than measuring again.
#[derive(Clone, Copy)]
pub(crate) struct ImageViewerMetrics {
    pub(crate) left: f32,
    pub(crate) top: f32,
    pub(crate) width: f32,
    pub(crate) height: f32,
    pub(crate) natural_width: f32,
    pub(crate) natural_height: f32,
    pub(crate) scale: f32,
    pub(crate) pan_x: f32,
    pub(crate) pan_y: f32,
    pub(crate) loaded: bool,
}

impl Default for ImageViewerMetrics {
    fn default() -> Self {
        Self {
            left: 0.0,
            top: 0.0,
            width: 0.0,
            height: 0.0,
            natural_width: 0.0,
            natural_height: 0.0,
            scale: 1.0,
            pan_x: 0.0,
            pan_y: 0.0,
            loaded: false,
        }
    }
}

/// Scale that fits the whole image into `viewport` without cropping it. Small
/// images keep their native size instead of being blown up until they blur.
pub(crate) fn image_fit_scale(viewport: (f32, f32), natural: (f32, f32)) -> f32 {
    if natural.0 <= 0.0 || natural.1 <= 0.0 || viewport.0 <= 0.0 || viewport.1 <= 0.0 {
        return 1.0;
    }
    (viewport.0 / natural.0)
        .min(viewport.1 / natural.1)
        .min(1.0)
}

/// Keep the image centre close enough to the viewer centre that no empty gap
/// opens next to an edge that is already inside the viewport.
pub(crate) fn image_clamp_pan(
    pan: (f32, f32),
    content: (f32, f32),
    viewport: (f32, f32),
) -> (f32, f32) {
    let max_x = ((content.0 - viewport.0) * 0.5).max(0.0);
    let max_y = ((content.1 - viewport.1) * 0.5).max(0.0);
    (pan.0.clamp(-max_x, max_x), pan.1.clamp(-max_y, max_y))
}

/// Pan that keeps the image point under `cursor` pinned while the scale
/// changes. `cursor` and `pan` are relative to the viewer centre.
pub(crate) fn image_anchor_zoom(
    cursor: (f32, f32),
    pan: (f32, f32),
    from_scale: f32,
    to_scale: f32,
) -> (f32, f32) {
    if from_scale <= 0.0 || to_scale <= 0.0 || (from_scale - to_scale).abs() < f32::EPSILON {
        return pan;
    }
    let image_x = (cursor.0 - pan.0) / from_scale;
    let image_y = (cursor.1 - pan.1) / from_scale;
    (cursor.0 - image_x * to_scale, cursor.1 - image_y * to_scale)
}

/// Playback position of an animated image. A canvas has no element state, so
/// the editor owns the frame clock.
#[derive(Default)]
pub(crate) struct ImageAnimation {
    pub(crate) path: String,
    pub(crate) frame: usize,
    last_frame: Option<Instant>,
    next_delay: Option<Duration>,
    armed: Option<Instant>,
}

/// Advance the frame for an animated image. Static images return frame zero.
pub(crate) fn image_frame_index(
    animation: &Rc<std::cell::RefCell<ImageAnimation>>,
    path: &str,
    data: &gpui_kit::RenderImage,
    window: &mut gpui_kit::Window,
) -> usize {
    let frame_count = data.frame_count();
    if frame_count <= 1 {
        return 0;
    }
    let (frame, first_paint) = {
        let mut state = animation.borrow_mut();
        advance_image_frame(&mut state, path, frame_count, Instant::now(), |index| {
            Duration::from(data.delay(index))
        })
    };
    if first_paint {
        window.request_animation_frame();
    }
    frame
}

fn advance_image_frame(
    state: &mut ImageAnimation,
    path: &str,
    frame_count: usize,
    now: Instant,
    delay: impl Fn(usize) -> Duration,
) -> (usize, bool) {
    if state.path != path {
        state.path = path.to_string();
        state.frame = 0;
        state.last_frame = None;
        state.next_delay = None;
        state.armed = None;
    }
    let first_paint = state.last_frame.is_none();
    match state.last_frame {
        Some(last) => {
            let current = state.frame.min(frame_count - 1);
            if now.saturating_duration_since(last) >= delay(current) {
                state.frame = (current + 1) % frame_count;
                state.last_frame = Some(now);
            }
        }
        None => state.last_frame = Some(now),
    }
    let frame = state.frame.min(frame_count - 1);
    state.next_delay = Some(delay(frame));
    (frame, first_paint)
}

/// Arm exactly one repaint for the next animated frame.
pub(crate) fn schedule_image_frame(
    animation: &Rc<std::cell::RefCell<ImageAnimation>>,
    path: &str,
    cx: &mut gpui_kit::Context<crate::editor::EditorPane>,
) {
    let (deadline, wait) = {
        let mut state = animation.borrow_mut();
        if state.path != path {
            state.next_delay = None;
            state.armed = None;
            return;
        }
        let (Some(delay), Some(last)) = (state.next_delay, state.last_frame) else {
            return;
        };
        let deadline = last + delay;
        if state.armed == Some(deadline) {
            return;
        }
        state.armed = Some(deadline);
        (deadline, deadline.saturating_duration_since(Instant::now()))
    };
    let wait = wait.max(Duration::from_millis(10));
    let state = animation.clone();
    cx.spawn(async move |this, cx| {
        cx.background_executor().timer(wait).await;
        let still_current = {
            let mut state = state.borrow_mut();
            if state.armed == Some(deadline) {
                state.armed = None;
                true
            } else {
                false
            }
        };
        if still_current {
            let _ = this.update(cx, |_this, cx| cx.notify());
        }
    })
    .detach();
}

#[derive(Clone, Debug)]
pub(crate) struct ImagePanDrag;

/// Dragging an image pans it instead of showing a file ghost.
pub(crate) struct ImagePanGhost;

impl Render for ImagePanGhost {
    fn render(
        &mut self,
        _window: &mut gpui_kit::Window,
        _cx: &mut gpui_kit::Context<Self>,
    ) -> impl IntoElement {
        div()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn delay_100(_: usize) -> Duration {
        Duration::from_millis(100)
    }

    #[test]
    fn fit_uses_the_tighter_axis_and_does_not_upscale() {
        assert_eq!(image_fit_scale((800.0, 600.0), (1600.0, 1200.0)), 0.5);
        assert_eq!(image_fit_scale((800.0, 600.0), (3200.0, 1200.0)), 0.25);
        assert_eq!(image_fit_scale((800.0, 600.0), (400.0, 300.0)), 1.0);
    }

    #[test]
    fn pan_is_clamped_to_the_zoomed_image_edges() {
        assert_eq!(
            image_clamp_pan((500.0, -500.0), (1600.0, 800.0), (800.0, 600.0)),
            (400.0, -100.0)
        );
        assert_eq!(
            image_clamp_pan((50.0, -20.0), (400.0, 300.0), (800.0, 600.0)),
            (0.0, 0.0)
        );
    }

    #[test]
    fn anchor_zoom_keeps_the_point_under_the_cursor() {
        assert_eq!(
            image_anchor_zoom((100.0, 0.0), (0.0, 0.0), 1.0, 2.0),
            (-100.0, 0.0)
        );
        assert_eq!(
            image_anchor_zoom((100.0, 100.0), (100.0, 100.0), 2.0, 4.0),
            (100.0, 100.0)
        );
    }

    #[test]
    fn a_frame_advances_only_after_its_delay_elapsed() {
        let start = Instant::now();
        let mut state = ImageAnimation::default();
        assert_eq!(
            advance_image_frame(&mut state, "a.gif", 4, start, delay_100),
            (0, true)
        );
        assert_eq!(
            advance_image_frame(
                &mut state,
                "a.gif",
                4,
                start + Duration::from_millis(50),
                delay_100
            ),
            (0, false)
        );
        assert_eq!(
            advance_image_frame(
                &mut state,
                "a.gif",
                4,
                start + Duration::from_millis(120),
                delay_100
            ),
            (1, false)
        );
    }

    #[test]
    fn opening_another_image_restarts_the_clock() {
        let start = Instant::now();
        let mut state = ImageAnimation::default();
        advance_image_frame(&mut state, "a.gif", 4, start, delay_100);
        advance_image_frame(
            &mut state,
            "a.gif",
            4,
            start + Duration::from_millis(120),
            delay_100,
        );
        assert_eq!(
            advance_image_frame(
                &mut state,
                "b.gif",
                3,
                start + Duration::from_millis(130),
                delay_100
            ),
            (0, true)
        );
    }
}
