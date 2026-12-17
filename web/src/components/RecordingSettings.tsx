import React, { useState } from "react";
import type { CaptureState } from "../types";
import {
  actionErrorText,
  notRecordedText,
  PAUSE_CHOICES,
  pauseUntilText,
} from "../utils/capture";
import { copyToClipboard } from "../utils/format";
import { CopyIcon } from "./Icons";

interface RecordingSettingsProps {
  /** What the companion last confirmed. Null when this server has no pause to offer. */
  capture: CaptureState | null;
  onPause: (minutes: number | null) => Promise<void>;
  onResume: () => Promise<void>;
  onNotify: (msg: string, tone?: "success" | "error" | "info") => void;
}

const TERMINAL_COMMANDS: Array<{ command: string; detail: React.ReactNode }> = [
  {
    command: "failuremode stop",
    detail: (
      <>
        Stops the background service and keeps everything. <code>failuremode start</code> brings
        it back.
      </>
    ),
  },
  {
    command: "failuremode remove --dry-run",
    detail: <>Lists what remove would take off this computer. It changes nothing.</>,
  },
  {
    command: "failuremode remove",
    detail: (
      <>
        Takes FailureMode off this computer and keeps your data unless you add{" "}
        <code>--delete-data</code>.
      </>
    ),
  },
];

export const RecordingSettings: React.FC<RecordingSettingsProps> = ({
  capture,
  onPause,
  onResume,
  onNotify,
}) => {
  const [busy, setBusy] = useState<string | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [copied, setCopied] = useState<string | null>(null);

  const run = async (id: string, action: "pause" | "resume", work: () => Promise<void>) => {
    setBusy(id);
    setError(null);
    try {
      await work();
    } catch (err) {
      setError(actionErrorText(action, err));
    } finally {
      setBusy(null);
    }
  };

  const handleCopy = async (command: string) => {
    if (await copyToClipboard(command)) {
      setCopied(command);
      window.setTimeout(() => setCopied((prev) => (prev === command ? null : prev)), 2000);
      onNotify("Command copied. Paste it into a terminal.", "success");
    } else {
      onNotify("Could not copy to the clipboard.", "error");
    }
  };

  const paused = Boolean(capture?.paused);
  const missed = capture ? notRecordedText(capture.not_recorded_while_paused) : "";

  return (
    <section className="panel-card recording-card" data-testid="recording-settings">
      <div className="section-title-row">
        <h2>Recording</h2>
        {capture && <span className="status-tag">{paused ? "Paused" : "On"}</span>}
      </div>

      {capture ? (
        <>
          <p className="recording-state" data-testid="recording-state">
            {paused
              ? `Recording is paused ${pauseUntilText(capture)}.${missed ? ` ${missed}` : ""}`
              : "FailureMode is recording runs from your agents."}
            {paused && capture.reason ? ` Reason given: ${capture.reason}` : ""}
          </p>
          <div className="button-row recording-actions">
            {paused ? (
              <button
                type="button"
                className="btn btn-primary btn-sm"
                disabled={busy !== null}
                onClick={() => void run("resume", "resume", onResume)}
              >
                {busy === "resume" ? "Resuming…" : "Resume"}
              </button>
            ) : (
              PAUSE_CHOICES.map((choice) => (
                <button
                  key={choice.id}
                  type="button"
                  className="btn btn-secondary btn-sm"
                  disabled={busy !== null}
                  onClick={() => void run(choice.id, "pause", () => onPause(choice.minutes))}
                >
                  {busy === choice.id ? "Pausing…" : choice.label}
                </button>
              ))
            )}
          </div>
          {error && (
            <p className="recording-error" role="alert" data-testid="recording-error">
              {error}
            </p>
          )}
          <p className="muted">
            Pausing stops FailureMode from recording new runs. Nothing is deleted, and the
            dashboard keeps working. <code>failuremode pause</code> in a terminal does the same.
          </p>
        </>
      ) : (
        <p className="muted">
          To pause recording, run <code>failuremode pause</code> in a terminal, and{" "}
          <code>failuremode resume</code> to start again. Nothing is deleted, and the dashboard
          keeps working.
        </p>
      )}

      <hr className="section-divider" />
      <h3>Stop or remove FailureMode</h3>
      <p className="muted">Run these in a terminal on this computer.</p>
      <ul className="recording-commands">
        {TERMINAL_COMMANDS.map((item) => (
          <li key={item.command}>
            <div className="demo-command-row">
              <code>{item.command}</code>
              <button
                type="button"
                className="btn btn-secondary btn-xs"
                aria-label={`Copy the command ${item.command}`}
                onClick={() => void handleCopy(item.command)}
              >
                <CopyIcon size={13} />
                <span>{copied === item.command ? "Copied" : "Copy"}</span>
              </button>
            </div>
            <span className="recording-command-detail">{item.detail}</span>
          </li>
        ))}
      </ul>
    </section>
  );
};
