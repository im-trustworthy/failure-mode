import React, { useEffect, useMemo, useRef, useState } from "react";
import { getRunDetail, listRuns } from "../api";
import type {
  DeploymentMode,
  FleetSummary,
  RunDetailResponse,
  RunSummary,
} from "../types";
import { labelKindOf } from "../utils/coverage";
import {
  countOf,
  formatDurationMs,
  formatExactTimestamp,
  formatNumber,
  formatRelativeTime,
} from "../utils/format";
import {
  RUN_LABEL_KINDS,
  verdictForLabelKind,
  verdictLabel,
  type RunLabelKind,
} from "../utils/verdictLabel";
import { EmptyState } from "./EmptyState";
import { ShieldLockIcon, SparklesIcon } from "./Icons";
import { RunDetailInspector } from "./RunDetailInspector";
import { verdictClass, VerdictIcon } from "./VerdictBadge";
import type { Workspace } from "../utils/workspace";

interface EngineeringViewProps {
  workspace: Workspace;
  /** Whether FailureMode runs with a model as second review. Undefined when not known. */
  modelCritic?: boolean;
  allRuns: RunSummary[];
  fleet: FleetSummary | null;
  loading: boolean;
  detailsCache: Record<string, RunDetailResponse>;
  onCacheDetail: (runId: string, detail: RunDetailResponse) => void;
  /** The run shown in the inspector. Kept by the page so the address bar can name it. */
  selectedRunId: string | null;
  onSelectRun: (runId: string | null) => void;
  /** Goes up by one when a run is opened from a link or from search, to bring it into view. */
  revealKey: number;
  onAuthError: (message: string) => void;
  onNotify: (message: string, tone?: "success" | "error" | "info") => void;
}

export const EngineeringView: React.FC<EngineeringViewProps> = ({
  workspace,
  modelCritic,
  allRuns,
  fleet,
  loading,
  detailsCache,
  onCacheDetail,
  selectedRunId,
  onSelectRun,
  revealKey,
  onAuthError,
  onNotify,
}) => {
  // Filter state for the runs workbench.
  const [departmentFilter, setDepartmentFilter] = useState<string>("");
  const [agentFilter, setAgentFilter] = useState<string>("");
  const [deploymentFilter, setDeploymentFilter] = useState<DeploymentMode | "">("");
  const [statusFilter, setStatusFilter] = useState<RunLabelKind | "">("");

  const [serverRuns, setServerRuns] = useState<RunSummary[]>(allRuns);
  const [serverTotal, setServerTotal] = useState<number>(fleet?.total_runs ?? allRuns.length);
  const [filtering, setFiltering] = useState(false);

  const [detailLoading, setDetailLoading] = useState(false);
  const inspectorRef = useRef<HTMLDivElement | null>(null);
  const tableRef = useRef<HTMLDivElement | null>(null);

  const hasFilters = Boolean(
    departmentFilter || agentFilter || deploymentFilter || statusFilter,
  );
  // The server knows one clean verdict. Verified and Nothing to check are told apart here,
  // from each run's coverage, so a filter on either is finished on this side.
  const splitsCleanRuns = statusFilter === "verified" || statusFilter === "nothing_to_check";
  const matchesLabel = (r: RunSummary) =>
    !statusFilter || labelKindOf(r, detailsCache[r.run_id]) === statusFilter;
  // Without filters the table is the loaded list itself, so a run opened from a link is in
  // it from the first render.
  const listedRuns = hasFilters ? serverRuns : allRuns;
  const filteredRuns = useMemo(
    () => (splitsCleanRuns ? listedRuns.filter(matchesLabel) : listedRuns),
    [listedRuns, splitsCleanRuns, statusFilter, detailsCache],
  );
  const filteredTotal = hasFilters
    ? serverTotal
    : Math.max(fleet?.total_runs ?? 0, allRuns.length);

  // Ask the server for the filtered list whenever the filters or the loaded runs change.
  useEffect(() => {
    if (!hasFilters) {
      setFiltering(false);
      return;
    }

    let cancelled = false;
    setFiltering(true);
    void listRuns({
      department_id: departmentFilter || undefined,
      agent_id: agentFilter || undefined,
      deployment_mode: deploymentFilter || undefined,
      status: statusFilter ? verdictForLabelKind(statusFilter) : undefined,
      limit: 200,
    })
      .then((res) => {
        if (!cancelled) {
          setServerRuns(res.runs);
          setServerTotal(res.total);
        }
      })
      .catch((err) => {
        if (cancelled) return;
        const status = (err as { status?: number })?.status;
        if (status === 401) {
          onAuthError("API key required to query filtered runs.");
        } else {
          // Graceful client-side fallback if server filter fails.
          setServerRuns(
            allRuns.filter((r) => {
              if (departmentFilter && r.identity.department_id !== departmentFilter) return false;
              if (agentFilter && r.identity.agent_id !== agentFilter) return false;
              if (deploymentFilter && r.identity.deployment_mode !== deploymentFilter) return false;
              if (statusFilter && r.verdict_status !== verdictForLabelKind(statusFilter)) {
                return false;
              }
              return true;
            }),
          );
        }
      })
      .finally(() => {
        if (!cancelled) setFiltering(false);
      });

    return () => {
      cancelled = true;
    };
  }, [allRuns, departmentFilter, agentFilter, deploymentFilter, statusFilter, hasFilters, onAuthError]);

  // Auto-select the first silent_failure run if available (else first caveat, else first run).
  useEffect(() => {
    if (filteredRuns.length === 0) {
      onSelectRun(null);
      return;
    }
    const stillVisible = selectedRunId && filteredRuns.some((r) => r.run_id === selectedRunId);
    if (!stillVisible) {
      const preferred =
        filteredRuns.find((r) => r.verdict_status === "silent_failure") ??
        filteredRuns.find((r) => r.verdict_status === "caveat") ??
        filteredRuns[0];
      onSelectRun(preferred.run_id);
    }
  }, [filteredRuns, selectedRunId]);

  // A run opened from a link or from search: show its row, and on a narrow screen, where
  // the inspector sits under the table, bring the inspector into view. This waits for the
  // run's detail, because the page is not tall enough to scroll that far before it loads.
  const revealedRef = useRef<number>(0);
  const revealReady = Boolean(selectedRunId && detailsCache[selectedRunId]);
  useEffect(() => {
    if (revealKey === 0 || revealedRef.current === revealKey) return;
    if (!selectedRunId || !revealReady) return;
    revealedRef.current = revealKey;
    const timer = window.setTimeout(() => {
      if (window.matchMedia("(max-width: 1280px)").matches) {
        inspectorRef.current?.scrollIntoView({ block: "start" });
      } else {
        tableRef.current
          ?.querySelector<HTMLElement>(`[data-run-id="${selectedRunId}"]`)
          ?.scrollIntoView({ block: "nearest" });
      }
    }, 50);
    return () => window.clearTimeout(timer);
  }, [revealKey, selectedRunId, revealReady]);

  // Fetch full detail for selected run if not cached yet.
  useEffect(() => {
    if (!selectedRunId || detailsCache[selectedRunId]) return;

    let cancelled = false;
    setDetailLoading(true);
    void getRunDetail(selectedRunId)
      .then((detail) => {
        if (!cancelled) onCacheDetail(selectedRunId, detail);
      })
      .catch((err) => {
        if (cancelled) return;
        const status = (err as { status?: number })?.status;
        if (status === 401) {
          onAuthError("API key required to inspect trace details.");
        } else {
          onNotify(
            err instanceof Error ? err.message : "Failed to load run details.",
            "error",
          );
        }
      })
      .finally(() => {
        if (!cancelled) setDetailLoading(false);
      });

    return () => {
      cancelled = true;
    };
  }, [selectedRunId, detailsCache, onCacheDetail, onAuthError, onNotify]);

  // Available filter dropdown options derived from fleet & allRuns.
  const departments = useMemo(() => {
    const set = new Set<string>();
    for (const r of allRuns) set.add(r.identity.department_id);
    for (const a of fleet?.agents ?? []) set.add(a.department_id);
    return Array.from(set).filter(Boolean).sort();
  }, [allRuns, fleet]);

  const agents = useMemo(() => {
    const set = new Set<string>();
    for (const r of allRuns) set.add(r.identity.agent_id);
    for (const a of fleet?.agents ?? []) set.add(a.agent_id);
    return Array.from(set).filter(Boolean).sort();
  }, [allRuns, fleet]);

  // The fleet summary says how many clean runs were verified and how many had nothing to
  // check. A server too old to say so gives one count for both, and then the two are told
  // apart from the loaded runs, which is only right when every run is loaded.
  const fleetSplit =
    fleet &&
    typeof fleet.verified_runs === "number" &&
    typeof fleet.nothing_to_check_runs === "number"
      ? { verified: fleet.verified_runs, nothingToCheck: fleet.nothing_to_check_runs }
      : null;
  const nothingToCheckLoaded = useMemo(
    () => allRuns.filter((r) => labelKindOf(r, detailsCache[r.run_id]) === "nothing_to_check").length,
    [allRuns, detailsCache],
  );
  const cleanSplitKnown = Boolean(fleetSplit) || !fleet || fleet.total_runs <= allRuns.length;

  const kpi = useMemo(() => {
    if (fleet) return fleet;
    let healthy = 0;
    let caveat = 0;
    let silent = 0;
    let secrets = 0;
    let local = 0;
    let cloud = 0;
    let synced = 0;
    const agentSet = new Set<string>();
    const hostSet = new Set<string>();

    for (const r of allRuns) {
      if (r.verdict_status === "healthy") healthy++;
      else if (r.verdict_status === "caveat") caveat++;
      else silent++;
      secrets += r.secrets_scrubbed;
      if (r.identity.deployment_mode === "local") local++;
      else if (r.identity.deployment_mode === "cloud") cloud++;
      else synced++;
      agentSet.add(r.identity.agent_id);
      hostSet.add(r.identity.host_id);
    }

    return {
      total_runs: allRuns.length,
      healthy_runs: healthy,
      caveat_runs: caveat,
      silent_failure_runs: silent,
      total_secrets_scrubbed: secrets,
      unique_agents: agentSet.size,
      unique_hosts: hostSet.size,
      local_runs: local,
      cloud_runs: cloud,
      hub_synced_runs: synced,
    };
  }, [fleet, allRuns]);

  const verifiedCount = fleetSplit
    ? fleetSplit.verified
    : Math.max(0, kpi.healthy_runs - nothingToCheckLoaded);
  const nothingToCheckCount = fleetSplit
    ? fleetSplit.nothingToCheck
    : Math.min(kpi.healthy_runs, nothingToCheckLoaded);

  const selectedDetail = selectedRunId ? detailsCache[selectedRunId] ?? null : null;

  const resetFilters = () => {
    setDepartmentFilter("");
    setAgentFilter("");
    setDeploymentFilter("");
    setStatusFilter("");
  };

  return (
    <div className="engineering-layout">
      {/* Fleet KPI Strip */}
      <section
        className={`eng-kpi-strip${cleanSplitKnown ? " eng-kpi-strip-8" : ""}`}
        aria-label="Fleet key performance indicators"
      >
        <div className="eng-kpi-card" data-kpi="total">
          <span className="eng-kpi-label">Total Runs</span>
          <span className="eng-kpi-value mono">{formatNumber(kpi.total_runs)}</span>
          <span className="eng-kpi-sub">Analyzed telemetry</span>
        </div>

        <div className="eng-kpi-card kpi-border-crimson" data-kpi="silent_failure">
          <span className="eng-kpi-label">Silent Failures</span>
          <span className="eng-kpi-value mono text-crimson">
            {formatNumber(kpi.silent_failure_runs)}
          </span>
          <span className="eng-kpi-sub">High / Critical detections</span>
        </div>

        <div className="eng-kpi-card kpi-border-amber" data-kpi="needs_review">
          <span className="eng-kpi-label">{verdictLabel("needs_review")}</span>
          <span className="eng-kpi-value mono text-amber">
            {formatNumber(kpi.caveat_runs)}
          </span>
          <span className="eng-kpi-sub">Could not be settled either way</span>
        </div>

        {cleanSplitKnown ? (
          <>
            <div className="eng-kpi-card kpi-border-emerald" data-kpi="verified">
              <span className="eng-kpi-label">{verdictLabel("verified")}</span>
              <span className="eng-kpi-value mono text-emerald">
                {formatNumber(verifiedCount)}
              </span>
              <span className="eng-kpi-sub">Checked, nothing wrong found</span>
            </div>
            <div className="eng-kpi-card" data-kpi="nothing_to_check">
              <span className="eng-kpi-label">{verdictLabel("nothing_to_check")}</span>
              <span className="eng-kpi-value mono">
                {formatNumber(nothingToCheckCount)}
              </span>
              <span className="eng-kpi-sub">No outside tool result to check</span>
            </div>
          </>
        ) : (
          <div
            className="eng-kpi-card"
            data-kpi="no_problems_found"
            title={`This server is an older version and gives one count for runs with no problems found. Which of them are ${verdictLabel("verified")} and which are ${verdictLabel("nothing_to_check")} is known only for the ${allRuns.length} most recent runs.`}
          >
            <span className="eng-kpi-label">No problems found</span>
            <span className="eng-kpi-value mono">{formatNumber(kpi.healthy_runs)}</span>
            <span className="eng-kpi-sub">
              {verdictLabel("verified")} and {verdictLabel("nothing_to_check").toLowerCase()},
              one count from an older server
            </span>
          </div>
        )}

        <div className="eng-kpi-card kpi-border-indigo">
          <span className="eng-kpi-label">
            <ShieldLockIcon size={13} className="text-indigo" /> Secrets Scrubbed
          </span>
          <span className="eng-kpi-value mono text-indigo">
            {formatNumber(kpi.total_secrets_scrubbed)}
          </span>
          <span className="eng-kpi-sub">Redacted pre-storage</span>
        </div>

        <div className="eng-kpi-card">
          <span className="eng-kpi-label">Fleet Footprint</span>
          <span className="eng-kpi-value mono">
            {kpi.unique_agents}
            <span className="kpi-divider">/</span>
            {kpi.unique_hosts}
          </span>
          <span className="eng-kpi-sub">Agents / Hosts</span>
        </div>

        <div className="eng-kpi-card">
          <span className="eng-kpi-label">Deployment Mix</span>
          <div className="deploy-mix-row mono">
            <span className="deploy-mix-item">
              <span className="dot dot-local" />
              Local {kpi.local_runs}
            </span>
            <span className="deploy-mix-item">
              <span className="dot dot-cloud" />
              Cloud {kpi.cloud_runs}
            </span>
            <span className="deploy-mix-item">
              <span className="dot dot-synced" />
              Synced {kpi.hub_synced_runs}
            </span>
          </div>
          <span className="eng-kpi-sub">Execution environments</span>
        </div>
      </section>

      <div className="traces-tab-content">
          <div className="filter-bar eng-filter-bar">
            <label className="select-label">
              <span>Department</span>
              <select
                className="select-input"
                value={departmentFilter}
                onChange={(e) => setDepartmentFilter(e.target.value)}
              >
                <option value="">All departments</option>
                {departments.map((d) => (
                  <option key={d} value={d}>
                    {d}
                  </option>
                ))}
              </select>
            </label>

            <label className="select-label">
              <span>Agent</span>
              <select
                className="select-input"
                value={agentFilter}
                onChange={(e) => setAgentFilter(e.target.value)}
              >
                <option value="">All agents</option>
                {agents.map((a) => (
                  <option key={a} value={a}>
                    {a}
                  </option>
                ))}
              </select>
            </label>

            <label className="select-label">
              <span>Deployment</span>
              <select
                className="select-input"
                value={deploymentFilter}
                onChange={(e) => setDeploymentFilter(e.target.value as DeploymentMode | "")}
              >
                <option value="">All modes</option>
                <option value="local">Local</option>
                <option value="cloud">Cloud</option>
                <option value="hub_synced">Synced</option>
              </select>
            </label>

            <label className="select-label">
              <span>Verdict</span>
              <select
                className="select-input"
                value={statusFilter}
                onChange={(e) => setStatusFilter(e.target.value as RunLabelKind | "")}
              >
                <option value="">All verdicts</option>
                {RUN_LABEL_KINDS.map((kind) => (
                  <option key={kind} value={kind}>
                    {verdictLabel(kind)}
                  </option>
                ))}
              </select>
            </label>

            {hasFilters && (
              <button type="button" className="btn btn-secondary btn-sm" onClick={resetFilters}>
                Clear Filters
              </button>
            )}

            <div className="filter-bar-spacer" />
            <span className="filter-result-count mono">
              {filtering
                ? "Filtering…"
                : splitsCleanRuns
                  ? `${countOf(filteredRuns.length, "run")}${
                      serverTotal > serverRuns.length ? ` in the latest ${serverRuns.length}` : ""
                    }`
                  : filteredTotal > filteredRuns.length
                  ? `Showing ${filteredRuns.length} of ${filteredTotal} runs`
                  : countOf(filteredRuns.length, "run")}
            </span>
          </div>

          {loading && allRuns.length === 0 ? (
            <div className="loading-card">Loading runs and traces…</div>
          ) : filteredRuns.length === 0 ? (
            <EmptyState
              audience="engineering"
              filtered={allRuns.length > 0 && hasFilters}
              onResetFilters={resetFilters}
            />
          ) : (
            <div className="traces-workbench">
              {/* Runs Table */}
              <div className="panel-card runs-table-panel">
                <div className="table-scroll" ref={tableRef}>
                  <table className="data-table runs-table">
                    <thead>
                      <tr>
                        <th>Verdict</th>
                        <th>Agent &amp; Scope</th>
                        <th>Taxonomy</th>
                        <th className="num">Out</th>
                        <th className="num">Dur</th>
                        <th className="num">Scrub</th>
                        <th>Ended</th>
                      </tr>
                    </thead>
                    <tbody>
                      {filteredRuns.map((r) => {
                        const isSelected = r.run_id === selectedRunId;
                        const kind = labelKindOf(r, detailsCache[r.run_id]);
                        return (
                          <tr
                            key={r.run_id}
                            className={`run-row ${isSelected ? "row-selected" : ""}`}
                            data-run-id={r.run_id}
                            data-label-kind={kind}
                            onClick={() => onSelectRun(r.run_id)}
                          >
                            <td>
                              <div className="verdict-cell">
                                <span
                                  className={`verdict-dot-pill ${verdictClass(kind)}`}
                                  title={verdictLabel(kind)}
                                >
                                  <VerdictIcon kind={kind} size={13} />
                                  <span>{verdictLabel(kind)}</span>
                                </span>
                                {r.has_critic && (
                                  <span
                                    className="mini-critic-icon"
                                    title="Tier-2 Critic evaluated this run"
                                  >
                                    <SparklesIcon size={12} />
                                  </span>
                                )}
                              </div>
                            </td>
                            <td>
                              <div className="run-agent-primary">
                                {r.identity.agent_id}
                                {r.sample ? <span className="mono-chip sample-tag">sample</span> : null}
                              </div>
                              <div className="cell-sub mono">
                                {r.identity.department_id} • {r.identity.deployment_mode} •{" "}
                                {r.identity.host_id}
                              </div>
                            </td>
                            <td>
                              {r.failure_codes.length > 0 ? (
                                <div className="table-code-list">
                                  {r.failure_codes.slice(0, 2).map((code) => (
                                    <span key={code} className="taxonomy-code-xs mono">
                                      {code.split("_").map((word, i) => (
                                        <React.Fragment key={i}>
                                          {i > 0 && (
                                            <>
                                              _<wbr />
                                            </>
                                          )}
                                          {word}
                                        </React.Fragment>
                                      ))}
                                    </span>
                                  ))}
                                  {r.failure_codes.length > 2 && (
                                    <span className="taxonomy-more mono">
                                      +{r.failure_codes.length - 2}
                                    </span>
                                  )}
                                </div>
                              ) : (
                                <span className="muted mono">—</span>
                              )}
                            </td>
                            <td className="num mono">
                              {r.output_item_count != null ? r.output_item_count : "—"}
                            </td>
                            <td className="num mono nowrap">
                              {formatDurationMs(r.duration_ms)}
                            </td>
                            <td className="num">
                              {r.secrets_scrubbed > 0 ? (
                                <span className="secret-count-pill mono">
                                  {r.secrets_scrubbed}
                                </span>
                              ) : (
                                <span className="muted mono">0</span>
                              )}
                            </td>
                            <td
                              className="nowrap muted"
                              title={formatExactTimestamp(r.ended_at)}
                            >
                              {formatRelativeTime(r.ended_at)}
                            </td>
                          </tr>
                        );
                      })}
                    </tbody>
                  </table>
                </div>
              </div>

              {/* Technical Trace Inspector */}
              <div className="inspector-column" ref={inspectorRef}>
                <RunDetailInspector
                  detail={selectedDetail}
                  loading={detailLoading}
                  workspace={workspace}
                  onAuthError={onAuthError}
                  onNotify={onNotify}
                  modelCritic={modelCritic}
                />
              </div>
            </div>
          )}
        </div>
    </div>
  );
};
