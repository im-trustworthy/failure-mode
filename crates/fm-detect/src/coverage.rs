//! How much of a run FailureMode could look at.

use fm_core::{
    is_too_large_note, open_tool_result, FailureCode, Finding, RedactedRun, RunCoverage, Severity,
    SpanKind,
};
use serde_json::json;

use crate::disclosure::{closing_message_captured, is_local_workspace_tool};
use crate::swallowed::span_has_error_signal;

/// Evidence `reason` on the finding raised for a run with nothing to read.
pub const RUN_NOT_OBSERVED: &str = "run_not_observed";

/// Counts the tool calls on a run: how many were checked, how many were the agent's own
/// workspace tools, how many arrived with nothing to read, and whether the closing message
/// was captured.
pub(crate) fn compute_coverage(run: &RedactedRun) -> RunCoverage {
    let mut coverage = RunCoverage {
        closing_message_captured: closing_message_captured(run),
        ..RunCoverage::default()
    };

    for span in &run.spans {
        if !matches!(span.kind, SpanKind::Tool | SpanKind::Http) {
            continue;
        }
        coverage.tool_calls += 1;

        let has_result = span
            .output
            .as_ref()
            .map(|out| !open_tool_result(out).is_empty())
            .unwrap_or(false);
        // A result that was too large to keep is a note now. Its status, its error and the
        // signals recorded with it are still checked, but its text was not read, so it does
        // not count as a result that was checked. It did arrive, so it is not counted as a
        // call with no result either.
        let too_large = span.output.as_ref().is_some_and(is_too_large_note);
        let readable = has_result || span_has_error_signal(span);
        if !readable && !too_large {
            coverage.without_result += 1;
        }

        if is_local_workspace_tool(span) {
            coverage.skipped_workspace += 1;
        } else if too_large {
            coverage.too_large_to_keep += 1;
        } else if readable {
            coverage.inspected += 1;
        }
    }

    coverage
}

/// Evidence `reason` on the finding raised when outside results were too large to keep.
pub const RESULTS_TOO_LARGE: &str = "results_too_large";

/// A run that was checked in part, with one or more outside results left out because they
/// were too large to keep, cannot be called verified: that text was never read. It comes
/// back for review. A run with no outside result left to check is not raised here: it
/// already reads as "nothing to check".
pub(crate) fn too_large_results_finding(run: &RedactedRun, coverage: &RunCoverage) -> Option<Finding> {
    let unchecked = coverage.too_large_to_keep;
    if unchecked == 0 || coverage.inspected == 0 {
        return None;
    }
    let span_ids: Vec<String> = run
        .spans
        .iter()
        .filter(|span| {
            span.kind == SpanKind::Tool
                && !is_local_workspace_tool(span)
                && span.output.as_ref().is_some_and(is_too_large_note)
        })
        .map(|span| span.id.clone())
        .collect();
    let not_checked = format!("{unchecked} of them came from outside tools, so that text was not checked.");
    let reason = match fm_core::ShortenedRun::of(&run.attributes) {
        Some(shortened) => format!("{} {not_checked}", shortened.plain_sentence()),
        None if unchecked == 1 => {
            "1 result from an outside tool was too large to keep, so that text was not checked.".to_string()
        }
        None => format!(
            "{unchecked} results from outside tools were too large to keep, so that text was not checked."
        ),
    };
    Some(Finding {
        code: FailureCode::Unknown,
        severity: Severity::Medium,
        confidence: 0.5,
        message: format!(
            "{unchecked} outside tool result(s) were too large to keep and were not checked, so this run cannot be called verified"
        ),
        span_ids,
        evidence: json!({
            "reason": RESULTS_TOO_LARGE,
            "needs_review": true,
            "review_reason": reason,
            "too_large_to_keep": unchecked,
        }),
    })
}

/// A run whose tool calls all arrived empty, with no closing message either, cannot be
/// called verified. It comes back for review with the reason in plain words.
pub(crate) fn unobserved_run_finding(coverage: &RunCoverage) -> Option<Finding> {
    if !coverage.nothing_visible() {
        return None;
    }
    let calls = if coverage.tool_calls == 1 {
        "tool call"
    } else {
        "tool calls"
    };
    Some(Finding {
        code: FailureCode::Unknown,
        severity: Severity::Medium,
        confidence: 0.9,
        message: format!(
            "FailureMode recorded {} {calls} but none of their results, and no closing message, so it could not check this run",
            coverage.tool_calls
        ),
        span_ids: Vec::new(),
        evidence: json!({
            "reason": RUN_NOT_OBSERVED,
            "tool_calls": coverage.tool_calls,
            "without_result": coverage.without_result,
            "closing_message_captured": coverage.closing_message_captured,
        }),
    })
}
