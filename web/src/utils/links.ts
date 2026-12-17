import type { NavSection } from "../components/Sidebar";
import type { RunDetailResponse, RunSummary } from "../types";

export const RUN_ID_PATTERN = /^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$/i;
export const ISSUE_ID_PATTERN = /^FM-[0-9A-F]{6,16}$/i;

const SECTIONS: NavSection[] = [
  "operator",
  "issues",
  "engineering",
  "contracts",
  "audit",
  "settings",
  "access",
  "redaction",
  "guides",
];

export function isNavSection(value: string | null): value is NavSection {
  return value !== null && (SECTIONS as string[]).includes(value);
}

export interface DashboardLocation {
  view: NavSection | null;
  run: string | null;
  issue: string | null;
}

export function normalizeRunId(value: string): string {
  return value.trim().toLowerCase();
}

export function normalizeIssueId(value: string): string {
  return value.trim().toUpperCase();
}

/** What the address bar asks for: a section, one run, or one issue. */
export function readLocation(search: string = window.location.search): DashboardLocation {
  try {
    const params = new URLSearchParams(search);
    const view = params.get("view");
    const run = params.get("run")?.trim();
    const issue = params.get("issue")?.trim();
    return {
      view: isNavSection(view) ? view : null,
      run: run ? normalizeRunId(run) : null,
      issue: !run && issue ? normalizeIssueId(issue) : null,
    };
  } catch {
    return { view: null, run: null, issue: null };
  }
}

export interface OpenState {
  section: NavSection;
  runId: string | null;
  issueId: string | null;
}

/** The query string that reopens what is on screen. */
export function buildSearch(open: OpenState): string {
  const params = new URLSearchParams();
  if (open.section === "engineering" && open.runId) {
    params.set("run", open.runId);
  } else if (open.section === "issues" && open.issueId) {
    params.set("issue", open.issueId);
  } else {
    params.set("view", open.section);
    if (open.section === "operator" && open.runId) params.set("run", open.runId);
  }
  return `?${params.toString()}`;
}

function dashboardBase(): string {
  return `${window.location.origin}${window.location.pathname}`;
}

export function runLink(runId: string): string {
  return `${dashboardBase()}?run=${encodeURIComponent(runId)}`;
}

export function issueLink(fingerprint: string): string {
  return `${dashboardBase()}?issue=${encodeURIComponent(fingerprint)}`;
}

/** The list row for a run that was opened by ID and is not among the loaded runs. */
export function summaryFromDetail(detail: RunDetailResponse): RunSummary {
  const { run, report, critic } = detail.analyzed;
  const eng = report.engineering;
  const started = Date.parse(run.started_at);
  const ended = Date.parse(run.ended_at);
  return {
    run_id: run.id,
    identity: run.identity,
    started_at: run.started_at,
    ended_at: run.ended_at,
    duration_ms: Number.isFinite(started) && Number.isFinite(ended) ? Math.max(0, ended - started) : 0,
    run_status: run.status,
    verdict_status: report.status,
    badge: report.operator?.badge ?? "",
    operator_what_happened: report.operator?.what_happened ?? "",
    failure_codes: eng?.failure_codes ?? [],
    severity: eng?.severity ?? "info",
    confidence: eng?.confidence ?? 0,
    output_item_count: run.output_item_count ?? null,
    secrets_scrubbed: run.redaction_summary?.secrets_scrubbed ?? 0,
    has_critic: Boolean(eng?.critic ?? critic),
    feedback_count: detail.feedback?.length ?? 0,
    coverage: detail.analyzed.tier1?.coverage ?? null,
  };
}
