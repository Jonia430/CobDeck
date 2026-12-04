//! Pure status precedence for the sidebar, tab bar and status bar.
//!
//! The colour and motion of a status indicator are decided here, without a
//! window, so the rules can be tested and every surface (workspace row, tab,
//! status bar) speaks the same order:
//!
//! 1. an agent waiting for approval / blocked / errored is red and steady;
//! 2. a finished-and-unread turn is green and steady (it outranks a working
//!    sibling because it is waiting to be read);
//! 3. an agent working is yellow and pulses; thinking is yellow but steady;
//! 4. a quiet pane is muted;
//! 5. a tab whose shells all exited is red, even without an agent.
//!
//! The first row that applies wins; a green finished mark never pulses.

use cob_agent::SessionStatus;

use super::motion::StatusMotion;
use crate::i18n::tr;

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

/// The colour of one agent session, before aggregation.
pub fn session_tone(status: SessionStatus, finished_unread: bool) -> StatusTone {
    match status {
        SessionStatus::Starting | SessionStatus::Unknown => StatusTone::Muted,
        SessionStatus::Working | SessionStatus::Thinking => StatusTone::Warning,
        SessionStatus::Waiting | SessionStatus::Blocked => StatusTone::Danger,
        SessionStatus::Idle if finished_unread => StatusTone::Success,
        SessionStatus::Idle => StatusTone::Muted,
        SessionStatus::Exited => StatusTone::Muted,
        SessionStatus::Error => StatusTone::Danger,
    }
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

/// A tab's indicator. `has_agent` folds every pane; a tab with no agent still
/// gets a muted dot, and an all-exited tab gets red.
pub fn tab_indicator(flags: Flags) -> Indicator {
    let tone = if flags.attention {
        StatusTone::Danger
    } else if flags.finished {
        StatusTone::Success
    } else if flags.working {
        StatusTone::Warning
    } else if flags.panes > 0 && flags.exited == flags.panes {
        StatusTone::Danger
    } else {
        StatusTone::Muted
    };
    // A yellow working dot pulses only when an actual work turn produced it and
    // no attention state outranks it.
    let motion = if tone == StatusTone::Warning && flags.blinking {
        StatusMotion::WORKING
    } else {
        StatusMotion::Steady
    };
    Indicator { tone, motion }
}

/// A workspace row's indicator. A workspace with no agent at all has no dot;
/// one with an agent always shows its aggregate state.
pub fn workspace_indicator(flags: Flags) -> Option<Indicator> {
    flags.has_agent.then(|| tab_indicator(flags))
}

/// Short label for the status bar. Only shown when an agent is attached.
pub fn status_label(status: SessionStatus, finished_unread: bool) -> String {
    match status {
        SessionStatus::Starting => tr("启动中"),
        SessionStatus::Unknown => tr("未知"),
        SessionStatus::Working => tr("工作中"),
        SessionStatus::Thinking => tr("思考中"),
        SessionStatus::Waiting => tr("等待确认"),
        SessionStatus::Blocked => tr("已阻塞"),
        SessionStatus::Idle if finished_unread => tr("已完成"),
        SessionStatus::Idle => tr("空闲"),
        SessionStatus::Exited => tr("已退出"),
        SessionStatus::Error => tr("错误"),
    }
}

#[cfg(test)]
mod tests {
    use cob_agent::SessionStatus;

    use super::{
        Flags, Indicator, StatusTone, session_tone, status_label, tab_indicator,
        workspace_indicator,
    };
    use crate::i18n::tr;
    use crate::ui::motion::StatusMotion;

    fn flags(has_agent: bool, status: SessionStatus, finished: bool, exited: bool) -> Flags {
        let mut flags = Flags::default();
        flags.add(has_agent, status, finished, exited);
        flags
    }

    #[test]
    fn an_idle_agent_with_nothing_unread_is_muted() {
        assert_eq!(session_tone(SessionStatus::Idle, false), StatusTone::Muted);
        assert_eq!(
            tab_indicator(flags(true, SessionStatus::Idle, false, false)).tone,
            StatusTone::Muted
        );
    }

    #[test]
    fn a_finished_unread_turn_is_green_and_steady() {
        let indicator = tab_indicator(flags(true, SessionStatus::Idle, true, false));
        assert_eq!(indicator.tone, StatusTone::Success);
        assert_eq!(indicator.motion, StatusMotion::Steady);
        assert_eq!(status_label(SessionStatus::Idle, true), tr("已完成"));
    }

    #[test]
    fn work_pulses_and_thinking_stays_steady() {
        let working = tab_indicator(flags(true, SessionStatus::Working, false, false));
        assert_eq!(working.tone, StatusTone::Warning);
        assert_eq!(working.motion, StatusMotion::WORKING);
        let thinking = tab_indicator(flags(true, SessionStatus::Thinking, false, false));
        assert_eq!(thinking.tone, StatusTone::Warning);
        assert_eq!(thinking.motion, StatusMotion::Steady);
    }

    #[test]
    fn attention_outranks_a_working_sibling() {
        let mut flags = flags(true, SessionStatus::Working, false, false);
        flags.add(true, SessionStatus::Blocked, false, false);
        let indicator = tab_indicator(flags);
        assert_eq!(indicator.tone, StatusTone::Danger);
        assert_eq!(indicator.motion, StatusMotion::Steady);
    }

    #[test]
    fn a_finished_turn_outranks_a_working_sibling() {
        let mut flags = flags(true, SessionStatus::Working, false, false);
        flags.add(true, SessionStatus::Idle, true, false);
        let indicator = tab_indicator(flags);
        assert_eq!(indicator.tone, StatusTone::Success);
        assert_eq!(indicator.motion, StatusMotion::Steady);
    }

    #[test]
    fn a_tab_without_an_agent_is_muted_unless_every_shell_exited() {
        let quiet = tab_indicator(flags(false, SessionStatus::Idle, false, false));
        assert_eq!(quiet.tone, StatusTone::Muted);
        let exited = tab_indicator(flags(false, SessionStatus::Exited, false, true));
        assert_eq!(exited.tone, StatusTone::Danger);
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
}
