/**
 * Exact TypeScript wire types matching `fm-core` and `fm-server` JSON serialization.
 */

export type ServerMode = "local" | "server";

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

export type RoleScope = "ingest" | "sync" | "operator" | "engineer" | "admin";

export interface AccessFlags {
  operator: boolean;
  engineering: boolean;
  admin: boolean;
  ingest: boolean;
  sync: boolean;
}

export interface SessionResponse {
  auth_required: boolean;
  authenticated: boolean;
  actor: string;
  department_id: string | null;
  scopes: RoleScope[];
  access: AccessFlags;
}

export interface ApiKeyView {
  id: string;
  name: string;
  department_id: string | null;
  scopes: RoleScope[];
  created_at: string;
  revoked_at: string | null;
}

export interface HealthResponse {
  status: string;
  mode: ServerMode;
  version: string;
  sync_enabled: boolean;
  critic_provider: string;
  /** The model the second review asks. Absent for the built-in rule check. */
  critic_model?: string | null;
  auth_required: boolean;
  system_problem_count?: number;
  system_problems?: SystemProblem[];
  system_problems_recently_resolved?: SystemProblem[];
  /** The dashboard of the team hub this companion sends its runs to. Absent without a hub. */
  hub_address?: string | null;
}

export interface SystemProblem {
  code: string;
  message: string;
  next_step: string;
  first_seen: string;
  last_seen: string;
  count: number;
  detail?: string;
  resolved_at?: string | null;
}

export interface SystemProblemsResponse {
  active: SystemProblem[];
  recently_resolved: SystemProblem[];
}

/** Whether the companion is recording new runs. A hub has no pause, so it reports `available: false`. */
export interface CaptureState {
  available: boolean;
  paused: boolean;
  paused_at: string | null;
  until: string | null;
  reason: string | null;
  not_recorded_while_paused: number;
}

export interface DailyAgentStats {
  agent_id: string;
  department_id: string;
  /** True for the row that counts FailureMode's own sample runs. */
  sample?: boolean;
  runs: number[];
  flagged: number[];
  /** Clean runs with an outside tool result checked. Absent from an older server. */
  verified?: number[];
  /** Clean runs with no outside tool result to check. Absent from an older server. */
  nothing_to_check?: number[];
}

export interface DailyTotals {
  runs: number[];
  flagged: number[];
  verified?: number[];
  nothing_to_check?: number[];
}

/**
 * Runs per day, oldest day first. Every array has one entry per day. With the split, a
 * day's runs are its flagged, verified and nothing-to-check runs added together.
 */
export interface DailyStatsResponse {
  days: string[];
  agents: DailyAgentStats[];
  totals: DailyTotals;
}

export type NotificationSummary =
  | "delivered"
  | "failed"
  | "partly_failed"
  | "none_configured"
  | "not_repeated";

export interface ChannelDelivery {
  channel: string;
  delivered: boolean;
  detail: string;
}

export interface NotificationOutcome {
  summary: NotificationSummary;
  channels: ChannelDelivery[];
  queued_for_hub?: boolean;
}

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

export interface RedactionSummary {
  secrets_scrubbed: number;
  categories: string[];
  stages: string[];
  /** Images and other binary payloads replaced by a note. Left out when there are none. */
  binary_not_stored?: number;
  /** The size of those payloads, in bytes. */
  binary_bytes_not_stored?: number;
}

/** What was left out of a run to make it fit (run attribute `failuremode.shortened`). */
export interface ShortenedRun {
  results_not_stored: number;
  bytes_not_stored: number;
}

export interface RedactedRun {
  id: string;
  identity: RunIdentity;
  /** True for a sample run FailureMode made itself. */
  sample?: boolean;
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

/** How much of a run FailureMode could look at (`tier1.coverage`). */
export interface RunCoverage {
  /** Every tool call recorded on the run. */
  tool_calls: number;
  /** Calls to outside tools whose result was read and checked. */
  inspected: number;
  /** Calls to the agent's own workspace tools (shell, file read, file search). Not checked. */
  skipped_workspace: number;
  /** Calls of any kind that arrived with no result and no error to read. */
  without_result: number;
  /** Outside results that were too large to keep, so they were not checked. */
  too_large_to_keep?: number;
  closing_message_captured: boolean;
  /** Whether this run's size was compared with earlier runs of the same job. */
  volume_baseline_applied?: boolean;
  /** Wrapped tool results that said there were more pages, which were not read. */
  pages_not_read?: number;
  /** Mission rules the built-in checker read but cannot judge. Left out when there are none. */
  mission_rules_not_checked?: string[];
  /** Why each of those rules was not checked, by rule. Left out when there are none. */
  mission_rule_reasons?: Record<string, string>;
  /** Where the rule check read its items, such as "read 6 items from a table in the agent's closing message". */
  answer_items_read?: string;
  /** Mission rules the built-in checker judged and found broken. Left out when there are none. */
  mission_rules_failed?: string[];
  /** Mission rules the built-in checker judged and found kept. Left out when there are none. */
  mission_rules_met?: string[];
  /**
   * Where the number of results came from, when the contract limits it and the answer
   * gives no list to count. Left out otherwise.
   */
  result_count_basis?: string;
}

export interface Tier1Result {
  findings: Finding[];
  baseline_snapshot: BaselineSnapshot | null;
  should_escalate_to_critic: boolean;
  /** Absent on runs analyzed before coverage was recorded. */
  coverage?: RunCoverage | null;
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

export interface RunSummary {
  run_id: string;
  identity: RunIdentity;
  /** True for a sample run FailureMode made itself. Never set by a run from an agent. */
  sample?: boolean;
  started_at: string;
  ended_at: string;
  duration_ms: number;
  run_status: RunStatus;
  verdict_status: VerdictStatus;
  badge: string;
  operator_what_happened: string;
  failure_codes: FailureCode[];
  severity: Severity;
  confidence: number;
  output_item_count: number | null;
  secrets_scrubbed: number;
  has_critic: boolean;
  feedback_count: number;
  /**
   * How much of the run was checked. Absent on a run recorded before this was counted, and
   * on every run from a server too old to send it.
   */
  coverage?: RunCoverage | null;
}

export interface ListRunsParams {
  department_id?: string;
  user_id?: string;
  agent_id?: string;
  host_id?: string;
  deployment_mode?: DeploymentMode | "";
  status?: VerdictStatus | "";
  limit?: number;
  offset?: number;
}

export interface ListRunsResponse {
  runs: RunSummary[];
  total: number;
}

export interface RunFeedback {
  run_id: string;
  kind: FeedbackKind;
  note: string | null;
  actor: string;
  created_at: string;
}

export interface AddFeedbackRequest {
  kind: FeedbackKind;
  note?: string;
  actor?: string;
}

export interface RunDetailResponse {
  analyzed: AnalyzedRun;
  feedback: RunFeedback[];
}

export interface IncidentBundleJson {
  schema_version?: string;
  run_id: string;
  status: VerdictStatus;
  generated_at: string;
  operator?: OperatorReport;
  engineering: EngineeringReport;
  run?: RedactedRun;
  tier1?: Tier1Result;
  critic?: CriticVerdict | null;
  bundle?: unknown;
}

export interface ContractInvariants {
  min_output_count?: number | null;
  max_output_count?: number | null;
  required_tools: string[];
  max_swallowed_errors: number;
  require_pagination_exhaustion: boolean;
  disallow_zero_results: boolean;
}

export type AgentType = "code" | "prompt" | "mcp" | "cloud";

export interface MissionClause {
  name: string;
  instructions: string;
  risk_tier: RiskTier;
}

export interface MissionContract {
  agent_id: string;
  mission: string;
  department: string;
  risk_tier: RiskTier;
  data_classification: DataClassification;
  invariants: ContractInvariants;
  critic_policy: CriticPolicy;
  agent_type?: AgentType;
  source_repo?: string | null;
  owner_team?: string | null;
  safe_retry_tools?: string[];
  clauses?: MissionClause[];
}

export type ScrubRuleKind = "field_name" | "prefix" | "phrase" | "url";

export interface PublicScrubRule {
  id: string;
  label: string;
  kind: ScrubRuleKind | string;
  summary: string;
  placeholder: string;
}

export interface ListContractsResponse {
  contracts: MissionContract[];
}

export interface AgentFleetSummary {
  agent_id: string;
  department_id: string;
  /** True for the row that counts FailureMode's own sample runs. */
  sample?: boolean;
  deployment_modes: DeploymentMode[];
  hosts: string[];
  total_runs: number;
  /** Every run with a clean verdict: verified plus nothing to check. */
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
  /** Every run with a clean verdict: verified plus nothing to check. */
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

export interface AuditEvent {
  id: string;
  seq: number;
  timestamp: string;
  actor: string;
  department_id: string | null;
  action: string;
  resource_type: string;
  resource_id: string;
  details: unknown;
  prev_hash: string;
  hash: string;
}

export interface AuditListResponse {
  events: AuditEvent[];
  chain_valid: boolean;
}

export interface SyncFlushReport {
  attempted: number;
  synced: number;
  failed: number;
}

export type IssueStatus = "open" | "resolved" | "ignored";

export type TriageClassification =
  | "upstream_outage"
  | "instruction_drift"
  | "code_regression"
  | "needs_investigation";

export interface TrackedIssue {
  fingerprint: string;
  department_id: string;
  agent_id: string;
  primary_failure_code: FailureCode | null;
  offending_tool: string;
  occurrence_count: number;
  highest_severity: Severity;
  latest_status: VerdictStatus;
  status: IssueStatus;
  resolution_note?: string | null;
  resolved_at?: string | null;
  triage_classification?: TriageClassification | null;
  triage_note?: string | null;
  draft_pr_url?: string | null;
  first_seen: string;
  last_seen: string;
  affected_users: string[];
  affected_hosts: string[];
  latest_run_id: string;
  operator_summary: string;
}

export interface InboxEscalation {
  run_id: string;
  note?: string | null;
  actor: string;
  created_at: string;
  user_id: string;
  run_verdict: VerdictStatus;
  notification?: NotificationOutcome | null;
}

export interface SimilarGroup {
  key: string;
  failure_code: FailureCode | null;
  offending_tool: string;
  label: string;
  fingerprints: string[];
  agents: string[];
  departments: string[];
  total_occurrences: number;
  open_count: number;
}

export interface ListIssuesResponse {
  issues: TrackedIssue[];
  total: number;
  escalations?: Record<string, InboxEscalation[]>;
  needs_attention?: string[];
  similar_groups?: SimilarGroup[];
}

export interface TriageRecommendation {
  fingerprint: string;
  classification: TriageClassification;
  suppress_engineering_page: boolean;
  correlated_agent_count: number;
  agent_type: AgentType;
  target_repo: string | null;
  owner_team: string | null;
  can_open_draft_pr: boolean;
  active_draft_pr_url: string | null;
  summary: string;
  suggested_instruction_patch: string | null;
  remediation_steps: string[];
}

export interface SuppressionRule {
  id: string;
  department_id: string;
  agent_id: string;
  failure_code: FailureCode;
  tool_name: string | null;
  reason: string;
  created_by: string;
  created_at: string;
}

export interface ContractProposal {
  agent_id: string;
  department: string;
  proposed_contract: MissionContract;
  rationale: string[];
}

export interface SlackTemplateConfig {
  header_prefix: string;
  show_impact: boolean;
  show_next_step: boolean;
  show_action_buttons: boolean;
  custom_footer: string;
}

export interface PublicIntegrationSettings {
  slack_webhook_configured: boolean;
  slack_operator_webhook_configured: boolean;
  slack_engineering_webhook_configured: boolean;
  slack_signing_secret_configured: boolean;
  slack_template: SlackTemplateConfig;
  dashboard_url: string | null;
  linear_api_key_configured: boolean;
  linear_team_id: string | null;
  linear_project_id: string | null;
  linear_auto_create: boolean;
  desktop_notifications_enabled: boolean;
  /** Clicking a desktop notification opens its run. Absent on a server from before it existed. */
  notification_click_opens_run?: boolean;
  /** The model attached as second review. Absent on a server from before it existed. */
  second_look_enabled?: boolean;
  second_look_provider?: string | null;
  second_look_model?: string | null;
  second_look_url?: string | null;
  second_look_key_configured?: boolean;
  second_look_every_run?: boolean;
  /** A model was chosen when FailureMode was started, and that one stays in charge. */
  second_look_set_at_start?: boolean;
}

export interface UpdateSettingsPayload {
  slack_webhook_url?: string;
  slack_operator_webhook_url?: string;
  slack_engineering_webhook_url?: string;
  slack_signing_secret?: string;
  slack_template?: SlackTemplateConfig;
  dashboard_url?: string;
  linear_api_key?: string;
  linear_team_id?: string;
  linear_project_id?: string;
  linear_auto_create?: boolean;
  desktop_notifications_enabled?: boolean;
  notification_click_opens_run?: boolean;
  second_look_enabled?: boolean;
  second_look_provider?: string;
  second_look_model?: string;
  second_look_url?: string;
  second_look_api_key?: string;
  second_look_every_run?: boolean;
}

export interface LinearTeamSummary {
  id: string;
  key: string;
  name: string;
}

export interface LinearConnectionTest {
  connected: boolean;
  viewer_name: string;
  teams: LinearTeamSummary[];
}

export interface LinearCreatedIssue {
  id: string;
  identifier: string;
  url: string;
  title: string;
}

export interface StorageStatsResponse {
  storage: {
    db_size_bytes: number;
    run_count: number;
    pending_outbox_count: number;
    audit_event_count: number;
    journal_mode: string;
  };
  ingest_queue: {
    capacity: number;
    queue_depth: number;
    enqueued: number;
    processed: number;
    dropped_oldest: number;
    failed: number;
  };
}
