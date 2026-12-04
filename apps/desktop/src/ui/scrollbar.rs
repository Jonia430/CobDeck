//! Shared state for custom-painted scrollbars.
//!
//! The state machine now lives in `cob-terminal-ui` so the 1.0 shell uses the
//! same hover/drag/activity rule as the 0.x terminal and editor lists.
//! Re-exported here to keep the 0.x module path.

pub(crate) use cob_terminal_ui::ScrollbarBase;

/// Which axis an editor scrollbar represents. The editor keeps its own axis
/// type because the state machine itself is shared, not the list semantics.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ScrollbarAxis {
    Vertical,
    Horizontal,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scrollbar_is_hidden_until_hovered() {
        let mut scrollbar = ScrollbarBase::default();
        assert!(!scrollbar.is_visible());
        assert!(scrollbar.set_hovered(true));
        assert!(scrollbar.is_visible());
        assert!(scrollbar.set_hovered(false));
        assert!(!scrollbar.is_visible());
    }

    #[test]
    fn dragging_keeps_scrollbar_visible_outside_the_hover_area() {
        let mut scrollbar = ScrollbarBase::default();
        scrollbar.set_dragging(true);
        scrollbar.set_hovered(false);
        assert!(scrollbar.is_visible());
        scrollbar.set_dragging(false);
        assert!(!scrollbar.is_visible());
    }

    #[test]
    fn axis_activity_keeps_scrollbar_visible_until_it_expires() {
        let mut scrollbar = ScrollbarBase::default();
        assert!(scrollbar.set_active(true));
        assert!(scrollbar.is_visible());
        assert!(scrollbar.set_active(false));
        assert!(!scrollbar.is_visible());
    }

    #[test]
    fn expiring_activity_does_not_hide_a_hovered_scrollbar() {
        let mut scrollbar = ScrollbarBase::default();
        scrollbar.set_active(true);
        scrollbar.set_hovered(true);
        scrollbar.set_active(false);
        assert!(scrollbar.is_visible());
    }
}
