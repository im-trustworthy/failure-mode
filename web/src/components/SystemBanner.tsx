import React from "react";
import type { SystemProblem } from "../types";
import { problemBannerText } from "../utils/alerts";
import { AlertTriangleIcon, PauseIcon } from "./Icons";

/**
 * One line at the top of every page about FailureMode itself. A notice is anything the
 * person should know before trusting what the page shows. Other states, such as paused
 * capture, are passed in as extra notices and shown the same way.
 */
export interface SystemNotice {
  id: string;
  text: string;
  /** A way to end the state the notice describes, such as Resume for paused recording. */
  action?: {
    label: string;
    busyLabel: string;
    busy: boolean;
    onClick: () => void;
  };
  /** Why the last press of the action did not work. Shown beside the button. */
  error?: string | null;
}

interface SystemBannerProps {
  problems: SystemProblem[];
  notices?: SystemNotice[];
  /** Opens the System status list in Settings. Left out when this person cannot open Settings. */
  onOpenStatus?: () => void;
}

export const SystemBanner: React.FC<SystemBannerProps> = ({ problems, notices, onOpenStatus }) => {
  const lines: SystemNotice[] = notices ?? [];
  if (lines.length === 0 && problems.length === 0) return null;

  return (
    <div
      className="top-banner banner-crimson system-banner"
      role={problems.length > 0 ? "alert" : "status"}
      data-testid="system-banner"
    >
      {lines.map((line) => (
        <div key={line.id} className="system-banner-row" data-testid={`system-notice-${line.id}`}>
          <span className="system-banner-message">
            <PauseIcon size={16} />
            <span className="system-banner-text">{line.text}</span>
          </span>
          {line.action && (
            <button
              type="button"
              className="btn btn-secondary btn-xs"
              disabled={line.action.busy}
              onClick={line.action.onClick}
            >
              {line.action.busy ? line.action.busyLabel : line.action.label}
            </button>
          )}
          {line.error && (
            <span className="system-banner-error" role="alert">
              {line.error}
            </span>
          )}
        </div>
      ))}
      {problems.length > 0 && (
        <div className="system-banner-row" data-testid="system-notice-problems">
          <span className="system-banner-message">
            <AlertTriangleIcon size={16} />
            <span className="system-banner-text">{problemBannerText(problems)}</span>
          </span>
          {onOpenStatus ? (
            <button type="button" className="btn btn-secondary btn-xs" onClick={onOpenStatus}>
              See system status
            </button>
          ) : (
            <span className="system-banner-hint">
              Ask Engineering to check System status in Settings.
            </span>
          )}
        </div>
      )}
    </div>
  );
};
