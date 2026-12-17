/**
 * Small text helpers shared by the scrubbing rules.
 *
 * The Rust scrubber (`fm-redact`) measures text in UTF-8 bytes and uses Unicode white space.
 * JavaScript strings are UTF-16, so the helpers here give the same answers for both.
 */

/** The characters Rust treats as white space (`char::is_whitespace`). */
const WHITESPACE_CLASS =
  "\\t\\n\\v\\f\\r \\u0085\\u00a0\\u1680\\u2000-\\u200a\\u2028\\u2029\\u202f\\u205f\\u3000";

/** Every character outside {@link WHITESPACE_CLASS}: Rust's `\S`. */
const NON_WHITESPACE_CLASS =
  "\\u0000-\\u0008\\u000e-\\u001f\\u0021-\\u0084\\u0086-\\u009f\\u00a1-\\u167f\\u1681-\\u1fff" +
  "\\u200b-\\u2027\\u202a-\\u202e\\u2030-\\u205e\\u2060-\\u2fff\\u{3001}-\\u{10ffff}";

/** A character that can be part of a word, as the Rust `regex` crate defines `\w`. */
const WORD_CLASS = "[\\p{Alphabetic}\\p{M}\\p{Nd}\\p{Pc}\\p{Join_Control}]";

/** A Rust `\b`: a word character on one side and none on the other. */
const WORD_BOUNDARY =
  `(?:(?<=${WORD_CLASS})(?!${WORD_CLASS})|(?<!${WORD_CLASS})(?=${WORD_CLASS}))`;

/**
 * Compiles a pattern written for the Rust `regex` crate.
 *
 * A leading `(?i)` becomes the `i` flag, `\s` and `\S` become Rust's white space sets and `\b`
 * Rust's Unicode word boundary. Every pattern runs in Unicode mode so that one character is one
 * code point, as in Rust.
 */
export function rx(pattern: string, extraFlags = "g"): RegExp {
  let source = pattern;
  let flags = `u${extraFlags}`;
  if (source.startsWith("(?i)")) {
    source = source.slice(4);
    flags += "i";
  }
  let out = "";
  let inClass = false;
  for (let i = 0; i < source.length; i += 1) {
    const ch = source[i];
    if (ch === "\\") {
      const next = source[i + 1];
      if (next === "s") {
        out += inClass ? WHITESPACE_CLASS : `[${WHITESPACE_CLASS}]`;
      } else if (next === "S") {
        out += inClass ? NON_WHITESPACE_CLASS : `[${NON_WHITESPACE_CLASS}]`;
      } else if (next === "b" && !inClass) {
        out += WORD_BOUNDARY;
      } else {
        out += ch + next;
      }
      i += 1;
      continue;
    }
    if (ch === "[" && !inClass) {
      inClass = true;
    } else if (ch === "]" && inClass) {
      inClass = false;
    }
    out += ch;
  }
  return new RegExp(out, flags);
}

/** Same as {@link rx} but for a yes or no test, so it keeps no position between calls. */
export function rxTest(pattern: string): RegExp {
  return rx(pattern, "");
}

export function isWhitespaceCode(code: number): boolean {
  if (code < 0x80) {
    return code === 0x20 || (code >= 0x09 && code <= 0x0d);
  }
  return (
    code === 0x85 ||
    code === 0xa0 ||
    code === 0x1680 ||
    (code >= 0x2000 && code <= 0x200a) ||
    code === 0x2028 ||
    code === 0x2029 ||
    code === 0x202f ||
    code === 0x205f ||
    code === 0x3000
  );
}

/** Space, tab, line feed, form feed and carriage return: Rust's `u8::is_ascii_whitespace`. */
export function isAsciiWhitespaceCode(code: number): boolean {
  return code === 0x20 || code === 0x09 || code === 0x0a || code === 0x0c || code === 0x0d;
}

/** Trims Rust white space from both ends. */
export function trim(text: string): string {
  let start = 0;
  let end = text.length;
  while (start < end && isWhitespaceCode(text.charCodeAt(start))) {
    start += 1;
  }
  while (end > start && isWhitespaceCode(text.charCodeAt(end - 1))) {
    end -= 1;
  }
  return start === 0 && end === text.length ? text : text.slice(start, end);
}

const HAS_WHITESPACE = rxTest("\\s");
const NON_ASCII = /[^\x00-\x7f]/;
const UPPER = /[A-Z]/;

export function hasWhitespace(text: string): boolean {
  return HAS_WHITESPACE.test(text);
}

export function isAscii(text: string): boolean {
  return !NON_ASCII.test(text);
}

/** Lowercases `A` to `Z` only, as Rust's `to_ascii_lowercase` does. */
export function asciiLower(text: string): string {
  if (!UPPER.test(text)) {
    return text;
  }
  if (isAscii(text)) {
    return text.toLowerCase();
  }
  return text.replace(/[A-Z]+/g, (run) => run.toLowerCase());
}

function isHighSurrogate(code: number): boolean {
  return code >= 0xd800 && code <= 0xdbff;
}

function isLowSurrogate(code: number): boolean {
  return code >= 0xdc00 && code <= 0xdfff;
}

/** Returns `true` when `index` falls between the two halves of one character. */
export function splitsCharacter(text: string, index: number): boolean {
  return (
    index > 0 &&
    index < text.length &&
    isLowSurrogate(text.charCodeAt(index)) &&
    isHighSurrogate(text.charCodeAt(index - 1))
  );
}

/** Length in UTF-8 bytes. */
export function byteLength(text: string): number {
  const len = text.length;
  if (!NON_ASCII.test(text)) {
    return len;
  }
  let bytes = len;
  for (let i = 0; i < len; i += 1) {
    const code = text.charCodeAt(i);
    if (code < 0x80) {
      continue;
    }
    if (code < 0x800) {
      bytes += 1;
    } else if (isHighSurrogate(code) && i + 1 < len && isLowSurrogate(text.charCodeAt(i + 1))) {
      bytes += 2;
      i += 1;
    } else {
      bytes += 2;
    }
  }
  return bytes;
}

/** Length in characters (code points). */
export function charCount(text: string): number {
  const len = text.length;
  if (!NON_ASCII.test(text)) {
    return len;
  }
  let count = len;
  for (let i = 0; i + 1 < len; i += 1) {
    if (isHighSurrogate(text.charCodeAt(i)) && isLowSurrogate(text.charCodeAt(i + 1))) {
      count -= 1;
      i += 1;
    }
  }
  return count;
}

const ENCODER = new TextEncoder();

/** Number of different UTF-8 byte values in `text`. */
export function distinctBytes(text: string): number {
  const seen = new Uint8Array(256);
  let count = 0;
  if (!NON_ASCII.test(text)) {
    for (let i = 0; i < text.length; i += 1) {
      const code = text.charCodeAt(i);
      if (seen[code] === 0) {
        seen[code] = 1;
        count += 1;
      }
    }
    return count;
  }
  for (const byte of ENCODER.encode(text)) {
    if (seen[byte] === 0) {
      seen[byte] = 1;
      count += 1;
    }
  }
  return count;
}

/**
 * Start of the window that ends at `at` and is at most `width` UTF-8 bytes long.
 *
 * Rust cuts the window at a byte offset and then moves to a character boundary. `extend` says
 * which way: `true` keeps a character that straddles the cut, `false` drops it.
 */
export function windowStart(text: string, at: number, width: number, extend: boolean): number {
  let index = at;
  let bytes = 0;
  while (index > 0 && bytes < width) {
    const code = text.charCodeAt(index - 1);
    let size = 3;
    let units = 1;
    if (code < 0x80) {
      size = 1;
    } else if (code < 0x800) {
      size = 2;
    } else if (isLowSurrogate(code) && index >= 2 && isHighSurrogate(text.charCodeAt(index - 2))) {
      size = 4;
      units = 2;
    }
    if (bytes + size > width) {
      if (extend) {
        index -= units;
      }
      break;
    }
    bytes += size;
    index -= units;
  }
  return index;
}

/** End of the window that starts at `at` and holds whole characters within `width` UTF-8 bytes. */
export function windowEnd(text: string, at: number, width: number): number {
  const len = text.length;
  let index = at;
  let bytes = 0;
  while (index < len && bytes < width) {
    const code = text.charCodeAt(index);
    let size = 3;
    let units = 1;
    if (code < 0x80) {
      size = 1;
    } else if (code < 0x800) {
      size = 2;
    } else if (isHighSurrogate(code) && index + 1 < len && isLowSurrogate(text.charCodeAt(index + 1))) {
      size = 4;
      units = 2;
    }
    if (bytes + size > width) {
      break;
    }
    bytes += size;
    index += units;
  }
  return index;
}

/** Orders two strings the way Rust orders them: by code point, which is also UTF-8 byte order. */
export function compareCodePoints(a: string, b: string): number {
  const len = Math.min(a.length, b.length);
  for (let i = 0; i < len; i += 1) {
    let x = a.charCodeAt(i);
    let y = b.charCodeAt(i);
    if (x === y) {
      continue;
    }
    // Surrogate halves stand for characters above U+FFFF, so they sort after the rest.
    if (x >= 0xd800 && y >= 0xd800) {
      x += x <= 0xdfff ? 0x2000 : -0x800;
      y += y <= 0xdfff ? 0x2000 : -0x800;
    }
    return x - y;
  }
  return a.length - b.length;
}

/** Replace part of a match and look at the last `keep` characters of the match again. */
export class ReplacePrefix {
  constructor(
    readonly text: string,
    readonly keep: number,
  ) {}
}

/**
 * What to do with one match found by {@link scan}:
 * a string replaces the whole match, a number leaves the match alone and looks again from that
 * offset, `null` leaves the match alone and looks again after it.
 */
export type Step = string | number | null | ReplacePrefix;

/** Walks every match of `re` (a global pattern) in `input` and lets `decide` rewrite it. */
export function scan(
  input: string,
  re: RegExp,
  decide: (input: string, match: RegExpExecArray) => Step,
): [string, number] {
  const len = input.length;
  let out: string[] | null = null;
  let last = 0;
  let pos = 0;
  let hits = 0;
  while (pos <= len) {
    re.lastIndex = pos;
    const match = re.exec(input);
    if (match === null) {
      break;
    }
    const start = match.index;
    const end = start + match[0].length;
    const step = decide(input, match);
    let next: number;
    if (typeof step === "string") {
      (out ??= []).push(input.slice(last, start), step);
      last = end;
      hits += 1;
      next = end;
    } else if (typeof step === "number") {
      next = Math.max(step, start + 1);
    } else if (step === null) {
      next = end;
    } else {
      (out ??= []).push(input.slice(last, start), step.text);
      last = end - step.keep;
      hits += 1;
      next = last;
    }
    if (next <= pos) {
      next = pos + 1;
    }
    while (splitsCharacter(input, next)) {
      next += 1;
    }
    pos = next;
  }
  if (out === null) {
    return [input, 0];
  }
  out.push(input.slice(last));
  return [out.join(""), hits];
}

/** Builds a result from `[start, end)` spans that are each replaced by `placeholder`. */
export function replaceSpans(
  input: string,
  spans: ReadonlyArray<readonly [number, number]>,
  placeholder: string,
): string {
  const parts: string[] = [];
  let cursor = 0;
  for (const [start, end] of spans) {
    parts.push(input.slice(cursor, start), placeholder);
    cursor = end;
  }
  parts.push(input.slice(cursor));
  return parts.join("");
}

/** Adds `count` scrubbed values of `category` to a summary. */
export function recordHit(
  summary: { secrets_scrubbed: number; categories: string[] },
  category: string,
  count: number,
): void {
  if (count <= 0) {
    return;
  }
  summary.secrets_scrubbed += count;
  if (!summary.categories.includes(category)) {
    summary.categories.push(category);
  }
}
