import React, { useState } from "react";
import { addSampleRuns } from "../api";
import { copyToClipboard } from "../utils/format";
import { DEFAULT_ADDRESS, forAddress, servedAddress } from "../utils/serverAddress";
import { SAMPLE_AGENT_ID } from "../utils/sampleRuns";
import { SETUP_PATHS } from "../utils/setupPaths";
import type { Workspace } from "../utils/workspace";
import { GUIDES } from "./GuidesView";
import { CheckCircleIcon, CopyIcon } from "./Icons";

interface FirstRunChecklistProps {
  workspace: Workspace;
  onRunsChanged: () => void;
  onOpenGuides: () => void;
  onNotify: (message: string, tone?: "success" | "error" | "info") => void;
}

const AGENT_ORDER = ["claude", "openai", "grok", "local", "cloud"];
const AGENT_CHOICES = AGENT_ORDER.map((id) => GUIDES.find((guide) => guide.id === id)).filter(
  (guide): guide is (typeof GUIDES)[number] => !!guide,
);
const BACKGROUND_COMMAND = "failuremode install";

const CommandRow: React.FC<{ command: string }> = ({ command }) => {
  const [copied, setCopied] = useState(false);
  const handleCopy = async () => {
    if (await copyToClipboard(command)) {
      setCopied(true);
      window.setTimeout(() => setCopied(false), 2000);
    }
  };
  return (
    <div className="first-run-command">
      <pre className="guides-command">
        <code>{command}</code>
      </pre>
      <button type="button" className="btn btn-secondary btn-xs" onClick={() => void handleCopy()}>
        <CopyIcon size={13} />
        <span>{copied ? "Copied" : "Copy"}</span>
      </button>
    </div>
  );
};

export const FirstRunChecklist: React.FC<FirstRunChecklistProps> = ({
  workspace,
  onRunsChanged,
  onOpenGuides,
  onNotify,
}) => {
  const [agentId, setAgentId] = useState<string | null>(null);
  const [loadingSamples, setLoadingSamples] = useState(false);
  const guide = AGENT_CHOICES.find((item) => item.id === agentId) ?? null;
  // The commands are written for the default address; this companion may be on another.
  const address = workspace === "hub" ? DEFAULT_ADDRESS : servedAddress();
  const local = (text: string) => forAddress(text, address);
  const connectSteps = guide
    ? guide.steps.filter((step) => !step.title.toLowerCase().startsWith("start the companion"))
    : [];

  const setupPath =
    SETUP_PATHS.find((item) => item.id === (workspace === "personal" ? "solo" : "member")) ??
    SETUP_PATHS[0];

  const handleCopySetupPrompt = async () => {
    if (await copyToClipboard(setupPath.agentPrompt)) {
      onNotify("Setup prompt copied. Paste it into your coding agent.", "success");
    } else {
      onNotify("Could not copy to the clipboard.", "error");
    }
  };

  const handleLoadSamples = async () => {
    setLoadingSamples(true);
    try {
      await addSampleRuns();
      onNotify("Three sample runs added: one clean, one honest, one silent failure.", "success");
      onRunsChanged();
    } catch (err) {
      onNotify(
        err instanceof Error ? err.message : "Could not add the sample runs.",
        "error",
      );
    } finally {
      setLoadingSamples(false);
    }
  };

  return (
    <section className="first-run" aria-label="Getting started">
      <div className="first-run-header">
        <h2>Three steps to your first checked run</h2>
        <p>
          {workspace === "personal"
            ? "FailureMode is running privately. Your runs are checked and stored on this computer."
            : "This companion is running on your computer. It sends each run to your team's hub after scrubbing, with your login name and this computer's name."}
        </p>
      </div>

      <ol className="first-run-steps">
        <li className="first-run-step done">
          <div className="first-run-marker" aria-hidden="true">
            <CheckCircleIcon size={18} />
          </div>
          <div className="first-run-body">
            <h3>FailureMode is running</h3>
            <p>
              You are looking at it. It only records while it is running, so to keep it going after
              you close the terminal or restart, set it up as a background service once:
            </p>
            <CommandRow command={local(BACKGROUND_COMMAND)} />
          </div>
        </li>

        <li className="first-run-step">
          <div className="first-run-marker" aria-hidden="true">
            2
          </div>
          <div className="first-run-body">
            <h3>Connect the agent you use</h3>
            <p>Pick one. You can add more later under Setup guides.</p>
            <div className="first-run-handoff">
              <span>Or let your agent do the setup:</span>
              <button
                type="button"
                className="btn btn-secondary btn-xs"
                onClick={() => void handleCopySetupPrompt()}
              >
                <CopyIcon size={13} />
                <span>Copy setup prompt</span>
              </button>
            </div>
            <div className="first-run-choices" role="radiogroup" aria-label="Agent">
              {AGENT_CHOICES.map((item) => (
                <button
                  key={item.id}
                  type="button"
                  role="radio"
                  aria-checked={item.id === agentId}
                  className={`guides-picker-card ${item.id === agentId ? "active" : ""}`}
                  onClick={() => setAgentId(item.id)}
                >
                  <span className="guides-picker-title">{item.title}</span>
                  <span className="guides-picker-audience">{item.audience}</span>
                </button>
              ))}
            </div>

            {guide && (
              <div className="first-run-guide">
                <p>{guide.summary}</p>
                <ol className="guides-steps">
                  {connectSteps.map((step, index) => (
                    <li key={step.title}>
                      <div className="guides-step-index">{index + 1}</div>
                      <div>
                        <h3>{step.title}</h3>
                        <p>{local(step.detail)}</p>
                        {step.command && <CommandRow command={local(step.command)} />}
                      </div>
                    </li>
                  ))}
                </ol>
                <p className="first-run-after">{guide.after}</p>
              </div>
            )}

            <div className="first-run-waiting" role="status">
              <span className="first-run-pulse" aria-hidden="true" />
              <span>
                Waiting for the first run. This page updates by itself when your agent finishes a
                task that used a tool.
              </span>
            </div>
            <button type="button" className="link-btn" onClick={onOpenGuides}>
              Open the full setup guides
            </button>
          </div>
        </li>

        <li className="first-run-step">
          <div className="first-run-marker" aria-hidden="true">
            3
          </div>
          <div className="first-run-body">
            <h3>See what a caught failure looks like</h3>
            {workspace === "personal" ? (
              <>
                <p>
                  FailureMode makes three sample runs itself, marks them as samples and lists
                  them under the name <code>{SAMPLE_AGENT_ID}</code>: one clean, one where the
                  agent admits a tool failed, and one where it hides the failure and reports
                  success. They age out with your other runs.
                </p>
                <button
                  type="button"
                  className="btn btn-primary btn-sm"
                  disabled={loadingSamples}
                  onClick={() => void handleLoadSamples()}
                >
                  {loadingSamples ? "Adding…" : "Add sample runs"}
                </button>
              </>
            ) : (
              <p>
                Once your agent finishes a task, its card appears here. A silent failure means the
                agent looked finished while a tool call failed or was cut off.
              </p>
            )}
          </div>
        </li>
      </ol>
    </section>
  );
};
