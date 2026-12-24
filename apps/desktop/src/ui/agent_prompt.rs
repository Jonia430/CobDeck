//! Agent prompt bar for authoritative server terminal panes.
//!
//! The pure model lives here so selection, reply shaping and program-status
//! presentation can be tested without a window. The rendering helper composes
//! only gpui-kit components and theme tokens.

use cob_agent::{Kind, PendingInteraction, ProgramRecord, ProgramState};
use cob_server_protocol::SessionInput;
use gpui_kit::assets::IconName;
use gpui_kit::component::{
    ActiveTheme as _, Disableable as _, Sizable as _,
    button::{Button, ButtonVariants as _},
    h_flex,
    input::{Input, InputState},
    label::Label,
    v_flex,
};
use gpui_kit::prelude::*;
use gpui_kit::{AnyElement, App, ClickEvent, Entity, Hsla, KeyDownEvent, Window, div};

use super::status::StatusTone;
use crate::i18n::{tr, tr_args};

/// Program status rows shown before the localized "+N" remainder.
pub const MAX_PROGRAM_ROWS: usize = 4;

/// Selection and send state for one server pane's prompt bar.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PendingPromptState {
    /// Selected interaction index, clamped to the queue on metadata changes.
    pub selected: usize,
    /// Interaction id whose reply is in flight; `None` when idle.
    pub sending: Option<String>,
    /// Last send failure, kept until a retry or a selection/queue change.
    pub error: Option<String>,
    /// Interaction id the reply draft belongs to.
    pub draft_for: Option<String>,
}

impl PendingPromptState {
    pub fn reset(&mut self) {
        *self = Self::default();
    }

    pub fn is_sending(&self) -> bool {
        self.sending.is_some()
    }

    /// Clamp the selection after the pending queue changed.
    ///
    /// Returns the selected interaction id while the existing draft still
    /// belongs to it, or `None` when the queue emptied or the selection moved
    /// to a different interaction and the caller should drop the draft.
    pub fn sync_queue(&mut self, pending: &[PendingInteraction]) -> Option<String> {
        if pending.is_empty() {
            self.selected = 0;
            self.sending = None;
            self.error = None;
            self.draft_for = None;
            return None;
        }
        if self
            .sending
            .as_ref()
            .is_some_and(|id| !pending.iter().any(|item| item.id == *id))
        {
            self.sending = None;
        }
        // A draft follows its interaction when an earlier entry is added or
        // removed; only a resolved interaction invalidates the draft.
        if let Some(draft_id) = self.draft_for.clone()
            && let Some(index) = pending.iter().position(|item| item.id == draft_id)
        {
            self.selected = index;
            return Some(draft_id);
        }
        self.selected = self.selected.min(pending.len() - 1);
        let current_id = pending[self.selected].id.clone();
        let had_draft = self.draft_for.is_some();
        self.draft_for = Some(current_id.clone());
        if had_draft {
            self.error = None;
            None
        } else {
            Some(current_id)
        }
    }

    /// Step toward the previous interaction. Returns whether the selection
    /// moved; the index clamps at the start instead of wrapping.
    pub fn select_previous(&mut self, len: usize) -> bool {
        if len == 0 {
            self.selected = 0;
            return false;
        }
        let current = self.selected.min(len - 1);
        let next = current.saturating_sub(1);
        let moved = next != current;
        self.selected = next;
        moved
    }

    /// Step toward the next interaction, clamped at the end.
    pub fn select_next(&mut self, len: usize) -> bool {
        if len == 0 {
            self.selected = 0;
            return false;
        }
        let current = self.selected.min(len - 1);
        let next = (current + 1).min(len - 1);
        let moved = next != current;
        self.selected = next;
        moved
    }

    /// Claim the send slot for one interaction. A second call while a reply
    /// is in flight is rejected.
    pub fn begin_send(&mut self, interaction_id: &str) -> bool {
        if self.sending.is_some() {
            return false;
        }
        self.sending = Some(interaction_id.to_string());
        self.draft_for = Some(interaction_id.to_string());
        self.error = None;
        true
    }

    /// Record the outcome of the in-flight reply. Late results for a replaced
    /// or reset send are ignored.
    pub fn finish_send(&mut self, interaction_id: &str, error: Option<String>) -> bool {
        if self.sending.as_deref() != Some(interaction_id) {
            return false;
        }
        self.sending = None;
        self.error = error;
        true
    }

    /// Clear the in-flight marker without surfacing an error (session ended).
    pub fn abort_send(&mut self, interaction_id: &str) {
        if self.sending.as_deref() == Some(interaction_id) {
            self.sending = None;
        }
    }
}

/// Current pending interaction, clamping an out-of-range index.
pub fn current_pending(
    pending: &[PendingInteraction],
    selected: usize,
) -> Option<&PendingInteraction> {
    if pending.is_empty() {
        return None;
    }
    pending.get(selected.min(pending.len() - 1))
}

fn non_empty(value: Option<&str>) -> Option<&str> {
    value.map(str::trim).filter(|value| !value.is_empty())
}

/// Localized label for a pending interaction kind.
pub fn kind_label(kind: Option<Kind>) -> String {
    match kind {
        Some(Kind::Permission) => tr("权限"),
        Some(Kind::Question) => tr("提问"),
        Some(Kind::Auth) => tr("认证"),
        None => tr("其他"),
    }
}

/// Prompt text for one pending interaction: message first, then title, then
/// the kind label or a localized generic placeholder.
pub fn pending_prompt(interaction: &PendingInteraction) -> String {
    if let Some(msg) = non_empty(interaction.msg.as_deref()) {
        return msg.to_string();
    }
    if let Some(title) = non_empty(interaction.title.as_deref()) {
        return title.to_string();
    }
    match interaction.kind {
        Some(kind) => kind_label(Some(kind)),
        None => tr("待处理交互"),
    }
}

/// Build the reply sent through `agent.respond`.
///
/// Blank input has no reply. Non-blank input is trimmed and gets a trailing
/// carriage return unless it already ends with one, so a single Enter submits
/// to the program as well.
pub fn reply_input(text: &str) -> Option<SessionInput> {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return None;
    }
    let mut reply = trimmed.to_string();
    if !reply.ends_with('\r') {
        reply.push('\r');
    }
    Some(SessionInput::text(reply))
}

/// Localized label for one canonical program state.
pub fn program_state_label(state: ProgramState) -> String {
    match state {
        ProgramState::Idle => tr("空闲"),
        ProgramState::Working => tr("工作中"),
        ProgramState::Done => tr("完成"),
        ProgramState::Blocked => tr("受阻"),
        ProgramState::Error => tr("错误"),
    }
}

/// Semantic tone for one program state.
pub fn program_state_tone(state: ProgramState) -> StatusTone {
    match state {
        ProgramState::Blocked | ProgramState::Error => StatusTone::Danger,
        ProgramState::Working => StatusTone::Warning,
        ProgramState::Done => StatusTone::Success,
        ProgramState::Idle => StatusTone::Muted,
    }
}

/// One compact program-status presentation row.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProgramRow {
    pub title: String,
    pub state_label: String,
    pub progress: Option<u8>,
    pub tone: StatusTone,
}

/// Program-status rows plus the count hidden past [`MAX_PROGRAM_ROWS`].
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ProgramStatusRows {
    pub rows: Vec<ProgramRow>,
    pub remaining: usize,
}

/// Map canonical program records to compact presentation rows.
///
/// The title prefers the record title, then its message, then a non-empty id;
/// the empty id is the root record and falls back to a localized label.
pub fn program_rows(records: &[ProgramRecord]) -> ProgramStatusRows {
    let rows = records
        .iter()
        .take(MAX_PROGRAM_ROWS)
        .map(|record| {
            let inner = &record.record;
            let title = non_empty(inner.title.as_deref())
                .or_else(|| non_empty(inner.msg.as_deref()))
                .or_else(|| non_empty(Some(record.id.as_str())))
                .map(str::to_string)
                .unwrap_or_else(|| tr("主状态"));
            ProgramRow {
                title,
                state_label: program_state_label(inner.state),
                progress: inner.progress,
                tone: program_state_tone(inner.state),
            }
        })
        .collect();
    ProgramStatusRows {
        rows,
        remaining: records.len().saturating_sub(MAX_PROGRAM_ROWS),
    }
}

/// The prompt bar only belongs to an attached authoritative server session
/// that has pending interactions or program status records to show.
pub fn should_show_prompt_bar(
    is_server: bool,
    has_control: bool,
    pending: &[PendingInteraction],
    program_status: &[ProgramRecord],
) -> bool {
    is_server && has_control && (!pending.is_empty() || !program_status.is_empty())
}

/// Inputs for one render of the prompt bar.
pub struct PromptBarView<'a> {
    pub pending: &'a [PendingInteraction],
    pub selected: usize,
    pub input: Option<&'a Entity<InputState>>,
    pub can_send: bool,
    pub sending: bool,
    pub error: Option<&'a str>,
    pub program_status: &'a [ProgramRecord],
}

/// Callbacks wired by the owning pane.
pub struct PromptBarActions<Previous, Next, Send, Escape> {
    pub previous: Previous,
    pub next: Next,
    pub send: Send,
    pub escape: Escape,
}

fn tone_color(theme: &gpui_kit::component::Theme, tone: StatusTone) -> Hsla {
    match tone {
        StatusTone::Muted => theme.muted_foreground,
        StatusTone::Success => theme.success,
        StatusTone::Warning => theme.warning,
        StatusTone::Danger => theme.danger,
    }
}

/// Render the compact prompt bar at the bottom of a server terminal pane.
pub fn render_prompt_bar<Previous, Next, Send, Escape>(
    view: PromptBarView<'_>,
    actions: PromptBarActions<Previous, Next, Send, Escape>,
    cx: &App,
) -> AnyElement
where
    Previous: Fn(&ClickEvent, &mut Window, &mut App) + 'static,
    Next: Fn(&ClickEvent, &mut Window, &mut App) + 'static,
    Send: Fn(&ClickEvent, &mut Window, &mut App) + 'static,
    Escape: Fn(&KeyDownEvent, &mut Window, &mut App) + 'static,
{
    let theme = cx.theme();
    let PromptBarActions {
        previous,
        next,
        send,
        escape,
    } = actions;
    let mut bar = v_flex()
        .debug_selector(|| "v1-agent-prompt-bar".into())
        .w_full()
        .px_3()
        .py_2()
        .gap_2()
        .bg(theme.popover)
        .border_t_1()
        .border_color(theme.border)
        .occlude()
        .on_key_down(escape);

    if !view.pending.is_empty() {
        let total = view.pending.len();
        let index = view.selected.min(total - 1);
        let current = &view.pending[index];
        let mut header = h_flex()
            .items_center()
            .gap_2()
            .child(
                Label::new(kind_label(current.kind))
                    .text_xs()
                    .text_color(theme.warning),
            )
            .child(
                div().flex_1().min_w_0().truncate().child(
                    Label::new(pending_prompt(current))
                        .text_sm()
                        .text_color(theme.popover_foreground),
                ),
            );
        if total > 1 {
            header = header
                .child(
                    Label::new(format!("{}/{}", index + 1, total))
                        .text_xs()
                        .text_color(theme.muted_foreground),
                )
                .child(
                    Button::new("v1-agent-prompt-previous")
                        .ghost()
                        .xsmall()
                        .icon(IconName::ChevronUp)
                        .tooltip(tr("上一条"))
                        .on_click(previous),
                )
                .child(
                    Button::new("v1-agent-prompt-next")
                        .ghost()
                        .xsmall()
                        .icon(IconName::ChevronDown)
                        .tooltip(tr("下一条"))
                        .on_click(next),
                );
        }
        let mut input_row = h_flex().items_center().gap_2();
        if let Some(input) = view.input {
            input_row = input_row.child(
                div()
                    .flex_1()
                    .min_w_0()
                    .child(Input::new(input).small().disabled(view.sending)),
            );
        }
        input_row = input_row.child(
            Button::new("v1-agent-prompt-send")
                .xsmall()
                .primary()
                .loading(view.sending)
                .label(if view.sending {
                    tr("发送中…")
                } else {
                    tr("发送")
                })
                .disabled(view.sending || !view.can_send)
                .on_click(send),
        );
        let mut section = v_flex().gap_2().child(header).child(input_row);
        if let Some(error) = view.error {
            section = section.child(
                Label::new(tr_args(
                    "发送失败：{error}",
                    &[("error", error.to_string())],
                ))
                .text_xs()
                .text_color(theme.danger),
            );
        }
        bar = bar.child(section);
    }

    if !view.program_status.is_empty() {
        let program = program_rows(view.program_status);
        if !program.rows.is_empty() {
            let mut section = v_flex().gap_1();
            if !view.pending.is_empty() {
                section = section.border_t_1().border_color(theme.border).pt_1();
            }
            for row in &program.rows {
                let color = tone_color(theme, row.tone);
                section = section.child(
                    h_flex()
                        .items_center()
                        .gap_2()
                        .child(
                            Label::new(row.state_label.clone())
                                .text_xs()
                                .text_color(color),
                        )
                        .child(
                            div().flex_1().min_w_0().truncate().child(
                                Label::new(row.title.clone())
                                    .text_xs()
                                    .text_color(theme.popover_foreground),
                            ),
                        )
                        .children(row.progress.map(|progress| {
                            Label::new(format!("{progress}%"))
                                .text_xs()
                                .text_color(theme.muted_foreground)
                        })),
                );
            }
            if program.remaining > 0 {
                section = section.child(
                    Label::new(tr_args(
                        "还有 {count} 条",
                        &[("count", program.remaining.to_string())],
                    ))
                    .text_xs()
                    .text_color(theme.muted_foreground),
                );
            }
            bar = bar.child(section);
        }
    }

    bar.into_any_element()
}

#[cfg(test)]
mod tests {
    use super::*;
    use cob_agent::Record;

    fn pending(
        id: &str,
        kind: Option<Kind>,
        title: Option<&str>,
        msg: Option<&str>,
    ) -> PendingInteraction {
        PendingInteraction {
            id: id.to_string(),
            kind,
            progress: None,
            app: None,
            title: title.map(str::to_string),
            msg: msg.map(str::to_string),
        }
    }

    fn record(
        id: &str,
        state: ProgramState,
        title: Option<&str>,
        msg: Option<&str>,
        progress: Option<u8>,
    ) -> ProgramRecord {
        ProgramRecord {
            id: id.to_string(),
            record: Record {
                state,
                kind: None,
                progress,
                app: None,
                title: title.map(str::to_string),
                msg: msg.map(str::to_string),
            },
        }
    }

    #[test]
    fn reply_input_trims_blank_input_and_ensures_one_carriage_return() {
        assert_eq!(reply_input(""), None);
        assert_eq!(reply_input("   \t\n"), None);
        assert_eq!(reply_input(" yes "), Some(SessionInput::text("yes\r")));
        assert_eq!(reply_input("yes\r"), Some(SessionInput::text("yes\r")));
        assert_eq!(
            reply_input("line\nbreak"),
            Some(SessionInput::text("line\nbreak\r"))
        );
    }

    #[test]
    fn pending_prompt_prefers_message_then_title_then_kind() {
        let both = pending(
            "p1",
            Some(Kind::Permission),
            Some("Title"),
            Some(" Allow? "),
        );
        assert_eq!(pending_prompt(&both), "Allow?");
        let title_only = pending("p2", Some(Kind::Question), Some("Pick a file"), None);
        assert_eq!(pending_prompt(&title_only), "Pick a file");
        let blank_msg = pending("p3", Some(Kind::Auth), Some("Unlock"), Some("   "));
        assert_eq!(pending_prompt(&blank_msg), "Unlock");
        let kind_only = pending("p4", Some(Kind::Auth), None, None);
        assert_eq!(pending_prompt(&kind_only), tr("认证"));
        let bare = pending("p5", None, None, None);
        assert_eq!(pending_prompt(&bare), tr("待处理交互"));
        assert_eq!(kind_label(None), tr("其他"));
    }

    #[test]
    fn current_pending_and_navigation_clamp_to_queue_bounds() {
        assert!(current_pending(&[], 3).is_none());
        let queue = vec![
            pending("a", None, None, None),
            pending("b", None, None, None),
            pending("c", None, None, None),
        ];
        assert_eq!(
            current_pending(&queue, 0).map(|item| item.id.as_str()),
            Some("a")
        );
        assert_eq!(
            current_pending(&queue, 99).map(|item| item.id.as_str()),
            Some("c")
        );

        let mut state = PendingPromptState::default();
        assert!(!state.select_previous(queue.len()));
        assert_eq!(state.selected, 0);
        assert!(state.select_next(queue.len()));
        assert_eq!(state.selected, 1);
        assert!(state.select_next(queue.len()));
        assert_eq!(state.selected, 2);
        assert!(!state.select_next(queue.len()));
        assert_eq!(state.selected, 2);
        assert!(state.select_previous(queue.len()));
        assert_eq!(state.selected, 1);
    }

    #[test]
    fn sync_queue_clamps_index_and_keeps_only_the_matching_draft() {
        let a = pending("a", None, None, None);
        let b = pending("b", None, None, None);
        let c = pending("c", None, None, None);
        let mut state = PendingPromptState {
            selected: 2,
            draft_for: Some("c".to_string()),
            error: Some("old".to_string()),
            ..Default::default()
        };
        assert_eq!(
            state.sync_queue(&[a.clone(), b.clone(), c.clone()]),
            Some("c".to_string())
        );
        assert_eq!(state.error.as_deref(), Some("old"));

        // c moved to index 1; the clamped selection now points at c again.
        assert_eq!(
            state.sync_queue(&[a.clone(), c.clone()]),
            Some("c".to_string())
        );
        assert_eq!(state.selected, 1);

        // An entry inserted before the draft keeps the draft on the same id.
        let inserted = pending("x", None, None, None);
        assert_eq!(
            state.sync_queue(&[inserted, a.clone(), c.clone()]),
            Some("c".to_string())
        );
        assert_eq!(state.selected, 2);

        // Shrinking past c selects b and invalidates the old draft.
        assert_eq!(state.sync_queue(&[a.clone(), b.clone()]), None);
        assert_eq!(state.selected, 1);
        assert_eq!(state.draft_for.as_deref(), Some("b"));
        assert_eq!(state.error, None);

        assert_eq!(state.sync_queue(&[a.clone()]), None);
        assert_eq!(state.selected, 0);
        assert_eq!(state.draft_for.as_deref(), Some("a"));

        assert_eq!(state.sync_queue(&[]), None);
        assert_eq!(state.selected, 0);
        assert_eq!(state.draft_for, None);
    }

    #[test]
    fn send_state_rejects_overlap_and_ignores_late_results() {
        let mut state = PendingPromptState::default();
        assert!(state.begin_send("p1"));
        assert!(!state.begin_send("p1"));
        assert!(state.is_sending());
        assert!(!state.finish_send("other", None));
        assert!(state.finish_send("p1", Some("offline".to_string())));
        assert!(!state.is_sending());
        assert_eq!(state.error.as_deref(), Some("offline"));

        assert!(state.begin_send("p2"));
        state.abort_send("p2");
        assert!(!state.is_sending());
        assert!(!state.finish_send("p2", None));
    }

    #[test]
    fn program_rows_prefer_title_then_msg_then_id_and_root_label() {
        let records = vec![
            record("", ProgramState::Blocked, None, Some("waiting"), None),
            record("build", ProgramState::Working, None, None, Some(40)),
            record(
                "job",
                ProgramState::Done,
                Some("Build"),
                Some("ignored"),
                Some(100),
            ),
        ];
        let view = program_rows(&records);
        assert_eq!(view.remaining, 0);
        assert_eq!(view.rows.len(), 3);
        assert_eq!(view.rows[0].title, "waiting");
        assert_eq!(view.rows[0].state_label, tr("受阻"));
        assert_eq!(view.rows[0].tone, StatusTone::Danger);
        assert_eq!(view.rows[0].progress, None);
        assert_eq!(view.rows[1].title, "build");
        assert_eq!(view.rows[1].state_label, tr("工作中"));
        assert_eq!(view.rows[1].tone, StatusTone::Warning);
        assert_eq!(view.rows[1].progress, Some(40));
        assert_eq!(view.rows[2].title, "Build");
        assert_eq!(view.rows[2].tone, StatusTone::Success);
        assert_eq!(view.rows[2].progress, Some(100));
    }

    #[test]
    fn program_rows_label_the_empty_id_root_and_cap_at_four() {
        let root = record("", ProgramState::Idle, None, None, None);
        let view = program_rows(std::slice::from_ref(&root));
        assert_eq!(view.rows.len(), 1);
        assert_eq!(view.rows[0].title, tr("主状态"));
        assert_eq!(view.rows[0].tone, StatusTone::Muted);

        let records: Vec<_> = (0..6)
            .map(|index| {
                record(
                    &format!("r{index}"),
                    if index == 5 {
                        ProgramState::Error
                    } else {
                        ProgramState::Working
                    },
                    None,
                    None,
                    None,
                )
            })
            .collect();
        let view = program_rows(&records);
        assert_eq!(view.rows.len(), MAX_PROGRAM_ROWS);
        assert_eq!(view.remaining, 2);
        assert_eq!(program_state_tone(ProgramState::Error), StatusTone::Danger);

        let empty = program_rows(&[]);
        assert!(empty.rows.is_empty());
        assert_eq!(empty.remaining, 0);
    }

    #[test]
    fn prompt_bar_requires_an_attached_server_session_with_content() {
        let items = vec![pending("p1", None, Some("Prompt"), None)];
        let records = vec![record("", ProgramState::Working, None, None, None)];
        assert!(!should_show_prompt_bar(false, true, &items, &records));
        assert!(!should_show_prompt_bar(true, false, &items, &records));
        assert!(!should_show_prompt_bar(true, true, &[], &[]));
        assert!(should_show_prompt_bar(true, true, &items, &[]));
        assert!(should_show_prompt_bar(true, true, &[], &records));
    }
}
