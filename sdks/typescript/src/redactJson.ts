/**
 * Reads and writes JSON the way the Rust scrubber does (`serde_json` without `preserve_order`),
 * so a JSON document found inside a string comes back with the same bytes in every SDK.
 *
 * - Object keys are written in code point order.
 * - A number keeps the form `serde_json` gives it: whole numbers that fit in 64 bits are written
 *   as they were read, every other number is read as a double and written as `1.0`, `1e+16`,
 *   `1.2e-6` and so on.
 * - More than 127 levels of nesting, a lone surrogate escape or a number too large for a double
 *   make the text not JSON, as they do for `serde_json`.
 */

import { compareCodePoints } from "./redactText.js";

/** A number read from JSON text, kept in the form `serde_json` writes it. */
export class JsonNumber {
  constructor(
    /** The text `serde_json` writes for this number. */
    readonly text: string,
    /** `u` for a whole number from 0 to 2^64 - 1, `i` for a negative one down to -2^63, `f` for a double. */
    readonly kind: "u" | "i" | "f",
  ) {}
}

const U64_MAX = 18446744073709551615n;
const I64_MIN = -9223372036854775808n;

/** Writes a finite double as `serde_json` does. */
export function formatDouble(value: number): string {
  if (value === 0) {
    return Object.is(value, -0) ? "-0.0" : "0.0";
  }
  const sign = value < 0 ? "-" : "";
  const exp = Math.abs(value).toExponential();
  const cut = exp.indexOf("e");
  const digits = exp.slice(0, cut).replace(".", "");
  const power = Number(exp.slice(cut + 1));
  if (power >= -5 && power <= 15) {
    if (power >= 0) {
      if (digits.length <= power + 1) {
        return `${sign}${digits}${"0".repeat(power + 1 - digits.length)}.0`;
      }
      return `${sign}${digits.slice(0, power + 1)}.${digits.slice(power + 1)}`;
    }
    return `${sign}0.${"0".repeat(-power - 1)}${digits}`;
  }
  const mantissa = digits.length > 1 ? `${digits[0]}.${digits.slice(1)}` : digits;
  return `${sign}${mantissa}e${power < 0 ? "-" : "+"}${Math.abs(power)}`;
}

/** Reads number text that is already known to be valid JSON. Returns `null` when it overflows. */
export function numberFromText(text: string): JsonNumber | null {
  const whole = !/[.eE]/.test(text);
  if (whole) {
    const negative = text.startsWith("-");
    const digits = negative ? text.length - 1 : text.length;
    if (digits < 19) {
      if (!negative) {
        return new JsonNumber(text, "u");
      }
      if (text !== "-0") {
        return new JsonNumber(text, "i");
      }
    } else if (!negative && BigInt(text) <= U64_MAX) {
      return new JsonNumber(text, "u");
    } else if (negative && BigInt(text) >= I64_MIN) {
      return new JsonNumber(text, "i");
    }
  }
  const value = Number(text);
  if (!Number.isFinite(value)) {
    return null;
  }
  return new JsonNumber(formatDouble(value), "f");
}

/** The form `serde_json` gives a JavaScript number after it travels as JSON. */
export function numberFromValue(value: number): JsonNumber | null {
  if (!Number.isFinite(value)) {
    return null;
  }
  return numberFromText(JSON.stringify(value));
}

class JsonSyntaxError extends Error {}

const MAX_DEPTH = 128;

class Parser {
  private pos = 0;
  private remaining = MAX_DEPTH;

  constructor(private readonly text: string) {}

  parse(): unknown {
    this.skipSpace();
    const value = this.value();
    this.skipSpace();
    if (this.pos !== this.text.length) {
      throw new JsonSyntaxError();
    }
    return value;
  }

  private skipSpace(): void {
    const text = this.text;
    while (this.pos < text.length) {
      const c = text.charCodeAt(this.pos);
      if (c === 0x20 || c === 0x0a || c === 0x0d || c === 0x09) {
        this.pos += 1;
      } else {
        break;
      }
    }
  }

  private value(): unknown {
    const text = this.text;
    const c = text.charCodeAt(this.pos);
    if (c === 0x7b) {
      return this.object();
    }
    if (c === 0x5b) {
      return this.array();
    }
    if (c === 0x22) {
      return this.string();
    }
    if (c === 0x2d || (c >= 0x30 && c <= 0x39)) {
      return this.number();
    }
    for (const [word, value] of LITERALS) {
      if (text.startsWith(word, this.pos)) {
        this.pos += word.length;
        return value;
      }
    }
    throw new JsonSyntaxError();
  }

  private enter(): void {
    this.remaining -= 1;
    if (this.remaining === 0) {
      throw new JsonSyntaxError();
    }
    this.pos += 1;
  }

  private object(): Record<string, unknown> {
    this.enter();
    const out: Record<string, unknown> = Object.create(null) as Record<string, unknown>;
    this.skipSpace();
    if (this.text.charCodeAt(this.pos) === 0x7d) {
      this.pos += 1;
      this.remaining += 1;
      return out;
    }
    for (;;) {
      this.skipSpace();
      if (this.text.charCodeAt(this.pos) !== 0x22) {
        throw new JsonSyntaxError();
      }
      const key = this.string();
      this.skipSpace();
      if (this.text.charCodeAt(this.pos) !== 0x3a) {
        throw new JsonSyntaxError();
      }
      this.pos += 1;
      this.skipSpace();
      out[key] = this.value();
      this.skipSpace();
      const c = this.text.charCodeAt(this.pos);
      this.pos += 1;
      if (c === 0x2c) {
        continue;
      }
      if (c === 0x7d) {
        this.remaining += 1;
        return out;
      }
      throw new JsonSyntaxError();
    }
  }

  private array(): unknown[] {
    this.enter();
    const out: unknown[] = [];
    this.skipSpace();
    if (this.text.charCodeAt(this.pos) === 0x5d) {
      this.pos += 1;
      this.remaining += 1;
      return out;
    }
    for (;;) {
      this.skipSpace();
      out.push(this.value());
      this.skipSpace();
      const c = this.text.charCodeAt(this.pos);
      this.pos += 1;
      if (c === 0x2c) {
        continue;
      }
      if (c === 0x5d) {
        this.remaining += 1;
        return out;
      }
      throw new JsonSyntaxError();
    }
  }

  private number(): JsonNumber {
    NUMBER_RE.lastIndex = this.pos;
    const match = NUMBER_RE.exec(this.text);
    if (match === null) {
      throw new JsonSyntaxError();
    }
    this.pos += match[0].length;
    const parsed = numberFromText(match[0]);
    if (parsed === null) {
      throw new JsonSyntaxError();
    }
    return parsed;
  }

  private hex4(): number {
    const text = this.text;
    if (this.pos + 4 > text.length) {
      throw new JsonSyntaxError();
    }
    const chunk = text.slice(this.pos, this.pos + 4);
    if (!HEX4_RE.test(chunk)) {
      throw new JsonSyntaxError();
    }
    this.pos += 4;
    return parseInt(chunk, 16);
  }

  private string(): string {
    const text = this.text;
    this.pos += 1;
    let out = "";
    let from = this.pos;
    for (;;) {
      if (this.pos >= text.length) {
        throw new JsonSyntaxError();
      }
      const c = text.charCodeAt(this.pos);
      if (c === 0x22) {
        out += text.slice(from, this.pos);
        this.pos += 1;
        return out;
      }
      if (c < 0x20) {
        throw new JsonSyntaxError();
      }
      if (c !== 0x5c) {
        this.pos += 1;
        continue;
      }
      out += text.slice(from, this.pos);
      const e = text[this.pos + 1];
      this.pos += 2;
      switch (e) {
        case '"':
          out += '"';
          break;
        case "\\":
          out += "\\";
          break;
        case "/":
          out += "/";
          break;
        case "b":
          out += "\b";
          break;
        case "f":
          out += "\f";
          break;
        case "n":
          out += "\n";
          break;
        case "r":
          out += "\r";
          break;
        case "t":
          out += "\t";
          break;
        case "u": {
          const unit = this.hex4();
          if (unit >= 0xdc00 && unit <= 0xdfff) {
            throw new JsonSyntaxError();
          }
          if (unit >= 0xd800 && unit <= 0xdbff) {
            if (text.charCodeAt(this.pos) !== 0x5c || text.charCodeAt(this.pos + 1) !== 0x75) {
              throw new JsonSyntaxError();
            }
            this.pos += 2;
            const low = this.hex4();
            if (low < 0xdc00 || low > 0xdfff) {
              throw new JsonSyntaxError();
            }
            out += String.fromCharCode(unit, low);
          } else {
            out += String.fromCharCode(unit);
          }
          break;
        }
        default:
          throw new JsonSyntaxError();
      }
      from = this.pos;
    }
  }
}

const LITERALS: ReadonlyArray<readonly [string, unknown]> = [
  ["true", true],
  ["false", false],
  ["null", null],
];
const NUMBER_RE = /-?(?:0|[1-9][0-9]*)(?:\.[0-9]+)?(?:[eE][+-]?[0-9]+)?/y;
const HEX4_RE = /^[0-9A-Fa-f]{4}$/;

/**
 * Parses JSON text as `serde_json::from_str` would. Objects come back without a prototype and
 * numbers as {@link JsonNumber}. Returns `undefined` when the text is not JSON.
 */
export function parseJson(text: string): unknown {
  try {
    return new Parser(text).parse();
  } catch (err) {
    if (err instanceof JsonSyntaxError || err instanceof RangeError) {
      return undefined;
    }
    throw err;
  }
}

/** Sorts object keys the way a Rust `BTreeMap<String, _>` keeps them. */
export function sortedKeys(obj: object): string[] {
  const keys = Object.keys(obj);
  let sorted = true;
  for (let i = 1; i < keys.length; i += 1) {
    if (compareCodePoints(keys[i - 1], keys[i]) > 0) {
      sorted = false;
      break;
    }
  }
  return sorted ? keys : keys.sort(compareCodePoints);
}

/** Writes a scrubbed value as `serde_json::to_string` would. */
export function stringifyJson(value: unknown): string {
  const parts: string[] = [];
  write(value, parts);
  return parts.join("");
}

function write(value: unknown, parts: string[]): void {
  if (value === null || value === undefined) {
    parts.push("null");
  } else if (typeof value === "string") {
    parts.push(JSON.stringify(value));
  } else if (typeof value === "boolean") {
    parts.push(value ? "true" : "false");
  } else if (value instanceof JsonNumber) {
    parts.push(value.text);
  } else if (typeof value === "number") {
    parts.push(numberFromValue(value)?.text ?? "null");
  } else if (Array.isArray(value)) {
    parts.push("[");
    for (let i = 0; i < value.length; i += 1) {
      if (i > 0) {
        parts.push(",");
      }
      write(value[i], parts);
    }
    parts.push("]");
  } else if (typeof value === "object") {
    const obj = value as Record<string, unknown>;
    parts.push("{");
    let first = true;
    for (const key of sortedKeys(obj)) {
      if (!first) {
        parts.push(",");
      }
      first = false;
      parts.push(JSON.stringify(key), ":");
      write(obj[key], parts);
    }
    parts.push("}");
  } else {
    parts.push(JSON.stringify(String(value)));
  }
}

/** Compares two JSON values the way `serde_json::Value` equality does. */
export function jsonEqual(a: unknown, b: unknown): boolean {
  if (a === b) {
    return true;
  }
  if (a instanceof JsonNumber && b instanceof JsonNumber) {
    return a.text === b.text && a.kind === b.kind;
  }
  if (Array.isArray(a)) {
    if (!Array.isArray(b) || a.length !== b.length) {
      return false;
    }
    for (let i = 0; i < a.length; i += 1) {
      if (!jsonEqual(a[i], b[i])) {
        return false;
      }
    }
    return true;
  }
  if (
    a === null ||
    b === null ||
    typeof a !== "object" ||
    typeof b !== "object" ||
    Array.isArray(b) ||
    a instanceof JsonNumber ||
    b instanceof JsonNumber
  ) {
    return false;
  }
  const ka = Object.keys(a);
  const kb = Object.keys(b);
  if (ka.length !== kb.length) {
    return false;
  }
  const rb = b as Record<string, unknown>;
  const ra = a as Record<string, unknown>;
  for (const key of ka) {
    if (!Object.prototype.hasOwnProperty.call(rb, key) || !jsonEqual(ra[key], rb[key])) {
      return false;
    }
  }
  return true;
}
