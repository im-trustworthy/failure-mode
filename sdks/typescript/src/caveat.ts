/**
 * Inline plain-English terminal caveat display for business operators.
 */

import type { RunReport, VerdictStatus } from "./types.js";

export interface FormatOperatorCaveatOptions {
  /** Force ANSI color on or off. Auto-respects `NO_COLOR` and TTY detection when omitted. */
  color?: boolean;
  /** Include the Run ID line. Defaults to `true`. */
  includeRunId?: boolean;
  /**
   * The run went to a local companion, where the dashboard's button reads "Flag for
   * follow-up" instead of "Send to Engineering". Defaults to `false`.
   */
  local?: boolean;
}

/** The next step in the words of the dashboard the person will open. */
export function localizeNextStep(text: string, local: boolean): string {
  return local ? text.replace(/Send to Engineering/g, "Flag for follow-up") : text;
}

const ANSI_RESET = "\x1b[0m";
const ANSI_BOLD = "\x1b[1m";
const ANSI_DIM = "\x1b[2m";
const ANSI_GREEN = "\x1b[32m";
const ANSI_YELLOW = "\x1b[33m";
const ANSI_RED = "\x1b[31m";

function shouldUseColor(colorOption?: boolean): boolean {
  if (process.env.NO_COLOR !== undefined && process.env.NO_COLOR !== "") {
    return false;
  }
  if (colorOption !== undefined) {
    return colorOption;
  }
  return Boolean(process.stdout?.isTTY);
}

function statusBadge(status: VerdictStatus): string {
  switch (status) {
    case "healthy":
      return "[VERIFIED]";
    case "caveat":
      return "[NEEDS REVIEW]";
    case "silent_failure":
      return "[SILENT FAILURE DETECTED]";
  }
}

function accentColor(status: VerdictStatus): string {
  switch (status) {
    case "healthy":
      return ANSI_GREEN;
    case "caveat":
      return ANSI_YELLOW;
    case "silent_failure":
      return ANSI_RED;
  }
}

function borderChar(status: VerdictStatus): string {
  switch (status) {
    case "healthy":
      return "-";
    case "caveat":
      return "=";
    case "silent_failure":
      return "#";
  }
}

/**
 * Formats a `RunReport` into a crisp, plain-English terminal caveat box/banner
 * tailored to non-technical operators.
 */
export function formatOperatorCaveat(
  report: RunReport,
  options?: FormatOperatorCaveatOptions,
): string {
  const useColor = shouldUseColor(options?.color);
  const includeRunId = options?.includeRunId ?? true;

  const badge = statusBadge(report.status);
  const accent = accentColor(report.status);
  const bar = borderChar(report.status).repeat(72);
  const divider = "-".repeat(72);

  const paint = (text: string, code: string): string =>
    useColor ? `${code}${text}${ANSI_RESET}` : text;

  const headerText = `${badge} FailureMode`;
  const lines: string[] = [
    paint(bar, accent),
    paint(headerText, `${ANSI_BOLD}${accent}`),
    paint(divider, ANSI_DIM),
    `  ${paint("What happened:", ANSI_BOLD)} ${report.operator.what_happened}`,
    `  ${paint("Impact:", ANSI_BOLD)}        ${report.operator.impact}`,
    `  ${paint("Next step:", ANSI_BOLD)}     ${localizeNextStep(report.operator.next_step, options?.local ?? false)}`,
  ];

  if (includeRunId) {
    lines.push(`  ${paint("Run ID:", ANSI_BOLD)}        ${report.run_id}`);
  }

  lines.push(paint(bar, accent));

  return lines.join("\n");
}
