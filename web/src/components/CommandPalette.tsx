import React, { useEffect, useLayoutEffect, useMemo, useRef, useState } from "react";
import type { ThemeMode } from "../theme";
import type { CaptureState, InboxEscalation, RunSummary, TrackedIssue } from "../types";
import { actionErrorText, PAUSE_CHOICES } from "../utils/capture";
import { labelKindOf } from "../utils/coverage";
import { formatRelativeTime } from "../utils/format";
import { isReportedByPerson, issueHeadline } from "../utils/inbox";
import {
  ISSUE_ID_PATTERN,
  normalizeIssueId,
  normalizeRunId,
  RUN_ID_PATTERN,
} from "../utils/links";
import { verdictLabel } from "../utils/verdictLabel";
import { SearchIcon } from "./Icons";
import type { NavSection } from "./Sidebar";

export interface PaletteSection {
  id: NavSection;
  label: string;
}

interface CommandPaletteProps {
  open: boolean;
  onClose: () => void;
  /** The sections this person can open in the current workspace and audience. */
  sections: PaletteSection[];
  runs: RunSummary[];
  issues: TrackedIssue[];
  escalations: Record<string, InboxEscalation[]>;
  canSearchIssues: boolean;
  /** Null when this server has no pause to offer. */
  capture: CaptureState | null;
  theme: ThemeMode;
  onGoToSection: (section: NavSection) => void;
  onOpenRun: (runId: string) => void;
  onOpenIssue: (fingerprint: string) => void;
  onPause: (minutes: number | null) => Promise<void>;
  onResume: () => Promise<void>;
  onCopySetupPrompt: () => void;
  onToggleTheme: () => void;
  /** Asks the server for a run that is not in the loaded list. Null means it is not there. */
  lookupRun: (runId: string) => Promise<RunSummary | null>;
  lookupIssue: (fingerprint: string) => Promise<TrackedIssue | null>;
}

type GroupName = "Go to" | "Runs" | "Issues" | "Actions";

interface PaletteItem {
  id: string;
  group: GroupName;
  label: string;
  detail?: string;
  /** A short word after the detail that is always shown in full, such as an issue's status. */
  tail?: string;
  /** Shows the detail on a line of its own, in full, for items whose words run long. */
  stacked?: boolean;
  /** Extra words that find this item, beyond its label. */
  keywords?: string;
  /** What a failure of `run` is called in the message shown under the list. */
  failure?: "pause" | "resume";
  run: () => void | Promise<void>;
}

type Lookup =
  | { kind: "run"; id: string; status: "loading" | "missing" | "error" }
  | { kind: "run"; id: string; status: "found"; run: RunSummary }
  | { kind: "issue"; id: string; status: "loading" | "missing" | "error" }
  | { kind: "issue"; id: string; status: "found"; issue: TrackedIssue };

const GROUP_ORDER: GroupName[] = ["Go to", "Runs", "Issues", "Actions"];
const RESULT_LIMIT = 6;

function matches(haystack: string, tokens: string[]): boolean {
  const text = haystack.toLowerCase();
  return tokens.every((token) => text.includes(token));
}

function runItem(run: RunSummary, onOpenRun: (id: string) => void): PaletteItem {
  return {
    id: `run-${run.run_id}`,
    group: "Runs",
    label: run.identity.agent_id,
    detail: `${verdictLabel(labelKindOf(run))} · ${formatRelativeTime(run.ended_at)} · run ${run.run_id.slice(0, 8)}`,
    stacked: true,
    run: () => onOpenRun(run.run_id),
  };
}

function issueItem(issue: TrackedIssue, onOpenIssue: (fp: string) => void): PaletteItem {
  const where = isReportedByPerson(issue) ? "" : ` on ${issue.offending_tool}`;
  return {
    id: `issue-${issue.fingerprint}`,
    group: "Issues",
    label: `${issue.fingerprint} · ${issue.agent_id}`,
    detail: `${issueHeadline(issue)}${where}`,
    tail: issue.status,
    stacked: true,
    run: () => onOpenIssue(issue.fingerprint),
  };
}

/** Mounted only while open, so every opening starts with an empty search. */
export const CommandPalette: React.FC<CommandPaletteProps> = (props) =>
  props.open ? <PaletteDialog {...props} /> : null;

const PaletteDialog: React.FC<CommandPaletteProps> = ({
  open,
  onClose,
  sections,
  runs,
  issues,
  escalations,
  canSearchIssues,
  capture,
  theme,
  onGoToSection,
  onOpenRun,
  onOpenIssue,
  onPause,
  onResume,
  onCopySetupPrompt,
  onToggleTheme,
  lookupRun,
  lookupIssue,
}) => {
  const [query, setQuery] = useState("");
  const [activeIndex, setActiveIndex] = useState(0);
  const [busyId, setBusyId] = useState<string | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [lookup, setLookup] = useState<Lookup | null>(null);
  const dialogRef = useRef<HTMLDivElement | null>(null);
  const inputRef = useRef<HTMLInputElement | null>(null);
  const listRef = useRef<HTMLDivElement | null>(null);

  // Take the keyboard while open, and give it back to whatever had it before. This runs
  // before the browser paints, so keys typed straight after the shortcut land in the field.
  useLayoutEffect(() => {
    const previous = document.activeElement instanceof HTMLElement ? document.activeElement : null;
    inputRef.current?.focus();
    return () => {
      if (previous && document.contains(previous)) previous.focus();
    };
  }, []);

  const trimmed = query.trim();
  const pastedRunId =
    RUN_ID_PATTERN.test(trimmed) && !runs.some((r) => r.run_id === normalizeRunId(trimmed))
      ? normalizeRunId(trimmed)
      : null;
  const pastedIssueId =
    canSearchIssues &&
    ISSUE_ID_PATTERN.test(trimmed) &&
    !issues.some((i) => i.fingerprint === normalizeIssueId(trimmed))
      ? normalizeIssueId(trimmed)
      : null;

  // A whole run ID or issue ID that is not in the loaded lists: ask the server for it.
  useEffect(() => {
    if (!open) return;
    if (!pastedRunId && !pastedIssueId) {
      setLookup(null);
      return;
    }
    let cancelled = false;
    const timer = window.setTimeout(() => {
      if (pastedRunId) {
        setLookup({ kind: "run", id: pastedRunId, status: "loading" });
        lookupRun(pastedRunId)
          .then((run) => {
            if (cancelled) return;
            setLookup(
              run
                ? { kind: "run", id: pastedRunId, status: "found", run }
                : { kind: "run", id: pastedRunId, status: "missing" },
            );
          })
          .catch(() => {
            if (!cancelled) setLookup({ kind: "run", id: pastedRunId, status: "error" });
          });
      } else if (pastedIssueId) {
        setLookup({ kind: "issue", id: pastedIssueId, status: "loading" });
        lookupIssue(pastedIssueId)
          .then((issue) => {
            if (cancelled) return;
            setLookup(
              issue
                ? { kind: "issue", id: pastedIssueId, status: "found", issue }
                : { kind: "issue", id: pastedIssueId, status: "missing" },
            );
          })
          .catch(() => {
            if (!cancelled) setLookup({ kind: "issue", id: pastedIssueId, status: "error" });
          });
      }
    }, 150);
    return () => {
      cancelled = true;
      window.clearTimeout(timer);
    };
  }, [open, pastedRunId, pastedIssueId, lookupRun, lookupIssue]);

  const items = useMemo<PaletteItem[]>(() => {
    const tokens = trimmed.toLowerCase().split(/\s+/).filter(Boolean);
    const all: PaletteItem[] = [];

    for (const section of sections) {
      all.push({
        id: `go-${section.id}`,
        group: "Go to",
        label: section.label,
        run: () => onGoToSection(section.id),
      });
    }

    if (capture) {
      if (capture.paused) {
        all.push({
          id: "action-resume",
          group: "Actions",
          label: "Resume recording",
          keywords: "unpause start",
          failure: "resume",
          run: onResume,
        });
      } else {
        for (const choice of PAUSE_CHOICES) {
          all.push({
            id: `action-pause-${choice.id}`,
            group: "Actions",
            label: choice.command,
            failure: "pause",
            run: () => onPause(choice.minutes),
          });
        }
      }
    }
    all.push({
      id: "action-copy-setup",
      group: "Actions",
      label: "Copy setup prompt",
      detail: "A prompt that has your coding agent set up FailureMode",
      run: onCopySetupPrompt,
    });
    if (sections.some((s) => s.id === "guides")) {
      all.push({
        id: "action-open-guides",
        group: "Actions",
        label: "Open setup guides",
        run: () => onGoToSection("guides"),
      });
    }
    all.push({
      id: "action-theme",
      group: "Actions",
      label: theme === "dark" ? "Switch to light theme" : "Switch to dark theme",
      keywords: "switch theme appearance light dark",
      run: onToggleTheme,
    });

    const commands =
      tokens.length === 0
        ? all
        : all.filter((item) =>
            matches(`${item.group} ${item.label} ${item.detail ?? ""} ${item.keywords ?? ""}`, tokens),
          );

    const found: PaletteItem[] = [];
    if (tokens.length > 0) {
      const runMatches = runs.filter((r) =>
        matches(`${r.run_id} ${r.identity.agent_id}`, tokens),
      );
      for (const run of runMatches.slice(0, RESULT_LIMIT)) found.push(runItem(run, onOpenRun));
      if (lookup?.kind === "run" && lookup.status === "found" && lookup.id === pastedRunId) {
        found.push(runItem(lookup.run, onOpenRun));
      }

      if (canSearchIssues) {
        const issueMatches = issues.filter((issue) => {
          const notes = (escalations[issue.fingerprint] ?? []).map((n) => n.note ?? "").join(" ");
          return matches(
            `${issue.fingerprint} ${issue.agent_id} ${issue.offending_tool} ${issue.primary_failure_code ?? ""} ${issue.operator_summary} ${notes}`,
            tokens,
          );
        });
        for (const issue of issueMatches.slice(0, RESULT_LIMIT)) {
          found.push(issueItem(issue, onOpenIssue));
        }
        if (lookup?.kind === "issue" && lookup.status === "found" && lookup.id === pastedIssueId) {
          found.push(issueItem(lookup.issue, onOpenIssue));
        }
      }
    }

    const ordered: PaletteItem[] = [];
    for (const group of GROUP_ORDER) {
      for (const item of [...commands, ...found]) {
        if (item.group === group) ordered.push(item);
      }
    }
    return ordered;
  }, [
    trimmed,
    sections,
    runs,
    issues,
    escalations,
    canSearchIssues,
    capture,
    theme,
    lookup,
    pastedRunId,
    pastedIssueId,
    onGoToSection,
    onOpenRun,
    onOpenIssue,
    onPause,
    onResume,
    onCopySetupPrompt,
    onToggleTheme,
  ]);

  useEffect(() => {
    setActiveIndex(0);
  }, [trimmed, items.length]);

  useEffect(() => {
    if (!open) return;
    listRef.current
      ?.querySelector<HTMLElement>(`#palette-option-${activeIndex}`)
      ?.scrollIntoView({ block: "nearest" });
  }, [activeIndex, open]);

  if (!open) return null;

  const choose = async (item: PaletteItem | undefined) => {
    if (!item || busyId) return;
    setError(null);
    try {
      const result = item.run();
      if (result instanceof Promise) {
        setBusyId(item.id);
        await result;
      }
      onClose();
    } catch (err) {
      setBusyId(null);
      setError(
        item.failure
          ? actionErrorText(item.failure, err)
          : err instanceof Error
            ? err.message
            : "That did not work. Try again.",
      );
    }
  };

  const handleKeyDown = (event: React.KeyboardEvent<HTMLDivElement>) => {
    if (event.key === "Escape") {
      event.preventDefault();
      event.stopPropagation();
      onClose();
      return;
    }
    if (event.key === "Tab") {
      // Keep the keyboard inside the palette: Tab moves between its own controls only.
      const focusable = Array.from(
        dialogRef.current?.querySelectorAll<HTMLElement>("input, button:not([disabled])") ?? [],
      );
      if (focusable.length === 0) return;
      const current = focusable.indexOf(document.activeElement as HTMLElement);
      const step = event.shiftKey ? -1 : 1;
      const next = focusable[(current + step + focusable.length) % focusable.length];
      event.preventDefault();
      next.focus();
      return;
    }
    if (items.length === 0) return;
    if (event.key === "ArrowDown") {
      event.preventDefault();
      setActiveIndex((index) => (index + 1) % items.length);
    } else if (event.key === "ArrowUp") {
      event.preventDefault();
      setActiveIndex((index) => (index - 1 + items.length) % items.length);
    } else if (event.key === "Home") {
      event.preventDefault();
      setActiveIndex(0);
    } else if (event.key === "End") {
      event.preventDefault();
      setActiveIndex(items.length - 1);
    } else if (event.key === "Enter" && document.activeElement === inputRef.current) {
      event.preventDefault();
      void choose(items[activeIndex]);
    }
  };

  let status: string | null = null;
  if (lookup?.status === "loading") {
    status = lookup.kind === "run" ? "Looking for this run…" : "Looking for this issue…";
  } else if (lookup?.status === "missing") {
    status =
      lookup.kind === "run"
        ? "No run with this ID is here. It may have been removed by retention, or belong to another department."
        : "No issue with this ID is here. It may belong to another department.";
  } else if (lookup?.status === "error") {
    status = "FailureMode could not look this up. Check that it is running, then try again.";
  } else if (items.length === 0) {
    status = `Nothing matches "${trimmed}". Try a run ID, an agent, an issue ID, a tool or words from a note.`;
  }

  const groups = GROUP_ORDER.map((group) => ({
    group,
    entries: items
      .map((item, index) => ({ item, index }))
      .filter((entry) => entry.item.group === group),
  })).filter((section) => section.entries.length > 0);

  return (
    <div
      className="modal-backdrop palette-backdrop"
      onMouseDown={(event) => {
        if (event.target === event.currentTarget) onClose();
      }}
    >
      <div
        ref={dialogRef}
        className="palette"
        role="dialog"
        aria-modal="true"
        aria-label="Search and commands"
        data-testid="command-palette"
        onKeyDown={handleKeyDown}
      >
        <div className="palette-input-row">
          <SearchIcon size={16} />
          <input
            ref={inputRef}
            type="text"
            className="palette-input"
            role="combobox"
            aria-expanded="true"
            aria-controls="palette-list"
            aria-autocomplete="list"
            aria-activedescendant={items.length > 0 ? `palette-option-${activeIndex}` : undefined}
            aria-label="Search runs, issues and commands"
            placeholder="Search runs, issues and commands"
            autoComplete="off"
            spellCheck={false}
            value={query}
            onChange={(event) => {
              setQuery(event.target.value);
              setError(null);
            }}
          />
          <button type="button" className="palette-close" onClick={onClose} aria-label="Close search">
            <span className="palette-close-key">Esc</span>
            <span className="palette-close-word">Close</span>
          </button>
        </div>

        <div id="palette-list" ref={listRef} className="palette-list" role="listbox" aria-label="Results">
          {groups.map((section) => {
            const headingId = `palette-group-${section.group.replace(/\s+/g, "-").toLowerCase()}`;
            return (
              <div key={section.group} role="group" aria-labelledby={headingId} className="palette-group">
                <div id={headingId} className="palette-group-label">
                  {section.group}
                </div>
                {section.entries.map(({ item, index }) => (
                  <div
                    key={item.id}
                    id={`palette-option-${index}`}
                    role="option"
                    aria-selected={index === activeIndex}
                    aria-disabled={busyId !== null && busyId !== item.id ? true : undefined}
                    className={`palette-option ${item.stacked ? "palette-option-stacked" : ""} ${index === activeIndex ? "active" : ""}`}
                    title={[item.label, item.detail, item.tail].filter(Boolean).join(" · ")}
                    onMouseMove={() => setActiveIndex(index)}
                    onMouseDown={(event) => event.preventDefault()}
                    onClick={() => void choose(item)}
                  >
                    <span className="palette-option-label">{item.label}</span>
                    {busyId === item.id ? (
                      <span className="palette-option-detail">Working…</span>
                    ) : (
                      <>
                        {item.detail && <span className="palette-option-detail">{item.detail}</span>}
                        {item.tail && (
                          <span className="palette-option-tail">
                            {item.stacked ? item.tail : `· ${item.tail}`}
                          </span>
                        )}
                      </>
                    )}
                  </div>
                ))}
              </div>
            );
          })}
        </div>

        {status && (
          <p className="palette-status" role="status" data-testid="palette-status">
            {status}
          </p>
        )}
        {error && (
          <p className="palette-status palette-error" role="alert" data-testid="palette-error">
            {error}
          </p>
        )}

        <div className="palette-foot" aria-hidden="true">
          <span>
            <kbd>↑</kbd> <kbd>↓</kbd> to move
          </span>
          <span>
            <kbd>Enter</kbd> to choose
          </span>
          <span>
            <kbd>Esc</kbd> to close
          </span>
        </div>
      </div>
    </div>
  );
};
