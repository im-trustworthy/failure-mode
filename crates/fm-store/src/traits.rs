use async_trait::async_trait;
use fm_core::{
    AnalyzedRun, ApiKeyRecord, AuditEvent, BaselineSample, EscalationRecord, FleetSummary,
    IntegrationSettings,
    IssueRecordOutcome, IssueStatus, MissionContract, OutboxItem, PruneReport, RunFeedback,
    RunFilter, RunSummary, SampleRunsRemoved, StorageStats, SuppressionRule, SyncBundle,
    TrackedIssue,
    TriageClassification,
};
use chrono::{DateTime, Utc};
use uuid::Uuid;

use crate::StoreError;

/// How many runs one agent had on one day, and how many of them were flagged.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DailyRunCount {
    /// The UTC date the runs started on, as `YYYY-MM-DD`.
    pub day: String,
    pub department_id: String,
    pub agent_id: String,
    /// True for the server's own sample runs, which are counted apart from a real agent
    /// of the same name.
    pub sample: bool,
    /// Every run that started that day.
    pub runs: u64,
    /// The runs whose verdict was anything other than healthy.
    pub flagged: u64,
    /// The clean runs where there was no outside tool result to check. The other clean
    /// runs (`runs - flagged - nothing_to_check`) are the verified ones.
    pub nothing_to_check: u64,
}

/// Async persistence, tenant-scoped query, outbox, audit, and API key store abstraction.
///
/// Security boundary: storage APIs ONLY accept `AnalyzedRun` (which wraps `RedactedRun`)
/// and NEVER accept `UnredactedRun`.
#[async_trait]
pub trait Store: Send + Sync {
    /// Persists a newly analyzed (redacted) run immutably by `analyzed.run.id`.
    ///
    /// Returns `StoreError::Conflict` if a run with the same ID already exists in this or
    /// any other department so run history and verdicts can never be overwritten or moved
    /// across tenants.
    async fn save_analyzed_run(&self, analyzed: &AnalyzedRun) -> Result<(), StoreError>;

    /// Persists a synced run idempotently within the same department without mutating
    /// existing verdicts.
    ///
    /// Returns `Ok(true)` if newly inserted, `Ok(false)` if an identical-department run
    /// already exists (preserving the original immutable record), or `StoreError::Conflict`
    /// if the ID belongs to a different department.
    async fn save_synced_run(&self, analyzed: &AnalyzedRun) -> Result<bool, StoreError>;

    /// Retrieves an analyzed run by ID with strict department isolation.
    /// If `department_scope` is `Some(dept)` and the run belongs to another department, returns `Ok(None)`.
    async fn get_analyzed_run(
        &self,
        run_id: Uuid,
        department_scope: Option<&str>,
    ) -> Result<Option<AnalyzedRun>, StoreError>;

    /// Lists run summaries ordered by `started_at DESC`, honoring all filter fields and computing
    /// accurate `feedback_count`. Limit defaults to 50 and is capped at 500; offset defaults to 0.
    async fn list_runs(&self, filter: &RunFilter) -> Result<Vec<RunSummary>, StoreError>;

    /// Counts all runs matching `filter`, ignoring `limit` and `offset`.
    async fn count_runs(&self, filter: &RunFilter) -> Result<u64, StoreError>;

    /// Returns the most recent `limit` historical runs for `(department_id, agent_id)` where
    /// `verdict_status != 'silent_failure'` so silent failures do not poison rolling baselines.
    async fn get_baseline_samples(
        &self,
        department_id: &str,
        agent_id: &str,
        limit: u32,
    ) -> Result<Vec<BaselineSample>, StoreError>;

    /// Upserts a mission contract keyed by `(contract.department, contract.agent_id)`.
    async fn save_contract(&self, contract: &MissionContract) -> Result<(), StoreError>;

    /// Saves `contract` only if the contract stored for its agent is still `expected`
    /// (`None`: no contract is stored). The comparison and the write are one step inside the
    /// database, so they hold between processes that share it. `false` when the stored
    /// contract is a different one: nothing was written.
    async fn save_contract_if_unchanged(
        &self,
        contract: &MissionContract,
        expected: Option<&MissionContract>,
    ) -> Result<bool, StoreError>;

    /// Retrieves a mission contract by `(department_id, agent_id)`.
    async fn get_contract(
        &self,
        department_id: &str,
        agent_id: &str,
    ) -> Result<Option<MissionContract>, StoreError>;

    /// Removes the mission contract for `(department_id, agent_id)` and returns it as it was,
    /// or `None` when there was none. Runs of the agent are kept.
    async fn delete_contract(
        &self,
        department_id: &str,
        agent_id: &str,
    ) -> Result<Option<MissionContract>, StoreError>;

    /// Lists mission contracts, optionally restricted to a single department.
    async fn list_contracts(
        &self,
        department_scope: Option<&str>,
    ) -> Result<Vec<MissionContract>, StoreError>;

    /// Records operator/engineer feedback for a run. Verifies the target `run_id` exists and
    /// belongs to `department_scope` (when `Some`), returning `StoreError::NotFound` otherwise.
    async fn add_feedback(
        &self,
        feedback: &RunFeedback,
        department_scope: Option<&str>,
    ) -> Result<(), StoreError>;

    /// Lists feedback entries for a run while enforcing `department_scope`.
    async fn list_feedback(
        &self,
        run_id: Uuid,
        department_scope: Option<&str>,
    ) -> Result<Vec<RunFeedback>, StoreError>;

    /// Lists "Send to Engineering" notes across runs, newest first, each with the identity and
    /// verdict of the run it was left on. `department_scope` filters on the run's department.
    async fn list_escalations(
        &self,
        department_scope: Option<&str>,
        limit: u32,
    ) -> Result<Vec<EscalationRecord>, StoreError>;

    /// Aggregates fleet-wide and per-agent summary metrics, optionally scoped to a department.
    async fn get_fleet_summary(
        &self,
        department_scope: Option<&str>,
    ) -> Result<FleetSummary, StoreError>;

    /// Counts runs per UTC day, department and agent for every run that started at or after
    /// `since`, optionally scoped to a department. One grouped query over the whole table,
    /// so the numbers do not depend on how many runs a list page holds.
    async fn daily_run_counts(
        &self,
        since: DateTime<Utc>,
        department_scope: Option<&str>,
    ) -> Result<Vec<DailyRunCount>, StoreError>;

    // --- Offline sync outbox (durable local-to-hub store-and-forward) ---

    /// Enqueues a redacted `SyncBundle` in the local durable outbox.
    async fn enqueue_sync_bundle(&self, bundle: &SyncBundle) -> Result<OutboxItem, StoreError>;

    /// Lists unsynced (`synced_at IS NULL`) outbox items ordered by `created_at ASC`.
    async fn list_pending_outbox(&self, limit: u32) -> Result<Vec<OutboxItem>, StoreError>;

    /// Marks an outbox item as synced.
    async fn mark_outbox_synced(&self, id: Uuid) -> Result<(), StoreError>;

    /// Records a failed sync delivery attempt (increments `attempts` and records `last_error`).
    async fn record_outbox_failure(&self, id: Uuid, err: &str) -> Result<(), StoreError>;

    // --- Maintenance: rewriting what is already stored ---

    /// Replaces the stored body of a run that is already there, and returns whether there
    /// was one. Its verdict, counts and every other indexed field stay as they were.
    ///
    /// This is for one-off maintenance from the command line, such as taking binary data out
    /// of runs stored by an earlier version. No API route reaches it: through the API a
    /// stored run is never overwritten.
    async fn rewrite_run_payload(&self, analyzed: &AnalyzedRun) -> Result<bool, StoreError>;

    /// Lists outbox items, sent or not, oldest first, for maintenance.
    async fn list_outbox_page(&self, offset: u32, limit: u32) -> Result<Vec<OutboxItem>, StoreError>;

    /// Replaces the body of one outbox item, and returns whether there was one.
    async fn rewrite_outbox_payload(&self, id: Uuid, payload_json: &str) -> Result<bool, StoreError>;

    /// Gives back the disk space that rewritten or deleted rows held, where the database
    /// needs to be asked. Until this runs, SQLite keeps the old bytes in the file.
    async fn compact(&self) -> Result<(), StoreError>;

    // --- Tamper-evident hash-chained audit trail ---

    /// Atomically appends a SHA-256 hash-chained audit event and returns the persisted `AuditEvent`.
    async fn append_audit_event(
        &self,
        actor: &str,
        department_id: Option<&str>,
        action: &str,
        resource_type: &str,
        resource_id: &str,
        details: serde_json::Value,
    ) -> Result<AuditEvent, StoreError>;

    /// Lists audit events ordered by `seq DESC`, optionally filtered by `department_scope`.
    async fn list_audit_events(
        &self,
        department_scope: Option<&str>,
        limit: u32,
    ) -> Result<Vec<AuditEvent>, StoreError>;

    /// Lists audit events with one `action`, ordered by `seq DESC`, optionally filtered by
    /// `department_scope`. Unlike [`Store::list_audit_events`], older events of that action are
    /// not pushed out of the result by newer events of other kinds.
    async fn list_audit_events_by_action(
        &self,
        action: &str,
        department_scope: Option<&str>,
        limit: u32,
    ) -> Result<Vec<AuditEvent>, StoreError>;

    /// Walks all audit events in `seq ASC` order, verifying chain linkage from `GENESIS_AUDIT_HASH`,
    /// sequence contiguity, and every event's SHA-256 digest.
    async fn verify_audit_chain(&self) -> Result<bool, StoreError>;

    // --- Scoped API key store ---

    /// Persists a new hashed API key record.
    async fn create_api_key(&self, record: &ApiKeyRecord) -> Result<(), StoreError>;

    /// Looks up an active (non-revoked) API key record by its SHA-256 hash.
    async fn find_api_key_by_hash(
        &self,
        key_hash: &str,
    ) -> Result<Option<ApiKeyRecord>, StoreError>;

    /// Lists API key records, optionally filtered by `department_scope`.
    async fn list_api_keys(
        &self,
        department_scope: Option<&str>,
    ) -> Result<Vec<ApiKeyRecord>, StoreError>;

    /// Marks an API key as revoked so subsequent lookups by hash return `None`.
    async fn revoke_api_key(&self, id: Uuid) -> Result<(), StoreError>;

    // --- Persistent issue clustering & alert deduplication ---

    /// Records a non-healthy run against a deterministic issue fingerprint persistently.
    async fn record_issue(
        &self,
        fingerprint: &str,
        offending_tool: &str,
        analyzed: &AnalyzedRun,
    ) -> Result<IssueRecordOutcome, StoreError>;

    /// Fetches a single tracked issue by fingerprint.
    async fn get_issue(&self, fingerprint: &str) -> Result<Option<TrackedIssue>, StoreError>;

    /// Lists tracked issues ordered by severity, occurrence count, and recency.
    async fn list_issues(
        &self,
        department_scope: Option<&str>,
    ) -> Result<Vec<TrackedIssue>, StoreError>;

    /// Updates the lifecycle status (`open | resolved | ignored`) of a tracked issue.
    async fn update_issue_status(
        &self,
        fingerprint: &str,
        status: IssueStatus,
        resolution_note: Option<&str>,
        department_scope: Option<&str>,
    ) -> Result<Option<TrackedIssue>, StoreError>;

    /// Attaches an autonomous L1 triage classification, note, and optional Draft PR URL
    /// onto a tracked issue. Enforces a 1-active-Draft-PR-per-fingerprint circuit breaker
    /// (`StoreError::Conflict` if a different `draft_pr_url` is already attached).
    async fn record_triage_note(
        &self,
        fingerprint: &str,
        classification: TriageClassification,
        note: &str,
        draft_pr_url: Option<&str>,
        department_scope: Option<&str>,
    ) -> Result<Option<TrackedIssue>, StoreError>;

    // --- Scoped ExpectedBehavior suppression / auto-tuning rules ---

    /// Persists a scoped suppression rule (deduplicated by dept/agent/code/tool).
    async fn add_suppression_rule(&self, rule: &SuppressionRule) -> Result<(), StoreError>;

    /// Lists suppression rules, optionally filtered by department and/or agent.
    async fn list_suppression_rules(
        &self,
        department_scope: Option<&str>,
        agent_id: Option<&str>,
    ) -> Result<Vec<SuppressionRule>, StoreError>;

    /// Deletes a suppression rule by ID (enforcing department scope when provided).
    async fn delete_suppression_rule(
        &self,
        id: Uuid,
        department_scope: Option<&str>,
    ) -> Result<bool, StoreError>;

    // --- Storage telemetry & WAL retention caps ---

    /// Returns current storage size, table counts, and SQLite journal mode.
    async fn storage_stats(&self) -> Result<StorageStats, StoreError>;

    /// Enforces age-based and/or byte-size retention caps by pruning old runs and synced
    /// outbox rows in bounded batches without mutating the SHA-256 `audit_log` chain.
    async fn prune_retention(
        &self,
        max_age_days: Option<u32>,
        max_db_bytes: Option<u64>,
    ) -> Result<PruneReport, StoreError>;

    /// Deletes every sample run (the runs that carry the sample mark, whatever their agent
    /// is called, and no other run), the notes
    /// on them and the issues they opened. Nothing else is deleted, and the audit log is
    /// never touched.
    async fn delete_sample_runs(&self) -> Result<SampleRunsRemoved, StoreError>;

    /// How many runs carry the sample mark.
    async fn count_sample_runs(&self) -> Result<u64, StoreError>;

    // --- Runtime integration settings (Slack templates, Linear, optional desktop alerts) ---

    /// Loads persisted integration settings (returns defaults when unconfigured).
    async fn get_integration_settings(&self) -> Result<IntegrationSettings, StoreError>;

    /// Persists integration settings cleanly.
    async fn save_integration_settings(
        &self,
        settings: &IntegrationSettings,
    ) -> Result<(), StoreError>;
}
