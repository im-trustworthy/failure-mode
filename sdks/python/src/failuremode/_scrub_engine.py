"""The scrubbing engine: a port of `fm-redact/src/redactor.rs` and `detectors.rs`.

`Engine.scrub_text` and `Engine.scrub_json_value` give the same output and the same count as the
Rust `Redactor::scrub_str` and `Redactor::scrub_json` for every input. JSON that is found inside
a string is read and written the way `serde_json` does it: object keys in sorted order, compact
separators, numbers in the same form, and the same inputs refused.
"""

from __future__ import annotations

import json
import math
import re
from functools import lru_cache
from typing import Any, Dict, List, Optional, Pattern, Sequence, Tuple

from ._scrub_core import (
    CAT_ADDRESS,
    CAT_CREDIT_CARD,
    CAT_ENCODED_SECRET,
    CAT_EVM_PRIVKEY,
    CAT_PHONE,
    CAT_RPC_KEY,
    CAT_SEED_PHRASE,
    CAT_SENSITIVE_FIELD,
    CAT_SOLANA_PRIVKEY,
    CAT_SSN,
    NAME_NONE,
    NAME_STRONG,
    NAME_WEAK_DIGITS,
    PLACEHOLDER_ADDRESS,
    PLACEHOLDER_CREDIT_CARD,
    PLACEHOLDER_EVM_PRIVKEY,
    PLACEHOLDER_PHONE,
    PLACEHOLDER_RPC_KEY,
    PLACEHOLDER_SENSITIVE_FIELD,
    PLACEHOLDER_SOLANA_PRIVKEY,
    PLACEHOLDER_SSN,
    WS_CHARS,
    Summary,
    all_hex,
    byte_len,
    classify_name,
    group,
    is_non_secret_value,
    is_pii_field_name,
    name_segments,
    rx,
    scan,
    value_is_secret_for,
)
from ._scrub_encoded import (
    Blobs,
    json_object_end,
    opens_json_object,
    restore_blobs,
    scrub_encoded_runs,
    scrub_percent_runs,
)
from ._scrub_pii import is_card_number, mask_home_paths, scrub_pii
from ._scrub_rules import (
    scrub_auth_headers,
    scrub_key_blocks,
    scrub_named_values,
    scrub_tokens,
    scrub_urls,
    scrub_wallet_keys,
)
from .bip39 import (
    PLACEHOLDER_SEED_PHRASE,
    is_seed_label,
    redact_bip39_phrases,
    word_list_is_seed_phrase,
)

CAT_JSON_PATH = "JSON_PATH"

# How many layers of JSON-in-a-string, base64 or percent-encoding are opened.
MAX_NESTING = 8
# A string longer than this many bytes is scrubbed as text, not parsed as one JSON document.
MAX_JSON_TEXT_BYTES = 2 * 1024 * 1024
# Stop looking for JSON objects inside a text after this many candidates fail to parse.
MAX_JSON_MISSES = 64

DEFAULT_SENSITIVE_FIELD_NAMES: Tuple[str, ...] = (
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
)

# ---------------------------------------------------------------------------------------------
# JSON read and written the way serde_json does it
# ---------------------------------------------------------------------------------------------

# serde_json refuses a document with this many containers nested inside each other.
_SERDE_MAX_DEPTH = 128
_I64_MIN = -(2**63)
_U64_MAX = 2**64 - 1


class _Parse:
    __slots__ = ("floats",)

    def __init__(self) -> None:
        self.floats = False


def _refuse_constant(name: str) -> Any:
    raise ValueError("not a JSON number: " + name)


def _has_surrogate(value: Any) -> bool:
    if isinstance(value, str):
        return any("\ud800" <= ch <= "\udfff" for ch in value)
    if isinstance(value, list):
        return any(_has_surrogate(item) for item in value)
    if isinstance(value, dict):
        return any(_has_surrogate(k) or _has_surrogate(v) for k, v in value.items())
    return False


def _too_deep(value: Any, depth: int) -> bool:
    if isinstance(value, list):
        if depth >= _SERDE_MAX_DEPTH:
            return True
        return any(_too_deep(item, depth + 1) for item in value if isinstance(item, (list, dict)))
    if isinstance(value, dict):
        if depth >= _SERDE_MAX_DEPTH:
            return True
        return any(
            _too_deep(item, depth + 1) for item in value.values() if isinstance(item, (list, dict))
        )
    return False


def serde_loads(text: str) -> Tuple[bool, Any, bool]:
    """Parses JSON as serde_json would. Returns `(ok, value, has_floats)`.

    Integers outside the 64-bit range become floats, `-0` becomes `-0.0`, numbers too large for
    a float, `NaN`, `Infinity`, lone surrogate escapes and 128 or more levels of nesting are
    refused.
    """
    state = _Parse()

    def parse_float(raw: str) -> float:
        value = float(raw)
        if math.isinf(value):
            raise ValueError("number out of range")
        state.floats = True
        return value

    def parse_int(raw: str) -> Any:
        if raw == "-0":
            state.floats = True
            return -0.0
        if len(raw) <= 21:
            value = int(raw)
            if _I64_MIN <= value <= _U64_MAX:
                return value
        return parse_float(raw)

    try:
        value = json.loads(
            text, parse_float=parse_float, parse_int=parse_int, parse_constant=_refuse_constant
        )
    except (ValueError, RecursionError):
        return False, None, False
    if "\\u" in text and _has_surrogate(value):
        return False, None, False
    if text.count("[") + text.count("{") >= _SERDE_MAX_DEPTH and _too_deep(value, 1):
        return False, None, False
    return True, value, state.floats


def format_float(value: float) -> str:
    """Writes a float the way serde_json does: the shortest digits that read back the same, in
    plain notation from 1e-5 up to 1e16 and in `1.5e+16` or `1e-7` notation outside it."""
    if value == 0.0:
        return "-0.0" if math.copysign(1.0, value) < 0 else "0.0"
    if math.isnan(value) or math.isinf(value):
        return "null"
    text = repr(value)
    sign = ""
    if text[0] == "-":
        sign = "-"
        text = text[1:]
    mantissa, _, exp_text = text.partition("e")
    exponent = int(exp_text) if exp_text else 0
    whole, _, frac = mantissa.partition(".")
    digits = (whole + frac).lstrip("0")
    exponent -= len(frac)
    stripped = digits.rstrip("0")
    exponent += len(digits) - len(stripped)
    digits = stripped
    length = len(digits)
    kk = length + exponent
    if 0 <= exponent and kk <= 16:
        body = digits + "0" * (kk - length) + ".0"
    elif 0 < kk <= 16:
        body = digits[:kk] + "." + digits[kk:]
    elif -5 < kk <= 0:
        body = "0." + "0" * (-kk) + digits
    else:
        power = kk - 1
        mark = "e+" if power >= 0 else "e"
        head = digits if length == 1 else digits[0] + "." + digits[1:]
        body = head + mark + str(power)
    return sign + body


_encode_string = json.encoder.encode_basestring  # type: ignore[attr-defined]


def _dump_slow(value: Any, out: List[str]) -> None:
    if isinstance(value, str):
        out.append(_encode_string(value))
    elif value is None:
        out.append("null")
    elif value is True:
        out.append("true")
    elif value is False:
        out.append("false")
    elif isinstance(value, float):
        out.append(format_float(value))
    elif isinstance(value, int):
        out.append(str(value))
    elif isinstance(value, dict):
        out.append("{")
        first = True
        for key in sorted(value):
            if not first:
                out.append(",")
            first = False
            out.append(_encode_string(key))
            out.append(":")
            _dump_slow(value[key], out)
        out.append("}")
    else:
        out.append("[")
        first = True
        for item in value:
            if not first:
                out.append(",")
            first = False
            _dump_slow(item, out)
        out.append("]")


def serde_dumps(value: Any, has_floats: bool) -> str:
    """Writes JSON the way `serde_json::to_string` does: sorted keys, no spaces, raw UTF-8."""
    if not has_floats:
        return json.dumps(value, ensure_ascii=False, separators=(",", ":"), sort_keys=True)
    out: List[str] = []
    _dump_slow(value, out)
    return "".join(out)


# ---------------------------------------------------------------------------------------------
# Detectors
# ---------------------------------------------------------------------------------------------

_SOLANA_CONTEXT_SOURCE = (
    r"""(?i)(\b(?:(?:solana[_\s-]*)?(?:private[_\s-]*key|priv[_\s-]*key|secret[_\s-]*key|signing[_\s-]*key|keypair|wallet[_\s-]*key|wallet[_\s-]*secret|payer[_\s-]*key|privkey|secret)(?:\s*["']?\s*[:=]\s*|\s+)|(?:solana[_\s-]*key|key)\s*["']?\s*[:=]\s*)["']?)([1-9A-HJ-NP-Za-km-z]{87,88})\b"""
)
_SOLANA_TOKEN_SOURCE = r"\b[1-9A-HJ-NP-Za-km-z]{87,88}\b"
_solana_res: List[Pattern[str]] = []

_SOLANA_ARRAY_RE = re.compile(
    r"\[(?:[ \t\n\x0c\r]*([0-9]{1,3})[ \t\n\x0c\r]*,){63}[ \t\n\x0c\r]*([0-9]{1,3})[ \t\n\x0c\r]*\]"
)
_SOLANA_NUMBER_RE = re.compile(r"[0-9]+")


def _solana_patterns() -> List[Pattern[str]]:
    # Compiled on first use: their `\b` needs the word-character table.
    if not _solana_res:
        _solana_res.append(rx(_SOLANA_CONTEXT_SOURCE))
        _solana_res.append(rx(_SOLANA_TOKEN_SOURCE))
    return _solana_res


@lru_cache(maxsize=8192)
def normalize_field_name(key: str) -> str:
    """Lowercases ASCII letters and removes `_`, `-` and white space."""
    out = []
    for ch in key:
        if ch == "_" or ch == "-" or ch in WS_CHARS:
            continue
        out.append(ch.lower() if "A" <= ch <= "Z" else ch)
    return "".join(out)


_PUBLIC_HASH_NAMES = frozenset(
    {
        "hash", "hashes", "txhash", "txhashes", "txid", "txids", "tx", "txs", "transaction",
        "transactions", "transactionhash", "transactionhashes", "blockhash", "prevhash",
        "parenthash", "merkleroot", "stateroot", "receiptsroot", "transactionsroot", "roothash",
        "blobhash", "eventhash", "keyhash", "topics", "topic", "proof", "digest", "root",
        "commitment", "codehash", "storagehash", "logsbloom", "mixhash", "sha3uncles", "uncles",
        "blobversionedhashes",
    }
)


def _public_hash_name(raw: str) -> bool:
    norm = normalize_field_name(raw)
    return (
        norm in _PUBLIC_HASH_NAMES
        or norm.endswith("txhash")
        or norm.endswith("blockhash")
        or norm.endswith("transactionhash")
    )


@lru_cache(maxsize=8192)
def is_public_hash_key(key: str) -> bool:
    """Says whether `key` names a public blockchain or audit hash, so a `0x` + 64 hex value
    under it is kept."""
    if _public_hash_name(key):
        return True
    dot = key.rfind(".")
    return dot >= 0 and _public_hash_name(key[dot + 1 :])


_SOLANA_NEVER = frozenset(
    {"publickey", "pubkey", "signature", "txsignature", "txsig", "address", "txhash", "hash"}
)
_SOLANA_EXACT = frozenset(
    {
        "key", "secret", "keypair", "seed", "seedphrase", "mnemonic", "credential", "credentials",
        "private",
    }
)
_SOLANA_PARTS = (
    "privkey", "privatekey", "secretkey", "signingkey", "walletkey", "payerkey", "keypair",
    "solanakey", "secret",
)


def _solana_name(raw: str) -> bool:
    norm = normalize_field_name(raw)
    if not norm:
        return False
    if (
        norm in _SOLANA_NEVER
        or norm.endswith("publickey")
        or norm.endswith("pubkey")
        or norm.endswith("signature")
    ):
        return False
    return norm in _SOLANA_EXACT or any(part in norm for part in _SOLANA_PARTS)


@lru_cache(maxsize=8192)
def is_solana_key_field(key: str) -> bool:
    """Says whether `key` names a field where an 87 or 88 character base58 value is a Solana
    private key."""
    if _solana_name(key):
        return True
    dot = key.rfind(".")
    return dot >= 0 and _solana_name(key[dot + 1 :])


def is_exact_bare_hex64(value: str) -> bool:
    return len(value) == 64 and all_hex(value) is not None


def is_exact_evm_hex64(value: str) -> bool:
    return (
        len(value) == 66
        and (value.startswith("0x") or value.startswith("0X"))
        and all_hex(value, 2) is not None
    )


def _is_byte(item: Any) -> bool:
    return type(item) is int and 0 <= item <= 255


def is_solana_keypair_array(items: Sequence[Any]) -> bool:
    return len(items) == 64 and all(_is_byte(item) for item in items)


def redact_solana_byte_array_in_str(text: str) -> Tuple[str, int]:
    """Replaces each written-out 64-byte array `[b0, b1, ..., b63]` with the Solana key
    placeholder."""
    out: List[str] = []
    cursor = 0
    hits = 0
    for m in _SOLANA_ARRAY_RE.finditer(text):
        if any(int(n) > 255 for n in _SOLANA_NUMBER_RE.findall(m.group(0))):
            continue
        out.append(text[cursor : m.start()])
        out.append(PLACEHOLDER_SOLANA_PRIVKEY)
        cursor = m.end()
        hits += 1
    if not hits:
        return text, 0
    out.append(text[cursor:])
    return "".join(out), hits


def is_fully_redacted_placeholder(value: str) -> bool:
    trimmed = value.strip(WS_CHARS)
    if not trimmed.startswith("[REDACTED:") or not trimmed.endswith("]"):
        return False
    inner = trimmed[1:-1]
    return "[" not in inner and "]" not in inner and not any(ch in WS_CHARS for ch in inner)


def replace_all_counted(text: str, pattern: Pattern[str], placeholder: str) -> Tuple[str, int]:
    """Replaces every match with `placeholder`, except a match that already holds
    `[REDACTED:` or is the placeholder itself."""
    count = 0

    def repl(m: "re.Match[str]") -> str:
        nonlocal count
        matched = m.group(0)
        if matched == placeholder or "[REDACTED:" in matched:
            return matched
        count += 1
        return placeholder

    out = pattern.sub(repl, text)
    return (out, count) if count else (text, 0)


class JsonPathRule:
    """A JSON path rule: dot-separated segments, `*` for one segment (or, leading, for one or
    more) and `**` for any number of segments. Literal segments ignore letter case."""

    __slots__ = ("segments", "placeholder")

    def __init__(self, path: str, placeholder: str) -> None:
        trimmed = path.strip(WS_CHARS)
        if trimmed.startswith("$."):
            stripped = trimmed[2:]
        elif trimmed.startswith("$"):
            stripped = trimmed[1:]
        else:
            stripped = trimmed
        if not stripped:
            raise ValueError("invalid JSON path rule '%s': path must not be empty" % path)
        normalized = stripped.replace("[*]", ".*")
        if normalized.startswith("."):
            normalized = normalized[1:]
        segments: List[str] = []
        for raw in normalized.split("."):
            if not raw:
                raise ValueError("invalid JSON path rule '%s': path contains an empty segment" % path)
            segments.append(raw if raw in ("*", "**") else raw.lower())
        self.segments = segments
        self.placeholder = placeholder

    def matches(self, path: Sequence[str]) -> bool:
        return self._matches_from(0, path, 0)

    def _matches_from(self, pat_idx: int, path: Sequence[str], path_idx: int) -> bool:
        if pat_idx == len(self.segments):
            return path_idx == len(path)
        seg = self.segments[pat_idx]
        if seg == "**":
            return any(
                self._matches_from(pat_idx + 1, path, nxt) for nxt in range(path_idx, len(path) + 1)
            )
        if path_idx >= len(path):
            return False
        if seg == "*":
            if pat_idx == 0:
                return any(
                    self._matches_from(pat_idx + 1, path, nxt)
                    for nxt in range(path_idx + 1, len(path) + 1)
                )
            return self._matches_from(pat_idx + 1, path, path_idx + 1)
        lowered = path[path_idx]
        if not lowered.isascii():
            lowered = "".join(ch.lower() if "A" <= ch <= "Z" else ch for ch in lowered)
        else:
            lowered = lowered.lower()
        return lowered == seg and self._matches_from(pat_idx + 1, path, path_idx + 1)


# ---------------------------------------------------------------------------------------------
# The engine
# ---------------------------------------------------------------------------------------------

_PHONE_FIELDS = frozenset({"phone", "mobile", "cell", "tel", "telephone", "fax", "msisdn"})
_STREET_FIELDS = frozenset(
    {"street", "streetaddress", "addressline1", "addressline2", "address1", "address2", "line1"}
)
_ADDRESS_FIELDS = frozenset({"address", "addr"})
_PAIR_NAME_KEYS = ("name", "key", "field", "header", "Name", "Key", "parameter", "param", "variable")
_PAIR_VALUE_KEYS = ("value", "Value", "val", "content")
_NUMBER_LIKE = re.compile(r"[0-9 .\-()+]*").fullmatch
_ASCII_DIGITS = re.compile(r"[0-9]")
_ASCII_ALPHA = re.compile(r"[A-Za-z]").search
_TOKEN_RUN = re.compile(r"[A-Za-z0-9_+/=.~:|-]+")
_INDEX_KEY = re.compile(r"\+?[0-9]+").fullmatch
_U32_MAX = 2**32 - 1


def _probe(text: str) -> Tuple[int, int]:
    """How many digits the text holds, and how long its longest unbroken run of token characters
    is. Rules that need a long token or a long number are skipped when there is none."""
    digits = 0
    for d in "0123456789":
        digits += text.count(d)
    runs = _TOKEN_RUN.findall(text)
    return digits, (max(map(len, runs)) if runs else 0)


def _starts_like_street(value: str) -> bool:
    """`742 Evergreen Terrace`: a house number, a space, then a word."""
    digits = 0
    while digits < len(value) and "0" <= value[digits] <= "9":
        digits += 1
    if not (1 <= digits <= 6) or len(value) <= digits + 3:
        return False
    return (
        value[digits] == " "
        and _ASCII_ALPHA(value[digits + 1]) is not None
        and _ASCII_ALPHA(value[digits + 2]) is not None
    )


def _name_value_pair(obj: Dict[str, Any]) -> Optional[Tuple[str, int]]:
    """`{"name": "password", "value": "..."}`: the name sits in one field and the secret in
    another."""
    if len(obj) > 8:
        return None
    value_key = None
    for key in _PAIR_VALUE_KEYS:
        if isinstance(obj.get(key), str):
            value_key = key
            break
    if value_key is None:
        return None
    for name_key in _PAIR_NAME_KEYS:
        name = obj.get(name_key)
        if isinstance(name, str):
            name_class = classify_name(name)
            if name_class != NAME_NONE:
                return value_key, name_class
    return None


def _should_apply_json_path_rule(value: Any) -> bool:
    if value is None:
        return False
    if isinstance(value, str):
        return bool(value.strip(WS_CHARS))
    return True


def _is_already_redacted_for_rule(value: Any, placeholder: str) -> bool:
    return isinstance(value, str) and (value == placeholder or is_fully_redacted_placeholder(value))


def _number_text(value: Any) -> str:
    if isinstance(value, float):
        return format_float(value)
    return int.__repr__(value)


def _string_keys(obj: Dict[Any, Any]) -> Dict[str, Any]:
    if all(type(key) is str for key in obj):
        return obj
    return {str(key): value for key, value in obj.items()}


class Engine:
    """Every built-in detector, the custom rules and the field-name rules, as in the Rust
    `Redactor` with the default configuration."""

    def __init__(
        self,
        sensitive_field_names: Sequence[str] = DEFAULT_SENSITIVE_FIELD_NAMES,
        custom_rules: Sequence[Tuple[str, Pattern[str], str]] = (),
        json_path_rules: Sequence[JsonPathRule] = (),
    ) -> None:
        self.sensitive_fields = frozenset(
            norm for norm in (normalize_field_name(n) for n in sensitive_field_names) if norm
        )
        self.custom_rules = list(custom_rules)
        self.json_path_rules = list(json_path_rules)
        self._class_cache: Dict[str, int] = {}

    # -- strings ---------------------------------------------------------------------------

    def scrub_text(
        self,
        text: str,
        summary: Summary,
        depth: int = 0,
        public_hash: bool = False,
        solana_key: bool = False,
    ) -> str:
        """Scrubs one string. A string that is a whole JSON document is scrubbed as JSON, so
        field names count; anything else goes through the text rules."""
        if len(text) < 6 and byte_len(text) < 6:
            return self._apply_custom_rules(text, summary)
        trimmed = text.strip(WS_CHARS)
        if (
            depth < MAX_NESTING
            and trimmed
            and (
                (trimmed[0] == "{" and trimmed[-1] == "}")
                or (trimmed[0] == "[" and trimmed[-1] == "]")
            )
            and (len(trimmed) * 4 <= MAX_JSON_TEXT_BYTES or byte_len(trimmed) <= MAX_JSON_TEXT_BYTES)
        ):
            ok, parsed, floats = serde_loads(trimmed)
            if ok and isinstance(parsed, (dict, list)):
                scrubbed = self.scrub_json_value(parsed, [], summary, depth + 1, False)
                if scrubbed == parsed:
                    return text
                return serde_dumps(scrubbed, floats)
        return self._scrub_plain(text, summary, depth, public_hash, solana_key)

    def _scrub_plain(
        self, text: str, summary: Summary, depth: int, public_hash: bool, solana_key: bool
    ) -> str:
        digits, longest_run = _probe(text)

        # 1. Private key blocks, so their base64 lines are not matched piecemeal later.
        text = scrub_key_blocks(text, summary)

        # 2. JSON objects in the middle of a line, so field names count there too.
        if depth < MAX_NESTING and "{" in text:
            text = self._scrub_embedded_json(text, summary, depth)

        # 3. URLs: `user:password@`, RPC keys, webhook addresses, token query parameters.
        text = scrub_urls(text, summary, CAT_RPC_KEY, PLACEHOLDER_RPC_KEY, longest_run)

        # 4. Tokens with a known shape, then Authorization and Cookie headers.
        text = scrub_tokens(text, summary, longest_run)
        text = scrub_auth_headers(text, summary)

        # 5. One layer of percent-encoding, base64 or hex. Long base64 that is not text is set
        #    aside.
        blobs = Blobs()
        if depth < MAX_NESTING:

            def percent_inner(decoded: str) -> Optional[str]:
                inner = Summary()
                out = self.scrub_text(decoded, inner, depth + 1)
                if inner.count == 0:
                    return None
                for category in inner.categories:
                    summary.hit(category, 1)
                return out

            text = scrub_percent_runs(text, percent_inner)
            if longest_run >= 20:

                def encoded_inner(decoded: str) -> bool:
                    inner = Summary()
                    self.scrub_text(decoded, inner, depth + 1)
                    return inner.count > 0

                text, hits = scrub_encoded_runs(text, blobs, encoded_inner)
                summary.hit(CAT_ENCODED_SECRET, hits)

        # 6. Wallet keys: labelled hex, `0x` + 64 hex outside a hash context, xprv, WIF, Solana.
        text = scrub_wallet_keys(text, summary, True, public_hash, True, longest_run)
        if "[" in text and "," in text:
            text, hits = redact_solana_byte_array_in_str(text)
            summary.hit(CAT_SOLANA_PRIVKEY, hits)
        if longest_run >= 87:
            context_re, token_re = _solana_patterns()
            if solana_key:
                text, hits = replace_all_counted(text, token_re, PLACEHOLDER_SOLANA_PRIVKEY)
                summary.hit(CAT_SOLANA_PRIVKEY, hits)
            text, hits = scan(
                text, context_re, lambda _t, m: group(m, 1) + PLACEHOLDER_SOLANA_PRIVKEY
            )
            summary.hit(CAT_SOLANA_PRIVKEY, hits)

        # 7. BIP-39 seed phrases.
        if len(text) >= 47 or byte_len(text) >= 47:
            text, hits = redact_bip39_phrases(text)
            summary.hit(CAT_SEED_PHRASE, hits)

        # 8. `name = value`, flags, headers and markup where the name says the value is a secret.
        text = scrub_named_values(text, summary)

        # 9. Personal data, then the account name in home-folder paths.
        text = scrub_pii(text, summary, digits)
        text = mask_home_paths(text)

        # 10. Put back what was set aside, then the custom rules.
        text = restore_blobs(text, blobs)
        return self._apply_custom_rules(text, summary)

    def _apply_custom_rules(self, text: str, summary: Summary) -> str:
        for name, pattern, placeholder in self.custom_rules:
            text, hits = replace_all_counted(text, pattern, placeholder)
            summary.hit(name, hits)
        return text

    def _scrub_embedded_json(self, text: str, summary: Summary, depth: int) -> str:
        out: List[str] = []
        last = 0
        i = 0
        misses = 0
        while misses < MAX_JSON_MISSES:
            start = text.find("{", i)
            if start < 0:
                break
            i = start + 1
            if not opens_json_object(text, start):
                continue
            end = json_object_end(text, start)
            if end is None:
                misses += 1
                continue
            ok, parsed, floats = serde_loads(text[start:end])
            if not ok or not isinstance(parsed, dict):
                misses += 1
                continue
            scrubbed = self._scrub_json_map(parsed, [], summary, depth + 1)
            if scrubbed != parsed:
                out.append(text[last:start])
                out.append(serde_dumps(scrubbed, floats))
                last = end
            i = end
        if not out:
            return text
        out.append(text[last:])
        return "".join(out)

    # -- JSON values -----------------------------------------------------------------------

    def scrub_json_value(
        self,
        value: Any,
        path: List[str],
        summary: Summary,
        depth: int = 0,
        public_hash: bool = False,
    ) -> Any:
        if isinstance(value, str):
            hashed = public_hash and is_exact_evm_hex64(value.strip(WS_CHARS))
            return self.scrub_text(value, summary, depth, hashed, False)
        if isinstance(value, dict):
            return self._scrub_json_map(value, path, summary, depth)
        if isinstance(value, (list, tuple)):
            if is_solana_keypair_array(value):
                summary.hit(CAT_SOLANA_PRIVKEY, 1)
                return PLACEHOLDER_SOLANA_PRIVKEY
            if self._is_seed_word_list(value, False):
                summary.hit(CAT_SEED_PHRASE, 1)
                return PLACEHOLDER_SEED_PHRASE
            items = []
            rules = self.json_path_rules
            for idx, item in enumerate(value):
                if rules:
                    path.append(str(idx))
                    placeholder = self._match_json_path_rule(path, item)
                    if placeholder is not None:
                        summary.hit(CAT_JSON_PATH, 1)
                        items.append(placeholder)
                    else:
                        items.append(self.scrub_json_value(item, path, summary, depth, public_hash))
                    path.pop()
                else:
                    items.append(self.scrub_json_value(item, path, summary, depth, public_hash))
            return items
        return value

    def _is_seed_word_list(self, values: Sequence[Any], labelled: bool) -> bool:
        """Says whether every value is one BIP-39 word and together they are a seed phrase."""
        if len(values) < 12:
            return False
        words: List[str] = []
        for value in values:
            if not isinstance(value, str) or byte_len(value) > 8:
                return False
            words.append(value)
        return word_list_is_seed_phrase(words, labelled)

    def _scrub_json_map(
        self, obj: Dict[Any, Any], path: List[str], summary: Summary, depth: int
    ) -> Dict[str, Any]:
        obj = _string_keys(obj)
        out: Dict[str, Any] = {}
        renamed = False
        json_rpc = "jsonrpc" in obj
        pair = _name_value_pair(obj)
        rules = self.json_path_rules

        for key in sorted(obj):
            val = obj[key]
            path.append(key)

            # 1. Custom JSON path rules first so explicit path placeholders take precedence.
            if rules:
                placeholder = self._match_json_path_rule_with_key(path, key, val)
                if placeholder is not None:
                    summary.hit(CAT_JSON_PATH, 1)
                    out[key] = placeholder
                    path.pop()
                    continue

            # 2. A field name can itself hold an email address or a token.
            out_key = key
            if "@" in key or (len(key) >= 20 or byte_len(key) >= 20):
                out_key = self.scrub_text(key, summary, depth)
                renamed = renamed or out_key != key

            name_class = self._class_for_key(key)
            if pair is not None and key == pair[0]:
                name_class = pair[1]
            public_hash = is_public_hash_key(key) or (json_rpc and key == "result")

            if isinstance(val, str):
                hashed = public_hash and is_exact_evm_hex64(val.strip(WS_CHARS))
                scrubbed = self.scrub_text(val, summary, depth, hashed, is_solana_key_field(key))
                # 3. The field name decides after the content rules, so a specific placeholder
                #    such as `[REDACTED:SEED_PHRASE]` wins.
                if scrubbed.strip(WS_CHARS) and "[REDACTED:" not in scrubbed:
                    found = self._field_placeholder(key, name_class, scrubbed)
                    if found is not None:
                        scrubbed = found[0]
                        summary.hit(found[1], 1)
                result: Any = scrubbed
            elif isinstance(val, (list, tuple)):
                if is_solana_keypair_array(val):
                    summary.hit(CAT_SOLANA_PRIVKEY, 1)
                    result = PLACEHOLDER_SOLANA_PRIVKEY
                elif self._is_seed_word_list(val, is_seed_label(key)):
                    summary.hit(CAT_SEED_PHRASE, 1)
                    result = PLACEHOLDER_SEED_PHRASE
                elif name_class == NAME_STRONG and len(val) > 0:
                    summary.hit(CAT_SENSITIVE_FIELD, 1)
                    result = PLACEHOLDER_SENSITIVE_FIELD
                else:
                    result = self.scrub_json_value(val, path, summary, depth, public_hash)
            elif isinstance(val, dict):
                if self._is_numbered_seed_object(val, is_seed_label(key)):
                    summary.hit(CAT_SEED_PHRASE, 1)
                    result = PLACEHOLDER_SEED_PHRASE
                else:
                    result = self._scrub_json_map(val, path, summary, depth)
            elif isinstance(val, (int, float)) and not isinstance(val, bool):
                found = self._number_placeholder(key, name_class, _number_text(val))
                if found is not None:
                    summary.hit(found[1], 1)
                    result = found[0]
                else:
                    result = val
            else:
                result = val

            out[out_key] = result
            path.pop()

        if renamed:
            return dict(sorted(out.items()))
        return out

    def _is_numbered_seed_object(self, obj: Dict[Any, Any], labelled: bool) -> bool:
        """`{"1": "word", "2": "word", ...}`: a seed phrase written as a numbered object."""
        if len(obj) < 12:
            return False
        numbered: List[Tuple[int, Any]] = []
        for key in sorted(_string_keys(obj)):
            if not _INDEX_KEY(key):
                return False
            index = int(key)
            if index > _U32_MAX:
                return False
            numbered.append((index, obj[key]))
        numbered.sort(key=lambda pair: pair[0])
        return self._is_seed_word_list([value for _, value in numbered], labelled)

    def _field_placeholder(self, key: str, name_class: int, value: str) -> Optional[Tuple[str, str]]:
        """Decides whether a string under `key` is replaced because of the field's name."""
        if name_class == NAME_NONE:
            secret = False
        elif name_class == NAME_STRONG:
            secret = not is_non_secret_value(value)
        else:
            secret = value_is_secret_for(name_class, value)
        if secret:
            if is_exact_bare_hex64(value.strip(WS_CHARS)):
                return PLACEHOLDER_EVM_PRIVKEY, CAT_EVM_PRIVKEY
            return PLACEHOLDER_SENSITIVE_FIELD, CAT_SENSITIVE_FIELD
        segments = name_segments(key)
        if not segments:
            return None
        last = segments[-1]
        joined = "".join(segments)
        digit_count = len(_ASCII_DIGITS.findall(value))
        number_like = _NUMBER_LIKE(value) is not None
        if (last == "ssn" or joined.endswith("socialsecuritynumber")) and digit_count == 9 and number_like:
            return PLACEHOLDER_SSN, CAT_SSN
        if (
            (last in _PHONE_FIELDS or joined.endswith("phonenumber"))
            and number_like
            and 7 <= digit_count <= 15
        ):
            return PLACEHOLDER_PHONE, CAT_PHONE
        if is_pii_field_name(key):
            digits = [ord(ch) - 48 for ch in _ASCII_DIGITS.findall(value)]
            if is_card_number(digits):
                return PLACEHOLDER_CREDIT_CARD, CAT_CREDIT_CARD
            if (last == "cvv" or last == "cvc") and number_like and 3 <= digit_count <= 4:
                return PLACEHOLDER_SENSITIVE_FIELD, CAT_SENSITIVE_FIELD
        street_field = joined in _STREET_FIELDS or last in _STREET_FIELDS
        if street_field and digit_count and _ASCII_ALPHA(value) and " " in value:
            return PLACEHOLDER_ADDRESS, CAT_ADDRESS
        if (last in _ADDRESS_FIELDS or joined.endswith("address")) and _starts_like_street(value):
            return PLACEHOLDER_ADDRESS, CAT_ADDRESS
        return None

    def _number_placeholder(self, key: str, name_class: int, number: str) -> Optional[Tuple[str, str]]:
        """Decides whether a number under `key` is replaced because of the field's name."""
        whole = number.isascii() and number.isdigit()
        if name_class == NAME_STRONG:
            return PLACEHOLDER_SENSITIVE_FIELD, CAT_SENSITIVE_FIELD
        if name_class == NAME_WEAK_DIGITS and whole and 4 <= len(number) <= 12:
            return PLACEHOLDER_SENSITIVE_FIELD, CAT_SENSITIVE_FIELD
        if not whole:
            return None
        segments = name_segments(key)
        if not segments:
            return None
        last = segments[-1]
        joined = "".join(segments)
        size = len(number)
        if (last == "ssn" or joined.endswith("socialsecuritynumber")) and 8 <= size <= 9:
            return PLACEHOLDER_SSN, CAT_SSN
        if is_pii_field_name(key) and is_card_number([ord(ch) - 48 for ch in number]):
            return PLACEHOLDER_CREDIT_CARD, CAT_CREDIT_CARD
        if (last in _PHONE_FIELDS or joined.endswith("phonenumber")) and 7 <= size <= 15:
            return PLACEHOLDER_PHONE, CAT_PHONE
        return None

    def _match_json_path_rule(self, path: Sequence[str], value: Any) -> Optional[str]:
        if not self.json_path_rules or not _should_apply_json_path_rule(value):
            return None
        for rule in self.json_path_rules:
            if rule.matches(path):
                if _is_already_redacted_for_rule(value, rule.placeholder):
                    return None
                return rule.placeholder
        return None

    def _match_json_path_rule_with_key(
        self, path: Sequence[str], key: str, value: Any
    ) -> Optional[str]:
        if not self.json_path_rules or not _should_apply_json_path_rule(value):
            return None
        hit = self._match_json_path_rule(path, value)
        if hit is not None:
            return hit
        # Also support flat dotted OTel attribute keys like `"headers.authorization"`.
        if "." in key:
            expanded = list(path[:-1]) + [part for part in key.split(".") if part]
            for rule in self.json_path_rules:
                if rule.matches(expanded):
                    if _is_already_redacted_for_rule(value, rule.placeholder):
                        return None
                    return rule.placeholder
        return None

    def _class_for_key(self, key: str) -> int:
        """Classifies a field name. Names listed in the configuration always count as secrets."""
        cached = self._class_cache.get(key)
        if cached is not None:
            return cached
        fields = self.sensitive_fields
        dot = key.rfind(".")
        if normalize_field_name(key) in fields or (
            dot >= 0 and normalize_field_name(key[dot + 1 :]) in fields
        ):
            name_class = NAME_STRONG
        else:
            name_class = classify_name(key)
        if len(self._class_cache) < 8192:
            self._class_cache[key] = name_class
        return name_class
