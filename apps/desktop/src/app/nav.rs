//! Editor navigation history (Alt+Left / Alt+Right).

pub(super) const NAV_HISTORY_LIMIT: usize = 100;

/// A caret position the editor can jump back to. Line and column are stored
/// rather than a byte offset because the file can be reloaded from disk before
/// the jump happens.
#[derive(Clone, Debug, PartialEq)]
pub(super) struct NavPosition {
    pub(super) path: String,
    pub(super) line: usize,
    pub(super) column: usize,
}

/// Alt+Left / Alt+Right history. It lives on the app, not on a single
/// `OpenFile`, because retracing jumps across files is the point.
#[derive(Default)]
pub(super) struct NavigationHistory {
    pub(super) back: Vec<NavPosition>,
    pub(super) forward: Vec<NavPosition>,
}

impl NavigationHistory {
    /// Remember `position` before a deliberate jump to `target`. Jumping to
    /// where the caret already is does not create a step, and repeating the
    /// note for one jump (palette selection -> `open_path`) stays a single
    /// entry.
    pub(super) fn note(&mut self, position: Option<NavPosition>, target: &NavPosition) {
        let Some(position) = position else {
            return;
        };
        if &position == target || self.back.last() == Some(&position) {
            return;
        }
        push_bounded(&mut self.back, position);
        self.forward.clear();
    }

    pub(super) fn go_back(&mut self, current: Option<NavPosition>) -> Option<NavPosition> {
        let target = self.back.pop()?;
        if let Some(current) = current {
            if current != target {
                push_bounded(&mut self.forward, current);
            }
        }
        Some(target)
    }

    pub(super) fn go_forward(&mut self, current: Option<NavPosition>) -> Option<NavPosition> {
        let target = self.forward.pop()?;
        if let Some(current) = current {
            if current != target {
                push_bounded(&mut self.back, current);
            }
        }
        Some(target)
    }
}

pub(super) fn push_bounded(stack: &mut Vec<NavPosition>, position: NavPosition) {
    stack.push(position);
    if stack.len() > NAV_HISTORY_LIMIT {
        stack.remove(0);
    }
}
