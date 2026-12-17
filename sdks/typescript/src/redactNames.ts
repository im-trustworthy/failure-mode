/**
 * Field-name classification and value checks shared by the JSON and free-text rules.
 * Mirrors `fm-redact/src/names.rs`.
 *
 * A name is `Strong` when it ends in a word that names a secret (`db_password`, `X-Api-Key`).
 * It is weak when it ends in a word that often, but not always, names one (`token`, `pin`).
 * It is `Qualified` when a secret word is followed by something else (`password_policy`).
 * Strong names are scrubbed unless the value is plainly not a secret, weak names only when the
 * value looks like one, and qualified names only when the value is one long random string.
 */

import {
  asciiLower,
  byteLength,
  charCount,
  distinctBytes,
  hasWhitespace,
  isWhitespaceCode,
  trim,
} from "./redactText.js";

/** How strongly a field name suggests that its value is a secret. */
export const enum NameClass {
  None = 0,
  Strong = 1,
  /** A value of 8 or more characters that mixes letters and digits. */
  WeakToken = 2,
  /** A value of 20 or more characters that mixes letters and digits. */
  WeakLong = 3,
  /** 4 to 12 digits, or a value that passes the token test. */
  WeakDigits = 4,
  /** A session id: 16 or more random characters that are not written as a UUID. */
  WeakSession = 5,
  Qualified = 6,
}

const STRONG_WORDS: ReadonlySet<string> = new Set([
  "accesstoken",
  "accountkey",
  "apikey",
  "apisecret",
  "apitoken",
  "authkey",
  "authorization",
  "authtoken",
  "bearertoken",
  "bottoken",
  "clientsecret",
  "cookie",
  "credential",
  "credentials",
  "csrf",
  "csrftoken",
  "encryptionkey",
  "idtoken",
  "masterkey",
  "mnemonic",
  "passphrase",
  "passwd",
  "password",
  "privatekey",
  "privkey",
  "pwd",
  "refreshtoken",
  "secret",
  "secretaccesskey",
  "secretkey",
  "seedphrase",
  "sessionkey",
  "sessiontoken",
  "setcookie",
  "sharedaccesskey",
  "signingkey",
  "walletsecret",
  "xprv",
  "xsrf",
  "xsrftoken",
]);

const STRONG_SUFFIXES: readonly string[] = ["password", "passwd", "passphrase", "secret"];

const WEAK_TOKEN_WORDS: ReadonlySet<string> = new Set([
  "accesskey",
  "auth",
  "bearer",
  "cred",
  "creds",
  "jwt",
  "pass",
  "pat",
  "session",
  "sid",
  "token",
]);
const WEAK_LONG_WORDS: ReadonlySet<string> = new Set(["code", "key"]);
const WEAK_SESSION_WORDS: ReadonlySet<string> = new Set([
  "jsessionid",
  "phpsessid",
  "sessid",
  "sessionid",
]);
const WEAK_DIGIT_WORDS: ReadonlySet<string> = new Set(["otp", "pin"]);

/** Trailing words that say how a value is written, not what it is (`private_key_pem`). */
const TRANSPARENT_WORDS: ReadonlySet<string> = new Set([
  "b64",
  "base64",
  "confirm",
  "confirmation",
  "current",
  "data",
  "hex",
  "new",
  "old",
  "pem",
  "plain",
  "plaintext",
  "raw",
  "str",
  "string",
  "text",
  "val",
  "value",
]);

const TOKEN_CURSOR_WORDS: ReadonlySet<string> = new Set([
  "page",
  "next",
  "cursor",
  "continuation",
  "resume",
  "pagination",
]);

/** Field names whose direct value is personal data, not a credential. */
const PII_FIELD_WORDS: ReadonlySet<string> = new Set([
  "ssn",
  "socialsecuritynumber",
  "socialsecurity",
  "cardnumber",
  "creditcard",
  "creditcardnumber",
  "ccnumber",
  "cvv",
  "cvc",
]);

const PRIVATE_KEY_WORDS: readonly string[] = [
  "privatekey",
  "privkey",
  "secretkey",
  "signingkey",
  "signerkey",
  "walletkey",
  "deployerkey",
];

const PK_PREFIXES: ReadonlySet<string> = new Set([
  "signer",
  "deployer",
  "wallet",
  "owner",
  "admin",
  "eth",
  "evm",
  "sol",
]);

const STOP_VALUES: ReadonlySet<string> = new Set([
  "null",
  "none",
  "nil",
  "undefined",
  "true",
  "false",
  "yes",
  "no",
  "on",
  "off",
  "required",
  "optional",
  "redacted",
  "hidden",
  "masked",
  "removed",
  "omitted",
  "empty",
  "unset",
  "n/a",
  "na",
  "tbd",
  "missing",
  "invalid",
  "expired",
  "incorrect",
  "wrong",
  "disabled",
  "enabled",
  "set",
  "prompt",
  "ask",
  "stdin",
  "bearer",
  "basic",
  "digest",
  "negotiate",
  "token",
]);

const CODE_REFERENCE_PREFIXES: readonly string[] = [
  "process.env",
  "os.environ",
  "os.getenv",
  "system.getenv",
  "getenv(",
  "env.",
  "env[",
  "env(",
  "secrets.",
  "vars.",
  "config.",
  "settings.",
  "self.",
  "this.",
  "args.",
  "opts.",
  "options.",
  "params.",
  "props.",
  "ctx.",
  "context.",
  "req.",
  "request.",
  "event.",
  "input.",
];

/** Start and end marks of a protected block of encoded binary data (see `redactEncoded`). */
export const BLOB_OPEN = "\ue000";
export const BLOB_CLOSE = "\ue001";

const DIGIT = /[0-9]/;
const ALPHA = /[A-Za-z]/;
const UPPER = /[A-Z]/;
const LOWER = /[a-z]/;
const ALL_DIGITS = /^[0-9]+$/;
const ALL_ALPHA = /^[A-Za-z]+$/;
const ALL_UPPER = /^[A-Z]+$/;
const TAIL_LOWER = /^.[a-z]*$/;
const MASK_ONLY = /^[*xX•.·\-_#?…]+$/u;
const UUID = /^[0-9A-Fa-f]{8}-[0-9A-Fa-f]{4}-[0-9A-Fa-f]{4}-[0-9A-Fa-f]{4}-[0-9A-Fa-f]{12}$/;
const OPAQUE_CHARS = /^[A-Za-z0-9+/_=.~%-]*$/;
const WORD_SPLIT = /[_\-./:|]/;

/** Splits a field name into lowercase words on `_`, `-`, `.`, white space and camelCase steps. */
export function nameSegments(key: string): string[] {
  const parts: string[] = [];
  let cur = "";
  let prevLower = false;
  for (let i = 0; i < key.length; i += 1) {
    const code = key.charCodeAt(i);
    if (code === 0x5f || code === 0x2d || code === 0x2e || isWhitespaceCode(code)) {
      if (cur.length > 0) {
        parts.push(cur);
        cur = "";
      }
      prevLower = false;
      continue;
    }
    const upper = code >= 0x41 && code <= 0x5a;
    const lower = code >= 0x61 && code <= 0x7a;
    if (upper && prevLower && cur.length > 0) {
      parts.push(cur);
      cur = "";
    }
    prevLower = lower;
    if (lower || (code >= 0x30 && code <= 0x39)) {
      cur += key[i];
    } else if (upper) {
      cur += String.fromCharCode(code + 32);
    }
  }
  if (cur.length > 0) {
    parts.push(cur);
  }
  return parts;
}

function strongAt(segs: readonly string[], end: number): boolean {
  const last = segs[end];
  if (STRONG_WORDS.has(last)) {
    return true;
  }
  for (const suffix of STRONG_SUFFIXES) {
    if (last.length > suffix.length && last.endsWith(suffix)) {
      return true;
    }
  }
  for (let width = 2; width <= 3; width += 1) {
    if (end + 1 >= width) {
      let joined = "";
      for (let i = end + 1 - width; i <= end; i += 1) {
        joined += segs[i];
      }
      if (STRONG_WORDS.has(joined)) {
        return true;
      }
    }
  }
  return false;
}

function weakAt(segs: readonly string[], end: number): NameClass {
  const last = segs[end];
  if (last === "token" && end > 0 && TOKEN_CURSOR_WORDS.has(segs[end - 1])) {
    return NameClass.None;
  }
  if (WEAK_SESSION_WORDS.has(last)) {
    return NameClass.WeakSession;
  }
  if (WEAK_TOKEN_WORDS.has(last)) {
    return NameClass.WeakToken;
  }
  if (end > 0) {
    const joined = segs[end - 1] + last;
    if (WEAK_SESSION_WORDS.has(joined)) {
      return NameClass.WeakSession;
    }
    if (WEAK_TOKEN_WORDS.has(joined)) {
      return NameClass.WeakToken;
    }
  }
  if (WEAK_LONG_WORDS.has(last)) {
    return NameClass.WeakLong;
  }
  if (WEAK_DIGIT_WORDS.has(last)) {
    return NameClass.WeakDigits;
  }
  return NameClass.None;
}

function classifyUncached(key: string): NameClass {
  const segs = nameSegments(key);
  while (segs.length > 1) {
    const last = segs[segs.length - 1];
    if (TRANSPARENT_WORDS.has(last) || ALL_DIGITS.test(last)) {
      segs.pop();
    } else {
      break;
    }
  }
  if (segs.length === 0) {
    return NameClass.None;
  }
  const end = segs.length - 1;
  if (strongAt(segs, end)) {
    return NameClass.Strong;
  }
  const weak = weakAt(segs, end);
  if (weak !== NameClass.None) {
    return weak;
  }
  for (let idx = 0; idx < end; idx += 1) {
    if (strongAt(segs, idx) || weakAt(segs, idx) !== NameClass.None) {
      return NameClass.Qualified;
    }
  }
  return NameClass.None;
}

// The same few names come up again and again in a run, so remember their class.
const CLASS_CACHE = new Map<string, NameClass>();
const CLASS_CACHE_LIMIT = 4096;
const CLASS_CACHE_MAX_KEY = 128;

/** Classifies a field name, a flag name, a header name or a `KEY=` name. */
export function classifyName(key: string): NameClass {
  if (key.length > CLASS_CACHE_MAX_KEY) {
    return classifyUncached(key);
  }
  const cached = CLASS_CACHE.get(key);
  if (cached !== undefined) {
    return cached;
  }
  const computed = classifyUncached(key);
  if (CLASS_CACHE.size >= CLASS_CACHE_LIMIT) {
    CLASS_CACHE.clear();
  }
  CLASS_CACHE.set(key, computed);
  return computed;
}

/** Returns `true` when the name says the value is a signing or private key. */
export function isPrivateKeyName(key: string): boolean {
  const joined = nameSegments(key).join("");
  if (PRIVATE_KEY_WORDS.some((word) => joined.includes(word)) || joined === "pk") {
    return true;
  }
  return (
    joined.endsWith("pk") &&
    joined.length <= 12 &&
    joined.length > 2 &&
    PK_PREFIXES.has(joined.slice(0, joined.length - 2))
  );
}

/** Returns `true` for field names that hold a card number, a card code or a US SSN. */
export function isPiiFieldName(key: string): boolean {
  const segs = nameSegments(key);
  if (PII_FIELD_WORDS.has(segs.join(""))) {
    return true;
  }
  if (segs.length >= 1 && PII_FIELD_WORDS.has(segs[segs.length - 1])) {
    return true;
  }
  return segs.length >= 2 && PII_FIELD_WORDS.has(segs[segs.length - 2] + segs[segs.length - 1]);
}

/**
 * Returns `true` when a value can not be a secret: empty, already scrubbed, masked, a
 * placeholder, a variable reference or an ordinary status word.
 */
export function isNonSecretValue(value: string): boolean {
  const v = trim(value);
  if (v.length === 0 || v.includes("[REDACTED:")) {
    return true;
  }
  if (v.startsWith("$") || v.startsWith("{{") || v.startsWith("%(")) {
    return true;
  }
  const first = v.charCodeAt(0);
  const last = v.charCodeAt(v.length - 1);
  if (
    (first === 0x3c && last === 0x3e) ||
    (first === 0x7b && last === 0x7d) ||
    (first === 0x25 && last === 0x25 && v.length > 2)
  ) {
    return true;
  }
  if (MASK_ONLY.test(v)) {
    return true;
  }
  const lower = asciiLower(v);
  if (STOP_VALUES.has(lower)) {
    return true;
  }
  for (const prefix of CODE_REFERENCE_PREFIXES) {
    if (lower.startsWith(prefix)) {
      return true;
    }
  }
  return false;
}

/** Returns `true` for the 8-4-4-4-12 hex form of a UUID. */
export function isUuid(value: string): boolean {
  return value.length === 36 && UUID.test(value);
}

function mixedCase(value: string): boolean {
  return UPPER.test(value) && LOWER.test(value);
}

function isRandomPart(part: string): boolean {
  if (part.length < 6 || byteLength(part) < 16 || part.includes(".")) {
    return false;
  }
  return (DIGIT.test(part) && ALPHA.test(part)) || mixedCase(part);
}

/**
 * Returns `true` when a value is written like a file path or a URL. A base64 secret can start
 * with `/` too, so a value with a long random stretch between its slashes is not a path.
 */
export function isPathLike(value: string): boolean {
  const v = trim(value);
  const prefixed =
    v.startsWith("/") ||
    v.startsWith("~/") ||
    v.startsWith("./") ||
    v.startsWith("../") ||
    v.includes("://") ||
    (v.length >= 3 &&
      ALPHA.test(v[0]) &&
      v.charCodeAt(1) === 0x3a &&
      (v.charCodeAt(2) === 0x5c || v.charCodeAt(2) === 0x2f));
  if (!prefixed) {
    return false;
  }
  for (const part of v.split("/")) {
    if (isRandomPart(part)) {
      return false;
    }
  }
  return true;
}

/**
 * Returns `true` when a value is built from plain words joined by `_`, `-`, `.`, `/`, `:` or `|`
 * and no part of it is a long random string. Such values are names, paths and codes.
 */
export function isWordy(value: string): boolean {
  let words = 0;
  for (const part of value.split(WORD_SPLIT)) {
    if (part.length < 3) {
      continue;
    }
    if (
      part.length >= 6 &&
      byteLength(part) >= 16 &&
      ((DIGIT.test(part) && ALPHA.test(part)) || mixedCase(part))
    ) {
      return false;
    }
    if (ALL_ALPHA.test(part) && (TAIL_LOWER.test(part) || ALL_UPPER.test(part))) {
      words += 1;
    }
  }
  return words >= 2;
}

/**
 * Returns `true` when a value has the shape of a generated secret: no spaces, at least
 * `minLen` characters, and letters mixed with digits (or a long mix of upper and lower case).
 */
export function looksSecret(value: string, minLen: number): boolean {
  const v = trim(value);
  if (v.includes(BLOB_OPEN)) {
    return true;
  }
  if (v.length < minLen || charCount(v) < minLen || hasWhitespace(v)) {
    return false;
  }
  if (isNonSecretValue(v) || isPathLike(v)) {
    return false;
  }
  if (isWordy(v)) {
    return false;
  }
  if (DIGIT.test(v) && ALPHA.test(v)) {
    return true;
  }
  return mixedCase(v) && byteLength(v) >= 20 && distinctBytes(v) >= 12;
}

/**
 * Returns `true` when a value is one long random-looking string with no separators that a
 * path, a URL, an ARN or a sentence would have.
 */
export function isOpaque(value: string): boolean {
  const v = trim(value);
  if (v.includes(BLOB_OPEN)) {
    return true;
  }
  return looksSecret(v, 20) && OPAQUE_CHARS.test(v);
}

/** Decides whether a value under a classified name is scrubbed. */
export function valueIsSecretFor(nameClass: NameClass, value: string): boolean {
  const v = trim(value);
  switch (nameClass) {
    case NameClass.None:
      return false;
    case NameClass.Strong:
      return !isNonSecretValue(v) && charCount(v) >= 3;
    case NameClass.WeakToken:
      return looksSecret(v, 8);
    case NameClass.WeakLong:
      return looksSecret(v, 20);
    case NameClass.WeakSession:
      return !isUuid(v) && looksSecret(v, 16);
    case NameClass.WeakDigits:
      return (v.length >= 4 && v.length <= 12 && ALL_DIGITS.test(v)) || looksSecret(v, 8);
    default:
      return isOpaque(v);
  }
}
