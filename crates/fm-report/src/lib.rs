//! Dual-audience report synthesis and redacted incident bundle exporters.
//!
//! Compile-time security boundary: all report generation and rendering APIs
//! exclusively accept `&RedactedRun`, `&AnalyzedRun`, or `&RunReport` (never `UnredactedRun`).

mod engine;
mod engineering;
mod exporters;
mod operator;
mod render;

pub use engine::ReportEngine;
pub use operator::{impact_counts_unchecked_rules, not_checked_with_reasons, MANY_UNCHECKED_RULES};
pub use exporters::{
    apply_slack_template, compute_issue_fingerprint,
    render_generic_escalation_payload, render_generic_webhook_payload,
    render_incident_bundle_json, render_slack_engineering_payload,
    render_slack_escalation_payload, render_slack_operator_payload, render_slack_webhook_payload,
    EscalationAlert, IssueContext, SAMPLE_ISSUE_MARK,
};
pub use render::{
    render_cli_operator_caveat, render_engineering_markdown, render_operator_markdown,
    render_operator_markdown_with_rules,
};
