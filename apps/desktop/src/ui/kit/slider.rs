//! A horizontal slider for settings rows.
//!
//! The settings dialog had only toggles, selects and stepper buttons; the
//! window-opacity control needs a continuous value, so this is the one slider
//! implementation. It follows the kit's rules: colours, track, thumb, hit
//! height and pointer cursor live here; a feature passes a normalized value
//! and callbacks and never writes hover/cursor styling itself.
//!
//! The hit area is taller than the track ([`HIT_HEIGHT`]) so a 4 px line is
//! still easy to grab. A press jumps to the clicked position and a drag follows
//! while the left button is held; `on_commit` runs on release, which lets the
//! caller debounce the settings write until the user stops dragging.

use std::cell::Cell;
use std::rc::Rc;

use gpui::prelude::FluentBuilder;
use gpui::{
    App, Bounds, CursorStyle, Div, ElementId, InteractiveElement, MouseButton, ParentElement,
    Pixels, Point, Stateful, Styled, Window, div, px, rgb,
};

use crate::theme::ThemeSnapshot;

/// Height of the painted track.
pub const TRACK_HEIGHT: f32 = 4.0;
/// Diameter of the thumb.
pub const THUMB: f32 = 12.0;
/// Height of the grab area around the track.
pub const HIT_HEIGHT: f32 = 20.0;

/// `0.0..=1.0` for pointer `x` inside a track that spans `left..left + width`.
/// A zero-width track (before the first layout) reports 0 so a stray event
/// cannot divide by zero.
fn fraction_at(x: f32, left: f32, width: f32) -> f32 {
    if width <= 0.0 {
        return 0.0;
    }
    ((x - left) / width).clamp(0.0, 1.0)
}

/// A slider with `width` logical pixels of track.
///
/// `fraction` is `0.0..=1.0`. `on_change` runs for every step of a press or
/// drag; `on_commit` runs when the left button is released, inside or outside
/// the control. `enabled == false` paints the disabled colours and registers no
/// pointer handlers (a dependent row must not accept a stale click).
pub fn slider(
    id: impl Into<ElementId>,
    theme: &ThemeSnapshot,
    fraction: f32,
    width: f32,
    enabled: bool,
    on_change: impl Fn(f32, &mut Window, &mut App) + 'static,
    on_commit: impl Fn(&mut Window, &mut App) + 'static,
) -> Stateful<Div> {
    let fraction = fraction.clamp(0.0, 1.0);
    let track_color = if enabled {
        theme.border_strong
    } else {
        theme.border_soft
    };
    let live_color = if enabled {
        theme.accent
    } else {
        theme.disabled
    };
    let measured = Rc::new(Cell::new(Bounds::<Pixels>::default()));
    let on_change: Rc<dyn Fn(f32, &mut Window, &mut App)> = Rc::new(on_change);
    let on_commit: Rc<dyn Fn(&mut Window, &mut App)> = Rc::new(on_commit);

    // The value a pointer position stands for. `measured` is the track's last
    // prepainted bounds; the press may arrive before the first paint, in which
    // case the guard in `fraction_at` keeps the event inert.
    let set: Rc<dyn Fn(Point<Pixels>, &mut Window, &mut App)> = Rc::new({
        let measured = measured.clone();
        let on_change = on_change.clone();
        move |position: Point<Pixels>, window: &mut Window, cx: &mut App| {
            let bounds = measured.get();
            let fraction = fraction_at(
                f32::from(position.x),
                f32::from(bounds.origin.x),
                f32::from(bounds.size.width),
            );
            on_change(fraction, window, cx);
        }
    });

    let fill = width * fraction;
    let thumb_left = (fill - THUMB / 2.0).clamp(0.0, (width - THUMB).max(0.0));
    let track = div()
        .relative()
        .w(px(width))
        .h(px(TRACK_HEIGHT))
        .rounded_full()
        .bg(rgb(track_color))
        .child(
            div()
                .absolute()
                .left_0()
                .top_0()
                .h_full()
                .w(px(fill))
                .rounded_full()
                .bg(rgb(live_color)),
        )
        .child(
            div()
                .absolute()
                .top(px((TRACK_HEIGHT - THUMB) / 2.0))
                .left(px(thumb_left))
                .size(px(THUMB))
                .rounded_full()
                .bg(rgb(live_color)),
        );

    let hit = div()
        .on_children_prepainted(move |children, _window, _cx| {
            if let Some(bounds) = children.first() {
                measured.set(*bounds);
            }
        })
        .id(id)
        .relative()
        .flex_none()
        .w(px(width))
        .h(px(HIT_HEIGHT))
        .flex()
        .items_center()
        .when(enabled, |hit| {
            let down = set.clone();
            let moved = set.clone();
            let commit = on_commit.clone();
            let commit_out = on_commit.clone();
            hit.cursor(CursorStyle::PointingHand)
                .on_mouse_down(MouseButton::Left, move |event, window, cx| {
                    down(event.position, window, cx);
                })
                .on_mouse_move(move |event, window, cx| {
                    if event.dragging() {
                        moved(event.position, window, cx);
                    }
                })
                .on_mouse_up(MouseButton::Left, move |_event, window, cx| {
                    commit(window, cx);
                })
                .on_mouse_up_out(MouseButton::Left, move |_event, window, cx| {
                    commit_out(window, cx);
                })
        })
        .child(track);
    hit
}

#[cfg(test)]
mod tests {
    use super::fraction_at;

    #[test]
    fn a_pointer_maps_to_a_clamped_fraction() {
        assert_eq!(fraction_at(100.0, 100.0, 200.0), 0.0);
        assert_eq!(fraction_at(200.0, 100.0, 200.0), 0.5);
        assert_eq!(fraction_at(300.0, 100.0, 200.0), 1.0);
        assert_eq!(fraction_at(50.0, 100.0, 200.0), 0.0);
        assert_eq!(fraction_at(400.0, 100.0, 200.0), 1.0);
        assert_eq!(fraction_at(200.0, 100.0, 0.0), 0.0);
    }
}
