"""Shared pieces of the edge scrubber: placeholders, pattern building, the match walker and
the field-name and value checks.

This is a port of the Rust scrubber (`fm-redact`). The two must give the same output and the
same count for every input, so the rules here follow the Rust code one for one. Where Rust
counts bytes and Python counts characters, the helpers below count the way Rust does.
"""

from __future__ import annotations

import re
import unicodedata
from functools import lru_cache
from typing import Any, Callable, List, Optional, Pattern, Sequence, Tuple

PLACEHOLDER_PEM_PRIVKEY = "[REDACTED:PEM_PRIVKEY]"
PLACEHOLDER_EVM_PRIVKEY = "[REDACTED:EVM_PRIVKEY]"
PLACEHOLDER_SOLANA_PRIVKEY = "[REDACTED:SOLANA_PRIVKEY]"
PLACEHOLDER_BTC_WIF_KEY = "[REDACTED:BTC_WIF_KEY]"
PLACEHOLDER_HD_WALLET_KEY = "[REDACTED:HD_WALLET_KEY]"
PLACEHOLDER_JWT = "[REDACTED:JWT]"
PLACEHOLDER_BEARER_TOKEN = "Bearer [REDACTED:BEARER_TOKEN]"
PLACEHOLDER_BEARER_VALUE = "[REDACTED:BEARER_TOKEN]"
PLACEHOLDER_BASIC_AUTH = "[REDACTED:BASIC_AUTH]"
PLACEHOLDER_API_KEY = "[REDACTED:API_KEY]"
PLACEHOLDER_RPC_KEY = "[REDACTED:RPC_KEY]"
PLACEHOLDER_URL_CREDENTIALS = "[REDACTED:URL_CREDENTIALS]"
PLACEHOLDER_ENCODED_SECRET = "[REDACTED:ENCODED_SECRET]"
PLACEHOLDER_EMAIL = "[REDACTED:EMAIL]"
PLACEHOLDER_SSN = "[REDACTED:SSN]"
PLACEHOLDER_CREDIT_CARD = "[REDACTED:CREDIT_CARD]"
PLACEHOLDER_IBAN = "[REDACTED:IBAN]"
PLACEHOLDER_PHONE = "[REDACTED:PHONE]"
PLACEHOLDER_ADDRESS = "[REDACTED:ADDRESS]"
PLACEHOLDER_USER = "[REDACTED:USER]"
PLACEHOLDER_SENSITIVE_FIELD = "[REDACTED:SENSITIVE_FIELD]"

CAT_PEM_PRIVKEY = "PEM_PRIVKEY"
CAT_EVM_PRIVKEY = "EVM_PRIVKEY"
CAT_SOLANA_PRIVKEY = "SOLANA_PRIVKEY"
CAT_BTC_WIF_KEY = "BTC_WIF_KEY"
CAT_HD_WALLET_KEY = "HD_WALLET_KEY"
CAT_SEED_PHRASE = "SEED_PHRASE"
CAT_JWT = "JWT"
CAT_BEARER_TOKEN = "BEARER_TOKEN"
CAT_BASIC_AUTH = "BASIC_AUTH"
CAT_API_KEY = "API_KEY"
CAT_RPC_KEY = "RPC_KEY"
CAT_URL_CREDENTIALS = "URL_CREDENTIALS"
CAT_ENCODED_SECRET = "ENCODED_SECRET"
CAT_EMAIL = "EMAIL"
CAT_SSN = "SSN"
CAT_CREDIT_CARD = "CREDIT_CARD"
CAT_IBAN = "IBAN"
CAT_PHONE = "PHONE"
CAT_ADDRESS = "ADDRESS"
CAT_SENSITIVE_FIELD = "SENSITIVE_FIELD"

# Start and end marks of a block of encoded binary data that is set aside while the rules run.
BLOB_OPEN = "\ue000"
BLOB_CLOSE = "\ue001"

# ---------------------------------------------------------------------------------------------
# Text helpers that behave as the Rust ones do
# ---------------------------------------------------------------------------------------------

# The characters Rust calls white space. Python's own list also has U+001C to U+001F.
WS_CHARS = (
    "\t\n\x0b\x0c\r \x85\xa0\u1680\u2000\u2001\u2002\u2003\u2004\u2005\u2006\u2007\u2008"
    "\u2009\u200a\u2028\u2029\u202f\u205f\u3000"
)
_WS_BODY = (
    "\\t\\n\\x0b\\x0c\\r \\x85\\xa0\\u1680\\u2000-\\u200a\\u2028\\u2029\\u202f\\u205f\\u3000"
)
# The five characters Rust's `is_ascii_whitespace` accepts.
ASCII_WS = " \t\n\x0c\r"

_ASCII_LOWER = {code: code + 32 for code in range(65, 91)}
# Letters outside ASCII that a case-blind Rust pattern treats as `k` and `s`.
_FOLD = dict(_ASCII_LOWER)
_FOLD[0x212A] = 0x6B
_FOLD[0x017F] = 0x73


def trim(value: str) -> str:
    return value.strip(WS_CHARS)


def ascii_lower(value: str) -> str:
    """Lowercases A to Z only, so the result keeps its length and its other letters."""
    if value.isascii():
        return value.lower()
    return value.translate(_ASCII_LOWER)


def fold(value: str) -> str:
    """The text as a case-blind Rust pattern sees it. Every character keeps its position."""
    if value.isascii():
        return value.lower()
    return value.translate(_FOLD)


def byte_len(value: str) -> int:
    """Length in UTF-8 bytes, which is what Rust's `len()` reports."""
    if value.isascii():
        return len(value)
    return len(value.encode("utf-8", "surrogatepass"))


def _char_bytes(ch: str) -> int:
    code = ord(ch)
    if code < 0x80:
        return 1
    if code < 0x800:
        return 2
    if code < 0x10000:
        return 3
    return 4


def window_before(text: str, at: int, width: int, widen: bool = False) -> str:
    """The text in the `width` bytes before `at`, cut on a character edge.

    Rust moves a cut that lands inside a character forward, so the window gets shorter. With
    `widen` the cut moves back instead and the window takes the whole character.
    """
    start = at - width
    if start <= 0:
        chunk = text[:at]
        if chunk.isascii() or byte_len(chunk) <= width:
            return chunk
    else:
        chunk = text[start:at]
        if chunk.isascii():
            return chunk
    total = 0
    idx = at
    while idx > 0:
        size = _char_bytes(text[idx - 1])
        if total + size > width:
            if widen and total < width:
                idx -= 1
            break
        total += size
        idx -= 1
    return text[idx:at]


def window_after(text: str, at: int, width: int) -> str:
    """The text in the `width` bytes after `at`, cut back to a character edge."""
    chunk = text[at : at + width]
    if chunk.isascii():
        return chunk
    total = 0
    idx = at
    end = len(text)
    while idx < end:
        size = _char_bytes(text[idx])
        if total + size > width:
            break
        total += size
        idx += 1
    return text[at:idx]


# ---------------------------------------------------------------------------------------------
# Pattern building
# ---------------------------------------------------------------------------------------------


def _other_case(ch: str) -> str:
    extra = ""
    low = ch.lower()
    if low == "k":
        extra = "\u212a"
    elif low == "s":
        extra = "\u017f"
    return ch.swapcase() + extra


def _is_ascii_letter(ch: str) -> bool:
    return ("a" <= ch <= "z") or ("A" <= ch <= "Z")


_OTHER_ALPHABETIC_SYMBOLS = (
    (0x24B6, 0x24E9),
    (0x1F130, 0x1F149),
    (0x1F150, 0x1F169),
    (0x1F170, 0x1F189),
)
_word_class_cache: List[str] = []


def _ranges(codes: List[int]) -> str:
    parts: List[str] = []
    idx = 0
    while idx < len(codes):
        first = last = codes[idx]
        while idx + 1 < len(codes) and codes[idx + 1] == last + 1:
            idx += 1
            last = codes[idx]
        parts.append("\\U%08x" % first if first == last else "\\U%08x-\\U%08x" % (first, last))
        idx += 1
    return "".join(parts)


def rust_word_class() -> str:
    """A pattern for one character that Rust's `\\w` accepts.

    Rust counts letters, combining marks, decimal digits, connector punctuation and the two
    joining controls. Python's `\\w` misses the marks and accepts other numerals such as `²`,
    so the differences are listed here. Built on first use, since it reads the whole table.
    """
    if not _word_class_cache:
        extra: List[int] = []
        python_only: List[int] = []
        for code in range(0x80, 0x110000):
            ch = chr(code)
            rust = rust_is_word(ch)
            if rust != ch.isalnum():
                (extra if rust else python_only).append(code)
        word = "(?:[" + _ranges(extra) + "]"
        if python_only:
            word += "|(?![" + _ranges(python_only) + "])\\w"
        else:
            word += "|\\w"
        _word_class_cache.append(word + ")")
    return _word_class_cache[0]


def rust_is_word(ch: str) -> bool:
    """Says whether Rust's `\\w` accepts one character."""
    if ch < "\x80":
        return ch.isalnum() or ch == "_"
    code = ord(ch)
    cat = unicodedata.category(ch)
    if cat[0] in "LM" or cat in ("Nd", "Nl", "Pc") or code in (0x200C, 0x200D):
        return True
    return any(first <= code <= last for first, last in _OTHER_ALPHABETIC_SYMBOLS)


def rx(pattern: str) -> Pattern[str]:
    """Compiles a pattern written for the Rust `regex` crate so Python matches it the same way.

    - A leading `(?i)` is spelled out letter by letter. Python's own case-blind mode also
      accepts the Turkish dotted and dotless i, which Rust does not.
    - `\\s` becomes the list of characters Rust calls white space.
    - `$` becomes the end of the text. In Python `$` also matches before a final line break.
    - `\\b` becomes a look at the neighbouring character with Rust's idea of a word character.
      Every `\\b` in the built-in patterns sits next to a word character of the pattern, so a
      `\\b` in front of a group or class looks back and any other `\\b` looks ahead.
    """
    blind = pattern.startswith("(?i)")
    if blind:
        pattern = pattern[4:]
    out: List[str] = []
    i = 0
    size = len(pattern)
    in_class = False
    while i < size:
        ch = pattern[i]
        if ch == "\\":
            nxt = pattern[i + 1]
            if nxt == "s":
                out.append(_WS_BODY if in_class else "[" + _WS_BODY + "]")
            elif nxt == "b" and not in_class:
                follow = pattern[i + 2] if i + 2 < size else ""
                if follow in ("[", "(") or _is_ascii_letter(follow):
                    out.append("(?<!" + rust_word_class() + ")")
                else:
                    out.append("(?!" + rust_word_class() + ")")
            else:
                out.append(ch + nxt)
            i += 2
            continue
        if in_class:
            if ch == "]":
                in_class = False
                out.append(ch)
                i += 1
                continue
            if i + 2 < size and pattern[i + 1] == "-" and pattern[i + 2] != "]":
                last = pattern[i + 2]
                out.append(ch + "-" + last)
                if blind and _is_ascii_letter(ch) and _is_ascii_letter(last):
                    out.append(ch.swapcase() + "-" + last.swapcase())
                    if ch.lower() <= "k" <= last.lower():
                        out.append("\u212a")
                    if ch.lower() <= "s" <= last.lower():
                        out.append("\u017f")
                i += 3
                continue
            out.append(ch)
            if blind and _is_ascii_letter(ch):
                out.append(_other_case(ch))
            i += 1
            continue
        if ch == "[":
            if pattern.startswith("[\\s\\S]", i):
                out.append("[\\s\\S]")
                i += 6
                continue
            in_class = True
            out.append(ch)
            i += 1
            if i < size and pattern[i] == "^":
                out.append("^")
                i += 1
            continue
        if ch == "$":
            out.append("\\Z")
        elif blind and _is_ascii_letter(ch):
            out.append("[" + ch + _other_case(ch) + "]")
        else:
            out.append(ch)
        i += 1
    return re.compile("".join(out))


_WS_RE = re.compile("[" + _WS_BODY + "]")
_DIGIT_RE = re.compile("[0-9]")
_ALPHA_RE = re.compile("[A-Za-z]")
_UPPER_RE = re.compile("[A-Z]")
_LOWER_RE = re.compile("[a-z]")

has_ws = _WS_RE.search
has_digit = _DIGIT_RE.search
has_alpha = _ALPHA_RE.search
has_upper = _UPPER_RE.search
has_lower = _LOWER_RE.search

all_alpha = re.compile("[A-Za-z]*").fullmatch
all_digits = re.compile("[0-9]*").fullmatch
all_hex = re.compile("[0-9a-fA-F]*").fullmatch
all_upper = re.compile("[A-Z]*").fullmatch
all_lower = re.compile("[a-z]*").fullmatch


# ---------------------------------------------------------------------------------------------
# Counting what was scrubbed
# ---------------------------------------------------------------------------------------------


class Summary:
    """How many values were scrubbed, and of which kinds, in the order they were first seen."""

    __slots__ = ("count", "categories")

    def __init__(self) -> None:
        self.count = 0
        self.categories: List[str] = []

    def hit(self, category: str, count: int) -> None:
        if count:
            self.count += count
            if category not in self.categories:
                self.categories.append(category)


# ---------------------------------------------------------------------------------------------
# Walking the matches of a pattern
# ---------------------------------------------------------------------------------------------

# What a `decide` function returns for one match:
#   a string        replace the whole match with it
#   (string, keep)  replace the match except its last `keep` characters, and look again there
#   an integer      leave the match alone and look again from that offset
#   None            leave the match alone and look again after it
Decide = Callable[[str, "re.Match[str]"], Any]


def scan(
    text: str,
    pattern: Pattern[str],
    decide: Decide,
    starts: Optional[Sequence[int]] = None,
) -> Tuple[str, int]:
    """Walks every match of `pattern` in `text` and lets `decide` rewrite it.

    With `starts`, a sorted list that holds every offset where a match can begin, the pattern
    is only tried at those offsets. The result is the same, and long plain text is not searched
    character by character.
    """
    if starts is not None:
        return _scan_at(text, pattern, decide, starts)
    search = pattern.search
    m = search(text)
    if m is None:
        return text, 0
    out: List[str] = []
    last = 0
    pos = 0
    hits = 0
    size = len(text)
    while True:
        step = decide(text, m)
        start = m.start()
        if step is None:
            nxt = m.end()
        elif step.__class__ is str:
            out.append(text[last:start])
            out.append(step)
            last = m.end()
            hits += 1
            nxt = last
        elif step.__class__ is int:
            nxt = step if step > start else start + 1
        else:
            out.append(text[last:start])
            out.append(step[0])
            last = m.end() - step[1]
            hits += 1
            nxt = last
        if nxt <= pos:
            nxt = pos + 1
        pos = nxt
        if pos > size:
            break
        m = search(text, pos)
        if m is None:
            break
    if not hits:
        return text, 0
    out.append(text[last:])
    return "".join(out), hits


def _scan_at(
    text: str, pattern: Pattern[str], decide: Decide, starts: Sequence[int]
) -> Tuple[str, int]:
    match = pattern.match
    out: List[str] = []
    last = 0
    pos = 0
    hits = 0
    for start in starts:
        if start < pos:
            continue
        m = match(text, start)
        if m is None:
            continue
        step = decide(text, m)
        if step is None:
            nxt = m.end()
        elif step.__class__ is str:
            out.append(text[last:start])
            out.append(step)
            last = m.end()
            hits += 1
            nxt = last
        elif step.__class__ is int:
            nxt = step if step > start else start + 1
        else:
            out.append(text[last:start])
            out.append(step[0])
            last = m.end() - step[1]
            hits += 1
            nxt = last
        if nxt <= pos:
            nxt = pos + 1
        pos = nxt
    if not hits:
        return text, 0
    out.append(text[last:])
    return "".join(out), hits


def find_all(text: str, needle: str) -> List[int]:
    """Every offset where `needle` starts in `text`, overlapping ones included."""
    found: List[int] = []
    at = text.find(needle)
    while at >= 0:
        found.append(at)
        at = text.find(needle, at + 1)
    return found


def group(m: "re.Match[str]", idx: int) -> str:
    return m.group(idx) or ""


def splice(m: "re.Match[str]", prefix: int, secret: int, placeholder: str) -> str:
    """Rebuilds a match as `prefix + placeholder + whatever followed the secret`."""
    whole = m.group(0)
    head = m.group(prefix) or ""
    tail_at = len(head) + len(m.group(secret) or "")
    return head + placeholder + whole[tail_at:]


# ---------------------------------------------------------------------------------------------
# Field names
# ---------------------------------------------------------------------------------------------

# How strongly a name suggests that its value is a secret.
NAME_NONE = 0
NAME_STRONG = 1
NAME_WEAK_TOKEN = 2
NAME_WEAK_LONG = 3
NAME_WEAK_DIGITS = 4
NAME_WEAK_SESSION = 5
NAME_QUALIFIED = 6

_STRONG_WORDS = frozenset(
    {
        "accesstoken", "accountkey", "apikey", "apisecret", "apitoken", "authkey",
        "authorization", "authtoken", "bearertoken", "bottoken", "clientsecret", "cookie",
        "credential", "credentials", "csrf", "csrftoken", "encryptionkey", "idtoken",
        "masterkey", "mnemonic", "passphrase", "passwd", "password", "privatekey", "privkey",
        "pwd", "refreshtoken", "secret", "secretaccesskey", "secretkey", "seedphrase",
        "sessionkey", "sessiontoken", "setcookie", "sharedaccesskey", "signingkey",
        "walletsecret", "xprv", "xsrf", "xsrftoken",
    }
)
_STRONG_SUFFIXES = ("password", "passwd", "passphrase", "secret")
_WEAK_TOKEN_WORDS = frozenset(
    {"accesskey", "auth", "bearer", "cred", "creds", "jwt", "pass", "pat", "session", "sid", "token"}
)
_WEAK_LONG_WORDS = frozenset({"code", "key"})
_WEAK_SESSION_WORDS = frozenset({"jsessionid", "phpsessid", "sessid", "sessionid"})
_WEAK_DIGIT_WORDS = frozenset({"otp", "pin"})
# Trailing words that say how a value is written, not what it is.
_TRANSPARENT_WORDS = frozenset(
    {
        "b64", "base64", "confirm", "confirmation", "current", "data", "hex", "new", "old",
        "pem", "plain", "plaintext", "raw", "str", "string", "text", "val", "value",
    }
)
_TOKEN_CURSOR_WORDS = frozenset({"page", "next", "cursor", "continuation", "resume", "pagination"})
_PII_FIELD_WORDS = frozenset(
    {
        "ssn", "socialsecuritynumber", "socialsecurity", "cardnumber", "creditcard",
        "creditcardnumber", "ccnumber", "cvv", "cvc",
    }
)
_PRIVATE_KEY_WORDS = (
    "privatekey", "privkey", "secretkey", "signingkey", "signerkey", "walletkey", "deployerkey",
)
_PK_PREFIXES = frozenset({"signer", "deployer", "wallet", "owner", "admin", "eth", "evm", "sol"})

_NAME_SPLIT = "_-." + WS_CHARS


@lru_cache(maxsize=8192)
def name_segments(key: str) -> Tuple[str, ...]:
    """Splits a field name into lowercase words on `_`, `-`, `.`, spaces and camelCase steps."""
    parts: List[str] = []
    cur: List[str] = []
    prev_lower = False
    for ch in key:
        if ch in _NAME_SPLIT:
            if cur:
                parts.append("".join(cur))
                cur = []
            prev_lower = False
            continue
        if "A" <= ch <= "Z":
            if prev_lower and cur:
                parts.append("".join(cur))
                cur = []
            prev_lower = False
            cur.append(ch.lower())
        elif "a" <= ch <= "z":
            prev_lower = True
            cur.append(ch)
        else:
            prev_lower = False
            if "0" <= ch <= "9":
                cur.append(ch)
    if cur:
        parts.append("".join(cur))
    return tuple(parts)


def _strong_at(segs: Sequence[str], end: int) -> bool:
    last = segs[end]
    if last in _STRONG_WORDS:
        return True
    for suffix in _STRONG_SUFFIXES:
        if len(last) > len(suffix) and last.endswith(suffix):
            return True
    for width in (2, 3):
        if end + 1 >= width and "".join(segs[end + 1 - width : end + 1]) in _STRONG_WORDS:
            return True
    return False


def _weak_at(segs: Sequence[str], end: int) -> int:
    last = segs[end]
    if last == "token" and end > 0 and segs[end - 1] in _TOKEN_CURSOR_WORDS:
        return NAME_NONE
    if last in _WEAK_SESSION_WORDS:
        return NAME_WEAK_SESSION
    if last in _WEAK_TOKEN_WORDS:
        return NAME_WEAK_TOKEN
    if end > 0:
        joined = segs[end - 1] + last
        if joined in _WEAK_SESSION_WORDS:
            return NAME_WEAK_SESSION
        if joined in _WEAK_TOKEN_WORDS:
            return NAME_WEAK_TOKEN
    if last in _WEAK_LONG_WORDS:
        return NAME_WEAK_LONG
    if last in _WEAK_DIGIT_WORDS:
        return NAME_WEAK_DIGITS
    return NAME_NONE


@lru_cache(maxsize=8192)
def classify_name(key: str) -> int:
    """Classifies a field name, a flag name, a header name or a `KEY=` name."""
    segs = list(name_segments(key))
    while len(segs) > 1:
        last = segs[-1]
        if last in _TRANSPARENT_WORDS or all_digits(last):
            segs.pop()
        else:
            break
    if not segs:
        return NAME_NONE
    end = len(segs) - 1
    if _strong_at(segs, end):
        return NAME_STRONG
    weak = _weak_at(segs, end)
    if weak:
        return weak
    for idx in range(end):
        if _strong_at(segs, idx) or _weak_at(segs, idx):
            return NAME_QUALIFIED
    return NAME_NONE


def is_private_key_name(key: str) -> bool:
    """Says whether the name tells us the value is a signing or private key."""
    joined = "".join(name_segments(key))
    if any(word in joined for word in _PRIVATE_KEY_WORDS) or joined == "pk":
        return True
    return joined.endswith("pk") and 2 < len(joined) <= 12 and joined[:-2] in _PK_PREFIXES


def is_pii_field_name(key: str) -> bool:
    """Says whether a field holds a card number, a card code or a US Social Security number."""
    segs = name_segments(key)
    if "".join(segs) in _PII_FIELD_WORDS:
        return True
    if segs and segs[-1] in _PII_FIELD_WORDS:
        return True
    return len(segs) >= 2 and (segs[-2] + segs[-1]) in _PII_FIELD_WORDS


# ---------------------------------------------------------------------------------------------
# Values
# ---------------------------------------------------------------------------------------------

_STOP_VALUES = frozenset(
    {
        "null", "none", "nil", "undefined", "true", "false", "yes", "no", "on", "off",
        "required", "optional", "redacted", "hidden", "masked", "removed", "omitted", "empty",
        "unset", "n/a", "na", "tbd", "missing", "invalid", "expired", "incorrect", "wrong",
        "disabled", "enabled", "set", "prompt", "ask", "stdin", "bearer", "basic", "digest",
        "negotiate", "token",
    }
)
_CODE_REFERENCE_PREFIXES = (
    "process.env", "os.environ", "os.getenv", "system.getenv", "getenv(", "env.", "env[",
    "env(", "secrets.", "vars.", "config.", "settings.", "self.", "this.", "args.", "opts.",
    "options.", "params.", "props.", "ctx.", "context.", "req.", "request.", "event.", "input.",
)
_MASK_ONLY = re.compile("[*xX\u2022.\u00b7\\-_#?\u2026]*").fullmatch
_UUID = re.compile(
    "[0-9a-fA-F]{8}-[0-9a-fA-F]{4}-[0-9a-fA-F]{4}-[0-9a-fA-F]{4}-[0-9a-fA-F]{12}"
).fullmatch
_OPAQUE = re.compile("[A-Za-z0-9+/_=.~%-]*").fullmatch
_WORDY_SPLIT = re.compile("[_\\-./:|]").split


def is_non_secret_value(value: str) -> bool:
    """Says whether a value can not be a secret: empty, already scrubbed, masked, a
    placeholder, a variable reference or an ordinary status word."""
    v = value.strip(WS_CHARS)
    if not v or "[REDACTED:" in v:
        return True
    first = v[0]
    if first == "$" or v.startswith("{{") or v.startswith("%("):
        return True
    last = v[-1]
    if (
        (first == "<" and last == ">")
        or (first == "{" and last == "}")
        or (first == "%" and last == "%" and len(v) > 2)
    ):
        return True
    if _MASK_ONLY(v):
        return True
    lower = ascii_lower(v)
    if lower in _STOP_VALUES:
        return True
    return lower.startswith(_CODE_REFERENCE_PREFIXES)


def is_uuid(value: str) -> bool:
    return _UUID(value) is not None


def _mixed_case(value: str) -> bool:
    return has_upper(value) is not None and has_lower(value) is not None


def _is_random_part(part: str) -> bool:
    if byte_len(part) < 16 or "." in part:
        return False
    return (has_digit(part) is not None and has_alpha(part) is not None) or _mixed_case(part)


def is_path_like(value: str) -> bool:
    """Says whether a value is written like a file path or a URL. A base64 secret can start
    with `/` too, so a value with a long random stretch between its slashes is not a path."""
    v = value.strip(WS_CHARS)
    prefixed = (
        v.startswith(("/", "~/", "./", "../"))
        or "://" in v
        or (len(v) >= 3 and _is_ascii_letter(v[0]) and v[1] == ":" and v[2] in "\\/")
    )
    if not prefixed:
        return False
    for part in v.split("/"):
        if _is_random_part(part):
            return False
    return True


def is_wordy(value: str) -> bool:
    """Says whether a value is built from plain words joined by `_`, `-`, `.`, `/`, `:` or `|`
    and no part of it is a long random string. Such values are names, paths and codes."""
    words = 0
    for part in _WORDY_SPLIT(value):
        size = byte_len(part)
        if size >= 16 and (
            (has_digit(part) is not None and has_alpha(part) is not None) or _mixed_case(part)
        ):
            return False
        if size >= 3 and all_alpha(part):
            if all_lower(part[1:]) or all_upper(part):
                words += 1
    return words >= 2


def _distinct_bytes(value: str) -> int:
    if value.isascii():
        return len(set(value))
    return len(set(value.encode("utf-8", "surrogatepass")))


def looks_secret(value: str, min_len: int) -> bool:
    """Says whether a value has the shape of a generated secret: no spaces, at least `min_len`
    characters, and letters mixed with digits (or a long mix of upper and lower case)."""
    v = value.strip(WS_CHARS)
    if BLOB_OPEN in v:
        return True
    if len(v) < min_len or has_ws(v):
        return False
    if is_non_secret_value(v) or is_path_like(v):
        return False
    if is_wordy(v):
        return False
    if has_digit(v) and has_alpha(v):
        return True
    return _mixed_case(v) and byte_len(v) >= 20 and _distinct_bytes(v) >= 12


def is_opaque(value: str) -> bool:
    """Says whether a value is one long random-looking string with none of the separators a
    path, a URL or a sentence would have."""
    v = value.strip(WS_CHARS)
    if BLOB_OPEN in v:
        return True
    return looks_secret(v, 20) and _OPAQUE(v) is not None


def value_is_secret_for(name_class: int, value: str) -> bool:
    """Decides whether a value under a classified name is scrubbed."""
    v = value.strip(WS_CHARS)
    if name_class == NAME_NONE:
        return False
    if name_class == NAME_STRONG:
        return not is_non_secret_value(v) and len(v) >= 3
    if name_class == NAME_WEAK_TOKEN:
        return looks_secret(v, 8)
    if name_class == NAME_WEAK_LONG:
        return looks_secret(v, 20)
    if name_class == NAME_WEAK_SESSION:
        return not is_uuid(v) and looks_secret(v, 16)
    if name_class == NAME_WEAK_DIGITS:
        return (4 <= len(v) <= 12 and all_digits(v) is not None) or looks_secret(v, 8)
    return is_opaque(v)


def name_decides(name_class: int, value: str) -> bool:
    """The test most rules use: a strong name needs only a value that is not plainly harmless."""
    if name_class == NAME_NONE:
        return False
    if name_class == NAME_STRONG:
        return not is_non_secret_value(value)
    return value_is_secret_for(name_class, value)
