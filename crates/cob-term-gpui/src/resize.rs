//! Resize policy for terminal views.
//!
//! Local and stream sessions follow the pane: a window or splitter change
//! resizes the logical grid. Projection sessions are different: the
//! authoritative grid lives on the session authority and must stay stable
//! while the client pane changes, so pane bounds only change the display
//! viewport. [`ResizePolicy::Manual`] enforces that contract and leaves
//! geometry changes to an explicit [`crate::TerminalView::resize_session`].

/// How pane measurements are mapped to the session's logical grid.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ResizePolicy {
    /// Pane bounds resize the session grid. Used by local and stream sessions.
    #[default]
    Auto,
    /// Pane bounds only change the display viewport; the logical grid changes
    /// only through an explicit resize. Used by projection sessions.
    Manual,
}

/// One ordered grid-resize command to issue for the session handle.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum ResizeCommand {
    /// The first real size of a session skips the PTY settle delay.
    Initial { cols: u16, rows: u16 },
    /// An ordinary resize follows the coalescing path.
    Resize { cols: u16, rows: u16 },
}

/// Pure state behind the widget's resize policy: tracks the last logical size
/// sent to the session so automatic paints and explicit requests stay
/// idempotent and never send duplicate commands.
#[derive(Debug, Default)]
pub(super) struct ResizeState {
    policy: ResizePolicy,
    last_size: (u16, u16),
    initial_sent: bool,
}

impl ResizeState {
    pub(super) fn policy(&self) -> ResizePolicy {
        self.policy
    }

    /// Switch policy. Leaving `Manual` forgets the last size so the next auto
    /// measurement re-syncs the grid with the pane; entering `Manual` keeps
    /// the current logical size as the idempotence baseline.
    pub(super) fn set_policy(&mut self, policy: ResizePolicy) {
        if policy == self.policy {
            return;
        }
        self.policy = policy;
        if policy == ResizePolicy::Auto {
            self.last_size = (0, 0);
        }
    }

    /// Automatic measurement from pane bounds. Under [`ResizePolicy::Manual`]
    /// this never changes the logical grid.
    pub(super) fn auto_resize(&mut self, cols: u16, rows: u16) -> Option<ResizeCommand> {
        if self.policy == ResizePolicy::Manual {
            return None;
        }
        self.command(cols, rows)
    }

    /// Explicit logical resize, allowed under both policies and idempotent for
    /// the current size.
    pub(super) fn explicit_resize(&mut self, cols: u16, rows: u16) -> Option<ResizeCommand> {
        self.command(cols, rows)
    }

    /// A font/style/inset change alters the auto-measured grid: force the next
    /// automatic measurement to re-issue its size. Under `Manual` the logical
    /// grid is unaffected, so the explicit-size baseline stays intact.
    pub(super) fn metrics_changed(&mut self) {
        if self.policy == ResizePolicy::Auto {
            self.last_size = (0, 0);
        }
    }

    fn command(&mut self, cols: u16, rows: u16) -> Option<ResizeCommand> {
        if cols == 0 || rows == 0 || self.last_size == (cols, rows) {
            return None;
        }
        self.last_size = (cols, rows);
        if self.initial_sent {
            Some(ResizeCommand::Resize { cols, rows })
        } else {
            self.initial_sent = true;
            Some(ResizeCommand::Initial { cols, rows })
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn auto_policy_follows_the_pane_once_per_size() {
        let mut state = ResizeState::default();
        assert_eq!(state.policy(), ResizePolicy::Auto);
        assert_eq!(
            state.auto_resize(100, 30),
            Some(ResizeCommand::Initial {
                cols: 100,
                rows: 30
            })
        );
        assert_eq!(state.auto_resize(100, 30), None, "same size is idempotent");
        assert_eq!(
            state.auto_resize(120, 32),
            Some(ResizeCommand::Resize {
                cols: 120,
                rows: 32
            })
        );
        assert_eq!(
            state.auto_resize(0, 32),
            None,
            "zero dimensions are ignored"
        );
    }

    #[test]
    fn manual_policy_never_resizes_from_pane_bounds() {
        let mut state = ResizeState::default();
        state.set_policy(ResizePolicy::Manual);
        assert_eq!(state.policy(), ResizePolicy::Manual);
        for (cols, rows) in [(100, 30), (120, 32), (40, 12), (180, 50)] {
            assert_eq!(
                state.auto_resize(cols, rows),
                None,
                "pane changes must not touch the logical grid"
            );
        }
    }

    #[test]
    fn manual_policy_only_resizes_explicitly_and_idempotently() {
        let mut state = ResizeState::default();
        state.set_policy(ResizePolicy::Manual);
        assert_eq!(
            state.explicit_resize(110, 32),
            Some(ResizeCommand::Initial {
                cols: 110,
                rows: 32
            })
        );
        assert_eq!(
            state.explicit_resize(110, 32),
            None,
            "the same explicit size is sent once"
        );
        // A pane measurement in between leaves the explicit baseline alone.
        assert_eq!(state.auto_resize(60, 20), None);
        assert_eq!(state.explicit_resize(110, 32), None);
        assert_eq!(
            state.explicit_resize(90, 24),
            Some(ResizeCommand::Resize { cols: 90, rows: 24 })
        );
        assert_eq!(state.explicit_resize(0, 24), None);
    }

    #[test]
    fn metric_changes_keep_manual_geometry_and_resync_auto() {
        let mut manual = ResizeState::default();
        manual.set_policy(ResizePolicy::Manual);
        assert!(manual.explicit_resize(100, 30).is_some());
        manual.metrics_changed();
        assert_eq!(
            manual.explicit_resize(100, 30),
            None,
            "a font change must not let the pane re-issue the explicit size"
        );
        assert_eq!(manual.auto_resize(100, 30), None);

        let mut auto = ResizeState::default();
        assert!(auto.auto_resize(100, 30).is_some());
        auto.metrics_changed();
        assert_eq!(
            auto.auto_resize(100, 30),
            Some(ResizeCommand::Resize {
                cols: 100,
                rows: 30
            }),
            "a metric change re-measures the auto-sized grid"
        );
    }

    #[test]
    fn switching_back_to_auto_resyncs_with_the_pane() {
        let mut state = ResizeState::default();
        state.set_policy(ResizePolicy::Manual);
        assert!(state.explicit_resize(100, 30).is_some());
        state.set_policy(ResizePolicy::Auto);
        assert_eq!(
            state.auto_resize(100, 30),
            Some(ResizeCommand::Resize {
                cols: 100,
                rows: 30
            }),
            "Auto forgets the manual size so the next paint matches the pane"
        );
    }
}
