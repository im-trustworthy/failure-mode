//! Tier-1 deterministic and statistical silent-failure detection engine.
//!
//! Compile-time security boundary: all public detection APIs exclusively accept `&RedactedRun`.

mod coverage;
mod disclosure;
mod empty;
mod invariants;
mod limits;
mod pagination;
mod replay;
mod stats;
mod swallowed;

use fm_core::{BaselineSample, MissionContract, RedactedRun, Tier1Result};
use serde::{Deserialize, Serialize};

pub use limits::{contract_limit_count, limit_count_from_read, LimitCount, LimitCountSource};
pub use replay::{
    build_replay_fixture, evaluate_replay_fixture, propose_contract_from_failure,
    replay_cannot_check, ReplayCheckResult,
};
pub use stats::{compute_mad, compute_median, compute_modified_z, evaluate_baseline};

use crate::coverage::{compute_coverage, too_large_results_finding, unobserved_run_finding};
use crate::disclosure::infer_output_item_count;
use crate::empty::detect_findings_over_empty_results;
use crate::invariants::detect_invariants_and_zero_results;
use crate::pagination::{
    detect_silent_pagination_truncation, is_mcp_tool_observation, span_has_unexhausted_pagination,
};
use crate::stats::detect_baseline_drift;
use crate::swallowed::detect_swallowed_tool_errors;

/// Configuration thresholds for the Tier-1 detector.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct DetectorConfig {
    /// Minimum historical samples required before statistical baseline checks activate.
    pub min_baseline_samples: usize,
    /// Modified z-score magnitude threshold for downward drift detection.
    pub z_score_threshold: f64,
    /// Relative drop ratio threshold (`observed <= median * drop_ratio_threshold`).
    pub drop_ratio_threshold: f64,
}

impl Default for DetectorConfig {
    fn default() -> Self {
        Self {
            min_baseline_samples: 5,
            z_score_threshold: 3.5,
            drop_ratio_threshold: 0.40,
        }
    }
}

/// Deterministic + statistical Tier-1 silent-failure detector.
///
/// Only accepts `&RedactedRun` to preserve FailureMode's compile-time redaction boundary.
#[derive(Debug, Clone, Default)]
pub struct Tier1Detector {
    config: DetectorConfig,
}

impl Tier1Detector {
    /// Create a detector with custom configuration thresholds.
    pub fn new(config: DetectorConfig) -> Self {
        Self { config }
    }

    /// Borrow the active detector configuration.
    pub fn config(&self) -> &DetectorConfig {
        &self.config
    }

    /// Analyze a scrubbed run against optional mission contract invariants and historical baselines.
    pub fn analyze(
        &self,
        run: &RedactedRun,
        contract: Option<&MissionContract>,
        baseline: &[BaselineSample],
    ) -> Tier1Result {
        let observed_output_count = infer_output_item_count(run);
        let mut findings = Vec::new();

        // 0. How much of the run could be seen. A run with nothing to read is not verified.
        let mut coverage = compute_coverage(run);
        coverage.volume_baseline_applied = baseline.len() >= self.config.min_baseline_samples.max(1);
        if let Some(finding) = unobserved_run_finding(&coverage) {
            findings.push(finding);
        }

        // 1. Swallowed tool errors.
        findings.extend(detect_swallowed_tool_errors(
            run,
            contract,
            observed_output_count,
        ));

        // 2. Silent pagination truncation.
        findings.extend(detect_silent_pagination_truncation(run, contract));
        // A wrapped tool result with more pages is not judged as a cut-off (the agent has
        // not answered yet), but it is counted so the run does not claim there was none.
        let exhaustion_required =
            contract.is_some_and(|c| c.invariants.require_pagination_exhaustion);
        if is_mcp_tool_observation(run) && !exhaustion_required {
            coverage.pages_not_read = run
                .spans
                .iter()
                .filter(|span| span_has_unexhausted_pagination(span))
                .count() as u64;
        }

        // 3. Contract invariants and zero-result anomalies.
        findings.extend(detect_invariants_and_zero_results(
            run,
            contract,
            baseline,
            observed_output_count,
            &contract_limit_count(run, contract),
            &self.config,
        ));

        // 4. Rolling median + MAD statistical baseline drift.
        let (baseline_snapshot, drift_findings) =
            detect_baseline_drift(run, observed_output_count, baseline, &self.config);
        findings.extend(drift_findings);

        // 4b. Findings reported when every outside result was empty. Only worth raising
        // when nothing else was found: it is a question for a person, not a verdict.
        if findings.is_empty() {
            findings.extend(detect_findings_over_empty_results(run));
        }

        // 4c. Outside results that were too large to keep were never read. When nothing
        // else was found, the run goes to a person and is not called verified.
        if findings.is_empty() {
            findings.extend(too_large_results_finding(run, &coverage));
        }

        // 5. Critic escalation decision.
        let tier1_flagged = !findings.is_empty();
        let should_escalate_to_critic = match contract {
            Some(c) => {
                let roll = deterministic_sample_roll(run.id.as_bytes());
                c.should_run_critic(tier1_flagged, roll)
            }
            None => tier1_flagged,
        };

        Tier1Result {
            findings,
            baseline_snapshot,
            should_escalate_to_critic,
            coverage: Some(coverage),
        }
    }
}

/// Deterministic sample roll in `[0.0, 1.0)` derived from the first 8 bytes of a run UUID.
fn deterministic_sample_roll(id_bytes: &[u8; 16]) -> f64 {
    let mut prefix = [0u8; 8];
    prefix.copy_from_slice(&id_bytes[..8]);
    let raw = u64::from_be_bytes(prefix);
    // Use the top 53 bits for exact IEEE-754 f64 representation strictly in [0.0, 1.0).
    let mantissa = raw >> 11;
    (mantissa as f64) / ((1u64 << 53) as f64)
}
