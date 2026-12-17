use chrono::Utc;
use fm_core::{
    AnalyzedRun, BaselineSample, ContractInvariants, ContractProposal, CriticPolicy,
    DataClassification, FailureCode, MissionContract, ReplayFixture, RiskTier, SpanKind,
    VerdictStatus,
};
use serde::{Deserialize, Serialize};

use crate::{compute_median, Tier1Detector};

/// Result of replaying a redacted [`ReplayFixture`] against the detection engine.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReplayCheckResult {
    pub fixture_name: String,
    pub passed: bool,
    pub expected_verdict: VerdictStatus,
    pub actual_verdict: VerdictStatus,
    pub expected_failure_codes: Vec<FailureCode>,
    pub actual_failure_codes: Vec<FailureCode>,
    pub message: String,
    /// Why this replay cannot check a failure the fixture records, in plain words. When it
    /// is set, a fix is never confirmed: a clean replay would not prove the failure is gone.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cannot_check: Option<String>,
}

impl ReplayCheckResult {
    /// The result as one sentence for a person, in the words the reports and the dashboard
    /// use: `Silent Failure Detected` for the verdict and `Hidden tool error` for the kind of
    /// failure. `message` keeps the names the code uses, for programs that read the JSON.
    ///
    /// `expect_healthy` is the mode the fixture was replayed in: proving a fix, or guarding
    /// against a repeat.
    pub fn plain_message(&self, expect_healthy: bool) -> String {
        let expected = verdict_in_words(self.expected_verdict, &self.expected_failure_codes);
        let actual = verdict_in_words(self.actual_verdict, &self.actual_failure_codes);
        let replay_was_clean =
            self.actual_verdict == VerdictStatus::Healthy && self.actual_failure_codes.is_empty();
        if let (true, true, Some(reason)) = (expect_healthy, replay_was_clean, &self.cannot_check) {
            return format!("Not confirmed as fixed. {reason}");
        }
        let sentence = self.plain_verdict(expect_healthy, &expected, &actual);
        match &self.cannot_check {
            Some(reason) => format!("{sentence}. {reason}"),
            None => sentence,
        }
    }

    fn plain_verdict(&self, expect_healthy: bool, expected: &str, actual: &str) -> String {
        match (expect_healthy, self.passed) {
            (true, true) => format!("The failure is gone: the run now checks out as {actual}"),
            (true, false) => format!("Expected {expected} after the fix, but got {actual}"),
            (false, true) => format!("Reproduced the expected verdict: {actual}"),
            (false, false) => {
                let missing: Vec<&str> = self
                    .expected_failure_codes
                    .iter()
                    .filter(|code| !self.actual_failure_codes.contains(code))
                    .map(FailureCode::operator_label)
                    .collect();
                if missing.is_empty() {
                    format!("Expected {expected}, but got {actual}")
                } else {
                    format!(
                        "Expected {expected}, but got {actual}. Not found this time: {}",
                        missing.join(", ")
                    )
                }
            }
        }
    }
}

/// `Silent Failure Detected (Hidden tool error, Incomplete results)`, or the verdict alone
/// when no kind of failure was found.
fn verdict_in_words(verdict: VerdictStatus, codes: &[FailureCode]) -> String {
    if codes.is_empty() {
        return verdict.badge().to_string();
    }
    let kinds: Vec<&str> = codes.iter().map(FailureCode::operator_label).collect();
    format!("{} ({})", verdict.badge(), kinds.join(", "))
}

/// Why a replay of this fixture cannot check a failure it records, with the next step, or
/// `None` when it can check every one. Replay runs the checks on tool calls, results and
/// contract limits. It does not run the mission rule checks, and a contract limit cannot be
/// checked without the contract, so a clean replay of such a run proves nothing.
pub fn replay_cannot_check(fixture: &ReplayFixture) -> Option<String> {
    let codes = &fixture.expected_failure_codes;
    let mut reasons = Vec::new();
    if codes.contains(&FailureCode::SemanticConstraintDrift) {
        reasons.push(format!(
            "When this run was recorded, FailureMode found \"{}\": the answer broke a mission rule. Replay does not run the mission rule checks, so it cannot show that this failure is gone. To check a fix, run the agent again and read the new run's verdict in the dashboard.",
            FailureCode::SemanticConstraintDrift.operator_label()
        ));
    }
    if fixture.contract.is_none() && codes.contains(&FailureCode::ContractInvariantViolation) {
        reasons.push(format!(
            "When this run was recorded, FailureMode found \"{}\" against the agent's contract. This file has no contract, because the agent has none saved now, so replay cannot check that rule. Save the agent's contract again, then export the run again.",
            FailureCode::ContractInvariantViolation.operator_label()
        ));
    }
    if reasons.is_empty() {
        None
    } else {
        Some(reasons.join(" "))
    }
}

/// Builds a secret-free, deterministic [`ReplayFixture`] from an already-redacted [`AnalyzedRun`]
/// so confirmed silent failures can be checked directly into CI regression suites.
pub fn build_replay_fixture(
    analyzed: &AnalyzedRun,
    contract: Option<MissionContract>,
    baseline_samples: Vec<BaselineSample>,
) -> ReplayFixture {
    // A sample was judged with no contract and no history, so its fixture holds neither:
    // those of a real agent that shares its name are not the sample's.
    let (contract, baseline_samples) = if analyzed.run.is_sample() {
        (None, Vec::new())
    } else {
        (contract, baseline_samples)
    };
    let name = format!(
        "{}-{}-{}",
        analyzed.run.identity.department_id,
        analyzed.run.identity.agent_id,
        &analyzed.run.id.to_string()[..8]
    );
    let mut fixture = ReplayFixture {
        version: 1,
        name,
        exported_at: Utc::now(),
        source_run_id: analyzed.run.id,
        expected_verdict: analyzed.report.status,
        expected_failure_codes: analyzed.report.engineering.failure_codes.clone(),
        run: analyzed.run.clone(),
        contract,
        baseline_samples,
        replay_note: None,
    };
    fixture.replay_note = replay_cannot_check(&fixture);
    fixture
}

/// Evaluates a [`ReplayFixture`] against [`Tier1Detector`].
///
/// - When `expect_healthy == false` (regression guard mode): verifies that the detector reproduces
///   `fixture.expected_verdict` and every code in `fixture.expected_failure_codes`.
/// - When `expect_healthy == true` (fix verification mode): verifies that the run evaluates cleanly
///   as `VerdictStatus::Healthy` with zero failure codes, and that the fixture records no failure
///   the replay cannot check (see [`replay_cannot_check`]).
pub fn evaluate_replay_fixture(
    detector: &Tier1Detector,
    fixture: &ReplayFixture,
    expect_healthy: bool,
) -> ReplayCheckResult {
    let tier1 = detector.analyze(
        &fixture.run,
        fixture.contract.as_ref(),
        &fixture.baseline_samples,
    );
    let actual_verdict = tier1.worst_status();
    let mut actual_codes: Vec<FailureCode> = tier1.findings.iter().map(|f| f.code).collect();
    actual_codes.sort_by_key(|c| c.as_str());
    actual_codes.dedup();
    let cannot_check = replay_cannot_check(fixture);

    if expect_healthy {
        let clean = actual_verdict == VerdictStatus::Healthy && actual_codes.is_empty();
        let passed = clean && cannot_check.is_none();
        return ReplayCheckResult {
            fixture_name: fixture.name.clone(),
            passed,
            expected_verdict: VerdictStatus::Healthy,
            actual_verdict,
            expected_failure_codes: Vec::new(),
            actual_failure_codes: actual_codes.clone(),
            message: if passed {
                "Fixture evaluated cleanly as Healthy".to_string()
            } else if clean {
                format!(
                    "Not confirmed: the fixture records {:?}, which replay cannot check",
                    fixture.expected_failure_codes
                )
            } else {
                format!(
                    "Expected Healthy after fix, but got {actual_verdict:?} ({actual_codes:?})"
                )
            },
            cannot_check,
        };
    }

    let missing_codes: Vec<FailureCode> = fixture
        .expected_failure_codes
        .iter()
        .copied()
        .filter(|c| !actual_codes.contains(c))
        .collect();

    let passed = actual_verdict == fixture.expected_verdict && missing_codes.is_empty();
    let message = if passed {
        format!(
            "Reproduced expected verdict {:?} with codes {:?}",
            actual_verdict, actual_codes
        )
    } else {
        format!(
            "Mismatch: expected verdict {:?} with {:?}, got {:?} with {:?} (missing: {:?})",
            fixture.expected_verdict,
            fixture.expected_failure_codes,
            actual_verdict,
            actual_codes,
            missing_codes
        )
    };

    ReplayCheckResult {
        fixture_name: fixture.name.clone(),
        passed,
        expected_verdict: fixture.expected_verdict,
        actual_verdict,
        expected_failure_codes: fixture.expected_failure_codes.clone(),
        actual_failure_codes: actual_codes,
        message,
        cannot_check: if passed { None } else { cannot_check },
    }
}

/// Proposes a tightened [`MissionContract`] based on a confirmed failing run and historical
/// healthy [`BaselineSample`] counts, eliminating YAML cold start for operators & engineers.
pub fn propose_contract_from_failure(
    analyzed: &AnalyzedRun,
    existing: Option<&MissionContract>,
    baseline_samples: &[BaselineSample],
) -> ContractProposal {
    let mut proposed = existing.cloned().unwrap_or_else(|| MissionContract {
        agent_id: analyzed.run.identity.agent_id.clone(),
        mission: format!(
            "Verify complete, error-free execution for {} in department {}.",
            analyzed.run.identity.agent_id, analyzed.run.identity.department_id
        ),
        department: analyzed.run.identity.department_id.clone(),
        risk_tier: RiskTier::Medium,
        data_classification: DataClassification::Standard,
        invariants: ContractInvariants::default(),
        critic_policy: CriticPolicy::OnFlagOnly,
        ..Default::default()
    });

    let mut rationale = Vec::new();
    let codes = &analyzed.report.engineering.failure_codes;

    if codes.contains(&FailureCode::SilentPaginationTruncation)
        && !proposed.invariants.require_pagination_exhaustion
    {
        proposed.invariants.require_pagination_exhaustion = true;
        rationale.push(
            "Enabled `require_pagination_exhaustion = true` because a confirmed run stopped before exhausting paginated results."
                .to_string(),
        );
    }

    if codes.contains(&FailureCode::ZeroResultAnomaly)
        && !proposed.invariants.disallow_zero_results
    {
        proposed.invariants.disallow_zero_results = true;
        rationale.push(
            "Enabled `disallow_zero_results = true` to catch unexpected empty-output completions."
                .to_string(),
        );
    }

    let healthy_counts: Vec<f64> = baseline_samples
        .iter()
        .filter_map(|s| s.output_item_count.map(|c| c as f64))
        .collect();
    if let Some(median) = compute_median(&healthy_counts) {
        if (codes.contains(&FailureCode::BaselineVolumeDrop)
            || codes.contains(&FailureCode::SilentPaginationTruncation))
            && median >= 5.0
        {
            let floor = (median * 0.40).floor().max(1.0) as u64;
            if proposed.invariants.min_output_count.is_none_or(|cur| cur < floor) {
                proposed.invariants.min_output_count = Some(floor);
                rationale.push(format!(
                    "Set `min_output_count = {floor}` (40% of healthy rolling median {median:.0} across {} baseline runs).",
                    healthy_counts.len()
                ));
            }
        }
    }

    if codes.contains(&FailureCode::SwallowedToolError) {
        for span in &analyzed.run.spans {
            if span.kind == SpanKind::Tool
                && span.error.is_some()
                && !proposed.invariants.required_tools.contains(&span.name)
            {
                proposed.invariants.required_tools.push(span.name.clone());
                rationale.push(format!(
                    "Added `{}` to `required_tools` after a confirmed swallowed error on this tool.",
                    span.name
                ));
            }
        }
    }

    if codes.contains(&FailureCode::SemanticConstraintDrift)
        && matches!(proposed.critic_policy, CriticPolicy::OnFlagOnly)
    {
        proposed.critic_policy = CriticPolicy::SamplePct { pct: 0.25 };
        rationale.push(
            "Upgraded `critic_policy` to `sample_pct(25%)` to proactively catch semantic drift even when Tier-1 checks are clean."
                .to_string(),
        );
    }

    if rationale.is_empty() {
        rationale.push(
            "Existing mission contract invariants already cover the failure codes observed in this run."
                .to_string(),
        );
    }

    ContractProposal {
        agent_id: proposed.agent_id.clone(),
        department: proposed.department.clone(),
        proposed_contract: proposed,
        rationale,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn result(
        passed: bool,
        expected: (VerdictStatus, Vec<FailureCode>),
        actual: (VerdictStatus, Vec<FailureCode>),
    ) -> ReplayCheckResult {
        ReplayCheckResult {
            fixture_name: "local-claude-code-1a2b3c4d".to_string(),
            passed,
            expected_verdict: expected.0,
            actual_verdict: actual.0,
            expected_failure_codes: expected.1,
            actual_failure_codes: actual.1,
            message: "Reproduced expected verdict SilentFailure with codes [SwallowedToolError]"
                .to_string(),
            cannot_check: None,
        }
    }

    /// A run whose answer lists a small business under "enterprise accounts only". The tool
    /// calls are clean, so the checks replay runs find nothing in it.
    fn rule_breaking_fixture(
        codes: Vec<FailureCode>,
        contract: Option<MissionContract>,
    ) -> ReplayFixture {
        let run: fm_core::RedactedRun = serde_json::from_value(serde_json::json!({
            "id": "12bb57fd-11c5-4964-8f07-68d22083047e",
            "identity": { "department_id": "local", "user_id": "tester", "host_id": "h",
                          "agent_id": "sales-agent", "deployment_mode": "local" },
            "started_at": "2026-12-14T00:00:00Z", "ended_at": "2026-12-14T00:00:00Z",
            "status": "ok",
            "redaction_summary": { "categories": [], "secrets_scrubbed": 0, "stages": [] },
            "spans": [{ "id": "s1", "name": "crm.search", "kind": "tool", "status": "ok",
                        "started_at": "2026-12-14T00:00:00Z", "ended_at": "2026-12-14T00:00:00Z",
                        "input": { "q": "enterprise" },
                        "output": { "accounts": [{ "name": "Acme Corp", "segment": "Enterprise" },
                                                 { "name": "Corner Bakery", "segment": "SMB" }] } }],
            "final_output": "| Account | Segment |\n|---|---|\n| Acme Corp | Enterprise |\n| Corner Bakery | SMB |"
        }))
        .unwrap();
        ReplayFixture {
            version: 1,
            name: "local-sales-agent-12bb57fd".to_string(),
            exported_at: Utc::now(),
            source_run_id: run.id,
            expected_verdict: VerdictStatus::SilentFailure,
            expected_failure_codes: codes,
            run,
            contract,
            baseline_samples: Vec::new(),
            replay_note: None,
        }
    }

    fn sales_contract() -> MissionContract {
        MissionContract {
            agent_id: "sales-agent".to_string(),
            department: "local".to_string(),
            mission: "Return enterprise accounts only.".to_string(),
            ..Default::default()
        }
    }

    #[test]
    fn a_broken_mission_rule_is_never_called_fixed_by_a_replay_that_cannot_check_it() {
        let detector = Tier1Detector::default();
        // With the contract and without it: replay never runs the mission rule checks.
        for contract in [Some(sales_contract()), None] {
            let fixture =
                rule_breaking_fixture(vec![FailureCode::SemanticConstraintDrift], contract);
            let result = evaluate_replay_fixture(&detector, &fixture, true);
            assert_eq!(result.actual_verdict, VerdictStatus::Healthy);
            assert!(!result.passed, "an unchecked rule must not pass as fixed");
            let sentence = result.plain_message(true);
            assert!(sentence.starts_with("Not confirmed as fixed."), "{sentence}");
            assert!(sentence.contains("Missed a requirement"), "{sentence}");
            assert!(sentence.contains("run the agent again"), "{sentence}");
            assert!(!sentence.contains("The failure is gone"), "{sentence}");
            let json = serde_json::to_value(&result).unwrap();
            assert_eq!(json["passed"], false);
            assert!(json["cannot_check"].as_str().unwrap().contains("mission rule"));

            // The regression guard still fails, and now says why.
            let guard = evaluate_replay_fixture(&detector, &fixture, false);
            assert!(!guard.passed);
            assert!(guard.plain_message(false).contains("Replay does not run the mission rule checks"));
        }
    }

    #[test]
    fn a_broken_contract_limit_with_no_contract_in_the_file_is_not_called_fixed() {
        let detector = Tier1Detector::default();
        let fixture = rule_breaking_fixture(vec![FailureCode::ContractInvariantViolation], None);
        let result = evaluate_replay_fixture(&detector, &fixture, true);
        assert!(!result.passed);
        let sentence = result.plain_message(true);
        assert!(sentence.contains("This file has no contract"), "{sentence}");
        assert!(sentence.contains("Save the agent's contract again"), "{sentence}");

        // With its contract in the file, replay can check the limit, so it is not refused.
        let with_contract = rule_breaking_fixture(
            vec![FailureCode::ContractInvariantViolation],
            Some(sales_contract()),
        );
        assert_eq!(replay_cannot_check(&with_contract), None);
    }

    #[test]
    fn export_says_plainly_when_replay_cannot_check_the_failure() {
        let fixture = rule_breaking_fixture(vec![FailureCode::SemanticConstraintDrift], None);
        let mut analyzed_codes = fixture.clone();
        analyzed_codes.replay_note = replay_cannot_check(&fixture);
        let json = serde_json::to_value(&analyzed_codes).unwrap();
        assert!(json["replay_note"].as_str().unwrap().contains("Replay does not run"));
        // A fixture replay can check carries no note, and an older file without one still reads.
        let clean = rule_breaking_fixture(vec![FailureCode::SwallowedToolError], None);
        assert_eq!(replay_cannot_check(&clean), None);
        let mut value = serde_json::to_value(&clean).unwrap();
        assert!(value.get("replay_note").is_none());
        value.as_object_mut().unwrap().remove("replay_note");
        let back: ReplayFixture = serde_json::from_value(value).unwrap();
        assert_eq!(back.replay_note, None);
    }

    #[test]
    fn a_fix_on_a_clean_fixture_still_passes() {
        let detector = Tier1Detector::default();
        let mut fixture = rule_breaking_fixture(Vec::new(), Some(sales_contract()));
        fixture.expected_verdict = VerdictStatus::Healthy;
        let result = evaluate_replay_fixture(&detector, &fixture, true);
        assert!(result.passed);
        assert_eq!(result.cannot_check, None);
        assert!(result.plain_message(true).starts_with("The failure is gone"));
    }

    #[test]
    fn a_person_is_told_the_result_in_the_words_the_reports_use() {
        let failure = (VerdictStatus::SilentFailure, vec![FailureCode::SwallowedToolError]);
        let healthy = (VerdictStatus::Healthy, Vec::new());

        let reproduced = result(true, failure.clone(), failure.clone());
        assert_eq!(
            reproduced.plain_message(false),
            "Reproduced the expected verdict: Silent Failure Detected (Hidden tool error)"
        );

        let still_failing = result(false, healthy.clone(), failure.clone());
        assert_eq!(
            still_failing.plain_message(true),
            "Expected Verified after the fix, but got Silent Failure Detected (Hidden tool error)"
        );

        let fixed = result(true, healthy.clone(), healthy.clone());
        assert_eq!(
            fixed.plain_message(true),
            "The failure is gone: the run now checks out as Verified"
        );

        let two_kinds = (
            VerdictStatus::SilentFailure,
            vec![FailureCode::SwallowedToolError, FailureCode::SilentPaginationTruncation],
        );
        let caveat = (VerdictStatus::Caveat, vec![FailureCode::SilentPaginationTruncation]);
        let changed = result(false, two_kinds, caveat);
        assert_eq!(
            changed.plain_message(false),
            "Expected Silent Failure Detected (Hidden tool error, Incomplete results), but got Needs review (Incomplete results). Not found this time: Hidden tool error"
        );
        let gone = result(false, failure, healthy);
        assert_eq!(
            gone.plain_message(false),
            "Expected Silent Failure Detected (Hidden tool error), but got Verified. Not found this time: Hidden tool error"
        );

        // None of it uses the names the code uses.
        for sentence in [
            reproduced.plain_message(false),
            still_failing.plain_message(true),
            changed.plain_message(false),
        ] {
            assert!(!sentence.contains("SilentFailure"), "{sentence}");
            assert!(!sentence.contains("SwallowedToolError"), "{sentence}");
            assert!(!sentence.contains("SWALLOWED"), "{sentence}");
        }
        // The JSON is what it was: the message is not rewritten.
        let json = serde_json::to_value(&reproduced).unwrap();
        assert_eq!(
            json["message"],
            "Reproduced expected verdict SilentFailure with codes [SwallowedToolError]"
        );
        assert_eq!(json["actual_verdict"], "silent_failure");
        assert_eq!(json["actual_failure_codes"][0], "SWALLOWED_TOOL_ERROR");
        assert!(json.get("plain_message").is_none());
    }
}
