import React, { useMemo, useState } from "react";
import type { DailyStatsResponse } from "../types";
import {
  cleanRunsSentence,
  dayTitle,
  daysWithRuns,
  formatDay,
  hasCleanSplit,
  rankAgents,
  sum,
  summarizeTrend,
} from "../utils/trend";

interface TrendPanelProps {
  /** Runs per day, flagged and clean. Null when this server does not report them. */
  stats: DailyStatsResponse | null;
  /** The numbers were asked for and could not be read. */
  failed: boolean;
  /** Shows the department next to each agent, for a hub that holds several. */
  showDepartment: boolean;
  /** The agent the run list is filtered to, or "all". */
  activeAgent: string;
  onSelectAgent: (agentId: string) => void;
}

const AGENT_LIMIT = 6;
const RECENT_DAYS = 7;
const AGENTS_OPEN_KEY = "failuremode_trend_agents";

/** Open on a wide screen, closed on a phone, until the person chooses. */
function readAgentsOpen(): boolean {
  try {
    const saved = localStorage.getItem(AGENTS_OPEN_KEY);
    if (saved === "1") return true;
    if (saved === "0") return false;
    return window.matchMedia("(min-width: 861px)").matches;
  } catch {
    return true;
  }
}

interface DayBarsProps {
  days: string[];
  runs: number[];
  flagged: number[];
  /** Clean runs with a result checked, and with nothing to check. Absent from an older server. */
  verified?: number[];
  nothingToCheck?: number[];
  /** The count that fills the full height, shared by charts that are read side by side. */
  max: number;
  height: number;
  label: string;
  className?: string;
}

/**
 * One bar per day, oldest on the left. A bar is the number of flagged runs. A thin line
 * means runs happened and none were flagged. A blank day had no runs. The newest seven
 * days are drawn solid and the days before them lighter, to match the sentence above.
 */
const DayBars: React.FC<DayBarsProps> = ({
  days,
  runs,
  flagged,
  verified,
  nothingToCheck,
  max,
  height,
  label,
  className,
}) => {
  const slot = 10;
  const barWidth = 6;
  const width = days.length * slot;
  const base = height - 1;
  const plot = height - 3;
  const scale = Math.max(max, 1);
  const recentStart = days.length - Math.min(RECENT_DAYS, days.length);

  return (
    <svg
      className={`trend-bars ${className ?? ""}`}
      viewBox={`0 0 ${width} ${height}`}
      preserveAspectRatio="none"
      role="img"
      aria-label={label}
      style={{ height }}
    >
      <rect className="trend-baseline" x={0} y={base} width={width} height={1} />
      {days.map((day, index) => {
        const x = index * slot + (slot - barWidth) / 2;
        const dayRuns = runs[index];
        const dayFlagged = flagged[index];
        const barHeight =
          dayFlagged > 0 ? Math.max(3, Math.round((dayFlagged / scale) * plot)) : dayRuns > 0 ? 2 : 0;
        const tone =
          dayFlagged === 0 ? "trend-bar-clear" : index >= recentStart ? "trend-bar-recent" : "trend-bar-before";
        return (
          <g key={day}>
            <title>
              {dayTitle(day, dayRuns, dayFlagged, verified?.[index], nothingToCheck?.[index])}
            </title>
            <rect className="trend-hit" x={index * slot} y={0} width={slot} height={height} />
            {barHeight > 0 && (
              <rect
                className={tone}
                x={x}
                y={base - barHeight}
                width={barWidth}
                height={barHeight}
              />
            )}
          </g>
        );
      })}
    </svg>
  );
};

function chartLabel(
  who: string,
  days: string[],
  runs: number[],
  flagged: number[],
  verified?: number[],
  nothingToCheck?: number[],
): string {
  const perDay = days
    .map((day, index) =>
      dayTitle(day, runs[index], flagged[index], verified?.[index], nothingToCheck?.[index]),
    )
    .join(". ");
  return `Flagged runs per day for ${who}. ${perDay}.`;
}

export const TrendPanel: React.FC<TrendPanelProps> = ({
  stats,
  failed,
  showDepartment,
  activeAgent,
  onSelectAgent,
}) => {
  const [agentsOpen, setAgentsOpen] = useState<boolean>(readAgentsOpen);
  const [showAll, setShowAll] = useState(false);

  const toggleAgents = () => {
    setAgentsOpen((open) => {
      try {
        localStorage.setItem(AGENTS_OPEN_KEY, open ? "0" : "1");
      } catch {
        // Ignore storage errors.
      }
      return !open;
    });
  };

  const agents = useMemo(() => (stats ? rankAgents(stats.agents) : []), [stats]);
  const agentMax = useMemo(
    () => agents.reduce((max, agent) => Math.max(max, ...agent.flagged), 0),
    [agents],
  );

  if (failed) {
    return (
      <p className="trend-note" data-testid="trend-failed">
        The 14-day trend could not be loaded. Refresh Data tries again.
      </p>
    );
  }
  if (!stats || stats.days.length === 0) return null;
  if (daysWithRuns(stats) < 2) {
    return (
      <p className="trend-note" data-testid="trend-wait">
        The trend appears after a second day of runs.
      </p>
    );
  }

  const { days, totals } = stats;
  const summary = summarizeTrend(totals.runs, totals.flagged);
  const totalMax = Math.max(...totals.flagged, 0);
  // A run that was not flagged was not always checked, so the two kinds are said apart.
  const cleanSentence = hasCleanSplit(stats)
    ? cleanRunsSentence(sum(totals.verified ?? []), sum(totals.nothing_to_check ?? []), days.length)
    : null;
  const recentDays = Math.min(RECENT_DAYS, days.length);
  const beforeDays = days.length - recentDays;
  const visibleAgents = showAll ? agents : agents.slice(0, AGENT_LIMIT);

  return (
    <section
      className="trend-panel"
      aria-label={`Flagged runs over the last ${days.length} days`}
      data-testid="trend-panel"
    >
      <div className="trend-total">
        <h2 className="trend-title">Flagged runs, last {days.length} days</h2>
        <p className="trend-sentence" data-testid="trend-sentence">
          <strong>{summary.headline}</strong> {summary.sentence}
        </p>
        {cleanSentence && (
          <p className="trend-clean" data-testid="trend-clean">
            {cleanSentence}
          </p>
        )}
        <div className="trend-chart">
          <DayBars
            days={days}
            runs={totals.runs}
            flagged={totals.flagged}
            verified={totals.verified}
            nothingToCheck={totals.nothing_to_check}
            max={totalMax}
            height={40}
            label={chartLabel(
              "all agents",
              days,
              totals.runs,
              totals.flagged,
              totals.verified,
              totals.nothing_to_check,
            )}
          />
          <div
            className="trend-axis mono"
            style={{ gridTemplateColumns: `${beforeDays}fr ${recentDays}fr` }}
            aria-hidden="true"
          >
            {beforeDays > 0 ? (
              <span className="trend-axis-before">
                {formatDay(days[0])} to {formatDay(days[beforeDays - 1])}
              </span>
            ) : (
              <span />
            )}
            <span className="trend-axis-recent">
              {formatDay(days[beforeDays])} to {formatDay(days[days.length - 1])}
            </span>
          </div>
        </div>
        <p className="trend-legend">
          {totalMax > 0 && `Tallest bar: ${totalMax} flagged in a day. `}Thin line: runs, none
          flagged. Blank: no runs.
        </p>
      </div>

      {agents.length > 0 && (
        <div className="trend-agents">
          <button
            type="button"
            className="trend-agents-toggle"
            aria-expanded={agentsOpen}
            aria-controls="trend-agent-list"
            onClick={toggleAgents}
          >
            <span>By agent ({agents.length})</span>
            <span className="trend-agents-toggle-hint">{agentsOpen ? "Hide" : "Show"}</span>
          </button>
          {agentsOpen && (
            <>
              <ul id="trend-agent-list" className="trend-agent-list">
                {visibleAgents.map((agent) => {
                  const agentFlagged = sum(agent.flagged);
                  const agentRuns = sum(agent.runs);
                  const selected = activeAgent === agent.agent_id;
                  const counts = `${agentFlagged} of ${agentRuns} flagged`;
                  // Said only when some clean runs had nothing to check, so a row of
                  // fully checked runs stays short.
                  const agentUnchecked = sum(agent.nothing_to_check ?? []);
                  const unchecked =
                    agentUnchecked > 0 ? `${agentUnchecked} with nothing to check` : null;
                  return (
                    <li key={`${agent.department_id}/${agent.agent_id}/${agent.sample ? "sample" : "agent"}`}>
                      <button
                        type="button"
                        className={`trend-agent ${selected ? "selected" : ""}`}
                        aria-pressed={selected}
                        title={
                          selected
                            ? "Showing only this agent's runs below. Press to show all agents."
                            : "Show only this agent's runs below"
                        }
                        onClick={() => onSelectAgent(selected ? "all" : agent.agent_id)}
                      >
                        <span className="trend-agent-head">
                          <span className="trend-agent-name">
                            {agent.agent_id}
                            {agent.sample ? <span className="mono-chip sample-tag">sample</span> : null}
                          </span>
                          <span className="trend-agent-counts mono">{counts}</span>
                        </span>
                        {unchecked && (
                          <span className="trend-agent-unchecked" data-testid="trend-agent-unchecked">
                            {unchecked}
                          </span>
                        )}
                        {showDepartment && agent.department_id && (
                          <span className="trend-agent-dept" title={agent.department_id}>
                            {agent.department_id}
                          </span>
                        )}
                        <DayBars
                          days={days}
                          runs={agent.runs}
                          flagged={agent.flagged}
                          verified={agent.verified}
                          nothingToCheck={agent.nothing_to_check}
                          max={agentMax}
                          height={18}
                          className="trend-bars-small"
                          label={chartLabel(
                            agent.agent_id,
                            days,
                            agent.runs,
                            agent.flagged,
                            agent.verified,
                            agent.nothing_to_check,
                          )}
                        />
                      </button>
                    </li>
                  );
                })}
              </ul>
              {agents.length > AGENT_LIMIT && (
                <button
                  type="button"
                  className="link-btn trend-more"
                  onClick={() => setShowAll((all) => !all)}
                >
                  {showAll ? "Show fewer agents" : `Show all ${agents.length} agents`}
                </button>
              )}
            </>
          )}
        </div>
      )}
    </section>
  );
};
