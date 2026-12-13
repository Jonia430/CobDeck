//! Pure status precedence for the sidebar and tab bar.
//!
//! The colour and motion of a status indicator are decided here, without a
//! window, so the rules can be tested and every surface (workspace row and
//! tab) speaks the same order:
//!
//! 1. an agent waiting for approval / blocked / errored is red and steady;
//! 2. a finished-and-unread turn is green and steady (it outranks a working
//!    sibling because it is waiting to be read);
//! 3. an agent working is yellow and pulses; thinking is yellow but steady;
//! 4. a quiet pane is grey;
//! 5. a tab whose shells all exited is red, even without an agent.
//!
//! The first row that applies wins; a green finished mark never pulses.

use cob_agent::SessionStatus;

use super::motion::StatusMotion;
/// The semantic colour of an indicator. Resolved against the gpui-kit theme at
/// paint time, so the model holds no `Hsla`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StatusTone {
    Muted,
    Success,
    Warning,
    Danger,
}

/// What one indicator should look like.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Indicator {
    pub tone: StatusTone,
    pub motion: StatusMotion,
}

/// Fold one terminal pane into an aggregate. The flags are collected by the
/// caller because only it can read the session metadata.
#[derive(Default, Clone, Copy, Debug)]
pub struct Flags {
    pub has_agent: bool,
    pub attention: bool,
    pub working: bool,
    pub blinking: bool,
    pub finished: bool,
    pub panes: usize,
    pub exited: usize,
}

impl Flags {
    pub fn add(
        &mut self,
        has_agent: bool,
        status: SessionStatus,
        finished_unread: bool,
        exited: bool,
    ) {
        self.panes += 1;
        if exited {
            self.exited += 1;
        }
        if !has_agent {
            return;
        }
        self.has_agent = true;
        match status {
            SessionStatus::Waiting | SessionStatus::Blocked | SessionStatus::Error => {
                self.attention = true;
            }
            SessionStatus::Working => {
                self.working = true;
                self.blinking = true;
            }
            SessionStatus::Thinking => self.working = true,
            _ => {}
        }
        if finished_unread {
            self.finished = true;
        }
    }
}

/// A tab's indicator. Only tabs that contain at least one terminal get a dot:
/// editor and diff-only tabs have no session state to report. A terminal tab
/// with no agent still gets a muted dot, and an all-exited tab gets red.
pub fn tab_indicator(flags: Flags) -> Option<Indicator> {
    if flags.panes == 0 {
        return None;
    }
    let mut indicator = agent_indicator(flags);
    if indicator.tone == StatusTone::Muted && flags.exited == flags.panes {
        indicator.tone = StatusTone::Danger;
    }
    Some(indicator)
}

fn agent_indicator(flags: Flags) -> Indicator {
    let tone = if flags.attention {
        StatusTone::Danger
    } else if flags.finished {
        StatusTone::Success
    } else if flags.working {
        StatusTone::Warning
    } else {
        StatusTone::Muted
    };
    // A working dot pulses only when an actual work turn produced it and no
    // attention state outranks it.
    let motion = if tone == StatusTone::Warning && flags.blinking {
        StatusMotion::WORKING
    } else {
        StatusMotion::Steady
    };
    Indicator { tone, motion }
}

/// One session row. This mirrors 0.1's status mapping: working/thinking amber,
/// attention red, finished-unread green, and idle/starting/exited grey.
pub fn session_indicator(status: SessionStatus, finished_unread: bool) -> Indicator {
    let tone = match status {
        SessionStatus::Starting | SessionStatus::Unknown => StatusTone::Muted,
        SessionStatus::Working | SessionStatus::Thinking => StatusTone::Warning,
        SessionStatus::Waiting | SessionStatus::Blocked | SessionStatus::Error => {
            StatusTone::Danger
        }
        SessionStatus::Idle if finished_unread => StatusTone::Success,
        SessionStatus::Idle | SessionStatus::Exited => StatusTone::Muted,
    };
    let motion = if status == SessionStatus::Working {
        StatusMotion::WORKING
    } else {
        StatusMotion::Steady
    };
    Indicator { tone, motion }
}

/// A workspace row's indicator. A workspace with no agent at all has no dot;
/// one with an agent shows its aggregate state. Unlike a tab, an all-exited
/// workspace remains grey, matching 0.1's session-oriented workspace summary.
pub fn workspace_indicator(flags: Flags) -> Option<Indicator> {
    flags.has_agent.then(|| agent_indicator(flags))
}

#[cfg(test)]
mod tests {
    use cob_agent::SessionStatus;

    use super::{
        Flags, Indicator, StatusTone, session_indicator, tab_indicator, workspace_indicator,
    };
    use crate::ui::motion::StatusMotion;

    fn flags(has_agent: bool, status: SessionStatus, finished: bool, exited: bool) -> Flags {
        let mut flags = Flags::default();
        flags.add(has_agent, status, finished, exited);
        flags
    }

    #[test]
    fn an_idle_agent_with_nothing_unread_is_muted() {
        assert_eq!(
            tab_indicator(flags(true, SessionStatus::Idle, false, false))
                .unwrap()
                .tone,
            StatusTone::Muted
        );
    }

    #[test]
    fn a_finished_unread_turn_is_green_and_steady() {
        let indicator = tab_indicator(flags(true, SessionStatus::Idle, true, false)).unwrap();
        assert_eq!(indicator.tone, StatusTone::Success);
        assert_eq!(indicator.motion, StatusMotion::Steady);
    }

    #[test]
    fn work_pulses_and_thinking_stays_steady() {
        let working = tab_indicator(flags(true, SessionStatus::Working, false, false)).unwrap();
        assert_eq!(working.tone, StatusTone::Warning);
        assert_eq!(working.motion, StatusMotion::WORKING);
        let thinking = tab_indicator(flags(true, SessionStatus::Thinking, false, false)).unwrap();
        assert_eq!(thinking.tone, StatusTone::Warning);
        assert_eq!(thinking.motion, StatusMotion::Steady);
    }

    #[test]
    fn attention_outranks_a_working_sibling() {
        let mut flags = flags(true, SessionStatus::Working, false, false);
        flags.add(true, SessionStatus::Blocked, false, false);
        let indicator = tab_indicator(flags).unwrap();
        assert_eq!(indicator.tone, StatusTone::Danger);
        assert_eq!(indicator.motion, StatusMotion::Steady);
    }

    #[test]
    fn a_finished_turn_outranks_a_working_sibling() {
        let mut flags = flags(true, SessionStatus::Working, false, false);
        flags.add(true, SessionStatus::Idle, true, false);
        let indicator = tab_indicator(flags).unwrap();
        assert_eq!(indicator.tone, StatusTone::Success);
        assert_eq!(indicator.motion, StatusMotion::Steady);
    }

    #[test]
    fn a_tab_without_an_agent_is_muted_unless_every_shell_exited() {
        let quiet = tab_indicator(flags(false, SessionStatus::Idle, false, false)).unwrap();
        assert_eq!(quiet.tone, StatusTone::Muted);
        let exited = tab_indicator(flags(false, SessionStatus::Exited, false, true)).unwrap();
        assert_eq!(exited.tone, StatusTone::Danger);
    }

    #[test]
    fn editor_and_diff_only_tabs_have_no_indicator() {
        assert_eq!(tab_indicator(Flags::default()), None);
    }

    #[test]
    fn a_session_uses_the_same_status_colours_as_0_1() {
        assert_eq!(
            session_indicator(SessionStatus::Working, false).tone,
            StatusTone::Warning
        );
        assert_eq!(
            session_indicator(SessionStatus::Thinking, false).tone,
            StatusTone::Warning
        );
        assert_eq!(
            session_indicator(SessionStatus::Blocked, false).tone,
            StatusTone::Danger
        );
        assert_eq!(
            session_indicator(SessionStatus::Idle, true).tone,
            StatusTone::Success
        );
        assert_eq!(
            session_indicator(SessionStatus::Idle, false).tone,
            StatusTone::Muted
        );
        assert_eq!(
            session_indicator(SessionStatus::Starting, false).tone,
            StatusTone::Muted
        );
        assert_eq!(
            session_indicator(SessionStatus::Exited, false).tone,
            StatusTone::Muted
        );
    }

    #[test]
    fn a_workspace_shows_no_dot_without_an_agent() {
        assert_eq!(
            workspace_indicator(flags(false, SessionStatus::Idle, false, false)),
            None
        );
        let indicator = workspace_indicator(flags(true, SessionStatus::Working, false, false));
        assert_eq!(
            indicator,
            Some(Indicator {
                tone: StatusTone::Warning,
                motion: StatusMotion::WORKING,
            })
        );
    }

    #[test]
    fn an_all_exited_workspace_stays_grey() {
        assert_eq!(
            workspace_indicator(flags(true, SessionStatus::Exited, false, true)),
            Some(Indicator {
                tone: StatusTone::Muted,
                motion: StatusMotion::Steady,
            })
        );
    }
}
