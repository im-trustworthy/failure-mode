import type { CaptureState } from "../types";
import { formatProblemTime } from "./alerts";

export const PAUSE_CHOICES: Array<{ id: string; minutes: number | null; label: string; command: string }> = [
  { id: "30m", minutes: 30, label: "Pause for 30 minutes", command: "Pause recording for 30 minutes" },
  { id: "2h", minutes: 120, label: "Pause for 2 hours", command: "Pause recording for 2 hours" },
  { id: "open", minutes: null, label: "Until I resume", command: "Pause recording until I resume" },
];

/** "until 15:30", "until 14 Dec 09:00" or "until you resume". */
export function pauseUntilText(state: CaptureState, now: Date = new Date()): string {
  if (!state.until) return "until you resume";
  return `until ${formatProblemTime(state.until, now)}`;
}

export function notRecordedText(count: number): string {
  if (count <= 0) return "";
  return count === 1 ? "1 run was not recorded." : `${count} runs were not recorded.`;
}

export function pausedBannerText(state: CaptureState, now: Date = new Date()): string {
  const base = `Recording is paused ${pauseUntilText(state, now)}. Nothing new is being recorded.`;
  const missed = notRecordedText(state.not_recorded_while_paused);
  return missed ? `${base} ${missed}` : base;
}

export function pausedToastText(state: CaptureState, now: Date = new Date()): string {
  return `Recording paused ${pauseUntilText(state, now)}.`;
}

export function actionErrorText(action: "pause" | "resume", err: unknown): string {
  const lead = action === "pause" ? "Recording was not paused" : "Recording is still paused";
  const hint =
    action === "pause"
      ? "Try again, or run failuremode pause in a terminal."
      : "Try again, or run failuremode resume in a terminal.";
  const detail = err instanceof Error && err.message ? ` (${err.message.replace(/\.\s*$/, "")})` : "";
  return `${lead}${detail}. ${hint}`;
}
