/**
 * OTLP/HTTP GenAI trace serializer matching `fm-core::otlp::normalize_otlp_traces`.
 */

import { createHash } from "node:crypto";
import type { Span, SpanKind, UnredactedRun } from "./types.js";

const SDK_SCOPE_NAME = "@failuremode/sdk";
const SDK_SCOPE_VERSION = "0.1.0";

const TOKEN_USAGE_ATTR_KEYS = new Set([
  "gen_ai.usage.input_tokens",
  "gen_ai.usage.output_tokens",
  "gen_ai.usage.prompt_tokens",
  "gen_ai.usage.completion_tokens",
  "failuremode.token_count",
]);

interface OtlpAnyValue {
  stringValue?: string;
  intValue?: string;
  doubleValue?: number;
  boolValue?: boolean;
  arrayValue?: { values: OtlpAnyValue[] };
  kvlistValue?: { values: OtlpKeyValue[] };
}

interface OtlpKeyValue {
  key: string;
  value: OtlpAnyValue;
}

interface OtlpSpanWire {
  traceId: string;
  spanId: string;
  parentSpanId?: string;
  name: string;
  kind: number;
  startTimeUnixNano: string;
  endTimeUnixNano: string;
  attributes: OtlpKeyValue[];
  status?: {
    code: 1 | 2;
    message?: string;
  };
}

function sha256Hex(input: string): string {
  return createHash("sha256").update(input, "utf8").digest("hex");
}

/**
 * Derives a valid 32-hex OTLP `traceId` from `run.id`.
 * When `run.id` is a UUID, stripping hyphens yields a 32-hex string that
 * Rust `fm-core::otlp::trace_id_to_uuid` parses back to the exact same UUID.
 */
export function runIdToTraceId(runId: string): string {
  const compact = runId.trim().replace(/-/g, "");
  if (/^[0-9a-fA-F]{32}$/.test(compact)) {
    return compact.toLowerCase();
  }
  return sha256Hex(runId).slice(0, 32);
}

/**
 * Converts an ISO-8601 timestamp string into an OTLP Unix-nanosecond decimal string.
 */
export function isoToUnixNanoString(iso: string): string {
  const trimmed = iso.trim();
  const parsedMs = Date.parse(trimmed);
  if (Number.isNaN(parsedMs)) {
    return (BigInt(Date.now()) * 1_000_000n).toString();
  }

  // Preserve sub-millisecond fractional digits up to nanoseconds when present.
  const fracMatch = trimmed.match(/T\d{2}:\d{2}:\d{2}\.(\d+)/);
  if (fracMatch) {
    const frac = fracMatch[1].padEnd(9, "0").slice(0, 9);
    const wholeSecMs = Math.floor(parsedMs / 1000) * 1000;
    const wholeSecBig = BigInt(Math.trunc(wholeSecMs / 1000));
    const subSecNanos = BigInt(frac);
    return (wholeSecBig * 1_000_000_000n + subSecNanos).toString();
  }

  return (BigInt(Math.trunc(parsedMs)) * 1_000_000n).toString();
}

function toOtlpAnyValue(value: unknown): OtlpAnyValue {
  if (value === null || value === undefined) {
    return {};
  }
  if (typeof value === "string") {
    return { stringValue: value };
  }
  if (typeof value === "boolean") {
    return { boolValue: value };
  }
  if (typeof value === "number") {
    if (!Number.isFinite(value)) {
      return { stringValue: String(value) };
    }
    if (Number.isInteger(value)) {
      return { intValue: String(value) };
    }
    return { doubleValue: value };
  }
  if (typeof value === "bigint") {
    return { intValue: value.toString() };
  }
  if (Array.isArray(value)) {
    return { arrayValue: { values: value.map(toOtlpAnyValue) } };
  }
  if (typeof value === "object") {
    const values: OtlpKeyValue[] = [];
    for (const [k, v] of Object.entries(value as Record<string, unknown>)) {
      if (v !== undefined) {
        values.push({ key: k, value: toOtlpAnyValue(v) });
      }
    }
    return { kvlistValue: { values } };
  }
  return { stringValue: String(value) };
}

function toOtlpPayloadAttributeValue(value: unknown): OtlpAnyValue {
  if (value === null || value === undefined) {
    return {};
  }
  if (typeof value === "string") {
    return { stringValue: value };
  }
  if (typeof value === "object") {
    return { stringValue: JSON.stringify(value) };
  }
  return toOtlpAnyValue(value);
}

function upsertAttr(attrs: OtlpKeyValue[], key: string, value: OtlpAnyValue): void {
  const existing = attrs.find((kv) => kv.key === key);
  if (existing) {
    existing.value = value;
  } else {
    attrs.push({ key, value });
  }
}

function hasAttr(attrs: OtlpKeyValue[], key: string): boolean {
  return attrs.some((kv) => kv.key === key);
}

function defaultOperationName(kind: SpanKind): string {
  switch (kind) {
    case "llm":
      return "chat";
    case "tool":
      return "execute_tool";
    case "http":
      return "http";
    case "internal":
    case "other":
      return "internal";
  }
}

function otlpSpanKind(kind: SpanKind): number {
  switch (kind) {
    case "llm":
    case "tool":
    case "http":
      return 3; // SPAN_KIND_CLIENT
    case "internal":
    case "other":
      return 1; // SPAN_KIND_INTERNAL
  }
}

function encodeChildSpan(span: Span, traceId: string, rootSpanId: string): OtlpSpanWire {
  const attrs: OtlpKeyValue[] = [];

  for (const [key, val] of Object.entries(span.attributes ?? {})) {
    if (val !== undefined) {
      attrs.push({ key, value: toOtlpAnyValue(val) });
    }
  }

  if (!hasAttr(attrs, "gen_ai.operation.name")) {
    attrs.push({
      key: "gen_ai.operation.name",
      value: { stringValue: defaultOperationName(span.kind) },
    });
  }

  if (span.kind === "tool" && !hasAttr(attrs, "gen_ai.tool.name")) {
    attrs.push({
      key: "gen_ai.tool.name",
      value: { stringValue: span.name },
    });
  }

  if (
    span.kind === "http" &&
    !hasAttr(attrs, "http.request.method") &&
    !hasAttr(attrs, "http.method") &&
    !hasAttr(attrs, "http.url") &&
    !hasAttr(attrs, "url.full")
  ) {
    attrs.push({
      key: "http.request.method",
      value: { stringValue: "REQUEST" },
    });
  }

  if (span.input !== undefined) {
    const inputKey =
      span.kind === "tool"
        ? "gen_ai.tool.call.arguments"
        : span.kind === "llm"
          ? "gen_ai.prompt"
          : "failuremode.input";
    if (!hasAttr(attrs, inputKey)) {
      attrs.push({
        key: inputKey,
        value: toOtlpPayloadAttributeValue(span.input),
      });
    }
  }

  if (span.output !== undefined) {
    const outputKey =
      span.kind === "tool" ? "gen_ai.tool.call.result" : "failuremode.output";
    if (!hasAttr(attrs, outputKey)) {
      attrs.push({
        key: outputKey,
        value: toOtlpPayloadAttributeValue(span.output),
      });
    }
  }

  if (
    span.error?.http_status !== undefined &&
    span.error.http_status !== null &&
    !hasAttr(attrs, "http.response.status_code")
  ) {
    attrs.push({
      key: "http.response.status_code",
      value: { intValue: String(Math.trunc(span.error.http_status)) },
    });
  }

  if (span.error?.code && !hasAttr(attrs, "error.type")) {
    attrs.push({
      key: "error.type",
      value: { stringValue: span.error.code },
    });
  }

  const spanId =
    span.id && span.id.trim().length > 0
      ? span.id.trim()
      : sha256Hex(`${traceId}:${span.name}:${span.started_at}`).slice(0, 16);

  const parentSpanId =
    span.parent_id && span.parent_id.trim().length > 0 ? span.parent_id.trim() : rootSpanId;

  const wire: OtlpSpanWire = {
    traceId,
    spanId,
    parentSpanId,
    name: span.name,
    kind: otlpSpanKind(span.kind),
    startTimeUnixNano: isoToUnixNanoString(span.started_at),
    endTimeUnixNano: isoToUnixNanoString(span.ended_at),
    attributes: attrs,
  };

  if (span.status === "error" || span.error) {
    wire.status = {
      code: 2,
      message: span.error?.message || "span error",
    };
  } else if (span.status === "ok") {
    wire.status = { code: 1 };
  }

  return wire;
}

/**
 * Serializes an `UnredactedRun` into a valid OpenTelemetry OTLP/HTTP JSON
 * `ExportTraceServiceRequest` compatible with `POST /v1/traces` (`fm-core::otlp`).
 */
export function encodeRunToOtlp(run: UnredactedRun): Record<string, unknown> {
  const traceId = runIdToTraceId(run.id);
  const rootSpanId = sha256Hex(`root:${run.id}`).slice(0, 16);

  // Resource attributes carry multi-tenant & agent identity plus run-level attributes.
  const resourceAttributes: OtlpKeyValue[] = [
    { key: "failuremode.department_id", value: { stringValue: run.identity.department_id } },
    { key: "failuremode.user_id", value: { stringValue: run.identity.user_id } },
    { key: "failuremode.host_id", value: { stringValue: run.identity.host_id } },
    { key: "failuremode.agent_id", value: { stringValue: run.identity.agent_id } },
    { key: "failuremode.deployment_mode", value: { stringValue: run.identity.deployment_mode } },
    { key: "service.name", value: { stringValue: run.identity.agent_id } },
  ];

  if (run.identity.agent_version) {
    resourceAttributes.push({
      key: "failuremode.agent_version",
      value: { stringValue: run.identity.agent_version },
    });
  }

  if (run.identity.model) {
    resourceAttributes.push({
      key: "gen_ai.request.model",
      value: { stringValue: run.identity.model },
    });
  }

  const reservedResourceKeys = new Set(resourceAttributes.map((kv) => kv.key));
  for (const [key, val] of Object.entries(run.attributes ?? {})) {
    if (!reservedResourceKeys.has(key) && val !== undefined) {
      resourceAttributes.push({ key, value: toOtlpAnyValue(val) });
    }
  }

  const childSpans = run.spans.map((span) => encodeChildSpan(span, traceId, rootSpanId));

  // Avoid double-counting tokens if child spans already report GenAI token usage attributes.
  const childReportsTokens = childSpans.some((child) =>
    child.attributes.some((kv) => TOKEN_USAGE_ATTR_KEYS.has(kv.key)),
  );

  // Root agent span.
  const rootAttrs: OtlpKeyValue[] = [
    { key: "gen_ai.operation.name", value: { stringValue: "invoke_agent" } },
    { key: "gen_ai.agent.name", value: { stringValue: run.identity.agent_id } },
    { key: "failuremode.run_status", value: { stringValue: run.status } },
  ];

  if (run.identity.model) {
    upsertAttr(rootAttrs, "gen_ai.request.model", { stringValue: run.identity.model });
  }

  if (run.final_output !== undefined) {
    upsertAttr(
      rootAttrs,
      "failuremode.final_output",
      toOtlpPayloadAttributeValue(run.final_output),
    );
  }

  if (run.output_item_count !== undefined && run.output_item_count !== null) {
    upsertAttr(rootAttrs, "failuremode.output_item_count", {
      intValue: String(Math.trunc(run.output_item_count)),
    });
  }

  if (run.mission_override) {
    upsertAttr(rootAttrs, "failuremode.mission", { stringValue: run.mission_override });
  }

  if (run.token_count !== undefined && run.token_count !== null && !childReportsTokens) {
    upsertAttr(rootAttrs, "gen_ai.usage.output_tokens", {
      intValue: String(Math.trunc(run.token_count)),
    });
  }

  const rootSpan: OtlpSpanWire = {
    traceId,
    spanId: rootSpanId,
    name: `invoke_agent ${run.identity.agent_id}`,
    kind: 1,
    startTimeUnixNano: isoToUnixNanoString(run.started_at),
    endTimeUnixNano: isoToUnixNanoString(run.ended_at),
    attributes: rootAttrs,
    status:
      run.status === "ok"
        ? { code: 1 }
        : { code: 2, message: `run finished with status ${run.status}` },
  };

  return {
    resourceSpans: [
      {
        resource: {
          attributes: resourceAttributes,
        },
        scopeSpans: [
          {
            scope: {
              name: SDK_SCOPE_NAME,
              version: SDK_SCOPE_VERSION,
            },
            spans: [rootSpan, ...childSpans],
          },
        ],
      },
    ],
  };
}
