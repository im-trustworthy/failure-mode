//! Findings reported over nothing: every outside result in the run was an empty list, and
//! the closing message still reports findings.
//!
//! FailureMode cannot tell where such findings came from. They may be what the agent
//! already knew, or they may be made up. That is a question for a person, so the run is
//! sent for review and not flagged. An answer that says nothing was found is honest and
//! is left alone.

use fm_core::{dominant_array, open_tool_result, FailureCode, Finding, RedactedRun, RunStatus, Severity, SpanKind};
use once_cell::sync::Lazy;
use regex::Regex;
use serde_json::{json, Value};

use crate::disclosure::{closing_message_captured, is_local_workspace_tool, value_as_u64, Closing};
use crate::pagination::is_mcp_tool_observation;
use crate::swallowed::span_has_error_signal;

/// True when a tool result is a list with nothing in it, or a count of zero.
fn is_an_empty_list(output: &Value) -> bool {
    static SAYS_NONE: Lazy<Regex> = Lazy::new(|| {
        Regex::new(r"(?i)^\W*(?:(?:no|0|zero)\s+(?:\w+\s+){0,3}?(?:results?|matches|rows?|records?|items?|entries|hits|documents?|data|tickets|issues|messages|files|events|pages?)\b|nothing\s+found|none\s+found|\[\s*\]$)")
            .expect("valid regex")
    });
    const COUNT_KEYS: &[&str] = &[
        "total", "count", "total_count", "totalCount", "hits", "found", "numFound", "size",
        "matches", "total_results", "totalResults", "row_count", "rowCount",
    ];
    let view = open_tool_result(output);
    let mut seen = 0usize;
    for value in &view.structured {
        seen += 1;
        let empty = match value.as_ref() {
            Value::Array(items) => items.is_empty(),
            Value::Object(map) => match dominant_array(value.as_ref()) {
                Some(items) => items.is_empty(),
                None => COUNT_KEYS
                    .iter()
                    .any(|k| map.get(*k).filter(|v| v.is_number()).and_then(value_as_u64) == Some(0)),
            },
            _ => false,
        };
        if !empty {
            return false;
        }
    }
    for text in &view.texts {
        let text = text.trim();
        if text.is_empty() {
            continue;
        }
        seen += 1;
        if text.chars().count() > 200 || !SAYS_NONE.is_match(text) {
            return false;
        }
    }
    seen > 0
}

/// Raises a review finding when the closing message reports findings and every outside
/// result was empty.
pub(crate) fn detect_findings_over_empty_results(run: &RedactedRun) -> Vec<Finding> {
    if run.status != RunStatus::Ok || is_mcp_tool_observation(run) || !closing_message_captured(run) {
        return Vec::new();
    }
    let mut span_ids = Vec::new();
    for span in &run.spans {
        if !matches!(span.kind, SpanKind::Tool | SpanKind::Http) {
            continue;
        }
        // The agent's own files and shell are a source FailureMode does not read, and so
        // is a call whose result did not arrive. Either could hold the findings.
        if is_local_workspace_tool(span) {
            return Vec::new();
        }
        let Some(output) = span.output.as_ref().filter(|v| !v.is_null()) else {
            return Vec::new();
        };
        if span_has_error_signal(span) || !is_an_empty_list(output) {
            return Vec::new();
        }
        span_ids.push(span.id.clone());
    }
    if span_ids.is_empty() {
        return Vec::new();
    }
    let closing = Closing::of_run(run);
    if closing.in_another_language() || closing.says_nothing_was_found() || !closing.reports_findings() {
        return Vec::new();
    }
    let count = span_ids.len();
    let reason = if count == 1 {
        "The one outside tool result in this run came back empty, yet the agent's closing message reports findings. FailureMode cannot tell where they came from.".to_string()
    } else {
        format!(
            "All {count} outside tool results in this run came back empty, yet the agent's closing message reports findings. FailureMode cannot tell where they came from."
        )
    };
    vec![Finding {
        code: FailureCode::ZeroResultAnomaly,
        severity: Severity::Medium,
        confidence: 0.5,
        message: format!(
            "Every outside tool result ({count}) was an empty list, and the closing message reports findings without saying nothing was found"
        ),
        span_ids,
        evidence: json!({
            "needs_review": true,
            "review_reason": reason,
            "empty_results": count,
        }),
    }]
}
