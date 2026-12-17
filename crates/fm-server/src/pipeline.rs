use fm_core::{
    AnalyzedRun, CriticVerdict, FailureCode, IntegrationSettings, IssueStatus, RunFeedback,
    Severity, SyncBundle, UnredactedRun, VerdictStatus,
};
use std::collections::HashMap;
use std::sync::{Arc, OnceLock};

use fm_report::{compute_issue_fingerprint, EscalationAlert, IssueContext, ReportEngine};
use serde_json::json;

use crate::error::ApiError;
use crate::inbox::{
    escalation_fingerprint, operator_reported_fingerprint_of, ESCALATION_NOTIFIED_ACTION,
    OPERATOR_REPORTED_TOOL,
};
use crate::linear::LinearEscalation;
use crate::state::{mask_problem_detail, AppState, ProblemKind, WebhookConfig};
use crate::webhook::{
    deliver_escalation_alert, record_channel_result, spawn_alert_delivery, ChannelDelivery,
    NotificationOutcome, CHANNEL_LINEAR, INLINE_ALERT_TIMEOUT,
};

const BASELINE_WINDOW_SAMPLES: u32 = 30;

/// The agent id every Claude Code session reports under until the user names their agent.
const SHARED_HOOK_AGENT_ID: &str = "claude-code";

/// Whether earlier runs under this run's agent id are the same job as this run.
///
/// The volume checks (far fewer results than usual, nothing where there is usually
/// something, stopped much earlier than usual) compare a run with the history of its agent
/// id. That only means something when the history is the same job run again. Claude Code
/// sessions that keep the default agent id are whatever the person happened to ask for:
/// one session lists forty issues, the next looks up one user. Their history is not a
/// baseline for each other, so it is not used. Naming the agent (the plugin's agent name
/// option, or `--agent-id`) says the sessions are one job, and the comparison applies.
fn history_is_like_with_like(run: &fm_core::RedactedRun) -> bool {
    let from_hook = run.attributes.get("capture.adapter").and_then(|v| v.as_str())
        == Some("claude_hook");
    !(from_hook && run.identity.agent_id == SHARED_HOOK_AGENT_ID)
}

/// Fills empty identity fields using server defaults so downstream authorization and
/// multi-tenant persistence always operate on populated identifiers.
pub fn normalize_run_identity(state: &AppState, run: &mut UnredactedRun) {
    if run.identity.department_id.trim().is_empty() {
        run.identity.department_id = state.default_department.clone();
    }
    if run.identity.user_id.trim().is_empty() {
        run.identity.user_id = state.default_user.clone();
    }
    if run.identity.host_id.trim().is_empty() {
        run.identity.host_id = state.host_id.clone();
    }
}

/// Runs [`analyze_and_store`] on its own task and waits for it.
///
/// A caller that gives up waiting (a client timeout while a model critic is still
/// answering) no longer cancels the check halfway: the run is still checked and saved,
/// and the caller only misses the answer.
pub async fn analyze_and_store_detached(
    state: &AppState,
    run: UnredactedRun,
) -> Result<AnalyzedRun, ApiError> {
    let state = state.clone();
    tokio::spawn(async move { analyze_and_store(&state, run).await })
        .await
        .map_err(|e| ApiError::Internal(format!("run check stopped unexpectedly: {e}")))?
}

/// Core ingest & analysis pipeline:
/// 1. Scrub `UnredactedRun` -> `RedactedRun` (compile-time security boundary).
/// 2. Lookup `MissionContract` strictly within the run's exact `department_id`.
/// 3. Fetch rolling baseline samples from persistence.
/// 4. Execute Tier-1 deterministic + statistical detection.
/// 5. Execute Tier-2 critic if escalated (fail-closed: critic failure yields a `Caveat`, never `Verified`).
/// 6. Generate dual-audience operator + engineering report.
/// 7. Persist `AnalyzedRun` immutably (rejects duplicate/cross-tenant ID reuse).
/// 8. Enqueue redacted `SyncBundle` into durable outbox when Local -> Hub sync is enabled.
/// 9. Record persistent issue fingerprint and spawn deduplicated outbound alerts when status != Healthy.
pub async fn analyze_and_store(
    state: &AppState,
    run: UnredactedRun,
) -> Result<AnalyzedRun, ApiError> {
    analyze_and_store_marked(state, run, false).await
}

/// The same steps for a sample run the server built itself ([`crate::sample_runs`]). This
/// is the only place a run gets the sample mark. No route that takes a run from outside
/// calls it, so nothing that arrives can be a sample, whatever its agent is called.
pub async fn analyze_and_store_sample(
    state: &AppState,
    run: UnredactedRun,
) -> Result<AnalyzedRun, ApiError> {
    analyze_and_store_marked(state, run, true).await
}

async fn analyze_and_store_marked(
    state: &AppState,
    mut run: UnredactedRun,
    sample: bool,
) -> Result<AnalyzedRun, ApiError> {
    normalize_run_identity(state, &mut run);

    // 1. Redact all secrets & PII before any storage, detection, critic, or report work.
    let mut redacted = state.redactor.scrub(run);
    if sample {
        redacted.mark_as_sample();
    }

    // Preserve edge pre-redaction counts reported by @failuremode/sdk so FleetSummary and
    // EngineeringReport accurately reflect secrets scrubbed before leaving the agent process.
    if let Some(edge_val) = redacted.attributes.get("failuremode.edge_redaction") {
        if let Ok(edge_summary) =
            serde_json::from_value::<fm_core::RedactionSummary>(edge_val.clone())
        {
            redacted.redaction_summary.merge(edge_summary);
        }
    }

    // A run from a sender with no size limit of its own is shortened here, so every stored
    // run is one that can be kept for later and synced to a hub. A run that was shortened,
    // here or by its sender, is listed with the system problems.
    if !sample {
        fm_redact::shorten_run_to_fit(&mut redacted, fm_core::RUN_SIZE_BUDGET_BYTES);
        if let Some(mark) = fm_core::ShortenedRun::of(&redacted.attributes) {
            let results = if mark.results_not_stored == 1 { "result" } else { "results" };
            state.report_problem(
                ProblemKind::RunShortened,
                &format!(
                    "Most recent: agent {}, {} {results} left out, {} of text.",
                    redacted.identity.agent_id,
                    mark.results_not_stored,
                    fm_core::plain_size(mark.bytes_not_stored)
                ),
            );
        }
    }

    // 2. Strictly department-scoped mission contract lookup (zero cross-tenant leakage).
    // A sample is judged on its own. A real agent that happens to share its name lends it
    // nothing: not its contract, not its history, not its quieting rules.
    let contract = if redacted.is_sample() {
        None
    } else {
        state
            .store
            .get_contract(
                &redacted.identity.department_id,
                &redacted.identity.agent_id,
            )
            .await?
    };

    // 3. Rolling historical baseline samples within the exact same department & agent.
    // The store keeps samples out of every real agent's history too.
    let baseline = if !redacted.is_sample() && history_is_like_with_like(&redacted) {
        state
            .store
            .get_baseline_samples(
                &redacted.identity.department_id,
                &redacted.identity.agent_id,
                BASELINE_WINDOW_SAMPLES,
            )
            .await?
    } else {
        Vec::new()
    };

    // 4. Tier-1 deterministic & statistical detection + ExpectedBehavior suppression auto-tuning.
    let mut tier1 = state
        .detector
        .analyze(&redacted, contract.as_ref(), &baseline);

    // A sample run is there to show a catch, so no quieting rule is ever applied to it.
    let suppressions = match state
        .store
        .list_suppression_rules(
            Some(&redacted.identity.department_id),
            Some(&redacted.identity.agent_id),
        )
        .await
    {
        Ok(_) if redacted.is_sample() => Vec::new(),
        Ok(rules) => rules,
        Err(err) => {
            // The run is still checked, but findings a person marked as expected may come back.
            tracing::warn!(error = %err, "Failed to load suppression rules; checking the run without them");
            state.report_problem(ProblemKind::Database, &err.to_string());
            Vec::new()
        }
    };

    if !suppressions.is_empty() && !tier1.findings.is_empty() {
        let before = tier1.findings.len();
        tier1.findings.retain(|finding| {
            // Never suppress Critical-severity findings automatically.
            if finding.severity == Severity::Critical {
                return true;
            }
            let suppressed = suppressions.iter().any(|rule| {
                if rule.failure_code != finding.code {
                    return false;
                }
                match &rule.tool_name {
                    None => true,
                    Some(t) => finding
                        .span_ids
                        .first()
                        .and_then(|sid| redacted.spans.iter().find(|s| &s.id == sid))
                        .map(|s| &s.name == t)
                        .unwrap_or(false),
                }
            });
            !suppressed
        });
        if tier1.findings.len() < before && tier1.findings.is_empty() {
            // Recalculate escalation only if Tier-1 findings were all suppressed and contract isn't Always/Sample.
            if let Some(c) = contract.as_ref() {
                let mut prefix = [0u8; 8];
                prefix.copy_from_slice(&redacted.id.as_bytes()[..8]);
                let roll = ((u64::from_be_bytes(prefix) >> 11) as f64) / ((1u64 << 53) as f64);
                tier1.should_escalate_to_critic = c.should_run_critic(false, roll);
            } else {
                tier1.should_escalate_to_critic = false;
            }
        }
    }

    // 5. Tier-2 cross-model or deterministic critic.
    // Fail-closed: if the critic was required (`should_escalate_to_critic`) and errored,
    // ingest succeeds so no trace is lost, but the verdict degrades to at least `Caveat`
    // rather than showing a false `Verified` badge.
    //
    // A second look attached in the dashboard takes the critic's place. It reads flagged
    // runs, or every run when it is set to, unless the agent's contract says never.
    let second_look = state.second_look().await;
    if let Some(look) = &second_look {
        let contract_allows = contract
            .as_ref()
            .map(|c| !matches!(c.critic_policy, fm_core::CriticPolicy::Never))
            .unwrap_or(true);
        if look.every_run && contract_allows {
            tier1.should_escalate_to_critic = true;
        }
    }
    let critic_worker = second_look
        .as_ref()
        .map(|look| look.worker.clone())
        .unwrap_or_else(|| state.critic.clone());
    let asked = critic_worker.evaluate_if_needed(&redacted, contract.as_ref(), &tier1);
    let answer = if second_look.is_some() {
        fm_critic::as_second_look(asked).await
    } else {
        asked.await
    };
    let critic = match answer {
        Ok(verdict_opt) => {
            if verdict_opt.is_some() {
                state.resolve_problem(ProblemKind::CriticCheck);
            }
            // The rules flagged the run and the model read it and found nothing hidden: the
            // two disagree, so the run goes to a person. It is never marked Verified here.
            if let (Some(look), Some(verdict)) = (&second_look, &verdict_opt) {
                if fm_critic::second_look_downgrade(&mut tier1, verdict, &look.label()) {
                    tracing::info!(
                        run_id = %redacted.id,
                        agent_id = %redacted.identity.agent_id,
                        "Second look disagreed with the rules; run sent to Needs review"
                    );
                }
            }
            verdict_opt
        }
        Err(err) => {
            let provider = critic_worker.primary().name();
            state.report_problem_with_next_step(
                ProblemKind::CriticCheck,
                &format!("{provider}: {err}"),
                err.next_step(),
            );
            tracing::warn!(
                run_id = %redacted.id,
                department_id = %redacted.identity.department_id,
                agent_id = %redacted.identity.agent_id,
                provider,
                error = %err,
                "Tier-2 critic evaluation failed; surfacing fail-closed Caveat verdict"
            );
            let failed = CriticVerdict {
                status: VerdictStatus::Caveat,
                failure_codes: vec![FailureCode::Unknown],
                confidence: 0.0,
                operator_summary: "An independent quality check could not be completed for this run, so the output was not fully verified."
                    .to_string(),
                engineering_diagnosis: format!(
                    "Tier-2 critic provider '{provider}' failed to complete ({err}), so the run is marked Needs review, not Verified."
                ),
                offending_span_ids: Vec::new(),
                provider: format!("{provider}:error"),
            };
            // The built-in rule check still counts when the model could not answer.
            match fm_critic::contract_rule_verdict(&redacted, contract.as_ref(), &tier1).await {
                Some(rules) => Some(fm_critic::combine_with_rule_check(failed, rules)),
                None => Some(failed),
            }
        }
    };

    // Mission rules the offline rule checker cannot judge are named on the run, so a
    // clean verdict never reads as "every mission rule was met". A model critic judges
    // the mission as a whole, so nothing is listed for it.
    let model_critic_judged = critic
        .as_ref()
        .map(|c| !c.provider.starts_with("deterministic_replay") && !c.provider.ends_with(":error"))
        .unwrap_or(false);
    if !model_critic_judged {
        let rules = fm_critic::offline_mission_rule_coverage(&redacted, contract.as_ref());
        let offline_ran = critic
            .as_ref()
            .map(|c| c.provider.starts_with("deterministic_replay"))
            .unwrap_or(false);
        // Every rule has one outcome on every run: broken, met or not checked.
        let (failed, met) = if offline_ran {
            (rules.failed.clone(), rules.met())
        } else {
            (Vec::new(), Vec::new())
        };
        let mut not_checked = rules.not_checked;
        let mut reasons = rules.reasons;
        if !offline_ran {
            // No check of the mission ran at all on this run.
            for rule in rules.checked {
                reasons.insert(rule.clone(), "the rule check did not run on this run".to_string());
                not_checked.push(rule);
            }
        }
        if let Some(coverage) = tier1.coverage.as_mut() {
            coverage.mission_rules_not_checked = not_checked;
            coverage.mission_rules_failed = failed;
            coverage.mission_rules_met = met;
            coverage.mission_rule_reasons = reasons;
            // What the rules were judged against, when it was read out of a text answer.
            coverage.answer_items_read = rules.items_read.filter(|_| offline_ran);
        }
    }

    // A limit on the number of results, judged on a number that is not a count of listed
    // items, says where the number came from, whether the limit was kept or broken.
    let limits_results = contract
        .as_ref()
        .is_some_and(|c| c.invariants.min_output_count.is_some() || c.invariants.max_output_count.is_some());
    if limits_results {
        let limit = fm_detect::contract_limit_count(&redacted, contract.as_ref());
        let stands_in = matches!(
            limit.source,
            fm_detect::LimitCountSource::StatedTotal | fm_detect::LimitCountSource::LastToolResult
        );
        if let (true, Some(coverage)) = (stands_in, tier1.coverage.as_mut()) {
            coverage.result_count_basis = limit.basis;
        }
    }

    // 6. Synthesize dual-audience report.
    let mut report =
        ReportEngine::generate(&redacted, contract.as_ref(), &tier1, critic.as_ref());
    if redacted.is_sample() {
        ReportEngine::label_as_sample(&mut report);
    }

    // 7. Persist redacted AnalyzedRun immutably (rejects duplicate/cross-tenant ID reuse).
    let analyzed = AnalyzedRun {
        run: redacted,
        tier1,
        critic,
        report,
    };
    state.store.save_analyzed_run(&analyzed).await?;

    // 8. Enqueue redacted bundle into durable outbox if Local -> Hub sync is configured.
    //    A sample run stays on this computer: the team's hub never sees it.
    if state.sync_config.is_some() && !analyzed.run.is_sample() {
        let bundle = SyncBundle {
            analyzed: analyzed.clone(),
            feedback: Vec::new(),
        };
        state.store.enqueue_sync_bundle(&bundle).await?;
    }

    // 9. Persist issue fingerprint & spawn deduplicated outbound alerts for non-healthy runs.
    record_issue_and_notify(state, &analyzed).await;

    Ok(analyzed)
}

/// Name of the span the engineering report points at, or `run_level` when there is none.
fn offending_tool_name(analyzed: &AnalyzedRun) -> String {
    analyzed
        .report
        .engineering
        .span_ids
        .first()
        .and_then(|sid| analyzed.run.spans.iter().find(|s| &s.id == sid))
        .map(|s| s.name.clone())
        .filter(|n| !n.trim().is_empty())
        .unwrap_or_else(|| "run_level".to_string())
}

/// Gives the first "Send to Engineering" note on a run an issue an engineer can work and close.
///
/// A run FailureMode marked healthy has no issue, so the note opens (or adds one occurrence to)
/// the agent's operator-reported issue. A run whose issue was already resolved reopens it: a
/// person is saying the problem is still there. Call this once per run, not once per note.
///
/// Fail-open like [`record_issue_and_notify`]: errors are never returned. They are logged and
/// reported as a problem, because a note with no issue does not show in the Inbox.
pub async fn record_operator_escalation(state: &AppState, analyzed: &AnalyzedRun) {
    let outcome = match compute_issue_fingerprint(&analyzed.run, &analyzed.report) {
        None => {
            let fingerprint = operator_reported_fingerprint_of(analyzed);
            state
                .store
                .record_issue(&fingerprint, OPERATOR_REPORTED_TOOL, analyzed)
                .await
                .map(|_| ())
        }
        Some(fingerprint) => match state.store.get_issue(&fingerprint).await {
            Ok(Some(issue)) if issue.status == IssueStatus::Resolved => state
                .store
                .update_issue_status(&fingerprint, IssueStatus::Open, None, None)
                .await
                .map(|_| ()),
            Ok(Some(_)) => Ok(()),
            // The run carries failure codes but was never tracked (for example every finding
            // was suppressed), so the note would otherwise have no issue to appear under.
            Ok(None) => state
                .store
                .record_issue(&fingerprint, &offending_tool_name(analyzed), analyzed)
                .await
                .map(|_| ()),
            Err(err) => Err(err),
        },
    };

    match outcome {
        Ok(()) => state.resolve_problem(ProblemKind::IssueRecord),
        Err(err) => {
            tracing::warn!(error = %err, "Failed to record an issue for an operator escalation");
            state.report_problem(ProblemKind::IssueRecord, &err.to_string());
        }
    }
}

/// Tells Engineering that a person sent this run to them, and says what happened.
///
/// The alert goes to the engineering Slack channel, the combined Slack webhook and the
/// generic webhook, whichever are configured on this server, and to Linear when automatic
/// issue creation is switched on and the issue has no ticket yet. Every channel is tried at once
/// and gives up after [`INLINE_ALERT_TIMEOUT`], so the person who clicked is not kept waiting.
///
/// The outcome is written to the audit log, where the Inbox reads it back, and returned so
/// the caller can tell the person the truth. Call this once per run, with the first note.
pub async fn notify_operator_escalation(
    state: &AppState,
    analyzed: &AnalyzedRun,
    feedback: &RunFeedback,
) -> NotificationOutcome {
    let (config, saved) = state.effective_alert_config().await;
    let fingerprint = escalation_fingerprint(analyzed);
    let sent_by = Some(feedback.actor.trim()).filter(|a| !a.is_empty());
    let alert = EscalationAlert {
        fingerprint: &fingerprint,
        note: feedback.note.as_deref(),
        sent_by,
        sent_at: feedback.created_at,
    };

    let (mut channels, linear) = tokio::join!(
        deliver_escalation_alert(
            &config,
            analyzed,
            &alert,
            Some(&saved.slack_template),
            INLINE_ALERT_TIMEOUT,
        ),
        create_linear_issue_for_escalation(state, &config, &saved, analyzed, &fingerprint, feedback),
    );
    channels.extend(linear);

    let mut outcome = NotificationOutcome::from_channels(channels);
    outcome.queued_for_hub = state.sync_config.is_some();

    let _ = state
        .audit_event(
            "system:alerts",
            Some(&analyzed.run.identity.department_id),
            ESCALATION_NOTIFIED_ACTION,
            "run",
            &analyzed.run.id.to_string(),
            json!({
                "fingerprint": fingerprint,
                "agent_id": analyzed.run.identity.agent_id,
                "sent_by": feedback.actor,
                "note_created_at": feedback.created_at,
                "notification": outcome,
            }),
        )
        .await;

    outcome
}

/// The audit action written whenever FailureMode creates a Linear ticket for an issue, by
/// hand from the dashboard, automatically for a new issue, or for a run a person sent to
/// Engineering. Issues do not store a ticket id, so this record is how FailureMode knows a
/// fingerprint already has one.
pub const LINEAR_TICKET_CREATED_ACTION: &str = "issue.linear_created";

/// How many of the newest ticket records are searched for a fingerprint.
const LINEAR_TICKET_LOOKBACK: u32 = 1000;

/// Whether Linear is set up to have tickets created without a person asking: the switch is
/// on, and an API key and a team are saved.
fn linear_auto_create_enabled(saved: &IntegrationSettings) -> bool {
    saved.linear_auto_create && saved.linear_api_key.is_some() && saved.linear_team_id.is_some()
}

/// Whether a new or regressed issue gets a Linear ticket on its own: automatic creation is
/// set up and FailureMode marked the run a silent failure.
fn linear_auto_create_applies(saved: &IntegrationSettings, analyzed: &AnalyzedRun) -> bool {
    linear_auto_create_enabled(saved) && analyzed.report.status == VerdictStatus::SilentFailure
}

/// One ticket at a time per fingerprint. A new issue creates its ticket in the background;
/// a person who sends the same run to Engineering a moment later waits here until that
/// ticket is recorded, instead of creating a second one.
struct TicketTurn {
    fingerprint: String,
    _guard: tokio::sync::OwnedMutexGuard<()>,
}

type TicketTurns = std::sync::Mutex<HashMap<String, Arc<tokio::sync::Mutex<()>>>>;

fn ticket_turns() -> &'static TicketTurns {
    static TURNS: OnceLock<TicketTurns> = OnceLock::new();
    TURNS.get_or_init(Default::default)
}

impl TicketTurn {
    fn turn_for(fingerprint: &str) -> Arc<tokio::sync::Mutex<()>> {
        let mut turns = ticket_turns().lock().unwrap_or_else(|p| p.into_inner());
        Arc::clone(turns.entry(fingerprint.to_string()).or_default())
    }

    /// Waits for the turn.
    async fn take(fingerprint: &str) -> Self {
        Self {
            fingerprint: fingerprint.to_string(),
            _guard: Self::turn_for(fingerprint).lock_owned().await,
        }
    }

    /// Takes the turn only when nobody holds it, without waiting.
    fn take_if_free(fingerprint: &str) -> Option<Self> {
        let guard = Self::turn_for(fingerprint).try_lock_owned().ok()?;
        Some(Self {
            fingerprint: fingerprint.to_string(),
            _guard: guard,
        })
    }
}

impl Drop for TicketTurn {
    fn drop(&mut self) {
        let mut turns = ticket_turns().lock().unwrap_or_else(|p| p.into_inner());
        // The map and this guard hold the only two references when nobody else is waiting.
        if turns
            .get(&self.fingerprint)
            .is_some_and(|turn| Arc::strong_count(turn) <= 2)
        {
            turns.remove(&self.fingerprint);
        }
    }
}

/// The Linear ticket FailureMode already created for this fingerprint, if it recorded one.
/// The value is the ticket's name in Linear (`ENG-123`), which may be empty.
async fn recorded_linear_ticket(
    state: &AppState,
    fingerprint: &str,
) -> Result<Option<String>, fm_store::StoreError> {
    let events = state
        .store
        .list_audit_events_by_action(LINEAR_TICKET_CREATED_ACTION, None, LINEAR_TICKET_LOOKBACK)
        .await?;
    Ok(events
        .into_iter()
        .find(|event| event.resource_type == "issue" && event.resource_id == fingerprint)
        .map(|event| {
            event
                .details
                .get("linear_identifier")
                .and_then(|v| v.as_str())
                .unwrap_or_default()
                .to_string()
        }))
}

/// Writes down that a Linear ticket now exists for this fingerprint.
async fn record_linear_ticket(
    state: &AppState,
    department_id: &str,
    fingerprint: &str,
    created: &crate::linear::LinearCreatedIssue,
    created_for: &str,
    run_id: uuid::Uuid,
) {
    let _ = state
        .audit_event(
            "system:linear",
            Some(department_id),
            LINEAR_TICKET_CREATED_ACTION,
            "issue",
            fingerprint,
            json!({
                "linear_id": created.id,
                "linear_identifier": created.identifier,
                "linear_url": created.url,
                "created_for": created_for,
                "run_id": run_id,
            }),
        )
        .await;
}

/// What happened when a person's escalation reached the Linear step.
enum EscalationTicket {
    Created(crate::linear::LinearCreatedIssue),
    /// A ticket was already recorded for this fingerprint. Holds its name, when known.
    AlreadyThere(String),
}

/// Creates a Linear ticket for a run a person sent to Engineering, unless the issue already
/// has one. Any run can get a ticket this way, including one FailureMode marked healthy: a
/// person said it is wrong, and that issue never had a ticket of its own.
async fn create_linear_issue_for_escalation(
    state: &AppState,
    config: &WebhookConfig,
    saved: &IntegrationSettings,
    analyzed: &AnalyzedRun,
    fingerprint: &str,
    feedback: &RunFeedback,
) -> Option<ChannelDelivery> {
    if !linear_auto_create_enabled(saved) {
        return None;
    }

    let attempt = async {
        let _turn = TicketTurn::take(fingerprint).await;
        if let Some(identifier) = recorded_linear_ticket(state, fingerprint)
            .await
            .map_err(|err| format!("could not check for an existing ticket: {err}"))?
        {
            return Ok(EscalationTicket::AlreadyThere(identifier));
        }

        let tracked = state
            .store
            .get_issue(fingerprint)
            .await
            .map_err(|err| format!("could not read the issue: {err}"))?
            .ok_or_else(|| "the issue is not in the Inbox yet".to_string())?;
        let created = crate::linear::create_linear_escalation_issue(
            &config.http_client,
            saved.linear_api_key.as_deref().unwrap_or_default(),
            saved.linear_team_id.as_deref().unwrap_or_default(),
            saved.linear_project_id.as_deref(),
            &tracked,
            LinearEscalation {
                note: feedback.note.as_deref(),
                sent_by: Some(feedback.actor.as_str()),
            },
            config.dashboard_url.as_deref(),
            config.linear_endpoint.as_deref(),
        )
        .await
        .map_err(|err| format!("{err:#}"))?;
        record_linear_ticket(
            state,
            &analyzed.run.identity.department_id,
            fingerprint,
            &created,
            "escalation",
            analyzed.run.id,
        )
        .await;
        Ok::<_, String>(EscalationTicket::Created(created))
    };

    let (delivered, detail) = match tokio::time::timeout(INLINE_ALERT_TIMEOUT, attempt).await {
        Ok(Ok(EscalationTicket::Created(created))) if created.identifier.is_empty() => {
            (true, "Created".to_string())
        }
        Ok(Ok(EscalationTicket::Created(created))) => {
            (true, format!("Created {}", created.identifier))
        }
        // Not a failure and not "nobody was told": Engineering already has the ticket.
        Ok(Ok(EscalationTicket::AlreadyThere(identifier))) if identifier.is_empty() => {
            return Some(ChannelDelivery {
                channel: CHANNEL_LINEAR.to_string(),
                delivered: true,
                detail: "Already has a ticket".to_string(),
            });
        }
        Ok(Ok(EscalationTicket::AlreadyThere(identifier))) => {
            return Some(ChannelDelivery {
                channel: CHANNEL_LINEAR.to_string(),
                delivered: true,
                detail: format!("Already has a ticket ({identifier})"),
            });
        }
        Ok(Err(err)) => {
            tracing::warn!(error = %err, "Linear issue for an operator escalation failed");
            (false, mask_problem_detail(&state.redactor.scrub_str(&err).0))
        }
        Err(_) => (
            false,
            format!("No answer within {} seconds", INLINE_ALERT_TIMEOUT.as_secs()),
        ),
    };

    record_channel_result(state.problems(), CHANNEL_LINEAR, delivered, &detail);
    Some(ChannelDelivery {
        channel: CHANNEL_LINEAR.to_string(),
        delivered,
        detail,
    })
}

/// On how many machines an issue has been seen so far. Zero when it is not tracked yet.
async fn machines_with_issue(state: &AppState, fingerprint: &str) -> usize {
    match state.store.get_issue(fingerprint).await {
        Ok(Some(issue)) => issue.affected_hosts.len(),
        _ => 0,
    }
}

/// Persists a non-healthy run against `tracked_issues` and dispatches deduplicated alerts
/// only when an issue is new or escalates in severity.
pub async fn record_issue_and_notify(state: &AppState, analyzed: &AnalyzedRun) {
    if analyzed.report.status == VerdictStatus::Healthy {
        return;
    }

    let Some(fingerprint) = compute_issue_fingerprint(&analyzed.run, &analyzed.report) else {
        return;
    };

    let offending_tool = offending_tool_name(analyzed);

    // A Needs review run is a question, not a finding. It is always kept in the Inbox, and
    // it raises an alert only on a hub, once, when the same issue reaches a second machine.
    let review_only = analyzed.report.status == VerdictStatus::Caveat;
    let machines_before = if review_only {
        machines_with_issue(state, &fingerprint).await
    } else {
        0
    };

    let (issue_ctx, regressed) = match state
        .store
        .record_issue(&fingerprint, &offending_tool, analyzed)
        .await
    {
        Ok(outcome) => {
            state.resolve_problem(ProblemKind::IssueRecord);
            (
                Some(IssueContext {
                    fingerprint: outcome.fingerprint,
                    occurrence_count: outcome.occurrence_count,
                    is_new: outcome.is_new,
                    escalated: outcome.escalated || outcome.regressed,
                }),
                outcome.regressed,
            )
        }
        Err(err) => {
            tracing::warn!(error = %err, "Failed to record persistent issue fingerprint");
            state.report_problem(ProblemKind::IssueRecord, &err.to_string());
            (None, false)
        }
    };

    // A sample run is shown in the dashboard and the Inbox like any other, and that is all:
    // it never raises an alert and never opens a ticket.
    if analyzed.run.is_sample() {
        return;
    }

    let should_notify = if review_only {
        state.mode == crate::state::ServerMode::Server
            && machines_before < 2
            && machines_with_issue(state, &fingerprint).await >= 2
    } else {
        issue_ctx
            .as_ref()
            .map(|ctx| ctx.is_new || ctx.escalated || regressed)
            .unwrap_or(true)
    };

    if should_notify {
        let (effective_wh, saved) = state.effective_alert_config().await;
        if effective_wh.is_configured() {
            spawn_alert_delivery(
                effective_wh.clone(),
                analyzed.clone(),
                issue_ctx.clone(),
                Some(saved.slack_template.clone()),
            );
        }

        // Optional Linear auto-create on new/regressed SilentFailure issues when enabled in Settings.
        if linear_auto_create_applies(&saved, analyzed) {
            match state.store.get_issue(&fingerprint).await {
                Ok(Some(tracked)) => {
                    let api_key = saved.linear_api_key.unwrap_or_default();
                    let team_id = saved.linear_team_id.unwrap_or_default();
                    let project_id = saved.linear_project_id;
                    let dash_url = effective_wh.dashboard_url;
                    let endpoint = effective_wh.linear_endpoint;
                    let client = effective_wh.http_client;
                    let state = state.clone();
                    let department_id = analyzed.run.identity.department_id.clone();
                    let run_id = analyzed.run.id;
                    // Taken before the task starts, so a person who sends this same run to
                    // Engineering straight away waits for this ticket instead of making another.
                    // Ingest never waits here: when someone else is creating a ticket for this
                    // issue at this moment, the waiting happens in the background.
                    let turn = TicketTurn::take_if_free(&tracked.fingerprint);
                    tokio::spawn(async move {
                        let _turn = match turn {
                            Some(turn) => turn,
                            None => {
                                let turn = TicketTurn::take(&tracked.fingerprint).await;
                                // Whoever went first has just made the ticket for this issue.
                                if let Ok(Some(_)) =
                                    recorded_linear_ticket(&state, &tracked.fingerprint).await
                                {
                                    return;
                                }
                                turn
                            }
                        };
                        match crate::linear::create_linear_issue(
                            &client,
                            &api_key,
                            &team_id,
                            project_id.as_deref(),
                            &tracked,
                            dash_url.as_deref(),
                            endpoint.as_deref(),
                        )
                        .await
                        {
                            Ok(created) => {
                                state.resolve_problem(ProblemKind::LinearAutoCreate);
                                record_linear_ticket(
                                    &state,
                                    &department_id,
                                    &tracked.fingerprint,
                                    &created,
                                    "new_issue",
                                    run_id,
                                )
                                .await;
                            }
                            Err(err) => {
                                tracing::warn!(error = %err, "Linear auto-create failed (fail-open)");
                                state.report_problem(
                                    ProblemKind::LinearAutoCreate,
                                    &format!("{err:#}"),
                                );
                            }
                        }
                    });
                }
                Ok(None) => {}
                Err(err) => {
                    tracing::warn!(error = %err, "Failed to read the issue for Linear auto-create");
                    state.report_problem(ProblemKind::Database, &err.to_string());
                }
            }
        }
    } else if let Some(ctx) = issue_ctx {
        let _ = state
            .audit_event(
                "system:deduplicator",
                Some(&analyzed.run.identity.department_id),
                "alert.deduplicated",
                "issue",
                &ctx.fingerprint,
                json!({
                    "run_id": analyzed.run.id,
                    "agent_id": analyzed.run.identity.agent_id,
                    "occurrence_count": ctx.occurrence_count,
                }),
            )
            .await;
    }
}
