// The commands the dashboard shows are written for the default address. A companion started on
// another port serves this page from that port, so the commands are rewritten to match it.

export const DEFAULT_ADDRESS = "http://127.0.0.1:4318";
const DEFAULT_PORT = "4318";
const DEV_SERVER_PORT = "5173";
const LOOPBACK_HOSTS = ["127.0.0.1", "localhost", "[::1]"];

/** The address of the FailureMode this page is served by. The default when it cannot tell. */
export function servedAddress(location: Pick<Location, "origin" | "hostname" | "port" | "protocol"> | null =
  typeof window === "undefined" ? null : window.location): string {
  if (!location || !location.origin.startsWith("http")) return DEFAULT_ADDRESS;
  // The development server passes requests on to the default address.
  if (location.port === DEV_SERVER_PORT) return DEFAULT_ADDRESS;
  if (LOOPBACK_HOSTS.includes(location.hostname) && location.port === DEFAULT_PORT) {
    return DEFAULT_ADDRESS;
  }
  return location.origin;
}

/** The port of an address, as a person would type it after `--port`. */
export function portOf(address: string): string {
  try {
    const url = new URL(address);
    return url.port || (url.protocol === "https:" ? "443" : "80");
  } catch {
    return DEFAULT_PORT;
  }
}

/**
 * A command or sentence written for the default address, rewritten for `address`. On the
 * default address it comes back exactly as it was written.
 */
export function forAddress(text: string, address: string): string {
  if (address === DEFAULT_ADDRESS) return text;
  return text
    .split(DEFAULT_ADDRESS)
    .join(address)
    .replace(/--port 4318\b/g, `--port ${portOf(address)}`)
    .replace(
      /^(failuremode (?:connect claude|doctor|status))$/gm,
      `$1 --server ${address}`,
    )
    .replace(/^failuremode install$/gm, `failuremode install --port ${portOf(address)}`);
}
