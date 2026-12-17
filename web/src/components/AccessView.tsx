import React, { useCallback, useEffect, useState } from "react";
import { createApiKey, listApiKeys, revokeApiKey } from "../api";
import type { ApiKeyView, RoleScope } from "../types";
import { CopyIcon } from "./Icons";

interface AccessViewProps {
  lockedDepartment: string | null;
  onNotify: (message: string, tone?: "success" | "error" | "info") => void;
}

const GRANT_OPTIONS: { scope: RoleScope; title: string; detail: string }[] = [
  {
    scope: "operator",
    title: "Operator",
    detail: "Plain-language run health for one department. No traces, machine names, or tool inputs.",
  },
  {
    scope: "engineer",
    title: "Engineering",
    detail: "Inbox, traces, fleet, and audit. Includes operator reports.",
  },
  {
    scope: "admin",
    title: "Admin",
    detail: "Grant and revoke access. Includes engineering and operator.",
  },
  {
    scope: "ingest",
    title: "Ingest",
    detail: "Machines may submit runs. No dashboard.",
  },
  {
    scope: "sync",
    title: "Sync",
    detail: "A local companion may upload redacted runs to the hub. No dashboard.",
  },
];

function scopeLabel(scope: RoleScope): string {
  switch (scope) {
    case "operator":
      return "Operator";
    case "engineer":
      return "Engineering";
    case "admin":
      return "Admin";
    case "ingest":
      return "Ingest";
    case "sync":
      return "Sync";
  }
}

export const AccessView: React.FC<AccessViewProps> = ({ lockedDepartment, onNotify }) => {
  const [keys, setKeys] = useState<ApiKeyView[]>([]);
  const [loading, setLoading] = useState(true);
  const [name, setName] = useState("");
  const [department, setDepartment] = useState(lockedDepartment ?? "");
  const [scopes, setScopes] = useState<RoleScope[]>(["operator"]);
  const [saving, setSaving] = useState(false);
  const [plaintext, setPlaintext] = useState<string | null>(null);
  const [confirmRevokeId, setConfirmRevokeId] = useState<string | null>(null);

  const reload = useCallback(async () => {
    setLoading(true);
    try {
      const res = await listApiKeys();
      setKeys(res.keys);
    } catch (err) {
      onNotify(err instanceof Error ? err.message : "Could not load access grants.", "error");
    } finally {
      setLoading(false);
    }
  }, [onNotify]);

  useEffect(() => {
    void reload();
  }, [reload]);

  useEffect(() => {
    if (lockedDepartment) setDepartment(lockedDepartment);
  }, [lockedDepartment]);

  const toggleScope = (scope: RoleScope) => {
    setScopes((prev) =>
      prev.includes(scope) ? prev.filter((item) => item !== scope) : [...prev, scope],
    );
  };

  const handleCreate = async (event: React.FormEvent) => {
    event.preventDefault();
    if (!name.trim() || scopes.length === 0) return;
    setSaving(true);
    try {
      const created = await createApiKey({
        name: name.trim(),
        department_id: department.trim() || undefined,
        scopes,
      });
      setPlaintext(created.plaintext_key);
      setName("");
      setScopes(["operator"]);
      onNotify("Access grant created. Copy the key now — it is shown once.", "success");
      await reload();
    } catch (err) {
      onNotify(err instanceof Error ? err.message : "Could not create access grant.", "error");
    } finally {
      setSaving(false);
    }
  };

  const handleRevoke = async (id: string) => {
    try {
      await revokeApiKey(id);
      setConfirmRevokeId(null);
      onNotify("Access grant revoked.", "info");
      await reload();
    } catch (err) {
      onNotify(err instanceof Error ? err.message : "Could not revoke access grant.", "error");
    }
  };

  const copyKey = async () => {
    if (!plaintext) return;
    try {
      await navigator.clipboard.writeText(plaintext);
      onNotify("Key copied.", "info");
    } catch {
      onNotify("Could not copy the key.", "error");
    }
  };

  return (
    <div className="workspace-page">
      <div className="page-header-row">
        <div>
          <h1 className="page-title">Access</h1>
          <p className="page-subtitle">
            Decide who can open the operator dashboard and the engineering console, and which
            department they can see. Keys are stored as a hash. The secret is shown once.
          </p>
        </div>
      </div>

      {plaintext && (
        <section className="panel-card">
          <h2>New key</h2>
          <p className="muted">Copy this now. FailureMode will not show it again.</p>
          <div className="demo-command-row">
            <code>{plaintext}</code>
            <button type="button" className="btn btn-secondary btn-xs" onClick={() => void copyKey()}>
              <CopyIcon size={13} />
              <span>Copy</span>
            </button>
          </div>
          <button type="button" className="btn btn-secondary btn-sm" onClick={() => setPlaintext(null)}>
            I have saved it
          </button>
        </section>
      )}

      <form className="panel-card" onSubmit={(event) => void handleCreate(event)}>
        <h2>Grant access</h2>
        <div className="form-grid-2">
          <div className="form-field">
            <label htmlFor="access-name">Name</label>
            <input
              id="access-name"
              value={name}
              onChange={(event) => setName(event.target.value)}
              placeholder="Sales ops lead"
              required
            />
          </div>
          <div className="form-field">
            <label htmlFor="access-department">Department</label>
            <input
              id="access-department"
              value={department}
              onChange={(event) => setDepartment(event.target.value)}
              placeholder="All departments"
              disabled={Boolean(lockedDepartment)}
            />
            <span className="muted">
              {lockedDepartment
                ? "This admin key can only grant access inside its own department."
                : "Leave blank to allow every department. Use a department to limit personal data to that team."}
            </span>
          </div>
        </div>

        <div className="access-grant-list">
          {GRANT_OPTIONS.map((option) => (
            <label key={option.scope} className="checkbox-row access-grant-option">
              <input
                type="checkbox"
                checked={scopes.includes(option.scope)}
                onChange={() => toggleScope(option.scope)}
              />
              <span>
                <strong>{option.title}</strong>
                <span className="muted access-grant-detail">{option.detail}</span>
              </span>
            </label>
          ))}
        </div>

        <button type="submit" className="btn btn-primary btn-sm" disabled={saving || scopes.length === 0}>
          {saving ? "Creating…" : "Create key"}
        </button>
      </form>

      <section className="panel-card">
        <div className="section-title-row">
          <h2>Who has access</h2>
          <span className="count-pill">{keys.length}</span>
        </div>
        {loading ? (
          <div className="muted-empty">Loading access grants…</div>
        ) : keys.length === 0 ? (
          <div className="muted-empty">No keys yet.</div>
        ) : (
          <div className="table-scroll">
            <table className="data-table">
              <thead>
                <tr>
                  <th>Name</th>
                  <th>Department</th>
                  <th>Can see</th>
                  <th>Status</th>
                  <th className="col-actions" />
                </tr>
              </thead>
              <tbody>
                {keys.map((key) => {
                  const revoked = Boolean(key.revoked_at);
                  return (
                    <tr key={key.id}>
                      <td>{key.name}</td>
                      <td>{key.department_id ?? "All departments"}</td>
                      <td>
                        <div className="badge-row">
                          {key.scopes.map((scope) => (
                            <span key={scope} className="mono-chip">
                              {scopeLabel(scope)}
                            </span>
                          ))}
                        </div>
                      </td>
                      <td>{revoked ? "Revoked" : "Active"}</td>
                      <td className="num col-actions">
                        {revoked ? null : confirmRevokeId === key.id ? (
                          <button
                            type="button"
                            className="btn btn-danger btn-xs"
                            onClick={() => void handleRevoke(key.id)}
                          >
                            Confirm revoke
                          </button>
                        ) : (
                          <button
                            type="button"
                            className="btn btn-secondary btn-xs"
                            onClick={() => setConfirmRevokeId(key.id)}
                          >
                            Revoke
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
    </div>
  );
};
