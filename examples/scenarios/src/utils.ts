import type { FleetSummary, RecordedRunResult, RunFinishResult } from "@failuremode/sdk";

export interface HarnessConfig {
  localUrl: string;
  localApiKey?: string;
  hubUrl?: string;
  hubApiKey?: string;
  printEngineering: boolean;
  showHelp: boolean;
}

export interface ScenarioOutcome {
  id: string;
  name: string;
  transport: "native" | "otlp" | "sync";
  passed: boolean;
  status?: string;
  failureCodes?: string[];
  runId?: string;
  details: string;
  durationMs: number;
  error?: string;
}

export interface HealthResponse {
  status?: string;
  mode?: string;
  version?: string;
  sync_enabled?: boolean;
  critic_provider?: string;
  auth_required?: boolean;
}

const ANSI_RESET = "\x1b[0m";
const ANSI_BOLD = "\x1b[1m";
const ANSI_DIM = "\x1b[2m";
const ANSI_GREEN = "\x1b[32m";
const ANSI_RED = "\x1b[31m";
const ANSI_CYAN = "\x1b[36m";
const ANSI_YELLOW = "\x1b[33m";

export function useAnsiColor(): boolean {
  if (process.env.NO_COLOR !== undefined && process.env.NO_COLOR !== "") {
    return false;
  }
  return Boolean(process.stdout?.isTTY);
}

export function style(text: string, code: string): string {
  return useAnsiColor() ? `${code}${text}${ANSI_RESET}` : text;
}

export const COLORS = {
  bold: ANSI_BOLD,
  dim: ANSI_DIM,
  green: ANSI_GREEN,
  red: ANSI_RED,
  cyan: ANSI_CYAN,
  yellow: ANSI_YELLOW,
} as const;

function nonEmpty(value: string | undefined): string | undefined {
  if (typeof value !== "string") {
    return undefined;
  }
  const trimmed = value.trim();
  return trimmed.length > 0 ? trimmed : undefined;
}

export function trimTrailingSlash(url: string): string {
  return url.replace(/\/+$/, "");
}

export function parseArgs(argv: readonly string[]): HarnessConfig {
  let localUrl = nonEmpty(process.env.FAILUREMODE_LOCAL_URL) ?? "http://127.0.0.1:4318";
  let localApiKey = nonEmpty(process.env.FAILUREMODE_LOCAL_API_KEY);
  let hubUrl = nonEmpty(process.env.FAILUREMODE_HUB_URL);
  let hubApiKey = nonEmpty(process.env.FAILUREMODE_HUB_API_KEY);
  let printEngineering = false;
  let showHelp = false;

  const takeValue = (flag: string, i: number): { value: string; nextIdx: number } => {
    const arg = argv[i];
    const eqIdx = arg.indexOf("=");
    if (eqIdx !== -1) {
      const val = arg.slice(eqIdx + 1).trim();
      if (!val) {
        throw new Error(`Flag ${flag} requires a non-empty value.`);
      }
      return { value: val, nextIdx: i };
    }
    const next = argv[i + 1];
    if (!next || next.startsWith("--")) {
      throw new Error(`Flag ${flag} requires a value.`);
    }
    return { value: next.trim(), nextIdx: i + 1 };
  };

  for (let i = 0; i < argv.length; i += 1) {
    const arg = argv[i];
    if (arg === "--help" || arg === "-h") {
      showHelp = true;
    } else if (arg === "--print-engineering") {
      printEngineering = true;
    } else if (arg === "--local-url" || arg.startsWith("--local-url=")) {
      const { value, nextIdx } = takeValue("--local-url", i);
      localUrl = value;
      i = nextIdx;
    } else if (arg === "--local-api-key" || arg.startsWith("--local-api-key=")) {
      const { value, nextIdx } = takeValue("--local-api-key", i);
      localApiKey = value;
      i = nextIdx;
    } else if (arg === "--hub-url" || arg.startsWith("--hub-url=")) {
      const { value, nextIdx } = takeValue("--hub-url", i);
      hubUrl = value;
      i = nextIdx;
    } else if (arg === "--hub-api-key" || arg.startsWith("--hub-api-key=")) {
      const { value, nextIdx } = takeValue("--hub-api-key", i);
      hubApiKey = value;
      i = nextIdx;
    } else {
      throw new Error(`Unknown argument: ${arg}. Run with --help to see supported options.`);
    }
  }

  return {
    localUrl: trimTrailingSlash(localUrl),
    localApiKey,
    hubUrl: hubUrl ? trimTrailingSlash(hubUrl) : undefined,
    hubApiKey,
    printEngineering,
    showHelp,
  };
}

export function printUsage(): void {
  console.log(`Usage: node dist/run-scenarios.js [options]

Runs FailureMode's 4 multi-agent silent-failure simulation scenarios against a
running FailureMode Local Companion (and optionally verifies Local -> Hub sync).

Options:
  --local-url <url>        Local Companion URL (default: FAILUREMODE_LOCAL_URL or http://127.0.0.1:4318)
  --local-api-key <key>    Optional API key for Local Companion (env: FAILUREMODE_LOCAL_API_KEY)
  --hub-url <url>          Optional Central Hub URL to verify sync, audit chain, and redaction (env: FAILUREMODE_HUB_URL)
  --hub-api-key <key>      Optional Admin/Engineer API key for Hub queries (env: FAILUREMODE_HUB_API_KEY)
  --print-engineering      Also print the Engineering Markdown Incident Bundle for Scenario 1
  -h, --help               Show this help message`);
}

export function sleep(ms: number): Promise<void> {
  return new Promise((resolve) => setTimeout(resolve, ms));
}

export function assert(condition: unknown, message: string): asserts condition {
  if (!condition) {
    throw new Error(`Assertion failed: ${message}`);
  }
}

export function assertEqual<T>(actual: T, expected: T, label: string): void {
  if (actual !== expected) {
    throw new Error(
      `Assertion failed (${label}): expected ${JSON.stringify(expected)}, got ${JSON.stringify(actual)}`,
    );
  }
}

export function assertIncludes<T>(list: readonly T[], expected: T, label: string): void {
  if (!list.includes(expected)) {
    throw new Error(
      `Assertion failed (${label}): expected ${JSON.stringify(list)} to include ${JSON.stringify(expected)}`,
    );
  }
}

export function assertNotContains(
  haystack: string,
  needle: string,
  label: string,
  options?: { caseInsensitive?: boolean },
): void {
  const found = options?.caseInsensitive
    ? haystack.toLowerCase().includes(needle.toLowerCase())
    : haystack.includes(needle);
  if (found) {
    throw new Error(
      `Assertion failed (${label}): expected text NOT to contain ${JSON.stringify(needle)}`,
    );
  }
}

export async function fetchJson<T>(
  url: string,
  options?: {
    method?: string;
    apiKey?: string;
    body?: unknown;
    timeoutMs?: number;
  },
): Promise<T> {
  const controller = new AbortController();
  const timer = setTimeout(() => controller.abort(), options?.timeoutMs ?? 10_000);
  const headers: Record<string, string> = {};
  if (options?.body !== undefined) {
    headers["Content-Type"] = "application/json";
  }
  if (options?.apiKey) {
    headers["Authorization"] = `Bearer ${options.apiKey}`;
  }

  try {
    const resp = await fetch(url, {
      method: options?.method ?? "GET",
      headers,
      body: options?.body !== undefined ? JSON.stringify(options.body) : undefined,
      signal: controller.signal,
    });
    if (!resp.ok) {
      const text = await resp.text().catch(() => "");
      throw new Error(
        `HTTP ${resp.status} ${resp.statusText} from ${options?.method ?? "GET"} ${url}${text ? `: ${text}` : ""}`,
      );
    }
    return (await resp.json()) as T;
  } finally {
    clearTimeout(timer);
  }
}

export async function checkServerHealth(
  label: string,
  baseUrl: string,
  apiKey?: string,
  maxAttempts = 5,
): Promise<HealthResponse> {
  const healthUrl = `${trimTrailingSlash(baseUrl)}/healthz`;
  let lastError: unknown;

  for (let attempt = 1; attempt <= maxAttempts; attempt += 1) {
    try {
      const health = await fetchJson<HealthResponse>(healthUrl, {
        apiKey,
        timeoutMs: 3_000,
      });
      if (health.status === "ok") {
        return health;
      }
      lastError = new Error(`Unexpected /healthz payload: ${JSON.stringify(health)}`);
    } catch (err) {
      lastError = err;
    }
    if (attempt < maxAttempts) {
      await sleep(300);
    }
  }

  const hint =
    label === "Local"
      ? "Start FailureMode Local Companion first, e.g.: `failuremode local --port 4318`"
      : "Start FailureMode Central Hub first, e.g.: `failuremode server --port 4319`";

  const reason = lastError instanceof Error ? lastError.message : String(lastError);
  throw new Error(
    `FailureMode ${label} server is unreachable at ${healthUrl} (${reason}).\n${hint}`,
  );
}

export interface CaptureState {
  paused: boolean;
  until: string | null;
}

/**
 * Asks the companion whether capture is paused (`GET /v1/capture`). A server that does not
 * know the question (HTTP 404, an older version) or will not answer it is taken as not
 * paused: the scenarios themselves then say what is wrong.
 */
export async function checkCapturePaused(baseUrl: string, apiKey?: string): Promise<CaptureState> {
  const controller = new AbortController();
  const timer = setTimeout(() => controller.abort(), 3_000);
  try {
    const resp = await fetch(`${trimTrailingSlash(baseUrl)}/v1/capture`, {
      headers: apiKey ? { Authorization: `Bearer ${apiKey}` } : {},
      signal: controller.signal,
    });
    if (!resp.ok) {
      return { paused: false, until: null };
    }
    const body = (await resp.json()) as { paused?: unknown; until?: unknown };
    return {
      paused: body.paused === true,
      until: typeof body.until === "string" ? body.until : null,
    };
  } catch {
    return { paused: false, until: null };
  } finally {
    clearTimeout(timer);
  }
}

/** Narrows a finished run to one FailureMode recorded, or stops the scenario saying why not. */
export function requireRecorded(result: RunFinishResult, label: string): RecordedRunResult {
  if (!result.recorded) {
    throw new Error(`${label} has no report. ${result.message}`);
  }
  return result;
}

export function printBanner(title: string, subtitle?: string): void {
  const bar = "=".repeat(76);
  console.log(`\n${style(bar, COLORS.cyan)}`);
  console.log(style(`  ${title}`, `${COLORS.bold}${COLORS.cyan}`));
  if (subtitle) {
    console.log(style(`  ${subtitle}`, COLORS.dim));
  }
  console.log(style(bar, COLORS.cyan));
}

export function printScenarioHeader(num: string, title: string, metadata: string): void {
  const line = "-".repeat(76);
  console.log(`\n${style(line, COLORS.dim)}`);
  console.log(`${style(`[${num}]`, `${COLORS.bold}${COLORS.cyan}`)} ${style(title, COLORS.bold)}`);
  console.log(`    ${style(metadata, COLORS.dim)}`);
  console.log(style(line, COLORS.dim));
}

function padRight(text: string, width: number): string {
  return text.length >= width ? text.slice(0, width) : text + " ".repeat(width - text.length);
}

export function printSummaryTable(
  outcomes: readonly ScenarioOutcome[],
  localFleet?: FleetSummary,
  hubFleet?: FleetSummary,
): void {
  const bar = "=".repeat(76);
  console.log(`\n${style(bar, COLORS.cyan)}`);
  console.log(style("  FAILUREMODE SCENARIO HARNESS SUMMARY", `${COLORS.bold}${COLORS.cyan}`));
  console.log(style(bar, COLORS.cyan));

  const header =
    `${padRight("Scenario", 12)} ` +
    `${padRight("Result", 8)} ` +
    `${padRight("Transport", 10)} ` +
    `${padRight("Verdict", 16)} ` +
    `Details`;
  console.log(style(header, COLORS.bold));
  console.log("-".repeat(76));

  for (const outcome of outcomes) {
    const resultRaw = outcome.passed ? "PASS" : "FAIL";
    const resultStyled = outcome.passed
      ? style(padRight(resultRaw, 8), `${COLORS.bold}${COLORS.green}`)
      : style(padRight(resultRaw, 8), `${COLORS.bold}${COLORS.red}`);
    const verdict = outcome.status ?? "-";
    const summaryText = outcome.passed ? outcome.details : `ERROR: ${outcome.error ?? outcome.details}`;

    console.log(
      `${padRight(outcome.id, 12)} ` +
        `${resultStyled} ` +
        `${padRight(outcome.transport, 10)} ` +
        `${padRight(verdict, 16)} ` +
        `${summaryText}`,
    );
  }

  console.log("-".repeat(76));

  if (localFleet) {
    console.log(
      `${style("Local Fleet Summary:", COLORS.bold)} ` +
        `total_runs=${localFleet.total_runs} | ` +
        `healthy=${localFleet.healthy_runs} | ` +
        `caveat=${localFleet.caveat_runs} | ` +
        `silent_failures=${localFleet.silent_failure_runs} | ` +
        `secrets_scrubbed=${localFleet.total_secrets_scrubbed} | ` +
        `agents=${localFleet.unique_agents} | ` +
        `hosts=${localFleet.unique_hosts}`,
    );
  }

  if (hubFleet) {
    console.log(
      `${style("Hub Fleet Summary:  ", COLORS.bold)} ` +
        `total_runs=${hubFleet.total_runs} | ` +
        `hub_synced=${hubFleet.hub_synced_runs} | ` +
        `healthy=${hubFleet.healthy_runs} | ` +
        `silent_failures=${hubFleet.silent_failure_runs} | ` +
        `secrets_scrubbed=${hubFleet.total_secrets_scrubbed} | ` +
        `agents=${hubFleet.unique_agents} | ` +
        `hosts=${hubFleet.unique_hosts}`,
    );
  }

  const passedCount = outcomes.filter((o) => o.passed).length;
  const allPassed = passedCount === outcomes.length;
  const finalLine = allPassed
    ? style(
        `ALL ${outcomes.length}/${outcomes.length} SCENARIOS PASSED.`,
        `${COLORS.bold}${COLORS.green}`,
      )
    : style(
        `${passedCount}/${outcomes.length} SCENARIOS PASSED (${outcomes.length - passedCount} FAILED).`,
        `${COLORS.bold}${COLORS.red}`,
      );
  console.log(`\n${finalLine}\n`);
}
