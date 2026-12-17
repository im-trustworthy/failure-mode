//! Plain-English `OperatorReport` synthesis for non-technical business operators.
//!
//! Enforces strict jargon hygiene: operator-facing text never contains engineering
//! terms such as `z-score`, `MAD`, `HTTP 429`, `span_id`, `JSON`, `SCREAMING_SNAKE_CASE`
//! failure codes, or stack traces.

use fm_core::{
    CriticVerdict, FailureCode, Finding, MissionContract, OperatorReport, RedactedRun,
    RunCoverage, ShortenedRun, Tier1Result, VerdictStatus,
};
use serde_json::Value;

/// Synthesize a plain-English [`OperatorReport`] tailored to business operators.
pub(crate) fn build_operator_report(
    run: &RedactedRun,
    contract: Option<&MissionContract>,
    tier1: &Tier1Result,
    critic: Option<&CriticVerdict>,
    status: VerdictStatus,
    failure_codes: &[FailureCode],
) -> OperatorReport {
    let mut report = report_on_what_was_kept(run, contract, tier1, critic, status, failure_codes);

    // A run that was shortened says so, whatever its verdict. The verdict was reached on
    // what was kept, so a clean one is not a reason to skip a look at the part left out.
    if let Some(shortened) = ShortenedRun::of(&run.attributes) {
        let unchecked = tier1.coverage.as_ref().map_or(0, |c| c.too_large_to_keep);
        // A run sent for review because of it already opens with this sentence.
        if !report.what_happened.contains(&shortened.plain_sentence()) {
            report.what_happened.push(' ');
            report.what_happened.push_str(&shortened.plain_sentence());
            if unchecked > 0 {
                report.what_happened.push_str(&format!(
                    " {unchecked} of them came from outside tools, so that text was not checked."
                ));
            }
        }
        if status == VerdictStatus::Healthy {
            report.next_step = if unchecked > 0 {
                "Part of this run was too large to keep and was not checked. Check that part yourself before you rely on it."
            } else {
                "The results left out came from the agent's own workspace tools, which FailureMode does not check. Judge the output as you normally would."
            }
            .to_string();
        }
    }
    report
}

/// The report on a run as it was kept.
fn report_on_what_was_kept(
    run: &RedactedRun,
    contract: Option<&MissionContract>,
    tier1: &Tier1Result,
    critic: Option<&CriticVerdict>,
    status: VerdictStatus,
    failure_codes: &[FailureCode],
) -> OperatorReport {
    let badge = status.badge().to_string();
    let agent = display_agent_name(&run.identity.agent_id);

    if status == VerdictStatus::Healthy {
        return healthy_report(badge, &agent, tier1.coverage.as_ref());
    }

    // The run could not be seen at all. Say that, and nothing about what it did.
    if let Some(finding) = tier1.findings.iter().find(|f| is_unobserved_run(f)) {
        if failure_codes.iter().all(|c| *c == FailureCode::Unknown) {
            return OperatorReport {
                badge,
                what_happened: format!("{}.", finding.message.trim_end_matches('.')),
                impact: "This run was not checked. Its output is neither confirmed nor flagged.".to_string(),
                next_step: "Check the output yourself before you rely on it. If this keeps happening, the capture is not recording tool results and needs a look.".to_string(),
            };
        }
    }

    // Something looked wrong and FailureMode could not settle it. Say exactly what, and
    // leave the judgement to the reader.
    if status == VerdictStatus::Caveat {
        // A second review disagreed with the rules. Say what the rules found in the words a
        // Silent failure card would use, then what the model said.
        if let Some(reason) = second_review_reason(run, contract, tier1, critic, failure_codes) {
            return OperatorReport {
                badge,
                what_happened: reason,
                impact: "The rules and the second review disagree, so this run is neither confirmed nor flagged.".to_string(),
                next_step: "Read the agent's answer and check that part yourself before you rely on it. Then mark the run with \"Confirm Failure\" or \"This Was Expected\".".to_string(),
            };
        }
        // Part of the run was too large to keep, so it was never read.
        if let Some(reason) = review_reason(&tier1.findings).filter(|_| {
            tier1.findings.iter().all(|f| {
                f.evidence.get("reason").and_then(Value::as_str) == Some("results_too_large")
            })
        }) {
            return OperatorReport {
                badge,
                what_happened: reason,
                impact: "FailureMode found no problem in the part it kept, but part of this run was not checked, so this run is neither confirmed nor flagged.".to_string(),
                next_step: "Part of this run was too large to keep and was not checked. Check that part yourself before you rely on it. Then mark the run with \"Confirm Failure\" or \"This Was Expected\".".to_string(),
            };
        }
        if let Some(reason) = review_reason(&tier1.findings) {
            return OperatorReport {
                badge,
                what_happened: reason,
                impact: "FailureMode could not tell whether the agent dealt with this, so this run is neither confirmed nor flagged.".to_string(),
                next_step: "Read the agent's answer and check that part yourself before you rely on it. Then mark the run with \"Confirm Failure\" or \"This Was Expected\".".to_string(),
            };
        }
    }

    let observed = infer_observed_count(run, tier1);
    let normal_median = infer_normal_median(tier1);
    let has = |code: FailureCode| failure_codes.contains(&code);

    let (what_happened, impact, next_step) = if has(FailureCode::SilentPaginationTruncation) {
        let list = cut_short_list(tier1);
        // The agent asked a tool for a set number and got exactly that many. Nothing stopped
        // sending: the agent did not read on, so the report must not blame the service.
        if let Some(CutShortList { returned, total, asked_for: Some(limit), every_page_required }) = list.filter(|l| l.asked_for == Some(l.returned)) {
            let of_total = match total {
                Some(total) if total > returned => format!(", out of {total} available"),
                _ => String::new(),
            };
            let what = format!(
                "Your {agent} agent asked for {limit} {} and got {returned}{of_total}. It did not read the rest, and it finished without telling you the list was partial.",
                item_word(limit),
            );
            if every_page_required {
                let impact = "This agent's rules say it must read every page, so the rest of the list is missing. Do not act on this as a full result.".to_string();
                let next = "Ask the agent to read every page and run it again. Click \"Send to Engineering\" to escalate, or leave feedback using \"Confirm Failure\" or \"This Was Expected\".".to_string();
                (what, impact, next)
            } else {
                let impact = format!(
                    "If the answer was meant to cover the whole list, most of it is missing, so do not act on it as a full result. If the agent only needed those {limit}, nothing is missing."
                );
                let next = "Check whether the agent needed the whole list. If it did, ask it to read every page and run it again. If it did not, tag the run with \"This Was Expected\". Click \"Send to Engineering\" to escalate, or tag the run with \"Confirm Failure\".".to_string();
                (what, impact, next)
            }
        } else {
            // The count beside a tool's total is the tool's own count, never the size of the
            // agent's answer: the two measure different things.
            let listed = list.and_then(|l| l.total.filter(|t| *t > l.returned).map(|t| (l.returned, t)));
            let what = match (observed, normal_median, listed) {
                (Some(obs), Some(med), _) if med > 0.0 => format!(
                    "Your {agent} agent returned {} {}, but normal runs return around {}. The connected service stopped sending results after an early page, and the agent finished without warning you.",
                    obs,
                    item_word(obs),
                    format_plain_count(med),
                ),
                (_, _, Some((returned, total))) => format!(
                    "Your {agent} agent returned {} {} out of {} available. The connected service stopped sending results after an early page, and the agent finished without warning you.",
                    returned,
                    item_word(returned),
                    total,
                ),
                (Some(obs), _, _) => format!(
                    "Your {agent} agent returned only {} {} because the connected service stopped sending results after an early page, and the agent finished without warning you.",
                    obs,
                    item_word(obs),
                ),
                (None, _, _) => format!(
                    "Your {agent} agent stopped receiving results from a connected service after an early page, and finished as if the list were complete without warning you."
                ),
            };
            let impact = "Your list is very likely incomplete — a large portion of matching items may be missing, so do not act on this as a full result.".to_string();
            let next = "Wait a few minutes and retry the run, or narrow your filters to pull smaller batches. If this keeps happening, click \"Send to Engineering\" to escalate, or tag the run with \"Confirm Failure\" or \"This Was Expected\".".to_string();
            (what, impact, next)
        }
    } else if has(FailureCode::SwallowedToolError) && closing_message_missing(&tier1.findings) {
        let what = format!(
            "A tool call made by your {agent} agent failed and was not retried successfully, and the run still finished as a success. The agent's closing message was not captured, so FailureMode cannot tell whether the agent told you about it."
        );
        let impact = "Part of the underlying data may be missing from the output.".to_string();
        let next = "Read what the agent told you. If it did not mention the failed step, retry the run or check the missing part yourself. Click \"Send to Engineering\" to escalate, or leave feedback using \"Confirm Failure\" or \"This Was Expected\".".to_string();
        (what, impact, next)
    } else if has(FailureCode::SwallowedToolError) {
        let is_zero = observed == Some(0) || has(FailureCode::ZeroResultAnomaly);
        let what = if is_zero {
            format!(
                "Your {agent} agent ran into a hidden tool error or timeout behind the scenes and returned an empty result, then finished as if everything succeeded without warning you."
            )
        } else if let (Some(obs), Some(med)) = (observed, normal_median) {
            if med > 0.0 && (obs as f64) < med {
                format!(
                    "Your {agent} agent ran into a hidden tool error or timeout behind the scenes and returned {} {} instead of the usual ~{}, then finished as if everything succeeded without warning you.",
                    obs,
                    item_word(obs),
                    format_plain_count(med),
                )
            } else {
                format!(
                    "Your {agent} agent ran into a hidden tool error or timeout behind the scenes, then finished as if everything succeeded without warning you."
                )
            }
        } else {
            format!(
                "Your {agent} agent ran into a hidden tool error or timeout behind the scenes, then finished as if everything succeeded without warning you."
            )
        };
        let impact = if is_zero {
            "A clean or empty result cannot be trusted here because a required check never finished.".to_string()
        } else {
            "Part of the underlying data could not be loaded, so the output may be missing key facts or alerts.".to_string()
        };
        let next = if is_zero {
            "Do not treat this empty or clean result as confirmation — verify the check manually or retry in a few minutes. Click \"Send to Engineering\" to escalate, or leave feedback using \"Confirm Failure\" or \"This Was Expected\".".to_string()
        } else {
            "Retry the run in a few minutes and spot-check for missing details before relying on this output. Click \"Send to Engineering\" to escalate, or leave feedback using \"Confirm Failure\" or \"This Was Expected\".".to_string()
        };
        (what, impact, next)
    } else if has(FailureCode::BaselineVolumeDrop) {
        let what = match (observed, normal_median) {
            (Some(obs), Some(med)) if med > 0.0 => format!(
                "Your {agent} agent returned {} {}, which is far below its normal run of around {}. It finished cleanly without explaining why so few results came back.",
                obs,
                item_word(obs),
                format_plain_count(med),
            ),
            _ => format!(
                "Your {agent} agent returned far fewer results than normal and finished without explaining the drop."
            ),
        };
        let impact = "Your list is very likely incomplete — a large portion of matching items may be missing, so do not act on this as a full result.".to_string();
        let next = "Check whether your filters were unusually narrow or retry the run in a few minutes. If you expected a full result, click \"Send to Engineering\" to escalate, or mark the run with \"Confirm Failure\" or \"This Was Expected\".".to_string();
        (what, impact, next)
    } else if has(FailureCode::ZeroResultAnomaly) {
        let what = match normal_median {
            Some(med) if med > 0.0 => format!(
                "Your {agent} agent returned 0 items, even though normal runs return around {}. It finished cleanly without warning you that nothing came back.",
                format_plain_count(med),
            ),
            _ => format!(
                "Your {agent} agent returned no results even though this task is expected to produce output, and it finished without warning you."
            ),
        };
        let impact = "A clean or empty result cannot be trusted here because expected items or checks appear to be missing.".to_string();
        let next = "Verify the source data manually or retry the run before acting on an empty result. Click \"Send to Engineering\" to investigate, or record feedback using \"Confirm Failure\" or \"This Was Expected\".".to_string();
        (what, impact, next)
    } else if has(FailureCode::ContractInvariantViolation) {
        let what = build_invariant_violation_summary(&agent, observed, contract, &tier1.findings);
        let impact = "The output broke an expected rule for this workflow and may be incomplete or out of bounds, so it needs review before use.".to_string();
        let next = "Review the output carefully or retry the run to make sure all required steps completed. Click \"Send to Engineering\" to escalate, or tag the run with \"Confirm Failure\" or \"This Was Expected\".".to_string();
        (what, impact, next)
    } else if has(FailureCode::PrematureTermination) {
        let what = format!(
            "Your {agent} agent stopped much earlier than usual and skipped steps it normally completes, then finished without warning you."
        );
        let impact = "Because the agent stopped early, the output may be unfinished or missing important checks.".to_string();
        let next = "Retry the run and review the results before acting on them. If it keeps stopping early, click \"Send to Engineering\" to escalate, or leave feedback via \"Confirm Failure\" or \"This Was Expected\".".to_string();
        (what, impact, next)
    } else if has(FailureCode::SemanticConstraintDrift) {
        let what = plain_critic_summary(critic, &run.identity.agent_id).unwrap_or_else(|| {
            format!(
                "Your {agent} agent finished cleanly, but its results missed one or more of your stated requirements."
            )
        });
        let impact = "The output may include items that do not match your rules or criteria and needs manual review before use.".to_string();
        let next = "Review the flagged output against your requirements before sharing or acting on it, and refine your instructions if needed. Click \"Send to Engineering\" to escalate, or mark the run with \"Confirm Failure\" or \"This Was Expected\".".to_string();
        (what, impact, next)
    } else {
        let what = plain_critic_summary(critic, &run.identity.agent_id).unwrap_or_else(|| {
            format!(
                "Your {agent} agent finished without showing an error, but the run behaved unusually compared to normal runs."
            )
        });
        let impact = "The output may be incomplete or unreliable and should be spot-checked before you act on it.".to_string();
        let next = "Spot-check the results or retry the run. Click \"Send to Engineering\" to investigate, or use \"Confirm Failure\" or \"This Was Expected\" to guide future alerts.".to_string();
        (what, impact, next)
    };
    // A flagged run still says how each mission rule came out.
    let mut impact = impact;
    if let Some(coverage) = &tier1.coverage {
        impact.push_str(&mission_rule_outcomes(coverage));
        // A broken limit already says where its number came from.
        let said = tier1.findings.iter().any(|f| f.evidence.get("count_basis").is_some());
        if !said {
            impact.push_str(&result_count_note(coverage));
        }
    }

    OperatorReport {
        badge,
        what_happened,
        impact,
        next_step,
    }
}

/// Where the number of results came from, when it is not a count of listed items.
fn result_count_note(coverage: &RunCoverage) -> String {
    match &coverage.result_count_basis {
        Some(basis) => format!(" To check the limit on the number of results, FailureMode {basis}."),
        None => String::new(),
    }
}

/// From this many rules not checked on one run, the impact says how many instead of
/// naming each one with its reason.
pub const MANY_UNCHECKED_RULES: usize = 3;

/// Each mission rule that was not checked on the run, quoted, with the reason in brackets
/// when the run recorded one.
pub fn not_checked_with_reasons(coverage: &RunCoverage) -> Vec<String> {
    coverage
        .mission_rules_not_checked
        .iter()
        .map(|r| match coverage.mission_rule_reasons.get(r) {
            Some(reason) => format!("\"{r}\" ({reason})"),
            None => format!("\"{r}\""),
        })
        .collect()
}

/// True when the impact counts the rules that were not checked instead of naming them, so
/// a reader with room for them needs the list beside it.
pub fn impact_counts_unchecked_rules(coverage: &RunCoverage) -> bool {
    coverage.mission_rules_not_checked.len() >= MANY_UNCHECKED_RULES
}

/// One sentence for each outcome the mission rules had on this run: broken, met, and not
/// checked with the reason. From three rules not checked, those are counted instead of
/// listed. Empty when the run has no mission rules.
fn mission_rule_outcomes(coverage: &RunCoverage) -> String {
    let quoted = |rules: &[String]| rules.iter().map(|r| format!("\"{r}\"")).collect::<Vec<_>>().join("; ");
    let mut text = String::new();
    if !coverage.mission_rules_failed.is_empty() {
        text.push_str(&format!(
            " These mission rules were broken: {}.",
            quoted(&coverage.mission_rules_failed)
        ));
    }
    if !coverage.mission_rules_met.is_empty() {
        text.push_str(&format!(
            " These mission rules were checked and met: {}.",
            quoted(&coverage.mission_rules_met)
        ));
    }
    let unchecked = coverage.mission_rules_not_checked.len();
    if unchecked >= MANY_UNCHECKED_RULES {
        // A list this long would bury the rest of the box on every run. The count stands in
        // for it; the rules and reasons stay in the run's coverage, and the dashboard lists
        // them on request.
        text.push_str(&format!(" {unchecked} mission rules were not checked on this run."));
    } else if unchecked > 0 {
        // Each rule with the reason it could not be judged, when the run recorded one.
        let rules = not_checked_with_reasons(coverage).join("; ");
        if coverage.mission_rule_reasons.is_empty() {
            text.push_str(&format!(
                " These mission rules were not checked, because the built-in checker cannot judge them: {rules}."
            ));
        } else {
            text.push_str(&format!(" These mission rules were not checked: {rules}."));
        }
    }
    text
}

/// The finding raised when a run arrived with no tool results and no closing message.
fn is_unobserved_run(finding: &Finding) -> bool {
    finding.code == FailureCode::Unknown
        && finding.evidence.get("reason").and_then(Value::as_str) == Some("run_not_observed")
}

/// What to say when a second review moved a flag to Needs review: the rules' finding as a
/// Silent failure card words it, and the model's reason. `None` when no second review did.
fn second_review_reason(
    run: &RedactedRun,
    contract: Option<&MissionContract>,
    tier1: &Tier1Result,
    critic: Option<&CriticVerdict>,
    failure_codes: &[FailureCode],
) -> Option<String> {
    let moved = |f: &Finding| f.evidence.get("second_look").is_some();
    let look = tier1.findings.iter().find(|f| moved(f))?.evidence.get("second_look")?;
    let by = look.get("by").and_then(Value::as_str).unwrap_or("a model");
    let why = look.get("why").and_then(Value::as_str).map(str::trim).unwrap_or("");

    // The findings as the rules left them, before the second review.
    let mut before = tier1.clone();
    for finding in before.findings.iter_mut().filter(|f| moved(f)) {
        finding.severity = fm_core::Severity::High;
        if let Some(evidence) = finding.evidence.as_object_mut() {
            evidence.remove("second_look");
            evidence.remove("needs_review");
            evidence.remove("review_reason");
        }
    }
    let flagged =
        build_operator_report(run, contract, &before, critic, VerdictStatus::SilentFailure, failure_codes);
    let what = flagged.what_happened.trim().trim_end_matches('.');
    Some(if why.is_empty() {
        format!("The rules flagged this run. {what}. A second review by {by} read the run and found no hidden failure. The two disagree, so check that part yourself.")
    } else {
        format!("The rules flagged this run. {what}. A second review by {by} read the run and found no hidden failure: {why}. The two disagree, so check that part yourself.")
    })
}

/// The plain sentence a finding carries when it asks for a person's review.
fn review_reason(findings: &[Finding]) -> Option<String> {
    findings.iter().find_map(|f| {
        if f.evidence.get("needs_review").and_then(Value::as_bool) != Some(true) {
            return None;
        }
        f.evidence
            .get("review_reason")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|reason| !reason.is_empty())
            .map(str::to_string)
    })
}

/// True when the hidden-error finding was raised without the agent's closing message.
fn closing_message_missing(findings: &[Finding]) -> bool {
    findings.iter().any(|f| {
        f.code == FailureCode::SwallowedToolError
            && f.evidence.get("closing_message_captured").and_then(Value::as_bool) == Some(false)
    })
}

/// The report for a run with no findings. It says what was checked, and does not claim
/// more than that: a run with nothing to check did not have hidden errors ruled out.
fn healthy_report(badge: String, agent: &str, coverage: Option<&RunCoverage>) -> OperatorReport {
    let Some(coverage) = coverage else {
        return OperatorReport {
            badge,
            what_happened: format!(
                "Your {agent} agent completed normally with no hidden errors, cut-off results, or unusual drops in output."
            ),
            impact: "None — the results look complete and consistent with normal runs.".to_string(),
            next_step: "No action needed. You can use this output as normal.".to_string(),
        };
    };

    let calls = |n: u64| if n == 1 { "tool call" } else { "tool calls" };
    let results = |n: u64| if n == 1 { "tool result" } else { "tool results" };

    let (mut what, mut impact) = if coverage.nothing_to_inspect() {
        let why = if coverage.tool_calls == 0 {
            "the agent made no tool calls".to_string()
        } else if coverage.skipped_workspace == coverage.tool_calls && coverage.tool_calls == 1 {
            "its 1 tool call was one of the agent's own workspace tools, such as its shell and file tools".to_string()
        } else if coverage.skipped_workspace == coverage.tool_calls {
            format!(
                "all {} {} were the agent's own workspace tools, such as its shell and file tools",
                coverage.tool_calls,
                calls(coverage.tool_calls)
            )
        } else if coverage.too_large_to_keep > 0 {
            format!(
                "FailureMode recorded {} {} and the outside {} too large to keep",
                coverage.tool_calls,
                calls(coverage.tool_calls),
                if coverage.too_large_to_keep == 1 { "result was" } else { "results were" }
            )
        } else {
            format!(
                "FailureMode recorded {} {} and none had an outside result to read",
                coverage.tool_calls,
                calls(coverage.tool_calls)
            )
        };
        (
            format!(
                "Your {agent} agent finished. There were no outside tool results to check: {why}."
            ),
            "Nothing looked wrong, but FailureMode had nothing from an outside service to check on this run.".to_string(),
        )
    } else {
        let compared = if coverage.volume_baseline_applied {
            ", and the amount of output is in line with earlier runs"
        } else {
            ""
        };
        // A result with more pages that were not read is not a cut-off FailureMode judged,
        // but the sentence must not say there was none.
        let found_nothing = if coverage.pages_not_read > 0 {
            "found no hidden errors"
        } else {
            "found no hidden errors or cut-off results"
        };
        let mut what = format!(
            "Your {agent} agent completed normally. FailureMode checked {} {} and {found_nothing}{compared}.",
            coverage.inspected,
            results(coverage.inspected)
        );
        if coverage.pages_not_read > 0 {
            what.push_str(&format!(
                " {} {} said there were more pages, and they were not read.",
                coverage.pages_not_read,
                results(coverage.pages_not_read)
            ));
        }
        if coverage.skipped_workspace > 0 {
            what.push_str(&format!(
                " It left out {} {} to the agent's own workspace tools.",
                coverage.skipped_workspace,
                calls(coverage.skipped_workspace)
            ));
        }
        let outside_without_result = coverage
            .tool_calls
            .saturating_sub(coverage.inspected + coverage.skipped_workspace + coverage.too_large_to_keep);
        if outside_without_result > 0 {
            what.push_str(&format!(
                " {} {} came with no result to read.",
                outside_without_result,
                calls(outside_without_result)
            ));
        }
        (
            what,
            "None found in what was checked.".to_string(),
        )
    };

    if !coverage.closing_message_captured {
        what.push_str(" The agent's closing message was not captured, so what it told you was not checked.");
    }
    impact.push_str(&mission_rule_outcomes(coverage));
    if let Some(read) = &coverage.answer_items_read {
        what.push_str(&format!(" To check the mission rules, FailureMode {read}."));
    }
    what.push_str(&result_count_note(coverage));

    // "No action needed" would oversell a run where there was nothing to check.
    let next_step = if coverage.nothing_to_inspect() {
        "FailureMode had nothing to check on this run, so it tells you nothing either way. Judge the output as you would without FailureMode."
    } else {
        "No action needed. You can use this output as normal."
    };

    OperatorReport {
        badge,
        what_happened: what,
        impact,
        next_step: next_step.to_string(),
    }
}

fn display_agent_name(agent_id: &str) -> String {
    let trimmed = agent_id.trim();
    if trimmed.is_empty() {
        "automated".to_string()
    } else {
        trimmed.to_string()
    }
}

fn item_word(count: u64) -> &'static str {
    if count == 1 {
        "item"
    } else {
        "items"
    }
}

fn format_plain_count(value: f64) -> u64 {
    if !value.is_finite() || value <= 0.0 {
        0
    } else {
        value.round() as u64
    }
}

fn infer_observed_count(run: &RedactedRun, tier1: &Tier1Result) -> Option<u64> {
    if let Some(count) = run.output_item_count {
        return Some(count);
    }

    if let Some(snap) = &tier1.baseline_snapshot {
        if snap.metric == "output_item_count" && snap.observed.is_finite() && snap.observed >= 0.0 {
            return Some(snap.observed.round() as u64);
        }
    }

    for finding in &tier1.findings {
        if matches!(
            finding.code,
            FailureCode::SilentPaginationTruncation
                | FailureCode::BaselineVolumeDrop
                | FailureCode::ZeroResultAnomaly
                | FailureCode::ContractInvariantViolation
        ) {
            if let Some(n) = finding
                .evidence
                .get("returned")
                .or_else(|| finding.evidence.get("observed"))
                .and_then(value_as_u64)
            {
                return Some(n);
            }
        }
    }

    infer_count_from_output(&run.final_output)
}

fn infer_count_from_output(output: &Value) -> Option<u64> {
    match output {
        Value::Array(arr) => Some(arr.len() as u64),
        Value::Object(map) => {
            for key in [
                "items",
                "leads",
                "results",
                "records",
                "data",
                "rows",
                "anomalies",
                "alerts",
            ] {
                if let Some(Value::Array(arr)) = map.get(key) {
                    return Some(arr.len() as u64);
                }
            }
            for key in [
                "count",
                "item_count",
                "result_count",
                "anomaly_count",
                "anomalies_found",
            ] {
                if let Some(n) = map.get(key).and_then(value_as_u64) {
                    return Some(n);
                }
            }
            None
        }
        _ => None,
    }
}

fn infer_normal_median(tier1: &Tier1Result) -> Option<f64> {
    if let Some(snap) = &tier1.baseline_snapshot {
        if snap.metric == "output_item_count" && snap.median.is_finite() && snap.median > 0.0 {
            return Some(snap.median);
        }
    }

    for finding in &tier1.findings {
        if let Some(med) = finding
            .evidence
            .get("median")
            .or_else(|| finding.evidence.get("baseline_median"))
            .and_then(Value::as_f64)
        {
            if med.is_finite() && med > 0.0 {
                return Some(med);
            }
        }
    }

    None
}

/// What the cut-off-list finding itself counted: how many items the tool gave, how many it
/// said there were, and how many the call asked for when it asked for a set number and did not
/// go on to another page.
#[derive(Clone, Copy)]
struct CutShortList {
    returned: u64,
    total: Option<u64>,
    asked_for: Option<u64>,
    /// The agent's contract says every page must be read, which the finding marks as critical.
    every_page_required: bool,
}

fn cut_short_list(tier1: &Tier1Result) -> Option<CutShortList> {
    tier1
        .findings
        .iter()
        .filter(|f| f.code == FailureCode::SilentPaginationTruncation)
        .find_map(|f| {
            let number = |key: &str| f.evidence.get(key).and_then(value_as_u64);
            let read_on = f.evidence.get("follow_up_attempted").and_then(Value::as_bool).unwrap_or(false);
            Some(CutShortList {
                returned: number("returned")?,
                total: number("total"),
                asked_for: number("page_limit").filter(|_| !read_on),
                every_page_required: f.severity == fm_core::Severity::Critical,
            })
        })
}

fn build_invariant_violation_summary(
    agent: &str,
    observed: Option<u64>,
    contract: Option<&MissionContract>,
    findings: &[Finding],
) -> String {
    for finding in findings {
        if finding.code != FailureCode::ContractInvariantViolation {
            continue;
        }
        let invariant = finding
            .evidence
            .get("invariant")
            .and_then(Value::as_str)
            .unwrap_or("");
        match invariant {
            "required_tools" => {
                return format!(
                    "Your {agent} agent finished without running a required step for this workflow, and did not warn you that the step was skipped."
                );
            }
            "min_output_count" => {
                let min = finding
                    .evidence
                    .get("min_output_count")
                    .and_then(value_as_u64)
                    .or_else(|| contract.and_then(|c| c.invariants.min_output_count));
                if let (Some(obs), Some(min_n)) = (observed, min) {
                    return format!(
                        "Your {agent} agent returned {} {}, which is below the minimum of {} expected for this task, and finished without warning you.{}",
                        obs,
                        item_word(obs),
                        min_n,
                        count_note(finding),
                    );
                }
            }
            "max_output_count" => {
                let max = finding
                    .evidence
                    .get("max_output_count")
                    .and_then(value_as_u64)
                    .or_else(|| contract.and_then(|c| c.invariants.max_output_count));
                if let (Some(obs), Some(max_n)) = (observed, max) {
                    return format!(
                        "Your {agent} agent returned {} {}, which is above the limit of {} set for this task, and finished without warning you.{}",
                        obs,
                        item_word(obs),
                        max_n,
                        count_note(finding),
                    );
                }
            }
            _ => {}
        }
    }

    format!(
        "Your {agent} agent finished without meeting one of the required rules set for this task, and did not warn you."
    )
}

fn plain_critic_summary(critic: Option<&CriticVerdict>, agent_id: &str) -> Option<String> {
    let summary = critic?.operator_summary.trim();
    if summary.is_empty() {
        return None;
    }
    let normalized = collapse_whitespace(summary);
    if is_jargon_free(&normalized, agent_id) {
        Some(normalized)
    } else {
        None
    }
}

fn collapse_whitespace(input: &str) -> String {
    input.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Returns `true` if `text` is free of engineering jargon, stack traces, and
/// `SCREAMING_SNAKE_CASE` failure codes so it is safe to show to non-technical operators.
pub(crate) fn is_jargon_free(text: &str, allowed_agent_id: &str) -> bool {
    if text.trim().is_empty() {
        return false;
    }

    let lower = text.to_ascii_lowercase();

    // Forbidden engineering substrings.
    const FORBIDDEN_SUBSTRINGS: &[&str] = &[
        "z-score",
        "z_score",
        "modified_z",
        "z=",
        "mad=",
        "span_id",
        "span id",
        "span-id",
        "span-",
        "jsonrpc",
        "json-rpc",
        "stack trace",
        "stacktrace",
        "traceback",
        "panicked",
        "status_code",
        "http_status",
        "null pointer",
        "segfault",
        "exit code",
        "stderr",
        "stdout",
        "eth_call",
        "0x",
    ];
    for needle in FORBIDDEN_SUBSTRINGS {
        if lower.contains(needle) {
            return false;
        }
    }

    // Forbidden standalone engineering tokens (case-insensitive).
    const FORBIDDEN_LOWER_TOKENS: &[&str] = &[
        "http",
        "https",
        "json",
        "rpc",
        "grpc",
        "otlp",
        "otel",
        "sql",
        "jwt",
        "regex",
        "exception",
        "panic",
    ];

    // Forbidden exact uppercase tokens.
    const FORBIDDEN_UPPER_TOKENS: &[&str] = &["MAD", "UNKNOWN", "NAN", "INF"];

    let allowed_norm = allowed_agent_id.trim();

    for raw_word in text.split_whitespace() {
        let stripped = raw_word.trim_matches(|c: char| !c.is_ascii_alphanumeric() && c != '_' && c != '-');
        if stripped.is_empty() {
            continue;
        }
        if !allowed_norm.is_empty() && stripped == allowed_norm {
            continue;
        }

        // Reject SCREAMING_SNAKE_CASE or snake_case technical identifiers.
        if stripped.contains('_') {
            return false;
        }

        // Check exact uppercase acronyms like MAD.
        if FORBIDDEN_UPPER_TOKENS.contains(&stripped) {
            return false;
        }

        // Check individual alphanumeric sub-tokens split on hyphens/punctuation.
        for sub in stripped.split(|c: char| !c.is_ascii_alphanumeric()) {
            if sub.is_empty() {
                continue;
            }
            if FORBIDDEN_UPPER_TOKENS.contains(&sub) {
                return false;
            }
            let sub_lower = sub.to_ascii_lowercase();
            if FORBIDDEN_LOWER_TOKENS.contains(&sub_lower.as_str()) {
                return false;
            }
        }
    }

    // Reject stack-trace file:line signatures like `main.rs:42` or `agent.py:18`.
    for raw_word in text.split_whitespace() {
        if let Some((file_part, line_part)) = raw_word.rsplit_once(':') {
            let line_clean = line_part.trim_end_matches(|c: char| !c.is_ascii_alphanumeric());
            if !line_clean.is_empty()
                && line_clean.chars().all(|c| c.is_ascii_digit())
                && (file_part.ends_with(".rs")
                    || file_part.ends_with(".py")
                    || file_part.ends_with(".ts")
                    || file_part.ends_with(".js")
                    || file_part.ends_with(".go"))
            {
                return false;
            }
        }
    }

    true
}

fn value_as_u64(v: &Value) -> Option<u64> {
    match v {
        Value::Number(n) => n.as_u64().or_else(|| {
            n.as_f64()
                .filter(|f| f.is_finite() && *f >= 0.0)
                .map(|f| f.round() as u64)
        }),
        Value::String(s) => s.trim().parse::<u64>().ok(),
        _ => None,
    }
}

/// Where the number in a count finding came from, when it is not the run's own count.
fn count_note(finding: &fm_core::Finding) -> String {
    finding
        .evidence
        .get("count_basis")
        .and_then(|v| v.as_str())
        .map(|basis| format!(" FailureMode {basis}."))
        .unwrap_or_default()
}
