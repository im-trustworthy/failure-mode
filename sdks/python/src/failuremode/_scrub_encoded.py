"""Secrets that arrive wrapped: base64, hex, percent-encoding, or a JSON object in the middle of
a line of text. Each wrapper is opened once and the text inside goes through the same rules.

Long base64 that is not text (images, archives, raw key bytes) is set aside while the other
rules run, so a wallet-key pattern can not fire on a stretch of image data.

A port of `fm-redact/src/encoded.rs`.
"""

from __future__ import annotations

import binascii
import re
from typing import Callable, List, Optional, Tuple

from ._scrub_core import BLOB_CLOSE, BLOB_OPEN, PLACEHOLDER_ENCODED_SECRET, looks_secret, rx

# Base64 runs at least this long that do not decode to text are set aside untouched.
BLOB_MIN_LEN = 128
MAX_DECODE_LEN = 512 * 1024
MAX_JSON_SPAN = 256 * 1024

_BASE64_RUN_RE = re.compile(r"[A-Za-z0-9+/_-]{20,}={0,2}")
_MEDIA_DATA_URI_RE = re.compile(
    r"data:(?:image|audio|video|font)/[A-Za-z0-9.+-]+;base64,[A-Za-z0-9+/=]+"
)
_BLOB_MARK_RE = re.compile(BLOB_OPEN + "([0-9]+)" + BLOB_CLOSE)
_BASIC_PAIR_RE = rx(r"^[^\s:]{1,64}:[^\s]{3,}$")

_BASE64_BODY = re.compile(r"[A-Za-z0-9+/_-]*").fullmatch
_HEX_BODY = re.compile(r"[0-9A-Fa-f]*").fullmatch
_NOT_TEXT_BYTE = re.compile(rb"[^\x20-\x7e\t\n\r]").search
_URL_SAFE = str.maketrans("-_", "+/")
_PERCENT_ESCAPE_BYTES = re.compile(rb"%([0-9A-Fa-f]{2})")
_PERCENT_ESCAPE = re.compile(r"%[0-9A-Fa-f]{2}")
_RUN_DELIMITERS = frozenset(" \t\n\x0c\r\"'<>`")
_RUN_DELIMITER_RE = re.compile("[ \t\n\x0c\r\"'<>`]")
_JSON_SPECIAL = re.compile(r'[\\"{}\[\]]')
_STRING_SPECIAL = re.compile(r'[\\"]')
_CONTINUATION_BYTES = bytes(range(0x80, 0xC0))


def decode_base64_text(run: str) -> Optional[str]:
    """Decodes standard or URL-safe base64 when the result is plain printable text."""
    body = run.rstrip("=")
    standard = "+" in body or "/" in body
    url_safe = "-" in body or "_" in body
    size = len(body)
    if (standard and url_safe) or size % 4 == 1 or size < 8 or size > MAX_DECODE_LEN:
        return None
    if not _BASE64_BODY(body):
        return None
    padded = body.translate(_URL_SAFE) + "=" * (-size % 4)
    try:
        raw = binascii.a2b_base64(padded)
    except (binascii.Error, ValueError):
        return None
    if _NOT_TEXT_BYTE(raw):
        return None
    return raw.decode("ascii")


def decode_hex_text(run: str) -> Optional[str]:
    """Decodes an even-length hex run when the result is plain printable text."""
    if len(run) & 1 or len(run) > MAX_DECODE_LEN or not _HEX_BODY(run):
        return None
    raw = bytes.fromhex(run)
    if _NOT_TEXT_BYTE(raw):
        return None
    return raw.decode("ascii")


def percent_decode(run: str) -> Optional[str]:
    """Decodes `%XX` escapes. Returns None when nothing changes or the bytes are not UTF-8."""
    raw = run.encode("utf-8", "surrogatepass")
    out, changed = _PERCENT_ESCAPE_BYTES.subn(lambda m: bytes((int(m.group(1), 16),)), raw)
    if not changed:
        return None
    try:
        return out.decode("utf-8")
    except UnicodeDecodeError:
        return None


def scrub_percent_runs(text: str, inner: Callable[[str], Optional[str]]) -> str:
    """Finds each stretch of non-space text that holds a `%XX` escape, decodes it and hands it to
    `inner`. When `inner` scrubs something, the decoded and scrubbed text replaces the stretch."""
    if "%" not in text:
        return text
    out: List[str] = []
    last = 0
    i = 0
    size = len(text)
    search = _PERCENT_ESCAPE.search
    while True:
        m = search(text, i)
        if m is None:
            break
        i = m.start()
        start = i
        while start > last and text[start - 1] not in _RUN_DELIMITERS:
            start -= 1
        delim = _RUN_DELIMITER_RE.search(text, i)
        end = delim.start() if delim is not None else size
        decoded = percent_decode(text[start:end])
        scrubbed = inner(decoded) if decoded is not None else None
        if scrubbed is not None:
            out.append(text[last:start])
            out.append(scrubbed)
            last = end
        i = end
    if not out:
        return text
    out.append(text[last:])
    return "".join(out)


class Blobs:
    """Text set aside by `scrub_encoded_runs`, to be put back by `restore_blobs`."""

    __slots__ = ("kept",)

    def __init__(self) -> None:
        self.kept: List[str] = []

    def mark(self, text: str) -> str:
        self.kept.append(text)
        return BLOB_OPEN + str(len(self.kept) - 1) + BLOB_CLOSE


def scrub_encoded_runs(
    text: str, blobs: Blobs, inner: Callable[[str], bool]
) -> Tuple[str, int]:
    """Opens base64 and hex runs. A run that decodes to text is handed to `inner`; when `inner`
    scrubs something, or the decoded text is itself one random-looking token or a
    `user:password` pair, the whole run is replaced. Long runs that are not text are set aside
    in `blobs`. Returns the new text and the number of runs replaced."""
    can_mark = BLOB_OPEN not in text and BLOB_CLOSE not in text
    out: List[str] = []
    last = 0
    hits = 0
    media: List[Tuple[int, int]] = []
    if can_mark and ";base64," in text:
        media = [(m.start(), m.end()) for m in _MEDIA_DATA_URI_RE.finditer(text)]
    media_idx = 0
    for m in _BASE64_RUN_RE.finditer(text):
        m_start = m.start()
        while media_idx < len(media) and media[media_idx][1] <= m_start:
            start, end = media[media_idx]
            if start >= last:
                out.append(text[last:start])
                out.append(blobs.mark(text[start:end]))
                last = end
            media_idx += 1
        if m_start < last or (media_idx < len(media) and media[media_idx][0] <= m_start):
            continue
        run = m.group(0)
        body = run.rstrip("=")
        is_hex = len(body) >= 32 and _HEX_BODY(body) is not None
        decoded = decode_hex_text(body) if is_hex else decode_base64_text(run)
        secret = False
        if decoded is not None and len(decoded) >= 6:
            secret = (
                inner(decoded)
                or looks_secret(decoded, 16)
                or _BASIC_PAIR_RE.search(decoded) is not None
            )
        if secret:
            out.append(text[last:m_start])
            out.append(PLACEHOLDER_ENCODED_SECRET)
            last = m.end()
            hits += 1
        elif can_mark and not is_hex and len(run) >= BLOB_MIN_LEN:
            out.append(text[last:m_start])
            out.append(blobs.mark(run))
            last = m.end()
    while media_idx < len(media):
        start, end = media[media_idx]
        if start >= last:
            out.append(text[last:start])
            out.append(blobs.mark(text[start:end]))
            last = end
        media_idx += 1
    if not out:
        return text, hits
    out.append(text[last:])
    return "".join(out), hits


def restore_blobs(text: str, blobs: Blobs) -> str:
    """Puts back every run that was set aside and is still marked in `text`."""
    if not blobs.kept or BLOB_OPEN not in text:
        return text
    kept = blobs.kept

    def put_back(m: "re.Match[str]") -> str:
        idx = int(m.group(1))
        return kept[idx] if idx < len(kept) else ""

    return _BLOB_MARK_RE.sub(put_back, text)


def _char_limit(text: str, start: int, nbytes: int) -> int:
    """The index just past the last character that starts within `nbytes` UTF-8 bytes of
    `start`. Rust walks the JSON span byte by byte up to a byte limit; this is that limit."""
    chunk = text[start : start + nbytes]
    if chunk.isascii():
        return start + len(chunk)
    raw = chunk.encode("utf-8", "surrogatepass")[:nbytes]
    return start + len(raw) - len(raw.translate(None, _CONTINUATION_BYTES))


def json_object_end(text: str, start: int) -> Optional[int]:
    """Finds the end of the JSON object that opens at `text[start] == "{"`. Returns the offset
    just past the closing brace."""
    limit = _char_limit(text, start, MAX_JSON_SPAN)
    depth = 0
    i = start
    special = _JSON_SPECIAL.search
    in_string = _STRING_SPECIAL.search
    while i < limit:
        m = special(text, i, limit)
        if m is None:
            return None
        i = m.start()
        ch = text[i]
        if ch == '"':
            # Walk to the end of the string, stepping over escaped characters.
            j = i + 1
            while True:
                s = in_string(text, j, limit)
                if s is None:
                    return None
                j = s.start()
                if text[j] == "\\":
                    j += 2
                    if j >= limit:
                        return None
                    continue
                break
            i = j + 1
            continue
        if ch == "{" or ch == "[":
            depth += 1
        elif ch == "}" or ch == "]":
            if depth == 0:
                return None
            depth -= 1
            if depth == 0:
                return i + 1 if ch == "}" else None
        i += 1
    return None


def opens_json_object(text: str, start: int) -> bool:
    """Says whether the `{` at `start` is followed by a quoted key, as a JSON object is."""
    i = start + 1
    size = len(text)
    while i < size and text[i] in " \t\n\x0c\r":
        i += 1
    return i < size and text[i] == '"'
