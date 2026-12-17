use serde::{Deserialize, Serialize};

use crate::Severity;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DataClassification {
    #[default]
    Standard,
    Restricted,
    Critical,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RiskTier {
    Low,
    #[default]
    Medium,
    High,
    Critical,
}

#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CriticPolicy {
    #[default]
    OnFlagOnly,
    SamplePct { pct: f64 },
    Always,
    Never,
}

#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct ContractInvariants {
    #[serde(default)]
    pub min_output_count: Option<u64>,
    #[serde(default)]
    pub max_output_count: Option<u64>,
    #[serde(default)]
    pub required_tools: Vec<String>,
    #[serde(default = "default_max_swallowed")]
    pub max_swallowed_errors: u32,
    #[serde(default)]
    pub require_pagination_exhaustion: bool,
    #[serde(default)]
    pub disallow_zero_results: bool,
}

fn default_max_swallowed() -> u32 {
    0
}

/// Runtime origin / implementation kind of an agent for L1 triage and remediation routing.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AgentType {
    #[default]
    Code,
    Prompt,
    Mcp,
    Cloud,
}

/// One extra thing a single agent is watched for, with its own risk level.
///
/// An agent still has one contract. Clauses are additional sections on that sheet.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MissionClause {
    #[serde(default)]
    pub name: String,
    pub instructions: String,
    #[serde(default)]
    pub risk_tier: RiskTier,
}

/// Optional per-agent mission contract.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct MissionContract {
    pub agent_id: String,
    pub mission: String,
    pub department: String,
    #[serde(default)]
    pub risk_tier: RiskTier,
    #[serde(default)]
    pub data_classification: DataClassification,
    #[serde(default)]
    pub invariants: ContractInvariants,
    #[serde(default)]
    pub critic_policy: CriticPolicy,
    /// Implementation category (`code | prompt | mcp | cloud`) used by L1 triage.
    #[serde(default)]
    pub agent_type: AgentType,
    /// Optional Git repository URL for code/MCP-backed agents eligible for Draft PR remediation.
    #[serde(default)]
    pub source_repo: Option<String>,
    /// Optional owning team identifier for routing escalations.
    #[serde(default)]
    pub owner_team: Option<String>,
    /// Declared list of strictly idempotent/read-only tools that would be safe to retry at runtime.
    /// Stored and returned with the contract only: no retry path reads it yet. `failuremode proxy
    /// --self-heal-retries` retries transient LLM HTTP responses and has no tool name to check.
    #[serde(default)]
    pub safe_retry_tools: Vec<String>,
    /// Additional checks on this same sheet. Each has its own instructions and risk level.
    /// The strictest risk across the sheet is what raises severity.
    #[serde(default)]
    pub clauses: Vec<MissionClause>,
}

impl MissionContract {
    pub fn should_run_critic(&self, tier1_flagged: bool, sample_roll: f64) -> bool {
        match &self.critic_policy {
            CriticPolicy::Never => false,
            CriticPolicy::Always => true,
            CriticPolicy::OnFlagOnly => tier1_flagged,
            CriticPolicy::SamplePct { pct } => {
                tier1_flagged || sample_roll < (*pct).clamp(0.0, 1.0)
            }
        }
    }

    pub fn escalate_severity(&self) -> Severity {
        match self.risk_tier {
            RiskTier::Low => Severity::Low,
            RiskTier::Medium => Severity::Medium,
            RiskTier::High => Severity::High,
            RiskTier::Critical => Severity::Critical,
        }
    }

    /// Highest risk on the sheet, including every additional clause.
    pub fn strictest_risk_tier(&self) -> RiskTier {
        let mut best = self.risk_tier;
        for clause in &self.clauses {
            if risk_rank(clause.risk_tier) > risk_rank(best) {
                best = clause.risk_tier;
            }
        }
        best
    }

    /// Primary mission plus each clause's instructions, for the critic and semantic checks.
    pub fn combined_mission_text(&self) -> String {
        let mut parts = Vec::new();
        let primary = self.mission.trim();
        if !primary.is_empty() {
            parts.push(primary.to_string());
        }
        for clause in &self.clauses {
            let instructions = clause.instructions.trim();
            if instructions.is_empty() {
                continue;
            }
            let name = clause.name.trim();
            if name.is_empty() {
                parts.push(instructions.to_string());
            } else {
                parts.push(format!("{name}: {instructions}"));
            }
        }
        parts.join("\n")
    }
}

fn risk_rank(tier: RiskTier) -> u8 {
    match tier {
        RiskTier::Low => 0,
        RiskTier::Medium => 1,
        RiskTier::High => 2,
        RiskTier::Critical => 3,
    }
}
