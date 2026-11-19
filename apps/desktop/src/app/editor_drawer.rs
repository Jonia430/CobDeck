//! Floating editor and diff drawer.
//!
//! The drawer is an alternative to the classic editor column. It covers the
//! right side of the pane well but deliberately does not participate in the
//! flex layout, so opening and closing it never resizes a terminal.

use super::*;
use crate::ui::material;

const DRAWER_LEFT_RATIO: f32 = 0.25;
const DRAWER_MIN_WIDTH: f32 = 160.0;
const DRAWER_OVERLAY_ALPHA: u8 = 0x4d;
const DRAWER_RADIUS: f32 = 12.0;
pub(super) const EDITOR_DRAWER_TOGGLE_WIDTH: f32 = 32.0;

#[derive(Clone, Copy, Debug, PartialEq)]
struct EditorDrawerBounds {
    left: f32,
    right: f32,
    width: f32,
    strip: f32,
    dock_inset: f32,
    top: f32,
    height: f32,
}

fn editor_drawer_bounds(
    viewport_width: f32,
    viewport_height: f32,
    sidebar_width: Option<f32>,
    dock_panel_width: Option<f32>,
) -> EditorDrawerBounds {
    let sidebar_total = sidebar_width.map_or(0.0, |width| width + SPLITTER_WIDTH);
    let dock_inset = DOCK_RAIL_WIDTH + dock_panel_width.map_or(0.0, |width| width + SPLITTER_WIDTH);
    let right = (viewport_width - dock_inset).max(0.0);
    // Keep a minimal editor at the smallest supported window size. On wider
    // windows the requested quarter remains the left edge, while a wide
    // sidebar grows the visible terminal strip instead of shrinking the
    // drawer below usability.
    let max_left = (right - DRAWER_MIN_WIDTH).max(0.0);
    let left = (viewport_width * DRAWER_LEFT_RATIO)
        .max(sidebar_total + MIN_TERMINAL_WIDTH)
        .min(max_left);
    let width = (right - left).max(0.0);
    let top = TITLEBAR_HEIGHT.min(viewport_height);

    EditorDrawerBounds {
        left,
        right,
        width,
        strip: (left - sidebar_total).max(0.0),
        dock_inset,
        top,
        height: (viewport_height - top).max(0.0),
    }
}

impl CobDeckApp {
    pub(super) fn reveal_editor_drawer(&mut self) {
        if self.settings.editor_mode != EditorMode::Drawer || self.editors.is_empty() {
            return;
        }
        self.editor_drawer_close_generation = self.editor_drawer_close_generation.wrapping_add(1);
        self.editor_drawer_open = true;
        self.editor_drawer_closing = false;
    }

    pub(super) fn toggle_editor_drawer(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.editor_drawer_open {
            self.collapse_editor_drawer(window, cx);
        } else if !self.editors.is_empty() {
            self.reveal_editor_drawer();
            self.focus_editor_pending = true;
            cx.notify();
        }
    }

    pub(super) fn collapse_editor_drawer(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.editor_drawer_open && !self.editor_drawer_closing {
            return;
        }
        self.editor_drawer_open = false;
        self.editor_drawer_close_generation = self.editor_drawer_close_generation.wrapping_add(1);
        self.focus_editor_pending = false;
        self.focus_editor_attempts = 0;
        self.focus_active(window, cx);

        let animation = self.enter_animation();
        if animation.is_some() && !self.editors.is_empty() {
            self.editor_drawer_closing = true;
            let generation = self.editor_drawer_close_generation;
            let duration = u64::from(self.theme.motion().duration_ms.max(1));
            cx.spawn(async move |this, cx| {
                gpui::Timer::after(Duration::from_millis(duration)).await;
                let _ = this.update(cx, |this, cx| {
                    if this.editor_drawer_close_generation == generation && !this.editor_drawer_open
                    {
                        this.editor_drawer_closing = false;
                        cx.notify();
                    }
                });
            })
            .detach();
        } else {
            self.editor_drawer_closing = false;
        }
        cx.notify();
    }

    /// Reset runtime drawer state when its editor set is replaced wholesale,
    /// for example by switching workspace or host.
    pub(super) fn reset_editor_drawer(&mut self) {
        self.editor_drawer_close_generation = self.editor_drawer_close_generation.wrapping_add(1);
        self.editor_drawer_open = false;
        self.editor_drawer_closing = false;
    }

    pub(super) fn render_editor_drawer(
        &self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let (viewport_width, viewport_height) = logical_window_size(window);
        let dock_panel_width = self
            .show_dock
            .then(|| self.dock_panel_width(viewport_width));
        let bounds = editor_drawer_bounds(
            viewport_width,
            viewport_height,
            self.sidebar_open.then_some(self.settings.sidebar_width),
            dock_panel_width,
        );
        if !self.editor_drawer_open && !self.editor_drawer_closing {
            return kit::icon_button(
                div()
                    .id("editor-drawer-expand")
                    .absolute()
                    .occlude()
                    .top(px(bounds.top))
                    .right(px(bounds.dock_inset))
                    .w(px(EDITOR_DRAWER_TOGGLE_WIDTH))
                    .h(px(TOP_BAR_HEIGHT))
                    .flex()
                    .items_center()
                    .justify_center()
                    .bg(self.chrome_bg(self.theme.panel))
                    .border_l_1()
                    .border_b_1()
                    .border_color(rgba(self.theme.border))
                    .text_xs()
                    .text_color(rgba(self.theme.muted)),
                &self.theme,
            )
            .on_click(cx.listener(|this, _event, window, cx| {
                this.toggle_editor_drawer(window, cx);
            }))
            .child("«")
            .into_any_element();
        }

        let animation = self.enter_animation();
        let overlay = div()
            .id("editor-drawer-left-overlay")
            .absolute()
            .top(px(bounds.top))
            .bottom_0()
            .left_0()
            .w(px(bounds.left))
            .bg(self.theme.overlay_at(DRAWER_OVERLAY_ALPHA))
            .occlude()
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _event, window, cx| {
                    cx.stop_propagation();
                    this.collapse_editor_drawer(window, cx);
                }),
            );
        let overlay = if self.editor_drawer_open {
            crate::ui::motion::fade_in(overlay, "editor-drawer-overlay-enter", animation.clone())
        } else {
            crate::ui::motion::fade_out(overlay, "editor-drawer-overlay-exit", animation.clone())
        };

        let panel = div()
            .id("editor-drawer-panel")
            .relative()
            .w(px(bounds.width))
            .h_full()
            .flex_shrink_0()
            .flex()
            .flex_col()
            .overflow_hidden()
            .rounded_l(px(DRAWER_RADIUS))
            .border_l_1()
            .border_color(rgba(self.theme.border))
            .bg(self.glass_surface_bg(self.theme.editor_bg))
            .shadow(material::drawer_shadow(&self.theme))
            .occlude()
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _event, window, _cx| {
                    window.focus(&this.editor_focus);
                    this.focus_editor_pending = false;
                }),
            )
            .child(self.render_editor(window, cx));
        let panel = if self.editor_drawer_open {
            crate::ui::motion::slide_in_right(
                panel,
                "editor-drawer-panel-enter",
                animation,
                bounds.width,
            )
        } else {
            crate::ui::motion::slide_out_right(
                panel,
                "editor-drawer-panel-exit",
                animation,
                bounds.width,
            )
        };

        div()
            .absolute()
            .top_0()
            .left_0()
            .size_full()
            .child(overlay)
            .child(
                div()
                    .id("editor-drawer-clip")
                    .absolute()
                    .top(px(bounds.top))
                    .bottom_0()
                    .left_0()
                    .right(px(bounds.dock_inset))
                    .overflow_hidden()
                    .flex()
                    .justify_end()
                    .child(panel),
            )
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn drawer_bounds_match_the_reference_window() {
        let bounds = editor_drawer_bounds(1720.0, 1000.0, Some(248.0), Some(288.0));
        assert_eq!(
            bounds,
            EditorDrawerBounds {
                left: 430.0,
                right: 1385.0,
                width: 955.0,
                strip: 181.0,
                dock_inset: 335.0,
                top: 30.0,
                height: 970.0,
            }
        );
    }

    #[test]
    fn drawer_bounds_keep_a_usable_editor_at_the_minimum_window_width() {
        let bounds = editor_drawer_bounds(760.0, 600.0, Some(248.0), Some(288.0));
        assert_eq!(bounds.width, DRAWER_MIN_WIDTH);
        assert_eq!(bounds.left, 265.0);
        assert_eq!(bounds.strip, 16.0);
        assert!(bounds.right > bounds.left);
    }

    #[test]
    fn drawer_bounds_track_closed_sidebar_and_dock() {
        let no_sidebar = editor_drawer_bounds(1720.0, 1000.0, None, Some(288.0));
        assert_eq!(no_sidebar.left, 430.0);
        assert_eq!(no_sidebar.strip, 430.0);
        assert_eq!(no_sidebar.width, 955.0);

        let no_dock = editor_drawer_bounds(1720.0, 1000.0, Some(248.0), None);
        assert_eq!(no_dock.right, 1674.0);
        assert_eq!(no_dock.width, 1244.0);
    }

    #[test]
    fn a_wide_sidebar_grows_the_terminal_strip() {
        let bounds = editor_drawer_bounds(1720.0, 1000.0, Some(360.0), Some(288.0));
        assert_eq!(bounds.left, 521.0);
        assert_eq!(bounds.strip, 160.0);
        assert_eq!(bounds.width, 864.0);
    }
}
