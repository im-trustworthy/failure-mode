import React, { useMemo, useState } from "react";
import { deleteContract, upsertContract } from "../api";
import type {
  AgentType,
  CriticPolicy,
  DataClassification,
  FleetSummary,
  MissionClause,
  MissionContract,
  RiskTier,
} from "../types";
import {
  countOf,
  formatCriticPolicy,
  formatExactTimestamp,
  formatNumber,
  formatRelativeTime,
} from "../utils/format";
import { verdictLabel } from "../utils/verdictLabel";
import { CloseIcon, EditIcon, PlusIcon, ShieldLockIcon } from "./Icons";

/** What deleting a contract does, said before it is done. */
export function deleteContractConsequences(agentId: string): string[] {
  return [
    `The runs of ${agentId} stay, with the verdicts they already have.`,
    "From its next run, the rules and limits in this contract are no longer checked.",
    `This cannot be undone. To check them again, save a contract for ${agentId} again.`,
  ];
}

interface FleetContractsViewProps {
  fleet: FleetSummary | null;
  contracts: MissionContract[];
  onContractSaved: (saved: MissionContract) => void;
  onContractDeleted: (removed: MissionContract) => void;
  onSelectAgentRuns: (agentId: string) => void;
  onAuthError: (message: string) => void;
  onNotify: (message: string, tone?: "success" | "error" | "info") => void;
}

type CriticPolicyKind = "on_flag_only" | "always" | "never" | "sample_pct";

interface ContractFormState {
  agent_id: string;
  department: string;
  mission: string;
  risk_tier: RiskTier;
  data_classification: DataClassification;
  critic_policy_kind: CriticPolicyKind;
  critic_sample_pct: string;
  min_output_count: string;
  max_output_count: string;
  required_tools: string;
  max_swallowed_errors: string;
  require_pagination_exhaustion: boolean;
  disallow_zero_results: boolean;
  agent_type: AgentType;
  source_repo: string;
  owner_team: string;
  clauses: MissionClause[];
  isNew: boolean;
}

function contractToForm(contract: MissionContract, isNew = false): ContractFormState {
  let criticKind: CriticPolicyKind = "on_flag_only";
  let samplePct = "25";

  if (contract.critic_policy === "always") criticKind = "always";
  else if (contract.critic_policy === "never") criticKind = "never";
  else if (
    typeof contract.critic_policy === "object" &&
    contract.critic_policy &&
    "sample_pct" in contract.critic_policy
  ) {
    criticKind = "sample_pct";
    samplePct = String(Math.round(contract.critic_policy.sample_pct.pct * 100));
  }

  return {
    agent_id: contract.agent_id,
    department: contract.department,
    mission: contract.mission,
    risk_tier: contract.risk_tier ?? "medium",
    data_classification: contract.data_classification ?? "standard",
    critic_policy_kind: criticKind,
    critic_sample_pct: samplePct,
    min_output_count:
      contract.invariants?.min_output_count != null
        ? String(contract.invariants.min_output_count)
        : "",
    max_output_count:
      contract.invariants?.max_output_count != null
        ? String(contract.invariants.max_output_count)
        : "",
    required_tools: (contract.invariants?.required_tools ?? []).join(", "),
    max_swallowed_errors: String(contract.invariants?.max_swallowed_errors ?? 0),
    require_pagination_exhaustion: Boolean(
      contract.invariants?.require_pagination_exhaustion,
    ),
    disallow_zero_results: Boolean(contract.invariants?.disallow_zero_results),
    agent_type: contract.agent_type ?? "code",
    source_repo: contract.source_repo ?? "",
    owner_team: contract.owner_team ?? "",
    clauses: (contract.clauses ?? []).map((clause) => ({
      name: clause.name ?? "",
      instructions: clause.instructions ?? "",
      risk_tier: clause.risk_tier ?? "medium",
    })),
    isNew,
  };
}

function emptyContractForm(agentId = "", department = "local"): ContractFormState {
  return {
    agent_id: agentId,
    department,
    mission: "",
    risk_tier: "medium",
    data_classification: "standard",
    critic_policy_kind: "on_flag_only",
    critic_sample_pct: "25",
    min_output_count: "",
    max_output_count: "",
    required_tools: "",
    max_swallowed_errors: "0",
    require_pagination_exhaustion: false,
    disallow_zero_results: false,
    agent_type: "code",
    source_repo: "",
    owner_team: "",
    clauses: [],
    isNew: true,
  };
}

export const FleetContractsView: React.FC<FleetContractsViewProps> = ({
  fleet,
  contracts,
  onContractSaved,
  onContractDeleted,
  onSelectAgentRuns,
  onAuthError,
  onNotify,
}) => {
  const [editing, setEditing] = useState<ContractFormState | null>(null);
  const [saving, setSaving] = useState(false);
  const [confirmDelete, setConfirmDelete] = useState<MissionContract | null>(null);
  const [deleting, setDeleting] = useState(false);
  const [deleteError, setDeleteError] = useState<string | null>(null);

  const askToDelete = (contract: MissionContract) => {
    setDeleteError(null);
    setConfirmDelete(contract);
  };

  const closeDeleteDialog = () => {
    if (deleting) return;
    setConfirmDelete(null);
    setDeleteError(null);
  };

  const handleDeleteContract = async () => {
    if (!confirmDelete) return;
    const target = confirmDelete;
    setDeleting(true);
    setDeleteError(null);
    try {
      await deleteContract(target.agent_id, target.department);
      onContractDeleted(target);
      setConfirmDelete(null);
      if (
        editing &&
        !editing.isNew &&
        editing.agent_id === target.agent_id &&
        editing.department === target.department
      ) {
        setEditing(null);
      }
      onNotify(
        `Deleted the contract for ${target.agent_id}. Its runs are kept.`,
        "success",
      );
    } catch (err) {
      const status = (err as { status?: number })?.status;
      let message: string;
      if (status === 401) {
        message = "This needs an API key. The contract was not deleted.";
        onAuthError("API key required to delete mission contracts.");
      } else if (status === 403) {
        message = `Your API key cannot delete contracts in department ${target.department}. It needs Engineer access to that department. The contract was not deleted.`;
      } else if (status === 404) {
        message = `There is no saved contract for ${target.agent_id} in department ${target.department} any more. Nothing was deleted. Refresh to see the current contracts.`;
      } else {
        const detail = err instanceof Error && err.message ? ` ${err.message}` : "";
        message = `The contract was not deleted.${detail}`;
      }
      setDeleteError(message);
      onNotify(message, "error");
    } finally {
      setDeleting(false);
    }
  };

  const maxCodeCount = useMemo(() => {
    if (!fleet || fleet.top_failure_codes.length === 0) return 1;
    return Math.max(...fleet.top_failure_codes.map((c) => c.count), 1);
  }, [fleet]);

  const contractByAgent = useMemo(() => {
    const map = new Map<string, MissionContract>();
    for (const c of contracts) {
      map.set(`${c.department}/${c.agent_id}`, c);
      if (!map.has(c.agent_id)) map.set(c.agent_id, c);
    }
    return map;
  }, [contracts]);

  const handleSaveContract = async (e: React.FormEvent) => {
    e.preventDefault();
    if (!editing) return;

    const agentId = editing.agent_id.trim();
    const department = editing.department.trim() || "local";
    const mission = editing.mission.trim();

    if (!agentId) {
      onNotify("Agent ID is required.", "error");
      return;
    }
    if (!mission) {
      onNotify("Mission description is required.", "error");
      return;
    }

    let criticPolicy: CriticPolicy;
    if (editing.critic_policy_kind === "sample_pct") {
      const parsedPct = Number(editing.critic_sample_pct);
      const ratio = Number.isFinite(parsedPct)
        ? Math.max(0, Math.min(100, parsedPct)) / 100
        : 0.25;
      criticPolicy = { sample_pct: { pct: ratio } };
    } else {
      criticPolicy = editing.critic_policy_kind;
    }

    const parseOptUint = (raw: string): number | null => {
      const t = raw.trim();
      if (!t) return null;
      const n = Number(t);
      return Number.isFinite(n) && n >= 0 ? Math.floor(n) : null;
    };

    const maxSwallowedRaw = Number(editing.max_swallowed_errors);
    const maxSwallowed =
      Number.isFinite(maxSwallowedRaw) && maxSwallowedRaw >= 0
        ? Math.floor(maxSwallowedRaw)
        : 0;

    const requiredTools = editing.required_tools
      .split(",")
      .map((s) => s.trim())
      .filter(Boolean);

    const payload: MissionContract = {
      agent_id: agentId,
      department,
      mission,
      risk_tier: editing.risk_tier,
      data_classification: editing.data_classification,
      critic_policy: criticPolicy,
      invariants: {
        min_output_count: parseOptUint(editing.min_output_count),
        max_output_count: parseOptUint(editing.max_output_count),
        required_tools: requiredTools,
        max_swallowed_errors: maxSwallowed,
        require_pagination_exhaustion: editing.require_pagination_exhaustion,
        disallow_zero_results: editing.disallow_zero_results,
      },
      agent_type: editing.agent_type,
      source_repo: editing.source_repo.trim() || null,
      owner_team: editing.owner_team.trim() || null,
      clauses: editing.clauses
        .map((clause) => ({
          name: clause.name.trim(),
          instructions: clause.instructions.trim(),
          risk_tier: clause.risk_tier,
        }))
        .filter((clause) => clause.instructions.length > 0),
    };

    setSaving(true);
    try {
      const saved = await upsertContract(agentId, payload);
      onContractSaved(saved);
      setEditing(null);
      onNotify(`Saved mission contract for ${saved.agent_id}.`, "success");
    } catch (err) {
      const status = (err as { status?: number })?.status;
      if (status === 401) {
        onAuthError("API key required to save mission contracts.");
      } else if (status === 403) {
        onNotify("Your API key lacks Engineer scope required to edit mission contracts.", "error");
      } else {
        onNotify(
          err instanceof Error ? err.message : "Failed to save mission contract.",
          "error",
        );
      }
    } finally {
      setSaving(false);
    }
  };

  return (
    <div className="fleet-contracts-layout">
      {/* Multi-Agent Fleet Table + Failure Code Chart */}
      <div className="fleet-top-grid">
        <section className="panel-card fleet-agents-panel">
          <div className="panel-header">
            <div>
              <h2 className="panel-title">Multi-Agent Fleet Breakdown</h2>
              <p className="panel-subtitle">
                Per-agent run health, deployment footprint, average volume, and redaction telemetry.
              </p>
            </div>
            <span className="count-pill">{countOf(fleet?.agents.length ?? 0, "agent")}</span>
          </div>

          {!fleet || fleet.agents.length === 0 ? (
            <div className="muted-empty">No agents have reported runs yet.</div>
          ) : (
            <div className="table-scroll">
              <table className="data-table">
                <thead>
                  <tr>
                    <th>Agent / Dept</th>
                    <th>Modes &amp; Hosts</th>
                    <th>Health Distribution</th>
                    <th className="num">Avg Output</th>
                    <th className="num">Secrets</th>
                    <th>Last Seen</th>
                    <th className="num col-actions">Actions</th>
                  </tr>
                </thead>
                <tbody>
                  {fleet.agents.map((ag) => {
                    const total = Math.max(ag.total_runs, 1);
                    // An older server gives one count for clean runs, with no split.
                    const split =
                      typeof ag.verified_runs === "number" &&
                      typeof ag.nothing_to_check_runs === "number"
                        ? { verified: ag.verified_runs, nothing: ag.nothing_to_check_runs }
                        : null;
                    const pctHealthy = ((split ? split.verified : ag.healthy_runs) / total) * 100;
                    const pctNothing = ((split ? split.nothing : 0) / total) * 100;
                    const pctCaveat = (ag.caveat_runs / total) * 100;
                    const cleanCounts = split
                      ? `${verdictLabel("verified")}: ${split.verified} | ${verdictLabel("nothing_to_check")}: ${split.nothing}`
                      : `No problems found: ${ag.healthy_runs}`;
                    const pctFail = (ag.silent_failure_runs / total) * 100;
                    const existingContract =
                      contractByAgent.get(`${ag.department_id}/${ag.agent_id}`) ??
                      contractByAgent.get(ag.agent_id);

                    return (
                      <tr key={`${ag.department_id}/${ag.agent_id}/${ag.sample ? "sample" : "agent"}`}>
                        <td>
                          <button
                            type="button"
                            className="agent-link-btn"
                            onClick={() => onSelectAgentRuns(ag.agent_id)}
                            title="Filter Runs & Traces by this agent"
                          >
                            {ag.agent_id}
                          </button>
                          {ag.sample ? <span className="mono-chip sample-tag">sample</span> : null}
                          <div className="cell-sub mono">{ag.department_id}</div>
                        </td>
                        <td>
                          <div className="modes-cell">
                            {ag.deployment_modes.map((m) => (
                              <span key={m} className={`deploy-pill deploy-${m} mono`}>
                                {m}
                              </span>
                            ))}
                          </div>
                          <div className="cell-sub mono" title={ag.hosts.join(", ")}>
                            {ag.hosts.length} {ag.hosts.length === 1 ? "host" : "hosts"}:{" "}
                            {ag.hosts.slice(0, 2).join(", ")}
                            {ag.hosts.length > 2 ? ` +${ag.hosts.length - 2}` : ""}
                          </div>
                        </td>
                        <td>
                          <div
                            className="stacked-health-bar"
                            title={`${cleanCounts} | ${verdictLabel("needs_review")}: ${ag.caveat_runs} | ${verdictLabel("silent_failure")}: ${ag.silent_failure_runs}`}
                          >
                            {pctHealthy > 0 && (
                              <div
                                className="health-seg seg-healthy"
                                style={{ width: `${pctHealthy}%` }}
                              />
                            )}
                            {pctNothing > 0 && (
                              <div
                                className="health-seg seg-nothing"
                                style={{ width: `${pctNothing}%` }}
                              />
                            )}
                            {pctCaveat > 0 && (
                              <div
                                className="health-seg seg-caveat"
                                style={{ width: `${pctCaveat}%` }}
                              />
                            )}
                            {pctFail > 0 && (
                              <div
                                className="health-seg seg-failure"
                                style={{ width: `${pctFail}%` }}
                              />
                            )}
                          </div>
                          <div className="health-bar-counts mono">
                            {split ? (
                              <>
                                <span className="text-emerald">{split.verified} verified</span>
                                <span className="text-slate">{split.nothing} nothing to check</span>
                              </>
                            ) : (
                              <span className="text-emerald">{ag.healthy_runs} no problems found</span>
                            )}
                            <span className="text-amber">{ag.caveat_runs} needs review</span>
                            <span className="text-crimson">{ag.silent_failure_runs} silent failure</span>
                          </div>
                        </td>
                        <td className="num mono">
                          {ag.avg_output_count != null
                            ? ag.avg_output_count.toFixed(1)
                            : "—"}
                        </td>
                        <td className="num">
                          {ag.secrets_scrubbed > 0 ? (
                            <span className="secret-count-pill mono">
                              <ShieldLockIcon size={12} />
                              {formatNumber(ag.secrets_scrubbed)}
                            </span>
                          ) : (
                            <span className="mono muted">0</span>
                          )}
                        </td>
                        <td className="nowrap" title={formatExactTimestamp(ag.last_seen_at)}>
                          {formatRelativeTime(ag.last_seen_at)}
                        </td>
                        <td className="num col-actions">
                          {ag.sample ? (
                            <span className="muted" title="A contract belongs to an agent. Sample runs are judged without one.">
                              —
                            </span>
                          ) : (
                            <button
                              type="button"
                              className="btn btn-secondary btn-xs"
                              onClick={() =>
                                setEditing(
                                  existingContract
                                    ? contractToForm(existingContract, false)
                                    : emptyContractForm(ag.agent_id, ag.department_id),
                                )
                              }
                            >
                              <EditIcon size={12} />
                              <span>{existingContract ? "Contract" : "+ Contract"}</span>
                            </button>
                          )}
                        </td>
                      </tr>
                    );
                  })}
                </tbody>
              </table>
            </div>
          )}
        </section>

        <section className="panel-card failure-codes-panel">
          <div className="panel-header">
            <div>
              <h2 className="panel-title">Top Failure Taxonomy</h2>
              <p className="panel-subtitle">Frequency of detected silent-failure codes</p>
            </div>
          </div>

          {!fleet || fleet.top_failure_codes.length === 0 ? (
            <div className="muted-empty">No failure codes recorded across the fleet.</div>
          ) : (
            <div className="bar-chart-list">
              {fleet.top_failure_codes.map((entry) => {
                const pct = Math.max(6, (entry.count / maxCodeCount) * 100);
                return (
                  <div key={entry.code} className="bar-chart-row">
                    <div className="bar-chart-label-row">
                      <span className="taxonomy-code-sm mono">{entry.code}</span>
                      <span className="bar-chart-count mono">{entry.count}</span>
                    </div>
                    <div className="bar-track">
                      <div className="bar-fill" style={{ width: `${pct}%` }} />
                    </div>
                  </div>
                );
              })}
            </div>
          )}
        </section>
      </div>

      {/* Mission Contracts Section */}
      <section className="panel-card">
        <div className="panel-header">
          <div>
            <h2 className="panel-title">Mission Contracts &amp; Invariants</h2>
            <p className="panel-subtitle">
              One sheet per agent. The mission and any extra sections are additional constraints,
              each with its own risk. They do not limit detection. Every run is still scanned for
              swallowed errors, cut-off pages, empty results, and volume drops, including failures
              the mission never mentioned.
            </p>
          </div>
          <button
            type="button"
            className="btn btn-primary btn-sm"
            onClick={() => setEditing(emptyContractForm())}
          >
            <PlusIcon size={14} />
            <span>New Contract</span>
          </button>
        </div>

        {contracts.length === 0 ? (
          <div className="muted-empty">
            No mission contracts defined yet. Create one to enforce deterministic invariants and
            critic routing per agent.
          </div>
        ) : (
          <div className="contracts-grid">
            {contracts.map((c) => (
              <article key={`${c.department}/${c.agent_id}`} className="contract-card">
                <div className="contract-card-top">
                  <div>
                    <h3 className="contract-agent-id">{c.agent_id}</h3>
                    <span className="cell-sub mono">dept: {c.department}</span>
                  </div>
                  <div className="contract-card-actions">
                    <button
                      type="button"
                      className="btn btn-secondary btn-xs"
                      onClick={() => setEditing(contractToForm(c, false))}
                    >
                      <EditIcon size={12} />
                      <span>Edit</span>
                    </button>
                    <button
                      type="button"
                      className="btn btn-ghost-danger btn-xs"
                      onClick={() => askToDelete(c)}
                    >
                      Delete contract
                    </button>
                  </div>
                </div>

                <p className="contract-mission">{c.mission}</p>
                {(c.clauses ?? []).length > 0 && (
                  <ul className="contract-clauses">
                    {(c.clauses ?? []).map((clause, index) => (
                      <li key={`${c.agent_id}-clause-${index}`}>
                        <span className={`risk-pill risk-${clause.risk_tier}`}>
                          {clause.risk_tier}
                        </span>
                        <span>
                          {clause.name ? `${clause.name}: ` : ""}
                          {clause.instructions}
                        </span>
                      </li>
                    ))}
                  </ul>
                )}

                <div className="contract-meta-pills">
                  <span className={`risk-pill risk-${c.risk_tier}`}>
                    Risk: {c.risk_tier}
                  </span>
                  <span className="class-pill">
                    Data: {c.data_classification}
                  </span>
                  <span className="critic-policy-pill">
                    Critic: {formatCriticPolicy(c.critic_policy)}
                  </span>
                </div>

                <div className="contract-invariants">
                  <div className="invariants-title">Enforced Invariants</div>
                  <div className="invariants-chips mono">
                    {c.invariants.min_output_count != null && (
                      <span className="inv-chip">min_output ≥ {c.invariants.min_output_count}</span>
                    )}
                    {c.invariants.max_output_count != null && (
                      <span className="inv-chip">max_output ≤ {c.invariants.max_output_count}</span>
                    )}
                    <span className="inv-chip">
                      max_swallowed_errors = {c.invariants.max_swallowed_errors}
                    </span>
                    {c.invariants.require_pagination_exhaustion && (
                      <span className="inv-chip inv-chip-active">require_pagination_exhaustion</span>
                    )}
                    {c.invariants.disallow_zero_results && (
                      <span className="inv-chip inv-chip-active">disallow_zero_results</span>
                    )}
                    {c.invariants.required_tools.length > 0 && (
                      <span className="inv-chip inv-chip-active">
                        required_tools: [{c.invariants.required_tools.join(", ")}]
                      </span>
                    )}
                  </div>
                </div>
              </article>
            ))}
          </div>
        )}
      </section>

      {/* Contract Editor Modal */}
      {editing && (
        <div
          className="modal-backdrop"
          role="dialog"
          aria-modal="true"
          aria-labelledby="contract-modal-title"
        >
          <div className="modal-card modal-lg">
            <div className="modal-header">
              <div className="modal-title-row">
                <EditIcon size={17} className="text-indigo" />
                <h2 id="contract-modal-title">
                  {editing.isNew
                    ? "Create Mission Contract"
                    : `Edit Mission Contract — ${editing.agent_id}`}
                </h2>
              </div>
              <button
                type="button"
                className="icon-btn"
                onClick={() => setEditing(null)}
                aria-label="Close modal"
              >
                <CloseIcon size={18} />
              </button>
            </div>

            <form onSubmit={handleSaveContract} className="modal-body">
              <div className="form-grid-2">
                <label className="form-field">
                  <span className="form-label">Agent ID</span>
                  <input
                    type="text"
                    className="text-input mono"
                    value={editing.agent_id}
                    disabled={!editing.isNew}
                    onChange={(e) => setEditing({ ...editing, agent_id: e.target.value })}
                    placeholder="e.g. sales-lead-scraper"
                    required
                  />
                </label>

                <label className="form-field">
                  <span className="form-label">Department</span>
                  <input
                    type="text"
                    className="text-input mono"
                    value={editing.department}
                    onChange={(e) => setEditing({ ...editing, department: e.target.value })}
                    placeholder="e.g. sales"
                    required
                  />
                </label>
              </div>

              <label className="form-field">
                <span className="form-label">Mission Statement</span>
                <textarea
                  className="text-area"
                  rows={3}
                  value={editing.mission}
                  onChange={(e) => setEditing({ ...editing, mission: e.target.value })}
                  placeholder="Describe the agent's exact mission and constraints so Tier-1 and Tier-2 Critic can verify intent…"
                  required
                />
              </label>

              <div className="clause-editor">
                <div className="clause-editor-head">
                  <div>
                    <span className="form-label">Additional checks</span>
                    <p className="form-hint">
                      Same agent, same sheet. Each section is another thing to look for, with its
                      own instructions and risk level.
                    </p>
                  </div>
                  <button
                    type="button"
                    className="btn btn-secondary btn-xs"
                    onClick={() =>
                      setEditing({
                        ...editing,
                        clauses: [
                          ...editing.clauses,
                          { name: "", instructions: "", risk_tier: "medium" },
                        ],
                      })
                    }
                  >
                    <PlusIcon size={12} />
                    <span>Add section</span>
                  </button>
                </div>
                {editing.clauses.map((clause, index) => (
                  <div key={`clause-${index}`} className="clause-block">
                    <div className="form-grid-2">
                      <label className="form-field">
                        <span className="form-label">Section name</span>
                        <input
                          type="text"
                          className="text-input"
                          value={clause.name}
                          placeholder="Refunds"
                          onChange={(e) => {
                            const clauses = editing.clauses.slice();
                            clauses[index] = { ...clause, name: e.target.value };
                            setEditing({ ...editing, clauses });
                          }}
                        />
                      </label>
                      <label className="form-field">
                        <span className="form-label">Risk for this section</span>
                        <select
                          className="select-input"
                          value={clause.risk_tier}
                          onChange={(e) => {
                            const clauses = editing.clauses.slice();
                            clauses[index] = {
                              ...clause,
                              risk_tier: e.target.value as RiskTier,
                            };
                            setEditing({ ...editing, clauses });
                          }}
                        >
                          <option value="low">low</option>
                          <option value="medium">medium</option>
                          <option value="high">high</option>
                          <option value="critical">critical</option>
                        </select>
                      </label>
                    </div>
                    <label className="form-field">
                      <span className="form-label">What to look for</span>
                      <textarea
                        className="text-area"
                        rows={2}
                        value={clause.instructions}
                        placeholder="Only refund orders that are still inside the 30-day window."
                        onChange={(e) => {
                          const clauses = editing.clauses.slice();
                          clauses[index] = { ...clause, instructions: e.target.value };
                          setEditing({ ...editing, clauses });
                        }}
                      />
                    </label>
                    <button
                      type="button"
                      className="btn btn-secondary btn-xs"
                      onClick={() =>
                        setEditing({
                          ...editing,
                          clauses: editing.clauses.filter((_, i) => i !== index),
                        })
                      }
                    >
                      Remove section
                    </button>
                  </div>
                ))}
              </div>

              <div className="form-grid-3">
                <label className="form-field">
                  <span className="form-label">Default risk</span>
                  <select
                    className="select-input"
                    value={editing.risk_tier}
                    onChange={(e) =>
                      setEditing({ ...editing, risk_tier: e.target.value as RiskTier })
                    }
                  >
                    <option value="low">low</option>
                    <option value="medium">medium</option>
                    <option value="high">high</option>
                    <option value="critical">critical</option>
                  </select>
                </label>

                <label className="form-field">
                  <span className="form-label">Data Classification</span>
                  <select
                    className="select-input"
                    value={editing.data_classification}
                    onChange={(e) =>
                      setEditing({
                        ...editing,
                        data_classification: e.target.value as DataClassification,
                      })
                    }
                  >
                    <option value="standard">standard</option>
                    <option value="restricted">restricted</option>
                    <option value="critical">critical</option>
                  </select>
                </label>

                <label className="form-field">
                  <span className="form-label">Critic Policy</span>
                  <select
                    className="select-input"
                    value={editing.critic_policy_kind}
                    onChange={(e) =>
                      setEditing({
                        ...editing,
                        critic_policy_kind: e.target.value as CriticPolicyKind,
                      })
                    }
                  >
                    <option value="on_flag_only">on_flag_only</option>
                    <option value="always">always</option>
                    <option value="never">never</option>
                    <option value="sample_pct">sample_pct</option>
                  </select>
                </label>
              </div>

              <div className="form-grid-3">
                <label className="form-field">
                  <span className="form-label">Agent Type (L1 Triage)</span>
                  <select
                    className="select-input"
                    value={editing.agent_type}
                    onChange={(e) =>
                      setEditing({ ...editing, agent_type: e.target.value as AgentType })
                    }
                  >
                    <option value="code">code</option>
                    <option value="mcp">mcp</option>
                    <option value="prompt">prompt</option>
                    <option value="cloud">cloud</option>
                  </select>
                </label>

                <label className="form-field">
                  <span className="form-label">Source Repo URL (optional)</span>
                  <input
                    type="text"
                    className="text-input"
                    placeholder="https://github.com/org/agent-repo"
                    value={editing.source_repo}
                    onChange={(e) => setEditing({ ...editing, source_repo: e.target.value })}
                  />
                </label>

                <label className="form-field">
                  <span className="form-label">Owner Team (optional)</span>
                  <input
                    type="text"
                    className="text-input"
                    placeholder="e.g. revops-engineering"
                    value={editing.owner_team}
                    onChange={(e) => setEditing({ ...editing, owner_team: e.target.value })}
                  />
                </label>
              </div>

              {editing.critic_policy_kind === "sample_pct" && (
                <label className="form-field">
                  <span className="form-label">Critic Sample Percentage (0–100%)</span>
                  <input
                    type="number"
                    min={0}
                    max={100}
                    className="text-input mono"
                    value={editing.critic_sample_pct}
                    onChange={(e) =>
                      setEditing({ ...editing, critic_sample_pct: e.target.value })
                    }
                  />
                </label>
              )}

              <div className="form-section-divider">Deterministic Invariants</div>

              <div className="form-grid-3">
                <label className="form-field">
                  <span className="form-label">Min Output Count</span>
                  <input
                    type="number"
                    min={0}
                    className="text-input mono"
                    value={editing.min_output_count}
                    onChange={(e) =>
                      setEditing({ ...editing, min_output_count: e.target.value })
                    }
                    placeholder="None"
                  />
                </label>

                <label className="form-field">
                  <span className="form-label">Max Output Count</span>
                  <input
                    type="number"
                    min={0}
                    className="text-input mono"
                    value={editing.max_output_count}
                    onChange={(e) =>
                      setEditing({ ...editing, max_output_count: e.target.value })
                    }
                    placeholder="None"
                  />
                </label>

                <label className="form-field">
                  <span className="form-label">Max Swallowed Errors</span>
                  <input
                    type="number"
                    min={0}
                    className="text-input mono"
                    value={editing.max_swallowed_errors}
                    onChange={(e) =>
                      setEditing({ ...editing, max_swallowed_errors: e.target.value })
                    }
                  />
                </label>
              </div>

              <label className="form-field">
                <span className="form-label">Required Tools (comma-separated)</span>
                <input
                  type="text"
                  className="text-input mono"
                  value={editing.required_tools}
                  onChange={(e) => setEditing({ ...editing, required_tools: e.target.value })}
                  placeholder="e.g. crm_search, fetch_eth_txs"
                />
              </label>

              <div className="checkbox-row">
                <label className="checkbox-label">
                  <input
                    type="checkbox"
                    checked={editing.require_pagination_exhaustion}
                    onChange={(e) =>
                      setEditing({
                        ...editing,
                        require_pagination_exhaustion: e.target.checked,
                      })
                    }
                  />
                  <span>Require pagination exhaustion</span>
                </label>

                <label className="checkbox-label">
                  <input
                    type="checkbox"
                    checked={editing.disallow_zero_results}
                    onChange={(e) =>
                      setEditing({
                        ...editing,
                        disallow_zero_results: e.target.checked,
                      })
                    }
                  />
                  <span>Disallow zero results</span>
                </label>
              </div>

              <div className="modal-footer">
                {editing.isNew ? (
                  <div />
                ) : (
                  <button
                    type="button"
                    className="btn btn-ghost-danger"
                    onClick={() => {
                      const current = contracts.find(
                        (c) =>
                          c.agent_id === editing.agent_id && c.department === editing.department,
                      );
                      if (current) askToDelete(current);
                      else
                        onNotify(
                          `There is no saved contract for ${editing.agent_id} in department ${editing.department}. Nothing to delete.`,
                          "error",
                        );
                    }}
                  >
                    Delete contract
                  </button>
                )}
                <div className="modal-footer-right">
                  <button
                    type="button"
                    className="btn btn-secondary"
                    onClick={() => setEditing(null)}
                  >
                    Cancel
                  </button>
                  <button type="submit" className="btn btn-primary" disabled={saving}>
                    {saving ? "Saving…" : "Save Contract"}
                  </button>
                </div>
              </div>
            </form>
          </div>
        </div>
      )}

      {confirmDelete && (
        <div
          className="modal-backdrop"
          role="alertdialog"
          aria-modal="true"
          aria-labelledby="delete-contract-title"
          aria-describedby="delete-contract-consequences"
          onKeyDown={(e) => {
            if (e.key === "Escape") closeDeleteDialog();
          }}
        >
          <div className="modal-card modal-sm">
            <div className="modal-header">
              <div className="modal-title-row">
                <h2 id="delete-contract-title">
                  Delete the contract for {confirmDelete.agent_id}?
                </h2>
              </div>
              <button
                type="button"
                className="icon-btn"
                onClick={closeDeleteDialog}
                aria-label="Close"
                disabled={deleting}
              >
                <CloseIcon size={18} />
              </button>
            </div>
            <div className="modal-body">
              <ul id="delete-contract-consequences" className="delete-contract-consequences">
                {deleteContractConsequences(confirmDelete.agent_id).map((line) => (
                  <li key={line}>{line}</li>
                ))}
              </ul>
              <p className="cell-sub mono">dept: {confirmDelete.department}</p>
              {deleteError && (
                <div className="inline-alert inline-alert-amber" role="alert">
                  <span>{deleteError}</span>
                </div>
              )}
              <div className="modal-footer">
                <div />
                <div className="modal-footer-right">
                  <button
                    type="button"
                    className="btn btn-secondary"
                    onClick={closeDeleteDialog}
                    disabled={deleting}
                    autoFocus
                  >
                    Cancel
                  </button>
                  <button
                    type="button"
                    className="btn btn-danger"
                    onClick={() => void handleDeleteContract()}
                    disabled={deleting}
                  >
                    {deleting ? "Deleting…" : "Delete contract"}
                  </button>
                </div>
              </div>
            </div>
          </div>
        </div>
      )}
    </div>
  );
};
