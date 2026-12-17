//! Machine-readable JSON incident bundle, Slack Block Kit, and generic webhook exporters.
//!
//! Compile-time security boundary: all exporters exclusively accept `&AnalyzedRun`,
//! `&RunReport`, and `&RedactedRun`.

use fm_core::{AnalyzedRun, RedactedRun, RunReport, VerdictStatus};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};

use crate::engineering::{
    deployment_mode_str, format_baseline_line, format_redaction_summary, severity_str,
    verdict_status_str,
};

const INCIDENT_BUNDLE_SCHEMA_VERSION: &str = "1.0";
const SLACK_HEADER_MAX_CHARS: usize = 150;
const SLACK_SECTION_MAX_CHARS: usize = 2950;

/// Deduplicated issue metadata attached to Slack and webhook payloads when clustering is active.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct IssueContext {
    pub fingerprint: String,
    pub occurrence_count: u64,
    pub is_new: bool,
    pub escalated: bool,
}

/// Mixed into the fingerprint of a sample run's issue, so that no real agent shares an issue
/// with a sample, whatever the agent is named.
pub const SAMPLE_ISSUE_MARK: &[u8] = b"sample-run|";

/// Computes a deterministic issue fingerprint (`FM-XXXXXXXX`) for any non-healthy run based on
/// `(department_id, agent_id, primary_failure_code, offending_tool_or_span_signature)`.
/// Agent names that differ only by letter case or by spaces around them share an issue.
/// A sample run's issue is kept apart from all of them.
///
/// Returns `None` for healthy runs with no failure codes.
pub fn compute_issue_fingerprint(run: &RedactedRun, report: &RunReport) -> Option<String> {
    if report.status == VerdictStatus::Healthy && report.engineering.failure_codes.is_empty() {
        return None;
    }

    let primary_code = report
        .engineering
        .failure_codes
        .first()
        .map(|c| c.as_str())
        .unwrap_or("UNCLASSIFIED_SILENT_FAILURE");

    let offending_span_name = report
        .engineering
        .span_ids
        .first()
        .and_then(|sid| run.spans.iter().find(|s| &s.id == sid))
        .map(|s| s.name.trim())
        .filter(|n| !n.is_empty())
        .unwrap_or("run_level");

    let mut hasher = Sha256::new();
    if run.is_sample() {
        hasher.update(SAMPLE_ISSUE_MARK);
    }
    hasher.update(run.identity.department_id.trim().to_ascii_lowercase().as_bytes());
    hasher.update(b"|");
    hasher.update(run.identity.agent_id.trim().to_ascii_lowercase().as_bytes());
    hasher.update(b"|");
    hasher.update(primary_code.as_bytes());
    hasher.update(b"|");
    hasher.update(offending_span_name.to_ascii_lowercase().as_bytes());

    let digest = hasher.finalize();
    let short_hex = hex::encode(&digest[..4]).to_ascii_uppercase();
    Some(format!("FM-{short_hex}"))
}

/// Render a structured, machine-readable redacted incident bundle JSON payload.
pub fn render_incident_bundle_json(analyzed: &AnalyzedRun) -> Value {
    json!({
        "schema_version": INCIDENT_BUNDLE_SCHEMA_VERSION,
        "run_id": analyzed.report.run_id,
        "generated_at": analyzed.report.generated_at,
        "status": analyzed.report.status,
        "operator": analyzed.report.operator,
        "engineering": analyzed.report.engineering,
        "run": analyzed.run,
        "tier1": analyzed.tier1,
        "critic": analyzed.critic,
    })
}

/// Render a valid Slack Block Kit webhook payload combining both operator and engineering views.
pub fn render_slack_webhook_payload(
    report: &RunReport,
    run: &RedactedRun,
    dashboard_url: Option<&str>,
) -> Value {
    let eng = &report.engineering;
    let op = &report.operator;

    let agent = if run.identity.agent_id.trim().is_empty() {
        "unknown-agent"
    } else {
        run.identity.agent_id.trim()
    };

    // The verdict's name comes from the status, never from the stored badge text.
    let badge = report.status.badge();
    let fallback_text = format!(
        "[{}] {} — {}",
        badge, agent, op.what_happened
    );

    let header_text = truncate_chars(
        &format!("{}: {}", badge, agent),
        SLACK_HEADER_MAX_CHARS,
    );

    let operator_mrkdwn = truncate_chars(
        &format!(
            "*Operator Summary*\n*What happened:* {}\n*Impact:* {}\n*Next step:* {}",
            op.what_happened, op.impact, op.next_step
        ),
        SLACK_SECTION_MAX_CHARS,
    );

    let codes_str = if eng.failure_codes.is_empty() {
        "NONE".to_string()
    } else {
        eng.failure_codes
            .iter()
            .map(|c| c.as_str())
            .collect::<Vec<_>>()
            .join(", ")
    };

    let mut eng_lines = vec![
        "*Engineering Summary*".to_string(),
        format!(
            "*Taxonomy:* `{}` | *Severity:* `{}` | *Confidence:* `{:.0}%`",
            codes_str,
            severity_str(eng.severity),
            eng.confidence * 100.0
        ),
        format!(
            "*Identity:* `{}` | dept=`{}` | host=`{}` | mode=`{}`{}",
            run.identity.agent_id,
            run.identity.department_id,
            run.identity.host_id,
            deployment_mode_str(run.identity.deployment_mode),
            run.identity
                .model
                .as_deref()
                .filter(|m| !m.trim().is_empty())
                .map(|m| format!(" | model=`{m}`"))
                .unwrap_or_default()
        ),
    ];

    if !eng.span_ids.is_empty() {
        eng_lines.push(format!("*Spans:* `{}`", eng.span_ids.join(", ")));
    }

    if let Some(snap) = &eng.baseline {
        eng_lines.push(format!("*Baseline:* `{}`", format_baseline_line(snap)));
    }

    eng_lines.push(format!(
        "*Redaction:* {}",
        format_redaction_summary(&eng.redaction_summary)
    ));

    if let Some(critic) = &eng.critic {
        let diag = critic.engineering_diagnosis.trim();
        if diag.is_empty() {
            eng_lines.push(format!(
                "*Critic ({}):* `{}`",
                critic.provider,
                verdict_status_str(critic.status),
            ));
        } else {
            eng_lines.push(format!(
                "*Critic ({}):* `{}` — {}",
                critic.provider,
                verdict_status_str(critic.status),
                diag
            ));
        }
    }

    eng_lines.push(format!("*Run ID:* `{}`", report.run_id));

    let engineering_mrkdwn = truncate_chars(&eng_lines.join("\n"), SLACK_SECTION_MAX_CHARS);

    let mut blocks = vec![
        json!({
            "type": "header",
            "text": {
                "type": "plain_text",
                "text": header_text,
                "emoji": true
            }
        }),
        json!({
            "type": "section",
            "text": {
                "type": "mrkdwn",
                "text": operator_mrkdwn
            }
        }),
        json!({ "type": "divider" }),
        json!({
            "type": "section",
            "text": {
                "type": "mrkdwn",
                "text": engineering_mrkdwn
            }
        }),
    ];

    if let Some(url) = dashboard_url.map(str::trim).filter(|u| !u.is_empty()) {
        blocks.push(json!({
            "type": "context",
            "elements": [
                {
                    "type": "mrkdwn",
                    "text": format!(
                        "Run `{}` | <{}|Open Incident in FailureMode Dashboard>",
                        report.run_id, url
                    )
                }
            ]
        }));
    }

    json!({
        "text": fallback_text,
        "blocks": blocks,
    })
}

/// Render an Operator-focused Slack Block Kit payload (plain English, zero jargon, interactive actions).
pub fn render_slack_operator_payload(
    report: &RunReport,
    run: &RedactedRun,
    dashboard_url: Option<&str>,
    issue: Option<&IssueContext>,
) -> Value {
    let op = &report.operator;
    let agent = if run.identity.agent_id.trim().is_empty() {
        "your agent"
    } else {
        run.identity.agent_id.trim()
    };

    // The verdict's name comes from the status, never from the stored badge text.
    let badge = report.status.badge();
    let fallback_text = format!("[{badge}] {agent} — {}", op.what_happened);
    // A silent failure leads with what the reader has to do. The other two verdicts lead
    // with their own name, said once.
    let header = match report.status {
        VerdictStatus::SilentFailure => format!("Action Needed: {agent} ({badge})"),
        VerdictStatus::Healthy | VerdictStatus::Caveat => format!("{badge}: {agent}"),
    };
    let header_text = truncate_chars(&header, SLACK_HEADER_MAX_CHARS);

    let summary_mrkdwn = truncate_chars(
        &format!(
            "*What happened*\n{}\n\n*Impact on your results*\n{}\n\n*Recommended next step*\n{}",
            op.what_happened, op.impact, op.next_step
        ),
        SLACK_SECTION_MAX_CHARS,
    );

    let mut blocks = vec![
        json!({
            "type": "header",
            "text": {
                "type": "plain_text",
                "text": header_text,
                "emoji": true
            }
        }),
        json!({
            "type": "section",
            "text": {
                "type": "mrkdwn",
                "text": summary_mrkdwn
            }
        }),
    ];

    if report.status != VerdictStatus::Healthy {
        blocks.push(json!({
            "type": "actions",
            "elements": [
                {
                    "type": "button",
                    "text": { "type": "plain_text", "text": "Confirm Failure", "emoji": true },
                    "style": "danger",
                    "action_id": "fm_confirm_failure",
                    "value": report.run_id.to_string()
                },
                {
                    "type": "button",
                    "text": { "type": "plain_text", "text": "This Was Expected", "emoji": true },
                    "action_id": "fm_expected_behavior",
                    "value": report.run_id.to_string()
                },
                {
                    "type": "button",
                    "text": { "type": "plain_text", "text": "Escalate to Engineering", "emoji": true },
                    "style": "primary",
                    "action_id": "fm_escalate_engineering",
                    "value": report.run_id.to_string()
                }
            ]
        }));
    }

    let mut context_parts = vec![format!("Agent: `{agent}`")];
    if let Some(meta) = issue {
        let state = if meta.escalated {
            "escalated"
        } else if meta.is_new {
            "new"
        } else {
            "recurring"
        };
        context_parts.push(format!(
            "Issue `{}` ({} seen, {state})",
            meta.fingerprint, meta.occurrence_count
        ));
    }
    if let Some(url) = dashboard_url.map(str::trim).filter(|u| !u.is_empty()) {
        context_parts.push(format!("<{url}|View in FailureMode>"));
    }

    blocks.push(json!({
        "type": "context",
        "elements": [
            {
                "type": "mrkdwn",
                "text": context_parts.join("  •  ")
            }
        ]
    }));

    json!({
        "text": fallback_text,
        "blocks": blocks,
    })
}

/// Render an Engineering-focused Slack Block Kit payload with issue fingerprint, taxonomy,
/// baseline drift, offending spans, host/mode identity, and redaction audit trail.
pub fn render_slack_engineering_payload(
    report: &RunReport,
    run: &RedactedRun,
    dashboard_url: Option<&str>,
    issue: Option<&IssueContext>,
) -> Value {
    let eng = &report.engineering;
    let agent = if run.identity.agent_id.trim().is_empty() {
        "unknown-agent"
    } else {
        run.identity.agent_id.trim()
    };

    let fingerprint = issue
        .map(|m| m.fingerprint.clone())
        .or_else(|| compute_issue_fingerprint(run, report));

    let header_label = match (&fingerprint, issue) {
        (Some(fp), Some(meta)) if meta.escalated => {
            format!("[ESCALATED {fp}] {agent} ({}x)", meta.occurrence_count)
        }
        (Some(fp), Some(meta)) => {
            format!("[{fp}] {agent} ({}x)", meta.occurrence_count)
        }
        (Some(fp), None) => format!("[{fp}] {agent}"),
        (None, _) => format!("[{}] {agent}", report.status.badge()),
    };

    let codes_str = if eng.failure_codes.is_empty() {
        "NONE".to_string()
    } else {
        eng.failure_codes
            .iter()
            .map(|c| c.as_str())
            .collect::<Vec<_>>()
            .join(", ")
    };

    let fallback_text = format!(
        "[{} | {}] {} — {}",
        severity_str(eng.severity).to_uppercase(),
        codes_str,
        agent,
        eng.evidence_summary
    );

    let mut diag_lines = vec![
        format!(
            "*Taxonomy:* `{}`  |  *Severity:* `{}`  |  *Confidence:* `{:.0}%`",
            codes_str,
            severity_str(eng.severity).to_uppercase(),
            eng.confidence * 100.0
        ),
        format!(
            "*Runtime:* dept=`{}` | user=`{}` | host=`{}` | mode=`{}`{}",
            run.identity.department_id,
            run.identity.user_id,
            run.identity.host_id,
            deployment_mode_str(run.identity.deployment_mode),
            run.identity
                .model
                .as_deref()
                .filter(|m| !m.trim().is_empty())
                .map(|m| format!(" | model=`{m}`"))
                .unwrap_or_default()
        ),
    ];

    if !eng.evidence_summary.trim().is_empty() {
        diag_lines.push(format!("*Evidence:* {}", eng.evidence_summary.trim()));
    }
    if !eng.span_ids.is_empty() {
        diag_lines.push(format!("*Offending Spans:* `{}`", eng.span_ids.join(", ")));
    }
    if let Some(snap) = &eng.baseline {
        diag_lines.push(format!("*Baseline Drift:* `{}`", format_baseline_line(snap)));
    }
    diag_lines.push(format!(
        "*Redaction Audit:* {}",
        format_redaction_summary(&eng.redaction_summary)
    ));
    if let Some(critic) = &eng.critic {
        let diag = critic.engineering_diagnosis.trim();
        if !diag.is_empty() {
            diag_lines.push(format!(
                "*Tier-2 Critic ({}):* `{}` — {}",
                critic.provider,
                verdict_status_str(critic.status),
                diag
            ));
        }
    }

    let mut blocks = vec![
        json!({
            "type": "header",
            "text": {
                "type": "plain_text",
                "text": truncate_chars(&header_label, SLACK_HEADER_MAX_CHARS),
                "emoji": true
            }
        }),
        json!({
            "type": "section",
            "text": {
                "type": "mrkdwn",
                "text": truncate_chars(&diag_lines.join("\n"), SLACK_SECTION_MAX_CHARS)
            }
        }),
    ];

    let mut footer_parts = vec![format!("Run `{}`", report.run_id)];
    if let Some(fp) = &fingerprint {
        footer_parts.push(format!("Fingerprint `{fp}`"));
    }
    if let Some(url) = dashboard_url.map(str::trim).filter(|u| !u.is_empty()) {
        footer_parts.push(format!("<{url}|Open Trace & Incident Bundle>"));
    }

    blocks.push(json!({
        "type": "context",
        "elements": [
            {
                "type": "mrkdwn",
                "text": footer_parts.join("  •  ")
            }
        ]
    }));

    json!({
        "text": fallback_text,
        "blocks": blocks,
    })
}

/// Longest note shown in an escalation alert.
const ESCALATION_NOTE_MAX_CHARS: usize = 1500;

/// A person sending a run to Engineering: which issue it belongs to, what they wrote, and who
/// they are when that is known.
///
/// `note` and `sent_by` come from a person and are treated as untrusted text. The renderers
/// show them as plain text and never as markup, links or mentions.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct EscalationAlert<'a> {
    pub fingerprint: &'a str,
    pub note: Option<&'a str>,
    pub sent_by: Option<&'a str>,
    pub sent_at: chrono::DateTime<chrono::Utc>,
}

/// Render the Slack Block Kit alert sent when a person presses "Send to Engineering" on a run.
///
/// The note goes in a `plain_text` block, so Slack shows it exactly as written. Every other
/// value taken from the run is escaped before it is placed in formatted text.
pub fn render_slack_escalation_payload(
    report: &RunReport,
    run: &RedactedRun,
    alert: &EscalationAlert<'_>,
    dashboard_url: Option<&str>,
) -> Value {
    let agent = if run.identity.agent_id.trim().is_empty() {
        "unknown-agent"
    } else {
        run.identity.agent_id.trim()
    };
    let department = run.identity.department_id.trim();
    let fingerprint = escape_slack_text(alert.fingerprint);
    let sent_by = alert.sent_by.map(str::trim).filter(|s| !s.is_empty());

    let fallback_text = format!(
        "A person sent a run to Engineering: {} ({fingerprint})",
        escape_slack_text(agent)
    );
    let header_text = truncate_chars(
        &format!("Sent to Engineering by a person: {agent}"),
        SLACK_HEADER_MAX_CHARS,
    );

    let mut summary_lines = vec![
        "A person looked at this run and sent it to Engineering.".to_string(),
        format!(
            "*Issue:* `{fingerprint}`  |  *Agent:* `{}`  |  *Department:* `{}`",
            escape_slack_text(agent),
            escape_slack_text(if department.is_empty() { "unknown" } else { department }),
        ),
    ];
    if let Some(name) = sent_by {
        summary_lines.push(format!("*Sent by:* {}", escape_slack_text(name)));
    }
    summary_lines.push(format!(
        "*FailureMode marked the run:* {}",
        escape_slack_text(report.status.badge())
    ));

    let mut blocks = vec![
        json!({
            "type": "header",
            "text": {
                "type": "plain_text",
                "text": header_text,
                "emoji": false
            }
        }),
        json!({
            "type": "section",
            "text": {
                "type": "mrkdwn",
                "text": truncate_chars(&summary_lines.join("\n"), SLACK_SECTION_MAX_CHARS)
            }
        }),
    ];

    match alert.note.map(str::trim).filter(|n| !n.is_empty()) {
        Some(note) => {
            blocks.push(json!({
                "type": "section",
                "text": { "type": "mrkdwn", "text": "*Their note:*" }
            }));
            blocks.push(json!({
                "type": "section",
                "text": {
                    "type": "plain_text",
                    "text": truncate_chars(note, ESCALATION_NOTE_MAX_CHARS),
                    "emoji": false
                }
            }));
        }
        None => blocks.push(json!({
            "type": "section",
            "text": { "type": "mrkdwn", "text": "*Their note:* none given" }
        })),
    }

    let mut footer_parts = vec![format!("Run `{}`", report.run_id)];
    if let Some(url) = dashboard_url.map(str::trim).filter(|u| !u.is_empty()) {
        footer_parts.push(format!("<{url}|Open in FailureMode>"));
    }
    blocks.push(json!({
        "type": "context",
        "elements": [
            {
                "type": "mrkdwn",
                "text": footer_parts.join("  •  ")
            }
        ]
    }));

    json!({
        "text": fallback_text,
        "blocks": blocks,
    })
}

/// Render the generic JSON webhook event sent when a person sends a run to Engineering.
pub fn render_generic_escalation_payload(
    analyzed: &AnalyzedRun,
    alert: &EscalationAlert<'_>,
    dashboard_url: Option<&str>,
) -> Value {
    json!({
        "event": "failuremode.run.escalated",
        "run_id": analyzed.run.id,
        "generated_at": alert.sent_at,
        "identity": analyzed.run.identity,
        "verdict": analyzed.report.status,
        "badge": analyzed.report.status.badge(),
        "issue": { "fingerprint": alert.fingerprint },
        "escalation": {
            "note": alert.note.map(|n| truncate_chars(n.trim(), ESCALATION_NOTE_MAX_CHARS)),
            "sent_by": alert.sent_by.map(str::trim).filter(|s| !s.is_empty()),
            "sent_at": alert.sent_at,
        },
        "operator": analyzed.report.operator,
        "dashboard_url": dashboard_url.map(str::trim).filter(|u| !u.is_empty()),
    })
}

/// Escapes the three characters Slack gives meaning to in formatted text, so a value taken
/// from a run or a person cannot become a link, a mention or a channel-wide ping.
fn escape_slack_text(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('`', "'")
}

/// Applies customizable [`fm_core::SlackTemplateConfig`] overrides (custom header prefix,
/// toggling Impact/Next-Step/Action blocks, and optional custom footer) to a rendered
/// Slack Block Kit payload.
pub fn apply_slack_template(payload: &mut Value, tpl: &fm_core::SlackTemplateConfig) {
    let prefix = tpl.header_prefix.trim();
    let footer = tpl.custom_footer.trim();

    if !prefix.is_empty() {
        if let Some(text) = payload.get("text").and_then(Value::as_str) {
            payload["text"] = Value::String(format!("{prefix} {text}"));
        }
    }

    if let Some(blocks) = payload.get_mut("blocks").and_then(Value::as_array_mut) {
        if !prefix.is_empty() {
            if let Some(header_text) = blocks
                .first_mut()
                .filter(|b| b.get("type").and_then(Value::as_str) == Some("header"))
                .and_then(|b| b.get_mut("text"))
                .and_then(|t| t.get_mut("text"))
            {
                if let Some(cur) = header_text.as_str() {
                    *header_text = Value::String(truncate_chars(&format!("{prefix} {cur}"), 150));
                }
            }
        }

        blocks.retain(|b| {
            let btype = b.get("type").and_then(Value::as_str).unwrap_or("");
            if !tpl.show_action_buttons && btype == "actions" {
                return false;
            }
            if btype == "section" {
                if let Some(txt) = b
                    .get("text")
                    .and_then(|t| t.get("text"))
                    .and_then(Value::as_str)
                {
                    if !tpl.show_impact && txt.starts_with("*Impact:*") {
                        return false;
                    }
                    if !tpl.show_next_step && txt.starts_with("*Next step:*") {
                        return false;
                    }
                }
            }
            true
        });

        if !footer.is_empty() {
            blocks.push(json!({
                "type": "context",
                "elements": [{
                    "type": "mrkdwn",
                    "text": truncate_chars(footer, 280),
                }]
            }));
        }
    }
}

/// Render a standard JSON webhook event payload for generic webhook receivers.
pub fn render_generic_webhook_payload(analyzed: &AnalyzedRun) -> Value {
    json!({
        "event": "failuremode.run.analyzed",
        "verdict": analyzed.report.status,
        "badge": analyzed.report.status.badge(),
        "run_id": analyzed.run.id,
        "generated_at": analyzed.report.generated_at,
        "identity": analyzed.run.identity,
        "operator": analyzed.report.operator,
        "engineering": analyzed.report.engineering,
        "redaction_summary": analyzed.run.redaction_summary,
    })
}

fn truncate_chars(s: &str, max_chars: usize) -> String {
    let mut chars = s.chars();
    let collected: String = chars.by_ref().take(max_chars).collect();
    if chars.next().is_some() {
        let trim_to = max_chars.saturating_sub(3);
        let shortened: String = s.chars().take(trim_to).collect();
        format!("{shortened}...")
    } else {
        collected
    }
}
