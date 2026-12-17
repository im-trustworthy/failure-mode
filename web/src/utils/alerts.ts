import type {
  ChannelDelivery,
  NotificationOutcome,
  SystemProblem,
} from "../types";
import type { Workspace } from "./workspace";

export type ResultTone = "ok" | "warn" | "info";

export interface EscalationResult {
  text: string;
  tone: ResultTone;
  offerSettings: boolean;
}

const CHANNEL_NAME: Record<string, string> = {
  slack_engineering: "Slack",
  slack_combined: "Slack",
  slack_operator: "Slack",
  webhook: "webhook",
  linear: "Linear",
};

const CHANNEL_FULL_NAME: Record<string, string> = {
  slack_engineering: "Slack engineering channel",
  slack_combined: "Slack combined channel",
  slack_operator: "Slack operator channel",
  webhook: "Webhook",
  linear: "Linear",
};

export function channelName(channel: string): string {
  return CHANNEL_NAME[channel] ?? channel;
}

export function channelFullName(channel: string): string {
  return CHANNEL_FULL_NAME[channel] ?? channel;
}

function unique(values: string[]): string[] {
  return Array.from(new Set(values));
}

function joinWords(parts: string[]): string {
  if (parts.length <= 1) return parts.join("");
  return `${parts.slice(0, -1).join(", ")} and ${parts[parts.length - 1]}`;
}

function reachedPlaces(delivered: ChannelDelivery[]): string {
  const places = unique(
    delivered.map((c) => {
      if (c.channel === "webhook") return "through the webhook";
      return `in ${channelName(c.channel)}`;
    }),
  );
  return joinWords(places);
}

function sentTo(delivered: ChannelDelivery[]): string {
  const places = unique(
    delivered.map((c) => (c.channel === "webhook" ? "the webhook" : channelName(c.channel))),
  );
  return joinWords(places);
}

function failedPhrase(failed: ChannelDelivery[]): string {
  const parts = unique(
    failed.map((c) => {
      if (c.channel === "linear") return `the Linear issue could not be created (${c.detail})`;
      return `the ${channelName(c.channel)} alert failed (${c.detail})`;
    }),
  );
  return joinWords(parts);
}

function fixTarget(failed: ChannelDelivery[]): string {
  const kinds = unique(failed.map((c) => channelName(c.channel)));
  if (kinds.length === 1 && kinds[0] === "Linear") return "the Linear connection";
  if (kinds.length === 1) return "the webhook";
  return "the alert channels";
}

/**
 * The words shown right where a person pressed "Send to Engineering". They say what was
 * saved and, separately, whether anyone was actually told. Someone who cannot open Settings
 * is told to ask an admin, not to fix the channel there.
 */
export function escalationResult(
  outcome: NotificationOutcome | undefined | null,
  workspace: Workspace,
  fallback: string,
  canOpenSettings: boolean = true,
): EscalationResult {
  if (!outcome) return { text: fallback, tone: "info", offerSettings: false };

  const personal = workspace === "personal";
  const fixable = personal || canOpenSettings;
  const delivered = outcome.channels.filter((c) => c.delivered);
  const failed = outcome.channels.filter((c) => !c.delivered);
  const alsoSyncs = outcome.queued_for_hub
    ? " The note will also reach the hub Inbox on the next sync."
    : "";

  switch (outcome.summary) {
    case "delivered":
      return {
        text: personal
          ? `Saved. An alert was sent to ${sentTo(delivered)}.`
          : `Sent. Engineering was notified ${reachedPlaces(delivered)}.${alsoSyncs}`,
        tone: "ok",
        offerSettings: false,
      };
    case "partly_failed":
      return {
        text: personal
          ? `Saved. An alert was sent to ${sentTo(delivered)}, but ${failedPhrase(failed)}. Fix it in Settings.`
          : `Sent. Engineering was notified ${reachedPlaces(delivered)}, but ${failedPhrase(failed)}. ${
              fixable ? "Fix it in Settings." : "Tell an admin so they can fix it."
            }${alsoSyncs}`,
        tone: "warn",
        offerSettings: fixable,
      };
    case "failed":
      return {
        text: personal
          ? `Saved to your Inbox, but ${failedPhrase(failed)}. Fix ${fixTarget(failed)} in Settings.`
          : `Saved to the Inbox, but ${failedPhrase(failed)}. ${
              fixable
                ? `Tell Engineering directly, or fix ${fixTarget(failed)} in Settings.`
                : `Tell Engineering directly, and tell an admin so they can fix ${fixTarget(failed)}.`
            }${alsoSyncs}`,
        tone: "warn",
        offerSettings: fixable,
      };
    case "none_configured":
      if (outcome.queued_for_hub) {
        return {
          text: "Saved here. It will reach the hub Inbox on the next sync. This computer has no alert channel of its own, so nobody has been notified yet.",
          tone: "info",
          offerSettings: false,
        };
      }
      if (personal) {
        return { text: fallback, tone: "ok", offerSettings: false };
      }
      return {
        text: fixable
          ? "Saved to the Inbox. No alert channel is set up, so nobody was notified."
          : "Saved to the Inbox. No alert channel is set up, so nobody was notified. Tell Engineering directly, and tell an admin so they can set one up.",
        tone: "warn",
        offerSettings: fixable,
      };
    case "not_repeated":
      return {
        text: personal
          ? "Note added to your Inbox."
          : "Note added to the Inbox. An alert goes out only for the first note on a run, so no new alert was sent.",
        tone: "info",
        offerSettings: false,
      };
  }
}

/**
 * One short line for the Inbox, under the note that raised the alert. A person working alone
 * wrote the note themselves, so there is nobody else who should have been told.
 */
export function inboxAlertLine(
  outcome: NotificationOutcome | undefined | null,
  workspace: Workspace,
): {
  text: string;
  tone: ResultTone;
} | null {
  if (!outcome) return null;
  const personal = workspace === "personal";
  const delivered = unique(
    outcome.channels.filter((c) => c.delivered).map((c) => channelName(c.channel)),
  );
  const failed = unique(
    outcome.channels
      .filter((c) => !c.delivered)
      .map((c) => `${channelName(c.channel)} (${c.detail})`),
  );
  switch (outcome.summary) {
    case "delivered":
      return { text: `Alert delivered: ${delivered.join(", ")}.`, tone: "ok" };
    case "partly_failed":
      return {
        text: `Alert delivered: ${delivered.join(", ")}. Failed: ${failed.join(", ")}.`,
        tone: "warn",
      };
    case "failed":
      return {
        text: personal
          ? `Alert failed: ${failed.join(", ")}. The note is saved here.`
          : `Alert failed: ${failed.join(", ")}. Nobody was notified.`,
        tone: "warn",
      };
    case "none_configured":
      return personal
        ? {
            text: "Saved here. No alert was sent because no alert channel is set up. You can add one in Settings.",
            tone: "info",
          }
        : {
            text: "No alert channel was set up, so nobody was notified.",
            tone: "warn",
          };
    case "not_repeated":
      return null;
  }
}

/** The headline shown after "Send Test Alert". */
export function testAlertHeadline(outcome: NotificationOutcome): string {
  switch (outcome.summary) {
    case "delivered":
      return "Test alert delivered.";
    case "partly_failed":
      return "The test alert reached some channels, but not all.";
    case "failed":
      return "The test alert did not get through.";
    default:
      return "No alert channel is set up, so there is nothing to test. Save a webhook first.";
  }
}

function sameDay(a: Date, b: Date): boolean {
  return (
    a.getFullYear() === b.getFullYear() &&
    a.getMonth() === b.getMonth() &&
    a.getDate() === b.getDate()
  );
}

/** A clock time such as 14:02, with the date in front when it was not today. */
export function formatProblemTime(iso: string, now: Date = new Date()): string {
  const at = new Date(iso);
  if (Number.isNaN(at.getTime())) return iso;
  const time = at.toLocaleTimeString(undefined, {
    hour: "2-digit",
    minute: "2-digit",
    hourCycle: "h23",
  });
  if (sameDay(at, now)) return time;
  const day = at.toLocaleDateString(undefined, { day: "numeric", month: "short" });
  return `${day} ${time}`;
}

function withoutPeriod(text: string): string {
  return text.replace(/\.\s*$/, "");
}

export function problemSummary(problem: SystemProblem): string {
  return `${withoutPeriod(problem.message)} (${problem.count} since ${formatProblemTime(problem.first_seen)})`;
}

/** The one sentence the banner shows while FailureMode itself has a problem. */
export function problemBannerText(problems: SystemProblem[]): string {
  if (problems.length === 0) return "";
  const first = problemSummary(problems[0]);
  if (problems.length === 1) return `FailureMode has a problem: ${first}.`;
  return `FailureMode has ${problems.length} problems: ${first}, and ${problems.length - 1} more.`;
}
