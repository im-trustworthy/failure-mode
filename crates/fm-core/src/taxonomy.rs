use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

/// Machine-readable silent-failure taxonomy.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum FailureCode {
    SilentPaginationTruncation,
    SwallowedToolError,
    BaselineVolumeDrop,
    SemanticConstraintDrift,
    ContractInvariantViolation,
    ZeroResultAnomaly,
    PrematureTermination,
    Unknown,
}

impl FailureCode {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::SilentPaginationTruncation => "SILENT_PAGINATION_TRUNCATION",
            Self::SwallowedToolError => "SWALLOWED_TOOL_ERROR",
            Self::BaselineVolumeDrop => "BASELINE_VOLUME_DROP",
            Self::SemanticConstraintDrift => "SEMANTIC_CONSTRAINT_DRIFT",
            Self::ContractInvariantViolation => "CONTRACT_INVARIANT_VIOLATION",
            Self::ZeroResultAnomaly => "ZERO_RESULT_ANOMALY",
            Self::PrematureTermination => "PREMATURE_TERMINATION",
            Self::Unknown => "UNKNOWN",
        }
    }

    pub fn operator_label(&self) -> &'static str {
        match self {
            Self::SilentPaginationTruncation => "Incomplete results",
            Self::SwallowedToolError => "Hidden tool error",
            Self::BaselineVolumeDrop => "Unexpectedly low output",
            Self::SemanticConstraintDrift => "Missed a requirement",
            Self::ContractInvariantViolation => "Broke a stated rule",
            Self::ZeroResultAnomaly => "Empty when it shouldn't be",
            Self::PrematureTermination => "Stopped too early",
            Self::Unknown => "Possible silent failure",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Severity {
    Info,
    Low,
    #[default]
    Medium,
    High,
    Critical,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum VerdictStatus {
    Healthy,
    Caveat,
    SilentFailure,
}

impl VerdictStatus {
    /// The name a person reads for this verdict. Everything that shows a verdict takes it
    /// from here, by status, so a run stored under an older name is shown with this one.
    pub fn badge(&self) -> &'static str {
        match self {
            Self::Healthy => "Verified",
            Self::Caveat => "Needs review",
            Self::SilentFailure => "Silent Failure Detected",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Finding {
    pub code: FailureCode,
    pub severity: Severity,
    pub confidence: f64,
    pub message: String,
    #[serde(default)]
    pub span_ids: Vec<String>,
    #[serde(default)]
    pub evidence: serde_json::Value,
}

/// How much of a run FailureMode could look at. A verdict is only as good as this.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RunCoverage {
    /// Every tool call recorded on the run.
    pub tool_calls: u64,
    /// Calls to outside tools whose result was read and checked.
    pub inspected: u64,
    /// Calls to the agent's own workspace tools (shell, file read, file search). Their
    /// failures are feedback to the agent, so they are not checked as hidden errors.
    pub skipped_workspace: u64,
    /// Calls of any kind that arrived with no result and no error to read.
    pub without_result: u64,
    /// Whether the agent's closing message was captured.
    pub closing_message_captured: bool,
    /// Whether this run's size was compared with earlier runs of the same job.
    #[serde(default)]
    pub volume_baseline_applied: bool,
    /// Mission rules the offline rule checker read but cannot judge.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub mission_rules_not_checked: Vec<String>,
    /// Why each rule in `mission_rules_not_checked` was not checked, keyed by the rule.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub mission_rule_reasons: BTreeMap<String, String>,
    /// What was read from the agent's answer to judge the mission rules, when the answer
    /// is text that holds a list. For example `read 12 items from a table in the agent's
    /// closing message`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub answer_items_read: Option<String>,
    /// Mission rules the built-in checker judged and found broken on this run.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub mission_rules_failed: Vec<String>,
    /// Mission rules the built-in checker judged and found kept on this run.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub mission_rules_met: Vec<String>,
    /// Where the number of results came from, when the contract limits it and the answer
    /// gives no list to count: a total the answer states, or the last outside tool result.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub result_count_basis: Option<String>,
    /// Tool results that said there were more pages, on a run the cut-off check does not
    /// judge (one tool result recorded by `failuremode wrap`). Counted so the run's sentence
    /// does not say it found no cut-off results.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub pages_not_read: u64,
    /// Results of outside tools that were too large to keep, so a note stands in their
    /// place and their text was not checked. They are not counted in `inspected`.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub too_large_to_keep: u64,
}

fn is_zero(n: &u64) -> bool {
    *n == 0
}

impl RunCoverage {
    /// Tool calls were recorded, but not one result and no closing message came with them.
    pub fn nothing_visible(&self) -> bool {
        self.tool_calls > 0
            && self.without_result >= self.tool_calls
            && !self.closing_message_captured
    }

    /// There was no outside tool result to check, for example a run of workspace tools only.
    pub fn nothing_to_inspect(&self) -> bool {
        self.inspected == 0
    }

    /// One plain sentence for a report.
    pub fn plain_summary(&self) -> String {
        let calls = |n: u64| if n == 1 { "tool call" } else { "tool calls" };
        let mut parts = vec![format!(
            "FailureMode recorded {} {}",
            self.tool_calls,
            calls(self.tool_calls)
        )];
        parts.push(format!("checked the results of {}", self.inspected));
        if self.skipped_workspace > 0 {
            parts.push(format!(
                "left out {} to the agent's own workspace tools",
                self.skipped_workspace
            ));
        }
        if self.without_result > 0 {
            parts.push(format!("got no result for {}", self.without_result));
        }
        if self.too_large_to_keep > 0 {
            parts.push(format!(
                "could not keep the results of {} because they were too large",
                self.too_large_to_keep
            ));
        }
        let closing = if self.closing_message_captured {
            "The agent's closing message was captured."
        } else {
            "The agent's closing message was not captured."
        };
        format!("{}. {}", join_plainly(&parts), closing)
    }
}

fn join_plainly(parts: &[String]) -> String {
    match parts {
        [] => String::new(),
        [one] => one.clone(),
        [first, second] => format!("{first} and {second}"),
        [first, middle @ .., last] => format!("{first}, {}, and {last}", middle.join(", ")),
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Tier1Result {
    pub findings: Vec<Finding>,
    pub baseline_snapshot: Option<BaselineSnapshot>,
    pub should_escalate_to_critic: bool,
    /// How much of the run could be checked. Absent on runs analyzed before this was recorded.
    #[serde(default)]
    pub coverage: Option<RunCoverage>,
}

impl Tier1Result {
    pub fn healthy() -> Self {
        Self {
            findings: vec![],
            baseline_snapshot: None,
            should_escalate_to_critic: false,
            coverage: None,
        }
    }

    pub fn worst_status(&self) -> VerdictStatus {
        if self.findings.is_empty() {
            return VerdictStatus::Healthy;
        }
        let has_high = self.findings.iter().any(|f| {
            matches!(f.severity, Severity::High | Severity::Critical)
        });
        if has_high {
            VerdictStatus::SilentFailure
        } else {
            VerdictStatus::Caveat
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BaselineSnapshot {
    pub metric: String,
    pub observed: f64,
    pub median: f64,
    pub mad: f64,
    pub modified_z: f64,
    pub sample_size: usize,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CriticVerdict {
    pub status: VerdictStatus,
    pub failure_codes: Vec<FailureCode>,
    pub confidence: f64,
    pub operator_summary: String,
    pub engineering_diagnosis: String,
    #[serde(default)]
    pub offending_span_ids: Vec<String>,
    pub provider: String,
}
