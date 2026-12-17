import type { Finding, RedactedRun, Span } from "../types";
import { failureCodeSentence } from "./workspace";

/** One flagged step of a run, said in plain words: when, which tool, what came back. */
export interface PlainStep {
  /** The step to show in the timeline. Null when the finding is about the run as a whole. */
  spanId: string | null;
  text: string;
}

const numberOf = (value: unknown): number | null =>
  typeof value === "number" && Number.isFinite(value) ? value : null;

const fieldsOf = (value: unknown): Record<string, unknown> =>
  value && typeof value === "object" && !Array.isArray(value)
    ? (value as Record<string, unknown>)
    : {};

function words(identifier: string): string {
  return identifier
    .replace(/([a-z0-9])([A-Z])/g, "$1 $2")
    .split(/[^A-Za-z0-9]+/)
    .filter((word) => word && word.toLowerCase() !== "mcp")
    .join(" ")
    .toLowerCase();
}

/** "tool.mcp__crm__search_leads" becomes "the search leads tool (crm)". */
export function plainToolName(spanName: string): string {
  const name = spanName.replace(/^tool\./, "");
  const fromServer = /^mcp__(.+?)__(.+)$/.exec(name);
  if (fromServer) {
    return `the ${words(fromServer[2])} tool (${words(fromServer[1])})`;
  }
  const plain = words(name);
  return plain ? `the ${plain} tool` : "a tool";
}

/** "10:58:56 PM, 14 seconds into the run". */
function whenInRun(span: Span, run: RedactedRun): string {
  const at = Date.parse(span.started_at);
  if (Number.isNaN(at)) return "During the run";
  const clock = new Date(at).toLocaleTimeString(undefined, {
    hour: "numeric",
    minute: "2-digit",
    second: "2-digit",
  });
  const start = Date.parse(run.started_at);
  if (Number.isNaN(start) || at < start) return `At ${clock}`;
  const seconds = Math.round((at - start) / 1000);
  if (seconds < 1) return `At ${clock}, at the start of the run`;
  if (seconds < 90) return `At ${clock}, ${seconds} ${seconds === 1 ? "second" : "seconds"} into the run`;
  const minutes = Math.round(seconds / 60);
  return `At ${clock}, ${minutes} minutes into the run`;
}

/** The short, readable settings of a call: "limit 12, status open". Hidden values are left out. */
function askedWith(span: Span): string {
  const parts: string[] = [];
  for (const [key, value] of Object.entries(fieldsOf(span.input))) {
    if (parts.length === 3) break;
    const shown =
      typeof value === "number" || typeof value === "boolean"
        ? String(value)
        : typeof value === "string" && value.length <= 40 && !value.includes("[REDACTED")
          ? value
          : null;
    if (shown === null || shown === "") continue;
    parts.push(`${words(key)} ${shown}`);
  }
  return parts.length > 0 ? `, with ${parts.join(", ")}` : "";
}

/** Cuts long text at a limit, and never in the middle of a scrubbed-value marker. */
function shortened(text: string, limit: number): string {
  if (text.length <= limit) return text;
  let cut = text.slice(0, limit);
  const marker = cut.lastIndexOf("[REDACTED");
  if (marker !== -1 && !cut.slice(marker).includes("]")) cut = cut.slice(0, marker);
  return `${cut.trimEnd()}…`;
}

function capitalise(text: string): string {
  return text.charAt(0).toUpperCase() + text.slice(1);
}

function whatCameBack(finding: Finding, span: Span | undefined): string {
  const evidence = fieldsOf(finding.evidence);
  switch (finding.code) {
    case "SILENT_PAGINATION_TRUNCATION": {
      const returned = numberOf(evidence.returned);
      const total = numberOf(evidence.total);
      const triedMore = evidence.follow_up_attempted === true;
      const gotMore = evidence.follow_up_succeeded === true;
      if (triedMore && !gotMore) {
        const got =
          returned !== null && total !== null && total > returned
            ? `It got ${returned} of ${total} items.`
            : "It got only part of the list.";
        return `${got} It asked for the next part and that call did not work, so the rest was never read. Its closing message did not say the list was partial.`;
      }
      if (returned !== null && total !== null && total > returned) {
        return `It got ${returned} of ${total} items and did not read the rest. Its closing message did not say the list was partial.`;
      }
      if (returned !== null) {
        return `It got ${returned} ${returned === 1 ? "item" : "items"}, the tool said there were more, and the agent did not read them. Its closing message did not say the list was partial.`;
      }
      return "The tool said there were more results, and the agent did not read them. Its closing message did not say the list was partial.";
    }
    case "SWALLOWED_TOOL_ERROR": {
      const status = span?.error?.http_status;
      const message = span?.error?.message?.trim();
      const why = message
        ? `: "${shortened(message, 140)}"`
        : typeof status === "number"
          ? ` (HTTP ${status})`
          : "";
      const told =
        evidence.closing_message_captured === false
          ? "The agent's closing message was not captured, so FailureMode could not check whether it said so."
          : "The agent's closing message did not mention it.";
      return `The call failed${why}. ${told}`;
    }
    case "ZERO_RESULT_ANOMALY":
      return "It came back empty where results were expected.";
    default:
      return `${capitalise(failureCodeSentence(finding.code))}.`;
  }
}

/**
 * Where and when each problem in a run happened, one sentence group per flagged step.
 * A finding that names no step is described once, for the run as a whole.
 */
export function plainSteps(run: RedactedRun, findings: Finding[]): PlainStep[] {
  const spans = new Map(run.spans.map((span) => [span.id, span]));
  const order = new Map(run.spans.map((span, index) => [span.id, index]));
  const steps: PlainStep[] = [];
  const seen = new Set<string>();
  for (const finding of findings) {
    const named = finding.span_ids
      .map((id) => spans.get(id))
      .filter((span): span is Span => Boolean(span));
    if (named.length === 0) {
      const key = `run:${finding.code}`;
      if (seen.has(key)) continue;
      seen.add(key);
      steps.push({
        spanId: null,
        text: `For the run as a whole: ${failureCodeSentence(finding.code).replace(/^the run /, "it ")}.`,
      });
      continue;
    }
    // A list is cut short once, however many pages were read: say it at the first call.
    const told = finding.code === "SILENT_PAGINATION_TRUNCATION" ? named.slice(0, 1) : named;
    for (const span of told) {
      const key = `${span.id}:${finding.code}`;
      if (seen.has(key)) continue;
      seen.add(key);
      steps.push({
        spanId: span.id,
        text: `${whenInRun(span, run)}, the agent called ${plainToolName(span.name)}${askedWith(span)}. ${whatCameBack(finding, span)}`,
      });
    }
  }
  // In the order they happened; what is about the whole run comes last.
  const startOf = (step: PlainStep): number => {
    const at = step.spanId ? Date.parse(spans.get(step.spanId)?.started_at ?? "") : NaN;
    return Number.isNaN(at) ? Number.MAX_SAFE_INTEGER : at;
  };
  const placeOf = (step: PlainStep): number =>
    step.spanId ? (order.get(step.spanId) ?? 0) : Number.MAX_SAFE_INTEGER;
  return steps
    .map((step, index) => ({ step, index }))
    .sort(
      (a, b) =>
        startOf(a.step) - startOf(b.step) ||
        placeOf(a.step) - placeOf(b.step) ||
        a.index - b.index,
    )
    .map(({ step }) => step);
}

/** The agent's own closing words, cut short. Null when the run kept no readable closing message. */
export function closingExcerpt(run: RedactedRun, limit = 280): string | null {
  const output = run.final_output;
  let text: string | null = null;
  if (typeof output === "string") {
    text = output;
  } else {
    const fields = fieldsOf(output);
    for (const key of ["message", "summary", "answer", "text"]) {
      const value = fields[key];
      if (typeof value === "string") {
        text = value;
        break;
      }
    }
  }
  const clean = text?.replace(/\s+/g, " ").trim() ?? "";
  if (!clean) return null;
  return shortened(clean, limit);
}
