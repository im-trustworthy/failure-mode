import type { RunCoverage, VerdictStatus } from "../types";

/**
 * What a run is called on screen. The server sends three verdicts. A clean verdict is shown
 * as one of two labels, because a run with nothing to check did not have errors ruled out.
 */
export type RunLabelKind = "verified" | "nothing_to_check" | "needs_review" | "silent_failure";

/** The order labels are listed in, most urgent first. */
export const RUN_LABEL_KINDS: RunLabelKind[] = [
  "silent_failure",
  "needs_review",
  "verified",
  "nothing_to_check",
];

/**
 * The wording of every verdict label in the dashboard: cards, tiles, filters, the run
 * table, search and the Inbox all read it from here. Change a label on its line below.
 */
export function verdictLabel(kind: RunLabelKind): string {
  switch (kind) {
    case "verified":
      return "Verified";
    case "nothing_to_check":
      return "Nothing to check";
    case "needs_review":
      return "Needs review";
    case "silent_failure":
      return "Silent failure";
  }
}

/**
 * Which label a run gets. A clean run keeps "verified" only when at least one outside tool
 * result was checked. A clean run recorded before coverage was counted (coverage unknown)
 * keeps the label the server gave it.
 */
export function runLabelKind(
  status: VerdictStatus,
  coverage: RunCoverage | null | undefined,
): RunLabelKind {
  if (status === "silent_failure") return "silent_failure";
  if (status === "caveat") return "needs_review";
  return coverage && coverage.inspected === 0 ? "nothing_to_check" : "verified";
}

/** The server verdict to ask for when filtering by a label. */
export function verdictForLabelKind(kind: RunLabelKind): VerdictStatus {
  if (kind === "silent_failure") return "silent_failure";
  if (kind === "needs_review") return "caveat";
  return "healthy";
}
