//! Markdown and terminal renderers for operator and engineering reports.
//!
//! Compile-time security boundary: every renderer exclusively accepts `&RunReport`
//! and `&RedactedRun`.

use std::fmt::Write as _;

use fm_core::{
    RedactedRun, RunCoverage, RunReport, RunStatus, Span, SpanKind, SpanStatus, VerdictStatus,
};
use serde_json::Value;

use crate::engineering::{
    deployment_mode_str, extract_span_http_status, format_metric_value, severity_str,
    verdict_status_str,
};

const MAX_SPAN_PREVIEW_CHARS: usize = 240;

/// Render a clean, jargon-free Markdown card for non-technical business operators.
pub fn render_operator_markdown(report: &RunReport, run: &RedactedRun) -> String {
    render_operator_markdown_with_rules(report, run, None)
}

/// The operator card, and under its impact the mission rules that were not checked, each
/// with its reason, when the impact only counts them. A saved report has room for them,
/// and its reader cannot open the list in the dashboard.
pub fn render_operator_markdown_with_rules(
    report: &RunReport,
    run: &RedactedRun,
    coverage: Option<&RunCoverage>,
) -> String {
    let mut out = String::new();
    let agent = if run.identity.agent_id.trim().is_empty() {
        "automated"
    } else {
        run.identity.agent_id.trim()
    };
    let completed = run.ended_at.format("%Y-%m-%d %H:%M UTC");

    let _ = writeln!(out, "## Status: {}", report.status.badge());
    let _ = writeln!(out);
    let _ = writeln!(out, "**Agent:** {agent}");
    if !run.identity.department_id.trim().is_empty() {
        let _ = writeln!(out, "**Department:** {}", run.identity.department_id.trim());
    }
    let _ = writeln!(out, "**Completed:** {completed}");
    let _ = writeln!(out);
    let _ = writeln!(out, "### What Happened");
    let _ = writeln!(out, "{}", report.operator.what_happened);
    let _ = writeln!(out);
    let _ = writeln!(out, "### Impact on Your Output");
    let _ = writeln!(out, "{}", report.operator.impact);
    if let Some(coverage) = coverage {
        if crate::impact_counts_unchecked_rules(coverage) {
            let _ = writeln!(out);
            let _ = writeln!(out, "Mission rules not checked on this run:");
            for rule in crate::not_checked_with_reasons(coverage) {
                let _ = writeln!(out, "- {rule}");
            }
        }
    }
    let _ = writeln!(out);
    let _ = writeln!(out, "### Suggested Next Step");
    let _ = writeln!(out, "{}", report.operator.next_step);

    out
}

/// Render a full redacted Incident Bundle in Markdown suitable for Slack, Linear, or GitHub issues.
pub fn render_engineering_markdown(report: &RunReport, run: &RedactedRun) -> String {
    let mut out = String::new();
    let eng = &report.engineering;

    let codes_display = if eng.failure_codes.is_empty() {
        "`NONE`".to_string()
    } else {
        eng.failure_codes
            .iter()
            .map(|c| format!("`{}`", c.as_str()))
            .collect::<Vec<_>>()
            .join(", ")
    };

    // Header
    let _ = writeln!(out, "# FailureMode Incident Bundle");
    let _ = writeln!(out);
    let _ = writeln!(out, "- **Run ID:** `{}`", report.run_id);
    let _ = writeln!(
        out,
        "- **Verdict Status:** `{}` ({})",
        verdict_status_str(report.status),
        report.status.badge()
    );
    let _ = writeln!(out, "- **Severity:** `{}`", severity_str(eng.severity));
    let _ = writeln!(
        out,
        "- **Confidence:** `{:.0}%` (`{:.2}`)",
        eng.confidence * 100.0,
        eng.confidence
    );
    let _ = writeln!(out, "- **Taxonomy Codes:** {codes_display}");
    let _ = writeln!(
        out,
        "- **Generated At:** `{}`",
        report.generated_at.to_rfc3339()
    );
    let _ = writeln!(out);

    // Evidence Summary
    let _ = writeln!(out, "## Evidence Summary");
    let _ = writeln!(out);
    let _ = writeln!(out, "```text");
    let _ = writeln!(out, "{}", eng.evidence_summary);
    let _ = writeln!(out, "```");
    let _ = writeln!(out);

    // Agent & Deployment Metadata
    let _ = writeln!(out, "## Agent & Deployment Metadata");
    let _ = writeln!(out);
    let _ = writeln!(out, "| Field | Value |");
    let _ = writeln!(out, "| --- | --- |");
    let _ = writeln!(
        out,
        "| `department_id` | `{}` |",
        escape_md_cell(&run.identity.department_id)
    );
    let _ = writeln!(
        out,
        "| `user_id` | `{}` |",
        escape_md_cell(&run.identity.user_id)
    );
    let _ = writeln!(
        out,
        "| `host_id` | `{}` |",
        escape_md_cell(&run.identity.host_id)
    );
    let _ = writeln!(
        out,
        "| `agent_id` | `{}` |",
        escape_md_cell(&run.identity.agent_id)
    );
    let _ = writeln!(
        out,
        "| `deployment_mode` | `{}` |",
        deployment_mode_str(run.identity.deployment_mode)
    );
    let _ = writeln!(
        out,
        "| `model` | `{}` |",
        escape_md_cell(run.identity.model.as_deref().unwrap_or("n/a"))
    );
    let _ = writeln!(
        out,
        "| `agent_version` | `{}` |",
        escape_md_cell(run.identity.agent_version.as_deref().unwrap_or("n/a"))
    );
    let _ = writeln!(out, "| `run_status` | `{}` |", run_status_str(run.status));
    let _ = writeln!(out, "| `duration_ms` | `{}ms` |", run.duration_ms());
    if let Some(count) = run.output_item_count {
        let _ = writeln!(out, "| `output_item_count` | `{count}` |");
    }
    if let Some(tokens) = run.token_count {
        let _ = writeln!(out, "| `token_count` | `{tokens}` |");
    }
    let _ = writeln!(out, "| `started_at` | `{}` |", run.started_at.to_rfc3339());
    let _ = writeln!(out, "| `ended_at` | `{}` |", run.ended_at.to_rfc3339());
    let _ = writeln!(out);

    // Redaction Summary
    let red = &eng.redaction_summary;
    let categories_str = if red.categories.is_empty() {
        "none".to_string()
    } else {
        red.categories
            .iter()
            .map(|c| format!("`{c}`"))
            .collect::<Vec<_>>()
            .join(", ")
    };
    let stages_str = if red.stages.is_empty() {
        "none".to_string()
    } else {
        red.stages
            .iter()
            .map(|s| format!("`{s}`"))
            .collect::<Vec<_>>()
            .join(", ")
    };

    let _ = writeln!(out, "## Redaction Summary");
    let _ = writeln!(out);
    let _ = writeln!(out, "- **Secrets Scrubbed:** `{}`", red.secrets_scrubbed);
    let _ = writeln!(out, "- **Categories:** {categories_str}");
    let _ = writeln!(out, "- **Stages:** {stages_str}");
    if red.binary_not_stored > 0 {
        let _ = writeln!(
            out,
            "- **Images and other binary data not stored:** `{}` ({}). FailureMode keeps text only. A short note stands where each one was.",
            red.binary_not_stored,
            fm_core::plain_size(red.binary_bytes_not_stored)
        );
    }
    if let Some(shortened) = fm_core::ShortenedRun::of(&run.attributes) {
        let _ = writeln!(
            out,
            "- **Shortened:** {} A note stands where each one was. The verdict was reached on what was kept.",
            shortened.plain_sentence()
        );
    }
    let _ = writeln!(out);

    // Statistical Baseline Delta (when present)
    if let Some(snap) = &eng.baseline {
        let _ = writeln!(out, "## Statistical Baseline Delta");
        let _ = writeln!(out);
        let _ = writeln!(
            out,
            "| Metric | Observed | Median | MAD | Modified Z-Score | Sample Size (n) |"
        );
        let _ = writeln!(out, "| --- | ---: | ---: | ---: | ---: | ---: |");
        let _ = writeln!(
            out,
            "| `{}` | {} | {:.1} | {:.1} | {:.2} | {} |",
            snap.metric,
            format_metric_value(snap.observed),
            snap.median,
            snap.mad,
            snap.modified_z,
            snap.sample_size
        );
        let _ = writeln!(out);
    }

    // Tier-1 Rule Findings & Evidence
    let _ = writeln!(out, "## Tier-1 Rule Findings & Evidence");
    let _ = writeln!(out);
    if eng.tier1_findings.is_empty() {
        let _ = writeln!(out, "_No Tier-1 deterministic or statistical findings._");
        let _ = writeln!(out);
    } else {
        for (idx, finding) in eng.tier1_findings.iter().enumerate() {
            let _ = writeln!(
                out,
                "### {}. `{}` (`{}`, confidence `{:.2}`)",
                idx + 1,
                finding.code.as_str(),
                severity_str(finding.severity),
                finding.confidence
            );
            let _ = writeln!(out, "- **Message:** {}", finding.message);
            let spans_str = if finding.span_ids.is_empty() {
                "none".to_string()
            } else {
                finding
                    .span_ids
                    .iter()
                    .map(|id| format!("`{id}`"))
                    .collect::<Vec<_>>()
                    .join(", ")
            };
            let _ = writeln!(out, "- **Span IDs:** {spans_str}");
            if !finding.evidence.is_null() {
                let pretty = serde_json::to_string_pretty(&finding.evidence)
                    .unwrap_or_else(|_| finding.evidence.to_string());
                let _ = writeln!(out, "- **Evidence:**");
                let _ = writeln!(out, "```json");
                let _ = writeln!(out, "{pretty}");
                let _ = writeln!(out, "```");
            }
            let _ = writeln!(out);
        }
    }

    // Tier-2 Critic Ledger (when present)
    if let Some(critic) = &eng.critic {
        let critic_codes = if critic.failure_codes.is_empty() {
            "`NONE`".to_string()
        } else {
            critic
                .failure_codes
                .iter()
                .map(|c| format!("`{}`", c.as_str()))
                .collect::<Vec<_>>()
                .join(", ")
        };
        let critic_spans = if critic.offending_span_ids.is_empty() {
            "none".to_string()
        } else {
            critic
                .offending_span_ids
                .iter()
                .map(|id| format!("`{id}`"))
                .collect::<Vec<_>>()
                .join(", ")
        };

        let _ = writeln!(out, "## Tier-2 Critic Ledger");
        let _ = writeln!(out);
        let _ = writeln!(out, "- **Provider:** `{}`", critic.provider);
        let _ = writeln!(out, "- **Verdict:** `{}`", verdict_status_str(critic.status));
        let _ = writeln!(out, "- **Confidence:** `{:.2}`", critic.confidence);
        let _ = writeln!(out, "- **Failure Codes:** {critic_codes}");
        let _ = writeln!(out, "- **Offending Span IDs:** {critic_spans}");
        let _ = writeln!(out, "- **Operator Summary:** {}", critic.operator_summary);
        let _ = writeln!(
            out,
            "- **Engineering Diagnosis:** {}",
            critic.engineering_diagnosis
        );
        let _ = writeln!(out);
    }

    // Chronological Redacted Tool-I/O Timeline
    let _ = writeln!(out, "## Chronological Redacted Tool-I/O Timeline");
    let _ = writeln!(out);
    if run.spans.is_empty() {
        let _ = writeln!(out, "_No spans recorded._");
    } else {
        let mut indexed: Vec<(usize, &Span)> = run.spans.iter().enumerate().collect();
        indexed.sort_by(|(idx_a, a), (idx_b, b)| {
            a.started_at.cmp(&b.started_at).then_with(|| idx_a.cmp(idx_b))
        });

        for (_, span) in indexed {
            let offset_ms = (span.started_at - run.started_at).num_milliseconds();
            let dur_ms = (span.ended_at - span.started_at).num_milliseconds().max(0);
            let http_status = extract_span_http_status(span);

            let _ = writeln!(
                out,
                "### `{:+}ms` (`{}ms`) — `{}` | `{}` `{}` (`{}`)",
                offset_ms,
                dur_ms,
                span.id,
                span_kind_str(span.kind),
                span.name,
                span_status_str(span.status)
            );

            let is_error_span =
                span.error.is_some() || http_status.is_some_and(|code| code >= 400);
            if is_error_span {
                let mut err_parts = Vec::new();
                if let Some(code) = http_status {
                    err_parts.push(format!("HTTP {code}"));
                }
                if let Some(err) = &span.error {
                    if let Some(code) = err.code.as_deref().filter(|s| !s.trim().is_empty()) {
                        err_parts.push(format!("code={code}"));
                    }
                    if !err.message.trim().is_empty() {
                        err_parts.push(err.message.trim().to_string());
                    }
                }
                let _ = writeln!(out, "- **Error:** {}", err_parts.join(" | "));
            } else if let Some(code) = http_status {
                let _ = writeln!(out, "- **HTTP Status:** HTTP {code}");
            }

            if let Some(input) = &span.input {
                let preview = json_preview(input, MAX_SPAN_PREVIEW_CHARS);
                let _ = writeln!(out, "- **Input (redacted):** {}", inline_code(&preview));
            }
            if let Some(output) = &span.output {
                let preview = json_preview(output, MAX_SPAN_PREVIEW_CHARS);
                let _ = writeln!(out, "- **Output (redacted):** {}", inline_code(&preview));
            }
            let _ = writeln!(out);
        }
    }

    out
}

/// Render a compact, readable terminal caveat banner for inline SDK/CLI display.
///
/// Clearly distinguishes `Healthy`, `Caveat`, and `SilentFailure` while keeping
/// all operator-facing text jargon-free.
pub fn render_cli_operator_caveat(report: &RunReport) -> String {
    let mut out = String::new();
    let op = &report.operator;
    // Named from the verdict, not from the stored text, so a run recorded under an older
    // name for the verdict is shown with today's.
    let badge = report.status.badge();

    match report.status {
        VerdictStatus::Healthy => {
            let _ = writeln!(out, "[OK] FailureMode: {}", badge);
            let _ = writeln!(out, "  What happened: {}", op.what_happened);
            let _ = writeln!(out, "  Impact:        {}", op.impact);
            let _ = writeln!(out, "  Next step:     {}", op.next_step);
            let _ = write!(out, "  Run ID:        {}", report.run_id);
        }
        VerdictStatus::Caveat => {
            let _ = writeln!(
                out,
                "========================================================================"
            );
            let _ = writeln!(out, "[!] FailureMode: {}", badge);
            let _ = writeln!(
                out,
                "------------------------------------------------------------------------"
            );
            let _ = writeln!(out, "  What happened: {}", op.what_happened);
            let _ = writeln!(out, "  Impact:        {}", op.impact);
            let _ = writeln!(out, "  Next step:     {}", op.next_step);
            let _ = writeln!(out, "  Run ID:        {}", report.run_id);
            let _ = write!(
                out,
                "========================================================================"
            );
        }
        VerdictStatus::SilentFailure => {
            let _ = writeln!(
                out,
                "########################################################################"
            );
            let _ = writeln!(out, "[!!] FailureMode: {}", badge);
            let _ = writeln!(
                out,
                "------------------------------------------------------------------------"
            );
            let _ = writeln!(out, "  What happened: {}", op.what_happened);
            let _ = writeln!(out, "  Impact:        {}", op.impact);
            let _ = writeln!(out, "  Next step:     {}", op.next_step);
            let _ = writeln!(out, "  Run ID:        {}", report.run_id);
            let _ = write!(
                out,
                "########################################################################"
            );
        }
    }

    out
}

fn json_preview(val: &Value, max_chars: usize) -> String {
    // A value that is nothing but a note is shown as the sentence it stands for.
    if let Some(note) = val.as_str().filter(|text| text.starts_with("[Not stored: ")) {
        return truncate_chars(&fm_core::notes_in_plain_words(note), max_chars);
    }
    let raw = serde_json::to_string(val).unwrap_or_else(|_| val.to_string());
    let single_line = raw.replace(['\r', '\n'], " ");
    truncate_chars(&single_line, max_chars)
}

fn truncate_chars(s: &str, max_chars: usize) -> String {
    let mut chars = s.chars();
    let collected: String = chars.by_ref().take(max_chars).collect();
    if chars.next().is_some() {
        format!("{collected}...")
    } else {
        collected
    }
}

fn inline_code(s: &str) -> String {
    if !s.contains('`') {
        format!("`{s}`")
    } else if !s.contains("``") {
        format!("`` {s} ``")
    } else {
        format!("``` {} ```", s.replace("```", "` ` `"))
    }
}

fn escape_md_cell(s: &str) -> String {
    s.replace('|', "\\|").replace(['\r', '\n'], " ")
}

fn run_status_str(status: RunStatus) -> &'static str {
    match status {
        RunStatus::Ok => "ok",
        RunStatus::Error => "error",
        RunStatus::Cancelled => "cancelled",
        RunStatus::Timeout => "timeout",
    }
}

fn span_kind_str(kind: SpanKind) -> &'static str {
    match kind {
        SpanKind::Llm => "llm",
        SpanKind::Tool => "tool",
        SpanKind::Http => "http",
        SpanKind::Internal => "internal",
        SpanKind::Other => "other",
    }
}

fn span_status_str(status: SpanStatus) -> &'static str {
    match status {
        SpanStatus::Ok => "ok",
        SpanStatus::Error => "error",
        SpanStatus::Unset => "unset",
    }
}
