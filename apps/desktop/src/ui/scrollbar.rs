//! Shared state for custom-painted scrollbars.
//!
//! GPUI does not provide a common scrollbar base for the terminal and the
//! virtualized editor lists, so both embed this small state machine. Keeping
//! the visibility rule here prevents their hover, drag, and activity behavior
//! from drifting apart.

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct ScrollbarBase {
    hovered: bool,
    dragging: bool,
    /// The represented axis changed recently. The owner schedules the timer
    /// that clears this flag so a wheel gesture does not hide the thumb before
    /// the user can read its position.
    active: bool,
}

impl ScrollbarBase {
    pub(crate) fn is_visible(self) -> bool {
        self.hovered || self.dragging || self.active
    }

    pub(crate) fn set_hovered(&mut self, hovered: bool) -> bool {
        if self.hovered == hovered {
            return false;
        }
        self.hovered = hovered;
        true
    }

    pub(crate) fn set_dragging(&mut self, dragging: bool) -> bool {
        if self.dragging == dragging {
            return false;
        }
        self.dragging = dragging;
        true
    }

    pub(crate) fn set_active(&mut self, active: bool) -> bool {
        if self.active == active {
            return false;
        }
        self.active = active;
        true
    }
}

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
