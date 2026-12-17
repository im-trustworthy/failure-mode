//! Keeps the built-in contract rule check when a model critic is asked too.
//!
//! The rule check is free and deterministic, so a run with a contract always gets it. A
//! model critic adds its own reading on top; it never replaces the rule check. The two are
//! combined as the worse of the two.

use fm_core::{CriticVerdict, MissionContract, RedactedRun, Tier1Result};

use crate::{
    CriticError, CriticProvider, CriticWorker, DeterministicReplayProvider,
    CHECK_CONTRACT_RULES_ON_EVERY_RUN,
};

/// The built-in rule check's verdict for a run with a contract, or `None` without one.
pub async fn contract_rule_verdict(
    run: &RedactedRun,
    contract: Option<&MissionContract>,
    tier1: &Tier1Result,
) -> Option<CriticVerdict> {
    if !CHECK_CONTRACT_RULES_ON_EVERY_RUN {
        return None;
    }
    let contract = contract?;
    match DeterministicReplayProvider::new()
        .evaluate(run, Some(contract), tier1)
        .await
    {
        Ok(verdict) => Some(verdict),
        Err(err) => {
            tracing::warn!(error = %err, "Built-in contract rule check failed");
            None
        }
    }
}

/// Combines a model verdict with the rule check's verdict: the worse status wins, failure
/// codes and offending spans are joined, and both explanations are kept.
///
/// The provider reads `<model>+deterministic_replay`. When the model call failed the caller
/// passes a verdict whose provider ends in `:error`; the result then reads
/// `deterministic_replay+<model>:error`, so it still shows that no model judged the run.
pub fn combine_with_rule_check(model: CriticVerdict, rules: CriticVerdict) -> CriticVerdict {
    let model_failed = model.provider.ends_with(":error");
    let provider = if model_failed {
        format!("{}+{}", rules.provider, model.provider)
    } else {
        format!("{}+{}", model.provider, rules.provider)
    };
    let (first, second) = if rules.status > model.status {
        (rules, model)
    } else {
        (model, rules)
    };

    let mut failure_codes = first.failure_codes.clone();
    for code in &second.failure_codes {
        if !failure_codes.contains(code) {
            failure_codes.push(*code);
        }
    }
    let mut offending_span_ids = first.offending_span_ids.clone();
    for id in &second.offending_span_ids {
        if !offending_span_ids.contains(id) {
            offending_span_ids.push(id.clone());
        }
    }
    let mut engineering_diagnosis = first.engineering_diagnosis.clone();
    if second.status > fm_core::VerdictStatus::Healthy
        && !second.engineering_diagnosis.trim().is_empty()
    {
        engineering_diagnosis.push_str(&format!(
            "\n\nAlso ({}): {}",
            second.provider,
            second.engineering_diagnosis.trim()
        ));
    }

    CriticVerdict {
        status: first.status,
        failure_codes,
        confidence: first.confidence,
        operator_summary: first.operator_summary,
        engineering_diagnosis,
        offending_span_ids,
        provider,
    }
}

/// How sure the model must say it is before its "no hidden failure" moves a flag.
pub const SECOND_LOOK_MIN_CONFIDENCE: f64 = 0.7;

/// Applies a second look to what the rules found.
///
/// When the rules flagged the run as a Silent failure and the model, asked as a second look,
/// answered that there is no hidden failure, the two disagree. The run then goes to Needs
/// review with the model's reason, for a person to settle. Returns `true` when it did so.
///
/// It never clears a run: the findings stay, at a lower severity. It leaves the flag alone
/// when the model did not answer, was unsure, or found a problem itself; when the contract's
/// own rule check found a problem (the combined verdict is then not healthy); and when any
/// finding is critical, which is what a broken contract rule is.
pub fn second_look_downgrade(tier1: &mut Tier1Result, verdict: &CriticVerdict, model_label: &str) -> bool {
    use fm_core::{Severity, VerdictStatus};

    let model_answered = !verdict.provider.ends_with(":error")
        && !verdict.provider.starts_with(DeterministicReplayProvider::new().name());
    if !model_answered
        || verdict.status != VerdictStatus::Healthy
        || verdict.confidence < SECOND_LOOK_MIN_CONFIDENCE
        || tier1.worst_status() != VerdictStatus::SilentFailure
        || tier1.findings.iter().any(|f| f.severity == Severity::Critical)
    {
        return false;
    }

    let why = verdict.operator_summary.trim().trim_end_matches('.');
    for finding in tier1.findings.iter_mut().filter(|f| f.severity == Severity::High) {
        let what = finding.message.trim().trim_end_matches('.');
        let reason = if why.is_empty() {
            format!("The rules flagged this run: {what}. A second review by {model_label} read the run and found no hidden failure. The two disagree, so check that part yourself.")
        } else {
            format!("The rules flagged this run: {what}. A second review by {model_label} read the run and found no hidden failure: {why}. The two disagree, so check that part yourself.")
        };
        finding.severity = Severity::Medium;
        if let Some(evidence) = finding.evidence.as_object_mut() {
            evidence.insert("needs_review".to_string(), serde_json::Value::Bool(true));
            evidence.insert("review_reason".to_string(), serde_json::Value::String(reason));
            evidence.insert(
                "second_look".to_string(),
                serde_json::json!({
                    "by": model_label,
                    "why": why,
                    "flag_before": "silent_failure",
                    "model_confidence": verdict.confidence,
                }),
            );
        }
    }
    true
}

impl CriticWorker {
    /// Adds the built-in rule check to a verdict from a model critic when the run has a
    /// contract. A verdict that already came from the rule checker is returned as it is.
    pub(crate) async fn with_contract_rules(
        &self,
        verdict: Result<CriticVerdict, CriticError>,
        run: &RedactedRun,
        contract: Option<&MissionContract>,
        tier1: &Tier1Result,
    ) -> Result<CriticVerdict, CriticError> {
        let verdict = verdict?;
        if verdict.provider.starts_with(DeterministicReplayProvider::new().name()) {
            return Ok(verdict);
        }
        match contract_rule_verdict(run, contract, tier1).await {
            Some(rules) => Ok(combine_with_rule_check(verdict, rules)),
            None => Ok(verdict),
        }
    }
}
