/**
 * Exact TypeScript wire types matching `fm-core` and `fm-server` JSON serialization.
 */

export type DeploymentMode = "local" | "cloud" | "hub_synced";

export type RunStatus = "ok" | "error" | "cancelled" | "timeout";

export type SpanKind = "llm" | "tool" | "http" | "internal" | "other";

export type SpanStatus = "ok" | "error" | "unset";

export type VerdictStatus = "healthy" | "caveat" | "silent_failure";

export type Severity = "info" | "low" | "medium" | "high" | "critical";

export type FailureCode =
  | "SILENT_PAGINATION_TRUNCATION"
  | "SWALLOWED_TOOL_ERROR"
  | "BASELINE_VOLUME_DROP"
  | "SEMANTIC_CONSTRAINT_DRIFT"
  | "CONTRACT_INVARIANT_VIOLATION"
  | "ZERO_RESULT_ANOMALY"
  | "PREMATURE_TERMINATION"
  | "UNKNOWN";

export type DataClassification = "standard" | "restricted" | "critical";

export type RiskTier = "low" | "medium" | "high" | "critical";

export type CriticPolicy =
  | "on_flag_only"
  | "always"
  | "never"
  | { sample_pct: { pct: number } };

export type FeedbackKind =
  | "confirm_failure"
  | "expected_behavior"
  | "escalate_to_engineering";

export interface RunIdentity {
  department_id: string;
  user_id: string;
  host_id: string;
  agent_id: string;
  deployment_mode: DeploymentMode;
  agent_version?: string | null;
  model?: string | null;
}

export interface SpanError {
  message: string;
  code?: string | null;
  http_status?: number | null;
}

export interface Span {
  id: string;
  parent_id?: string | null;
  name: string;
  kind: SpanKind;
  started_at: string;
  ended_at: string;
  status: SpanStatus;
  input?: unknown;
  output?: unknown;
  attributes: Record<string, unknown>;
  error?: SpanError | null;
}

export interface UnredactedRun {
  id: string;
  identity: RunIdentity;
  started_at: string;
  ended_at: string;
  status: RunStatus;
  spans: Span[];
  final_output: unknown;
  output_item_count?: number | null;
  token_count?: number | null;
  mission_override?: string | null;
  attributes: Record<string, unknown>;
}

export interface RedactionSummary {
  secrets_scrubbed: number;
  categories: string[];
  stages: string[];
}

export interface RedactedRun {
  id: string;
  identity: RunIdentity;
  started_at: string;
  ended_at: string;
  status: RunStatus;
  spans: Span[];
  final_output: unknown;
  output_item_count?: number | null;
  token_count?: number | null;
  mission_override?: string | null;
  attributes: Record<string, unknown>;
  redaction_summary: RedactionSummary;
}

export interface Finding {
  code: FailureCode;
  severity: Severity;
  confidence: number;
  message: string;
  span_ids: string[];
  evidence: unknown;
}

export interface BaselineSnapshot {
  metric: string;
  observed: number;
  median: number;
  mad: number;
  modified_z: number;
  sample_size: number;
}

export interface Tier1Result {
  findings: Finding[];
  baseline_snapshot: BaselineSnapshot | null;
  should_escalate_to_critic: boolean;
}

export interface CriticVerdict {
  status: VerdictStatus;
  failure_codes: FailureCode[];
  confidence: number;
  operator_summary: string;
  engineering_diagnosis: string;
  offending_span_ids: string[];
  provider: string;
}

export interface OperatorReport {
  badge: string;
  what_happened: string;
  impact: string;
  next_step: string;
}

export interface EngineeringReport {
  failure_codes: FailureCode[];
  severity: Severity;
  confidence: number;
  evidence_summary: string;
  span_ids: string[];
  baseline: BaselineSnapshot | null;
  tier1_findings: Finding[];
  critic: CriticVerdict | null;
  redaction_summary: RedactionSummary;
  identity: RunIdentity;
}

export interface RunReport {
  run_id: string;
  status: VerdictStatus;
  operator: OperatorReport;
  engineering: EngineeringReport;
  generated_at: string;
}

export interface AnalyzedRun {
  run: RedactedRun;
  tier1: Tier1Result;
  critic: CriticVerdict | null;
  report: RunReport;
}

export interface ContractInvariants {
  min_output_count?: number | null;
  max_output_count?: number | null;
  required_tools?: string[];
  max_swallowed_errors?: number;
  require_pagination_exhaustion?: boolean;
  disallow_zero_results?: boolean;
}

export interface MissionContract {
  agent_id: string;
  mission: string;
  department: string;
  risk_tier?: RiskTier;
  data_classification?: DataClassification;
  invariants?: ContractInvariants;
  critic_policy?: CriticPolicy;
}

export interface RunFeedback {
  run_id: string;
  kind: FeedbackKind;
  note: string | null;
  actor: string;
  created_at: string;
}

export interface AgentFleetSummary {
  agent_id: string;
  department_id: string;
  deployment_modes: DeploymentMode[];
  hosts: string[];
  total_runs: number;
  /** Every run with a clean verdict: `verified_runs` plus `nothing_to_check_runs`. */
  healthy_runs: number;
  /** Clean runs with an outside tool result checked. Absent from an older server. */
  verified_runs?: number;
  /** Clean runs with no outside tool result to check. Absent from an older server. */
  nothing_to_check_runs?: number;
  caveat_runs: number;
  silent_failure_runs: number;
  secrets_scrubbed: number;
  avg_output_count: number | null;
  last_seen_at: string;
}

export interface FailureCodeCount {
  code: FailureCode;
  count: number;
}

export interface FleetSummary {
  total_runs: number;
  /** Every run with a clean verdict: `verified_runs` plus `nothing_to_check_runs`. */
  healthy_runs: number;
  /** Clean runs with an outside tool result checked. Absent from an older server. */
  verified_runs?: number;
  /** Clean runs with no outside tool result to check. Absent from an older server. */
  nothing_to_check_runs?: number;
  caveat_runs: number;
  silent_failure_runs: number;
  total_secrets_scrubbed: number;
  unique_agents: number;
  unique_hosts: number;
  local_runs: number;
  cloud_runs: number;
  hub_synced_runs: number;
  top_failure_codes: FailureCodeCount[];
  agents: AgentFleetSummary[];
}

export interface SyncFlushReport {
  attempted: number;
  synced: number;
  failed: number;
}

export interface OtlpIngestResponse {
  accepted: number;
  runs: AnalyzedRun[];
}

export interface CustomRedactionRule {
  name: string;
  pattern: string | RegExp;
  placeholder: string;
}

/** A run FailureMode stored and checked. `report` holds the verdict. */
export interface RecordedRunResult {
  recorded: true;
  paused: false;
  queued: false;
  analyzed: AnalyzedRun;
  report: RunReport;
  status: VerdictStatus;
  transport: "native" | "otlp";
  edge_redaction?: RedactionSummary;
  caveat: string;
}

/**
 * A run FailureMode answered without storing a report for it. This is a normal answer, not
 * an error: `paused` means capture is paused on the companion and the run was dropped;
 * `queued` means the server accepted the run and will check it shortly.
 */
export interface NotRecordedRunResult {
  recorded: false;
  paused: boolean;
  queued: boolean;
  analyzed: null;
  report: null;
  /** `"paused"`, `"queued"`, or `"not_recorded"` when the server gave another reason. */
  status: "paused" | "queued" | "not_recorded";
  /** One plain sentence saying why there is no report. */
  message: string;
  transport: "native" | "otlp";
  edge_redaction?: RedactionSummary;
  /** The same sentence as `message`, so code that prints `caveat` keeps working. */
  caveat: string;
}

/** What `submitRun` and `RunTracker.finish` resolve with. Check `recorded` before `report`. */
export type RunFinishResult = RecordedRunResult | NotRecordedRunResult;
