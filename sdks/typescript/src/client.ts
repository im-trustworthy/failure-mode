/**
 * Thin zero-dependency TypeScript client for FailureMode Local & Hub servers.
 */

import { randomBytes, randomUUID } from "node:crypto";
import os from "node:os";
import { formatOperatorCaveat } from "./caveat.js";
import {
  announceOnce,
  clearAnnouncements,
  describeReportingFailure,
  PAUSED_NOTICE,
  QUEUED_MESSAGE,
} from "./notices.js";
import { encodeRunToOtlp } from "./otlp.js";
import { EdgeRedactor } from "./redactor.js";
import type {
  AnalyzedRun,
  CustomRedactionRule,
  DeploymentMode,
  FeedbackKind,
  FleetSummary,
  MissionContract,
  NotRecordedRunResult,
  RecordedRunResult,
  RedactionSummary,
  RunFeedback,
  RunFinishResult,
  RunIdentity,
  RunStatus,
  Span,
  SpanError,
  SpanKind,
  SpanStatus,
  SyncFlushReport,
  UnredactedRun,
} from "./types.js";

const DEFAULT_ENDPOINT = "http://127.0.0.1:4318";
const DEFAULT_TIMEOUT_MS = 30_000;

export interface FailureModeConfig {
  agentId: string;
  departmentId?: string;
  userId?: string;
  hostId?: string;
  deploymentMode?: DeploymentMode;
  agentVersion?: string;
  model?: string;
  endpoint?: string;
  apiKey?: string;
  transport?: "native" | "otlp";
  edgeRedact?: boolean;
  customRedactionRules?: CustomRedactionRule[];
  printOperatorCaveat?: boolean;
  printVerifiedCaveat?: boolean;
  /**
   * Whether `wrapAgent` fails open (defaults to `true`). When on, a failure to report a
   * run that the agent completed never fails the wrapped call: it resolves with the agent's
   * output, `analysis: null` and `recorded: false`, and says so once through `caveatWriter`.
   * Set to `false` to make a reporting failure throw. Can be overridden per `wrapAgent`
   * call. `submitRun` and `RunTracker.finish` always throw on a reporting failure.
   *
   * A paused FailureMode is not a reporting failure in either mode: nothing throws.
   */
  failOpen?: boolean;
  /** Optional custom fetch implementation (defaults to global `fetch`). */
  fetch?: typeof globalThis.fetch;
  /** Request timeout in milliseconds (defaults to 30000). */
  timeoutMs?: number;
  /**
   * Optional sink for printed operator caveats and for the one-line notices the SDK writes
   * when a run was not recorded (defaults to `console.error`).
   */
  caveatWriter?: (banner: string) => void;
}

export interface ResolvedTarget {
  endpoint: string;
  deploymentMode: DeploymentMode;
}

export interface StartRunOptions {
  id?: string;
  missionOverride?: string;
  attributes?: Record<string, unknown>;
  transport?: "native" | "otlp";
  edgeRedact?: boolean;
}

export interface SubmitRunOptions {
  transport?: "native" | "otlp";
  edgeRedact?: boolean;
}

export interface WrapAgentOptions<TOutput> {
  missionOverride?: string;
  attributes?: Record<string, unknown>;
  transport?: "native" | "otlp";
  edgeRedact?: boolean;
  extractOutputItemCount?: (output: TOutput) => number | undefined;
  extractFinalOutput?: (output: TOutput) => unknown;
  /** Overrides the client's `failOpen` default for this wrapped agent. */
  failOpen?: boolean;
}

/**
 * Result of a wrapped agent call in the default fail-open mode. `analysis` is the report
 * when FailureMode recorded the run, and `null` whenever it did not: `paused` says capture
 * is paused, `queued` says the server will check the run shortly, and neither means the run
 * could not be reported at all.
 */
export interface WrapAgentResult<TOutput> {
  output: TOutput;
  analysis: RecordedRunResult | null;
  recorded: boolean;
  paused: boolean;
  queued: boolean;
}

/**
 * Result of a wrapped agent call made with `failOpen: false`: reporting failures throw, so
 * `analysis` is never `null`. Check `recorded` before reading `analysis.report`: a paused
 * FailureMode answers without a report and does not throw.
 */
export interface StrictWrapAgentResult<TOutput> {
  output: TOutput;
  analysis: RunFinishResult;
  recorded: boolean;
  paused: boolean;
  queued: boolean;
}

export interface SpanInput {
  id?: string;
  parent_id?: string | null;
  name: string;
  kind: SpanKind;
  started_at?: string | Date;
  ended_at?: string | Date;
  status?: SpanStatus;
  input?: unknown;
  output?: unknown;
  attributes?: Record<string, unknown>;
  error?: SpanError | null;
}

export interface LlmSpanInput {
  id?: string;
  parent_id?: string | null;
  name?: string;
  model?: string;
  started_at?: string | Date;
  ended_at?: string | Date;
  status?: SpanStatus;
  prompt?: unknown;
  completion?: unknown;
  input?: unknown;
  output?: unknown;
  inputTokens?: number;
  outputTokens?: number;
  totalTokens?: number;
  attributes?: Record<string, unknown>;
  error?: SpanError | null;
}

export interface GetReportOptions {
  audience?: "operator" | "engineering" | "both";
  format?: "json" | "markdown" | "cli";
}

export interface ClaudeToolHookInput {
  tool_name?: string;
  toolName?: string;
  name?: string;
  tool_input?: unknown;
  toolInput?: unknown;
  input?: unknown;
  tool_response?: unknown;
  toolResponse?: unknown;
  tool_output?: unknown;
  output?: unknown;
  result?: unknown;
  tool_use_id?: string;
  toolUseId?: string;
  is_error?: boolean;
  isError?: boolean;
  error?: unknown;
  is_interrupt?: boolean;
  [key: string]: unknown;
}

export type ClaudeHookCallback = (
  input: ClaudeToolHookInput,
  toolUseId?: string | null,
  context?: unknown,
) => Promise<Record<string, unknown>>;

export interface ClaudeAgentHooks {
  PreToolUse: ClaudeHookCallback;
  PostToolUse: ClaudeHookCallback;
  PostToolUseFailure: ClaudeHookCallback;
}

export class FailureModeError extends Error {
  readonly status?: number;
  readonly body?: string;
  readonly url?: string;
  /** True when the server answered with success but the SDK could not read the answer. */
  readonly unreadable: boolean;

  constructor(
    message: string,
    opts?: { status?: number; body?: string; url?: string; unreadable?: boolean },
  ) {
    super(message);
    this.name = "FailureModeError";
    this.status = opts?.status;
    this.body = opts?.body;
    this.url = opts?.url;
    this.unreadable = opts?.unreadable ?? false;
  }
}

function isObject(value: unknown): value is Record<string, unknown> {
  return typeof value === "object" && value !== null && !Array.isArray(value);
}

function looksAnalyzed(value: unknown): value is AnalyzedRun {
  return isObject(value) && isObject(value.report) && typeof value.report.status === "string";
}

function nonEmpty(value: string | undefined): string | undefined {
  if (typeof value !== "string") {
    return undefined;
  }
  const trimmed = value.trim();
  return trimmed.length > 0 ? trimmed : undefined;
}

function trimTrailingSlash(url: string): string {
  return url.replace(/\/+$/, "");
}

function toIsoTimestamp(value?: string | Date): string {
  if (!value) {
    return new Date().toISOString();
  }
  return value instanceof Date ? value.toISOString() : value;
}

function generateSpanId(): string {
  return randomBytes(8).toString("hex");
}

function extractSpanError(err: unknown): SpanError {
  if (err instanceof Error) {
    const rec = err as unknown as Record<string, unknown>;
    const rawCode = rec.code;
    const rawHttp = rec.http_status ?? rec.httpStatus ?? rec.status ?? rec.statusCode;
    return {
      message: err.message || err.name || "error",
      code:
        typeof rawCode === "string" || typeof rawCode === "number" ? String(rawCode) : null,
      http_status:
        typeof rawHttp === "number" && Number.isInteger(rawHttp) && rawHttp >= 100 && rawHttp <= 599
          ? rawHttp
          : null,
    };
  }
  if (err && typeof err === "object") {
    const rec = err as Record<string, unknown>;
    const rawMsg = rec.message ?? rec.error;
    const rawCode = rec.code;
    const rawHttp = rec.http_status ?? rec.httpStatus ?? rec.status ?? rec.statusCode;
    return {
      message: typeof rawMsg === "string" && rawMsg.trim() ? rawMsg : JSON.stringify(err),
      code:
        typeof rawCode === "string" || typeof rawCode === "number" ? String(rawCode) : null,
      http_status:
        typeof rawHttp === "number" && Number.isInteger(rawHttp) && rawHttp >= 100 && rawHttp <= 599
          ? rawHttp
          : null,
    };
  }
  return {
    message: typeof err === "string" && err.trim() ? err : String(err ?? "unknown error"),
    code: null,
    http_status: null,
  };
}

export class RunTracker {
  readonly runId: string;
  private readonly client: FailureModeClient;
  private readonly identity: RunIdentity;
  private readonly startedAt: string;
  private readonly spans: Span[] = [];
  private readonly attributes: Record<string, unknown>;
  private readonly missionOverride?: string;
  private readonly transport?: "native" | "otlp";
  private readonly edgeRedact?: boolean;
  private outputItemCount?: number;
  private explicitTokenCount?: number;
  private accumulatedTokens = 0;
  private hasAccumulatedTokens = false;

  constructor(
    client: FailureModeClient,
    identity: RunIdentity,
    opts?: StartRunOptions,
  ) {
    this.client = client;
    this.runId = opts?.id ?? randomUUID();
    this.identity = { ...identity };
    this.startedAt = new Date().toISOString();
    this.missionOverride = opts?.missionOverride;
    this.attributes = { ...(opts?.attributes ?? {}) };
    this.transport = opts?.transport;
    this.edgeRedact = opts?.edgeRedact;
  }

  getIdentity(): RunIdentity {
    return { ...this.identity };
  }

  getSpans(): readonly Span[] {
    return this.spans;
  }

  /**
   * Executes an async tool function and automatically records a `"tool"` span
   * capturing timing, input, output, attributes, and any thrown error.
   */
  async traceTool<T>(
    name: string,
    input: unknown,
    fn: () => Promise<T>,
    attrs?: Record<string, unknown>,
  ): Promise<T> {
    const startedAt = new Date().toISOString();
    const spanAttrs: Record<string, unknown> = { ...(attrs ?? {}) };

    try {
      const result = await fn();
      const endedAt = new Date().toISOString();
      this.recordSpan({
        name,
        kind: "tool",
        started_at: startedAt,
        ended_at: endedAt,
        status: "ok",
        input,
        output: result,
        attributes: spanAttrs,
      });
      return result;
    } catch (err) {
      const endedAt = new Date().toISOString();
      const spanErr = extractSpanError(err);
      if (
        spanErr.http_status !== null &&
        spanErr.http_status !== undefined &&
        spanAttrs["http.response.status_code"] === undefined
      ) {
        spanAttrs["http.response.status_code"] = spanErr.http_status;
      }
      this.recordSpan({
        name,
        kind: "tool",
        started_at: startedAt,
        ended_at: endedAt,
        status: "error",
        input,
        attributes: spanAttrs,
        error: spanErr,
      });
      throw err;
    }
  }

  /** Records an arbitrary span onto the active run. */
  recordSpan(input: SpanInput): Span {
    const startedAt = toIsoTimestamp(input.started_at);
    const endedAt = input.ended_at ? toIsoTimestamp(input.ended_at) : startedAt;
    const status: SpanStatus = input.status ?? (input.error ? "error" : "ok");

    const span: Span = {
      id: input.id ?? generateSpanId(),
      parent_id: input.parent_id ?? null,
      name: input.name,
      kind: input.kind,
      started_at: startedAt,
      ended_at: endedAt,
      status,
      input: input.input,
      output: input.output,
      attributes: { ...(input.attributes ?? {}) },
      error: input.error ?? null,
    };

    this.spans.push(span);
    return span;
  }

  /** Records an LLM call span with GenAI semantic attributes and token accounting. */
  recordLlmCall(input: LlmSpanInput): Span {
    const model = input.model ?? this.identity.model ?? undefined;
    const attrs: Record<string, unknown> = {
      "gen_ai.operation.name": "chat",
      ...(input.attributes ?? {}),
    };

    if (model && attrs["gen_ai.request.model"] === undefined) {
      attrs["gen_ai.request.model"] = model;
    }
    if (input.inputTokens !== undefined) {
      attrs["gen_ai.usage.input_tokens"] = input.inputTokens;
    }
    if (input.outputTokens !== undefined) {
      attrs["gen_ai.usage.output_tokens"] = input.outputTokens;
    }

    const spanTokens =
      input.totalTokens !== undefined
        ? input.totalTokens
        : input.inputTokens !== undefined || input.outputTokens !== undefined
          ? (input.inputTokens ?? 0) + (input.outputTokens ?? 0)
          : undefined;

    if (spanTokens !== undefined) {
      this.accumulatedTokens += spanTokens;
      this.hasAccumulatedTokens = true;
    }

    return this.recordSpan({
      id: input.id,
      parent_id: input.parent_id,
      name: input.name ?? (model ? `llm.${model}` : "llm.call"),
      kind: "llm",
      started_at: input.started_at,
      ended_at: input.ended_at,
      status: input.status,
      input: input.input !== undefined ? input.input : input.prompt,
      output: input.output !== undefined ? input.output : input.completion,
      attributes: attrs,
      error: input.error,
    });
  }

  setOutputItemCount(count: number): this {
    this.outputItemCount = count;
    return this;
  }

  setTokenCount(count: number): this {
    this.explicitTokenCount = count;
    return this;
  }

  setAttribute(key: string, value: unknown): this {
    this.attributes[key] = value;
    return this;
  }

  /** Snapshots the current tracker state into an `UnredactedRun` payload. */
  toUnredactedRun(finalOutput: unknown, status: RunStatus = "ok"): UnredactedRun {
    const tokenCount =
      this.explicitTokenCount !== undefined
        ? this.explicitTokenCount
        : this.hasAccumulatedTokens
          ? this.accumulatedTokens
          : null;

    return {
      id: this.runId,
      identity: { ...this.identity },
      started_at: this.startedAt,
      ended_at: new Date().toISOString(),
      status,
      spans: this.spans.map((s) => ({
        ...s,
        attributes: { ...s.attributes },
        error: s.error ? { ...s.error } : s.error,
      })),
      final_output: finalOutput === undefined ? null : finalOutput,
      output_item_count: this.outputItemCount !== undefined ? this.outputItemCount : null,
      token_count: tokenCount,
      mission_override: this.missionOverride ?? null,
      attributes: { ...this.attributes },
    };
  }

  /** Finalizes the run, applies edge pre-redaction, and submits it to FailureMode. */
  async finish(finalOutput: unknown, status: RunStatus = "ok"): Promise<RunFinishResult> {
    const run = this.toUnredactedRun(finalOutput, status);
    return this.client.submitRun(run, {
      transport: this.transport,
      edgeRedact: this.edgeRedact,
    });
  }
}

interface PendingHookCall {
  name: string;
  input: unknown;
  startedAt: string;
  toolUseId?: string;
}

/**
 * Creates Claude Agent SDK-compatible hook callbacks (`PreToolUse`, `PostToolUse`,
 * `PostToolUseFailure`) that record every tool execution onto `tracker`.
 */
export function createClaudeAgentHooks(tracker: RunTracker): ClaudeAgentHooks {
  const pendingById = new Map<string, PendingHookCall>();
  const pendingByName = new Map<string, PendingHookCall[]>();

  const resolveToolName = (input: ClaudeToolHookInput): string =>
    nonEmpty(input.tool_name) ?? nonEmpty(input.toolName) ?? nonEmpty(input.name) ?? "unknown_tool";

  const resolveToolInput = (input: ClaudeToolHookInput): unknown => {
    if (input.tool_input !== undefined) return input.tool_input;
    if (input.toolInput !== undefined) return input.toolInput;
    if (input.input !== undefined) return input.input;
    return undefined;
  };

  const resolveToolOutput = (input: ClaudeToolHookInput): unknown => {
    if (input.tool_response !== undefined) return input.tool_response;
    if (input.toolResponse !== undefined) return input.toolResponse;
    if (input.tool_output !== undefined) return input.tool_output;
    if (input.output !== undefined) return input.output;
    if (input.result !== undefined) return input.result;
    return undefined;
  };

  const resolveToolUseId = (
    input: ClaudeToolHookInput,
    argId?: string | null,
  ): string | undefined =>
    nonEmpty(argId ?? undefined) ?? nonEmpty(input.tool_use_id) ?? nonEmpty(input.toolUseId);

  const takePending = (name: string, toolUseId?: string): PendingHookCall | undefined => {
    if (toolUseId) {
      const hit = pendingById.get(toolUseId);
      if (hit) {
        pendingById.delete(toolUseId);
        return hit;
      }
    }
    const queue = pendingByName.get(name);
    if (queue && queue.length > 0) {
      const hit = queue.shift();
      if (queue.length === 0) {
        pendingByName.delete(name);
      }
      return hit;
    }
    return undefined;
  };

  return {
    PreToolUse: async (
      input: ClaudeToolHookInput,
      toolUseIdArg?: string | null,
    ): Promise<Record<string, unknown>> => {
      const name = resolveToolName(input);
      const toolUseId = resolveToolUseId(input, toolUseIdArg);
      const pending: PendingHookCall = {
        name,
        input: resolveToolInput(input),
        startedAt: new Date().toISOString(),
        toolUseId,
      };
      if (toolUseId) {
        pendingById.set(toolUseId, pending);
      } else {
        const queue = pendingByName.get(name) ?? [];
        queue.push(pending);
        pendingByName.set(name, queue);
      }
      return {};
    },

    PostToolUse: async (
      input: ClaudeToolHookInput,
      toolUseIdArg?: string | null,
    ): Promise<Record<string, unknown>> => {
      const name = resolveToolName(input);
      const toolUseId = resolveToolUseId(input, toolUseIdArg);
      const pending = takePending(name, toolUseId);
      const now = new Date().toISOString();
      const output = resolveToolOutput(input);
      const isError = Boolean(input.is_error ?? input.isError);

      const attributes: Record<string, unknown> = {
        "claude.hook": "PostToolUse",
      };
      if (toolUseId) {
        attributes["claude.tool_use_id"] = toolUseId;
      }

      tracker.recordSpan({
        name,
        kind: "tool",
        started_at: pending?.startedAt ?? now,
        ended_at: now,
        status: isError ? "error" : "ok",
        input: pending?.input !== undefined ? pending.input : resolveToolInput(input),
        output,
        attributes,
        error: isError ? extractSpanError(input.error ?? output ?? "tool reported error") : null,
      });

      return {};
    },

    PostToolUseFailure: async (
      input: ClaudeToolHookInput,
      toolUseIdArg?: string | null,
    ): Promise<Record<string, unknown>> => {
      const name = resolveToolName(input);
      const toolUseId = resolveToolUseId(input, toolUseIdArg);
      const pending = takePending(name, toolUseId);
      const now = new Date().toISOString();
      const spanErr = extractSpanError(input.error ?? "tool execution failed");

      const attributes: Record<string, unknown> = {
        "claude.hook": "PostToolUseFailure",
      };
      if (toolUseId) {
        attributes["claude.tool_use_id"] = toolUseId;
      }
      if (input.is_interrupt !== undefined) {
        attributes["claude.is_interrupt"] = Boolean(input.is_interrupt);
      }
      if (spanErr.http_status !== null && spanErr.http_status !== undefined) {
        attributes["http.response.status_code"] = spanErr.http_status;
      }

      tracker.recordSpan({
        name,
        kind: "tool",
        started_at: pending?.startedAt ?? now,
        ended_at: now,
        status: "error",
        input: pending?.input !== undefined ? pending.input : resolveToolInput(input),
        output: resolveToolOutput(input),
        attributes,
        error: spanErr,
      });

      return {};
    },
  };
}

/**
 * Wraps an async agent function with automatic `RunTracker` lifecycle management.
 *
 * Fails open by default: see `FailureModeClient.wrapAgent`.
 */
export function wrapAgent<TInput, TOutput>(
  client: FailureModeClient,
  fn: (input: TInput, tracker: RunTracker) => Promise<TOutput>,
  opts: WrapAgentOptions<TOutput> & { failOpen: false },
): (input: TInput) => Promise<StrictWrapAgentResult<TOutput>>;
export function wrapAgent<TInput, TOutput>(
  client: FailureModeClient,
  fn: (input: TInput, tracker: RunTracker) => Promise<TOutput>,
  opts?: WrapAgentOptions<TOutput>,
): (input: TInput) => Promise<WrapAgentResult<TOutput>>;
export function wrapAgent<TInput, TOutput>(
  client: FailureModeClient,
  fn: (input: TInput, tracker: RunTracker) => Promise<TOutput>,
  opts?: WrapAgentOptions<TOutput>,
): (input: TInput) => Promise<WrapAgentResult<TOutput> | StrictWrapAgentResult<TOutput>> {
  return client.wrapAgent(fn, opts);
}

export class FailureModeClient {
  private readonly config: FailureModeConfig;
  private readonly redactor: EdgeRedactor;
  private readonly transport: "native" | "otlp";
  private readonly edgeRedact: boolean;
  private readonly printOperatorCaveat: boolean;
  private readonly printVerifiedCaveat: boolean;
  private readonly failOpen: boolean;
  private readonly fetchImpl: typeof globalThis.fetch;
  private readonly timeoutMs: number;
  private readonly caveatWriter: (banner: string) => void;

  constructor(config: FailureModeConfig) {
    if (!config.agentId || !config.agentId.trim()) {
      throw new Error("FailureModeConfig.agentId must be a non-empty string");
    }
    this.config = { ...config };
    this.transport = config.transport ?? "native";
    this.edgeRedact = config.edgeRedact ?? true;
    this.printOperatorCaveat = config.printOperatorCaveat ?? false;
    this.printVerifiedCaveat = config.printVerifiedCaveat ?? false;
    this.failOpen = config.failOpen ?? true;
    this.fetchImpl = config.fetch ?? globalThis.fetch;
    this.timeoutMs = config.timeoutMs ?? DEFAULT_TIMEOUT_MS;
    this.caveatWriter = config.caveatWriter ?? ((banner: string) => console.error(banner));
    this.redactor = new EdgeRedactor({
      stage: "edge",
      customRules: config.customRedactionRules,
    });
  }

  /**
   * Resolves the effective FailureMode target endpoint and deployment mode using
   * config overrides and environment auto-detection.
   */
  resolveTarget(): ResolvedTarget {
    const explicitEndpoint = nonEmpty(this.config.endpoint);
    const hubEnv = nonEmpty(process.env.FAILUREMODE_HUB_URL);
    const localEnv = nonEmpty(process.env.FAILUREMODE_LOCAL_URL);
    const genericEnv = nonEmpty(process.env.FAILUREMODE_ENDPOINT);
    // The variable the Python SDK and the failuremode commands read, so one setting moves both.
    const sharedEnv = nonEmpty(process.env.FAILUREMODE_URL);

    const rawEndpoint =
      explicitEndpoint ?? hubEnv ?? localEnv ?? genericEnv ?? sharedEnv ?? DEFAULT_ENDPOINT;
    const usedHubEnv = !explicitEndpoint && Boolean(hubEnv);

    const deploymentMode: DeploymentMode =
      this.config.deploymentMode ?? (usedHubEnv ? "cloud" : "local");

    return {
      endpoint: trimTrailingSlash(rawEndpoint),
      deploymentMode,
    };
  }

  private resolveIdentity(): RunIdentity {
    const { deploymentMode } = this.resolveTarget();
    const departmentId =
      nonEmpty(this.config.departmentId) ??
      nonEmpty(process.env.FAILUREMODE_DEPARTMENT) ??
      "local";
    const userId =
      nonEmpty(this.config.userId) ??
      nonEmpty(process.env.FAILUREMODE_USER) ??
      nonEmpty(process.env.USER) ??
      nonEmpty(process.env.USERNAME) ??
      "local-user";
    const hostId = nonEmpty(this.config.hostId) ?? nonEmpty(os.hostname()) ?? "localhost";

    return {
      department_id: departmentId,
      user_id: userId,
      host_id: hostId,
      agent_id: this.config.agentId.trim(),
      deployment_mode: deploymentMode,
      agent_version: this.config.agentVersion ?? null,
      model: this.config.model ?? null,
    };
  }

  private resolveApiKey(): string | undefined {
    return nonEmpty(this.config.apiKey) ?? nonEmpty(process.env.FAILUREMODE_API_KEY);
  }

  private buildHeaders(contentType?: string): Record<string, string> {
    const headers: Record<string, string> = {};
    if (contentType) {
      headers["Content-Type"] = contentType;
    }
    const apiKey = this.resolveApiKey();
    if (apiKey) {
      headers["Authorization"] = `Bearer ${apiKey}`;
    }
    return headers;
  }

  private async request(
    method: string,
    path: string,
    body?: unknown,
  ): Promise<Response> {
    const { endpoint } = this.resolveTarget();
    const url = `${endpoint}${path}`;
    const controller = new AbortController();
    const timer = setTimeout(() => controller.abort(), this.timeoutMs);

    try {
      const init: RequestInit = {
        method,
        headers: this.buildHeaders(body !== undefined ? "application/json" : undefined),
        signal: controller.signal,
      };
      if (body !== undefined) {
        init.body = JSON.stringify(body);
      }

      const response = await this.fetchImpl(url, init);
      if (!response.ok) {
        const errBody = await response.text().catch(() => "");
        throw new FailureModeError(
          `FailureMode API ${method} ${path} failed with HTTP ${response.status}${errBody ? `: ${errBody}` : ""}`,
          {
            status: response.status,
            body: errBody,
            url,
          },
        );
      }
      return response;
    } finally {
      clearTimeout(timer);
    }
  }

  /** Starts tracking a new agent run. */
  startRun(opts?: StartRunOptions): RunTracker {
    return new RunTracker(this, this.resolveIdentity(), opts);
  }

  /**
   * Wraps an async agent function with automatic run tracking and reporting.
   *
   * Fails open by default: if the agent function succeeds but its run cannot be reported
   * (FailureMode unreachable, timed out, or returned an error), the wrapped call still
   * resolves with the agent's `output`, `analysis: null` and `recorded: false`, and the SDK
   * says so once through `caveatWriter`. Pass `failOpen: false` here, or set it on the
   * client, to make a reporting failure throw instead; with the literal `failOpen: false` in
   * `opts` the result type narrows to a non-null `analysis`.
   *
   * A paused FailureMode never throws in either mode: the result has `recorded: false` and
   * `paused: true`.
   *
   * An error thrown by the agent function itself is always rethrown unchanged, whether or
   * not reporting it succeeds.
   */
  wrapAgent<TInput, TOutput>(
    fn: (input: TInput, tracker: RunTracker) => Promise<TOutput>,
    opts: WrapAgentOptions<TOutput> & { failOpen: false },
  ): (input: TInput) => Promise<StrictWrapAgentResult<TOutput>>;
  wrapAgent<TInput, TOutput>(
    fn: (input: TInput, tracker: RunTracker) => Promise<TOutput>,
    opts?: WrapAgentOptions<TOutput>,
  ): (input: TInput) => Promise<WrapAgentResult<TOutput>>;
  wrapAgent<TInput, TOutput>(
    fn: (input: TInput, tracker: RunTracker) => Promise<TOutput>,
    opts?: WrapAgentOptions<TOutput>,
  ): (input: TInput) => Promise<WrapAgentResult<TOutput> | StrictWrapAgentResult<TOutput>> {
    const failOpen = opts?.failOpen ?? this.failOpen;

    return async (
      input: TInput,
    ): Promise<WrapAgentResult<TOutput> | StrictWrapAgentResult<TOutput>> => {
      const tracker = this.startRun({
        missionOverride: opts?.missionOverride,
        attributes: opts?.attributes,
        transport: opts?.transport,
        edgeRedact: opts?.edgeRedact,
      });

      let output: TOutput;
      let finalOutput: unknown;
      try {
        output = await fn(input, tracker);
        if (opts?.extractOutputItemCount) {
          const count = opts.extractOutputItemCount(output);
          if (count !== undefined) {
            tracker.setOutputItemCount(count);
          }
        }
        finalOutput = opts?.extractFinalOutput ? opts.extractFinalOutput(output) : output;
      } catch (err) {
        try {
          await tracker.finish({ error: extractSpanError(err) }, "error");
        } catch (reportErr) {
          // Never mask the underlying agent exception if reporting fails, but say it failed.
          this.announceReportingFailure(reportErr);
        }
        throw err;
      }

      let result: RunFinishResult;
      try {
        result = await tracker.finish(finalOutput, "ok");
      } catch (reportErr) {
        if (!failOpen) {
          throw reportErr;
        }
        // Fail open: the agent finished, so its output is returned even though reporting did not.
        this.announceReportingFailure(reportErr);
        return { output, analysis: null, recorded: false, paused: false, queued: false };
      }

      if (result.recorded) {
        return { output, analysis: result, recorded: true, paused: false, queued: false };
      }
      // Paused or queued: a normal answer with no report. Code written for fail-open already
      // handles `analysis: null`, so that is what it gets; strict callers get the full answer.
      const flags = { recorded: false, paused: result.paused, queued: result.queued };
      return failOpen
        ? { output, analysis: null, ...flags }
        : { output, analysis: result, ...flags };
    };
  }

  /** Creates Claude Agent SDK hook callbacks bound to `tracker`. */
  createClaudeAgentHooks(tracker: RunTracker): ClaudeAgentHooks {
    return createClaudeAgentHooks(tracker);
  }

  /** Submits an `UnredactedRun` over either native `/v1/runs` or OTLP `/v1/traces`. */
  async submitRun(
    run: UnredactedRun,
    opts?: SubmitRunOptions,
  ): Promise<RunFinishResult> {
    const transport = opts?.transport ?? this.transport;
    const shouldRedact = opts?.edgeRedact ?? this.edgeRedact;

    let payloadRun: UnredactedRun = run;
    let edgeSummary: RedactionSummary | undefined;

    if (shouldRedact) {
      const scrubbed = this.redactor.scrubRun(run);
      payloadRun = scrubbed.run;
      edgeSummary = scrubbed.summary;
    }

    const path = transport === "otlp" ? "/v1/traces" : "/v1/runs";
    const body = transport === "otlp" ? encodeRunToOtlp(payloadRun) : payloadRun;
    const resp = await this.request("POST", path, body);
    const answer = await this.readIngestAnswer(resp, path);
    const { endpoint } = this.resolveTarget();

    if (answer.kind !== "recorded") {
      const paused = answer.kind === "paused";
      if (paused) {
        announceOnce(endpoint, "paused", PAUSED_NOTICE, this.caveatWriter);
      } else if (answer.kind === "queued") {
        clearAnnouncements(endpoint);
      } else {
        announceOnce(endpoint, "not_recorded", answer.message, this.caveatWriter);
      }
      const notRecorded: NotRecordedRunResult = {
        recorded: false,
        paused,
        queued: answer.kind === "queued",
        analyzed: null,
        report: null,
        status: answer.kind,
        message: answer.message,
        transport,
        edge_redaction: edgeSummary,
        caveat: answer.message,
      };
      return notRecorded;
    }

    clearAnnouncements(endpoint);
    const analyzed = answer.analyzed;
    const local = this.resolveTarget().deploymentMode === "local";
    const caveat = formatOperatorCaveat(analyzed.report, { color: false, local });

    if (
      this.printOperatorCaveat &&
      (analyzed.report.status !== "healthy" || this.printVerifiedCaveat)
    ) {
      this.caveatWriter(formatOperatorCaveat(analyzed.report, { local }));
    }

    return {
      recorded: true,
      paused: false,
      queued: false,
      analyzed,
      report: analyzed.report,
      status: analyzed.report.status,
      transport,
      edge_redaction: edgeSummary,
      caveat,
    };
  }

  /**
   * Reads the answer to a run sent to `/v1/runs` or `/v1/traces`. A success status is not
   * proof of a recording: a paused companion and a queueing server answer with success and
   * no report, and anything else without a report is an error, never a recording.
   */
  private async readIngestAnswer(
    resp: Response,
    path: string,
  ): Promise<
    | { kind: "recorded"; analyzed: AnalyzedRun }
    | { kind: "paused" | "queued" | "not_recorded"; message: string }
  > {
    const unreadable = (why: string): FailureModeError =>
      new FailureModeError(`FailureMode API POST ${path} answered HTTP ${resp.status} ${why}`, {
        status: resp.status,
        url: resp.url || undefined,
        unreadable: true,
      });

    let parsed: unknown;
    try {
      parsed = JSON.parse(await resp.text());
    } catch {
      throw unreadable("with a body that is not JSON");
    }
    if (!isObject(parsed)) {
      throw unreadable("with a body that is not a run report");
    }

    if (parsed.recorded === false) {
      const paused = parsed.paused === true;
      const fromServer = typeof parsed.message === "string" ? parsed.message.trim() : "";
      return {
        kind: paused ? "paused" : "not_recorded",
        message: paused
          ? PAUSED_NOTICE
          : `FailureMode did not record this run${fromServer ? `: ${fromServer.slice(0, 200)}` : "."}`,
      };
    }

    const candidate = Array.isArray(parsed.runs) ? parsed.runs[0] : parsed;
    if (looksAnalyzed(candidate)) {
      return { kind: "recorded", analyzed: candidate };
    }
    if (parsed.queued === true) {
      return { kind: "queued", message: QUEUED_MESSAGE };
    }
    throw unreadable("without a run report");
  }

  /** Says once, through the caveat sink, that a run could not be reported. Never throws. */
  private announceReportingFailure(err: unknown): void {
    try {
      const { endpoint } = this.resolveTarget();
      const { kind, line } = describeReportingFailure(err, endpoint);
      announceOnce(endpoint, kind, line, this.caveatWriter);
    } catch {
      // A notice must never break the agent it is about.
    }
  }

  /** Upserts a per-agent `MissionContract` via `PUT /v1/contracts/:agent_id`. */
  async upsertContract(contract: MissionContract): Promise<MissionContract> {
    const encodedAgentId = encodeURIComponent(contract.agent_id);
    const resp = await this.request("PUT", `/v1/contracts/${encodedAgentId}`, contract);
    return (await resp.json()) as MissionContract;
  }

  /** Fetches a formatted report (`json`, `markdown`, or `cli`) via `GET /v1/runs/:id/report`. */
  async getReport(runId: string, opts?: GetReportOptions): Promise<unknown> {
    const params = new URLSearchParams();
    if (opts?.audience) {
      params.set("audience", opts.audience);
    }
    if (opts?.format) {
      params.set("format", opts.format);
    }
    const qs = params.toString();
    const path = `/v1/runs/${encodeURIComponent(runId)}/report${qs ? `?${qs}` : ""}`;
    const resp = await this.request("GET", path);

    const contentType = resp.headers.get("content-type") ?? "";
    if (
      opts?.format === "markdown" ||
      opts?.format === "cli" ||
      !contentType.toLowerCase().includes("application/json")
    ) {
      return resp.text();
    }
    return resp.json();
  }

  /** Submits operator/engineer feedback via `POST /v1/runs/:id/feedback`. */
  async submitFeedback(
    runId: string,
    kind: FeedbackKind,
    note?: string,
    actor?: string,
  ): Promise<RunFeedback> {
    const scrubbedNote =
      note !== undefined && this.edgeRedact ? this.redactor.scrubString(note).value : note;

    const payload: Record<string, unknown> = { kind };
    if (scrubbedNote !== undefined) {
      payload.note = scrubbedNote;
    }
    if (actor !== undefined) {
      payload.actor = actor;
    }

    const resp = await this.request(
      "POST",
      `/v1/runs/${encodeURIComponent(runId)}/feedback`,
      payload,
    );
    return (await resp.json()) as RunFeedback;
  }

  /** Retrieves fleet-wide summary via `GET /v1/fleet/summary`. */
  async getFleetSummary(departmentId?: string): Promise<FleetSummary> {
    const params = new URLSearchParams();
    if (departmentId) {
      params.set("department_id", departmentId);
    }
    const qs = params.toString();
    const resp = await this.request("GET", `/v1/fleet/summary${qs ? `?${qs}` : ""}`);
    return (await resp.json()) as FleetSummary;
  }

  /** Triggers an immediate Local -> Hub outbox sync flush via `POST /v1/sync/trigger`. */
  async triggerSync(): Promise<SyncFlushReport> {
    const resp = await this.request("POST", "/v1/sync/trigger");
    return (await resp.json()) as SyncFlushReport;
  }

  /** Checks server health via `GET /healthz`. */
  async health(): Promise<Record<string, unknown>> {
    const resp = await this.request("GET", "/healthz");
    return (await resp.json()) as Record<string, unknown>;
  }
}
