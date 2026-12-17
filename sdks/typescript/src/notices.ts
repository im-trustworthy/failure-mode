/**
 * One-line notices for the developer when a run was not recorded.
 *
 * Each kind of notice is written once per server while the condition lasts, never once per
 * run. It is written again only after that server has recorded a run in between, so a
 * second pause in a long-lived process is not missed.
 */

export type NoticeKind =
  | "paused"
  | "not_recorded"
  | "unreachable"
  | "refused"
  | "server_error"
  | "unreadable"
  | "sdk";

export const PAUSED_NOTICE =
  "FailureMode is paused on this computer, so this run was not recorded. Run `failuremode resume` to record again.";

export const QUEUED_MESSAGE =
  "FailureMode accepted this run and will check it shortly. No report is ready yet.";

const announced = new Set<string>();

function keyFor(endpoint: string, kind: NoticeKind): string {
  return `${endpoint}\n${kind}`;
}

/** Writes `line` unless this kind was already announced for this server. Never throws. */
export function announceOnce(
  endpoint: string,
  kind: NoticeKind,
  line: string,
  write: (line: string) => void,
): boolean {
  const key = keyFor(endpoint, kind);
  if (announced.has(key)) {
    return false;
  }
  announced.add(key);
  try {
    write(line);
  } catch {
    return false;
  }
  return true;
}

/** Called when a server records a run again, so its next problem is announced afresh. */
export function clearAnnouncements(endpoint?: string): void {
  if (endpoint === undefined) {
    announced.clear();
    return;
  }
  for (const key of [...announced]) {
    if (key.startsWith(`${endpoint}\n`)) {
      announced.delete(key);
    }
  }
}

/** The server address as it may be shown: no user name, password, query or fragment. */
export function displayEndpoint(endpoint: string): string {
  try {
    const url = new URL(endpoint);
    url.username = "";
    url.password = "";
    url.search = "";
    url.hash = "";
    return url.toString().replace(/\/+$/, "");
  } catch {
    return "the configured address";
  }
}

interface ErrorLike {
  name?: unknown;
  message?: unknown;
  status?: unknown;
  unreadable?: unknown;
  code?: unknown;
  cause?: unknown;
}

const NETWORK_CODES = /^(ECONN|ENOTFOUND|EHOSTUNREACH|ENETUNREACH|ETIMEDOUT|EAI_AGAIN|EPIPE|UND_ERR)/;

function looksLikeNetworkFailure(err: unknown, info: ErrorLike): boolean {
  const cause: ErrorLike =
    info.cause && typeof info.cause === "object" ? (info.cause as ErrorLike) : {};
  for (const code of [info.code, cause.code]) {
    if (typeof code === "string" && NETWORK_CODES.test(code)) {
      return true;
    }
  }
  // `fetch` reports a connection it could not make as a TypeError.
  return err instanceof TypeError && /fetch|network|connect/i.test(String(info.message ?? ""));
}

const DEFAULT_ADDRESSES = ["http://127.0.0.1:4318", "http://localhost:4318"];

/**
 * A `failuremode` command that checks the address the SDK used. On the default address it
 * is the bare command; on any other it names the address with `--server`.
 */
function checkCommand(command: "status" | "doctor", where: string): string {
  const known = where.startsWith("http://") || where.startsWith("https://");
  return known && !DEFAULT_ADDRESSES.includes(where)
    ? `failuremode ${command} --server ${where}`
    : `failuremode ${command}`;
}

/** Turns a reporting error into the kind of notice and the sentence the developer reads. */
export function describeReportingFailure(
  err: unknown,
  endpoint: string,
): { kind: NoticeKind; line: string } {
  const info: ErrorLike = err && typeof err === "object" ? (err as ErrorLike) : {};
  const status = typeof info.status === "number" ? info.status : undefined;
  const unaffected = "Your agent was not affected.";
  const where = displayEndpoint(endpoint);

  if (info.unreadable === true || err instanceof SyntaxError) {
    return {
      kind: "unreadable",
      line: `FailureMode sent an answer the SDK could not read, so this run may not have been recorded. ${unaffected} Run \`${checkCommand("doctor", where)}\` to check it.`,
    };
  }
  if (status !== undefined && status >= 500) {
    return {
      kind: "server_error",
      line: `FailureMode had a problem of its own (HTTP ${status}), so this run was not recorded. ${unaffected} Run \`${checkCommand("doctor", where)}\` to see why.`,
    };
  }
  if (status !== undefined && status >= 400) {
    const next =
      status === 401 || status === 403
        ? "Check the FailureMode API key."
        : `Run \`${checkCommand("doctor", where)}\` to see why.`;
    return {
      kind: "refused",
      line: `FailureMode refused this run (HTTP ${status}), so it was not recorded. ${unaffected} ${next}`,
    };
  }
  if (info.name === "AbortError" || info.name === "TimeoutError") {
    return {
      kind: "unreachable",
      line: `FailureMode did not answer in time at ${where}, so this run was not recorded. ${unaffected} Run \`${checkCommand("status", where)}\` to check it.`,
    };
  }
  if (looksLikeNetworkFailure(err, info)) {
    return {
      kind: "unreachable",
      line: `FailureMode could not be reached at ${where}, so this run was not recorded. ${unaffected} Run \`${checkCommand("status", where)}\` to check it.`,
    };
  }
  const detail = typeof info.name === "string" && info.name ? info.name : "an unexpected error";
  return {
    kind: "sdk",
    line: `The FailureMode SDK could not send this run (${detail}), so it was not recorded. ${unaffected}`,
  };
}
