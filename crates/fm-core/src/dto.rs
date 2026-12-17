use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::{
    AnalyzedRun, DeploymentMode, FailureCode, RoleScope, RunCoverage, RunFeedback, RunIdentity,
    RunStatus, Severity, VerdictStatus,
};

/// Historical scalar metrics for an agent run, used by Tier-1 rolling baseline drift detection.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BaselineSample {
    pub output_item_count: Option<u64>,
    pub tool_call_count: u64,
    pub duration_ms: i64,
    pub token_count: Option<u64>,
}

/// A single redacted run + analysis bundle queued for Local -> Hub sync.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SyncBundle {
    pub analyzed: AnalyzedRun,
    #[serde(default)]
    pub feedback: Vec<RunFeedback>,
}

/// Batch payload pushed from a Local companion node to a central Hub (`POST /v1/sync/batch`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SyncBatch {
    pub source_host_id: String,
    pub source_user_id: String,
    pub department_id: String,
    pub bundles: Vec<SyncBundle>,
}

/// Durable local outbox item awaiting store-and-forward delivery to a Hub.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct OutboxItem {
    pub id: Uuid,
    pub run_id: Uuid,
    pub payload_json: String,
    pub attempts: u32,
    pub last_error: Option<String>,
    pub created_at: DateTime<Utc>,
    pub synced_at: Option<DateTime<Utc>>,
}

/// Append-only SHA-256 hash-chained audit event.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AuditEvent {
    pub id: Uuid,
    pub seq: i64,
    pub timestamp: DateTime<Utc>,
    pub actor: String,
    pub department_id: Option<String>,
    pub action: String,
    pub resource_type: String,
    pub resource_id: String,
    pub details: serde_json::Value,
    pub prev_hash: String,
    pub hash: String,
}

/// Stored API key metadata (only SHA-256 hash of key is persisted).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ApiKeyRecord {
    pub id: Uuid,
    pub name: String,
    pub key_hash: String,
    pub department_id: Option<String>,
    pub scopes: Vec<RoleScope>,
    pub created_at: DateTime<Utc>,
    pub revoked_at: Option<DateTime<Utc>>,
}

/// Filter parameters for listing runs with tenant/department scoping.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RunFilter {
    pub department_id: Option<String>,
    pub user_id: Option<String>,
    pub agent_id: Option<String>,
    pub host_id: Option<String>,
    pub deployment_mode: Option<DeploymentMode>,
    pub status: Option<VerdictStatus>,
    pub limit: Option<u32>,
    pub offset: Option<u32>,
}

/// Lightweight summary row returned by `GET /v1/runs`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RunSummary {
    pub run_id: Uuid,
    pub identity: RunIdentity,
    pub started_at: DateTime<Utc>,
    pub ended_at: DateTime<Utc>,
    pub duration_ms: i64,
    pub run_status: RunStatus,
    pub verdict_status: VerdictStatus,
    pub badge: String,
    pub operator_what_happened: String,
    pub failure_codes: Vec<FailureCode>,
    pub severity: Severity,
    pub confidence: f64,
    pub output_item_count: Option<u64>,
    pub secrets_scrubbed: u32,
    pub has_critic: bool,
    pub feedback_count: u32,
    /// How much of the run was checked. Absent on runs recorded before this was counted.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub coverage: Option<RunCoverage>,
    /// True for a sample run the server made itself. Never true for a run that arrived
    /// from outside, whatever its agent is called.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub sample: bool,
}

/// Per-agent breakdown included in `FleetSummary`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AgentFleetSummary {
    pub agent_id: String,
    pub department_id: String,
    /// True for the row that counts the server's own sample runs. A real agent with the
    /// same name has a row of its own, without this.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub sample: bool,
    pub deployment_modes: Vec<DeploymentMode>,
    pub hosts: Vec<String>,
    pub total_runs: u64,
    /// Every run with a clean verdict: `verified_runs` plus `nothing_to_check_runs`.
    pub healthy_runs: u64,
    /// Clean runs where at least one outside tool result was checked, and clean runs
    /// recorded before FailureMode counted what it checked.
    #[serde(default)]
    pub verified_runs: u64,
    /// Clean runs where there was no outside tool result to check.
    #[serde(default)]
    pub nothing_to_check_runs: u64,
    pub caveat_runs: u64,
    pub silent_failure_runs: u64,
    pub secrets_scrubbed: u64,
    pub avg_output_count: Option<f64>,
    pub last_seen_at: DateTime<Utc>,
}

/// Failure code counter entry in `FleetSummary`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FailureCodeCount {
    pub code: FailureCode,
    pub count: u64,
}

/// Fleet-wide overview returned by `GET /v1/fleet/summary`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FleetSummary {
    pub total_runs: u64,
    /// Every run with a clean verdict: `verified_runs` plus `nothing_to_check_runs`.
    pub healthy_runs: u64,
    /// Clean runs where at least one outside tool result was checked, and clean runs
    /// recorded before FailureMode counted what it checked.
    #[serde(default)]
    pub verified_runs: u64,
    /// Clean runs where there was no outside tool result to check.
    #[serde(default)]
    pub nothing_to_check_runs: u64,
    pub caveat_runs: u64,
    pub silent_failure_runs: u64,
    pub total_secrets_scrubbed: u64,
    pub unique_agents: u64,
    pub unique_hosts: u64,
    pub local_runs: u64,
    pub cloud_runs: u64,
    pub hub_synced_runs: u64,
    pub top_failure_codes: Vec<FailureCodeCount>,
    pub agents: Vec<AgentFleetSummary>,
}

/// Lifecycle state of a tracked recurring silent-failure issue.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum IssueStatus {
    #[default]
    Open,
    Resolved,
    Ignored,
}

impl IssueStatus {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Open => "open",
            Self::Resolved => "resolved",
            Self::Ignored => "ignored",
        }
    }
}

/// Deduplicated recurring silent-failure issue persisted across runs and restarts.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TrackedIssue {
    pub fingerprint: String,
    pub department_id: String,
    pub agent_id: String,
    pub primary_failure_code: Option<FailureCode>,
    pub offending_tool: String,
    pub occurrence_count: u64,
    pub highest_severity: Severity,
    pub latest_status: VerdictStatus,
    #[serde(default)]
    pub status: IssueStatus,
    #[serde(default)]
    pub resolution_note: Option<String>,
    #[serde(default)]
    pub resolved_at: Option<DateTime<Utc>>,
    #[serde(default)]
    pub triage_classification: Option<TriageClassification>,
    #[serde(default)]
    pub triage_note: Option<String>,
    #[serde(default)]
    pub draft_pr_url: Option<String>,
    pub first_seen: DateTime<Utc>,
    pub last_seen: DateTime<Utc>,
    pub affected_users: Vec<String>,
    pub affected_hosts: Vec<String>,
    pub latest_run_id: Uuid,
    pub operator_summary: String,
}

/// One "Send to Engineering" note, joined with the identity and verdict of the run it was left on.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EscalationRecord {
    pub run_id: Uuid,
    #[serde(default)]
    pub note: Option<String>,
    pub actor: String,
    pub created_at: DateTime<Utc>,
    pub department_id: String,
    pub agent_id: String,
    pub user_id: String,
    pub verdict_status: VerdictStatus,
}

/// Result of recording a non-healthy run against the persistent issue deduplicator.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct IssueRecordOutcome {
    pub fingerprint: String,
    pub occurrence_count: u64,
    pub is_new: bool,
    pub escalated: bool,
    #[serde(default)]
    pub regressed: bool,
}

/// Scoped suppression rule automatically created via `FeedbackKind::ExpectedBehavior`
/// (or manually configured) to quiet known-expected non-critical alerts.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SuppressionRule {
    pub id: Uuid,
    pub department_id: String,
    pub agent_id: String,
    pub failure_code: FailureCode,
    #[serde(default)]
    pub tool_name: Option<String>,
    pub reason: String,
    pub created_by: String,
    pub created_at: DateTime<Utc>,
}

/// Redacted CI regression replay fixture exported from a confirmed silent failure.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ReplayFixture {
    pub version: u32,
    pub name: String,
    pub exported_at: DateTime<Utc>,
    pub source_run_id: Uuid,
    pub expected_verdict: VerdictStatus,
    pub expected_failure_codes: Vec<FailureCode>,
    pub run: crate::RedactedRun,
    #[serde(default)]
    pub contract: Option<crate::MissionContract>,
    #[serde(default)]
    pub baseline_samples: Vec<BaselineSample>,
    /// Set on export when a replay of this file cannot check a failure it records, in plain
    /// words. Replay works this out again from the file itself; this is for the person.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub replay_note: Option<String>,
}

/// Proposed tightened `MissionContract` derived from a confirmed failure and historical baselines.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ContractProposal {
    pub agent_id: String,
    pub department: String,
    pub proposed_contract: crate::MissionContract,
    pub rationale: Vec<String>,
}

/// Autonomous L1 triage classification for routing silent-failure remediation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TriageClassification {
    /// Fleet-wide or external vendor outage (e.g., multiple agents hitting 429/504); suppress eng page.
    UpstreamOutage,
    /// Local prompt, SKILL.md, or agent instruction omission; propose an instruction patch.
    InstructionDrift,
    /// Deterministic bug in agent code or MCP server; eligible for a verified Draft PR.
    CodeRegression,
    /// Ambiguous or critical anomaly requiring human engineering investigation.
    NeedsInvestigation,
}

impl TriageClassification {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::UpstreamOutage => "upstream_outage",
            Self::InstructionDrift => "instruction_drift",
            Self::CodeRegression => "code_regression",
            Self::NeedsInvestigation => "needs_investigation",
        }
    }
}

/// Customizable formatting options for Slack Block Kit alerts.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct SlackTemplateConfig {
    /// Optional custom prefix prepended to Slack alert headers (e.g. "[Prod Fleet]").
    pub header_prefix: String,
    /// Include the plain-English Business Impact section in Operator Slack cards.
    pub show_impact: bool,
    /// Include the recommended Next Step section in Operator Slack cards.
    pub show_next_step: bool,
    /// Include interactive feedback buttons in Operator Slack cards.
    pub show_action_buttons: bool,
    /// Optional custom footer note appended to Slack alerts.
    pub custom_footer: String,
}

impl Default for SlackTemplateConfig {
    fn default() -> Self {
        Self {
            header_prefix: String::new(),
            show_impact: true,
            show_next_step: true,
            show_action_buttons: true,
            custom_footer: String::new(),
        }
    }
}

/// Persistent workspace integration settings (Slack, Linear, and optional quiet desktop alerts).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct IntegrationSettings {
    pub slack_webhook_url: Option<String>,
    pub slack_operator_webhook_url: Option<String>,
    pub slack_engineering_webhook_url: Option<String>,
    pub slack_signing_secret: Option<String>,
    pub slack_template: SlackTemplateConfig,
    pub dashboard_url: Option<String>,
    pub linear_api_key: Option<String>,
    pub linear_team_id: Option<String>,
    pub linear_project_id: Option<String>,
    pub linear_auto_create: bool,
    /// Quiet desktop/browser notifications on SilentFailure (strictly OFF by default).
    pub desktop_notifications_enabled: bool,
    /// Whether clicking a desktop notification opens the run it is about. Off until a
    /// person switches it on in Settings.
    #[serde(default)]
    pub notification_click_opens_run: bool,
    /// Admin-taught scrub rules. The example used to create a rule is not stored.
    #[serde(default)]
    pub scrub_rules: Vec<ScrubRule>,
    /// A model of the owner's choosing that reads flagged runs. Off until it is switched on.
    #[serde(default)]
    pub second_look: SecondLookSettings,
}

/// The second look: a model, attached with the owner's own key, that reads a run the rules
/// flagged. It can move a Silent failure down to Needs review. It can never mark a run
/// Verified.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct SecondLookSettings {
    pub enabled: bool,
    /// `anthropic`, `openai` or `gemini`.
    pub provider: Option<String>,
    pub model: Option<String>,
    /// Another address for the provider, such as a local or private endpoint.
    pub url: Option<String>,
    pub api_key: Option<String>,
    /// Read every run, not only the flagged ones.
    pub every_run: bool,
}

impl SecondLookSettings {
    /// Switched on and complete enough to ask a model.
    pub fn is_ready(&self) -> bool {
        let has = |opt: &Option<String>| opt.as_deref().map(str::trim).is_some_and(|s| !s.is_empty());
        if !self.enabled || !has(&self.provider) {
            return false;
        }
        // An OpenAI-compatible endpoint at another address may need no key.
        has(&self.api_key) || (self.provider.as_deref() == Some("openai") && has(&self.url))
    }
}

/// A company-specific scrub rule derived from a field name, a fake secret, or a phrase.
///
/// `pattern` stays on the server. Dashboard responses use [`ScrubRule::to_public`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ScrubRule {
    pub id: String,
    pub label: String,
    /// `field_name`, `prefix`, `phrase`, or `url`.
    pub kind: String,
    pub pattern: String,
    pub placeholder: String,
    pub summary: String,
}

/// Scrub rule as shown in the admin dashboard. The compiled pattern is omitted.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PublicScrubRule {
    pub id: String,
    pub label: String,
    pub kind: String,
    pub summary: String,
    pub placeholder: String,
}

impl ScrubRule {
    pub fn to_public(&self) -> PublicScrubRule {
        PublicScrubRule {
            id: self.id.clone(),
            label: self.label.clone(),
            kind: self.kind.clone(),
            summary: self.summary.clone(),
            placeholder: self.placeholder.clone(),
        }
    }
}

/// Masked view of [`IntegrationSettings`] returned by `GET /v1/settings` so raw secrets
/// are never echoed back to browser clients once saved.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PublicIntegrationSettings {
    pub slack_webhook_configured: bool,
    pub slack_operator_webhook_configured: bool,
    pub slack_engineering_webhook_configured: bool,
    pub slack_signing_secret_configured: bool,
    pub slack_template: SlackTemplateConfig,
    pub dashboard_url: Option<String>,
    pub linear_api_key_configured: bool,
    pub linear_team_id: Option<String>,
    pub linear_project_id: Option<String>,
    pub linear_auto_create: bool,
    pub desktop_notifications_enabled: bool,
    #[serde(default)]
    pub notification_click_opens_run: bool,
    /// True when a generic alert webhook was given when the server was started. That one is
    /// not a saved setting, so the server fills this in when it answers.
    #[serde(default)]
    pub webhook_configured: bool,
    #[serde(default)]
    pub second_look_enabled: bool,
    #[serde(default)]
    pub second_look_provider: Option<String>,
    #[serde(default)]
    pub second_look_model: Option<String>,
    #[serde(default)]
    pub second_look_url: Option<String>,
    #[serde(default)]
    pub second_look_key_configured: bool,
    #[serde(default)]
    pub second_look_every_run: bool,
    /// True when a model was given when the server was started. That one stays in charge,
    /// so the switch in the dashboard is shown but cannot be changed. Filled in by the server.
    #[serde(default)]
    pub second_look_set_at_start: bool,
}

impl IntegrationSettings {
    pub fn to_public(&self) -> PublicIntegrationSettings {
        let has = |opt: &Option<String>| opt.as_deref().map(str::trim).is_some_and(|s| !s.is_empty());
        PublicIntegrationSettings {
            slack_webhook_configured: has(&self.slack_webhook_url),
            slack_operator_webhook_configured: has(&self.slack_operator_webhook_url),
            slack_engineering_webhook_configured: has(&self.slack_engineering_webhook_url),
            slack_signing_secret_configured: has(&self.slack_signing_secret),
            slack_template: self.slack_template.clone(),
            dashboard_url: self.dashboard_url.clone(),
            linear_api_key_configured: has(&self.linear_api_key),
            linear_team_id: self.linear_team_id.clone(),
            linear_project_id: self.linear_project_id.clone(),
            linear_auto_create: self.linear_auto_create,
            desktop_notifications_enabled: self.desktop_notifications_enabled,
            notification_click_opens_run: self.notification_click_opens_run,
            webhook_configured: false,
            second_look_enabled: self.second_look.enabled,
            second_look_provider: self.second_look.provider.clone(),
            second_look_model: self.second_look.model.clone(),
            second_look_url: self.second_look.url.clone(),
            second_look_key_configured: has(&self.second_look.api_key),
            second_look_every_run: self.second_look.every_run,
            second_look_set_at_start: false,
        }
    }
}

/// Structured L1 triage plan computed from redacted fleet evidence and `MissionContract` metadata.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TriageRecommendation {
    pub fingerprint: String,
    pub classification: TriageClassification,
    pub suppress_engineering_page: bool,
    pub correlated_agent_count: usize,
    pub agent_type: crate::AgentType,
    pub target_repo: Option<String>,
    pub owner_team: Option<String>,
    pub can_open_draft_pr: bool,
    pub active_draft_pr_url: Option<String>,
    pub summary: String,
    pub suggested_instruction_patch: Option<String>,
    pub remediation_steps: Vec<String>,
}

/// Snapshot of SQLite storage consumption and WAL health.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StorageStats {
    pub db_size_bytes: u64,
    pub run_count: u64,
    pub pending_outbox_count: u64,
    pub audit_event_count: u64,
    pub journal_mode: String,
}

/// Summary returned by a retention/disk-cap pruning sweep.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PruneReport {
    pub runs_pruned_by_age: u64,
    pub runs_pruned_by_size: u64,
    pub synced_outbox_pruned: u64,
    pub db_size_bytes_after: u64,
}

/// What `Store::delete_sample_runs` took out.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SampleRunsRemoved {
    pub runs: u64,
    pub issues: u64,
}

/// Metrics snapshot for the fail-open bounded background ingestion queue.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct IngestQueueStats {
    pub capacity: usize,
    pub queue_depth: usize,
    pub enqueued: u64,
    pub processed: u64,
    pub dropped_oldest: u64,
    pub failed: u64,
}
