import React, { useState } from "react";
import type { AuditListResponse } from "../types";
import {
  copyToClipboard,
  countOf,
  formatExactTimestamp,
  formatRelativeTime,
  shortHash,
} from "../utils/format";
import {
  AlertOctagonIcon,
  ChevronDownIcon,
  ChevronRightIcon,
  LinkChainIcon,
  RefreshIcon,
  ShieldLockIcon,
} from "./Icons";
import { RedactedJson } from "./RedactedJson";

interface AuditViewProps {
  audit: AuditListResponse | null;
  loading: boolean;
  error: string | null;
  limit: number;
  onLimitChange: (limit: number) => void;
  onRefresh: () => void;
  onNotify: (message: string, tone?: "success" | "error" | "info") => void;
}

function summarizeDetails(details: unknown): string {
  if (!details || typeof details !== "object") return String(details ?? "—");
  const entries = Object.entries(details as Record<string, unknown>);
  if (entries.length === 0) return "{}";
  return entries
    .slice(0, 3)
    .map(([k, v]) => {
      const val =
        Array.isArray(v)
          ? `[${v.join(", ")}]`
          : typeof v === "object" && v !== null
            ? "{…}"
            : String(v);
      return `${k}=${val}`;
    })
    .join("  ");
}

export const AuditView: React.FC<AuditViewProps> = ({
  audit,
  loading,
  error,
  limit,
  onLimitChange,
  onRefresh,
  onNotify,
}) => {
  const [expandedIds, setExpandedIds] = useState<Record<string, boolean>>({});

  const toggleExpand = (id: string) => {
    setExpandedIds((prev) => ({ ...prev, [id]: !prev[id] }));
  };

  const handleCopyHash = async (label: string, hash: string) => {
    const ok = await copyToClipboard(hash);
    if (ok) onNotify(`Copied ${label} (${shortHash(hash, 12)}…)`, "info");
  };

  return (
    <div className="audit-layout">
      {/* Cryptographic Integrity Banner */}
      <div
        className={`audit-integrity-card ${
          error
            ? "integrity-warn"
            : audit?.chain_valid === false
              ? "integrity-broken"
              : "integrity-valid"
        }`}
      >
        <div className="integrity-left">
          {audit?.chain_valid === false ? (
            <AlertOctagonIcon size={24} className="text-crimson" />
          ) : (
            <ShieldLockIcon size={24} className="text-emerald" />
          )}
          <div>
            <div className="integrity-title">
              {error
                ? "Audit Log Unavailable"
                : audit?.chain_valid === false
                  ? "Tamper Alert — SHA-256 Chain Verification Failed"
                  : "SHA-256 Chain Intact"}
            </div>
            <div className="integrity-subtitle">
              {error
                ? error
                : audit?.chain_valid === false
                  ? "One or more historical audit hashes did not match recomputed SHA-256 digests. Investigate database integrity immediately."
                  : `Global append-only SHA-256 ledger verified (${audit?.events.length ?? 0} visible events shown; department-scoped views omit other tenants' intermediate sequence links).`}
            </div>
          </div>
        </div>

        <div className="integrity-controls">
          <label className="select-label">
            <span>Rows</span>
            <select
              className="select-input"
              value={limit}
              onChange={(e) => onLimitChange(Number(e.target.value))}
            >
              <option value={50}>50</option>
              <option value={100}>100</option>
              <option value={250}>250</option>
              <option value={500}>500</option>
            </select>
          </label>
          <button
            type="button"
            className="btn btn-secondary btn-sm"
            onClick={onRefresh}
            disabled={loading}
          >
            <RefreshIcon size={14} className={loading ? "spin" : ""} />
            <span>Verify Chain</span>
          </button>
        </div>
      </div>

      {/* Audit Events Table */}
      <section className="panel-card">
        <div className="panel-header">
          <div className="panel-title-row">
            <LinkChainIcon size={16} className="text-slate" />
            <h2 className="panel-title">Tamper-Evident Audit Log</h2>
          </div>
          <span className="count-pill">{countOf(audit?.events.length ?? 0, "event")}</span>
        </div>

        {loading && !audit ? (
          <div className="muted-empty">Verifying SHA-256 audit chain…</div>
        ) : !audit || audit.events.length === 0 ? (
          <div className="muted-empty">No audit events recorded yet.</div>
        ) : (
          <div className="table-scroll">
            <table className="data-table audit-table">
              <thead>
                <tr>
                  <th style={{ width: 32 }} />
                  <th>Seq</th>
                  <th>Timestamp</th>
                  <th>Actor</th>
                  <th>Dept</th>
                  <th>Action</th>
                  <th>Resource</th>
                  <th>SHA-256 Link (prev → hash)</th>
                  <th>Details</th>
                </tr>
              </thead>
              <tbody>
                {audit.events.map((ev) => {
                  const isOpen = Boolean(expandedIds[ev.id]);
                  return (
                    <React.Fragment key={ev.id}>
                      <tr
                        className={`audit-row ${isOpen ? "row-selected" : ""}`}
                        onClick={() => toggleExpand(ev.id)}
                      >
                        <td className="chevron-cell">
                          {isOpen ? (
                            <ChevronDownIcon size={14} />
                          ) : (
                            <ChevronRightIcon size={14} />
                          )}
                        </td>
                        <td className="mono seq-cell">#{ev.seq}</td>
                        <td className="nowrap" title={formatExactTimestamp(ev.timestamp)}>
                          {formatRelativeTime(ev.timestamp)}
                        </td>
                        <td className="mono">{ev.actor}</td>
                        <td className="mono muted">{ev.department_id ?? "—"}</td>
                        <td>
                          <span className="action-badge mono">{ev.action}</span>
                        </td>
                        <td className="mono resource-cell">
                          <span className="muted">{ev.resource_type}:</span>
                          <span>{ev.resource_id}</span>
                        </td>
                        <td
                          className="hash-cell"
                          onClick={(e) => e.stopPropagation()}
                        >
                          <button
                            type="button"
                            className="hash-pill mono"
                            title={`prev_hash: ${ev.prev_hash} (click to copy)`}
                            onClick={() => void handleCopyHash("prev_hash", ev.prev_hash)}
                          >
                            {shortHash(ev.prev_hash, 8)}
                          </button>
                          <span className="hash-arrow">→</span>
                          <button
                            type="button"
                            className="hash-pill hash-pill-curr mono"
                            title={`hash: ${ev.hash} (click to copy)`}
                            onClick={() => void handleCopyHash("hash", ev.hash)}
                          >
                            {shortHash(ev.hash, 10)}
                          </button>
                        </td>
                        <td className="details-preview mono">
                          {summarizeDetails(ev.details)}
                        </td>
                      </tr>
                      {isOpen && (
                        <tr className="audit-detail-row">
                          <td colSpan={9}>
                            <div className="audit-detail-box">
                              <div className="audit-hash-full mono">
                                <div>
                                  <strong>Event ID:</strong> {ev.id}
                                </div>
                                <div>
                                  <strong>Timestamp:</strong> {formatExactTimestamp(ev.timestamp)} (
                                  {ev.timestamp})
                                </div>
                                <div>
                                  <strong>prev_hash:</strong> {ev.prev_hash}
                                </div>
                                <div>
                                  <strong>hash:</strong> {ev.hash}
                                </div>
                              </div>
                              <RedactedJson value={ev.details} />
                            </div>
                          </td>
                        </tr>
                      )}
                    </React.Fragment>
                  );
                })}
              </tbody>
            </table>
          </div>
        )}
      </section>
    </div>
  );
};
