//! Pure status precedence for the sidebar and tab bar.
//!
//! The colour and motion of a status indicator are decided here, without a
//! window, so the rules can be tested and every surface (workspace row, tab
//! and priority-sorted session list) speaks the same order:
//!
//! 1. an agent waiting for approval / blocked / errored is red and steady;
//! 2. a finished-and-unread turn is green and steady (it outranks a working
//!    sibling because it is waiting to be read);
//! 3. an agent working is yellow and pulses; thinking is yellow but steady;
//! 4. a quiet agent is grey.
//! 5. plain terminals have no indicator and sort after every Agent session.
//!
//! The first row that applies wins; a green finished mark never pulses.
//! Indicators are strictly Agent status surfaces: tabs, workspace rows and
//! session rows without an Agent produce no indicator.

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
}

impl Flags {
    pub fn add(&mut self, has_agent: bool, status: SessionStatus, finished_unread: bool) {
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

/// A tab's indicator. Only tabs that contain an Agent get a dot; plain
/// terminal, editor and diff-only tabs have no Agent status to report.
pub fn tab_indicator(flags: Flags) -> Option<Indicator> {
    flags.has_agent.then(|| agent_indicator(flags))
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

/// One Agent session row. This mirrors 0.1's status mapping: working/thinking
/// amber, attention red, finished-unread green, and idle/starting/exited grey.
/// A plain terminal row has no Agent status and produces no indicator.
pub fn session_indicator(
    has_agent: bool,
    status: SessionStatus,
    finished_unread: bool,
) -> Option<Indicator> {
    if !has_agent {
        return None;
    }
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
    Some(Indicator { tone, motion })
}

/// Paint order for the session list's priority sort. Lower numbers come
/// first. Working outranks thinking within the yellow band because its
/// pulsing indicator means a turn is actively executing. Rows without an
/// indicator (plain terminals) come last; ties keep the list's default/manual
/// order because callers use a stable sort.
pub fn session_priority_rank(indicator: Option<Indicator>) -> u8 {
    match indicator {
        Some(Indicator {
            tone: StatusTone::Danger,
            ..
        }) => 0,
        Some(Indicator {
            tone: StatusTone::Success,
            ..
        }) => 1,
        Some(Indicator {
            tone: StatusTone::Warning,
            motion,
        }) if motion != StatusMotion::Steady => 2,
        Some(Indicator {
            tone: StatusTone::Warning,
            ..
        }) => 3,
        Some(Indicator {
            tone: StatusTone::Muted,
            ..
        }) => 4,
        None => 5,
    }
}

/// A workspace row's indicator. A workspace with no agent at all has no dot;
/// one with an agent shows its aggregate state.
pub fn workspace_indicator(flags: Flags) -> Option<Indicator> {
    flags.has_agent.then(|| agent_indicator(flags))
}

#[cfg(test)]
mod tests {
    use cob_agent::SessionStatus;

    use super::{
        Flags, Indicator, StatusTone, session_indicator, session_priority_rank, tab_indicator,
        workspace_indicator,
    };
    use crate::ui::motion::StatusMotion;

    fn flags(has_agent: bool, status: SessionStatus, finished: bool) -> Flags {
        let mut flags = Flags::default();
        flags.add(has_agent, status, finished);
        flags
    }

    #[test]
    fn an_idle_agent_with_nothing_unread_is_muted() {
        assert_eq!(
            tab_indicator(flags(true, SessionStatus::Idle, false))
                .unwrap()
                .tone,
            StatusTone::Muted
        );
    }

    #[test]
    fn a_finished_unread_turn_is_green_and_steady() {
        let indicator = tab_indicator(flags(true, SessionStatus::Idle, true)).unwrap();
        assert_eq!(indicator.tone, StatusTone::Success);
        assert_eq!(indicator.motion, StatusMotion::Steady);
    }

    #[test]
    fn work_pulses_and_thinking_stays_steady() {
        let working = tab_indicator(flags(true, SessionStatus::Working, false)).unwrap();
        assert_eq!(working.tone, StatusTone::Warning);
        assert_eq!(working.motion, StatusMotion::WORKING);
        let thinking = tab_indicator(flags(true, SessionStatus::Thinking, false)).unwrap();
        assert_eq!(thinking.tone, StatusTone::Warning);
        assert_eq!(thinking.motion, StatusMotion::Steady);
    }

    #[test]
    fn attention_outranks_a_working_sibling() {
        let mut flags = flags(true, SessionStatus::Working, false);
        flags.add(true, SessionStatus::Blocked, false);
        let indicator = tab_indicator(flags).unwrap();
        assert_eq!(indicator.tone, StatusTone::Danger);
        assert_eq!(indicator.motion, StatusMotion::Steady);
    }

    #[test]
    fn a_finished_turn_outranks_a_working_sibling() {
        let mut flags = flags(true, SessionStatus::Working, false);
        flags.add(true, SessionStatus::Idle, true);
        let indicator = tab_indicator(flags).unwrap();
        assert_eq!(indicator.tone, StatusTone::Success);
        assert_eq!(indicator.motion, StatusMotion::Steady);
    }

    #[test]
    fn a_tab_without_an_agent_has_no_indicator() {
        assert_eq!(
            tab_indicator(flags(false, SessionStatus::Idle, false)),
            None
        );
        assert_eq!(
            tab_indicator(flags(false, SessionStatus::Working, false)),
            None
        );
        assert_eq!(
            tab_indicator(flags(false, SessionStatus::Exited, false)),
            None
        );
    }

    #[test]
    fn editor_and_diff_only_tabs_have_no_indicator() {
        assert_eq!(tab_indicator(Flags::default()), None);
    }

    #[test]
    fn a_session_uses_the_same_status_colours_as_0_1() {
        assert_eq!(
            session_indicator(true, SessionStatus::Working, false)
                .unwrap()
                .tone,
            StatusTone::Warning
        );
        assert_eq!(
            session_indicator(true, SessionStatus::Thinking, false)
                .unwrap()
                .tone,
            StatusTone::Warning
        );
        assert_eq!(
            session_indicator(true, SessionStatus::Blocked, false)
                .unwrap()
                .tone,
            StatusTone::Danger
        );
        assert_eq!(
            session_indicator(true, SessionStatus::Idle, true)
                .unwrap()
                .tone,
            StatusTone::Success
        );
        assert_eq!(
            session_indicator(true, SessionStatus::Idle, false)
                .unwrap()
                .tone,
            StatusTone::Muted
        );
        assert_eq!(
            session_indicator(true, SessionStatus::Starting, false)
                .unwrap()
                .tone,
            StatusTone::Muted
        );
        assert_eq!(
            session_indicator(true, SessionStatus::Exited, false)
                .unwrap()
                .tone,
            StatusTone::Muted
        );
    }

    #[test]
    fn a_plain_terminal_session_has_no_indicator() {
        assert_eq!(session_indicator(false, SessionStatus::Idle, false), None);
        assert_eq!(
            session_indicator(false, SessionStatus::Working, false),
            None
        );
        assert_eq!(session_indicator(false, SessionStatus::Exited, false), None);
    }

    #[test]
    fn session_priority_sort_follows_the_indicator_precedence() {
        let ranks = [
            session_indicator(true, SessionStatus::Blocked, false),
            session_indicator(true, SessionStatus::Idle, true),
            session_indicator(true, SessionStatus::Working, false),
            session_indicator(true, SessionStatus::Thinking, false),
            session_indicator(true, SessionStatus::Idle, false),
            None,
        ]
        .map(session_priority_rank);

        assert_eq!(ranks, [0, 1, 2, 3, 4, 5]);
        assert_eq!(
            session_priority_rank(session_indicator(true, SessionStatus::Waiting, false)),
            session_priority_rank(session_indicator(true, SessionStatus::Error, false))
        );
    }

    #[test]
    fn a_workspace_shows_no_dot_without_an_agent() {
        assert_eq!(
            workspace_indicator(flags(false, SessionStatus::Idle, false)),
            None
        );
        let indicator = workspace_indicator(flags(true, SessionStatus::Working, false));
        assert_eq!(
            indicator,
            Some(Indicator {
                tone: StatusTone::Warning,
                motion: StatusMotion::WORKING,
            })
        );
    }

    #[test]
    fn an_exited_agent_workspace_stays_grey() {
        assert_eq!(
            workspace_indicator(flags(true, SessionStatus::Exited, false)),
            Some(Indicator {
                tone: StatusTone::Muted,
                motion: StatusMotion::Steady,
            })
        );
    }
}
