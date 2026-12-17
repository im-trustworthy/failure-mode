import React, { useEffect, useRef, useState } from "react";
import {
  getStorageStats,
  sendTestAlert,
  testLinearSettings,
  testSlackSettings,
  updateSettings,
  type SlackBlockKitPayload,
} from "../api";
import type {
  CaptureState,
  LinearTeamSummary,
  NotificationOutcome,
  PublicIntegrationSettings,
  SlackTemplateConfig,
  StorageStatsResponse,
  SystemProblemsResponse,
} from "../types";
import type { ThemeMode } from "../theme";
import { channelFullName, formatProblemTime, testAlertHeadline } from "../utils/alerts";
import { countOf } from "../utils/format";
import type { Workspace } from "../utils/workspace";
import { RecordingSettings } from "./RecordingSettings";

interface SettingsViewProps {
  settings: PublicIntegrationSettings | null;
  theme: ThemeMode;
  onThemeChange: (theme: ThemeMode) => void;
  onSettingsUpdated: (next: PublicIntegrationSettings) => void;
  /** What FailureMode itself is failing to do right now, and what it recently recovered from. */
  systemProblems: SystemProblemsResponse | null;
  /** Goes up by one each time the banner link is pressed, to bring System status into view. */
  statusFocusKey: number;
  onSystemChanged: () => void;
  workspace: Workspace;
  /** The one department this key is limited to, null for a key that covers them all, and undefined until that is known. */
  departmentScope: string | null | undefined;
  /** Whether recording is paused, as last confirmed by the companion. Null on a hub. */
  capture: CaptureState | null;
  onPauseRecording: (minutes: number | null) => Promise<void>;
  onResumeRecording: () => Promise<void>;
  onNotify: (msg: string, tone?: "success" | "error" | "info") => void;
}

const DEFAULT_TEMPLATE: SlackTemplateConfig = {
  header_prefix: "",
  show_impact: true,
  show_next_step: true,
  show_action_buttons: true,
  custom_footer: "",
};

export const SettingsView: React.FC<SettingsViewProps> = ({
  settings,
  theme,
  onThemeChange,
  onSettingsUpdated,
  systemProblems,
  statusFocusKey,
  onSystemChanged,
  workspace,
  departmentScope,
  capture,
  onPauseRecording,
  onResumeRecording,
  onNotify,
}) => {
  const [slackOperatorUrl, setSlackOperatorUrl] = useState("");
  const [slackEngUrl, setSlackEngUrl] = useState("");
  const [slackCombinedUrl, setSlackCombinedUrl] = useState("");
  const [slackSigningSecret, setSlackSigningSecret] = useState("");
  const [dashboardUrl, setDashboardUrl] = useState(settings?.dashboard_url ?? "");
  const [template, setTemplate] = useState<SlackTemplateConfig>(
    settings?.slack_template ?? DEFAULT_TEMPLATE,
  );

  const [linearApiKey, setLinearApiKey] = useState("");
  const [linearTeamId, setLinearTeamId] = useState(settings?.linear_team_id ?? "");
  const [linearProjectId, setLinearProjectId] = useState(settings?.linear_project_id ?? "");
  const [linearAutoCreate, setLinearAutoCreate] = useState(
    settings?.linear_auto_create ?? false,
  );
  const [linearTeams, setLinearTeams] = useState<LinearTeamSummary[]>([]);
  const [linearViewer, setLinearViewer] = useState<string | null>(null);

  const [desktopNotifs, setDesktopNotifs] = useState(
    settings?.desktop_notifications_enabled ?? false,
  );

  const [clickOpensRun, setClickOpensRun] = useState(
    settings?.notification_click_opens_run ?? false,
  );

  const [slackPreview, setSlackPreview] = useState<SlackBlockKitPayload | null>(null);
  const [storage, setStorage] = useState<StorageStatsResponse | null>(null);
  const [saving, setSaving] = useState(false);
  const [testingSlack, setTestingSlack] = useState(false);
  const [testingLinear, setTestingLinear] = useState(false);
  const [testAlertResult, setTestAlertResult] = useState<NotificationOutcome | null>(null);
  const [testAlertError, setTestAlertError] = useState<string | null>(null);
  const statusRef = useRef<HTMLElement | null>(null);

  useEffect(() => {
    if (statusFocusKey > 0) {
      statusRef.current?.scrollIntoView({ block: "start" });
    }
  }, [statusFocusKey]);

  useEffect(() => {
    if (!settings) return;
    setTemplate(settings.slack_template);
    setDashboardUrl(settings.dashboard_url ?? "");
    setLinearTeamId(settings.linear_team_id ?? "");
    setLinearProjectId(settings.linear_project_id ?? "");
    setLinearAutoCreate(settings.linear_auto_create);
    setDesktopNotifs(settings.desktop_notifications_enabled);
    setClickOpensRun(settings.notification_click_opens_run ?? false);
  }, [settings]);

  // The database figures cover every department, so the server refuses them to a key that
  // is limited to one. Such a key does not ask, and the panel says why instead. Until the
  // key's department is known, nothing is asked.
  useEffect(() => {
    if (departmentScope === undefined) return;
    if (departmentScope) {
      setStorage(null);
      return;
    }
    getStorageStats()
      .then(setStorage)
      .catch(() => setStorage(null));
  }, [departmentScope]);

  const handleSaveSlack = async (e: React.FormEvent) => {
    e.preventDefault();
    setSaving(true);
    try {
      const updated = await updateSettings({
        slack_operator_webhook_url: slackOperatorUrl || undefined,
        slack_engineering_webhook_url: slackEngUrl || undefined,
        slack_webhook_url: slackCombinedUrl || undefined,
        slack_signing_secret: slackSigningSecret || undefined,
        dashboard_url: dashboardUrl,
        slack_template: template,
      });
      onSettingsUpdated(updated);
      setSlackOperatorUrl("");
      setSlackEngUrl("");
      setSlackCombinedUrl("");
      setSlackSigningSecret("");
      onNotify("Slack settings & message template saved.", "success");
    } catch (err) {
      onNotify(err instanceof Error ? err.message : "Failed to save Slack settings.", "error");
    } finally {
      setSaving(false);
    }
  };

  const handlePreviewSlack = async () => {
    setTestingSlack(true);
    try {
      const res = await testSlackSettings("operator", true);
      setSlackPreview(res.payload);
      onNotify("Generated live Slack card preview with your custom template.", "info");
    } catch (err) {
      onNotify(err instanceof Error ? err.message : "Slack preview failed.", "error");
    } finally {
      setTestingSlack(false);
    }
  };

  // Sends a test to every saved channel and keeps the answer on the page, channel by channel.
  const handleSendTestAlert = async () => {
    setTestingSlack(true);
    setTestAlertError(null);
    try {
      setTestAlertResult(await sendTestAlert());
    } catch (err) {
      setTestAlertResult(null);
      setTestAlertError(
        err instanceof Error ? err.message : "The test alert could not be sent.",
      );
    } finally {
      setTestingSlack(false);
      onSystemChanged();
    }
  };

  const activeProblems = systemProblems?.active ?? [];
  const resolvedProblems = systemProblems?.recently_resolved ?? [];

  const handleTestLinear = async () => {
    setTestingLinear(true);
    try {
      const res = await testLinearSettings(linearApiKey || undefined);
      setLinearViewer(res.viewer_name);
      setLinearTeams(res.teams);
      if (!linearTeamId && res.teams.length > 0) {
        setLinearTeamId(res.teams[0].id);
      }
      onNotify(
        `Connected to Linear as ${res.viewer_name} (${countOf(res.teams.length, "team")} loaded).`,
        "success",
      );
    } catch (err) {
      onNotify(err instanceof Error ? err.message : "Linear connection failed.", "error");
    } finally {
      setTestingLinear(false);
    }
  };

  const handleSaveLinear = async (e: React.FormEvent) => {
    e.preventDefault();
    setSaving(true);
    try {
      const updated = await updateSettings({
        linear_api_key: linearApiKey || undefined,
        linear_team_id: linearTeamId,
        linear_project_id: linearProjectId,
        linear_auto_create: linearAutoCreate,
      });
      onSettingsUpdated(updated);
      setLinearApiKey("");
      onNotify("Linear integration settings saved.", "success");
    } catch (err) {
      onNotify(err instanceof Error ? err.message : "Failed to save Linear settings.", "error");
    } finally {
      setSaving(false);
    }
  };

  const handleToggleDesktopNotifs = async (next: boolean) => {
    if (next && typeof Notification !== "undefined" && Notification.permission === "default") {
      try {
        await Notification.requestPermission();
      } catch {
        // Proceed with preference save even if browser blocks prompt.
      }
    }
    setDesktopNotifs(next);
    try {
      const updated = await updateSettings({ desktop_notifications_enabled: next });
      onSettingsUpdated(updated);
      onNotify(
        next
          ? "Quiet desktop alerts enabled (fires only on new Silent Failures)."
          : "Quiet desktop alerts disabled (off by default).",
        "info",
      );
    } catch (err) {
      onNotify(err instanceof Error ? err.message : "Failed to update notification setting.", "error");
    }
  };

  const handleToggleClickOpensRun = async (next: boolean) => {
    setClickOpensRun(next);
    try {
      const updated = await updateSettings({ notification_click_opens_run: next });
      onSettingsUpdated(updated);
      onNotify(
        next
          ? "Clicking a notification now opens its run."
          : "Clicking a notification no longer opens its run.",
        "info",
      );
    } catch (err) {
      setClickOpensRun(!next);
      onNotify(err instanceof Error ? err.message : "Failed to update notification setting.", "error");
    }
  };

  const supabaseCmd =
    'FAILUREMODE_DB="postgresql://postgres.<ref>:<password>@aws-0-<region>.pooler.supabase.com:6543/postgres?sslmode=require" failuremode server --port 4319';

  return (
    <div className="workspace-page">
      <div className="page-header-row">
        <div>
          <h1 className="page-title">Settings &amp; Integrations</h1>
          <p className="page-subtitle">
            Connect Slack and Linear, customize alert formatting, and inspect the database.
            {workspace !== "personal" && " Who can open Operator or Engineering is set in Access."}
          </p>
        </div>
      </div>

      <section
        className="panel-card system-status-card"
        id="system-status"
        ref={statusRef}
        data-testid="system-status"
      >
        <div className="section-title-row">
          <h2>System status</h2>
          <span className="status-tag">
            {activeProblems.length === 0
              ? "Working"
              : activeProblems.length === 1
                ? "1 problem"
                : `${activeProblems.length} problems`}
          </span>
        </div>
        <p className="muted">
          Problems with FailureMode itself, such as alerts that did not arrive or runs that
          could not be saved. A problem clears by itself the next time the same thing works.
        </p>

        {activeProblems.length === 0 ? (
          <p className="system-status-ok">FailureMode reports no problems of its own.</p>
        ) : (
          <ul className="system-status-list">
            {activeProblems.map((problem) => (
              <li key={problem.code} className="system-status-item">
                <strong>{problem.message}</strong>
                <span className="system-status-meta">
                  {problem.count === 1 ? "Happened once" : `Happened ${problem.count} times`} since{" "}
                  {formatProblemTime(problem.first_seen)}. Last time:{" "}
                  {formatProblemTime(problem.last_seen)}.
                </span>
                {problem.detail && (
                  <span className="system-status-meta">
                    {problem.detail.startsWith("Most recent") ? "" : "Last error: "}
                    {problem.detail}
                  </span>
                )}
                <span className="system-status-step">What to do: {problem.next_step}</span>
              </li>
            ))}
          </ul>
        )}

        {resolvedProblems.length > 0 && (
          <>
            <h3 className="system-status-subtitle">Resolved in the last 24 hours</h3>
            <ul className="system-status-list">
              {resolvedProblems.map((problem) => (
                <li
                  key={`${problem.code}-${problem.resolved_at ?? ""}`}
                  className="system-status-item system-status-resolved"
                >
                  <strong>{problem.message}</strong>
                  <span className="system-status-meta">
                    Resolved {problem.resolved_at ? formatProblemTime(problem.resolved_at) : ""}.{" "}
                    {problem.count === 1 ? "Happened once" : `Happened ${problem.count} times`}{" "}
                    between {formatProblemTime(problem.first_seen)} and{" "}
                    {formatProblemTime(problem.last_seen)}.
                  </span>
                </li>
              ))}
            </ul>
          </>
        )}

        <p className="muted system-status-note">
          This list starts empty when FailureMode restarts. Runs still waiting to reach the hub
          are listed again after a restart.
        </p>
      </section>

      {workspace !== "hub" && (
        <RecordingSettings
          capture={capture}
          onPause={onPauseRecording}
          onResume={onResumeRecording}
          onNotify={onNotify}
        />
      )}

      <section className="panel-card appearance-card">
        <div className="section-title-row">
          <h2>Appearance</h2>
          <span className="status-tag">{theme === "dark" ? "Dark" : "Light"}</span>
        </div>
        <p className="muted">
          Black and white only. Light is the default and is saved in this browser.
        </p>
        <div className="theme-switch" role="radiogroup" aria-label="Color theme">
          <button
            type="button"
            role="radio"
            aria-checked={theme === "light"}
            className={`theme-option ${theme === "light" ? "active" : ""}`}
            onClick={() => onThemeChange("light")}
          >
            <span className="theme-option-title">Light</span>
            <span className="theme-option-sub">White background, black text</span>
          </button>
          <button
            type="button"
            role="radio"
            aria-checked={theme === "dark"}
            className={`theme-option ${theme === "dark" ? "active" : ""}`}
            onClick={() => onThemeChange("dark")}
          >
            <span className="theme-option-title">Dark</span>
            <span className="theme-option-sub">Black background, white text</span>
          </button>
        </div>
      </section>

      <div className="settings-grid">
        {/* 1. Slack Integration & Message Customizer */}
        <form className="panel-card" onSubmit={(e) => void handleSaveSlack(e)}>
          <div className="section-title-row">
            <h2>Slack Alerts &amp; Message Customizer</h2>
            <span className="status-tag">
              {settings?.slack_operator_webhook_configured ||
              settings?.slack_engineering_webhook_configured ||
              settings?.slack_webhook_configured
                ? "Connected"
                : "Not Configured"}
            </span>
          </div>
          <p className="muted">
            Secrets are write-only — once saved, webhook URLs and signing secrets are never echoed
            back to the browser.
          </p>

          <div className="form-field">
            <label htmlFor="slack-operator-webhook">
              Operator Channel Webhook URL{" "}
              {settings?.slack_operator_webhook_configured && (
                <span className="configured-chip">Saved</span>
              )}
            </label>
            <input
              id="slack-operator-webhook"
              type="password"
              placeholder="https://hooks.slack.com/services/..."
              value={slackOperatorUrl}
              onChange={(e) => setSlackOperatorUrl(e.target.value)}
            />
          </div>

          <div className="form-field">
            <label htmlFor="slack-engineering-webhook">
              Engineering Channel Webhook URL{" "}
              {settings?.slack_engineering_webhook_configured && (
                <span className="configured-chip">Saved</span>
              )}
            </label>
            <input
              id="slack-engineering-webhook"
              type="password"
              placeholder="https://hooks.slack.com/services/..."
              value={slackEngUrl}
              onChange={(e) => setSlackEngUrl(e.target.value)}
            />
          </div>

          <div className="form-field">
            <label htmlFor="slack-combined-webhook">
              Combined Fallback Webhook URL (optional){" "}
              {settings?.slack_webhook_configured && <span className="configured-chip">Saved</span>}
            </label>
            <input
              id="slack-combined-webhook"
              type="password"
              placeholder="https://hooks.slack.com/services/..."
              value={slackCombinedUrl}
              onChange={(e) => setSlackCombinedUrl(e.target.value)}
            />
          </div>

          <div className="form-field">
            <label htmlFor="slack-signing-secret">
              Slack Signing Secret (for interactive buttons){" "}
              {settings?.slack_signing_secret_configured && (
                <span className="configured-chip">Saved</span>
              )}
            </label>
            <input
              id="slack-signing-secret"
              type="password"
              placeholder="Slack App Signing Secret"
              value={slackSigningSecret}
              onChange={(e) => setSlackSigningSecret(e.target.value)}
            />
          </div>

          <div className="form-field">
            <label htmlFor="slack-dashboard-url">Dashboard Base URL (links inside Slack cards)</label>
            <input
              id="slack-dashboard-url"
              type="text"
              placeholder="https://failuremode.internal"
              value={dashboardUrl}
              onChange={(e) => setDashboardUrl(e.target.value)}
            />
          </div>

          <hr className="section-divider" />
          <h3>Customize Slack Messages</h3>

          <div className="form-field">
            <label htmlFor="slack-header-prefix">Custom Header Prefix</label>
            <input
              id="slack-header-prefix"
              type="text"
              placeholder="e.g. [Prod Fleet] or [Sales Ops]"
              value={template.header_prefix}
              onChange={(e) => setTemplate({ ...template, header_prefix: e.target.value })}
            />
          </div>

          <div className="checkbox-stack">
            <label className="checkbox-row">
              <input
                type="checkbox"
                checked={template.show_impact}
                onChange={(e) => setTemplate({ ...template, show_impact: e.target.checked })}
              />
              <span>Include Business Impact section in Operator cards</span>
            </label>
            <label className="checkbox-row">
              <input
                type="checkbox"
                checked={template.show_next_step}
                onChange={(e) => setTemplate({ ...template, show_next_step: e.target.checked })}
              />
              <span>Include Next Step guidance in Operator cards</span>
            </label>
            <label className="checkbox-row">
              <input
                type="checkbox"
                checked={template.show_action_buttons}
                onChange={(e) =>
                  setTemplate({ ...template, show_action_buttons: e.target.checked })
                }
              />
              <span>Include interactive feedback buttons (Confirm / Expected / Escalate)</span>
            </label>
          </div>

          <div className="form-field">
            <label htmlFor="slack-footer-note">Custom Footer Note (optional)</label>
            <input
              id="slack-footer-note"
              type="text"
              placeholder="e.g. Escalations routed to #agent-reliability"
              value={template.custom_footer}
              onChange={(e) => setTemplate({ ...template, custom_footer: e.target.value })}
            />
          </div>

          <div className="button-row">
            <button type="submit" className="btn btn-primary btn-sm" disabled={saving}>
              {saving ? "Saving…" : "Save Slack Settings"}
            </button>
            <button
              type="button"
              className="btn btn-secondary btn-sm"
              disabled={testingSlack}
              onClick={() => void handlePreviewSlack()}
            >
              Preview Card
            </button>
            <button
              type="button"
              className="btn btn-secondary btn-sm"
              disabled={testingSlack}
              onClick={() => void handleSendTestAlert()}
            >
              {testingSlack ? "Sending…" : "Send Test Alert"}
            </button>
          </div>
          <p className="muted test-alert-hint">
            Send Test Alert sends a short test message to every saved alert channel and shows
            what each one answered. Save new webhooks first.
          </p>

          {testAlertError && (
            <div className="test-alert-result test-alert-warn" role="status">
              <strong>The test alert could not be sent.</strong>
              <span>{testAlertError}</span>
            </div>
          )}

          {testAlertResult && (
            <div
              className={`test-alert-result ${
                testAlertResult.summary === "delivered" ? "test-alert-ok" : "test-alert-warn"
              }`}
              role="status"
              data-testid="test-alert-result"
            >
              <strong>{testAlertHeadline(testAlertResult)}</strong>
              {testAlertResult.channels.length > 0 && (
                <ul>
                  {testAlertResult.channels.map((channel) => (
                    <li key={channel.channel}>
                      {channelFullName(channel.channel)}:{" "}
                      {channel.delivered ? "delivered" : "failed"} ({channel.detail})
                    </li>
                  ))}
                </ul>
              )}
            </div>
          )}

          {slackPreview && (
            <div className="slack-preview-box">
              <div className="muted" style={{ marginBottom: "0.4rem" }}>
                Live Block Kit Preview (with your template applied)
              </div>
              <pre className="code-pre">{JSON.stringify(slackPreview, null, 2)}</pre>
            </div>
          )}
        </form>

        <div className="settings-right-col">
          {/* 2. Linear Integration */}
          <form className="panel-card" onSubmit={(e) => void handleSaveLinear(e)}>
            <div className="section-title-row">
              <h2>Linear Integration</h2>
              <span className="status-tag">
                {settings?.linear_api_key_configured ? "Connected" : "Not Configured"}
              </span>
            </div>
            <p className="muted">
              Create deduplicated, redacted Linear issues in one click from Issues &amp; Triage — or
              auto-open tickets on new silent failures.
            </p>

            <div className="form-field">
              <label htmlFor="linear-api-key">
                Linear Personal / Workspace API Key{" "}
                {settings?.linear_api_key_configured && (
                  <span className="configured-chip">Saved</span>
                )}
              </label>
              <input
              id="linear-api-key"
                type="password"
                placeholder="lin_api_..."
                value={linearApiKey}
                onChange={(e) => setLinearApiKey(e.target.value)}
              />
            </div>

            <div className="button-row" style={{ marginBottom: "0.75rem" }}>
              <button
                type="button"
                className="btn btn-secondary btn-sm"
                disabled={testingLinear}
                onClick={() => void handleTestLinear()}
              >
                {testingLinear ? "Testing…" : "Test Connection & Load Teams"}
              </button>
              {linearViewer && <span className="configured-chip">Verified: {linearViewer}</span>}
            </div>

            <div className="form-field">
              <label htmlFor="linear-team">Default Linear Team</label>
              {linearTeams.length > 0 ? (
                <select
                  id="linear-team"
                  value={linearTeamId}
                  onChange={(e) => setLinearTeamId(e.target.value)}
                >
                  <option value="">Select a Linear team…</option>
                  {linearTeams.map((t) => (
                    <option key={t.id} value={t.id}>
                      [{t.key}] {t.name}
                    </option>
                  ))}
                </select>
              ) : (
                <input
                  id="linear-team"
                  type="text"
                  placeholder="Linear Team UUID (click Test Connection to auto-load)"
                  value={linearTeamId}
                  onChange={(e) => setLinearTeamId(e.target.value)}
                />
              )}
            </div>

            <div className="form-field">
              <label htmlFor="linear-project-id">Optional Project ID</label>
              <input
              id="linear-project-id"
                type="text"
                placeholder="Linear Project UUID (optional)"
                value={linearProjectId}
                onChange={(e) => setLinearProjectId(e.target.value)}
              />
            </div>

            <label className="checkbox-row" style={{ marginBottom: "0.85rem" }}>
              <input
                type="checkbox"
                checked={linearAutoCreate}
                onChange={(e) => setLinearAutoCreate(e.target.checked)}
              />
              <span>Automatically create Linear issues for new/regressed Silent Failures</span>
            </label>

            <button type="submit" className="btn btn-primary btn-sm" disabled={saving}>
              Save Linear Settings
            </button>
          </form>

          {/* 3. Quiet Desktop Notifications (Off by default) */}
          <div className="panel-card">
            <div className="section-title-row">
              <h2>Quiet Desktop Notifications</h2>
              <span className="status-tag">{desktopNotifs ? "Enabled" : "Off (Default)"}</span>
            </div>
            <p className="muted">
              Disabled by default so FailureMode stays completely invisible. When enabled, fires a
              single desktop notification only on new <strong>Silent Failures</strong> (never on
              healthy runs).
            </p>
            <label className="checkbox-row">
              <input
                type="checkbox"
                checked={desktopNotifs}
                onChange={(e) => void handleToggleDesktopNotifs(e.target.checked)}
              />
              <span>Enable quiet desktop notifications for Silent Failures</span>
            </label>
            <label className="checkbox-row">
              <input
                type="checkbox"
                checked={clickOpensRun}
                disabled={!desktopNotifs}
                onChange={(e) => void handleToggleClickOpensRun(e.target.checked)}
              />
              <span>Open the run when I click a notification</span>
            </label>
            <p className="muted">
              Off by default. When on, clicking a notification brings this page to the front
              and shows that run. This page must still be open in your browser.
            </p>
          </div>

          {/* 4. Database & Supabase PostgreSQL Connection */}
          <div className="panel-card" data-testid="database-panel">
            <div className="section-title-row">
              <h2>Database &amp; Supabase / PostgreSQL</h2>
              {storage && (
                <span className="status-tag">
                  {storage.storage.journal_mode === "postgresql" ? "PostgreSQL" : "SQLite WAL"}
                </span>
              )}
            </div>
            {departmentScope && (
              <p className="muted" data-testid="database-scoped-note">
                The database figures cover every department, and your key is limited to{" "}
                <strong>{departmentScope}</strong>, so they are not shown here. A key without a
                department can see them.
              </p>
            )}
            {storage && (
              <div className="triage-meta-grid" style={{ marginBottom: "0.85rem" }}>
                <div>
                  <span className="meta-label">Backend</span>
                  <strong>{storage.storage.journal_mode}</strong>
                </div>
                <div>
                  <span className="meta-label">Database Size</span>
                  <strong>{(storage.storage.db_size_bytes / (1024 * 1024)).toFixed(2)} MB</strong>
                </div>
                <div>
                  <span className="meta-label">Stored Runs</span>
                  <strong>{storage.storage.run_count}</strong>
                </div>
                <div>
                  <span className="meta-label">Audit Events</span>
                  <strong>{storage.storage.audit_event_count}</strong>
                </div>
              </div>
            )}
            <p className="muted">
              Switch your Central Hub to Supabase or any PostgreSQL database with one environment
              variable (schema + RLS auto-applied on startup; PgBouncer port <code>6543</code>{" "}
              supported out of the box):
            </p>
            <pre className="code-pre">{supabaseCmd}</pre>
            <button
              type="button"
              className="btn btn-xs btn-secondary"
              onClick={() => {
                void navigator.clipboard.writeText(supabaseCmd);
                onNotify("Copied Supabase connection command.", "info");
              }}
            >
              Copy Supabase Command
            </button>
          </div>
        </div>
      </div>
    </div>
  );
};
