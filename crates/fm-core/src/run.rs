use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::{
    BaselineSnapshot, CriticVerdict, FailureCode, Finding, RunIdentity, Severity, Tier1Result,
    VerdictStatus,
};

/// The agent name the server gives the sample runs it makes. It is a label and nothing
/// more: what makes a run a sample is the mark the server sets when it builds one
/// ([`RedactedRun::sample`]), never the name. A real agent that happens to be called this is
/// an agent like any other.
pub const SAMPLE_AGENT_ID: &str = "sample-coding-agent";

/// The words every report on a sample run starts with.
pub const SAMPLE_RUN_LABEL: &str = "Sample run, not a real agent.";

/// `text` without a leading [`SAMPLE_RUN_LABEL`]. A report on a run that does not carry the
/// sample mark must not claim to be about a sample, wherever the words came from: a run
/// stored by an earlier build, or a report sent to a hub from another computer.
pub fn without_sample_label(text: &str) -> &str {
    match text.strip_prefix(SAMPLE_RUN_LABEL) {
        Some(rest) => rest.trim_start(),
        None => text,
    }
}

fn is_false(value: &bool) -> bool {
    !*value
}

/// Marker: this run has NOT been scrubbed. Must pass through a Redactor.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct UnredactedRun {
    #[serde(default = "Uuid::new_v4")]
    pub id: Uuid,
    pub identity: RunIdentity,
    #[serde(default = "Utc::now")]
    pub started_at: DateTime<Utc>,
    #[serde(default = "Utc::now")]
    pub ended_at: DateTime<Utc>,
    #[serde(default)]
    pub status: RunStatus,
    #[serde(default)]
    pub spans: Vec<Span>,
    #[serde(default)]
    pub final_output: serde_json::Value,
    #[serde(default)]
    pub output_item_count: Option<u64>,
    #[serde(default)]
    pub token_count: Option<u64>,
    #[serde(default)]
    pub mission_override: Option<String>,
    #[serde(default)]
    pub attributes: serde_json::Map<String, serde_json::Value>,
}

/// Marker: this run HAS been scrubbed. Safe for storage, sync, critic, and export.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RedactedRun {
    pub id: Uuid,
    pub identity: RunIdentity,
    pub started_at: DateTime<Utc>,
    pub ended_at: DateTime<Utc>,
    pub status: RunStatus,
    pub spans: Vec<Span>,
    pub final_output: serde_json::Value,
    #[serde(default)]
    pub output_item_count: Option<u64>,
    #[serde(default)]
    pub token_count: Option<u64>,
    #[serde(default)]
    pub mission_override: Option<String>,
    #[serde(default)]
    pub attributes: serde_json::Map<String, serde_json::Value>,
    pub redaction_summary: RedactionSummary,
    /// True for a sample run: one the server built itself, through `POST /v1/sample-runs`.
    /// It is written out so that a sample says so wherever it is shown or exported, and it
    /// is never read in: whatever arrives from outside, by any route, comes out `false`.
    /// The store keeps the mark in a column of its own and puts it back when it loads a run.
    #[serde(default, skip_deserializing, skip_serializing_if = "is_false")]
    pub sample: bool,
}

/// Compile-time proof that a value was produced by scrubbing.
/// Only `fm-redact` should construct this via `RedactedRun::from_scrubbed`.
impl RedactedRun {
    /// True for a sample run: one the server built itself. The agent name plays no part.
    pub fn is_sample(&self) -> bool {
        self.sample
    }

    /// Marks this run as a sample. Only the server's own sample builder calls this.
    pub fn mark_as_sample(&mut self) {
        self.sample = true;
    }

    /// Construct a RedactedRun from already-scrubbed fields.
    /// Callers outside `fm-redact` should not invent this; use the Redactor.
    pub fn from_scrubbed(
        unredacted: UnredactedRun,
        scrubbed_spans: Vec<Span>,
        scrubbed_output: serde_json::Value,
        scrubbed_attrs: serde_json::Map<String, serde_json::Value>,
        scrubbed_mission: Option<String>,
        summary: RedactionSummary,
    ) -> Self {
        Self {
            id: unredacted.id,
            identity: unredacted.identity,
            started_at: unredacted.started_at,
            ended_at: unredacted.ended_at,
            status: unredacted.status,
            spans: scrubbed_spans,
            final_output: scrubbed_output,
            output_item_count: unredacted.output_item_count,
            token_count: unredacted.token_count,
            mission_override: scrubbed_mission,
            attributes: scrubbed_attrs,
            redaction_summary: summary,
            sample: false,
        }
    }

    /// Re-construct a `RedactedRun` after an additional defense-in-depth scrubbing pass
    /// (for example, at central Hub ingress after a Local node already scrubbed the run).
    pub fn from_rescrubbed(
        prior: RedactedRun,
        scrubbed_spans: Vec<Span>,
        scrubbed_output: serde_json::Value,
        scrubbed_attrs: serde_json::Map<String, serde_json::Value>,
        scrubbed_mission: Option<String>,
        additional_summary: RedactionSummary,
    ) -> Self {
        let mut combined = prior.redaction_summary;
        combined.merge(additional_summary);
        Self {
            id: prior.id,
            identity: prior.identity,
            started_at: prior.started_at,
            ended_at: prior.ended_at,
            status: prior.status,
            spans: scrubbed_spans,
            final_output: scrubbed_output,
            output_item_count: prior.output_item_count,
            token_count: prior.token_count,
            mission_override: scrubbed_mission,
            attributes: scrubbed_attrs,
            redaction_summary: combined,
            sample: prior.sample,
        }
    }

    pub fn duration_ms(&self) -> i64 {
        (self.ended_at - self.started_at).num_milliseconds().max(0)
    }

    pub fn tool_call_count(&self) -> usize {
        self.spans
            .iter()
            .filter(|s| matches!(s.kind, SpanKind::Tool | SpanKind::Http))
            .count()
    }
}

/// Span attribute a capture adapter sets to `true` on a call to one of the agent's own
/// workspace tools (shell, file read, file search). A non-zero exit, a missing file, or a
/// capped listing from one of those is feedback the agent reads and acts on. It is not a
/// data source failing behind an answer, so the Tier-1 swallowed-error and pagination
/// checks leave these spans alone.
pub const LOCAL_WORKSPACE_TOOL_ATTR: &str = "failuremode.local_workspace_tool";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum RunStatus {
    #[default]
    Ok,
    Error,
    Cancelled,
    Timeout,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SpanKind {
    Llm,
    Tool,
    Http,
    Internal,
    Other,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Span {
    pub id: String,
    #[serde(default)]
    pub parent_id: Option<String>,
    pub name: String,
    pub kind: SpanKind,
    pub started_at: DateTime<Utc>,
    pub ended_at: DateTime<Utc>,
    #[serde(default)]
    pub status: SpanStatus,
    #[serde(default)]
    pub input: Option<serde_json::Value>,
    #[serde(default)]
    pub output: Option<serde_json::Value>,
    #[serde(default)]
    pub attributes: serde_json::Map<String, serde_json::Value>,
    #[serde(default)]
    pub error: Option<SpanError>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum SpanStatus {
    #[default]
    Ok,
    Error,
    Unset,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SpanError {
    pub message: String,
    #[serde(default)]
    pub code: Option<String>,
    #[serde(default)]
    pub http_status: Option<u16>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct RedactionSummary {
    pub secrets_scrubbed: u32,
    #[serde(default)]
    pub categories: Vec<String>,
    #[serde(default)]
    pub stages: Vec<String>,
    /// Images and other binary payloads replaced by a note. FailureMode keeps text only.
    #[serde(default, skip_serializing_if = "is_zero_u32")]
    pub binary_not_stored: u32,
    /// The size of those payloads, in bytes.
    #[serde(default, skip_serializing_if = "is_zero_u64")]
    pub binary_bytes_not_stored: u64,
}

fn is_zero_u32(value: &u32) -> bool {
    *value == 0
}

fn is_zero_u64(value: &u64) -> bool {
    *value == 0
}

impl RedactionSummary {
    pub fn merge(&mut self, other: RedactionSummary) {
        self.secrets_scrubbed = self.secrets_scrubbed.saturating_add(other.secrets_scrubbed);
        self.binary_not_stored = self.binary_not_stored.saturating_add(other.binary_not_stored);
        self.binary_bytes_not_stored = self
            .binary_bytes_not_stored
            .saturating_add(other.binary_bytes_not_stored);
        for cat in other.categories {
            if !self.categories.contains(&cat) {
                self.categories.push(cat);
            }
        }
        for stage in other.stages {
            if !self.stages.contains(&stage) {
                self.stages.push(stage);
            }
        }
    }
}

/// Persisted analysis result for a run.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AnalyzedRun {
    pub run: RedactedRun,
    pub tier1: Tier1Result,
    pub critic: Option<CriticVerdict>,
    pub report: RunReport,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RunReport {
    pub run_id: Uuid,
    pub status: VerdictStatus,
    pub operator: OperatorReport,
    pub engineering: EngineeringReport,
    pub generated_at: DateTime<Utc>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct OperatorReport {
    pub badge: String,
    pub what_happened: String,
    pub impact: String,
    pub next_step: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct EngineeringReport {
    pub failure_codes: Vec<FailureCode>,
    pub severity: Severity,
    pub confidence: f64,
    pub evidence_summary: String,
    pub span_ids: Vec<String>,
    pub baseline: Option<BaselineSnapshot>,
    pub tier1_findings: Vec<Finding>,
    pub critic: Option<CriticVerdict>,
    pub redaction_summary: RedactionSummary,
    pub identity: RunIdentity,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FeedbackKind {
    ConfirmFailure,
    ExpectedBehavior,
    EscalateToEngineering,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RunFeedback {
    pub run_id: Uuid,
    pub kind: FeedbackKind,
    pub note: Option<String>,
    pub actor: String,
    pub created_at: DateTime<Utc>,
}

impl UnredactedRun {
    pub fn new(identity: RunIdentity) -> Self {
        let now = Utc::now();
        Self {
            id: Uuid::new_v4(),
            identity,
            started_at: now,
            ended_at: now,
            status: RunStatus::Ok,
            spans: vec![],
            final_output: serde_json::Value::Null,
            output_item_count: None,
            token_count: None,
            mission_override: None,
            attributes: serde_json::Map::new(),
        }
    }
}
