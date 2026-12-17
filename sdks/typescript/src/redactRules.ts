/**
 * Free-text rules for credentials: key blocks, vendor tokens, headers, cookies, `name = value`
 * pairs, command-line flags and wallet keys. Mirrors `fm-redact/src/rules.rs`; the patterns are
 * the same text, compiled by {@link rx} so they match as they do in Rust.
 *
 * Vendor token shapes follow the gitleaks default rule set. The `xai-`, `gsk_` and `r8_`
 * prefixes have no rule there and follow the vendors' published key formats.
 */

import type { RedactionSummary } from "./types.js";
import { decodeBase64Text } from "./redactEncoded.js";
import {
  NameClass,
  classifyName,
  isNonSecretValue,
  isOpaque,
  isPathLike,
  isPrivateKeyName,
  looksSecret,
  valueIsSecretFor,
} from "./redactNames.js";
import {
  ReplacePrefix,
  asciiLower,
  isAsciiWhitespaceCode,
  recordHit,
  rx,
  rxTest,
  scan,
  trim,
  windowEnd,
  windowStart,
} from "./redactText.js";

export const PLACEHOLDER_PEM_PRIVKEY = "[REDACTED:PEM_PRIVKEY]";
export const PLACEHOLDER_EVM_PRIVKEY = "[REDACTED:EVM_PRIVKEY]";
export const PLACEHOLDER_BTC_WIF_KEY = "[REDACTED:BTC_WIF_KEY]";
export const PLACEHOLDER_JWT = "[REDACTED:JWT]";
export const PLACEHOLDER_API_KEY = "[REDACTED:API_KEY]";
export const PLACEHOLDER_URL_CREDENTIALS = "[REDACTED:URL_CREDENTIALS]";
export const PLACEHOLDER_SENSITIVE_FIELD = "[REDACTED:SENSITIVE_FIELD]";
export const PLACEHOLDER_BEARER_VALUE = "[REDACTED:BEARER_TOKEN]";
export const PLACEHOLDER_BASIC_AUTH = "[REDACTED:BASIC_AUTH]";
export const PLACEHOLDER_HD_WALLET_KEY = "[REDACTED:HD_WALLET_KEY]";

export const CAT_PEM_PRIVKEY = "PEM_PRIVKEY";
export const CAT_EVM_PRIVKEY = "EVM_PRIVKEY";
export const CAT_BTC_WIF_KEY = "BTC_WIF_KEY";
export const CAT_JWT = "JWT";
export const CAT_BEARER_TOKEN = "BEARER_TOKEN";
export const CAT_API_KEY = "API_KEY";
export const CAT_URL_CREDENTIALS = "URL_CREDENTIALS";
export const CAT_SENSITIVE_FIELD = "SENSITIVE_FIELD";
export const CAT_BASIC_AUTH = "BASIC_AUTH";
export const CAT_HD_WALLET_KEY = "HD_WALLET_KEY";

export function group(m: RegExpExecArray, idx: number): string {
  return m[idx] ?? "";
}

/** Rebuilds a match as `prefix + placeholder + whatever followed the secret`. */
export function splice(m: RegExpExecArray, prefix: number, secret: number, placeholder: string): string {
  const head = group(m, prefix);
  const tailAt = head.length + group(m, secret).length;
  return `${head}${placeholder}${m[0].slice(tailAt)}`;
}

/** Where group `idx` starts, when groups `1` to `idx - 1` sit back to back at the match start. */
function startOf(m: RegExpExecArray, idx: number): number {
  let at = m.index;
  for (let i = 1; i < idx; i += 1) {
    at += group(m, i).length;
  }
  return at;
}

function hasAsciiDigit(text: string): boolean {
  return /[0-9]/.test(text);
}

function isAsciiAlphaCode(code: number): boolean {
  return (code >= 0x41 && code <= 0x5a) || (code >= 0x61 && code <= 0x7a);
}

// ---------------------------------------------------------------------------------------------
// Private key blocks
// ---------------------------------------------------------------------------------------------

const PEM_FULL_RE = rx(
  String.raw`-----BEGIN [A-Z0-9 -]*PRIVATE KEY[A-Z0-9 ]*-----[\s\S]*?-----END [A-Z0-9 -]*PRIVATE KEY[A-Z0-9 ]*-{0,5}`,
);

/**
 * A key block that has lost its END line: the BEGIN line, optional headers, then every line that
 * is still key material.
 */
const PEM_OPEN_RE = rx(
  String.raw`-----BEGIN [A-Z0-9 -]*PRIVATE KEY[A-Z0-9 ]*-----` +
    String.raw`(?:(?:\\[nr]|[ \t\r\n>|])*[A-Za-z][A-Za-z-]{2,20}: [^\r\n\\]{1,80})*` +
    String.raw`(?:(?:\\[nr]|[ \t\r\n>|])*[A-Za-z0-9+/=]{16,})*` +
    String.raw`(?:(?:\\[nr]|[ \t\r\n>|])+[A-Za-z0-9+/]{1,15}={0,2})?`,
);

const PEM_END_RE = rx(String.raw`-----END [A-Z0-9 -]*PRIVATE KEY[A-Z0-9 ]*-{0,5}`);

const PUTTY_RE = rx(String.raw`(Private-Lines: [0-9]+)((?:(?:\\[nr]|[\r\n])+[A-Za-z0-9+/=]{4,})+)`);

function isBase64Code(c: number): boolean {
  return (
    (c >= 0x30 && c <= 0x39) || isAsciiAlphaCode(c) || c === 0x2b || c === 0x2f || c === 0x3d
  );
}

/** Walks back from an END line over the key lines above it. Returns where the key material starts. */
function pemTailStart(text: string, endMarker: number): number {
  let start = endMarker;
  let p = endMarker;
  for (;;) {
    let q = p;
    for (;;) {
      const prev = text.charCodeAt(q - 1);
      if (q >= 2 && text.charCodeAt(q - 2) === 0x5c && (prev === 0x6e || prev === 0x72)) {
        q -= 2;
      } else if (
        q >= 1 &&
        (prev === 0x20 || prev === 0x09 || prev === 0x0d || prev === 0x0a || prev === 0x3e || prev === 0x7c)
      ) {
        q -= 1;
      } else {
        break;
      }
    }
    const lineEnd = q;
    while (q >= 1 && isBase64Code(text.charCodeAt(q - 1))) {
      q -= 1;
    }
    if (lineEnd - q < 16) {
      return start;
    }
    start = q;
    p = q;
  }
}

export function scrubKeyBlocks(input: string, summary: RedactionSummary): string {
  let text = input;
  if (text.includes("PRIVATE KEY")) {
    let hits = 0;
    for (const pattern of [PEM_FULL_RE, PEM_OPEN_RE]) {
      const [next, n] = scan(text, pattern, () => PLACEHOLDER_PEM_PRIVKEY);
      text = next;
      hits += n;
    }
    if (text.includes("-----END ")) {
      const spans: Array<[number, number]> = [];
      PEM_END_RE.lastIndex = 0;
      for (let m = PEM_END_RE.exec(text); m !== null; m = PEM_END_RE.exec(text)) {
        const floor = spans.length > 0 ? spans[spans.length - 1][1] : 0;
        const start = Math.max(pemTailStart(text, m.index), floor);
        spans.push([start, m.index + m[0].length]);
      }
      if (spans.length > 0) {
        const parts: string[] = [];
        let cursor = 0;
        for (const [start, end] of spans) {
          parts.push(text.slice(cursor, start), PLACEHOLDER_PEM_PRIVKEY);
          cursor = end;
        }
        parts.push(text.slice(cursor));
        hits += spans.length;
        text = parts.join("");
      }
    }
    recordHit(summary, CAT_PEM_PRIVKEY, hits);
  }
  if (text.includes("Private-Lines: ")) {
    const [next, hits] = scan(text, PUTTY_RE, (_s, m) => `${group(m, 1)} ${PLACEHOLDER_PEM_PRIVKEY}`);
    text = next;
    recordHit(summary, CAT_PEM_PRIVKEY, hits);
  }
  return text;
}

// ---------------------------------------------------------------------------------------------
// URLs
// ---------------------------------------------------------------------------------------------

const URL_CREDS_RE = rx(
  String.raw`(?i)(^|[^A-Za-z0-9+.-])([a-z][a-z0-9+.-]{1,30}://)([^/\s?#@"<>']*:[^/\s?#@"<>']+|[^/\s:?#@"<>']{20,})(@)`,
);

const RPC_URL_RE = rx(
  String.raw`(?i)((?:https?|wss?)://(?:[^/\s@]+@)?[a-z0-9.-]*(?:alchemy\.com/v2/|infura\.io/(?:ws/)?v3/|quiknode\.pro/))([^\s/"'?#&<>),;}]+)`,
);

const LEGACY_QUERY_RE = rx(String.raw`(?i)([?&](?:api[_-]?key|apikey|token|secret)=)([^&\s"'<>#)]+)`);

/** `?sig=` and `&X-Amz-Signature=`: a signature in a URL lets anyone who has the URL use it. */
const SIGNED_QUERY_RE = rx(
  String.raw`(?i)([?&](?:[A-Za-z0-9_.-]{0,40}[_.-])?(?:sig|signature)=)([^&\s"'<>#)]{16,})`,
);

const WEBHOOK_RE = rx(
  String.raw`(?i)https://(?:hooks\.slack\.com/(?:services|workflows|triggers)/[A-Za-z0-9/_-]{20,}` +
    String.raw`|(?:[a-z]+\.)?discord(?:app)?\.com/api/webhooks/[0-9]+/[A-Za-z0-9_-]+` +
    String.raw`|[a-z0-9.-]*webhook\.office\.com/[^\s"'<>]+)`,
);

const PATH_TOKEN_RE = rx(
  String.raw`(?i)(/(?:reset[-_]?password|password[-_]?reset|reset|verify(?:[-_]email)?|confirm(?:ation)?` +
    String.raw`|activate|activation|invite|invitation|magic(?:[-_]?link)?|unsubscribe|recover|share|token)/)` +
    String.raw`([A-Za-z0-9_~.=-]{20,})`,
);

export function scrubUrls(
  input: string,
  summary: RedactionSummary,
  rpcKeyCategory: string,
  rpcPlaceholder: string,
  longestRun: number,
): string {
  let text = input;
  if (text.includes("://")) {
    if (text.includes("@")) {
      const [next, hits] = scan(text, URL_CREDS_RE, (_s, m) => {
        const creds = group(m, 3);
        if (creds.includes("[REDACTED:") || (!creds.includes(":") && !looksSecret(creds, 20))) {
          return startOf(m, 3);
        }
        return `${group(m, 1)}${group(m, 2)}${PLACEHOLDER_URL_CREDENTIALS}@`;
      });
      text = next;
      recordHit(summary, CAT_URL_CREDENTIALS, hits);
    }
    const [next, hits] = scan(text, RPC_URL_RE, (_s, m) => {
      if (group(m, 2).includes("[REDACTED:")) {
        return null;
      }
      return splice(m, 1, 2, rpcPlaceholder);
    });
    text = next;
    recordHit(summary, rpcKeyCategory, hits);
    if (text.includes("https://")) {
      const [after, webhookHits] = scan(text, WEBHOOK_RE, () => PLACEHOLDER_API_KEY);
      text = after;
      recordHit(summary, CAT_API_KEY, webhookHits);
    }
  }
  if (text.includes("=") && (text.includes("?") || text.includes("&"))) {
    const [next, hits] = scan(text, LEGACY_QUERY_RE, (_s, m) => {
      if (isNonSecretValue(group(m, 2))) {
        return null;
      }
      return splice(m, 1, 2, rpcPlaceholder);
    });
    text = next;
    recordHit(summary, rpcKeyCategory, hits);
    const [after, signedHits] = scan(text, SIGNED_QUERY_RE, (_s, m) => {
      if (isNonSecretValue(group(m, 2))) {
        return null;
      }
      return splice(m, 1, 2, PLACEHOLDER_SENSITIVE_FIELD);
    });
    text = after;
    recordHit(summary, CAT_SENSITIVE_FIELD, signedHits);
  }
  if (longestRun >= 20 && text.includes("/")) {
    const [next, hits] = scan(text, PATH_TOKEN_RE, (_s, m) => {
      const token = group(m, 2);
      if (token.startsWith("0x") || !looksSecret(token, 20)) {
        return null;
      }
      return splice(m, 1, 2, PLACEHOLDER_SENSITIVE_FIELD);
    });
    text = next;
    recordHit(summary, CAT_SENSITIVE_FIELD, hits);
  }
  return text;
}

// ---------------------------------------------------------------------------------------------
// Tokens
// ---------------------------------------------------------------------------------------------

const JWT_RE = rx(
  String.raw`(^|[^A-Za-z0-9_-])(eyJ[A-Za-z0-9_-]{8,}\.` +
    String.raw`(?:eyJ[A-Za-z0-9_-]{8,}(?:\.[A-Za-z0-9_-]*)?` +
    String.raw`|[A-Za-z0-9_-]*\.[A-Za-z0-9_-]+\.[A-Za-z0-9_-]+\.[A-Za-z0-9_-]+))`,
);

const AWS_PAIR_RE = rx(
  String.raw`((?:AKIA|ASIA|ABIA|ACCA)[A-Z0-9]{16}[^A-Za-z0-9/+=](?:[\s\S]{0,200}?[^A-Za-z0-9/+=])?)([A-Za-z0-9/+]{40})($|[^A-Za-z0-9/+=])`,
);

/** Vendor token shapes. Order matters: a longer, more specific prefix comes before a shorter one. */
export const VENDOR_TOKEN_PATTERNS: readonly string[] = [
  String.raw`sk-ant-[A-Za-z0-9_-]{16,}`,
  String.raw`sk-[A-Za-z0-9_-]{20,}`,
  String.raw`(?:sk|rk)_(?:live|test|prod)_[A-Za-z0-9]{8,}`,
  String.raw`whsec_[A-Za-z0-9+/=]{8,}`,
  String.raw`gh[pousr]_[A-Za-z0-9]{20,}`,
  String.raw`github_pat_[A-Za-z0-9_]{20,}`,
  String.raw`gl(?:pat|rt|dt|ft|soat|cbt|ptt|oas|imt|agent|ffct)-[A-Za-z0-9_.-]{20,}`,
  String.raw`GR1348941[A-Za-z0-9_-]{20,}`,
  String.raw`(?:AKIA|ASIA|ABIA|ACCA)[A-Z0-9]{16}`,
  String.raw`xox[baprseo]-[A-Za-z0-9-]{10,}`,
  String.raw`xoxe\.xox[bp]-[A-Za-z0-9-]{10,}`,
  String.raw`xoxe-[0-9]-[A-Za-z0-9]{20,}`,
  String.raw`xapp-[0-9]-[A-Za-z0-9-]{20,}`,
  String.raw`AIza[A-Za-z0-9_-]{35}`,
  String.raw`ya29\.[A-Za-z0-9_-]{20,}`,
  String.raw`GOCSPX-[A-Za-z0-9_-]{20,}`,
  String.raw`1//0[A-Za-z0-9_-]{30,}`,
  String.raw`npm_[A-Za-z0-9]{36}`,
  String.raw`pypi-AgEIcHlwaS5vcmc[A-Za-z0-9_-]{20,}`,
  String.raw`SG\.[A-Za-z0-9_-]{16,}\.[A-Za-z0-9_-]{16,}`,
  String.raw`SK[0-9a-f]{32}(?::[A-Za-z0-9]{32})?`,
  String.raw`hf_[A-Za-z0-9]{30,}`,
  String.raw`api_org_[A-Za-z0-9]{30,}`,
  String.raw`do[opr]_v1_[a-f0-9]{64}`,
  String.raw`HRKU-[A-Za-z0-9_-]{30,}`,
  String.raw`dapi[a-f0-9]{32}(?:-[0-9])?`,
  String.raw`shp(?:at|ca|pa|ss)_[a-fA-F0-9]{32}`,
  String.raw`sq0(?:atp|csp)-[A-Za-z0-9_-]{22,}`,
  String.raw`PMAK-[a-f0-9]{24}-[a-f0-9]{34}`,
  String.raw`dckr_pat_[A-Za-z0-9_-]{27,}`,
  String.raw`sntry[su]_[A-Za-z0-9+/=_-]{40,}`,
  String.raw`NR(?:AK|II|JS)-[A-Za-z0-9]{27,}`,
  String.raw`ATATT3[A-Za-z0-9_=-]{60,}`,
  String.raw`figd_[A-Za-z0-9_-]{30,}`,
  String.raw`lin_api_[A-Za-z0-9]{32,}`,
  String.raw`ntn_[A-Za-z0-9]{40,}`,
  String.raw`xai-[A-Za-z0-9]{40,}`,
  String.raw`gsk_[A-Za-z0-9]{40,}`,
  String.raw`r8_[A-Za-z0-9]{30,}`,
  String.raw`pplx-[A-Za-z0-9]{40,}`,
  String.raw`key-[0-9a-f]{32}`,
  String.raw`hv[sb]\.[A-Za-z0-9_-]{24,}`,
  String.raw`sb_secret_[A-Za-z0-9_-]{20,}`,
  String.raw`sbp_[a-f0-9]{40}`,
  String.raw`gl(?:c|sa)_[A-Za-z0-9+/=_]{32,}`,
  String.raw`pul-[a-f0-9]{40}`,
  String.raw`pscale_(?:tkn|pw|oauth)_[A-Za-z0-9_.-]{32,}`,
  String.raw`dp\.pt\.[A-Za-z0-9]{40,}`,
  String.raw`AGE-SECRET-KEY-1[A-Z0-9]{58}`,
  String.raw`fm_(?:live|local|sync)_[A-Za-z0-9_-]{12,}`,
  String.raw`[0-9]{5,16}:A[A-Za-z0-9_-]{34}`,
  String.raw`[A-Za-z0-9_~.]{3}[0-9]Q~[A-Za-z0-9_~.-]{31,34}`,
  String.raw`[MNO][A-Za-z0-9_-]{23,25}\.[A-Za-z0-9_-]{6}\.[A-Za-z0-9_-]{27,38}`,
  String.raw`[a-z0-9]{14}\.atlasv1\.[A-Za-z0-9_=-]{60,}`,
];

const VENDOR_TOKEN_RE = rx(`(^|[^A-Za-z0-9])(${VENDOR_TOKEN_PATTERNS.join("|")})`);

const AUTH_HEADER_RE = rx(
  String.raw`(?i)((?:^|[^A-Za-z0-9_])(?:proxy-)?authorization\\*["']?\s*[:=]\s*\\*["']?` +
    String.raw`(?:(bearer|basic|token|digest|negotiate|ntlm|apikey|api-key|bot|oauth|sso-key|hawk|aws4-hmac-sha256)\s+)?)` +
    String.raw`([^\s"'\\,;]{6,})`,
);

const AUTH_WORD_RE = rxTest("(?i)authorization|bearer|basic|cookie");

const BEARER_RE = rx(String.raw`((?:^|[^A-Za-z0-9_-])[Bb]earer\s+)([A-Za-z0-9._~+/|-]{12,}={0,2})`);

const BASIC_RE = rx(String.raw`((?:^|[^A-Za-z0-9_-])[Bb]asic\s+)([A-Za-z0-9+/]{16,}={0,2})`);

const COOKIE_RE = rx(
  String.raw`(?i)((?:^|[^A-Za-z0-9_-])(?:set-)?cookie\\*["']?\s*[:=]\s*\\*["']?)([^\r\n"'\\]+)`,
);

const COOKIE_ATTRIBUTES: ReadonlySet<string> = new Set([
  "path", "domain", "expires", "max-age", "samesite", "secure", "httponly", "priority", "version",
  "comment", "partitioned",
]);

const COOKIE_NAME_HINTS: readonly string[] = [
  "sess", "sid", "auth", "token", "csrf", "xsrf", "jwt", "login", "remember", "secret", "key",
];

function scrubCookiePairs(value: string): string | null {
  let changed = false;
  const parts: string[] = [];
  for (const part of value.split(";")) {
    const eq = part.indexOf("=");
    if (eq === -1) {
      parts.push(part);
      continue;
    }
    const name = part.slice(0, eq);
    const bare = asciiLower(trim(name));
    const valTrim = trim(part.slice(eq + 1));
    const named =
      classifyName(bare) !== NameClass.None || COOKIE_NAME_HINTS.some((hint) => bare.includes(hint));
    if (
      COOKIE_ATTRIBUTES.has(bare) ||
      isNonSecretValue(valTrim) ||
      !(named || looksSecret(valTrim, 16))
    ) {
      parts.push(part);
      continue;
    }
    parts.push(`${name}=${PLACEHOLDER_SENSITIVE_FIELD}`);
    changed = true;
  }
  return changed ? parts.join(";") : null;
}

export function scrubTokens(input: string, summary: RedactionSummary, longestRun: number): string {
  let text = input;
  if (text.includes("eyJ")) {
    const [next, hits] = scan(text, JWT_RE, (_s, m) => splice(m, 1, 2, PLACEHOLDER_JWT));
    text = next;
    recordHit(summary, CAT_JWT, hits);
  }
  if (longestRun >= 14) {
    if (text.includes("AKIA") || text.includes("ASIA") || text.includes("ABIA") || text.includes("ACCA")) {
      const [next, hits] = scan(text, AWS_PAIR_RE, (_s, m) => {
        const secret = group(m, 2);
        const mixed = hasAsciiDigit(secret) && /[A-Z]/.test(secret) && /[a-z]/.test(secret);
        if (!mixed) {
          return m.index + 20;
        }
        return splice(m, 1, 2, PLACEHOLDER_API_KEY);
      });
      text = next;
      recordHit(summary, CAT_API_KEY, hits);
    }
    const [next, hits] = scan(text, VENDOR_TOKEN_RE, (_s, m) => {
      const token = group(m, 2);
      const genericSk = token.startsWith("sk-") && !token.startsWith("sk-ant-");
      if (genericSk && !hasAsciiDigit(token)) {
        return null;
      }
      return splice(m, 1, 2, PLACEHOLDER_API_KEY);
    });
    text = next;
    recordHit(summary, CAT_API_KEY, hits);
  }
  return text;
}

export function scrubAuthHeaders(input: string, summary: RedactionSummary): string {
  let text = input;
  if (!AUTH_WORD_RE.test(text)) {
    return text;
  }
  // The words are looked for in the text as it came in, as the Rust scrubber does.
  const lower = asciiLower(text);
  if (lower.includes("authorization")) {
    const [next, hits] = scan(text, AUTH_HEADER_RE, (_s, m) => {
      const value = group(m, 3);
      const hasScheme = group(m, 2).length > 0;
      if (isNonSecretValue(value) || (!hasScheme && !looksSecret(value, 8))) {
        return m.index + group(m, 1).length;
      }
      return splice(m, 1, 3, PLACEHOLDER_BEARER_VALUE);
    });
    text = next;
    recordHit(summary, CAT_BEARER_TOKEN, hits);
  }
  if (lower.includes("bearer")) {
    const [next, hits] = scan(text, BEARER_RE, (_s, m) => {
      const token = group(m, 2);
      if (!hasAsciiDigit(token) && !looksSecret(token, 20)) {
        return startOf(m, 2);
      }
      return splice(m, 1, 2, PLACEHOLDER_BEARER_VALUE);
    });
    text = next;
    recordHit(summary, CAT_BEARER_TOKEN, hits);
  }
  if (lower.includes("basic")) {
    const [next, hits] = scan(text, BASIC_RE, (_s, m) => {
      const decoded = decodeBase64Text(group(m, 2));
      if (decoded !== null && decoded.includes(":")) {
        return splice(m, 1, 2, PLACEHOLDER_BASIC_AUTH);
      }
      return startOf(m, 2);
    });
    text = next;
    recordHit(summary, CAT_BASIC_AUTH, hits);
  }
  if (lower.includes("cookie")) {
    const [next, hits] = scan(text, COOKIE_RE, (_s, m) => {
      const pairs = scrubCookiePairs(group(m, 2));
      return pairs === null ? null : `${group(m, 1)}${pairs}`;
    });
    text = next;
    recordHit(summary, CAT_SENSITIVE_FIELD, hits);
  }
  return text;
}

// ---------------------------------------------------------------------------------------------
// name = value
// ---------------------------------------------------------------------------------------------

const KEY_VALUE_RE = rx(
  String.raw`(^|[^A-Za-z0-9_.-])(\\*["']?)([A-Za-z_][A-Za-z0-9_.-]{0,80})(\\*["']?\s*(?:=>|:=|=|:)\s*)` +
    String.raw`(?:(\\*")([^"\\\r\n]*)(\\*")|(')([^'\\\r\n]*)(')|([^\s"'<>;,\\]+))`,
);

const NAME_TRIGGER_RE = rxTest(
  "(?i)pass|pwd|secret|token|auth|key|cred|sess|sid|cookie|csrf|xsrf|mnemonic|seed|pin|otp|code|sig|jwt|bearer|pat|xprv",
);

const FLAG_RE = rx(
  String.raw`((?:^|[\s"'` + "`" + String.raw`(\[])(--?[A-Za-z][A-Za-z0-9_-]{1,40})(?:=|\s+)\\*["']?)([^\s"'\\]+)`,
);

const GAP = String.raw`(?:\s[^\r\n|;&]{0,200}?)?`;

const COMMAND_FLAG_RES: readonly RegExp[] = [
  rx(
    String.raw`((?:^|[^A-Za-z0-9_-])(?:(?:docker|podman|nerdctl|helm|oc|az|skopeo|buildah|crane|oras)\s[^\r\n|;&]{0,80}?login\b|sshpass|twine|mongo[a-z]*|rabbitmqadmin)` +
      GAP +
      String.raw`\s-p\s+\\*["']?)([^\s"'\\]+)`,
  ),
  rx(
    String.raw`((?:^|[^A-Za-z0-9_-])(?:mysql[a-z]*|mariadb[a-z-]*)` +
      GAP +
      String.raw`\s-p)([^\s"'\\-][^\s"'\\]*)`,
  ),
  rx(
    String.raw`((?:^|[^A-Za-z0-9_-])(?:redis-cli` +
      GAP +
      String.raw`\s-a|(?:sqlcmd|bcp|osql|zip|unzip)` +
      GAP +
      String.raw`\s-P|ldap[a-z]+` +
      GAP +
      String.raw`\s-w)\s+\\*["']?)([^\s"'\\]+)`,
  ),
  rx(
    String.raw`((?:^|[^A-Za-z0-9_-])(?:curl|wget|http|https|ab|svn)` +
      GAP +
      String.raw`\s(?:-u|--user|--proxy-user)[ =]+\\*["']?[^\s:"'\\]+:)([^\s"'\\]+)`,
  ),
];

const COMMAND_WORD_RE = rxTest(
  String.raw`login|sshpass|twine|mongo|rabbitmqadmin|mysql|mariadb|redis-cli|sqlcmd|bcp|osql|zip|ldap|curl|wget|http|svn|(?:^|[^A-Za-z0-9_-])ab\s`,
);

const PAIR_RE = rx(String.raw`(["']([A-Za-z_][A-Za-z0-9_.-]{2,60})["']\s*,\s*["'])([^"'\\\r\n]+)(["'])`);

const XML_RE = rx(String.raw`(<([A-Za-z][A-Za-z0-9_.:-]{1,60})>)([^<>\r\n]{1,400})(</)`);

const HTML_VALUE_RE = rx(
  String.raw`(?i)(<[A-Za-z][A-Za-z0-9_.:-]{0,60}\s[^<>]*?(?:value|content)\s*=\s*["'])([^"']+)(["'][^<>]*>)`,
);

const HTML_NAME_RE = rx(String.raw`(?i)(?:name|property|id|key)\s*=\s*["']?([A-Za-z0-9_.:-]+)`);

/** `<property name="connection.password">value</property>`: the name is an attribute. */
const XML_NAMED_RE = rx(
  String.raw`(?i)(<[A-Za-z][A-Za-z0-9_.:-]{0,60}\s[^<>]*?(?:name|key|id)\s*=\s*["']([A-Za-z0-9_.:-]+)["'][^<>]*>)` +
    String.raw`([^<>\r\n]{1,400})(</)`,
);

/** `name: DB_PASSWORD` on one line and `value: ...` on the next, as container manifests write it. */
const NAME_VALUE_LINES_RE = rx(
  String.raw`((?:^|[^A-Za-z0-9_])name\\*["']?\s*:\s*\\*["']?([A-Za-z_][A-Za-z0-9_.-]{2,80})\\*["']?\s*(?:\\n|[\r\n,])\s*` +
    String.raw`\\*["']?value\\*["']?\s*:\s*\\*["']?)([^\s"'\\,}]+)`,
  "gd",
);

const HTML_PASSWORD_TYPE_RE = rxTest(String.raw`(?i)type\s*=\s*["']?password`);

const PROSE_RE = rx(
  String.raw`(?i)((?:^|[^A-Za-z0-9_])(?:password|passwd|passphrase|passcode|pwd|pin|secret|token|api key|apikey)` +
    String.raw`\s+(?:is|was|to|as)\s+\\*["'` + "`" + String.raw`]?)([^\s"'` + "`" + String.raw`\\,;]{6,})`,
);

/** In `a=1&b=2` the `&` ends the value. In `PASS=Tr0ub&dor` it is part of the password. */
const NEXT_PARAM_RE = rx(String.raw`&[A-Za-z_][A-Za-z0-9_.\[\]-]*=`, "");

/** `auth=("user", "password")`, `HTTPBasicAuth("user", "password")`, `.login("user", "password")`. */
const CALL_PAIR_RE = rx(
  String.raw`((?:auth\s*=\s*\(|[Bb]asic_?[Aa]uth\(|\.login\(|\.authenticate\()\s*["'][^"'\r\n]{0,80}["']\s*,\s*["'])` +
    String.raw`([^"'\\\r\n]+)(["'])`,
);

/** A secret word, a space, then one long random string: `aws_secret_access_key wJalr...`. */
const SPACED_LABEL_RE = rx(
  String.raw`(?i)((?:^|[^A-Za-z0-9])(?:[A-Za-z0-9_-]{0,40}[_-])?` +
    String.raw`(?:password|passwd|passphrase|secret|token|api[ _-]?key|access[ _-]?key|secret[ _-]?key|private[ _-]?key|credential)s?` +
    String.raw`\s+\\*["'` + "`" + String.raw`]?)([A-Za-z0-9+/_=.~%-]{20,})`,
);

/** `INSERT INTO users (login, password) VALUES (`: the column list names each value that follows. */
const SQL_INSERT_RE = rx(
  String.raw`(?i)insert\s+into\s+[A-Za-z0-9_."` + "`" + String.raw`\[\]]+\s*\(([^()]{1,800})\)\s*values\s*\(`,
);

const DOTTED_IDENT_RE = /^[A-Za-z_][A-Za-z_]*(?:\.[A-Za-z_][A-Za-z_]*)+$/;

const TYPE_WORDS: ReadonlySet<string> = new Set([
  "string", "str", "int", "integer", "bool", "boolean", "number", "object", "any", "text",
  "varchar", "char", "bytes", "secretstr",
]);

const PASSWORD_WORDS: readonly string[] = ["password", "passwd", "pwd", "passphrase"];

const IDENT_RE = /^[A-Za-z_]*$/;
const ALPHA_RE = /^[A-Za-z]*$/;

/**
 * Returns `true` when an unquoted value under a secret-sounding name is code that refers to the
 * secret, not the secret itself (`password=password`, `token = self.token`, `secret: str`).
 */
function isCodeReference(key: string, value: string): boolean {
  if (value.includes("(") || value.includes("[") || value.includes("{")) {
    return true;
  }
  const lower = asciiLower(value);
  if (lower === asciiLower(key) || TYPE_WORDS.has(lower)) {
    return true;
  }
  if (DOTTED_IDENT_RE.test(value)) {
    return true;
  }
  return IDENT_RE.test(value) && classifyName(value) !== NameClass.None;
}

function endsWithPasswordWord(key: string): boolean {
  const lower = asciiLower(key);
  return PASSWORD_WORDS.some((w) => lower.endsWith(w));
}

const TRAILING_PUNCTUATION = ")]}.:&";

function stripTrailingPunctuation(value: string): string {
  let end = value.length;
  while (end > 0 && TRAILING_PUNCTUATION.includes(value[end - 1])) {
    end -= 1;
  }
  return end === value.length ? value : value.slice(0, end);
}

function charCountAtLeast(value: string, n: number): boolean {
  let count = 0;
  for (const _ of value) {
    count += 1;
    if (count >= n) {
      return true;
    }
  }
  return false;
}

function bareValueIsSecret(key: string, cls: NameClass, value: string): boolean {
  if (cls !== NameClass.Strong) {
    return valueIsSecretFor(cls, value);
  }
  return (
    charCountAtLeast(value, 3) &&
    !isNonSecretValue(value) &&
    !isCodeReference(key, value) &&
    !(isPathLike(value) && !endsWithPasswordWord(key))
  );
}

const HEX64_RE = /^[0-9A-Fa-f]{64}$/;

function placeholderFor(key: string, value: string): string {
  const hex = value.startsWith("0x") ? value.slice(2) : value;
  if (HEX64_RE.test(hex) && isPrivateKeyName(key)) {
    return PLACEHOLDER_EVM_PRIVKEY;
  }
  return PLACEHOLDER_SENSITIVE_FIELD;
}

function secretForClass(cls: NameClass, value: string): boolean {
  if (cls === NameClass.None) {
    return false;
  }
  if (cls === NameClass.Strong) {
    return !isNonSecretValue(value);
  }
  return valueIsSecretFor(cls, value);
}

function decideKeyValue(input: string, m: RegExpExecArray): string | number | null | ReplacePrefix {
  const key = group(m, 3);
  // Look again from the last character of the separator, so that it can stand in front of the
  // next name: in `$env:API_TOKEN = "..."` the value of `env` is itself a name. Rust counts in
  // bytes, so a separator that ends in a wider space character is looked at from its end.
  const sepEnd = startOf(m, 5);
  const resume = input.charCodeAt(sepEnd - 1) < 0x80 ? sepEnd - 1 : sepEnd;
  if (!NAME_TRIGGER_RE.test(key)) {
    return resume;
  }
  const cls = classifyName(key);
  if (cls === NameClass.None) {
    return resume;
  }
  const flat = asciiLower(key).replace(/[-_]/g, "");
  if (flat === "cookie" || flat === "setcookie" || flat.endsWith("authorization")) {
    return resume;
  }
  const head = `${group(m, 1)}${group(m, 2)}${key}${group(m, 4)}`;
  for (const [open, content, close] of [
    [5, 6, 7],
    [8, 9, 10],
  ] as const) {
    if (m[open] !== undefined) {
      const value = group(m, content);
      const secret = cls === NameClass.Strong ? !isNonSecretValue(value) : valueIsSecretFor(cls, value);
      if (!secret) {
        return resume;
      }
      return `${head}${group(m, open)}${placeholderFor(key, value)}${group(m, close)}`;
    }
  }
  let raw = group(m, 11);
  let cutTail = "";
  const nextParam = NEXT_PARAM_RE.exec(raw);
  if (nextParam !== null) {
    cutTail = raw.slice(nextParam.index);
    raw = raw.slice(0, nextParam.index);
  }
  const value = stripTrailingPunctuation(raw);
  if (!bareValueIsSecret(key, cls, value)) {
    return resume;
  }
  if (cls === NameClass.Strong && group(m, 4).includes(":") && ALPHA_RE.test(value)) {
    // `Password: Enter your password` is a sentence, not a setting.
    const end = m.index + m[0].length;
    if (input.charCodeAt(end) === 0x20 && isAsciiAlphaCode(input.charCodeAt(end + 1))) {
      return resume;
    }
  }
  const replaced = `${head}${placeholderFor(key, value)}${raw.slice(value.length)}`;
  if (cutTail.length > 0) {
    // Hand the next parameter back so it is looked at as a pair of its own.
    return new ReplacePrefix(replaced, cutTail.length);
  }
  return replaced;
}

function decideFlag(m: RegExpExecArray): string | number {
  const flag = group(m, 2);
  const flagEnd = m.index + group(m, 1).indexOf("-") + flag.length;
  const name = flag.replace(/^-+/, "");
  if (!NAME_TRIGGER_RE.test(name)) {
    return flagEnd;
  }
  const cls = classifyName(name);
  const value = group(m, 3);
  if (cls === NameClass.None || value.startsWith("-") || !bareValueIsSecret(name, cls, value)) {
    return flagEnd;
  }
  return splice(m, 1, 3, placeholderFor(name, value));
}

function isAsciiWs(text: string, at: number): boolean {
  return at < text.length && isAsciiWhitespaceCode(text.charCodeAt(at));
}

/**
 * Reads one SQL value starting at `at`: a quoted string (`''` and `\'` stay inside it) or a bare
 * word. Returns where the value's content starts and ends, and where the value ends.
 */
function sqlValue(text: string, at: number): [number, number, number] | null {
  let i = at;
  while (isAsciiWs(text, i)) {
    i += 1;
  }
  if (i >= text.length) {
    return null;
  }
  const quote = text.charCodeAt(i);
  if (quote === 0x27 || quote === 0x22) {
    const start = i + 1;
    let j = start;
    while (j < text.length) {
      const c = text.charCodeAt(j);
      if (c === 0x5c) {
        j += 2;
        continue;
      }
      if (c === quote) {
        if (text.charCodeAt(j + 1) === quote) {
          j += 2;
          continue;
        }
        return [start, j, j + 1];
      }
      if (c === 0x0a) {
        return null;
      }
      j += 1;
    }
    return null;
  }
  let j = i;
  while (j < text.length) {
    const c = text.charCodeAt(j);
    if (c === 0x2c || c === 0x29 || isAsciiWhitespaceCode(c)) {
      break;
    }
    j += 1;
  }
  return [i, j, j];
}

function trimSqlColumn(column: string): string {
  const t = trim(column);
  let start = 0;
  let end = t.length;
  const strip = (c: number): boolean => c === 0x22 || c === 0x60 || c === 0x5b || c === 0x5d;
  while (start < end && strip(t.charCodeAt(start))) {
    start += 1;
  }
  while (end > start && strip(t.charCodeAt(end - 1))) {
    end -= 1;
  }
  return t.slice(start, end);
}

/**
 * `INSERT INTO users (login, password) VALUES ('jsmith', '...')`: each value is judged by the
 * name of its column. Only the first row of values is read.
 */
function scrubSqlInserts(text: string, counter: { hits: number }): string {
  const out: string[] = [];
  let last = 0;
  SQL_INSERT_RE.lastIndex = 0;
  for (let m = SQL_INSERT_RE.exec(text); m !== null; m = SQL_INSERT_RE.exec(text)) {
    if (m.index < last) {
      continue;
    }
    const classes = group(m, 1)
      .split(",")
      .map((c) => classifyName(trimSqlColumn(c)));
    if (classes.every((c) => c === NameClass.None)) {
      continue;
    }
    let at = m.index + m[0].length;
    for (const cls of classes) {
      const found = sqlValue(text, at);
      if (found === null) {
        break;
      }
      const [start, end, after] = found;
      const value = text.slice(start, end);
      let secret: boolean;
      if (cls === NameClass.None) {
        secret = false;
      } else if (cls === NameClass.Strong) {
        secret = value.length > 0 && !isNonSecretValue(value) && asciiLower(value) !== "null";
      } else {
        secret = valueIsSecretFor(cls, value);
      }
      if (secret) {
        out.push(text.slice(last, start), PLACEHOLDER_SENSITIVE_FIELD);
        last = end;
        counter.hits += 1;
      }
      at = after;
      while (isAsciiWs(text, at)) {
        at += 1;
      }
      if (text.charCodeAt(at) !== 0x2c) {
        break;
      }
      at += 1;
    }
  }
  if (last === 0) {
    return text;
  }
  out.push(text.slice(last));
  return out.join("");
}

export function scrubNamedValues(input: string, summary: RedactionSummary): string {
  let text = input;
  const counter = { hits: 0 };
  if ((text.includes("INSERT") || text.includes("insert") || text.includes("Insert")) && text.includes("(")) {
    text = scrubSqlInserts(text, counter);
  }
  let hits = counter.hits;
  const dashed = text.includes(" -") || text.startsWith("-");
  if (dashed && COMMAND_WORD_RE.test(text)) {
    for (const pattern of COMMAND_FLAG_RES) {
      const [next, n] = scan(text, pattern, (_s, m) => {
        const value = group(m, 2);
        if (value.startsWith("-") || isNonSecretValue(value)) {
          return null;
        }
        return splice(m, 1, 2, PLACEHOLDER_SENSITIVE_FIELD);
      });
      text = next;
      hits += n;
    }
  }
  if (!NAME_TRIGGER_RE.test(text)) {
    recordHit(summary, CAT_SENSITIVE_FIELD, hits);
    return text;
  }
  if (text.includes("=") || text.includes(":")) {
    const [next, n] = scan(text, KEY_VALUE_RE, decideKeyValue);
    text = next;
    hits += n;
  }
  if (dashed) {
    const [next, n] = scan(text, FLAG_RE, (_s, m) => decideFlag(m));
    text = next;
    hits += n;
  }
  if (text.includes(",") && (text.includes('"') || text.includes("'"))) {
    const [next, n] = scan(text, PAIR_RE, (_s, m) => {
      const name = group(m, 2);
      if (!secretForClass(classifyName(name), group(m, 3))) {
        return m.index + 1 + name.length + 1;
      }
      return splice(m, 1, 3, PLACEHOLDER_SENSITIVE_FIELD);
    });
    text = next;
    hits += n;
  }
  if (text.includes("(") && text.includes(",")) {
    const [next, n] = scan(text, CALL_PAIR_RE, (_s, m) => {
      if (isNonSecretValue(group(m, 2))) {
        return null;
      }
      return splice(m, 1, 2, PLACEHOLDER_SENSITIVE_FIELD);
    });
    text = next;
    hits += n;
  }
  {
    const [next, n] = scan(text, SPACED_LABEL_RE, (_s, m) => {
      const raw = group(m, 2);
      const value = stripTrailingPunctuation(raw);
      if (!isOpaque(value)) {
        return startOf(m, 2);
      }
      return `${group(m, 1)}${PLACEHOLDER_SENSITIVE_FIELD}${raw.slice(value.length)}`;
    });
    text = next;
    hits += n;
  }
  if (text.includes("</")) {
    const [next, n] = scan(text, XML_RE, (_s, m) => {
      if (!secretForClass(classifyName(group(m, 2)), trim(group(m, 3)))) {
        return m.index + group(m, 1).length;
      }
      return splice(m, 1, 3, PLACEHOLDER_SENSITIVE_FIELD);
    });
    text = next;
    hits += n;
  }
  if (text.includes("</") && text.includes("=")) {
    const [next, n] = scan(text, XML_NAMED_RE, (_s, m) => {
      if (!secretForClass(classifyName(group(m, 2)), trim(group(m, 3)))) {
        return m.index + group(m, 1).length;
      }
      return splice(m, 1, 3, PLACEHOLDER_SENSITIVE_FIELD);
    });
    text = next;
    hits += n;
  }
  if (text.includes("value") && text.includes("name")) {
    const [next, n] = scan(text, NAME_VALUE_LINES_RE, (_s, m) => {
      if (!secretForClass(classifyName(group(m, 2)), group(m, 3))) {
        return m.indices?.[2]?.[1] ?? m.index + 1;
      }
      return splice(m, 1, 3, PLACEHOLDER_SENSITIVE_FIELD);
    });
    text = next;
    hits += n;
  }
  if (
    text.includes("<") &&
    (text.includes("alue") || text.includes("ontent") || text.includes("ALUE") || text.includes("ONTENT"))
  ) {
    const [next, n] = scan(text, HTML_VALUE_RE, (_s, m) => {
      const value = group(m, 2);
      const tag = `${group(m, 1)}${group(m, 3)}`;
      let secret = HTML_PASSWORD_TYPE_RE.test(tag) && !isNonSecretValue(value);
      HTML_NAME_RE.lastIndex = 0;
      for (let name = HTML_NAME_RE.exec(tag); name !== null; name = HTML_NAME_RE.exec(tag)) {
        secret = secret || valueIsSecretFor(classifyName(group(name, 1)), value);
      }
      if (!secret) {
        return null;
      }
      return splice(m, 1, 2, PLACEHOLDER_SENSITIVE_FIELD);
    });
    text = next;
    hits += n;
  }
  if (text.includes(" is ") || text.includes(" was ") || text.includes(" to ") || text.includes(" as ")) {
    const [next, n] = scan(text, PROSE_RE, (_s, m) => {
      const raw = group(m, 2);
      const value = stripTrailingPunctuation(raw);
      if (!looksSecret(value, 6)) {
        return startOf(m, 2);
      }
      return `${group(m, 1)}${PLACEHOLDER_SENSITIVE_FIELD}${raw.slice(value.length)}`;
    });
    text = next;
    hits += n;
  }
  recordHit(summary, CAT_SENSITIVE_FIELD, hits);
  return text;
}

// ---------------------------------------------------------------------------------------------
// Wallet keys
// ---------------------------------------------------------------------------------------------

const LABELLED_HEX_RE = rx(
  String.raw`(?i)((?:^|[^A-Za-z0-9])(?:private[ _-]?key|priv[ _-]?key|privkey|secret[ _-]?key|signing[ _-]?key` +
    String.raw`|signer[ _-]?key|wallet[ _-]?key|deployer[ _-]?key|keypair(?:[ _-]?hex)?|seed(?:[ _-]?hex)?|secret|pk)` +
    String.raw`\\*["']?\s*(?:[:=]|=>)?\s*\\*["']?(?:0x)?)([0-9a-f]{128}|[0-9a-f]{64})($|[^0-9a-z])`,
);

const EVM_KEY_RE = rx(String.raw`(^|[^A-Za-z0-9])(0[xX][0-9a-fA-F]{64})($|[^0-9A-Za-z])`);

const HASH_CONTEXT_RE = rxTest(
  "tx|transaction|hash|block|receipt|topic|root|digest|keccak|sha3|sha256|commit|checksum|proof|leaf|salt|bytes32",
);

const KEY_CONTEXT_RE = rxTest("key|secret|priv|signer|seed|mnemonic|pk[^a-z]|(?:^|[^a-z])(?:with|using|via)[^a-z0-9]*$");

const HD_KEY_RE = rx(String.raw`(^|[^A-Za-z0-9])([xyzYZtuvUV]prv[1-9A-HJ-NP-Za-km-z]{90,115})`);

const WIF_RE = rx(
  String.raw`(^|[^A-Za-z0-9+/_-])(5[HJK][1-9A-HJ-NP-Za-km-z]{49}|[KL][1-9A-HJ-NP-Za-km-z]{51})($|[^A-Za-z0-9+/=_-])`,
);

function lastLine(window: string): string {
  const cut = Math.max(window.lastIndexOf("\n"), window.lastIndexOf("\r"));
  return cut === -1 ? window : window.slice(cut + 1);
}

function firstLine(window: string): string {
  let cut = window.length;
  const n = window.indexOf("\n");
  const r = window.indexOf("\r");
  if (n !== -1) cut = n;
  if (r !== -1 && r < cut) cut = r;
  return window.slice(0, cut);
}

function sameLineBefore(input: string, at: number, width: number): string {
  return asciiLower(lastLine(input.slice(windowStart(input, at, width, false), at)));
}

function sameLineAfter(input: string, at: number, width: number): string {
  return asciiLower(firstLine(input.slice(at, windowEnd(input, at, width))));
}

/** Returns `true` when the words around a `0x` + 64 hex value say it is a public hash. */
function isHashContext(input: string, start: number, end: number): boolean {
  const before = sameLineBefore(input, start, 48);
  if (KEY_CONTEXT_RE.test(before)) {
    return false;
  }
  return HASH_CONTEXT_RE.test(before) || HASH_CONTEXT_RE.test(sameLineAfter(input, end, 32));
}

export function scrubWalletKeys(
  input: string,
  summary: RedactionSummary,
  allowPublicHash: boolean,
  longestRun: number,
): string {
  let text = input;
  if (longestRun < 51) {
    return text;
  }
  {
    const [next, hits] = scan(text, LABELLED_HEX_RE, (_s, m) => splice(m, 1, 2, PLACEHOLDER_EVM_PRIVKEY));
    text = next;
    recordHit(summary, CAT_EVM_PRIVKEY, hits);
  }
  if (!allowPublicHash && (text.includes("0x") || text.includes("0X"))) {
    const [next, hits] = scan(text, EVM_KEY_RE, (source, m) => {
      const start = startOf(m, 2);
      const end = start + group(m, 2).length;
      if (isHashContext(source, start, end)) {
        return end;
      }
      return splice(m, 1, 2, PLACEHOLDER_EVM_PRIVKEY);
    });
    text = next;
    recordHit(summary, CAT_EVM_PRIVKEY, hits);
  }
  if (text.includes("prv")) {
    const [next, hits] = scan(text, HD_KEY_RE, (_s, m) => splice(m, 1, 2, PLACEHOLDER_HD_WALLET_KEY));
    text = next;
    recordHit(summary, CAT_HD_WALLET_KEY, hits);
  }
  const [next, hits] = scan(text, WIF_RE, (_s, m) => splice(m, 1, 2, PLACEHOLDER_BTC_WIF_KEY));
  recordHit(summary, CAT_BTC_WIF_KEY, hits);
  return next;
}
