import type { DailyAgentStats, DailyStatsResponse } from "../types";

export const TREND_DAYS = 14;
const PERIOD = 7;

function isCounts(value: unknown, length: number): value is number[] {
  return (
    Array.isArray(value) &&
    value.length === length &&
    value.every((n) => typeof n === "number" && Number.isFinite(n) && n >= 0)
  );
}

/** Returns the response if every array lines up with the list of days, otherwise null. */
export function checkDailyStats(raw: unknown): DailyStatsResponse | null {
  if (!raw || typeof raw !== "object") return null;
  const data = raw as Partial<DailyStatsResponse>;
  if (!Array.isArray(data.days) || !data.days.every((d) => typeof d === "string")) return null;
  const length = data.days.length;
  if (!data.totals || !isCounts(data.totals.runs, length) || !isCounts(data.totals.flagged, length)) {
    return null;
  }
  const agents = Array.isArray(data.agents) ? data.agents : [];
  for (const agent of agents) {
    if (!agent || typeof agent.agent_id !== "string") return null;
    if (!isCounts(agent.runs, length) || !isCounts(agent.flagged, length)) return null;
  }
  // The split of clean runs is used only when it is whole. An older server sends none.
  const split =
    isCounts(data.totals.verified, length) &&
    isCounts(data.totals.nothing_to_check, length) &&
    agents.every(
      (agent) => isCounts(agent.verified, length) && isCounts(agent.nothing_to_check, length),
    );
  if (split) return { days: data.days, totals: data.totals, agents };
  return {
    days: data.days,
    totals: { runs: data.totals.runs, flagged: data.totals.flagged },
    agents: agents.map((agent) => ({
      agent_id: agent.agent_id,
      department_id: agent.department_id,
      sample: agent.sample,
      runs: agent.runs,
      flagged: agent.flagged,
    })),
  };
}

/** Whether the server told verified runs apart from runs with nothing to check. */
export function hasCleanSplit(stats: DailyStatsResponse): boolean {
  return Array.isArray(stats.totals.verified) && Array.isArray(stats.totals.nothing_to_check);
}

/**
 * What became of the runs that were not flagged, in one sentence. A run that was not
 * flagged was not always checked, so the two kinds are counted apart.
 */
export function cleanRunsSentence(
  verified: number,
  nothingToCheck: number,
  days: number,
): string | null {
  const clean = verified + nothingToCheck;
  if (clean === 0) return null;
  const span = `the last ${days === 1 ? "day" : `${days} days`}`;
  if (clean === 1) {
    return `The 1 run not flagged in ${span} ${verified === 1 ? "was verified" : "had nothing to check"}.`;
  }
  if (nothingToCheck === 0) return `All ${clean} runs not flagged in ${span} were verified.`;
  if (verified === 0) return `All ${clean} runs not flagged in ${span} had nothing to check.`;
  return `Of the ${clean} runs not flagged in ${span}, ${verified} ${
    verified === 1 ? "was" : "were"
  } verified and ${nothingToCheck} had nothing to check.`;
}

export function sum(values: number[]): number {
  let total = 0;
  for (const value of values) total += value;
  return total;
}

export function daysWithRuns(stats: DailyStatsResponse): number {
  return stats.totals.runs.filter((n) => n > 0).length;
}

export interface PeriodCount {
  runs: number;
  flagged: number;
  days: number;
}

export type TrendDirection = "down" | "up" | "same" | "none";

export interface TrendSummary {
  recent: PeriodCount;
  before: PeriodCount;
  direction: TrendDirection;
  headline: string;
  sentence: string;
}

function share(count: PeriodCount): number {
  return count.runs > 0 ? count.flagged / count.runs : 0;
}

function percent(count: PeriodCount): string {
  const value = share(count) * 100;
  if (value > 0 && value < 1) return "under 1%";
  return `${Math.round(value)}%`;
}

function ofRuns(count: PeriodCount): string {
  return `${count.flagged} of ${count.runs} ${count.runs === 1 ? "run" : "runs"}`;
}

function dayWord(days: number): string {
  return days === 1 ? "day" : `${days} days`;
}

/** Compares the newest days with the days just before them, as a share of runs. */
export function summarizeTrend(runs: number[], flagged: number[]): TrendSummary {
  const total = runs.length;
  const recentDays = Math.min(PERIOD, total);
  const beforeDays = Math.min(PERIOD, total - recentDays);
  const recentStart = total - recentDays;
  const beforeStart = recentStart - beforeDays;
  const recent: PeriodCount = {
    runs: sum(runs.slice(recentStart)),
    flagged: sum(flagged.slice(recentStart)),
    days: recentDays,
  };
  const before: PeriodCount = {
    runs: sum(runs.slice(beforeStart, recentStart)),
    flagged: sum(flagged.slice(beforeStart, recentStart)),
    days: beforeDays,
  };
  const recentLabel = `the last ${dayWord(recentDays)}`;
  const beforeLabel = `the ${dayWord(beforeDays)} before`;

  if (recent.flagged === 0 && before.flagged === 0) {
    const allRuns = recent.runs + before.runs;
    return {
      recent,
      before,
      direction: "none",
      headline: "No runs were flagged.",
      sentence: `${allRuns} ${allRuns === 1 ? "run" : "runs"} in the last ${dayWord(total)}, none flagged.`,
    };
  }
  if (before.runs === 0) {
    return {
      recent,
      before,
      direction: "none",
      headline: "Too early to compare.",
      sentence: `${ofRuns(recent)} flagged in ${recentLabel}. There are no earlier runs to compare with yet.`,
    };
  }
  if (recent.runs === 0) {
    return {
      recent,
      before,
      direction: "none",
      headline: `No runs in ${recentLabel}.`,
      sentence: `In ${beforeLabel}, ${ofRuns(before)} were flagged.`,
    };
  }

  const recentPart = `${ofRuns(recent)} (${percent(recent)}) in ${recentLabel}`;
  const beforePart = `${ofRuns(before)} (${percent(before)}) in ${beforeLabel}`;
  const difference = share(recent) - share(before);
  if (Math.abs(difference) < 0.02) {
    return {
      recent,
      before,
      direction: "same",
      headline: "About the same share of runs is being flagged.",
      sentence: `${recentPart}, and ${beforePart}.`,
    };
  }
  if (difference < 0) {
    return {
      recent,
      before,
      direction: "down",
      headline: "Fewer runs are being flagged.",
      sentence: `${recentPart}, down from ${beforePart}.`,
    };
  }
  return {
    recent,
    before,
    direction: "up",
    headline: "More runs are being flagged.",
    sentence: `${recentPart}, up from ${beforePart}.`,
  };
}

/** Agents with the most flagged runs first, then the busiest. */
export function rankAgents(agents: DailyAgentStats[]): DailyAgentStats[] {
  return [...agents].sort((a, b) => {
    const flaggedDiff = sum(b.flagged) - sum(a.flagged);
    if (flaggedDiff !== 0) return flaggedDiff;
    const runDiff = sum(b.runs) - sum(a.runs);
    if (runDiff !== 0) return runDiff;
    return a.agent_id.localeCompare(b.agent_id);
  });
}

/** "1 Dec" from "2026-12-01", without shifting the day across time zones. */
export function formatDay(day: string): string {
  const match = /^(\d{4})-(\d{2})-(\d{2})/.exec(day);
  if (!match) return day;
  const date = new Date(Number(match[1]), Number(match[2]) - 1, Number(match[3]));
  return date.toLocaleDateString(undefined, { day: "numeric", month: "short" });
}

export function dayTitle(
  day: string,
  runs: number,
  flagged: number,
  verified?: number,
  nothingToCheck?: number,
): string {
  if (runs === 0) return `${formatDay(day)}: no runs`;
  const base = `${formatDay(day)}: ${flagged} flagged of ${runs} ${runs === 1 ? "run" : "runs"}`;
  if (verified === undefined || nothingToCheck === undefined) return base;
  return `${base}, ${verified} verified, ${nothingToCheck} with nothing to check`;
}
