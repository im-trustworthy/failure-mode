import React, { useCallback, useEffect, useState } from "react";
import { createScrubRule, deleteScrubRule, listScrubRules, previewScrubRule } from "../api";
import type { PublicScrubRule } from "../types";

interface RedactionViewProps {
  onNotify: (message: string, tone?: "success" | "error" | "info") => void;
}

type ExampleKind = "auto" | "field_name" | "secret_example" | "phrase";

const KIND_LABEL: Record<string, string> = {
  field_name: "Field name",
  prefix: "Key prefix",
  phrase: "Phrase",
  url: "URL shape",
  auto: "Detected",
};

export const RedactionView: React.FC<RedactionViewProps> = ({ onNotify }) => {
  const [rules, setRules] = useState<PublicScrubRule[]>([]);
  const [loading, setLoading] = useState(true);
  const [label, setLabel] = useState("");
  const [kind, setKind] = useState<ExampleKind>("auto");
  const [example, setExample] = useState("");
  const [preview, setPreview] = useState<PublicScrubRule | null>(null);
  const [busy, setBusy] = useState(false);

  const refresh = useCallback(async () => {
    setLoading(true);
    try {
      setRules(await listScrubRules());
    } catch (err) {
      onNotify(err instanceof Error ? err.message : "Could not load scrub rules.", "error");
    } finally {
      setLoading(false);
    }
  }, [onNotify]);

  useEffect(() => {
    void refresh();
  }, [refresh]);

  const payload = () => ({
    label: label.trim(),
    kind,
    example: example.trim(),
  });

  const handlePreview = async () => {
    setBusy(true);
    setPreview(null);
    try {
      setPreview(await previewScrubRule(payload()));
    } catch (err) {
      onNotify(err instanceof Error ? err.message : "Could not read that example.", "error");
    } finally {
      setBusy(false);
    }
  };

  const handleSave = async (event: React.FormEvent) => {
    event.preventDefault();
    setBusy(true);
    try {
      const saved = await createScrubRule(payload());
      setRules((current) => [...current, saved]);
      setLabel("");
      setExample("");
      setPreview(null);
      setKind("auto");
      onNotify(`Saved scrub rule “${saved.label}”.`, "success");
    } catch (err) {
      onNotify(err instanceof Error ? err.message : "Could not save that rule.", "error");
    } finally {
      setBusy(false);
    }
  };

  const handleDelete = async (rule: PublicScrubRule) => {
    setBusy(true);
    try {
      setRules(await deleteScrubRule(rule.id));
      onNotify(`Removed “${rule.label}”.`, "success");
    } catch (err) {
      onNotify(err instanceof Error ? err.message : "Could not remove that rule.", "error");
    } finally {
      setBusy(false);
    }
  };

  return (
    <div className="security-layout">
      <section className="panel-card">
        <div className="panel-header">
          <div>
            <h2 className="panel-title">Scrub rules</h2>
            <p className="panel-subtitle">
              Built-in scrubbing replaces the secrets it recognises: vendor keys and tokens
              with a known prefix, private key blocks and seed phrases, passwords under a field
              named like <code>db_password</code>, credentials in URLs and auth headers, emails
              and card numbers. It works by pattern matching, so a secret in a form it does not
              know is stored as written. Add a rule here when your company uses such a form.
            </p>
          </div>
        </div>

        <form onSubmit={handleSave} className="security-form">
          <div className="form-grid-2">
            <label className="form-field">
              <span className="form-label">Name</span>
              <input
                className="text-input"
                value={label}
                onChange={(e) => {
                  setLabel(e.target.value);
                  setPreview(null);
                }}
                placeholder="Payroll API"
                required
              />
            </label>
            <label className="form-field">
              <span className="form-label">What you are pasting</span>
              <select
                className="select-input"
                value={kind}
                onChange={(e) => {
                  setKind(e.target.value as ExampleKind);
                  setPreview(null);
                }}
              >
                <option value="auto">Decide from the example</option>
                <option value="field_name">A JSON field name</option>
                <option value="secret_example">A fake key or URL</option>
                <option value="phrase">An exact phrase</option>
              </select>
            </label>
          </div>

          <label className="form-field">
            <span className="form-label">Fake example</span>
            <textarea
              className="text-area"
              rows={3}
              value={example}
              onChange={(e) => {
                setExample(e.target.value);
                setPreview(null);
              }}
              placeholder="whsec_fakeExampleKey123 or vault_pin or a short phrase"
              required
            />
            <span className="form-hint">
              Use a fake value, never a real secret. A fake key with a prefix is reduced to its
              shape and discarded. A field name or a phrase is saved and shown as typed. An
              example that reads as a key but has no prefix is refused.
            </span>
          </label>

          {preview && (
            <div className="security-preview">
              <span className="count-pill">{KIND_LABEL[preview.kind] ?? preview.kind}</span>
              <p>{preview.summary}</p>
            </div>
          )}

          <div className="security-actions">
            <button
              type="button"
              className="btn btn-secondary btn-sm"
              onClick={() => void handlePreview()}
              disabled={busy}
            >
              Preview
            </button>
            <button type="submit" className="btn btn-primary btn-sm" disabled={busy}>
              {busy ? "Saving…" : "Add rule"}
            </button>
          </div>
        </form>
      </section>

      <section className="panel-card">
        <div className="panel-header">
          <div>
            <h2 className="panel-title">Active company rules</h2>
            <p className="panel-subtitle">
              These run on every ingest, on top of the built-in detectors. Removing a rule does not
              rewrite traces that were already stored.
            </p>
          </div>
          <span className="count-pill">{rules.length}</span>
        </div>

        {loading ? (
          <div className="muted-empty">Loading rules…</div>
        ) : rules.length === 0 ? (
          <div className="muted-empty">No company rules yet. Built-in scrubbing still applies.</div>
        ) : (
          <ul className="security-rule-list">
            {rules.map((rule) => (
              <li key={rule.id} className="security-rule">
                <div>
                  <div className="security-rule-title">
                    <strong>{rule.label}</strong>
                    <span className="count-pill">{KIND_LABEL[rule.kind] ?? rule.kind}</span>
                  </div>
                  <p className="security-rule-summary">{rule.summary}</p>
                </div>
                <button
                  type="button"
                  className="btn btn-secondary btn-xs"
                  onClick={() => void handleDelete(rule)}
                  disabled={busy}
                >
                  Remove
                </button>
              </li>
            ))}
          </ul>
        )}
      </section>
    </div>
  );
};
