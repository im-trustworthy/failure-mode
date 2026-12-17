import { ApiError } from "../api";

/** Why a key did not open the dashboard: one plain sentence, with the technical detail apart. */
export interface KeyProblem {
  text: string;
  detail: string | null;
}

export const KEY_NEEDED = "Enter your API key to open this dashboard.";
export const KEY_NOT_ACCEPTED =
  "That key was not accepted. Check that you pasted all of it, or ask an admin for a new one.";
export const KEY_NO_ACCESS =
  "That key does not give access to this view. Ask an admin for a key that does.";
export const KEY_TOO_MANY = "Too many wrong keys were tried. Wait a minute, then try again.";

/** The sentence for a key check that failed. `hub` picks the name of what did not answer. */
export function keyProblem(err: unknown, hub: boolean): KeyProblem {
  if (err instanceof ApiError && err.status === 401) {
    return { text: KEY_NOT_ACCEPTED, detail: `${err.message} (HTTP 401)` };
  }
  if (err instanceof ApiError && err.status === 403) {
    return { text: KEY_NO_ACCESS, detail: `${err.message} (HTTP 403)` };
  }
  if (err instanceof ApiError && err.status === 429) {
    return { text: KEY_TOO_MANY, detail: `${err.message} (HTTP 429)` };
  }
  const detail =
    err instanceof ApiError
      ? `${err.message} (HTTP ${err.status})`
      : err instanceof Error
        ? err.message
        : null;
  return {
    text: `${hub ? "The hub" : "FailureMode"} could not be reached. Check that it is running, then try again.`,
    detail,
  };
}
