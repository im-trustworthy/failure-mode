import React, { useCallback, useEffect, useState } from "react";
import { getSettings, updateSettings } from "../api";
import type { PublicIntegrationSettings, UpdateSettingsPayload } from "../types";

const PROVIDERS: { id: string; name: string; model: string; keyHint: string }[] = [
  { id: "anthropic", name: "Anthropic (Claude)", model: "the default Claude model", keyHint: "sk-ant-…" },
  { id: "openai", name: "OpenAI, or a compatible endpoint", model: "gpt-4o-mini", keyHint: "sk-…" },
  { id: "gemini", name: "Google Gemini", model: "gemini-2.5-flash", keyHint: "AIza…" },
];

function providerName(id: string | null | undefined): string {
  return PROVIDERS.find((p) => p.id === id)?.name.split(" (")[0].split(",")[0] ?? "a model";
}

interface SecondReviewPanelProps {
  /** Called after a save, so the rest of the dashboard reads the new state. */
  onChanged: () => void;
}

/**
 * The switch for a second review by a model of the owner's choosing. Off until someone
 * turns it on. The key is sent once and never shown again.
 */
export const SecondReviewPanel: React.FC<SecondReviewPanelProps> = ({ onChanged }) => {
  const [settings, setSettings] = useState<PublicIntegrationSettings | null>(null);
  const [open, setOpen] = useState(false);
  const [provider, setProvider] = useState("anthropic");
  const [apiKey, setApiKey] = useState("");
  const [model, setModel] = useState("");
  const [url, setUrl] = useState("");
  const [everyRun, setEveryRun] = useState(false);
  const [saving, setSaving] = useState(false);
  const [error, setError] = useState<string | null>(null);

  const take = useCallback((next: PublicIntegrationSettings) => {
    setSettings(next);
    setProvider(next.second_look_provider ?? "anthropic");
    setModel(next.second_look_model ?? "");
    setUrl(next.second_look_url ?? "");
    setEveryRun(Boolean(next.second_look_every_run));
    setApiKey("");
  }, []);

  useEffect(() => {
    let alive = true;
    getSettings()
      .then((next) => {
        if (alive) take(next);
      })
      .catch(() => {
        // A key that cannot read settings sees no panel.
      });
    return () => {
      alive = false;
    };
  }, [take]);

  if (!settings || settings.second_look_enabled === undefined) return null;

  const on = Boolean(settings.second_look_enabled);
  const locked = Boolean(settings.second_look_set_at_start);
  const hasKey = Boolean(settings.second_look_key_configured);
  const chosen = PROVIDERS.find((p) => p.id === provider) ?? PROVIDERS[0];
  const canSave = hasKey || apiKey.trim().length > 0 || (provider === "openai" && url.trim().length > 0);

  const save = async (payload: UpdateSettingsPayload, close: boolean) => {
    setSaving(true);
    setError(null);
    try {
      take(await updateSettings(payload));
      if (close) setOpen(false);
      onChanged();
    } catch (err) {
      setError(err instanceof Error ? err.message : "That could not be saved.");
    } finally {
      setSaving(false);
    }
  };

  const toggle = () => {
    if (locked || saving) return;
    if (on) {
      void save({ second_look_enabled: false }, true);
    } else if (hasKey) {
      void save({ second_look_enabled: true }, false);
    } else {
      setOpen(true);
    }
  };

  const summary = locked
    ? "Set when FailureMode was started. Change it there."
    : on
      ? `On. ${providerName(settings.second_look_provider)}${
          settings.second_look_model ? ` (${settings.second_look_model})` : ""
        } reads ${settings.second_look_every_run ? "every run" : "flagged runs"}.`
      : "Off. The built-in rules decide alone.";

  return (
    <div className="second-review-card" data-testid="second-review">
      <div className="second-review-row">
        <span className="second-review-title">Second review</span>
        <button
          type="button"
          role="switch"
          aria-checked={on}
          aria-label="Second review by a model"
          className={`switch ${on ? "on" : ""}`}
          disabled={locked || saving}
          onClick={toggle}
        >
          <span className="switch-knob" />
        </button>
      </div>
      <span className="second-review-meta">{summary}</span>
      {!locked && !open && (
        <button type="button" className="link-btn second-review-link" onClick={() => setOpen(true)}>
          {hasKey ? "Change model or key" : "Attach your model"}
        </button>
      )}

      {open && !locked && (
        <form
          className="second-review-form"
          onSubmit={(e) => {
            e.preventDefault();
            void save(
              {
                second_look_enabled: true,
                second_look_provider: provider,
                second_look_model: model,
                second_look_url: url,
                second_look_every_run: everyRun,
                ...(apiKey.trim() ? { second_look_api_key: apiKey.trim() } : {}),
              },
              true,
            );
          }}
        >
          <p className="second-review-note">
            A model you choose reads the runs the rules flag. It can move a Silent failure to Needs
            review. It never marks a run Verified. Runs are sent scrubbed, and you pay your provider
            for each one.
          </p>
          <label className="second-review-field">
            <span>Provider</span>
            <select className="select-input" value={provider} onChange={(e) => setProvider(e.target.value)}>
              {PROVIDERS.map((p) => (
                <option key={p.id} value={p.id}>
                  {p.name}
                </option>
              ))}
            </select>
          </label>
          <label className="second-review-field">
            <span>API key</span>
            <input
              className="text-input"
              type="password"
              autoComplete="off"
              value={apiKey}
              placeholder={hasKey ? "Saved. Type to replace it." : chosen.keyHint}
              onChange={(e) => setApiKey(e.target.value)}
            />
          </label>
          <label className="second-review-field">
            <span>What it reads</span>
            <select
              className="select-input"
              value={everyRun ? "every" : "flagged"}
              onChange={(e) => setEveryRun(e.target.value === "every")}
            >
              <option value="flagged">Flagged runs only</option>
              <option value="every">Every run (costs more)</option>
            </select>
          </label>
          <details className="second-review-more">
            <summary>Model and address</summary>
            <label className="second-review-field">
              <span>Model</span>
              <input
                className="text-input"
                value={model}
                placeholder={`Leave empty for ${chosen.model}`}
                onChange={(e) => setModel(e.target.value)}
              />
            </label>
            <label className="second-review-field">
              <span>Address</span>
              <input
                className="text-input"
                value={url}
                placeholder="Leave empty for the provider's own"
                onChange={(e) => setUrl(e.target.value)}
              />
            </label>
          </details>
          {error && (
            <p className="second-review-error" role="alert">
              {error}
            </p>
          )}
          <div className="second-review-actions">
            <button type="submit" className="btn btn-sm btn-primary" disabled={saving || !canSave}>
              {saving ? "Saving…" : "Save and turn on"}
            </button>
            <button type="button" className="btn btn-sm btn-secondary" onClick={() => setOpen(false)}>
              Cancel
            </button>
          </div>
        </form>
      )}
      {error && !open && (
        <p className="second-review-error" role="alert">
          {error}
        </p>
      )}
    </div>
  );
};
