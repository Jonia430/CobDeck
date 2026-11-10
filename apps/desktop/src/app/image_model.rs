//! Image viewer geometry, animation clock and drag payloads.

use super::*;

// Image viewer geometry. GPUI lays an `img()` element out at the bitmap's own
// size and `max_w_full`/`max_h_full` clamp each axis independently, which both
// crops large bitmaps and distorts their aspect ratio. The viewer therefore
// paints the bitmap itself into a rectangle computed from the space it
// actually got: `contain` at rest, then scaled around the pointer by Ctrl+wheel.

/// Smallest and largest absolute image scale the viewer allows. 1.0 is one
/// image pixel per logical pixel.
pub(super) const IMAGE_MIN_SCALE: f32 = 0.01;
pub(super) const IMAGE_MAX_SCALE: f32 = 32.0;
/// One Ctrl+wheel button step.
pub(super) const IMAGE_ZOOM_STEP: f32 = 1.2;
/// Buttons are coarser than the wheel so a click is clearly visible.
pub(super) const IMAGE_ZOOM_BUTTON_STEP: f32 = 1.25;
/// gpui rasterises SVGs into an image whose pixels are this many times the
/// SVG's logical size (`SMOOTH_SVG_SCALE_FACTOR` in gpui).
pub(super) const IMAGE_SVG_SUPERSAMPLE: f32 = 2.0;

/// Where the viewer painted last frame. Wheel and drag handlers run outside
/// layout, so they take the bounds of the previous frame instead of measuring
/// again. Only `Copy` numbers are stored so the whole value can live in a
/// `Cell` shared between the render and its event listeners.
#[derive(Clone, Copy)]
pub(super) struct ImageViewerMetrics {
    /// Viewer bounds in window coordinates.
    pub(super) left: f32,
    pub(super) top: f32,
    pub(super) width: f32,
    pub(super) height: f32,
    /// Logical size of the decoded bitmap.
    pub(super) natural_width: f32,
    pub(super) natural_height: f32,
    /// Effective absolute scale used for the painted frame.
    pub(super) scale: f32,
    /// Effective pan used for the painted frame.
    pub(super) pan_x: f32,
    pub(super) pan_y: f32,
    pub(super) loaded: bool,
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

/// Scale that fits the whole image into `viewport` without cropping it. The
/// tighter of the two axes wins; small images keep their native size instead of
/// being blown up until they turn blurry.
pub(super) fn image_fit_scale(viewport: (f32, f32), natural: (f32, f32)) -> f32 {
    if natural.0 <= 0.0 || natural.1 <= 0.0 || viewport.0 <= 0.0 || viewport.1 <= 0.0 {
        return 1.0;
    }
    (viewport.0 / natural.0)
        .min(viewport.1 / natural.1)
        .min(1.0)
}

/// Keep the image centre close enough to the viewer centre that no empty gap
/// opens up next to an edge that is already inside the viewport. `pan` is the
/// image centre offset from the viewer centre, all in logical pixels.
pub(super) fn image_clamp_pan(
    pan: (f32, f32),
    content: (f32, f32),
    viewport: (f32, f32),
) -> (f32, f32) {
    let max_x = ((content.0 - viewport.0) * 0.5).max(0.0);
    let max_y = ((content.1 - viewport.1) * 0.5).max(0.0);
    (pan.0.clamp(-max_x, max_x), pan.1.clamp(-max_y, max_y))
}

/// Pan that keeps the image point under `cursor` pinned while the scale changes
/// from `from_scale` to `to_scale`. `cursor` and `pan` are relative to the
/// viewer centre.
pub(super) fn image_anchor_zoom(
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

/// Playback position of an animated image. `gpui::img` advances frames from
/// element state; a canvas has no element state, so the app owns the clock.
#[derive(Default)]
pub(super) struct ImageAnimation {
    pub(super) path: String,
    pub(super) frame: usize,
    pub(super) last_frame: Option<Instant>,
    /// How long the frame painted last should stay on screen, as declared by
    /// the image. Used to arm exactly one repaint for the next frame.
    next_delay: Option<Duration>,
    /// Deadline a repaint task is already armed for. Arming is idempotent, so a
    /// frame that repaints for another reason does not stack timers.
    armed: Option<Instant>,
}

/// Advance the frame of an animated image. Static images return frame 0.
///
/// The repaint that shows the next frame is armed by [`schedule_image_frame`]
/// from the render pass, not requested here: asking for an animation frame on
/// every paint keeps the whole window repainting at the display refresh rate
/// (60-144 Hz) even for an image that changes every 500 ms, and each of those
/// frames costs a full-window rasterization on a software renderer. The one
/// request below only covers the first paint of a newly opened image, where no
/// delay exists yet for the render pass to arm.
pub(super) fn image_frame_index(
    animation: &Rc<RefCell<ImageAnimation>>,
    path: &str,
    data: &gpui::RenderImage,
    window: &mut Window,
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

/// Advance the animation clock by one step.
///
/// Returns the frame to paint and whether this was the first paint of `path`,
/// which the caller answers with a single repaint request so the render pass
/// can arm the timer for the next frame.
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

/// Arm exactly one repaint for the moment the next image frame is due.
///
/// Called from the render pass of the active image tab. One timer per image
/// frame replaces the request for the next animation frame on every paint, so
/// an animated image costs one full-window repaint per frame it shows instead
/// of one per display refresh.
///
/// `path` is the image currently on screen: a still image never arms a timer,
/// and switching from an animated one to a still one must drop the animation
/// state instead of re-arming a timer for a frame that will never advance.
pub(super) fn schedule_image_frame(
    animation: &Rc<RefCell<ImageAnimation>>,
    path: &str,
    cx: &mut Context<CobDeckApp>,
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
    // A zero-delay image must not become a busy loop of repaints. Browsers
    // clamp the same way, and anything above this is indistinguishable by eye.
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
pub(super) struct ImagePanDrag;

/// Dragging an image should pan it, not show a ghost of the file.
pub(super) struct ImagePanGhost;

impl Render for ImagePanGhost {
    fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        div()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn delay_100(_: usize) -> Duration {
        Duration::from_millis(100)
    }

    /// The repaint cadence follows the image's own delay, not the display
    /// refresh: a frame must not advance early, and must advance once due.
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

    /// Opening another image must not inherit the previous frame or deadline.
    #[test]
    fn a_new_image_restarts_the_clock_and_the_frame() {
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
        assert_eq!(state.frame, 1);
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
        assert_eq!(state.next_delay, Some(Duration::from_millis(100)));
    }

    /// The last frame wraps to the first one, so a looping image keeps going.
    #[test]
    fn the_last_frame_wraps_to_the_first() {
        let start = Instant::now();
        let mut state = ImageAnimation::default();
        for step in 0..3 {
            advance_image_frame(
                &mut state,
                "a.gif",
                3,
                start + Duration::from_millis(step * 100),
                delay_100,
            );
        }
        assert_eq!(state.frame, 2);
        assert_eq!(
            advance_image_frame(
                &mut state,
                "a.gif",
                3,
                start + Duration::from_millis(300),
                delay_100
            ),
            (0, false)
        );
    }
}
