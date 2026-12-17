import React, { useEffect, useMemo, useRef, useState } from "react";
import { getRunDetail, submitRunFeedback } from "../api";
import type {
  DailyStatsResponse,
  FeedbackKind,
  RunDetailResponse,
  RunFeedback,
  RunSummary,
} from "../types";
import {
  copyToClipboard,
  formatExactTimestamp,
  formatOperatorLocation,
  formatRelativeTime,
} from "../utils/format";
import { escalationResult, type EscalationResult } from "../utils/alerts";
import {
  cardCoverageLine,
  foldUncheckedRules,
  coverageOf,
  labelKindOf,
  rulesNotCheckedHelp,
} from "../utils/coverage";
import { verdictLabel, type RunLabelKind } from "../utils/verdictLabel";
import {
  buildFixPrompt,
  escalateWording,
  feedbackLabel,
  localizeNextStep,
  type Workspace,
} from "../utils/workspace";
import { EmptyState } from "./EmptyState";
import { UncheckedRules } from "./UncheckedRules";
import { FirstRunChecklist } from "./FirstRunChecklist";
import {
  AlertOctagonIcon,
  AlertTriangleIcon,
  CheckCircleIcon,
  CopyIcon,
  FileTextIcon,
  SendIcon,
} from "./Icons";
import { TrendPanel } from "./TrendPanel";
import { verdictClass, VerdictIcon } from "./VerdictBadge";

interface OperatorViewProps {
  runs: RunSummary[];
  loading: boolean;
  workspace: Workspace;
  onRunsChanged: () => void;
  onOpenGuides: () => void;
  /** Opens Settings. Left out when this person cannot open Settings. */
  onOpenSettings?: () => void;
  /** Called after an alert was attempted, so the page can re-check FailureMode's own problems. */
  onSystemChanged?: () => void;
  detailsCache: Record<string, RunDetailResponse>;
  onCacheDetail: (runId: string, detail: RunDetailResponse) => void;
  onFeedbackRecorded: (runId: string, feedback: RunFeedback) => void;
  onAuthError: (message: string) => void;
  onNotify: (message: string, tone?: "success" | "error" | "info") => void;
  /** Runs and flagged runs per day. Null when this server does not report them. */
  daily: DailyStatsResponse | null;
  dailyFailed: boolean;
  /** Opens a run in Run details. Left out when this person cannot open that page. */
  onOpenDetails?: (runId: string) => void;
  /** A run opened from a link. Its card is shown first, whatever the filters say. */
  focusRunId: string | null;
  onClearFocus: () => void;
  /** Whether FailureMode runs with a model as second review. Undefined when not known. */
  modelCritic?: boolean;
}

const PREFETCH_LIMIT = 15;

/**
 * The groups the page filters by. The two labels that need a person stand alone. Verified
 * and Nothing to check share one group, and each card in it keeps its own label.
 */
type StatusFilter = "all" | "silent_failure" | "needs_review" | "no_problems";

const NO_PROBLEMS_LABEL = "No problems found";

function filterOf(kind: RunLabelKind): Exclude<StatusFilter, "all"> {
  return kind === "silent_failure" || kind === "needs_review" ? kind : "no_problems";
}

export const OperatorView: React.FC<OperatorViewProps> = ({
  runs,
  loading,
  workspace,
  onRunsChanged,
  onOpenGuides,
  onOpenSettings,
  onSystemChanged,
  detailsCache,
  onCacheDetail,
  onFeedbackRecorded,
  onAuthError,
  onNotify,
  daily,
  dailyFailed,
  onOpenDetails,
  focusRunId,
  onClearFocus,
  modelCritic,
}) => {
  const [statusFilter, setStatusFilter] = useState<StatusFilter>("all");
  const [agentFilter, setAgentFilter] = useState<string>("all");
  const [loadingIds, setLoadingIds] = useState<Record<string, boolean>>({});
  const [submittingKey, setSubmittingKey] = useState<string | null>(null);
  const [escalateOpenId, setEscalateOpenId] = useState<string | null>(null);
  const [escalateNotes, setEscalateNotes] = useState<Record<string, string>>({});
  const [copiedPromptId, setCopiedPromptId] = useState<string | null>(null);
  const [escalationResults, setEscalationResults] = useState<Record<string, EscalationResult>>({});
  // What the server said a saved note did not do, by run. Shown on the card.
  const [feedbackLimits, setFeedbackLimits] = useState<Record<string, string>>({});
  const wording = escalateWording(workspace);

  const inFlightRef = useRef<Set<string>>(new Set());
  const mountedRef = useRef(true);
  useEffect(() => {
    mountedRef.current = true;
    return () => {
      mountedRef.current = false;
    };
  }, []);

  // The label of every loaded run. A clean run counts as verified only when an outside
  // tool result was checked, so the counts always add up to the number of runs.
  const kinds = useMemo(() => {
    const byId: Record<string, RunLabelKind> = {};
    for (const r of runs) byId[r.run_id] = labelKindOf(r, detailsCache[r.run_id]);
    return byId;
  }, [runs, detailsCache]);

  const counts = useMemo(() => {
    const tally: Record<RunLabelKind, number> = {
      verified: 0,
      nothing_to_check: 0,
      needs_review: 0,
      silent_failure: 0,
    };
    for (const r of runs) tally[kinds[r.run_id]]++;
    return tally;
  }, [runs, kinds]);

  // The filter pills say how many runs each would show, so they count within the chosen agent.
  const pillCounts = useMemo(() => {
    const tally: Record<StatusFilter, number> = {
      all: 0,
      silent_failure: 0,
      needs_review: 0,
      no_problems: 0,
    };
    for (const r of runs) {
      if (agentFilter !== "all" && r.identity.agent_id !== agentFilter) continue;
      tally.all++;
      tally[filterOf(kinds[r.run_id])]++;
    }
    return tally;
  }, [runs, kinds, agentFilter]);

  const agents = useMemo(() => {
    const set = new Set<string>();
    for (const r of runs) {
      if (r.identity.agent_id) set.add(r.identity.agent_id);
    }
    return Array.from(set).sort();
  }, [runs]);

  const filteredRuns = useMemo(() => {
    const matching = runs.filter((r) => {
      if (statusFilter !== "all" && filterOf(kinds[r.run_id]) !== statusFilter) return false;
      if (agentFilter !== "all" && r.identity.agent_id !== agentFilter) return false;
      return true;
    });
    const linked = focusRunId ? runs.find((r) => r.run_id === focusRunId) : undefined;
    if (!linked) return matching;
    return [linked, ...matching.filter((r) => r.run_id !== linked.run_id)];
  }, [runs, kinds, statusFilter, agentFilter, focusRunId]);

  const departmentCount = useMemo(
    () => new Set((daily?.agents ?? []).map((a) => a.department_id)).size,
    [daily],
  );

  const fetchRunDetail = async (runId: string) => {
    if (detailsCache[runId] || inFlightRef.current.has(runId)) return;
    inFlightRef.current.add(runId);
    setLoadingIds((prev) => ({ ...prev, [runId]: true }));
    try {
      const detail = await getRunDetail(runId);
      onCacheDetail(runId, detail);
    } catch (err) {
      const status = (err as { status?: number })?.status;
      if (status === 401) {
        onAuthError("Please enter your API key to view run details.");
      }
    } finally {
      inFlightRef.current.delete(runId);
      setLoadingIds((prev) => {
        const next = { ...prev };
        delete next[runId];
        return next;
      });
    }
  };

  // Automatically prefetch top 15 visible runs in parallel so every card shows
  // What happened, Impact on your output, Suggested next step, and feedback immediately.
  useEffect(() => {
    const toFetch = filteredRuns
      .slice(0, PREFETCH_LIMIT)
      .map((r) => r.run_id)
      .filter((id) => !detailsCache[id] && !inFlightRef.current.has(id));

    if (toFetch.length === 0) return;

    toFetch.forEach((id) => inFlightRef.current.add(id));
    setLoadingIds((prev) => {
      const next = { ...prev };
      for (const id of toFetch) next[id] = true;
      return next;
    });

    void Promise.allSettled(
      toFetch.map(async (id) => {
        try {
          const detail = await getRunDetail(id);
          if (mountedRef.current) {
            onCacheDetail(id, detail);
          }
        } catch (err) {
          const status = (err as { status?: number })?.status;
          if (mountedRef.current && status === 401) {
            onAuthError("Please enter your API key to view run details.");
          }
        } finally {
          inFlightRef.current.delete(id);
          if (mountedRef.current) {
            setLoadingIds((prev) => {
              const next = { ...prev };
              delete next[id];
              return next;
            });
          }
        }
      }),
    );
  }, [filteredRuns, detailsCache, onCacheDetail, onAuthError]);

  const handleFeedback = async (runId: string, kind: FeedbackKind, note?: string) => {
    const key = `${runId}:${kind}`;
    setSubmittingKey(key);
    try {
      const trimmedNote = note?.trim();
      const recorded = await submitRunFeedback(runId, {
        kind,
        note: trimmedNote ? trimmedNote : undefined,
      });
      if (detailsCache[runId]) {
        onFeedbackRecorded(runId, recorded);
      } else {
        void fetchRunDetail(runId);
      }
      if (kind === "escalate_to_engineering") {
        setEscalateOpenId(null);
        setEscalateNotes((prev) => ({ ...prev, [runId]: "" }));
        // The result stays on the card, next to the button that was pressed, so it cannot
        // be missed the way a toast can.
        setEscalationResults((prev) => ({
          ...prev,
          [runId]: escalationResult(
            recorded.notification,
            workspace,
            wording.toast,
            Boolean(onOpenSettings),
          ),
        }));
        onRunsChanged();
        onSystemChanged?.();
      } else if (kind === "confirm_failure") {
        onNotify("Thank you — marked as Confirmed Failure.", "success");
      } else if (recorded.limited) {
        // The note was saved, but it did less than the person may expect. That stays on
        // the card, next to the button, so it is not missed the way a toast can be.
        const limited = recorded.limited;
        setFeedbackLimits((prev) => ({ ...prev, [runId]: limited }));
      } else {
        setFeedbackLimits((prev) => {
          if (!(runId in prev)) return prev;
          const next = { ...prev };
          delete next[runId];
          return next;
        });
        onNotify("Thank you — marked as Expected Behavior.", "success");
      }
    } catch (err) {
      const status = (err as { status?: number })?.status;
      if (status === 401) {
        onAuthError("Your API key is missing or invalid. Please sign in to submit feedback.");
      } else {
        onNotify(
          err instanceof Error ? err.message : "Could not save your feedback. Please try again.",
          "error",
        );
      }
    } finally {
      setSubmittingKey(null);
    }
  };

  const hasFilters = statusFilter !== "all" || agentFilter !== "all";
  const showChecklist = !loading && runs.length === 0 && workspace !== "hub";

  const handleCopyPrompt = async (run: RunSummary) => {
    const ok = await copyToClipboard(buildFixPrompt(run, detailsCache[run.run_id]));
    if (ok) {
      setCopiedPromptId(run.run_id);
      window.setTimeout(() => setCopiedPromptId(null), 2000);
      onNotify(
        "Prompt copied. Paste it into your agent: it checks the flag first, then redoes what was missed.",
        "success",
      );
    } else {
      onNotify("Could not copy to the clipboard.", "error");
    }
  };

  return (
    <div className="operator-layout">
      <section className="operator-intro">
        <div>
          <h1 className="page-title">Agent Run Health</h1>
          <p className="page-subtitle">
            Plain-English checks on whether your automated agents returned complete, trustworthy
            results.
          </p>
        </div>
      </section>

      {!showChecklist && (
      <>
      <section className="operator-kpi-grid" aria-label="Run health summary">
        <button
          type="button"
          className={`operator-kpi-card kpi-verified ${statusFilter === "no_problems" ? "kpi-selected" : ""}`}
          data-kpi="no_problems"
          onClick={() => setStatusFilter(statusFilter === "no_problems" ? "all" : "no_problems")}
        >
          <div className="operator-kpi-top">
            <span className="operator-kpi-label">{NO_PROBLEMS_LABEL}</span>
            <CheckCircleIcon size={20} className="text-emerald" />
          </div>
          <div className="operator-kpi-value">{counts.verified + counts.nothing_to_check}</div>
          <div className="operator-kpi-hint">
            {counts.nothing_to_check === 0
              ? "The checks found no problem in what FailureMode could see"
              : `${counts.verified} verified. ${counts.nothing_to_check} had no outside tool result to check`}
          </div>
        </button>

        <button
          type="button"
          className={`operator-kpi-card kpi-caveat ${statusFilter === "needs_review" ? "kpi-selected" : ""}`}
          data-kpi="needs_review"
          onClick={() => setStatusFilter(statusFilter === "needs_review" ? "all" : "needs_review")}
        >
          <div className="operator-kpi-top">
            <span className="operator-kpi-label">{verdictLabel("needs_review")}</span>
            <AlertTriangleIcon size={20} className="text-amber" />
          </div>
          <div className="operator-kpi-value">{counts.needs_review}</div>
          <div className="operator-kpi-hint">
            Could not be settled either way. Check before acting
          </div>
        </button>

        <button
          type="button"
          className={`operator-kpi-card kpi-failure ${statusFilter === "silent_failure" ? "kpi-selected" : ""}`}
          data-kpi="silent_failure"
          onClick={() =>
            setStatusFilter(statusFilter === "silent_failure" ? "all" : "silent_failure")
          }
        >
          <div className="operator-kpi-top">
            <span className="operator-kpi-label">Silent Failures Caught</span>
            <AlertOctagonIcon size={20} className="text-crimson" />
          </div>
          <div className="operator-kpi-value">{counts.silent_failure}</div>
          <div className="operator-kpi-hint">
            Agent looked finished, but key results or checks were missing
          </div>
        </button>
      </section>

      <TrendPanel
        stats={daily}
        failed={dailyFailed}
        showDepartment={departmentCount > 1}
        activeAgent={agentFilter}
        onSelectAgent={setAgentFilter}
      />

      <section className="filter-bar operator-filter-bar" aria-label="Filter agent runs">
        <div className="status-pill-group" role="group" aria-label="Filter by status">
          {[
            { id: "all" as const, label: `All (${pillCounts.all})` },
            {
              id: "silent_failure" as const,
              label: `${verdictLabel("silent_failure")} (${pillCounts.silent_failure})`,
            },
            {
              id: "needs_review" as const,
              label: `${verdictLabel("needs_review")} (${pillCounts.needs_review})`,
            },
            { id: "no_problems" as const, label: `${NO_PROBLEMS_LABEL} (${pillCounts.no_problems})` },
          ].map((item) => (
            <button
              key={item.id}
              type="button"
              className={`filter-pill ${statusFilter === item.id ? "active" : ""} filter-pill-${item.id}`}
              data-filter={item.id}
              onClick={() => setStatusFilter(item.id)}
            >
              {item.label}
            </button>
          ))}
        </div>

        <div className="filter-select-group">
          <label className="select-label">
            <span>Agent</span>
            <select
              className="select-input"
              value={agentFilter}
              onChange={(e) => setAgentFilter(e.target.value)}
            >
              <option value="all">All agents</option>
              {agents.map((agent) => (
                <option key={agent} value={agent}>
                  {agent}
                </option>
              ))}
            </select>
          </label>
        </div>
      </section>
      </>
      )}

      {loading && runs.length === 0 ? (
        <div className="loading-card">Checking recent agent runs…</div>
      ) : showChecklist ? (
        <FirstRunChecklist
          workspace={workspace}
          onRunsChanged={onRunsChanged}
          onOpenGuides={onOpenGuides}
          onNotify={onNotify}
        />
      ) : filteredRuns.length === 0 ? (
        <EmptyState
          audience="operator"
          filtered={runs.length > 0 && hasFilters}
          onResetFilters={() => {
            setStatusFilter("all");
            setAgentFilter("all");
          }}
        />
      ) : (
        <div className="operator-cards-list">
          {filteredRuns.map((run) => {
            const detail = detailsCache[run.run_id];
            const isLoadingDetail = Boolean(loadingIds[run.run_id]);
            const operatorReport = detail?.analyzed.report.operator;
            const feedbackList = detail?.feedback ?? [];
            const isNonHealthy = run.verdict_status !== "healthy";

            const hasEscalated = feedbackList.some(
              (f) => f.kind === "escalate_to_engineering",
            );
            const hasConfirmed = feedbackList.some((f) => f.kind === "confirm_failure");
            const hasExpected = feedbackList.some((f) => f.kind === "expected_behavior");

            const kind = kinds[run.run_id];
            const coverage = coverageOf(run, detail);
            const coverageText = cardCoverageLine(run.verdict_status, coverage);
            const rulesNotChecked = coverage?.mission_rules_not_checked ?? [];
            const ruleReasons = coverage?.mission_rule_reasons ?? {};

            const whatHappened =
              operatorReport?.what_happened ?? run.operator_what_happened;
            const impactText = foldUncheckedRules(operatorReport?.impact, rulesNotChecked, ruleReasons);
            const nextStepText = operatorReport?.next_step
              ? localizeNextStep(operatorReport.next_step, workspace)
              : undefined;

            const isEscalateOpen = escalateOpenId === run.run_id;
            const sendResult = escalationResults[run.run_id];
            const feedbackLimit = feedbackLimits[run.run_id];
            const isLinked = run.run_id === focusRunId;

            return (
              <article
                key={run.run_id}
                className={`operator-run-card status-border-${
                  kind === "nothing_to_check" ? kind : run.verdict_status
                }${isLinked ? " operator-run-card-linked" : ""}`}
                data-run-id={run.run_id}
                data-label-kind={kind}
              >
                {isLinked && (
                  <div className="linked-run-note" data-testid="linked-run-note">
                    <span>You opened this run from a link, so it is shown first.</span>
                    <button type="button" className="link-btn" onClick={onClearFocus}>
                      Show the usual order
                    </button>
                  </div>
                )}
                <div className="operator-card-header">
                  <div className="operator-card-identity">
                    <span className={`verdict-badge ${verdictClass(kind)}`}>
                      <VerdictIcon kind={kind} size={14} />
                      <span>{verdictLabel(kind)}</span>
                    </span>
                    <h2 className="operator-agent-name">
                      {run.identity.agent_id}
                      {run.sample ? <span className="mono-chip sample-tag">sample</span> : null}
                    </h2>
                  </div>

                  <div className="operator-card-meta">
                    <span className="meta-item">
                      <strong>Run by:</strong> {run.identity.user_id}
                    </span>
                    <span className="meta-dot">•</span>
                    <span className="meta-item">
                      <strong>Location:</strong> {formatOperatorLocation(run.identity.deployment_mode)}
                    </span>
                    <span className="meta-dot">•</span>
                    <time
                      className="meta-item"
                      dateTime={run.ended_at}
                      title={formatExactTimestamp(run.ended_at)}
                    >
                      {formatRelativeTime(run.ended_at)}
                    </time>
                  </div>
                </div>

                {coverageText && (
                  <p className="coverage-line" data-testid="coverage-line">
                    {coverageText}
                  </p>
                )}

                <div className="operator-sections-grid">
                  {kind === "needs_review" ? (
                    <div className="operator-section operator-section-reason" data-testid="review-reason">
                      <div className="operator-section-label">Reason</div>
                      <p className="operator-section-text">{whatHappened}</p>
                    </div>
                  ) : (
                    <div className="operator-section">
                      <div className="operator-section-label">What happened</div>
                      <p className="operator-section-text">{whatHappened}</p>
                    </div>
                  )}

                  <div className="operator-section">
                    <div className="operator-section-label">Impact on your output</div>
                    {impactText ? (
                      <p className="operator-section-text">{impactText}</p>
                    ) : isLoadingDetail ? (
                      <div className="skeleton-line" aria-label="Loading impact summary" />
                    ) : (
                      <button
                        type="button"
                        className="link-btn"
                        onClick={() => void fetchRunDetail(run.run_id)}
                      >
                        Load full impact and next step
                      </button>
                    )}
                    <UncheckedRules
                      rules={rulesNotChecked}
                      reasons={ruleReasons}
                      namedAbove={rulesNotChecked.every((rule) => impactText?.includes(rule))}
                      help={rulesNotCheckedHelp(detail?.analyzed.tier1, modelCritic)}
                    />
                  </div>

                  <div className="operator-section">
                    <div className="operator-section-label">Suggested next step</div>
                    {nextStepText ? (
                      <p className="operator-section-text">{nextStepText}</p>
                    ) : isLoadingDetail ? (
                      <div className="skeleton-line" aria-label="Loading suggested next step" />
                    ) : (
                      <p className="operator-section-muted">
                        Click &ldquo;Load full impact and next step&rdquo; to see recommended actions.
                      </p>
                    )}
                  </div>
                </div>

                {feedbackList.length > 0 && (
                  <div className="feedback-pills-row">
                    {feedbackList.map((fb, idx) => (
                      <span
                        key={`${fb.created_at}-${idx}`}
                        className={`feedback-status-pill feedback-${fb.kind}`}
                        title={
                          fb.note
                            ? `${feedbackLabel(fb.kind, workspace)} by ${fb.actor}: "${fb.note}"`
                            : `${feedbackLabel(fb.kind, workspace)} by ${fb.actor}`
                        }
                      >
                        <CheckCircleIcon size={13} />
                        <span>{feedbackLabel(fb.kind, workspace)}</span>
                        {fb.note && <span className="feedback-note-snippet">“{fb.note}”</span>}
                      </span>
                    ))}
                  </div>
                )}

                {isEscalateOpen && (
                  <div className="escalate-note-drawer">
                    <label
                      className="escalate-note-label"
                      htmlFor={`escalate-note-${run.run_id}`}
                    >
                      {wording.drawerLabel}
                    </label>
                    <div className="escalate-note-row">
                      <input
                        id={`escalate-note-${run.run_id}`}
                        type="text"
                        className="text-input"
                        placeholder={wording.placeholder}
                        value={escalateNotes[run.run_id] ?? ""}
                        onChange={(e) =>
                          setEscalateNotes((prev) => ({
                            ...prev,
                            [run.run_id]: e.target.value,
                          }))
                        }
                        onKeyDown={(e) => {
                          if (e.key === "Enter") {
                            e.preventDefault();
                            void handleFeedback(
                              run.run_id,
                              "escalate_to_engineering",
                              escalateNotes[run.run_id],
                            );
                          }
                        }}
                        autoFocus
                      />
                      <button
                        type="button"
                        className="btn btn-danger btn-sm"
                        disabled={submittingKey === `${run.run_id}:escalate_to_engineering`}
                        onClick={() =>
                          void handleFeedback(
                            run.run_id,
                            "escalate_to_engineering",
                            escalateNotes[run.run_id],
                          )
                        }
                      >
                        <SendIcon size={14} />
                        <span>
                          {submittingKey === `${run.run_id}:escalate_to_engineering`
                            ? "Saving…"
                            : wording.send}
                        </span>
                      </button>
                      <button
                        type="button"
                        className="btn btn-secondary btn-sm"
                        onClick={() => setEscalateOpenId(null)}
                      >
                        Cancel
                      </button>
                    </div>
                  </div>
                )}

                {sendResult && !isEscalateOpen && (
                  <div
                    className={`escalation-result escalation-result-${sendResult.tone}`}
                    role="status"
                    data-testid="escalation-result"
                  >
                    {sendResult.tone === "warn" ? (
                      <AlertTriangleIcon size={15} />
                    ) : (
                      <CheckCircleIcon size={15} />
                    )}
                    <span>{sendResult.text}</span>
                    {sendResult.offerSettings && onOpenSettings && (
                      <button type="button" className="link-btn" onClick={onOpenSettings}>
                        Open Settings
                      </button>
                    )}
                  </div>
                )}

                {feedbackLimit && (
                  <div
                    className="escalation-result escalation-result-warn"
                    role="status"
                    data-testid="feedback-limited"
                  >
                    <AlertTriangleIcon size={15} />
                    <span>{feedbackLimit}</span>
                  </div>
                )}

                <div className="operator-card-actions">
                  <div className="action-buttons-left">
                    <button
                      type="button"
                      className={`btn btn-sm ${
                        isNonHealthy && !hasEscalated ? "btn-primary" : "btn-secondary"
                      }`}
                      disabled={submittingKey !== null}
                      onClick={() => setEscalateOpenId(isEscalateOpen ? null : run.run_id)}
                    >
                      <SendIcon size={14} />
                      <span>
                        {hasEscalated
                          ? wording.again
                          : isNonHealthy
                            ? wording.button
                            : wording.healthyButton}
                      </span>
                    </button>

                    {run.verdict_status === "silent_failure" && (
                      <button
                        type="button"
                        className="btn btn-sm btn-secondary"
                        title="Copies a short prompt that tells your agent what was flagged, so it can check the flag and redo what it missed"
                        onClick={() => void handleCopyPrompt(run)}
                      >
                        <CopyIcon size={14} />
                        <span>
                          {copiedPromptId === run.run_id ? "Copied" : "Copy prompt for my agent"}
                        </span>
                      </button>
                    )}

                    <button
                      type="button"
                      className={`btn btn-sm ${hasConfirmed ? "btn-active-crimson" : "btn-secondary"}`}
                      disabled={submittingKey === `${run.run_id}:confirm_failure`}
                      onClick={() => void handleFeedback(run.run_id, "confirm_failure")}
                    >
                      <span>
                        {submittingKey === `${run.run_id}:confirm_failure`
                          ? "Saving…"
                          : "Confirm Failure"}
                      </span>
                    </button>

                    <button
                      type="button"
                      className={`btn btn-sm ${hasExpected ? "btn-active-emerald" : "btn-secondary"}`}
                      disabled={submittingKey === `${run.run_id}:expected_behavior`}
                      onClick={() => void handleFeedback(run.run_id, "expected_behavior")}
                    >
                      <span>
                        {submittingKey === `${run.run_id}:expected_behavior`
                          ? "Saving…"
                          : "This Was Expected"}
                      </span>
                    </button>

                    {onOpenDetails && (
                      <button
                        type="button"
                        className="btn btn-sm btn-secondary"
                        title="Opens this run in full: where and when the problem happened, and every step the agent took"
                        data-testid="open-run-details"
                        onClick={() => onOpenDetails(run.run_id)}
                      >
                        <FileTextIcon size={14} />
                        <span>{workspace === "personal" ? "Run details" : "Open in Runs"}</span>
                      </button>
                    )}
                  </div>

                  {typeof run.output_item_count === "number" && (
                    <span className="output-count-chip">
                      {run.output_item_count}{" "}
                      {run.output_item_count === 1 ? "item returned" : "items returned"}
                    </span>
                  )}
                </div>
              </article>
            );
          })}
        </div>
      )}
    </div>
  );
};
