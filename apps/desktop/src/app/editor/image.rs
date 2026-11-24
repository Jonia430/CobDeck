use super::*;

use crate::app::image_info::ImageLimit;

impl CobDeckApp {
    /// Zoom controls shown in the editor header while an image is open.
    pub(in crate::app) fn image_zoom_controls(
        &self,
        metrics: &Rc<Cell<ImageViewerMetrics>>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let label = match self.active_file().and_then(|file| file.image_zoom) {
            Some(zoom) => format!("{:.0}%", zoom * 100.0),
            None => self.tr("Fit", "适应").to_string(),
        };
        let metrics_out = metrics.clone();
        let metrics_in = metrics.clone();
        div()
            .flex()
            .flex_shrink_0()
            .items_center()
            .gap_1()
            .child(
                kit::icon_button(
                    div()
                        .id("image-zoom-out")
                        .px_2()
                        .py_1()
                        .rounded(px(self.theme.metrics().radius_sm))
                        .text_xs()
                        .text_color(rgba(self.theme.muted)),
                    &self.theme,
                )
                .on_click(cx.listener(move |this, _event, _window, cx| {
                    this.image_zoom_by(1.0 / IMAGE_ZOOM_BUTTON_STEP, &metrics_out, cx);
                }))
                .child("−"),
            )
            .child(
                div()
                    .w(px(42.0))
                    .text_center()
                    .text_xs()
                    .text_color(rgba(self.theme.text_secondary))
                    .child(label),
            )
            .child(
                kit::icon_button(
                    div()
                        .id("image-zoom-in")
                        .px_2()
                        .py_1()
                        .rounded(px(self.theme.metrics().radius_sm))
                        .text_xs()
                        .text_color(rgba(self.theme.muted)),
                    &self.theme,
                )
                .on_click(cx.listener(move |this, _event, _window, cx| {
                    this.image_zoom_by(IMAGE_ZOOM_BUTTON_STEP, &metrics_in, cx);
                }))
                .child("+"),
            )
            .child(
                kit::icon_button(
                    div()
                        .id("image-zoom-actual")
                        .px_2()
                        .py_1()
                        .rounded(px(self.theme.metrics().radius_sm))
                        .text_xs()
                        .text_color(rgba(self.theme.muted)),
                    &self.theme,
                )
                .on_click(cx.listener(|this, _event, _window, cx| {
                    this.image_set_zoom(Some(1.0), cx);
                }))
                .child("1:1"),
            )
            .child(
                kit::icon_button(
                    div()
                        .id("image-zoom-fit")
                        .px_2()
                        .py_1()
                        .rounded(px(self.theme.metrics().radius_sm))
                        .text_xs()
                        .text_color(rgba(self.theme.muted)),
                    &self.theme,
                )
                .on_click(cx.listener(|this, _event, _window, cx| {
                    this.image_set_zoom(None, cx);
                }))
                .child(self.tr("Fit", "适应")),
            )
            .into_any_element()
    }

    /// Shown instead of the image viewer when decoding would exceed the
    /// preview bounds. The asset loader is never called in this state, so the
    /// bitmap is not decoded at all.
    pub(in crate::app) fn render_image_limit(&self, limit: ImageLimit) -> AnyElement {
        let detail = match limit {
            ImageLimit::Bytes(bytes) => format!(
                "{} {:.1} MB.",
                self.tr(
                    "The image is larger than the 32 MB preview limit:",
                    "图片超过 32 MB 的预览上限："
                ),
                bytes as f64 / (1024.0 * 1024.0)
            ),
            ImageLimit::Pixels { width, height } => format!(
                "{} {width} × {height}.",
                self.tr(
                    "The image is larger than the 32-megapixel preview limit:",
                    "图片超过 3200 万像素的预览上限："
                )
            ),
            ImageLimit::Frames {
                frames,
                width,
                height,
            } => format!(
                "{} {frames} × {width} × {height}.",
                self.tr(
                    "The animation is larger than the preview limit (500 frames / 32 megapixels total):",
                    "动画超过预览上限（500 帧 / 总计 3200 万像素）："
                )
            ),
            ImageLimit::Unreadable => self
                .tr(
                    "The image header could not be read, so it will not be previewed. Open it in an external program.",
                    "无法读取图片头，已拒绝预览；请用外部程序打开。",
                )
                .to_string(),
        };
        div()
            .flex_1()
            .flex()
            .flex_col()
            .items_center()
            .justify_center()
            .gap_1()
            .px_4()
            .child(
                div()
                    .text_sm()
                    .text_color(rgba(self.theme.warn))
                    .child(detail),
            )
            .child(
                div()
                    .text_xs()
                    .text_color(rgba(self.theme.muted))
                    .child(self.tr("Open it in an external viewer.", "请用外部程序打开。")),
            )
            .into_any_element()
    }

    /// The image body. A canvas is used instead of `gpui::img()` so the bitmap
    /// can be fitted to the available rectangle (and zoomed/panned) instead of
    /// being laid out at its native pixel size.
    pub(in crate::app) fn render_image_viewer(
        &self,
        file: &OpenFile,
        metrics: &Rc<Cell<ImageViewerMetrics>>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let path = file.abs_path.clone();
        let source_path = file.path.clone();
        let is_svg = path
            .extension()
            .and_then(|extension| extension.to_str())
            .is_some_and(|extension| extension.eq_ignore_ascii_case("svg"));
        // One repaint per image frame: the paint pass advances the frame and
        // records its delay, this render pass arms a single timer for it.
        schedule_image_frame(&self.image_animation, &source_path, cx);
        let zoom = file.image_zoom;
        let pan = (f32::from(file.image_pan.x), f32::from(file.image_pan.y));
        let metrics_prepaint = metrics.clone();
        let metrics_paint = metrics.clone();
        let metrics_wheel = metrics.clone();
        let metrics_drag = metrics.clone();
        let animation = self.image_animation.clone();

        let canvas = canvas(
            move |bounds, window, cx| {
                let resource = Resource::from(path.clone());
                let data = window.use_asset::<ImgResourceLoader>(&resource, cx);
                if let Some(Ok(data)) = &data {
                    let natural = {
                        let size = data.size(0);
                        let factor = if is_svg { IMAGE_SVG_SUPERSAMPLE } else { 1.0 };
                        (
                            i32::from(size.width) as f32 / factor,
                            i32::from(size.height) as f32 / factor,
                        )
                    };
                    let viewport = (f32::from(bounds.size.width), f32::from(bounds.size.height));
                    let scale = match zoom {
                        Some(zoom) => zoom.clamp(IMAGE_MIN_SCALE, IMAGE_MAX_SCALE),
                        None => image_fit_scale(viewport, natural),
                    };
                    let content = (natural.0 * scale, natural.1 * scale);
                    let (pan_x, pan_y) = image_clamp_pan(pan, content, viewport);
                    metrics_prepaint.set(ImageViewerMetrics {
                        left: f32::from(bounds.origin.x),
                        top: f32::from(bounds.origin.y),
                        width: viewport.0,
                        height: viewport.1,
                        natural_width: natural.0,
                        natural_height: natural.1,
                        scale,
                        pan_x,
                        pan_y,
                        loaded: true,
                    });
                }
                data
            },
            move |bounds, data, window, _cx| {
                let Some(Ok(data)) = data else {
                    return;
                };
                let frame_metrics = metrics_paint.get();
                if frame_metrics.natural_width <= 0.0 || frame_metrics.natural_height <= 0.0 {
                    return;
                }
                let width = frame_metrics.natural_width * frame_metrics.scale;
                let height = frame_metrics.natural_height * frame_metrics.scale;
                let x = f32::from(bounds.origin.x)
                    + (f32::from(bounds.size.width) - width) * 0.5
                    + frame_metrics.pan_x;
                let y = f32::from(bounds.origin.y)
                    + (f32::from(bounds.size.height) - height) * 0.5
                    + frame_metrics.pan_y;
                let frame = image_frame_index(&animation, &source_path, &data, window);
                let image_bounds = Bounds::new(
                    Point { x: px(x), y: px(y) },
                    Size::new(px(width), px(height)),
                );
                let _ = window.paint_image(
                    image_bounds,
                    image_bounds,
                    Corners::default(),
                    data,
                    frame,
                    false,
                );
            },
        )
        .absolute()
        .top_0()
        .left_0()
        .size_full();

        div()
            .id("image-viewer")
            .relative()
            .flex_1()
            .w_full()
            .min_h(px(0.0))
            .overflow_hidden()
            .cursor(if self.image_drag_origin.is_some() {
                CursorStyle::ClosedHand
            } else {
                CursorStyle::OpenHand
            })
            .on_scroll(cx.listener(move |this, event, _window, cx| {
                this.image_on_wheel(event, &metrics_wheel, cx);
            }))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, event: &MouseDownEvent, _window, cx| {
                    if event.click_count >= 2 {
                        // Double click is the usual "back to fit" gesture.
                        this.image_set_zoom(None, cx);
                        this.image_drag_origin = None;
                    } else {
                        this.image_drag_origin = this
                            .active_file()
                            .map(|file| (event.position, file.image_pan));
                    }
                }),
            )
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(|this, _event, _window, cx| {
                    if this.image_drag_origin.take().is_some() {
                        cx.notify();
                    }
                }),
            )
            .on_mouse_up_out(
                MouseButton::Left,
                cx.listener(|this, _event, _window, cx| {
                    if this.image_drag_origin.take().is_some() {
                        cx.notify();
                    }
                }),
            )
            .on_drag(ImagePanDrag, |_, _, _, cx| cx.new(|_| ImagePanGhost))
            .on_drag_move::<ImagePanDrag>(cx.listener(
                move |this, event: &gpui::DragMoveEvent<ImagePanDrag>, _window, cx| {
                    this.image_on_drag(event.event.position, &metrics_drag, cx);
                },
            ))
            .child(canvas)
            .into_any_element()
    }

    /// Ctrl+wheel zooms around the pointer; a plain wheel pans a zoomed image.
    pub(in crate::app) fn image_on_wheel(
        &mut self,
        event: &gpui::ScrollEvent,
        metrics: &Rc<Cell<ImageViewerMetrics>>,
        cx: &mut Context<Self>,
    ) {
        let metrics = metrics.get();
        if metrics.natural_width <= 0.0
            || metrics.natural_height <= 0.0
            || metrics.width <= 0.0
            || metrics.height <= 0.0
        {
            return;
        }
        let viewport = (metrics.width, metrics.height);
        // Several notches can arrive between two frames. The painted metrics
        // are one frame old, so take the live zoom/pan from the file and only
        // use the painted metrics for the bitmap size and the viewer bounds.
        let (current_scale, stored_pan) = match self.active_file() {
            Some(file) => (
                file.image_zoom.unwrap_or(metrics.scale),
                (f32::from(file.image_pan.x), f32::from(file.image_pan.y)),
            ),
            None => (metrics.scale, (metrics.pan_x, metrics.pan_y)),
        };
        let content = (
            metrics.natural_width * current_scale,
            metrics.natural_height * current_scale,
        );
        let base_pan = image_clamp_pan(stored_pan, content, viewport);
        let (delta_x, delta_y) = match event.delta {
            ScrollDelta::Lines(delta) => (f32::from(delta.x) * 20.0, f32::from(delta.y) * 20.0),
            ScrollDelta::Pixels(delta) => (f32::from(delta.x), f32::from(delta.y)),
        };
        if event.modifiers.control {
            if delta_y == 0.0 {
                return;
            }
            let notches = match event.delta {
                ScrollDelta::Lines(delta) => f32::from(delta.y) / 3.0,
                ScrollDelta::Pixels(delta) => f32::from(delta.y) / 100.0,
            };
            let target = (current_scale * IMAGE_ZOOM_STEP.powf(notches))
                .clamp(IMAGE_MIN_SCALE, IMAGE_MAX_SCALE);
            if (target - current_scale).abs() < 0.0001 {
                return;
            }
            let cursor = (
                f32::from(event.position.x) - (metrics.left + metrics.width * 0.5),
                f32::from(event.position.y) - (metrics.top + metrics.height * 0.5),
            );
            let new_content = (
                metrics.natural_width * target,
                metrics.natural_height * target,
            );
            let (pan_x, pan_y) = image_clamp_pan(
                image_anchor_zoom(cursor, base_pan, current_scale, target),
                new_content,
                viewport,
            );
            if let Some(file) = self.active_file_mut() {
                file.image_zoom = Some(target);
                file.image_pan = Point {
                    x: px(pan_x),
                    y: px(pan_y),
                };
            }
        } else {
            if delta_x == 0.0 && delta_y == 0.0 {
                return;
            }
            if content.0 <= viewport.0 && content.1 <= viewport.1 {
                return;
            }
            let (pan_x, pan_y) = image_clamp_pan(
                (base_pan.0 + delta_x, base_pan.1 + delta_y),
                content,
                viewport,
            );
            if let Some(file) = self.active_file_mut() {
                file.image_pan = Point {
                    x: px(pan_x),
                    y: px(pan_y),
                };
            }
        }
        cx.stop_propagation();
        cx.notify();
    }

    pub(in crate::app) fn image_on_drag(
        &mut self,
        position: Point<Pixels>,
        metrics: &Rc<Cell<ImageViewerMetrics>>,
        cx: &mut Context<Self>,
    ) {
        let Some((origin, start_pan)) = self.image_drag_origin else {
            return;
        };
        let metrics = metrics.get();
        if metrics.natural_width <= 0.0
            || metrics.natural_height <= 0.0
            || metrics.width <= 0.0
            || metrics.height <= 0.0
        {
            return;
        }
        let dx = f32::from(position.x) - f32::from(origin.x);
        let dy = f32::from(position.y) - f32::from(origin.y);
        let content = (
            metrics.natural_width * metrics.scale,
            metrics.natural_height * metrics.scale,
        );
        let (pan_x, pan_y) = image_clamp_pan(
            (f32::from(start_pan.x) + dx, f32::from(start_pan.y) + dy),
            content,
            (metrics.width, metrics.height),
        );
        if let Some(file) = self.active_file_mut() {
            file.image_pan = Point {
                x: px(pan_x),
                y: px(pan_y),
            };
        }
        cx.notify();
    }

    /// Multiply the current absolute scale by `factor`, keeping the centre of
    /// the viewer fixed. Until the bitmap has been decoded there is no scale to
    /// multiply, so the click is ignored.
    pub(in crate::app) fn image_zoom_by(
        &mut self,
        factor: f32,
        metrics: &Rc<Cell<ImageViewerMetrics>>,
        cx: &mut Context<Self>,
    ) {
        let metrics = metrics.get();
        if !metrics.loaded
            || metrics.scale <= 0.0
            || metrics.natural_width <= 0.0
            || metrics.width <= 0.0
            || metrics.height <= 0.0
        {
            return;
        }
        // Rapid clicks can land between frames; the file holds the newest
        // scale, the painted metrics only the last frame's.
        let (current, stored_pan) = match self.active_file() {
            Some(file) => (
                file.image_zoom.unwrap_or(metrics.scale),
                (f32::from(file.image_pan.x), f32::from(file.image_pan.y)),
            ),
            None => (metrics.scale, (metrics.pan_x, metrics.pan_y)),
        };
        let target = (current * factor).clamp(IMAGE_MIN_SCALE, IMAGE_MAX_SCALE);
        if (target - current).abs() < 0.0001 {
            return;
        }
        let viewport = (metrics.width, metrics.height);
        let visible_content = (
            metrics.natural_width * current,
            metrics.natural_height * current,
        );
        let base_pan = image_clamp_pan(stored_pan, visible_content, viewport);
        let content = (
            metrics.natural_width * target,
            metrics.natural_height * target,
        );
        let (pan_x, pan_y) = image_clamp_pan(
            image_anchor_zoom((0.0, 0.0), base_pan, current, target),
            content,
            viewport,
        );
        if let Some(file) = self.active_file_mut() {
            file.image_zoom = Some(target);
            file.image_pan = Point {
                x: px(pan_x),
                y: px(pan_y),
            };
        }
        cx.notify();
    }

    /// `None` returns to fit-to-window, `Some(scale)` pins an absolute scale.
    pub(in crate::app) fn image_set_zoom(&mut self, zoom: Option<f32>, cx: &mut Context<Self>) {
        if let Some(file) = self.active_file_mut() {
            file.image_zoom = zoom.map(|zoom| zoom.clamp(IMAGE_MIN_SCALE, IMAGE_MAX_SCALE));
            file.image_pan = Point::default();
            cx.notify();
        }
    }
}
