import React, { useEffect, useState } from "react";
import type { KeyProblem } from "../utils/keyProblem";
import { CloseIcon, KeyIcon, ShieldLockIcon } from "./Icons";

interface ApiKeyModalProps {
  open: boolean;
  currentKey: string;
  authRequired: boolean;
  /** One plain sentence saying why the key is being asked for. */
  reason?: string | null;
  /** What the server said, shown only when the person opens Details. */
  detail?: string | null;
  /** Checks the key and saves it. Resolves with what went wrong, or null once it is saved. */
  onSave: (key: string) => Promise<KeyProblem | null>;
  onClear: () => void;
  onClose: () => void;
}

export const ApiKeyModal: React.FC<ApiKeyModalProps> = ({
  open,
  currentKey,
  authRequired,
  reason,
  detail,
  onSave,
  onClear,
  onClose,
}) => {
  const [value, setValue] = useState(currentKey);
  const [checking, setChecking] = useState(false);
  const [problem, setProblem] = useState<KeyProblem | null>(null);

  useEffect(() => {
    if (open) {
      setValue(currentKey);
      setProblem(null);
    }
  }, [open, currentKey]);

  if (!open) return null;

  const handleSubmit = async (e: React.FormEvent) => {
    e.preventDefault();
    if (checking) return;
    setChecking(true);
    try {
      setProblem(await onSave(value.trim()));
    } finally {
      setChecking(false);
    }
  };

  const shown: KeyProblem | null =
    problem ?? (reason ? { text: reason, detail: detail ?? null } : null);

  return (
    <div className="modal-backdrop" role="dialog" aria-modal="true" aria-labelledby="api-key-modal-title">
      <div className="modal-card modal-sm">
        <div className="modal-header">
          <div className="modal-title-row">
            <KeyIcon size={18} className="text-indigo" />
            <h2 id="api-key-modal-title">Sign in with an API key</h2>
          </div>
          <button type="button" className="icon-btn" onClick={onClose} aria-label="Close modal">
            <CloseIcon size={18} />
          </button>
        </div>

        <form onSubmit={(e) => void handleSubmit(e)} className="modal-body">
          {shown && (
            <div className="inline-alert inline-alert-amber" role="alert" data-testid="key-problem">
              <span>{shown.text}</span>
              {shown.detail && (
                <details key={`${shown.text} ${shown.detail}`} className="key-problem-details">
                  <summary>Details</summary>
                  <code>{shown.detail}</code>
                </details>
              )}
            </div>
          )}

          <p className="modal-description">
            {authRequired
              ? "This FailureMode hub needs an API key before it shows runs, traces, contracts and the audit log. Use the key an admin gave you."
              : "Not needed on this computer. Enter an API key only when you open a team hub that asks for one."}
          </p>

          <label className="form-field">
            <span className="form-label">API key</span>
            <input
              type="password"
              className="text-input mono"
              placeholder="fm_live_..."
              value={value}
              onChange={(e) => setValue(e.target.value)}
              autoFocus
              autoComplete="off"
            />
          </label>

          <div className="security-note">
            <ShieldLockIcon size={14} />
            <span>
              Kept only in this browser tab, and forgotten when you close it. It is sent only to
              this FailureMode.
            </span>
          </div>

          <div className="modal-footer">
            {currentKey && (
              <button
                type="button"
                className="btn btn-ghost-danger"
                onClick={() => {
                  setValue("");
                  onClear();
                }}
              >
                Clear Key
              </button>
            )}
            <div className="modal-footer-right">
              <button type="button" className="btn btn-secondary" onClick={onClose}>
                Cancel
              </button>
              <button type="submit" className="btn btn-primary" disabled={checking}>
                {checking ? "Checking…" : <>Save &amp; Connect</>}
              </button>
            </div>
          </div>
        </form>
      </div>
    </div>
  );
};
