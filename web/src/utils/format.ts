import type {
  CriticPolicy,
  DeploymentMode,
} from "../types";

export function formatRelativeTime(iso: string): string {
  const ms = Date.parse(iso);
  if (Number.isNaN(ms)) return iso;
  const diffSec = Math.round((Date.now() - ms) / 1000);
  if (diffSec < 10) return "Just now";
  if (diffSec < 60) return `${diffSec}s ago`;
  const diffMin = Math.round(diffSec / 60);
  if (diffMin < 60) return `${diffMin}m ago`;
  const diffHr = Math.round(diffMin / 60);
  if (diffHr < 24) return `${diffHr}h ago`;
  const diffDay = Math.round(diffHr / 24);
  if (diffDay < 7) return `${diffDay}d ago`;
  return new Date(ms).toLocaleDateString(undefined, {
    month: "short",
    day: "numeric",
    hour: "2-digit",
    minute: "2-digit",
  });
}

export function formatExactTimestamp(iso: string): string {
  const ms = Date.parse(iso);
  if (Number.isNaN(ms)) return iso;
  return new Date(ms).toLocaleString(undefined, {
    year: "numeric",
    month: "short",
    day: "2-digit",
    hour: "2-digit",
    minute: "2-digit",
    second: "2-digit",
  });
}

export function formatDurationMs(ms: number): string {
  if (!Number.isFinite(ms) || ms < 0) return "0ms";
  if (ms < 1000) return `${Math.round(ms)}ms`;
  if (ms < 60_000) return `${(ms / 1000).toFixed(ms < 10_000 ? 2 : 1)}s`;
  const mins = Math.floor(ms / 60_000);
  const secs = Math.round((ms % 60_000) / 1000);
  return `${mins}m ${secs}s`;
}

export function formatConfidence(confidence: number): string {
  if (!Number.isFinite(confidence)) return "0%";
  const pct = confidence <= 1 ? confidence * 100 : confidence;
  return `${Math.round(Math.max(0, Math.min(100, pct)))}%`;
}

/** A count with its noun: "1 user", "3 users". */
export function countOf(count: number, one: string, many: string = `${one}s`): string {
  return `${count} ${count === 1 ? one : many}`;
}

export function formatNumber(n: number): string {
  if (!Number.isFinite(n)) return "0";
  return new Intl.NumberFormat().format(n);
}

export function formatOperatorLocation(mode: DeploymentMode): string {
  switch (mode) {
    case "local":
      return "This computer";
    case "cloud":
      return "Cloud";
    case "hub_synced":
      return "Synced from local";
  }
}

export function formatEngineeringDeployment(mode: DeploymentMode): string {
  switch (mode) {
    case "local":
      return "local";
    case "cloud":
      return "cloud";
    case "hub_synced":
      return "hub_synced";
  }
}

export function formatCriticPolicy(policy: CriticPolicy): string {
  if (policy === "on_flag_only") return "On Flag Only";
  if (policy === "always") return "Always";
  if (policy === "never") return "Never";
  if (typeof policy === "object" && policy && "sample_pct" in policy) {
    const pct = Math.round(policy.sample_pct.pct * 100);
    return `Sample ${pct}%`;
  }
  return "On Flag Only";
}

export function shortHash(hash: string, len = 10): string {
  if (!hash) return "—";
  if (hash.length <= len) return hash;
  return hash.slice(0, len);
}

export interface RedactedSegment {
  text: string;
  isRedacted: boolean;
  /** True for a note left where an image or an oversized result was not stored. */
  isNotStored?: boolean;
}

const MARKER_REGEX = /(\[REDACTED(?::[A-Za-z0-9_.-]+)?\]|\[Not stored: [^\]\n]{1,160}\])/g;

/** A size in the words a person uses: 812 bytes, 48 KB, 1.2 MB. */
export function plainSize(bytes: number): string {
  if (bytes < 1024) return `${bytes} bytes`;
  if (bytes < 1024 * 1024) return `${Math.round(bytes / 1024)} KB`;
  return `${(bytes / (1024 * 1024)).toFixed(1)} MB`;
}

function capitalised(text: string): string {
  return text.charAt(0).toUpperCase() + text.slice(1);
}

/**
 * One "[Not stored: ...]" note as a sentence, such as "Image, PNG, 1.2 MB. Not stored:
 * FailureMode keeps text only." Null when the text is not a note in the form the server
 * writes.
 */
export function notStoredInPlainWords(note: string): string | null {
  const inside = /^\[Not stored: (.+)\]$/.exec(note)?.[1];
  if (!inside) return null;
  const parts = inside.split(", ");
  if (parts.length < 2 || parts.length > 3) return null;
  const size = parts[parts.length - 1];
  const text = /^(\d+) bytes of text$/.exec(size);
  if (text && parts.length === 2) {
    return `${capitalised(parts[0])}: ${plainSize(Number(text[1]))} of text. Not stored.`;
  }
  const binary = /^(\d+) bytes$/.exec(size);
  if (!binary) return null;
  let what = parts[0];
  if (parts.length === 3) {
    const subtype = (parts[1].split("/")[1] ?? "").split("+")[0].replace(/^x-/, "").toUpperCase();
    if (subtype && subtype !== what.toUpperCase()) what = `${what}, ${subtype}`;
  }
  return `${capitalised(what)}, ${plainSize(Number(binary[1]))}. Not stored: FailureMode keeps text only.`;
}

export function splitRedactedTokens(input: string): RedactedSegment[] {
  const parts = input.split(MARKER_REGEX);
  const out: RedactedSegment[] = [];
  for (const part of parts) {
    if (!part) continue;
    const plain = part.startsWith("[Not stored: ") ? notStoredInPlainWords(part) : null;
    if (plain) {
      out.push({ text: plain, isRedacted: false, isNotStored: true });
      continue;
    }
    out.push({
      text: part,
      isRedacted: part.startsWith("[REDACTED") && part.endsWith("]"),
    });
  }
  return out;
}

export function safeJsonStringify(value: unknown): string {
  if (value === undefined) return "";
  if (typeof value === "string") return value;
  try {
    return JSON.stringify(value, null, 2);
  } catch {
    return String(value);
  }
}

export async function copyToClipboard(text: string): Promise<boolean> {
  try {
    if (navigator.clipboard && window.isSecureContext) {
      await navigator.clipboard.writeText(text);
      return true;
    }
  } catch {
    // Fallback below
  }
  try {
    const textarea = document.createElement("textarea");
    textarea.value = text;
    textarea.style.position = "fixed";
    textarea.style.opacity = "0";
    document.body.appendChild(textarea);
    textarea.focus();
    textarea.select();
    const ok = document.execCommand("copy");
    document.body.removeChild(textarea);
    return ok;
  } catch {
    return false;
  }
}

export function downloadJsonFile(filename: string, data: unknown): void {
  const blob = new Blob([JSON.stringify(data, null, 2)], {
    type: "application/json;charset=utf-8",
  });
  const url = URL.createObjectURL(blob);
  const link = document.createElement("a");
  link.href = url;
  link.download = filename;
  document.body.appendChild(link);
  link.click();
  document.body.removeChild(link);
  setTimeout(() => URL.revokeObjectURL(url), 1000);
}

/** The mark on a run whose largest results were left out to make it fit. Null when there is none. */
export function shortenedOf(
  attributes: Record<string, unknown> | null | undefined,
): { results: number; bytes: number } | null {
  const mark = attributes?.["failuremode.shortened"];
  if (!mark || typeof mark !== "object") return null;
  const { results_not_stored: results, bytes_not_stored: bytes } = mark as Record<string, unknown>;
  if (typeof results !== "number" || results < 1) return null;
  return { results, bytes: typeof bytes === "number" ? bytes : 0 };
}

/** The same sentence the report uses for a shortened run. */
export function shortenedSentence(mark: { results: number; bytes: number }): string {
  const size = plainSize(mark.bytes);
  return mark.results === 1
    ? `This run was shortened: 1 result (${size} of text) was too large to keep.`
    : `This run was shortened: ${mark.results} results (${size} of text) were too large to keep.`;
}
