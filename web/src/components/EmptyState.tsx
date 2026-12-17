import React, { useState } from "react";
import { CheckCircleIcon, CopyIcon, TerminalIcon } from "./Icons";
import { copyToClipboard } from "../utils/format";

interface EmptyStateProps {
  audience: "operator" | "engineering";
  filtered?: boolean;
  onResetFilters?: () => void;
}

const DEMO_COMMAND = "cd examples/scenarios && npm run demo";

export const EmptyState: React.FC<EmptyStateProps> = ({
  audience,
  filtered = false,
  onResetFilters,
}) => {
  const [copied, setCopied] = useState(false);

  const handleCopy = async () => {
    const ok = await copyToClipboard(DEMO_COMMAND);
    if (ok) {
      setCopied(true);
      setTimeout(() => setCopied(false), 2000);
    }
  };

  if (filtered) {
    return (
      <div className="empty-state-card">
        <div className="empty-state-icon">
          <CheckCircleIcon size={24} />
        </div>
        <h3>No matching runs</h3>
        <p>
          {audience === "operator"
            ? "No agent runs match your current status or agent selection."
            : "No runs match the active department, agent, deployment mode, or verdict filters."}
        </p>
        {onResetFilters && (
          <button type="button" className="btn btn-secondary" onClick={onResetFilters}>
            Reset Filters
          </button>
        )}
      </div>
    );
  }

  if (audience === "operator") {
    return (
      <div className="empty-state-card">
        <div className="empty-state-icon">
          <CheckCircleIcon size={26} />
        </div>
        <h3>Waiting for your first agent run</h3>
        <p>
          As soon as one of your connected agents finishes a task, FailureMode checks whether the
          result is complete and shows a plain-language summary here.
        </p>
      </div>
    );
  }

  return (
    <div className="empty-state-card">
      <div className="empty-state-icon">
        <TerminalIcon size={26} />
      </div>
      <h3>No runs ingested yet</h3>
      <p>
        Send agent traces via the TypeScript SDK (<code>POST /v1/runs</code>) or OpenTelemetry
        (<code>POST /v1/traces</code>), or launch the bundled 4-scenario multi-agent simulation to
        populate silent failures, baseline drift charts, redacted spans, and audit entries.
      </p>
      <div className="demo-callout">
        <div className="demo-callout-label">Run the 4-scenario demo harness</div>
        <div className="demo-command-row">
          <code>{DEMO_COMMAND}</code>
          <button type="button" className="btn btn-secondary btn-xs" onClick={handleCopy}>
            <CopyIcon size={13} />
            <span>{copied ? "Copied" : "Copy"}</span>
          </button>
        </div>
      </div>
    </div>
  );
};
