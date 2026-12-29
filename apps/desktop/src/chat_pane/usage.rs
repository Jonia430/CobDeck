//! Render only transient, account-wide limits, separate from the thread's tokens.
use super::*;
use crate::i18n::tr_args;
use cob_server_protocol::{
    CAPABILITY_CHAT_ACCOUNT_USAGE, ChatAccountIssue as Issue, ChatAccountUsage, ChatRateWindow,
};
use std::time::{Duration, UNIX_EPOCH};

fn can_read_account(agent: &str, remote_capabilities: Option<&[String]>) -> bool {
    agent == "codex"
        && remote_capabilities
            .is_none_or(|caps| caps.iter().any(|c| c == CAPABILITY_CHAT_ACCOUNT_USAGE))
}

impl ChatPane {
    fn supports_account_read(&self) -> bool {
        let agent = &self.record.agent;
        match &self.backend {
            Backend::Local(_) => can_read_account(agent, None),
            Backend::Server(server) => {
                can_read_account(agent, Some(&server.client().welcome().capabilities))
            }
        }
    }

    pub(super) fn refresh_account(&mut self, cx: &mut Context<Self>) {
        if !self.supports_account_read() {
            return;
        }
        self.ensure_connected(cx);
        self.account = None;
        // An optional read failing to enqueue must not disconnect a running turn.
        if !self
            .commands
            .as_ref()
            .is_some_and(|tx| tx.try_send(ChatInput::AccountUsage).is_ok())
        {
            self.account = Some(ChatAccountUsage {
                issue: Some(Issue::Unavailable),
                ..Default::default()
            });
        }
        cx.notify();
    }

    pub(super) fn show_account(&self) -> bool {
        self.record.agent == "codex" && matches!(self.notice, Some(Notice::Status | Notice::Usage))
    }

    pub(crate) fn account_summary(&self) -> Option<String> {
        if !self.show_account() {
            return None;
        }
        if !self.supports_account_read() {
            return Some(tr("远程 Server 暂不支持查询账户额度，请更新 Server"));
        }
        Some(match self.account.as_ref() {
            None => tr("正在查询 Codex 套餐和额度…"),
            Some(report) => summary(report),
        })
    }
}

fn summary(report: &ChatAccountUsage) -> String {
    let mut parts = Vec::new();
    if let Some(plan) = report.plan.as_deref() {
        let plan = match plan {
            "prolite" => "Pro Lite".to_string(),
            "promax" => "Pro Max".to_string(),
            _ => plan
                .split(['_', '-'])
                .map(|word| {
                    let mut word = word.to_owned();
                    if let Some(first) = word.get_mut(..1) {
                        first.make_ascii_uppercase();
                    }
                    word
                })
                .collect::<Vec<_>>()
                .join(" "),
        };
        parts.push(format!("ChatGPT {plan}"));
    } else if report.issue.is_none() {
        parts.push("ChatGPT".into());
    }
    if let Some(credits) = &report.credits {
        parts.push(if credits == "unlimited" {
            tr("点数不限")
        } else {
            tr_args("剩余 {balance} 点", &[("balance", credits.clone())])
        });
    }
    if let Some(issue) = report.issue {
        parts.push(match issue {
            Issue::ApiKey => tr("当前使用 API Key，无法查询 ChatGPT 套餐额度"),
            Issue::SignedOut => tr("尚未登录 ChatGPT，无法查询套餐额度"),
            Issue::Unsupported => tr("当前 Codex 版本或登录方式不支持查询额度"),
            Issue::TimedOut => tr("额度查询超时，请刷新重试"),
            Issue::Unavailable => tr("暂时无法读取额度，请刷新重试"),
        });
    } else if report.windows.is_empty() && report.credits.is_none() {
        parts.push(tr("Codex 未报告额度"));
    }
    parts.join("  ·  ")
}

pub(super) fn window_label(window: &ChatRateWindow) -> String {
    let period = match window.minutes {
        10080 => tr("每周"),
        43200 => tr("每月"),
        n if n % 60 == 0 => tr_args("{hours} 小时", &[("hours", (n / 60).to_string())]),
        n => tr_args("{minutes} 分钟", &[("minutes", n.to_string())]),
    };
    let remaining = tr_args(
        "剩余 {percent}%",
        &[("percent", window.remaining_percent.to_string())],
    );
    let mut label = format!("{period}  ·  {remaining}");
    if let Some(seconds) = window.resets_at
        && let Some(time) = UNIX_EPOCH.checked_add(Duration::from_secs(seconds))
        && let Some(stamp) = cob_brand::time::beijing_log_timestamp(time).get(5..16)
    {
        let reset = tr_args("{time} 重置 (UTC+8)", &[("time", stamp.replace('T', " "))]);
        label.push_str(&format!("  ·  {reset}"));
    }
    label
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn chat_only_queries_codex_on_hosts_supporting_account_reads() {
        let legacy = [cob_server_protocol::CAPABILITY_CHAT.to_string()];
        let current = [legacy[0].clone(), CAPABILITY_CHAT_ACCOUNT_USAGE.to_string()];
        assert!(can_read_account("codex", None));
        assert!(!can_read_account("codex", Some(&legacy)));
        assert!(can_read_account("codex", Some(&current)));
        assert!(!can_read_account("claude", Some(&current)));
        assert!(!can_read_account("dsh", None));
    }

    #[test]
    fn chat_quota_reports_remaining_percentage_and_reset_in_beijing_time() {
        let mut window = ChatRateWindow {
            minutes: 300,
            remaining_percent: 73,
            resets_at: Some(1797366241),
        };
        let label = window_label(&window);
        assert!(
            label.contains("73%") && label.contains("12-16 04:24") && label.contains("UTC+8"),
            "{label}"
        );
        window.resets_at = None;
        window.minutes = 10080;
        window.remaining_percent = 0;
        let label = window_label(&window);
        assert!(label.contains(&tr("每周")) && label.contains("0%") && !label.contains("UTC"));
    }

    #[test]
    fn chat_quota_preserves_the_plan_on_failure_and_distinguishes_api_keys() {
        let text = summary(&ChatAccountUsage {
            plan: Some("pro".into()),
            issue: Some(Issue::TimedOut),
            ..Default::default()
        });
        assert!(text.contains("ChatGPT Pro") && text.contains(&tr("额度查询超时，请刷新重试")));
        let text = summary(&ChatAccountUsage {
            issue: Some(Issue::ApiKey),
            ..Default::default()
        });
        assert!(text.contains("API") && !text.contains("0%"));
    }
}
