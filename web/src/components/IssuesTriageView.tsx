import React, { useEffect, useMemo, useRef, useState } from "react";
import {
  ApiError,
  createLinearIssueFromTracked,
  deleteSuppression,
  getContractProposal,
  getIssueTriage,
  getReplayFixture,
  updateIssueStatus,
  upsertContract,
} from "../api";
import type {
  ContractProposal,
  FailureCode,
  InboxEscalation,
  IssueStatus,
  LinearCreatedIssue,
  MissionContract,
  RunSummary,
  Severity,
  SimilarGroup,
  SuppressionRule,
  TrackedIssue,
  TriageRecommendation,
} from "../types";
import { inboxAlertLine } from "../utils/alerts";
import { coverageOf } from "../utils/coverage";
import {
  copyToClipboard,
  countOf,
  formatRelativeTime,
} from "../utils/format";
import {
  buildGroupPrompt,
  buildIssuePrompt,
  DEFAULT_FILTERS,
  filterIssues,
  INBOX_SORTS,
  isReportedByPerson,
  issueHeadline,
  sectionIssues,
  SEVERITIES,
  sortIssues,
  type InboxFilters,
  type InboxSort,
} from "../utils/inbox";
import { issueLink } from "../utils/links";
import { runLabelKind, verdictLabel } from "../utils/verdictLabel";
import type { Workspace } from "../utils/workspace";
import { CopyIcon, LinkChainIcon } from "./Icons";

/** What each kind of issue is, in plain words, for the pill on the triage card. */
const TRIAGE_KIND: Record<string, string> = {
  upstream_outage: "Outside service down",
  instruction_drift: "Instructions not followed",
  code_regression: "Code fault",
  needs_investigation: "Needs a look",
};

interface IssuesTriageViewProps {
  issues: TrackedIssue[];
  escalations: Record<string, InboxEscalation[]>;
  needsAttention: string[];
  similarGroups: SimilarGroup[];
  workspace: Workspace;
  suppressions: SuppressionRule[];
  /** The loaded runs, used to say what a flagged run was labelled. */
  runs: RunSummary[];
  loading: boolean;
  /** The issue someone picked. Kept by the page so the address bar can name it. */
  selectedFp: string | null;
  onSelectIssue: (fingerprint: string) => void;
  /** Tells the page which issue is on screen, including the first one shown by default. */
  onActiveIssueChange: (fingerprint: string | null) => void;
  /** Goes up by one when an issue is opened from a link or from search, to bring it into view. */
  revealKey: number;
  onIssueUpdated: (issue: TrackedIssue) => void;
  onSuppressionDeleted: (id: string) => void;
  onContractApplied: (contract: MissionContract) => void;
  onAuthError: (msg: string) => void;
  onNotify: (msg: string, tone?: "success" | "error" | "info") => void;
}

export const IssuesTriageView: React.FC<IssuesTriageViewProps> = ({
  issues,
  escalations,
  needsAttention,
  similarGroups,
  workspace,
  suppressions,
  runs,
  loading,
  selectedFp,
  onSelectIssue,
  onActiveIssueChange,
  revealKey,
  onIssueUpdated,
  onSuppressionDeleted,
  onContractApplied,
  onAuthError,
  onNotify,
}) => {
  const [filters, setFilters] = useState<InboxFilters>(DEFAULT_FILTERS);
  const [sort, setSort] = useState<InboxSort>("attention");
  const [grouped, setGrouped] = useState(true);
  const [triage, setTriage] = useState<TriageRecommendation | null>(null);
  const [triageLoading, setTriageLoading] = useState(false);
  const [proposal, setProposal] = useState<ContractProposal | null>(null);
  const [createdLinear, setCreatedLinear] = useState<LinearCreatedIssue | null>(null);
  const [busyAction, setBusyAction] = useState<string | null>(null);
  const detailRef = useRef<HTMLDivElement | null>(null);
  const listRef = useRef<HTMLDivElement | null>(null);
  const runsById = useMemo(() => new Map(runs.map((r) => [r.run_id, r])), [runs]);

  const selectIssue = (fingerprint: string) => {
    onSelectIssue(fingerprint);
    if (window.matchMedia("(max-width: 1179px)").matches) {
      window.requestAnimationFrame(() => {
        detailRef.current?.scrollIntoView({ behavior: "smooth", block: "start" });
      });
    }
  };

  const personal = workspace === "personal";
  const statusFilter = filters.status;
  const setFilter = <K extends keyof InboxFilters>(key: K, value: InboxFilters[K]) =>
    setFilters((prev) => ({ ...prev, [key]: value }));

  const attentionSet = useMemo(() => new Set(needsAttention), [needsAttention]);
  const issueByFp = useMemo(() => {
    const map = new Map<string, TrackedIssue>();
    for (const issue of issues) map.set(issue.fingerprint, issue);
    return map;
  }, [issues]);
  const groupByFp = useMemo(() => {
    const map = new Map<string, SimilarGroup>();
    for (const group of similarGroups) {
      for (const fp of group.fingerprints) map.set(fp, group);
    }
    return map;
  }, [similarGroups]);

  const agentOptions = useMemo(
    () => Array.from(new Set(issues.map((i) => i.agent_id))).sort(),
    [issues],
  );
  const codeOptions = useMemo(
    () =>
      Array.from(
        new Set(issues.map((i) => i.primary_failure_code).filter((c): c is FailureCode => !!c)),
      ).sort(),
    [issues],
  );

  const filteredIssues = useMemo(
    () => sortIssues(filterIssues(issues, filters, escalations), sort, escalations, attentionSet),
    [issues, filters, escalations, sort, attentionSet],
  );
  const sections = useMemo(
    () =>
      grouped
        ? sectionIssues(filteredIssues, similarGroups)
        : [{ group: null, issues: filteredIssues }],
    [grouped, filteredIssues, similarGroups],
  );
  const notedCount = useMemo(
    () => issues.filter((i) => (escalations[i.fingerprint] ?? []).length > 0).length,
    [issues, escalations],
  );
  const hasExtraFilters =
    filters.search.trim() !== "" ||
    filters.notedOnly ||
    filters.severity !== "all" ||
    filters.code !== "all" ||
    filters.agent !== "all";

  const activeIssue = useMemo(() => {
    if (selectedFp) {
      const match = filteredIssues.find((i) => i.fingerprint === selectedFp);
      if (match) return match;
    }
    return filteredIssues[0] ?? null;
  }, [filteredIssues, selectedFp]);

  useEffect(() => {
    if (!activeIssue) {
      setTriage(null);
      setProposal(null);
      setCreatedLinear(null);
      return;
    }
    let cancelled = false;
    setTriageLoading(true);
    setProposal(null);
    setCreatedLinear(null);
    getIssueTriage(activeIssue.fingerprint)
      .then((res) => {
        if (!cancelled) setTriage(res);
      })
      .catch(() => {
        if (!cancelled) setTriage(null);
      })
      .finally(() => {
        if (!cancelled) setTriageLoading(false);
      });
    return () => {
      cancelled = true;
    };
  }, [activeIssue?.fingerprint]);

  const activeFp = activeIssue?.fingerprint ?? null;
  useEffect(() => {
    onActiveIssueChange(activeFp);
  }, [activeFp, onActiveIssueChange]);

  // An issue opened from a link or from search may be resolved, ignored or filtered out.
  // Show it anyway: drop the filters that hide it, keep its group together, and bring its
  // row into view (on a narrow screen, the detail under the list).
  useEffect(() => {
    if (revealKey === 0 || !selectedFp || !issueByFp.has(selectedFp)) return;
    if (!filteredIssues.some((i) => i.fingerprint === selectedFp)) {
      setFilters({ ...DEFAULT_FILTERS, status: "all" });
    }
    if (groupByFp.has(selectedFp)) setGrouped(true);
    const timer = window.setTimeout(() => {
      if (window.matchMedia("(max-width: 1179px)").matches) {
        detailRef.current?.scrollIntoView({ block: "start" });
      } else {
        listRef.current
          ?.querySelector<HTMLElement>(`[data-issue-id="${selectedFp}"]`)
          ?.scrollIntoView({ block: "nearest" });
      }
    }, 50);
    return () => window.clearTimeout(timer);
  }, [revealKey]);

  const handleCopyLink = async (fingerprint: string) => {
    if (await copyToClipboard(issueLink(fingerprint))) {
      onNotify("Link to this issue copied.", "success");
    } else {
      onNotify("Could not copy to the clipboard.", "error");
    }
  };

  const activeNotes = activeIssue ? (escalations[activeIssue.fingerprint] ?? []) : [];
  const activeGroup = activeIssue ? (groupByFp.get(activeIssue.fingerprint) ?? null) : null;
  const activeSiblings = useMemo(() => {
    if (!activeIssue || !activeGroup) return [];
    return activeGroup.fingerprints
      .filter((fp) => fp !== activeIssue.fingerprint)
      .map((fp) => issueByFp.get(fp))
      .filter((i): i is TrackedIssue => !!i);
  }, [activeIssue, activeGroup, issueByFp]);

  const handleSelectSibling = (fingerprint: string) => {
    if (!filteredIssues.some((i) => i.fingerprint === fingerprint)) {
      setFilters({ ...DEFAULT_FILTERS, status: "all" });
    }
    selectIssue(fingerprint);
  };

  const handleCopyPrompt = async (text: string, what: string) => {
    if (await copyToClipboard(text)) {
      onNotify(`${what} copied. Paste it into your coding agent.`, "success");
    } else {
      onNotify("Could not copy to the clipboard.", "error");
    }
  };

  const renderIssueCard = (issue: TrackedIssue) => {
    const notes = escalations[issue.fingerprint] ?? [];
    const group = groupByFp.get(issue.fingerprint);
    const others = group ? group.agents.filter((a) => a !== issue.agent_id).length : 0;
    return (
      <button
        key={issue.fingerprint}
        type="button"
        className={`issue-list-card ${
          activeIssue?.fingerprint === issue.fingerprint ? "selected" : ""
        } ${attentionSet.has(issue.fingerprint) ? "needs-attention" : ""}`}
        data-issue-id={issue.fingerprint}
        aria-current={activeIssue?.fingerprint === issue.fingerprint ? "true" : undefined}
        onClick={() => selectIssue(issue.fingerprint)}
      >
        <div className="issue-list-top">
          <span className="mono-chip">{issue.fingerprint}</span>
          <span className={`sev-pill sev-${issue.highest_severity}`}>{issue.highest_severity}</span>
        </div>
        <div className="issue-list-agent">
          {issue.agent_id}
          {!personal && (
            <>
              {" "}
              · <span className="muted">{issue.department_id}</span>
            </>
          )}
        </div>
        <div className="issue-list-code">
          {issueHeadline(issue)}
          {!isReportedByPerson(issue) && (
            <>
              {" "}
              on <code>{issue.offending_tool}</code>
            </>
          )}
        </div>
        {(notes.length > 0 || others > 0) && (
          <div className="issue-list-flags">
            {notes.length > 0 && (
              <span className="inbox-flag inbox-flag-note">
                {notes.length} {notes.length === 1 ? "note" : "notes"}
                {attentionSet.has(issue.fingerprint) ? " · waiting" : ""}
              </span>
            )}
            {others > 0 && (
              <span className="inbox-flag">
                also on {others} other {others === 1 ? "agent" : "agents"}
              </span>
            )}
          </div>
        )}
        <div className="issue-list-meta">
          <span>
            {issue.occurrence_count}x {issue.occurrence_count === 1 ? "hit" : "hits"}
          </span>
          {!personal && <span>{countOf(issue.affected_users.length, "user")}</span>}
          <span>{formatRelativeTime(issue.last_seen)}</span>
        </div>
      </button>
    );
  };

  const handleStatusChange = async (issue: TrackedIssue, nextStatus: IssueStatus) => {
    setBusyAction(`status:${nextStatus}`);
    try {
      const updated = await updateIssueStatus(issue.fingerprint, nextStatus);
      onIssueUpdated(updated);
      onNotify(`Issue ${issue.fingerprint} marked as ${nextStatus}.`, "success");
    } catch (err) {
      if (err instanceof ApiError && err.status === 401) {
        onAuthError("API key with Engineer scope required to update issue status.");
      } else {
        onNotify(err instanceof Error ? err.message : "Failed to update issue.", "error");
      }
    } finally {
      setBusyAction(null);
    }
  };

  const handleExportReplay = async (runId: string, fp: string) => {
    setBusyAction("replay");
    try {
      const fixture = await getReplayFixture(runId);
      const blob = new Blob([JSON.stringify(fixture, null, 2)], {
        type: "application/json",
      });
      const url = URL.createObjectURL(blob);
      const a = document.createElement("a");
      a.href = url;
      a.download = `${fp.toLowerCase()}-replay-fixture.json`;
      a.click();
      URL.revokeObjectURL(url);
      const note = typeof fixture.replay_note === "string" ? ` ${fixture.replay_note}` : "";
      onNotify(
        `Exported secret-free CI fixture (${fp.toLowerCase()}-replay-fixture.json). Run with \`failuremode replay\`.${note}`,
        note ? "info" : "success",
      );
    } catch (err) {
      onNotify(err instanceof Error ? err.message : "Failed to export fixture.", "error");
    } finally {
      setBusyAction(null);
    }
  };

  const handleLoadProposal = async (runId: string) => {
    setBusyAction("propose");
    try {
      const res = await getContractProposal(runId);
      setProposal(res);
    } catch (err) {
      onNotify(err instanceof Error ? err.message : "Failed to propose contract.", "error");
    } finally {
      setBusyAction(null);
    }
  };

  const handleApplyProposal = async () => {
    if (!proposal) return;
    setBusyAction("apply_contract");
    try {
      const saved = await upsertContract(proposal.agent_id, proposal.proposed_contract);
      onContractApplied(saved);
      onNotify(`Applied tightened MissionContract for ${saved.agent_id}.`, "success");
    } catch (err) {
      onNotify(err instanceof Error ? err.message : "Failed to save contract.", "error");
    } finally {
      setBusyAction(null);
    }
  };

  const handleSendToLinear = async (fp: string) => {
    setBusyAction("linear");
    try {
      const created = await createLinearIssueFromTracked(fp);
      setCreatedLinear(created);
      onNotify(`Created Linear ticket ${created.identifier}.`, "success");
    } catch (err) {
      onNotify(
        err instanceof Error
          ? err.message
          : "Configure Linear API Key & Team in Settings first.",
        "error",
      );
    } finally {
      setBusyAction(null);
    }
  };

  const handleDeleteSuppression = async (id: string) => {
    try {
      await deleteSuppression(id);
      onSuppressionDeleted(id);
      onNotify("Removed suppression rule.", "info");
    } catch (err) {
      onNotify(err instanceof Error ? err.message : "Failed to remove rule.", "error");
    }
  };

  return (
    <div className="workspace-page">
      <div className="page-header-row">
        <div>
          <h1 className="page-title">Inbox</h1>
          <p className="page-subtitle">
            {personal
              ? "Every problem FailureMode caught and every run you flagged, grouped so each one is handled once. Open a row to see the cause or hand it to your coding agent."
              : "Failures FailureMode caught and notes people sent, grouped so the same problem is handled once. Open a row to see the cause, hand it to a coding agent, or quiet a known pattern."}
          </p>
        </div>
        <div className="filter-pill-group">
          {(["open", "resolved", "ignored", "all"] as const).map((st) => (
            <button
              key={st}
              type="button"
              className={`btn btn-xs ${statusFilter === st ? "btn-primary" : "btn-secondary"}`}
              onClick={() => setFilter("status", st)}
            >
              {st.toUpperCase()}
            </button>
          ))}
        </div>
      </div>

      <div className="inbox-toolbar" role="search" aria-label="Filter and sort the Inbox">
        <input
          type="search"
          className="select-input inbox-search"
          placeholder="Search agent, tool, ID or note"
          aria-label="Search the Inbox"
          value={filters.search}
          onChange={(e) => setFilter("search", e.target.value)}
        />
        <label className="select-label">
          <span>Severity</span>
          <select
            className="select-input"
            value={filters.severity}
            onChange={(e) => setFilter("severity", e.target.value as Severity | "all")}
          >
            <option value="all">Any</option>
            {SEVERITIES.map((sev) => (
              <option key={sev} value={sev}>
                {sev}
              </option>
            ))}
          </select>
        </label>
        <label className="select-label">
          <span>Failure</span>
          <select
            className="select-input"
            value={filters.code}
            onChange={(e) => setFilter("code", e.target.value as FailureCode | "all")}
          >
            <option value="all">Any</option>
            {codeOptions.map((code) => (
              <option key={code} value={code}>
                {code.replace(/_/g, " ").toLowerCase()}
              </option>
            ))}
          </select>
        </label>
        <label className="select-label">
          <span>Agent</span>
          <select
            className="select-input"
            value={filters.agent}
            onChange={(e) => setFilter("agent", e.target.value)}
          >
            <option value="all">All agents</option>
            {agentOptions.map((agent) => (
              <option key={agent} value={agent}>
                {agent}
              </option>
            ))}
          </select>
        </label>
        <label className="select-label">
          <span>Sort</span>
          <select
            className="select-input"
            value={sort}
            onChange={(e) => setSort(e.target.value as InboxSort)}
          >
            {INBOX_SORTS.map((item) => (
              <option key={item.id} value={item.id}>
                {item.label}
              </option>
            ))}
          </select>
        </label>
        <label className="inbox-check">
          <input
            type="checkbox"
            checked={filters.notedOnly}
            onChange={(e) => setFilter("notedOnly", e.target.checked)}
          />
          <span>
            {personal ? "Flagged by me" : "Sent by a person"} ({notedCount})
          </span>
        </label>
        <label className="inbox-check">
          <input
            type="checkbox"
            checked={grouped}
            onChange={(e) => setGrouped(e.target.checked)}
          />
          <span>Group similar</span>
        </label>
      </div>

      {loading ? (
        <div className="panel-card">Loading tracked issues…</div>
      ) : filteredIssues.length === 0 ? (
        <div className="panel-card empty-box">
          <h3>No {statusFilter === "all" ? "" : statusFilter} issues found</h3>
          {hasExtraFilters ? (
            <>
              <p>Nothing matches the search and filters above.</p>
              <button
                type="button"
                className="btn btn-secondary btn-sm"
                onClick={() => setFilters({ ...DEFAULT_FILTERS, status: filters.status })}
              >
                Clear filters
              </button>
            </>
          ) : (
            <p>
              Repeat failures are collected under one ID (<code>FM-XXXXXXXX</code>) per agent and
              cause, so the same problem shows up here once.
            </p>
          )}
        </div>
      ) : (
        <div className="split-workspace">
          <div className="issue-list-col" ref={listRef}>
            {sections.map((section) =>
              section.group ? (
                <section
                  key={section.group.key}
                  className="inbox-group"
                  aria-label={`Similar issues: ${section.group.label}`}
                >
                  <div className="inbox-group-header">
                    <div>
                      <div className="inbox-group-title">{section.group.label}</div>
                      <div className="inbox-group-meta">
                        Same failure on {countOf(section.group.agents.length, "agent")} ·{" "}
                        {countOf(section.group.total_occurrences, "hit")} · likely one cause
                      </div>
                    </div>
                    <button
                      type="button"
                      className="btn btn-secondary btn-xs"
                      title="Copies one prompt that hands the whole group to a coding agent"
                      onClick={() => {
                        const group = section.group;
                        if (!group) return;
                        const members = group.fingerprints
                          .map((fp) => issueByFp.get(fp))
                          .filter((i): i is TrackedIssue => !!i);
                        void handleCopyPrompt(
                          buildGroupPrompt(group, members, escalations),
                          "Group prompt",
                        );
                      }}
                    >
                      <CopyIcon size={13} />
                      <span>Prompt for all</span>
                    </button>
                  </div>
                  {section.issues.map(renderIssueCard)}
                </section>
              ) : (
                <React.Fragment key="ungrouped">
                  {sections.length > 1 && (
                    <div className="inbox-group-rest">Not grouped</div>
                  )}
                  {section.issues.map(renderIssueCard)}
                </React.Fragment>
              ),
            )}
          </div>

          {activeIssue && (
            <div className="issue-detail-col" ref={detailRef}>
              <div className="panel-card">
                <div className="issue-detail-header">
                  <div>
                    <div className="badge-row">
                      <span className="mono-chip">{activeIssue.fingerprint}</span>
                      <span className={`sev-pill sev-${activeIssue.highest_severity}`}>
                        {activeIssue.highest_severity}
                      </span>
                      <span className="status-tag">{activeIssue.status.toUpperCase()}</span>
                    </div>
                    <h2 className="issue-detail-title">
                      {activeIssue.agent_id} — {issueHeadline(activeIssue)}
                    </h2>
                    <p className="muted">
                      {isReportedByPerson(activeIssue) ? (
                        <>No failing tool call was detected</>
                      ) : (
                        <>
                          Offending tool: <code>{activeIssue.offending_tool}</code>
                        </>
                      )}
                      {!personal && (
                        <>
                          {" "}
                          · Department: <code>{activeIssue.department_id}</code>
                        </>
                      )}{" "}
                      · seen {activeIssue.occurrence_count}{" "}
                      {activeIssue.occurrence_count === 1 ? "time" : "times"}
                      {!personal && (
                        <>
                          {" "}
                          across {countOf(activeIssue.affected_users.length, "user")} &amp;{" "}
                          {countOf(activeIssue.affected_hosts.length, "host")}
                        </>
                      )}
                    </p>
                  </div>
                  <div className="button-row">
                    {activeIssue.status !== "resolved" ? (
                      <button
                        type="button"
                        className="btn btn-primary btn-sm"
                        disabled={busyAction !== null}
                        onClick={() => void handleStatusChange(activeIssue, "resolved")}
                      >
                        Resolve
                      </button>
                    ) : (
                      <button
                        type="button"
                        className="btn btn-secondary btn-sm"
                        disabled={busyAction !== null}
                        onClick={() => void handleStatusChange(activeIssue, "open")}
                      >
                        Reopen
                      </button>
                    )}
                    {activeIssue.status !== "ignored" && (
                      <button
                        type="button"
                        className="btn btn-secondary btn-sm"
                        disabled={busyAction !== null}
                        onClick={() => void handleStatusChange(activeIssue, "ignored")}
                      >
                        Ignore
                      </button>
                    )}
                  </div>
                </div>

                <div className="summary-callout">
                  {isReportedByPerson(activeIssue)
                    ? "FailureMode's checks passed on this run, but a person reported a problem with it. Read the note below, then check the run itself."
                    : activeIssue.operator_summary}
                </div>

                <div className="action-toolbar">
                  <button
                    type="button"
                    className="btn btn-primary btn-sm"
                    title="Copies a prompt that points a coding agent at this issue through the FailureMode MCP tools"
                    onClick={() =>
                      void handleCopyPrompt(
                        buildIssuePrompt(activeIssue, activeNotes, activeSiblings),
                        "Prompt",
                      )
                    }
                  >
                    <CopyIcon size={14} />
                    <span>Copy prompt for a coding agent</span>
                  </button>
                  <button
                    type="button"
                    className="btn btn-secondary btn-sm"
                    title="Copies a link that opens this issue in the Inbox"
                    onClick={() => void handleCopyLink(activeIssue.fingerprint)}
                  >
                    <LinkChainIcon size={14} />
                    <span>Copy link</span>
                  </button>
                  <button
                    type="button"
                    className="btn btn-secondary btn-sm"
                    disabled={busyAction !== null}
                    onClick={() => void handleSendToLinear(activeIssue.fingerprint)}
                  >
                    {busyAction === "linear" ? "Sending to Linear…" : "Create Linear Ticket"}
                  </button>
                  <button
                    type="button"
                    className="btn btn-secondary btn-sm"
                    disabled={busyAction !== null}
                    onClick={() =>
                      void handleExportReplay(activeIssue.latest_run_id, activeIssue.fingerprint)
                    }
                  >
                    Export CI Replay Fixture (.json)
                  </button>
                  <button
                    type="button"
                    className="btn btn-secondary btn-sm"
                    disabled={busyAction !== null}
                    onClick={() => void handleLoadProposal(activeIssue.latest_run_id)}
                  >
                    Propose Contract Guardrail
                  </button>
                </div>

                {createdLinear && (
                  <div className="inline-success-box">
                    Linear issue created:{" "}
                    <a href={createdLinear.url} target="_blank" rel="noreferrer">
                      <strong>{createdLinear.identifier}</strong> — {createdLinear.title}
                    </a>
                  </div>
                )}

                {activeIssue.draft_pr_url && (
                  <div className="inline-info-box">
                    Active Remediation Draft PR:{" "}
                    <a href={activeIssue.draft_pr_url} target="_blank" rel="noreferrer">
                      {activeIssue.draft_pr_url}
                    </a>
                  </div>
                )}
              </div>

              {activeNotes.length > 0 && (
                <div className="panel-card">
                  <div className="section-title-row">
                    <h3>
                      {personal ? "Your notes" : "Notes from people"} ({activeNotes.length})
                    </h3>
                    {attentionSet.has(activeIssue.fingerprint) && (
                      <span className="inbox-flag inbox-flag-note">Waiting on a fix</span>
                    )}
                  </div>
                  <ul className="inbox-notes">
                    {activeNotes.map((note, idx) => {
                      const alertLine = inboxAlertLine(note.notification, workspace);
                      const noteRun = runsById.get(note.run_id);
                      // A clean run that is not among the loaded runs has no coverage to
                      // read, so it is only said not to have been flagged.
                      const noteVerdict =
                        note.run_verdict === "healthy" && !noteRun
                          ? "was not flagged"
                          : `was marked ${verdictLabel(
                              runLabelKind(note.run_verdict, noteRun ? coverageOf(noteRun) : null),
                            ).toLowerCase()}`;
                      return (
                      <li key={`${note.run_id}-${note.created_at}-${idx}`}>
                        <p className="inbox-note-text">
                          {note.note && note.note.trim() ? (
                            <>&ldquo;{note.note.trim()}&rdquo;</>
                          ) : (
                            <span className="muted">Flagged without a note</span>
                          )}
                        </p>
                        <div className="inbox-note-meta">
                          <span>{note.actor}</span>
                          <span>{formatRelativeTime(note.created_at)}</span>
                          <span>
                            run <code>{note.run_id.slice(0, 8)}</code> {noteVerdict}
                          </span>
                        </div>
                        {alertLine && (
                          <div className={`inbox-note-alert inbox-note-alert-${alertLine.tone}`}>
                            {alertLine.text}
                          </div>
                        )}
                      </li>
                      );
                    })}
                  </ul>
                </div>
              )}

              {activeGroup && activeSiblings.length > 0 && (
                <div className="panel-card">
                  <div className="section-title-row">
                    <h3>
                      Same failure on {activeSiblings.length} other{" "}
                      {activeSiblings.length === 1 ? "agent" : "agents"}
                    </h3>
                    <button
                      type="button"
                      className="btn btn-secondary btn-xs"
                      onClick={() =>
                        void handleCopyPrompt(
                          buildGroupPrompt(
                            activeGroup,
                            [activeIssue, ...activeSiblings],
                            escalations,
                          ),
                          "Group prompt",
                        )
                      }
                    >
                      <CopyIcon size={13} />
                      <span>Prompt for all</span>
                    </button>
                  </div>
                  <p className="muted">
                    {activeGroup.label}. These probably share one cause, so check them together
                    before starting separate fixes.
                  </p>
                  <div className="inbox-siblings">
                    {activeSiblings.map((sibling) => (
                      <button
                        key={sibling.fingerprint}
                        type="button"
                        className="inbox-sibling"
                        onClick={() => handleSelectSibling(sibling.fingerprint)}
                      >
                        <span className="mono-chip">{sibling.fingerprint}</span>
                        <strong>{sibling.agent_id}</strong>
                        <span className="muted">
                          {sibling.status} · {sibling.occurrence_count}x ·{" "}
                          {formatRelativeTime(sibling.last_seen)}
                        </span>
                      </button>
                    ))}
                  </div>
                </div>
              )}

              {/* Triage card */}
              <div className="panel-card">
                <div className="section-title-row">
                  <h3>Suggested next step</h3>
                  {triage && (
                    <span className={`triage-pill triage-${triage.classification}`}>
                      {TRIAGE_KIND[triage.classification] ?? triage.classification.replace(/_/g, " ")}
                    </span>
                  )}
                </div>
                {triageLoading ? (
                  <p className="muted">Comparing with other agents' issues…</p>
                ) : triage ? (
                  <div className="triage-body">
                    <p>{triage.summary}</p>
                    <div className="triage-meta-grid">
                      <div>
                        <span className="meta-label">Page an engineer</span>
                        <strong>
                          {triage.suppress_engineering_page ? "Not needed" : "Yes"}
                        </strong>
                      </div>
                      <div>
                        <span className="meta-label">Kind of agent</span>
                        <strong>{triage.agent_type}</strong>
                      </div>
                      <div>
                        <span className="meta-label">Source repository</span>
                        <strong>{triage.target_repo ?? "Not named in the contract"}</strong>
                      </div>
                      <div>
                        <span className="meta-label">Draft pull request</span>
                        <strong>
                          {triage.active_draft_pr_url
                            ? "One is already open"
                            : triage.can_open_draft_pr
                              ? "A coding agent may open one"
                              : "Not now"}
                        </strong>
                      </div>
                    </div>

                    {triage.suggested_instruction_patch && (
                      <div className="patch-box">
                        <div className="patch-header">
                          <span>Suggested Local Instruction / SKILL.md Patch</span>
                          <button
                            type="button"
                            className="btn btn-xs btn-secondary"
                            onClick={() => {
                              void navigator.clipboard.writeText(
                                triage.suggested_instruction_patch ?? "",
                              );
                              onNotify("Copied instruction patch to clipboard.", "info");
                            }}
                          >
                            Copy Patch
                          </button>
                        </div>
                        <pre className="code-pre">{triage.suggested_instruction_patch}</pre>
                      </div>
                    )}

                    <ul className="remediation-list">
                      {triage.remediation_steps.map((step, idx) => (
                        <li key={idx}>{step}</li>
                      ))}
                    </ul>
                  </div>
                ) : (
                  <p className="muted">The suggested next step needs Engineering access.</p>
                )}
              </div>

              {/* Proposed Contract Card */}
              {proposal && (
                <div className="panel-card">
                  <div className="section-title-row">
                    <h3>Proposed MissionContract Hardening</h3>
                    <button
                      type="button"
                      className="btn btn-primary btn-sm"
                      disabled={busyAction !== null}
                      onClick={() => void handleApplyProposal()}
                    >
                      Apply Tightened Contract
                    </button>
                  </div>
                  <ul className="remediation-list">
                    {proposal.rationale.map((r, i) => (
                      <li key={i}>{r}</li>
                    ))}
                  </ul>
                  <pre className="code-pre">
                    {JSON.stringify(proposal.proposed_contract.invariants, null, 2)}
                  </pre>
                </div>
              )}
            </div>
          )}
        </div>
      )}

      {/* Auto-tuned ExpectedBehavior Suppressions */}
      <div className="panel-card" style={{ marginTop: "1.25rem" }}>
        <div className="section-title-row">
          <h3>Auto-Tuned Suppression Rules ({suppressions.length})</h3>
          <span className="muted">
            A rule is added when a run is marked &ldquo;This Was Expected&rdquo;. On a team hub
            that takes an engineer or admin key, or the button in a Slack alert. An operator key
            saves the note only. Critical findings are never quieted.
          </span>
        </div>
        {suppressions.length === 0 ? (
          <p className="muted">No active suppression rules.</p>
        ) : (
          <div className="suppression-list">
            {suppressions.map((rule) => (
              <div key={rule.id} className="suppression-row">
                <div>
                  <strong>{rule.agent_id}</strong> ({rule.department_id}) ·{" "}
                  <code>{rule.failure_code}</code>
                  {rule.tool_name && (
                    <>
                      {" "}
                      on <code>{rule.tool_name}</code>
                    </>
                  )}
                  <div className="muted">
                    {rule.reason} — by {rule.created_by}
                  </div>
                </div>
                <button
                  type="button"
                  className="btn btn-xs btn-secondary"
                  onClick={() => void handleDeleteSuppression(rule.id)}
                >
                  Remove
                </button>
              </div>
            ))}
          </div>
        )}
      </div>
    </div>
  );
};
