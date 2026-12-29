//! On-demand Codex usage reads on the same app-server that owns the thread.
use super::{Driver, Event, Protocol, Value, json, rpc};
use cob_server_protocol::{ChatAccountIssue as Issue, ChatAccountUsage as Usage, ChatRateWindow};
use std::time::{Duration, Instant};

const TIMEOUT: Duration = Duration::from_secs(10);
const ID_PREFIX: &str = "cob-usage-";

#[derive(Default)]
pub(super) struct Query {
    pub(super) queued: bool,
    sequence: u64,
    pending: Option<Request>,
}

struct Request {
    id: String,
    deadline: Instant,
    step: Step,
}

enum Step {
    Account,
    Limits { plan: Option<String> },
}

impl Step {
    fn failed(self, issue: Issue) -> Usage {
        let plan = match self {
            Self::Account => None,
            Self::Limits { plan } => plan,
        };
        Usage {
            plan,
            issue: Some(issue),
            ..Usage::default()
        }
    }
}

impl Protocol {
    pub(super) fn read_account_usage(&mut self) {
        if self.driver != Driver::Codex {
            self.emit(Event::AccountUsage {
                usage: Step::Account.failed(Issue::Unsupported),
            });
            return;
        }
        self.account.queued = !self.ready;
        if self.ready && self.account.pending.is_none() {
            self.request_usage(Step::Account);
        }
    }

    fn request_usage(&mut self, step: Step) {
        let (method, params) = match step {
            Step::Account => ("account/read", json!({})),
            Step::Limits { .. } => ("account/rateLimits/read", json!({"threadId": self.session})),
        };
        self.account.sequence += 1;
        let id = format!("{ID_PREFIX}{}", self.account.sequence);
        self.write(rpc(id.clone(), method, params));
        self.account.pending = Some(Request {
            id,
            deadline: Instant::now() + TIMEOUT,
            step,
        });
    }

    pub(in crate::chat) fn expire_account_read(&mut self, now: Instant) {
        if let Some(request) = self.account.pending.take_if(|r| now >= r.deadline) {
            self.emit(Event::AccountUsage {
                usage: request.step.failed(Issue::TimedOut),
            });
        }
    }

    pub(super) fn account_reply(&mut self, msg: &Value) -> bool {
        let Some(id) = msg["id"].as_str().filter(|id| id.starts_with(ID_PREFIX)) else {
            return false;
        };
        let Some(request) = self.account.pending.take_if(|r| r.id == id) else {
            // A response or error from an expired read must not affect a retry.
            return true;
        };
        let result = &msg["result"];
        let usage = if !msg["error"].is_null() {
            let issue = match msg["error"]["code"].as_i64() {
                Some(-32601) => Issue::Unsupported,
                _ => Issue::Unavailable,
            };
            request.step.failed(issue)
        } else {
            match request.step {
                Step::Account => {
                    let account = &result["account"];
                    let issue = match account["type"].as_str() {
                        Some("chatgpt") => {
                            self.request_usage(Step::Limits {
                                plan: plan_type(account),
                            });
                            return true;
                        }
                        Some("apiKey") => Issue::ApiKey,
                        None if result["requiresOpenaiAuth"] == false => Issue::Unsupported,
                        None if account.is_null() && result.is_object() => Issue::SignedOut,
                        Some(_) => Issue::Unsupported,
                        None => Issue::Unavailable,
                    };
                    Step::Account.failed(issue)
                }
                Step::Limits { plan } => map_limits(result, plan),
            }
        };
        self.emit(Event::AccountUsage { usage });
        true
    }
}

fn plan_type(value: &Value) -> Option<String> {
    let plan = value["planType"].as_str()?;
    (!plan.is_empty()
        && plan.len() <= 48
        && plan != "unknown"
        && plan
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-'))
    .then(|| plan.to_owned())
}

fn window(raw: &Value, fallback: u32, individual: bool) -> Option<ChatRateWindow> {
    let remaining = if individual {
        if raw["limit"] == "unlimited" {
            return None;
        }
        raw["remainingPercent"].as_f64()?
    } else {
        100.0 - raw["usedPercent"].as_f64()?
    };
    let minutes = match raw["windowDurationMins"].as_u64() {
        // Some CLI versions round the five-hour and weekly windows by a minute.
        Some(299..=301) => 300,
        Some(10079..=10081) => 10080,
        Some(n @ 1..=525600) => n as u32,
        _ => fallback,
    };
    Some(ChatRateWindow {
        minutes,
        remaining_percent: remaining.clamp(0., 100.).round() as u8,
        resets_at: raw["resetsAt"]
            .as_u64()
            .filter(|t| (1..=253402300799).contains(t)),
    })
}

fn credit_balance(raw: &Value) -> Option<String> {
    if raw["unlimited"] == true {
        return Some("unlimited".into());
    }
    if raw["hasCredits"] != true {
        return None;
    }
    let balance = &raw["balance"];
    let n = balance
        .as_f64()
        .or_else(|| balance.as_str()?.trim().parse::<f64>().ok())?;
    n.is_finite().then(|| n.max(0.).to_string())
}

fn map_limits(result: &Value, plan: Option<String>) -> Usage {
    // Prefer the Codex bucket over limits for e.g. code review.
    let snapshot = result
        .pointer("/rateLimitsByLimitId/codex")
        .filter(|v| v.is_object())
        .unwrap_or(&result["rateLimits"]);
    if !snapshot.is_object() || snapshot["limitId"].as_str().is_some_and(|id| id != "codex") {
        return Step::Limits { plan }.failed(Issue::Unavailable);
    }
    let mut windows: Vec<_> = [
        window(&snapshot["primary"], 300, false),
        window(&snapshot["secondary"], 10080, false),
    ]
    .into_iter()
    .flatten()
    .collect();
    windows.sort_by_key(|w| w.minutes);
    windows.dedup_by_key(|w| w.minutes);
    if windows.is_empty() {
        windows.extend(window(&snapshot["individualLimit"], 43200, true));
    }
    Usage {
        plan: plan_type(snapshot).or(plan),
        windows,
        credits: credit_balance(&snapshot["credits"]),
        issue: None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn chat_usage_maps_seat_limits_only_if_no_rolling_window_was_reported() {
        let mut result = json!({"rateLimits":{
            "planType":"business",
            "credits":{"hasCredits":true,"balance":"not a number"},
            "individualLimit":{"remainingPercent":11,"resetsAt":0}
        }});
        let usage = map_limits(&result, None);
        assert_eq!(usage.plan.as_deref(), Some("business"));
        assert_eq!(usage.credits, None);
        assert_eq!(
            usage.windows,
            [ChatRateWindow {
                minutes: 43200,
                remaining_percent: 11,
                resets_at: None
            }]
        );
        result["rateLimits"]["primary"] = json!({"usedPercent":113,"resetsAt":-3});
        assert_eq!(
            map_limits(&result, None).windows,
            [ChatRateWindow {
                minutes: 300,
                remaining_percent: 0,
                resets_at: None
            }]
        );
        result["rateLimits"]["primary"] = Value::Null;
        result["rateLimits"]["individualLimit"]["limit"] = "unlimited".into();
        assert!(map_limits(&result, None).windows.is_empty());
    }

    #[test]
    fn chat_usage_does_not_present_code_review_limits_as_codex_limits() {
        let result = json!({"rateLimits":{"limitId":"review","primary":{"usedPercent":100}}});
        let usage = map_limits(&result, Some("plus".into()));
        assert_eq!(usage.plan.as_deref(), Some("plus"));
        assert_eq!(usage.issue, Some(Issue::Unavailable));
        assert!(usage.windows.is_empty());
    }
}
