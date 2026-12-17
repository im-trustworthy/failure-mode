/**
 * Personal data: email addresses, US Social Security numbers, payment cards, IBANs, phone
 * numbers, street addresses and the account name inside a home-folder path.
 * Mirrors `fm-redact/src/pii.rs`.
 *
 * Phone numbers and addresses are only matched in forms that rarely mean anything else: a
 * labelled number, a `+` country code, a `tel:` link, a US number with its area code in
 * brackets, a US street line that ends in a state and ZIP code, a PO box.
 */

import type { RedactionSummary } from "./types.js";
import { asciiLower, recordHit, rx, scan, windowStart } from "./redactText.js";

export const PLACEHOLDER_EMAIL = "[REDACTED:EMAIL]";
export const PLACEHOLDER_SSN = "[REDACTED:SSN]";
export const PLACEHOLDER_CREDIT_CARD = "[REDACTED:CREDIT_CARD]";
export const PLACEHOLDER_IBAN = "[REDACTED:IBAN]";
export const PLACEHOLDER_PHONE = "[REDACTED:PHONE]";
export const PLACEHOLDER_ADDRESS = "[REDACTED:ADDRESS]";
export const PLACEHOLDER_USER = "[REDACTED:USER]";
export const CAT_EMAIL = "EMAIL";
export const CAT_SSN = "SSN";
export const CAT_CREDIT_CARD = "CREDIT_CARD";
export const CAT_IBAN = "IBAN";
export const CAT_PHONE = "PHONE";
export const CAT_ADDRESS = "ADDRESS";

function group(m: RegExpExecArray, idx: number): string {
  return m[idx] ?? "";
}

const EMAIL_RE = rx(
  String.raw`(^|[^A-Za-z0-9._%+-])([A-Za-z0-9._%+-]{1,64}@(?:[A-Za-z0-9-]{1,63}\.)+([A-Za-z]{2,24}))`,
);

/** File extensions that look like a top-level domain in the name of a double-density image. */
const FILE_EXTENSIONS: ReadonlySet<string> = new Set([
  "png", "jpg", "jpeg", "gif", "svg", "webp", "ico", "css", "js", "ts", "tsx", "jsx", "json",
  "map", "md", "txt", "html", "yml", "yaml", "lock", "toml", "py", "rs", "go", "rb",
]);

const SSN_RE = rx(String.raw`(^|[^0-9A-Za-z-])([0-9]{3}-[0-9]{2}-[0-9]{4})($|[^0-9A-Za-z-])`);

const SSN_LABELLED_RE = rx(
  String.raw`(?i)((?:^|[^A-Za-z0-9])(?:ssn|ss#|social security(?: number| no\.?)?|itin|tax ?id)` +
    String.raw`\\*["']?\s*(?:number|no\.?)?\s*[:=#]?\s*\\*["']?)([0-9]{3}[ .-]?[0-9]{2}[ .-]?[0-9]{4})($|[^0-9])`,
);

const NOT_SSN_CONTEXT_RE = rx(
  String.raw`(?i)part|model|sku|order|serial|item|ref|isbn|ticket|case|invoice|tracking|catalog|p/n|no\.`,
  "",
);

const CARD_RE = rx(
  String.raw`(^|[^0-9A-Za-z.+-])([0-9](?:(?:\r?\n|[ \t.-])?[0-9]){12,40})($|[^0-9A-Za-z])`,
);

const DIGIT_GROUP_RE = /[0-9]+/g;

const TRACK_RE = rx(String.raw`(%B)([0-9]{13,19})(\^)`);

const IBAN_RE = rx(
  String.raw`(^|[^A-Za-z0-9])([A-Z]{2}[0-9]{2}(?: ?[A-Z0-9]{4}){2,7}(?: ?[A-Z0-9]{1,3})?)($|[^A-Za-z0-9])`,
);

const PHONE_RES: readonly RegExp[] = [
  rx(String.raw`((?:^|[^A-Za-z0-9])tel:)(\+?[0-9][0-9().-]{6,18}[0-9])`),
  rx(String.raw`(^|[^A-Za-z0-9+])(\+[1-9](?:[ .-]?\(?[0-9]\)?){7,14})`),
  rx(String.raw`(^|[^0-9A-Za-z])(\([2-9][0-9]{2}\) ?[0-9]{3}[-. ][0-9]{4})`),
  rx(
    String.raw`(?i)((?:^|[^A-Za-z0-9])(?:phone|mobile|mob|cell|tel|telephone|fax|whatsapp|contact number|call me at)` +
      String.raw`\\*["']?\s*[.:=#]?\s*\\*["']?)(\+?[0-9(][0-9 ().-]{6,18}[0-9])`,
  ),
];

const US_ADDRESS_RE = rx(
  String.raw`(^|[^A-Za-z0-9])([0-9]{1,6} [A-Z][A-Za-z']+(?: [A-Z][A-Za-z']+){0,3} ` +
    String.raw`(?:Street|St|Avenue|Ave|Road|Rd|Lane|Ln|Drive|Dr|Court|Ct|Boulevard|Blvd|Way|Place|Pl|Terrace|Ter` +
    String.raw`|Circle|Cir|Highway|Hwy|Parkway|Pkwy|Square|Sq|Trail|Trl)\.?` +
    String.raw`[^\r\n]{0,60}?[^A-Za-z0-9][A-Z]{2} [0-9]{5}(?:-[0-9]{4})?)`,
);

const PO_BOX_RE = rx(
  String.raw`(^|[^A-Za-z0-9])(P\.?O\.? Box [0-9]{1,7}(?:, [A-Za-z .]{2,40}, [A-Z]{2} [0-9]{5}(?:-[0-9]{4})?)?)`,
);

const HOME_PATH_RE = rx(
  String.raw`((?:^|[^A-Za-z0-9._~%-])(?:/Users/|/home/|[A-Za-z]:(?:\\{1,2}|/)Users(?:\\{1,2}|/)))([^/\\\s"'<>:|*?]+)`,
);

const SHARED_HOME_NAMES: ReadonlySet<string> = new Set(["Shared", "Public", "Default"]);

export function digitsOf(text: string): number[] {
  const out: number[] = [];
  for (let i = 0; i < text.length; i += 1) {
    const c = text.charCodeAt(i);
    if (c >= 0x30 && c <= 0x39) {
      out.push(c - 0x30);
    }
  }
  return out;
}

/** Standard Luhn checksum validation for payment card numbers (13 to 19 digits). */
export function isValidLuhn(digits: readonly number[]): boolean {
  if (digits.length < 13 || digits.length > 19) {
    return false;
  }
  let sum = 0;
  let double = false;
  for (let i = digits.length - 1; i >= 0; i -= 1) {
    const d = digits[i];
    if (d < 0 || d > 9) {
      return false;
    }
    let val = d;
    if (double) {
      val *= 2;
      if (val > 9) {
        val -= 9;
      }
    }
    sum += val;
    double = !double;
  }
  return sum % 10 === 0;
}

function between(value: number, low: number, high: number): boolean {
  return value >= low && value <= high;
}

/** Returns `true` when the leading digits and the length match a card network. */
export function isCardShape(digits: readonly number[]): boolean {
  const n = digits.length;
  if (n < 12) {
    return false;
  }
  const prefix = (k: number): number => digits.slice(0, k).reduce((acc, d) => acc * 10 + d, 0);
  const p1 = prefix(1);
  const p2 = prefix(2);
  const p3 = prefix(3);
  const p4 = prefix(4);
  if (p1 === 4) {
    return n === 13 || n === 16 || n === 19;
  }
  if (between(p2, 51, 55) || between(p4, 2221, 2720)) {
    return n === 16;
  }
  if (p2 === 34 || p2 === 37) {
    return n === 15;
  }
  if (p4 === 6011 || p2 === 65 || between(p3, 644, 649) || p2 === 62 || between(p4, 3528, 3589)) {
    return between(n, 16, 19);
  }
  if (between(p3, 300, 305) || p2 === 36 || p2 === 38 || p2 === 39) {
    return between(n, 14, 19);
  }
  if (p2 === 50 || between(p2, 56, 69)) {
    return between(n, 12, 19);
  }
  return false;
}

/** Returns `true` when the digits are a plausible card number: a known network and a valid check digit. */
export function isCardNumber(digits: readonly number[]): boolean {
  return digits.length >= 13 && isCardShape(digits) && isValidLuhn(digits);
}

function separatorsAgree(text: string): boolean {
  let seen = -1;
  for (let i = 0; i < text.length; i += 1) {
    const c = text.charCodeAt(i);
    if ((c >= 0x30 && c <= 0x39) || c === 0x0d) {
      continue;
    }
    if (seen === -1) {
      seen = c;
    } else if (seen !== c) {
      return false;
    }
  }
  return true;
}

/** Finds the card number inside a run of digit groups. Returns its range within `run`. */
function findCard(run: string): [number, number] | null {
  const groups: Array<[number, number]> = [];
  DIGIT_GROUP_RE.lastIndex = 0;
  for (let m = DIGIT_GROUP_RE.exec(run); m !== null; m = DIGIT_GROUP_RE.exec(run)) {
    groups.push([m.index, m.index + m[0].length]);
  }
  for (let first = 0; first < groups.length; first += 1) {
    for (let last = groups.length - 1; last >= first; last -= 1) {
      const start = groups[first][0];
      const end = groups[last][1];
      const span = run.slice(start, end);
      const digits = digitsOf(span);
      if (digits.length > 19) {
        continue;
      }
      if (digits.length < 13) {
        break;
      }
      const decimal =
        (start > 0 && run.charCodeAt(start - 1) === 0x2e) ||
        (end < run.length && run.charCodeAt(end) === 0x2e);
      if (!decimal && separatorsAgree(span) && isCardNumber(digits)) {
        return [start, end];
      }
    }
  }
  return null;
}

function ibanIsValid(candidate: string): boolean {
  const compact = candidate.replaceAll(" ", "");
  if (compact.length < 15 || compact.length > 34) {
    return false;
  }
  const rotated = compact.slice(4) + compact.slice(0, 4);
  let rem = 0;
  for (let i = 0; i < rotated.length; i += 1) {
    const c = rotated.charCodeAt(i);
    if (c >= 0x30 && c <= 0x39) {
      rem = (rem * 10 + (c - 0x30)) % 97;
    } else {
      rem = (rem * 100 + (c - 0x41) + 10) % 97;
    }
  }
  return rem === 1;
}

function trimEndChars(value: string, chars: string): string {
  let end = value.length;
  while (end > 0 && chars.includes(value[end - 1])) {
    end -= 1;
  }
  return value.slice(0, end);
}

export function scrubPii(input: string, summary: RedactionSummary, digits: number): string {
  let text = input;
  if (text.includes("@")) {
    const [next, hits] = scan(text, EMAIL_RE, (source, m) => {
      const address = group(m, 2);
      const tld = asciiLower(group(m, 3));
      // `ssh://deploy@host.example.com` names a login on a host, not a mailbox.
      const at = m.index + group(m, 1).length;
      const inUrl = source.slice(0, at).endsWith("://");
      if (inUrl || address.startsWith("git@") || FILE_EXTENSIONS.has(tld)) {
        return null;
      }
      return `${group(m, 1)}${PLACEHOLDER_EMAIL}`;
    });
    text = next;
    recordHit(summary, CAT_EMAIL, hits);
  }
  if (digits < 7) {
    return text;
  }

  let ssnHits = 0;
  if (digits >= 9) {
    const [next, hits] = scan(
      text,
      SSN_LABELLED_RE,
      (_source, m) => `${group(m, 1)}${PLACEHOLDER_SSN}${group(m, 3)}`,
    );
    text = next;
    ssnHits = hits;
  }
  if (digits >= 9 && text.includes("-")) {
    const [next, hits] = scan(text, SSN_RE, (source, m) => {
      const number = group(m, 2);
      const at = m.index + group(m, 1).length;
      const from = windowStart(source, at, 24, false);
      const invalid =
        number.startsWith("000") || number.slice(4, 6) === "00" || number.slice(7) === "0000";
      if (invalid || NOT_SSN_CONTEXT_RE.test(source.slice(from, at))) {
        return at + 1;
      }
      return `${group(m, 1)}${PLACEHOLDER_SSN}${group(m, 3)}`;
    });
    text = next;
    ssnHits += hits;
  }
  recordHit(summary, CAT_SSN, ssnHits);

  if (digits >= 12) {
    const [next, hits] = scan(text, CARD_RE, (_source, m) => {
      const run = group(m, 2);
      const found = findCard(run);
      if (found === null) {
        return null;
      }
      const [start, end] = found;
      return `${group(m, 1)}${run.slice(0, start)}${PLACEHOLDER_CREDIT_CARD}${run.slice(end)}${group(m, 3)}`;
    });
    text = next;
    let cardHits = hits;
    if (text.includes("%B")) {
      const [after, trackHits] = scan(text, TRACK_RE, (_source, m) => {
        if (!isCardNumber(digitsOf(group(m, 2)))) {
          return null;
        }
        return `%B${PLACEHOLDER_CREDIT_CARD}^`;
      });
      text = after;
      cardHits += trackHits;
    }
    recordHit(summary, CAT_CREDIT_CARD, cardHits);

    const [afterIban, ibanHits] = scan(text, IBAN_RE, (_source, m) => {
      const whole = group(m, 2);
      let candidate = whole;
      for (let attempt = 0; attempt < 3; attempt += 1) {
        if (ibanIsValid(candidate)) {
          const rest = whole.slice(candidate.length);
          return `${group(m, 1)}${PLACEHOLDER_IBAN}${rest}${group(m, 3)}`;
        }
        const cut = candidate.lastIndexOf(" ");
        if (cut === -1) {
          break;
        }
        candidate = candidate.slice(0, cut);
      }
      return null;
    });
    text = afterIban;
    recordHit(summary, CAT_IBAN, ibanHits);
  }

  let phoneHits = 0;
  const phoneGuards = [text.includes("tel:"), text.includes("+"), text.includes("("), true];
  PHONE_RES.forEach((pattern, idx) => {
    if (!phoneGuards[idx]) {
      return;
    }
    const [next, hits] = scan(text, pattern, (_source, m) => {
      const number = trimEndChars(group(m, 2), ".- (");
      const count = digitsOf(number).length;
      if (count < 7 || count > 15) {
        return null;
      }
      return `${group(m, 1)}${PLACEHOLDER_PHONE}${group(m, 2).slice(number.length)}`;
    });
    text = next;
    phoneHits += hits;
  });
  recordHit(summary, CAT_PHONE, phoneHits);

  let addressHits = 0;
  for (const pattern of [US_ADDRESS_RE, PO_BOX_RE]) {
    if (digits < 6 && !text.includes(" Box ")) {
      break;
    }
    const [next, hits] = scan(text, pattern, (_source, m) => `${group(m, 1)}${PLACEHOLDER_ADDRESS}`);
    text = next;
    addressHits += hits;
  }
  recordHit(summary, CAT_ADDRESS, addressHits);
  return text;
}

/**
 * Replaces the account name in `/Users/<name>/`, `/home/<name>/` and `C:\Users\<name>\` paths.
 * The rest of the path stays readable. This is not counted as a scrubbed secret.
 */
export function maskHomePaths(text: string): string {
  if (!(text.includes("/Users/") || text.includes("/home/") || text.includes("Users\\"))) {
    return text;
  }
  return scan(text, HOME_PATH_RE, (_source, m) => {
    const name = group(m, 2);
    if (SHARED_HOME_NAMES.has(name) || name.startsWith("[REDACTED") || name.startsWith("$")) {
      return null;
    }
    return `${group(m, 1)}${PLACEHOLDER_USER}`;
  })[0];
}
