import React from "react";
import type { ThemeMode } from "../theme";
import type { HealthResponse } from "../types";
import { BrandLockup } from "./BrandLockup";
import { KeyIcon, PanelLeftIcon, RefreshIcon, SearchIcon, SyncIcon } from "./Icons";
import { secondReviewLabel } from "../utils/coverage";
import { SecondReviewPanel } from "./SecondReviewPanel";

export type AudienceMode = "operator" | "engineering";

export type NavSection =
  | "operator"
  | "issues"
  | "engineering"
  | "contracts"
  | "audit"
  | "settings"
  | "access"
  | "redaction"
  | "guides";

interface SidebarProps {
  collapsed: boolean;
  personal: boolean;
  audience: AudienceMode;
  onAudienceChange: (audience: AudienceMode) => void;
  canSwitchAudience: boolean;
  canAdmin: boolean;
  departmentId: string | null;
  theme: ThemeMode;
  onThemeChange: (theme: ThemeMode) => void;
  activeSection: NavSection;
  onSelectSection: (section: NavSection) => void;
  openIssueCount: number;
  silentFailureCount: number;
  health: HealthResponse | null;
  healthError: string | null;
  hasApiKey: boolean;
  /** A hub that needs a key and has none accepted yet. */
  signedOut?: boolean;
  isSyncing: boolean;
  isRefreshing: boolean;
  onSyncNow: () => void;
  onOpenApiKey: () => void;
  onRefresh: () => void;
  onToggle: () => void;
  onOpenSearch: () => void;
  /** How the search shortcut is written on this computer, such as "⌘K" or "Ctrl K". */
  searchShortcut: string;
}

export const Sidebar: React.FC<SidebarProps> = ({
  collapsed,
  personal,
  audience,
  onAudienceChange,
  canSwitchAudience,
  canAdmin,
  departmentId,
  theme,
  onThemeChange,
  activeSection,
  onSelectSection,
  openIssueCount,
  silentFailureCount,
  health,
  healthError,
  hasApiKey,
  signedOut = false,
  isSyncing,
  isRefreshing,
  onSyncNow,
  onOpenApiKey,
  onRefresh,
  onToggle,
  onOpenSearch,
  searchShortcut,
}) => {
  const modeLabel =
    health?.mode === "server"
      ? "VPC Hub"
      : health?.mode === "local"
        ? "Local Companion"
        : healthError
          ? "Disconnected"
          : "Connecting…";
  const isHealthy = health?.status === "ok" && !healthError;
  const statusLabel = signedOut
    ? "Signed out"
    : personal
    ? isHealthy
      ? "Private, on this computer"
      : healthError
        ? "Offline"
        : "Connecting…"
    : audience === "operator"
      ? isHealthy
        ? "Connected"
        : healthError
          ? "Offline"
          : "Connecting…"
      : modeLabel;

  return (
    <aside
      id="primary-sidebar"
      className="left-sidebar"
      aria-label="Primary navigation"
      aria-hidden={collapsed}
      inert={collapsed ? true : undefined}
    >
      <div className="sidebar-toolbar">
        <div className="sidebar-brand">
          <BrandLockup />
          {health?.version && <span className="brand-subtitle">v{health.version}</span>}
        </div>
        <button
          type="button"
          className="sidebar-toggle"
          aria-controls="primary-sidebar"
          aria-expanded={!collapsed}
          aria-label={collapsed ? "Show sidebar" : "Hide sidebar"}
          onClick={onToggle}
        >
          <PanelLeftIcon size={16} />
        </button>
      </div>
      <div className="sidebar-body" inert={collapsed ? true : undefined}>

      <div
        className={`sidebar-status-card ${isHealthy ? "mode-online" : "mode-offline"}`}
        title={
          health
            ? `Mode: ${health.mode} • ${secondReviewLabel(health.critic_provider, health.critic_model)}`
            : healthError ?? "Checking daemon health"
        }
      >
        <div className="sidebar-status-row">
          <span className={`health-dot ${isHealthy ? "online" : "offline"}`} />
          <span className="mode-pill-label">{statusLabel}</span>
        </div>
        {personal && isHealthy && (
          <span className="sidebar-critic-meta">
            Runs are stored on this machine.{" "}
            <button type="button" className="link-btn" onClick={() => onSelectSection("guides")}>
              Working with a team?
            </button>
          </span>
        )}
        {!personal && audience === "engineering" && health?.critic_provider && (
          <span className="sidebar-critic-meta">
            {secondReviewLabel(health.critic_provider, health.critic_model)}
          </span>
        )}
        {departmentId && <span className="sidebar-critic-meta">Department: {departmentId}</span>}
      </div>

      {isHealthy && !signedOut && (personal || (canAdmin && audience === "engineering")) && (
        <SecondReviewPanel onChanged={onRefresh} />
      )}

      {canSwitchAudience && !personal && (
        <div className="audience-switch" role="radiogroup" aria-label="Workspace">
          <button
            type="button"
            role="radio"
            aria-checked={audience === "operator"}
            className={audience === "operator" ? "active" : ""}
            onClick={() => onAudienceChange("operator")}
          >
            Operator
          </button>
          <button
            type="button"
            role="radio"
            aria-checked={audience === "engineering"}
            className={audience === "engineering" ? "active" : ""}
            onClick={() => onAudienceChange("engineering")}
          >
            Engineering
          </button>
        </div>
      )}

      <button
        type="button"
        className="sidebar-search"
        aria-haspopup="dialog"
        aria-keyshortcuts="Meta+K Control+K"
        title="Search runs and issues, jump to a page, or run a command"
        onClick={onOpenSearch}
      >
        <SearchIcon size={14} />
        <span className="sidebar-search-label">Search</span>
        <kbd className="sidebar-search-kbd">{searchShortcut}</kbd>
      </button>

      <nav className="sidebar-nav">
        {personal ? (
          <>
            <div className="sidebar-group">
              <div className="sidebar-group-label">Today</div>
              <button
                type="button"
                className={`sidebar-link ${activeSection === "operator" ? "active" : ""}`}
                onClick={() => onSelectSection("operator")}
              >
                <span>Run health</span>
                {silentFailureCount > 0 && (
                  <span className="sidebar-badge">{silentFailureCount}</span>
                )}
              </button>
              <button
                type="button"
                className={`sidebar-link ${activeSection === "issues" ? "active" : ""}`}
                onClick={() => onSelectSection("issues")}
              >
                <span>Inbox</span>
                {openIssueCount > 0 && <span className="sidebar-badge">{openIssueCount}</span>}
              </button>
              <button
                type="button"
                className={`sidebar-link ${activeSection === "engineering" ? "active" : ""}`}
                onClick={() => onSelectSection("engineering")}
              >
                <span>Run details</span>
              </button>
            </div>
            <div className="sidebar-group">
              <div className="sidebar-group-label">Setup</div>
              <button
                type="button"
                className={`sidebar-link ${activeSection === "guides" ? "active" : ""}`}
                onClick={() => onSelectSection("guides")}
              >
                <span>Setup guides</span>
              </button>
              <button
                type="button"
                className={`sidebar-link ${activeSection === "contracts" ? "active" : ""}`}
                onClick={() => onSelectSection("contracts")}
              >
                <span>Agents</span>
              </button>
              <button
                type="button"
                className={`sidebar-link ${activeSection === "redaction" ? "active" : ""}`}
                onClick={() => onSelectSection("redaction")}
              >
                <span>Redaction</span>
              </button>
              <button
                type="button"
                className={`sidebar-link ${activeSection === "settings" ? "active" : ""}`}
                onClick={() => onSelectSection("settings")}
              >
                <span>Settings</span>
              </button>
            </div>
          </>
        ) : audience === "operator" ? (
          <div className="sidebar-group">
            <div className="sidebar-group-label">Today</div>
            <button
              type="button"
              className={`sidebar-link ${activeSection === "operator" ? "active" : ""}`}
              onClick={() => onSelectSection("operator")}
            >
              <span>Run health</span>
              {silentFailureCount > 0 && (
                <span className="sidebar-badge">{silentFailureCount}</span>
              )}
            </button>
            <div className="sidebar-group-label">Learn</div>
            <button
              type="button"
              className={`sidebar-link ${activeSection === "guides" ? "active" : ""}`}
              onClick={() => onSelectSection("guides")}
            >
              <span>Setup guides</span>
            </button>
          </div>
        ) : (
          <>
            <div className="sidebar-group">
              <div className="sidebar-group-label">Work</div>
              <button
                type="button"
                className={`sidebar-link ${activeSection === "issues" ? "active" : ""}`}
                onClick={() => onSelectSection("issues")}
              >
                <span>Inbox</span>
                {openIssueCount > 0 && <span className="sidebar-badge">{openIssueCount}</span>}
              </button>
              <button
                type="button"
                className={`sidebar-link ${activeSection === "engineering" ? "active" : ""}`}
                onClick={() => onSelectSection("engineering")}
              >
                <span>Runs</span>
              </button>
            </div>
            <div className="sidebar-group">
              <div className="sidebar-group-label">Fleet</div>
              <button
                type="button"
                className={`sidebar-link ${activeSection === "contracts" ? "active" : ""}`}
                onClick={() => onSelectSection("contracts")}
              >
                <span>Fleet</span>
              </button>
              <button
                type="button"
                className={`sidebar-link ${activeSection === "audit" ? "active" : ""}`}
                onClick={() => onSelectSection("audit")}
              >
                <span>Audit</span>
              </button>
            </div>
            <div className="sidebar-group">
              <div className="sidebar-group-label">Admin</div>
              {canAdmin && (
                <button
                  type="button"
                  className={`sidebar-link ${activeSection === "access" ? "active" : ""}`}
                  onClick={() => onSelectSection("access")}
                >
                  <span>Access</span>
                </button>
              )}
              {canAdmin && (
                <button
                  type="button"
                  className={`sidebar-link ${activeSection === "redaction" ? "active" : ""}`}
                  onClick={() => onSelectSection("redaction")}
                >
                  <span>Redaction</span>
                </button>
              )}
              <button
                type="button"
                className={`sidebar-link ${activeSection === "settings" ? "active" : ""}`}
                onClick={() => onSelectSection("settings")}
              >
                <span>Settings</span>
              </button>
            </div>
            <div className="sidebar-group">
              <div className="sidebar-group-label">Learn</div>
              <button
                type="button"
                className={`sidebar-link ${activeSection === "guides" ? "active" : ""}`}
                onClick={() => onSelectSection("guides")}
              >
                <span>Setup guides</span>
              </button>
            </div>
          </>
        )}
      </nav>

      <div className="sidebar-footer">
        <div className="audience-switch" role="radiogroup" aria-label="Appearance">
          <button
            type="button"
            role="radio"
            aria-checked={theme === "light"}
            className={theme === "light" ? "active" : ""}
            onClick={() => onThemeChange("light")}
          >
            Light
          </button>
          <button
            type="button"
            role="radio"
            aria-checked={theme === "dark"}
            className={theme === "dark" ? "active" : ""}
            onClick={() => onThemeChange("dark")}
          >
            Dark
          </button>
        </div>
        {audience === "engineering" && health?.sync_enabled && (
          <button
            type="button"
            className="btn btn-secondary btn-sm sidebar-action-btn"
            onClick={onSyncNow}
            disabled={isSyncing}
          >
            <SyncIcon size={14} className={isSyncing ? "spin" : ""} />
            <span>{isSyncing ? "Syncing…" : "Sync to Hub"}</span>
          </button>
        )}
        {health?.mode === "local" && health.hub_address && (
          <a
            className="btn btn-secondary btn-sm sidebar-action-btn"
            href={health.hub_address}
            target="_blank"
            rel="noreferrer"
            title="Opens your team's hub in a new tab. This tab stays on this computer's dashboard."
          >
            <span>Open team hub</span>
          </a>
        )}
        {!personal && (
        <button
          type="button"
          className={`btn btn-sm sidebar-action-btn ${
            health?.auth_required && !hasApiKey
              ? "btn-warning"
              : hasApiKey
                ? "btn-accent-subtle"
                : "btn-secondary"
          }`}
          onClick={onOpenApiKey}
        >
          <KeyIcon size={14} />
          <span>{hasApiKey ? "API Key Active" : "API Key"}</span>
        </button>
        )}
        <button
          type="button"
          className="btn btn-secondary btn-sm sidebar-action-btn"
          onClick={onRefresh}
          disabled={isRefreshing}
        >
          <RefreshIcon size={14} className={isRefreshing ? "spin" : ""} />
          <span>{isRefreshing ? "Refreshing…" : "Refresh Data"}</span>
        </button>
      </div>
      </div>
    </aside>
  );
};
