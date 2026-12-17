use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use chrono::{DateTime, Utc};
use fm_core::{AuditEvent, IntegrationSettings, SecondLookSettings};
use fm_critic::{CriticProvider as _, CriticWorker};
use fm_detect::Tier1Detector;
use fm_redact::Redactor;
use fm_store::{Store, StoreError};
use serde::{Deserialize, Serialize};

use crate::auth::AuthRateLimiter;
use crate::capture_pause::CapturePause;
use crate::ingest_queue::{IngestQueue, DEFAULT_INGEST_QUEUE_CAPACITY};

/// Operating mode of a FailureMode server instance.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ServerMode {
    Local,
    Server,
}

impl ServerMode {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Local => "local",
            Self::Server => "server",
        }
    }

    pub fn redaction_stage(&self) -> &'static str {
        match self {
            Self::Local => "local_ingress",
            Self::Server => "hub_ingress",
        }
    }
}

/// Configuration for Local -> Hub redacted store-and-forward sync.
#[derive(Debug, Clone)]
pub struct SyncConfig {
    pub hub_url: String,
    pub api_key: Option<String>,
    pub interval_secs: u64,
    pub http_client: reqwest::Client,
}

impl SyncConfig {
    pub fn new(hub_url: impl Into<String>, api_key: Option<String>, interval_secs: u64) -> Self {
        let http_client = reqwest::Client::builder()
            .timeout(Duration::from_secs(30))
            .build()
            .unwrap_or_else(|_| reqwest::Client::new());

        Self {
            hub_url: hub_url.into(),
            api_key,
            interval_secs: interval_secs.max(1),
            http_client,
        }
    }
}

/// Outbound alert webhook configuration (generic JSON webhook and/or Slack Block Kit channels).
#[derive(Debug, Clone)]
pub struct WebhookConfig {
    pub webhook_url: Option<String>,
    /// Combined dual-audience Slack webhook (backwards compatible).
    pub slack_webhook_url: Option<String>,
    /// Dedicated Operator-channel Slack webhook (plain-English cards + action buttons).
    pub slack_operator_webhook_url: Option<String>,
    /// Dedicated Engineering-channel Slack webhook (issue fingerprint, taxonomy, spans).
    pub slack_engineering_webhook_url: Option<String>,
    pub dashboard_url: Option<String>,
    /// Where alert links point when no dashboard address is set. A companion fills this in
    /// with the address it serves on, because the person who gets the alert is at that
    /// computer. A hub leaves it empty: it cannot know the address its team reaches it by.
    /// Only links use it. It never widens which hosts or origins the server accepts.
    pub link_base_when_unset: Option<String>,
    pub http_client: reqwest::Client,
    /// Linear GraphQL address used for automatic issue creation. `None` means Linear itself;
    /// tests point it at a local receiver.
    pub linear_endpoint: Option<String>,
    /// Things FailureMode itself is failing to do. Every clone of this config, and so every
    /// clone of the [`AppState`] that holds it, shares one registry.
    pub problems: SystemProblems,
}

impl Default for WebhookConfig {
    fn default() -> Self {
        let http_client = reqwest::Client::builder()
            .timeout(Duration::from_secs(15))
            .build()
            .unwrap_or_else(|_| reqwest::Client::new());

        Self {
            webhook_url: None,
            slack_webhook_url: None,
            slack_operator_webhook_url: None,
            slack_engineering_webhook_url: None,
            dashboard_url: None,
            link_base_when_unset: None,
            http_client,
            linear_endpoint: None,
            problems: SystemProblems::default(),
        }
    }
}

impl WebhookConfig {
    pub fn new(
        webhook_url: Option<String>,
        slack_webhook_url: Option<String>,
        dashboard_url: Option<String>,
    ) -> Self {
        Self {
            webhook_url: normalize_opt_string(webhook_url),
            slack_webhook_url: normalize_opt_string(slack_webhook_url),
            dashboard_url: normalize_opt_string(dashboard_url),
            ..Self::default()
        }
    }

    pub fn with_audience_slack(
        mut self,
        operator_webhook_url: Option<String>,
        engineering_webhook_url: Option<String>,
    ) -> Self {
        self.slack_operator_webhook_url = normalize_opt_string(operator_webhook_url);
        self.slack_engineering_webhook_url = normalize_opt_string(engineering_webhook_url);
        self
    }

    /// Uses `address` for alert links for as long as no dashboard address is set.
    pub fn with_link_base_when_unset(mut self, address: impl Into<String>) -> Self {
        self.link_base_when_unset = normalize_opt_string(Some(address.into()));
        self
    }

    pub fn is_configured(&self) -> bool {
        self.webhook_url.is_some()
            || self.slack_webhook_url.is_some()
            || self.slack_operator_webhook_url.is_some()
            || self.slack_engineering_webhook_url.is_some()
    }

    /// Whether any channel that carries a "Send to Engineering" alert is set up. The operator
    /// Slack channel is not one of them: the operator is the person sending.
    pub fn has_escalation_channel(&self) -> bool {
        self.webhook_url.is_some()
            || self.slack_webhook_url.is_some()
            || self.slack_engineering_webhook_url.is_some()
    }
}

/// Shared application state injected into every Axum route and background worker.
#[derive(Clone)]
pub struct AppState {
    pub mode: ServerMode,
    pub default_department: String,
    pub default_user: String,
    pub host_id: String,
    pub require_auth: bool,
    pub store: Arc<dyn Store>,
    pub redactor: Redactor,
    pub detector: Tier1Detector,
    pub critic: Arc<CriticWorker>,
    pub sync_config: Option<SyncConfig>,
    pub webhook_config: WebhookConfig,
    pub web_dir: Option<PathBuf>,
    pub ingest_queue: IngestQueue,
    pub otlp_async: bool,
    pub auth_limiter: AuthRateLimiter,
    pub slack_signing_secret: Option<String>,
    /// Extra `Host` names accepted while the server takes requests without an API key.
    pub allowed_hosts: Vec<String>,
    /// The pause switch. Only `failuremode local` has one; a hub and a test without a data
    /// folder use [`CapturePause::unavailable`], where nothing is ever paused.
    pub capture_pause: CapturePause,
    /// The second-look model built from the saved settings, kept until they change.
    pub second_look: SecondLookCache,
}

/// The model attached in the dashboard, built once and reused until its settings change.
#[derive(Clone, Default)]
pub struct SecondLookCache(Arc<tokio::sync::RwLock<Option<BuiltSecondLook>>>);

/// The settings a second-look model was built from, and the model.
type BuiltSecondLook = (SecondLookSettings, Arc<CriticWorker>);

/// A second look in effect: the model to ask, and whether it reads every run.
#[derive(Clone)]
pub struct SecondLook {
    pub worker: Arc<CriticWorker>,
    pub every_run: bool,
}

impl SecondLook {
    /// What the model is called on a card: its model name, or the provider's when it has none.
    pub fn label(&self) -> String {
        let primary = self.worker.primary();
        primary
            .model_name()
            .map(str::trim)
            .filter(|m| !m.is_empty())
            .unwrap_or_else(|| primary.name())
            .to_string()
    }
}

impl AppState {
    /// Construct a default Local Companion Mode `AppState` with deterministic critic and no auth.
    pub fn local(store: Arc<dyn Store>) -> Self {
        Self {
            mode: ServerMode::Local,
            default_department: "local".to_string(),
            default_user: default_user_name(),
            host_id: default_host_id(),
            require_auth: false,
            store,
            redactor: Redactor::with_stage(ServerMode::Local.redaction_stage()),
            detector: Tier1Detector::default(),
            critic: Arc::new(CriticWorker::deterministic()),
            sync_config: None,
            webhook_config: WebhookConfig::default(),
            web_dir: None,
            ingest_queue: IngestQueue::new(DEFAULT_INGEST_QUEUE_CAPACITY),
            otlp_async: false,
            auth_limiter: AuthRateLimiter::default(),
            slack_signing_secret: None,
            allowed_hosts: Vec::new(),
            capture_pause: CapturePause::unavailable(),
            second_look: SecondLookCache::default(),
        }
    }

    /// Loads company scrub rules saved from the Security page into the live redactor.
    pub async fn load_admin_scrub_rules(&self) {
        if let Ok(cfg) = self.integration_settings().await {
            self.redactor.apply_admin_rules(&cfg.scrub_rules);
        }
    }

    /// The registry of things FailureMode itself is failing to do.
    pub fn problems(&self) -> &SystemProblems {
        &self.webhook_config.problems
    }

    /// Records that an operation failed. `detail` is scrubbed here and masked by the registry.
    pub fn report_problem(&self, kind: ProblemKind, detail: &str) {
        let scrubbed = self.redactor.scrub_str(detail).0;
        self.problems().report(kind, &scrubbed);
    }

    /// Like [`Self::report_problem`], with a next step that fits this particular failure.
    pub fn report_problem_with_next_step(&self, kind: ProblemKind, detail: &str, next_step: &str) {
        let scrubbed = self.redactor.scrub_str(detail).0;
        self.problems().report_with_next_step(kind, &scrubbed, next_step);
    }

    /// Records that the operation behind `kind` worked again.
    pub fn resolve_problem(&self, kind: ProblemKind) {
        self.problems().resolve(kind);
    }

    /// Appends an audit event and keeps the "audit log is not being written" problem in step
    /// with the result. Callers decide whether a failure also fails their request.
    pub async fn audit_event(
        &self,
        actor: &str,
        department_id: Option<&str>,
        action: &str,
        resource_type: &str,
        resource_id: &str,
        details: serde_json::Value,
    ) -> Result<AuditEvent, StoreError> {
        let result = self
            .store
            .append_audit_event(actor, department_id, action, resource_type, resource_id, details)
            .await;
        match &result {
            Ok(_) => self.resolve_problem(ProblemKind::AuditWrite),
            Err(err) => {
                tracing::warn!(error = %err, action, "Failed to append audit event");
                self.report_problem(ProblemKind::AuditWrite, &err.to_string());
            }
        }
        result
    }

    /// True when a model was given when the server was started. It stays in charge, and the
    /// second look saved in the dashboard is not used.
    pub fn model_set_at_start(&self) -> bool {
        self.critic.primary().name() != fm_critic::DeterministicReplayProvider::new().name()
    }

    /// The second look saved in the dashboard, when it is switched on and complete.
    pub async fn second_look(&self) -> Option<SecondLook> {
        if self.model_set_at_start() {
            return None;
        }
        let saved = self.integration_settings().await.ok()?.second_look;
        if !saved.is_ready() {
            return None;
        }
        if let Some((built_from, worker)) = self.second_look.0.read().await.as_ref() {
            if *built_from == saved {
                return Some(SecondLook { worker: worker.clone(), every_run: saved.every_run });
            }
        }
        let args = crate::cli::CriticArgs {
            critic: saved.provider.clone().unwrap_or_default(),
            critic_model: saved.model.clone(),
            critic_url: saved.url.clone(),
            critic_api_key: saved.api_key.clone(),
            critic_vpc_local: false,
        };
        match crate::cli::build_critic_worker(&args) {
            Ok(worker) => {
                let worker = Arc::new(worker);
                *self.second_look.0.write().await = Some((saved.clone(), worker.clone()));
                Some(SecondLook { worker, every_run: saved.every_run })
            }
            Err(err) => {
                self.report_problem_with_next_step(
                    ProblemKind::CriticCheck,
                    &format!("second review: {err}"),
                    "Open the Second review panel in the dashboard, check the provider, the model and the key, and save again.",
                );
                None
            }
        }
    }

    /// Loads the settings saved in the dashboard. A store error is reported as a problem
    /// instead of being read as "nothing is configured".
    pub async fn integration_settings(&self) -> Result<IntegrationSettings, StoreError> {
        let result = self.store.get_integration_settings().await;
        match &result {
            Ok(_) => self.resolve_problem(ProblemKind::SettingsLoad),
            Err(err) => {
                tracing::warn!(error = %err, "Failed to load saved integration settings");
                self.report_problem(ProblemKind::SettingsLoad, &err.to_string());
            }
        }
        result
    }

    /// Alert destinations in effect right now: values saved in Settings override the ones
    /// given on the command line or in the environment. If the saved settings cannot be read,
    /// the command-line values are still used.
    pub async fn effective_alert_config(&self) -> (WebhookConfig, IntegrationSettings) {
        let saved = self.integration_settings().await.unwrap_or_default();
        (self.alert_config_with(&saved), saved)
    }

    /// The command-line alert destinations with the saved ones laid over them.
    pub fn alert_config_with(&self, saved: &IntegrationSettings) -> WebhookConfig {
        let mut effective = self.webhook_config.clone();
        if saved.slack_webhook_url.is_some() {
            effective.slack_webhook_url = saved.slack_webhook_url.clone();
        }
        if saved.slack_operator_webhook_url.is_some() {
            effective.slack_operator_webhook_url = saved.slack_operator_webhook_url.clone();
        }
        if saved.slack_engineering_webhook_url.is_some() {
            effective.slack_engineering_webhook_url = saved.slack_engineering_webhook_url.clone();
        }
        if saved.dashboard_url.is_some() {
            effective.dashboard_url = saved.dashboard_url.clone();
        }
        // No address given on the command line or saved in Settings: a companion links to
        // itself, so an alert is never sent without a way to open the run.
        if effective.dashboard_url.is_none() {
            effective.dashboard_url = effective.link_base_when_unset.clone();
        }
        effective
    }

    /// Whether an alert sent now would carry a link to the dashboard.
    pub async fn alerts_carry_a_link(&self) -> bool {
        if self.webhook_config.dashboard_url.is_some()
            || self.webhook_config.link_base_when_unset.is_some()
        {
            return true;
        }
        self.store
            .get_integration_settings()
            .await
            .is_ok_and(|saved| saved.dashboard_url.is_some())
    }

    /// Construct a default Central VPC Hub Mode `AppState` with deterministic critic and auth enabled.
    pub fn server(store: Arc<dyn Store>) -> Self {
        Self {
            mode: ServerMode::Server,
            default_department: "default".to_string(),
            default_user: "hub-system".to_string(),
            host_id: default_host_id(),
            require_auth: true,
            store,
            redactor: Redactor::with_stage(ServerMode::Server.redaction_stage()),
            detector: Tier1Detector::default(),
            critic: Arc::new(CriticWorker::deterministic()),
            sync_config: None,
            webhook_config: WebhookConfig::default(),
            web_dir: None,
            ingest_queue: IngestQueue::new(DEFAULT_INGEST_QUEUE_CAPACITY),
            otlp_async: false,
            auth_limiter: AuthRateLimiter::default(),
            slack_signing_secret: None,
            allowed_hosts: Vec::new(),
            capture_pause: CapturePause::unavailable(),
            second_look: SecondLookCache::default(),
        }
    }
}

/// How long a resolved problem stays listed as "recently resolved".
const RESOLVED_RETENTION_HOURS: i64 = 24;

/// Longest `detail` kept on a problem.
const PROBLEM_DETAIL_MAX_CHARS: usize = 200;

/// The operations FailureMode reports on when they fail. Each has a stable `code`, a
/// plain-language message and a next step, so the dashboard, `/healthz` and
/// `failuremode doctor` all say the same thing.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum ProblemKind {
    AlertSlackEngineering,
    AlertSlackOperator,
    AlertSlackCombined,
    AlertWebhook,
    LinearAutoCreate,
    IssueRecord,
    HubSync,
    IngestDropped,
    IngestFailed,
    AuditWrite,
    SettingsLoad,
    CriticCheck,
    Database,
    RunShortened,
    RunLost,
}

impl ProblemKind {
    pub fn code(self) -> &'static str {
        match self {
            Self::AlertSlackEngineering => "alert_slack_engineering",
            Self::AlertSlackOperator => "alert_slack_operator",
            Self::AlertSlackCombined => "alert_slack_combined",
            Self::AlertWebhook => "alert_webhook",
            Self::LinearAutoCreate => "linear_auto_create",
            Self::IssueRecord => "issue_record",
            Self::HubSync => "hub_sync",
            Self::IngestDropped => "ingest_dropped",
            Self::IngestFailed => "ingest_failed",
            Self::AuditWrite => "audit_write",
            Self::SettingsLoad => "settings_load",
            Self::CriticCheck => "critic_check",
            Self::Database => "database_error",
            Self::RunShortened => "run_shortened",
            Self::RunLost => "run_lost",
        }
    }

    pub fn message(self) -> &'static str {
        match self {
            Self::AlertSlackEngineering => "Slack alerts to the engineering channel are failing.",
            Self::AlertSlackOperator => "Slack alerts to the operator channel are failing.",
            Self::AlertSlackCombined => "Slack alerts are failing.",
            Self::AlertWebhook => "Alerts to your webhook are failing.",
            Self::LinearAutoCreate => "Linear issues are not being created.",
            Self::IssueRecord => "Some flagged runs could not be added to the Inbox.",
            Self::HubSync => "Runs are not reaching the hub.",
            Self::IngestDropped => {
                "Some runs were dropped before they were checked, because too many arrived at once."
            }
            Self::IngestFailed => "Some runs could not be checked and were not saved.",
            Self::AuditWrite => "The audit log is not being written.",
            Self::SettingsLoad => {
                "Saved settings could not be read, so alerts and scrub rules saved in the dashboard may not be applied."
            }
            Self::CriticCheck => {
                "The second-opinion check is failing, so runs are marked as not fully verified."
            }
            Self::Database => "FailureMode could not read or write part of its database.",
            Self::RunShortened => {
                "Some runs were too large to keep whole, so their largest results were left out."
            }
            Self::RunLost => "Some runs were lost before FailureMode could record them.",
        }
    }

    pub fn next_step(self) -> &'static str {
        match self {
            Self::AlertSlackEngineering => {
                "Check the engineering channel webhook in Settings, then press Send Test Alert."
            }
            Self::AlertSlackOperator => {
                "Check the operator channel webhook in Settings, then press Send Test Alert."
            }
            Self::AlertSlackCombined => {
                "Check the Slack webhook in Settings, then press Send Test Alert."
            }
            Self::AlertWebhook => {
                "Check the address given with --webhook-url and that the service behind it is running, then press Send Test Alert in Settings."
            }
            Self::LinearAutoCreate => {
                "Open Settings, press Test Connection under Linear, and check the API key and team."
            }
            Self::IssueRecord => {
                "Run `failuremode doctor` to check the database. The runs themselves are saved and listed under Runs."
            }
            Self::HubSync => {
                "Check the hub address and sync key, and that the hub is running. Runs wait on this computer and are sent again automatically."
            }
            Self::IngestDropped => {
                "Dropped runs cannot be recovered. If this keeps happening, raise --ingest-queue-capacity or send fewer runs at once."
            }
            Self::IngestFailed => {
                "Run `failuremode doctor` to check the database, then send the runs again."
            }
            Self::AuditWrite => {
                "Run `failuremode doctor` to check the database, and make sure the disk is not full."
            }
            Self::SettingsLoad => {
                "Run `failuremode doctor` to check the database, then open Settings and save again."
            }
            Self::CriticCheck => {
                "Check the critic settings (--critic, --critic-model, --critic-url, --critic-api-key) and the detail below, then restart FailureMode."
            }
            Self::Database => {
                "Run `failuremode doctor` to check the database, and make sure the disk is not full."
            }
            Self::RunShortened => {
                "Open the run under Runs to see which results were left out. The rest of the run was checked. If this happens often, have the agent read large results in smaller parts."
            }
            Self::RunLost => {
                "A lost run cannot be brought back. The detail below gives the most recent reason. Run `failuremode doctor` for the full record."
            }
        }
    }

    /// For a problem that is something that happened, with no later success to close it:
    /// how long it stays listed as active after the last time it happened. `None` for a
    /// problem that is closed when its operation works again.
    pub fn stays_active_for(self) -> Option<chrono::Duration> {
        match self {
            Self::RunShortened => Some(chrono::Duration::hours(24)),
            Self::RunLost => Some(chrono::Duration::days(7)),
            _ => None,
        }
    }

    /// The problem tracked for an alert channel name such as `slack_engineering`.
    pub fn for_alert_channel(channel: &str) -> Option<Self> {
        match channel {
            "slack_engineering" => Some(Self::AlertSlackEngineering),
            "slack_operator" => Some(Self::AlertSlackOperator),
            "slack_combined" => Some(Self::AlertSlackCombined),
            "webhook" => Some(Self::AlertWebhook),
            "linear" => Some(Self::LinearAutoCreate),
            _ => None,
        }
    }
}

/// One thing FailureMode itself is failing to do, or recently failed to do.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SystemProblem {
    /// Stable identifier, for example `alert_slack_engineering`.
    pub code: String,
    /// What is wrong, in plain words.
    pub message: String,
    /// What a person can do about it.
    pub next_step: String,
    pub first_seen: DateTime<Utc>,
    pub last_seen: DateTime<Utc>,
    /// Failures since `first_seen`.
    pub count: u64,
    /// Short technical detail such as `HTTP 404`. Addresses are masked.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub detail: String,
    /// Set once the same operation worked again.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resolved_at: Option<DateTime<Utc>>,
}

/// Active problems and the ones resolved in the last 24 hours.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProblemsSnapshot {
    pub active: Vec<SystemProblem>,
    pub recently_resolved: Vec<SystemProblem>,
}

/// In-memory registry of FailureMode's own failures.
///
/// A problem opens on the first failure of an operation, counts every further failure, and
/// is resolved when the same operation next succeeds. Resolved problems stay listed for 24
/// hours. Nothing here is written to disk: after a restart a problem reappears the next time
/// its operation fails.
#[derive(Debug, Clone, Default)]
pub struct SystemProblems {
    inner: Arc<Mutex<BTreeMap<ProblemKind, SystemProblem>>>,
}

impl SystemProblems {
    /// Records one failure of `kind`.
    pub fn report(&self, kind: ProblemKind, detail: &str) {
        self.report_at(kind, detail, 1, Utc::now(), Utc::now());
    }

    /// Records one failure of `kind` whose next step depends on how it failed.
    pub fn report_with_next_step(&self, kind: ProblemKind, detail: &str, next_step: &str) {
        self.report_at(kind, detail, 1, Utc::now(), Utc::now());
        if let Some(problem) = self.guard().get_mut(&kind) {
            problem.next_step = next_step.to_string();
        }
    }

    /// Records `count` failures of `kind` that started at `first_seen`. Used at startup to
    /// bring back failures that are already recorded elsewhere, such as unsent sync items.
    pub fn report_since(&self, kind: ProblemKind, detail: &str, count: u64, first_seen: DateTime<Utc>) {
        self.report_at(kind, detail, count.max(1), first_seen, Utc::now());
    }

    /// Sets `kind` from a record kept somewhere else, such as the delivery record the hook
    /// writes. Unlike [`Self::report`], the count is the record's own count, so reading the
    /// same record again changes nothing.
    pub fn observe(&self, kind: ProblemKind, detail: &str, count: u64, last_seen: DateTime<Utc>) {
        let mut guard = self.guard();
        let detail = mask_problem_detail(detail);
        match guard.get_mut(&kind) {
            Some(existing) if existing.resolved_at.is_none() => {
                existing.count = count.max(1);
                existing.last_seen = last_seen;
                existing.detail = detail;
            }
            _ => {
                tracing::warn!(code = kind.code(), detail = %detail, "FailureMode problem opened");
                guard.insert(
                    kind,
                    SystemProblem {
                        code: kind.code().to_string(),
                        message: kind.message().to_string(),
                        next_step: kind.next_step().to_string(),
                        first_seen: last_seen,
                        last_seen,
                        count: count.max(1),
                        detail,
                        resolved_at: None,
                    },
                );
            }
        }
    }

    fn report_at(
        &self,
        kind: ProblemKind,
        detail: &str,
        count: u64,
        first_seen: DateTime<Utc>,
        now: DateTime<Utc>,
    ) {
        let mut guard = self.guard();
        let detail = mask_problem_detail(detail);
        match guard.get_mut(&kind) {
            Some(existing) if existing.resolved_at.is_none() => {
                existing.count = existing.count.saturating_add(count);
                existing.last_seen = now;
                existing.detail = detail;
            }
            _ => {
                tracing::warn!(code = kind.code(), detail = %detail, "FailureMode problem opened");
                guard.insert(
                    kind,
                    SystemProblem {
                        code: kind.code().to_string(),
                        message: kind.message().to_string(),
                        next_step: kind.next_step().to_string(),
                        first_seen: first_seen.min(now),
                        last_seen: now,
                        count,
                        detail,
                        resolved_at: None,
                    },
                );
            }
        }
    }

    /// Marks `kind` as working again. Does nothing when there is no open problem.
    pub fn resolve(&self, kind: ProblemKind) {
        self.resolve_at(kind, Utc::now());
    }

    fn resolve_at(&self, kind: ProblemKind, now: DateTime<Utc>) {
        let mut guard = self.guard();
        if let Some(existing) = guard.get_mut(&kind) {
            if existing.resolved_at.is_none() {
                existing.resolved_at = Some(now);
                tracing::info!(code = kind.code(), "FailureMode problem resolved");
            }
        }
    }

    /// Active problems, oldest first, and problems resolved in the last 24 hours, newest first.
    pub fn snapshot(&self) -> ProblemsSnapshot {
        self.snapshot_at(Utc::now())
    }

    fn snapshot_at(&self, now: DateTime<Utc>) -> ProblemsSnapshot {
        let mut guard = self.guard();
        let cutoff = now - chrono::Duration::hours(RESOLVED_RETENTION_HOURS);
        // Something that happened, such as a shortened run, has no later success to close
        // it. It is closed here once it has not happened again for long enough.
        for (kind, problem) in guard.iter_mut() {
            if let Some(stays) = kind.stays_active_for() {
                if problem.resolved_at.is_none() && problem.last_seen + stays <= now {
                    problem.resolved_at = Some(now);
                }
            }
        }
        guard.retain(|_, p| p.resolved_at.is_none_or(|at| at > cutoff));

        let mut snapshot = ProblemsSnapshot::default();
        for problem in guard.values() {
            if problem.resolved_at.is_some() {
                snapshot.recently_resolved.push(problem.clone());
            } else {
                snapshot.active.push(problem.clone());
            }
        }
        snapshot.active.sort_by_key(|p| p.first_seen);
        snapshot
            .recently_resolved
            .sort_by_key(|p| std::cmp::Reverse(p.resolved_at));
        snapshot
    }

    /// Whether `kind` is failing right now.
    pub fn is_active(&self, kind: ProblemKind) -> bool {
        self.guard()
            .get(&kind)
            .is_some_and(|p| p.resolved_at.is_none())
    }

    /// The list is plain data, so it is still usable if a thread panicked while holding the
    /// lock. Recovering here keeps the registry from going quiet when it is needed most.
    fn guard(&self) -> std::sync::MutexGuard<'_, BTreeMap<ProblemKind, SystemProblem>> {
        self.inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }
}

/// Makes a technical detail safe and short enough to show: one line, every address replaced
/// (webhook addresses carry their secret in the path), and at most 200 characters.
pub fn mask_problem_detail(detail: &str) -> String {
    let masked: Vec<&str> = detail
        .split_whitespace()
        .map(|word| {
            if word.contains("://") {
                "[address hidden]"
            } else {
                word
            }
        })
        .collect();
    let joined = masked.join(" ");
    let mut chars = joined.chars();
    let head: String = chars.by_ref().take(PROBLEM_DETAIL_MAX_CHARS).collect();
    if chars.next().is_some() {
        format!("{head}...")
    } else {
        head
    }
}

pub fn default_host_id() -> String {
    std::env::var("HOSTNAME")
        .or_else(|_| std::env::var("HOST"))
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "localhost".to_string())
}

pub fn default_user_name() -> String {
    std::env::var("USER")
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "local-user".to_string())
}

fn normalize_opt_string(opt: Option<String>) -> Option<String> {
    opt.map(|s| s.trim().to_string()).filter(|s| !s.is_empty())
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::Duration as ChronoDuration;

    #[test]
    fn a_problem_opens_counts_and_resolves() {
        let problems = SystemProblems::default();
        assert!(problems.snapshot().active.is_empty());

        problems.report(ProblemKind::AlertSlackEngineering, "HTTP 404");
        problems.report(ProblemKind::AlertSlackEngineering, "HTTP 500");
        problems.report(ProblemKind::HubSync, "HTTP 401");

        let snap = problems.snapshot();
        assert_eq!(snap.active.len(), 2);
        let slack = snap
            .active
            .iter()
            .find(|p| p.code == "alert_slack_engineering")
            .expect("slack problem");
        assert_eq!(slack.count, 2);
        assert_eq!(slack.detail, "HTTP 500");
        assert_eq!(slack.message, "Slack alerts to the engineering channel are failing.");
        assert!(slack.first_seen <= slack.last_seen);
        assert!(problems.is_active(ProblemKind::AlertSlackEngineering));

        problems.resolve(ProblemKind::AlertSlackEngineering);
        let snap = problems.snapshot();
        assert_eq!(snap.active.len(), 1);
        assert_eq!(snap.active[0].code, "hub_sync");
        assert_eq!(snap.recently_resolved.len(), 1);
        assert_eq!(snap.recently_resolved[0].count, 2);
        assert!(snap.recently_resolved[0].resolved_at.is_some());
        assert!(!problems.is_active(ProblemKind::AlertSlackEngineering));
    }

    #[test]
    fn resolving_with_no_open_problem_does_nothing() {
        let problems = SystemProblems::default();
        problems.resolve(ProblemKind::AuditWrite);
        assert_eq!(problems.snapshot(), ProblemsSnapshot::default());
    }

    #[test]
    fn a_failure_after_a_fix_starts_a_new_count() {
        let problems = SystemProblems::default();
        problems.report(ProblemKind::AlertWebhook, "HTTP 500");
        problems.report(ProblemKind::AlertWebhook, "HTTP 500");
        problems.resolve(ProblemKind::AlertWebhook);
        problems.report(ProblemKind::AlertWebhook, "HTTP 502");

        let snap = problems.snapshot();
        assert_eq!(snap.active.len(), 1);
        assert_eq!(snap.active[0].count, 1);
        assert_eq!(snap.active[0].detail, "HTTP 502");
        assert!(snap.recently_resolved.is_empty());
    }

    #[test]
    fn resolved_problems_are_listed_for_24_hours() {
        let problems = SystemProblems::default();
        let start = Utc::now();
        problems.report_at(ProblemKind::IngestDropped, "queue full", 1, start, start);
        problems.resolve_at(ProblemKind::IngestDropped, start + ChronoDuration::minutes(5));

        let soon = problems.snapshot_at(start + ChronoDuration::hours(23));
        assert_eq!(soon.recently_resolved.len(), 1);

        let later = problems.snapshot_at(start + ChronoDuration::hours(25));
        assert!(later.recently_resolved.is_empty());
        assert!(later.active.is_empty());
    }

    #[test]
    fn restored_problems_keep_their_count_and_start_time() {
        let problems = SystemProblems::default();
        let earlier = Utc::now() - ChronoDuration::hours(3);
        problems.report_since(ProblemKind::HubSync, "7 runs waiting", 7, earlier);

        let snap = problems.snapshot();
        assert_eq!(snap.active[0].count, 7);
        assert_eq!(snap.active[0].first_seen, earlier);
    }

    #[test]
    fn something_that_happened_stays_active_for_a_while_and_then_closes_itself() {
        let problems = SystemProblems::default();
        let start = Utc::now();
        problems.report_at(ProblemKind::RunShortened, "sales-agent: 2 results", 1, start, start);
        problems.report_at(ProblemKind::HubSync, "HTTP 401", 1, start, start);

        let soon = problems.snapshot_at(start + ChronoDuration::hours(23));
        assert_eq!(soon.active.len(), 2);

        // A day after the last shortened run it is listed as resolved. A failing sync is not
        // closed by time: only a sync that works closes it.
        let later = problems.snapshot_at(start + ChronoDuration::hours(25));
        assert_eq!(later.active.len(), 1);
        assert_eq!(later.active[0].code, "hub_sync");
        assert_eq!(later.recently_resolved[0].code, "run_shortened");

        // Another shortened run opens it again.
        let again = start + ChronoDuration::hours(26);
        problems.report_at(ProblemKind::RunShortened, "sales-agent: 1 result", 1, again, again);
        assert!(problems.is_active(ProblemKind::RunShortened));
    }

    #[test]
    fn a_problem_read_from_a_record_takes_its_count_from_the_record() {
        let problems = SystemProblems::default();
        let lost_at = Utc::now() - ChronoDuration::hours(2);
        problems.observe(ProblemKind::RunLost, "the server answered HTTP 413", 3, lost_at);
        problems.observe(ProblemKind::RunLost, "the server answered HTTP 413", 3, lost_at);

        let snap = problems.snapshot();
        assert_eq!(snap.active.len(), 1);
        assert_eq!(snap.active[0].count, 3);
        assert_eq!(snap.active[0].first_seen, lost_at);
        assert_eq!(snap.active[0].detail, "the server answered HTTP 413");

        // Seven days after the last lost run it is no longer listed as active.
        let later = problems.snapshot_at(lost_at + ChronoDuration::days(7) + ChronoDuration::minutes(1));
        assert!(later.active.is_empty());
    }

    #[test]
    fn details_never_carry_an_address_and_stay_short() {
        let masked = mask_problem_detail(
            "error sending request for url (https://hooks.slack.com/services/T000/B000/SECRETVALUE):\n connection refused",
        );
        assert!(!masked.contains("hooks.slack.com"));
        assert!(!masked.contains("SECRETVALUE"));
        assert!(masked.contains("[address hidden]"));
        assert!(masked.contains("connection refused"));
        assert!(!masked.contains('\n'));

        let long = mask_problem_detail(&"x".repeat(500));
        assert_eq!(long.chars().count(), PROBLEM_DETAIL_MAX_CHARS + 3);
    }

    #[test]
    fn every_problem_kind_has_a_distinct_code_and_words() {
        let kinds = [
            ProblemKind::AlertSlackEngineering,
            ProblemKind::AlertSlackOperator,
            ProblemKind::AlertSlackCombined,
            ProblemKind::AlertWebhook,
            ProblemKind::LinearAutoCreate,
            ProblemKind::IssueRecord,
            ProblemKind::HubSync,
            ProblemKind::IngestDropped,
            ProblemKind::IngestFailed,
            ProblemKind::AuditWrite,
            ProblemKind::SettingsLoad,
            ProblemKind::CriticCheck,
            ProblemKind::Database,
            ProblemKind::RunShortened,
            ProblemKind::RunLost,
        ];
        let codes: std::collections::BTreeSet<&str> = kinds.iter().map(|k| k.code()).collect();
        assert_eq!(codes.len(), kinds.len());
        for kind in kinds {
            assert!(kind.message().ends_with('.'));
            assert!(!kind.next_step().is_empty());
        }
    }
}
