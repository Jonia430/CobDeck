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
}

/// Advance the frame of an animated image (and schedule the next repaint).
/// Static images simply return frame 0.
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
    let mut animation = animation.borrow_mut();
    if animation.path != path {
        animation.path = path.to_string();
        animation.frame = 0;
        animation.last_frame = None;
    }
    let now = Instant::now();
    if let Some(last_frame) = animation.last_frame {
        let delay = Duration::from(data.delay(animation.frame.min(frame_count - 1)));
        if now.duration_since(last_frame) >= delay {
            animation.frame = (animation.frame + 1) % frame_count;
            animation.last_frame = Some(now);
        }
    } else {
        animation.last_frame = Some(now);
    }
    let frame = animation.frame.min(frame_count - 1);
    drop(animation);
    window.request_animation_frame();
    frame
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
