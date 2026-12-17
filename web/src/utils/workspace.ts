import type {
  FailureCode,
  FeedbackKind,
  HealthResponse,
  RunDetailResponse,
  RunSummary,
} from "../types";

export type Workspace = "personal" | "team" | "hub";

export function workspaceOf(health: HealthResponse | null): Workspace {
  if (!health) return "team";
  if (health.mode === "server") return "hub";
  if (health.sync_enabled || health.auth_required) return "team";
  return "personal";
}

export interface EscalateWording {
  button: string;
  again: string;
  healthyButton: string;
  drawerLabel: string;
  placeholder: string;
  send: string;
  toast: string;
}

const PERSONAL_WORDING: EscalateWording = {
  button: "Flag for follow-up",
  again: "Add another note",
  healthyButton: "Report a problem",
  drawerLabel: "Add a note for later (optional)",
  placeholder: "Example: expected every open pull request, not only the first page",
  send: "Save note",
  toast: "Saved. You will find it in your Inbox.",
};

const TEAM_WORDING: EscalateWording = {
  button: "Send to Engineering",
  again: "Send Another Note to Engineering",
  healthyButton: "Report a problem",
  drawerLabel: "Add a brief note for Engineering (optional)",
  placeholder: "Example: Expected around 900 leads for our Q4 outreach list",
  send: "Send Now",
  toast: "Saved here. It reaches the Engineering Inbox on the hub at the next sync.",
};

const HUB_WORDING: EscalateWording = {
  ...TEAM_WORDING,
  toast: "Sent. It is now in the Engineering Inbox.",
};

export function escalateWording(workspace: Workspace): EscalateWording {
  if (workspace === "personal") return PERSONAL_WORDING;
  if (workspace === "hub") return HUB_WORDING;
  return TEAM_WORDING;
}

export function feedbackLabel(kind: FeedbackKind, workspace: Workspace): string {
  switch (kind) {
    case "escalate_to_engineering":
      return workspace === "personal" ? "Flagged for follow-up" : "Escalated to Engineering";
    case "confirm_failure":
      return "Confirmed Failure";
    case "expected_behavior":
      return "Marked Expected";
  }
}

export function localizeNextStep(text: string, workspace: Workspace): string {
  if (workspace !== "personal") return text;
  return text
    .replace(/"Send to Engineering"/g, '"Flag for follow-up"')
    .replace(/Send to Engineering/g, "Flag for follow-up");
}

const CODE_LABEL: Record<FailureCode, string> = {
  SILENT_PAGINATION_TRUNCATION: "results were cut off before the last page",
  SWALLOWED_TOOL_ERROR: "a tool call failed and the answer did not say so",
  BASELINE_VOLUME_DROP: "far fewer results than this agent normally returns",
  SEMANTIC_CONSTRAINT_DRIFT: "the answer missed a stated requirement",
  CONTRACT_INVARIANT_VIOLATION: "the run broke a rule in its contract",
  ZERO_RESULT_ANOMALY: "an empty result where results were expected",
  PREMATURE_TERMINATION: "the run stopped before finishing",
  UNKNOWN: "an unclassified problem",
};

export function failureCodeSentence(code: FailureCode): string {
  return CODE_LABEL[code] ?? CODE_LABEL.UNKNOWN;
}

export function buildFixPrompt(run: RunSummary, detail: RunDetailResponse | undefined): string {
  const report = detail?.analyzed.report;
  const lines: string[] = [];
  lines.push(
    "FailureMode checked your last run and flagged it. A flag can be wrong, so check it before you change anything.",
  );
  lines.push("");
  lines.push(`What happened: ${report?.operator.what_happened ?? run.operator_what_happened}`);
  if (report?.operator.impact) {
    lines.push(`Impact: ${report.operator.impact}`);
  }

  const codes = report?.engineering.failure_codes ?? [];
  if (codes.length > 0) {
    lines.push(`Checks that failed: ${codes.map(failureCodeSentence).join("; ")}.`);
  }

  const spanIds = new Set(report?.engineering.span_ids ?? []);
  const tools = Array.from(
    new Set(
      (detail?.analyzed.run.spans ?? [])
        .filter((span) => spanIds.has(span.id))
        .map((span) => span.name)
        .filter(Boolean),
    ),
  );
  if (tools.length > 0) {
    lines.push(`Tool calls involved: ${tools.join(", ")}.`);
  }

  lines.push("");
  lines.push("First decide whether the flag is right. Compare it with what I asked you to do:");
  lines.push(
    '- If you did what I asked, or you already told me about the problem, the flag is wrong. Change nothing and tell me why it does not apply. I can then mark the run "This Was Expected".',
  );
  lines.push(
    "- If the flag is right, redo only the part that was missed. Leave everything else as it is.",
  );
  lines.push("");
  lines.push("When you redo it:");
  lines.push("- Fetch every page or item; do not stop at the first page.");
  lines.push("- If a tool call fails or is rate limited, wait and retry it.");
  lines.push(
    "- If something still cannot be completed, say exactly what is missing in your final answer instead of reporting success.",
  );
  lines.push("");
  lines.push(`FailureMode run id: ${run.run_id}`);
  return lines.join("\n");
}
