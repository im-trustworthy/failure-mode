use std::collections::HashSet;

use fm_core::{
    BaselineSample, FailureCode, Finding, MissionContract, RedactedRun, Severity,
};
use serde_json::json;

use crate::disclosure::{display_tool_name, span_matches_tool_name};
use crate::limits::{LimitCount, LimitCountSource};
use crate::stats::compute_median;
use crate::DetectorConfig;

/// Check contract invariants (`min_output_count`, `max_output_count`, `required_tools`,
/// `disallow_zero_results`) and baseline-backed zero-result anomalies.
pub(crate) fn detect_invariants_and_zero_results(
    run: &RedactedRun,
    contract: Option<&MissionContract>,
    baseline: &[BaselineSample],
    observed_output_count: Option<u64>,
    limit_count: &LimitCount,
    config: &DetectorConfig,
) -> Vec<Finding> {
    let mut findings = Vec::new();
    let mut zero_result_emitted = false;

    if let Some(contract) = contract {
        let inv = &contract.invariants;
        // The limits are compared with the items the answer lists when the answer is text.
        // Say so, so the number in the finding can be traced.
        let read_note = limit_count
            .basis
            .as_ref()
            .map(|basis| format!(". FailureMode {basis}"))
            .unwrap_or_default();
        let count_source = match limit_count.source {
            LimitCountSource::Run => "run",
            LimitCountSource::AnswerText => "answer_text",
            LimitCountSource::StatedTotal => "answer_stated_total",
            LimitCountSource::LastToolResult => "last_tool_result",
            LimitCountSource::Nothing => "none",
        };

        if let Some(min_count) = inv.min_output_count {
            if let Some(observed) = limit_count.below_minimum(min_count) {
                let mut evidence = json!({
                    "invariant": "min_output_count",
                    "observed": observed,
                    "min_output_count": min_count,
                    "agent_id": contract.agent_id,
                });
                if limit_count.source != LimitCountSource::Run {
                    evidence["count_source"] = json!(count_source);
                }
                if let Some(basis) = &limit_count.basis {
                    evidence["count_basis"] = json!(basis);
                }
                findings.push(Finding {
                    code: FailureCode::ContractInvariantViolation,
                    severity: Severity::High,
                    confidence: 0.95,
                    message: format!(
                        "Observed output count ({observed}) is below contract minimum ({min_count}){read_note}"
                    ),
                    span_ids: Vec::new(),
                    evidence,
                });
            }
        }

        if let Some(max_count) = inv.max_output_count {
            if let Some(observed) = limit_count.above_maximum(max_count) {
                let lower_bound = limit_count.exact.is_none();
                let mut evidence = json!({
                    "invariant": "max_output_count",
                    "observed": observed,
                    "max_output_count": max_count,
                    "agent_id": contract.agent_id,
                });
                if limit_count.source != LimitCountSource::Run {
                    evidence["count_source"] = json!(count_source);
                }
                if let Some(basis) = &limit_count.basis {
                    evidence["count_basis"] = json!(basis);
                }
                if lower_bound {
                    evidence["observed_is_lower_bound"] = json!(true);
                }
                findings.push(Finding {
                    code: FailureCode::ContractInvariantViolation,
                    severity: Severity::Medium,
                    confidence: 0.90,
                    message: format!(
                        "Observed output count ({observed}{}) exceeds contract maximum ({max_count}){read_note}",
                        if lower_bound { " or more" } else { "" }
                    ),
                    span_ids: Vec::new(),
                    evidence,
                });
            }
        }

        if !inv.required_tools.is_empty() {
            let mut observed_tools = Vec::new();
            let mut seen = HashSet::new();
            for span in &run.spans {
                let name = display_tool_name(span);
                if seen.insert(name.to_ascii_lowercase()) {
                    observed_tools.push(name);
                }
            }

            for required in &inv.required_tools {
                let present = run
                    .spans
                    .iter()
                    .any(|span| span_matches_tool_name(span, required));
                if !present {
                    findings.push(Finding {
                        code: FailureCode::ContractInvariantViolation,
                        severity: Severity::High,
                        confidence: 0.95,
                        message: format!(
                            "Required tool '{required}' was not invoked during this run"
                        ),
                        span_ids: Vec::new(),
                        evidence: json!({
                            "invariant": "required_tools",
                            "required_tool": required,
                            "observed_tools": observed_tools,
                            "agent_id": contract.agent_id,
                        }),
                    });
                }
            }
        }

        if inv.disallow_zero_results && observed_output_count == Some(0) {
            zero_result_emitted = true;
            findings.push(Finding {
                code: FailureCode::ZeroResultAnomaly,
                severity: Severity::High,
                confidence: 0.92,
                message: "Run produced 0 output items, violating contract disallow_zero_results invariant".to_string(),
                span_ids: Vec::new(),
                evidence: json!({
                    "reason": "contract_disallow_zero_results",
                    "observed": 0,
                    "agent_id": contract.agent_id,
                }),
            });
        }
    }

    // Even without a contract (or if contract did not set disallow_zero_results), flag zero results
    // when historical baseline reliably produces >= 5 items.
    if !zero_result_emitted && observed_output_count == Some(0) {
        let min_samples = config.min_baseline_samples.max(1);
        let output_history: Vec<f64> = baseline
            .iter()
            .filter_map(|s| s.output_item_count.map(|v| v as f64))
            .collect();
        if output_history.len() >= min_samples {
            if let Some(median) = compute_median(&output_history) {
                if median >= 5.0 {
                    findings.push(Finding {
                        code: FailureCode::ZeroResultAnomaly,
                        severity: Severity::High,
                        confidence: 0.90,
                        message: format!(
                            "Run produced 0 output items despite historical baseline median of {median:.1} (n={})",
                            output_history.len()
                        ),
                        span_ids: Vec::new(),
                        evidence: json!({
                            "reason": "baseline_nonzero_expectation",
                            "observed": 0,
                            "baseline_median": median,
                            "sample_size": output_history.len(),
                        }),
                    });
                }
            }
        }
    }

    findings
}
