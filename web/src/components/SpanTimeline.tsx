import React, { useEffect, useMemo, useState } from "react";
import type { Span } from "../types";
import { formatDurationMs } from "../utils/format";
import { ChevronDownIcon, ChevronRightIcon } from "./Icons";
import { RedactedJson } from "./RedactedJson";

interface SpanTimelineProps {
  spans: Span[];
  runStartedAt: string;
  runEndedAt: string;
  offendingSpanIds: string[];
  focusedSpanId?: string | null;
}

export const SpanTimeline: React.FC<SpanTimelineProps> = ({
  spans,
  runStartedAt,
  runEndedAt,
  offendingSpanIds,
  focusedSpanId,
}) => {
  const offendingSet = useMemo(() => new Set(offendingSpanIds), [offendingSpanIds]);

  const [expandedIds, setExpandedIds] = useState<Record<string, boolean>>({});

  // Auto-expand offending spans when switching runs.
  useEffect(() => {
    const initial: Record<string, boolean> = {};
    for (const s of spans) {
      if (offendingSet.has(s.id) || s.status === "error" || s.error) {
        initial[s.id] = true;
      }
    }
    setExpandedIds(initial);
  }, [spans, offendingSet]);

  // Expand & scroll into view when an engineer clicks an offending span chip.
  useEffect(() => {
    if (!focusedSpanId) return;
    setExpandedIds((prev) => ({ ...prev, [focusedSpanId]: true }));
    const el = document.getElementById(`span-card-${focusedSpanId}`);
    if (el) {
      el.scrollIntoView({ behavior: "smooth", block: "nearest" });
    }
  }, [focusedSpanId]);

  const sortedSpans = useMemo(() => {
    return [...spans].sort((a, b) => Date.parse(a.started_at) - Date.parse(b.started_at));
  }, [spans]);

  const timelineRange = useMemo(() => {
    const runStart = Date.parse(runStartedAt);
    const runEnd = Date.parse(runEndedAt);
    const spanStarts = sortedSpans.map((s) => Date.parse(s.started_at)).filter((n) => !Number.isNaN(n));
    const spanEnds = sortedSpans.map((s) => Date.parse(s.ended_at)).filter((n) => !Number.isNaN(n));

    const minMs = Math.min(
      ...(Number.isNaN(runStart) ? [] : [runStart]),
      ...spanStarts,
    );
    const maxMs = Math.max(
      ...(Number.isNaN(runEnd) ? [] : [runEnd]),
      ...spanEnds,
    );

    const safeMin = Number.isFinite(minMs) ? minMs : 0;
    const safeMax = Number.isFinite(maxMs) && maxMs > safeMin ? maxMs : safeMin + 1;
    return { minMs: safeMin, totalMs: Math.max(safeMax - safeMin, 1) };
  }, [sortedSpans, runStartedAt, runEndedAt]);

  const toggleSpan = (id: string) => {
    setExpandedIds((prev) => ({ ...prev, [id]: !prev[id] }));
  };

  if (sortedSpans.length === 0) {
    return <div className="muted-empty">No spans recorded for this run.</div>;
  }

  return (
    <div className="span-timeline">
      <div className="timeline-axis-header">
        <span>0ms</span>
        <span>{formatDurationMs(timelineRange.totalMs / 2)}</span>
        <span>{formatDurationMs(timelineRange.totalMs)}</span>
      </div>

      <div className="span-list">
        {sortedSpans.map((span) => {
          const start = Date.parse(span.started_at);
          const end = Date.parse(span.ended_at);
          const durMs = !Number.isNaN(start) && !Number.isNaN(end) ? Math.max(0, end - start) : 0;
          const leftPct = Number.isNaN(start)
            ? 0
            : Math.max(0, Math.min(97, ((start - timelineRange.minMs) / timelineRange.totalMs) * 100));
          const widthPct = Math.max(
            2,
            Math.min(100 - leftPct, (durMs / timelineRange.totalMs) * 100),
          );

          const isOffending = offendingSet.has(span.id);
          const isError = span.status === "error" || Boolean(span.error);
          const isExpanded = Boolean(expandedIds[span.id]);
          const isFocused = focusedSpanId === span.id;

          const hasAttrs = span.attributes && Object.keys(span.attributes).length > 0;

          return (
            <div
              id={`span-card-${span.id}`}
              key={span.id}
              className={`span-card ${isOffending ? "span-offending" : ""} ${
                isError ? "span-error" : ""
              } ${isFocused ? "span-focused" : ""}`}
            >
              <button
                type="button"
                className="span-card-header"
                onClick={() => toggleSpan(span.id)}
                aria-expanded={isExpanded}
              >
                <div className="span-header-left">
                  <span className="span-chevron">
                    {isExpanded ? <ChevronDownIcon size={15} /> : <ChevronRightIcon size={15} />}
                  </span>
                  <span className={`span-kind-badge kind-${span.kind}`}>
                    {span.kind.toUpperCase()}
                  </span>
                  <span className="span-name">{span.name}</span>
                  <span className="span-id-pill mono">{span.id}</span>
                  {isOffending && (
                    <span className="offending-pill" title="Flagged by FailureMode detection">
                      Offending
                    </span>
                  )}
                  {span.error?.http_status && (
                    <span className="http-status-pill mono">HTTP {span.error.http_status}</span>
                  )}
                  {isError && !span.error?.http_status && (
                    <span className="http-status-pill mono">ERROR</span>
                  )}
                </div>

                <div className="span-header-right">
                  <div className="span-bar-track" aria-hidden="true">
                    <div
                      className={`span-bar-fill kind-fill-${span.kind} ${
                        isError ? "span-bar-err" : ""
                      }`}
                      style={{ left: `${leftPct}%`, width: `${widthPct}%` }}
                    />
                  </div>
                  <span className="span-duration mono">{formatDurationMs(durMs)}</span>
                </div>
              </button>

              {isExpanded && (
                <div className="span-card-body">
                  {span.error && (
                    <div className="span-error-banner">
                      <strong>Error:</strong>{" "}
                      <span className="mono">
                        {span.error.code ? `[${span.error.code}] ` : ""}
                        {span.error.http_status ? `HTTP ${span.error.http_status} — ` : ""}
                        {span.error.message}
                      </span>
                    </div>
                  )}

                  <div className="span-payload-grid">
                    {span.input !== undefined && span.input !== null && (
                      <div className="span-payload-col">
                        <div className="payload-label">Redacted Input</div>
                        <RedactedJson value={span.input} />
                      </div>
                    )}

                    {span.output !== undefined && span.output !== null && (
                      <div className="span-payload-col">
                        <div className="payload-label">Redacted Output</div>
                        <RedactedJson value={span.output} />
                      </div>
                    )}
                  </div>

                  {hasAttrs && (
                    <div className="span-attrs-block">
                      <div className="payload-label">Attributes</div>
                      <RedactedJson value={span.attributes} />
                    </div>
                  )}
                </div>
              )}
            </div>
          );
        })}
      </div>
    </div>
  );
};
