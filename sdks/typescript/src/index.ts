/**
 * `@failuremode/sdk` — Thin TypeScript SDK for FailureMode silent-failure
 * detection, edge secret redaction, OTLP GenAI serialization, and inline
 * operator caveats.
 */

export {
  BIP39_ENGLISH_WORDS,
  isBip39Word,
  PLACEHOLDER_SEED_PHRASE,
  redactBip39Phrases,
} from "./bip39.js";

export {
  DEFAULT_SENSITIVE_FIELD_NAMES,
  EdgeRedactor,
  PLACEHOLDER_API_KEY,
  PLACEHOLDER_BEARER_TOKEN,
  PLACEHOLDER_BTC_WIF_KEY,
  PLACEHOLDER_CREDIT_CARD,
  PLACEHOLDER_EMAIL,
  PLACEHOLDER_EVM_PRIVKEY,
  PLACEHOLDER_JWT,
  PLACEHOLDER_PEM_PRIVKEY,
  PLACEHOLDER_RPC_KEY,
  PLACEHOLDER_SENSITIVE_FIELD,
  PLACEHOLDER_SOLANA_PRIVKEY,
  PLACEHOLDER_SSN,
  PLACEHOLDER_URL_CREDENTIALS,
  type EdgeRedactorOptions,
} from "./redactor.js";

export { encodeRunToOtlp, isoToUnixNanoString, runIdToTraceId } from "./otlp.js";

export { formatOperatorCaveat, type FormatOperatorCaveatOptions } from "./caveat.js";

export {
  createClaudeAgentHooks,
  FailureModeClient,
  FailureModeError,
  RunTracker,
  wrapAgent,
  type ClaudeAgentHooks,
  type ClaudeHookCallback,
  type ClaudeToolHookInput,
  type FailureModeConfig,
  type GetReportOptions,
  type LlmSpanInput,
  type ResolvedTarget,
  type SpanInput,
  type StartRunOptions,
  type StrictWrapAgentResult,
  type SubmitRunOptions,
  type WrapAgentOptions,
  type WrapAgentResult,
} from "./client.js";

export type {
  AgentFleetSummary,
  AnalyzedRun,
  BaselineSnapshot,
  ContractInvariants,
  CriticPolicy,
  CriticVerdict,
  CustomRedactionRule,
  DataClassification,
  DeploymentMode,
  EngineeringReport,
  FailureCode,
  FailureCodeCount,
  FeedbackKind,
  Finding,
  FleetSummary,
  MissionContract,
  NotRecordedRunResult,
  OperatorReport,
  OtlpIngestResponse,
  RecordedRunResult,
  RedactedRun,
  RedactionSummary,
  RiskTier,
  RunFeedback,
  RunFinishResult,
  RunIdentity,
  RunReport,
  RunStatus,
  Severity,
  Span,
  SpanError,
  SpanKind,
  SpanStatus,
  SyncFlushReport,
  Tier1Result,
  UnredactedRun,
  VerdictStatus,
} from "./types.js";
