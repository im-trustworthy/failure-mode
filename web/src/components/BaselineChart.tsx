import React from "react";
import type { BaselineSnapshot } from "../types";

interface BaselineChartProps {
  baseline: BaselineSnapshot;
}

function fmtStat(n: number): string {
  if (!Number.isFinite(n)) return "—";
  if (Math.abs(n) >= 100 || Number.isInteger(n)) {
    return new Intl.NumberFormat(undefined, { maximumFractionDigits: 1 }).format(n);
  }
  return new Intl.NumberFormat(undefined, { maximumFractionDigits: 2 }).format(n);
}

export const BaselineChart: React.FC<BaselineChartProps> = ({ baseline }) => {
  const { metric, observed, median, mad, modified_z, sample_size } = baseline;

  // Compute safe X-axis domain covering 0, observed, median, and ±3.5 * MAD band.
  const bandHalf = Math.max(mad * 3.5, Math.abs(median) * 0.08, 1);
  const innerHalf = Math.max(mad, Math.abs(median) * 0.02, 0.5);

  const rawMin = Math.min(0, observed, median - bandHalf);
  const rawMax = Math.max(observed, median + bandHalf, 1);
  const pad = Math.max((rawMax - rawMin) * 0.08, 1);
  const domainMin = Math.max(0, rawMin === 0 ? 0 : rawMin - pad);
  const domainMax = rawMax + pad;
  const span = Math.max(domainMax - domainMin, 1);

  const width = 640;
  const height = 148;
  const padLeft = 24;
  const padRight = 24;
  const plotWidth = width - padLeft - padRight;
  const trackY = 74;

  const toX = (val: number) => {
    const clamped = Math.max(domainMin, Math.min(domainMax, val));
    return padLeft + ((clamped - domainMin) / span) * plotWidth;
  };

  const xObserved = toX(observed);
  const xMedian = toX(median);
  const xOuterLow = toX(Math.max(domainMin, median - bandHalf));
  const xOuterHigh = toX(Math.min(domainMax, median + bandHalf));
  const xInnerLow = toX(Math.max(domainMin, median - innerHalf));
  const xInnerHigh = toX(Math.min(domainMax, median + innerHalf));

  const absZ = Math.abs(modified_z);
  const observedColor =
    absZ >= 3.5 ? "#111111" : absZ >= 2.0 ? "#4a4a4a" : "#6b6b6b";
  const driftSeverityLabel =
    absZ >= 3.5 ? "Severe drift" : absZ >= 2.0 ? "Moderate drift" : "Within baseline";

  // Generate 5 evenly spaced axis ticks.
  const ticks = [0, 0.25, 0.5, 0.75, 1].map((t) => {
    const value = domainMin + t * span;
    return { x: toX(value), label: fmtStat(value) };
  });

  // Avoid label collisions between Observed and Median markers.
  const tooClose = Math.abs(xObserved - xMedian) < 86;
  const obsLabelY = tooClose ? 34 : 38;
  const medLabelY = tooClose ? 18 : 38;

  return (
    <div className="baseline-card">
      <div className="baseline-header">
        <div>
          <span className="subsection-label">Tier-1 Rolling Baseline Drift</span>
          <span className="baseline-metric-pill mono">{metric}</span>
        </div>
        <span
          className={`drift-pill ${
            absZ >= 3.5 ? "drift-high" : absZ >= 2.0 ? "drift-med" : "drift-ok"
          }`}
        >
          {driftSeverityLabel} • Modified z = {modified_z.toFixed(1)}
        </span>
      </div>

      <div className="baseline-svg-wrap">
        <svg
          viewBox={`0 0 ${width} ${height}`}
          className="baseline-svg"
          role="img"
          aria-label={`Baseline drift chart for ${metric}: observed ${observed} vs median ${median}, MAD ${mad}, modified z ${modified_z.toFixed(1)}, sample size ${sample_size}`}
        >
          {/* Axis track */}
          <line
            x1={padLeft}
            y1={trackY}
            x2={width - padRight}
            y2={trackY}
            stroke="#d4d4d4"
            strokeWidth="2"
            strokeLinecap="round"
          />

          {/* ±3.5 MAD expected band */}
          <rect
            x={xOuterLow}
            y={trackY - 18}
            width={Math.max(xOuterHigh - xOuterLow, 4)}
            height={36}
            rx={6}
            fill="#ececec"
            stroke="#cfcfcf"
            strokeWidth="1"
            opacity="0.7"
          />

          {/* ±1 MAD core band */}
          <rect
            x={xInnerLow}
            y={trackY - 12}
            width={Math.max(xInnerHigh - xInnerLow, 3)}
            height={24}
            rx={4}
            fill="#111111"
            opacity="0.32"
          />

          {/* Drift delta connector */}
          <line
            x1={xObserved}
            y1={trackY}
            x2={xMedian}
            y2={trackY}
            stroke={observedColor}
            strokeWidth="3"
            strokeDasharray="5 4"
            opacity="0.85"
          />

          {/* Median marker */}
          <line
            x1={xMedian}
            y1={trackY - 26}
            x2={xMedian}
            y2={trackY + 26}
            stroke="#111111"
            strokeWidth="2.5"
            strokeLinecap="round"
          />
          <text
            x={Math.min(Math.max(xMedian, padLeft + 36), width - padRight - 36)}
            y={medLabelY}
            textAnchor="middle"
            fill="#111111"
            fontSize="11"
            fontWeight="600"
            fontFamily="ui-monospace, SFMono-Regular, Menlo, monospace"
          >
            Median: {fmtStat(median)}
          </text>

          {/* Observed marker */}
          <circle
            cx={xObserved}
            cy={trackY}
            r="8"
            fill={observedColor}
            stroke="#ffffff"
            strokeWidth="2.5"
          />
          <text
            x={Math.min(Math.max(xObserved, padLeft + 42), width - padRight - 42)}
            y={obsLabelY}
            textAnchor="middle"
            fill={observedColor}
            fontSize="11.5"
            fontWeight="700"
            fontFamily="ui-monospace, SFMono-Regular, Menlo, monospace"
          >
            Observed: {fmtStat(observed)}
          </text>

          {/* X-axis ticks */}
          {ticks.map((tick, idx) => (
            <g key={idx} transform={`translate(${tick.x}, ${trackY + 34})`}>
              <line x1="0" y1="-6" x2="0" y2="0" stroke="#bdbdbd" strokeWidth="1" />
              <text
                x="0"
                y="14"
                textAnchor={idx === 0 ? "start" : idx === ticks.length - 1 ? "end" : "middle"}
                fill="#5c5c5c"
                fontSize="10.5"
                fontFamily="ui-monospace, SFMono-Regular, Menlo, monospace"
              >
                {tick.label}
              </text>
            </g>
          ))}
        </svg>
      </div>

      <div className="baseline-stats-strip">
        <div className="baseline-stat">
          <span className="baseline-stat-label">Observed</span>
          <span className="baseline-stat-val mono" style={{ color: observedColor }}>
            {fmtStat(observed)}
          </span>
        </div>
        <div className="baseline-stat">
          <span className="baseline-stat-label">Median</span>
          <span className="baseline-stat-val mono">{fmtStat(median)}</span>
        </div>
        <div className="baseline-stat">
          <span className="baseline-stat-label">MAD</span>
          <span className="baseline-stat-val mono">{fmtStat(mad)}</span>
        </div>
        <div className="baseline-stat">
          <span className="baseline-stat-label">Modified z</span>
          <span className="baseline-stat-val mono" style={{ color: observedColor }}>
            {modified_z.toFixed(1)}
          </span>
        </div>
        <div className="baseline-stat">
          <span className="baseline-stat-label">Window</span>
          <span className="baseline-stat-val mono">n={sample_size}</span>
        </div>
      </div>
    </div>
  );
};
