/**
 * Secrets that arrive wrapped: base64, hex, percent-encoding, or a JSON object in the middle of a
 * line of text. Each wrapper is opened once and the text inside goes through the same rules.
 * Mirrors `fm-redact/src/encoded.rs`.
 *
 * Long base64 that is not text (images, archives, raw key bytes) is set aside while the other
 * rules run, so a wallet-key pattern can not fire on a stretch of image data.
 */

import { BLOB_CLOSE, BLOB_OPEN, looksSecret } from "./redactNames.js";
import { isAsciiWhitespaceCode, rx } from "./redactText.js";

export const PLACEHOLDER_ENCODED_SECRET = "[REDACTED:ENCODED_SECRET]";
export const CAT_ENCODED_SECRET = "ENCODED_SECRET";

/** Base64 runs at least this long that do not decode to text are set aside untouched. */
const BLOB_MIN_LEN = 128;
const MAX_DECODE_LEN = 512 * 1024;
/** Measured in UTF-8 bytes, as in Rust. */
const MAX_JSON_SPAN = 256 * 1024;

const BASE64_RUN_RE = /[A-Za-z0-9+/_-]{20,}={0,2}/g;
const MEDIA_DATA_URI_RE =
  /data:(?:image|audio|video|font)\/[A-Za-z0-9.+-]+;base64,[A-Za-z0-9+/=]+/g;
const BLOB_MARK_RE = new RegExp(`${BLOB_OPEN}([0-9]+)${BLOB_CLOSE}`, "g");
const BASIC_PAIR_RE = rx(String.raw`^[^\s:]{1,64}:[^\s]{3,}$`, "");
const HEX_RE = /^[0-9A-Fa-f]*$/;

function isTextByte(b: number): boolean {
  return (b >= 0x20 && b <= 0x7e) || b === 0x09 || b === 0x0a || b === 0x0d;
}

function sextet(c: number): number {
  if (c >= 0x41 && c <= 0x5a) return c - 0x41;
  if (c >= 0x61 && c <= 0x7a) return c - 0x61 + 26;
  if (c >= 0x30 && c <= 0x39) return c - 0x30 + 52;
  if (c === 0x2b || c === 0x2d) return 62;
  if (c === 0x2f || c === 0x5f) return 63;
  return -1;
}

function hexValue(c: number): number {
  if (c >= 0x30 && c <= 0x39) return c - 0x30;
  if (c >= 0x61 && c <= 0x66) return c - 0x61 + 10;
  if (c >= 0x41 && c <= 0x46) return c - 0x41 + 10;
  return -1;
}

function trimEndEquals(run: string): string {
  let end = run.length;
  while (end > 0 && run.charCodeAt(end - 1) === 0x3d) {
    end -= 1;
  }
  return end === run.length ? run : run.slice(0, end);
}

/** Decodes standard or URL-safe base64 when the result is plain printable text. */
export function decodeBase64Text(run: string): string | null {
  const body = trimEndEquals(run);
  const standard = body.includes("+") || body.includes("/");
  const urlSafe = body.includes("-") || body.includes("_");
  if (
    (standard && urlSafe) ||
    body.length % 4 === 1 ||
    body.length < 8 ||
    body.length > MAX_DECODE_LEN
  ) {
    return null;
  }
  const codes: number[] = [];
  let acc = 0;
  let bits = 0;
  for (let i = 0; i < body.length; i += 1) {
    const value = sextet(body.charCodeAt(i));
    if (value < 0) {
      return null;
    }
    acc = ((acc << 6) | value) & 0xffffff;
    bits += 6;
    if (bits >= 8) {
      bits -= 8;
      const byte = (acc >> bits) & 0xff;
      if (!isTextByte(byte)) {
        return null;
      }
      codes.push(byte);
    }
  }
  return codesToString(codes);
}

function codesToString(codes: number[]): string {
  let out = "";
  for (let i = 0; i < codes.length; i += 8192) {
    out += String.fromCharCode(...codes.slice(i, i + 8192));
  }
  return out;
}

/** Decodes an even-length hex run when the result is plain printable text. */
export function decodeHexText(run: string): string | null {
  if (run.length % 2 === 1 || run.length > MAX_DECODE_LEN) {
    return null;
  }
  const codes: number[] = [];
  for (let i = 0; i < run.length; i += 2) {
    const hi = hexValue(run.charCodeAt(i));
    const lo = hexValue(run.charCodeAt(i + 1));
    if (hi < 0 || lo < 0) {
      return null;
    }
    const byte = hi * 16 + lo;
    if (!isTextByte(byte)) {
      return null;
    }
    codes.push(byte);
  }
  return codesToString(codes);
}

const ENCODER = new TextEncoder();
const STRICT_DECODER = new TextDecoder("utf-8", { fatal: true, ignoreBOM: true });

/** Decodes `%XX` escapes. Returns `null` when nothing changes or the bytes are not UTF-8. */
export function percentDecode(run: string): string | null {
  const bytes = ENCODER.encode(run);
  const out = new Uint8Array(bytes.length);
  let n = 0;
  let changed = false;
  let i = 0;
  while (i < bytes.length) {
    if (bytes[i] === 0x25 && i + 2 < bytes.length) {
      const hi = hexValue(bytes[i + 1]);
      const lo = hexValue(bytes[i + 2]);
      if (hi >= 0 && lo >= 0) {
        out[n] = hi * 16 + lo;
        n += 1;
        changed = true;
        i += 3;
        continue;
      }
    }
    out[n] = bytes[i];
    n += 1;
    i += 1;
  }
  if (!changed) {
    return null;
  }
  try {
    return STRICT_DECODER.decode(out.subarray(0, n));
  } catch {
    return null;
  }
}

function isRunDelimiter(c: number): boolean {
  return (
    isAsciiWhitespaceCode(c) || c === 0x22 || c === 0x27 || c === 0x3c || c === 0x3e || c === 0x60
  );
}

function isHexCode(c: number): boolean {
  return hexValue(c) >= 0;
}

/**
 * Finds each stretch of non-space text that holds a `%XX` escape, decodes it and hands it to
 * `inner`. When `inner` scrubs something, the decoded and scrubbed text replaces the stretch.
 */
export function scrubPercentRuns(text: string, inner: (decoded: string) => string | null): string {
  if (!text.includes("%")) {
    return text;
  }
  const len = text.length;
  let out: string[] | null = null;
  let last = 0;
  let i = 0;
  while (i + 2 < len) {
    const escape =
      text.charCodeAt(i) === 0x25 &&
      isHexCode(text.charCodeAt(i + 1)) &&
      isHexCode(text.charCodeAt(i + 2));
    if (!escape) {
      i += 1;
      continue;
    }
    let start = i;
    while (start > last && !isRunDelimiter(text.charCodeAt(start - 1))) {
      start -= 1;
    }
    let end = i;
    while (end < len && !isRunDelimiter(text.charCodeAt(end))) {
      end += 1;
    }
    const decoded = percentDecode(text.slice(start, end));
    const scrubbed = decoded === null ? null : inner(decoded);
    if (scrubbed !== null) {
      (out ??= []).push(text.slice(last, start), scrubbed);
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

/** Text set aside by {@link scrubEncodedRuns}, to be put back by {@link restoreBlobs}. */
export class Blobs {
  readonly kept: string[] = [];

  mark(text: string): string {
    this.kept.push(text);
    return `${BLOB_OPEN}${this.kept.length - 1}${BLOB_CLOSE}`;
  }
}

function findSpans(text: string, re: RegExp): Array<[number, number]> {
  const spans: Array<[number, number]> = [];
  re.lastIndex = 0;
  for (let m = re.exec(text); m !== null; m = re.exec(text)) {
    spans.push([m.index, m.index + m[0].length]);
  }
  return spans;
}

/**
 * Opens base64 and hex runs. A run that decodes to text is handed to `inner`; when `inner`
 * scrubs something, or the decoded text is itself one random-looking token or a `user:password`
 * pair, the whole run is replaced. Long runs that are not text are set aside in `blobs`.
 *
 * Returns the new text and the number of runs replaced.
 */
export function scrubEncodedRuns(
  text: string,
  blobs: Blobs,
  inner: (decoded: string) => boolean,
): [string, number] {
  const canMark = !text.includes(BLOB_OPEN) && !text.includes(BLOB_CLOSE);
  const out: string[] = [];
  let changed = false;
  let last = 0;
  let hits = 0;
  const push = (start: number, end: number, rep: string): void => {
    out.push(text.slice(last, start), rep);
    changed = true;
    last = end;
  };
  const media = canMark && text.includes(";base64,") ? findSpans(text, MEDIA_DATA_URI_RE) : [];
  let mediaIdx = 0;
  // `inner` scrubs the decoded text, which runs this function again on the same pattern, so
  // the position is kept here and not in the pattern.
  let from = 0;
  for (;;) {
    BASE64_RUN_RE.lastIndex = from;
    const m = BASE64_RUN_RE.exec(text);
    if (m === null) {
      break;
    }
    const mStart = m.index;
    const mEnd = mStart + m[0].length;
    from = mEnd > mStart ? mEnd : mStart + 1;
    while (mediaIdx < media.length && media[mediaIdx][1] <= mStart) {
      const [start, end] = media[mediaIdx];
      if (start >= last) {
        push(start, end, blobs.mark(text.slice(start, end)));
      }
      mediaIdx += 1;
    }
    if (mStart < last || (mediaIdx < media.length && media[mediaIdx][0] <= mStart)) {
      continue;
    }
    const run = m[0];
    const body = trimEndEquals(run);
    const isHex = body.length >= 32 && HEX_RE.test(body);
    const decoded = isHex ? decodeHexText(body) : decodeBase64Text(run);
    const secret =
      decoded !== null &&
      decoded.length >= 6 &&
      (inner(decoded) || looksSecret(decoded, 16) || BASIC_PAIR_RE.test(decoded));
    if (secret) {
      push(mStart, mEnd, PLACEHOLDER_ENCODED_SECRET);
      hits += 1;
    } else if (canMark && !isHex && run.length >= BLOB_MIN_LEN) {
      push(mStart, mEnd, blobs.mark(run));
    }
  }
  while (mediaIdx < media.length) {
    const [start, end] = media[mediaIdx];
    if (start >= last) {
      push(start, end, blobs.mark(text.slice(start, end)));
    }
    mediaIdx += 1;
  }
  if (!changed) {
    return [text, hits];
  }
  out.push(text.slice(last));
  return [out.join(""), hits];
}

/** Puts back every run that was set aside and is still marked in `text`. */
export function restoreBlobs(text: string, blobs: Blobs): string {
  if (blobs.kept.length === 0 || !text.includes(BLOB_OPEN)) {
    return text;
  }
  return text.replace(BLOB_MARK_RE, (_whole, idx: string) => blobs.kept[Number(idx)] ?? "");
}

/**
 * Finds the end of the JSON object that opens at `text[start] === "{"`. Returns the offset just
 * past the closing brace. The object may be at most 256 KiB of UTF-8.
 */
export function jsonObjectEnd(text: string, start: number): number | null {
  const len = text.length;
  let depth = 0;
  let inString = false;
  let i = start;
  let bytes = 0;
  const size = (c: number): number => (c < 0x80 ? 1 : c < 0x800 || (c >= 0xd800 && c <= 0xdfff) ? 2 : 3);
  while (i < len && bytes < MAX_JSON_SPAN) {
    const c = text.charCodeAt(i);
    bytes += size(c);
    if (inString) {
      if (c === 0x5c) {
        i += 1;
        if (i < len) {
          bytes += size(text.charCodeAt(i));
        }
      } else if (c === 0x22) {
        inString = false;
      }
    } else if (c === 0x22) {
      inString = true;
    } else if (c === 0x7b || c === 0x5b) {
      depth += 1;
    } else if (c === 0x7d || c === 0x5d) {
      if (depth === 0) {
        return null;
      }
      depth -= 1;
      if (depth === 0) {
        return c === 0x7d ? i + 1 : null;
      }
    }
    i += 1;
  }
  return null;
}

/** Returns `true` when the `{` at `start` is followed by a quoted key, as a JSON object is. */
export function opensJsonObject(text: string, start: number): boolean {
  let i = start + 1;
  while (i < text.length && isAsciiWhitespaceCode(text.charCodeAt(i))) {
    i += 1;
  }
  return i < text.length && text.charCodeAt(i) === 0x22;
}
