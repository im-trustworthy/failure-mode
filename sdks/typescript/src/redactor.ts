/**
 * Edge Pre-Redaction engine (`EdgeRedactor`) for `@failuremode/sdk`.
 *
 * Scrubs secrets, crypto wallet keys, seed phrases, RPC credentials, API keys,
 * and PII BEFORE payloads leave the agent process (stage `"edge"`).
 *
 * This is a port of the Rust scrubber (`fm-redact/src/redactor.rs`). For the same input it gives
 * the same output and the same count, checked against `sdks/fixtures/redaction_parity.json`.
 */

import {
  PLACEHOLDER_SEED_PHRASE,
  isSeedLabel,
  redactBip39Phrases,
  wordListIsSeedPhrase,
} from "./bip39.js";
import {
  Blobs,
  CAT_ENCODED_SECRET,
  jsonObjectEnd,
  opensJsonObject,
  restoreBlobs,
  scrubEncodedRuns,
  scrubPercentRuns,
} from "./redactEncoded.js";
import {
  JsonNumber,
  jsonEqual,
  numberFromValue,
  parseJson,
  sortedKeys,
  stringifyJson,
} from "./redactJson.js";
import {
  NameClass,
  classifyName,
  isNonSecretValue,
  isPiiFieldName,
  nameSegments,
  valueIsSecretFor,
} from "./redactNames.js";
import {
  CAT_ADDRESS,
  CAT_CREDIT_CARD,
  CAT_PHONE,
  CAT_SSN,
  PLACEHOLDER_ADDRESS,
  PLACEHOLDER_CREDIT_CARD,
  PLACEHOLDER_EMAIL,
  PLACEHOLDER_PHONE,
  PLACEHOLDER_SSN,
  digitsOf,
  isCardNumber,
  maskHomePaths,
  scrubPii,
} from "./redactPii.js";
import {
  CAT_EVM_PRIVKEY,
  CAT_SENSITIVE_FIELD,
  PLACEHOLDER_API_KEY,
  PLACEHOLDER_BTC_WIF_KEY,
  PLACEHOLDER_EVM_PRIVKEY,
  PLACEHOLDER_JWT,
  PLACEHOLDER_PEM_PRIVKEY,
  PLACEHOLDER_SENSITIVE_FIELD,
  PLACEHOLDER_URL_CREDENTIALS,
  group,
  scrubAuthHeaders,
  scrubKeyBlocks,
  scrubNamedValues,
  scrubTokens,
  scrubUrls,
  scrubWalletKeys,
} from "./redactRules.js";
import {
  byteLength,
  isWhitespaceCode,
  recordHit,
  rx,
  scan,
  trim,
} from "./redactText.js";
import type {
  CustomRedactionRule,
  RedactionSummary,
  RunIdentity,
  Span,
  SpanError,
  UnredactedRun,
} from "./types.js";

export {
  PLACEHOLDER_API_KEY,
  PLACEHOLDER_BTC_WIF_KEY,
  PLACEHOLDER_CREDIT_CARD,
  PLACEHOLDER_EMAIL,
  PLACEHOLDER_EVM_PRIVKEY,
  PLACEHOLDER_JWT,
  PLACEHOLDER_PEM_PRIVKEY,
  PLACEHOLDER_SEED_PHRASE,
  PLACEHOLDER_SENSITIVE_FIELD,
  PLACEHOLDER_SSN,
  PLACEHOLDER_URL_CREDENTIALS,
};
export { isValidLuhn } from "./redactPii.js";

export const PLACEHOLDER_SOLANA_PRIVKEY = "[REDACTED:SOLANA_PRIVKEY]";
export const PLACEHOLDER_BEARER_TOKEN = "Bearer [REDACTED:BEARER_TOKEN]";
export const PLACEHOLDER_RPC_KEY = "[REDACTED:RPC_KEY]";

const CAT_SOLANA_PRIVKEY = "SOLANA_PRIVKEY";
const CAT_SEED_PHRASE = "SEED_PHRASE";
const CAT_RPC_KEY = "RPC_KEY";

export const DEFAULT_SENSITIVE_FIELD_NAMES: readonly string[] = [
  "privatekey",
  "privkey",
  "seedphrase",
  "mnemonic",
  "secretkey",
  "apikey",
  "accesstoken",
  "refreshtoken",
  "password",
  "passwd",
  "authorization",
  "clientsecret",
  "apisecret",
  "signingkey",
  "walletsecret",
];

/** How many layers of JSON-in-a-string, base64 or percent-encoding are opened. */
const MAX_NESTING = 8;
/** A string longer than this (in UTF-8 bytes) is scrubbed as text, not parsed as one JSON document. */
const MAX_JSON_TEXT_BYTES = 2 * 1024 * 1024;
/** Stop looking for JSON objects inside a text after this many candidates fail to parse. */
const MAX_JSON_MISSES = 64;

const SOLANA_CONTEXT_BASE58_RE = rx(
  String.raw`(?i)(\b(?:(?:solana[_\s-]*)?(?:private[_\s-]*key|priv[_\s-]*key|secret[_\s-]*key|signing[_\s-]*key|keypair|wallet[_\s-]*key|wallet[_\s-]*secret|payer[_\s-]*key|privkey|secret)(?:\s*["']?\s*[:=]\s*|\s+)|(?:solana[_\s-]*key|key)\s*["']?\s*[:=]\s*)["']?)([1-9A-HJ-NP-Za-km-z]{87,88})\b`,
);

const SOLANA_BASE58_TOKEN_RE = rx(String.raw`\b[1-9A-HJ-NP-Za-km-z]{87,88}\b`);

/** What the surrounding JSON says about a string value. */
interface TextContext {
  /** The value sits under a public hash field, so an exact `0x` + 64 hex value is kept. */
  publicHash: boolean;
  /** The value sits under a field that names a Solana key. */
  solanaKey: boolean;
}

const NO_CONTEXT: TextContext = { publicHash: false, solanaKey: false };

export interface EdgeRedactorOptions {
  /** Pipeline stage label recorded in `RedactionSummary.stages`. Defaults to `"edge"`. */
  stage?: string;
  /** Additional custom regex redaction rules. */
  customRules?: CustomRedactionRule[];
  /** Override default sensitive JSON field names (normalized without `_`, `-`, or spaces). */
  sensitiveFieldNames?: string[];
}

interface CompiledCustomRule {
  name: string;
  regex: RegExp;
  placeholder: string;
}

/** Lowercases ASCII letters and drops `_`, `-` and white space. */
function normalizeFieldName(key: string): string {
  let out = "";
  for (const ch of key) {
    const code = ch.charCodeAt(0);
    if (ch === "_" || ch === "-" || (ch.length === 1 && isWhitespaceCode(code))) {
      continue;
    }
    out += code >= 0x41 && code <= 0x5a ? String.fromCharCode(code + 32) : ch;
  }
  return out;
}

/** The text after the last `.`, when there is one. */
function lastDotted(key: string): string | null {
  const dot = key.lastIndexOf(".");
  return dot === -1 ? null : key.slice(dot + 1);
}

const PUBLIC_HASH_NAMES: ReadonlySet<string> = new Set([
  "hash", "hashes", "txhash", "txhashes", "txid", "txids", "tx", "txs", "transaction",
  "transactions", "transactionhash", "transactionhashes", "blockhash", "prevhash", "parenthash",
  "merkleroot", "stateroot", "receiptsroot", "transactionsroot", "roothash", "blobhash",
  "eventhash", "keyhash", "topics", "topic", "proof", "digest", "root", "commitment",
  "codehash", "storagehash", "logsbloom", "mixhash", "sha3uncles", "uncles", "blobversionedhashes",
]);

/**
 * Returns `true` if `key` names a public blockchain or audit hash, so a direct `0x` + 64-hex
 * value under it (or in an array under it) is kept and not treated as an EVM private key.
 */
function isPublicHashKey(key: string): boolean {
  const check = (raw: string): boolean => {
    const norm = normalizeFieldName(raw);
    return (
      PUBLIC_HASH_NAMES.has(norm) ||
      norm.endsWith("txhash") ||
      norm.endsWith("blockhash") ||
      norm.endsWith("transactionhash")
    );
  };
  const last = lastDotted(key);
  return check(key) || (last !== null && check(last));
}

const BARE_HEX64_RE = /^[0-9A-Fa-f]{64}$/;
const EVM_HEX64_RE = /^0[xX][0-9A-Fa-f]{64}$/;

function isExactBareHex64(s: string): boolean {
  return s.length === 64 && BARE_HEX64_RE.test(s);
}

function isExactEvmHex64(s: string): boolean {
  return s.length === 66 && EVM_HEX64_RE.test(s);
}

/** Returns `true` for a whole number from 0 to 255, as `serde_json`'s `as_u64` sees it. */
function isByteValue(value: unknown): boolean {
  if (value instanceof JsonNumber) {
    return value.kind === "u" && value.text.length <= 3 && Number(value.text) <= 255;
  }
  return typeof value === "number" && Number.isInteger(value) && value >= 0 && value <= 255;
}

/** A 64-element array of integers in `0..=255`: the usual JSON form of a Solana keypair. */
function isSolanaKeypairArray(arr: readonly unknown[]): boolean {
  return arr.length === 64 && arr.every(isByteValue);
}

/**
 * Returns `true` if `key` names a key or secret field where an 87 to 88 character base58 token is
 * a Solana private key (public keys and transaction signatures are left alone).
 */
function isSolanaKeyField(key: string): boolean {
  const check = (raw: string): boolean => {
    const norm = normalizeFieldName(raw);
    if (norm.length === 0) {
      return false;
    }
    if (
      norm === "publickey" ||
      norm === "pubkey" ||
      norm === "signature" ||
      norm === "txsignature" ||
      norm === "txsig" ||
      norm === "address" ||
      norm === "txhash" ||
      norm === "hash" ||
      norm.endsWith("publickey") ||
      norm.endsWith("pubkey") ||
      norm.endsWith("signature")
    ) {
      return false;
    }
    return (
      [
        "key", "secret", "keypair", "seed", "seedphrase", "mnemonic", "credential", "credentials",
        "private",
      ].includes(norm) ||
      ["privkey", "privatekey", "secretkey", "signingkey", "walletkey", "payerkey", "keypair",
        "solanakey", "secret"].some((part) => norm.includes(part))
    );
  };
  if (check(key)) {
    return true;
  }
  const last = lastDotted(key);
  return last !== null && check(last);
}

function isAsciiWhitespace(code: number): boolean {
  return code === 0x20 || code === 0x09 || code === 0x0a || code === 0x0c || code === 0x0d;
}

/** Attempts to read `[b0, b1, ..., b63]` starting at `text[start] === "["`. */
function match64ByteArrayAt(text: string, start: number): number | null {
  const len = text.length;
  let pos = start + 1;
  let count = 0;
  for (;;) {
    while (pos < len && isAsciiWhitespace(text.charCodeAt(pos))) {
      pos += 1;
    }
    if (pos >= len) {
      return null;
    }
    let code = text.charCodeAt(pos);
    if (code < 0x30 || code > 0x39) {
      return null;
    }
    const digitStart = pos;
    let val = 0;
    while (pos < len) {
      code = text.charCodeAt(pos);
      if (code < 0x30 || code > 0x39) {
        break;
      }
      if (pos - digitStart >= 3) {
        return null;
      }
      val = val * 10 + (code - 0x30);
      pos += 1;
    }
    if (val > 255) {
      return null;
    }
    count += 1;
    while (pos < len && isAsciiWhitespace(text.charCodeAt(pos))) {
      pos += 1;
    }
    if (pos >= len) {
      return null;
    }
    code = text.charCodeAt(pos);
    if (code === 0x2c) {
      if (count >= 64) {
        return null;
      }
      pos += 1;
    } else if (code === 0x5d) {
      return count === 64 ? pos + 1 : null;
    } else {
      return null;
    }
  }
}

/** Replaces JSON-written 64-byte Solana keypairs `[b0, ..., b63]` inside a string. */
function redactSolanaByteArrayInStr(input: string): [string, number] {
  const spans: Array<[number, number]> = [];
  let i = 0;
  for (;;) {
    i = input.indexOf("[", i);
    if (i === -1) {
      break;
    }
    const end = match64ByteArrayAt(input, i);
    if (end !== null) {
      spans.push([i, end]);
      i = end;
    } else {
      i += 1;
    }
  }
  if (spans.length === 0) {
    return [input, 0];
  }
  const parts: string[] = [];
  let cursor = 0;
  for (const [start, end] of spans) {
    parts.push(input.slice(cursor, start), PLACEHOLDER_SOLANA_PRIVKEY);
    cursor = end;
  }
  parts.push(input.slice(cursor));
  return [parts.join(""), spans.length];
}

/** Replaces every match of `re` with `placeholder`, leaving matches that are already scrubbed. */
function replaceAllCounted(input: string, re: RegExp, placeholder: string): [string, number] {
  re.lastIndex = 0;
  let count = 0;
  const value = input.replace(re, (matched: string) => {
    if (matched === placeholder || matched.includes("[REDACTED:")) {
      return matched;
    }
    count += 1;
    return placeholder;
  });
  return [count > 0 ? value : input, count];
}

function compileCustomRule(rule: CustomRedactionRule): CompiledCustomRule {
  if (rule.pattern instanceof RegExp) {
    const flags = rule.pattern.flags.includes("g") ? rule.pattern.flags : `${rule.pattern.flags}g`;
    return { name: rule.name, regex: new RegExp(rule.pattern.source, flags), placeholder: rule.placeholder };
  }
  return { name: rule.name, regex: new RegExp(rule.pattern, "g"), placeholder: rule.placeholder };
}

const PHONE_FIELDS: ReadonlySet<string> = new Set([
  "phone", "mobile", "cell", "tel", "telephone", "fax", "msisdn",
]);
const STREET_FIELDS: ReadonlySet<string> = new Set([
  "street", "streetaddress", "addressline1", "addressline2", "address1", "address2", "line1",
]);
const ADDRESS_FIELDS: ReadonlySet<string> = new Set(["address", "addr"]);
const PAIR_NAME_KEYS: readonly string[] = [
  "name", "key", "field", "header", "Name", "Key", "parameter", "param", "variable",
];
const PAIR_VALUE_KEYS: readonly string[] = ["value", "Value", "val", "content"];

type JsonMap = Record<string, unknown>;

function own(map: JsonMap, key: string): unknown {
  return Object.prototype.hasOwnProperty.call(map, key) ? map[key] : undefined;
}

/** Sets a key even when it is `__proto__`. */
function setKey(out: JsonMap, key: string, value: unknown): void {
  if (key === "__proto__") {
    Object.defineProperty(out, key, { value, enumerable: true, writable: true, configurable: true });
  } else {
    out[key] = value;
  }
}

/** `{"name": "password", "value": "..."}`: the name sits in one field and the secret in another. */
function nameValuePair(map: JsonMap, keys: readonly string[]): [string, NameClass] | null {
  if (keys.length > 8) {
    return null;
  }
  const valueKey = PAIR_VALUE_KEYS.find((k) => typeof own(map, k) === "string");
  if (valueKey === undefined) {
    return null;
  }
  for (const nameKey of PAIR_NAME_KEYS) {
    const name = own(map, nameKey);
    if (typeof name === "string") {
      const cls = classifyName(name);
      if (cls !== NameClass.None) {
        return [valueKey, cls];
      }
    }
  }
  return null;
}

function isAsciiDigitCode(code: number): boolean {
  return code >= 0x30 && code <= 0x39;
}

function isAsciiAlphaCode(code: number): boolean {
  return (code >= 0x41 && code <= 0x5a) || (code >= 0x61 && code <= 0x7a);
}

/** `742 Evergreen Terrace`: a house number, a space, then a word. */
function startsLikeStreet(value: string): boolean {
  let digits = 0;
  while (digits < value.length && isAsciiDigitCode(value.charCodeAt(digits))) {
    digits += 1;
  }
  return (
    digits >= 1 &&
    digits <= 6 &&
    value.length > digits + 3 &&
    value.charCodeAt(digits) === 0x20 &&
    isAsciiAlphaCode(value.charCodeAt(digits + 1)) &&
    isAsciiAlphaCode(value.charCodeAt(digits + 2))
  );
}

function isTokenCode(code: number): boolean {
  return (
    (code >= 0x30 && code <= 0x39) ||
    isAsciiAlphaCode(code) ||
    code === 0x5f || // _
    code === 0x2b || // +
    code === 0x2f || // /
    code === 0x3d || // =
    code === 0x2e || // .
    code === 0x7e || // ~
    code === 0x2d || // -
    code === 0x3a || // :
    code === 0x7c // |
  );
}

/**
 * One pass over the text: how many digits it holds, and how long its longest unbroken run of
 * token characters is. Rules that need a long token or a long number are skipped when there is none.
 */
function probe(input: string): [number, number] {
  let digits = 0;
  let longest = 0;
  let current = 0;
  for (let i = 0; i < input.length; i += 1) {
    const code = input.charCodeAt(i);
    if (isAsciiDigitCode(code)) {
      digits += 1;
    }
    if (isTokenCode(code)) {
      current += 1;
      if (current > longest) {
        longest = current;
      }
    } else {
      current = 0;
    }
  }
  return [digits, longest];
}

const NUMBER_LIKE_RE = /^[0-9 .\-()+]*$/;
const ALL_DIGITS_RE = /^[0-9]*$/;
const U32_KEY_RE = /^\+?[0-9]+$/;

function isPlainObject(value: unknown): value is JsonMap {
  return (
    typeof value === "object" &&
    value !== null &&
    !Array.isArray(value) &&
    !(value instanceof JsonNumber) &&
    !(value instanceof Date) &&
    !(value instanceof Error)
  );
}

/** The text `serde_json` would give a number, or `null` for a value JSON can not hold. */
function numberText(value: unknown): string | null {
  if (value instanceof JsonNumber) {
    return value.text;
  }
  if (typeof value === "bigint") {
    return value.toString();
  }
  if (typeof value === "number") {
    return numberFromValue(value)?.text ?? null;
  }
  return null;
}

const IDENTITY_USERINFO_RE = /^([^\s:@/]+):([^\s@]+)@([A-Za-z0-9.-]+(?::\d+)?(?:\/\S*)?)$/;

export class EdgeRedactor {
  private readonly stage: string;
  private readonly customRules: CompiledCustomRule[];
  private readonly sensitiveFields: ReadonlySet<string>;

  constructor(options?: EdgeRedactorOptions | CustomRedactionRule[]) {
    const normalized: EdgeRedactorOptions = Array.isArray(options)
      ? { customRules: options }
      : (options ?? {});

    this.stage = normalized.stage ?? "edge";
    this.customRules = (normalized.customRules ?? []).map(compileCustomRule);

    const fieldList = normalized.sensitiveFieldNames ?? DEFAULT_SENSITIVE_FIELD_NAMES;
    this.sensitiveFields = new Set(
      fieldList.map(normalizeFieldName).filter((name) => name.length > 0),
    );
  }

  /**
   * Scrubs every user/agent-controlled field of an `UnredactedRun` before transport
   * and attaches `attributes["failuremode.edge_redaction"] = summary`.
   *
   * The identity fields (user, agent, host, department, version, model) go through the same pass
   * as everything else, with one exception: a value that is only who someone is (an email address
   * or a phone number used as a user id) is kept, because the hub attributes runs by it. A
   * credential in an identity field is still scrubbed.
   *
   * Does not mutate the caller's input run.
   */
  scrubRun(run: UnredactedRun): { run: UnredactedRun; summary: RedactionSummary } {
    const summary = this.newSummary();
    const seen = new WeakSet<object>();

    const identity = this.scrubIdentity(run.identity, summary);
    const scrubbedSpans: Span[] = run.spans.map((span) => this.scrubSpan(span, summary, seen));
    const scrubbedOutput = this.scrubJsonValue(run.final_output, summary, 0, false, seen);
    const scrubbedAttributes = this.scrubJsonMap(run.attributes ?? {}, summary, 0, seen);
    const scrubbedMission =
      typeof run.mission_override === "string"
        ? this.scrubText(run.mission_override, NO_CONTEXT, summary, 0)
        : run.mission_override;

    scrubbedAttributes["failuremode.edge_redaction"] = {
      secrets_scrubbed: summary.secrets_scrubbed,
      categories: [...summary.categories],
      stages: [...summary.stages],
    };

    const scrubbedRun: UnredactedRun = {
      ...run,
      identity,
      spans: scrubbedSpans,
      final_output: scrubbedOutput,
      mission_override: scrubbedMission,
      attributes: scrubbedAttributes,
    };

    return { run: scrubbedRun, summary };
  }

  /** Scrubs an arbitrary string value and returns the scrubbed string plus summary. */
  scrubString(input: string): { value: string; summary: RedactionSummary } {
    const summary = this.newSummary();
    const value = this.scrubText(input, NO_CONTEXT, summary, 0);
    return { value, summary };
  }

  /** Recursively scrubs any JSON-compatible value and returns the scrubbed value plus summary. */
  scrubValue(input: unknown): { value: unknown; summary: RedactionSummary } {
    const summary = this.newSummary();
    const value = this.scrubJsonValue(input, summary, 0, false, new WeakSet<object>());
    return { value, summary };
  }

  private newSummary(): RedactionSummary {
    return {
      secrets_scrubbed: 0,
      categories: [],
      stages: this.stage ? [this.stage] : [],
    };
  }

  private scrubIdentity(identity: RunIdentity, summary: RedactionSummary): RunIdentity {
    const out: RunIdentity = { ...identity };
    const text = (value: string): string => {
      // `user:password@host` with no scheme in front reads to the general pass as a name
      // and an email address, so it is handled here, where the whole field is one value.
      const userinfo = IDENTITY_USERINFO_RE.exec(value);
      if (userinfo && /[0-9]|[^\p{L}._+-]/u.test(userinfo[2])) {
        summary.secrets_scrubbed += 1;
        if (!summary.categories.includes("URL_CREDENTIALS")) {
          summary.categories.push("URL_CREDENTIALS");
        }
        return `${userinfo[1]}:[REDACTED:URL_CREDENTIALS]@${userinfo[3]}`;
      }
      const found = this.newSummary();
      const scrubbed = this.scrubText(value, NO_CONTEXT, found, 0);
      const onlyWhoSomeoneIs = found.categories.every(
        (category) => category === "EMAIL" || category === "PHONE",
      );
      if (found.secrets_scrubbed === 0 || onlyWhoSomeoneIs) {
        return value;
      }
      summary.secrets_scrubbed += found.secrets_scrubbed;
      for (const category of found.categories) {
        if (!summary.categories.includes(category)) {
          summary.categories.push(category);
        }
      }
      return scrubbed;
    };
    for (const field of ["department_id", "user_id", "host_id", "agent_id"] as const) {
      if (typeof out[field] === "string") {
        out[field] = text(out[field]);
      }
    }
    for (const field of ["agent_version", "model"] as const) {
      const value = out[field];
      if (typeof value === "string") {
        out[field] = text(value);
      }
    }
    return out;
  }

  private scrubSpan(span: Span, summary: RedactionSummary, seen: WeakSet<object>): Span {
    const name = this.scrubText(span.name, NO_CONTEXT, summary, 0);
    const input =
      span.input !== undefined ? this.scrubJsonValue(span.input, summary, 0, false, seen) : undefined;
    const output =
      span.output !== undefined ? this.scrubJsonValue(span.output, summary, 0, false, seen) : undefined;
    const attributes = this.scrubJsonMap(span.attributes ?? {}, summary, 0, seen);
    const error: SpanError | null | undefined = span.error
      ? {
          message: this.scrubText(span.error.message, NO_CONTEXT, summary, 0),
          code:
            typeof span.error.code === "string"
              ? this.scrubText(span.error.code, NO_CONTEXT, summary, 0)
              : span.error.code,
          http_status: span.error.http_status,
        }
      : span.error;
    return { ...span, name, input, output, attributes, error };
  }

  /**
   * Scrubs one string. A string that is a whole JSON document is scrubbed as JSON, so field
   * names count; anything else goes through the text rules.
   */
  private scrubText(input: string, ctx: TextContext, summary: RedactionSummary, depth: number): string {
    if (input.length < 6 && byteLength(input) < 6) {
      return this.applyCustomRules(input, summary);
    }
    const trimmed = trim(input);
    const first = trimmed.charCodeAt(0);
    const last = trimmed.charCodeAt(trimmed.length - 1);
    const looksLikeJson =
      ((first === 0x7b && last === 0x7d) || (first === 0x5b && last === 0x5d)) &&
      (trimmed.length <= MAX_JSON_TEXT_BYTES / 3 || byteLength(trimmed) <= MAX_JSON_TEXT_BYTES);
    if (depth < MAX_NESTING && looksLikeJson) {
      const parsed = parseJson(trimmed);
      if (typeof parsed === "object" && parsed !== null && !(parsed instanceof JsonNumber)) {
        const scrubbed = this.scrubJsonValue(parsed, summary, depth + 1, false, null);
        if (jsonEqual(scrubbed, parsed)) {
          return input;
        }
        return stringifyJson(scrubbed);
      }
    }
    return this.scrubPlain(input, ctx, summary, depth);
  }

  private scrubPlain(input: string, ctx: TextContext, summary: RedactionSummary, depth: number): string {
    const [digits, longestRun] = probe(input);
    let text = input;

    // 1. Private key blocks, so their base64 lines are not matched piecemeal later.
    text = scrubKeyBlocks(text, summary);

    // 2. JSON objects in the middle of a line, so field names count there too.
    if (depth < MAX_NESTING && text.includes("{")) {
      text = this.scrubEmbeddedJson(text, summary, depth);
    }

    // 3. URLs: `user:password@`, RPC keys, webhook addresses, token query parameters.
    text = scrubUrls(text, summary, CAT_RPC_KEY, PLACEHOLDER_RPC_KEY, longestRun);

    // 4. Tokens with a known shape, then Authorization and Cookie headers.
    text = scrubTokens(text, summary, longestRun);
    text = scrubAuthHeaders(text, summary);

    // 5. One layer of percent-encoding, base64 or hex. Long base64 that is not text is set aside.
    const blobs = new Blobs();
    if (depth < MAX_NESTING) {
      text = scrubPercentRuns(text, (decoded) => {
        const inner = this.newSummary();
        const out = this.scrubText(decoded, NO_CONTEXT, inner, depth + 1);
        if (inner.secrets_scrubbed === 0) {
          return null;
        }
        for (const category of inner.categories) {
          recordHit(summary, category, 1);
        }
        return out;
      });
      if (longestRun >= 20) {
        const [next, hits] = scrubEncodedRuns(text, blobs, (decoded) => {
          const inner = this.newSummary();
          this.scrubText(decoded, NO_CONTEXT, inner, depth + 1);
          return inner.secrets_scrubbed > 0;
        });
        text = next;
        recordHit(summary, CAT_ENCODED_SECRET, hits);
      }
    }

    // 6. Wallet keys: labelled hex, `0x` + 64 hex outside a hash context, xprv, WIF, Solana.
    text = scrubWalletKeys(text, summary, ctx.publicHash, longestRun);
    if (text.includes("[") && text.includes(",")) {
      const [next, hits] = redactSolanaByteArrayInStr(text);
      if (hits > 0) {
        recordHit(summary, CAT_SOLANA_PRIVKEY, hits);
        text = next;
      }
    }
    if (longestRun >= 87) {
      if (ctx.solanaKey) {
        const [next, hits] = replaceAllCounted(text, SOLANA_BASE58_TOKEN_RE, PLACEHOLDER_SOLANA_PRIVKEY);
        if (hits > 0) {
          recordHit(summary, CAT_SOLANA_PRIVKEY, hits);
          text = next;
        }
      }
      const [next, hits] = scan(
        text,
        SOLANA_CONTEXT_BASE58_RE,
        (_s, m) => `${group(m, 1)}${PLACEHOLDER_SOLANA_PRIVKEY}`,
      );
      text = next;
      recordHit(summary, CAT_SOLANA_PRIVKEY, hits);
    }

    // 7. BIP-39 seed phrases.
    if (text.length >= 47 || byteLength(text) >= 47) {
      const res = redactBip39Phrases(text);
      if (res.count > 0) {
        recordHit(summary, CAT_SEED_PHRASE, res.count);
        text = res.value;
      }
    }

    // 8. `name = value`, flags, headers and markup where the name says the value is a secret.
    text = scrubNamedValues(text, summary);

    // 9. Personal data, then the account name in home-folder paths.
    text = scrubPii(text, summary, digits);
    text = maskHomePaths(text);

    // 10. Put back what was set aside, then custom rules.
    text = restoreBlobs(text, blobs);
    return this.applyCustomRules(text, summary);
  }

  private applyCustomRules(input: string, summary: RedactionSummary): string {
    let text = input;
    for (const rule of this.customRules) {
      const [next, hits] = replaceAllCounted(text, rule.regex, rule.placeholder);
      if (hits > 0) {
        recordHit(summary, rule.name, hits);
        text = next;
      }
    }
    return text;
  }

  private scrubEmbeddedJson(text: string, summary: RedactionSummary, depth: number): string {
    let out: string[] | null = null;
    let last = 0;
    let i = 0;
    let misses = 0;
    while (misses < MAX_JSON_MISSES) {
      const start = text.indexOf("{", i);
      if (start === -1) {
        break;
      }
      i = start + 1;
      if (!opensJsonObject(text, start)) {
        continue;
      }
      const end = jsonObjectEnd(text, start);
      if (end === null) {
        misses += 1;
        continue;
      }
      const parsed = parseJson(text.slice(start, end));
      if (!isPlainObject(parsed)) {
        misses += 1;
        continue;
      }
      const scrubbed = this.scrubJsonMap(parsed, summary, depth + 1, null);
      if (!jsonEqual(scrubbed, parsed)) {
        (out ??= []).push(text.slice(last, start), stringifyJson(scrubbed));
        last = end;
      }
      i = end;
    }
    if (out === null) {
      return text;
    }
    out.push(text.slice(last));
    return out.join("");
  }

  private scrubJsonValue(
    value: unknown,
    summary: RedactionSummary,
    depth: number,
    publicHash: boolean,
    seen: WeakSet<object> | null,
  ): unknown {
    if (value === null || value === undefined || typeof value === "boolean") {
      return value;
    }
    if (typeof value === "number" || value instanceof JsonNumber) {
      return value;
    }
    if (typeof value === "string") {
      const ctx: TextContext = {
        publicHash: publicHash && isExactEvmHex64(trim(value)),
        solanaKey: false,
      };
      return this.scrubText(value, ctx, summary, depth);
    }
    if (typeof value === "bigint") {
      return value.toString();
    }
    if (value instanceof Date) {
      return value.toISOString();
    }
    if (value instanceof Error) {
      return {
        name: this.scrubText(value.name, NO_CONTEXT, summary, depth),
        message: this.scrubText(value.message, NO_CONTEXT, summary, depth),
      };
    }
    if (Array.isArray(value)) {
      if (isSolanaKeypairArray(value)) {
        recordHit(summary, CAT_SOLANA_PRIVKEY, 1);
        return PLACEHOLDER_SOLANA_PRIVKEY;
      }
      if (this.isSeedWordList(value, false)) {
        recordHit(summary, CAT_SEED_PHRASE, 1);
        return PLACEHOLDER_SEED_PHRASE;
      }
      if (seen !== null) {
        if (seen.has(value)) {
          return "[Circular]";
        }
        seen.add(value);
      }
      const out = value.map((item) => this.scrubJsonValue(item, summary, depth, publicHash, seen));
      seen?.delete(value);
      return out;
    }
    if (typeof value === "object") {
      if (seen?.has(value)) {
        return "[Circular]";
      }
      return this.scrubJsonMap(value as JsonMap, summary, depth, seen);
    }
    return String(value);
  }

  /** Returns `true` when every value is one BIP-39 word and together they are a seed phrase. */
  private isSeedWordList(values: readonly unknown[], labelled: boolean): boolean {
    if (values.length < 12) {
      return false;
    }
    const words: string[] = [];
    for (const value of values) {
      if (typeof value !== "string" || value.length > 8 || byteLength(value) > 8) {
        return false;
      }
      words.push(value);
    }
    return wordListIsSeedPhrase(words, labelled);
  }

  /** `{"1": "word", "2": "word", ...}`: a seed phrase written as a numbered object. */
  private isNumberedSeedObject(map: JsonMap, labelled: boolean): boolean {
    const keys = sortedKeys(map);
    if (keys.length < 12) {
      return false;
    }
    const numbered: Array<[number, unknown]> = [];
    for (const key of keys) {
      if (!U32_KEY_RE.test(key)) {
        return false;
      }
      const index = Number(key);
      if (index > 0xffffffff) {
        return false;
      }
      numbered.push([index, map[key]]);
    }
    numbered.sort((a, b) => a[0] - b[0]);
    return this.isSeedWordList(
      numbered.map(([, value]) => value),
      labelled,
    );
  }

  private scrubJsonMap(
    map: JsonMap,
    summary: RedactionSummary,
    depth: number,
    seen: WeakSet<object> | null,
  ): JsonMap {
    seen?.add(map);
    const out: JsonMap = {};
    const keys = sortedKeys(map);
    const jsonRpc = Object.prototype.hasOwnProperty.call(map, "jsonrpc");
    const pair = nameValuePair(map, keys);

    for (const key of keys) {
      const val = map[key];

      // A field name can itself hold an email address or a token.
      const outKey =
        key.includes("@") || (key.length >= 7 && byteLength(key) >= 20)
          ? this.scrubText(key, NO_CONTEXT, summary, depth)
          : key;

      let cls = this.classForKey(key);
      if (pair !== null && key === pair[0]) {
        cls = pair[1];
      }
      const publicHash = isPublicHashKey(key) || (jsonRpc && key === "result");

      let scrubbedVal: unknown;
      if (typeof val === "string") {
        const ctx: TextContext = {
          publicHash: publicHash && isExactEvmHex64(trim(val)),
          solanaKey: isSolanaKeyField(key),
        };
        let scrubbed = this.scrubText(val, ctx, summary, depth);
        // The field name decides after the content rules, so a specific placeholder such as
        // `[REDACTED:SEED_PHRASE]` wins.
        if (trim(scrubbed).length > 0 && !scrubbed.includes("[REDACTED:")) {
          const decided = this.fieldPlaceholder(key, cls, scrubbed);
          if (decided !== null) {
            scrubbed = decided[0];
            recordHit(summary, decided[1], 1);
          }
        }
        scrubbedVal = scrubbed;
      } else if (Array.isArray(val)) {
        if (isSolanaKeypairArray(val)) {
          recordHit(summary, CAT_SOLANA_PRIVKEY, 1);
          scrubbedVal = PLACEHOLDER_SOLANA_PRIVKEY;
        } else if (this.isSeedWordList(val, isSeedLabel(key))) {
          recordHit(summary, CAT_SEED_PHRASE, 1);
          scrubbedVal = PLACEHOLDER_SEED_PHRASE;
        } else if (cls === NameClass.Strong && val.length > 0) {
          recordHit(summary, CAT_SENSITIVE_FIELD, 1);
          scrubbedVal = PLACEHOLDER_SENSITIVE_FIELD;
        } else {
          scrubbedVal = this.scrubJsonValue(val, summary, depth, publicHash, seen);
        }
      } else if (typeof val === "number" || typeof val === "bigint" || val instanceof JsonNumber) {
        const text = numberText(val);
        const decided = text === null ? null : this.numberPlaceholder(key, cls, text);
        if (decided !== null) {
          recordHit(summary, decided[1], 1);
          scrubbedVal = decided[0];
        } else {
          scrubbedVal = typeof val === "bigint" ? val.toString() : val;
        }
      } else if (isPlainObject(val) && !seen?.has(val)) {
        if (this.isNumberedSeedObject(val, isSeedLabel(key))) {
          recordHit(summary, CAT_SEED_PHRASE, 1);
          scrubbedVal = PLACEHOLDER_SEED_PHRASE;
        } else {
          scrubbedVal = this.scrubJsonMap(val, summary, depth, seen);
        }
      } else {
        scrubbedVal = this.scrubJsonValue(val, summary, depth, publicHash, seen);
      }

      setKey(out, outKey, scrubbedVal);
    }

    seen?.delete(map);
    return out;
  }

  /** Decides whether a string under `key` is replaced because of the field's name. */
  private fieldPlaceholder(key: string, cls: NameClass, value: string): [string, string] | null {
    let secret: boolean;
    if (cls === NameClass.None) {
      secret = false;
    } else if (cls === NameClass.Strong) {
      secret = !isNonSecretValue(value);
    } else {
      secret = valueIsSecretFor(cls, value);
    }
    if (secret) {
      if (isExactBareHex64(trim(value))) {
        return [PLACEHOLDER_EVM_PRIVKEY, CAT_EVM_PRIVKEY];
      }
      return [PLACEHOLDER_SENSITIVE_FIELD, CAT_SENSITIVE_FIELD];
    }
    const segments = nameSegments(key);
    if (segments.length === 0) {
      return null;
    }
    const last = segments[segments.length - 1];
    const joined = segments.join("");
    const digits = digitsOf(value);
    const numberLike = NUMBER_LIKE_RE.test(value);
    const hasAlpha = /[A-Za-z]/.test(value);
    if ((last === "ssn" || joined.endsWith("socialsecuritynumber")) && digits.length === 9 && numberLike) {
      return [PLACEHOLDER_SSN, CAT_SSN];
    }
    if (
      (PHONE_FIELDS.has(last) || joined.endsWith("phonenumber")) &&
      numberLike &&
      digits.length >= 7 &&
      digits.length <= 15
    ) {
      return [PLACEHOLDER_PHONE, CAT_PHONE];
    }
    if (isPiiFieldName(key)) {
      if (isCardNumber(digits)) {
        return [PLACEHOLDER_CREDIT_CARD, CAT_CREDIT_CARD];
      }
      if ((last === "cvv" || last === "cvc") && numberLike && digits.length >= 3 && digits.length <= 4) {
        return [PLACEHOLDER_SENSITIVE_FIELD, CAT_SENSITIVE_FIELD];
      }
    }
    const streetField = STREET_FIELDS.has(joined) || STREET_FIELDS.has(last);
    if (streetField && digits.length > 0 && hasAlpha && value.includes(" ")) {
      return [PLACEHOLDER_ADDRESS, CAT_ADDRESS];
    }
    if ((ADDRESS_FIELDS.has(last) || joined.endsWith("address")) && startsLikeStreet(value)) {
      return [PLACEHOLDER_ADDRESS, CAT_ADDRESS];
    }
    return null;
  }

  /** Decides whether a number under `key` is replaced because of the field's name. */
  private numberPlaceholder(key: string, cls: NameClass, number: string): [string, string] | null {
    const whole = ALL_DIGITS_RE.test(number);
    if (cls === NameClass.Strong) {
      return [PLACEHOLDER_SENSITIVE_FIELD, CAT_SENSITIVE_FIELD];
    }
    if (cls === NameClass.WeakDigits && whole && number.length >= 4 && number.length <= 12) {
      return [PLACEHOLDER_SENSITIVE_FIELD, CAT_SENSITIVE_FIELD];
    }
    if (!whole) {
      return null;
    }
    const segments = nameSegments(key);
    if (segments.length === 0) {
      return null;
    }
    const last = segments[segments.length - 1];
    const joined = segments.join("");
    const digits = digitsOf(number);
    if ((last === "ssn" || joined.endsWith("socialsecuritynumber")) && digits.length >= 8 && digits.length <= 9) {
      return [PLACEHOLDER_SSN, CAT_SSN];
    }
    if (isPiiFieldName(key) && isCardNumber(digits)) {
      return [PLACEHOLDER_CREDIT_CARD, CAT_CREDIT_CARD];
    }
    if ((PHONE_FIELDS.has(last) || joined.endsWith("phonenumber")) && digits.length >= 7 && digits.length <= 15) {
      return [PLACEHOLDER_PHONE, CAT_PHONE];
    }
    return null;
  }

  /** Classifies a field name. Names listed in the configuration always count as secrets. */
  private classForKey(key: string): NameClass {
    const last = lastDotted(key);
    if (
      this.sensitiveFields.has(normalizeFieldName(key)) ||
      (last !== null && this.sensitiveFields.has(normalizeFieldName(last)))
    ) {
      return NameClass.Strong;
    }
    return classifyName(key);
  }
}
