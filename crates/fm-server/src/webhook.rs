use std::time::Duration;

use fm_core::{AnalyzedRun, SlackTemplateConfig};
use fm_report::{
    apply_slack_template, render_generic_escalation_payload, render_generic_webhook_payload,
    render_slack_engineering_payload, render_slack_escalation_payload,
    render_slack_operator_payload, render_slack_webhook_payload, EscalationAlert, IssueContext,
};
use serde::{Deserialize, Serialize};
use serde_json::json;

use crate::state::{ProblemKind, SystemProblems, WebhookConfig};

/// Longest a person waits for an alert they asked for (an escalation or a test alert).
pub const INLINE_ALERT_TIMEOUT: Duration = Duration::from_secs(5);

/// Channel name for the generic JSON webhook.
pub const CHANNEL_WEBHOOK: &str = "webhook";
/// Channel name for the combined Slack webhook.
pub const CHANNEL_SLACK_COMBINED: &str = "slack_combined";
/// Channel name for the operator Slack webhook.
pub const CHANNEL_SLACK_OPERATOR: &str = "slack_operator";
/// Channel name for the engineering Slack webhook.
pub const CHANNEL_SLACK_ENGINEERING: &str = "slack_engineering";
/// Channel name for automatic Linear issue creation.
pub const CHANNEL_LINEAR: &str = "linear";

/// What happened when one alert was sent to one channel. `detail` is a short status such as
/// `HTTP 200` and never holds an address or a secret.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChannelDelivery {
    pub channel: String,
    pub delivered: bool,
    pub detail: String,
}

/// One-word result of sending an alert to every configured channel.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum NotificationSummary {
    /// Every configured channel accepted the alert.
    Delivered,
    /// Every configured channel refused it or could not be reached.
    Failed,
    /// At least one channel accepted it and at least one did not.
    PartlyFailed,
    /// No alert channel is set up, so nothing was sent.
    NoneConfigured,
    /// An alert goes out for the first note on a run only; this was a later note.
    NotRepeated,
}

impl NotificationSummary {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Delivered => "delivered",
            Self::Failed => "failed",
            Self::PartlyFailed => "partly_failed",
            Self::NoneConfigured => "none_configured",
            Self::NotRepeated => "not_repeated",
        }
    }
}

/// The outcome of an alert, told to the person who asked for it and kept on the escalation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NotificationOutcome {
    pub summary: NotificationSummary,
    pub channels: Vec<ChannelDelivery>,
    /// The note is also queued for the hub, which shows it in its own Inbox after the next sync.
    #[serde(default)]
    pub queued_for_hub: bool,
}

impl NotificationOutcome {
    pub fn from_channels(channels: Vec<ChannelDelivery>) -> Self {
        let delivered = channels.iter().filter(|c| c.delivered).count();
        let summary = if channels.is_empty() {
            NotificationSummary::NoneConfigured
        } else if delivered == channels.len() {
            NotificationSummary::Delivered
        } else if delivered == 0 {
            NotificationSummary::Failed
        } else {
            NotificationSummary::PartlyFailed
        };
        Self {
            summary,
            channels,
            queued_for_hub: false,
        }
    }

    pub fn not_repeated() -> Self {
        Self {
            summary: NotificationSummary::NotRepeated,
            channels: Vec::new(),
            queued_for_hub: false,
        }
    }
}

/// Spawns a best-effort non-blocking background task to deliver webhook / Slack alerts.
///
/// Compile-time security boundary: only accepts `AnalyzedRun` (wrapping `RedactedRun`).
pub fn spawn_alert_delivery(
    config: WebhookConfig,
    analyzed: AnalyzedRun,
    issue: Option<IssueContext>,
    slack_template: Option<SlackTemplateConfig>,
) {
    if !config.is_configured() {
        return;
    }

    tokio::spawn(async move {
        deliver_alerts(&config, &analyzed, issue.as_ref(), slack_template.as_ref()).await;
    });
}

/// Delivers configured generic JSON and audience-tailored Slack Block Kit webhooks for a
/// redacted analyzed run. Returns what happened on each channel; a failure is also recorded
/// in the problem registry carried by `config`.
pub async fn deliver_alerts(
    config: &WebhookConfig,
    analyzed: &AnalyzedRun,
    issue: Option<&IssueContext>,
    slack_template: Option<&SlackTemplateConfig>,
) -> Vec<ChannelDelivery> {
    let dashboard_run_url = dashboard_run_url(config, analyzed);
    let mut deliveries = Vec::new();

    if let Some(url) = &config.webhook_url {
        let mut payload = render_generic_webhook_payload(analyzed);
        if let (Some(obj), Some(meta)) = (payload.as_object_mut(), issue) {
            if let Ok(issue_json) = serde_json::to_value(meta) {
                obj.insert("issue".to_string(), issue_json);
            }
        }
        deliveries.push(post_json(config, url, &payload, CHANNEL_WEBHOOK, None).await);
    }

    if let Some(slack_url) = &config.slack_webhook_url {
        let mut payload = render_slack_webhook_payload(
            &analyzed.report,
            &analyzed.run,
            dashboard_run_url.as_deref(),
        );
        if let Some(tpl) = slack_template {
            apply_slack_template(&mut payload, tpl);
        }
        deliveries.push(post_json(config, slack_url, &payload, CHANNEL_SLACK_COMBINED, None).await);
    }

    if let Some(op_url) = &config.slack_operator_webhook_url {
        let mut payload = render_slack_operator_payload(
            &analyzed.report,
            &analyzed.run,
            dashboard_run_url.as_deref(),
            issue,
        );
        if let Some(tpl) = slack_template {
            apply_slack_template(&mut payload, tpl);
        }
        deliveries.push(post_json(config, op_url, &payload, CHANNEL_SLACK_OPERATOR, None).await);
    }

    if let Some(eng_url) = &config.slack_engineering_webhook_url {
        let mut payload = render_slack_engineering_payload(
            &analyzed.report,
            &analyzed.run,
            dashboard_run_url.as_deref(),
            issue,
        );
        if let Some(tpl) = slack_template {
            apply_slack_template(&mut payload, tpl);
        }
        deliveries
            .push(post_json(config, eng_url, &payload, CHANNEL_SLACK_ENGINEERING, None).await);
    }

    deliveries
}

/// Tells Engineering that a person sent a run to them: the engineering Slack channel, the
/// combined Slack webhook and the generic JSON webhook, whichever are configured. The
/// channels are tried at the same time and each gives up after `timeout`.
pub async fn deliver_escalation_alert(
    config: &WebhookConfig,
    analyzed: &AnalyzedRun,
    alert: &EscalationAlert<'_>,
    slack_template: Option<&SlackTemplateConfig>,
    timeout: Duration,
) -> Vec<ChannelDelivery> {
    let dashboard_run_url = dashboard_run_url(config, analyzed);

    let slack_payload = {
        let mut payload = render_slack_escalation_payload(
            &analyzed.report,
            &analyzed.run,
            alert,
            dashboard_run_url.as_deref(),
        );
        if let Some(tpl) = slack_template {
            apply_slack_template(&mut payload, tpl);
        }
        payload
    };
    let generic_payload =
        render_generic_escalation_payload(analyzed, alert, dashboard_run_url.as_deref());

    let generic = send_if_configured(
        config,
        config.webhook_url.as_deref(),
        &generic_payload,
        CHANNEL_WEBHOOK,
        timeout,
    );
    let combined = send_if_configured(
        config,
        config.slack_webhook_url.as_deref(),
        &slack_payload,
        CHANNEL_SLACK_COMBINED,
        timeout,
    );
    let engineering = send_if_configured(
        config,
        config.slack_engineering_webhook_url.as_deref(),
        &slack_payload,
        CHANNEL_SLACK_ENGINEERING,
        timeout,
    );

    let (generic, combined, engineering) = tokio::join!(generic, combined, engineering);
    [engineering, combined, generic].into_iter().flatten().collect()
}

/// Sends a short test message to every configured alert channel, so a person can prove the
/// channels work before relying on them.
pub async fn deliver_test_alert(
    config: &WebhookConfig,
    slack_template: Option<&SlackTemplateConfig>,
    timeout: Duration,
) -> Vec<ChannelDelivery> {
    let slack_payload = {
        let mut payload = json!({
            "text": "FailureMode test alert",
            "blocks": [
                {
                    "type": "header",
                    "text": { "type": "plain_text", "text": "FailureMode test alert", "emoji": false }
                },
                {
                    "type": "section",
                    "text": {
                        "type": "mrkdwn",
                        "text": "This is a test. Nothing is wrong. If you can read this, FailureMode can reach this channel."
                    }
                }
            ]
        });
        if let Some(tpl) = slack_template {
            apply_slack_template(&mut payload, tpl);
        }
        payload
    };
    let generic_payload = json!({
        "event": "failuremode.test_alert",
        "message": "This is a test. Nothing is wrong.",
        "generated_at": chrono::Utc::now(),
    });

    let generic = send_if_configured(
        config,
        config.webhook_url.as_deref(),
        &generic_payload,
        CHANNEL_WEBHOOK,
        timeout,
    );
    let combined = send_if_configured(
        config,
        config.slack_webhook_url.as_deref(),
        &slack_payload,
        CHANNEL_SLACK_COMBINED,
        timeout,
    );
    let operator = send_if_configured(
        config,
        config.slack_operator_webhook_url.as_deref(),
        &slack_payload,
        CHANNEL_SLACK_OPERATOR,
        timeout,
    );
    let engineering = send_if_configured(
        config,
        config.slack_engineering_webhook_url.as_deref(),
        &slack_payload,
        CHANNEL_SLACK_ENGINEERING,
        timeout,
    );

    let (generic, combined, operator, engineering) =
        tokio::join!(generic, combined, operator, engineering);
    [engineering, operator, combined, generic]
        .into_iter()
        .flatten()
        .collect()
}

fn dashboard_run_url(config: &WebhookConfig, analyzed: &AnalyzedRun) -> Option<String> {
    config.dashboard_url.as_deref().map(|base| {
        format!(
            "{}/?run={}",
            base.trim_end_matches('/'),
            analyzed.run.id
        )
    })
}

async fn send_if_configured(
    config: &WebhookConfig,
    url: Option<&str>,
    payload: &serde_json::Value,
    channel: &'static str,
    timeout: Duration,
) -> Option<ChannelDelivery> {
    match url {
        Some(url) => Some(post_json(config, url, payload, channel, Some(timeout)).await),
        None => None,
    }
}

/// Posts one alert and reports what happened. A failure opens (or adds to) the channel's
/// problem; a success resolves it. The address is never logged or returned.
async fn post_json(
    config: &WebhookConfig,
    url: &str,
    payload: &serde_json::Value,
    channel: &'static str,
    timeout: Option<Duration>,
) -> ChannelDelivery {
    let mut request = config.http_client.post(url).json(payload);
    if let Some(limit) = timeout {
        request = request.timeout(limit);
    }

    let (delivered, detail) = match request.send().await {
        Ok(resp) if resp.status().is_success() => {
            (true, format!("HTTP {}", resp.status().as_u16()))
        }
        Ok(resp) => {
            let status = resp.status().as_u16();
            let body = resp.text().await.unwrap_or_default();
            tracing::warn!(
                channel,
                status,
                body = %truncate_for_log(&body, 256),
                "FailureMode alert webhook returned non-2xx status"
            );
            (false, format!("HTTP {status}"))
        }
        Err(err) => {
            let detail = describe_send_error(&err, timeout);
            tracing::warn!(
                channel,
                error = %err.without_url(),
                "Failed to deliver FailureMode alert"
            );
            (false, detail)
        }
    };

    record_channel_result(&config.problems, channel, delivered, &detail);
    ChannelDelivery {
        channel: channel.to_string(),
        delivered,
        detail,
    }
}

/// Keeps the problem registry in step with one channel's latest delivery.
pub fn record_channel_result(
    problems: &SystemProblems,
    channel: &str,
    delivered: bool,
    detail: &str,
) {
    let Some(kind) = ProblemKind::for_alert_channel(channel) else {
        return;
    };
    if delivered {
        problems.resolve(kind);
    } else {
        problems.report(kind, detail);
    }
}

/// A send error in words that are safe to show: no address, no library internals.
fn describe_send_error(err: &reqwest::Error, timeout: Option<Duration>) -> String {
    if err.is_timeout() {
        match timeout {
            Some(limit) => format!("No answer within {} seconds", limit.as_secs()),
            None => "No answer in time".to_string(),
        }
    } else if err.is_connect() {
        "Could not connect".to_string()
    } else {
        "The request could not be sent".to_string()
    }
}

fn truncate_for_log(s: &str, max_chars: usize) -> String {
    let mut chars = s.chars();
    let head: String = chars.by_ref().take(max_chars).collect();
    if chars.next().is_some() {
        format!("{head}...")
    } else {
        head
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn delivery(channel: &str, delivered: bool) -> ChannelDelivery {
        ChannelDelivery {
            channel: channel.to_string(),
            delivered,
            detail: if delivered { "HTTP 200" } else { "HTTP 404" }.to_string(),
        }
    }

    #[test]
    fn summary_reflects_what_each_channel_did() {
        assert_eq!(
            NotificationOutcome::from_channels(Vec::new()).summary,
            NotificationSummary::NoneConfigured
        );
        assert_eq!(
            NotificationOutcome::from_channels(vec![delivery("slack_engineering", true)]).summary,
            NotificationSummary::Delivered
        );
        assert_eq!(
            NotificationOutcome::from_channels(vec![delivery("slack_engineering", false)]).summary,
            NotificationSummary::Failed
        );
        assert_eq!(
            NotificationOutcome::from_channels(vec![
                delivery("slack_engineering", true),
                delivery("webhook", false),
            ])
            .summary,
            NotificationSummary::PartlyFailed
        );
        assert_eq!(
            NotificationOutcome::not_repeated().summary,
            NotificationSummary::NotRepeated
        );
    }

    #[test]
    fn outcome_serializes_with_snake_case_summary() {
        let outcome = NotificationOutcome::from_channels(vec![
            delivery("slack_engineering", true),
            delivery("webhook", false),
        ]);
        let value = serde_json::to_value(&outcome).unwrap();
        assert_eq!(value["summary"], "partly_failed");
        assert_eq!(value["channels"][0]["channel"], "slack_engineering");
        assert_eq!(value["channels"][0]["delivered"], true);
        assert_eq!(value["channels"][1]["detail"], "HTTP 404");
        assert_eq!(value["queued_for_hub"], false);
    }

    #[test]
    fn a_failed_channel_opens_its_problem_and_a_success_resolves_it() {
        let problems = SystemProblems::default();
        record_channel_result(&problems, CHANNEL_SLACK_ENGINEERING, false, "HTTP 404");
        record_channel_result(&problems, CHANNEL_WEBHOOK, false, "Could not connect");
        assert!(problems.is_active(ProblemKind::AlertSlackEngineering));
        assert!(problems.is_active(ProblemKind::AlertWebhook));

        record_channel_result(&problems, CHANNEL_SLACK_ENGINEERING, true, "HTTP 200");
        assert!(!problems.is_active(ProblemKind::AlertSlackEngineering));
        assert!(problems.is_active(ProblemKind::AlertWebhook));
    }
}
