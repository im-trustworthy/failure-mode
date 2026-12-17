import React, { useCallback, useEffect, useLayoutEffect, useMemo, useRef, useState } from "react";
import {
  ApiError,
  checkApiKey,
  getCapture,
  getDailyStats,
  getFleetSummary,
  getHealth,
  getRunDetail,
  getSession,
  getSettings,
  getStoredApiKey,
  getSystemProblems,
  listAudit,
  listContracts,
  listIssues,
  listRuns,
  listSuppressions,
  pauseCapture,
  resumeCapture,
  setStoredApiKey,
  triggerSync,
} from "./api";
import { AccessView } from "./components/AccessView";
import { ApiKeyModal } from "./components/ApiKeyModal";
import { AuditView } from "./components/AuditView";
import { CommandPalette, type PaletteSection } from "./components/CommandPalette";
import { EngineeringView } from "./components/EngineeringView";
import { defaultPathId, GuidesView } from "./components/GuidesView";
import { FleetContractsView } from "./components/FleetContractsView";
import {
  AlertTriangleIcon,
  CloseIcon,
  KeyIcon,
  PanelLeftIcon,
  SearchIcon,
} from "./components/Icons";
import { IssuesTriageView } from "./components/IssuesTriageView";
import { OperatorView } from "./components/OperatorView";
import { RedactionView } from "./components/RedactionView";
import { SettingsView } from "./components/SettingsView";
import { Sidebar, type AudienceMode, type NavSection } from "./components/Sidebar";
import { SystemBanner, type SystemNotice } from "./components/SystemBanner";
import { applyTheme, readTheme, type ThemeMode } from "./theme";
import { actionErrorText, pausedBannerText, pausedToastText } from "./utils/capture";
import { copyToClipboard } from "./utils/format";
import { KEY_NEEDED, KEY_NO_ACCESS, keyProblem, type KeyProblem } from "./utils/keyProblem";
import {
  buildSearch,
  isNavSection,
  readLocation,
  RUN_ID_PATTERN,
  summaryFromDetail,
  type DashboardLocation,
} from "./utils/links";
import { SETUP_PATHS } from "./utils/setupPaths";
import { checkDailyStats, TREND_DAYS } from "./utils/trend";
import { workspaceOf } from "./utils/workspace";
import { portOf, servedAddress } from "./utils/serverAddress";
import { hasModelCritic } from "./utils/coverage";
import type {
  AuditListResponse,
  CaptureState,
  DailyStatsResponse,
  FleetSummary,
  HealthResponse,
  InboxEscalation,
  MissionContract,
  PublicIntegrationSettings,
  SessionResponse,
  RunDetailResponse,
  RunFeedback,
  RunSummary,
  SimilarGroup,
  SuppressionRule,
  SystemProblemsResponse,
  TrackedIssue,
} from "./types";

/**
 * A run or issue the address bar asked for and that is not on screen yet. "checking" means
 * the server is still being asked; "missing" and "error" get a message instead of a page.
 */
interface PendingLink {
  kind: "run" | "issue";
  id: string;
  /** Where a run opens: Run details, or its card on Run health. */
  to: "details" | "health";
  state: "checking" | "missing" | "error";
}

function linkFromLocation(loc: DashboardLocation): PendingLink | null {
  if (loc.run) {
    return {
      kind: "run",
      id: loc.run,
      to: loc.view === "operator" ? "health" : "details",
      state: "checking",
    };
  }
  if (loc.issue) return { kind: "issue", id: loc.issue, to: "details", state: "checking" };
  return null;
}

function sectionFromLocation(loc: DashboardLocation): NavSection | null {
  if (loc.run) return loc.view === "operator" ? "operator" : "engineering";
  if (loc.issue) return "issues";
  return loc.view;
}

function searchShortcutLabel(): string {
  try {
    return /Mac|iPhone|iPad/.test(navigator.platform || navigator.userAgent) ? "⌘K" : "Ctrl K";
  } catch {
    return "Ctrl K";
  }
}

interface ToastItem {
  id: number;
  message: string;
  tone: "success" | "error" | "info";
}

const SECTION_STORAGE_KEY = "failuremode_nav_section";
const AUDIENCE_STORAGE_KEY = "failuremode_audience";
const SIDEBAR_STORAGE_KEY = "failuremode_sidebar_collapsed";
const SYSTEM_PROBLEMS_POLL_MS = 20000;

const SECTION_LABEL: Record<NavSection, string> = {
  operator: "Run health",
  issues: "Inbox",
  engineering: "Runs",
  contracts: "Fleet",
  audit: "Audit",
  settings: "Settings",
  access: "Access",
  redaction: "Redaction",
  guides: "Setup guides",
};

const PERSONAL_SECTIONS: NavSection[] = [
  "operator",
  "issues",
  "engineering",
  "contracts",
  "redaction",
  "settings",
  "guides",
];

const PERSONAL_SECTION_LABEL: Partial<Record<NavSection, string>> = {
  engineering: "Run details",
  contracts: "Agents",
};

const ENGINEERING_SECTIONS: NavSection[] = [
  "issues",
  "engineering",
  "contracts",
  "audit",
  "settings",
  "access",
  "redaction",
];

function audienceForSection(view: NavSection | null): AudienceMode | null {
  if (view === null || view === "guides") return null;
  return view === "operator" ? "operator" : "engineering";
}

function initialAudience(): AudienceMode {
  return audienceForSection(sectionFromLocation(readLocation())) ?? readSavedAudience() ?? "operator";
}

function readSavedAudience(): AudienceMode | null {
  try {
    const saved = localStorage.getItem(AUDIENCE_STORAGE_KEY);
    if (saved === "operator" || saved === "engineering") return saved;
  } catch {
    // Ignore storage errors.
  }
  return null;
}

function readDesktopSidebarCollapsed(): boolean {
  try {
    return localStorage.getItem(SIDEBAR_STORAGE_KEY) === "1";
  } catch {
    return false;
  }
}

function initialSection(): NavSection {
  const linked = sectionFromLocation(readLocation());
  if (linked) return linked;
  try {
    const saved = localStorage.getItem(SECTION_STORAGE_KEY);
    if (isNavSection(saved)) return saved;
  } catch {
    // Ignore storage errors.
  }
  return "operator";
}

export const App: React.FC = () => {
  const [section, setSection] = useState<NavSection>(initialSection);
  const [theme, setTheme] = useState<ThemeMode>(readTheme);
  const [session, setSession] = useState<SessionResponse | null>(null);
  const [audience, setAudience] = useState<AudienceMode>(initialAudience);
  const [sidebarCollapsed, setSidebarCollapsed] = useState<boolean>(readDesktopSidebarCollapsed);
  const [health, setHealth] = useState<HealthResponse | null>(null);
  const [healthError, setHealthError] = useState<string | null>(null);

  const [runs, setRuns] = useState<RunSummary[]>([]);
  const [fleet, setFleet] = useState<FleetSummary | null>(null);
  const [contracts, setContracts] = useState<MissionContract[]>([]);
  const [issues, setIssues] = useState<TrackedIssue[]>([]);
  const [escalations, setEscalations] = useState<Record<string, InboxEscalation[]>>({});
  const [needsAttention, setNeedsAttention] = useState<string[]>([]);
  const [similarGroups, setSimilarGroups] = useState<SimilarGroup[]>([]);
  const [suppressions, setSuppressions] = useState<SuppressionRule[]>([]);
  const [settings, setSettings] = useState<PublicIntegrationSettings | null>(null);
  const [systemProblems, setSystemProblems] = useState<SystemProblemsResponse | null>(null);
  const [statusFocusKey, setStatusFocusKey] = useState<number>(0);

  const [audit, setAudit] = useState<AuditListResponse | null>(null);
  const [auditLimit, setAuditLimit] = useState<number>(100);
  const auditLimitRef = useRef<number>(100);
  const [auditLoading, setAuditLoading] = useState<boolean>(false);
  const [auditError, setAuditError] = useState<string | null>(null);

  const [detailsCache, setDetailsCache] = useState<Record<string, RunDetailResponse>>({});

  // What is open, so the address bar can say it and a link can ask for it.
  const [link, setLink] = useState<PendingLink | null>(() => linkFromLocation(readLocation()));
  const [linkAttempt, setLinkAttempt] = useState<number>(0);
  const [selectedRunId, setSelectedRunId] = useState<string | null>(null);
  const [focusRunId, setFocusRunId] = useState<string | null>(null);
  const [extraRun, setExtraRun] = useState<RunSummary | null>(null);
  const [runRevealKey, setRunRevealKey] = useState<number>(0);
  const [selectedIssueFp, setSelectedIssueFp] = useState<string | null>(null);
  const [activeIssueFp, setActiveIssueFp] = useState<string | null>(null);
  const [issueRevealKey, setIssueRevealKey] = useState<number>(0);
  const navIntentRef = useRef<"push" | "replace">("replace");
  const linkSeqRef = useRef<number>(0);

  // The page scrolls inside the workspace, not the window, so the browser does not keep its
  // place. A section opens at the top. Back and Forward return to where it was left.
  const shellRef = useRef<HTMLDivElement | null>(null);
  const shownSectionRef = useRef<NavSection | null>(null);
  const scrollBySectionRef = useRef<Partial<Record<NavSection, number>>>({});
  const restoreScrollRef = useRef<NavSection | null>(null);
  const shownSection = link ? null : section;
  useLayoutEffect(() => {
    shownSectionRef.current = shownSection;
    const shell = shellRef.current;
    if (!shell || !shownSection) return;
    const restore = restoreScrollRef.current === shownSection;
    restoreScrollRef.current = null;
    shell.scrollTop = restore ? (scrollBySectionRef.current[shownSection] ?? 0) : 0;
  }, [shownSection]);
  const rememberScroll = useCallback((event: React.UIEvent<HTMLDivElement>) => {
    if (event.target !== event.currentTarget || !shownSectionRef.current) return;
    scrollBySectionRef.current[shownSectionRef.current] = event.currentTarget.scrollTop;
  }, []);

  const [capture, setCapture] = useState<CaptureState | null>(null);
  const [resumeBusy, setResumeBusy] = useState<boolean>(false);
  const [resumeError, setResumeError] = useState<string | null>(null);
  const captureSupportedRef = useRef<boolean>(true);
  const healthRef = useRef<HealthResponse | null>(null);

  const [daily, setDaily] = useState<DailyStatsResponse | null>(null);
  const [dailyFailed, setDailyFailed] = useState<boolean>(false);
  const dailySupportedRef = useRef<boolean>(true);

  const [paletteOpen, setPaletteOpen] = useState<boolean>(false);
  const searchShortcut = useMemo(searchShortcutLabel, []);

  const [loading, setLoading] = useState<boolean>(true);
  const [isRefreshing, setIsRefreshing] = useState<boolean>(false);
  const [isSyncing, setIsSyncing] = useState<boolean>(false);

  const [apiKey, setApiKey] = useState<string>(() => getStoredApiKey());
  const [authModalOpen, setAuthModalOpen] = useState<boolean>(false);
  const [authBannerReason, setAuthBannerReason] = useState<string | null>(null);
  const [authDetail, setAuthDetail] = useState<string | null>(null);

  const [toasts, setToasts] = useState<ToastItem[]>([]);
  const seenFailuresRef = useRef<Set<string>>(new Set());
  const initialLoadDoneRef = useRef<boolean>(false);
  // Set further down, once the function that opens a run exists.
  const openRunFromNotificationRef = useRef<(runId: string) => void>(() => {});

  const notify = useCallback(
    (message: string, tone: "success" | "error" | "info" = "info") => {
      const id = Date.now() + Math.floor(Math.random() * 1000);
      setToasts((prev) => [...prev.slice(-3), { id, message, tone }]);
      window.setTimeout(() => {
        setToasts((prev) => prev.filter((t) => t.id !== id));
      }, 4500);
    },
    [],
  );

  const handleAuthError = useCallback((message: string) => {
    setAuthBannerReason(message);
    setAuthDetail(null);
    setAuthModalOpen(true);
  }, []);

  useEffect(() => {
    applyTheme(theme);
  }, [theme]);

  const handleAudienceChange = useCallback((next: AudienceMode) => {
    navIntentRef.current = "push";
    setLink(null);
    setFocusRunId(null);
    setAudience(next);
    try {
      localStorage.setItem(AUDIENCE_STORAGE_KEY, next);
    } catch {
      // Ignore storage errors.
    }
    setSection((current) => {
      if (current === "guides") return "guides";
      if (next === "operator") return "operator";
      if (current === "operator" || current === "access" || current === "redaction") return "issues";
      return current;
    });
  }, []);

  const workspace = useMemo(() => workspaceOf(health), [health]);
  const personal = workspace === "personal";

  useEffect(() => {
    if (!session) return;
    if (personal) {
      if (!PERSONAL_SECTIONS.includes(section)) setSection("operator");
      return;
    }
    const engineeringOk = session.access.engineering;
    const adminOk = session.access.admin;
    const guidesOk =
      section === "guides" &&
      (audience === "operator" ? session.access.operator : engineeringOk);
    const allowed =
      guidesOk ||
      (audience === "operator"
        ? section === "operator" && session.access.operator
        : engineeringOk &&
          ENGINEERING_SECTIONS.includes(section) &&
          ((section !== "access" && section !== "redaction") || adminOk));
    if (!allowed) {
      setSection(audience === "engineering" && engineeringOk ? "issues" : "operator");
    }
  }, [audience, personal, section, session]);

  const toggleSidebar = useCallback(() => {
    setSidebarCollapsed((prev) => {
      const next = !prev;
      try {
        localStorage.setItem(SIDEBAR_STORAGE_KEY, next ? "1" : "0");
      } catch {
        // Ignore storage errors.
      }
      return next;
    });
  }, []);

  const handleSelectSection = useCallback((next: NavSection) => {
    navIntentRef.current = "push";
    setLink(null);
    setFocusRunId(null);
    setSection(next);
    try {
      localStorage.setItem(SECTION_STORAGE_KEY, next);
    } catch {
      // Ignore storage errors.
    }
  }, []);

  // What FailureMode itself is failing to do. The dashboard route gives the full list; if this
  // key cannot read it, the open health check still says whether anything is wrong.
  const refreshSystemProblems = useCallback(async () => {
    // A hub that asks for a key turns the dashboard route down until one is entered, so the
    // open health check is asked straight away. That keeps a 401 out of the console.
    const keyMissing = Boolean(healthRef.current?.auth_required) && !getStoredApiKey();
    if (!keyMissing) {
      try {
        setSystemProblems(await getSystemProblems());
        return;
      } catch {
        // Fall through to the health check.
      }
    }
    try {
      const snapshot = await getHealth();
      setSystemProblems({
        active: snapshot.system_problems ?? [],
        recently_resolved: snapshot.system_problems_recently_resolved ?? [],
      });
    } catch {
      // The "cannot connect" banner already covers a server that is down.
    }
  }, []);

  // Whether recording is paused. Only a companion can pause, so a hub is never asked. A
  // server that does not know the route simply has no pause to show.
  const refreshCapture = useCallback(async () => {
    if (healthRef.current?.mode !== "local" || !captureSupportedRef.current) {
      setCapture(null);
      return;
    }
    try {
      const state = await getCapture();
      setCapture(state.available ? state : null);
    } catch (err) {
      if (err instanceof ApiError && err.status >= 400 && err.status < 500) {
        setCapture(null);
        if (err.status === 404 || err.status === 405) captureSupportedRef.current = false;
      }
      // Anything else leaves the last confirmed state in place until the server answers.
    }
  }, []);

  useEffect(() => {
    const timer = window.setInterval(() => {
      void refreshSystemProblems();
      void refreshCapture();
    }, SYSTEM_PROBLEMS_POLL_MS);
    // Someone may have paused from a terminal while this tab was in the background.
    const onVisible = () => {
      if (document.visibilityState === "visible") void refreshCapture();
    };
    document.addEventListener("visibilitychange", onVisible);
    return () => {
      window.clearInterval(timer);
      document.removeEventListener("visibilitychange", onVisible);
    };
  }, [refreshSystemProblems, refreshCapture]);

  // A timed pause ends by itself. Ask again just after it should have, so the banner goes.
  const pausedUntil = capture?.paused ? capture.until : null;
  useEffect(() => {
    if (!pausedUntil) return;
    const endsAt = Date.parse(pausedUntil);
    if (!Number.isFinite(endsAt)) return;
    const wait = Math.min(Math.max(endsAt - Date.now(), 0) + 1500, 2 ** 31 - 1);
    const timer = window.setTimeout(() => void refreshCapture(), wait);
    return () => window.clearTimeout(timer);
  }, [pausedUntil, refreshCapture]);

  // Pause and resume show only what the server confirmed. A failure is thrown to the
  // control that was pressed, which shows it there.
  const pauseRecording = useCallback(
    async (minutes: number | null) => {
      const state = await pauseCapture(minutes);
      setCapture(state.available ? state : null);
      if (!state.available || !state.paused) {
        throw new Error("FailureMode did not confirm the pause");
      }
      setResumeError(null);
      notify(pausedToastText(state), "info");
    },
    [notify],
  );

  const resumeRecording = useCallback(async () => {
    const state = await resumeCapture();
    setCapture(state.available ? state : null);
    if (state.available && state.paused) {
      throw new Error("FailureMode did not confirm that recording is on again");
    }
    setResumeError(null);
    notify("Recording is on again.", "success");
  }, [notify]);

  const handleBannerResume = useCallback(async () => {
    setResumeBusy(true);
    setResumeError(null);
    try {
      await resumeRecording();
    } catch (err) {
      setResumeError(actionErrorText("resume", err));
    } finally {
      setResumeBusy(false);
    }
  }, [resumeRecording]);

  const fetchAudit = useCallback(async (limitValue: number) => {
    setAuditLoading(true);
    setAuditError(null);
    try {
      const res = await listAudit(limitValue);
      setAudit(res);
    } catch (err) {
      if (err instanceof ApiError && err.status === 401) {
        setAuditError("API key required to view the SHA-256 audit chain.");
      } else if (err instanceof ApiError && err.status === 403) {
        setAuditError(
          "Your current API key does not have Engineer scope required to inspect the audit log.",
        );
      } else {
        setAuditError(err instanceof Error ? err.message : "Failed to load audit chain.");
      }
    } finally {
      setAuditLoading(false);
    }
  }, []);

  const loadAll = useCallback(
    async (opts?: { clearCache?: boolean; silent?: boolean }) => {
      if (!opts?.silent) setIsRefreshing(true);
      if (opts?.clearCache) setDetailsCache({});

      // A key the server turned away. People see one plain sentence, never the server's own
      // words.
      let keyIssue: KeyProblem | null = null;
      const turnedAway = (err: ApiError): KeyProblem =>
        err.status === 401 && !getStoredApiKey()
          ? { text: KEY_NEEDED, detail: null }
          : keyProblem(err, healthRef.current?.mode === "server");

      let healthSnapshot: HealthResponse | null = null;
      try {
        healthSnapshot = await getHealth();
        healthRef.current = healthSnapshot;
        setHealth(healthSnapshot);
        setHealthError(null);
      } catch (err) {
        setHealthError(err instanceof Error ? err.message : "Could not reach FailureMode server");
      }

      let nextSession: SessionResponse | null = null;
      if (healthSnapshot?.auth_required && !getStoredApiKey()) {
        // The health check already says a key is needed, and none is saved: ask for one
        // without a request the server would turn down.
        keyIssue = { text: KEY_NEEDED, detail: null };
      } else {
        try {
          nextSession = await getSession();
        } catch (err) {
          // 429 is the server refusing more tries after too many wrong keys.
          if (err instanceof ApiError && (err.status === 401 || err.status === 429)) {
            keyIssue = turnedAway(err);
          }
        }
      }
      if (!nextSession && healthSnapshot && !healthSnapshot.auth_required && !keyIssue) {
        nextSession = {
          auth_required: false,
          authenticated: false,
          actor: "local",
          department_id: null,
          scopes: ["admin"],
          access: {
            operator: true,
            engineering: true,
            admin: true,
            ingest: true,
            sync: true,
          },
        };
      }
      setSession(nextSession);

      const canOperator = nextSession?.access.operator ?? false;
      const canEngineering = nextSession?.access.engineering ?? false;
      if (nextSession && !canOperator) setRuns([]);
      if (nextSession && !canEngineering) {
        setFleet(null);
        setContracts([]);
        setIssues([]);
        setSuppressions([]);
        setSettings(null);
        setAudit(null);
      }
      if (nextSession && !canEngineering) {
        setAudience("operator");
      } else if (nextSession && !canOperator && canEngineering) {
        setAudience("engineering");
      }

      void refreshCapture();

      const [runsRes, fleetRes, contractsRes, issuesRes, suppressionsRes, settingsRes, dailyRes] =
        await Promise.allSettled([
          canOperator ? listRuns({ limit: 200 }) : Promise.reject(new Error("skip")),
          canEngineering ? getFleetSummary() : Promise.reject(new Error("skip")),
          canEngineering ? listContracts() : Promise.reject(new Error("skip")),
          canEngineering ? listIssues() : Promise.reject(new Error("skip")),
          canEngineering ? listSuppressions() : Promise.reject(new Error("skip")),
          canEngineering ? getSettings() : Promise.reject(new Error("skip")),
          canOperator && dailySupportedRef.current
            ? getDailyStats(TREND_DAYS)
            : Promise.reject(new Error("skip")),
        ]);

      // The trend is extra. A server without the route shows no trend, and no error.
      if (dailyRes.status === "fulfilled") {
        const checked = checkDailyStats(dailyRes.value);
        setDaily(checked);
        setDailyFailed(checked === null);
      } else if (dailyRes.reason instanceof ApiError) {
        setDaily(null);
        const status = dailyRes.reason.status;
        if (status === 404 || status === 405) dailySupportedRef.current = false;
        setDailyFailed(status >= 500);
      } else if (!canOperator || !dailySupportedRef.current) {
        setDaily(null);
        setDailyFailed(false);
      } else {
        setDaily(null);
        setDailyFailed(true);
      }

      let nextSettings: PublicIntegrationSettings | null = null;
      if (settingsRes.status === "fulfilled") {
        nextSettings = settingsRes.value;
        setSettings(settingsRes.value);
      }

      if (runsRes.status === "fulfilled") {
        const fetchedRuns = runsRes.value.runs;
        setRuns(fetchedRuns);

        // Quiet desktop notification watcher (strictly OFF by default; fires only when enabled in Settings)
        if (initialLoadDoneRef.current && nextSettings?.desktop_notifications_enabled) {
          for (const r of fetchedRuns) {
            if (r.verdict_status === "silent_failure" && !seenFailuresRef.current.has(r.run_id)) {
              if (typeof Notification !== "undefined" && Notification.permission === "granted") {
                const notice = new Notification(`FailureMode: ${r.identity.agent_id}`, {
                  body: r.operator_what_happened,
                });
                // Only when the person switched it on in Settings: a click shows the run.
                if (nextSettings.notification_click_opens_run) {
                  const runId = r.run_id;
                  notice.onclick = () => {
                    window.focus();
                    openRunFromNotificationRef.current(runId);
                    notice.close();
                  };
                }
              }
            }
          }
        }
        for (const r of fetchedRuns) {
          if (r.verdict_status === "silent_failure") {
            seenFailuresRef.current.add(r.run_id);
          }
        }
        initialLoadDoneRef.current = true;
      } else if (runsRes.reason instanceof ApiError && runsRes.reason.status === 401) {
        keyIssue = turnedAway(runsRes.reason);
      }

      if (fleetRes.status === "fulfilled") {
        setFleet(fleetRes.value);
      } else if (fleetRes.reason instanceof ApiError && fleetRes.reason.status === 401) {
        keyIssue = keyIssue ?? turnedAway(fleetRes.reason);
      }

      if (contractsRes.status === "fulfilled") {
        setContracts(contractsRes.value.contracts);
      }
      if (issuesRes.status === "fulfilled") {
        setIssues(issuesRes.value.issues);
        setEscalations(issuesRes.value.escalations ?? {});
        setNeedsAttention(issuesRes.value.needs_attention ?? []);
        setSimilarGroups(issuesRes.value.similar_groups ?? []);
      }
      if (suppressionsRes.status === "fulfilled") {
        setSuppressions(suppressionsRes.value);
      }

      if (keyIssue) {
        setAuthBannerReason(keyIssue.text);
        setAuthDetail(keyIssue.detail);
        setAuthModalOpen(true);
      } else if (nextSession) {
        setAuthBannerReason(null);
        setAuthDetail(null);
      }

      if (canEngineering) {
        await fetchAudit(auditLimitRef.current);
      }

      void refreshSystemProblems();

      setLoading(false);
      setIsRefreshing(false);
    },
    [fetchAudit, refreshCapture, refreshSystemProblems],
  );

  useEffect(() => {
    void loadAll();
  }, [loadAll]);

  const waitingForFirstRun = !loading && runs.length === 0 && workspace !== "hub" && !healthError;
  // A hub that needs a key shows nothing behind the sign-in until a key is accepted: not
  // "Connected", and not an empty list that reads as "no runs yet".
  const signedOut =
    workspace === "hub" && Boolean(health?.auth_required) && (!apiKey || Boolean(authBannerReason));
  useEffect(() => {
    if (!waitingForFirstRun) return;
    const timer = window.setInterval(() => {
      void loadAll({ silent: true });
    }, 5000);
    return () => window.clearInterval(timer);
  }, [waitingForFirstRun, loadAll]);

  const openIssueCount = useMemo(
    () => issues.filter((i) => i.status === "open").length,
    [issues],
  );
  const silentFailureCount = useMemo(
    () => runs.filter((r) => r.verdict_status === "silent_failure").length,
    [runs],
  );

  const handleCacheDetail = useCallback((runId: string, detail: RunDetailResponse) => {
    setDetailsCache((prev) => ({ ...prev, [runId]: detail }));
  }, []);

  // A run opened by ID that is not among the loaded runs is added to the lists, so it has
  // a row in Run details and a card on Run health like any other run.
  const visibleRuns = useMemo(
    () =>
      extraRun && !runs.some((r) => r.run_id === extraRun.run_id) ? [extraRun, ...runs] : runs,
    [extraRun, runs],
  );
  const runsRef = useRef<RunSummary[]>(visibleRuns);
  runsRef.current = visibleRuns;
  const issuesRef = useRef<TrackedIssue[]>(issues);
  issuesRef.current = issues;

  const applyIssueList = useCallback((res: Awaited<ReturnType<typeof listIssues>>) => {
    setIssues(res.issues);
    setEscalations(res.escalations ?? {});
    setNeedsAttention(res.needs_attention ?? []);
    setSimilarGroups(res.similar_groups ?? []);
  }, []);

  /** The run with this ID, from the loaded list or the server. Null when it is not there. */
  const lookupRun = useCallback(
    async (runId: string): Promise<RunSummary | null> => {
      const loaded = runsRef.current.find((r) => r.run_id === runId);
      if (loaded) return loaded;
      // Anything that is not shaped like a run ID cannot be a run, so the server is not asked.
      if (!RUN_ID_PATTERN.test(runId)) return null;
      try {
        const detail = await getRunDetail(runId);
        handleCacheDetail(runId, detail);
        return summaryFromDetail(detail);
      } catch (err) {
        if (err instanceof ApiError && err.status !== 401 && err.status >= 400 && err.status < 500) {
          return null;
        }
        throw err;
      }
    },
    [handleCacheDetail],
  );

  /** The issue with this ID, from the loaded Inbox or a fresh copy of it. */
  const lookupIssue = useCallback(
    async (fingerprint: string): Promise<TrackedIssue | null> => {
      const loaded = issuesRef.current.find((i) => i.fingerprint === fingerprint);
      if (loaded) return loaded;
      try {
        const res = await listIssues();
        applyIssueList(res);
        return res.issues.find((i) => i.fingerprint === fingerprint) ?? null;
      } catch (err) {
        if (err instanceof ApiError && err.status !== 401 && err.status >= 400 && err.status < 500) {
          return null;
        }
        throw err;
      }
    },
    [applyIssueList],
  );

  // Open what the address bar asked for, once this person's access is known. A key prompt
  // leaves the link waiting: it opens after the key is entered.
  useEffect(() => {
    if (!link || link.state !== "checking") return;
    if (loading || isRefreshing || !session) return;
    const seq = ++linkSeqRef.current;
    const target = link;
    const current = () => linkSeqRef.current === seq;
    const canDetails = personal || session.access.engineering;

    void (async () => {
      try {
        if (target.kind === "run") {
          const run = session.access.operator ? await lookupRun(target.id) : null;
          if (!current()) return;
          if (!run) {
            setLink({ ...target, state: "missing" });
            return;
          }
          if (!runsRef.current.some((r) => r.run_id === run.run_id)) setExtraRun(run);
          if (target.to === "details" && canDetails) {
            if (!personal) setAudience("engineering");
            setSection("engineering");
            setSelectedRunId(run.run_id);
            setFocusRunId(null);
            setRunRevealKey((key) => key + 1);
          } else {
            if (!personal) setAudience("operator");
            setSection("operator");
            setFocusRunId(run.run_id);
          }
          setLink(null);
          return;
        }

        const issue = canDetails ? await lookupIssue(target.id) : null;
        if (!current()) return;
        if (!issue) {
          setLink({ ...target, state: "missing" });
          return;
        }
        if (!personal) setAudience("engineering");
        setSection("issues");
        setSelectedIssueFp(issue.fingerprint);
        setIssueRevealKey((key) => key + 1);
        setLink(null);
      } catch (err) {
        if (!current()) return;
        if (err instanceof ApiError && err.status === 401) {
          handleAuthError("Enter your API key to open this link.");
          return;
        }
        setLink({ ...target, state: "error" });
      }
    })();
  }, [link, linkAttempt, loading, isRefreshing, session, personal, lookupRun, lookupIssue, handleAuthError]);

  // Keep the address bar on what is open, so copying it or reloading comes back here.
  // Moving to another page adds a history entry; picking a row inside a page does not.
  const urlRunId =
    section === "engineering" ? selectedRunId : section === "operator" ? focusRunId : null;
  const urlIssueId = section === "issues" ? activeIssueFp : null;
  useEffect(() => {
    if (loading || !session || link) return;
    const next = `${window.location.pathname}${buildSearch({
      section,
      runId: urlRunId,
      issueId: urlIssueId,
    })}`;
    const shown = `${window.location.pathname}${window.location.search}`;
    if (next !== shown) {
      if (navIntentRef.current === "push") {
        window.history.pushState(null, "", next);
      } else {
        window.history.replaceState(null, "", next);
      }
    }
    navIntentRef.current = "replace";
  }, [loading, session, link, section, urlRunId, urlIssueId]);

  // Back and Forward: show what that address names.
  useEffect(() => {
    const onPopState = () => {
      const loc = readLocation();
      const nextLink = linkFromLocation(loc);
      navIntentRef.current = "replace";
      setFocusRunId(null);
      if (nextLink) {
        restoreScrollRef.current = null;
        setLink(nextLink);
        setLinkAttempt((n) => n + 1);
        return;
      }
      setLink(null);
      const view = loc.view ?? "operator";
      restoreScrollRef.current = view;
      const nextAudience = audienceForSection(view);
      if (nextAudience) setAudience(nextAudience);
      setSection(view);
    };
    window.addEventListener("popstate", onPopState);
    return () => window.removeEventListener("popstate", onPopState);
  }, []);

  const openRunFromSearch = useCallback(
    (runId: string) => {
      navIntentRef.current = "push";
      setLink({
        kind: "run",
        id: runId,
        to: personal || audience === "engineering" ? "details" : "health",
        state: "checking",
      });
      setLinkAttempt((n) => n + 1);
    },
    [audience, personal],
  );

  useEffect(() => {
    openRunFromNotificationRef.current = openRunFromSearch;
  }, [openRunFromSearch]);

  const openRunDetails = useCallback((runId: string) => {
    navIntentRef.current = "push";
    setLink({ kind: "run", id: runId, to: "details", state: "checking" });
    setLinkAttempt((n) => n + 1);
  }, []);

  const openIssueFromSearch = useCallback((fingerprint: string) => {
    navIntentRef.current = "push";
    setLink({ kind: "issue", id: fingerprint, to: "details", state: "checking" });
    setLinkAttempt((n) => n + 1);
  }, []);

  const handleSelectRun = useCallback((runId: string | null) => {
    setSelectedRunId(runId);
  }, []);

  const handleSelectIssue = useCallback((fingerprint: string) => {
    setSelectedIssueFp(fingerprint);
  }, []);

  const handleFeedbackRecorded = useCallback((runId: string, feedback: RunFeedback) => {
    setDetailsCache((prev) => {
      const existing = prev[runId];
      if (!existing) return prev;
      return {
        ...prev,
        [runId]: {
          ...existing,
          feedback: [feedback, ...existing.feedback],
        },
      };
    });
    setRuns((prev) =>
      prev.map((r) =>
        r.run_id === runId ? { ...r, feedback_count: r.feedback_count + 1 } : r,
      ),
    );
  }, []);

  const handleContractSaved = useCallback(
    (saved: MissionContract) => {
      setContracts((prev) => {
        const idx = prev.findIndex(
          (c) => c.agent_id === saved.agent_id && c.department === saved.department,
        );
        if (idx >= 0) {
          const next = [...prev];
          next[idx] = saved;
          return next;
        }
        return [...prev, saved].sort((a, b) => a.agent_id.localeCompare(b.agent_id));
      });
      void fetchAudit(auditLimit);
    },
    [auditLimit, fetchAudit],
  );

  const handleContractDeleted = useCallback(
    (removed: MissionContract) => {
      setContracts((prev) =>
        prev.filter(
          (c) => !(c.agent_id === removed.agent_id && c.department === removed.department),
        ),
      );
      void fetchAudit(auditLimit);
    },
    [auditLimit, fetchAudit],
  );

  const handleIssueUpdated = useCallback(
    (updated: TrackedIssue) => {
      setIssues((prev) =>
        prev.map((i) => (i.fingerprint === updated.fingerprint ? updated : i)),
      );
      void loadAll({ silent: true });
    },
    [loadAll],
  );

  const handleSuppressionDeleted = useCallback((id: string) => {
    setSuppressions((prev) => prev.filter((s) => s.id !== id));
  }, []);

  const handleAuditLimitChange = useCallback(
    (nextLimit: number) => {
      auditLimitRef.current = nextLimit;
      setAuditLimit(nextLimit);
      void fetchAudit(nextLimit);
    },
    [fetchAudit],
  );

  const canOpenSettings = personal || Boolean(session?.access.engineering);

  const openSettings = useCallback(() => {
    if (!personal && audience === "operator") {
      handleAudienceChange("engineering");
    }
    handleSelectSection("settings");
  }, [audience, handleAudienceChange, handleSelectSection, personal]);

  const openSystemStatus = useCallback(() => {
    openSettings();
    setStatusFocusKey((prev) => prev + 1);
  }, [openSettings]);

  const handleSyncNow = async () => {
    setIsSyncing(true);
    try {
      const report = await triggerSync();
      if (report.attempted === 0) {
        notify("Outbox is already up to date — no pending runs to sync.", "info");
      } else if (report.failed === 0) {
        notify(
          `Synced ${report.synced} of ${report.attempted} redacted ${report.attempted === 1 ? "run" : "runs"} to VPC Hub.`,
          "success",
        );
      } else {
        notify(
          `Sync completed with warnings: ${report.synced} synced, ${report.failed} failed (kept in outbox for retry).`,
          "error",
        );
      }
      await loadAll({ silent: true });
    } catch (err) {
      if (err instanceof ApiError && err.status === 401) {
        handleAuthError("API key required to trigger Local -> Hub sync.");
      } else {
        notify(err instanceof Error ? err.message : "Sync failed.", "error");
      }
    } finally {
      setIsSyncing(false);
    }
  };

  // Cmd+K on a Mac, Ctrl+K elsewhere. The key prompt keeps the keyboard while it is open.
  useEffect(() => {
    const onKeyDown = (event: KeyboardEvent) => {
      if (!(event.metaKey || event.ctrlKey) || event.altKey || event.shiftKey) return;
      if (event.key.toLowerCase() !== "k") return;
      event.preventDefault();
      if (authModalOpen) return;
      setPaletteOpen((open) => !open);
    };
    window.addEventListener("keydown", onKeyDown);
    return () => window.removeEventListener("keydown", onKeyDown);
  }, [authModalOpen]);

  const canEngineering = Boolean(session?.access.engineering);
  const canOperator = Boolean(session?.access.operator);
  const canAdmin = Boolean(session?.access.admin);

  // The same pages the sidebar offers for this workspace and audience, in the same order.
  const paletteSections = useMemo<PaletteSection[]>(() => {
    let ids: NavSection[];
    if (!session) {
      ids = [];
    } else if (personal) {
      ids = ["operator", "issues", "engineering", "guides", "contracts", "redaction", "settings"];
    } else if (audience === "operator") {
      ids = canOperator ? ["operator", "guides"] : [];
    } else if (canEngineering) {
      ids = ["issues", "engineering", "contracts", "audit"];
      if (canAdmin) ids.push("access", "redaction");
      ids.push("settings", "guides");
    } else {
      ids = [];
    }
    return ids.map((id) => ({
      id,
      label: (personal && PERSONAL_SECTION_LABEL[id]) || SECTION_LABEL[id],
    }));
  }, [audience, canAdmin, canEngineering, canOperator, personal, session]);

  const closePalette = useCallback(() => setPaletteOpen(false), []);

  const handleCopySetupPrompt = useCallback(() => {
    const pathId = defaultPathId(workspace, audience);
    const path = SETUP_PATHS.find((item) => item.id === pathId) ?? SETUP_PATHS[0];
    void copyToClipboard(path.agentPrompt).then((ok) => {
      if (ok) {
        notify("Prompt copied. Paste it into your coding agent.", "success");
      } else {
        notify("Could not copy to the clipboard.", "error");
      }
    });
  }, [audience, notify, workspace]);

  const toggleTheme = useCallback(() => {
    setTheme((current) => (current === "dark" ? "light" : "dark"));
  }, []);

  const systemNotices = useMemo<SystemNotice[]>(() => {
    if (!capture?.paused) return [];
    return [
      {
        id: "paused",
        text: pausedBannerText(capture),
        action: {
          label: "Resume",
          busyLabel: "Resuming…",
          busy: resumeBusy,
          onClick: () => void handleBannerResume(),
        },
        error: resumeError,
      },
    ];
  }, [capture, handleBannerResume, resumeBusy, resumeError]);

  const linkWord = link?.kind === "issue" ? "issue" : "run";
  // The Inbox is an Engineering screen, so an Operator-only key cannot open an issue link.
  const issueNeedsEngineering =
    link?.kind === "issue" &&
    link.state === "missing" &&
    !personal &&
    Boolean(session && !session.access.engineering);

  // A new key is checked before it is saved, so a key that does not work is explained in the
  // dialog where it was typed. The dialog closes only for a key that opens the dashboard.
  const handleSaveApiKey = async (newKey: string): Promise<KeyProblem | null> => {
    if (newKey) {
      try {
        const checked = await checkApiKey(newKey);
        if (checked.auth_required && !checked.access.operator && !checked.access.engineering) {
          return {
            text: KEY_NO_ACCESS,
            detail: `This key's grants: ${checked.scopes.join(", ") || "none"}. The dashboard needs Operator or Engineering.`,
          };
        }
      } catch (err) {
        return keyProblem(err, health?.mode === "server");
      }
    }
    setStoredApiKey(newKey);
    setApiKey(newKey);
    setAuthModalOpen(false);
    setAuthBannerReason(null);
    setAuthDetail(null);
    notify(newKey ? "API key saved for this session." : "API key cleared.", "info");
    void loadAll({ clearCache: true });
    return null;
  };

  const handleClearApiKey = () => {
    setStoredApiKey("");
    setApiKey("");
    setAuthModalOpen(false);
    notify("API key cleared from sessionStorage.", "info");
    void loadAll({ clearCache: true });
  };

  return (
    <div
      className={`app-shell sidebar-layout${sidebarCollapsed ? " sidebar-collapsed" : ""}`}
    >
      <Sidebar
        collapsed={sidebarCollapsed}
        personal={personal}
        audience={audience}
        onAudienceChange={handleAudienceChange}
        canSwitchAudience={Boolean(session?.access.engineering && session.access.operator)}
        canAdmin={Boolean(session?.access.admin)}
        departmentId={session?.department_id ?? null}
        theme={theme}
        onThemeChange={setTheme}
        activeSection={section}
        onSelectSection={handleSelectSection}
        openIssueCount={openIssueCount}
        silentFailureCount={silentFailureCount}
        health={health}
        healthError={healthError}
        hasApiKey={Boolean(apiKey)}
        signedOut={signedOut}
        isSyncing={isSyncing}
        isRefreshing={isRefreshing}
        onSyncNow={() => void handleSyncNow()}
        onOpenApiKey={() => setAuthModalOpen(true)}
        onRefresh={() => void loadAll({ clearCache: true })}
        onToggle={toggleSidebar}
        onOpenSearch={() => setPaletteOpen(true)}
        searchShortcut={searchShortcut}
      />

      <div className="workspace-shell" ref={shellRef} onScroll={rememberScroll}>
        <div className="workspace-chrome">
          {sidebarCollapsed && (
            <button
              type="button"
              className="sidebar-toggle"
              aria-controls="primary-sidebar"
              aria-expanded={false}
              aria-label="Show sidebar"
              onClick={toggleSidebar}
            >
              <PanelLeftIcon size={16} />
            </button>
          )}
          <span className="workspace-chrome-title">
            {(personal && PERSONAL_SECTION_LABEL[section]) || SECTION_LABEL[section]}
          </span>
          {sidebarCollapsed && (
            <button
              type="button"
              className="chrome-search"
              aria-haspopup="dialog"
              aria-keyshortcuts="Meta+K Control+K"
              onClick={() => setPaletteOpen(true)}
            >
              <SearchIcon size={14} />
              <span>Search</span>
              <kbd className="sidebar-search-kbd">{searchShortcut}</kbd>
            </button>
          )}
        </div>
        {healthError && (
          <div className="top-banner banner-crimson" role="alert">
            <AlertTriangleIcon size={16} />
            <span>
              Unable to connect to FailureMode server ({healthError}). Ensure{" "}
              <code>failuremode</code> is running on port{" "}
              <code>{portOf(workspace === "hub" ? window.location.origin : servedAddress())}</code>.
            </span>
          </div>
        )}

        {!healthError && (
          <SystemBanner
            problems={systemProblems?.active ?? []}
            notices={systemNotices}
            onOpenStatus={canOpenSettings ? openSystemStatus : undefined}
          />
        )}

        {authBannerReason && !healthError && (
          <div className="top-banner banner-amber" role="alert">
            <KeyIcon size={16} />
            <span>{authBannerReason}</span>
            <button
              type="button"
              className="btn btn-primary btn-xs"
              onClick={() => setAuthModalOpen(true)}
            >
              Enter API Key
            </button>
          </div>
        )}

        <main className="main-container workspace-main">
          {signedOut ? (
            <div className="empty-state-card" data-testid="signed-out">
              <h3>Sign in to see runs</h3>
              <p>
                This hub keeps its runs behind an API key. Enter the key an admin gave you to see
                them.
              </p>
              <button
                type="button"
                className="btn btn-primary btn-sm"
                onClick={() => setAuthModalOpen(true)}
              >
                Enter API Key
              </button>
            </div>
          ) : session && !session.access.operator && !session.access.engineering ? (
            <div className="empty-state-card">
              <h3>This key cannot open the dashboard</h3>
              <p>
                It can send or sync runs, but it does not include Operator or Engineering access.
                Ask an admin for the workspace that matches the work.
              </p>
            </div>
          ) : link ? (
            <div className="empty-state-card link-notice" data-testid="link-notice">
              {link.state === "checking" ? (
                <p role="status">
                  {session
                    ? `Opening the ${linkWord}…`
                    : authBannerReason
                      ? `The linked ${linkWord} opens after you enter your API key.`
                      : `Opening the ${linkWord}…`}
                </p>
              ) : (
                <>
                  <h3>
                    {issueNeedsEngineering
                      ? "This issue needs Engineering access"
                      : link.state === "missing"
                        ? `This ${linkWord} is not here`
                        : `This ${linkWord} could not be opened`}
                  </h3>
                  <p>
                    {issueNeedsEngineering
                      ? "This link points to an issue in the Engineering Inbox. Your API key does not include Engineering access. Ask an admin for a key that does."
                      : link.state === "missing"
                        ? personal
                          ? `This link points to ${link.kind === "issue" ? "an issue" : "a run"} that is not here (it may have been removed by retention, or it was recorded on another computer).`
                          : `This link points to ${link.kind === "issue" ? "an issue" : "a run"} that is not here (it may have been removed by retention, or belongs to another department).`
                        : "FailureMode did not answer when asked for it. Check that it is running, then try again."}
                  </p>
                  <code className="link-notice-id">{link.id}</code>
                  <div className="button-row link-notice-actions">
                    {link.state === "error" && (
                      <button
                        type="button"
                        className="btn btn-primary btn-sm"
                        onClick={() => {
                          setLink({ ...link, state: "checking" });
                          setLinkAttempt((n) => n + 1);
                        }}
                      >
                        Try again
                      </button>
                    )}
                    {paletteSections
                      .filter((item) =>
                        link.kind === "issue"
                          ? item.id === "issues" || item.id === "operator"
                          : item.id === "operator" || item.id === "engineering",
                      )
                      .map((item) => (
                        <button
                          key={item.id}
                          type="button"
                          className="btn btn-secondary btn-sm"
                          onClick={() => handleSelectSection(item.id)}
                        >
                          Go to {item.label}
                        </button>
                      ))}
                  </div>
                </>
              )}
            </div>
          ) : (
          <>
          {section === "operator" && (
            <OperatorView
              modelCritic={hasModelCritic(health?.critic_provider)}
              runs={visibleRuns}
              loading={loading}
              workspace={workspace}
              onRunsChanged={() => void loadAll({ silent: true })}
              onOpenGuides={() => handleSelectSection("guides")}
              onOpenSettings={canOpenSettings ? openSettings : undefined}
              onSystemChanged={() => void refreshSystemProblems()}
              detailsCache={detailsCache}
              onCacheDetail={handleCacheDetail}
              onFeedbackRecorded={handleFeedbackRecorded}
              onAuthError={handleAuthError}
              onNotify={notify}
              daily={daily}
              dailyFailed={dailyFailed}
              onOpenDetails={personal || canEngineering ? openRunDetails : undefined}
              focusRunId={focusRunId}
              onClearFocus={() => setFocusRunId(null)}
            />
          )}

          {section === "issues" && (
            <IssuesTriageView
              issues={issues}
              escalations={escalations}
              needsAttention={needsAttention}
              similarGroups={similarGroups}
              workspace={workspace}
              suppressions={suppressions}
              runs={visibleRuns}
              loading={loading}
              selectedFp={selectedIssueFp}
              onSelectIssue={handleSelectIssue}
              onActiveIssueChange={setActiveIssueFp}
              revealKey={issueRevealKey}
              onIssueUpdated={handleIssueUpdated}
              onSuppressionDeleted={handleSuppressionDeleted}
              onContractApplied={handleContractSaved}
              onAuthError={handleAuthError}
              onNotify={notify}
            />
          )}

          {section === "engineering" && (
            <EngineeringView
              modelCritic={hasModelCritic(health?.critic_provider)}
              workspace={workspace}
              allRuns={visibleRuns}
              fleet={fleet}
              loading={loading}
              detailsCache={detailsCache}
              onCacheDetail={handleCacheDetail}
              selectedRunId={selectedRunId}
              onSelectRun={handleSelectRun}
              revealKey={runRevealKey}
              onAuthError={handleAuthError}
              onNotify={notify}
            />
          )}

          {section === "contracts" && (
            <FleetContractsView
              fleet={fleet}
              contracts={contracts}
              onContractSaved={handleContractSaved}
              onContractDeleted={handleContractDeleted}
              onSelectAgentRuns={() => handleSelectSection("engineering")}
              onAuthError={handleAuthError}
              onNotify={notify}
            />
          )}

          {section === "audit" && (
            <AuditView
              audit={audit}
              loading={auditLoading}
              error={auditError}
              limit={auditLimit}
              onLimitChange={handleAuditLimitChange}
              onRefresh={() => void fetchAudit(auditLimit)}
              onNotify={notify}
            />
          )}

          {section === "settings" && (
            <SettingsView
              settings={settings}
              theme={theme}
              onThemeChange={setTheme}
              onSettingsUpdated={setSettings}
              systemProblems={systemProblems}
              statusFocusKey={statusFocusKey}
              onSystemChanged={() => void refreshSystemProblems()}
              workspace={workspace}
              departmentScope={session ? session.department_id ?? null : undefined}
              capture={capture}
              onPauseRecording={pauseRecording}
              onResumeRecording={resumeRecording}
              onNotify={notify}
            />
          )}

          {section === "redaction" && session?.access.admin && (
            <RedactionView onNotify={notify} />
          )}

          {section === "access" && session?.access.admin && (
            <AccessView
              lockedDepartment={session.department_id}
              onNotify={notify}
            />
          )}

          {section === "guides" && (
            <GuidesView
              audience={audience}
              workspace={workspace}
              showCommands={personal ? true : undefined}
              onNotify={notify}
            />
          )}
          </>
          )}
        </main>
      </div>

      <ApiKeyModal
        open={authModalOpen}
        currentKey={apiKey}
        authRequired={Boolean(health?.auth_required)}
        reason={authBannerReason}
        detail={authDetail}
        onSave={handleSaveApiKey}
        onClear={handleClearApiKey}
        onClose={() => setAuthModalOpen(false)}
      />

      <CommandPalette
        open={paletteOpen}
        onClose={closePalette}
        sections={paletteSections}
        runs={canOperator ? visibleRuns : []}
        issues={issues}
        escalations={escalations}
        canSearchIssues={personal || (canEngineering && audience === "engineering")}
        capture={capture}
        theme={theme}
        onGoToSection={handleSelectSection}
        onOpenRun={openRunFromSearch}
        onOpenIssue={openIssueFromSearch}
        onPause={pauseRecording}
        onResume={resumeRecording}
        onCopySetupPrompt={handleCopySetupPrompt}
        onToggleTheme={toggleTheme}
        lookupRun={lookupRun}
        lookupIssue={lookupIssue}
      />

      {toasts.length > 0 && (
        <div className="toast-stack" aria-live="polite">
          {toasts.map((t) => (
            <div key={t.id} className={`toast-card toast-${t.tone}`}>
              <span>{t.message}</span>
              <button
                type="button"
                className="toast-close"
                aria-label="Dismiss notification"
                onClick={() => setToasts((prev) => prev.filter((item) => item.id !== t.id))}
              >
                <CloseIcon size={14} />
              </button>
            </div>
          ))}
        </div>
      )}
    </div>
  );
};

export default App;
